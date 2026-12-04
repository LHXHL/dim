import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterAll, beforeAll, expect, test, vi } from "vitest"
import { Lines } from "../lines"
import { RpcError } from "../rpc/client"
import type { SessionSummary } from "../rpc/protocol"
import { useArchiveStore } from "../stores/archive"
import type { SessionView } from "../stores/chat"
import { WorkspaceApp } from "./workspace"
import { pastePrompt, promptText } from "./prompt-field.test-support"
import { chat, connection, sessions } from "./stores"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

beforeAll(() => {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.stubGlobal("CSS", { escape: (value: string) => value })
})
afterAll(() => {
  vi.unstubAllGlobals()
})

function deferred() {
  let resolve!: (value: unknown) => void
  let reject!: (reason: Error) => void
  const promise = new Promise<unknown>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}

async function withSettings(path: string, check: (host: HTMLElement) => Promise<void>) {
  history.replaceState(null, "", path)
  connection.phase = "connected"
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    await check(host)
  } finally {
    await act(async () => root.unmount())
    host.remove()
    vi.restoreAllMocks()
  }
}

const press = (host: HTMLElement, label: string) => act(async () => {
  const button = [...host.querySelectorAll("button")].find((node) => node.textContent?.trim() === label)
  expect(button, label).toBeDefined()
  button!.click()
})
const openAppearance = (host: HTMLElement) => act(async () => host.querySelector<HTMLAnchorElement>('a[href="/settings/appearance"]')!.click())
async function choose(host: HTMLElement, current: string, next: string) {
  await press(host, current)
  await act(async () => {
    const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((node) => node.textContent?.includes(next))
    expect(option, next).toBeDefined()
    option!.click()
  })
}

test("an unresolved Dim account reset guards navigation and can be retried with the original key", async () => {
  const provider = (providerId: string, namespace: string, displayName: string) => ({
    providerId, displayName, source: "builtin", credentialAuthority: "account", version: null, enabled: null, actions: [], connection: null,
    account: { namespace, loginMethods: [], state: { authenticated: true, recoveryRequired: false } },
  })
  const firstReset = deferred()
  const methods = ["provider.management.list", "account.usage", "account.reset_batches", "account.apply_reset"]
  vi.spyOn(connection, "supports").mockImplementation((method) => methods.includes(method))
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    switch (method) {
      case "provider.management.list": return read({ providers: [
        provider("chatgpt", "openai-chatgpt", "ChatGPT"), provider("dimcode-api-oauth", "account", "Dim Account"),
      ], drivers: [], next: null, errors: [] })
      case "account.usage":
        expect(params).toEqual({ providerId: "dimcode-api-oauth" })
        return read({ subscriptionId: 7, windows: [{ durationHours: 5, tokenUsed: 12, tokenCap: 40 }], features: [],
          resets: { window: { availableCount: 1 }, monthlyFull: { availableCount: 1 } } })
      case "account.reset_batches": return read({
        window: [{ grantId: 1, remaining: 1, expiresAt: "2028-01-01", scopeType: "subscription", sourceType: "campaign" }],
        monthlyFull: [{ grantId: 2, remaining: 1, expiresAt: "2028-02-01", scopeType: "subscription", sourceType: "admin_compensation" }],
      })
      case "account.apply_reset": return read(call.mock.calls.filter(([method]) => method === "account.apply_reset").length === 1 ? await firstReset.promise : {})
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false)
  await withSettings("/settings/account", async (host) => {
    expect(host.querySelector("h2")?.textContent).toBe("Dim Account")
    await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label^="Window reset,"]')!.click())
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Campaign")
    expect(document.querySelector('[role="dialog"]')?.textContent).not.toContain("Admin credit")
    expect(call.mock.calls.some(([method]) => method === "account.apply_reset")).toBe(false)
    await press(document.body, "Use one credit")
    await openAppearance(host)
    expect(confirm).toHaveBeenLastCalledWith("Discard unsaved settings?")
    expect(location.pathname).toBe("/settings/account")
    await act(async () => firstReset.reject(new Error("Reply lost")))
    await openAppearance(host)
    expect(location.pathname).toBe("/settings/account")
    await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label="Retry reset"]')!.click())
    await press(document.body, "Retry request")
    const resets = call.mock.calls.filter(([method]) => method === "account.apply_reset").map(([, params]) => params)
    expect(resets).toHaveLength(2)
    expect(resets[0]).toMatchObject({ providerId: "dimcode-api-oauth", subscriptionId: 7, resetType: "window", idempotencyKey: expect.any(String) })
    expect(resets[1]).toEqual(resets[0])

    confirm.mockClear()
    await openAppearance(host)
    expect(location.pathname).toBe("/settings/appearance")
    expect(confirm).not.toHaveBeenCalled()
  })
})

test("an MCP import preview survives cancelled navigation and scope changes", async () => {
  const workspace = "/work/mcp"
  vi.spyOn(sessions, "workspaces", "get").mockReturnValue([{ cwd: workspace, name: "Project", sessions: [], updatedAt: 0 }])
  const methods = ["mcp.catalog", "mcp.import.sources", "mcp.import.preview", "mcp.import.apply"]
  vi.spyOn(connection, "supports").mockImplementation((method) => methods.includes(method))
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
    switch (method) {
      case "mcp.catalog": return read({ userRevision: "1", servers: [], userApplication: null, pluginApplication: null, projectApplication: null })
      case "mcp.import.sources": return read({ sources: [{ id: "fixture-store", client: "Fixture", scope: "user", path: "/fixture.json", state: "ready", entries: 1 }] })
      case "mcp.import.preview": return read({ revision: "1", sourceRevision: "fixture", entries: [
        { id: "fixture", status: "changed", changes: [], unsupported: [], omitted: 0 },
      ], unknownTopLevel: [] })
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false)
  await withSettings("/settings/mcp", async (host) => {
    await press(host, "Discover…")
    await press(host, "Preview")
    await choose(host, "Import", "Import under a new ID")
    const newId = () => [...host.querySelectorAll("label")].find((label) => label.textContent === "New ID")?.querySelector("input")
    await act(async () => {
      const field = newId()!
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, "renamed-fixture")
      field.dispatchEvent(new Event("input", { bubbles: true }))
    })
    await openAppearance(host)
    expect(confirm).toHaveBeenLastCalledWith("Discard unsaved settings?")
    expect(location.pathname).toBe("/settings/mcp")

    await choose(host, "User configuration", workspace)
    expect(confirm).toHaveBeenLastCalledWith(expect.stringContaining("Discard the MCP import preview"))
    expect(call.mock.calls.filter(([method]) => method === "mcp.catalog").map(([, params]) => params)).toEqual([{}])
    expect(newId()?.value).toBe("renamed-fixture")

    confirm.mockReturnValueOnce(true)
    await choose(host, "User configuration", workspace)
    expect(call).toHaveBeenLastCalledWith("mcp.catalog", { cwd: workspace }, expect.any(Function))
    expect(host.textContent).not.toContain("Import preview")
    confirm.mockClear()
    await openAppearance(host)
    expect(location.pathname).toBe("/settings/appearance")
    expect(confirm).not.toHaveBeenCalled()
  })
})

test("MCP import corrects a no-write conflict in place but requires a fresh, explicit repair after a partial write", async () => {
  const cwd = "/work/mcp"
  vi.spyOn(sessions, "workspaces", "get").mockReturnValue([{ cwd, name: "Project", sessions: [], updatedAt: 0 }])
  vi.spyOn(connection, "supports").mockImplementation((method) => ["mcp.catalog", "mcp.import.sources", "mcp.import.preview", "mcp.import.apply"].includes(method))
  const entry = (id: string, status: string) => ({ id, status, changes: [], unsupported: [], omitted: 0 })
  const writes: unknown[] = []
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    switch (method) {
      case "mcp.catalog": return read({ userRevision: "1", projectRevision: writes.length < 2 ? "p1" : "p2", servers: [], userApplication: null, pluginApplication: null, projectApplication: null })
      case "mcp.import.sources": return read({ sources: [{ id: "fixture-store", client: "Fixture", scope: "user", path: "/fixture.json", state: "ready", entries: 2 }] })
      case "mcp.import.preview": return read(writes.length < 2
        ? { revision: "p1", sourceRevision: "s1", unknownTopLevel: [], entries: [entry("alpha", "changed"), entry("beta", "conflict")] }
        : { revision: "p2", sourceRevision: "s2", unknownTopLevel: [], entries: [entry("alpha", "conflict"), entry("beta", "conflict"), entry("extra", "changed")] })
      case "mcp.import.apply":
        writes.push(params)
        if (writes.length === 1) throw new RpcError(-32000, "Destination is taken", "mcp_import_conflict")
        if (writes.length === 2) throw new RpcError(-32000, "Withheld write failed", "mcp_import_partial")
        return read({ revision: "p3" })
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  await withSettings("/settings/mcp", async (host) => {
    await choose(host, "User configuration", cwd)
    await press(host, "Discover…")
    await press(host, "Preview")
    const row = (id: string) => [...host.querySelectorAll<HTMLElement>(".rw-mcp-import-entry")].find((node) => node.querySelector("h3")?.textContent?.startsWith(`${id} ·`))!
    const newId = (id: string) => act(async () => {
      const field = row("beta").querySelector("input")!
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, id)
      field.dispatchEvent(new Event("input", { bubbles: true }))
    })
    const requests = (method: string) => call.mock.calls.filter(([name]) => name === method).map(([, params]) => params)
    const applyButton = () => [...host.querySelectorAll("button")].find((node) => node.textContent?.trim() === "Apply import")!
    await choose(row("beta"), "Skip", "Import under a new ID")
    await newId("occupied")
    await press(host, "Apply import")
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("Destination is taken Nothing was written")
    expect(row("beta").querySelector("input")?.value).toBe("occupied")
    await newId("renamed-beta")
    await press(host, "Apply import")
    const target = { cwd, source: "project", from: "fixture-store" }
    expect(writes).toEqual(["occupied", "renamed-beta"].map((newId) => ({
      ...target, expectedVersion: "p1", expectedSourceRevision: "s1",
      resolutions: [{ id: "alpha", action: "import" }, { id: "beta", action: "rename", newId }],
    })))
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("Project entries were written and are disabled")
    expect(applyButton().disabled).toBe(true)
    expect(requests("mcp.catalog")).toEqual([{}, { cwd }, { cwd }])
    expect(requests("mcp.import.preview")).toEqual([target])

    await press(host, "Preview again")
    expect(requests("mcp.import.preview")).toEqual([target, target])
    expect(host.textContent).toContain("destination IDs instead: renamed-beta")
    expect(applyButton().disabled).toBe(true)
    await choose(row("alpha"), "Skip", "Replace existing entry")
    await press(host, "Apply import")
    expect(writes[2]).toEqual({ ...target, expectedVersion: "p2", expectedSourceRevision: "s2", resolutions: [
      { id: "alpha", action: "replace" }, { id: "beta", action: "skip" }, { id: "extra", action: "skip" },
    ] })
    expect(host.textContent).toContain("Import applied to 1 selected entry")
    expect(host.textContent).not.toContain("Import preview")
  })
})

test("provider search stays separate across the main list, add selector and custom form", async () => {
  const base = "/settings/providers"
  vi.spyOn(connection, "supports").mockImplementation((method) => ["provider.management.list", "provider.create"].includes(method))
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
    expect(method).toBe("provider.management.list")
    return read({ providers: [], errors: [], next: null, drivers: [
      { driverKind: "openai-compatible", authTypes: ["anonymous"], remoteModelList: false },
    ] })
  })
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false)
  await withSettings(base, async (host) => {
    const search = () => host.querySelector<HTMLInputElement>('.rw-settings-content input[type="search"]')!
    const name = () => host.querySelector<HTMLInputElement>(".rw-settings-content form input[required]")
    const type = (input: HTMLInputElement, value: string) => act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })
    const waitForQuery = (query: string) => act(async () => vi.waitFor(() => expect(call).toHaveBeenLastCalledWith(
      "provider.management.list", { query }, expect.any(Function),
    )))
    await type(search(), "configured provider")
    await waitForQuery("configured provider")
    await press(host, "Add provider")
    expect(search().value).toBe("")
    await waitForQuery("")
    await type(search(), "available provider")
    await waitForQuery("available provider")

    const depth = history.length
    const state = history.state
    await press(host, "Add custom provider")
    await type(name()!, "Unfinished provider")
    await press(host, "Cancel")
    expect(confirm).toHaveBeenCalledTimes(1)
    expect(name()?.value).toBe("Unfinished provider")

    confirm.mockReturnValueOnce(true)
    await press(host, "Cancel")
    expect(location.pathname).toBe(`${base}/new`)
    expect(history.length).toBe(depth)
    expect(history.state).toEqual(state)
    expect(name()).toBeNull()
    expect(search().value).toBe("available provider")

    await press(host, "Add custom provider")
    expect(name()?.value).toBe("")
    confirm.mockClear()
    await press(host, "Cancel")
    expect(confirm).not.toHaveBeenCalled()
    expect(location.pathname).toBe(`${base}/new`)

    await press(host, "Back to providers")
    expect(search().value).toBe("configured provider")
    await waitForQuery("configured provider")
    await press(host, "Add provider")
    expect(search().value).toBe("available provider")
    await waitForQuery("available provider")
  })
})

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

test("the final reply can open a child branch with its first message on the existing server", async () => {
  const id = "branch-opening-prompt"
  const session = readySession(id)
  sessions.summaries = [summary(id)]
  chat.views[id] = { ...session, lastTurnEnd: 19, rows: [
    { kind: "assistant", key: "partial", text: "Checking the output", streaming: false },
    { kind: "assistant", key: "final", text: "The build passed", streaming: false, turnEnd: 19 },
  ] }
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(600)
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800)
  vi.spyOn(sessions, "refresh").mockResolvedValue()
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  vi.spyOn(connection, "supports").mockImplementation(method => method === "session.branch_create")
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
    if (method !== "session.branch_create") throw new Error(`Unexpected request: ${method}`)
    return read({ branch: { branchId: "child" } })
  })
  try {
    await withSettings(`/chat/${id}`, async (host) => {
      const buttons = host.querySelectorAll<HTMLButtonElement>('button[aria-label="Branch at the end of this turn"]')
      expect(buttons).toHaveLength(1)
      await act(async () => buttons[0]!.click())
      const draft = document.querySelector<HTMLTextAreaElement>('[role="dialog"] textarea')!
      const enter = (options: KeyboardEventInit = {}) => act(async () => {
        draft.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...options }))
      })
      expect(draft.value).toBe("")
      await enter()
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(draft, " Review parser output\nCheck trailing lines ")
        draft.dispatchEvent(new Event("input", { bubbles: true }))
      })
      await enter({ shiftKey: true })
      await enter({ isComposing: true })
      expect(call).not.toHaveBeenCalled()
      await enter()
      expect(call).toHaveBeenCalledExactlyOnceWith("session.branch_create", {
        sessionId: id, parentBranchId: "main", at: 19, prompt: "Review parser output\nCheck trailing lines",
      }, expect.any(Function))
      expect(new URLSearchParams(location.search).get("branch")).toBe("child")
    })
  } finally {
    delete chat.views[id]
    sessions.summaries = []
  }
})

test("a Line opened notice reopens its branch without changing the default", async () => {
  const id = "line-notice"
  const session = readySession(id)
  chat.views[id] = { ...session, rows: [
    { kind: "line", key: "opened", branchId: "child-42", purpose: "Review parser output" },
    { kind: "line", key: "failed", branchId: "failed-17", purpose: "Failed branch", failed: true },
  ] }
  sessions.summaries = [summary(id)]
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(600)
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800)
  vi.spyOn(sessions, "refresh").mockResolvedValue()
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  try {
    await withSettings(`/chat/${id}`, async (host) => {
      expect(host.textContent).toContain("Line failed · Failed branch")
      expect([...host.querySelectorAll("button")].some(button => button.textContent === "Failed branch")).toBe(false)
      await press(host, "Review parser output")
      expect(location.pathname + location.search).toBe(`/chat/${id}?branch=child-42`)
      expect(chat.views[id]?.defaultBranchId).toBe("main")
    })
  } finally {
    delete chat.views[id]
    sessions.summaries = []
  }
})

test("the session menu archives an idle session without hiding running work", async () => {
  const idle = { ...summary("idle-archive"), title: "Idle session" }
  const running = { ...summary("running-archive"), title: "Running session", running: true }
  sessions.summaries = [idle, running]
  chat.views[idle.sessionId] = { ...readySession(idle.sessionId), lines: new Lines().views() }
  vi.spyOn(sessions, "refresh").mockResolvedValue()
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  vi.spyOn(connection, "supports").mockImplementation(method => method === "session.branch_create")
  const archive = useArchiveStore()
  try {
    await withSettings(`/chat/${idle.sessionId}`, async (host) => {
      const button = (name: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
      expect(button("Archive Idle session")).toBeNull()
      expect(button("Actions for Running session")).toBeNull()
      expect(button("Running session")).not.toBeNull()
      await act(async () => button("Actions for Idle session")!.click())
      const items = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
      expect(items.map(item => item.textContent)).toEqual(["Archive"])
      await act(async () => items[0]!.click())
      expect(archive.hidden).toContain(idle.sessionId)
      expect(archive.hidden).not.toContain(running.sessionId)
      expect(button("Idle session")).toBeNull()
      expect(button("Running session")).not.toBeNull()
    })
  } finally {
    archive.restore(idle.sessionId)
    delete chat.views[idle.sessionId]
    sessions.summaries = []
  }
})

test("sidebar disclosures show branches, not native delegation members", async () => {
  const parent = { ...summary("branch-parent"), title: "Parent session" }
  const leaf = { ...summary("branch-leaf"), title: "Leaf session" }
  const member = { ...summary("branch-member", "internal"), parentSessionId: parent.sessionId, title: "Nested session" }
  sessions.summaries = [parent, leaf, member]
  vi.spyOn(connection, "supports").mockImplementation(method => ["session.branches", "session.branch.get"].includes(method))
  const branchReply = deferred()
  const detailReply = deferred()
  const worker = { branchId: "worker-id", parentBranchId: "main", branchPoint: 0, head: 0, state: "open" }
  vi.spyOn(connection.client, "call").mockImplementation(async (method, { sessionId, branchId }, read) => {
    if (method === "session.branch.get" && sessionId === parent.sessionId && branchId === worker.branchId) return read(await detailReply.promise)
    if (method !== "session.branches") throw new Error(`Unexpected request: ${method}`)
    return read(sessionId === parent.sessionId ? await branchReply.promise : { defaultBranchId: "main", branches: [] })
  })
  try {
    await withSettings("/chat/new", async (host) => {
      const button = (name: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
      const leafRow = button("Leaf session")!.parentElement!
      expect(leafRow.querySelector("[aria-expanded]:not([aria-haspopup])")).toBeNull()
      expect(button("Hide branches for Parent session")).toBeNull()
      expect(button("Nested session")).toBeNull()

      await act(async () => branchReply.resolve({ defaultBranchId: "main", branches: [worker] }))
      const toggle = button("Hide branches for Parent session")!
      expect(toggle.getAttribute("aria-expanded")).toBe("true")
      expect(toggle.nextElementSibling).toBe(button("Actions for Parent session"))
      expect(button("Nested session")).toBeNull()
      expect(button("worker-id")).toBeNull()
      expect(button("Untitled branch")).not.toBeNull()
      await act(async () => detailReply.resolve({ ...worker, purpose: "Review branch" }))
      expect(button("Review branch")!.closest("[hidden]")).toBeNull()
      expect(location.pathname).toBe("/chat/new")

      await act(async () => toggle.click())
      expect(toggle.getAttribute("aria-expanded")).toBe("false")
      expect(button("Review branch")!.closest("[hidden]")).not.toBeNull()
      expect(location.pathname).toBe("/chat/new")

      await act(async () => toggle.click())
      expect(button("Review branch")!.closest("[hidden]")).toBeNull()
    })
  } finally {
    sessions.summaries = []
  }
})

test("the sidebar marks only Sessions with a fork fact and archives child rows independently", async () => {
  const parent = { ...summary("archive-parent"), title: "Review changes" }
  const fork = { ...summary("archive-fork"), title: parent.title }
  const worker = { branchId: "worker", parentBranchId: "main", branchPoint: 1, head: 2, state: "open" }
  const branches = [{ branchId: "main", head: 2, state: "open" },
    { ...worker, purpose: "Check parser" }, { ...worker, branchId: "docs", purpose: "Review docs" }]
  sessions.summaries = [parent, fork]
  vi.spyOn(sessions, "refresh").mockResolvedValue()
  vi.spyOn(connection, "supports").mockImplementation(method => ["session.branches", "session.history.display.tail"].includes(method))
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    switch (method) {
      case "session.branches": return read(params.sessionId === parent.sessionId
        ? { defaultBranchId: "worker", branches } : { defaultBranchId: "main", branches: [] })
      case "session.history.display": return read({ through: 2, nextAfter: 2, done: true, items: params.sessionId === fork.sessionId
        ? [{ id: "fork-fact", sequence: 2, create_at: 1, type: "session", name: "forked", data: {} }] : [] })
      case "session.summaries": return read([parent, fork].map(row => ({ ...row, titleSource: "manual" })))
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  const button = (host: HTMLElement, name: string) => host.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
  try {
    await withSettings("/chat/new", async (host) => {
      const titles = [...host.querySelectorAll(`button[aria-label="${parent.title}"]`)]
      expect(titles).toHaveLength(2)
      expect(titles.map(title => title.getAttribute("aria-description"))).toEqual([null, "Forked session"])
      expect(titles[0]!.closest("li")!.parentElement).toBe(titles[1]!.closest("li")!.parentElement)
      expect(button(host, "Root branch")).not.toBeNull()
      expect(button(host, "Actions for Root branch")).toBeNull()
      await act(async () => button(host, "Actions for Check parser")!.click())
      const items = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
      expect(items.map(item => item.textContent)).toEqual(["Archive"])
      call.mockClear()
      await act(async () => items[0]!.click())
      expect(call).not.toHaveBeenCalled()
      expect(button(host, "Check parser")).toBeNull()
      expect(button(host, "Review docs")).not.toBeNull()
      expect(button(host, "Root branch")).not.toBeNull()
      expect(location.pathname).toBe("/chat/new")
      await press(host, "Archived sessions")
      await act(async () => button(host, "Restore branch Check parser")!.click())
      expect(button(host, "Restore branch Check parser")).toBeNull()
      await act(async () => { history.pushState(null, "", "/chat/new"); window.dispatchEvent(new PopStateEvent("popstate")) })
      expect(button(host, "Check parser")).not.toBeNull()
    })
  } finally {
    useArchiveStore().restoreBranch(parent.sessionId, worker.branchId)
    sessions.summaries = []
  }
})

test("a new session is created on send and a lost first message reply can be retried", async () => {
  const create = vi.spyOn(sessions, "create").mockResolvedValue("created")
  vi.spyOn(chat, "open").mockImplementation(() => {})
  const submit = vi.spyOn(chat, "submit").mockRejectedValueOnce(new Error("Reply lost")).mockResolvedValue("input")
  await withSettings("/chat/new?cwd=%2Fwork%2Fproject", async (host) => {
    const draft = host.querySelector("textarea")!
    const send = host.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
    expect(send.disabled).toBe(true)
    await act(async () => {
      draft.dispatchEvent(new Event("compositionstart", { bubbles: true }))
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(draft, "检查构建失败")
      draft.dispatchEvent(new Event("input", { bubbles: true }))
      draft.dispatchEvent(new Event("compositionend", { bubbles: true }))
    })
    expect(create).not.toHaveBeenCalled()
    await act(async () => { draft.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })) })
    expect(location.pathname).toBe("/chat/new")
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("Reply lost")
    expect(draft.value).toBe("检查构建失败")
    await act(async () => send.click())
    expect(location.pathname).toBe("/chat/created")
    expect(create.mock.calls).toEqual([["/work/project", undefined]])
    expect(submit.mock.calls).toHaveLength(2)
    expect(submit.mock.calls[0]).toEqual(["created", "main", "检查构建失败", undefined, "queue", expect.any(String)])
    expect(submit.mock.calls[1]).toEqual(submit.mock.calls[0])
  })
})

test("choosing a custom workspace updates the first send without submitting the draft", async () => {
  const create = vi.spyOn(sessions, "create").mockResolvedValue("created")
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "submit").mockResolvedValue("input")
  const enter = (input: HTMLElement) => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))
  await withSettings("/chat/new?cwd=%2Fwork%2Fproject", async (host) => {
    const draft = host.querySelector("textarea")!
    const picker = host.querySelector<HTMLButtonElement>('button[aria-label="Workspace: /work/project"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(draft, "Build it")
      draft.dispatchEvent(new Event("input", { bubbles: true }))
      picker.click()
    })
    const search = document.querySelector<HTMLInputElement>('input[aria-label="Search projects or enter an absolute path"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "/tmp/another-project")
      search.dispatchEvent(new Event("input", { bubbles: true }))
    })
    await act(async () => enter(search))
    expect(picker.getAttribute("aria-label")).toBe("Workspace: /tmp/another-project")
    expect(draft.value).toBe("Build it")
    expect(create).not.toHaveBeenCalled()
    await act(async () => enter(draft))
    expect(create.mock.calls).toEqual([["/tmp/another-project", undefined]])
  })
})

test("dropping external files in the new session drafts an attachment-only first message", async () => {
  const create = vi.spyOn(sessions, "create").mockResolvedValue("created")
  vi.spyOn(chat, "open").mockImplementation(() => {})
  const submit = vi.spyOn(chat, "submit").mockRejectedValueOnce(new Error("Reply lost")).mockResolvedValue("input")
  const notes = new File(["notes"], "notes.txt", { type: "text/plain" })
  const image = new File(["image"], "photo.png", { type: "image/png" })
  await withSettings("/chat/new?cwd=%2Fwork%2Fproject", async (host) => {
    const draft = host.querySelector("textarea")!
    const send = host.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
    const drop = new Event("drop", { bubbles: true, cancelable: true })
    Object.defineProperty(drop, "dataTransfer", { value: { types: ["Files"], files: [notes, image] } })
    await act(async () => { draft.dispatchEvent(drop) })
    expect(drop.defaultPrevented).toBe(true)
    expect(create).not.toHaveBeenCalled()
    expect(draft.value).toBe("")
    expect(host.querySelector('button[aria-label="Remove notes.txt"]')).not.toBeNull()
    expect(host.querySelector('button[aria-label="Remove photo.png"]')).not.toBeNull()
    expect(send.disabled).toBe(false)
    await act(async () => send.click())
    expect(host.querySelector('button[aria-label="Remove notes.txt"]')).not.toBeNull()
    await act(async () => send.click())
    expect(create).toHaveBeenCalledTimes(1)
    expect(submit).toHaveBeenCalledWith("created", "main", "", {
      files: [notes], images: [image], pastes: [], onProgress: expect.any(Function),
    }, "queue", expect.any(String))
    expect(submit.mock.calls[1]).toEqual(submit.mock.calls[0])
    expect(location.pathname).toBe("/chat/created")
  })
})

test("only the original create form may open the session when its reply arrives", async () => {
  const path = "/chat/new?cwd=%2Fwork"
  history.replaceState(null, "", path)
  connection.phase = "connected"
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "submit").mockResolvedValue("input")
  let created!: (id: string) => void
  const create = vi.spyOn(sessions, "create").mockImplementation(() => new Promise(resolve => { created = resolve }))
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const submit = async () => {
    await act(async () => {
      const draft = host.querySelector("textarea")!
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(draft, "Hello")
      draft.dispatchEvent(new Event("input", { bubbles: true }))
    })
    await act(async () => host.querySelector("form")!.requestSubmit())
  }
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
  const row = { kind: "assistant", key: "result", text: "Repository summary", streaming: false } as const
  chat.views[member.sessionId]!.rows = [row]
  chat.views[leader.sessionId]!.rows = [row]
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
    expect(session().querySelector(".rw-prompt-editor")).toBeNull()
    expect(session().querySelector('button[aria-label="Find in loaded messages"]')).toBeNull()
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
    await act(async () => window.dispatchEvent(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, cancelable: true })))
    expect(session().querySelector('[role="search"] input[type="search"]')).toBe(document.activeElement)
    const parent = session().querySelector<HTMLAnchorElement>('a[href="/chat/leader"]')!
    expect(parent.textContent).toBe("Parent · Leader")
    await act(async () => parent.click())
    expect(session().querySelector(".rw-prompt-editor")).not.toBeNull()
    expect(session().querySelector('button[aria-label="Find in loaded messages"]')).toBeNull()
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

test("a direct untitled member link uses its latest active task title until a session title exists", async () => {
  const leader = { ...summary("task-leader"), title: "Repository review" }
  const member = { ...summary("untitled-member", "internal"), parentSessionId: leader.sessionId }
  sessions.summaries = [leader, member]
  chat.views[member.sessionId] = readySession(member.sessionId)
  vi.spyOn(sessions, "refresh").mockResolvedValue()
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  vi.spyOn(connection, "supports").mockImplementation(method => method === "session.branches")
  const task = (title: string, at: number, memberId = member.sessionId) => ({
    eventId: `task-${at}`, startedAt: at, request: { title, prompt: "Full task instructions" },
    delivery: { status: "ok", session_id: memberId, agent_id: "reviewer" },
  })
  vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    expect(params.sessionId).toBe(leader.sessionId)
    switch (method) {
      case "session.branches": return read({ branches: [{ branchId: "main", parentBranchId: null, branchPoint: 0, head: 24, state: "open" }] })
      case "session.collaboration.pending": return read({ through: 24, next: null, requests: [
        task("Review imports", 2), task("Inspect dependency boundaries", 6), task("Other member", 12, "other"),
      ] })
      case "session.collaboration.finished": return read({ requests: [{ start: task("Finished review", 1), endedAt: 22, result: { status: "completed", text: "Done" } }] })
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  try {
    await withSettings(`/chat/${member.sessionId}`, async host => {
      expect(host.querySelector("h1")?.textContent).toBe("Inspect dependency boundaries")
      expect(host.querySelector(".rw-sidebar")?.textContent).not.toContain("Inspect dependency boundaries")
      expect(host.querySelector(".rw-session")?.textContent).toContain("Read-only")
      await act(async () => { sessions.summaries = [leader, { ...member, title: "Saved conversation title" }] })
      expect(host.querySelector("h1")?.textContent).toBe("Saved conversation title")
    })
  } finally {
    delete chat.views[member.sessionId]
    sessions.summaries = []
  }
})

test("live work has its own chips, then settles into history while reminders stay separate", async () => {
  const id = "task-overview"
  const session = readySession(id)
  session.methods = ["session.exec.pending", "session.exec.finished", "session.collaboration.pending", "session.collaboration.finished"]
  chat.views[id] = session
  sessions.summaries = [{ ...summary(id), title: "Task overview" }]
  vi.spyOn(sessions, "refresh").mockResolvedValue()
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  vi.spyOn(connection, "supports").mockImplementation(method => method === "schedule.list")
  const reminder = { id: "report", name: "Send report", enabled: true, prompt: "Send status", schedule: { every_minutes: 30 },
    target: { kind: "session", session_id: id, branch_id: "worker", input_mode: "queue" }, revision: 1, created_by: "user" }
  const command = { taskId: "command-456", startedAt: 12, description: "npm test", title: "Check imports" }
  let settled = false
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    switch (method) {
      case "session.branches": return read({ branches: [{ branchId: "main", head: 11, state: "open" },
        { branchId: "worker", branchPoint: 2, parentBranchId: "main", head: 23, state: "open", purpose: "Review branch" }] })
      case "session.collaboration.pending": return read({ through: 11, next: null, requests: params.branchId === "main" ? [{
        eventId: "request-123", startedAt: 3, delivery: null, request: { prompt: "Inspect the cache", title: "Review cache" },
      }] : [] })
      case "session.collaboration.finished": return read({ requests: [] })
      case "session.exec.pending": return read({ through: params.branchId === "main" ? 11 : 23, next: null,
        tasks: settled || params.branchId === "main" ? [] : [command] })
      case "session.exec.finished": return read({ tasks: !settled || params.branchId === "main" ? [] : [{
        start: command, endedAt: 20,
        end: { status: "failed", result: { content: "Import check failed" } },
      }] })
      case "schedule.list": return read({ jobs: [reminder,
        { ...reminder, id: "paused", name: "Paused report", enabled: false },
        { ...reminder, id: "unrelated", name: "Reminder elsewhere", target: { ...reminder.target, session_id: "other" } },
        { ...reminder, id: "launch", name: "Launch work", target: { kind: "launch", cwd: "/work", max_run_minutes: 5 } },
      ] })
      default: throw new Error(`Unexpected request: ${method}`)
    }
  })
  try {
    await withSettings(`/chat/${id}`, async host => {
      const panel = (label: string) => document.querySelector<HTMLElement>(`[role="dialog"][aria-label="${label}"]`)
      const waitForInventory = (reads: number) => act(async () => {
        await vi.waitFor(() => expect(call.mock.calls.filter(([method]) => method === "session.exec.finished")).toHaveLength(reads))
      })
      await waitForInventory(2)
      const dock = host.querySelector<HTMLElement>(".rw-composer-chips")!
      expect(dock.textContent).toBe("Subagents1Background tasks1Scheduled reminders1")
      await press(host, "Delegation history")
      expect(panel("Delegation history")?.textContent).toContain("No recent delegations.")
      await press(host, "Delegation history")
      await press(dock, "Background tasks1")
      const task = [...panel("Background tasks")!.querySelectorAll("button")].find(button => button.textContent === "Check importsReview branchRunning")
      expect(task).toBeDefined()
      await act(async () => task!.click())
      expect(panel("Background tasks")?.textContent).toContain("npm test")
      settled = true
      await act(async () => { chat.views[id] = { ...session, delegationRevision: 1 } })
      await waitForInventory(4)
      expect(dock.textContent).toBe("Subagents1Scheduled reminders1")
      expect(panel("Delegation history")?.textContent).toContain("Import check failed")
      await press(panel("Delegation history")!, "Back")
      expect(panel("Delegation history")?.textContent).not.toMatch(/Review cache|Send report/)
      await press(host, "Delegation history")
      await press(dock, "Scheduled reminders1")
      const reminders = panel("Scheduled reminders")!
      expect(reminders.textContent).toContain("Send report")
      expect(reminders.textContent).not.toMatch(/Paused report|Reminder elsewhere|Launch work/)
      await act(async () => [...reminders.querySelectorAll("button")].find(button => button.textContent?.includes("Send report"))!.click())
      expect(location.pathname).toBe("/settings/scheduled/report")
    })
  } finally {
    delete chat.views[id]
    sessions.summaries = []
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
  const workerHistory = deferred()
  let branchReads = 0
  vi.spyOn(connection.client, "call").mockImplementation(async (method, { branchId, through }, read) => {
    switch (method) {
      case "session.attach": return read({ model: summary(id).model })
      case "session.methods": return read({ methods: ["session.input.pending", "session.question.pending", "session.turn.get"].map(name => ({ name })) })
      case "session.branches": return read(await (++branchReads === 1 ? initial.promise : retry.promise))
      case "session.history": return read(branchId === "worker" ? await workerHistory.promise : { events: [], through: 0, nextAfter: 0, done: true })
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
  const activeLine = () => slot().querySelector(":scope > div:not([hidden])")!
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    expect(slot().querySelector(':scope > [role="status"]')?.textContent).toBe("Loading conversation…")
    await act(async () => initial.reject(new Error("Branch directory unavailable")))
    expect(slot().querySelector('[role="alert"]')?.textContent).toBe("Branch directory unavailable")
    await act(async () => slot().querySelector("button")!.click())
    expect(branchReads).toBe(2)
    expect(slot().querySelector("button")?.textContent?.trim()).toBe("Retrying line…")
    expect(slot().querySelector("button")?.disabled).toBe(true)
    await act(async () => retry.resolve({ defaultBranchId: "main", branches: [worker] }))
    expect(activeLine().querySelector(':scope > [role="status"]')?.textContent).toBe("Loading conversation…")
    expect(activeLine().querySelector('.rw-dock [role="status"]')).toBeNull()
    await act(async () => workerHistory.resolve({ events: [], through: 0, nextAfter: 0, done: true }))
    await act(async () => new Promise(requestAnimationFrame))
    expect(slot().textContent).not.toContain("Loading conversation…")
    expect(slot().querySelector('[role="alert"]')).toBeNull()
    expect(slot().querySelector(":scope > div:not([hidden]) .rw-prompt-editor")?.getAttribute("contenteditable")).toBe("true")
    expect(location.pathname + location.search).toBe(path)

    const branch = () => host.querySelector('button[aria-current="page"].rw-directory-member')
    expect(branch()?.textContent).toBe("Untitled branch")
    const state = { method: "session.state", sessionId: id, branchId: worker.branchId, stopping: false } as const
    vi.useFakeTimers()
    try {
      const reportRunning = (running: boolean) => act(async () => {
        chat.receive({ ...state, running })
        await vi.runOnlyPendingTimersAsync()
      })
      await reportRunning(true)
      expect(branch()?.getAttribute("aria-description")).toBe("Running")
      expect(branch()?.textContent).toBe("Untitled branch")
      await reportRunning(false)
      expect(branch()?.getAttribute("aria-description")).toBeNull()
      expect(branch()?.textContent).toBe("Untitled branch")
    } finally {
      vi.useRealTimers()
    }
  } finally {
    await act(async () => root.unmount())
    host.remove()
    delete chat.views[id]
    sessions.summaries = []
    vi.restoreAllMocks()
  }
})

test("only the original Fork confirmation may open the new session when its reply arrives", async () => {
  const view = readySession("fork-origin")
  const origin = `/chat/${view.sessionId}`
  history.replaceState(null, "", origin)
  connection.phase = "connected"
  sessions.summaries = [summary(view.sessionId)]
  chat.views[view.sessionId] = view
  vi.spyOn(connection, "supports").mockImplementation(method => method === "session.fork")
  vi.spyOn(chat, "open").mockImplementation(() => {})
  vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
  const refresh = vi.spyOn(sessions, "refresh").mockResolvedValue()
  let finish!: (id: string) => void
  vi.spyOn(chat, "fork").mockImplementation(() => new Promise(resolve => { finish = resolve }))
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const navigate = (path: string) => act(async () => {
    history.pushState(null, "", path)
    window.dispatchEvent(new PopStateEvent("popstate"))
  })
  const fork = async () => {
    const field = host.querySelector<HTMLElement>(".rw-prompt-editor")!
    await act(async () => replacePrompt(field, "/fork"))
    await act(async () => field.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: "Enter" })))
    await act(async () => document.querySelector<HTMLFormElement>("[role=dialog] form")!.requestSubmit())
  }
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    await fork()
    await navigate("/chat/other")
    await navigate(origin)
    await act(async () => finish("background-fork"))
    expect(location.pathname).toBe(origin)
    expect(refresh).toHaveBeenCalledTimes(1)
    await fork()
    await act(async () => finish("foreground-fork"))
    expect(location.pathname).toBe("/chat/foreground-fork")
  } finally {
    await act(async () => root.unmount())
    host.remove()
    delete chat.views[view.sessionId]
    sessions.summaries = []
    vi.restoreAllMocks()
  }
})

function replacePrompt(field: HTMLElement, text: string) {
  field.focus()
  const mac = /Mac|iP(hone|[ao]d)/.test(navigator.platform)
  field.dispatchEvent(new KeyboardEvent("keydown", { key: "a", ctrlKey: !mac, metaKey: mac, bubbles: true, cancelable: true }))
  pastePrompt(field, text)
}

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
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const type = (field: HTMLElement, value: string) => act(async () => {
    if (field instanceof HTMLInputElement) {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, value)
      field.dispatchEvent(new Event("input", { bubbles: true }))
    } else replacePrompt(field, value)
  })
  const key = async (key: string) => {
    const init = { bubbles: true, cancelable: true, key, code: key }
    await act(async () => document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", init)))
    await act(async () => document.activeElement!.dispatchEvent(new KeyboardEvent("keyup", init)))
    await act(async () => new Promise(requestAnimationFrame))
  }
  const dialog = () => document.querySelector<HTMLElement>("[role=dialog]")
  const waitForDialog = () => vi.waitFor(async () => {
    await act(async () => new Promise(requestAnimationFrame))
    expect(dialog()).not.toBeNull()
  })
  const selected = () => host.querySelector("[role=option][aria-selected=true] code")?.textContent
  const preset = (name: string) => [...dialog()!.querySelectorAll("button")].find(button => button.textContent?.startsWith(name))!
  try {
    await act(async () => root.render(createElement(WorkspaceApp)))
    const field = host.querySelector<HTMLElement>(".rw-prompt-editor")!
    await act(async () => field.focus())
    await type(field, "/")
    await key("ArrowDown")
    expect(selected()).toBe("/models")
    await key("Enter")
    await waitForDialog()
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
    expect(promptText(field)).toBe("/per")
    expect(selected()).toBe("/permissions")
    expect(document.activeElement).toBe(field)
    await key("Enter")
    await waitForDialog()
    await act(async () => { preset("Full access").focus(); preset("Full access").click() })
    expect(document.activeElement?.textContent).toBe("Cancel")
    await key("Escape")
    expect(preset("Full access").getAttribute("aria-pressed")).toBe("false")
    expect(document.activeElement).toBe(preset("Full access"))
    await key("Escape")
    expect(dialog()).toBeNull()
    expect(document.activeElement).toBe(field)
    expect(promptText(field)).toBe("/per")
    expect(selected()).toBe("/permissions")
    expect(setPermission).not.toHaveBeenCalled()
    await key("Escape")
    expect(promptText(field)).toBe("/")
    expect(selected()).toBe("/new")
    await key("Escape")
    expect(promptText(field)).toBe("/")
    expect(selected()).toBeUndefined()

    await type(field, "Draft")
    await type(field, "/fo")
    await key("Enter")
    expect(dialog()!.textContent).toContain("Fork session")
    await key("Escape")
    expect(dialog()).toBeNull()
    expect(document.activeElement).toBe(field)
    expect(selected()).toBe("/fork")
    expect(promptText(field)).toBe("/fo")
    expect(fork).not.toHaveBeenCalled()
    expect(submit).not.toHaveBeenCalled()

    await type(field, "/per")
    await key("Enter")
    await waitForDialog()
    await act(async () => preset("Workspace write").click())
    expect(promptText(field)).toBe("")
    expect(selected()).toBeUndefined()

    await act(async () => field.focus())
    await type(field, "/unknown draft")
    await key("Escape")
    expect(promptText(field)).toBe("/unknown draft")
    await key("Enter")
    expect(submit).toHaveBeenCalledWith(view.sessionId, "main", "/unknown draft", expect.anything(), "queue")
  } finally {
    await act(async () => root.unmount())
    delete chat.views[view.sessionId]
    sessions.summaries = []
    host.remove()
    vi.restoreAllMocks()
  }
})
