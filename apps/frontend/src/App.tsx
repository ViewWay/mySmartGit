import { lazy, Suspense, useCallback, useDeferredValue, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { abortRepositoryOperation, applyRepositoryStash, cancelRepositoryFetch, cancelRepositoryHistoryStream, cherryPickRepositoryCommit, continueRepositoryOperation, createRepositoryBranch, createRepositoryStash, createRepositoryTag, deleteBranchPrefix, deleteRepositoryBranch, discardRepositoryFiles, dropRepositoryStash, isTauriRuntime, loadFileCommitDiff, loadImageFileDiff, loadGitUserConfig, loadRepository, loadRepositoryHistoryNextPage, loadRepositoryCommitFiles, loadRepositoryCommitStats, loadRepositoryFileDiff, loadRepositoryStashFileDiff, loadRepositoryStashFiles, mergeRepositoryReference, openRevisionFileExternally, previewBranchPrefix, pullRepositoryBranch, pushRepository, pushRepositoryWithLease, rebaseRepositoryOnto, resetRepositoryToCommit, revertRepositoryCommit, skipRepositoryOperation, stageRepositoryFiles, startRepositoryHistoryStream, switchRepositoryBranch, undoLastCommit, type RepositoryCommitStats, type RepositoryFile, type RepositorySnapshot } from './repository'
import { ContextMenu } from './components/ContextMenu'
import { Button } from './components/Button'
import { CompactSelect } from './components/CompactSelect'
import { useConfirmDialog } from './components/ConfirmDialog'
import { useRepositoryWorkspace, type RecentRepository, type RepositoryParent } from './features/repository/useRepositoryWorkspace'
import { ForcePushDialog } from './features/repository/ForcePushDialog'
import { StagingPage } from './features/staging/StagingPage'
import { HistoryDrawer } from './features/history/HistoryDrawer'
import { DiffFileList } from './features/diff/DiffFileList'
import { DiffPanel } from './features/diff/DiffPanel'
import { ComparePanel } from './features/compare/ComparePanel'
import { CreateBranchDialog } from './features/branch/CreateBranchDialog'
import { GitConfigDialog } from './features/settings/GitConfigDialog'
import { CommandLogPanel } from './features/settings/CommandLogPanel'
import { MergeQueuePanel } from './features/merge/MergeQueuePanel'
import { RepositoryStructurePanel, type StructureView } from './features/repository/RepositoryStructurePanel'
import { RemotePanel } from './features/remote/RemotePanel'
import { RepositoryStructureTree } from './features/repository/RepositoryStructureTree'
import { ProjectsPage } from './features/projects/ProjectsPage'
import type { FavoriteRepository } from './features/repository/repositorySwitcher'
import { RepositoryQuickSwitcher } from './features/repository/RepositoryQuickSwitcher'
import { resolveRepositoryStructureSelection, type RepositoryStructureSelection } from './features/repository/repositoryTree'
import { isRepositoryDescendant, sameRepositoryPath } from './features/repository/repositoryPaths'
import { StashPage } from './features/stash/StashPage'
import { RecoveryPage } from './features/recovery/RecoveryPage'
import { CommitTreeBrowser } from './features/tree/CommitTreeBrowser'
import { SearchPage } from './features/search/SearchPage'
import { SequenceEditor } from './features/history-edit/SequenceEditor'
import { LfsPanel } from './features/lfs/LfsPanel'
import { GitflowPanel } from './features/flow/GitflowPanel'
import { CredentialsPanel } from './features/credentials/CredentialsPanel'
import { HostingPanel } from './features/hosting/HostingPanel'
import { TerminalPanel } from './features/terminal/TerminalPanel'
import { PreferencesDialog, type PreferencesPage } from './features/preferences/PreferencesDialog'
import { SHORTCUT_ENTRIES } from './features/preferences/shortcuts'
import { useI18n } from './i18n'
import { buildMenuLabels, menuActionHandlers, menuRecentIndex } from './menu/menuBridge'
import { useNativeMenu, type NativeMenuState } from './menu/useNativeMenu'
import { getPreferences, setPreference, usePreferences, type ThemePreference } from './preferences'
import { RebaseDialog } from './features/operation/RebaseDialog'
import { CherryPickDialog } from './features/operation/CherryPickDialog'
import { buildCommitGraphLayout, lanePosition, type CommitGraphRow } from './features/graph/commitGraphLayout'
import { captureCommitAnchor, resolveCommitSelection, restoreCommitAnchor, type CommitViewportAnchor } from './features/history/historyRefresh'
import { trackedRemoteReference, visibleCommitReferences, type BranchTrackingMap } from './features/history/historyReferences'
import { matchingCommitIds, nextSearchMatch, retainUnchangedSearchSummary, visibleHistoryCommits, type HistorySearchMode, type HistorySearchSummary } from './features/history/historySearch'
import { createWorkingTreeCommit, resolveWorkingTreeParent, WORKING_TREE_COMMIT_ID } from './features/history/workingTreeCommit'
import { HISTORY_PAGE_SIZE, HISTORY_PREFETCH_ROWS } from './features/history/historyDepth'
import { formatLocalDateTime } from './dateTime'
import { isBooleanRecord, usePersistentState } from './persistentState'
import { DEFAULT_HISTORY_VISIBLE_COLUMNS, isHistoryVisibleColumns, type HistoryVisibleColumns } from './features/history/historyColumns'
import { committerInitials, committerName, isHistoryCommitVisibleOnSelectedBranches, matchesCommitterFilter, reachableHistoryCommitIds, toggleFilterValue, unloadedHistoryBranches } from './features/history/historyFilters'
import { acquireOperationLock, releaseOperationLock } from './features/operation/operationLock'
import { useReviewThreads } from './features/review/useReviewThreads'
import {
  Archive,
  AlertTriangle,
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  Box,
  Check,
  ChevronDown,
  ChevronRight,
  ChevronsDown,
  CircleDot,
  Clock3,
  Cloud,
  CloudDownload,
  Copy,
  CornerDownLeft,
  Download,
  Ellipsis,
  FileDiff,
  FileText,
  FolderGit2,
  FolderOpen,
  GitBranch,
  GitBranchPlus,
  GitCommitHorizontal,
  GitCompareArrows,
  GitFork,
  GitMerge,
  GitPullRequest,
  History,
  KeyRound,
  List,
  ListFilter,
  ListTodo,
  MoreHorizontal,
  PanelRightOpen,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  RefreshCw,
  RotateCcw,
  Rows3,
  Search,
  FolderTree,
  Settings2,
  SlidersHorizontal,
  SquareTerminal,
  Tag,
  TerminalSquare,
  Undo2,
  Trash2,
  X,
} from 'lucide-react'

// macOS 的红绿灯由系统 Overlay 标题栏渲染，侧栏/标题栏要为它预留左侧空间。
const isMacPlatform = typeof navigator !== 'undefined' && /Mac/i.test(navigator.userAgent)

type Commit = {
  id: string
  fullHash?: string
  lane: number
  color: string
  title: string
  message?: string
  author: string
  email?: string
  committer?: string
  committerEmail?: string
  authorTime?: string
  commitTime?: string
  avatar: string
  time: string
  branches?: string[]
  status?: 'ahead' | 'merge' | 'local' | 'stash' | 'working'
  parent?: string
  parents?: string[]
  files: number
  additions: number
  deletions: number
}

type WorkspaceView = 'history' | 'changes' | 'stash' | 'recovery' | 'search' | 'tree' | 'compare' | 'merge' | 'operation' | 'remotes' | 'lfs' | 'gitflow' | 'credentials' | 'hosting' | 'terminal' | StructureView
type TimeFilter = 'all' | 'day' | 'week' | 'month'
type SearchNavigationAction = { sequence: number; direction: 1 | -1 }
type SearchSummary = HistorySearchSummary
type HistoryTarget = { path: string; tab: 'history' | 'blame' | 'line'; line?: number; revision?: string }
type ActiveOperation = { key: 'fetch' | 'pull' | 'push' | 'commit' | 'stash' | 'revert' | 'cherry-pick' | 'merge' | 'history'; label: string; detail: string }

// 流式历史只能尾部追加：快照里的前 N 条 + 流会话续取的更早提交，按 fullHash 去重，
// 保持“整列是全量 log 序列的前缀”，提交图谱的跨页 lane 才不会被重排。
function mergeHistoryStreamCommits(base: Commit[], extra: Commit[]) {
  if (!extra.length) return base
  const known = new Set(base.map((commit) => commit.fullHash ?? commit.id))
  return [...base, ...extra.filter((commit) => !known.has(commit.fullHash ?? commit.id))]
}

const nextThemePreference: Record<ThemePreference, ThemePreference> = { light: 'dark', dark: 'system', system: 'light' }

const subscribePrefersDark = (listener: () => void) => {
  const media = window.matchMedia('(prefers-color-scheme: dark)')
  media.addEventListener('change', listener)
  return () => media.removeEventListener('change', listener)
}
const prefersDarkSnapshot = () => window.matchMedia('(prefers-color-scheme: dark)').matches

const isSidebarWidth = (value: unknown): value is number => typeof value === 'number' && value >= 200 && value <= 360
const isInspectorWidth = (value: unknown): value is number => typeof value === 'number' && value >= 300 && value <= 520
const isDetailsHeight = (value: unknown): value is number => typeof value === 'number' && value >= 230 && value <= 560
const isFileMode = (value: unknown): value is 'list' | 'tree' => value === 'list' || value === 'tree'
const isDetailsTab = (value: unknown): value is 'diff' | 'tree' => value === 'diff' || value === 'tree'
const isSidebarGroups = (value: unknown): value is { stash: boolean; tags: boolean } =>
  typeof value === 'object' && value !== null && 'stash' in value && 'tags' in value &&
  typeof (value as { stash: unknown }).stash === 'boolean' && typeof (value as { tags: unknown }).tags === 'boolean'

const OperationPanel = lazy(async () => ({ default: (await import('./features/operation/OperationPanel')).OperationPanel }))

function AppMark({ className }: { className?: string }) {
  return <img className={className} src="/app-icon.svg" alt="" aria-hidden="true"/>
}

const emptyCommit: Omit<Commit, 'title'> = {
  id: '—', lane: 0, color: '#70d9d2', author: 'Git', avatar: 'GT', time: '—', files: 0, additions: 0, deletions: 0,
}

function formatCommitClipboard(commit: Commit, t: (key: string, params?: Record<string, string | number>) => string) {
  const metadata = [
    t('history.clipboard.hash', { hash: commit.fullHash ?? commit.id }),
    t('history.clipboard.parent', { parents: commit.parents?.join(', ') || commit.parent || '—' }),
    t('history.clipboard.author', { author: `${commit.author}${commit.email ? ` <${commit.email}>` : ''}` }),
    t('history.clipboard.committer', { committer: `${commit.committer ?? commit.author}${commit.committerEmail ? ` <${commit.committerEmail}>` : ''}` }),
    t('history.clipboard.date', { date: formatLocalDateTime(commit.commitTime ?? commit.time) }),
  ].filter(Boolean).join('\n')
  return `${metadata}\n\n${commit.message ?? commit.title}`
}

function commitTimestamp(commit: Commit) {
  const value = commit.commitTime ?? commit.authorTime ?? commit.time
  const parsed = Date.parse(value)
  if (!Number.isNaN(parsed)) return parsed
  const now = new Date()
  if (value === '刚刚') return now.getTime() // i18n-allow 后端相对时间解析
  const minutes = value.match(/(\d+)\s*分钟前/) // i18n-allow 后端相对时间解析
  if (minutes) return now.getTime() - Number(minutes[1]) * 60_000
  const today = value.match(/今天\s*(\d{1,2}):(\d{2})/) // i18n-allow 后端相对时间解析
  if (today) return new Date(now.getFullYear(), now.getMonth(), now.getDate(), Number(today[1]), Number(today[2])).getTime()
  const yesterday = value.match(/昨天\s*(\d{1,2}):(\d{2})/) // i18n-allow 后端相对时间解析
  if (yesterday) return new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1, Number(yesterday[1]), Number(yesterday[2])).getTime()
  const monthDay = value.match(/(\d{1,2})月(\d{1,2})日/) // i18n-allow 后端相对时间解析
  if (monthDay) return new Date(now.getFullYear(), Number(monthDay[1]) - 1, Number(monthDay[2])).getTime()
  return null
}

function formatCommitListTime(commit: Commit) {
  const timestamp = commitTimestamp(commit)
  if (timestamp === null) return commit.time
  const value = new Date(timestamp)
  const pad = (part: number) => String(part).padStart(2, '0')
  const date = `${pad(value.getMonth() + 1)}-${pad(value.getDate())}`
  const time = `${pad(value.getHours())}:${pad(value.getMinutes())}`
  return value.getFullYear() === new Date().getFullYear() ? `${date} ${time}` : `${value.getFullYear()}-${date} ${time}`
}

function BranchList({ branches, remoteBranches = [], branchTracking = {}, currentBranch, onCreateBranch, onDeletePrefix, onJumpBranch, onSwitchBranch, onPullBranch, onMergeBranch, onDeleteBranch, onCopyBranch }: { branches: string[]; remoteBranches?: string[]; branchTracking?: Record<string, { upstream?: string; ahead: number; behind: number }>; currentBranch?: string; onCreateBranch: (prefix?: string) => void; onDeletePrefix: (prefix: string) => void; onJumpBranch: (branch: string) => void; onSwitchBranch: (branch: string) => void; onPullBranch: (branch: string) => void; onMergeBranch: (branch: string) => void; onDeleteBranch: (branch: string) => void; onCopyBranch: (branch: string) => void }) {
  const { t } = useI18n()
  const [contextBranch, setContextBranch] = useState<{ branch: string; x: number; y: number } | null>(null)
  const openContextMenu = (event: React.MouseEvent, branch: string) => {
    event.preventDefault()
    event.stopPropagation()
    setContextBranch({ branch, x: event.clientX, y: event.clientY })
  }
  const remoteBranchSet = new Set(remoteBranches)
  const incomingBadge = (branch: string) => {
    const count = branchTracking[branch]?.behind ?? 0
    return count > 0 ? <span className="branch-sync" title={t('repository.branch.unpulledTitle', { branch, count })} aria-label={t('repository.branch.unpulledCount', { count })}>↓{count}</span> : null
  }
  const localBranches = branches.filter((branch) => !remoteBranchSet.has(branch))
  // 本地分支排前、远程-only 分支随后，组内按名称排序，保持平铺列表可扫读。
  const ordered = [...localBranches, ...remoteBranches]
  const contextPrefix = contextBranch && contextBranch.branch.includes('/')
    ? contextBranch.branch.split('/')[0]
    : null
  return <div className="nav-section branch-list">
    <div className="section-title"><span>{t('repository.branch.title')}</span><span className="section-count">{ordered.length}</span><button className="section-add" onClick={() => onCreateBranch()} title={t('repository.branch.create')} aria-label={t('repository.branch.create')}><Plus size={14}/></button></div>
    <div className="branch-list-rows">
      {ordered.map((branch) => {
        const remoteOnly = remoteBranchSet.has(branch)
        const current = branch === currentBranch
        return <button className={`branch-row ${current ? 'current' : ''}`} key={branch} aria-current={current || undefined} onClick={() => onJumpBranch(branch)} onDoubleClick={() => onSwitchBranch(branch)} onContextMenu={(event) => openContextMenu(event, branch)} title={branch}>
          {remoteOnly ? <Cloud size={15}/> : <GitBranch size={15}/>}
          <span className="branch-row-name">{branch}</span>
          {incomingBadge(branch)}
          {current && <Check size={13} className="branch-row-check"/>}
        </button>
      })}
    </div>
    {contextBranch && <ContextMenu x={contextBranch.x} y={contextBranch.y} onClose={() => setContextBranch(null)}>
      <div className="context-menu-title"><GitBranch size={13}/><span>{contextBranch.branch}</span></div>
      <button onClick={() => { onPullBranch(contextBranch.branch); setContextBranch(null) }}><RefreshCw size={14}/><span>{t('repository.branch.pull')}</span></button>
      <button onClick={() => { onMergeBranch(contextBranch.branch); setContextBranch(null) }} disabled={contextBranch.branch === currentBranch}><GitMerge size={14}/><span>{t('repository.branch.mergeInto', { branch: currentBranch ?? t('repository.branch.current') })}</span></button>
      <div className="context-menu-separator"/>
      {contextPrefix && <button onClick={() => { onCreateBranch(contextPrefix); setContextBranch(null) }}><Plus size={14}/><span>{t('repository.branch.createInGroup')}</span></button>}
      <button onClick={() => { onCopyBranch(contextBranch.branch); setContextBranch(null) }}><Copy size={14}/><span>{t('repository.branch.copyName')}</span></button>
      {contextPrefix && <div className="context-menu-separator"/>}
      {contextPrefix && <Button variant="danger" onClick={() => { onDeletePrefix(contextPrefix); setContextBranch(null) }}><Trash2 size={14}/><span>{t('repository.branch.deleteGroup')}</span></Button>}
      {!contextPrefix && <Button variant="danger" onClick={() => { onDeleteBranch(contextBranch.branch); setContextBranch(null) }} disabled={contextBranch.branch === currentBranch}><Trash2 size={14}/><span>{t('repository.branch.delete')}</span></Button>}
    </ContextMenu>}
  </div>
}

type SidebarProps = {
  repository: RepositorySnapshot | null
  structureRepository: RepositorySnapshot | null
  openingRepository: boolean
  structureSelection: RepositoryStructureSelection
  onOpenRepository: () => void
  onOpenRepositoryPath: (path: string) => void
  onOpenSubmodulePath: (path: string) => void
  onCreateBranch: (prefix?: string) => void
  onDeleteBranchPrefix: (prefix: string) => void
  onJumpBranch: (branch: string) => void
  onSwitchBranch: (branch: string) => void
  onPullBranch: (branch: string) => void
  onMergeBranch: (branch: string) => void
  onDeleteBranch: (branch: string) => void
  onCopyBranch: (branch: string) => void
  onSelectView: (view: WorkspaceView) => void
  onSelectStructure: (selection: RepositoryStructureSelection) => void
  onToggle: () => void
  sidebarGroups: { stash: boolean; tags: boolean }
  onToggleGroup: (key: 'stash' | 'tags') => void
  onSelectStash: (reference: string) => void
  workspaceView: WorkspaceView
  onOpenMore: (anchor: { x: number; y: number }) => void
}

const SIDEBAR_TOOLS: Array<{ view: WorkspaceView; icon: typeof FileDiff; key: string }> = [
  { view: 'history', icon: GitCommitHorizontal, key: 'tab.history' },
  { view: 'changes', icon: FileDiff, key: 'tab.changes' },
  { view: 'search', icon: Search, key: 'tab.search' },
  { view: 'tree', icon: FolderTree, key: 'tab.tree' },
  { view: 'compare', icon: GitCompareArrows, key: 'tab.compare' },
  { view: 'recovery', icon: History, key: 'tab.recovery' },
]

function Sidebar({ repository, structureRepository, openingRepository, structureSelection, onOpenRepository, onOpenRepositoryPath, onOpenSubmodulePath, onCreateBranch, onDeleteBranchPrefix, onJumpBranch, onSwitchBranch, onPullBranch, onMergeBranch, onDeleteBranch, onCopyBranch, onSelectView, onSelectStructure, onToggle, sidebarGroups, onToggleGroup, onSelectStash, workspaceView, onOpenMore }: SidebarProps) {
  const { t } = useI18n()
  return <aside className="sidebar">
    <div className={`sidebar-titlebar ${isMacPlatform ? 'mac-lights' : ''}`} data-tauri-drag-region>
      <span className="lights-pad" aria-hidden="true"/>
      <Button variant="icon" className="sidebar-toggle" onClick={onToggle} title={t('common.collapseSidebar')} aria-label={t('common.collapseSidebar')}><PanelLeftClose size={16}/></Button>
    </div>
    <nav>{repository ? <>
      <BranchList branches={repository.branches} remoteBranches={repository.remoteBranches} branchTracking={repository.branchTracking} currentBranch={repository.branch} onCreateBranch={onCreateBranch} onDeletePrefix={onDeleteBranchPrefix} onJumpBranch={onJumpBranch} onSwitchBranch={onSwitchBranch} onPullBranch={onPullBranch} onMergeBranch={onMergeBranch} onDeleteBranch={onDeleteBranch} onCopyBranch={onCopyBranch}/>
      <RepositoryStructureTree repository={structureRepository ?? repository} activePath={repository.path} selection={structureSelection} onSelect={onSelectStructure} onOpenPath={(path, kind) => { if (kind === 'submodule') onOpenSubmodulePath(path); else onOpenRepositoryPath(path) }}/>
      <div className={`nav-group ${sidebarGroups.stash ? 'open' : ''}`}>
        <button className="nav-group-head" aria-expanded={sidebarGroups.stash} onClick={() => onToggleGroup('stash')}><ChevronDown size={12} className="nav-group-chev"/><span>{t('nav.groupStash')}</span><span className="nav-badge muted">{repository.stashes.length}</span></button>
        {sidebarGroups.stash && <div className="nav-group-body">
          {repository.stashes.length === 0 && <div className="nav-group-empty">{t('stash.empty')}</div>}
          {repository.stashes.map((stash) => <button key={stash.reference} className="nav-row nav-row-compact" onClick={() => onSelectStash(stash.reference)} title={`${stash.message} · ${stash.reference} · ${formatLocalDateTime(stash.time)}`}><Archive size={14}/><span>{stash.message}</span></button>)}
        </div>}
      </div>
      <div className={`nav-group ${sidebarGroups.tags ? 'open' : ''}`}>
        <button className="nav-group-head" aria-expanded={sidebarGroups.tags} onClick={() => onToggleGroup('tags')}><ChevronDown size={12} className="nav-group-chev"/><span>{t('nav.groupTags')}</span><span className="nav-badge muted">{repository.tags.length}</span></button>
        {sidebarGroups.tags && <div className="nav-group-body">
          {repository.tags.length === 0 && <div className="nav-group-empty">{t('nav.tagsEmpty')}</div>}
          {repository.tags.map((tag) => <button key={tag} className="nav-row nav-row-compact" onClick={() => onSelectView('tags')} title={tag}><Tag size={14}/><span>{tag}</span></button>)}
        </div>}
      </div>
      <div className="sidebar-tools">
        <div className="sidebar-tools-head">{t('nav.groupTools')}</div>
        {repository.operation && <button className={`tool-row ${workspaceView === 'operation' ? 'active' : ''}`} onClick={() => onSelectView('operation')} title={t('tab.operationTitle')}><CircleDot size={16}/><span className="tool-row-label">{t('tab.operationTitle')}</span><span className="tool-badge warn">{repository.operation.conflicts.length || repository.operation.currentStep || '!'}</span></button>}
        {SIDEBAR_TOOLS.map(({ view, icon: Icon, key }) => <button className={`tool-row ${workspaceView === view ? 'active' : ''}`} key={view} onClick={() => onSelectView(view)} title={t(`${key}Title`)}>
          <Icon size={16}/>
          <span className="tool-row-label">{t(key)}</span>
          {view === 'changes' && repository.files.length > 0 && <span className="tool-badge">{repository.files.length}</span>}
        </button>)}
        <button className="tool-row" onClick={(event) => { const rect = event.currentTarget.getBoundingClientRect(); onOpenMore({ x: rect.right + 6, y: rect.top }) }} aria-haspopup="menu" title={t('nav.more')}><Ellipsis size={16}/><span className="tool-row-label">{t('nav.more')}</span></button>
      </div>
    </> : <div className="sidebar-empty-state"><FolderOpen size={24}/><strong>{t('sidebar.emptyTitle')}</strong><span>{t('sidebar.emptyHint')}</span><button onClick={onOpenRepository} disabled={openingRepository}>{openingRepository ? t('sidebar.opening') : t('sidebar.open')}</button></div>}</nav>
  </aside>
}

function GraphLine({ commit, row, laneCount, graphWidth, rowHeight }: { commit: Commit; row: CommitGraphRow; laneCount: number; graphWidth: number; rowHeight: number }) {
  const { t } = useI18n()
  const x = lanePosition(row.lane, laneCount, graphWidth)
  const isStash = commit.status === 'stash'
  const isWorking = commit.status === 'working'
  const isMerge = !isStash && !isWorking && (row.parentCount > 1 || commit.status === 'merge')
  const title = isWorking ? t('history.graph.working') : isStash ? t('history.graph.stash', { id: commit.id }) : isMerge ? t('history.graph.merge', { id: commit.id, count: row.parentCount }) : row.parentCount === 0 ? t('history.graph.terminal', { id: commit.id }) : t('history.graph.commit', { id: commit.id, lane: row.lane + 1 })
  return <span className="graph-cell" title={title} data-lane={row.lane} data-parent-count={row.parentCount}>
    <svg className="graph-segments" width={graphWidth} height={rowHeight} viewBox={`0 0 ${graphWidth} ${rowHeight}`} aria-hidden="true">
      {row.segments.map((segment) => <path key={segment.id} className={`graph-segment ${segment.kind}`} d={segment.path} stroke={segment.color}/>) }
    </svg>
    <span className={`commit-dot ${isMerge ? 'merge' : ''} ${isStash ? 'stash' : ''} ${isWorking ? 'working' : ''} ${row.parentCount === 0 ? 'terminal' : ''}`} style={{ left: x, borderColor: row.color, color: row.color, background: isMerge || isStash || isWorking ? 'transparent' : row.color }}/>
  </span>
}

const COMMIT_ROW_HEIGHT = 30
// 泳道几何与 commitGraphLayout 的 lanePosition（padding 18 / gap 18）保持一致。
const graphWidthFor = (laneCount: number) => Math.max(44, laneCount * 18 + 20)

function CommitList({ commits, selected, onSelect, query, searchMode, searchAction, onSearchSummaryChange, branchFilter, timeFilter, committerFilter, visibleColumns, currentBranch, remoteBranches, branchTracking, tags, stashReferences, inspectorCollapsed, onToggleInspector, onMergeCommit, onCherryPickCommit, onResetCommit, onRevertCommit, onRebaseCommit, onTagCommit, onCompareCommit, onCopyCommit, onApplyStash, onPopStash, onDropStash, historyStream, onLoadMoreHistory }: { commits: Commit[]; selected: string; onSelect: (id: string) => void; query: string; searchMode: HistorySearchMode; searchAction: SearchNavigationAction; onSearchSummaryChange: (summary: SearchSummary) => void; branchFilter: string[]; timeFilter: TimeFilter; committerFilter: string[]; visibleColumns: HistoryVisibleColumns; currentBranch: string; remoteBranches: string[]; branchTracking: BranchTrackingMap; tags: string[]; stashReferences: Record<string, string>; inspectorCollapsed: boolean; onToggleInspector: () => void; onMergeCommit: (commit: Commit) => void; onCherryPickCommit: (commit: Commit) => void; onResetCommit: (commit: Commit) => void; onRevertCommit: (commit: Commit) => void; onRebaseCommit: (commit: Commit) => void; onTagCommit: (commit: Commit) => void; onCompareCommit: (commit: Commit) => void; onCopyCommit: (commit: Commit, mode: 'hash' | 'details') => void; onApplyStash: (reference: string) => void; onPopStash: (reference: string) => void; onDropStash: (reference: string) => void; historyStream?: { hasMore: boolean; loading: boolean }; onLoadMoreHistory?: () => void }) {
  const { t } = useI18n()
  const [contextCommit, setContextCommit] = useState<{ commit: Commit; x: number; y: number } | null>(null)
  const [scrollTop, setScrollTop] = useState(0)
  const [listHeight, setListHeight] = useState(600)
  const commitListRef = useRef<HTMLDivElement>(null)
  const scrollFrame = useRef<number | null>(null)
  const pendingScrollTop = useRef(0)
  const viewportAnchor = useRef<CommitViewportAnchor | null>(null)
  const handledSearchAction = useRef(0)
  const autoLocatedSearch = useRef('')
  const deferredQuery = useDeferredValue(query)
  const committers = useMemo(() => Array.from(new Set(commits.filter((commit) => commit.status !== 'working').map((commit) => committerName(commit)))), [commits])
  const remoteBranchSet = useMemo(() => new Set(remoteBranches), [remoteBranches])
  const tagSet = useMemo(() => new Set(tags), [tags])
  const mergeBranch = contextCommit?.commit.branches?.find((reference) => remoteBranchSet.has(reference) || remoteBranchSet.has(reference.replace(/^refs\/remotes\//, '')))
  const mergeTargetLabel = mergeBranch ? t('history.mergeBranchLabel', { name: mergeBranch.replace(/^refs\/remotes\//, '') }) : t('history.mergeCommitLabel', { id: contextCommit?.commit.id ?? '' })
  const contextStashReference = contextCommit?.commit.fullHash ? stashReferences[contextCommit.commit.fullHash] : undefined
  const branchCommitIds = useMemo(() => reachableHistoryCommitIds(commits, branchFilter), [branchFilter, commits])
  const baseFiltered = useMemo(() => {
    const timeWindow = timeFilter === 'day' ? 86_400_000 : timeFilter === 'week' ? 7 * 86_400_000 : timeFilter === 'month' ? 30 * 86_400_000 : null
    const threshold = timeWindow ? Date.now() - timeWindow : null
    return commits.filter((commit) => {
      const timestamp = threshold ? commitTimestamp(commit) : null
      const visibleOnBranch = isHistoryCommitVisibleOnSelectedBranches(commit, branchFilter, currentBranch, branchCommitIds)
      return matchesCommitterFilter(commit, committerFilter)
        && visibleOnBranch
        && (!threshold || timestamp === null || timestamp >= threshold)
    })
  }, [branchCommitIds, branchFilter, commits, committerFilter, currentBranch, timeFilter])
  const searchMatches = useMemo(() => matchingCommitIds(baseFiltered, deferredQuery), [baseFiltered, deferredQuery])
  const searchMatchSet = useMemo(() => new Set(searchMatches), [searchMatches])
  const filtered = useMemo(() => visibleHistoryCommits(baseFiltered, deferredQuery, searchMode), [baseFiltered, deferredQuery, searchMode])
  const graphLayout = useMemo(() => buildCommitGraphLayout(filtered, 0, COMMIT_ROW_HEIGHT), [filtered])
  const graphWidth = graphWidthFor(graphLayout.laneCount)
  const virtualRange = useMemo(() => {
    const overscan = 12
    const start = Math.max(0, Math.floor(scrollTop / COMMIT_ROW_HEIGHT) - overscan)
    const end = Math.min(filtered.length, Math.ceil((scrollTop + listHeight) / COMMIT_ROW_HEIGHT) + overscan)
    return { start, end }
  }, [filtered.length, listHeight, scrollTop])
  // 滚动到已加载末尾前预取下一页。只对“全量历史”视图生效：带查询/时间/提交人过滤时
  // 尾部并不代表历史尽头，继续拉取会一边过滤一边无限读完整仓。
  useEffect(() => {
    if (!historyStream?.hasMore || historyStream.loading) return
    if (!filtered.length || query.trim() || timeFilter !== 'all' || committerFilter.length > 0) return
    if (virtualRange.end < filtered.length - HISTORY_PREFETCH_ROWS) return
    onLoadMoreHistory?.()
  }, [committerFilter.length, filtered.length, historyStream?.hasMore, historyStream?.loading, onLoadMoreHistory, query, timeFilter, virtualRange.end])
  const visibleCommits = filtered.slice(virtualRange.start, virtualRange.end)
  const searchMatchIndex = searchMatches.indexOf(selected)
  const searchMatchCount = searchMatches.length
  useEffect(() => {
    const element = commitListRef.current
    if (!element) return
    const updateHeight = () => setListHeight(element.clientHeight)
    updateHeight()
    const observer = new ResizeObserver(updateHeight)
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  useEffect(() => () => { if (scrollFrame.current !== null) cancelAnimationFrame(scrollFrame.current) }, [])
  useEffect(() => {
    onSearchSummaryChange({ current: searchMatchIndex >= 0 ? searchMatchIndex + 1 : 0, total: searchMatchCount })
  }, [onSearchSummaryChange, searchMatchCount, searchMatchIndex])
  useEffect(() => {
    const searchKey = `${searchMode}\0${deferredQuery.trim()}`
    if (autoLocatedSearch.current === searchKey) return
    autoLocatedSearch.current = searchKey
    if (!deferredQuery.trim() || !searchMatches.length || searchMatchSet.has(selected)) return
    onSelect(searchMatches[0])
  }, [deferredQuery, onSelect, searchMatches, searchMatchSet, searchMode, selected])
  useEffect(() => {
    if (searchAction.sequence === handledSearchAction.current) return
    handledSearchAction.current = searchAction.sequence
    if (!deferredQuery.trim()) return
    const next = nextSearchMatch(searchMatches, selected, searchAction.direction)
    if (next && next !== selected) onSelect(next)
  }, [deferredQuery, onSelect, searchAction, searchMatches, selected])
  useLayoutEffect(() => {
    const element = commitListRef.current
    if (!element) return
    const nextTop = restoreCommitAnchor(filtered, viewportAnchor.current, COMMIT_ROW_HEIGHT, element.scrollTop)
    if (nextTop !== element.scrollTop) element.scrollTop = nextTop
    const restoredTop = element.scrollTop
    pendingScrollTop.current = restoredTop
    viewportAnchor.current = captureCommitAnchor(filtered, restoredTop, COMMIT_ROW_HEIGHT)
    setScrollTop((current) => current === restoredTop ? current : restoredTop)
  }, [filtered])
  useEffect(() => {
    const index = filtered.findIndex((commit) => commit.id === selected)
    const element = commitListRef.current
    if (index < 0 || !element) return
    const top = index * COMMIT_ROW_HEIGHT
    const bottom = top + COMMIT_ROW_HEIGHT
    if (top < element.scrollTop || bottom > element.scrollTop + element.clientHeight) {
      element.scrollTo({ top: Math.max(0, top - element.clientHeight / 2), behavior: 'smooth' })
    }
  }, [selected])
  const committerColumnVisible = visibleColumns.committer ?? true
  const showTime = visibleColumns.time !== false
  const refTag = (reference: string, color: string, references: string[]) => {
    const trackedRemote = trackedRemoteReference(reference, references, remoteBranchSet, branchTracking)
    const kind = reference === 'refs/stash' ? 'stash' : tagSet.has(reference) ? 'tag' : remoteBranchSet.has(reference) ? 'remote' : trackedRemote ? 'tracking' : 'local'
    const RefIcon = kind === 'stash' ? Archive : kind === 'tag' ? Tag : kind === 'remote' ? CloudDownload : GitBranch
    const kindLabel = kind === 'stash' ? t('history.ref.stash') : kind === 'tag' ? t('history.ref.tag') : kind === 'remote' ? t('history.ref.remote') : kind === 'tracking' ? t('history.ref.tracking') : t('history.ref.local')
    const label = kind === 'stash' ? 'Stash' : reference
    const title = trackedRemote ? t('history.ref.sameAsTracking', { kind: kindLabel, reference, tracked: trackedRemote }) : t('history.ref.kindTitle', { kind: kindLabel, reference })
    // Nimble 风格：泳道同色的实底胶囊、白字（Stash 保持黄底深字）。
    return <span className={`ref ref-${kind}`} style={{ background: kind === 'stash' ? '#ffd666' : color }} title={title} key={reference}><RefIcon size={11}/>{trackedRemote && <CloudDownload size={11}/>}<span>{label}</span>{reference === currentBranch && <Check className="ref-current" size={11}/>}</span>
  }
  return <div className="commit-table">
    <div className="commit-list" ref={commitListRef} onScroll={(event) => {
      pendingScrollTop.current = event.currentTarget.scrollTop
      viewportAnchor.current = captureCommitAnchor(filtered, pendingScrollTop.current, COMMIT_ROW_HEIGHT)
      if (scrollFrame.current !== null) return
      scrollFrame.current = requestAnimationFrame(() => {
        scrollFrame.current = null
        setScrollTop(pendingScrollTop.current)
      })
    }}>
    {virtualRange.start > 0 && <div className="commit-list-spacer" style={{ height: virtualRange.start * COMMIT_ROW_HEIGHT }}/>}
    {visibleCommits.map((commit, localIndex) => {
      const visibleIndex = virtualRange.start + localIndex
      const graphRow = graphLayout.rows[visibleIndex]
      const committer = committerName(commit)
      return <button key={commit.id} data-commit-id={commit.id} className={`commit-row ${commit.status === 'working' ? 'working-tree' : ''} ${selected === commit.id ? 'selected' : ''} ${searchMatchSet.has(commit.id) ? 'search-match' : ''} ${selected === commit.id && searchMatchSet.has(commit.id) ? 'search-current' : ''}`} style={{ '--graph-w': `${graphWidth}px` } as React.CSSProperties} onClick={() => onSelect(commit.id)} onContextMenu={(event) => { event.preventDefault(); if (commit.status === 'working') return; onSelect(commit.id); setContextCommit({ commit, x: event.clientX, y: event.clientY }) }}>
        <GraphLine commit={commit} row={graphRow} laneCount={graphLayout.laneCount} graphWidth={graphWidth} rowHeight={COMMIT_ROW_HEIGHT}/>
        <span className="row-refs">{commit.status === 'working' ? <span className="ref ref-working"><FileDiff size={11}/><span>{t('history.workingTreeLabel')}</span></span> : visibleCommitReferences(commit.branches ?? [], remoteBranchSet, branchTracking).map((branch) => refTag(branch, graphRow.color, commit.branches ?? []))}</span>
        <span className="row-message">{commit.title}</span>
        {visibleColumns.hash && <span className="row-hash">{commit.id}</span>}
        {committerColumnVisible && <span className={`row-author ${committerFilter.includes(committer) ? 'filtered-author' : ''}`}>{committer}</span>}
        {showTime && <span className="row-time" title={formatLocalDateTime(commit.commitTime ?? commit.authorTime ?? commit.time)}>{formatCommitListTime(commit)}</span>}
      </button>
    })}
    {virtualRange.end < filtered.length && <div className="commit-list-spacer" style={{ height: (filtered.length - virtualRange.end) * COMMIT_ROW_HEIGHT }}/>}
    {historyStream?.loading && <div className="commit-list-footer">{t('history.loadingMore')}</div>}
    {filtered.length === 0 && <div className="empty-search">{commits.length ? <Search size={24}/> : <GitCommitHorizontal size={24}/>}<strong>{commits.length ? t('history.emptyNoMatch') : t('history.emptyTitle')}</strong><span>{commits.length ? t('history.emptyNoMatchHint') : t('history.emptyHint')}</span></div>}
    </div>
    {contextCommit && <ContextMenu x={contextCommit.x} y={contextCommit.y} onClose={() => setContextCommit(null)}>
      {contextCommit.commit.status === 'stash' ? <>
        <div className="context-menu-title"><Archive size={13}/><span>{contextStashReference ?? 'Stash'} · {contextCommit.commit.title}</span></div>
        <button onClick={() => { if (inspectorCollapsed) onToggleInspector(); setContextCommit(null) }}><PanelRightOpen size={14}/><span>{t('history.context.stashView')}</span></button>
        <button disabled={!contextStashReference} onClick={() => { if (contextStashReference) onApplyStash(contextStashReference); setContextCommit(null) }}><Check size={14}/><span>{t('history.context.stashApply')}</span></button>
        <button disabled={!contextStashReference} onClick={() => { if (contextStashReference) onPopStash(contextStashReference); setContextCommit(null) }}><CornerDownLeft size={14}/><span>{t('history.context.stashPop')}</span></button>
        <div className="context-menu-separator"/>
        <Button variant="danger" disabled={!contextStashReference} onClick={() => { if (contextStashReference) onDropStash(contextStashReference); setContextCommit(null) }}><Trash2 size={14}/><span>{t('history.context.stashDrop')}</span></Button>
        <div className="context-menu-separator"/>
        <button onClick={() => { onCopyCommit(contextCommit.commit, 'hash'); setContextCommit(null) }}><Copy size={14}/><span>{t('history.context.stashCopyHash')}</span></button>
        <button onClick={() => { onCopyCommit(contextCommit.commit, 'details'); setContextCommit(null) }}><FileText size={14}/><span>{t('history.context.stashCopyMessage')}</span></button>
      </> : <>
        <div className="context-menu-title"><GitCommitHorizontal size={13}/><span>{contextCommit.commit.id} · {contextCommit.commit.title}</span></div>
        <button onClick={() => { onCompareCommit(contextCommit.commit); setContextCommit(null) }}><GitCompareArrows size={14}/><span>{t('history.context.compare')}</span></button>
        <button onClick={() => { onMergeCommit(contextCommit.commit); setContextCommit(null) }}><GitMerge size={14}/><span>{t('history.context.merge', { target: mergeTargetLabel, branch: currentBranch })}</span></button>
        <button onClick={() => { onCherryPickCommit(contextCommit.commit); setContextCommit(null) }}><GitCommitHorizontal size={14}/><span>{t('history.context.cherryPick')}</span></button>
        <button onClick={() => { onRebaseCommit(contextCommit.commit); setContextCommit(null) }}><GitFork size={14}/><span>{t('history.context.rebase')}</span></button>
        <button onClick={() => { onTagCommit(contextCommit.commit); setContextCommit(null) }}><Tag size={14}/><span>{t('history.context.tag')}</span></button>
        <div className="context-menu-separator"/>
        <button onClick={() => { onRevertCommit(contextCommit.commit); setContextCommit(null) }}><Undo2 size={14}/><span>{t('history.context.revert')}</span></button>
        <div className="context-menu-separator"/>
        <Button variant="danger" onClick={() => { onResetCommit(contextCommit.commit); setContextCommit(null) }}><RotateCcw size={14}/><span>{t('history.context.reset')}</span></Button>
        <div className="context-menu-separator"/>
        <button onClick={() => { onCopyCommit(contextCommit.commit, 'hash'); setContextCommit(null) }}><Copy size={14}/><span>{t('history.context.copyHash')}</span></button>
        <button onClick={() => { onCopyCommit(contextCommit.commit, 'details'); setContextCommit(null) }}><FileText size={14}/><span>{t('history.context.copyMessage')}</span></button>
      </>}
    </ContextMenu>}
  </div>
}

function CommitDetails({ commit, stashReference, onClose }: { commit: Commit; stashReference?: string | null; onClose: () => void }) {
  const { t } = useI18n()
  const [copied, setCopied] = useState(false)
  const [expanded, setExpanded] = useState(false)
  const [moreMenu, setMoreMenu] = useState<{ x: number; y: number } | null>(null)
  const isWorkingTree = commit.status === 'working'
  const isStash = commit.status === 'stash'
  const fullHash = isWorkingTree ? t('history.details.workingHash') : commit.fullHash ?? `${commit.id}4b92d7e08f7e16f85b16d0c`
  const message = commit.message ?? (isWorkingTree ? t('history.details.workingMessage') : `${commit.title}\n\n${t('history.details.sampleMessage')}`)
  const commitTime = commit.commitTime ?? commit.time
  const flashCopied = () => {
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1500)
  }
  const copyHash = () => {
    navigator.clipboard?.writeText(fullHash).catch(() => undefined)
    flashCopied()
  }
  const copyMessage = () => {
    navigator.clipboard?.writeText(message).catch(() => undefined)
    flashCopied()
  }
  return <section className="commit-details">
    <div className="details-bar">
      <span className="detail-hash" title={fullHash}>{isWorkingTree ? t('history.details.working') : isStash ? (stashReference ?? 'Stash') : commit.fullHash ? commit.fullHash.slice(0, 7) : commit.id}</span>
      <span className="details-bar-spacer" aria-hidden="true"/>
      {!isWorkingTree && <Button variant="icon" onClick={(event) => { const rect = event.currentTarget.getBoundingClientRect(); setMoreMenu({ x: rect.right - 220, y: rect.bottom + 4 }) }} title={t('history.details.more')} aria-label={t('history.details.more')}><MoreHorizontal size={15}/></Button>}
      <Button variant="icon" onClick={copyHash} title={copied ? t('history.details.copied') : t('history.context.copyHash')} aria-label={copied ? t('history.details.copied') : t('history.context.copyHash')}>{copied ? <Check size={15}/> : <Copy size={15}/>}</Button>
      <Button variant="icon" onClick={onClose} title={t('history.details.close')} aria-label={t('history.details.close')}><X size={15}/></Button>
    </div>
    <div className="details-insp">
      <h2 className={`detail-title ${expanded ? 'expanded' : ''}`} onClick={() => setExpanded((value) => !value)} title={expanded ? commit.title : undefined}>{commit.title}</h2>
      <div className="detail-meta">
        <span className="detail-avatar" aria-hidden="true">{committerInitials(commit.author)}</span>
        <span className="detail-author">{commit.author}</span>
        <span className="detail-dot" aria-hidden="true">·</span>
        <span className="detail-date">{isWorkingTree ? t('history.details.notCommitted') : isStash ? `${stashReference ?? 'Stash'} · ${formatLocalDateTime(commitTime)}` : formatLocalDateTime(commitTime)}</span>
      </div>
      <div className="detail-stats">
        <span className="stat-add">+{commit.additions}</span>
        <span className="stat-del">−{commit.deletions}</span>
        <span className="stat-label">{t('history.files.title')} · {commit.files}</span>
      </div>
    </div>
    {moreMenu && !isWorkingTree && <ContextMenu x={moreMenu.x} y={moreMenu.y} onClose={() => setMoreMenu(null)}><div className="context-menu-title"><GitCommitHorizontal size={13}/><span>{isStash ? t('history.details.stashActions') : t('history.details.commitActions')}</span></div><button onClick={() => { copyHash(); setMoreMenu(null) }}><Copy size={14}/><span>{t('history.details.copyStashHash')}</span></button><button onClick={() => { copyMessage(); setMoreMenu(null) }}><FileText size={14}/><span>{t('history.details.copyStashMessage')}</span></button></ContextMenu>}
  </section>
}

function ChangedFilesPanel({ files, loading, activeFile, onOpenFile, onOpenHistory }: { files: RepositoryFile[]; loading?: boolean; activeFile: number | null; onOpenFile: (index: number) => void; onOpenHistory: (path: string, tab: HistoryTarget['tab']) => void }) {
  const { t } = useI18n()
  const [fileMode, setFileMode] = usePersistentState('branchline.changedFilesMode.v1', 'list', isFileMode)
  const [moreMenu, setMoreMenu] = useState<{ x: number; y: number } | null>(null)
  const [contextFile, setContextFile] = useState<{ file: RepositoryFile; x: number; y: number } | null>(null)
  const [collapsedFolders, setCollapsedFolders] = usePersistentState('branchline.changedFilesCollapsedFolders.v1', {}, isBooleanRecord)
  const fileFolders = useMemo(() => {
    const folders = new Set<string>()
    files.forEach((file) => {
      const segments = file.path.split('/').filter(Boolean).slice(0, -1)
      segments.forEach((_, index) => folders.add(segments.slice(0, index + 1).join('/')))
    })
    return Array.from(folders)
  }, [files])
  return <section className="changed-files-panel">
    <div className="changed-files-heading"><div><FileDiff size={15}/><strong>{t('history.files.title')}</strong><span>{loading ? '…' : files.length}</span></div><div className="changed-files-actions"><div className="segmented compact-segmented icon-segmented"><button className={fileMode === 'tree' ? 'active' : ''} onClick={() => setFileMode('tree')} title={t('history.files.treeView')} aria-label={t('history.files.treeView')}><FolderOpen size={14}/></button><button className={fileMode === 'list' ? 'active' : ''} onClick={() => setFileMode('list')} title={t('history.files.listView')} aria-label={t('history.files.listView')}><List size={14}/></button></div><Button variant="icon" disabled={loading || !files.length} onClick={(event) => { const rect = event.currentTarget.getBoundingClientRect(); setMoreMenu({ x: rect.right - 220, y: rect.bottom + 4 }) }} title={t('history.files.more')}><MoreHorizontal size={15}/></Button></div></div>
    {loading ? <div className="changed-files-list"><div className="changed-files-empty"><RefreshCw className="spin" size={15}/><span>{t('history.files.loading')}</span></div></div> : !files.length ? <div className="changed-files-list"><div className="changed-files-empty"><FileDiff size={15}/><span>{t('history.files.empty')}</span></div></div> : <DiffFileList files={files} activeFile={activeFile ?? -1} mode={fileMode} onSelectFile={onOpenFile} className="changed-files-list" fileRowHeight={42} folderRowHeight={28} collapsedFolders={collapsedFolders} onCollapsedFoldersChange={setCollapsedFolders} showOpenIndicator onFileContextMenu={(event, file) => { event.preventDefault(); setContextFile({ file, x: event.clientX, y: event.clientY }) }}/>}
    {moreMenu && <ContextMenu x={moreMenu.x} y={moreMenu.y} onClose={() => setMoreMenu(null)}><div className="context-menu-title"><FileDiff size={13}/><span>{t('history.files.actions')}</span></div>{fileMode === 'tree' && <><button onClick={() => { setCollapsedFolders({}); setMoreMenu(null) }}><ChevronDown size={14}/><span>{t('history.files.expandAll')}</span></button><button onClick={() => { setCollapsedFolders(Object.fromEntries(fileFolders.map((folder) => [folder, true]))); setMoreMenu(null) }}><ChevronRight size={14}/><span>{t('history.files.collapseAll')}</span></button><div className="context-menu-separator"/></>}<button onClick={() => { navigator.clipboard?.writeText(files.map((file) => file.path).join('\n')).catch(() => undefined); setMoreMenu(null) }}><Copy size={14}/><span>{t('history.files.copyPaths')}</span></button><button onClick={() => { navigator.clipboard?.writeText(files.map((file) => `${file.type} ${file.path} (+${file.add} -${file.del})`).join('\n')).catch(() => undefined); setMoreMenu(null) }}><FileText size={14}/><span>{t('history.files.copySummary')}</span></button></ContextMenu>}
    {contextFile && <ContextMenu x={contextFile.x} y={contextFile.y} onClose={() => setContextFile(null)}><div className="context-menu-title"><FileText size={13}/><span>{contextFile.file.path}</span></div><button onClick={() => { onOpenHistory(contextFile.file.path, 'history'); setContextFile(null) }}><History size={14}/><span>{t('history.files.fileHistory')}</span></button><button onClick={() => { onOpenHistory(contextFile.file.path, 'blame'); setContextFile(null) }}><Rows3 size={14}/><span>{t('history.files.blame')}</span></button><div className="context-menu-separator"/><button onClick={() => { navigator.clipboard?.writeText(contextFile.file.path).catch(() => undefined); setContextFile(null) }}><Copy size={14}/><span>{t('history.files.copyPath')}</span></button></ContextMenu>}
  </section>
}

function ShortcutOverlay({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useI18n()
  if (!open) return null
  const shortcuts = SHORTCUT_ENTRIES.map(([key, labelKey]) => [key, t(labelKey)])
  return <div className="shortcut-backdrop" onClick={onClose}><section className="shortcut-dialog" onClick={(event) => event.stopPropagation()}>
    <div className="drawer-heading"><div><span className="eyebrow">{t('shortcuts.nav')}</span><h2>{t('shortcuts.title')}</h2></div><Button variant="icon" onClick={onClose}><X size={18}/></Button></div>
    <div className="shortcut-list">{shortcuts.map(([key, label]) => <div className="shortcut-row" key={key}><span>{label}</span><kbd>{key}</kbd></div>)}</div>
  </section></div>
}

export default function App() {
  const { t, language, setLanguage, formatDate } = useI18n()
  const preferences = usePreferences()
  const theme = preferences.theme
  const prefersDark = useSyncExternalStore(subscribePrefersDark, prefersDarkSnapshot, prefersDarkSnapshot)
  const resolvedTheme = theme === 'system' ? (prefersDark ? 'dark' : 'light') : theme
  const { repository, structureRepository, parentRepository, recentRepositories, favoriteRepositories, registerRepository, toggleFavorite, forgetRepository, openingRepository, fetching, repositoryNotice, pauseRepositoryNotice, resumeRepositoryNotice, setRepositoryNotice, applySnapshot, applyStructureSnapshot, openRepository, openRepositoryPath, openSubmodulePath, returnToParentRepository, fetchNow, autoFetchEnabled, fetchIntervalMinutes, localPollingEnabled, localPollingIntervalSeconds, setAutoFetchEnabled, setFetchIntervalMinutes, setLocalPollingEnabled, setLocalPollingIntervalSeconds, lastFetchAt } = useRepositoryWorkspace()
  // 启动时先进入项目页（可在偏好设置里关闭），再由用户选择要打开的仓库。
  const [repositoryManagerOpen, setRepositoryManagerOpen] = useState(() => getPreferences().openProjectsOnStartup)
  const [sidebarCollapsed, setSidebarCollapsed] = usePersistentState('branchline.sidebarCollapsed.v1', false, (value): value is boolean => typeof value === 'boolean')
  const [sidebarWidth, setSidebarWidth] = usePersistentState('branchline.sidebarWidth.v1', 232, isSidebarWidth)
  const [inspectorWidth, setInspectorWidth] = usePersistentState('branchline.inspectorWidth.v1', 360, isInspectorWidth)
  const [detailsHeight, setDetailsHeight] = usePersistentState('branchline.detailsHeight.v1', 330, isDetailsHeight)
  const [panelResizing, setPanelResizing] = useState<'sidebar' | 'inspector' | 'details' | null>(null)
  const [selected, setSelected] = useState('')
  const [undoCommitMessage, setUndoCommitMessage] = useState<string | null>(null)
  const [query, setQuery] = useState('')
  const [searchMode, setSearchMode] = useState<HistorySearchMode>('locate')
  const [searchAction, setSearchAction] = useState<SearchNavigationAction>({ sequence: 0, direction: 1 })
  const [searchSummary, setSearchSummary] = useState<SearchSummary>({ current: 0, total: 0 })
  const handleSearchSummaryChange = useCallback((next: SearchSummary) => {
    setSearchSummary((current) => retainUnchangedSearchSummary(current, next))
  }, [])
  const [repositorySwitcherSignal, setRepositorySwitcherSignal] = useState(0)
  const [branchFilter, setBranchFilter] = useState<string[]>([])
  const [timeFilter, setTimeFilter] = useState<TimeFilter>('all')
  const [committerFilter, setCommitterFilter] = useState<string[]>([])
  const [visibleColumns, setVisibleColumns] = usePersistentState('branchline.historyVisibleColumns.v1', DEFAULT_HISTORY_VISIBLE_COLUMNS, isHistoryVisibleColumns)
  // 「显示」浮层与 ⌘F 搜索浮层共用 query/searchMode 状态；palette 只负责呈现。
  const [paletteOpen, setPaletteOpen] = useState(false)
  const [paletteIndex, setPaletteIndex] = useState(0)
  const [optionsMenu, setOptionsMenu] = useState<{ x: number; y: number } | null>(null)
  const [workspaceView, setWorkspaceView] = useState<WorkspaceView>('history')
  // 方案 B 布局：活动栏承接视图切换后的派生状态——侧栏分组折叠与详情区 tab。
  const [sidebarGroups, setSidebarGroups] = usePersistentState('branchline.sidebarGroups.v1', { stash: true, tags: false }, isSidebarGroups)
  const [detailsTab, setDetailsTab] = usePersistentState('branchline.detailsTab.v1', 'diff', isDetailsTab)
  // 「文件树」tab 被偏好隐藏时，已持久化的选中态回退到差异文件视图。
  const effectiveDetailsTab = preferences.showTreeTab ? detailsTab : 'diff'
  const [toolsMenu, setToolsMenu] = useState<{ x: number; y: number } | null>(null)
  const [structureSelection, setStructureSelection] = useState<RepositoryStructureSelection>({ kind: 'root' })
  const [compareBase, setCompareBase] = useState<string | null>(null)
  const [branchDialog, setBranchDialog] = useState<{ prefix?: string } | null>(null)
  const [rebaseDialog, setRebaseDialog] = useState<{ commit: string; label: string } | null>(null)
  const [cherryPickDialog, setCherryPickDialog] = useState<{ commit: Commit; parents: Array<{ hash: string; title: string; author: string; time: string }> } | null>(null)
  const [gitConfigOpen, setGitConfigOpen] = useState(false)
  const [commandLogOpen, setCommandLogOpen] = useState(false)
  const [preferencesOpen, setPreferencesOpen] = useState(false)
  const [preferencesPage, setPreferencesPage] = useState<PreferencesPage>('general')
  const [forcePushOpen, setForcePushOpen] = useState(false)
  const [historyEditOpen, setHistoryEditOpen] = useState(false)
  const { confirm, confirmDialog } = useConfirmDialog()
  const [wideDiff, setWideDiff] = useState(false)
  const [diffFile, setDiffFile] = useState<number | null>(null)
  const [inspectorCollapsed, setInspectorCollapsed] = usePersistentState('branchline.inspectorCollapsed.v2', true, (value): value is boolean => typeof value === 'boolean')
  const [shortcutOpen, setShortcutOpen] = useState(false)
  const [historyTarget, setHistoryTarget] = useState<HistoryTarget | null>(null)
  const [activeOperation, setActiveOperation] = useState<ActiveOperation | null>(null)
  const mergeOperationLock = useRef(false)
  const [operationPath, setOperationPath] = useState<string | null>(null)
  const [historyConflictPath, setHistoryConflictPath] = useState<string | null>(null)
  const [commitStats, setCommitStats] = useState<Record<string, RepositoryCommitStats>>({})
  const [commitFiles, setCommitFiles] = useState<Record<string, RepositoryFile[]>>({})
  const [historyStreamCommits, setHistoryStreamCommits] = useState<Commit[]>([])
  const [historyStream, setHistoryStream] = useState<{ hasMore: boolean; loading: boolean }>({ hasMore: true, loading: false })
  const [historyPageTick, setHistoryPageTick] = useState(0)
  const paletteInputRef = useRef<HTMLInputElement>(null)
  const expandedRepositoryPath = useRef<string | null>(null)
  const structureRepositoryPath = useRef<string | null>(null)
  const previousCommits = useRef<Commit[]>([])
  const historyLoadInProgress = useRef(false)
  const historyStreamSession = useRef<string | null>(null)
  const historyStreamExtras = useRef<Commit[]>([])
  const historyStreamHasMore = useRef(true)
  const historyStreamLoading = useRef(false)
  const historyStreamGeneration = useRef(0)
  const workingTreeCommit = useMemo(() => repository
    ? createWorkingTreeCommit(repository.files, resolveWorkingTreeParent(repository), repository.operation, t)
    : null, [repository])
  const activeCommits = useMemo<Commit[]>(() => {
    const history = mergeHistoryStreamCommits(repository?.commits ?? [], historyStreamCommits)
    return workingTreeCommit ? [workingTreeCommit, ...history] : history
  }, [repository?.commits, historyStreamCommits, workingTreeCommit])
  const unloadedBranchFilters = useMemo(
    () => unloadedHistoryBranches(activeCommits, branchFilter),
    [activeCommits, branchFilter],
  )
  const repositoryPath = repository?.path
  const loadNextHistoryPage = useCallback(async () => {
    if (!repositoryPath || historyStreamLoading.current || !historyStreamHasMore.current) return null
    historyStreamLoading.current = true
    const generation = historyStreamGeneration.current
    setHistoryStream((current) => ({ ...current, loading: true }))
    try {
      const page = historyStreamSession.current
        ? await loadRepositoryHistoryNextPage(historyStreamSession.current, HISTORY_PAGE_SIZE)
        : await startRepositoryHistoryStream(repositoryPath, HISTORY_PAGE_SIZE)
      if (generation !== historyStreamGeneration.current) {
        void cancelRepositoryHistoryStream(page.sessionId)
        return null
      }
      historyStreamSession.current = page.sessionId
      historyStreamHasMore.current = page.hasMore
      const known = new Set(historyStreamExtras.current.map((commit) => commit.fullHash ?? commit.id))
      const appended = page.commits.filter((commit) => !known.has(commit.fullHash))
      if (appended.length) {
        historyStreamExtras.current = [...historyStreamExtras.current, ...appended]
        setHistoryStreamCommits(historyStreamExtras.current)
      }
      setHistoryStream({ hasMore: page.hasMore, loading: false })
      if (page.truncated && page.notice) setRepositoryNotice(page.notice)
      return page
    } catch (error) {
      setHistoryStream((current) => ({ ...current, loading: false }))
      setRepositoryNotice(error instanceof Error ? error.message : String(error))
      return null
    } finally {
      historyStreamLoading.current = false
      setHistoryPageTick((tick) => tick + 1)
    }
  }, [repositoryPath, setRepositoryNotice])
  // 切仓库或 HEAD 变化（提交/变基/切分支）时旧流的提交不再属于新前缀，必须整段失效。
  useEffect(() => {
    historyStreamGeneration.current += 1
    const session = historyStreamSession.current
    historyStreamSession.current = null
    if (session) void cancelRepositoryHistoryStream(session)
    historyStreamExtras.current = []
    historyStreamHasMore.current = true
    historyStreamLoading.current = false
    setHistoryStreamCommits([])
    setHistoryStream({ hasMore: true, loading: false })
  }, [repositoryPath, repository?.commits[0]?.fullHash])
  useEffect(() => {
    if (!repositoryPath || !unloadedBranchFilters.length || historyLoadInProgress.current || !historyStreamHasMore.current) return
    historyLoadInProgress.current = true
    setActiveOperation({ key: 'history', label: t('repository.history.continuing'), detail: t('repository.history.continuingDetail', { branches: unloadedBranchFilters.join('、') }) })
    void loadNextHistoryPage().finally(() => {
      historyLoadInProgress.current = false
      setActiveOperation((current) => current?.key === 'history' ? null : current)
    })
  }, [historyPageTick, loadNextHistoryPage, repositoryPath, unloadedBranchFilters])
  const currentBranchHead = useMemo(
    () => activeCommits.find((commit) => commit.status !== 'working' && commit.branches?.includes(repository?.branch ?? ''))
      ?? activeCommits.find((commit) => commit.status !== 'working')
      ?? null,
    [activeCommits, repository?.branch],
  )
  const availableBranches = repository?.branches ?? []
  const tagSearchCount = repository?.tags.filter((tag) => !query.trim() || tag.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase())).length ?? 0
  const stashReferences = useMemo(() => Object.fromEntries((repository?.stashes ?? []).map((stash) => [stash.hash, stash.reference])), [repository?.stashes])
  const selectedCommitBase = activeCommits.find((commit) => commit.id === selected) ?? activeCommits[0] ?? { ...emptyCommit, title: t('history.emptyTitle') }
  const selectedWorkingTree = selectedCommitBase.status === 'working'
  const selectedStatsKey = selectedCommitBase.fullHash ?? selectedCommitBase.id
  const selectedStashReference = selectedCommitBase.status === 'stash'
    ? repository?.stashes.find((stash) => stash.hash === selectedStatsKey)?.reference ?? null
    : null

  // B3 历史区 Diff 的行级审查评论：线程锚定当前提交（工作区锚定 'worktree'）。
  const commitReview = useReviewThreads({ repositoryPath: repository?.path ?? null })
  const reviewAuthorRef = useRef('')
  useEffect(() => {
    let cancelled = false
    loadGitUserConfig()
      .then((config) => { if (!cancelled) reviewAuthorRef.current = config.userName })
      .catch(() => undefined)
    return () => { cancelled = true }
  }, [])
  const commitReviewWiring = useMemo(() => ({
    reference: selectedWorkingTree ? 'worktree' : selectedStatsKey,
    threads: commitReview.threads,
    busy: commitReview.status === 'loading',
    error: commitReview.error,
    onCreate: (input: { filePath: string; line: number; endLine?: number; side: 'old' | 'new'; body: string }) =>
      commitReview.actions.addThread({ ...input, author: reviewAuthorRef.current }),
    onReply: (threadId: string, body: string) => commitReview.actions.reply(threadId, body, reviewAuthorRef.current),
    onResolve: (threadId: string, resolved: boolean) => commitReview.actions.setResolved(threadId, resolved),
    onDelete: (threadId: string) => commitReview.actions.remove(threadId),
    onClose: () => undefined,
  }), [commitReview, selectedStatsKey, selectedWorkingTree])
  useEffect(() => {
    if (!structureRepository) {
      structureRepositoryPath.current = null
      setStructureSelection({ kind: 'root' })
      return
    }
    if (structureRepositoryPath.current !== structureRepository.path) {
      structureRepositoryPath.current = structureRepository.path
      setStructureSelection({ kind: 'root' })
      return
    }
    setStructureSelection((current) => resolveRepositoryStructureSelection(structureRepository, current))
  }, [structureRepository])
  const selectedStashFiles = selectedStashReference ? commitFiles[selectedStatsKey] : undefined
  const selectedCommit = selectedStashFiles
    ? { ...selectedCommitBase, files: selectedStashFiles.length, additions: selectedStashFiles.reduce((total, file) => total + file.add, 0), deletions: selectedStashFiles.reduce((total, file) => total + file.del, 0) }
    : !selectedWorkingTree && commitStats[selectedStatsKey]
      ? { ...selectedCommitBase, ...commitStats[selectedStatsKey] }
      : selectedCommitBase
  const selectedCommitFiles = selectedWorkingTree ? repository?.files ?? [] : repository ? (commitFiles[selectedStatsKey] ?? []) : []
  const selectedCommitFilesLoading = !selectedWorkingTree && Boolean(repository) && selectedCommitBase.id !== '—' && !Object.prototype.hasOwnProperty.call(commitFiles, selectedStatsKey)
  useEffect(() => {
    const path = repository?.path ?? null
    if (path && expandedRepositoryPath.current !== path) {
      setSelected(repository?.commits[0]?.id ?? '')
    } else if (path) {
      setSelected((current) => current === WORKING_TREE_COMMIT_ID && Boolean(repository?.files.length || repository?.operation)
        ? current
        : resolveCommitSelection(previousCommits.current, repository?.commits ?? [], current))
    }
    expandedRepositoryPath.current = path
    previousCommits.current = repository?.commits ?? []
  }, [repository?.commits, repository?.files.length, repository?.path])
  useEffect(() => {
    if (!repository || selectedWorkingTree || selectedStashReference || selectedCommitBase.id === '—' || commitStats[selectedStatsKey]) return
    let cancelled = false
    loadRepositoryCommitStats(repository.path, selectedStatsKey)
      .then((stats) => {
        if (!cancelled) setCommitStats((current) => ({ ...current, [selectedStatsKey]: stats }))
      })
      .catch(() => undefined)
    return () => { cancelled = true }
  }, [commitStats, repository?.path, selectedStashReference, selectedStatsKey, selectedWorkingTree])
  useEffect(() => {
    if (!repository || selectedWorkingTree || selectedCommitBase.id === '—' || Object.prototype.hasOwnProperty.call(commitFiles, selectedStatsKey)) return
    let cancelled = false
    const loadFiles = selectedStashReference
      ? loadRepositoryStashFiles(repository.path, selectedStashReference)
      : loadRepositoryCommitFiles(repository.path, selectedStatsKey)
    loadFiles
      .then((files) => {
        if (!cancelled) setCommitFiles((current) => ({ ...current, [selectedStatsKey]: files }))
      })
      .catch((error) => {
        if (cancelled) return
        setCommitFiles((current) => ({ ...current, [selectedStatsKey]: [] }))
        setRepositoryNotice(error instanceof Error ? error.message : String(error))
      })
    return () => { cancelled = true }
  }, [commitFiles, repository?.path, selectedStashReference, selectedStatsKey, selectedWorkingTree])
  useEffect(() => {
    setDiffFile(null)
    setWideDiff(false)
    setHistoryConflictPath(null)
    setOperationPath(null)
  }, [selectedStatsKey])
  const loadSelectedCommitDiff = useCallback((filePath: string, _index: number | undefined, showWhitespace: boolean) => {
    if (!repository) return Promise.resolve([])
    if (selectedWorkingTree) return loadRepositoryFileDiff(repository.path, filePath, showWhitespace)
    return selectedStashReference
      ? loadRepositoryStashFileDiff(repository.path, selectedStashReference, filePath, showWhitespace)
      : loadFileCommitDiff(repository.path, selectedStatsKey, filePath, showWhitespace)
  }, [repository?.path, selectedStashReference, selectedStatsKey, selectedWorkingTree])
  const handleOpenSnapshot = (snapshot: RepositorySnapshot | null) => {
    if (!snapshot) return
    setRepositoryManagerOpen(false)
    setUndoCommitMessage(snapshot.undoCommitMessage ?? null)
    setCommitStats({})
    setCommitFiles({})
    setSelected(snapshot.files.length ? WORKING_TREE_COMMIT_ID : snapshot.commits[0]?.id ?? '')
    setDiffFile(null)
    setWideDiff(false)
    setQuery('')
    setBranchFilter([])
    setTimeFilter('all')
    setWorkspaceView('history')
  }
  const handleOpenRepository = async () => handleOpenSnapshot(await openRepository())
  const handleOpenRepositoryPath = async (path: string) => {
    // Reopening the repository the sidebar already describes must not reset its structure selection.
    const keepsStructure = sameRepositoryPath(path, structureRepository?.path ?? null)
    const snapshot = await openRepositoryPath(path)
    if (snapshot && !keepsStructure) setStructureSelection({ kind: 'root' })
    handleOpenSnapshot(snapshot)
  }
  const handleOpenSubmodulePath = async (path: string) => {
    if (structureRepository) {
      const root = structureRepository.path.replace(/[\\/]+$/, '')
      const normalizedRoot = root.replace(/\\/g, '/').toLocaleLowerCase()
      const normalizedPath = path.replace(/\\/g, '/').replace(/[\\/]+$/, '')
      if (normalizedPath.toLocaleLowerCase().startsWith(`${normalizedRoot}/`)) {
        setStructureSelection({ kind: 'submodule', path: normalizedPath.slice(root.length + 1) })
      }
    }
    handleOpenSnapshot(await openSubmodulePath(path))
  }
  const handleReturnToParentRepository = async () => {
    const snapshot = await returnToParentRepository()
    if (snapshot) setStructureSelection({ kind: 'root' })
    handleOpenSnapshot(snapshot)
  }
  // The sidebar keeps describing the superproject while a submodule is open, so its root is one
  // click away even from a submodule nested several levels deep.
  const rootRepository = repository && structureRepository
    && !sameRepositoryPath(structureRepository.path, repository.path)
    && !sameRepositoryPath(structureRepository.path, parentRepository?.path)
    && isRepositoryDescendant(repository.path, structureRepository.path)
    ? structureRepository
    : null
  const handleReturnToRootRepository = async () => {
    if (!rootRepository) return
    const snapshot = await openRepositoryPath(rootRepository.path)
    if (snapshot) setStructureSelection({ kind: 'root' })
    handleOpenSnapshot(snapshot)
  }
  const handleSnapshot = (snapshot: RepositorySnapshot) => {
    setUndoCommitMessage(snapshot.undoCommitMessage ?? null)
    applySnapshot(snapshot)
    setSelected((current) => current === WORKING_TREE_COMMIT_ID && (snapshot.files.length || snapshot.operation)
      ? current
      : resolveCommitSelection(activeCommits, snapshot.commits, current))
    if (!snapshot.operation) {
      setHistoryConflictPath(null)
      setOperationPath(null)
      if (workspaceView === 'operation') setWorkspaceView('history')
    }
  }
  const refreshRepositorySnapshot = () => {
    if (!repository) return
    void loadRepository(repository.path).then(handleSnapshot).catch((reason) => setRepositoryNotice(reason instanceof Error ? reason.message : String(reason)))
  }
  const handleDeleteBranchPrefix = async (prefix: string) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.requireRepository'))
    try {
      const branches = await previewBranchPrefix(repository.path, prefix)
      if (!branches.length) return setRepositoryNotice(t('repository.notice.prefixNoBranches', { prefix }))
      // The current branch is checked out somewhere by definition, so it is skipped like any other
      // branch that a worktree holds rather than aborting the whole deletion.
      const checkedOutBranches = new Set(repository.worktrees.flatMap((worktree) => worktree.branch ? [worktree.branch] : []))
      if (repository.branch) checkedOutBranches.add(repository.branch)
      const skippedBranches = branches.filter((branch) => checkedOutBranches.has(branch))
      const deletableBranches = branches.filter((branch) => !checkedOutBranches.has(branch))
      if (!deletableBranches.length) return setRepositoryNotice(t('repository.notice.prefixAllOccupied', { prefix }))
      const skippedMessage = skippedBranches.length
        ? t('repository.confirm.deletePrefixSkipped', { count: skippedBranches.length, branches: skippedBranches.map((branch) => `• ${branch}`).join('\n') })
        : ''
      const confirmed = await confirm({ title: t('repository.confirm.deleteBranchTitle'), message: `${t('repository.confirm.deletePrefixMessage', { count: deletableBranches.length, branches: deletableBranches.join('\n') })}${skippedMessage}${t('repository.confirm.deletePrefixNote')}`, confirmLabel: t('repository.confirm.delete'), variant: 'danger' })
      if (!confirmed) return
      const snapshot = await deleteBranchPrefix(repository.path, prefix, branches)
      applySnapshot(snapshot, skippedBranches.length
        ? t('repository.notice.prefixDeletedSkipped', { count: deletableBranches.length, prefix, skipped: skippedBranches.length })
        : t('repository.notice.prefixDeleted', { count: deletableBranches.length, prefix }))
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      try {
        const snapshot = await loadRepository(repository.path)
        applySnapshot(snapshot)
      } catch {
        // 保留原始 Git 操作错误，仓库可通过下一次刷新重新同步。
      }
      setRepositoryNotice(message)
    }
  }
  const openCreateBranchDialog = (prefix?: string) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.createBranchRequiresRepository'))
    setBranchDialog({ prefix })
  }
  const handleCreateBranch = async (branch: string) => {
    if (!repository) {
      setRepositoryNotice(t('repository.notice.createBranchRequiresRepository'))
      return false
    }
    try {
      const snapshot = await createRepositoryBranch(repository.path, branch)
      applySnapshot(snapshot, t('repository.notice.branchCreated', { branch }))
      return true
    } catch (error) {
      setRepositoryNotice(error instanceof Error ? error.message : String(error))
      return false
    }
  }
  const handleSwitchBranch = async (branch: string) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.switchBranchRequiresRepository'))
    if (branch === repository.branch) return setRepositoryNotice(t('repository.notice.alreadyOnBranch', { branch }))
    try {
      const snapshot = await switchRepositoryBranch(repository.path, branch)
      handleSnapshot(snapshot)
      setRepositoryManagerOpen(false)
      setWorkspaceView('history')
      setRepositoryNotice(t('repository.notice.branchSwitched', { branch: snapshot.branch }))
    } catch (error) {
      setRepositoryNotice(error instanceof Error ? error.message : String(error))
    }
  }
  const executeRepositoryAction = async (action: (repositoryPath: string) => Promise<RepositorySnapshot>, success: string, operation?: ActiveOperation) => {
    if (!repository) {
      setRepositoryNotice(t('repository.notice.actionRequiresRepository'))
      return
    }
    if (operation && activeOperation) {
      setRepositoryNotice(t('repository.notice.operationBusy', { label: activeOperation.label }))
      return
    }
    if (operation) setActiveOperation(operation)
    try {
      const snapshot = await action(repository.path)
      handleSnapshot(snapshot)
      if (snapshot.operation) {
        const conflictPath = snapshot.operation.conflicts[0] ?? null
        setOperationPath(conflictPath)
        setHistoryConflictPath(conflictPath)
        setSelected(WORKING_TREE_COMMIT_ID)
        setInspectorCollapsed(false)
        setWorkspaceView(conflictPath ? 'history' : 'operation')
        setRepositoryNotice(conflictPath
          ? t('repository.notice.conflictPanelOpened', { label: snapshot.operation.label })
          : t('repository.notice.continueInPanel', { label: snapshot.operation.label }))
      } else {
        setRepositoryNotice(success)
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      try {
        const snapshot = await loadRepository(repository.path)
        applySnapshot(snapshot)
      } catch {
        // 保留原始 Git 操作错误，仓库可通过下一次刷新重新同步。
      }
      setRepositoryNotice(message)
    } finally {
      if (operation) setActiveOperation((current) => current?.key === operation.key ? null : current)
    }
  }
  const handleMergeReference = async (reference: string, label = reference) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.mergeRequiresRepository'))
    if (repository.operation) return setRepositoryNotice(t('repository.notice.finishOperationFirst', { label: repository.operation.label }))
    if (!acquireOperationLock(mergeOperationLock)) return setRepositoryNotice(t('repository.notice.mergeInProgress'))
    try {
      if (!await confirm({ title: t('repository.merge.confirmTitle'), message: t('repository.merge.confirmMessage', { label, branch: repository.branch }), confirmLabel: t('repository.merge.confirm') })) return
      await executeRepositoryAction(
        (path) => mergeRepositoryReference(path, reference),
        t('repository.merge.done', { label, branch: repository.branch }),
        { key: 'merge', label: t('repository.merge.progress'), detail: t('repository.merge.progressDetail', { label, branch: repository.branch }) },
      )
    } finally {
      releaseOperationLock(mergeOperationLock)
    }
  }
  const handleCherryPickCommit = async (commit: Commit) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.cherryPickRequiresRepository'))
    if (repository.operation) return setRepositoryNotice(t('repository.notice.finishOperationFirst', { label: repository.operation.label }))
    const parents = commit.parents ?? (commit.parent ? [commit.parent] : [])
    const parentDetails = parents.map((hash) => {
      const parentCommit = activeCommits.find((candidate) => candidate.fullHash === hash || candidate.id === hash)
      return {
        hash,
        title: parentCommit?.title ?? t('repository.cherryPick.parentUnavailable'),
        author: parentCommit?.author ?? t('repository.cherryPick.unknownAuthor'),
        time: parentCommit ? formatLocalDateTime(parentCommit.commitTime ?? parentCommit.authorTime ?? parentCommit.time) : '—',
      }
    })
    setCherryPickDialog({ commit, parents: parentDetails })
  }
  const confirmCherryPick = async (mainline?: number) => {
    if (!repository || !cherryPickDialog) return
    await executeRepositoryAction(
      (path) => cherryPickRepositoryCommit(path, cherryPickDialog.commit.fullHash ?? cherryPickDialog.commit.id, mainline),
      t('repository.cherryPick.done', { id: cherryPickDialog.commit.id }),
      { key: 'cherry-pick', label: t('repository.cherryPick.progress', { id: cherryPickDialog.commit.id }), detail: t('repository.cherryPick.progressDetail') },
    )
  }
  const handleResetCommit = async (commit: Commit) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.resetRequiresRepository'))
    if (!await confirm({ title: t('repository.reset.confirmTitle'), message: t('repository.reset.confirmMessage', { branch: repository.branch, id: commit.id }), confirmLabel: t('repository.reset.confirm'), variant: 'danger' })) return
    await executeRepositoryAction((path) => resetRepositoryToCommit(path, commit.fullHash ?? commit.id), t('repository.reset.done', { id: commit.id }))
  }
  const handleUndoLastCommit = async (commit: Commit) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.undoRequiresRepository'))
    if (repository.operation) return setRepositoryNotice(t('repository.notice.finishOperationFirst', { label: repository.operation.label }))
    if (!await confirm({ title: t('repository.undo.confirmTitle'), message: t('repository.undo.confirmMessage', { id: commit.id }), confirmLabel: t('repository.undo.confirm'), variant: 'danger' })) return
    await executeRepositoryAction((path) => undoLastCommit(path), t('repository.undo.done', { id: commit.id }))
    setWorkspaceView('changes')
  }
  const handleRevertCommit = async (commit: Commit) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.revertRequiresRepository'))
    if (repository.operation) return setRepositoryNotice(t('repository.notice.finishOperationFirst', { label: repository.operation.label }))
    const parents = commit.parents ?? (commit.parent ? [commit.parent] : [])
    const mainline = parents.length > 1 ? 1 : undefined
    const mergeHint = parents.length > 1 ? t('repository.revert.mergeHint') : ''
    if (!await confirm({ title: t('repository.revert.confirmTitle'), message: t('repository.revert.confirmMessage', { id: commit.id, mergeHint }), confirmLabel: t('repository.revert.confirm') })) return
    await executeRepositoryAction(
      (path) => revertRepositoryCommit(path, commit.fullHash ?? commit.id, mainline),
      t('repository.revert.done', { id: commit.id }),
      { key: 'revert', label: t('repository.revert.progress', { id: commit.id }), detail: t('repository.revert.progressDetail') },
    )
  }
  const handleRebaseCommit = async (commit: Commit) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.rebaseRequiresRepository'))
    if (repository.operation) return setRepositoryNotice(t('repository.notice.finishOperationFirst', { label: repository.operation.label }))
    setRebaseDialog({ commit: commit.fullHash ?? commit.id, label: commit.id })
  }
  const startRebase = async (onto: string) => {
    if (!repository) return
    await executeRepositoryAction((path) => rebaseRepositoryOnto(path, onto), t('repository.rebase.done', { branch: repository.branch, onto: onto.slice(0, 8) }))
    setRebaseDialog(null)
  }
  const handleTagCommit = async (commit: Commit) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.tagRequiresRepository'))
    const tagName = window.prompt(t('repository.tag.prompt', { id: commit.id }))?.trim()
    if (!tagName) return
    await executeRepositoryAction((path) => createRepositoryTag(path, tagName, commit.fullHash ?? commit.id), t('repository.tag.done', { name: tagName }))
  }
  const handleCompareCommit = (commit: Commit) => {
    setCompareBase(commit.fullHash ?? commit.id)
    setWorkspaceView('compare')
  }
  const handleApplyStash = async (reference: string) => {
    await executeRepositoryAction(
      (path) => applyRepositoryStash(path, reference, false),
      t('repository.stash.applyDone', { reference }),
      { key: 'stash', label: t('repository.stash.applyProgress', { reference }), detail: t('repository.stash.applyDetail') },
    )
  }
  const handlePopStash = async (reference: string) => {
    if (!await confirm({ title: t('repository.stash.popConfirmTitle'), message: t('repository.stash.popConfirmMessage', { reference }), confirmLabel: t('repository.stash.pop') })) return
    await executeRepositoryAction(
      (path) => applyRepositoryStash(path, reference, true),
      t('repository.stash.popDone', { reference }),
      { key: 'stash', label: t('repository.stash.popProgress', { reference }), detail: t('repository.stash.popDetail') },
    )
  }
  const handleDropStash = async (reference: string) => {
    if (!await confirm({ title: t('repository.stash.dropConfirmTitle'), message: t('repository.stash.dropConfirmMessage', { reference }), confirmLabel: t('repository.confirm.delete'), variant: 'danger' })) return
    await executeRepositoryAction(
      (path) => dropRepositoryStash(path, reference),
      t('repository.stash.dropDone', { reference }),
      { key: 'stash', label: t('repository.stash.dropProgress', { reference }), detail: t('repository.stash.dropDetail') },
    )
  }
  const handleStashAll = async () => {
    if (!repository) return setRepositoryNotice(t('menu.notice.stashRequiresRepository'))
    await executeRepositoryAction(
      (path) => createRepositoryStash(path, '', false),
      t('menu.notice.stashDone'),
      { key: 'stash', label: t('menu.notice.stashProgress'), detail: t('menu.notice.stashProgressDetail') },
    )
  }
  const handleSelectStash = (reference: string) => {
    const stash = repository?.stashes.find((item) => item.reference === reference)
    const stashCommit = stash ? activeCommits.find((commit) => commit.fullHash === stash.hash) : undefined
    if (!stashCommit) {
      setRepositoryNotice(t('repository.stash.noGraphNode'))
      return
    }
    setQuery('')
    setBranchFilter([])
    setTimeFilter('all')
    setSelected(stashCommit.id)
    setWorkspaceView('history')
  }
  const handlePullBranch = async (branch: string) => {
    const hasLocalChanges = branch === repository?.branch && Boolean(repository?.files.length)
    await executeRepositoryAction(
      (path) => pullRepositoryBranch(path, branch),
      hasLocalChanges ? t('repository.pull.doneKept', { branch }) : t('repository.pull.doneClean', { branch }),
      { key: 'pull', label: hasLocalChanges ? t('repository.pull.progressCheck') : t('repository.pull.progress', { branch }), detail: hasLocalChanges ? t('repository.pull.progressDetailCheck') : t('repository.pull.progressDetail') },
    )
  }
  const handlePush = async () => {
    await executeRepositoryAction((path) => pushRepository(path), t('repository.push.done', { branch: repository?.branch ?? '' }), { key: 'push', label: t('repository.push.progress', { branch: repository?.branch ?? '' }), detail: t('repository.push.progressDetail') })
  }
  const handleForcePush = async () => {
    setForcePushOpen(false)
    await executeRepositoryAction((path) => pushRepositoryWithLease(path), t('repository.push.forceDone', { branch: repository?.branch ?? '' }), { key: 'push', label: t('repository.push.forceProgress', { branch: repository?.branch ?? '' }), detail: t('repository.push.forceDetail') })
  }
  const handleFetch = useCallback(async () => {
    if (!repository || activeOperation) return
    // 获取中再次点击 = 取消：置位后端取消标志，runner 轮询点 kill 子进程，
    // fetch 命令以「Fetch 已取消」报错经 fetchNow 的 catch 显示为通知。
    if (fetching) {
      void cancelRepositoryFetch(repository.path).catch(() => undefined)
      return
    }
    setActiveOperation({ key: 'fetch', label: t('repository.fetch.progress'), detail: t('repository.fetch.progressDetail') })
    try {
      await fetchNow()
    } finally {
      setActiveOperation((current) => current?.key === 'fetch' ? null : current)
    }
  }, [activeOperation, fetchNow, fetching, repository, t])
  const handleStageAll = async () => {
    if (!repository || !repository.files.length) return
    try {
      // stage/discard 返回的是更新后的文件列表，仓库状态统一走 loadRepository 刷新。
      await stageRepositoryFiles(repository.path, repository.files.map((file) => file.path))
      const snapshot = await loadRepository(repository.path)
      applySnapshot(snapshot, t('shell.dirtyStaged'))
    } catch (error) {
      setRepositoryNotice(error instanceof Error ? error.message : String(error))
    }
  }
  const handleDiscardAll = async () => {
    if (!repository || !repository.files.length) return
    if (!await confirm({ title: t('shell.dirtyDiscardTitle'), message: t('shell.dirtyDiscardMessage', { count: repository.files.length }), confirmLabel: t('shell.dirtyDiscard'), variant: 'danger' })) return
    try {
      await discardRepositoryFiles(repository.path, repository.files.map((file) => file.path))
      const snapshot = await loadRepository(repository.path)
      applySnapshot(snapshot, t('shell.dirtyDiscarded'))
    } catch (error) {
      setRepositoryNotice(error instanceof Error ? error.message : String(error))
    }
  }
  const jumpToCommit = useCallback((id: string) => {
    setSelected(id)
    setInspectorCollapsed(false)
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        document.querySelector<HTMLElement>(`[data-commit-id="${id}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' })
      })
    })
  }, [])
  // ⌘F 搜索浮层：命令 / 分支 / 提交三组结果共用 query 状态，回车定位提交。
  const paletteCommits = useMemo(() => {
    if (!query.trim()) return []
    const pool = activeCommits.filter((commit) => commit.status !== 'working')
    const idSet = new Set(matchingCommitIds(pool, query))
    return pool.filter((commit) => idSet.has(commit.id)).slice(0, 8)
  }, [activeCommits, query])
  const committers = useMemo(
    () => Array.from(new Set(activeCommits.filter((commit) => commit.status !== 'working').map((commit) => committerName(commit)))),
    [activeCommits],
  )
  const openPalette = useCallback(() => {
    setOptionsMenu(null)
    setPaletteOpen(true)
    setPaletteIndex(0)
    setQuery('')
    window.setTimeout(() => paletteInputRef.current?.focus(), 0)
  }, [])
  const closePalette = useCallback(() => setPaletteOpen(false), [])
  useEffect(() => {
    if (!paletteOpen) return
    const closeOnOutsidePointer = (event: PointerEvent) => {
      if (document.querySelector('.search-palette')?.contains(event.target as Node)) return
      closePalette()
    }
    document.addEventListener('pointerdown', closeOnOutsidePointer)
    return () => document.removeEventListener('pointerdown', closeOnOutsidePointer)
  }, [closePalette, paletteOpen])
  const openOptionsFromPalette = useCallback(() => setOptionsMenu({ x: window.innerWidth - 292, y: 64 }), [])
  const handleDeleteBranch = async (branch: string) => {
    if (!repository) return setRepositoryNotice(t('repository.notice.deleteBranchRequiresRepository'))
    const remote = branch.includes('/') && branch.startsWith('origin/')
    if (!await confirm({ title: t('repository.branch.deleteConfirmTitle'), message: t(remote ? 'repository.branch.deleteConfirmRemote' : 'repository.branch.deleteConfirmLocal', { branch }), confirmLabel: t('repository.confirm.delete'), variant: 'danger' })) return
    await executeRepositoryAction((path) => deleteRepositoryBranch(path, branch), t('repository.branch.deleteDone', { branch }))
  }
  const copyText = async (value: string, success: string) => {
    try {
      await navigator.clipboard.writeText(value)
      setRepositoryNotice(success)
    } catch {
      setRepositoryNotice(t('repository.notice.copyFailed'))
    }
  }
  const handleJumpBranch = async (branch: string) => {
    let commit = activeCommits.find((item) => item.branches?.includes(branch))
    if (!commit && repository && !historyLoadInProgress.current) {
      historyLoadInProgress.current = true
      setActiveOperation({ key: 'history', label: t('repository.jump.locatingBranch'), detail: t('repository.jump.locatingDetail', { name: branch }) })
      try {
        let guard = 0
        while (!commit && historyStreamHasMore.current && guard < 400) {
          guard += 1
          const page = await loadNextHistoryPage()
          if (!page) break
          commit = mergeHistoryStreamCommits(repository.commits, historyStreamExtras.current)
            .find((item) => item.branches?.includes(branch))
        }
      } finally {
        historyLoadInProgress.current = false
        setActiveOperation((current) => current?.key === 'history' ? null : current)
      }
    }
    if (!commit) {
      setRepositoryNotice(t('repository.jump.branchNotFound', { name: branch }))
      return
    }
    setRepositoryManagerOpen(false)
    setWorkspaceView('history')
    setQuery('')
    setBranchFilter([])
    setTimeFilter('all')
    setSelected(commit.id)
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        document.querySelector<HTMLElement>(`[data-commit-id="${commit.id}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' })
      })
    })
  }

  const handleJumpTag = (tag: string) => {
    const commit = activeCommits.find((item) => item.branches?.includes(tag))
    if (!commit) {
      setRepositoryNotice(t('repository.jump.tagNotFound', { name: tag }))
      return
    }
    setWorkspaceView('history')
    setQuery('')
    setBranchFilter([])
    setTimeFilter('all')
    setSelected(commit.id)
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        document.querySelector<HTMLElement>(`[data-commit-id="${commit.id}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' })
      })
    })
  }
  const openPreferences = (page: PreferencesPage) => {
    setPreferencesPage(page)
    setPreferencesOpen(true)
  }

  const runMenuAction = (id: string) => {
    const recentIndex = menuRecentIndex(id)
    if (recentIndex !== null) {
      const recent = recentRepositories[recentIndex]
      if (recent) void handleOpenRepositoryPath(recent.path)
      return
    }
    const handler = menuActionHandlers[id as keyof typeof menuActionHandlers]
    if (!handler) return
    const selectedReference = selectedCommitBase.fullHash ?? selectedCommitBase.id
    const canOperateOnSelection = !selectedWorkingTree && !selectedStashReference && selectedCommitBase.id !== '—'
    const selectView = (view: WorkspaceView) => {
      setRepositoryManagerOpen(false)
      setWorkspaceView(view)
    }
    const actions: Record<string, (() => void) | undefined> = {
      'new-repository': () => setRepositoryManagerOpen(true),
      'open-repository': () => void handleOpenRepository(),
      'clone-repository': () => setRepositoryManagerOpen(true),
      'close-repository': () => setRepositoryManagerOpen(true),
      'check-updates': () => openPreferences('updates'),
      'preferences': () => openPreferences('general'),
      'find': () => {
        if (repositoryManagerOpen || !repository) {
          document.querySelector<HTMLInputElement>('.repository-catalog-search input')?.focus()
          return
        }
        setWorkspaceView('history')
        openPalette()
      },
      'find-next': () => setSearchAction((current) => ({ sequence: current.sequence + 1, direction: 1 })),
      'find-previous': () => setSearchAction((current) => ({ sequence: current.sequence + 1, direction: -1 })),
      'search-repository': () => setWorkspaceView('search'),
      'toggle-word-wrap': () => setPreference('wordWrap', !preferences.wordWrap),
      'diff-unified': () => setPreference('diffLayout', 'unified'),
      'diff-split': () => setPreference('diffLayout', 'split'),
      'toggle-show-whitespace': () => setPreference('showWhitespace', !preferences.showWhitespace),
      'font-increase': () => setPreference('diffFontSize', preferences.diffFontSize + 1),
      'font-decrease': () => setPreference('diffFontSize', preferences.diffFontSize - 1),
      'font-reset': () => setPreference('diffFontSize', 12),
      'view-history': () => selectView('history'),
      'view-changes': () => selectView('changes'),
      'view-stash': () => selectView('stash'),
      'view-recovery': () => selectView('recovery'),
      'view-search': () => selectView('search'),
      'view-tree': () => selectView('tree'),
      'view-compare': () => { setCompareBase(null); selectView('compare') },
      'view-merge': () => selectView('merge'),
      'view-terminal': () => selectView('terminal'),
      'toggle-sidebar': () => setSidebarCollapsed((value) => !value),
      'toggle-inspector': () => setInspectorCollapsed((value) => !value),
      'theme-light': () => setPreference('theme', 'light'),
      'theme-dark': () => setPreference('theme', 'dark'),
      'language-zh': () => setLanguage('zh'),
      'language-en': () => setLanguage('en'),
      'reload': () => window.location.reload(),
      'fetch': () => void handleFetch(),
      'pull': () => { if (repository) void handlePullBranch(repository.branch) },
      'push': () => void handlePush(),
      'commit': () => selectView('changes'),
      'undo-last-commit': () => { if (currentBranchHead) void handleUndoLastCommit(currentBranchHead) },
      'create-branch': () => openCreateBranchDialog(),
      'stash-all': () => void handleStashAll(),
      'show-remotes': () => selectView('remotes'),
      'show-tags': () => selectView('tags'),
      'show-worktrees': () => { setStructureSelection({ kind: 'worktrees' }); selectView('structure') },
      'show-submodules': () => { setStructureSelection({ kind: 'submodules' }); selectView('structure') },
      'show-lfs': () => selectView('lfs'),
      'show-gitflow': () => selectView('gitflow'),
      'merge': () => { if (canOperateOnSelection) void handleMergeReference(selectedReference, t('menu.notice.mergeCommit', { id: selectedCommitBase.id })) },
      'rebase': () => { if (canOperateOnSelection) void handleRebaseCommit(selectedCommitBase) },
      'cherry-pick': () => { if (canOperateOnSelection) void handleCherryPickCommit(selectedCommitBase) },
      'revert': () => { if (canOperateOnSelection) void handleRevertCommit(selectedCommitBase) },
      'reset': () => { if (canOperateOnSelection) void handleResetCommit(selectedCommitBase) },
      'continue-operation': () => {
        if (!repository?.operation) return
        void executeRepositoryAction((path) => continueRepositoryOperation(path), t('menu.notice.continueDone'))
      },
      'skip-operation': () => {
        if (!repository?.operation) return
        void executeRepositoryAction((path) => skipRepositoryOperation(path), t('menu.notice.skipDone'))
      },
      'abort-operation': () => {
        if (!repository?.operation) return
        void (async () => {
          if (!await confirm({ title: t('menu.notice.abortTitle'), message: t('menu.notice.abortMessage'), confirmLabel: t('menu.notice.abortConfirm'), variant: 'danger' })) return
          await executeRepositoryAction((path) => abortRepositoryOperation(path), t('menu.notice.abortDone'))
        })()
      },
      'show-shortcuts': () => setShortcutOpen(true),
      'open-docs': () => { window.open('https://github.com/ViewWay/mySmartGit', '_blank', 'noopener') },
      'report-issue': () => { window.open('https://github.com/ViewWay/mySmartGit/issues/new', '_blank', 'noopener') },
    }
    actions[handler]?.()
  }

  const menuLabels = useMemo(() => buildMenuLabels(language), [language])
  const menuState = useMemo<NativeMenuState>(() => ({
    language,
    hasRepository: Boolean(repository),
    busy: Boolean(activeOperation) || fetching || openingRepository,
    operation: Boolean(repository?.operation),
    hasSelection: Boolean(selected) && !selectedWorkingTree && !selectedStashReference && selectedCommitBase.id !== '—',
    sidebarVisible: !sidebarCollapsed,
    inspectorVisible: !inspectorCollapsed,
    diffLayout: preferences.diffLayout,
    wordWrap: preferences.wordWrap,
    showWhitespace: preferences.showWhitespace,
    diffFontSize: preferences.diffFontSize,
    theme,
    recent: recentRepositories.map((entry) => ({ path: entry.path, name: entry.name })),
  }), [activeOperation, fetching, inspectorCollapsed, language, openingRepository, preferences, recentRepositories, repository, selected, selectedCommitBase.id, selectedStashReference, selectedWorkingTree, sidebarCollapsed, theme])
  useNativeMenu(runMenuAction, menuLabels, menuState)

  const beginPanelResize = (panel: 'sidebar' | 'inspector', event: React.PointerEvent<HTMLSpanElement>) => {
    event.preventDefault()
    const startX = event.clientX
    const startWidth = panel === 'sidebar' ? sidebarWidth : inspectorWidth
    setPanelResizing(panel)
    const onMove = (moveEvent: PointerEvent) => {
      const delta = moveEvent.clientX - startX
      if (panel === 'sidebar') setSidebarWidth(Math.min(360, Math.max(200, startWidth + delta)))
      else setInspectorWidth(Math.min(520, Math.max(300, startWidth - delta)))
    }
    const onUp = () => {
      setPanelResizing(null)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }
  const beginDetailsResize = (event: React.PointerEvent<HTMLSpanElement>) => {
    event.preventDefault()
    const startY = event.clientY
    const startHeight = detailsHeight
    setPanelResizing('details')
    const onMove = (moveEvent: PointerEvent) => setDetailsHeight(Math.min(560, Math.max(230, startHeight + moveEvent.clientY - startY)))
    const onUp = () => {
      setPanelResizing(null)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
  }
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (document.querySelector('.repository-add-dialog')) return
      const modifier = event.metaKey || event.ctrlKey
      if (modifier && !event.altKey && !event.shiftKey && event.key.toLowerCase() === 'p') {
        event.preventDefault()
        if (repositoryManagerOpen || !repository) {
          document.querySelector<HTMLInputElement>('.repository-catalog-search input')?.focus()
        } else {
          setSidebarCollapsed(false)
          setRepositorySwitcherSignal((current) => current + 1)
        }
      }
      if (modifier && event.key === '/') { event.preventDefault(); setPreference('theme', nextThemePreference[preferences.theme]) }
      if (isTauriRuntime()) {
        const key = event.key.toLowerCase()
        const nativeMenuShortcut = (modifier && !event.altKey && !event.shiftKey && ['n', 'o', 'f', 'b', 'g', 'r', ',', '=', '-', '0'].includes(key))
          || (modifier && event.shiftKey && !event.altKey && ['o', 'w', 'f', 'g', 'p'].includes(key))
          || (modifier && event.altKey && !event.shiftKey && key === 'p')
          || (modifier && event.key === 'Enter')
        // The native menu owns these accelerators; letting them run here would fire twice.
        if (nativeMenuShortcut) return
      }
      if (repositoryManagerOpen || !repository) {
        if (modifier && !event.shiftKey && event.key.toLowerCase() === 'f') { event.preventDefault(); document.querySelector<HTMLInputElement>('.repository-catalog-search input')?.focus() }
        return
      }
      if (modifier && event.key.toLowerCase() === 'f') { event.preventDefault(); openPalette(); return }
      if (modifier && event.shiftKey && event.key.toLowerCase() === 'f') { event.preventDefault(); void handleFetch() }
      if (modifier && event.key === 'Enter') { event.preventDefault(); setWorkspaceView('changes') }
      if (event.key.toLowerCase() === 'w' && !modifier && document.activeElement?.tagName !== 'INPUT') { setWideDiff((value) => !value) }
      if (event.key.toLowerCase() === 't' && !modifier && document.activeElement?.tagName !== 'INPUT') {
        setWorkspaceView((current) => current === 'history' ? 'changes' : 'history')
      }
      if (event.key === '?' && !modifier) { setShortcutOpen((value) => !value) }
      if (event.key === 'Escape') { setShortcutOpen(false); setHistoryTarget(null); setHistoryConflictPath(null); setDiffFile(null); setWideDiff(false); setOptionsMenu(null) }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [handleFetch, openPalette, preferences.theme, repositoryManagerOpen, repository])
  const inspectorVisible = workspaceView === 'history' && !inspectorCollapsed && !(wideDiff && diffFile !== null)
  const timeFilterLabels: Record<TimeFilter, string> = { all: t('history.filter.time.all'), day: t('history.filter.time.day'), week: t('history.filter.time.week'), month: t('history.filter.time.month') }
  const branchFilterLabel = branchFilter.length === 0 ? t('history.filter.branchAll') : branchFilter.length === 1 ? branchFilter[0] : t('history.filter.branchSelected', { count: branchFilter.length })
  const selectViewForPalette = (view: WorkspaceView) => {
    setRepositoryManagerOpen(false)
    setWorkspaceView(view)
  }
  const paletteQuery = query.trim().toLocaleLowerCase()
  const paletteCommands = ([
    { key: 'fetch', icon: ChevronsDown, label: t('shell.fetch'), run: () => void handleFetch() },
    { key: 'pull', icon: ArrowDown, label: t('shell.pull'), run: () => { if (repository) void handlePullBranch(repository.branch) } },
    { key: 'push', icon: ArrowUp, label: t('shell.push'), run: () => void handlePush() },
    { key: 'branch', icon: GitBranchPlus, label: t('shell.newBranch'), run: () => openCreateBranchDialog() },
    { key: 'stash', icon: Archive, label: t('shell.toolbarStash'), run: () => void handleStashAll() },
    { key: 'changes', icon: FileDiff, label: t('tab.changes'), run: () => selectViewForPalette('changes') },
    { key: 'historyEdit', icon: ListTodo, label: t('tab.historyEdit'), run: () => setHistoryEditOpen(true) },
    { key: 'options', icon: SlidersHorizontal, label: t('shell.optionsTitle'), run: openOptionsFromPalette },
    { key: 'projects', icon: FolderGit2, label: t('nav.repositories'), run: () => setRepositoryManagerOpen(true) },
    { key: 'preferences', icon: Settings2, label: t('menu.app.preferences'), run: () => openPreferences('general') },
  ] as Array<{ key: string; icon: typeof Search; label: string; run: () => void }>).filter((item) => !paletteQuery || item.label.toLocaleLowerCase().includes(paletteQuery)).slice(0, 8)
  const paletteBranches = paletteQuery
    ? availableBranches.filter((branch) => branch.toLocaleLowerCase().includes(paletteQuery)).slice(0, 6)
    : []
  const paletteRuns: Array<() => void> = [
    ...paletteCommands.map((item) => () => { closePalette(); item.run() }),
    ...paletteBranches.map((branch) => () => { closePalette(); void handleJumpBranch(branch) }),
    ...paletteCommits.map((commit) => () => { closePalette(); jumpToCommit(commit.id) }),
  ]
  const paletteCommandOffset = 0
  const paletteBranchOffset = paletteCommands.length
  const paletteCommitOffset = paletteCommands.length + paletteBranches.length
  return <main className={`app-shell ${resolvedTheme === 'light' ? 'theme-light' : ''} ${panelResizing === 'details' ? 'panel-resizing-vertical' : panelResizing ? 'panel-resizing' : ''}`}>
    {repository && !repositoryManagerOpen && <>
      <div className={`sidebar-shell ${sidebarCollapsed ? 'collapsed' : ''}`} style={{ width: sidebarCollapsed ? 0 : sidebarWidth, flexBasis: sidebarCollapsed ? 0 : sidebarWidth }}>
        <Sidebar repository={repository} structureRepository={structureRepository} openingRepository={openingRepository} structureSelection={structureSelection} onOpenRepository={handleOpenRepository} onOpenRepositoryPath={handleOpenRepositoryPath} onOpenSubmodulePath={handleOpenSubmodulePath} onCreateBranch={openCreateBranchDialog} onDeleteBranchPrefix={(prefix) => void handleDeleteBranchPrefix(prefix)} onJumpBranch={handleJumpBranch} onSwitchBranch={(branch) => void handleSwitchBranch(branch)} onPullBranch={(branch) => void handlePullBranch(branch)} onMergeBranch={(branch) => void handleMergeReference(branch)} onDeleteBranch={(branch) => void handleDeleteBranch(branch)} onCopyBranch={(branch) => void copyText(branch, t('shell.copiedBranch', { branch }))} onSelectView={(view) => { setRepositoryManagerOpen(false); setWorkspaceView(view) }} onSelectStructure={(selection) => { setRepositoryManagerOpen(false); setStructureSelection(selection); setWorkspaceView('structure') }} onToggle={() => setSidebarCollapsed(!sidebarCollapsed)} sidebarGroups={sidebarGroups} onToggleGroup={(key) => setSidebarGroups((value) => ({ ...value, [key]: !value[key] }))} onSelectStash={handleSelectStash} workspaceView={workspaceView} onOpenMore={(anchor) => setToolsMenu(anchor)}/>
      </div>
      <span className={`panel-resizer sidebar-resizer ${sidebarCollapsed ? 'hidden' : ''} ${panelResizing === 'sidebar' ? 'active' : ''}`} role="separator" aria-label={t('shell.sidebarResizer')} onPointerDown={(event) => beginPanelResize('sidebar', event)}/>
    </>}
    <div className={`workspace ${repository && !repositoryManagerOpen ? '' : 'empty-repository'}`}>
      {repository && !repositoryManagerOpen && <header className={`titlebar ${isMacPlatform && sidebarCollapsed ? 'mac-lights' : ''}`} data-tauri-drag-region>
        <div className="titlebar-leading">
          {sidebarCollapsed && <Button variant="icon" className="titlebar-expand" onClick={() => setSidebarCollapsed(false)} title={t('common.expandSidebar')} aria-label={t('common.expandSidebar')}><PanelLeftOpen size={16}/></Button>}
          <RepositoryQuickSwitcher variant="titlebar" favorites={favoriteRepositories} onToggleFavorite={toggleFavorite} onManageRepositories={() => setRepositoryManagerOpen(true)} repository={repository} parentRepository={parentRepository} recentRepositories={recentRepositories} openingRepository={openingRepository} openSignal={repositorySwitcherSignal} onOpenRepository={handleOpenRepository} onOpenRepositoryPath={handleOpenRepositoryPath} onOpenSubmodulePath={handleOpenSubmodulePath} onReturnToParentRepository={handleReturnToParentRepository}/>
        </div>
        {(parentRepository || rootRepository) && <div className="branch-context branch-context-chips">{parentRepository && <button className="parent-repository-chip" onClick={() => void handleReturnToParentRepository()} title={t('shell.parentRepoTitle', { path: parentRepository.path })}><ArrowLeft size={13}/><Box size={13}/><span>{parentRepository.name}</span></button>}{rootRepository && <button className="parent-repository-chip root-repository-chip" onClick={() => void handleReturnToRootRepository()} title={t('shell.rootRepoTitle', { path: rootRepository.path })}><FolderGit2 size={13}/><span>{t('shell.rootRepoLabel', { name: rootRepository.name })}</span></button>}</div>}
        <div className="titlebar-caps">
          <button className="cap" onClick={openPalette} title={t('shell.searchPaletteTitle')} aria-label={t('shell.searchPaletteTitle')}><Search size={16}/></button>
          <button className="cap cap-quick-pull" onClick={() => repository && void handlePullBranch(repository.branch)} disabled={!repository || Boolean(activeOperation) || Boolean(repository.operation)} title={repository?.operation ? t('shell.finishOperationFirstTitle') : repository?.behind ? t('shell.pullTitleBehind', { count: repository.behind }) : t('shell.pullTitle')} aria-label={t('shell.pull')}>
            {Boolean(repository?.behind) && <span className="cap-count">{repository!.behind}</span>}
            {activeOperation?.key === 'pull' ? <RefreshCw size={16} className="spin"/> : <CloudDownload size={16}/>}
          </button>
          {repository.operation && <button className="cap cap-operation" onClick={() => setWorkspaceView('operation')} title={t('tab.operationTitle')}><CircleDot size={15}/><span>{repository.operation.label}{repository.operation.conflicts.length ? ` · ${t('shell.operationConflicts', { count: repository.operation.conflicts.length })}` : ''}</span></button>}
          <div className="cap-group">
            <button onClick={() => openCreateBranchDialog()} disabled={!repository || Boolean(activeOperation) || Boolean(repository.operation)} title={t('shell.newBranchTitle')} aria-label={t('shell.newBranch')}><GitBranchPlus size={16}/></button>
            <button onClick={() => void handleStashAll()} disabled={!repository || Boolean(activeOperation) || Boolean(repository.operation)} title={t('shell.toolbarStashTitle')} aria-label={t('shell.toolbarStash')}><Archive size={16}/></button>
          </div>
          <button className={`cap ${optionsMenu ? 'open' : ''}`} onClick={(event) => { const rect = event.currentTarget.getBoundingClientRect(); setOptionsMenu(optionsMenu ? null : { x: Math.max(8, rect.right - 272), y: rect.bottom + 6 }) }} title={t('shell.optionsTitle')} aria-label={t('shell.optionsTitle')} aria-haspopup="dialog" aria-expanded={Boolean(optionsMenu)}><SlidersHorizontal size={16}/></button>
          <div className="cap-group">
            <button onClick={() => void handleFetch()} disabled={!repository || Boolean(activeOperation)} title={fetching ? t('shell.cancelFetchTitle') : t('shell.fetchTitle')} aria-label={t('shell.fetch')}>{fetching ? <RefreshCw size={16} className="spin"/> : <ChevronsDown size={16}/>}</button>
            <button onClick={() => repository && void handlePullBranch(repository.branch)} disabled={!repository || Boolean(activeOperation) || Boolean(repository.operation)} title={repository?.operation ? t('shell.finishOperationFirstTitle') : t('shell.pullTitle')} aria-label={t('shell.pull')}>{activeOperation?.key === 'pull' ? <RefreshCw size={16} className="spin"/> : <ArrowDown size={16}/>}</button>
            <button onClick={() => void handlePush()} disabled={!repository || Boolean(activeOperation) || Boolean(repository.operation)} title={repository?.operation ? t('shell.finishOperationFirstTitle') : repository?.ahead ? t('shell.pushTitleAhead', { count: repository.ahead }) : t('shell.pushTitle')} aria-label={t('shell.push')}>{activeOperation?.key === 'push' ? <RefreshCw size={16} className="spin"/> : <ArrowUp size={16}/>}{Boolean(repository?.ahead) && <span className="cap-count cap-count-push">{repository!.ahead}</span>}</button>
          </div>
        </div>
      </header>}
      {repository && !repositoryManagerOpen ? <>
      {toolsMenu && <ContextMenu x={toolsMenu.x} y={toolsMenu.y} onClose={() => setToolsMenu(null)}>
        <div className="context-menu-title"><Ellipsis size={13}/><span>{t('shell.toolsMenuTitle')}</span></div>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('merge') }}><GitMerge size={14}/><span>{t('tab.merge')}</span></button>
        <button onClick={() => { setToolsMenu(null); setHistoryEditOpen(true) }} disabled={Boolean(repository.operation) || Boolean(activeOperation)}><ListTodo size={14}/><span>{t('tab.historyEdit')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('stash') }}><Archive size={14}/><span>{t('tab.stash')}</span></button>
        <div className="context-menu-separator"/>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('remotes') }}><Cloud size={14}/><span>{t('nav.remotes')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('tags') }}><Tag size={14}/><span>{t('nav.tags')}</span></button>
        <button onClick={() => { setToolsMenu(null); setStructureSelection({ kind: 'worktrees' }); setRepositoryManagerOpen(false); setWorkspaceView('structure') }}><FolderGit2 size={14}/><span>{t('menu.repo.worktrees')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('lfs') }}><Box size={14}/><span>{t('nav.lfs')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('gitflow') }}><GitFork size={14}/><span>{t('nav.gitflow')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('credentials') }}><KeyRound size={14}/><span>{t('nav.credentials')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('hosting') }}><GitPullRequest size={14}/><span>{t('nav.hosting')}</span></button>
        <button onClick={() => { setToolsMenu(null); setRepositoryManagerOpen(false); setWorkspaceView('terminal') }}><SquareTerminal size={14}/><span>{t('nav.terminal')}</span></button>
        <div className="context-menu-separator"/>
        <button onClick={() => { setToolsMenu(null); setForcePushOpen(true) }} disabled={!repository || Boolean(activeOperation) || Boolean(repository.operation)}><AlertTriangle size={14}/><span>{t('shell.forcePush')}</span></button>
        <button onClick={() => { setToolsMenu(null); setCommandLogOpen(true) }}><TerminalSquare size={14}/><span>{t('nav.commandLog')}</span></button>
        <button onClick={() => { setToolsMenu(null); setGitConfigOpen(true) }}><Settings2 size={14}/><span>{t('nav.gitConfig')}</span></button>
        <button onClick={() => { setToolsMenu(null); openPreferences('updates') }}><Download size={14}/><span>{t('nav.updates')}</span></button>
        <button onClick={() => { setToolsMenu(null); openPreferences('general') }}><Settings2 size={14}/><span>{t('menu.app.preferences')}</span></button>
      </ContextMenu>}
      {optionsMenu && <ContextMenu x={optionsMenu.x} y={optionsMenu.y} onClose={() => setOptionsMenu(null)} className="options-menu">
        <div className="context-menu-title"><SlidersHorizontal size={13}/><span>{t('shell.optionsTitle')}</span></div>
        <div className="options-section">
          <div className="options-head">{t('shell.optionsColumns')}</div>
          <label className="options-row"><input type="checkbox" checked={visibleColumns.time !== false} onChange={(event) => setVisibleColumns((value) => ({ ...value, time: event.target.checked }))}/><span>{t('history.column.time')}</span></label>
          <label className="options-row"><input type="checkbox" checked={visibleColumns.hash} onChange={(event) => setVisibleColumns((value) => ({ ...value, hash: event.target.checked }))}/><span>Hash</span></label>
          <label className="options-row"><input type="checkbox" checked={visibleColumns.committer ?? true} onChange={(event) => setVisibleColumns((value) => ({ ...value, committer: event.target.checked }))}/><span>{t('history.column.committer')}</span></label>
        </div>
        <div className="options-section">
          <div className="options-head">{t('history.filter.byBranch')}</div>
          <div className="options-scroll">
            <label className="options-row"><input type="checkbox" checked={branchFilter.length === 0} onChange={() => setBranchFilter([])}/><span>{t('history.filter.branchAll')}</span></label>
            {availableBranches.map((branch) => <label className="options-row" key={branch}><input type="checkbox" checked={branchFilter.includes(branch)} onChange={() => setBranchFilter((values) => toggleFilterValue(values, branch))}/><span>{branch}</span></label>)}
          </div>
        </div>
        <div className="options-section">
          <div className="options-head">{t('history.filter.committerMulti')}</div>
          <div className="options-scroll">
            <label className="options-row"><input type="checkbox" checked={committerFilter.length === 0} onChange={() => setCommitterFilter([])}/><span>{t('history.filter.allCommitters')}</span></label>
            {committers.map((committer) => <label className="options-row" key={committer}><input type="checkbox" checked={committerFilter.includes(committer)} onChange={() => setCommitterFilter((values) => toggleFilterValue(values, committer))}/><span>{committer}</span></label>)}
          </div>
        </div>
        <div className="options-section">
          <div className="options-head">{t('history.filter.byTime')}</div>
          <div className="options-segment">{(['all', 'day', 'week', 'month'] as TimeFilter[]).map((value) => <button className={timeFilter === value ? 'active' : ''} key={value} onClick={() => setTimeFilter(value)}>{timeFilterLabels[value]}</button>)}</div>
        </div>
        <div className="options-section">
          <div className="options-head">{t('shell.optionsHistory')}</div>
          <button className="options-action" onClick={() => { setOptionsMenu(null); setHistoryEditOpen(true) }} disabled={Boolean(repository.operation) || Boolean(activeOperation)}><ListTodo size={14}/><span>{t('tab.historyEdit')}</span></button>
          <button className="options-action" onClick={() => { setOptionsMenu(null); if (currentBranchHead) void handleUndoLastCommit(currentBranchHead) }} disabled={!currentBranchHead || Boolean(repository.operation) || Boolean(activeOperation)}><Undo2 size={14}/><span>{t('shell.undoLastCommit')}</span></button>
        </div>
      </ContextMenu>}
      <div className={`workspace-grid ${wideDiff && diffFile !== null ? 'diff-wide' : ''} ${inspectorCollapsed ? 'inspector-collapsed' : ''}`} style={{ gridTemplateColumns: `minmax(0, 1fr) ${inspectorVisible ? 1 : 0}px ${inspectorVisible ? inspectorWidth : 0}px` }}>
        {workspaceView === 'history' && <section className="history-pane">
          <CommitList key={repository.path} commits={activeCommits} selected={selected} onSelect={jumpToCommit} query={query} searchMode={searchMode} searchAction={searchAction} onSearchSummaryChange={handleSearchSummaryChange} branchFilter={branchFilter} timeFilter={timeFilter} committerFilter={committerFilter} visibleColumns={visibleColumns} currentBranch={repository.branch} remoteBranches={repository.remoteBranches} branchTracking={repository.branchTracking} tags={repository.tags} stashReferences={stashReferences} inspectorCollapsed={inspectorCollapsed} onToggleInspector={() => setInspectorCollapsed((value) => !value)} onMergeCommit={(commit) => { const remote = commit.branches?.find((reference) => repository.remoteBranches.includes(reference) || repository.remoteBranches.includes(reference.replace(/^refs\/remotes\//, ''))); const normalized = remote?.replace(/^refs\/remotes\//, ''); void handleMergeReference(remote ?? commit.fullHash ?? commit.id, remote ? t('history.mergeBranchLabel', { name: normalized ?? '' }) : t('history.mergeCommitLabel', { id: commit.id })) }} onCherryPickCommit={(commit) => void handleCherryPickCommit(commit)} onResetCommit={(commit) => void handleResetCommit(commit)} onRevertCommit={(commit) => void handleRevertCommit(commit)} onRebaseCommit={(commit) => void handleRebaseCommit(commit)} onTagCommit={(commit) => void handleTagCommit(commit)} onCompareCommit={handleCompareCommit} onCopyCommit={(commit, mode) => void copyText(mode === 'hash' ? commit.fullHash ?? commit.id : formatCommitClipboard(commit, t), mode === 'hash' ? (commit.status === 'stash' ? t('history.copiedStashHash', { id: commit.id }) : t('history.copiedCommitHash', { id: commit.id })) : (commit.status === 'stash' ? t('history.copiedStashMessage') : t('history.copiedCommitMessage', { id: commit.id })))} onApplyStash={(reference) => void handleApplyStash(reference)} onPopStash={(reference) => void handlePopStash(reference)} onDropStash={(reference) => void handleDropStash(reference)} historyStream={historyStream} onLoadMoreHistory={() => { void loadNextHistoryPage() }}/>
          {repository.files.length > 0 && <div className="dirty-capsule" role="status">
            <FileDiff size={16}/>
            <span className="dirty-label">{t('shell.dirtyCount', { count: repository.files.length })}</span>
            <button onClick={() => void handleStageAll()}>{t('shell.stageAll')}</button>
            <button onClick={() => void handleDiscardAll()}>{t('shell.dirtyDiscard')}</button>
            <button className="dirty-primary" onClick={() => setWorkspaceView('changes')}>{t('menu.repo.commit')}</button>
          </div>}
          {diffFile !== null && <div className="history-diff-overlay"><DiffPanel files={selectedCommitFiles} repositoryPath={repository.path} wide={wideDiff} onWideChange={setWideDiff} initialFile={diffFile} onActiveFileChange={setDiffFile} hideFileList loadRows={loadSelectedCommitDiff} loadImageDiff={selectedWorkingTree ? undefined : (filePath) => loadImageFileDiff(repository.path, selectedCommit.parents?.[0] ?? selectedCommit.parent ?? selectedStatsKey, selectedCommitBase.id, filePath)} onOpenFileExternally={(filePath) => { void openRevisionFileExternally(repository.path, selectedCommitBase.id, filePath).then(() => setRepositoryNotice(t('shell.exportedCopy', { path: filePath }))).catch((reason) => setRepositoryNotice(String(reason))) }} onOpenLineHistory={(path, line, side) => setHistoryTarget({ path, line, tab: 'line', revision: selectedWorkingTree ? (side === 'old' ? selectedCommit.parent : undefined) : side === 'old' ? (selectedCommit.parents?.[0] ?? selectedCommit.parent ?? selectedStatsKey) : selectedStatsKey })} review={commitReviewWiring} onClose={() => { setDiffFile(null); setWideDiff(false) }}/></div>}
          {historyConflictPath && repository.operation && <div className="history-diff-overlay history-operation-overlay"><Suspense fallback={<section className="workspace-empty"><RefreshCw className="spin" size={28}/><strong>{t('shell.loadingConflictEditor')}</strong></section>}><OperationPanel repository={repository} onSnapshot={handleSnapshot} onNotice={setRepositoryNotice} initialPath={historyConflictPath} onReturnToChanges={() => { setHistoryConflictPath(null); setOperationPath(null) }} onClose={() => { setHistoryConflictPath(null); setOperationPath(null) }}/></Suspense></div>}
        </section>}
        {workspaceView === 'compare' && <ComparePanel repository={repository} initialBase={compareBase ?? undefined} initialTarget={compareBase ? repository?.branch : undefined} onNotice={setRepositoryNotice}/>} 
        {workspaceView === 'merge' && <MergeQueuePanel repository={repository} onNotice={setRepositoryNotice} onSwitchBranch={handleSwitchBranch}/>} 
        {workspaceView === 'lfs' && <LfsPanel repositoryPath={repository.path} confirm={confirm} onNotice={setRepositoryNotice} onChanged={refreshRepositorySnapshot}/>}
        {workspaceView === 'gitflow' && <GitflowPanel repositoryPath={repository.path} confirm={confirm} onNotice={setRepositoryNotice} onChanged={refreshRepositorySnapshot}/>}
        {workspaceView === 'credentials' && <CredentialsPanel repositoryPath={repository.path} confirm={confirm} onNotice={setRepositoryNotice}/>}
        {workspaceView === 'hosting' && <HostingPanel repositoryPath={repository.path} confirm={confirm} onNotice={setRepositoryNotice}/>}
        {workspaceView === 'terminal' && <TerminalPanel repositoryPath={repository.path} onNotice={setRepositoryNotice}/>}
         {workspaceView === 'operation' && <Suspense fallback={<section className="workspace-empty"><RefreshCw className="spin" size={28}/><strong>{t('shell.loadingConflictEditor')}</strong><span>{t('shell.loadingConflictEditorHint')}</span></section>}><OperationPanel repository={repository} onSnapshot={handleSnapshot} onNotice={setRepositoryNotice} initialPath={operationPath} onReturnToChanges={() => setWorkspaceView('changes')} onClose={() => setWorkspaceView('history')}/></Suspense>}
        {workspaceView === 'changes' && <section className="tool-page">
          <div className="tool-page-header">
            <button className="tool-page-back" onClick={() => setWorkspaceView('history')} title={t('common.back')} aria-label={t('common.back')}><ArrowLeft size={16}/></button>
            <b>{t('tab.changes')}</b>
            <small>{t('tab.changesTitle')}</small>
          </div>
          <StagingPage
            repository={repository}
            undoCommitMessage={undoCommitMessage}
            onSnapshot={handleSnapshot}
            onNotice={setRepositoryNotice}
            onOperationChange={(label) => setActiveOperation(label ? { key: 'commit', label, detail: t('shell.commitOperationDetail') } : null)}
             onOpenHistory={(path, tab) => setHistoryTarget({ path, tab })}
             onOpenLineHistory={(path, line) => setHistoryTarget({ path, line, tab: 'line', revision: 'HEAD' })}
             onOpenConflict={(path) => { setOperationPath(path); setHistoryConflictPath(path); setSelected(WORKING_TREE_COMMIT_ID); setWorkspaceView('history') }}
           />
        </section>}
        {workspaceView === 'stash' && <StashPage repository={repository} onSelectStash={handleSelectStash} onSnapshot={(snapshot) => {
          handleSnapshot(snapshot)
          if (snapshot.operation) {
            setOperationPath(snapshot.operation.conflicts[0] ?? null)
            setSelected(WORKING_TREE_COMMIT_ID)
            setInspectorCollapsed(false)
            setWorkspaceView('history')
          }
        }} onNotice={setRepositoryNotice}/>}
        {workspaceView === 'remotes' && (
          <RemotePanel repository={repository} onSnapshot={handleSnapshot} onNotice={setRepositoryNotice}/>
        )}
        {workspaceView === 'recovery' && <RecoveryPage repository={repository} onSnapshot={(snapshot) => { handleSnapshot(snapshot) }} onNotice={setRepositoryNotice}/>}
        {workspaceView === 'search' && <SearchPage repository={repository} onSnapshot={handleSnapshot} onNotice={setRepositoryNotice} onSelectCommit={(hash) => { setSelected(hash); setWorkspaceView('history') }}/>}
        {workspaceView === 'tree' && repository && <CommitTreeBrowser repositoryPath={repository.path} reference={selectedCommitBase.id} onOpenExternally={(filePath) => { void openRevisionFileExternally(repository.path, selectedCommitBase.id, filePath).then(() => setRepositoryNotice(t('shell.exportedCopy', { path: filePath }))).catch((reason) => setRepositoryNotice(String(reason))) }} onOpenHistory={(filePath) => setHistoryTarget({ path: filePath, tab: 'history' })} onCopyPath={(path) => void copyText(path, t('repository.tree.copiedPath', { path }))} onCopyName={(name) => void copyText(name, t('repository.tree.copiedName', { name }))}/>}
        {(workspaceView === 'structure' || workspaceView === 'tags') && (
          <RepositoryStructurePanel
            repository={structureRepository ?? repository}
            activePath={repository.path}
            view={workspaceView}
            selection={structureSelection}
            onOpenPath={(path, kind) => void (kind === 'submodule' ? handleOpenSubmodulePath(path) : handleOpenRepositoryPath(path))}
            onOpenTag={handleJumpTag}
            query={query}
            onSnapshot={applyStructureSnapshot}
            onNotice={setRepositoryNotice}
          />
        )}
        <span className={`panel-resizer inspector-resizer ${inspectorVisible ? '' : 'hidden'} ${panelResizing === 'inspector' ? 'active' : ''}`} role="separator" aria-label={t('shell.inspectorResizer')} onPointerDown={(event) => beginPanelResize('inspector', event)}/>
        {workspaceView === 'history' && !inspectorCollapsed && <section className="inspector-pane" style={{ gridTemplateRows: `${detailsHeight}px 1px minmax(0, 1fr)` }}>
          <CommitDetails commit={selectedCommit} stashReference={selectedStashReference} onClose={() => setInspectorCollapsed(true)}/>
          <span className={`panel-resizer inspector-vertical-resizer ${panelResizing === 'details' ? 'active' : ''}`} role="separator" aria-label={t('shell.detailsResizer')} onPointerDown={beginDetailsResize}/>
          <section className="details-body">
            <div className="details-tabs" role="tablist" aria-label={t('shell.detailsTabsLabel')}>
              <button role="tab" aria-selected={effectiveDetailsTab === 'diff'} className={effectiveDetailsTab === 'diff' ? 'active' : ''} onClick={() => setDetailsTab('diff')}>{t('shell.detailsTabDiff')}</button>
              {preferences.showTreeTab && <button role="tab" aria-selected={detailsTab === 'tree'} className={detailsTab === 'tree' ? 'active' : ''} disabled={selectedWorkingTree || !selectedCommitBase.id} title={selectedWorkingTree ? t('shell.detailsTabTreeDisabled') : undefined} onClick={() => setDetailsTab('tree')}>{t('shell.detailsTabTree')}</button>}
            </div>
            {effectiveDetailsTab === 'diff' || selectedWorkingTree || !selectedCommitBase.id ? <ChangedFilesPanel files={selectedCommitFiles} loading={selectedCommitFilesLoading} activeFile={diffFile} onOpenFile={(index) => {
            const file = selectedCommitFiles[index]
            const isConflict = selectedWorkingTree && Boolean(file) && (file.type.toUpperCase() === 'U' || repository.operation?.conflicts.includes(file.path))
            if (isConflict) {
              setOperationPath(file.path)
              setHistoryConflictPath(file.path)
              setDiffFile(null)
              return
            }
            setDiffFile(index)
            setWideDiff(false)
          }} onOpenHistory={(path, tab) => setHistoryTarget({ path, tab })}/>
            : <CommitTreeBrowser layout="docked" repositoryPath={repository.path} reference={selectedCommitBase.id} onOpenExternally={(filePath) => { void openRevisionFileExternally(repository.path, selectedCommitBase.id, filePath).then(() => setRepositoryNotice(t('shell.exportedCopy', { path: filePath }))).catch((reason) => setRepositoryNotice(String(reason))) }} onOpenHistory={(filePath) => setHistoryTarget({ path: filePath, tab: 'history' })} onCopyPath={(path) => void copyText(path, t('repository.tree.copiedPath', { path }))} onCopyName={(name) => void copyText(name, t('repository.tree.copiedName', { name }))}/>}
          </section>
        </section>}
      </div>
      </> : <ProjectsPage recent={recentRepositories} favorites={favoriteRepositories} currentPath={repository?.path ?? null} opening={openingRepository} theme={resolvedTheme} onToggleTheme={() => setPreference('theme', nextThemePreference[theme])} onOpenPreferences={() => setPreferencesOpen(true)} onOpen={(path) => void handleOpenRepositoryPath(path)} onReturn={() => setRepositoryManagerOpen(false)} onRegister={registerRepository} onToggleFavorite={toggleFavorite} onForget={forgetRepository} onNotice={setRepositoryNotice}/>}
    </div>
    {paletteOpen && repository && !repositoryManagerOpen && <div className="search-palette" role="dialog" aria-label={t('shell.searchPaletteTitle')}>
      <div className="search-palette-input">
        <Search size={16}/>
        <input ref={paletteInputRef} value={query} onChange={(event) => { setQuery(event.target.value); setPaletteIndex(0) }} onKeyDown={(event) => {
          if (event.key === 'ArrowDown') { event.preventDefault(); setPaletteIndex((index) => Math.min(paletteRuns.length - 1, index + 1)) }
          else if (event.key === 'ArrowUp') { event.preventDefault(); setPaletteIndex((index) => Math.max(0, index - 1)) }
          else if (event.key === 'Enter') { event.preventDefault(); if (paletteRuns.length) paletteRuns[Math.min(paletteIndex, paletteRuns.length - 1)]() }
          else if (event.key === 'Escape') { event.stopPropagation(); closePalette() }
        }} placeholder={t('shell.searchPalettePlaceholder')} aria-label={t('shell.searchPalettePlaceholder')} spellCheck={false}/>
        <button type="button" className={searchMode === 'filter' ? 'active' : ''} onClick={() => setSearchMode((current) => current === 'locate' ? 'filter' : 'locate')} title={searchMode === 'locate' ? t('shell.searchFilterOn') : t('shell.searchFilterOff')} aria-label={searchMode === 'locate' ? t('shell.searchFilterOn') : t('shell.searchFilterOff')}><ListFilter size={14}/></button>
        {query.trim() && searchSummary.total > 0 && <span className="search-palette-count">{searchSummary.current || 1}/{searchSummary.total}</span>}
        <kbd>esc</kbd>
      </div>
      <div className="search-palette-results" role="listbox">
        {(!query.trim() || paletteCommands.length > 0) && <div className="search-palette-group">
          <div className="search-palette-group-label">{t('shell.paletteCommands')}</div>
          {paletteCommands.map((item, index) => <button type="button" key={item.key} className={`search-palette-row ${paletteIndex === paletteCommandOffset + index ? 'active' : ''}`} aria-selected={paletteIndex === paletteCommandOffset + index} role="option" onMouseEnter={() => setPaletteIndex(paletteCommandOffset + index)} onClick={() => { closePalette(); item.run() }}><item.icon size={15}/><span>{item.label}</span></button>)}
        </div>}
        {paletteQuery && paletteBranches.length > 0 && <div className="search-palette-group">
          <div className="search-palette-group-label">{t('shell.paletteBranches')}</div>
          {paletteBranches.map((branch, index) => <button type="button" key={branch} className={`search-palette-row ${paletteIndex === paletteBranchOffset + index ? 'active' : ''}`} aria-selected={paletteIndex === paletteBranchOffset + index} role="option" onMouseEnter={() => setPaletteIndex(paletteBranchOffset + index)} onClick={() => { closePalette(); void handleJumpBranch(branch) }}><GitBranch size={15}/><span>{branch}</span></button>)}
        </div>}
        {paletteQuery && paletteCommits.length > 0 && <div className="search-palette-group">
          <div className="search-palette-group-label">{t('shell.paletteCommits')}</div>
          {paletteCommits.map((commit, index) => <button type="button" key={commit.id} className={`search-palette-row ${paletteIndex === paletteCommitOffset + index ? 'active' : ''}`} aria-selected={paletteIndex === paletteCommitOffset + index} role="option" onMouseEnter={() => setPaletteIndex(paletteCommitOffset + index)} onClick={() => { closePalette(); jumpToCommit(commit.id) }}><GitCommitHorizontal size={15}/><span className="search-palette-message">{commit.title}</span><small>{commit.id}</small></button>)}
        </div>}
        {query.trim() && paletteCommands.length === 0 && paletteBranches.length === 0 && paletteCommits.length === 0 && <div className="search-palette-empty">{t('shell.paletteEmpty')}</div>}
      </div>
    </div>}
    {openingRepository && <div className="repository-loading" role="status" aria-live="polite"><div><RefreshCw className="spin" size={22}/><strong>{t('shell.loadingRepository')}</strong><span>{t('shell.loadingRepositoryHint')}</span></div></div>}
    <div className={`operation-indicator ${activeOperation ? 'visible' : ''} ${activeOperation?.key === 'cherry-pick' ? 'cherry-pick' : ''}`} role="status" aria-live="polite" aria-hidden={!activeOperation}>{activeOperation && <><RefreshCw className="spin" size={17}/><div><strong>{activeOperation.label}</strong><span>{activeOperation.detail}</span></div></>}</div>
    <HistoryDrawer repositoryPath={repository?.path} filePath={historyTarget?.path ?? null} initialTab={historyTarget?.tab ?? 'history'} lineNumber={historyTarget?.line} revision={historyTarget?.revision} onClose={() => setHistoryTarget(null)}/>
    <CreateBranchDialog open={Boolean(branchDialog)} prefix={branchDialog?.prefix} currentBranch={repository?.branch ?? ''} onClose={() => setBranchDialog(null)} onCreate={handleCreateBranch}/>
    <RebaseDialog open={Boolean(rebaseDialog)} repository={repository} onto={rebaseDialog?.commit ?? null} targetLabel={rebaseDialog?.label ?? ''} onClose={() => setRebaseDialog(null)} onStart={startRebase}/>
    {cherryPickDialog && <CherryPickDialog
      open
      commit={{ id: cherryPickDialog.commit.id, title: cherryPickDialog.commit.title, parents: cherryPickDialog.parents }}
      currentBranch={repository?.branch ?? ''}
      onClose={() => setCherryPickDialog(null)}
      onConfirm={confirmCherryPick}
    />}
    <GitConfigDialog open={gitConfigOpen} onClose={() => setGitConfigOpen(false)} onNotice={setRepositoryNotice}/>
    <CommandLogPanel open={commandLogOpen} onClose={() => setCommandLogOpen(false)}/>
    <PreferencesDialog open={preferencesOpen} page={preferencesPage} onClose={() => setPreferencesOpen(false)} onPageChange={setPreferencesPage} autoFetch={{ enabled: autoFetchEnabled, interval: fetchIntervalMinutes, pollingEnabled: localPollingEnabled, pollingInterval: localPollingIntervalSeconds, lastFetchLabel: lastFetchAt ? formatDate(lastFetchAt, { hour: '2-digit', minute: '2-digit' }) : null, setEnabled: setAutoFetchEnabled, setInterval: setFetchIntervalMinutes, setPollingEnabled: setLocalPollingEnabled, setPollingInterval: setLocalPollingIntervalSeconds }} onOpenGitConfig={() => setGitConfigOpen(true)} onOpenCommandLog={() => setCommandLogOpen(true)} onOpenHosting={() => { setPreferencesOpen(false); setWorkspaceView('hosting') }} repositoryPath={repository?.path ?? null}/>
    <ShortcutOverlay open={shortcutOpen} onClose={() => setShortcutOpen(false)}/>
    <ForcePushDialog open={forcePushOpen} branch={repository?.branch ?? ''} busy={activeOperation?.key === 'push'} onCancel={() => setForcePushOpen(false)} onConfirm={() => void handleForcePush()}/>
    {repository && <SequenceEditor open={historyEditOpen} repositoryPath={repository.path} baseRef={selectedCommitBase.parent ?? 'HEAD~10'} onClose={() => setHistoryEditOpen(false)} onChanged={() => { void loadRepository(repository.path).then(handleSnapshot).catch((reason) => setRepositoryNotice(String(reason))) }}/>}
    {confirmDialog}
    {repositoryNotice && <button className="app-notice" onMouseEnter={pauseRepositoryNotice} onMouseLeave={resumeRepositoryNotice} onFocus={pauseRepositoryNotice} onBlur={resumeRepositoryNotice} onClick={() => setRepositoryNotice(null)}>{repositoryNotice}<X size={14}/></button>}
  </main>
}
