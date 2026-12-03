import { afterEach, beforeEach } from "vitest"

beforeEach(() => {
  Object.defineProperties(Range.prototype, {
    getClientRects: { value: () => [], configurable: true },
    getBoundingClientRect: { value: () => new DOMRect(), configurable: true },
  })
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { value: () => {}, configurable: true, writable: true })
})

afterEach(() => {
  Reflect.deleteProperty(Range.prototype, "getClientRects")
  Reflect.deleteProperty(Range.prototype, "getBoundingClientRect")
  Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView")
})

export function pastePrompt(field: HTMLElement, text: string, html = "") {
  field.focus()
  field.dispatchEvent(Object.assign(new Event("paste", { bubbles: true, cancelable: true }), {
    clipboardData: { files: [], getData: (type: string) => type === "text/plain" ? text : type === "text/html" ? html : "" },
  }))
}

export function promptText(field: HTMLElement): string {
  return Array.from(field.querySelectorAll("p"), (line) => Array.from(line.childNodes, (node) => {
    if (node instanceof HTMLBRElement) return node.classList.contains("ProseMirror-trailingBreak") ? "" : "\n"
    return node.textContent ?? ""
  }).join("")).join("\n\n")
}
