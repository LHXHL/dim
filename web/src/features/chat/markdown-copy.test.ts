import { describe, expect, it } from "vitest"
import { copyTextForClick } from "./markdown-copy"

/** The rendered element a click lands on, built from the markup markstream emits. */
function rendered(markup: string): Element {
  const host = document.createElement("div")
  host.innerHTML = markup
  const element = host.firstElementChild
  if (element === null) throw new Error(`no element in ${markup}`)
  return element
}

describe("copyTextForClick", () => {
  it("copies the source text of inline code", () => {
    const code = rendered('<code class="inline-code">cargo test --locked</code>')
    expect(copyTextForClick(code), "inline code copies its content").toBe("cargo test --locked")
  })

  it("copies the LaTeX source of inline math", () => {
    const wrapper = rendered(
      '<span class="math-inline-wrapper" data-markstream-math="inline" data-markstream-mode="katex">'
        + '<span class="math-inline">' + katex("\\frac{a}{b}") + "</span></span>",
    )
    expect(copyTextForClick(inside(wrapper, ".katex-html")), "inline math copies its LaTeX").toBe("\\frac{a}{b}")
  })

  it("copies the LaTeX source of display math", () => {
    const block = rendered(
      '<div class="math-block" data-markstream-math="block" data-markstream-mode="katex">'
        + katex("\\sum_{i=0}^{n} i") + "</div>",
    )
    expect(copyTextForClick(inside(block, ".katex-html")), "display math copies its LaTeX").toBe("\\sum_{i=0}^{n} i")
  })
})

/** The KaTeX markup markstream injects: source in the annotation, glyphs in katex-html. */
function katex(tex: string): string {
  return '<span class="katex"><span class="katex-mathml"><math><semantics><mrow></mrow>'
    + `<annotation encoding="application/x-tex">${tex}</annotation></semantics></math></span>`
    + '<span class="katex-html" aria-hidden="true"><span class="mord">x</span></span></span>'
}

function inside(root: Element, selector: string): Element {
  const found = root.querySelector(selector)
  if (found === null) throw new Error(`no ${selector} in the rendered markup`)
  return found
}
