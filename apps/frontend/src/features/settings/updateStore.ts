import { useEffect, useSyncExternalStore } from 'react'
import type { AppUpdateInfo, AppUpdateProgress } from '@branchline/git-models'
import { getLanguage, translate } from '../../i18n'
import { isTauriRuntime, type UpdatePhase } from './updateModel'

export type UpdateState = {
  phase: UpdatePhase
  version: string
  available: AppUpdateInfo | null
  downloaded: number
  total: number | null
  error: string
}

/** 全部桌面侧调用都走这一层，测试里可以整体换成假实现。 */
export type UpdateBackend = {
  getVersion(): Promise<string>
  check(): Promise<AppUpdateInfo | null>
  start(): Promise<AppUpdateProgress>
  pause(): Promise<AppUpdateProgress>
  cancel(): Promise<AppUpdateProgress>
  snapshot(): Promise<AppUpdateProgress>
  install(): Promise<void>
  relaunch(): Promise<void>
  subscribe(handler: (progress: AppUpdateProgress) => void): Promise<() => void>
}

const listeners = new Set<() => void>()
let state: UpdateState = {
  phase: 'idle',
  version: '—',
  available: null,
  downloaded: 0,
  total: null,
  error: '',
}
let backend: UpdateBackend | null = null
let started = false
let unlisten: (() => void) | null = null

function publish() {
  for (const listener of listeners) listener()
}

function patch(next: Partial<UpdateState>) {
  state = { ...state, ...next }
  publish()
}

function errorText(reason: unknown) {
  return reason instanceof Error ? reason.message : String(reason)
}

function applyProgress(progress: AppUpdateProgress) {
  // 安装之后后端会把进度清零并再发一次事件，不能让它把「已安装」覆盖掉。
  if (state.phase === 'installing' || state.phase === 'ready') return
  const phase: UpdatePhase =
    progress.status === 'downloading'
      ? 'downloading'
      : progress.status === 'paused'
        ? 'paused'
        : progress.status === 'completed'
          ? 'completed'
          : progress.status === 'error'
            ? 'error'
            : state.available
              ? 'available'
              : 'idle'
  patch({
    phase,
    downloaded: progress.downloaded,
    total: progress.total ?? null,
    error: progress.error ?? '',
  })
}

async function resolveBackend(): Promise<UpdateBackend | null> {
  if (backend) return backend
  if (!isTauriRuntime()) return null
  const [client, app, process] = await Promise.all([
    import('@branchline/git-client'),
    import('@tauri-apps/api/app'),
    import('@tauri-apps/plugin-process'),
  ])
  backend = {
    getVersion: () => app.getVersion(),
    check: () => client.checkAppUpdate(),
    start: () => client.startAppUpdateDownload(),
    pause: () => client.pauseAppUpdateDownload(),
    cancel: () => client.cancelAppUpdateDownload(),
    snapshot: () => client.appUpdateDownloadState(),
    install: () => client.installAppUpdate(),
    relaunch: () => process.relaunch(),
    subscribe: (handler) => client.onAppUpdateProgress(handler),
  }
  return backend
}

/**
 * 首次挂载时初始化：读取版本号、订阅进度事件、接回磁盘上已有的分片。
 * 状态放在模块级，下载任务由后端持有，所以切到其他设置页再回来不会中断。
 */
export async function initUpdateStore(): Promise<void> {
  if (started) return
  started = true
  const api = await resolveBackend()
  if (!api) return
  unlisten = await api.subscribe(applyProgress)
  try {
    patch({ version: await api.getVersion() })
  } catch {
    // 版本号读不到不影响下载流程
  }
  try {
    const progress = await api.snapshot()
    if (progress.status === 'idle') return
    patch({
      available: {
        version: progress.version ?? '',
        currentVersion: state.version,
        date: null,
        body: null,
      },
    })
    applyProgress(progress)
    if (progress.status === 'paused' || progress.status === 'completed') {
      const info = await api.check()
      if (info) patch({ available: info })
    }
  } catch {
    // 离线或清单不可达时保留已有快照
  }
}

export async function checkForUpdates(): Promise<void> {
  const api = await resolveBackend()
  if (!api) {
    patch({ phase: 'error', error: translate(getLanguage(), 'updates.browser') })
    return
  }
  patch({ phase: 'checking', error: '', available: null, downloaded: 0, total: null })
  try {
    const info = await api.check()
    if (!info) {
      patch({ phase: 'latest', available: null })
      return
    }
    patch({ available: info })
    const progress = await api.snapshot()
    if (progress.version && progress.version !== info.version) {
      patch({ phase: 'available', downloaded: 0, total: null })
      return
    }
    applyProgress(progress)
  } catch (reason) {
    patch({ phase: 'error', error: errorText(reason) })
  }
}

export async function startDownload(): Promise<void> {
  const api = await resolveBackend()
  if (!api) return
  patch({ phase: 'downloading', error: '' })
  try {
    applyProgress(await api.start())
  } catch (reason) {
    patch({ phase: 'error', error: errorText(reason) })
  }
}

export async function pauseDownload(): Promise<void> {
  const api = await resolveBackend()
  if (!api) return
  try {
    applyProgress(await api.pause())
  } catch (reason) {
    patch({ phase: 'error', error: errorText(reason) })
  }
}

export async function cancelDownload(): Promise<void> {
  const api = await resolveBackend()
  if (!api) return
  try {
    applyProgress(await api.cancel())
  } catch (reason) {
    patch({ phase: 'error', error: errorText(reason) })
  }
}

export async function installUpdate(): Promise<void> {
  const api = await resolveBackend()
  if (!api) return
  patch({ phase: 'installing', error: '' })
  try {
    await api.install()
    patch({ phase: 'ready' })
  } catch (reason) {
    patch({ phase: 'error', error: errorText(reason) })
  }
}

export async function relaunchApp(): Promise<void> {
  const api = await resolveBackend()
  if (!api) return
  try {
    await api.relaunch()
  } catch (reason) {
    patch({ phase: 'error', error: errorText(reason) })
  }
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

function snapshot() {
  return state
}

/** 测试与命令式读取用；面板走 useUpdateState。 */
export function getUpdateState(): UpdateState {
  return state
}

export function useUpdateState(): UpdateState {
  const current = useSyncExternalStore(subscribe, snapshot, snapshot)
  useEffect(() => {
    void initUpdateStore()
  }, [])
  return current
}

/** 测试用：替换后端并清空状态。 */
export function setUpdateBackend(next: UpdateBackend | null) {
  if (unlisten) {
    unlisten()
    unlisten = null
  }
  backend = next
  started = false
  state = { phase: 'idle', version: '—', available: null, downloaded: 0, total: null, error: '' }
  publish()
}
