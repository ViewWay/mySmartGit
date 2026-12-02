import type { RepositoryStatusSummary } from '@branchline/git-client'
import type { RecentRepository } from '../repository/repositoryPersistence'
import type { FavoriteRepository } from '../repository/repositorySwitcher'
import { repositoryCacheKey, sameRepositoryPath } from '../repository/repositoryPaths'

// 项目页的数据模型：纯函数、可单测，持久化全部走 localStorage（键名见下）。
// 文件夹 / 分组是用户自己维护的两张表；「最近」「置顶」复用仓库工作台已有的记录。

export const PROJECT_FOLDERS_KEY = 'branchline.projectFolders.v1'
export const REPOSITORY_GROUPS_KEY = 'branchline.repositoryGroups.v1'
export const PROJECTS_VIEW_KEY = 'branchline.projectsView.v1'
export const PROJECTS_SOURCE_KEY = 'branchline.projectsSource.v1'
export const PROJECTS_SELECTION_KEY = 'branchline.projectsSelection.v1'
export const MAX_PROJECT_FOLDERS = 12
export const MAX_REPOSITORY_GROUPS = 30
const MAX_GROUP_NAME_CHARS = 40

export type ProjectListView = 'list' | 'grid'
export type ProjectSource =
  | { kind: 'recent' }
  | { kind: 'pinned' }
  | { kind: 'folder'; path: string }
  | { kind: 'group'; name: string }

export type RepositoryGroup = { name: string; paths: string[] }

export type ProjectRow = {
  /** 稳定键：规范化路径，列表 / 选中 / 状态都按它对齐。 */
  key: string
  name: string
  path: string
  pinned: boolean
  current: boolean
  lastOpenedAt: number | null
  /** 由分组记录但尚未在「最近」里出现过的仓库：没有分支 / 时间信息。 */
  unvisited: boolean
}

export type ProjectBadge = { kind: 'changed' | 'ahead' | 'error'; label: string }

export function parseProjectFolders(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  const seen = new Set<string>()
  const result: string[] = []
  for (const item of value) {
    if (typeof item !== 'string' || !item.trim()) continue
    const path = item.trim()
    const key = repositoryCacheKey(path)
    if (seen.has(key)) continue
    seen.add(key)
    result.push(path)
    if (result.length >= MAX_PROJECT_FOLDERS) break
  }
  return result
}

export function parseRepositoryGroups(value: unknown): RepositoryGroup[] {
  if (!Array.isArray(value)) return []
  const result: RepositoryGroup[] = []
  for (const item of value) {
    if (!item || typeof item !== 'object' || typeof (item as RepositoryGroup).name !== 'string') continue
    const name = normalizeGroupName((item as RepositoryGroup).name)
    if (!name || result.some((group) => group.name.toLowerCase() === name.toLowerCase())) continue
    result.push({ name, paths: parseProjectFolders((item as RepositoryGroup).paths) })
    if (result.length >= MAX_REPOSITORY_GROUPS) break
  }
  return result
}

export function normalizeGroupName(name: string) {
  return name.trim().replace(/\s+/g, ' ').slice(0, MAX_GROUP_NAME_CHARS)
}

export function parseProjectListView(value: unknown): ProjectListView {
  return value === 'grid' ? 'grid' : 'list'
}

export function readStoredValue(key: string): unknown {
  try {
    const raw = window.localStorage.getItem(key)
    return raw === null ? null : JSON.parse(raw) as unknown
  } catch {
    return null
  }
}

export function writeStoredValue(key: string, value: unknown) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value))
  } catch {
    // 持久化尽力而为：隐私模式 / 配额满时静默
  }
}

export function removeStoredValue(key: string) {
  try {
    window.localStorage.removeItem(key)
  } catch {
    // 同上
  }
}

/** 文件夹显示名：最后一级目录；根目录（`/`、`C:\`）没有名字时原样显示。 */
export function folderDisplayName(path: string) {
  const trimmed = path.replace(/[\\/]+$/, '')
  const parts = trimmed.split(/[\\/]/)
  const last = parts[parts.length - 1]
  return last || trimmed || path
}

/**
 * 首次启动的默认文件夹：最近仓库里出现次数最多的父目录（至少两家）。
 * 用户手动维护过文件夹列表后不再推导。
 */
export function deriveDefaultFolder(recent: RecentRepository[]): string | null {
  const counts = new Map<string, { path: string; count: number }>()
  for (const repository of recent) {
    const parent = parentDirectory(repository.path)
    if (!parent) continue
    const key = repositoryCacheKey(parent)
    const entry = counts.get(key)
    if (entry) entry.count += 1
    else counts.set(key, { path: parent, count: 1 })
  }
  let best: { path: string; count: number } | null = null
  for (const entry of counts.values()) {
    if (entry.count < 2) continue
    if (!best || entry.count > best.count) best = entry
  }
  return best?.path ?? null
}

export function parentDirectory(path: string) {
  const trimmed = path.replace(/[\\/]+$/, '')
  const index = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'))
  // 根目录（`/x`）与 UNC 共享根（`\\server\share`）不当成候选文件夹。
  if (index <= 0) return null
  if (/^[\\/]{2}/.test(trimmed)) {
    const shareRoot = trimmed.slice(2).search(/[\\/]/)
    if (shareRoot === -1 || index <= shareRoot + 2) return null
  }
  return trimmed.slice(0, index) || null
}

export function sourceKey(source: ProjectSource) {
  switch (source.kind) {
    case 'recent': return 'recent'
    case 'pinned': return 'pinned'
    case 'folder': return `folder:${source.path}`
    case 'group': return `group:${source.name}`
  }
}

/** 把持久化的来源键还原；引用的文件夹 / 分组已被删除时返回 null，由调用方回退默认值。 */
export function parseSourceKey(key: string, folders: string[] = [], groups: RepositoryGroup[] = []): ProjectSource | null {
  if (key === 'recent' || key === 'pinned') return { kind: key }
  if (key.startsWith('folder:')) {
    const path = key.slice('folder:'.length)
    return folders.some((folder) => sameRepositoryPath(folder, path)) ? { kind: 'folder', path } : null
  }
  if (key.startsWith('group:')) {
    const name = key.slice('group:'.length)
    return groups.some((group) => group.name === name) ? { kind: 'group', name } : null
  }
  return null
}

export function defaultSource(folders: string[]): ProjectSource {
  return folders.length > 0 ? { kind: 'folder', path: folders[0] } : { kind: 'recent' }
}

export function rowsForSource(
  source: ProjectSource,
  context: {
    recent: RecentRepository[]
    favorites: FavoriteRepository[]
    groups: RepositoryGroup[]
    folderRepositories?: { name: string; path: string }[]
    currentPath: string | null
  },
): ProjectRow[] {
  const { recent, favorites, groups, folderRepositories = [], currentPath } = context
  const visited = new Map(recent.map((repository) => [repositoryCacheKey(repository.path), repository]))
  const build = (name: string, path: string): ProjectRow => {
    const key = repositoryCacheKey(path)
    const record = visited.get(key)
    return {
      key,
      name: record?.name || name || folderDisplayName(path),
      path: record?.path || path,
      pinned: favorites.some((favorite) => sameRepositoryPath(favorite.path, path)),
      current: sameRepositoryPath(currentPath, path),
      lastOpenedAt: record ? record.openedAt : null,
      unvisited: !record,
    }
  }
  let rows: ProjectRow[]
  switch (source.kind) {
    case 'recent':
      rows = recent.map((repository) => build(repository.name, repository.path))
      break
    case 'pinned':
      rows = favorites.map((favorite) => build(favorite.name, favorite.path))
      break
    case 'folder': {
      const scanned = folderRepositories.filter((repository) => isInsideDirectory(repository.path, source.path))
      rows = scanned.map((repository) => build(repository.name, repository.path))
      // 扫描还没回来时先用最近列表顶上，避免列表闪空。
      if (scanned.length === 0) rows = recent.filter((repository) => isInsideDirectory(repository.path, source.path)).map((repository) => build(repository.name, repository.path))
      break
    }
    case 'group': {
      const group = groups.find((entry) => entry.name === source.name)
      rows = (group?.paths ?? []).map((path) => build('', path))
      break
    }
  }
  const deduped = new Map<string, ProjectRow>()
  for (const row of rows) if (!deduped.has(row.key)) deduped.set(row.key, row)
  return [...deduped.values()].sort(source.kind === 'recent' ? compareByRecency : compareByName)
}

export function isInsideDirectory(path: string, directory: string) {
  const base = repositoryCacheKey(directory)
  const target = repositoryCacheKey(path)
  return target.startsWith(`${base}/`)
}

/** 「最近」按打开时间倒序，从未打开过的排最后；同时间按名字。 */
export function compareByRecency(left: ProjectRow, right: ProjectRow) {
  if (left.lastOpenedAt !== right.lastOpenedAt) {
    if (left.lastOpenedAt === null) return 1
    if (right.lastOpenedAt === null) return -1
    return right.lastOpenedAt - left.lastOpenedAt
  }
  return compareByName(left, right)
}

/** 文件夹 / 分组 / 置顶按名字排序（大小写不敏感），键做兜底保证顺序稳定便于键盘导航。 */
export function compareByName(left: ProjectRow, right: ProjectRow) {
  return left.name.localeCompare(right.name, undefined, { sensitivity: 'base' }) || left.key.localeCompare(right.key)
}

export function filterProjectRows(rows: ProjectRow[], query: string) {
  const trimmed = query.trim().toLowerCase()
  if (!trimmed) return rows
  const terms = trimmed.split(/\s+/)
  return rows.filter((row) => {
    const haystack = `${row.name}\n${row.path}`.toLowerCase()
    return terms.every((term) => haystack.includes(term))
  })
}

/** 徽标：有变更显示条数；否则领先上游显示 ↑n；失败显示 !；干净仓库不显示（与参考设计一致）。 */
export function projectBadge(summary: RepositoryStatusSummary | undefined): ProjectBadge | null {
  if (!summary) return null
  if (summary.error) return { kind: 'error', label: '!' }
  if (summary.changedFiles > 0) return { kind: 'changed', label: String(summary.changedFiles) }
  if ((summary.ahead ?? 0) > 0) return { kind: 'ahead', label: `↑${summary.ahead}` }
  return null
}

/** 徽标悬浮提示：分支、领先落后、变更数，一次说清。 */
export function projectBadgeTitle(summary: RepositoryStatusSummary | undefined, fallbackBranch: string) {
  if (!summary) return fallbackBranch
  if (summary.error) return summary.error
  const head = summary.branch || (summary.detachedHead ? `HEAD@${summary.detachedHead}` : '')
  const parts = [head]
  if (summary.ahead) parts.push(`↑${summary.ahead}`)
  if (summary.behind) parts.push(`↓${summary.behind}`)
  if (summary.changedFiles) parts.push(`${summary.changedFiles}`)
  return parts.filter(Boolean).join(' · ') || fallbackBranch
}

export function toggleRepositoryInGroup(groups: RepositoryGroup[], name: string, path: string): RepositoryGroup[] {
  return groups.map((group) => {
    if (group.name !== name) return group
    const exists = group.paths.some((item) => sameRepositoryPath(item, path))
    return {
      ...group,
      paths: exists ? group.paths.filter((item) => !sameRepositoryPath(item, path)) : [...group.paths, path],
    }
  })
}

export function createRepositoryGroup(groups: RepositoryGroup[], rawName: string): { groups: RepositoryGroup[]; name: string | null } {
  const name = normalizeGroupName(rawName)
  if (!name || groups.some((group) => group.name === name)) return { groups, name: null }
  return { groups: [...groups, { name, paths: [] }], name }
}

export function renameRepositoryGroup(groups: RepositoryGroup[], oldName: string, rawName: string): RepositoryGroup[] {
  const name = normalizeGroupName(rawName)
  if (!name || groups.some((group) => group.name === name)) return groups
  return groups.map((group) => (group.name === oldName ? { ...group, name } : group))
}

export function removeRepositoryGroup(groups: RepositoryGroup[], name: string) {
  return groups.filter((group) => group.name !== name)
}

/** 分组里已经不存在的仓库（被用户从最近列表移除且目录不在了）会在状态汇总里带 error，由行样式提示。 */
export function groupPathsSummary(groups: RepositoryGroup[]) {
  return groups.reduce((total, group) => total + group.paths.length, 0)
}
