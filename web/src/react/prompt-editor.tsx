import { Extension, InputRule, type Editor } from "@tiptap/core"
import { closeHistory } from "@tiptap/pm/history"
import { Fragment, Slice, type Node, type Schema } from "@tiptap/pm/model"
import { liftListItem, splitListItem } from "@tiptap/pm/schema-list"
import { Selection } from "@tiptap/pm/state"
import { EditorContent, useEditor } from "@tiptap/react"
import StarterKit from "@tiptap/starter-kit"
import { defaultMarkdownParser, defaultMarkdownSerializer, MarkdownParser, MarkdownSerializer } from "prosemirror-markdown"
import { useImperativeHandle, useLayoutEffect, useRef, type Ref } from "react"
import { quoteInto } from "../features/chat/quote"
import type { FileMention } from "../mentions"
import { CitationActions } from "./citation-chip"
import { citationText, type CitationOrigin, type CitationTarget, type DraftCitation } from "./citation"
import { chip, chipify, chipText, clipboardWithoutChips, CompleteSkillChip, fileChip, PromptChip } from "./prompt-chips"
import { editCodeBlock, PromptCodeBlock } from "./prompt-code-block"

const { nodes, marks } = defaultMarkdownSerializer
const serializer = new MarkdownSerializer({
  ...nodes,
  text: (state, node) => state.text(node.text!, false),
  promptChip: (state, node) => state.text(chipText(node), false),
  hardBreak: (state) => state.write("\n"),
  codeBlock(state, node) {
    const opening: string = node.attrs.fence
    let length = opening.length
    for (const [ , run] of node.textContent.matchAll(/^ {0,3}(`+|~+)[ \t]*$/gm)) {
      if (run![0] === opening[0]) length = Math.max(length, run!.length + 1)
    }
    const fence = opening[0]!.repeat(length)
    state.write(`${fence}${node.attrs.language ?? ""}\n`)
    state.text(node.textContent, false)
    state.write(`\n${fence}`)
    state.closeBlock(node)
  },
  horizontalRule: nodes.horizontal_rule!,
  bulletList: (state, node) => state.renderList(node, "  ", () => "- "),
  orderedList(state, node) {
    const start: number = node.attrs.start
    const width = String(start + node.childCount - 1).length
    state.renderList(node, " ".repeat(width + 2), (index) => `${String(start + index).padStart(width)}. `)
  },
  listItem: nodes.list_item!,
}, { bold: marks.strong!, italic: marks.em!, strike: { open: "~~", close: "~~", mixable: true, expelEnclosingWhitespace: true },
  code: marks.code!, link: marks.link! })

const parsers = new WeakMap<Schema, MarkdownParser>()
const tokenizer = defaultMarkdownParser.tokenizer.enable("strikethrough")

function content(editor: Editor, text: string, mentions: readonly FileMention[], quotes: readonly (DraftCitation | string)[] = []): Node {
  const schema = editor.schema
  const citations = new Map<string, ReturnType<typeof quoteAttrs>>()
  const original = text
  let marker = "\uE000"
  while (text.includes(marker)) marker += "\uE000"
  let from = 0
  let removed = 0
  for (const saved of quotes) {
    const citation = typeof saved === "string" ? { block: saved } : saved
    const source = citationText(citation)
    const legacy = original.indexOf(source)
    const at = citation.at === undefined
      ? legacy < 0 || legacy !== original.lastIndexOf(source) ? -1 : legacy - removed
      : citation.at - removed
    if (at < from || !text.startsWith(source, at)) continue
    const key = `${marker}${citations.size}\uE001`
    citations.set(key, quoteAttrs(citation))
    text = text.slice(0, at) + key + text.slice(at + source.length)
    removed += source.length - key.length
    from = at + key.length
  }
  let parser = parsers.get(schema)
  if (!parser) {
    const listAttrs = defaultMarkdownParser.tokens.bullet_list!.getAttrs!
    parser = new MarkdownParser(schema, tokenizer, {
      paragraph: { block: "paragraph" }, blockquote: { block: "blockquote" },
      heading: defaultMarkdownParser.tokens.heading!,
      fence: { block: "codeBlock", getAttrs: (token) => ({ fence: token.markup, language: token.info }) },
      code_block: { block: "codeBlock" }, hr: { node: "horizontalRule" },
      bullet_list: { block: "bulletList", getAttrs: listAttrs }, list_item: { block: "listItem" },
      ordered_list: { block: "orderedList", getAttrs: (token, tokens, index) => ({
        ...listAttrs(token, tokens, index), start: Number(token.attrGet("start") ?? 1),
      }) },
      hardbreak: { node: "hardBreak" }, softbreak: { node: "hardBreak" },
      strong: { mark: "bold" }, em: { mark: "italic" }, s: { mark: "strike" },
      code_inline: { mark: "code" }, link: defaultMarkdownParser.tokens.link!,
    })
    parsers.set(schema, parser)
  }
  const plain = (value: string) => value.split(/\r\n|\r|\n/).flatMap((line, index) => [
    ...(index ? [schema.node("hardBreak")] : []), ...(line ? [schema.text(line)] : []),
  ])
  try {
    const body = citations.size ? text.replace(/[ \t\n]+$/, "") : text
    const parsed = parser.parse(body)
    if (serializer.serialize(parsed) === body) {
      const last = parsed.lastChild
      const blocks = body !== text && last?.type.name === "paragraph"
        ? parsed.content.replaceChild(parsed.childCount - 1, last.copy(last.content.append(Fragment.from(plain(text.slice(body.length))))))
        : parsed.content
      const next = chipify(parsed.copy(blocks), mentions, citations)
      if (serializer.serialize(next) === original) return next
    }
  } catch {}
  return chipify(schema.node("doc", null, [schema.node("paragraph", null, plain(text))]), mentions, citations)
}

function quoteAttrs(citation: DraftCitation) {
  const detail = citation.block.split("\n").map((line) => line.slice(2)).join("\n")
  return { kind: "quote" as const, citation, label: detail.trim().replace(/\s+/g, " "), detail }
}

const PromptLists = Extension.create({
  name: "promptLists",
  addGlobalAttributes() {
    return [{ types: ["bulletList", "orderedList"], attributes: { tight: { default: true, rendered: false } } }]
  },
  addInputRules() {
    return [new InputRule({
      find: /^(?:-|1\.) $/,
      handler({ state, range, match }) {
        const $start = state.doc.resolve(range.from)
        if (range.to !== $start.end() || $start.depth < 3 || $start.index(-1) !== 0 || $start.index(-2) === 0) return null
        const list = match[0] === "- " ? state.schema.nodes.bulletList : state.schema.nodes.orderedList
        if ($start.node(-2).type !== list) return null
        state.tr.delete(range.from, range.to)
      },
    })]
  },
})

const extensions = [StarterKit.configure({ underline: false, codeBlock: false, trailingNode: false, link: { openOnClick: false, enableClickSelection: false, autolink: false } }), PromptCodeBlock, PromptChip, CompleteSkillChip, PromptLists]

export type PromptSelection = { before: string; at: number; spaceAfter: boolean }
export type PromptEditorHandle = {
  focus: (position?: "end") => void
  atHistoryEdge: (direction: "up" | "down") => boolean
  quote: (text: string, origin?: CitationOrigin) => void
  insertMention: (from: number, to: number, text: string, mention?: FileMention) => void
}

type Props = {
  ref: Ref<PromptEditorHandle>
  value: string
  mentions: readonly FileMention[]
  quotes?: readonly (DraftCitation | string)[]
  revealCitation?: (origin: CitationTarget) => boolean
  sendCitation: () => void
  enabled: boolean
  label: string
  placeholder: string
  controls?: string
  activeOption?: string
  onChange: (text: string, mention?: FileMention, quotes?: DraftCitation[]) => void
  onFocus: (focused: boolean) => void
  onSelection: (selection?: PromptSelection) => void
  onComposition: (active: boolean) => void
  onKeyDown: (event: KeyboardEvent) => boolean
  onPaste: (event: ClipboardEvent) => boolean
}

function readSelection(editor: Editor) {
  const { empty, $from, from } = editor.state.selection
  if (!empty || !$from.parent.isTextblock || $from.parent.type.spec.code) return
  return { before: $from.parent.textBetween(0, $from.parentOffset, "", " "), at: from, spaceAfter: $from.nodeAfter?.text?.startsWith(" ") === true }
}

export function PromptEditor(props: Props) {
  const latest = useRef(props)
  latest.current = props
  const source = useRef<{ value: string; mentions: readonly FileMention[]; quotes?: readonly (DraftCitation | string)[] }>(undefined)
  const editor = useEditor({
    extensions,
    injectCSS: false,
    immediatelyRender: true,
    shouldRerenderOnTransaction: false,
    editorProps: {
      transformCopied: clipboardWithoutChips,
      handleKeyDown(view, event) {
        if (!latest.current.enabled || view.composing || event.isComposing || event.keyCode === 229) return false
        if (editCodeBlock(view, event)) return true
        if (event.key === "Enter" && event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
          const { state, dispatch } = view
          const item = state.schema.nodes.listItem!
          if (splitListItem(item)(state, dispatch)) return true
          const { empty, $from } = state.selection
          if (empty && !$from.parent.content.size && $from.node(-1).type === item && liftListItem(item)(state, dispatch)) return true
        }
        return latest.current.onKeyDown(event)
      },
      handlePaste: (_view, event) => latest.current.onPaste(event),
      handleDOMEvents: {
        compositionstart: () => { latest.current.onComposition(true); return false },
        compositionend: () => { latest.current.onComposition(false); return false },
        compositioncancel: () => { latest.current.onComposition(false); return false },
      },
    },
    onUpdate({ editor, transaction }) {
      const doc = editor.state.doc
      const text = serializer.serialize(doc)
      const quotes: DraftCitation[] = []
      doc.descendants((node) => {
        if (node.type.name === "promptChip" && node.attrs.citation) quotes.push(node.attrs.citation)
      })
      const placed: DraftCitation[] = []
      if (quotes.length) {
        let marker = "\uE000\uE001"
        while (text.includes(marker)) marker = `\uE000${marker}`
        const marked = new MarkdownSerializer({ ...serializer.nodes, promptChip(state, node) {
          const payload = chipText(node)
          state.text(node.attrs.citation ? `${marker}${payload}${marker}` : payload, false)
        } }, serializer.marks).serialize(doc).split(marker)
        if (marked.join("") === text) {
          let at = marked[0]!.length
          for (let index = 0; index < quotes.length; index++) {
            const quote = quotes[index]!
            const payload = marked[2 * index + 1]!
            if (payload === citationText(quote)) placed.push({ ...quote, at })
            at += payload.length + marked[2 * index + 2]!.length
          }
        }
      }
      const nextQuotes = placed.length ? placed : undefined
      const mention: FileMention | undefined = transaction.getMeta("dimFileMention")
      source.current = {
        value: text,
        mentions: mention ? [...latest.current.mentions.filter(({ label }) => label !== mention.label), mention] : latest.current.mentions,
        quotes: nextQuotes,
      }
      latest.current.onChange(text, mention, nextQuotes)
      if (editor.isFocused && !editor.view.composing) latest.current.onSelection(readSelection(editor))
    },
    onSelectionUpdate({ editor }) {
      if (editor.isFocused && !editor.view.composing) latest.current.onSelection(readSelection(editor))
    },
    onFocus({ editor }) { latest.current.onFocus(true); latest.current.onSelection(readSelection(editor)) },
    onBlur() { latest.current.onComposition(false); latest.current.onFocus(false); latest.current.onSelection() },
  }, [extensions])

  useImperativeHandle(props.ref, () => ({
    focus(position) {
      if (!editor?.isEditable || editor.isDestroyed) return
      if (position === "end") {
        editor.view.dispatch(editor.state.tr.setSelection(Selection.atEnd(editor.state.doc)).scrollIntoView())
      }
      editor.view.focus()
    },
    atHistoryEdge(direction) {
      if (!editor?.isEditable || editor.isDestroyed || !editor.view.hasFocus() || editor.view.composing) return false
      const { doc, selection: { empty, $from } } = editor.state
      if (!empty) return false
      const edge = (direction === "up" ? Selection.atStart(doc) : Selection.atEnd(doc)).$from
      if ($from.pos === edge.pos) return true
      if (!$from.sameParent(edge) || !$from.parent.isTextblock || $from.parent.type.spec.code) return false
      const text = $from.parent.textBetween(direction === "up" ? 0 : $from.parentOffset,
        direction === "up" ? $from.parentOffset : $from.parent.content.size, "\n", (node) => node.type.name === "hardBreak" ? "\n" : " ")
      if (text.includes("\n")) return false
      const block = editor.view.nodeDOM($from.before())
      if (!(block instanceof HTMLElement)) return false
      const rect = block.getBoundingClientRect()
      const caret = editor.view.coordsAtPos($from.pos, direction === "up" ? -1 : 1)
      const gap = direction === "up" ? caret.top - rect.top : rect.bottom - caret.bottom
      return gap <= (caret.bottom - caret.top) / 2
    },
    quote(text, origin) {
      if (!editor?.isEditable || editor.isDestroyed) return
      const { state, view } = editor
      const raw = serializer.serialize(state.doc)
      const block = quoteInto("", text)
      if (!block) return
      const gap = quoteInto(raw, text).length - raw.length - block.length
      const breaks = (count: number) => Array.from({ length: count }, () => state.schema.node("hardBreak"))
      const nodes = [chip(state.schema, quoteAttrs({ block: block.slice(0, -2), origin })), ...breaks(2)]
      const end = state.doc.content.size
      const tr = state.tr
      if (state.doc.lastChild?.type.name === "paragraph") tr.insert(end - 1, [...breaks(gap), ...nodes])
      else tr.insert(end, state.schema.node("paragraph", null, nodes))
      view.dispatch(closeHistory(tr).setSelection(Selection.atEnd(tr.doc)).scrollIntoView())
      view.focus()
    },
    insertMention(from, to, text, mention) {
      if (!editor?.isEditable) return
      const { state, view } = editor
      const tr = state.tr
      if (mention) {
        tr.replaceWith(from, to, [chip(state.schema, fileChip(mention)), state.schema.text(" ")])
          .setSelection(Selection.near(tr.doc.resolve(from + 2)))
        closeHistory(tr)
      } else tr.insertText(text, from, to)
      view.dispatch(tr.setMeta("dimFileMention", mention).scrollIntoView())
      if (mention) view.dispatch(closeHistory(view.state.tr))
      view.focus()
    },
  }), [editor])

  useLayoutEffect(() => {
    if (!editor) return
    const previous = source.current
    const sameQuotes = previous?.quotes === props.quotes
      || (previous?.quotes?.length === props.quotes?.length && JSON.stringify(previous?.quotes) === JSON.stringify(props.quotes))
    const sameMentions = previous?.mentions === props.mentions
      || (previous?.mentions.length === props.mentions.length && JSON.stringify(previous?.mentions) === JSON.stringify(props.mentions))
    if (previous?.value === props.value && sameMentions && sameQuotes) return
    source.current = { value: props.value, mentions: props.mentions, quotes: props.quotes }
    const next = content(editor, props.value, props.mentions, props.quotes)
    if (!editor.state.doc.eq(next)) {
      editor.view.dispatch(editor.state.tr.replaceWith(0, editor.state.doc.content.size, next.content)
        .setMeta("preventUpdate", true).setMeta("addToHistory", false))
    }
  }, [editor, props.value, props.mentions, props.quotes])
  useLayoutEffect(() => {
    if (!props.enabled) latest.current.onComposition(false)
    if (!editor) return
    editor.setEditable(props.enabled, false)
    editor.setOptions({ editorProps: { ...editor.options.editorProps,
      attributes: {
        class: "rw-prompt-editor",
        role: "textbox", "aria-multiline": "true", "aria-label": props.label,
        "aria-placeholder": props.placeholder, "data-placeholder": props.placeholder,
        "aria-readonly": String(!props.enabled), "aria-controls": props.controls ?? "",
        "aria-activedescendant": props.activeOption ?? "", tabindex: props.enabled ? "0" : "-1",
      },
      clipboardTextParser: (text) => {
        return Slice.maxOpen(content(editor, text, latest.current.mentions).content)
      },
    } })
  }, [editor, props.enabled, props.label, props.placeholder, props.controls, props.activeOption])

  return <CitationActions value={{ enabled: props.enabled, reveal: props.revealCitation, send: props.sendCitation }}>
    <EditorContent editor={editor} className="rw-editor" />
  </CitationActions>
}
