import { useEffect, useState } from 'react'
import { ChevronLeft, ChevronRight, Download, ExternalLink, GitPullRequest, Info, Keyboard, MessageSquare, Palette, Settings2, Stethoscope, UserRound, X } from 'lucide-react'
import { Button } from '../../components/Button'
import { LanReviewPanel } from '../lan/LanReviewPanel'
import { CompactSelect } from '../../components/CompactSelect'
import { useI18n, type Language } from '../../i18n'
import { setPreference, usePreferences } from '../../preferences'
import { SHORTCUT_ENTRIES } from './shortcuts'
import { UpdatePanel } from '../settings/UpdatePanel'

export type PreferencesPage = 'general' | 'behaviour' | 'shortcuts' | 'git' | 'integrations' | 'diagnostics' | 'updates' | 'feedback' | 'about'

/** 自动 Fetch / 本地状态采样配置：状态由 App 的 useRepositoryWorkspace 持有，这里只回传修改。 */
export type AutoFetchSettings = {
  enabled: boolean
  interval: number
  pollingEnabled: boolean
  pollingInterval: number
  lastFetchLabel: string | null
  setEnabled: (value: boolean) => void
  setInterval: (value: number) => void
  setPollingEnabled: (value: boolean) => void
  setPollingInterval: (value: number) => void
}

const FONT_SIZES = [9, 10, 11, 12, 13, 14, 16, 18, 20, 24]
const FETCH_INTERVALS = [1, 5, 10, 15, 30]
const POLLING_INTERVALS = [2, 5, 10, 30]

const PAGES: Array<{ id: PreferencesPage; icon: typeof Palette }> = [
  { id: 'general', icon: Palette },
  { id: 'behaviour', icon: Settings2 },
  { id: 'shortcuts', icon: Keyboard },
  { id: 'git', icon: UserRound },
  { id: 'integrations', icon: GitPullRequest },
  { id: 'diagnostics', icon: Stethoscope },
  { id: 'updates', icon: Download },
  { id: 'feedback', icon: MessageSquare },
  { id: 'about', icon: Info },
]

const PAGE_LABEL: Record<PreferencesPage, string> = {
  general: 'preferences.general',
  behaviour: 'preferences.behaviour',
  shortcuts: 'preferences.shortcuts',
  git: 'preferences.git',
  integrations: 'preferences.integrations',
  diagnostics: 'preferences.diagnostics',
  updates: 'preferences.updates',
  feedback: 'preferences.feedback',
  about: 'preferences.about',
}

function GeneralPreferences() {
  const { t, language, setLanguage } = useI18n()
  const preferences = usePreferences()
  return <div className="preferences-general">
    <div className="preferences-field">
      <div><strong>{t('preferences.language')}</strong><small>{t('preferences.languageHint')}</small></div>
      <CompactSelect value={language} options={[{ value: 'zh', label: t('menu.view.language.zh') }, { value: 'en', label: t('menu.view.language.en') }]} onChange={(value) => setLanguage(value as Language)} ariaLabel={t('preferences.language')}/>
    </div>
    <div className="preferences-field">
      <div><strong>{t('preferences.theme')}</strong><small>{t('preferences.themeHint')}</small></div>
      <CompactSelect value={preferences.theme} options={[{ value: 'light', label: t('preferences.theme.light') }, { value: 'dark', label: t('preferences.theme.dark') }, { value: 'system', label: t('preferences.theme.system') }]} onChange={(value) => setPreference('theme', value)} ariaLabel={t('preferences.theme')}/>
    </div>
    <div className="preferences-field">
      <div><strong>{t('preferences.diffLayout')}</strong><small>{t('preferences.diffLayoutHint')}</small></div>
      <CompactSelect value={preferences.diffLayout} options={[{ value: 'unified', label: t('menu.format.diff-unified') }, { value: 'split', label: t('menu.format.diff-split') }]} onChange={(value) => setPreference('diffLayout', value === 'split' ? 'split' : 'unified')} ariaLabel={t('preferences.diffLayout')}/>
    </div>
    <div className="preferences-field">
      <div><strong>{t('preferences.diffFontSize')}</strong><small>{t('preferences.diffFontSizeHint')}</small></div>
      <CompactSelect value={preferences.diffFontSize} options={FONT_SIZES.map((size) => ({ value: size, label: `${size} px` }))} onChange={(value) => setPreference('diffFontSize', value)} ariaLabel={t('preferences.diffFontSize')}/>
    </div>
    <label className="preferences-toggle">
      <span><strong>{t('preferences.wordWrap')}</strong><small>{t('preferences.wordWrapHint')}</small></span>
      <input type="checkbox" checked={preferences.wordWrap} onChange={(event) => setPreference('wordWrap', event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    <label className="preferences-toggle">
      <span><strong>{t('preferences.showWhitespace')}</strong><small>{t('preferences.showWhitespaceHint')}</small></span>
      <input type="checkbox" checked={preferences.showWhitespace} onChange={(event) => setPreference('showWhitespace', event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    <label className="preferences-toggle">
      <span><strong>{t('preferences.showTreeTab')}</strong><small>{t('preferences.showTreeTabHint')}</small></span>
      <input type="checkbox" checked={preferences.showTreeTab} onChange={(event) => setPreference('showTreeTab', event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
  </div>
}

function BehaviourPreferences({ autoFetch }: { autoFetch: AutoFetchSettings }) {
  const { t } = useI18n()
  const preferences = usePreferences()
  return <div className="preferences-general">
    <label className="preferences-toggle">
      <span><strong>{t('preferences.openProjectsOnStartup')}</strong><small>{t('preferences.openProjectsOnStartupHint')}</small></span>
      <input type="checkbox" checked={preferences.openProjectsOnStartup} onChange={(event) => setPreference('openProjectsOnStartup', event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    <label className="preferences-toggle">
      <span><strong>{t('shell.autoFetchEnable')}</strong><small>{t('shell.autoFetchEnableHint')}</small></span>
      <input type="checkbox" checked={autoFetch.enabled} onChange={(event) => autoFetch.setEnabled(event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    <div className="preferences-field">
      <div><strong>{t('shell.fetchInterval')}</strong></div>
      <CompactSelect value={autoFetch.interval} options={FETCH_INTERVALS.map((minutes) => ({ value: minutes, label: t('shell.fetchIntervalEvery', { count: minutes }) }))} onChange={autoFetch.setInterval} ariaLabel={t('shell.fetchInterval')} disabled={!autoFetch.enabled}/>
    </div>
    <label className="preferences-toggle">
      <span><strong>{t('shell.localPolling')}</strong><small>{t('shell.localPollingHint')}</small></span>
      <input type="checkbox" checked={autoFetch.pollingEnabled} onChange={(event) => autoFetch.setPollingEnabled(event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    <div className="preferences-field">
      <div><strong>{t('shell.pollingInterval')}</strong></div>
      <CompactSelect value={autoFetch.pollingInterval} options={POLLING_INTERVALS.map((seconds) => ({ value: seconds, label: t('shell.pollingEvery', { count: seconds }) }))} onChange={autoFetch.setPollingInterval} ariaLabel={t('shell.pollingInterval')} disabled={!autoFetch.pollingEnabled}/>
    </div>
    <div className="preferences-field">
      <div><strong>{t('shell.lastFetch')}</strong></div>
      <span className="preferences-static">{autoFetch.lastFetchLabel ?? t('shell.lastFetchNever')}</span>
    </div>
  </div>
}

function ShortcutsPreferences() {
  const { t } = useI18n()
  return <div className="preferences-general">
    {SHORTCUT_ENTRIES.map(([key, labelKey]) => <div className="preferences-field" key={key}>
      <div><strong>{t(labelKey)}</strong></div>
      <kbd>{key}</kbd>
    </div>)}
  </div>
}

type PreferencesDialogProps = {
  open: boolean
  page: PreferencesPage
  onClose: () => void
  onPageChange: (page: PreferencesPage) => void
  autoFetch: AutoFetchSettings
  onOpenGitConfig: () => void
  onOpenCommandLog: () => void
  onOpenHosting: () => void
  repositoryPath?: string | null
}

export function PreferencesDialog({ open, page, onClose, onPageChange, autoFetch, onOpenGitConfig, onOpenCommandLog, onOpenHosting, repositoryPath = null }: PreferencesDialogProps) {
  const { t } = useI18n()
  const [history, setHistory] = useState<PreferencesPage[]>([])
  const [future, setFuture] = useState<PreferencesPage[]>([])

  useEffect(() => {
    if (!open) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [onClose, open])

  useEffect(() => {
    if (!open) return
    setHistory([])
    setFuture([])
  }, [open])

  if (!open) return null

  const go = (next: PreferencesPage) => {
    if (next === page) return
    setHistory((value) => [...value, page])
    setFuture([])
    onPageChange(next)
  }
  const goBack = () => {
    if (!history.length) return
    const previous = history[history.length - 1]
    setHistory((value) => value.slice(0, -1))
    setFuture((value) => [page, ...value])
    onPageChange(previous)
  }
  const goForward = () => {
    if (!future.length) return
    const next = future[0]
    setHistory((value) => [...value, page])
    setFuture((value) => value.slice(1))
    onPageChange(next)
  }
  const content = page === 'general' ? <GeneralPreferences/>
    : page === 'behaviour' ? <BehaviourPreferences autoFetch={autoFetch}/>
    : page === 'shortcuts' ? <ShortcutsPreferences/>
    : page === 'git' ? <div className="preferences-general">
      <div className="preferences-field">
        <div><strong>{t('preferences.gitOpen')}</strong><small>{t('preferences.gitOpenHint')}</small></div>
        <Button onClick={onOpenGitConfig}>{t('preferences.openGitConfig')}</Button>
      </div>
    </div>
    : page === 'integrations' ? <div className="preferences-general">
      <div className="preferences-field">
        <div><strong>{t('preferences.integrations')}</strong><small>{t('preferences.integrationsHint')}</small></div>
        <Button onClick={onOpenHosting}>{t('preferences.openHosting')}</Button>
      </div>
      <LanReviewPanel repositoryPath={repositoryPath}/>
    </div>
    : page === 'diagnostics' ? <div className="preferences-general">
      <div className="preferences-field">
        <div><strong>{t('nav.commandLog')}</strong><small>{t('shell.commandLogTitle')}</small></div>
        <Button onClick={onOpenCommandLog}>{t('preferences.open')}</Button>
      </div>
      <div className="preferences-field">
        <div><strong>{t('preferences.reload')}</strong><small>{t('preferences.reloadHint')}</small></div>
        <Button onClick={() => window.location.reload()}>{t('preferences.reload')}</Button>
      </div>
    </div>
    : page === 'updates' ? <UpdatePanel/>
    : page === 'feedback' ? <div className="preferences-general">
      <a className="preferences-link" href="https://viewway.github.io/mySmartGit/" target="_blank" rel="noopener noreferrer"><span>{t('menu.help.docs')}</span><ExternalLink size={14}/></a>
      <a className="preferences-link" href="https://github.com/ViewWay/mySmartGit" target="_blank" rel="noopener noreferrer"><span>{t('preferences.repository')}</span><ExternalLink size={14}/></a>
      <a className="preferences-link" href="https://github.com/ViewWay/mySmartGit/issues/new" target="_blank" rel="noopener noreferrer"><span>{t('menu.help.report-issue')}</span><ExternalLink size={14}/></a>
    </div>
    : <div className="preferences-about">
      <img src="/app-icon.svg" alt="" aria-hidden="true"/>
      <b>Branchline</b>
      <p>{t('preferences.aboutCopy')}</p>
    </div>
  return <div className="modal-backdrop" onPointerDown={onClose}>
    <section className="preferences-dialog" role="dialog" aria-modal="true" aria-label={t('preferences.title')} onPointerDown={(event) => event.stopPropagation()}>
      <aside className="preferences-nav">
        <div className="preferences-title"><Settings2 size={16}/><strong>{t('preferences.title')}</strong></div>
        {PAGES.map(({ id, icon: Icon }) => <button key={id} type="button" className={page === id ? 'active' : ''} aria-current={page === id ? 'page' : undefined} onClick={() => go(id)}><Icon size={15}/><span>{t(PAGE_LABEL[id])}</span></button>)}
      </aside>
      <div className="preferences-content">
        <header className="preferences-heading">
          <div className="preferences-history">
            <Button variant="icon" onClick={goBack} disabled={!history.length} title={t('common.back')} aria-label={t('common.back')}><ChevronLeft size={16}/></Button>
            <Button variant="icon" onClick={goForward} disabled={!future.length} title={t('preferences.forward')} aria-label={t('preferences.forward')}><ChevronRight size={16}/></Button>
            <h2>{t(PAGE_LABEL[page])}</h2>
          </div>
          <Button variant="icon" onClick={onClose} title={t('common.close')} aria-label={t('common.close')}><X size={16}/></Button>
        </header>
        <div className="preferences-body">{content}</div>
      </div>
    </section>
  </div>
}
