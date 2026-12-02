import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { PreferencesDialog, type AutoFetchSettings } from './PreferencesDialog'

const noop = () => undefined

const autoFetch: AutoFetchSettings = {
  enabled: true,
  interval: 5,
  pollingEnabled: true,
  pollingInterval: 5,
  lastFetchLabel: null,
  setEnabled: noop,
  setInterval: noop,
  setPollingEnabled: noop,
  setPollingInterval: noop,
}

function render(page: Parameters<typeof PreferencesDialog>[0]['page']) {
  return renderToStaticMarkup(<PreferencesDialog open page={page} onClose={noop} onPageChange={noop} autoFetch={autoFetch} onOpenGitConfig={noop} onOpenCommandLog={noop} onOpenHosting={noop}/>)
}

describe('PreferencesDialog', () => {
  it('renders the general preferences page with live preference controls', () => {
    const html = render('general')
    expect(html).toContain('aria-label="偏好设置"')
    expect(html).toContain('界面语言')
    expect(html).toContain('自动换行')
    expect(html).toContain('显示空白差异')
    expect(html).toContain('Diff 字号')
  })

  it('renders the behaviour page with the auto fetch settings moved from the old status bar', () => {
    const html = render('behaviour')
    expect(html).toContain('启用自动 Fetch')
    expect(html).toContain('获取间隔')
    expect(html).toContain('本地状态采样')
    expect(html).toContain('尚未执行')
  })

  it('renders the shortcuts page from the shared shortcut manifest', () => {
    const html = render('shortcuts')
    expect(html).toContain('聚焦提交搜索')
    expect(html).toContain('⌘ ⇧ F')
  })

  it('renders the update panel on the updates page', () => {
    const html = render('updates')
    expect(html).toContain('版本与更新')
    expect(html).toContain('检查更新')
  })

  it('renders nothing while closed', () => {
    expect(renderToStaticMarkup(<PreferencesDialog open={false} page="general" onClose={noop} onPageChange={noop} autoFetch={autoFetch} onOpenGitConfig={noop} onOpenCommandLog={noop} onOpenHosting={noop}/>)).toBe('')
  })
})
