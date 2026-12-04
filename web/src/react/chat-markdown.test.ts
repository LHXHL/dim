import { act, createElement, Fragment, type ComponentProps } from "react"
import { createRoot } from "react-dom/client"
import { afterEach, expect, test, vi } from "vitest"
import { Markdown, MarkdownPreview } from "./chat-markdown"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))

let root: ReturnType<typeof createRoot> | undefined
let host: HTMLElement | undefined
afterEach(async () => {
  await act(() => root?.unmount())
  host?.remove()
  host = root = undefined
  vi.unstubAllGlobals()
})

async function render(...messages: ComponentProps<typeof Markdown>[]) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  host ??= document.body.appendChild(document.createElement("div"))
  root ??= createRoot(host)
  await import("@pierre/words")
  await act(() => root?.render(createElement(Fragment, null,
    ...messages.map((message, key) => createElement(Markdown, { ...message, key })))))
  return host
}

test("a turn preview shows readable text without adding links or loading embeds", async () => {
  const element = await render()
  await act(() => root?.render(createElement(MarkdownPreview, {
    text: "## Check **history**\n\nSee [the results](https://example.com/run). ![Photo](https://example.com/photo.png)",
  })))
  expect(element.textContent).toBe("Check history See the results.")
  expect(element.childElementCount).toBe(0)
})

test("reply previews fall back to inline paths and then to unique tool images", async () => {
  const toolImage = { src: "/api/sessions/test/files/captured", label: "Captured image" }
  const replyImages = { sessionId: "test", images: [toolImage, toolImage] }
  const host = await render(
    { text: "Compare `a/image.png` and `b/image.png` (both named `image.png`).", replyImages },
    { text: "Capture complete.", replyImages },
  )
  expect([...host.querySelectorAll('.rw-gallery-inline')].map(gallery =>
    [...gallery.querySelectorAll("img")].map(img => img.getAttribute("src")))).toEqual([
    ["/api/sessions/test/workspace-image?path=a%2Fimage.png", "/api/sessions/test/workspace-image?path=b%2Fimage.png"],
    [toolImage.src],
  ])
})

test("known task references open from inline code without altering links or fenced examples", async () => {
  const open = vi.fn()
  const host = await render({
    text: "Started `task-425`. Unknown: `task-687`. [`task-425`](https://example.com/task)\n\n```\ntask-425\n```",
    taskReference: (id) => id === "task-425" ? { title: "Check imports", open } : undefined,
  })
  const button = host.querySelector<HTMLButtonElement>('button[title="task-425"]')!
  expect(button.getAttribute("aria-label")).toBe("Check imports")
  expect(host.querySelectorAll(".rw-task-reference")).toHaveLength(1)
  expect(host.querySelector("p > code")?.textContent).toBe("task-687")
  expect(host.querySelector("a > code")?.textContent).toBe("task-425")
  expect(host.querySelector("pre code")?.textContent).toBe("task-425")
  await act(async () => button.click())
  expect(open).toHaveBeenCalledOnce()
})

test("references resolve across fences in live and settled messages with independent footnotes", async () => {
  const prefix = "**中文。**接上 [Setup][guide] and a footnote[^note].\n\n```\nresult\n```"
  const text = `${prefix}\n\n[guide]: https://example.com/setup\n[^note]: After the code block.`
  const before = await render({ text: prefix, streaming: true })
  expect(before.querySelector("a[href='https://example.com/setup']")).toBeNull()
  const host = await render({ text, streaming: true }, { text })
  const messages = [...host.querySelectorAll(".rw-markdown")]
  expect(messages).toHaveLength(2)
  for (const message of messages) {
    expect(message.querySelector("strong")?.textContent).toBe("中文。")
    expect(message.querySelector('a[href="https://example.com/setup"]')?.textContent).toBe("Setup")
    const ref = message.querySelector("sup a")?.getAttribute("href")?.slice(1) ?? ""
    expect(message.contains(document.getElementById(ref))).toBe(true)
  }
  expect(messages[0]!.querySelector("sup a")?.getAttribute("href")).not.toBe(messages[1]!.querySelector("sup a")?.getAttribute("href"))
})

test("citation cards keep one document for links, footnotes and headings", async () => {
  const prefix = "中文🧪 [Setup][guide], [jump](#说明), and a footnote[^note]. [Ignored][comment]\r\n\r\n"
  const first = "> First quote\n\nComment: don't parse this\n[comment]: https://example.com/ignored"
  const between = "\n\n```\n```\n\n> Ordinary quote\n\n"
  const second = "> Second quote"
  const suffix = "\n\n## 说明\n\n[guide]: https://example.com/setup\n[^note]: After both cards."
  const secondStart = prefix.length + first.length + between.length
  const host = await render({ user: true, text: prefix + first + between + second + suffix, embeds: [
    { start: prefix.length, end: prefix.length + first.length, content: createElement("button", null, "First citation") },
    { start: secondStart, end: secondStart + second.length, content: createElement("button", null, "Second citation") },
  ] })

  const message = host.querySelector(".rw-markdown")!
  const children = [...message.children]
  expect(children.map(({ tagName }) => tagName)).toEqual(["P", "BUTTON", "DIV", "BLOCKQUOTE", "BUTTON", "H2", "SECTION"])
  expect(children[1]?.textContent).toBe("First citation")
  expect(children[4]?.textContent).toBe("Second citation")
  expect(children[3]?.textContent).toContain("Ordinary quote")
  expect(message.querySelector('a[href="https://example.com/setup"]')?.textContent).toBe("Setup")
  expect(message.querySelector('a[href="https://example.com/ignored"]')).toBeNull()
  const headingLink = [...message.querySelectorAll("a")].find((link) => link.textContent === "jump")
  expect(headingLink?.getAttribute("href")).toBe(`#${children[5]?.id}`)
  const footnote = message.querySelector("sup a")?.getAttribute("href")?.slice(1) ?? ""
  expect(document.getElementById(footnote)?.textContent).toContain("After both cards.")
})

test("a citation span inside literal Markdown leaves the original content intact", async () => {
  const text = "~~~\n> Literal quote\n~~~"
  const host = await render({ user: true, text, embeds: [
    { start: 4, end: 19, content: createElement("button", null, "Not a card") },
  ] })
  expect(host.querySelector("pre")?.textContent).toBe("> Literal quote")
  expect(host.textContent).not.toContain("Not a card")
})

test("chat markup keeps workspace paths inert and rejects script and remote images", async () => {
  const host = await render({ user: true, text: [
    "/skill:review [a file](file:///workspace/file.ts)",
    "[unsafe](javascript:alert(1)) <script>alert(1)</script>",
    "![Image description](https://example.com/picture.svg)",
    "![Not a file](/api/sessions/session/other)",
    "![Session file](/api/sessions/session/files/file%201)",
  ].join("\n\n") })
  expect(host.querySelector('button[title="/workspace/file.ts"]')?.textContent).toContain("a file")
  expect(host.querySelector(".rw-skill-mark")?.textContent).toBe("/skill:review")
  expect(host.querySelector("script, a[href^='javascript:']")).toBeNull()
  expect([...host.querySelectorAll("img")].map(image => image.getAttribute("src"))).toEqual([
    "/api/sessions/session/files/file%201",
  ])
  expect(host.textContent).toContain("Image description")
})

test("sent and assistant messages render the same source with their own Markdown rules", async () => {
  const text = "~keep~ <kbd>Enter</kbd>\n\n1. first\n4. fourth\n5. fifth\n\n[Go](#中文)\n\n## 中文"
  const host = await render({ text, user: true }, { text }, { text, user: true })
  const [sent, assistant, repeated] = [...host.querySelectorAll(".rw-markdown")]
  expect(sent?.querySelector("del, kbd")).toBeNull()
  expect(sent?.textContent).toContain("~keep~ <kbd>Enter</kbd>")
  expect(assistant?.querySelector("del")?.textContent).toBe("keep")
  expect(assistant?.querySelector("kbd")?.textContent).toBe("Enter")
  expect([...sent!.querySelectorAll("li")].map(item => item.getAttribute("value"))).toEqual([null, "4", null])
  expect(sent?.querySelector("a")?.getAttribute("href")).toBe(`#${sent?.querySelector("h2")?.id}`)
  expect(sent?.querySelector("h2")?.id).not.toBe(repeated?.querySelector("h2")?.id)
})

test("a quoted Mermaid fence waits for its real closer, not the end of the response", async () => {
  const open = '中文。\r\n\r\n> ````mermaid title="Deployment flow"\r\n> graph TD\r\n> A --> B'
  const tooShort = `${open}\r\n> \`\`\``
  const closed = `${open}\r\n> \`\`\`\`\r\n\r\nStill streaming`
  const host = await render({ text: tooShort, streaming: true })
  expect(host.querySelector('button[aria-label="Copy code"]')).toBeNull()
  expect(host.querySelector(".rw-code-source")?.textContent).toContain("```")
  await render({ text: closed, streaming: true })
  expect(host.querySelector('button[aria-label="Copy code"]')).not.toBeNull()
  expect(host.querySelector(".rw-code-header")?.textContent).toContain("Deployment flow")
  expect(host.textContent).toContain("Still streaming")
})
