import { useEffect, useState } from 'react'
import { AlertTriangle, CheckCircle2, ChevronRight, Download, History, Pause, Play, RefreshCw, RotateCcw, ShieldCheck, X } from 'lucide-react'
import { Button } from '../../components/Button'
import { useI18n } from '../../i18n'
import { RELEASE_FEED_URL, downloadPercent, formatBytes, isTauriRuntime, parseReleases, releaseDate, releaseNotes, type ReleaseEntry } from './updateModel'
import { cancelDownload, checkForUpdates, installUpdate, pauseDownload, relaunchApp, startDownload, useUpdateState } from './updateStore'

/**
 * 版本与更新面板：只触发后端的下载 / 安装命令，不自行拼接下载地址。
 * 下载状态在 updateStore 里（模块级），切到其他设置页再回来不会中断，
 * 暂停后保留已下载字节，可继续续传。
 * 更新日志只读 GitHub Releases 列表，不参与安装流程。
 */
export function UpdatePanel() {
  const { t, locale } = useI18n()
  const { phase, version, available, downloaded, total, error } = useUpdateState()
  const [releases, setReleases] = useState<ReleaseEntry[] | null>(null)
  const [changelogFailed, setChangelogFailed] = useState(false)
  const [expanded, setExpanded] = useState<string | null>(null)

  useEffect(() => {
    let alive = true
    void fetch(RELEASE_FEED_URL, { headers: { Accept: 'application/vnd.github+json' } })
      .then((response) => {
        if (!response.ok) throw new Error(String(response.status))
        return response.json()
      })
      .then((payload: unknown) => {
        if (!alive) return
        const entries = parseReleases(payload)
        setReleases(entries)
        setExpanded(entries[0]?.version ?? null)
      })
      .catch(() => {
        if (alive) setChangelogFailed(true)
      })
    return () => {
      alive = false
    }
  }, [])

  const percent = downloadPercent(downloaded, total)
  const busy = phase === 'checking' || phase === 'downloading' || phase === 'installing'
  const released = releaseDate(available?.date, locale)
  const notes = releaseNotes(available?.body)
  const phaseLabel = phase === 'available' && available
    ? t('updates.available', { version: available.version })
    : t(phase === 'error' ? 'updates.errorTitle' : `updates.${phase}`)
  const showProgress = phase === 'downloading' || phase === 'paused' || phase === 'completed' || phase === 'installing' || phase === 'ready'
  const progressLabel = percent === null
    ? t(phase === 'paused' ? 'updates.paused' : phase === 'completed' ? 'updates.completed' : 'updates.downloading')
    : t('updates.progress', { done: formatBytes(downloaded), total: total ? formatBytes(total) : '—' })

  return (
    <section className="structure-panel workspace-page update-panel">
      <div className="workspace-page-heading">
        <div>
          <span className="eyebrow">{t('updates.eyebrow')}</span>
          <h2>{t('updates.title')}</h2>
          <p>{t('updates.current')}：v{version}</p>
        </div>
        <div className="structure-actions">
          <Button variant="secondary" disabled={busy} onClick={() => void checkForUpdates()}>
            <RefreshCw size={14} className={phase === 'checking' ? 'spin' : ''} />
            {phase === 'checking' ? t('updates.checking') : phase === 'error' ? t('updates.retry') : t('updates.check')}
          </Button>
        </div>
      </div>

      {phase === 'error' && (
        <div className="update-alert" role="alert">
          <AlertTriangle size={15} />
          <span>{error || t('updates.error', { message: '—' })}</span>
        </div>
      )}

      <div className="update-grid">
        <article className="structure-detail-card update-card">
          <div className="update-card-heading">
            <ShieldCheck size={16} />
            <h3>{phaseLabel}</h3>
            {phase === 'latest' || phase === 'ready' || phase === 'completed' ? <CheckCircle2 size={16} className="update-ok" /> : null}
          </div>

          {available ? (
            <div className="update-release">
              <strong>{available.version}</strong>
              {released ? <span>{t('updates.releasedAt', { date: released })}</span> : null}
              {notes ? (
                <div className="update-notes">
                  <h4>{t('updates.notes')}</h4>
                  <pre>{notes}</pre>
                </div>
              ) : null}
            </div>
          ) : null}

          {showProgress && (
            <div className={`update-progress${phase === 'paused' ? ' is-paused' : ''}`}>
              <div className="update-progress-track">
                <span style={{ width: `${percent ?? (phase === 'ready' || phase === 'completed' ? 100 : 8)}%` }} />
              </div>
              <span>{progressLabel}</span>
            </div>
          )}

          <div className="update-actions">
            {phase === 'available' && (
              <Button variant="primary" onClick={() => void startDownload()}>
                <Download size={14} />
                {t('updates.download')}
              </Button>
            )}
            {phase === 'downloading' && (
              <Button variant="secondary" onClick={() => void pauseDownload()}>
                <Pause size={14} />
                {t('updates.pause')}
              </Button>
            )}
            {phase === 'paused' && (
              <Button variant="primary" onClick={() => void startDownload()}>
                <Play size={14} />
                {t('updates.resume')}
              </Button>
            )}
            {(phase === 'downloading' || phase === 'paused') && (
              <Button variant="secondary" onClick={() => void cancelDownload()}>
                <X size={14} />
                {t('updates.cancel')}
              </Button>
            )}
            {phase === 'completed' && (
              <Button variant="primary" onClick={() => void installUpdate()}>
                <Download size={14} />
                {t('updates.install')}
              </Button>
            )}
            {phase === 'ready' && (
              <Button variant="primary" onClick={() => void relaunchApp()}>
                <RotateCcw size={14} />
                {t('updates.relaunch')}
              </Button>
            )}
          </div>

          <p className="update-hint">{phase === 'ready' ? t('updates.readyHint') : t('updates.signature')}</p>
        </article>

        <article className="structure-detail-card update-card">
          <h3>{t('updates.channel')}</h3>
          <p className="update-hint">https://github.com/ViewWay/mySmartGit/releases</p>
          <p className="update-hint">{t('updates.channelHint')}</p>
          {!isTauriRuntime() && <p className="update-hint">{t('updates.browserDetail')}</p>}
        </article>
      </div>

      <article className="structure-detail-card update-card update-changelog">
        <div className="update-card-heading">
          <History size={16} />
          <h3>{t('updates.changelog')}</h3>
        </div>
        {changelogFailed ? <p className="update-hint">{t('updates.changelogError')}</p>
          : releases === null ? <p className="update-hint">{t('updates.changelogLoading')}</p>
          : releases.length === 0 ? <p className="update-hint">{t('updates.changelogEmpty')}</p>
          : releases.map((entry) => {
            const published = releaseDate(entry.date, locale)
            const open = expanded === entry.version
            return (
              <div className="update-changelog-entry" key={entry.version}>
                <button type="button" className="update-changelog-toggle" aria-expanded={open} onClick={() => setExpanded(open ? null : entry.version)}>
                  <ChevronRight size={12} aria-hidden="true" />
                  <strong>{entry.version}</strong>
                  {published ? <span>{t('updates.releasedAt', { date: published })}</span> : null}
                </button>
                {open ? (entry.notes ? <pre>{entry.notes}</pre> : <p className="update-hint">{t('updates.changelogNoNotes')}</p>) : null}
              </div>
            )
          })}
      </article>
    </section>
  )
}
