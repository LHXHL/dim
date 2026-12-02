import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterAll, beforeAll, expect, test, vi } from "vitest"
import type { BranchView, SessionView } from "../stores/chat"
import { Composer } from "./composer"
import { chat, connection } from "./stores"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

const scrollIntoView = HTMLElement.prototype.scrollIntoView
beforeAll(() => { HTMLElement.prototype.scrollIntoView = () => {} })
afterAll(() => { HTMLElement.prototype.scrollIntoView = scrollIntoView })

function sessionOf(id: string, methods: string[] = []): SessionView {
  const line: BranchView = { status: "ready", rows: [], queued: [], running: false, stopping: false, retry: undefined,
    error: "", model: undefined, lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: "" }
  return { ...line, sessionId: id, defaultBranchId: "main", lines: [], branches: {}, retry: undefined,
    sessionRunning: false, methods, approvals: [], questions: [], delegationRevision: 0,
    permission: undefined, permissionVersion: undefined, toolMode: undefined, goal: undefined }
}

async function show(session: SessionView) {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  await act(async () => root.render(createElement(Composer, {
    key: session.sessionId, connected: true, session, branchId: "main",
    actions: { newSession: vi.fn(), scheduled: vi.fn() },
  })))
  const field = host.querySelector("textarea")!
  return {
    host,
    root,
    field,
    type: (text: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text)
      field.dispatchEvent(new Event("input", { bubbles: true }))
    }),
    focus: () => act(async () => field.focus()),
    enter: (keyCode = 13) => act(async () => {
      const init = { key: "Enter", keyCode, bubbles: true, cancelable: true }
      field.dispatchEvent(new KeyboardEvent("keydown", init))
    }),
  }
}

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
    await act(async () => { page.field.dispatchEvent(new Event("compositionstart", { bubbles: true })) })
    await page.type("你好")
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
