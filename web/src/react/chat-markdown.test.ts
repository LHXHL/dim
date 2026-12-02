import { act, createElement, Fragment } from "react"
import { createRoot } from "react-dom/client"
import { afterEach, expect, test, vi } from "vitest"
import { Markdown } from "./chat-markdown"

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

async function render(...messages: Array<{ text: string; streaming?: boolean; user?: boolean }>) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  host ??= document.body.appendChild(document.createElement("div"))
  root ??= createRoot(host)
  await import("@pierre/words")
  await act(() => root?.render(createElement(Fragment, null,
    ...messages.map((message, key) => createElement(Markdown, { ...message, key })))))
  return host
}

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
