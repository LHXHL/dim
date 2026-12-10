import { Extension, Node as TiptapNode } from "@tiptap/core"
import { NodeViewWrapper, ReactNodeViewRenderer, type NodeViewProps } from "@tiptap/react"
import { Fragment, Slice, type Node, type Schema } from "@tiptap/pm/model"
import { closeHistory } from "@tiptap/pm/history"
import { Plugin } from "@tiptap/pm/state"
import { Decoration, DecorationSet } from "@tiptap/pm/view"
import { createElement } from "react"
import { fileMentionSpans, type FileMention } from "../mentions"
import { skillTokens } from "../skill-token"
import { CitationChip } from "./citation-chip"
import { citationText, type DraftCitation } from "./citation"

export const PromptChip = TiptapNode.create({
  name: "promptChip",
  inline: true,
  group: "inline",
  atom: true,
  selectable: true,
  addAttributes() {
    return { kind: { default: "skill" }, source: { default: "" }, label: { default: "" }, detail: { default: "" }, citation: { default: null } }
  },
  renderHTML({ node }) {
    return ["span", { class: "rw-prompt-chip", "data-kind": node.attrs.kind, title: node.attrs.detail || node.attrs.source,
      "aria-label": node.attrs.detail || node.attrs.source, contenteditable: "false" }, node.attrs.label]
  },
  addNodeView() {
    return ReactNodeViewRenderer(function PromptChipView({ node, editor, getPos }: NodeViewProps) {
      const { kind, source, label, detail, citation } = node.attrs as Chip
      return createElement(NodeViewWrapper, { as: "span", className: "rw-prompt-chip", "data-kind": kind, contentEditable: false,
        title: citation ? undefined : detail || source, "aria-label": citation ? undefined : detail || source },
      citation ? createElement(CitationChip, { citation, label, detail: detail!, save(comment) {
        const pos = getPos()
        if (typeof pos !== "number" || !editor.isEditable || comment === citation.comment) return
        const { state, view } = editor
        view.dispatch(closeHistory(state.tr.setNodeMarkup(pos, undefined, { ...node.attrs, citation: { ...citation, comment } })))
      } }) : label)
    }, { as: "span" })
  },
  renderText({ node }) { return chipText(node) },
})

type Chip = { kind: "file" | "skill" | "quote"; source?: string; label: string; detail?: string; citation?: DraftCitation }

export function chipText(node: Node): string {
  return node.attrs.citation ? citationText(node.attrs.citation) : node.attrs.source
}

export function chip(schema: Schema, attrs: Chip, marks?: Node["marks"]) {
  return schema.nodes.promptChip!.create(attrs, null, marks)
}

export function fileChip(mention: FileMention): Chip {
  return { kind: "file", source: mention.label, label: mention.label.slice(1).split(/[\\/]/).at(-1)!, detail: mention.path }
}

function skillChips(text: string) {
  return skillTokens(text).map(({ start, end, name }) => ({ start, end,
    attrs: { kind: "skill", source: text.slice(start, end), label: name } satisfies Chip }))
}

export function clipboardWithoutChips(slice: Slice): Slice {
  function map(fragment: Fragment): Fragment {
    const children: Node[] = []
    fragment.forEach((node) => children.push(node.type.name === "promptChip"
      ? node.type.schema.text(chipText(node), node.marks)
      : node.isLeaf ? node : node.copy(map(node.content))))
    return Fragment.fromArray(children)
  }
  return new Slice(map(slice.content), slice.openStart, slice.openEnd)
}

export function chipify(doc: Node, mentions: readonly FileMention[], quotes: ReadonlyMap<string, Chip>): Node {
  const schema = doc.type.schema
  function map(node: Node): Node {
    if (node.isLeaf || node.type.spec.code) return node
    const children: Node[] = []
    node.forEach((child) => {
      if (!child.isText || child.marks.some(({ type }) => type.spec.code || type.name === "link")) {
        children.push(map(child))
        return
      }
      const text = child.text!
      const spans = [...fileMentionSpans(text, mentions).map(({ start, end, mention }) => ({ start, end, attrs: fileChip(mention) })),
        ...skillChips(text)]
      for (const [marker, quote] of quotes) {
        const start = text.indexOf(marker)
        if (start !== -1) spans.push({ start, end: start + marker.length, attrs: quote })
      }
      spans.sort((a, b) => a.start - b.start)
      let end = 0
      for (const span of spans) {
        if (span.start < end) continue
        if (span.start > end) children.push(schema.text(text.slice(end, span.start), child.marks))
        children.push(chip(schema, span.attrs, child.marks))
        end = span.end
      }
      if (end < text.length) children.push(schema.text(text.slice(end), child.marks))
    })
    return node.type.create(node.attrs, children, node.marks)
  }
  return map(doc)
}

export const CompleteSkillChip = Extension.create({
  name: "completeSkillChip",
  addProseMirrorPlugins() {
    const editor = this.editor
    return [new Plugin({ props: {
      decorations(state) {
        const { empty, from, to } = state.selection
        if (empty) return null
        const selected: Decoration[] = []
        state.doc.nodesBetween(from, to, (node, pos) => {
          if (node.type.name === "promptChip") selected.push(Decoration.node(pos, pos + node.nodeSize, { class: "rw-prompt-chip-selected" }))
        })
        return DecorationSet.create(state.doc, selected)
      },
    }, appendTransaction(transactions, _old, state) {
      if (!transactions.some((tr) => tr.docChanged && !tr.getMeta("preventUpdate")) || editor.view.composing) return null
      const tr = state.tr
      state.doc.descendants((node, position, parent) => {
        if (!node.isText || parent?.type.spec.code || node.marks.some(({ type }) => type.spec.code || type.name === "link")) return
        for (const { start, end, attrs } of skillChips(node.text!)) {
          if (!/\s/.test(node.text![end] ?? "")) continue
          tr.replaceWith(tr.mapping.map(position + start), tr.mapping.map(position + end), chip(state.schema, attrs, node.marks))
        }
      })
      return tr.docChanged ? tr : null
    } })]
  },
})
