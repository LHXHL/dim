import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterAll, beforeAll, expect, test, vi } from "vitest"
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
  const view: SessionView = {
    sessionId: "escape-menu", defaultBranchId: "main", status: "ready", error: "", rows: [], running: false,
    stopping: false, retry: undefined, sessionRunning: false, approvals: [], questions: [], methods: [], delegationRevision: 0,
    permission: { preset: "read-only", allowedTools: [], disallowedTools: [] }, permissionVersion: 1,
    toolMode: undefined, goal: undefined, queued: [], model: undefined, lines: [], branches: {}, lastTurnEnd: 3,
    earlier: false, loadingEarlier: false, historyError: "",
  }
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
    HTMLElement.prototype.scrollIntoView = scrollIntoView
    host.remove()
    vi.restoreAllMocks()
  }
})
