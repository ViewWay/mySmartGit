import { beforeEach, describe, expect, it } from 'vitest'
import type { AppUpdateProgress } from '@branchline/git-models'
import {
  cancelDownload,
  checkForUpdates,
  getUpdateState,
  initUpdateStore,
  installUpdate,
  pauseDownload,
  setUpdateBackend,
  startDownload,
  type UpdateBackend,
} from './updateStore'

function createBackend(overrides: Partial<UpdateBackend> = {}) {
  let progress: AppUpdateProgress = { status: 'idle', version: null, downloaded: 0, total: null, error: null }
  let handler: ((value: AppUpdateProgress) => void) | null = null
  const push = (next: Partial<AppUpdateProgress>) => {
    progress = { ...progress, ...next }
    handler?.(progress)
  }
  const backend: UpdateBackend = {
    getVersion: async () => '0.8.0',
    check: async () => ({ version: '0.9.0', currentVersion: '0.8.0', date: null, body: 'notes' }),
    start: async () => {
      push({ status: 'downloading', version: '0.9.0', total: 1024 })
      return progress
    },
    pause: async () => {
      push({ status: 'paused' })
      return progress
    },
    cancel: async () => {
      push({ status: 'idle', version: null, downloaded: 0, total: null })
      return progress
    },
    snapshot: async () => progress,
    install: async () => {
      push({ status: 'idle', version: null, downloaded: 0, total: null })
    },
    relaunch: async () => {},
    subscribe: async (next) => {
      handler = next
      return () => {
        handler = null
      }
    },
    ...overrides,
  }
  return { backend, push }
}

describe('updateStore', () => {
  beforeEach(() => {
    setUpdateBackend(null)
  })

  it('walks check → download → pause → resume → install', async () => {
    const { backend, push } = createBackend()
    setUpdateBackend(backend)
    await initUpdateStore()
    await checkForUpdates()
    expect(getUpdateState().phase).toBe('available')
    expect(getUpdateState().available?.version).toBe('0.9.0')

    await startDownload()
    expect(getUpdateState().phase).toBe('downloading')
    push({ downloaded: 512 })
    expect(getUpdateState().downloaded).toBe(512)

    await pauseDownload()
    expect(getUpdateState().phase).toBe('paused')
    expect(getUpdateState().downloaded).toBe(512)

    await startDownload()
    expect(getUpdateState().phase).toBe('downloading')
    push({ status: 'completed', downloaded: 1024 })
    expect(getUpdateState().phase).toBe('completed')

    await installUpdate()
    expect(getUpdateState().phase).toBe('ready')
  })

  it('keeps progress and the event subscription when the panel remounts', async () => {
    const { backend, push } = createBackend()
    setUpdateBackend(backend)
    await initUpdateStore()
    await checkForUpdates()
    await startDownload()
    push({ downloaded: 256 })

    const before = getUpdateState()
    await initUpdateStore()
    expect(getUpdateState()).toBe(before)

    push({ downloaded: 512 })
    expect(getUpdateState().downloaded).toBe(512)
  })

  it('adopts a partial download left on disk after a restart', async () => {
    const { backend } = createBackend({
      snapshot: async () => ({ status: 'paused', version: '0.9.0', downloaded: 4096, total: null, error: null }),
    })
    setUpdateBackend(backend)
    await initUpdateStore()
    expect(getUpdateState().phase).toBe('paused')
    expect(getUpdateState().downloaded).toBe(4096)
    expect(getUpdateState().available?.version).toBe('0.9.0')
  })

  it('drops the partial download on cancel and falls back to available', async () => {
    const { backend } = createBackend()
    setUpdateBackend(backend)
    await initUpdateStore()
    await checkForUpdates()
    await startDownload()
    await pauseDownload()
    await cancelDownload()
    expect(getUpdateState().phase).toBe('available')
    expect(getUpdateState().downloaded).toBe(0)
  })

  it('ignores a stale partial that belongs to another version', async () => {
    const { backend } = createBackend({
      snapshot: async () => ({ status: 'paused', version: '0.8.5', downloaded: 4096, total: 8192, error: null }),
    })
    setUpdateBackend(backend)
    await initUpdateStore()
    await checkForUpdates()
    expect(getUpdateState().phase).toBe('available')
    expect(getUpdateState().downloaded).toBe(0)
  })

  it('surfaces backend failures', async () => {
    const { backend } = createBackend({
      check: async () => {
        throw new Error('boom')
      },
    })
    setUpdateBackend(backend)
    await initUpdateStore()
    await checkForUpdates()
    expect(getUpdateState().phase).toBe('error')
    expect(getUpdateState().error).toBe('boom')
  })

  it('reports the desktop-only hint outside the Tauri runtime', async () => {
    await initUpdateStore()
    await checkForUpdates()
    expect(getUpdateState().phase).toBe('error')
    expect(getUpdateState().error).not.toBe('')
  })
})
