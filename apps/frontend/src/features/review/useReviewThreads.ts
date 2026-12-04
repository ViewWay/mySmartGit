// useReviewThreads：审查线程的状态机核心（纯逻辑、无 React）+ React hook 壳。
// 状态机可脱离 React 单测（useReviewThreads.test.ts），hook 只负责订阅与生命周期。
import { useCallback, useEffect, useMemo, useRef, useSyncExternalStore } from 'react'
import type { ReviewReplyResult, ReviewThread, ReviewThreadSide } from '@branchline/git-models'
import * as model from './reviewModel'
import { desktopReviewBackend, type ReviewBackend } from './reviewStore'

// ---------------------------------------------------------------------------
// 纯状态机（框架无关，测试的主要对象）
// ---------------------------------------------------------------------------

export type ReviewStatus = 'idle' | 'loading' | 'ready'

export type ReviewControllerState = {
  status: ReviewStatus
  /** 当前仓库的全部线程（含锚在其他 ref 上的；展示层用 threadsForFile 过滤）。 */
  threads: ReviewThread[]
  error: string | null
}

/** 乐观状态机：先落乐观态，后端成功用回执覆盖，失败整体回滚。 */
export function createReviewController(options: {
  backend: ReviewBackend
  now?: () => string
}) {
  const now = options.now ?? (() => new Date().toISOString())
  let state: ReviewControllerState = { status: 'idle', threads: [], error: null }
  let repositoryPath: string | null = null
  /** 乐观版本号：仅当没有更新动作发生时才允许回滚/回执落地。 */
  let version = 0
  /** 进行中的乐观写入数：期间忽略后台 reload，避免回滚快照覆盖对端合并结果。 */
  let pending = 0
  /** 乐观写入期间被推迟的 reload：settle 归零后补发，否则对端合并进来的评论会一直不显示。 */
  let reloadDeferred = false
  const listeners = new Set<() => void>()

  const emit = () => { for (const listener of listeners) listener() }
  const setState = (patch: Partial<ReviewControllerState>) => {
    state = { ...state, ...patch }
    emit()
  }

  const load = (path: string) => {
    repositoryPath = path
    version += 1
    reloadDeferred = false
    const run = version
    setState({ status: 'loading', error: null, threads: [] })
    options.backend
      .list(path)
      .then((threads) => {
        if (run !== version) return
        setState({ status: 'ready', threads })
      })
      .catch((reason: unknown) => {
        if (run !== version) return
        setState({ status: 'ready', error: reason instanceof Error ? reason.message : String(reason) })
      })
  }

  /**
   * 非破坏式重载：局域网对端合并进新评论后调用。保留当前线程列表直到拿到结果，
   * 失败静默（不打断正在阅读的用户）；有乐观写入在途时推迟到写入落地后再补发——
   * 直接丢弃会让对端合并进来的评论一直不显示，直到用户手动刷新。
   */
  const reload = () => {
    if (!repositoryPath) return
    if (pending > 0) {
      reloadDeferred = true
      return
    }
    reloadDeferred = false
    const path = repositoryPath
    const run = version
    options.backend
      .list(path)
      .then((threads) => {
        if (path !== repositoryPath) return
        if (run !== version) {
          // 期间又有写入：这次结果作废。重走一遍 reload——写入仍在途时会自动推迟。
          reload()
          return
        }
        setState({ status: 'ready', threads, error: null })
      })
      .catch(() => {})
  }

  /** 通用乐观执行：先落乐观态，后端成功则用回执覆盖该线程，失败则整体回滚。 */
  const runOptimistic = (
    optimistic: (threads: ReviewThread[]) => ReviewThread[],
    persist: () => Promise<ReviewThread | null>,
  ) => {
    if (!repositoryPath) return
    version += 1
    const run = version
    const snapshot = state.threads
    pending += 1
    const settle = () => {
      pending = Math.max(0, pending - 1)
      // 先让本次回执落地，再由 reload 用服务端全量覆盖（list 的 then 排在其后）。
      if (pending === 0 && reloadDeferred) reload()
    }
    setState({ threads: optimistic(state.threads), error: null })
    void persist()
      .then((saved) => {
        settle()
        if (run !== version) return
        setState({ threads: saved ? model.withUpsertedThread(state.threads, saved) : state.threads })
      })
      .catch((reason: unknown) => {
        settle()
        if (run !== version) return
        setState({
          threads: snapshot,
          error: reason instanceof Error ? reason.message : String(reason),
        })
      })
  }

  return {
    getState: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => { listeners.delete(listener) }
    },
    load,
    refresh: () => { if (repositoryPath) load(repositoryPath) },
    reload,
    addThread(input: { filePath: string; line: number; endLine?: number; side?: ReviewThreadSide; body: string; author: string }) {
      const draft = model.buildThread({ ...input, now: now() })
      runOptimistic(
        (threads) => model.withUpsertedThread(threads, draft),
        () => (repositoryPath ? options.backend.upsert(repositoryPath, { ...draft, reference: '' }) : Promise.resolve(null)),
      )
    },
    reply(threadId: string, body: string, author: string) {
      const comment = model.buildComment(author, body, now())
      // 远端线程：先把回复发到托管平台（可取消能力缺失的 backend 退化为本地追加），成功后再本地落盘。
      const target = state.threads.find((thread) => thread.id === threadId)
      if (target?.remote && options.backend.publishReply && repositoryPath) {
        const path = repositoryPath
        version += 1
        const run = version
        const snapshot = state.threads
        setState({ threads: model.withRepliedComment(state.threads, threadId, comment), error: null })
        options.backend
          .publishReply(path, threadId, body)
          .then((result: ReviewReplyResult) => {
            if (run !== version) return
            if (!result.ok) {
              // 远端失败：整体回滚并展示原因（本地不落盘，避免“看起来已回复”的错觉）。
              setState({
                threads: snapshot,
                error: result.error || 'review reply failed',
              })
              return
            }
            // 乐观态已含新评论，直接送存当前线程。
            return options.backend
              .upsert(path, state.threads.find((thread) => thread.id === threadId) ?? target)
              .then((saved) => {
                if (run !== version) return
                setState({ threads: model.withUpsertedThread(state.threads, saved), error: null })
              })
          })
          .catch((reason: unknown) => {
            if (run !== version) return
            setState({
              threads: snapshot,
              error: reason instanceof Error ? reason.message : String(reason),
            })
          })
        return
      }
      runOptimistic(
        (threads) => model.withRepliedComment(threads, threadId, comment),
        () => {
          // 乐观应用后 current 已含新评论，直接整体送存，避免二次追加。
          const current = state.threads.find((thread) => thread.id === threadId)
          if (!current || !repositoryPath) return Promise.resolve(null)
          return options.backend.upsert(repositoryPath, current)
        },
      )
    },
    setResolved(threadId: string, resolved: boolean) {
      runOptimistic(
        (threads) => model.withResolved(threads, threadId, resolved),
        () => (repositoryPath ? options.backend.resolve(repositoryPath, threadId, resolved) : Promise.resolve(null)),
      )
    },
    remove(threadId: string) {
      runOptimistic(
        (threads) => model.withoutThread(threads, threadId),
        () => (repositoryPath ? options.backend.remove(repositoryPath, threadId).then(() => null) : Promise.resolve(null)),
      )
    },
  }
}

export type ReviewController = ReturnType<typeof createReviewController>

// ---------------------------------------------------------------------------
// React hook 壳
// ---------------------------------------------------------------------------

/** 按仓库加载审查线程；换仓库自动重载。返回状态 + 操作闭包。 */
export function useReviewThreads(options: { repositoryPath: string | null; backend?: ReviewBackend }) {
  const backend = options.backend ?? desktopReviewBackend
  const controllerRef = useRef<ReviewController | null>(null)
  const getController = useCallback(() => {
    if (!controllerRef.current) {
      controllerRef.current = createReviewController({ backend })
    }
    return controllerRef.current
  }, [backend])
  const controller = getController()

  const state = useSyncExternalStore(controller.subscribe, controller.getState, controller.getState)
  useEffect(() => {
    if (options.repositoryPath) controller.load(options.repositoryPath)
  }, [controller, options.repositoryPath])

  // 局域网同步：登记仓库（未启用时只记住路径），并订阅对端合并 / 开关变化。
  useEffect(() => {
    const path = options.repositoryPath
    if (!path) return
    let disposed = false
    const unsubscribes: Array<() => void> = []
    const track = (subscription: Promise<() => void>) => {
      void subscription.then((unsubscribe) => {
        if (disposed) unsubscribe()
        else unsubscribes.push(unsubscribe)
      }).catch(() => {})
    }
    void backend.registerLan?.(path).catch(() => {})
    track(backend.subscribeThreadsChanged?.((event) => {
      if (event.repositoryPath === path) controller.reload()
    }) ?? Promise.resolve(() => {}))
    track(backend.subscribeLanChanged?.((event) => {
      if (event.enabled) void backend.registerLan?.(path).catch(() => {})
    }) ?? Promise.resolve(() => {}))
    return () => {
      disposed = true
      for (const unsubscribe of unsubscribes) unsubscribe()
    }
  }, [controller, backend, options.repositoryPath])

  const actions = useMemo(
    () => ({
      refresh: () => controller.refresh(),
      addThread: (input: { filePath: string; line: number; endLine?: number; side?: ReviewThreadSide; body: string; author: string }) => controller.addThread(input),
      reply: (threadId: string, body: string, author: string) => controller.reply(threadId, body, author),
      setResolved: (threadId: string, resolved: boolean) => controller.setResolved(threadId, resolved),
      remove: (threadId: string) => controller.remove(threadId),
    }),
    [controller],
  )
  return { ...state, actions }
}
