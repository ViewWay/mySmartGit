// 局域网评论同步面板的纯逻辑（无 React、无 invoke），便于单测。
import type { LanReviewPeer, LanReviewStatus, LanReviewSyncReport } from '@branchline/git-models'

export type PeerView = {
  key: string
  name: string
  address: string
}

/** 对端按显示名排序（同名再按实例 id），保证列表稳定。 */
export function peerViews(peers: LanReviewPeer[]): PeerView[] {
  return peers
    .map((peer) => ({ key: peer.instanceId, name: peer.name || peer.instanceId, address: `${peer.address}:${peer.port}` }))
    .sort((left, right) => left.name.localeCompare(right.name) || left.key.localeCompare(right.key))
}

/** 本机监听地址；未启动时返回 null（由界面决定占位文案）。 */
export function formatBoundAddress(status: LanReviewStatus | null): string | null {
  return status?.enabled ? status.boundAddress : null
}

/** 首选端口是否被占用（实际端口与首选不同）。 */
export function portFallbackInUse(status: LanReviewStatus | null, settingsPort: number): boolean {
  return Boolean(status?.enabled && status.port !== settingsPort)
}

/** 把一次同步报告折叠成一行摘要 + 错误列表。 */
export function summarizeSync(reports: LanReviewSyncReport[]): { peers: number; reached: number; changed: number; errors: string[] } {
  const summary = { peers: 0, reached: 0, changed: 0, errors: [] as string[] }
  for (const report of reports) {
    summary.peers = Math.max(summary.peers, report.peers)
    summary.reached = Math.max(summary.reached, report.reached)
    if (report.changed) summary.changed += 1
    summary.errors.push(...report.errors)
  }
  return summary
}

/** 端口输入解析：合法返回 1..65535，否则 null（界面保持上一次有效值）。 */
export function parsePortInput(value: string): number | null {
  const text = value.trim()
  if (!/^\d{1,5}$/.test(text)) return null
  const port = Number(text)
  return port >= 1 && port <= 65_535 ? port : null
}

/** 当前仓库是否已登记参与同步；没有仓库时返回 null。 */
export function repositoryRegistered(status: LanReviewStatus | null, repositoryPath: string | null): boolean | null {
  if (!status || !repositoryPath) return null
  return status.registeredRepositories.includes(repositoryPath)
}

export function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message
  if (typeof error === 'string') return error
  return String(error)
}

/** 显示名 / 房间号长度上限，与 Rust 端 MAX_NAME_CHARS / MAX_ROOM_CHARS 对齐。 */
export const LAN_NAME_MAX_CHARS = 64
export const LAN_ROOM_MAX_CHARS = 64

/** 手动对端数量 / 团队令牌长度上限，与 Rust 端 MAX_MANUAL_PEERS / MAX_HUB_TOKEN_CHARS 对齐。 */
export const LAN_PEER_MAX = 16
export const LAN_HUB_TOKEN_MAX_CHARS = 256

// host:port 或 [IPv6]:port；端口 1..65535。
const MANUAL_PEER_PATTERN = /^(?:[A-Za-z0-9._-]+|\[[0-9A-Fa-f:]+\]):(\d{1,5})$/

function isManualPeer(entry: string): boolean {
  const match = MANUAL_PEER_PATTERN.exec(entry)
  if (!match) return false
  const port = Number(match[1])
  return port >= 1 && port <= 65_535
}

/** 文本框内容 → 手动对端列表：按行 / 逗号 / 空白切分，去重，忽略空项。
 *
 * 不在这里截断：悄悄丢掉超限的对端会让用户以为配好了，实际少同步了几台机器。
 * 超限由 `manualPeersOverflow` 报给界面。
 */
export function parseManualPeers(text: string): string[] {
  const result: string[] = []
  for (const raw of text.split(/[\s,;]+/)) {
    const entry = raw.trim()
    if (!entry || result.includes(entry)) continue
    result.push(entry)
  }
  return result
}

/** 第一条格式不合法的手动对端；全部合法返回 null（供界面提示）。 */
export function manualPeerProblem(peers: string[]): string | null {
  return peers.find((entry) => !isManualPeer(entry)) ?? null
}

/** 手动对端是否超出数量上限（后端会拒绝，必须在保存前提示）。 */
export function manualPeersOverflow(peers: string[]): boolean {
  return peers.length > LAN_PEER_MAX
}

export function formatManualPeers(peers: string[] | undefined): string {
  return (peers ?? []).join('\n')
}

export type HubPeerView = {
  key: string
  name: string
  identities: number
}

/** 中继上看到的其他桌面端，按名字排序。 */
export function hubPeerViews(status: LanReviewStatus | null): HubPeerView[] {
  return (status?.hubPeers ?? [])
    .filter((peer) => peer.instanceId !== status?.instanceId)
    .map((peer) => ({ key: peer.instanceId, name: peer.name || peer.instanceId, identities: peer.identities.length }))
    .sort((left, right) => left.name.localeCompare(right.name) || left.key.localeCompare(right.key))
}

export type HubState = 'idle' | 'connecting' | 'connected' | 'error'

/** 中继状态：未配置 / 连接中 / 已连接 / 出错。 */
export function hubState(status: LanReviewStatus | null): HubState {
  if (!status?.hubUrl) return 'idle'
  if (status.hubConnected) return 'connected'
  return status.hubError ? 'error' : 'connecting'
}

/** 中继地址 / 团队令牌输入只做去空白；协议补全交给后端 normalize_hub_url。 */
export function cleanHubUrl(text: string): string {
  return text.trim().slice(0, 512)
}

export function cleanHubToken(text: string): string {
  return text.trim().slice(0, LAN_HUB_TOKEN_MAX_CHARS)
}

export type ShareLinkGroups = { lan: string[]; hub: string[] }

/** 分享链接按来源分组：局域网直连（http://IP:PORT）与中继托管（其余）。 */
export function groupShareLinks(links: string[]): ShareLinkGroups {
  const groups: ShareLinkGroups = { lan: [], hub: [] }
  for (const link of links) {
    if (/^http:\/\/(?:\d{1,3}(?:\.\d{1,3}){3}|\[[0-9A-Fa-f:]+\]):\d+\//.test(link)) groups.lan.push(link)
    else groups.hub.push(link)
  }
  return groups
}

/** 链接里的仓库身份（# 之后），没有则空串。 */
export function shareLinkIdentity(link: string): string {
  const index = link.indexOf('#')
  return index === -1 ? '' : link.slice(index + 1)
}
