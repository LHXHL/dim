import { fromHtml } from "hast-util-from-html"
import { defaultSchema, sanitize } from "hast-util-sanitize"
import { toJsxRuntime, type Components } from "hast-util-to-jsx-runtime"
import type { Element, ElementContent, Nodes } from "hast"
import { Copy } from "lucide-react"
import { createContext, Fragment, lazy, memo, Suspense, use, useEffect, useId, useMemo, useState, type ReactNode } from "react"
import { jsx, jsxs } from "react/jsx-runtime"
import { copyText } from "../clipboard"
import { markdownLinkPath } from "../features/chat/markdown-links"
import { skillSegments } from "../skill-token"
import { translate } from "./i18n"
import { appearance, useStoreValue } from "./stores"

const words = import("@pierre/words").then(({ renderToHtml }) => renderToHtml, () => null)
const Mermaid = lazy(() => import("./mermaid-diagram"))
const streamingBlock = createContext(false)
const decoder = new TextDecoder()
const cache = new Map<string, string>()
const cacheLimit = 500_000
let cachedSize = 0

const schema = {
  ...defaultSchema,
  protocols: { ...defaultSchema.protocols, href: ["http", "https", "mailto", "file"] },
}

function plainText(node: Nodes): string {
  if (node.type === "text") return node.value
  return "children" in node ? node.children.map(plainText).join("") : ""
}

function ClipboardButton({ text, label }: { text: string; label: string }) {
  const [result, setResult] = useState("")
  return <span className="rw-markdown-copy">
    <button type="button" aria-label={label} title={label} onClick={() => {
      void copyText(text).then(() => setResult(translate("chat.codeCopied")), () => setResult(translate("chat.copyFailed")))
    }}><Copy size={14} aria-hidden="true" /></button>
    <span role="status" className="rw-visually-hidden">{result}</span>
  </span>
}

function CodeSource({ code, language, streaming }: { code: string; language: string; streaming: boolean }) {
  const theme = useStoreValue(() => appearance.resolvedTheme)
  const [highlight, setHighlight] = useState<{ code: string; language: string; theme: string; content: ReactNode }>()
  useEffect(() => {
    if (!language || streaming || code.length > 80_000) return
    let stale = false
    void import("../vendor/shiki-web").then(async ({ bundledLanguages, codeToHast }) => {
      if (!Object.hasOwn(bundledLanguages, language)) return
      const tree = await codeToHast(code, { lang: language, theme: `vitesse-${theme}` })
      if (!stale) setHighlight({ code, language, theme, content: toJsxRuntime(tree, { Fragment, jsx, jsxs }) })
    }).catch(() => {})
    return () => { stale = true }
  }, [code, language, streaming, theme])
  return <div className="rw-code-source" tabIndex={0} dir="ltr" aria-label="Code block">
    {!streaming && highlight?.code === code && highlight.language === language && highlight.theme === theme
      ? highlight.content : <pre><code>{code}</code></pre>}
  </div>
}

const components: Partial<Components> = {
  a: function MarkdownLink({ node: _node, children, href, ...props }) {
    const [feedback, setFeedback] = useState("")
    const external = href !== undefined && /^(?:https?:)?\/\//i.test(href)
    const path = !external && href ? markdownLinkPath(href) : undefined
    if (path) return <><button type="button" className="rw-copy-path" title={path} onClick={() => {
      void copyText(path).then(() => setFeedback(translate("chat.pathCopied")), () => setFeedback(translate("chat.copyFailed")))
    }}>{children} <small><Copy size={12} aria-hidden="true" /> {translate("chat.copyPath")}</small></button>
      <span role="status" className="rw-visually-hidden">{feedback}</span></>
    if (!href) return <>{children}</>
    return <a {...props} href={href} target={external ? "_blank" : undefined} rel={external ? "noopener noreferrer" : undefined}>{children}</a>
  },
  img: function MarkdownImage({ node: _node, src, alt }) {
    return src && /^\/api\/sessions\/[\w%-]+\/files\/[\w%-]+$/.test(src)
      ? <img className="rw-attachment" src={src} alt={alt ?? ""} loading="lazy" />
      : <span>{alt}</span>
  },
  table: function MarkdownTable({ node: _node, children, ...props }) {
    return <div className="rw-markdown-table" tabIndex={0} role="region" aria-label="Markdown table">
      <table {...props}>{children}</table>
    </div>
  },
  pre: function MarkdownFence({ node, children }) {
    const code = (node as Element | undefined)?.children.find((child: ElementContent): child is Element => child.type === "element" && child.tagName === "code")
    const streaming = use(streamingBlock)
    if (!code) return <pre>{children}</pre>
    const language = ((Array.isArray(code.properties.className) ? code.properties.className : [])
      .find((name) => String(name).startsWith("language-"))?.toString().slice(9) ?? "").toLowerCase()
    const text = plainText(code).replace(/\n$/, "")
    const source = <CodeSource code={text} language={language} streaming={streaming} />
    const copy = !streaming && <ClipboardButton text={text} label={translate("chat.copyCode")} />
    const fence = <div className="rw-code-fence">
      {(language || !streaming) && <div className="rw-code-header"><span>{language}</span>
        {copy}
      </div>}
      {source}
    </div>
    return language === "mermaid" && !streaming && text.trim() ? <Suspense fallback={fence}>
      <Mermaid code={text} source={source} copy={copy} />
    </Suspense> : fence
  },
}

function renderMarkdown(text: string, streaming: boolean, id: string, user: boolean, renderToHtml: NonNullable<Awaited<typeof words>>) {
  let html = streaming ? undefined : cache.get(text)
  if (html === undefined) {
    html = decoder.decode(renderToHtml(text, { cjk: true, incomplete: streaming, allowedHtml: { details: ["open"], summary: [], br: [], kbd: [] } }))
    const size = text.length + html.length + 200
    if (!streaming && size <= cacheLimit / 4) {
      cache.set(text, html)
      cachedSize += size
      for (const [oldest, markup] of cache) {
        if (cachedSize <= cacheLimit) break
        cache.delete(oldest)
        cachedSize -= oldest.length + markup.length + 200
      }
    }
  }
  const tree = sanitize(fromHtml(html, { fragment: true }), { ...schema, clobberPrefix: id })
  const fragments = new Set<string>()
  const links: Element[] = []
  function prepare(node: Nodes, inCode = false) {
    if (node.type === "element") {
      if (typeof node.properties.id === "string") fragments.add(node.properties.id)
      if (node.tagName === "a") links.push(node)
      inCode ||= node.tagName === "code" || node.tagName === "a"
    }
    if (node.type !== "root" && node.type !== "element") return
    for (let i = 0; i < node.children.length; i++) {
      const child = node.children[i]!
      if (user && !inCode && child.type === "text" && child.value.includes("/skill:")) {
        const tokens = skillSegments(child.value).map(({ text, skill }) => skill
          ? { type: "element" as const, tagName: "span", properties: { className: ["rw-skill-mark"] }, children: [{ type: "text" as const, value: text }] }
          : { type: "text" as const, value: text })
        node.children.splice(i, 1, ...tokens)
        i += tokens.length - 1
      } else prepare(child, inCode)
    }
  }
  prepare(tree)
  for (const link of links) {
    const href = link.properties.href
    if (typeof href === "string" && href.startsWith("#") && fragments.has(id + href.slice(1))) link.properties.href = `#${id}${href.slice(1)}`
  }
  return toJsxRuntime(tree, { Fragment, jsx, jsxs, components, passNode: true, passKeys: true })
}

type Props = { text: string; streaming?: boolean; user?: boolean }

function MarkdownContent({ text, streaming = false, user = false }: Props) {
  const engine = use(words)
  const id = useId()
  const content = useMemo(() => {
    if (engine) {
      try { return renderMarkdown(text, streaming, `message-${id}-`, user, engine) } catch {}
    }
    return <div className="rw-markdown-source">{text}</div>
  }, [text, streaming, user, id, engine])
  return <streamingBlock.Provider value={streaming}>{content}</streamingBlock.Provider>
}

export const Markdown = memo(function Markdown({ text, streaming, user }: Props) {
  return <div className="rw-markdown" data-streaming={streaming || undefined} dir="auto">
    <Suspense fallback={<div className="rw-markdown-source">{text}</div>}>
      <MarkdownContent text={text} streaming={streaming} user={user} />
    </Suspense>
  </div>
})
