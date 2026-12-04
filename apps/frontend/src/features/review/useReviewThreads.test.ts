// createReviewController 状态机单测：内存 backend + 注入时钟，覆盖加载、
// 乐观变更成功/失败回滚、版本号丢弃迟到回执。不依赖 React。
import { describe, expect, it } from 'vitest'
import type { ReviewThread } from '@branchline/git-models'
import { createReviewController } from './useReviewThreads'
import type { ReviewBackend } from './reviewStore'

function thread(id: string, overrides: Partial<ReviewThread> = {}): ReviewThread {
  return {
    id,
    filePath: 'src/a.ts',
    reference: 'feat',
    line: 3,
    side: 'new',
    resolved: false,
    createdAt: '2026-11-07T00:00:00Z',
    updatedAt: '2026-11-07T00:00:00Z',
    comments: [{ id: `${id}-c1`, author: 'dev', body: 'note', createdAt: '2026-11-07T00:00:00Z' }],
    remote: null,
    ...overrides,
  }
}

/** 可编程内存 backend：记录调用并按脚本回填/报错。 */
function memoryBackend(script: {
  list?: ReviewThread[]
  upsert?: (threadItem: ReviewThread) => ReviewThread
  failUpsertOn?: (threadItem: ReviewThread) => boolean
} = {}): ReviewBackend & { calls: string[] } {
  const store = new Map<string, ReviewThread>()
  for (const item of script.list ?? []) store.set(item.id, item)
  const calls: string[] = []
  return {
    calls,
    async list(path) {
      calls.push(`list:${path}`)
      return [...store.values()]
    },
    async upsert(_path, threadItem) {
      calls.push(`upsert:${threadItem.id}`)
      if (script.failUpsertOn?.(threadItem)) throw new Error('disk full')
      const saved = script.upsert ? script.upsert(threadItem) : threadItem
      store.set(threadItem.id, saved)
      return saved
    },
    async remove(_path, threadId) {
      calls.push(`remove:${threadId}`)
      store.delete(threadId)
    },
    async resolve(_path, threadId, resolved) {
      calls.push(`resolve:${threadId}`)
      const current = store.get(threadId)
      if (!current) throw new Error('missing')
      const saved = { ...current, resolved }
      store.set(threadId, saved)
      return saved
    },
  }
}

async function settle(times = 3) {
  for (let index = 0; index < times; index += 1) await Promise.resolve()
}

describe('createReviewController', () => {
  it('load 拉取并进入 ready', async () => {
    const backend = memoryBackend({ list: [thread('t1')] })
    const controller = createReviewController({ backend })
    controller.load('/repo')
    await settle()
    expect(controller.getState()).toMatchObject({ status: 'ready', threads: [thread('t1')], error: null })
    expect(backend.calls).toEqual(['list:/repo'])
  })

  it('load 失败保留 ready 并暴露 error', async () => {
    const backend: ReviewBackend = { ...memoryBackend(), async list() { throw new Error('boom') } }
    const controller = createReviewController({ backend })
    controller.load('/repo')
    await settle()
    expect(controller.getState()).toMatchObject({ status: 'ready', error: 'boom' })
  })

  it('addThread 乐观落盘并用回执覆盖', async () => {
    const backend = memoryBackend()
    const controller = createReviewController({ backend, now: () => '2026-11-07T01:00:00Z' })
    controller.load('/repo')
    await settle()

    controller.addThread({ filePath: 'a.ts', line: 5, body: 'fix', author: 'me' })
    await settle()

    const state = controller.getState()
    expect(state.threads).toHaveLength(1)
    expect(state.threads[0].comments[0].body).toBe('fix')
    expect(state.threads[0].createdAt).toBe('2026-11-07T01:00:00Z')
    expect(backend.calls.some((call) => call.startsWith('upsert:'))).toBe(true)
  })

  it('addThread 失败时回滚快照并暴露 error', async () => {
    const backend = memoryBackend({ failUpsertOn: () => true })
    const controller = createReviewController({ backend })
    controller.load('/repo')
    await settle()

    controller.addThread({ filePath: 'a.ts', line: 5, body: 'fix', author: 'me' })
    await settle()

    expect(controller.getState().threads).toHaveLength(0)
    expect(controller.getState().error).toBe('disk full')
  })

  it('reply 在既有线程上追加评论', async () => {
    const backend = memoryBackend({ list: [thread('t1')] })
    const controller = createReviewController({ backend, now: () => '2026-11-07T01:00:00Z' })
    controller.load('/repo')
    await settle()

    controller.reply('t1', 'ok', 'me')
    await settle()

    expect(controller.getState().threads[0].comments.map((comment) => comment.body)).toEqual(['note', 'ok'])
  })

  it('reply 对远端线程先走远端回帖，成功后本地落盘', async () => {
    const backend = memoryBackend({ list: [thread('t1', { remote: { provider: 'github', pullNumber: 1, remoteId: '777', webUrl: 'https://x/y#777' } })] })
    const publishCalls: Array<[string, string]> = []
    const controller = createReviewController({
      backend: { ...backend, async publishReply(_path, id, body) { publishCalls.push([id, body]); return { threadId: id, ok: true, remoteId: '888', webUrl: null, error: null } } },
      now: () => '2026-11-07T01:00:00Z',
    })
    controller.load('/repo')
    await settle()

    controller.reply('t1', 'remote ok', 'me')
    await settle()

    expect(publishCalls).toEqual([['t1', 'remote ok']])
    expect(controller.getState().error).toBeNull()
    expect(controller.getState().threads[0].comments.map((comment) => comment.body)).toEqual(['note', 'remote ok'])
    expect(backend.calls.some((call) => call.startsWith('upsert:'))).toBe(true)
  })

  it('reply 远端失败时整体回滚并保留 error，本地不落盘', async () => {
    const backend = memoryBackend({ list: [thread('t1', { remote: { provider: 'github', pullNumber: 1, remoteId: '777', webUrl: 'https://x/y#777' } })] })
    const controller = createReviewController({
      backend: { ...backend, async publishReply() { return { threadId: 't1', ok: false, remoteId: null, webUrl: null, error: '远端讨论不存在' } } },
      now: () => '2026-11-07T01:00:00Z',
    })
    controller.load('/repo')
    await settle()

    controller.reply('t1', 'lost', 'me')
    await settle()

    expect(controller.getState().threads[0].comments.map((comment) => comment.body)).toEqual(['note'])
    expect(controller.getState().error).toBe('远端讨论不存在')
    expect(backend.calls.some((call) => call.startsWith('upsert:'))).toBe(false)
  })

  it('reply 远端抛异常时回滚并展示原因', async () => {
    const backend = memoryBackend({ list: [thread('t1', { remote: { provider: 'gitlab', pullNumber: 2, remoteId: 'disc-9', webUrl: null } })] })
    const controller = createReviewController({
      backend: { ...backend, async publishReply() { throw new Error('network down') } },
      now: () => '2026-11-07T01:00:00Z',
    })
    controller.load('/repo')
    await settle()

    controller.reply('t1', 'lost', 'me')
    await settle()

    expect(controller.getState().threads[0].comments.map((comment) => comment.body)).toEqual(['note'])
    expect(controller.getState().error).toBe('network down')
  })

  it('setResolved 与 remove 走乐观路径', async () => {
    const backend = memoryBackend({ list: [thread('t1'), thread('t2')] })
    const controller = createReviewController({ backend })
    controller.load('/repo')
    await settle()

    controller.setResolved('t1', true)
    controller.remove('t2')
    await settle()

    expect(controller.getState().threads.map((item) => item.id)).toEqual(['t1'])
    expect(controller.getState().threads[0].resolved).toBe(true)
  })

  describe('reload（局域网合并后非破坏性刷新）', () => {
    it('空闲时用服务端结果覆盖线程列表', async () => {
      const backend = memoryBackend({ list: [thread('t1')] })
      const controller = createReviewController({ backend })
      controller.load('/repo')
      await settle()

      await backend.upsert('/repo', thread('t2'))
      await controller.reload()
      expect(controller.getState().threads.map((item) => item.id)).toEqual(['t1', 't2'])
      expect(backend.calls).toEqual(['list:/repo', 'upsert:t2', 'list:/repo'])
    })

    it('有乐观写入在途时推迟刷新，写入落地后自动补发（不再丢弃）', async () => {
      const store = new Map<string, ReviewThread>([['t1', thread('t1')]])
      const calls: string[] = []
      let release!: () => void
      const backend: ReviewBackend = {
        async list(path) {
          calls.push(`list:${path}`)
          return [...store.values()]
        },
        async upsert(_path, threadItem) {
          calls.push(`upsert:${threadItem.id}`)
          await new Promise<void>((resolve) => { release = resolve })
          store.set(threadItem.id, threadItem)
          return threadItem
        },
        async remove() {},
        async resolve(_path, threadId, resolved) {
          const current = store.get(threadId)
          if (!current) throw new Error('missing')
          const saved = { ...current, resolved }
          store.set(threadId, saved)
          return saved
        },
      }
      const controller = createReviewController({ backend })
      controller.load('/repo')
      await settle()

      controller.addThread({ filePath: 'src/a.ts', line: 3, body: 'note', author: 'dev' })
      await settle()
      // 对端合并进来一条新评论；乐观写入仍在途，reload 必须推迟而不是丢弃。
      store.set('t2', thread('t2'))
      await controller.reload()
      expect(calls.filter((call) => call.startsWith('list:'))).toHaveLength(1)

      release()
      await settle(8)
      expect(calls.filter((call) => call.startsWith('list:'))).toHaveLength(2)
      const ids = controller.getState().threads.map((item) => item.id)
      expect(ids).toContain('t2')
      expect(ids).toHaveLength(3)
    })

    it('reload 结果迟到且已被新写入覆盖时，补发一次而不是丢弃', async () => {
      const store = new Map<string, ReviewThread>([['t1', thread('t1')]])
      const calls: string[] = []
      let slow = false
      let releaseList!: () => void
      const backend: ReviewBackend = {
        async list(path) {
          calls.push(`list:${path}`)
          if (slow) await new Promise<void>((resolve) => { releaseList = resolve })
          return [...store.values()]
        },
        async upsert(_path, threadItem) {
          store.set(threadItem.id, threadItem)
          return threadItem
        },
        async remove() {},
        async resolve(_path, threadId, resolved) {
          const current = store.get(threadId)
          if (!current) throw new Error('missing')
          const saved = { ...current, resolved }
          store.set(threadId, saved)
          return saved
        },
      }
      const controller = createReviewController({ backend })
      controller.load('/repo')
      await settle()

      slow = true
      store.set('t2', thread('t2'))
      void controller.reload()
      await settle()
      expect(calls.filter((call) => call.startsWith('list:'))).toHaveLength(2)

      // 结果回来之前又有一次乐观写入 → 版本号前进，这次结果作废。
      controller.setResolved('t1', true)
      await settle()
      slow = false
      releaseList()
      await settle(8)
      expect(calls.filter((call) => call.startsWith('list:'))).toHaveLength(3)
      expect(controller.getState().threads.map((item) => item.id)).toContain('t2')
    })

    it('未加载仓库时 reload 不发请求', async () => {
      const backend = memoryBackend()
      const controller = createReviewController({ backend })
      await controller.reload()
      expect(backend.calls).toEqual([])
    })
  })
})
