import { Autocomplete, Button, ListBox, SearchField } from "@heroui/react"
import { Node as TiptapNode } from "@tiptap/core"
import { TextSelection, Plugin, PluginKey } from "@tiptap/pm/state"
import { Decoration, DecorationSet, type EditorView } from "@tiptap/pm/view"
import { NodeViewContent, NodeViewWrapper, ReactNodeViewRenderer, type NodeViewProps } from "@tiptap/react"
import { Check, ChevronDown, FileCode } from "lucide-react"
import { useEffect, useState } from "react"
import { translate } from "./i18n"
import { appearance, useStoreValue } from "./stores"

const highlight = new PluginKey<DecorationSet>("promptCodeHighlight")

function CodeBlockView({ node, editor, getPos, updateAttributes }: NodeViewProps) {
  const info: string = node.attrs.language ?? ""
  const [, leading, token, suffix] = /^(\s*)(\S*)([\s\S]*)$/.exec(info)!
  const language = token === "text" ? "" : token!
  const code = node.textContent
  const theme = useStoreValue(() => appearance.resolvedTheme)
  const [languages, setLanguages] = useState<string[]>([])
  useEffect(() => {
    let active = true
    void import("../vendor/shiki-web").then(({ bundledLanguages }) => {
      if (active) setLanguages(Object.keys(bundledLanguages).sort())
    }).catch(() => {})
    return () => { active = false }
  }, [])
  useEffect(() => {
    if (!code || !language || code.length > 80_000) return
    let active = true
    void import("../vendor/shiki-web").then(async ({ bundledLanguages, codeToTokens }) => {
      const lang = language.toLowerCase()
      if (!active || !Object.hasOwn(bundledLanguages, lang)) return
      const { tokens } = await codeToTokens(code, { lang, theme: `vitesse-${theme}` })
      if (!active || editor.isDestroyed) return
      const pos = getPos()
      if (typeof pos !== "number" || editor.state.doc.nodeAt(pos) !== node) return
      const decorations = tokens.flatMap((line) => line.flatMap((token) => token.color && token.content.length ? [
        Decoration.inline(pos + 1 + token.offset, pos + 1 + token.offset + token.content.length,
          { style: `color: ${token.color}` }, { node }),
      ] : []))
      editor.view.dispatch(editor.state.tr.setMeta(highlight, { pos, decorations }))
    }).catch(() => {})
    return () => { active = false }
  }, [code, language, theme, editor, getPos, node])

  const items = ["", ...(language && !languages.includes(language) ? [language, ...languages] : languages)]
    .map((id) => ({ id, label: id || translate("composer.plainText") }))
  const label = language || translate("composer.plainText")
  return <NodeViewWrapper className="rw-code-fence rw-prompt-code">
    <div className="rw-code-header" contentEditable={false}>
      <Autocomplete aria-label={translate("composer.codeLanguage", { language: label })} value={language} isDisabled={!editor.isEditable}
        onChange={(key) => {
          if (!editor.isEditable || typeof key !== "string") return
          const next = key || (suffix!.trim() ? "text" : "")
          updateAttributes({ language: next ? `${leading}${next}${suffix}` : "" })
          const position = getPos()
          if (typeof position === "number") editor.commands.focus(position + 1 + node.content.size)
        }}>
        <Autocomplete.Trigger>
          <Button type="button" variant="ghost" className="rw-prompt-code-language">
            <FileCode size={13} aria-hidden="true" /><span>{label}</span><ChevronDown size={12} aria-hidden="true" />
          </Button>
        </Autocomplete.Trigger>
        <Autocomplete.Popover className="rw-select-menu rw-code-languages" placement="top start">
          <Autocomplete.Filter filter={(text, query) => text.toLowerCase().includes(query.trim().toLowerCase())}>
            <SearchField aria-label={translate("composer.searchLanguages")}><SearchField.Group>
              <SearchField.Input placeholder={translate("composer.searchLanguages")} />
            </SearchField.Group></SearchField>
            <ListBox items={items} className="rw-select-list" renderEmptyState={() => translate("composer.noLanguages")}>
              {(item: { id: string; label: string }) => <ListBox.Item id={item.id} textValue={item.label} className="rw-select-option">
                {item.label}<Check size={13} aria-hidden="true" />
              </ListBox.Item>}
            </ListBox>
          </Autocomplete.Filter>
        </Autocomplete.Popover>
      </Autocomplete>
    </div>
    <pre dir="ltr"><NodeViewContent<"code"> as="code" /></pre>
  </NodeViewWrapper>
}

export const PromptCodeBlock = TiptapNode.create({
  name: "codeBlock",
  group: "block",
  content: "text*",
  marks: "",
  code: true,
  defining: true,
  addAttributes: () => ({ fence: { default: "```", rendered: false }, language: { default: "", rendered: false } }),
  parseHTML: () => [{ tag: "pre", preserveWhitespace: "full", getAttrs: (element) => ({
    language: [...(element.querySelector("code")?.classList ?? [])].find((name) => name.startsWith("language-"))?.slice(9) ?? "",
  }) }],
  renderHTML: ({ node }) => ["pre", ["code", { class: node.attrs.language ? `language-${node.attrs.language}` : null }, 0]],
  addNodeView: () => ReactNodeViewRenderer(CodeBlockView, {
    stopEvent: ({ event }) => event.target instanceof Element && event.target.closest(".rw-code-header") !== null,
  }),
  addProseMirrorPlugins: () => [new Plugin({
    key: highlight,
    state: {
      init: () => DecorationSet.empty,
      apply(tr, old) {
        let next = old.map(tr.mapping, tr.doc)
        if (tr.docChanged) next = next.remove(next.find().filter((mark) => tr.doc.resolve(mark.from).parent !== mark.spec.node))
        const update = tr.getMeta(highlight)
        if (!update) return next
        const end = update.pos + tr.doc.nodeAt(update.pos)!.nodeSize
        return next.remove(next.find(update.pos, end)).add(tr.doc, update.decorations)
      },
    },
    props: { decorations(state) { return highlight.getState(state) } },
  })],
})

export function editCodeBlock(view: EditorView, event: KeyboardEvent): boolean {
  if (event.metaKey || event.ctrlKey || !["Enter", "Tab"].includes(event.key)) return false
  const { selection, schema, tr } = view.state
  const { $from, $to, from, to, empty } = selection
  const node = $from.parent
  if (!node.type.spec.code || !$from.sameParent($to)) {
    if (event.key !== "Enter" || !empty || $from.depth !== 1 || node.type.name !== "paragraph" || $from.parentOffset !== node.content.size) return false
    const opening = /^(`{3,}|~{3,})([^\n]*)$/.exec(node.textContent)
    if (!opening || (opening[1]![0] === "`" && opening[2]!.includes("`")) || node.childCount !== 1 || node.firstChild!.marks.length) return false
    const pos = $from.before()
    tr.replaceWith(pos, $from.after(), schema.nodes.codeBlock!.create({ fence: opening[1], language: opening[2] }))
    view.dispatch(tr.setSelection(TextSelection.create(tr.doc, pos + 1)).scrollIntoView())
    return true
  }

  const text = node.textContent
  const start = $from.start()
  const before = text.slice(0, from - start)
  const lineStart = before.lastIndexOf("\n") + 1
  if (event.key === "Tab") {
    if (empty && !event.shiftKey) tr.insertText("  ", from)
    else {
      const after = text.indexOf("\n", Math.max(from - start, to - start - 1))
      const lines = text.slice(lineStart, after < 0 ? undefined : after).split("\n")
      let pos = start + lineStart
      for (const line of lines) {
        const mapped = tr.mapping.map(pos)
        if (event.shiftKey) {
          const indent = /^(?: {1,2}|\t)/.exec(line)?.[0]
          if (indent) tr.delete(mapped, mapped + indent.length)
        } else if (line) tr.insertText("  ", mapped)
        pos += line.length + 1
      }
      tr.setSelection(selection.map(tr.doc, tr.mapping))
    }
  } else {
    const fence: string = node.attrs.fence
    const lineEnd = text.indexOf("\n", from - start)
    const closing = /^(`{3,}|~{3,})[ \t]*$/.exec(before.slice(lineStart))?.[1]
    const closes = empty && (lineEnd < 0 || from - start === lineEnd) && closing && closing[0] === fence[0] && closing.length >= fence.length
    const blanks = empty && from === $from.end() ? /\n[ \t]*\n[ \t]*$/.exec(text) : null
    if (closes || blanks) {
      const paragraph = schema.nodes.paragraph!
      const body = text.slice(0, closes ? Math.max(0, lineStart - 1) : blanks!.index)
      const block = node.type.create(node.attrs, body ? schema.text(body) : null)
      const rest = closes && lineEnd >= 0 ? text.slice(lineEnd + 1).split("\n") : []
      tr.replaceWith($from.before(), $from.after(), [block, paragraph.create(),
        ...rest.map((line) => paragraph.create(null, line ? schema.text(line) : null))])
      tr.setSelection(TextSelection.create(tr.doc, $from.before() + block.nodeSize + 1))
    } else tr.insertText(`\n${/^[ \t]*/.exec(before.slice(lineStart))![0]}`, from, to)
  }
  if (tr.docChanged) view.dispatch(tr.scrollIntoView())
  return true
}
