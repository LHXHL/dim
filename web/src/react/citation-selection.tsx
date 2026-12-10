import { Quote } from "lucide-react"
import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react"
import { createPortal } from "react-dom"
import type { CitationOrigin, CitationTarget } from "./citation"
import { translate } from "./i18n"

const sourceSelector = "[data-quote-origin] > .rw-markdown"
const ignored = "button:not(.rw-task-reference), svg, [aria-hidden=true], [hidden], [role=status], .rw-code-header, [data-citation-ignore]"
const blocks = "blockquote, br, dd, div, dl, dt, h1, h2, h3, h4, h5, h6, hr, li, ol, p, pre, section, table, td, th, tr, ul"
const maxLength = 8_000

function transcriptText(source: HTMLElement) {
  const chunks: { node: Text; start: number; end: number }[] = []
  const parts: string[] = []
  let length = 0
  let separate = false
  function visit(node: Node) {
    if (node instanceof Text && node.length) {
      if (separate && length && !parts.at(-1)!.endsWith("\n") && !node.data.startsWith("\n")) {
        parts.push("\n")
        length++
      }
      chunks.push({ node, start: length, end: length + node.length })
      parts.push(node.data)
      length += node.length
      separate = false
    } else if (node instanceof Element && !node.matches(ignored)) {
      const block = node.matches(blocks)
      separate ||= block
      node.childNodes.forEach(visit)
      separate ||= block
    }
  }
  visit(source)
  return { text: parts.join(""), chunks }
}

export function captureCitation(viewport: HTMLElement, range: Range) {
  const startElement = range.startContainer instanceof Element ? range.startContainer : range.startContainer.parentElement
  const endElement = range.endContainer instanceof Element ? range.endContainer : range.endContainer.parentElement
  const source = startElement?.closest<HTMLElement>(sourceSelector)
  const id = source?.parentElement?.dataset.quoteOrigin
  if (!id || !source || !viewport.contains(source) || !source.contains(range.endContainer) || range.collapsed) return
  if (startElement?.closest(ignored) || endElement?.closest(ignored) || source.querySelector(".rw-markdown-source")) return
  const { text, chunks } = transcriptText(source)
  const selected = chunks.filter(({ node }) => range.intersectsNode(node))
  const first = selected[0]
  const last = selected.at(-1)
  if (!first || !last) return
  const start = first.start + (first.node === range.startContainer ? range.startOffset : 0)
  const end = last.node === range.endContainer ? last.start + range.endOffset : last.end
  const raw = text.slice(start, end)
  const excerpt = raw.trim()
  if (excerpt) return { id, sourceOffset: start + raw.length - raw.trimStart().length, excerpt }
}

export function citationRange(article: Element, { id, sourceOffset, excerpt }: CitationTarget) {
  const source = article.querySelector<HTMLElement>(sourceSelector)
  if (!source || source.parentElement?.dataset.quoteOrigin !== id || sourceOffset === undefined ||
    source.querySelector(".rw-markdown-source")) return
  const { text, chunks } = transcriptText(source)
  const end = sourceOffset + excerpt.length
  if (!excerpt || text.slice(sourceOffset, end) !== excerpt) return
  const first = chunks.find((chunk) => chunk.end > sourceOffset)
  const last = chunks.find((chunk) => chunk.end >= end)
  if (!first || !last) return
  const range = document.createRange()
  range.setStart(first.node, sourceOffset - first.start)
  range.setEnd(last.node, end - last.start)
  return range
}

export function CitationSelection({ viewportRef, quote }: {
  viewportRef: RefObject<HTMLDivElement | null>
  quote: (text: string, origin: CitationOrigin) => void
}) {
  const [selection, setSelection] = useState<{ target: CitationTarget; rect: DOMRect }>()
  const button = useRef<HTMLButtonElement>(null)

  useLayoutEffect(() => {
    if (!button.current || !selection) return
    const { rect } = selection
    const { width, height } = button.current.getBoundingClientRect()
    const top = rect.top > height + 12 ? rect.top - height - 6 : rect.bottom + 6
    button.current.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - width - 8))}px`
    button.current.style.top = `${Math.max(8, Math.min(top, window.innerHeight - height - 8))}px`
  }, [selection])

  useEffect(() => {
    if (!viewportRef.current) return
    const viewport = viewportRef.current
    let dragging = false
    let frame = 0
    function update() {
      cancelAnimationFrame(frame)
      frame = requestAnimationFrame(() => {
        if (dragging) return
        const native = window.getSelection()
        if (!native?.rangeCount || native.isCollapsed) return setSelection(undefined)
        const range = native.getRangeAt(0)
        const target = captureCitation(viewport, range)
        const bounds = viewport.getBoundingClientRect()
        const rect = target && Array.from(range.getClientRects()).reverse().find((line) =>
          line.width > 0 && line.bottom > bounds.top && line.top < bounds.bottom && line.right > bounds.left && line.left < bounds.right)
        setSelection(target && rect ? { target, rect } : undefined)
      })
    }
    function down(event: PointerEvent) {
      if (button.current?.contains(event.target as Node)) return
      dragging = true
      setSelection(undefined)
    }
    function up() { dragging = false; update() }
    function resetDrag() { dragging = false }
    function key(event: KeyboardEvent) {
      if (!button.current || event.defaultPrevented || event.isComposing ||
        (event.target instanceof Element && event.target.closest('dialog, [role="dialog"]'))) return
      if (event.key === "Escape") {
        event.preventDefault()
        if (document.activeElement === button.current) viewport.focus({ preventScroll: true })
        window.getSelection()?.removeAllRanges()
        setSelection(undefined)
      } else if (event.key === "Tab" && !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey &&
        !button.current.disabled && document.activeElement !== button.current &&
        !(document.activeElement instanceof Element && document.activeElement.closest('a, button, input, select, textarea, [contenteditable="true"]'))) {
        event.preventDefault()
        button.current.focus({ preventScroll: true })
      }
    }
    document.addEventListener("selectionchange", update)
    document.addEventListener("pointerdown", down, true)
    document.addEventListener("pointerup", up, true)
    document.addEventListener("pointercancel", up, true)
    document.addEventListener("contextmenu", resetDrag, true)
    document.addEventListener("keydown", key, true)
    viewport.addEventListener("scroll", update, true)
    window.addEventListener("resize", update)
    window.addEventListener("blur", resetDrag)
    return () => {
      cancelAnimationFrame(frame)
      document.removeEventListener("selectionchange", update)
      document.removeEventListener("pointerdown", down, true)
      document.removeEventListener("pointerup", up, true)
      document.removeEventListener("pointercancel", up, true)
      document.removeEventListener("contextmenu", resetDrag, true)
      document.removeEventListener("keydown", key, true)
      viewport.removeEventListener("scroll", update, true)
      window.removeEventListener("resize", update)
      window.removeEventListener("blur", resetDrag)
    }
  }, [viewportRef])

  if (!selection) return null
  const tooLong = selection.target.excerpt.length > maxLength
  return createPortal(<button type="button" className="rw-selection-cite" ref={button} disabled={tooLong}
    aria-label={translate(tooLong ? "chat.shortenCitation" : "chat.citeSelection")}
    onPointerDown={(event) => event.preventDefault()} onClick={() => {
      const { excerpt, ...origin } = selection.target
      window.getSelection()?.removeAllRanges()
      setSelection(undefined)
      quote(excerpt, origin)
    }}><Quote size={14} aria-hidden="true" />{translate(tooLong ? "chat.shortenCitation" : "chat.cite")}</button>, document.body)
}
