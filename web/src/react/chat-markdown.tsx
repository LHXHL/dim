import { fromHtml } from "hast-util-from-html"
import { defaultSchema, sanitize } from "hast-util-sanitize"
import { toJsxRuntime, type Components, type ExtraProps } from "hast-util-to-jsx-runtime"
import type { Element, ElementContent, Nodes } from "hast"
import { ChevronRight, Copy, WrapText } from "lucide-react"
import { createContext, Fragment, lazy, memo, Suspense, use, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react"
import { jsx, jsxs } from "react/jsx-runtime"
import { copyText } from "../clipboard"
import { markdownLinkPath } from "../features/chat/markdown-links"
import { skillSegments } from "../skill-token"
import type { TaskReference } from "./delegations"
import { ImagePreview, type PreviewImage } from "./image-preview"
import { translate } from "./i18n"
import { readLocale, readTheme, useStoreValue } from "./stores"

const words = import("@pierre/words").catch(() => null)
type Words = NonNullable<Awaited<typeof words>>
const Mermaid = lazy(() => import("./mermaid-diagram"))
const streamingBlock = createContext(false)
const markdownSession = createContext<string | undefined>(undefined)
const closedFences = new WeakSet<Element>()
const taskLinks = new WeakMap<Element, NonNullable<ReturnType<TaskReference>>>()
const decoder = new TextDecoder()
const encoder = new TextEncoder()
const cache = new Map<string, string>()
const cacheLimit = 500_000
let cachedSize = 0

type ReplyImages = { sessionId: string; images?: readonly PreviewImage[] }

const schema = {
  ...defaultSchema,
  attributes: {
    ...defaultSchema.attributes,
    pre: ["dataSourcepos"],
    code: [...(defaultSchema.attributes?.code ?? []), "dataMeta"],
    li: [...(defaultSchema.attributes?.li ?? []), "dataSourcepos", "value"],
    span: ["dataLeadingWhitespace"],
  },
  protocols: { ...defaultSchema.protocols, href: ["http", "https", "mailto", "file"] },
}

function plainText(node: Nodes): string {
  if (node.type === "text") return node.value
  return "children" in node ? node.children.map(plainText).join(node.type === "root" ? " " : "") : ""
}

function markdownOptions(user: boolean) {
  return { cjk: true, autolinkBoundaries: true, windowsPaths: true, codeMeta: true, sourcePositions: true,
    singleTilde: !user, leadingWhitespace: user, escapeHtml: user }
}

export function MarkdownPreview({ text, user = false }: { text: string; user?: boolean }) {
  const engine = use(words)
  return useMemo(() => {
    const source = text.slice(0, 1500).replace(/[\uD800-\uDBFF]$/, "")
    if (engine) {
      try {
        const html = decoder.decode(engine.renderToHtml(source, markdownOptions(user)))
        const tree = sanitize(fromHtml(html, { fragment: true }), schema)
        return plainText(tree).replace(/\s+/g, " ").trim()
      } catch {}
    }
    return source.replace(/\s+/g, " ").trim()
  }, [engine, text, user])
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

function CodeSource({ code, language, streaming, wrap }: { code: string; language: string; streaming: boolean; wrap: boolean }) {
  const theme = useStoreValue(readTheme)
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
  return <div className="rw-code-source" data-wrap={wrap || undefined} tabIndex={0} dir="ltr" aria-label={translate("chat.codeBlock")}>
    {!streaming && highlight?.code === code && highlight.language === language && highlight.theme === theme
      ? highlight.content : <pre><code>{code}</code></pre>}
  </div>
}

const components = {
  "dim-task": function MarkdownTask({ node }: ExtraProps) {
    const task = node && taskLinks.get(node)
    if (!node || !task) return null
    const id = plainText(node)
    return <button type="button" className="rw-task-reference" title={id} aria-label={task.title} onClick={task.open}>
      <span className="rw-visually-hidden">{id}</span><span aria-hidden="true">{task.title}</span><ChevronRight size={13} aria-hidden="true" />
    </button>
  },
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
    const sessionId = use(markdownSession)
    const allowed = src !== undefined && (sessionId !== undefined
      ? src.startsWith(`/api/sessions/${encodeURIComponent(sessionId)}/files/`) && /^[\w%-]+$/.test(src.slice(`/api/sessions/${encodeURIComponent(sessionId)}/files/`.length))
      : /^\/api\/sessions\/[\w%-]+\/files\/[\w%-]+$/.test(src))
    return allowed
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
    const [wrap, setWrap] = useState(false)
    if (!code) return <pre>{children}</pre>
    const language = ((Array.isArray(code.properties.className) ? code.properties.className : [])
      .find((name) => String(name).startsWith("language-"))?.toString().slice(9) ?? "").toLowerCase()
    const text = plainText(code).replace(/\n$/, "")
    const settled = !streaming || (node !== undefined && closedFences.has(node))
    const meta = typeof code.properties.dataMeta === "string" ? code.properties.dataMeta : ""
    const titleMatch = /(?:^|\s)(?:title|file(?:name)?)=(?:"([^"]+)"|'([^']+)'|(\S+))/i.exec(meta)
    const title = titleMatch?.[1] ?? titleMatch?.[2] ?? titleMatch?.[3]
      ?? meta.split(/\s+/).find((token) => /^[\w@][\w@./-]*\.[a-z\d]+$/i.test(token))
    const source = <CodeSource code={text} language={language} streaming={!settled} wrap={wrap} />
    const wrapButton = settled && <button type="button" title={translate("chat.wrapCode")} aria-label={translate("chat.wrapCode")}
      aria-pressed={wrap} onClick={() => setWrap(!wrap)}><WrapText size={15} /></button>
    const copy = settled && <ClipboardButton text={text} label={translate("chat.copyCode")} />
    const fence = <div className="rw-code-fence" data-citation-ignore={language === "mermaid" || undefined}>
      {(language || settled) && <div className="rw-code-header"><span>{title ?? (language || "text")}</span>
        {wrapButton}{copy}
      </div>}
      {source}
    </div>
    return language === "mermaid" && settled && text.trim() ? <Suspense fallback={fence}>
      <Mermaid code={text} source={source} title={title} wrap={wrapButton} copy={copy} />
    </Suspense> : fence
  },
} satisfies Partial<Components> & Record<"dim-task", (props: ExtraProps) => ReactNode>

function renderMarkdown(text: string, streaming: boolean, id: string, user: boolean, engine: Words,
  session: ReturnType<Words["createHtmlSession"]> | undefined, taskReference?: TaskReference, replyImages?: ReplyImages) {
  const key = `${user ? "u" : "a"}${text}`
  let html = streaming ? undefined : cache.get(key)
  if (html === undefined) {
    const options = markdownOptions(user)
    html = streaming && session ? session.render(text, { ...options, incomplete: true }).html : decoder.decode(engine.renderToHtml(text, options))
    const size = key.length + html.length + 200
    if (!streaming && size <= cacheLimit / 4) {
      cache.set(key, html)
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
  const headings: Element[] = []
  const images = new Map<string, PreviewImage & { untitled?: boolean }>()
  const filesPrefix = replyImages && `/api/sessions/${encodeURIComponent(replyImages.sessionId)}/files/`
  const inlineImagePaths = new Set<string>()
  function collectImage(href: string, alt?: string) {
    if (!replyImages || !filesPrefix || /^(?:https?:)?\/\//i.test(href)) return
    if (href.startsWith(filesPrefix) && /^[\w%-]+$/.test(href.slice(filesPrefix.length))) {
      if (!images.has(href)) images.set(href, { src: href, label: alt || "", untitled: !alt })
      return
    }
    const path = markdownLinkPath(href)?.replace(/^(?:\.\/)+/, "")
    if (!path || path.startsWith("//") || path.startsWith("/api/") || !/\.(?:png|jpe?g|webp|gif)$/i.test(path)) return
    const filename = path.slice(path.lastIndexOf("/") + 1)
    const src = `/api/sessions/${encodeURIComponent(replyImages.sessionId)}/workspace-image?${new URLSearchParams({ path })}`
    if (!images.has(src)) images.set(src, { src, filename, label: alt || filename })
  }
  let bytes: Uint8Array | undefined
  function sourceRange(position: unknown) {
    if (typeof position !== "string") return
    const range = /^(\d+)-(\d+)$/.exec(position)
    if (!range) return
    bytes ??= encoder.encode(text)
    return decoder.decode(bytes.subarray(Number(range[1]), Number(range[2])))
  }
  function prepare(node: Nodes, inCode = false) {
    if (node.type === "element") {
      if (!inCode && node.tagName === "a" && typeof node.properties.href === "string") collectImage(node.properties.href)
      if (!inCode && node.tagName === "img" && typeof node.properties.src === "string")
        collectImage(node.properties.src, typeof node.properties.alt === "string" ? node.properties.alt : undefined)
      if (!inCode && node.tagName === "code") {
        const code = plainText(node)
        const task = taskReference?.(code)
        if (task) {
          taskLinks.set(node, task)
          node.tagName = "dim-task"
          return
        }
        if (replyImages && /^[^\s<>]+\.(?:png|jpe?g|webp|gif)$/i.test(code)) inlineImagePaths.add(code)
      }
      if (typeof node.properties.id === "string") fragments.add(node.properties.id)
      if (node.tagName === "a") links.push(node)
      if (/^h[1-6]$/.test(node.tagName)) headings.push(node)
      if (node.tagName === "pre" && streaming) {
        const source = sourceRange(node.properties.dataSourcepos)
        const opening = source && /^(`{3,}|~{3,})/.exec(source)?.[1]
        const closing = source && /[\r\n][ \t>]*(`{3,}|~{3,})[ \t\r]*$/.exec(source)?.[1]
        if (source && opening && closing && opening[0] === closing[0] && closing.length >= opening.length &&
          source.replace(/\r$/, "").split(/\r\n|\r|\n/).length > plainText(node).split(/\r\n|\r|\n/).length) {
          closedFences.add(node)
        }
      }
      if (node.tagName === "ol" && user) {
        let expected = Number(node.properties.start ?? 1)
        for (const item of node.children) {
          if (item.type !== "element" || item.tagName !== "li") continue
          const source = sourceRange(item.properties.dataSourcepos)
          const marker = source && /^[ \t]*(\d{1,9})[.)]/.exec(source)?.[1]
          const value = marker ? Number(marker) : expected
          if (value !== expected) item.properties.value = String(value)
          expected = value + 1
        }
      }
      delete node.properties.dataSourcepos
      inCode ||= node.tagName === "code" || node.tagName === "a" || node.tagName === "pre"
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
  for (const heading of headings) {
    if (heading.properties.id) continue
    const slug = plainText(heading).trim().toLowerCase().replace(/[^\p{Alphabetic}\p{M}\p{Nd}\p{Pc}\p{Join_Control} -]/gu, "").replace(/ /g, "-")
    if (!slug) continue
    let fragment = id + slug
    for (let suffix = 1; fragments.has(fragment); suffix++) fragment = `${id}${slug}-${suffix}`
    heading.properties.id = fragment
    fragments.add(fragment)
  }
  for (const link of links) {
    const href = link.properties.href
    if (typeof href !== "string" || !href.startsWith("#")) continue
    let fragment: string
    try { fragment = id + decodeURIComponent(href.slice(1)) } catch { continue }
    if (fragments.has(fragment)) link.properties.href = `#${fragment}`
  }
  if (!images.size) {
    for (const path of inlineImagePaths) if (path.includes("/")) collectImage(path)
    const filenames = new Set([...images.values()].map(image => image.filename))
    for (const path of inlineImagePaths) if (!path.includes("/") && !filenames.has(path)) collectImage(path)
  }
  const collectedImages = images.size ? [...images.values()].map((image, index) => image.untitled
    ? { src: image.src, filename: image.filename, label: translate("chat.imageNumber", { number: index + 1, total: images.size }) }
    : { src: image.src, filename: image.filename, label: image.label }) : undefined
  return <>{toJsxRuntime(tree, { Fragment, jsx, jsxs, components, passNode: true, passKeys: true })}
    <ReplyGallery images={collectedImages ?? replyImages?.images} />
  </>
}

function ReplyGallery({ images }: { images?: readonly PreviewImage[] }) {
  if (!images?.length) return null
  const gallery = [...new Map(images.map(image => [image.src, image])).values()]
  return <div className="rw-reply-gallery" data-citation-ignore>
    <ImagePreview summary src={gallery[0]!.src} label={gallery[0]!.label} gallery={gallery}
      openLabel={translate("chat.replyImages", { count: gallery.length })} />
  </div>
}

type Props = { text: string; sessionId?: string; streaming?: boolean; user?: boolean; taskReference?: TaskReference; replyImages?: ReplyImages }

function MarkdownContent({ text, sessionId, streaming = false, user = false, taskReference, replyImages }: Props) {
  const engine = use(words)
  const locale = useStoreValue(readLocale)
  const htmlSession = useRef<ReturnType<Words["createHtmlSession"]>>(undefined)
  if (streaming && engine && !htmlSession.current) htmlSession.current = engine.createHtmlSession()
  const id = useId()
  const content = useMemo(() => {
    void locale
    if (engine) {
      try { return renderMarkdown(text, streaming, `message-${id}-`, user, engine, htmlSession.current, taskReference, replyImages) } catch {}
    }
    return <><div className="rw-markdown-source">{text}</div><ReplyGallery images={replyImages?.images} /></>
  }, [text, streaming, user, id, engine, taskReference, replyImages, locale])
  return <markdownSession.Provider value={sessionId ?? replyImages?.sessionId}>
    <streamingBlock.Provider value={streaming}>{content}</streamingBlock.Provider>
  </markdownSession.Provider>
}

export const Markdown = memo(function Markdown({ text, sessionId, streaming, user, taskReference, replyImages }: Props) {
  return <div className="rw-markdown" data-streaming={streaming || undefined} dir="auto">
    <Suspense fallback={<div className="rw-markdown-source">{text}</div>}>
      <MarkdownContent text={text} sessionId={sessionId} streaming={streaming} user={user} taskReference={taskReference} replyImages={replyImages} />
    </Suspense>
  </div>
})
