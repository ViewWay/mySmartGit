import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it } from 'vitest'
import { MarkdownPreview } from './MarkdownPreview'

describe('markdown preview', () => {
  it('renders headings, emphasis and GFM tables', () => {
    const html = renderToStaticMarkup(<MarkdownPreview text={'# 标题\n\n**加粗** 与 `code`\n\n| a | b |\n| - | - |\n| 1 | 2 |\n'}/>)
    expect(html).toContain('<h1>标题</h1>')
    expect(html).toContain('<strong>加粗</strong>')
    expect(html).toContain('<code>code</code>')
    expect(html).toContain('<table>')
  })

  it('keeps repository HTML inert and opens links in a new window', () => {
    const html = renderToStaticMarkup(<MarkdownPreview text={'<script>alert(1)</script>\n\n[文档](https://example.com)\n'}/>)
    expect(html).not.toContain('<script>')
    expect(html).toContain('href="https://example.com"')
    expect(html).toContain('target="_blank"')
    expect(html).toContain('rel="noopener noreferrer"')
  })

  it('drops dangerous link protocols', () => {
    const html = renderToStaticMarkup(<MarkdownPreview text={'[点我](javascript:alert(1))\n'}/>)
    expect(html).not.toContain('javascript:')
  })
})
