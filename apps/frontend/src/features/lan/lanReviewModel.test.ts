// 局域网评论同步面板纯逻辑单测：对端排序、同步摘要、端口解析、仓库登记判断。
import { describe, expect, it } from 'vitest'
import type { LanReviewPeer, LanReviewStatus, LanReviewSyncReport } from '@branchline/git-models'
import {
  cleanHubToken,
  cleanHubUrl,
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
  shareLinkIdentity,
  summarizeSync,
} from './lanReviewModel'

function peer(instanceId: string, name: string, address: string, port: number): LanReviewPeer {
  return { instanceId, name, address, port }
}

function status(overrides: Partial<LanReviewStatus> = {}): LanReviewStatus {
  return {
    enabled: true,
    instanceId: 'a1b2c3d4e5f6',
    displayName: 'Ann',
    room: '',
    port: 41952,
    boundAddress: '192.168.1.10:41952',
    peers: [],
    registeredRepositories: ['/repo'],
    lastSyncAt: null,
    lastError: null,
    ...overrides,
  }
}

describe('lanReviewModel', () => {
  it('peerViews 按显示名排序并拼出地址', () => {
    const views = peerViews([peer('b', 'Zoe', '10.0.0.2', 5000), peer('c', 'Ann', '10.0.0.3', 5001), peer('a', 'Ann', '10.0.0.1', 5002)])
    expect(views.map((view) => view.key)).toEqual(['a', 'c', 'b'])
    expect(views[2]).toEqual({ key: 'b', name: 'Zoe', address: '10.0.0.2:5000' })
  })

  it('formatBoundAddress 仅在启用时返回监听地址', () => {
    expect(formatBoundAddress(status())).toBe('192.168.1.10:41952')
    expect(formatBoundAddress(status({ enabled: false }))).toBeNull()
    expect(formatBoundAddress(null)).toBeNull()
  })

  it('portFallbackInUse 检测首选端口被占用', () => {
    expect(portFallbackInUse(status(), 41952)).toBe(false)
    expect(portFallbackInUse(status({ port: 41953 }), 41952)).toBe(true)
    expect(portFallbackInUse(status({ enabled: false, port: 1 }), 41952)).toBe(false)
  })

  it('summarizeSync 汇总对端数与变更仓库数', () => {
    const reports: LanReviewSyncReport[] = [
      { repositoryPath: '/a', identities: ['x'], peers: 3, reached: 2, changed: true, errors: ['E1'] },
      { repositoryPath: '/b', identities: ['y'], peers: 3, reached: 3, changed: false, errors: [] },
    ]
    expect(summarizeSync(reports)).toEqual({ peers: 3, reached: 3, changed: 1, errors: ['E1'] })
    expect(summarizeSync([])).toEqual({ peers: 0, reached: 0, changed: 0, errors: [] })
  })

  it('parsePortInput 只接受 1..65535', () => {
    expect(parsePortInput('41952')).toBe(41952)
    expect(parsePortInput(' 1 ')).toBe(1)
    expect(parsePortInput('0')).toBeNull()
    expect(parsePortInput('65536')).toBeNull()
    expect(parsePortInput('abc')).toBeNull()
    expect(parsePortInput('')).toBeNull()
  })

  it('repositoryRegistered 以当前仓库路径判断登记状态', () => {
    expect(repositoryRegistered(status(), '/repo')).toBe(true)
    expect(repositoryRegistered(status(), '/other')).toBe(false)
    expect(repositoryRegistered(status(), null)).toBeNull()
    expect(repositoryRegistered(null, '/repo')).toBeNull()
  })

  it('解析手动对端：按空白/逗号切分、去重、忽略空项、保留顺序', () => {
    expect(parseManualPeers('10.0.0.8:41952, 100.64.0.2:41952\n10.0.0.8:41952')).toEqual(['10.0.0.8:41952', '100.64.0.2:41952'])
    expect(parseManualPeers('   ')).toEqual([])
    expect(parseManualPeers('[fd7a::1]:5000')).toEqual(['[fd7a::1]:5000'])
    expect(manualPeerProblem(['10.0.0.8:41952', '[fd7a::1]:5000'])).toBeNull()
    expect(manualPeerProblem(['10.0.0.8', 'x:1'])).toBe('10.0.0.8')
    expect(manualPeerProblem(['host:70000'])).toBe('host:70000')
    expect(formatManualPeers(['a:1', 'b:2'])).toBe('a:1\nb:2')
    expect(formatManualPeers(undefined)).toBe('')
  })

  it('手动对端不截断，超限由 manualPeersOverflow 报出', () => {
    const many = Array.from({ length: 20 }, (_, index) => `10.0.0.${index}:41952`).join('\n')
    expect(parseManualPeers(many)).toHaveLength(20)
    expect(manualPeersOverflow(parseManualPeers(many))).toBe(true)
    expect(manualPeersOverflow(parseManualPeers('10.0.0.1:1\n10.0.0.2:2'))).toBe(false)
  })

  it('中继状态：未配置 / 连接中 / 已连接 / 出错', () => {
    expect(hubState(null)).toBe('idle')
    expect(hubState(status({ hubUrl: undefined }))).toBe('idle')
    expect(hubState(status({ hubUrl: 'wss://hub.example.com/review/', hubConnected: false, hubError: null }))).toBe('connecting')
    expect(hubState(status({ hubUrl: 'wss://hub.example.com/review/', hubConnected: true }))).toBe('connected')
    expect(hubState(status({ hubUrl: 'wss://hub.example.com/review/', hubConnected: false, hubError: '连接中继失败' }))).toBe('error')
    expect(cleanHubUrl('  wss://hub.example.com/hub  ')).toBe('wss://hub.example.com/hub')
    expect(cleanHubToken('  team-token  ')).toBe('team-token')
    expect(cleanHubToken('x'.repeat(300))).toHaveLength(256)
  })

  it('中继上的桌面端：排除自己，按名字排序并统计仓库数', () => {
    const hubPeers = [
      { instanceId: 'a1b2c3d4e5f6', name: 'Me', identities: ['a'] },
      { instanceId: 'zz', name: 'Zoe', identities: ['a', 'b'] },
      { instanceId: 'aa', name: '', identities: ['c'] },
    ]
    const views = hubPeerViews(status({ hubPeers }))
    expect(views.map((view) => view.key)).toEqual(['aa', 'zz'])
    expect(views[1]).toEqual({ key: 'zz', name: 'Zoe', identities: 2 })
    expect(views[0].name).toBe('aa')
    expect(hubPeerViews(null)).toEqual([])
  })

  it('分享链接按来源分组并提取仓库身份', () => {
    const links = [
      'http://192.168.1.10:41952/branchline/review/web/?token=t#abc',
      'http://[fd7a::1]:41952/branchline/review/web/?token=t#abc',
      'https://hub.example.com/review/?token=team#abc',
    ]
    expect(groupShareLinks(links)).toEqual({
      lan: [links[0], links[1]],
      hub: [links[2]],
    })
    expect(shareLinkIdentity(links[0])).toBe('abc')
    expect(shareLinkIdentity('http://host/path')).toBe('')
  })
})
