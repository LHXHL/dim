import React, { act, createElement, createRef } from "react"
import { createRoot } from "react-dom/client"
import { IDBFactory } from "fake-indexeddb"
import { expect, test, vi } from "vitest"
import type { BranchView, SessionView } from "../stores/chat"
import type { CitationOrigin } from "./citation"
import { Composer, type ComposerHandle } from "./composer"
import { pastePrompt, promptText } from "./prompt-field.test-support"
import { chat, connection } from "./stores"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

function sessionOf(id: string, methods: string[] = []): SessionView {
  const line: BranchView = { status: "ready", rows: [], queued: [], running: false, stopping: false, retry: undefined,
    error: "", model: undefined, lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: "" }
  return { ...line, sessionId: id, defaultBranchId: "main", lines: [], branches: {}, retry: undefined,
    sessionRunning: false, methods, approvals: [], questions: [], delegationRevision: 0,
    permission: undefined, permissionVersion: undefined, toolMode: undefined, goal: undefined }
}

async function show(session: SessionView, revealCitation?: (origin: CitationOrigin) => boolean) {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.stubGlobal("CSS", { escape: (value: string) => value })
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const ref = createRef<ComposerHandle>()
  await act(async () => root.render(createElement(Composer, {
    ref, key: session.sessionId, connected: true, session, branchId: "main", revealCitation,
    actions: { newSession: vi.fn(), scheduled: vi.fn() },
  })))
  const field = host.querySelector<HTMLElement>('.rw-prompt-editor')!
  return {
    host,
    root,
    field,
    quote: (text: string, origin?: CitationOrigin) => act(async () => ref.current!.quote(text, origin)),
    type: (text: string, html?: string) => act(async () => pastePrompt(field, text, html)),
    focus: () => act(async () => field.focus()),
    stash: () => act(async () => field.dispatchEvent(new KeyboardEvent("keydown", { key: "s", ctrlKey: true, bubbles: true, cancelable: true }))),
    key: (key: string, init?: KeyboardEventInit) => act(async () => {
      field.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }))
    }),
    enter: (keyCode = 13) => act(async () => {
      const init = { key: "Enter", keyCode, bubbles: true, cancelable: true }
      field.dispatchEvent(new KeyboardEvent("keydown", init))
    }),
  }
}

test("a fenced block edits without sending and submits Markdown after returning to prose", async () => {
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const send = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const page = await show(sessionOf("editable-code"))
  try {
    await page.type("~~~rust")
    await page.enter()
    const code = page.field.querySelector("pre code")!
    expect(code).not.toBeNull()
    await page.key("Tab")
    await page.type("let n = 3;")
    await page.enter()
    await page.type("n + 1")
    expect(code.textContent).toBe("  let n = 3;\n  n + 1")
    await page.key("Tab", { shiftKey: true })
    await page.enter()
    await page.type("~~~")
    await page.enter()
    expect(send).not.toHaveBeenCalled()
    await page.type("Use this.")
    await page.enter()
    expect(send).toHaveBeenCalledExactlyOnceWith("editable-code", "main", "~~~rust\n  let n = 3;\nn + 1\n~~~\n\nUse this.", expect.anything(), "queue")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("history skips duplicates and held input, traverses both ways, and leaves an edited recall alone", async () => {
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const submit = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const session = sessionOf("prompt-history")
  session.rows = ["older", "newest", "newest", "held"].map((text, sequence) => ({
    kind: "user", key: `${sequence}`, inputId: `${sequence}`, text, sequence, cut: sequence, at: sequence,
    settled: sequence < 3, ...(sequence === 3 ? { pending: "submitted" } : {}),
  }))
  const page = await show(session)
  try {
    await page.focus()
    await page.key("ArrowUp", { shiftKey: true })
    expect(promptText(page.field)).toBe("")
    await page.key("ArrowUp")
    expect(promptText(page.field)).toBe("newest")
    await page.key("ArrowUp")
    expect(promptText(page.field)).toBe("older")
    await page.key("ArrowDown")
    expect(promptText(page.field)).toBe("newest")
    await page.key("ArrowDown")
    expect(promptText(page.field)).toBe("")
    await page.key("ArrowUp")
    await page.type(" draft")
    await page.key("ArrowUp")
    expect(promptText(page.field)).toBe("newest draft")
    expect(submit).not.toHaveBeenCalled()
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("recall reads new pages until it finds a prompt and stops applying pages when the draft changes", async () => {
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const session = sessionOf("paged-prompt-history")
  session.earlier = true
  chat.views[session.sessionId] = session
  let finish!: (advanced: boolean) => void
  const pending = new Promise<boolean>((resolve) => { finish = resolve })
  const first = { kind: "user" as const, key: "first", inputId: "first", text: "Previous prompt", at: 0, sequence: 2, cut: 1, settled: true }
  const load = vi.spyOn(chat, "loadEarlier").mockResolvedValueOnce(true)
    .mockImplementationOnce(async () => {
      session.rows = [first]
      return true
    }).mockReturnValueOnce(pending)
  const page = await show(session)
  try {
    await page.focus()
    await page.key("ArrowUp")
    expect(load.mock.calls).toEqual([[session.sessionId, "main"], [session.sessionId, "main"]])
    expect(promptText(page.field)).toBe("Previous prompt")
    await page.key("ArrowUp")
    await page.type(" draft")
    await act(async () => {
      session.rows = [{ ...first, key: "older", inputId: "older", text: "Older prompt", sequence: 1, cut: 0 }, first]
      finish(true)
    })
    expect(load).toHaveBeenCalledTimes(3)
    expect(promptText(page.field)).toBe("Previous prompt draft")
  } finally {
    await act(async () => page.root.unmount())
    delete chat.views[session.sessionId]
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("skills load from the connection's methods, not the session's", async () => {
  vi.spyOn(connection, "supports").mockImplementation((method) => method === "session.skills")
  vi.spyOn(chat, "sessionSkills").mockResolvedValue([{ name: "dim-release", description: "Prepare a release", userInvocable: true }])
  const page = await show(sessionOf("skills"))
  try {
    await page.focus()
    await page.type("/")
    await act(async () => { await vi.waitFor(() => expect(chat.sessionSkills).toHaveBeenCalled()) })
    expect(page.host.querySelector('[role="listbox"]')?.textContent).toContain("/skill:dim-release")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("a message takes up to twenty images and says so past that", async () => {
  vi.spyOn(connection, "supports").mockImplementation(() => false)
  const page = await show(sessionOf("images", ["attachment.put"]))
  try {
    const files = Array.from({ length: 25 }, (_, index) => new File(["image"], `photo-${index}.png`, { type: "image/png" }))
    await act(async () => {
      const picker = page.host.querySelector<HTMLInputElement>('[type="file"]')!
      Object.defineProperty(picker, "files", { value: files })
      picker.dispatchEvent(new Event("change", { bubbles: true }))
    })
    expect(page.host.querySelectorAll(".rw-files li")).toHaveLength(20)
    expect(page.host.querySelector('[role="alert"]')?.textContent).toBe("A message takes up to 20 images.")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("the Enter that confirms a composition does not send the message", async () => {
  vi.spyOn(connection, "supports").mockImplementation(() => false)
  const send = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const page = await show(sessionOf("composing"))
  try {
    await page.type("你好")
    await act(async () => { page.field.dispatchEvent(new Event("compositionstart", { bubbles: true })) })
    await page.enter()
    expect(send).not.toHaveBeenCalled()
    await act(async () => { page.field.dispatchEvent(new Event("compositionend", { bubbles: true })) })
    await page.enter(229)
    expect(send).not.toHaveBeenCalled()
    await page.enter()
    expect(send).toHaveBeenCalledExactlyOnceWith("composing", "main", "你好", expect.anything(), "queue")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("restoring a stashed draft appends its rich text to the current draft and consumes the entry", async () => {
  vi.stubGlobal("indexedDB", new IDBFactory())
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const send = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const session = sessionOf("stash")
  const first = await show(session)
  try {
    await first.type("Check the example", "<p><strong>Check</strong> the example</p>")
    await first.stash()
    await act(async () => { await vi.waitFor(() => expect(first.host.querySelector('[aria-label="Draft stash"]')?.textContent).toBe("1")) })
    expect(promptText(first.field)).toBe("")
  } finally {
    await act(async () => first.root.unmount())
    first.host.remove()
  }

  const second = await show(session)
  try {
    await vi.waitFor(async () => {
      await act(async () => new Promise(requestAnimationFrame))
      expect(second.host.querySelector('[aria-label="Draft stash"]')?.textContent).toBe("1")
    })
    await second.type("Start with ~/a_b")
    await act(async () => second.host.querySelector<HTMLButtonElement>('button[aria-label="Draft stash"]')!.click())
    await act(async () => document.querySelector<HTMLButtonElement>('button[aria-label="Restore draft 1"]')!.click())
    await act(async () => { await vi.waitFor(() => expect(second.field.querySelector("strong")?.textContent).toBe("Check")) })
    expect(second.host.querySelector('[aria-label="Draft stash"]')?.textContent).toBe("")
    await second.enter()
    expect(send).toHaveBeenCalledExactlyOnceWith("stash", "main", "Start with ~/a_b\n\n**Check** the example", expect.anything(), "queue")
  } finally {
    await act(async () => second.root.unmount())
    second.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("an unavailable draft stash leaves the current draft intact", async () => {
  vi.stubGlobal("indexedDB", undefined)
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const page = await show(sessionOf("stash-unavailable"))
  try {
    await page.type("Keep this draft")
    await page.stash()
    expect(promptText(page.field)).toBe("Keep this draft")
    expect(page.host.querySelector('[role="alert"]')?.textContent).toBe("Could not update the draft stash. Your draft was kept.")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("quoted messages and selected files restore as chips without changing the submitted prompt", async () => {
  vi.stubGlobal("indexedDB", new IDBFactory())
  vi.spyOn(connection, "supports").mockReturnValue(false)
  vi.spyOn(chat, "searchFiles").mockResolvedValue([{ relativePath: "src/a.ts", absolutePath: "/work/src/a.ts", dir: false }])
  const send = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const page = await show(sessionOf("chip-stash", ["session.files.search"]))
  const chips = (kind: string) => Array.from(page.field.querySelectorAll(`[data-kind="${kind}"]`), (node) => node.textContent)
  const wait = async (check: () => void) => act(async () => { await vi.waitFor(check) })
  try {
    await page.type("Check", "<p><strong>Check</strong></p>")
    await page.quote("First line\n\nLast line")
    await page.quote("Second quote")
    expect(page.field.querySelector("strong")?.textContent).toBe("Check")
    await page.type("See /skill:dim-release @src/a")
    await act(async () => { await vi.waitFor(() => expect(chat.searchFiles).toHaveBeenCalled()) })
    expect(page.host.querySelector('[role="option"]')?.textContent).toBe("src/a.ts")
    await page.enter()
    expect(send).not.toHaveBeenCalled()
    expect(chips("file")).toEqual(["a.ts"])
    expect(chips("skill")).toEqual(["dim-release"])
    await page.stash()
    await wait(() => expect(page.host.querySelector('[aria-label="Draft stash"]')?.textContent).toBe("1"))
    await page.stash()
    await wait(() => expect(chips("quote")).toEqual(["First line Last line", "Second quote"]))
    expect(page.field.querySelector("strong")?.textContent).toBe("Check")
    expect(chips("file")).toEqual(["a.ts"])
    expect(chips("skill")).toEqual(["dim-release"])
    await page.enter()
    expect(send).toHaveBeenCalledExactlyOnceWith("chip-stash", "main",
      "**Check**\n\n> First line\n>\n> Last line\n\n> Second quote\n\nSee /skill:dim-release [@src/a.ts](/work/src/a.ts) ", expect.anything(), "queue")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("a citation keeps its comment and exact source when stashed and sends the comment as text", async () => {
  vi.stubGlobal("indexedDB", new IDBFactory())
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const send = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const reveal = vi.fn(() => true)
  const page = await show(sessionOf("citation-stash"), reveal)
  const origin: CitationOrigin = { id: "original-event", sourceOffset: 29 }
  try {
    const prefix = "🧪\n\n> Retry only once\n\n"
    await page.type(prefix)
    await page.quote("Retry only once", origin)
    await act(async () => page.host.querySelector<HTMLButtonElement>('[aria-label="Add citation comment"]')!.click())
    await act(async () => {
      const input = document.querySelector<HTMLTextAreaElement>('[aria-label="Comment on the quote"]')!
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "Keep the limit.\nExplain why.")
      input.dispatchEvent(new Event("input", { bubbles: true }))
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))
    })
    expect(send).not.toHaveBeenCalled()
    await act(async () => new Promise(requestAnimationFrame))
    await page.stash()
    await act(async () => { await vi.waitFor(() => expect(page.host.querySelector('[aria-label="Draft stash"]')?.textContent).toBe("1")) })
    await page.stash()
    await act(async () => { await vi.waitFor(() => expect(page.host.querySelector('[aria-label="Edit citation comment"]')).not.toBeNull()) })
    await act(async () => page.host.querySelector<HTMLButtonElement>('[aria-label="View original message: Retry only once"]')!.click())
    expect(reveal).toHaveBeenCalledExactlyOnceWith({ ...origin, excerpt: "Retry only once" })
    await page.enter()
    const excerpt = "> Retry only once"
    const citation = `${excerpt}\n\nComment: Keep the limit.\nExplain why.`
    expect(send).toHaveBeenCalledExactlyOnceWith("citation-stash", "main",
      `${prefix}${citation}\n\n`, expect.objectContaining({ citations: [{ sourceId: origin.id, sourceOffset: 29, start: prefix.length,
        quoteEnd: prefix.length + excerpt.length, end: prefix.length + citation.length }] }), "queue")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("stash keys cycle the highlight, restore focus and never send or edit on a held key", async () => {
  vi.stubGlobal("indexedDB", new IDBFactory())
  vi.spyOn(connection, "supports").mockReturnValue(false)
  const send = vi.spyOn(chat, "submit").mockResolvedValue("sent")
  const page = await show(sessionOf("stash-keys"))
  const opener = page.host.appendChild(document.createElement("button"))
  const search = page.host.appendChild(document.createElement("input"))
  const badge = () => page.host.querySelector<HTMLButtonElement>('button[aria-label="Draft stash"]')!
  const panel = () => page.host.querySelector('ul[aria-label="Stashed drafts"]')
  const waitFor = (check: () => void) => vi.waitFor(async () => { await act(async () => new Promise(requestAnimationFrame)); check() })
  const key = async (target: Element, key: string, options: KeyboardEventInit = {}, type = "keydown") => {
    const event = new KeyboardEvent(type, { key, bubbles: true, cancelable: true, ...options })
    await act(async () => target.dispatchEvent(event))
    return event.defaultPrevented
  }

  try {
    await act(async () => opener.focus())
    await key(opener, "s", { ctrlKey: true })
    expect(panel()?.textContent).toBe("Nothing stashed yet.")
    expect(document.activeElement).toBe(page.field)
    await key(page.field, "Escape")
    expect(panel()).toBeNull()
    expect(document.activeElement).toBe(opener)

    for (const [index, message] of ["Older draft", "Newer draft"].entries()) {
      await page.type(message)
      await key(opener, "s", { metaKey: true })
      await waitFor(() => expect(badge().textContent).toBe(String(index + 1)))
    }
    await key(opener, "s", { ctrlKey: true })
    expect(panel()?.querySelector('[data-highlighted="true"]')?.textContent).toBe("Newer draft")
    await key(page.field, "ArrowUp")
    expect(panel()?.querySelector('[data-highlighted="true"]')?.textContent).toBe("Older draft")
    await key(page.field, "ArrowDown")
    expect(panel()?.querySelector('[data-highlighted="true"]')?.textContent).toBe("Newer draft")

    await act(async () => search.focus())
    expect(await key(search, "Enter")).toBe(false)
    expect(await key(search, "Backspace", { ctrlKey: true })).toBe(false)
    await page.focus()
    await key(page.field, "Enter", { isComposing: true })
    await key(page.field, "Escape", { keyCode: 229 })
    const row = panel()!.querySelector<HTMLButtonElement>('[aria-label="Restore draft 1"]')!
    await act(async () => row.focus())
    expect(await key(row, "Enter", { shiftKey: true })).toBe(true)
    await key(row, "ArrowDown")
    expect(document.activeElement?.getAttribute("aria-label")).toBe("Restore draft 2")
    await key(document.activeElement!, "Enter")
    await waitFor(() => expect(promptText(page.field)).toBe("Older draft"))
    expect(panel()).toBeNull()
    await act(async () => { page.field.focus(); search.focus(); page.field.focus() })
    await key(page.field, "Enter", { repeat: true })
    expect(send).not.toHaveBeenCalled()
    await key(page.field, "Enter", {}, "keyup")

    await act(async () => badge().click())
    await key(page.field, "Backspace", { metaKey: true })
    await waitFor(() => expect(panel()).toBeNull())
    expect(badge().textContent).toBe("")
    expect(await key(search, "Backspace", { metaKey: true, repeat: true })).toBe(false)
    expect(await key(page.field, "Backspace", { metaKey: true, repeat: true })).toBe(true)
    await key(page.field, "Backspace", {}, "keyup")
    expect(promptText(page.field)).toBe("Older draft")

    await page.stash()
    await waitFor(() => expect(badge().textContent).toBe("1"))
    await page.stash()
    await waitFor(() => expect(promptText(page.field)).toBe("Older draft"))
    expect(panel()).toBeNull()
    await page.enter()
    expect(send).toHaveBeenCalledExactlyOnceWith("stash-keys", "main", "Older draft", expect.anything(), "queue")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})
