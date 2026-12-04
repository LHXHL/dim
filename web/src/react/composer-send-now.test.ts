import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterEach, expect, test, vi } from "vitest"
import type { BranchView, SessionView } from "../stores/chat"
import { useToastStore } from "../stores/toast"
import { Composer } from "./composer"
import { pastePrompt, promptText } from "./prompt-field.test-support"
import { chat } from "./stores"
import { ToastRegion } from "./toast-region"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

afterEach(() => {
  const toasts = useToastStore()
  for (const { id } of toasts.toasts) toasts.dismiss(id)
})

function view(overrides: Partial<BranchView> = {}): BranchView {
  return { status: "ready", rows: [], queued: [], running: true, stopping: false, retry: undefined,
    error: "", model: undefined, lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: "", ...overrides }
}

function sessionOf(line: BranchView, methods: string[] = [], sessionId = "session"): SessionView {
  return { ...line, sessionId, defaultBranchId: "main", lines: [], branches: {}, retry: undefined,
    sessionRunning: line.running, methods, approvals: [], questions: [], delegationRevision: 0,
    permission: undefined, permissionVersion: undefined, toolMode: undefined, goal: undefined }
}

/** Renders one composer over `session` and hands back its field, its buttons and the alert text. */
async function show(session: SessionView) {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.stubGlobal("CSS", { escape: (value: string) => value })
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const render = async (next: SessionView) => act(async () => root.render(createElement(React.Fragment, null, createElement(Composer, {
    key: JSON.stringify([next.sessionId, "main"]), connected: true, session: next, branchId: "main",
    actions: { newSession: vi.fn(), scheduled: vi.fn() },
  }), createElement(ToastRegion))))
  await render(session)
  const field = host.querySelector<HTMLElement>('.rw-prompt-editor')!
  const sendMenu = () => host.querySelector<HTMLButtonElement>('button[aria-label="More send actions"]')!
  return {
    host,
    root,
    field,
    render,
    type: (text: string) => act(async () => pastePrompt(field, text)),
    press: (label: string) => act(async () => {
      const button = [...host.querySelectorAll("button")].find((candidate) => candidate.textContent?.includes(label))
      expect(button, `a button labelled ${label}`).toBeDefined()
      button!.click()
    }),
    sendMenu,
    chooseSendAction: (label: string) => act(async () => {
      const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(candidate => candidate.textContent === label)
      expect(item, `a send action labelled ${label}`).toBeDefined()
      item!.click()
    }),
    sendNow: () => act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true })) }),
    alert: () => host.querySelector('[role="alert"]')?.textContent,
  }
}

test("a withdrawal failure keeps the recalled draft and never stops the run", async () => {
  const send = vi.spyOn(chat, "submit").mockResolvedValue("submitted")
  const stop = vi.spyOn(chat, "stop").mockResolvedValue()
  vi.spyOn(chat, "withdrawInput")
    .mockResolvedValueOnce({ status: "deleted" })
    .mockRejectedValueOnce(new Error("withdraw failed"))
  const page = await show(sessionOf(view({ queued: [
    { id: "first", sequence: 1, text: "first message", user: { content: [] }, content: [{ type: "text", text: "first message" }] },
    { id: "second", sequence: 2, text: "second message", user: { content: [] }, content: [{ type: "text", text: "second message" }] },
  ] }), ["session.input.withdraw"], "withdrawing"))
  try {
    await act(async () => page.sendMenu().click())
    await page.chooseSendAction("Interrupt & send")
    expect(chat.withdrawInput).toHaveBeenCalledTimes(2)
    expect(stop).not.toHaveBeenCalled()
    expect(send).not.toHaveBeenCalled()
    expect(page.alert()).toBe("withdraw failed")
    expect(promptText(page.field)).toBe("first message")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("a queue the run already adopted never stops the run", async () => {
  const send = vi.spyOn(chat, "submit").mockResolvedValue("submitted")
  const stop = vi.spyOn(chat, "stop").mockResolvedValue()
  vi.spyOn(chat, "withdrawInput").mockResolvedValue({ status: "notHeld" })
  const page = await show(sessionOf(view({ queued: [
    { id: "adopted", sequence: 1, text: "adopted message", user: { content: [] }, content: [{ type: "text", text: "adopted message" }] },
  ] }), ["session.input.withdraw"], "adopted"))
  try {
    await page.sendNow()
    expect(stop).not.toHaveBeenCalled()
    expect(send).not.toHaveBeenCalled()
    expect(page.alert()).toBe("That message was already adopted by the run.")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("interrupt and send now sends a slash draft as a message and keeps recalled citations", async () => {
  const send = vi.spyOn(chat, "submit").mockResolvedValue("submitted")
  const stop = vi.spyOn(chat, "stop").mockResolvedValue()
  const run = vi.spyOn(chat, "usage")
  const withdraw = vi.spyOn(chat, "withdrawInput").mockResolvedValue({ status: "deleted" })
  const quote = "> Retry once 🔧"
  const prefix = `${quote}\n\n`
  const text = `${prefix}${quote}\n\nComment: Keep the limit.`
  const citation = { sourceId: "source", start: prefix.length, quoteEnd: prefix.length + quote.length, end: text.length }
  const page = await show(sessionOf(view({ queued: [{ id: "held", sequence: 1, text, user: { content: [] },
    content: [{ type: "text", text, citations: [citation] }] }] }), ["session.context.usage", "session.input.withdraw"], "slashes"))
  try {
    await page.type("/usage")
    await page.sendNow()
    expect(withdraw).toHaveBeenCalledExactlyOnceWith("slashes", "main", "held", undefined)
    expect(stop).toHaveBeenCalledExactlyOnceWith("slashes", "main")
    expect(run).not.toHaveBeenCalled()
    expect(send).toHaveBeenCalledWith("slashes", "main", `${text}\n/usage`, expect.objectContaining({ citations: [citation] }), "queue")
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("stopping leaves the draft editable and says it is stopping", async () => {
  let stopped!: () => void
  const stop = vi.spyOn(chat, "stop").mockImplementation(() => new Promise<void>((resolve) => { stopped = resolve }))
  const page = await show(sessionOf(view(), [], "stopping"))
  try {
    await page.press("Stop response")
    expect(stop).toHaveBeenCalledTimes(1)
    expect(page.field.getAttribute("contenteditable")).toBe("true")
    await act(async () => page.render(sessionOf(view({ stopping: true }), [], "stopping")))
    expect([...page.host.querySelectorAll("button")].map((button) => button.textContent)).toContain("Stopping…")
    await act(async () => stopped())
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("the send menu dismisses without sending and queues a draft without a duplicate notice", async () => {
  const send = vi.spyOn(chat, "submit").mockResolvedValue("held")
  const stop = vi.spyOn(chat, "stop")
  const page = await show(sessionOf(view({ running: true }), [], "notices"))
  try {
    await page.type("follow up")
    const trigger = page.sendMenu()
    const sendButton = page.host.querySelector<HTMLButtonElement>('button[type="submit"][aria-label="Send"]')!
    expect(sendButton).not.toBeNull()
    expect(page.host.querySelector(".rw-send-actions")?.textContent).not.toContain("Queue")
    await act(async () => { trigger.focus(); trigger.click() })
    const menu = document.querySelector<HTMLElement>('[role="menu"]')!
    expect(menu).not.toBeNull()
    await act(async () => menu.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })))
    expect(trigger.getAttribute("aria-expanded")).not.toBe("true")
    expect(promptText(page.field)).toBe("follow up")
    expect(send).not.toHaveBeenCalled()
    expect(stop).not.toHaveBeenCalled()
    await act(async () => trigger.click())
    await page.chooseSendAction("Queue")
    expect(send).toHaveBeenCalledExactlyOnceWith("notices", "main", "follow up", expect.anything(), "queue")
    await page.type("another follow up")
    await act(async () => sendButton.click())
    expect(send).toHaveBeenNthCalledWith(2, "notices", "main", "another follow up", expect.anything(), "steer")
    await page.render(sessionOf(view({ running: true, queued: [
      { id: "held", sequence: 1, text: "follow up", user: { content: [] }, content: [{ type: "text", text: "follow up" }] },
    ] }), [], "notices"))
    const chip = page.host.querySelector<HTMLElement>("summary")!
    expect(chip.textContent).toMatch(/Queued messages\s+1/)
    expect(page.host.querySelector('details[open] ul[aria-label="Queued messages"]')).toBeNull()
    expect(page.host.querySelector('.rw-toasts')).toBeNull()
    await act(async () => chip.click())
    expect(page.host.querySelector('details[open] ul[aria-label="Queued messages"] li')?.textContent).toContain("follow up")
    await act(async () => chip.click())
    expect(page.host.querySelector('details[open] ul[aria-label="Queued messages"]')).toBeNull()
    await page.render(sessionOf(view({ running: true, queued: [] }), [], "notices"))
    expect(page.host.contains(chip)).toBe(false)
  } finally {
    await act(async () => page.root.unmount())
    page.host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})
