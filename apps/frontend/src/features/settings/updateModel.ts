export type UpdatePhase = 'idle' | 'checking' | 'latest' | 'available' | 'downloading' | 'paused' | 'completed' | 'installing' | 'ready' | 'error'

export function isTauriRuntime() {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

export function formatBytes(bytes?: number | null) {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return '—'
  if (bytes < 1024) return `${Math.round(bytes)} B`
  const units = ['KB', 'MB', 'GB']
  let value = bytes / 1024
  let unit = 0
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024
    unit += 1
  }
  return `${value >= 10 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`
}

export function downloadPercent(downloaded: number, total?: number | null) {
  if (!total || total <= 0) return null
  return Math.min(100, Math.max(0, Math.round((downloaded / total) * 100)))
}

export function releaseNotes(body?: string | null) {
  return (body ?? '').trim()
}

export function releaseDate(value?: string | null, locale = 'zh-CN') {
  if (!value) return null
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  return date.toLocaleDateString(locale, { year: 'numeric', month: '2-digit', day: '2-digit' })
}

export type ReleaseEntry = { version: string; date: string | null; notes: string }

/** 更新日志来源：公开仓库的 Releases API，无需令牌；tauri.conf.json 的 CSP 为 null，WebView 可直连。 */
export const RELEASE_FEED_URL = 'https://api.github.com/repos/ViewWay/mySmartGit/releases?per_page=10'

/** 把 Releases API 响应收敛成更新日志条目：草稿与缺标签的条目直接丢弃。 */
export function parseReleases(payload: unknown): ReleaseEntry[] {
  if (!Array.isArray(payload)) return []
  const entries: ReleaseEntry[] = []
  for (const item of payload) {
    if (!item || typeof item !== 'object') continue
    const record = item as Record<string, unknown>
    if (record.draft === true) continue
    const tag = typeof record.tag_name === 'string' ? record.tag_name.trim() : ''
    if (!tag) continue
    entries.push({
      version: tag.replace(/^v/i, ''),
      date: typeof record.published_at === 'string' ? record.published_at : null,
      notes: releaseNotes(typeof record.body === 'string' ? record.body : ''),
    })
  }
  return entries
}
