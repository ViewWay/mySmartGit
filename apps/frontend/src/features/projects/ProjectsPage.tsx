import { useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from 'react'
import { Clock3, CloudDownload, Copy, FolderGit2, FolderOpen, FolderPlus, GitBranch, LayoutGrid, List, Moon, Pencil, Pin, PinOff, Plus, RefreshCw, Search, Settings, Sun, Trash2, Users, X } from 'lucide-react'
import { Button } from '../../components/Button'
import { ContextMenu } from '../../components/ContextMenu'
import { useConfirmDialog } from '../../components/ConfirmDialog'
import { useI18n } from '../../i18n'
import { loadRepositoryDetails, openRepositoryInVscode, pickRepositoryDirectory, type RepositoryDetails } from '../../repository'
import { AddRepositoryDialog } from '../repository/AddRepositoryDialog'
import type { FavoriteRepository } from '../repository/repositorySwitcher'
import type { RecentRepository } from '../repository/repositoryPersistence'
import { repositoryCacheKey, sameRepositoryPath } from '../repository/repositoryPaths'
import {
  MAX_PROJECT_FOLDERS,
  PROJECTS_SELECTION_KEY,
  PROJECTS_SOURCE_KEY,
  PROJECTS_VIEW_KEY,
  PROJECT_FOLDERS_KEY,
  REPOSITORY_GROUPS_KEY,
  compareByName,
  createRepositoryGroup,
  defaultSource,
  deriveDefaultFolder,
  filterProjectRows,
  folderDisplayName,
  normalizeGroupName,
  parseProjectFolders,
  parseProjectListView,
  parseRepositoryGroups,
  parseSourceKey,
  projectBadge,
  projectBadgeTitle,
  readStoredValue,
  removeRepositoryGroup,
  renameRepositoryGroup,
  rowsForSource,
  sourceKey,
  toggleRepositoryInGroup,
  writeStoredValue,
  type ProjectListView,
  type ProjectRow,
  type ProjectSource,
  type RepositoryGroup,
} from './projectsModel'
import { lookupSummary, useFolderRepositories, useRefreshTrigger, useRepositoryStatusSummaries, useVisiblePaths } from './useProjectsData'

export type ProjectsPageProps = {
  recent: RecentRepository[]
  favorites: FavoriteRepository[]
  currentPath: string | null
  opening: boolean
  theme: 'light' | 'dark'
  onToggleTheme: () => void
  onOpenPreferences: () => void
  onOpen: (path: string) => void
  /** 当前已打开的仓库：直接回到工作台，不重新读取。 */
  onReturn: () => void
  onRegister: (repository: RepositoryDetails) => void
  onToggleFavorite: (repository: FavoriteRepository) => void
  onForget: (path: string) => void
  onNotice: (message: string) => void
}

const isMacPlatform = typeof navigator !== 'undefined' && /Mac/i.test(navigator.userAgent)

/** 当前仓库在列表里用名称首字母做徽标块（参考 Nimble：当前行显示仓库缩写而非分支图标）。 */
export function repositoryInitials(name: string): string {
  const letters = name.replace(/[^A-Za-z0-9]/g, '')
  return (letters.slice(0, 3) || name.slice(0, 3)).toUpperCase()
}

type Dialog =
  | { kind: 'clone' | 'init' }
  | { kind: 'group-name'; mode: 'create' | 'rename'; group: string | null }
  | { kind: 'add-to-group'; row: ProjectRow }
type Menu =
  | { kind: 'row'; x: number; y: number; row: ProjectRow }
  | { kind: 'folder'; x: number; y: number; path: string }
  | { kind: 'group'; x: number; y: number; name: string }

function useStoredState<T>(key: string, initial: () => T, parse: (value: unknown) => T) {
  const [value, setValue] = useState<T>(() => parse(readStoredValue(key)) ?? initial())
  useEffect(() => { writeStoredValue(key, value) }, [key, value])
  return [value, setValue] as const
}


export function ProjectsPage({ recent, favorites, currentPath, opening, theme, onToggleTheme, onOpenPreferences, onOpen, onReturn, onRegister, onToggleFavorite, onForget, onNotice }: ProjectsPageProps) {
  const { t } = useI18n()
  const { confirm, confirmDialog } = useConfirmDialog()
  const { tick, refresh } = useRefreshTrigger()
  const [userFolders, setUserFolders] = useStoredState(PROJECT_FOLDERS_KEY, () => [] as string[], parseProjectFolders)
  const [groups, setGroups] = useStoredState(REPOSITORY_GROUPS_KEY, () => [] as RepositoryGroup[], parseRepositoryGroups)
  const [view, setView] = useStoredState(PROJECTS_VIEW_KEY, () => 'list' as ProjectListView, parseProjectListView)
  const [query, setQuery] = useState('')
  const [showGroupsOverview, setShowGroupsOverview] = useState(false)
  const [dialog, setDialog] = useState<Dialog | null>(null)
  const [menu, setMenu] = useState<Menu | null>(null)
  const [adding, setAdding] = useState(false)
  const [selectedKey, setSelectedKey] = useStoredState(PROJECTS_SELECTION_KEY, () => '', (value) => (typeof value === 'string' ? value : ''))
  const searchRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)

  // 文件夹列表为空时按最近仓库推导一个，用户一旦自己添加就不再推导。
  const derivedFolder = useMemo(() => deriveDefaultFolder(recent), [recent])
  const usingDerived = userFolders.length === 0 && derivedFolder !== null
  const folders = useMemo(() => (usingDerived && derivedFolder ? [derivedFolder] : userFolders), [usingDerived, derivedFolder, userFolders])

  const [storedSource, setStoredSource] = useStoredState(PROJECTS_SOURCE_KEY, () => '', (value) => (typeof value === 'string' ? value : ''))
  const source: ProjectSource = useMemo(
    () => parseSourceKey(storedSource, folders, groups) ?? defaultSource(folders),
    [storedSource, folders, groups],
  )
  const selectSource = (next: ProjectSource) => {
    setShowGroupsOverview(false)
    setStoredSource(sourceKey(next))
    setQuery('')
  }

  const scan = useFolderRepositories(source.kind === 'folder' ? source.path : null, tick)
  const rows = useMemo(() => rowsForSource(source, { recent, favorites, groups, folderRepositories: scan?.repositories, currentPath }), [source, recent, favorites, groups, scan, currentPath])
  const visiblePaths = useVisiblePaths(rows)
  const { summaries, loading: statusLoading } = useRepositoryStatusSummaries(visiblePaths, tick)
  const filtered = useMemo(() => filterProjectRows(rows, query), [rows, query])
  const selected = filtered.find((row) => row.key === selectedKey) ?? filtered[0] ?? null

  useEffect(() => {
    if (selected && selected.key !== selectedKey) setSelectedKey(selected.key)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected?.key])

  // 「/」或 ⌘/Ctrl+F 聚焦搜索；Esc 先清搜索。
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null
      const typing = target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)
      if (event.key === 'Escape' && !typing && query) { setQuery(''); return }
      if (typing) return
      if (event.key === '/' || ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'f')) {
        event.preventDefault()
        searchRef.current?.focus()
        searchRef.current?.select()
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [query])

  const openRow = (row: ProjectRow) => {
    if (row.current) onReturn()
    else onOpen(row.path)
  }
  const register = (repository: RepositoryDetails) => {
    onRegister(repository)
    setDialog(null)
    setSelectedKey(repositoryCacheKey(repository.path))
    setShowGroupsOverview(false)
    refresh()
  }
  const browse = async () => {
    if (adding) return
    setAdding(true)
    try {
      const path = await pickRepositoryDirectory(t('projects.actions.open'))
      if (path) register(await loadRepositoryDetails(path))
    } catch (error) { onNotice(String(error)) }
    finally { setAdding(false) }
  }
  const openVscode = async (path: string) => {
    try { await openRepositoryInVscode(path) }
    catch (error) { onNotice(String(error)) }
  }
  const copyPath = async (path: string) => {
    try { await navigator.clipboard.writeText(path); onNotice(t('projects.row.pathCopied')) }
    catch (error) { onNotice(String(error)) }
  }
  const togglePin = (row: ProjectRow) => {
    onToggleFavorite({ name: row.name, path: row.path })
  }
  const forget = async (row: ProjectRow) => {
    if (await confirm({ message: t('projects.row.forgetConfirm', { name: row.name }), variant: 'danger', confirmLabel: t('projects.row.forget') })) onForget(row.path)
  }
  const addFolder = async () => {
    if (adding) return
    setAdding(true)
    try {
      const path = await pickRepositoryDirectory(t('projects.folders.pickTitle'))
      if (!path) return
      const existing = [...userFolders, ...(usingDerived ? [derivedFolder as string] : [])]
      if (existing.some((folder) => sameRepositoryPath(folder, path))) { selectSource({ kind: 'folder', path }); return }
      if (userFolders.length >= MAX_PROJECT_FOLDERS) { onNotice(t('projects.folders.maxReached', { count: MAX_PROJECT_FOLDERS })); return }
      setUserFolders([...existing, path].slice(0, MAX_PROJECT_FOLDERS))
      selectSource({ kind: 'folder', path })
    } catch (error) { onNotice(String(error)) }
    finally { setAdding(false) }
  }
  const removeFolder = async (path: string) => {
    if (!await confirm({ message: t('projects.folders.removeConfirm', { name: folderDisplayName(path) }), variant: 'danger', confirmLabel: t('projects.folders.remove') })) return
    const next = userFolders.filter((folder) => !sameRepositoryPath(folder, path))
    setUserFolders(next)
    if (source.kind === 'folder' && sameRepositoryPath(source.path, path)) setStoredSource(sourceKey(defaultSource(next)))
  }
  const createGroup = (rawName: string): string | null => {
    const result = createRepositoryGroup(groups, rawName)
    if (result.name === null) return null
    setGroups(result.groups)
    return result.name
  }
  const renameGroup = (oldName: string, rawName: string) => {
    const next = renameRepositoryGroup(groups, oldName, rawName)
    if (next === groups) return false
    setGroups(next)
    if (source.kind === 'group' && source.name === oldName) setStoredSource(sourceKey({ kind: 'group', name: normalizeGroupName(rawName) }))
    return true
  }
  const removeGroup = async (name: string) => {
    if (!await confirm({ message: t('projects.groups.removeConfirm', { name }), variant: 'danger', confirmLabel: t('projects.groups.remove') })) return
    const next = removeRepositoryGroup(groups, name)
    setGroups(next)
    if (source.kind === 'group' && source.name === name) setStoredSource(sourceKey(defaultSource(folders)))
  }
  const setGroupMembership = (row: ProjectRow, memberships: { name: string; member: boolean }[]) => {
    let next = groups
    for (const { name, member } of memberships) {
      const exists = next.some((group) => group.name === name) && next.find((group) => group.name === name)!.paths.some((path) => sameRepositoryPath(path, row.path))
      if (exists !== member) next = toggleRepositoryInGroup(next, name, row.path)
    }
    setGroups(next)
  }

  const onRowContextMenu = (event: ReactMouseEvent, row: ProjectRow) => {
    event.preventDefault()
    setSelectedKey(row.key)
    setMenu({ kind: 'row', x: event.clientX, y: event.clientY, row })
  }
  const onListKeyDown = (event: React.KeyboardEvent) => {
    if (!filtered.length) return
    const index = Math.max(0, filtered.findIndex((row) => row.key === selected?.key))
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      const next = filtered[Math.min(filtered.length - 1, Math.max(0, index + (event.key === 'ArrowDown' ? 1 : -1)))]
      setSelectedKey(next.key)
      listRef.current?.querySelector<HTMLElement>(`[data-key="${CSS.escape(next.key)}"]`)?.scrollIntoView({ block: 'nearest' })
    } else if (event.key === 'Enter' && selected) {
      event.preventDefault()
      openRow(selected)
    }
  }

  const title = showGroupsOverview
    ? t('projects.groups.overviewTitle')
    : source.kind === 'folder' ? folderDisplayName(source.path)
    : source.kind === 'group' ? source.name
    : source.kind === 'pinned' ? t('projects.sections.pinned')
    : t('projects.nav.recent')
  const selectedSummary = selected ? lookupSummary(summaries, selected.path) : undefined
  const pinnedRows = useMemo(() => [...favorites].sort((a, b) => compareByName({ key: a.path, name: a.name } as ProjectRow, { key: b.path, name: b.name } as ProjectRow)), [favorites])

  const emptyState = (() => {
    if (rows.length === 0) {
      switch (source.kind) {
        case 'recent': return { icon: <Clock3 size={30}/>, title: t('projects.empty.recent.title'), hint: t('projects.empty.recent.hint') }
        case 'pinned': return { icon: <Pin size={30}/>, title: t('projects.empty.pinned.title'), hint: t('projects.empty.pinned.hint') }
        case 'folder': return scan?.loading ? { icon: <RefreshCw size={30} className="spin"/>, title: t('projects.folders.scanning'), hint: '' } : { icon: <FolderOpen size={30}/>, title: t('projects.empty.folder.title'), hint: t('projects.empty.folder.hint') }
        case 'group': return { icon: <Users size={30}/>, title: t('projects.groups.emptyMembersTitle'), hint: t('projects.groups.emptyMembersHint') }
      }
    }
    if (filtered.length === 0) return { icon: <Search size={30}/>, title: t('projects.empty.search.title'), hint: t('projects.empty.search.hint') }
    return null
  })()

  const badgeFor = (row: ProjectRow) => {
    const summary = lookupSummary(summaries, row.path)
    const badge = projectBadge(summary)
    const branch = recent.find((item) => sameRepositoryPath(item.path, row.path))?.branch ?? ''
    return { badge, title: projectBadgeTitle(summary, branch) }
  }

  const renderRow = (row: ProjectRow) => {
    const { badge, title: badgeTitle } = badgeFor(row)
    const isSelected = selected?.key === row.key
    const shared = {
      key: row.key,
      'data-key': row.key,
      className: `projects-row ${isSelected ? 'selected' : ''} ${row.current ? 'current' : ''}`,
      onClick: () => setSelectedKey(row.key),
      onDoubleClick: () => openRow(row),
      onContextMenu: (event: ReactMouseEvent) => onRowContextMenu(event, row),
      title: `${row.name}\n${row.path}`,
    }
    if (view === 'grid') {
      return <div {...shared} key={row.key} role="listitem">
        <span className="projects-row-icon"><GitBranch size={22}/></span>
        <span className="projects-row-text"><strong>{row.name}</strong><small>{row.path}</small></span>
        <span className="projects-row-meta">
          {row.pinned && <Pin size={13} className="projects-pin-mark" aria-label={t('projects.row.pinnedTitle')}/>}
          {badge && <span className={`projects-badge ${badge.kind}`} title={badgeTitle}>{badge.label}</span>}
        </span>
      </div>
    }
    return <div {...shared} key={row.key} role="listitem">
      <span className={`projects-row-icon${row.current ? ' current' : ''}`} title={row.current ? t('projects.row.currentTitle') : undefined}>{row.current ? repositoryInitials(row.name) : <GitBranch size={15}/>}</span>
      <span className="projects-row-name">{row.name}</span>
      {badge && <span className={`projects-badge ${badge.kind}`} title={badgeTitle}>{badge.label}</span>}
      <span className="projects-row-meta">
        {row.current && <span className="projects-current-dot" title={t('projects.row.currentTitle')}/>}
        <button type="button" className={`projects-pin-button ${row.pinned ? 'pinned' : ''}`} title={row.pinned ? t('projects.row.unpin') : t('projects.row.pin')} aria-pressed={row.pinned} onClick={(event) => { event.stopPropagation(); togglePin(row) }}>{row.pinned ? <PinOff size={14}/> : <Pin size={14}/>}</button>
      </span>
    </div>
  }

  return <div className="projects-page" onClick={() => setMenu(null)}>
    <aside className="projects-sidebar">
      {/* macOS 叠加标题栏：左上角留给红绿灯，同时作为拖拽区域。 */}
      <div className={`projects-lights-pad${isMacPlatform ? ' mac' : ''}`} data-tauri-drag-region/>
      <nav className="projects-nav">
        <button type="button" className={`projects-nav-item ${!showGroupsOverview && source.kind === 'recent' ? 'active' : ''}`} onClick={() => selectSource({ kind: 'recent' })}><Clock3 size={16}/><span>{t('projects.nav.recent')}</span></button>
        <button type="button" className={`projects-nav-item ${showGroupsOverview ? 'active' : ''}`} onClick={() => { setShowGroupsOverview(true); setQuery('') }}><LayoutGrid size={16}/><span>{t('projects.nav.groups')}</span>{groups.length > 0 && <em className="projects-nav-count">{groups.length}</em>}</button>
      </nav>
      <section className="projects-side-section">
        <h3>{t('projects.sections.folders')}</h3>
        {folders.map((path) => <button
          type="button"
          key={repositoryCacheKey(path)}
          className={`projects-side-item ${!showGroupsOverview && source.kind === 'folder' && sameRepositoryPath(source.path, path) ? 'active' : ''}`}
          title={usingDerived ? `${path}\n${t('projects.folders.derived')}` : path}
          onClick={() => selectSource({ kind: 'folder', path })}
          onContextMenu={(event) => { event.preventDefault(); setMenu({ kind: 'folder', x: event.clientX, y: event.clientY, path }) }}
        ><FolderOpen size={15}/><span>{folderDisplayName(path)}</span></button>)}
        <button type="button" className="projects-side-item muted" onClick={() => void addFolder()} disabled={adding}><FolderPlus size={15}/><span>{t('projects.folders.add')}</span></button>
      </section>
      {groups.length > 0 && <section className="projects-side-section">
        <h3>{t('projects.nav.groups')}</h3>
        {groups.map((group) => <button
          type="button"
          key={group.name}
          className={`projects-side-item ${!showGroupsOverview && source.kind === 'group' && source.name === group.name ? 'active' : ''}`}
          title={`${group.name} · ${t('projects.groups.members', { count: group.paths.length })}`}
          onClick={() => selectSource({ kind: 'group', name: group.name })}
          onContextMenu={(event) => { event.preventDefault(); setMenu({ kind: 'group', x: event.clientX, y: event.clientY, name: group.name }) }}
        ><Users size={15}/><span>{group.name}</span></button>)}
        <button type="button" className="projects-side-item muted" onClick={() => setDialog({ kind: 'group-name', mode: 'create', group: null })}><Plus size={15}/><span>{t('projects.groups.new')}</span></button>
      </section>}
      <section className="projects-side-section">
        <h3>{t('projects.sections.pinned')}</h3>
        {pinnedRows.length === 0
          ? <button type="button" className="projects-side-item muted" onClick={() => selectSource({ kind: 'pinned' })} title={t('projects.pinned.emptyHint')}><Pin size={15}/><span>{t('projects.pinned.empty')}</span></button>
          : pinnedRows.map((favorite) => <button
            type="button"
            key={repositoryCacheKey(favorite.path)}
            className={`projects-side-item ${!showGroupsOverview && source.kind === 'pinned' ? 'active' : ''}`}
            title={favorite.path}
            onClick={() => (sameRepositoryPath(favorite.path, currentPath) ? onReturn() : onOpen(favorite.path))}
          ><Pin size={15}/><span>{favorite.name}</span></button>)}
      </section>
    </aside>

    <section className="projects-main">
      <header className="projects-header" data-tauri-drag-region>
        <h1 data-tauri-drag-region>{title}</h1>
        <div className="projects-header-tools">
          <label className="projects-search">
            <Search size={15}/>
            <input ref={searchRef} value={query} onChange={(event) => setQuery(event.target.value)} placeholder={t('projects.search.placeholder')} aria-label={t('projects.search.placeholder')} spellCheck={false}/>
            {query && <button type="button" className="projects-search-clear" title={t('projects.search.clear')} onClick={() => { setQuery(''); searchRef.current?.focus() }}><X size={13}/></button>}
          </label>
          <div className="projects-segmented" role="tablist">
            <button type="button" role="tab" aria-selected={view === 'list'} className={view === 'list' ? 'active' : ''} title={t('projects.view.list')} onClick={() => setView('list')}><List size={16}/></button>
            <button type="button" role="tab" aria-selected={view === 'grid'} className={view === 'grid' ? 'active' : ''} title={t('projects.view.grid')} onClick={() => setView('grid')}><LayoutGrid size={16}/></button>
          </div>
          <span className="projects-header-divider"/>
          <Button variant="icon" title={t('projects.actions.open')} disabled={adding} onClick={() => void browse()}><FolderOpen size={17}/></Button>
          <Button variant="icon" title={t('projects.actions.clone')} onClick={() => setDialog({ kind: 'clone' })}><CloudDownload size={17}/></Button>
          <Button variant="icon" title={t('projects.actions.new')} onClick={() => setDialog({ kind: 'init' })}><FolderPlus size={17}/></Button>
          <Button variant="icon" title={t('projects.actions.refresh')} onClick={refresh}><RefreshCw size={17} className={statusLoading || scan?.loading ? 'spin' : ''}/></Button>
          <span className="projects-header-divider"/>
          <Button variant="icon" title={t('shell.themeToggleTitle', { current: t(`preferences.theme.${theme}`), resolved: t(`preferences.theme.${theme}`), next: t(`preferences.theme.${theme === 'dark' ? 'light' : 'dark'}`) })} onClick={onToggleTheme}>{theme === 'dark' ? <Sun size={17}/> : <Moon size={17}/>}</Button>
          <Button variant="icon" title={t('projects.actions.settings')} onClick={onOpenPreferences}><Settings size={17}/></Button>
        </div>
      </header>

      {showGroupsOverview ? <GroupsOverview
        groups={groups}
        rowsByKey={new Map(rows.map((row) => [row.key, row]))}
        onOpenGroup={(name) => selectSource({ kind: 'group', name })}
        onCreate={() => setDialog({ kind: 'group-name', mode: 'create', group: null })}
        onRename={(name) => setDialog({ kind: 'group-name', mode: 'rename', group: name })}
        onRemove={(name) => void removeGroup(name)}
        onContextMenu={(event, name) => { event.preventDefault(); setMenu({ kind: 'group', x: event.clientX, y: event.clientY, name }) }}
      /> : <>
        {source.kind === 'folder' && scan?.error && <div className="projects-banner projects-banner-error" role="alert"><X size={14}/>{t('projects.folders.scanFailed', { message: scan.error })}<Button variant="secondary" size="compact" onClick={refresh}>{t('projects.actions.refresh')}</Button></div>}
        {emptyState ? <div className="projects-empty">
          <span>{emptyState.icon}</span>
          <h2>{emptyState.title}</h2>
          {emptyState.hint && <p>{emptyState.hint}</p>}
          {source.kind === 'recent' && rows.length === 0 && <div className="projects-empty-actions">
            <Button variant="primary" onClick={() => void browse()} disabled={adding}><FolderOpen size={15}/>{t('projects.actions.open')}</Button>
            <Button variant="secondary" onClick={() => setDialog({ kind: 'clone' })}><CloudDownload size={15}/>{t('projects.actions.clone')}</Button>
            <Button variant="secondary" onClick={() => setDialog({ kind: 'init' })}><FolderPlus size={15}/>{t('projects.actions.new')}</Button>
          </div>}
        </div> : <div ref={listRef} className={`projects-list ${view}`} role="listbox" aria-label={title} tabIndex={0} onKeyDown={onListKeyDown}>
          {filtered.map(renderRow)}
        </div>}
      </>}

      <footer className="projects-footer">
        <span className="projects-footer-selection" title={selected?.path}>
          {selected ? <><strong>{selected.name}</strong><span className="projects-footer-path">{selected.path}</span>{selected.unvisited && <em>{t('projects.row.neverOpened')}</em>}{selectedSummary && <span className="projects-footer-branch">{projectBadgeTitle(selectedSummary, '')}</span>}</> : t('projects.rows.count', { count: filtered.length })}
        </span>
        <span className="projects-footer-status">
          {opening ? <><RefreshCw size={13} className="spin"/>{t('shell.loadingRepository')}</> : <>
            {statusLoading && <RefreshCw size={13} className="spin"/>}
            {statusLoading ? t('projects.status.updating') : filtered.length > 0 ? t('projects.rows.count', { count: filtered.length }) : ''}
          </>}
        </span>
      </footer>
    </section>

    {dialog?.kind === 'clone' || dialog?.kind === 'init' ? <AddRepositoryDialog key={dialog.kind} mode={dialog.kind} initialParent={source.kind === 'folder' ? source.path : folders[0] ?? ''} onClose={() => setDialog(null)} onCreated={register}/> : null}
    {dialog?.kind === 'group-name' ? <GroupNameDialog
      key={`${dialog.mode}:${dialog.group ?? ''}`}
      title={dialog.mode === 'create' ? t('projects.groups.create') : t('projects.groups.rename')}
      label={t('projects.groups.nameLabel')}
      initial={dialog.group ?? ''}
      taken={t('projects.groups.nameTaken')}
      isTaken={(name) => groups.some((group) => group.name === name && group.name !== dialog.group)}
      submitLabel={dialog.mode === 'create' ? t('projects.groups.create') : t('projects.groups.rename')}
      onCancel={() => setDialog(null)}
      onSubmit={(name) => {
        if (dialog.mode === 'create') { const created = createGroup(name); if (created) selectSource({ kind: 'group', name: created }) }
        else if (dialog.group) renameGroup(dialog.group, name)
        setDialog(null)
      }}
    /> : null}
    {dialog?.kind === 'add-to-group' ? <AddToGroupDialog
      row={dialog.row}
      groups={groups}
      onCancel={() => setDialog(null)}
      onSubmit={(memberships, created) => {
        let next = groups
        if (created) next = createRepositoryGroup(next, created).groups
        const merged = [...memberships, ...(created ? [{ name: created, member: true }] : [])]
        setGroupMembership(dialog.row, merged)
        setDialog(null)
      }}
    /> : null}
    {confirmDialog}

    {menu?.kind === 'row' ? <ContextMenu x={menu.x} y={menu.y} onClose={() => setMenu(null)}>
      <div className="context-menu-title"><GitBranch size={14}/><span>{menu.row.name}</span></div>
      <button onClick={() => { setMenu(null); openRow(menu.row) }}><FolderOpen size={14}/><span>{t('projects.row.open')}</span></button>
      <button onClick={() => { setMenu(null); void openVscode(menu.row.path) }}><ExternalLinkIcon/><span>{t('projects.row.openVscode')}</span></button>
      <button onClick={() => { setMenu(null); void copyPath(menu.row.path) }}><Copy size={14}/><span>{t('projects.row.copyPath')}</span></button>
      <div className="context-menu-separator"/>
      <button onClick={() => { setMenu(null); togglePin(menu.row) }}>{menu.row.pinned ? <PinOff size={14}/> : <Pin size={14}/>}<span>{menu.row.pinned ? t('projects.row.unpin') : t('projects.row.pin')}</span></button>
      <button onClick={() => { setMenu(null); setDialog({ kind: 'add-to-group', row: menu.row }) }}><Users size={14}/><span>{t('projects.row.addToGroup')}</span></button>
      {source.kind === 'group' && <button onClick={() => { setMenu(null); setGroupMembership(menu.row, [{ name: source.name, member: false }]) }}><X size={14}/><span>{t('projects.row.removeFromGroup')}</span></button>}
      {source.kind !== 'group' && <><div className="context-menu-separator"/><Button variant="danger" onClick={() => { setMenu(null); void forget(menu.row) }}><Trash2 size={14}/><span>{t('projects.row.forget')}</span></Button></>}
    </ContextMenu> : null}
    {menu?.kind === 'folder' ? <ContextMenu x={menu.x} y={menu.y} onClose={() => setMenu(null)}>
      <div className="context-menu-title"><FolderOpen size={14}/><span>{folderDisplayName(menu.path)}</span></div>
      <button onClick={() => { setMenu(null); refresh() }}><RefreshCw size={14}/><span>{t('projects.actions.refresh')}</span></button>
      <button onClick={() => { setMenu(null); void openVscode(menu.path) }}><ExternalLinkIcon/><span>{t('projects.row.openVscode')}</span></button>
      <div className="context-menu-separator"/>
      <Button variant="danger" disabled={usingDerived} title={usingDerived ? t('projects.folders.derived') : undefined} onClick={() => { setMenu(null); void removeFolder(menu.path) }}><Trash2 size={14}/><span>{t('projects.folders.remove')}</span></Button>
    </ContextMenu> : null}
    {menu?.kind === 'group' ? <ContextMenu x={menu.x} y={menu.y} onClose={() => setMenu(null)}>
      <div className="context-menu-title"><Users size={14}/><span>{menu.name}</span></div>
      <button onClick={() => { setMenu(null); selectSource({ kind: 'group', name: menu.name }) }}><FolderOpen size={14}/><span>{t('projects.row.open')}</span></button>
      <button onClick={() => { setMenu(null); setDialog({ kind: 'group-name', mode: 'rename', group: menu.name }) }}><Pencil size={14}/><span>{t('projects.groups.rename')}</span></button>
      <div className="context-menu-separator"/>
      <Button variant="danger" onClick={() => { setMenu(null); void removeGroup(menu.name) }}><Trash2 size={14}/><span>{t('projects.groups.remove')}</span></Button>
    </ContextMenu> : null}
  </div>
}

function ExternalLinkIcon() {
  return <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/></svg>
}

function GroupsOverview({ groups, rowsByKey, onOpenGroup, onCreate, onRename, onRemove, onContextMenu }: {
  groups: RepositoryGroup[]
  rowsByKey: Map<string, ProjectRow>
  onOpenGroup: (name: string) => void
  onCreate: () => void
  onRename: (name: string) => void
  onRemove: (name: string) => void
  onContextMenu: (event: ReactMouseEvent, name: string) => void
}) {
  const { t } = useI18n()
  if (groups.length === 0) return <div className="projects-empty">
    <span><Users size={30}/></span>
    <h2>{t('projects.groups.emptyTitle')}</h2>
    <p>{t('projects.groups.emptyHint')}</p>
    <div className="projects-empty-actions"><Button variant="primary" onClick={onCreate}><Plus size={15}/>{t('projects.groups.new')}</Button></div>
  </div>
  return <div className="projects-groups">
    <p className="projects-groups-hint">{t('projects.groups.overviewHint')}</p>
    <div className="projects-group-grid">
      {groups.map((group) => <button type="button" key={group.name} className="projects-group-card" onClick={() => onOpenGroup(group.name)} onContextMenu={(event) => onContextMenu(event, group.name)}>
        <span className="projects-group-icon"><Users size={18}/></span>
        <strong>{group.name}</strong>
        <small>{t('projects.groups.members', { count: group.paths.length })}</small>
        {group.paths.length > 0 && <ul>{group.paths.slice(0, 4).map((path) => <li key={path}>{rowsByKey.get(repositoryCacheKey(path))?.name ?? folderDisplayName(path)}</li>)}</ul>}
        <span className="projects-group-actions">
          <Button variant="icon" title={t('projects.groups.rename')} onClick={(event) => { event.stopPropagation(); onRename(group.name) }}><Pencil size={14}/></Button>
          <Button variant="icon" title={t('projects.groups.remove')} onClick={(event) => { event.stopPropagation(); onRemove(group.name) }}><Trash2 size={14}/></Button>
        </span>
      </button>)}
      <button type="button" className="projects-group-card projects-group-add" onClick={onCreate}><Plus size={18}/><span>{t('projects.groups.new')}</span></button>
    </div>
  </div>
}

function DialogShell({ title, children, onClose }: { title: string; children: ReactNode; onClose: () => void }) {
  const { t } = useI18n()
  return <div className="modal-backdrop" onPointerDown={(event) => { if (event.target === event.currentTarget) onClose() }}>
    <section className="branch-dialog projects-dialog" role="dialog" aria-modal="true" aria-label={title} onPointerDown={(event) => event.stopPropagation()}>
      <div className="branch-dialog-heading"><span className="branch-dialog-icon"><Users size={19}/></span><div><h2>{title}</h2></div><Button variant="icon" title={t('common.close')} onClick={onClose}><X size={17}/></Button></div>
      {children}
    </section>
  </div>
}

function GroupNameDialog({ title, label, initial, taken, isTaken, submitLabel, onCancel, onSubmit }: {
  title: string
  label: string
  initial: string
  taken: string
  isTaken: (name: string) => boolean
  submitLabel: string
  onCancel: () => void
  onSubmit: (name: string) => void
}) {
  const { t } = useI18n()
  const [value, setValue] = useState(initial)
  const name = normalizeGroupName(value)
  const error = value.trim() && isTaken(name) ? taken : ''
  const submit = () => { if (!name || error) return; onSubmit(name) }
  return <DialogShell title={title} onClose={onCancel}>
    <form className="projects-dialog-body" onSubmit={(event) => { event.preventDefault(); submit() }}>
      <label>{label}<input autoFocus value={value} onChange={(event) => setValue(event.target.value)} placeholder="" spellCheck={false} maxLength={80}/></label>
      {error && <p className="repository-inline-error" role="alert">{error}</p>}
      <div className="projects-dialog-actions">
        <Button type="button" variant="secondary" onClick={onCancel}>{t('common.cancel')}</Button>
        <Button type="submit" variant="primary" disabled={!name || !!error}>{submitLabel}</Button>
      </div>
    </form>
  </DialogShell>
}

function AddToGroupDialog({ row, groups, onCancel, onSubmit }: {
  row: ProjectRow
  groups: RepositoryGroup[]
  onCancel: () => void
  onSubmit: (memberships: { name: string; member: boolean }[], created: string | null) => void
}) {
  const { t } = useI18n()
  const [checked, setChecked] = useState<Record<string, boolean>>(() => Object.fromEntries(groups.map((group) => [group.name, group.paths.some((path) => sameRepositoryPath(path, row.path))])))
  const [newName, setNewName] = useState('')
  const newNormalized = normalizeGroupName(newName)
  const newTaken = !!newNormalized && groups.some((group) => group.name === newNormalized)
  const toggle = (name: string) => setChecked((prev) => ({ ...prev, [name]: !prev[name] }))
  const submit = () => {
    if (newName.trim()) {
      if (newTaken) return
      onSubmit(groups.map((group) => ({ name: group.name, member: !!checked[group.name] })), newNormalized)
      return
    }
    onSubmit(groups.map((group) => ({ name: group.name, member: !!checked[group.name] })), null)
  }
  return <DialogShell title={t('projects.groups.addDialog.title')} onClose={onCancel}>
    <form className="projects-dialog-body" onSubmit={(event) => { event.preventDefault(); submit() }}>
      <p className="projects-dialog-hint"><GitBranch size={14}/><strong>{row.name}</strong><span>{t('projects.groups.addDialog.hint')}</span></p>
      {groups.length === 0 && <p className="projects-dialog-hint">{t('projects.groups.emptyHint')}</p>}
      {groups.map((group) => <label key={group.name} className="projects-dialog-check">
        <input type="checkbox" checked={!!checked[group.name]} onChange={() => toggle(group.name)}/>
        <span>{group.name}</span>
        <em>{t('projects.groups.members', { count: group.paths.length })}</em>
      </label>)}
      <label className="projects-dialog-new">{t('projects.groups.addDialog.newPlaceholder')}<input value={newName} onChange={(event) => setNewName(event.target.value)} placeholder="" spellCheck={false} maxLength={80}/></label>
      {newTaken && <p className="repository-inline-error" role="alert">{t('projects.groups.nameTaken')}</p>}
      <div className="projects-dialog-actions">
        <Button type="button" variant="secondary" onClick={onCancel}>{t('common.cancel')}</Button>
        <Button type="submit" variant="primary" disabled={!!newName.trim() && (newTaken || !newNormalized)}>{newName.trim() ? t('projects.groups.addDialog.createAndAdd') : t('projects.groups.addDialog.title')}</Button>
      </div>
    </form>
  </DialogShell>
}
