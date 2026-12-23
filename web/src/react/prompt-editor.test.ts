import type { Editor } from "@tiptap/core"
import { Selection } from "@tiptap/pm/state"
import { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterAll, expect, it, onTestFinished, vi } from "vitest"

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
})
afterAll(() => vi.unstubAllGlobals())

import { PromptEditor } from "./prompt-editor"

async function mount(value: string) {
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  onTestFinished(async () => {
    await act(() => root.unmount())
    host.remove()
  })
  const changes: string[] = []
  await act(async () => {
    root.render(createElement(PromptEditor, {
      ref: null, value, mentions: [], enabled: true, label: "Prompt", placeholder: "Prompt",
      sendCitation() {}, onFocus() {}, onSelection() {}, onComposition() {},
      onChange: (text) => { changes.push(text) }, onKeyDown: () => false, onPaste: () => false,
    }))
  })
  const element = host.querySelector<HTMLElement & { editor: Editor }>(".rw-prompt-editor")!
  const { editor } = element
  editor.view.dispatch(editor.state.tr.setSelection(Selection.atEnd(editor.state.doc)))
  const shiftEnter = () => element.dispatchEvent(new KeyboardEvent("keydown", {
    key: "Enter", shiftKey: true, bubbles: true, cancelable: true,
  }))
  function type(text: string) {
    for (const char of text) {
      const { view, state } = editor
      const { from, to } = state.selection
      const insert = () => state.tr.insertText(char)
      if (!view.someProp("handleTextInput", handle => handle(view, from, to, char, insert))) view.dispatch(insert())
    }
  }
  return { element, changes, shiftEnter, type }
}

it.each(["- first\n- second", "- first\n\n- second", "3. first\n4. second"])("restores and edits %j without changing list spacing or numbering", async value => {
  const { element, changes, type } = await mount(value)
  expect([...element.querySelectorAll("li")].map(item => item.textContent)).toEqual(["first", "second"])
  type("!")
  expect(changes.at(-1)).toBe(`${value}!`)
})

it("continues the list with a sibling and exits on an empty item", async () => {
  const { element, changes, shiftEnter, type } = await mount("")
  type("- first")
  shiftEnter()
  type("second")
  expect(element.querySelectorAll("ul > li")).toHaveLength(2)
  expect(changes.at(-1)).toBe("- first\n- second")
  shiftEnter()
  shiftEnter()
  type("outside")
  expect(changes.at(-1)).toBe("- first\n- second\n\noutside")
})

it.each([
  ["- first", "- second", "- first\n- second"],
  ["1. first", "1. second", "1. first\n2. second"],
  ["- first", "1. second", "- first\n- 1. second"],
])("only consumes a matching repeated marker after %s and Shift+Enter then %s", async (first, next, expected) => {
  const { changes, shiftEnter, type } = await mount(first)
  shiftEnter()
  type(next)
  expect(changes.at(-1)).toBe(expected)
})

it("preserves sibling bullets when pasting a multiline draft", async () => {
  const { element, changes } = await mount("")
  const draft = "- first\n- second"
  vi.stubGlobal("ClipboardEvent", Event)
  element.editor.view.pasteText(draft)
  expect(element.querySelectorAll("ul > li")).toHaveLength(2)
  expect(changes.at(-1)).toBe(draft)
})

it("keeps hard breaks outside lists", async () => {
  const { changes, shiftEnter, type } = await mount("first")
  shiftEnter()
  type("second")
  expect(changes.at(-1)).toBe("first\nsecond")
})
