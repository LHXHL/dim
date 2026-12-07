import { afterEach, describe, expect, it, vi } from "vitest"
import { createApp, defineComponent, h, nextTick, type App } from "vue"
import { createPinia, setActivePinia } from "pinia"
import { i18n } from "../../i18n"
import { copyText } from "../../clipboard"
import { useToastStore } from "../../stores/toast"
import ChatMarkdown from "./ChatMarkdown.vue"

// The renderer is markstream-vue; the click handling is what this test observes,
// so the renderer is replaced by the markup under test.
vi.mock("./markdown-renderer", async () => {
  const { defineComponent, h } = await import("vue")
  const renderer = defineComponent({
    name: "MarkdownStub",
    props: { content: { type: String, default: "" } },
    setup: (props) => () => h("div", { class: "chat-markdown", innerHTML: props.content }),
  })
  return { loadMarkdownRenderer: async () => renderer }
})

vi.mock("../../clipboard", () => ({ copyText: vi.fn(async () => {}) }))

const mounted: App[] = []

afterEach(() => {
  while (mounted.length > 0) mounted.pop()!.unmount()
  document.body.replaceChildren()
  vi.mocked(copyText).mockClear()
  vi.restoreAllMocks()
})

async function mount(content: string) {
  const container = document.createElement("div")
  document.body.append(container)
  const pinia = createPinia()
  setActivePinia(pinia)
  const app = createApp(defineComponent({
    render: () => h(ChatMarkdown, { content, final: true, messageId: "m-1" }),
  }))
  app.use(pinia)
  app.use(i18n)
  app.mount(container)
  mounted.push(app)
  await nextTick()
  await nextTick()
  return { container, toast: useToastStore() }
}

async function click(element: Element): Promise<void> {
  element.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }))
  // The handler copies after an await; give that microtask a turn to finish.
  await new Promise((resolve) => setTimeout(resolve, 0))
  await nextTick()
}

function element(root: Element, selector: string): Element {
  const found = root.querySelector(selector)
  if (found === null) throw new Error(`no ${selector} in the rendered markup`)
  return found
}

describe("ChatMarkdown click to copy", () => {
  it("copies inline code on click and reports it", async () => {
    const { container, toast } = await mount('<p><code class="inline-code">cargo test --locked</code></p>')
    await click(element(container, "code.inline-code"))
    expect(copyText, "the code text reaches the clipboard").toHaveBeenCalledWith("cargo test --locked")
    expect(toast.toasts.map((toast) => toast.title), "one confirmation toast").toEqual(["Copied"])
  })

  it("copies the LaTeX source of inline and display math", async () => {
    const { container } = await mount(
      '<p><span class="math-inline-wrapper" data-markstream-math="inline" data-markstream-mode="katex">'
        + '<span class="math-inline">' + katex("\\frac{a}{b}") + "</span></span></p>"
        + '<div class="math-block" data-markstream-math="block" data-markstream-mode="katex">'
        + katex("\\sum_{i=0}^{n} i") + "</div>",
    )
    const [inline, block] = container.querySelectorAll(".katex-html")
    if (inline === undefined || block === undefined) throw new Error("the math did not render")
    await click(inline)
    await click(block)
    expect(vi.mocked(copyText).mock.calls, "each click copies its own source").toEqual([
      ["\\frac{a}{b}"],
      ["\\sum_{i=0}^{n} i"],
    ])
  })

  it("leaves a click that ends a text selection alone", async () => {
    const { container, toast } = await mount('<p><code class="inline-code">npm test</code></p>')
    vi.spyOn(window, "getSelection").mockReturnValue({ isCollapsed: false } as Selection)
    await click(element(container, "code.inline-code"))
    expect(copyText, "marking text is not a copy request").not.toHaveBeenCalled()
    expect(toast.toasts, "and says nothing").toEqual([])
  })

  it("still copies a workspace path behind a Markdown link", async () => {
    const { container } = await mount('<p><a href="docs/packages/cli/README.md">cli</a></p>')
    await click(element(container, 'a[href="docs/packages/cli/README.md"]'))
    expect(copyText, "a path has no page to open, so the click copies it").toHaveBeenCalledWith("docs/packages/cli/README.md")
  })

  it("copies neither target when a link's inline code ends a selection", async () => {
    const { container, toast } = await mount('<p><a href="docs/README.md"><code class="inline-code">readme</code></a></p>')
    vi.spyOn(window, "getSelection").mockReturnValue({ isCollapsed: false } as Selection)
    await click(element(container, "code.inline-code"))
    expect(copyText, "the path branch must not overtake the selection guard").not.toHaveBeenCalled()
    expect(toast.toasts, "and says nothing").toEqual([])
  })

  it("reports a failed clipboard write instead of a confirmation", async () => {
    const { container, toast } = await mount('<p><code class="inline-code">npm test</code></p>')
    vi.mocked(copyText).mockRejectedValueOnce(new Error("denied"))
    await click(element(container, "code.inline-code"))
    expect(toast.toasts.map((toast) => toast.title), "the failure is what the user sees").toEqual(["Clipboard access failed."])
  })
})

/** The KaTeX markup markstream injects: source in the annotation, glyphs in katex-html. */
function katex(tex: string): string {
  return '<span class="katex"><span class="katex-mathml"><math><semantics><mrow></mrow>'
    + `<annotation encoding="application/x-tex">${tex}</annotation></semantics></math></span>`
    + '<span class="katex-html" aria-hidden="true"><span class="mord">x</span></span></span>'
}
