import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterAll, beforeAll, expect, test, vi } from "vitest"
import type { SessionSummary } from "../rpc/protocol"
import { useArchiveStore } from "../stores/archive"
import type { SessionView } from "../stores/chat"
import { WorkspaceApp } from "./workspace"
import { chat, connection, sessions } from "./stores"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

beforeAll(() => {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.stubGlobal("CSS", { escape: (value: string) => value })
})
afterAll(() => vi.unstubAllGlobals())

function deferred() {
  let resolve!: (value: unknown) => void
  let reject!: (reason: Error) => void
  const promise = new Promise<unknown>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}

function summary(sessionId: string, origin: SessionSummary["origin"] = "client"): SessionSummary {
  return { sessionId, origin, cwd: "/work", model: { providerId: "fixture", modelId: "model" },
    title: null, titleSource: null, titleRevision: 0, createdAt: 1, updatedAt: 2, sequence: 0, running: false }
}

function readySession(sessionId: string): SessionView {
  return {
    sessionId, defaultBranchId: "main", status: "ready", error: "", rows: [], running: false,
    stopping: false, retry: undefined, sessionRunning: false, approvals: [], questions: [], methods: [], delegationRevision: 0,
    permission: { preset: "read-only", allowedTools: [], disallowedTools: [] }, permissionVersion: 1,
    toolMode: undefined, goal: undefined, queued: [], model: undefined, lines: [], branches: {}, lastTurnEnd: 3,
    earlier: false, loadingEarlier: false, historyError: "",
  }
}

test("only the original create form may open the session when its reply arrives", async () => {
  const path = "/chat/new?cwd=%2Fwork"
  history.replaceState(null, "", path)
  connection.phase = "connected"
  vi.spyOn(chat, "open").mockImplementation(() => {})
  let created!: (id: string) => void
  const create = vi.spyOn(sessions, "create").mockImplementation(() => new Promise(resolve => { created = resolve }))
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const submit = () => act(async () => host.querySelector("form")!.requestSubmit())
  const navigate = (path: string) => act(async () => {
    history.pushState(null, "", path)
    window.dispatchEvent(new PopStateEvent("popstate"))
  })
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    await submit()
    await navigate("/chat/other")
    await navigate(path)
    await act(async () => created("background"))
    expect(location.pathname + location.search).toBe(path)
    await submit()
    await act(async () => created("foreground"))
    expect(location.pathname).toBe("/chat/foreground")
    expect(create).toHaveBeenCalledTimes(2)
  } finally {
    await act(async () => root.unmount())
    host.remove()
    vi.restoreAllMocks()
  }
})

test("a direct member link stays read-only during directory failure and retry, including archived rows", async () => {
  const member = { ...summary("direct-member", "internal"), parentSessionId: "leader", preview: "Archived member" }
  const leader = { ...summary("leader"), preview: "Leader" }
  const archive = useArchiveStore()
  archive.archive(member.sessionId)
  history.replaceState(null, "", `/chat/${member.sessionId}`)
  connection.phase = "connected"
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  chat.views[member.sessionId] = readySession(member.sessionId)
  chat.views[leader.sessionId] = readySession(leader.sessionId)
  const initial = deferred()
  const retry = deferred()
  const readDirectory = vi.spyOn(connection.client, "call").mockImplementation(async (method, _, read) => {
    expect(method).toBe("session.summaries")
    return read(await (readDirectory.mock.calls.length === 1 ? initial.promise : retry.promise))
  })
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const session = () => host.querySelector(".rw-session")!
  const assertReadOnly = () => {
    expect(session().textContent).toContain("Read-only")
    expect(session().querySelector("textarea")).toBeNull()
  }
  try {
    await act(async () => { void sessions.refresh(); root.render(createElement(WorkspaceApp)) })
    assertReadOnly()
    await act(async () => initial.reject(new Error("Directory offline")))
    expect(session().querySelector('[role="alert"]')?.textContent).toContain("Directory offline")
    assertReadOnly()
    const button = [...session().querySelectorAll("button")].find((node) => node.textContent === "Retry session directory")!
    await act(async () => button.click())
    expect(readDirectory).toHaveBeenCalledTimes(2)
    assertReadOnly()
    await act(async () => retry.resolve([member, leader]))
    assertReadOnly()
    expect(session().querySelector('[role="alert"]')).toBeNull()
    expect(host.querySelector("h1")?.textContent).toBe("Archived member")
    const parent = session().querySelector<HTMLAnchorElement>('a[href="/chat/leader"]')!
    expect(parent.textContent).toBe("Parent · Leader")
    await act(async () => parent.click())
    expect(session().querySelector("textarea")).not.toBeNull()
  } finally {
    await act(async () => root.unmount())
    host.remove()
    delete chat.views[member.sessionId]
    delete chat.views[leader.sessionId]
    archive.restore(member.sessionId)
    sessions.summaries = []
    sessions.loaded = false
    sessions.error = ""
    vi.restoreAllMocks()
  }
})

test("a direct branch link shows initial loading and retries a failed branch directory without leaving the line", async () => {
  const id = "direct-branch"
  const path = `/chat/${id}?branch=worker`
  const worker = { branchId: "worker", parentBranchId: "main", branchPoint: 0, head: 0, state: "open" }
  history.replaceState(null, "", path)
  connection.phase = "connected"
  sessions.summaries = [summary(id)]
  vi.spyOn(connection, "supports").mockImplementation(method => ["session.methods", "session.history.latestTurn"].includes(method))
  const initial = deferred()
  const retry = deferred()
  let branchReads = 0
  vi.spyOn(connection.client, "call").mockImplementation(async (method, { branchId, through }, read) => {
    switch (method) {
      case "session.attach": return read({ model: summary(id).model })
      case "session.methods": return read({ methods: ["session.input.pending", "session.question.pending", "session.turn.get"].map(name => ({ name })) })
      case "session.branches": return read(await (++branchReads === 1 ? initial.promise : retry.promise))
      case "session.history": return read({ events: [], through: 0, nextAfter: 0, done: true })
      case "session.question.pending": return read({ branchId, through, batches: [], next: null })
      case "session.input.pending": return read({ branchId, through, inputs: [], next: null })
      case "session.turn.get": return read({ branchId, through, turn: null, output: null })
      case "session.branch.get": return read(worker)
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const slot = () => host.querySelector(".rw-conversation-slot")!
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    expect(slot().textContent).toContain("Loading conversation…")
    await act(async () => initial.reject(new Error("Branch directory unavailable")))
    expect(slot().querySelector('[role="alert"]')?.textContent).toBe("Branch directory unavailable")
    await act(async () => slot().querySelector("button")!.click())
    expect(branchReads).toBe(2)
    expect(slot().textContent).toContain("Loading conversation…")
    await act(async () => retry.resolve({ defaultBranchId: "main", branches: [worker] }))
    await act(async () => new Promise(requestAnimationFrame))
    expect(slot().textContent).not.toContain("Loading conversation…")
    expect(slot().querySelector('[role="alert"]')).toBeNull()
    expect(slot().querySelector("textarea")?.disabled).toBe(false)
    expect(location.pathname + location.search).toBe(path)
  } finally {
    await act(async () => root.unmount())
    host.remove()
    delete chat.views[id]
    sessions.summaries = []
    vi.restoreAllMocks()
  }
})

test("Escape returns one level through slash commands and their panels", async () => {
  history.replaceState(null, "", "/chat/escape-menu")
  connection.phase = "connected"
  vi.spyOn(connection, "supports").mockImplementation(method => [
    "provider.models.query", "session.model.update", "session.permission.get", "session.permission.update", "session.fork",
  ].includes(method))
  vi.spyOn(connection.client, "call").mockResolvedValue({ models: [] })
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  const setPermission = vi.spyOn(chat, "setPermission").mockResolvedValue("updated")
  const fork = vi.spyOn(chat, "fork")
  const submit = vi.spyOn(chat, "submit").mockResolvedValue("input")
  const view = readySession("escape-menu")
  sessions.summaries = [summary(view.sessionId)]
  chat.views[view.sessionId] = view
  const scrollIntoView = HTMLElement.prototype.scrollIntoView
  HTMLElement.prototype.scrollIntoView = () => {}
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const type = (field: HTMLInputElement | HTMLTextAreaElement, value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), "value")!.set!.call(field, value)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  const key = async (key: string) => {
    await act(async () => document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key, code: key })))
    await act(async () => new Promise(requestAnimationFrame))
  }
  const dialog = () => document.querySelector<HTMLElement>("[role=dialog]")
  const selected = () => host.querySelector("[role=option][aria-selected=true] code")?.textContent
  const preset = (name: string) => [...dialog()!.querySelectorAll("button")].find(button => button.textContent?.startsWith(name))!
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    const field = host.querySelector("textarea")!
    await act(async () => field.focus())
    await type(field, "/")
    await key("ArrowDown")
    expect(selected()).toBe("/models")
    await key("Enter")
    const search = dialog()!.querySelector("input")!
    await type(search, "model-alias")
    await key("Escape")
    expect(search.value).toBe("")
    expect(dialog()).not.toBeNull()
    await key("Escape")
    expect(dialog()).toBeNull()
    expect(document.activeElement).toBe(field)
    expect(selected()).toBe("/models")

    await type(field, "/per")
    await key("Enter")
    await act(async () => { preset("Full access").focus(); preset("Full access").click() })
    expect(document.activeElement?.textContent).toBe("Cancel")
    await key("Escape")
    expect(preset("Full access").getAttribute("aria-pressed")).toBe("false")
    expect(document.activeElement).toBe(preset("Full access"))
    await key("Escape")
    expect(dialog()).toBeNull()
    expect(document.activeElement).toBe(field)
    expect(field.value).toBe("/per")
    expect(selected()).toBe("/permissions")
    expect(setPermission).not.toHaveBeenCalled()
    await key("Escape")
    expect(field.value).toBe("/")
    expect(selected()).toBe("/new")
    await key("Escape")
    expect(field.value).toBe("/")
    expect(selected()).toBeUndefined()

    await type(field, "")
    await type(field, "/fo")
    await key("Enter")
    expect(dialog()!.textContent).toContain("Fork session")
    await key("Escape")
    expect(dialog()).toBeNull()
    expect(document.activeElement).toBe(field)
    expect(selected()).toBe("/fork")
    expect(field.value).toBe("/fo")
    expect(fork).not.toHaveBeenCalled()
    expect(submit).not.toHaveBeenCalled()

    await type(field, "/per")
    await key("Enter")
    await act(async () => preset("Workspace write").click())
    expect(field.value).toBe("")
    expect(selected()).toBeUndefined()

    await act(async () => field.focus())
    await type(field, "/unknown draft")
    await key("Escape")
    expect(field.value).toBe("/unknown draft")
    await key("Enter")
    expect(submit).toHaveBeenCalledWith(view.sessionId, "main", "/unknown draft", expect.anything(), "queue")
  } finally {
    await act(async () => root.unmount())
    delete chat.views[view.sessionId]
    sessions.summaries = []
    HTMLElement.prototype.scrollIntoView = scrollIntoView
    host.remove()
    vi.restoreAllMocks()
  }
})
