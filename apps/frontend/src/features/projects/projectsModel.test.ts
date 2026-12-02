import { describe, expect, it } from 'vitest'
import type { RepositoryStatusSummary } from '@branchline/git-client'
import {
  compareByRecency,
  createRepositoryGroup,
  defaultSource,
  deriveDefaultFolder,
  filterProjectRows,
  folderDisplayName,
  normalizeGroupName,
  parentDirectory,
  parseProjectFolders,
  parseProjectListView,
  parseRepositoryGroups,
  parseSourceKey,
  projectBadge,
  projectBadgeTitle,
  removeRepositoryGroup,
  renameRepositoryGroup,
  rowsForSource,
  sourceKey,
  toggleRepositoryInGroup,
} from './projectsModel'

const recent = [
  { name: 'harness', path: '/Users/me/Projects/deepseek-harness', branch: 'main', openedAt: 30 },
  { name: 'tokenizers', path: '/Users/me/Projects/tokenizers', branch: 'main', openedAt: 20 },
  { name: 'openimeter', path: '/Users/me/Projects/IoT/openimeter', branch: 'dev', openedAt: 10 },
  { name: 'firmware', path: '/Users/me/firmware/bootloader', branch: 'main', openedAt: 5 },
]

function summary(path: string, overrides: Partial<RepositoryStatusSummary> = {}): RepositoryStatusSummary {
  return {
    path,
    name: path.split('/').pop() ?? path,
    branch: 'main',
    detachedHead: '',
    upstream: 'origin/main',
    ahead: 0,
    behind: 0,
    changedFiles: 0,
    error: null,
    ...overrides,
  }
}

describe('projects model: persistence parsing', () => {
  it('parses folders, drops blanks and path aliases, and caps the list', () => {
    expect(parseProjectFolders(null)).toEqual([])
    expect(parseProjectFolders(['/a', ' ', '/a/', '/b', 3, '/c'])).toEqual(['/a', '/b', '/c'])
    expect(parseProjectFolders(Array.from({ length: 20 }, (_, index) => `/f${index}`))).toHaveLength(12)
  })

  it('parses groups with normalized unique names', () => {
    expect(parseRepositoryGroups('nope')).toEqual([])
    expect(parseRepositoryGroups([
      { name: '  Work   repo  ', paths: ['/a', '/a'] },
      { name: 'work repo', paths: [] },
      { name: '', paths: [] },
      { paths: [] },
      null,
    ])).toEqual([{ name: 'Work repo', paths: ['/a'] }])
    expect(normalizeGroupName('x'.repeat(60))).toHaveLength(40)
  })

  it('parses view and source keys', () => {
    expect(parseProjectListView('grid')).toBe('grid')
    expect(parseProjectListView('tiles')).toBe('list')
    expect(sourceKey({ kind: 'recent' })).toBe('recent')
    expect(sourceKey({ kind: 'folder', path: '/a/b' })).toBe('folder:/a/b')
    expect(parseSourceKey('folder:/a/b/', ['/a/B'])).toEqual({ kind: 'folder', path: '/a/b/' })
    expect(parseSourceKey('folder:/gone', ['/a/B'])).toBeNull()
    expect(parseSourceKey('group:Work', [], [{ name: 'Work', paths: [] }])).toEqual({ kind: 'group', name: 'Work' })
    expect(parseSourceKey('group:Gone', [], [{ name: 'Work', paths: [] }])).toBeNull()
    expect(parseSourceKey('pinned')).toEqual({ kind: 'pinned' })
    expect(parseSourceKey('nonsense')).toBeNull()
    expect(defaultSource(['/a'])).toEqual({ kind: 'folder', path: '/a' })
    expect(defaultSource([])).toEqual({ kind: 'recent' })
  })
})

describe('projects model: default folder', () => {
  it('picks the parent shared by the most recent repositories and ignores singletons', () => {
    expect(deriveDefaultFolder(recent)).toBe('/Users/me/Projects')
    expect(deriveDefaultFolder([recent[3]])).toBeNull()
    expect(deriveDefaultFolder([])).toBeNull()
  })

  it('handles drive roots and UNC-style parents without proposing the root', () => {
    expect(parentDirectory('/repo')).toBeNull()
    expect(parentDirectory('/Users/me/Projects/app/')).toBe('/Users/me/Projects')
    expect(parentDirectory('\\\\server\\share')).toBeNull()
    expect(parentDirectory('C:\\code\\App')).toBe('C:\\code')
    expect(folderDisplayName('/Users/me/Projects/')).toBe('Projects')
    expect(folderDisplayName('/')).toBe('/')
    expect(folderDisplayName('C:\\')).toBe('C:')
  })
})

describe('projects model: rows per source', () => {
  const favorites = [{ name: 'harness', path: '/Users/me/Projects/deepseek-harness/' }]
  const groups = [{ name: 'Work', paths: ['/Users/me/Projects/tokenizers', '/srv/legacy/tool'] }]

  it('lists recent repositories by recency and marks pinned/current rows', () => {
    const rows = rowsForSource({ kind: 'recent' }, { recent, favorites, groups, currentPath: '/users/me/projects/tokenizers' })
    expect(rows.map((row) => row.name)).toEqual(['harness', 'tokenizers', 'openimeter', 'firmware'])
    expect(rows[0]).toMatchObject({ pinned: true, current: false, lastOpenedAt: 30, unvisited: false })
    expect(rows[1]).toMatchObject({ pinned: false, current: true })
  })

  it('lists folder repositories alphabetically, nested only, with a recent-list fallback before the scan returns', () => {
    const scanned = [{ name: 'zzz', path: '/Users/me/Projects/zzz' }, { name: 'outside', path: '/Users/me/Projects-IoT/x' }, { name: 'harness', path: '/Users/me/Projects/deepseek-harness' }]
    const rows = rowsForSource({ kind: 'folder', path: '/Users/me/Projects/' }, { recent, favorites, groups, folderRepositories: scanned, currentPath: null })
    expect(rows.map((row) => row.name)).toEqual(['harness', 'zzz'])
    const fallback = rowsForSource({ kind: 'folder', path: '/Users/me/Projects' }, { recent, favorites, groups, currentPath: null })
    expect(fallback.map((row) => row.name)).toEqual(['harness', 'openimeter', 'tokenizers'])
    expect(rowsForSource({ kind: 'folder', path: '/Users/me/Projects' }, { recent, favorites, groups, folderRepositories: [], currentPath: null }).map((row) => row.unvisited)).toEqual([false, false, false])
  })

  it('lists group members, synthesizing names for repositories never opened', () => {
    const rows = rowsForSource({ kind: 'group', name: 'Work' }, { recent, favorites, groups, currentPath: null })
    expect(rows.map((row) => row.name)).toEqual(['tokenizers', 'tool'])
    expect(rows[1]).toMatchObject({ unvisited: true, lastOpenedAt: null, pinned: false })
    expect(rowsForSource({ kind: 'pinned' }, { recent, favorites, groups, currentPath: null }).map((row) => row.name)).toEqual(['harness'])
  })

  it('filters by name and path with multiple terms', () => {
    const rows = rowsForSource({ kind: 'recent' }, { recent, favorites, groups, currentPath: null })
    expect(filterProjectRows(rows, '  ').length).toBe(4)
    expect(filterProjectRows(rows, 'HARNESS').map((row) => row.name)).toEqual(['harness'])
    expect(filterProjectRows(rows, 'projects tok').map((row) => row.name)).toEqual(['tokenizers'])
    expect(filterProjectRows(rows, 'nothing')).toEqual([])
  })

  it('sorts unknown recency last', () => {
    const rows = [
      { key: 'b', name: 'B', path: '/b', pinned: false, current: false, lastOpenedAt: null, unvisited: true },
      { key: 'a', name: 'A', path: '/a', pinned: false, current: false, lastOpenedAt: 1, unvisited: false },
    ]
    expect([...rows].sort(compareByRecency).map((row) => row.name)).toEqual(['A', 'B'])
  })
})

describe('projects model: badges', () => {
  it('prefers changed files, then ahead count, and stays silent for clean repositories', () => {
    expect(projectBadge(undefined)).toBeNull()
    expect(projectBadge(summary('/a'))).toBeNull()
    expect(projectBadge(summary('/a', { ahead: 3 }))).toEqual({ kind: 'ahead', label: '↑3' })
    expect(projectBadge(summary('/a', { ahead: 3, changedFiles: 16 }))).toEqual({ kind: 'changed', label: '16' })
    expect(projectBadge(summary('/a', { error: 'not a repository' }))).toEqual({ kind: 'error', label: '!' })
  })

  it('builds a tooltip from branch, tracking and change counts', () => {
    expect(projectBadgeTitle(undefined, 'main')).toBe('main')
    expect(projectBadgeTitle(summary('/a', { ahead: 2, behind: 1, changedFiles: 4 }), 'x')).toBe('main · ↑2 · ↓1 · 4')
    expect(projectBadgeTitle(summary('/a', { branch: '', detachedHead: 'abc1234' }), 'x')).toBe('HEAD@abc1234')
    expect(projectBadgeTitle(summary('/a', { error: 'missing' }), 'x')).toBe('missing')
  })
})

describe('projects model: groups', () => {
  it('creates, renames, toggles members and removes groups with normalized names', () => {
    const created = createRepositoryGroup([], ' Work ')
    expect(created.name).toBe('Work')
    expect(createRepositoryGroup(created.groups, 'Work').name).toBeNull()
    expect(createRepositoryGroup(created.groups, '   ').name).toBeNull()
    const withMember = toggleRepositoryInGroup(created.groups, 'Work', '/a')
    expect(toggleRepositoryInGroup(withMember, 'Work', '/A/')).toEqual(created.groups)
    expect(toggleRepositoryInGroup(withMember, 'Other', '/a')).toEqual(withMember)
    const renamed = renameRepositoryGroup(withMember, 'Work', 'Clients')
    expect(renamed[0].name).toBe('Clients')
    expect(renameRepositoryGroup(renamed, 'Clients', ' Clients ')).toEqual(renamed)
    expect(removeRepositoryGroup(renamed, 'Clients')).toEqual([])
  })
})
