import Markdown, { type Components } from 'react-markdown'
import remarkGfm from 'remark-gfm'

const REMARK_PLUGINS = [remarkGfm]

// 仓库里的 Markdown 是不可信内容：链接一律新窗口打开，避免把应用窗口导航走。
const COMPONENTS: Components = {
  a: ({ node: _node, ...props }) => <a {...props} target="_blank" rel="noopener noreferrer"/>,
}

/**
 * Markdown 渲染预览：只用 react-markdown 的默认管线（不接 rehype-raw），
 * 原始 HTML 不会被当成标签执行；危险链接协议由 defaultUrlTransform 过滤。
 */
export function MarkdownPreview({ text }: { text: string }) {
  return <div className="markdown-preview">
    <Markdown remarkPlugins={REMARK_PLUGINS} components={COMPONENTS}>{text}</Markdown>
  </div>
}
