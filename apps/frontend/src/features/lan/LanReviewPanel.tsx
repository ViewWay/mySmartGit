// 局域网 / 互联网评论同步设置面板（挂在偏好设置的「集成」页）：
// 局域网开关 / 显示名 / 房间号 / 端口 / 手动对端（方案 A）、
// 中继地址 + 团队令牌（方案 B）、Web 审查页开关 + 分享链接，以及同步状态与立即同步。
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Copy, Globe, RefreshCw, Users } from 'lucide-react'
import {
  getLanReviewShareLinks,
  getLanReviewStatus,
  loadLanReviewSettings,
  onReviewLanChanged,
  saveLanReviewSettings,
  syncLanReviewNow,
} from '@branchline/git-client'
import type { LanReviewSettings, LanReviewStatus } from '@branchline/git-models'
import { Button } from '../../components/Button'
import { useI18n } from '../../i18n'
import {
  LAN_HUB_TOKEN_MAX_CHARS,
  LAN_NAME_MAX_CHARS,
  LAN_PEER_MAX,
  LAN_ROOM_MAX_CHARS,
  cleanHubToken,
  cleanHubUrl,
  errorMessage,
  formatBoundAddress,
  formatManualPeers,
  groupShareLinks,
  hubPeerViews,
  hubState,
  manualPeerProblem,
  manualPeersOverflow,
  parseManualPeers,
  parsePortInput,
  peerViews,
  portFallbackInUse,
  repositoryRegistered,
  summarizeSync,
} from './lanReviewModel'

type SyncFeedback = { summary: string; errors: string[] } | null

export function LanReviewPanel({ repositoryPath }: { repositoryPath: string | null }) {
  const { t } = useI18n()
  const [settings, setSettings] = useState<LanReviewSettings | null>(null)
  const [status, setStatus] = useState<LanReviewStatus | null>(null)
  const [displayName, setDisplayName] = useState('')
  const [room, setRoom] = useState('')
  const [portText, setPortText] = useState('')
  const [manualPeersText, setManualPeersText] = useState('')
  const [hubUrl, setHubUrl] = useState('')
  const [hubToken, setHubToken] = useState('')
  const [links, setLinks] = useState<string[]>([])
  const [copied, setCopied] = useState<string | null>(null)
  const [busy, setBusy] = useState<'save' | 'sync' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [feedback, setFeedback] = useState<SyncFeedback>(null)

  const applySettings = useCallback((next: LanReviewSettings) => {
    setSettings(next)
    setDisplayName(next.displayName)
    setRoom(next.room)
    setPortText(String(next.port))
    setManualPeersText(formatManualPeers(next.manualPeers))
    setHubUrl(next.hubUrl ?? '')
    setHubToken(next.hubToken ?? '')
  }, [])

  const refreshLinks = useCallback(async (enabled: boolean | undefined, path: string | null) => {
    if (!enabled) {
      setLinks([])
      return
    }
    try {
      setLinks(await getLanReviewShareLinks(path))
    } catch {
      setLinks([])
    }
  }, [])

  const refreshStatus = useCallback(async (path: string | null) => {
    try {
      const latest = await getLanReviewStatus()
      setStatus(latest)
      await refreshLinks(latest.webReviewEnabled, path)
    } catch (reason) {
      setError(t('review.lan.loadFailed', { error: errorMessage(reason) }))
    }
  }, [refreshLinks, t])

  useEffect(() => {
    let disposed = false
    void (async () => {
      try {
        const [loaded, current] = await Promise.all([loadLanReviewSettings(), getLanReviewStatus()])
        if (disposed) return
        applySettings(loaded)
        setStatus(current)
        await refreshLinks(current.webReviewEnabled, repositoryPath)
      } catch (reason) {
        if (!disposed) setError(t('review.lan.loadFailed', { error: errorMessage(reason) }))
      }
    })()
    let unsubscribe: (() => void) | null = null
    void onReviewLanChanged(() => { void refreshStatus(repositoryPath) })
      .then((off) => { if (disposed) off(); else unsubscribe = off })
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [applySettings, refreshLinks, refreshStatus, repositoryPath, t])

  const persist = useCallback(async (next: LanReviewSettings) => {
    setBusy('save')
    setError(null)
    try {
      const latest = await saveLanReviewSettings(next)
      applySettings(next)
      setStatus(latest)
      await refreshLinks(latest.webReviewEnabled ?? next.webReviewEnabled, repositoryPath)
    } catch (reason) {
      setError(t('review.lan.saveFailed', { error: errorMessage(reason) }))
    } finally {
      setBusy(null)
    }
  }, [applySettings, refreshLinks, repositoryPath, t])

  /** 文本框 → 可持久化的手动对端列表；格式或数量不合法时提示并返回 null。
   * 开关与失焦保存共用：任何写设置的动作都必须先过同一套校验，否则切个开关就把
   * 非法对端一起落盘（或把超限对端悄悄截断）。 */
  const resolveManualPeers = useCallback((): string[] | null => {
    const next = parseManualPeers(manualPeersText)
    const problem = manualPeerProblem(next)
    if (problem) {
      setError(t('review.lan.manualPeersInvalid', { entry: problem }))
      return null
    }
    if (manualPeersOverflow(next)) {
      setError(t('review.lan.manualPeersTooMany', { max: LAN_PEER_MAX }))
      return null
    }
    return next
  }, [manualPeersText, t])

  const toggleEnabled = (enabled: boolean) => {
    if (!settings) return
    const manualPeers = resolveManualPeers()
    if (!manualPeers) return
    void persist({ ...settings, enabled, displayName: displayName.trim(), room: room.trim(), manualPeers })
  }
  const commitDisplayName = () => {
    if (!settings) return
    const next = displayName.trim().slice(0, LAN_NAME_MAX_CHARS)
    if (next === settings.displayName) return
    void persist({ ...settings, displayName: next })
  }
  const commitRoom = () => {
    if (!settings) return
    const next = room.trim().slice(0, LAN_ROOM_MAX_CHARS)
    if (next === settings.room) return
    void persist({ ...settings, room: next })
  }
  const commitPort = () => {
    if (!settings) return
    const next = parsePortInput(portText)
    if (next === null || next === settings.port) {
      setPortText(String(settings.port))
      return
    }
    void persist({ ...settings, port: next })
  }
  const commitManualPeers = () => {
    if (!settings) return
    const next = resolveManualPeers()
    if (!next) return
    if (formatManualPeers(next) === formatManualPeers(settings.manualPeers)) return
    void persist({ ...settings, manualPeers: next })
  }
  const commitHub = () => {
    if (!settings) return
    const nextUrl = cleanHubUrl(hubUrl)
    const nextToken = nextUrl ? cleanHubToken(hubToken) : ''
    if (nextUrl === (settings.hubUrl ?? '') && nextToken === (settings.hubToken ?? '')) return
    void persist({ ...settings, hubUrl: nextUrl, hubToken: nextToken })
  }
  const toggleWeb = (enabled: boolean) => {
    if (!settings) return
    void persist({ ...settings, webReviewEnabled: enabled })
  }
  const syncNow = async () => {
    setBusy('sync')
    setFeedback(null)
    try {
      const reports = await syncLanReviewNow(repositoryPath)
      if (!reports.length) {
        setFeedback({ summary: t('review.lan.syncNone'), errors: [] })
      } else {
        const summary = summarizeSync(reports)
        setFeedback({
          summary: t('review.lan.syncDone', { reached: summary.reached, peers: summary.peers, changed: summary.changed }),
          errors: summary.errors,
        })
      }
      await refreshStatus(repositoryPath)
    } catch (reason) {
      setError(t('review.lan.saveFailed', { error: errorMessage(reason) }))
    } finally {
      setBusy(null)
    }
  }
  const copyLink = async (link: string) => {
    try {
      await navigator.clipboard.writeText(link)
      setCopied(link)
      setTimeout(() => { setCopied((current) => (current === link ? null : current)) }, 1500)
    } catch {
      setError(t('review.lan.copyFailed'))
    }
  }

  const peers = useMemo(() => peerViews(status?.peers ?? []), [status])
  const hubPeers = useMemo(() => hubPeerViews(status), [status])
  const linkGroups = useMemo(() => groupShareLinks(links), [links])
  const relay = hubState(status)
  const boundAddress = formatBoundAddress(status)
  const registered = repositoryRegistered(status, repositoryPath)
  const enabled = Boolean(settings?.enabled)
  const webEnabled = Boolean(settings?.webReviewEnabled)
  const saving = busy === 'save'

  return <section className="preferences-general lan-review">
    <label className="preferences-toggle">
      <span><strong>{t('review.lan.title')}</strong><small>{t('review.lan.enableHint')}</small></span>
      <input type="checkbox" checked={enabled} disabled={!settings || saving} onChange={(event) => toggleEnabled(event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    {enabled && <div className="lan-review-body">
      <label className="preferences-field lan-review-field">
        <span><strong>{t('review.lan.displayName')}</strong><small>{t('review.lan.displayNamePlaceholder')}</small></span>
        <input className="lan-review-input" value={displayName} maxLength={LAN_NAME_MAX_CHARS} disabled={saving}
          placeholder={status?.displayName ?? ''} onChange={(event) => setDisplayName(event.target.value)}
          onBlur={commitDisplayName} onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); commitDisplayName() } }}/>
      </label>
      <label className="preferences-field lan-review-field">
        <span><strong>{t('review.lan.room')}</strong><small>{t('review.lan.roomHint')}</small></span>
        <input className="lan-review-input" value={room} maxLength={LAN_ROOM_MAX_CHARS} disabled={saving}
          onChange={(event) => setRoom(event.target.value)}
          onBlur={commitRoom} onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); commitRoom() } }}/>
      </label>
      <label className="preferences-field lan-review-field">
        <span><strong>{t('review.lan.port')}</strong>{portFallbackInUse(status, settings?.port ?? 0) && <small>{t('review.lan.portInUse')}</small>}</span>
        <input className="lan-review-input lan-review-port" inputMode="numeric" value={portText} disabled={saving}
          onChange={(event) => setPortText(event.target.value)}
          onBlur={commitPort} onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); commitPort() } }}/>
      </label>
      <label className="preferences-field lan-review-field lan-review-field-wide">
        <span><strong>{t('review.lan.manualPeers')}</strong><small>{t('review.lan.manualPeersHint')}</small></span>
        <textarea className="lan-review-input lan-review-manual" rows={2} disabled={saving} value={manualPeersText}
          placeholder="10.0.0.8:41952" spellCheck={false}
          onChange={(event) => setManualPeersText(event.target.value)}
          onBlur={commitManualPeers}/>
      </label>
      <div className="preferences-field">
        <span><strong>{t('review.lan.address')}</strong></span>
        <span className="preferences-static">{boundAddress ?? t('review.lan.addressUnbound')}</span>
      </div>
      {registered !== null && <div className="preferences-field">
        <span><strong>{t('review.lan.registered')}</strong><small>{registered ? t('review.lan.repoRegistered') : t('review.lan.repoUnregistered')}</small></span>
        <span className="preferences-static">{status?.registeredRepositories.length ?? 0}</span>
      </div>}
      <div className="preferences-field lan-review-peers">
        <span><strong>{t('review.lan.peers')}</strong><small>{peers.length ? '' : t('review.lan.peersEmpty')}</small></span>
        {peers.length ? <ul className="lan-review-peer-list">
          {peers.map((peer) => <li key={peer.key}><Users aria-hidden="true"/><span>{peer.name}</span><small>{peer.address}</small></li>)}
        </ul> : null}
      </div>
      <div className="preferences-field">
        <span><strong>{t('review.lan.lastSync')}</strong>{status?.lastError ? <small className="lan-review-problem" role="alert">{status.lastError}</small> : null}</span>
        <span className="preferences-static">{status?.lastSyncAt ?? t('review.lan.never')}</span>
      </div>
    </div>}

    <label className="preferences-field lan-review-field">
      <span><strong>{t('review.lan.hub')}</strong><small>{t('review.lan.hubHint')}</small></span>
      <input className="lan-review-input" value={hubUrl} disabled={saving} placeholder={t('review.lan.hubUrlPlaceholder')} spellCheck={false}
        onChange={(event) => setHubUrl(event.target.value)}
        onBlur={commitHub} onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); commitHub() } }}/>
    </label>
    <label className="preferences-field lan-review-field">
      <span><strong>{t('review.lan.hubToken')}</strong></span>
      <input className="lan-review-input" type="password" value={hubToken} maxLength={LAN_HUB_TOKEN_MAX_CHARS} disabled={saving || !hubUrl.trim()} autoComplete="off"
        onChange={(event) => setHubToken(event.target.value)}
        onBlur={commitHub} onKeyDown={(event) => { if (event.key === 'Enter') { event.preventDefault(); commitHub() } }}/>
    </label>
    {hubUrl.trim() && <div className="preferences-field">
      <span><strong>{t('review.lan.hubStatus')}</strong>
        {relay === 'error' && status?.hubError ? <small className="lan-review-problem" role="alert">{status.hubError}</small> : null}
      </span>
      <span className="preferences-static" data-state={relay}>
        {relay === 'connected' ? t('review.lan.hubConnected') : relay === 'error' ? t('review.lan.hubError') : t('review.lan.hubConnecting')}
      </span>
    </div>}
    {relay === 'connected' && <div className="preferences-field lan-review-peers">
      <span><strong>{t('review.lan.hubPeers')}</strong><small>{hubPeers.length ? '' : t('review.lan.peersEmpty')}</small></span>
      {hubPeers.length ? <ul className="lan-review-peer-list">
        {hubPeers.map((peer) => <li key={peer.key}><Globe aria-hidden="true"/><span>{peer.name}</span><small>{t('review.lan.hubIdentityCount', { count: peer.identities })}</small></li>)}
      </ul> : null}
    </div>}

    {(enabled || hubUrl.trim()) && <div className="preferences-field">
      <span>{feedback ? <small>{feedback.summary}</small> : null}
        {feedback?.errors.length ? <ul className="lan-review-problem-list" role="alert">
          {feedback.errors.map((item, index) => <li key={`${index}-${item}`}>{item}</li>)}
        </ul> : null}
      </span>
      <Button onClick={() => { void syncNow() }} disabled={busy !== null || (!enabled && !hubUrl.trim())}>
        <RefreshCw aria-hidden="true"/>{busy === 'sync' ? t('review.lan.syncing') : t('review.lan.syncNow')}
      </Button>
    </div>}

    <label className="preferences-toggle">
      <span><strong>{t('review.lan.web')}</strong><small>{t('review.lan.webHint')}</small></span>
      <input type="checkbox" checked={webEnabled} disabled={!settings || saving} onChange={(event) => toggleWeb(event.target.checked)}/>
      <span className="toggle-track" aria-hidden="true"><span/></span>
    </label>
    {webEnabled && <div className="lan-review-body">
      <div className="preferences-field lan-review-links">
        <span><strong>{t('review.lan.webLinks')}</strong><small>{linkGroups.lan.length + linkGroups.hub.length ? '' : t('review.lan.webLinksEmpty')}</small></span>
        {linkGroups.lan.length ? <ul className="lan-review-link-list">
          {linkGroups.lan.map((link) => <li key={link}>
            <code>{link}</code>
            <Button size="compact" onClick={() => { void copyLink(link) }}><Copy aria-hidden="true"/>{copied === link ? t('review.lan.copied') : t('review.lan.copy')}</Button>
          </li>)}
        </ul> : null}
        {linkGroups.hub.length ? <small>{t('review.lan.webLinksHub')}</small> : null}
        {linkGroups.hub.length ? <ul className="lan-review-link-list">
          {linkGroups.hub.map((link) => <li key={link}>
            <code>{link}</code>
            <Button size="compact" onClick={() => { void copyLink(link) }}><Copy aria-hidden="true"/>{copied === link ? t('review.lan.copied') : t('review.lan.copy')}</Button>
          </li>)}
        </ul> : null}
      </div>
    </div>}
    {busy === 'save' && <small className="preferences-static">{t('review.lan.saving')}</small>}
    {error && <span className="review-panel-error lan-review-error" role="alert">{error}</span>}
  </section>
}
