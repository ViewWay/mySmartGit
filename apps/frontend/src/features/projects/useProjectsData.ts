import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { loadRepositoryStatusSummaries, scanGitRepositories, type RepositoryStatusSummary, type ScannedRepository } from '@branchline/git-client'
import { repositoryCacheKey } from '../repository/repositoryPaths'

// 项目页的数据加载：状态徽标（批量、定时、聚焦刷新）与文件夹扫描（去抖、按文件夹缓存）。
// 两者的写入都按「请求发出时的键」对齐，避免快速切换来源时把旧结果写进新视图。

const STATUS_REFRESH_MS = 60_000
const MAX_STATUS_PATHS = 200
const SCAN_DEBOUNCE_MS = 120
const SCAN_DEPTH = 3

export type StatusSummaries = Map<string, RepositoryStatusSummary>

function uniquePaths(paths: string[]) {
  const seen = new Set<string>()
  const result: string[] = []
  for (const path of paths) {
    const key = repositoryCacheKey(path)
    if (!path.trim() || seen.has(key)) continue
    seen.add(key)
    result.push(path)
    if (result.length >= MAX_STATUS_PATHS) break
  }
  return result
}

export function lookupSummary(summaries: StatusSummaries, path: string) {
  return summaries.get(repositoryCacheKey(path))
}

/** 批量拉取一批仓库的状态汇总；路径集合变化、手动刷新、窗口重新聚焦、每分钟定时都会重拉。 */
export function useRepositoryStatusSummaries(paths: string[], refreshKey: number) {
  const [summaries, setSummaries] = useState<StatusSummaries>(() => new Map())
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const pathsKey = paths.join('\n')

  useEffect(() => {
    const requested = uniquePaths(paths)
    if (requested.length === 0) {
      setSummaries(new Map())
      setLoading(false)
      setError(null)
      return
    }
    let cancelled = false
    let inFlight = false
    const load = async () => {
      if (inFlight) return
      inFlight = true
      setLoading(true)
      try {
        const result = await loadRepositoryStatusSummaries(requested)
        if (cancelled) return
        const next: StatusSummaries = new Map()
        // 后端按输入顺序返回且数量一致；仍按路径键兜底，顺序错位也不会张冠李戴。
        result.forEach((summary, index) => {
          const byOrder = requested[index]
          const key = byOrder && repositoryCacheKey(byOrder) === repositoryCacheKey(summary.path) ? repositoryCacheKey(byOrder) : repositoryCacheKey(summary.path)
          next.set(key, summary)
        })
        setSummaries(next)
        setError(null)
      } catch (reason) {
        if (cancelled) return
        // 保留上一份结果：一次失败不该让所有徽标闪没。
        setError(reason instanceof Error ? reason.message : String(reason))
      } finally {
        inFlight = false
        if (!cancelled) setLoading(false)
      }
    }
    void load()
    const timer = window.setInterval(() => void load(), STATUS_REFRESH_MS)
    const onFocus = () => void load()
    window.addEventListener('focus', onFocus)
    return () => {
      cancelled = true
      window.clearInterval(timer)
      window.removeEventListener('focus', onFocus)
    }
    // pathsKey 是 paths 的稳定身份；paths 数组本身每次渲染都是新引用。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pathsKey, refreshKey])

  return { summaries, loading, error }
}

export type FolderScan = { folder: string; repositories: ScannedRepository[]; loading: boolean; error: string | null }

function messageOf(reason: unknown) {
  return reason instanceof Error ? reason.message : String(reason)
}

/** 扫描一个文件夹里的仓库（深度 3）；结果按文件夹缓存，切回时立即显示旧结果再后台刷新。 */
export function useFolderRepositories(folder: string | null, refreshKey: number) {
  const cache = useRef(new Map<string, FolderScan>())
  const [scan, setScan] = useState<FolderScan | null>(null)

  useEffect(() => {
    if (!folder) {
      setScan(null)
      return
    }
    const key = repositoryCacheKey(folder)
    const cached = cache.current.get(key)
    setScan(cached ?? { folder, repositories: [], loading: true, error: null })
    let cancelled = false
    const commit = (next: FolderScan) => {
      cache.current.set(key, next)
      if (!cancelled) setScan(next)
    }
    const timer = window.setTimeout(async () => {
      if (cached) commit({ ...cached, loading: true })
      try {
        const repositories = await scanGitRepositories(folder, SCAN_DEPTH)
        commit({ folder, repositories, loading: false, error: null })
      } catch (reason) {
        commit({ folder, repositories: cached?.repositories ?? [], loading: false, error: messageOf(reason) })
      }
    }, SCAN_DEBOUNCE_MS)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [folder, refreshKey])

  return scan
}

/** 列表当前可见的仓库路径（给状态汇总用）：去重后最多 200 条。 */
export function useVisiblePaths(rows: { path: string }[]) {
  return useMemo(() => uniquePaths(rows.map((row) => row.path)), [rows.map((row) => row.path).join('\n')])
}

/** 手动刷新计数器：每次调用让依赖它的 effect 重新执行。 */
export function useRefreshTrigger() {
  const [tick, setTick] = useState(0)
  const refresh = useCallback(() => setTick((value) => value + 1), [])
  return { tick, refresh }
}
