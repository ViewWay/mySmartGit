import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import { zh } from './i18n/messages/zh'

const styles = readFileSync(new URL('./styles.css', import.meta.url), 'utf8')
const tokens = readFileSync(new URL('./styles/tokens.css', import.meta.url), 'utf8')
const components = readFileSync(new URL('./styles/components.css', import.meta.url), 'utf8')
const features = readFileSync(new URL('./styles/features.css', import.meta.url), 'utf8')
const layout = readFileSync(new URL('./styles/layout.css', import.meta.url), 'utf8')
const themeOverrides = readFileSync(new URL('./styles/theme-overrides.css', import.meta.url), 'utf8')
const app = readFileSync(new URL('./App.tsx', import.meta.url), 'utf8')
const diffPanel = readFileSync(new URL('./features/diff/DiffPanel.tsx', import.meta.url), 'utf8')

describe('semantic style architecture', () => {
  it('loads styles through explicit cascade layers', () => {
    expect(styles).toContain('@layer tokens, base, layout, components, features, theme-overrides;')
    expect(styles).toContain("@import './styles/tokens.css' layer(tokens);")
    expect(styles).toContain("@import './styles/theme-overrides.css' layer(theme-overrides);")
  })

  it('defines theme-independent semantic tokens for controls and surfaces', () => {
    expect(tokens).toContain('--surface-control:')
    expect(tokens).toContain('--surface-hover:')
    expect(tokens).toContain('--text-on-accent:')
    expect(tokens).toContain('--danger-solid:')
    expect(tokens).toContain('--danger-hover:')
  })

  it('defines the W6 semantic surface, border, text, and diff scales', () => {
    for (const token of [
      '--surface-app:', '--surface-sidebar:', '--surface-content:', '--surface-elevated:', '--surface-active:',
      '--border-subtle:', '--border:', '--border-strong:',
      '--text-primary:', '--text-secondary:', '--text-tertiary:', '--text-inverse:',
      '--diff-add-bg:', '--diff-del-bg:', '--diff-add-gutter:', '--diff-del-gutter:', '--diff-hunk-bg:',
    ]) {
      expect(tokens).toContain(token)
    }
  })

  it('keeps legacy aliases mapped to the W6 semantic tokens', () => {
    expect(tokens).toContain('--bg: var(--surface-app);')
    expect(tokens).toContain('--panel: var(--surface-content);')
    expect(tokens).toContain('--panel-2: var(--surface-elevated);')
    expect(tokens).toContain('--line: var(--border);')
    expect(tokens).toContain('--text: var(--text-primary);')
    expect(tokens).toContain('--muted: var(--text-secondary);')
  })

  it('exposes the extended syntax palette and W6 typography primitives', () => {
    for (const token of [
      '--syntax-function:', '--syntax-property:', '--syntax-tag:', '--syntax-attribute:',
      '--syntax-operator:', '--syntax-punctuation:', '--syntax-meta:', '--syntax-regexp:',
      '--syntax-inserted:', '--syntax-deleted:', '--syntax-invalid:',
      '--font-ui:', '--radius-sm:', '--radius-md:', '--radius-lg:', '--shadow-1:', '--shadow-2:',
    ]) {
      expect(tokens).toContain(token)
    }
  })

  it('applies the W6 control metrics, focus ring, and elevation', () => {
    expect(components).toContain('.button-secondary, .button-primary, .button-danger { height: 28px;')
    expect(components).toContain('.button-compact { height: 24px;')
    expect(components).toContain('box-shadow: 0 0 0 2px var(--accent-dim);')
    expect(components).toContain('border-radius: var(--radius-lg);')
    expect(components).toContain('box-shadow: var(--shadow-2);')
    expect(layout).toContain('grid-template-rows: 50px minmax(0, 1fr);')
  })

  it('keeps shared button behavior in the owning component layer', () => {
    expect(components).toContain('.button-secondary, .button-primary, .button-danger')
    expect(components).toContain('.button-icon {')
    expect(components).toContain('color: var(--text-secondary);')
    expect(components).toContain('background: var(--surface-control);')
    expect(components).toContain('background: var(--danger-solid);')
    expect(components).toContain('background: var(--danger-hover);')
  })

  it('does not duplicate common controls in the light-theme exception layer', () => {
    expect(themeOverrides).not.toContain('.theme-light .button-secondary')
    expect(themeOverrides).not.toContain('.theme-light .button-danger')
    expect(themeOverrides).not.toContain('.theme-light .fetch-button')
  })

  it('uses theme tokens for app notices', () => {
    const noticeRule = components.match(/\.app-notice \{[^}]+\}/)?.[0] ?? ''
    expect(noticeRule).toContain('color: var(--accent-text);')
    expect(noticeRule).toContain('background: var(--accent-dim);')
  })

  it('keeps the worktree select menu outside the dialog clipping boundary', () => {
    expect(features).toContain('.branch-dialog.worktree-dialog { overflow: visible; }')
    expect(components).not.toContain('.worktree-dialog { overflow: visible; }')
  })

  it('keeps sticky diff file headers opaque and search hits visually distinct', () => {
    const fileHeaderRule = features.split('\n').find((line) => line.startsWith('.file-header {')) ?? ''
    const searchMatchRule = features.match(/\.commit-row\.search-match \{[^}]+\}/)?.[0] ?? ''
    expect(fileHeaderRule).toContain('background: var(--code-surface);')
    expect(searchMatchRule).toContain('box-shadow: inset 3px 0')
    expect(features).toContain('.diff-viewer *::-webkit-scrollbar-button { width: 0; height: 0; display: none; }')
  })

  it('draws height-scaled green and red difference ranges in both overview columns', () => {
    expect(features).toContain('.diff-overview-marker.add { background: var(--success); }')
    expect(features).toContain('.diff-overview-marker.del { background: var(--danger); }')
    expect(features).toContain('.diff-overview.split .diff-overview-marker.old')
    expect(features).toContain('.diff-overview.split .diff-overview-marker.new')
    expect(diffPanel).toContain('height: `${height}%`')
  })

  it('keeps diff actions aligned with compact line numbers and highlights row actions', () => {
    expect(features).toContain('.diff-panel.stage-actions-enabled .code-row { grid-template-columns: 32px var(--diff-line-number-width, 5ch) 26px')
    expect(components).toContain('.diff-panel.stage-actions-enabled .split-code-side { grid-template-columns: var(--diff-line-number-width, 5ch) 26px')
    expect(features).toContain('.diff-block-actions { position: absolute;')
    expect(features).toContain('flex-direction: column; align-items: center; overflow: hidden;')
    expect(features).toContain('.diff-block-actions > button { position: static; width: 24px; height: 20px;')
    expect(diffPanel).toContain('className={`split-code-side')
    // Rows are sized from the measured wrap heights, including split action rows.
    expect(diffPanel).toContain('style={{ height: heights[index] }}')
    expect(diffPanel).toContain("split-action-row\" style={{ height: heights[index] }}")
    expect(components).toContain('.line-action-add:hover, .line-action-add:focus-visible')
    expect(components).toContain('.line-action-del:hover, .line-action-del:focus-visible')
  })

  it('allows committer and branch filters to select multiple values', () => {
    expect(zh['history.filter.committerMulti']).toBe('筛选提交人（可多选）')
    expect(zh['history.filter.byBranch']).toBe('按分支筛选（可多选）')
    expect(zh['history.filter.committer']).toBe('筛选提交人')
    expect(app).toContain("t('history.filter.committerMulti')")
    expect(app).toContain("t('history.filter.byBranch')")
    expect(app).toContain('committerName(commit)')
    // Nimble 式：分支/提交人/时间/列开关集中在标题栏「显示」浮层。
    expect(app).toContain('checked={branchFilter.includes(branch)}')
    expect(app).toContain('setCommitterFilter((values) => toggleFilterValue(values, committer))')
    expect(app).toContain('const committerColumnVisible = visibleColumns.committer ?? true')
    expect(app).toMatch(/className="options-head">\{t\('history\.filter\.committerMulti'\)\}/)
  })

  it('places the diff close control at the far end of the toolbar', () => {
    const closeRule = features.match(/\.diff-close-control \{[^}]+\}/)?.[0] ?? ''
    expect(closeRule).toContain('margin-left: auto;')
  })

  it('keeps the cherry-pick progress indicator above its dialog', () => {
    expect(layout).toContain('.operation-indicator.cherry-pick { z-index: 1201; }')
    expect(app).toContain("activeOperation?.key === 'cherry-pick' ? 'cherry-pick' : ''")
  })

  it('omits branch navigation and switching from the branch context menu', () => {
    const branchMenu = app.match(/\{contextBranch && <ContextMenu[\s\S]*?\n    <\/ContextMenu>\}/)?.[0] ?? ''
    expect(branchMenu).not.toContain('定位到分支提交')
    expect(branchMenu).not.toContain('切换到该分支')
  })

  it('closes the search palette on outside pointer input', () => {
    expect(app).toContain("document.addEventListener('pointerdown'")
    expect(app).toContain("?.contains(event.target as Node)")
    expect(app).toContain("closePalette()")
  })

  it('keeps all diff toolbar actions reachable when search is open', () => {
    expect(features).toContain('.diff-toolbar { flex-wrap: wrap;')
    expect(features).toContain('.diff-search-bar { flex: 1 1 180px;')
  })

  it('keeps standard scrollbar properties off diff scroll containers', () => {
    const base = readFileSync(new URL('./styles/base.css', import.meta.url), 'utf8')
    const codeDiffRule = features.match(/\.code-diff \{[^}]+\}/)?.[0] ?? ''
    const splitDiffRule = components.match(/\.split-diff-pane \{[^}]+\}/)?.[0] ?? ''
    expect(features).toContain('.diff-viewer { position: relative; min-width: 0; min-height: 0; overflow: hidden; scrollbar-color: auto; }')
    expect(features).not.toContain('.code-diff::-webkit-scrollbar:vertical')
    expect(features).toContain('.code-diff::-webkit-scrollbar-button { display: none; }')
    expect(themeOverrides).toContain('.theme-light *:not(.diff-viewer):not(.diff-viewer *)')
    expect(base).toContain('*:not(.diff-viewer):not(.diff-viewer *) { scrollbar-width: thin; scrollbar-color: var(--border-strong) transparent; }')
    expect(codeDiffRule).not.toMatch(/scrollbar-(?:width|color)\s*:/)
    expect(splitDiffRule).not.toMatch(/scrollbar-(?:width|color)\s*:/)
  })

  it('aligns staging section labels independently from their action buttons', () => {
    expect(features).toContain('.stage-section-header { grid-template-columns: auto minmax(0, 1fr) auto;')
    expect(features).toContain('.stage-section-name { grid-column: 2;')
  })

  it('renders diff file paths without a decorative leading arrow', () => {
    expect(diffPanel).not.toContain('<ChevronDown size={14}/><code title={activeFileInfo?.path}')
  })

  it('keeps scan-result checkboxes sized independently of the add-dialog input rule', () => {
    const repositoryManager = readFileSync(new URL('./styles/repository-dialogs.css', import.meta.url), 'utf8')
    const checkboxRule = repositoryManager.match(/\.repository-scan-row input\[type='checkbox'\] \{[^}]+\}/)?.[0] ?? ''
    // 复选框若继承 .repository-add-dialog input 的 100% 宽，会把行内仓库路径文本挤成 0 宽。
    expect(checkboxRule).toContain('flex-shrink: 0;')
    expect(checkboxRule).toContain('width: 14px;')
    expect(checkboxRule).toContain('height: 14px;')
    expect(checkboxRule).toContain('background: none;')
  })

  it('opens commit details from a selected row and closes them from the panel', () => {
    expect(app).toContain("usePersistentState('branchline.inspectorCollapsed.v2', true")
    expect(app).toContain('onSelect={jumpToCommit}')
    expect(app).toContain('setInspectorCollapsed(false)')
    expect(app).toContain('onClose={() => setInspectorCollapsed(true)}')
    expect(app).toContain('className="details-bar"')
    expect(app).not.toContain('title={inspectorCollapsed ? \'展开右侧面板\' : \'收起右侧面板\'}')
  })
})
