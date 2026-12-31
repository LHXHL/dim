import { effect, stop } from "@vue/reactivity"
import { act, createElement } from "react"
import { createRoot, type Root } from "react-dom/client"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.hoisted(() => {
  if (typeof window !== "undefined" && typeof window.matchMedia !== "function") {
    Object.defineProperty(window, "matchMedia", {
      writable: true,
      value: (query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addEventListener() {},
        removeEventListener() {},
        addListener() {},
        removeListener() {},
        dispatchEvent: () => false,
      }),
    })
  }
  if (typeof globalThis.CSS === "undefined") {
    Object.defineProperty(globalThis, "CSS", {
      writable: true,
      value: { escape: (value: string) => value },
    })
  }
  if (!Range.prototype.getClientRects) Object.assign(Range.prototype, {
    getClientRects: () => [], getBoundingClientRect: () => new DOMRect(),
  })
  if (typeof globalThis.ResizeObserver === "undefined") {
    globalThis.ResizeObserver = class ResizeObserver {
      constructor(private readonly callback: ResizeObserverCallback) {}
      observe(target: Element) {
        const height = target.classList?.contains("rw-timeline-row") ? 40 : 600
        this.callback([{
          target,
          contentRect: { x: 0, y: 0, width: 800, height, top: 0, right: 800, bottom: height, left: 0, toJSON() { return {} } },
          borderBoxSize: [{ inlineSize: 800, blockSize: height }],
          contentBoxSize: [{ inlineSize: 800, blockSize: height }],
          devicePixelContentBoxSize: [{ inlineSize: 800, blockSize: height }],
        }], this)
      }
      unobserve() {}
      disconnect() {}
    }
  }
  if (typeof globalThis.IntersectionObserver === "undefined") {
    globalThis.IntersectionObserver = class IntersectionObserver {
      readonly root = null
      readonly rootMargin = ""
      readonly thresholds = []
      observe() {}
      unobserve() {}
      disconnect() {}
      takeRecords() { return [] }
    }
  }
})

import type { LineView } from "../lines"
import { RpcError } from "../rpc/client"
import { readHello } from "../rpc/read"
import { BRANCH_CREATE_KEY_FEATURE, BRANCH_CREATE_TITLE_FEATURE, ROOT_BRANCH_ID, type SessionSummary } from "../rpc/protocol"
import type { SessionView } from "../stores/chat"
import { Composer } from "./composer"
import { readDelegationInventory } from "./delegations"
import { chat, connection, sessions } from "./stores"
import { Timeline } from "./timeline"
import { SessionPane, WorkspaceApp } from "./workspace"

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

function setInputValue(element: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set
  setter?.call(element, value)
  element.dispatchEvent(new Event("input", { bubbles: true }))
  element.dispatchEvent(new Event("change", { bubbles: true }))
}

function makeHello(features: string[]) {
  return {
    instanceId: "test-daemon",
    serverVersion: "0.0.0-test",
    protocolVersion: 4,
    features,
  }
}

function deferred<T = void>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((yes, no) => {
    resolve = yes
    reject = no
  })
  return { promise, resolve, reject }
}

function waitForState(check: () => boolean): Promise<void> {
  if (check()) return Promise.resolve()
  return new Promise((resolve) => {
    const runner = effect(() => {
      if (!check()) return
      stop(runner)
      resolve()
    })
  })
}

async function waitForDom(rootNode: Node, check: () => boolean): Promise<void> {
  await act(async () => {})
  if (check()) return
  await new Promise<void>((resolve) => {
    const observer = new MutationObserver(() => {
      if (!check()) return
      observer.disconnect()
      resolve()
    })
    observer.observe(rootNode, { childList: true, subtree: true, characterData: true, attributes: true })
    if (check()) {
      observer.disconnect()
      resolve()
    }
  })
  await act(async () => {})
}

async function waitForElement<T extends Element = HTMLElement>(selector: string): Promise<T> {
  await waitForDom(document.body, () => document.querySelector(selector) !== null)
  return document.querySelector(selector) as T
}

async function waitForElementByText(text: string): Promise<HTMLButtonElement> {
  await waitForDom(document.body, () => [...document.querySelectorAll("button")].some(button => button.textContent?.includes(text) === true))
  return [...document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent?.includes(text) === true)!
}

describe("workspace UI", () => {
  let container: HTMLDivElement
  let root: Root

  beforeEach(() => {
    container = document.createElement("div")
    document.body.appendChild(container)
    root = createRoot(container)
    window.history.replaceState(null, "", "/")
    connection.phase = "connected"
    connection.hello = makeHello([
      "session.branch_create",
      BRANCH_CREATE_TITLE_FEATURE,
      BRANCH_CREATE_KEY_FEATURE,
      "session.fork",
      "session.branches",
      "session.branch.get",
      "session.history.latestTurn",
      "session.methods",
      "schedule.list",
    ])
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const height = this.classList?.contains("rw-timeline-row") ? 40 : 600
      return { x: 0, y: 0, width: 800, height, top: 0, right: 800, bottom: height, left: 0, toJSON() { return {} } }
    })
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.classList?.contains("rw-timeline-row") ? 40 : 600
    })
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.classList?.contains("rw-timeline-row") ? 40 : 600
    })
  })

  afterEach(async () => {
    vi.useRealTimers()
    await act(async () => {
      root.unmount()
    })
    container.remove()
    connection.hello = undefined
    connection.phase = "connecting"
    chat.forget("s-1")
    sessions.summaries = []
    sessions.byId.clear()
    sessions.loaded = false
    sessions.error = ""
    vi.restoreAllMocks()
  })

  async function render(node: React.ReactNode) {
    await act(async () => {
      root.render(node)
    })
  }

  it("reloads Home Skills from the palette or submit button without creating a session", async () => {
    connection.hello = makeHello(["skills.catalog", "skills.refresh"])
    window.history.replaceState(null, "", "/chat/new?cwd=/repo")
    const create = vi.spyOn(sessions, "create")
    const submit = vi.spyOn(chat, "submit")
    const initial = deferred()
    const refreshed: unknown[] = []
    vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
      if (method === "skills.refresh") {
        refreshed.push(params.cwd)
        return read({})
      }
      if (method === "skills.catalog") {
        const name = `review-${refreshed.length}`
        if (name === "review-0") await initial.promise
        const skill = { name, description: "Review", enabled: true, id: name, allowedTools: [], filePath: "/repo/SKILL.md" }
        return read({ version: 1, issues: [], entries: [skill, { ...skill, name: "off", enabled: false },
          { ...skill, name: "hidden", userInvocable: false }, { ...skill, name: "shadowed", shadowedBy: name }] })
      }
      throw new Error(`Unexpected RPC: ${method}`)
    })
    await render(createElement(WorkspaceApp))
    const field = container.querySelector<HTMLTextAreaElement>(".rw-home-composer textarea")!
    const type = (text: string) => act(async () => { field.focus(); setInputValue(field, text) })
    const press = (key: string) => act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })) })
    const send = () => act(async () => { field.form!.querySelector<HTMLButtonElement>('button[type="submit"]')!.click() })
    const choices = () => [...container.querySelectorAll(".rw-command-palette code")].map(item => item.textContent)
    await type("/rel")
    expect(choices()[0]).toBe("/reload-skills")
    await act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true })) })
    expect(refreshed).toEqual([])
    await press("Tab")
    expect(field.value).toBe("/reload-skills")
    await press("Enter")
    expect(field.value).toBe("")
    await act(async () => { initial.resolve() })
    await type("/skill:")
    expect(choices()).toEqual(["/skill:review-1"])
    await type("/RELOAD-SKILLS")
    await send()
    await type("/skill:")
    expect(choices()).toEqual(["/skill:review-2"])
    await act(async () => { connection.hello = makeHello(["skills.catalog"]) })
    await type("/reload-skills")
    expect(choices()).toEqual([])
    await send()
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("This command is unavailable here.")
    expect(refreshed).toEqual(["/repo", "/repo"])
    expect(create).not.toHaveBeenCalled()
    expect(submit).not.toHaveBeenCalled()
    expect(location.pathname).toBe("/chat/new")
  })

  it("refreshes the current workspace and offers only invocable Skills on the selected branch", async () => {
    connection.hello = makeHello(["session.skills", "skills.refresh", "schedule.list"])
    sessions.byId.set("s-1", { sessionId: "s-1", cwd: "/repo", createdAt: 1, updatedAt: 1, running: false, sequence: 0,
      title: "Session", titleSource: "manual", titleRevision: 1, model: { providerId: "p", modelId: "m" } })
    const line = { status: "ready" as const, rows: [], model: undefined, running: false, stopping: false, retry: undefined,
      queued: [], error: "", lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: undefined }
    const session: SessionView = { ...line, sessionId: "s-1", defaultBranchId: ROOT_BRANCH_ID, sessionRunning: false,
      approvals: [], questions: [], methods: [], delegationRevision: 0, permission: undefined, permissionVersion: undefined,
      toolMode: undefined, environments: undefined, goal: undefined, lines: [], branches: { child: line } }
    const scheduled = vi.fn()
    const submit = vi.spyOn(chat, "submit")
    const calls: unknown[] = []
    let name = "old"
    vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
      calls.push([method, params])
      if (method === "skills.refresh") { name = "new"; return read({}) }
      if (method === "session.skills") return read({ skills: [{ name, description: "Review" }, { name: "hidden", description: "", userInvocable: false }] })
      throw new Error(`Unexpected RPC: ${method}`)
    })
    await render(createElement(Composer, { session, connected: true, branchId: "child", actions: { newSession: vi.fn(), scheduled, settings: vi.fn() } }))
    const field = container.querySelector<HTMLElement>('[contenteditable="true"]')!
    const type = (text: string) => act(async () => { field.focus(); field.querySelector("p")!.textContent = text })
    const enter = () => act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode: 13, bubbles: true, cancelable: true })) })
    await type("/rel")
    expect(container.querySelector(".rw-command-palette code")?.textContent).toBe("/reload-skills")
    await enter()
    await type("/skill:")
    expect([...container.querySelectorAll(".rw-command-palette code")].map(item => item.textContent)).toEqual(["/skill:new"])
    expect(calls).toContainEqual(["skills.refresh", { cwd: "/repo" }])
    expect(calls.at(-1)).toEqual(["session.skills", { sessionId: "s-1", branchId: "child" }])
    await type("/schedule ")
    await enter()
    expect(scheduled).toHaveBeenCalledOnce()
    expect(submit).not.toHaveBeenCalled()
  })

  it("dispatches an exact /compact on Enter and allows a focus after Tab", async () => {
    connection.hello = makeHello(["session.context.compact"])
    const compact = vi.spyOn(chat, "compact").mockResolvedValue({ status: "completed" })
    const line = { status: "ready" as const, rows: [], model: undefined, running: false, stopping: false, retry: undefined,
      queued: [], error: "", lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: undefined }
    const session: SessionView = { ...line, sessionId: "s-1", defaultBranchId: ROOT_BRANCH_ID, sessionRunning: false,
      approvals: [], questions: [], methods: ["session.context.compact"], delegationRevision: 0, permission: undefined, permissionVersion: undefined,
      toolMode: undefined, environments: undefined, goal: undefined, lines: [], branches: { [ROOT_BRANCH_ID]: line } }
    await render(createElement(Composer, { session, connected: true, branchId: ROOT_BRANCH_ID, actions: { newSession: vi.fn(), scheduled: vi.fn(), settings: vi.fn() } }))
    const field = container.querySelector<HTMLElement>('[contenteditable="true"]')!
    const type = (text: string) => act(async () => { field.focus(); field.querySelector("p")!.textContent = text })
    const press = (key: string) => act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key, keyCode: key === "Enter" ? 13 : 9, bubbles: true, cancelable: true })) })
    await type("/compact")
    await waitForDom(container, () => container.querySelector(".rw-command-palette code")?.textContent === "/compact")
    await press("Enter")
    expect(compact).toHaveBeenCalledWith("s-1", ROOT_BRANCH_ID, undefined)
    await type("/compact")
    await press("Tab")
    expect(field.textContent).toBe("/compact ")
    await type("/compact API changes")
    await press("Enter")
    expect(compact).toHaveBeenCalledTimes(2)
    expect(compact).toHaveBeenLastCalledWith("s-1", ROOT_BRANCH_ID, "API changes")
  })

  it("completes /effort with a trailing space and lets Escape disarm Home slash commands", async () => {
    connection.hello = makeHello(["provider.models.query", "session.model.update"])
    window.history.replaceState(null, "", "/chat/new?cwd=/repo")
    const create = vi.spyOn(sessions, "create").mockResolvedValue("s-created")
    const submit = vi.spyOn(chat, "submit").mockResolvedValue("in-1")
    const calls: Array<[string, Record<string, unknown>]> = []
    vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
      calls.push([method, params])
      if (method === "provider.models.query") {
        const reply = {
          models: [{
            providerId: "p", providerName: "P", disabled: false,
            model: { id: "m", name: "M", capabilities: { reasoning: true }, metadata: { reasoning: { supported: true, effortOptions: ["low", "high"] } } },
          }],
          next: null,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.model.preview") return { model: { providerId: "p", modelId: "m" } }
      if (method === "session.model.update") return read ? read({ model: { providerId: "p", modelId: "m", reasoningEffort: "low" } }) : {}
      return {}
    })
    await render(createElement(WorkspaceApp))
    const homeField = container.querySelector<HTMLTextAreaElement>(".rw-home-composer textarea")!
    const homeType = (text: string) => act(async () => { homeField.focus(); setInputValue(homeField, text) })
    const homePress = (key: string) => act(async () => { homeField.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })) })
    await homeType("/settings")
    expect(container.querySelector(".rw-command-palette code")?.textContent).toBe("/settings")
    await homePress("Escape")
    expect(homeField.value).toBe("/")
    expect(container.querySelector(".rw-command-palette")).not.toBeNull()
    await homePress("Escape")
    expect(container.querySelector(".rw-command-palette")).toBeNull()
    await homeType("/settings")
    await homePress("Enter")
    expect(location.pathname).not.toBe("/settings")
    expect(create).toHaveBeenCalledOnce()
    expect(submit).toHaveBeenCalledWith("s-created", ROOT_BRANCH_ID, "/settings", undefined, "queue", expect.any(String))

    submit.mockClear()
    const line = { status: "ready" as const, rows: [], model: { providerId: "p", modelId: "m" }, running: false, stopping: false, retry: undefined,
      queued: [], error: "", lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: undefined }
    const session: SessionView = { ...line, sessionId: "s-1", defaultBranchId: ROOT_BRANCH_ID, sessionRunning: false,
      approvals: [], questions: [], methods: [], delegationRevision: 0, permission: undefined, permissionVersion: undefined,
      toolMode: undefined, environments: undefined, goal: undefined, lines: [], branches: { [ROOT_BRANCH_ID]: line } }
    await render(createElement(Composer, { session, connected: true, branchId: ROOT_BRANCH_ID, actions: { newSession: vi.fn(), scheduled: vi.fn(), settings: vi.fn() } }))
    const field = container.querySelector<HTMLElement>('[contenteditable="true"]')!
    const type = (text: string) => act(async () => { field.focus(); field.querySelector("p")!.textContent = text })
    const press = (key: string) => act(async () => { field.dispatchEvent(new KeyboardEvent("keydown", { key, keyCode: key === "Enter" ? 13 : key === "Tab" ? 9 : 0, bubbles: true, cancelable: true })) })
    await type("/eff")
    await waitForDom(container, () => container.querySelector(".rw-command-palette code")?.textContent === "/effort")
    await press("Enter")
    expect(field.textContent).toBe("/effort ")
    await type("/eff")
    await press("Tab")
    expect(field.textContent).toBe("/effort ")
    await type("/effort low")
    await press("Enter")
    expect(calls).toContainEqual(["session.model.update", { sessionId: "s-1", branchId: ROOT_BRANCH_ID, modelPreferences: { reasoningEffort: "low" } }])
    expect(submit).not.toHaveBeenCalled()
  })

  it("explains a fixed file profile in the new composer and Agent settings only without catalog switching", async () => {
    const daemonProfile = { kind: "configured", modelConfigSha256: "a".repeat(64) }
    connection.hello = readHello({ ...makeHello([]), daemonProfile })
    window.history.replaceState(null, "", "/chat/new")
    await render(createElement(WorkspaceApp))
    expect(container.querySelector(".rw-home-composer")?.textContent).toContain("fixed by --model-config")
    expect(container.querySelector(".rw-model-trigger")).toBeNull()

    await act(async () => {
      connection.hello = readHello({ ...makeHello(["provider.models.query"]), daemonProfile })
    })
    expect(container.textContent).not.toContain("--model-config")
    expect(container.querySelector(".rw-model-trigger")).not.toBeNull()

    window.history.replaceState(null, "", "/settings/agent")
    await act(async () => {
      connection.hello = readHello({ ...makeHello([]), daemonProfile })
      window.dispatchEvent(new PopStateEvent("popstate"))
    })
    expect(container.querySelector(".rw-settings")?.textContent).toContain("fixed by --model-config")
    expect(container.querySelector('[role="alert"]')).toBeNull()
    expect(container.textContent).not.toContain("Reload defaults")

    await act(async () => {
      connection.hello = readHello({ ...makeHello([]), daemonProfile: { kind: "product" } })
    })
    expect(container.textContent).not.toContain("--model-config")
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("unavailable")
  })

  it("shows active context after the first turn and warns at 90% of the compaction threshold", async () => {
    let input = 71_999
    let reads = 0
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      const line = { branchId: params.branchId, through: 0 }
      const replies: Record<string, unknown> = {
        "session.attach": { model: { providerId: "p", modelId: "m" } },
        "session.methods": { methods: ["session.input.pending", "session.question.pending", "session.turn.get", "session.context.usage"].map(name => ({ name })) },
        "session.branches": { branches: [{ branchId: ROOT_BRANCH_ID, state: "open", head: 0 }], defaultBranchId: ROOT_BRANCH_ID },
        "session.history": { events: [], through: 0, nextAfter: 0, done: true },
        "session.input.pending": { ...line, inputs: [], next: null },
        "session.question.pending": { ...line, batches: [], next: null },
        "session.turn.get": { ...line, turn: null, output: null },
        "session.context.usage": { estimatedInputTokens: input, contextWindow: 128_000, thresholdTokens: 80_000, outputTokens: 1024, baselineSource: "estimated" },
        "ui.extensions.list": { revision: 1, extensions: [], errors: [] },
        "schedule.list": { jobs: [] },
      }
      if (method === "session.context.usage") reads++
      if (!(method in replies)) throw new Error(`Unexpected RPC: ${method}`)
      return read ? read(replies[method]) : replies[method]
    })
    chat.open("s-1")
    await waitForState(() => chat.views["s-1"]?.status !== "loading")
    expect(chat.views["s-1"]?.status).toBe("ready")
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
    const pane = (active: boolean) => createElement(SessionPane, {
      id: "s-1", active, readOnly: false, sessionDirectoryError: "", connected: true,
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    })
    const meter = () => container.querySelector<HTMLElement>(".rw-composer-bar .rw-context-meter")
    const publish = () => act(async () => { await vi.advanceTimersByTimeAsync(100) })
    await render(pane(true))
    await publish()
    expect(meter()).toBeNull()
    expect(reads).toBe(0)
    chat.receive({ method: "session.event", sessionId: "s-1", branchId: ROOT_BRANCH_ID,
      event: { id: "end", sequence: 1, createAt: 1, content: { kind: "turn-end", outcome: "completed" } } })
    await publish()
    expect(meter()?.textContent).toContain("71.9K / 128K")
    expect(meter()?.textContent).not.toContain("near the compaction threshold")
    input = 71_999.5
    chat.receive({ method: "session.display", sessionId: "s-1", branchId: ROOT_BRANCH_ID,
      event: { id: "compact", sequence: 2, createAt: 2, content: { kind: "context-compacted" } } })
    await publish()
    expect(meter()?.textContent).toContain("72K / 128K · near the compaction threshold")
    expect(meter()?.dataset.warning).toBe("true")
    await render(pane(false))
    await publish()
    expect(meter()).toBeNull()
    input = 800
    await render(pane(true))
    await publish()
    expect(meter()?.textContent).toContain("800 / 128K")
    expect(meter()?.dataset.warning).toBe("false")
  })

  it("wires the real new-line modal through BranchConversation to session.branch_create with verbatim prompt and optional title", async () => {
    const rpcCalls: Array<{ method: string; params: Record<string, unknown> }> = []
    const openedBranches: string[] = []
    let failNextCreate = false
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      rpcCalls.push({ method, params })
      if (method === "session.branch_create") {
        if (failNextCreate) {
          failNextCreate = false
          throw new Error("Branch title rejected by daemon")
        }
        const reply = { branch: { branchId: `b-${rpcCalls.length}`, parentBranchId: params.parentBranchId, branchPoint: params.at, ...(params.title === undefined ? {} : { title: params.title }) } }
        return read ? read(reply) : reply
      }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      throw new Error(`Unexpected RPC: ${method}`)
    })

    const rawPrompt = "    const x = 1\n    return x\n"
    const view: SessionView = {
      sessionId: "s-1",
      status: "ready",
      error: "",
      defaultBranchId: ROOT_BRANCH_ID,
      running: false,
      stopping: false,
      sessionRunning: false,
      model: undefined,
      permission: undefined,
      permissionVersion: undefined,
      toolMode: undefined,
      environments: undefined,
      goal: undefined,
      retry: undefined,
      lastTurnEnd: 2,
      historyError: undefined,
      rows: [
        {
          kind: "user",
          key: "user-1",
          text: rawPrompt,
          at: 1000,
          sequence: 1,
          cut: 0,
          inputId: "in-1",
          settled: true,
        },
      ],
      queued: [],
      earlier: false,
      loadingEarlier: false,
      lines: [
        { id: ROOT_BRANCH_ID, parentId: null, purpose: "", rawPurpose: false, state: { kind: ROOT_BRANCH_ID }, cut: null, depth: 0 },
      ],
      branches: {},
      approvals: [],
      questions: [],
      methods: [],
      delegationRevision: 0,
    }
    chat.views["s-1"] = view
    vi.spyOn(chat, "ensureLine").mockImplementation(() => {})

    await render(createElement(SessionPane, {
      id: "s-1",
      active: true,
      readOnly: false,
      sessionDirectoryError: "",
      connected: true,
      openSession: () => {},
      openMember: () => {},
      openBranch: (branchId: string) => { openedBranches.push(branchId) },
      newSession: () => {},
      scheduled: () => {},
      openSettings: () => {},
    }))

    const branchTrigger = container.querySelector<HTMLButtonElement>('button[aria-label="Start a line from this message"]')!
    expect(branchTrigger).not.toBeNull()
    await act(async () => {
      branchTrigger.click()
    })

    const titleInput = document.body.querySelector<HTMLInputElement>('.rw-conversation-action input[type="text"]')!
    expect(titleInput).not.toBeNull()
    expect(document.body.querySelector(".rw-conversation-action label")?.textContent).toBe("Title (optional)")

    for (const invalid of ["\u2028CI", "CI\u2029", "CI\u0085", "CI\u2028tags", "🎉".repeat(121)]) {
      await act(async () => {
        setInputValue(titleInput, invalid)
      })
      expect(titleInput.getAttribute("aria-invalid")).toBe("true")
      const submitBtn = document.body.querySelector<HTMLButtonElement>('.rw-conversation-action button[type="submit"]')!
      expect(submitBtn.disabled).toBe(true)
      const form = document.body.querySelector<HTMLFormElement>(".rw-conversation-action form")!
      await act(async () => {
        form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))
      })
    }
    expect(rpcCalls.filter((call) => call.method === "session.branch_create")).toHaveLength(0)

    failNextCreate = true
    await act(async () => {
      setInputValue(titleInput, "🎉".repeat(120))
    })
    expect(titleInput.getAttribute("aria-invalid")).toBeNull()
    await act(async () => {
      document.body.querySelector<HTMLFormElement>(".rw-conversation-action form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))
    })
    expect(document.body.querySelector('.rw-conversation-action [role="alert"]')?.textContent).toBe("Branch title rejected by daemon")
    expect(rpcCalls.filter((call) => call.method === "session.branch_create")[0]!.params.title).toBe("🎉".repeat(120))

    await act(async () => {
      setInputValue(titleInput, "  CI watch  ")
    })
    await act(async () => {
      document.body.querySelector<HTMLFormElement>(".rw-conversation-action form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))
    })
    const branchCalls = rpcCalls.filter((call) => call.method === "session.branch_create")
    expect(branchCalls).toHaveLength(2)
    expect(branchCalls[1]!.params).toEqual({
      sessionId: "s-1",
      parentBranchId: ROOT_BRANCH_ID,
      at: 0,
      prompt: rawPrompt,
      title: "CI watch",
      creationKey: expect.stringMatching(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/),
    })
    expect(openedBranches).toHaveLength(1)

    await act(async () => {
      branchTrigger.click()
    })
    const reopenedTitle = document.body.querySelector<HTMLInputElement>('.rw-conversation-action input[type="text"]')!
    expect(reopenedTitle.value).toBe("")
    await act(async () => {
      setInputValue(reopenedTitle, "   ")
    })
    await act(async () => {
      document.body.querySelector<HTMLFormElement>(".rw-conversation-action form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))
    })
    const afterBlank = rpcCalls.filter((call) => call.method === "session.branch_create")
    expect(afterBlank).toHaveLength(3)
    expect("title" in afterBlank[2]!.params).toBe(false)
    expect(afterBlank[2]!.params.prompt).toBe(rawPrompt)

    await act(async () => {
      connection.hello = makeHello(["session.branch_create", "session.fork", "session.branches", "session.branch.get"])
      await Promise.resolve()
    })
    await act(async () => {
      branchTrigger.click()
    })
    expect(document.body.querySelector('.rw-conversation-action input[type="text"]')).toBeNull()
    await act(async () => {
      document.body.querySelector<HTMLFormElement>(".rw-conversation-action form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }))
    })
    const afterDowngrade = rpcCalls.filter((call) => call.method === "session.branch_create")
    expect(afterDowngrade).toHaveLength(4)
    expect("title" in afterDowngrade[3]!.params).toBe(false)
    expect("creationKey" in afterDowngrade[3]!.params).toBe(false)
    expect(afterDowngrade[3]!.params.prompt).toBe(rawPrompt)

    await act(async () => {
      connection.hello = makeHello(["session.branch_create", BRANCH_CREATE_TITLE_FEATURE, "session.fork", "session.branches", "session.branch.get"])
      await Promise.resolve()
    })
    const forkTrigger = container.querySelector<HTMLButtonElement>('button[aria-label="Fork before this message"]')!
    expect(forkTrigger).not.toBeNull()
    await act(async () => {
      forkTrigger.click()
    })
    expect(document.body.querySelector('.rw-conversation-action input[type="text"]')).toBeNull()
    expect(document.body.querySelector(".rw-conversation-action")?.textContent).toContain("Fork session")
  })

  it("guards branch title Enter during IME composition and modified Enter while still submitting plain Enter", async () => {
    const rpcCalls: Array<{ method: string; params: Record<string, unknown> }> = []
    const openedBranches: string[] = []
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      rpcCalls.push({ method, params })
      if (method === "session.branch_create") {
        const reply = { branch: { branchId: "b-ime", parentBranchId: params.parentBranchId, branchPoint: params.at, ...(params.title === undefined ? {} : { title: params.title }) } }
        return read ? read(reply) : reply
      }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      throw new Error(`Unexpected RPC: ${method}`)
    })

    const rawPrompt = "Inspect IME submit path"
    const view: SessionView = {
      sessionId: "s-1",
      status: "ready",
      error: "",
      defaultBranchId: ROOT_BRANCH_ID,
      running: false,
      stopping: false,
      sessionRunning: false,
      model: undefined,
      permission: undefined,
      permissionVersion: undefined,
      toolMode: undefined,
      environments: undefined,
      goal: undefined,
      retry: undefined,
      lastTurnEnd: 2,
      historyError: undefined,
      rows: [
        {
          kind: "user",
          key: "user-1",
          text: rawPrompt,
          at: 1000,
          sequence: 1,
          cut: 0,
          inputId: "in-1",
          settled: true,
        },
      ],
      queued: [],
      earlier: false,
      loadingEarlier: false,
      lines: [
        { id: ROOT_BRANCH_ID, parentId: null, purpose: "", rawPurpose: false, state: { kind: ROOT_BRANCH_ID }, cut: null, depth: 0 },
      ],
      branches: {},
      approvals: [],
      questions: [],
      methods: [],
      delegationRevision: 0,
    }
    chat.views["s-1"] = view
    vi.spyOn(chat, "ensureLine").mockImplementation(() => {})

    await render(createElement(SessionPane, {
      id: "s-1",
      active: true,
      readOnly: false,
      sessionDirectoryError: "",
      connected: true,
      openSession: () => {},
      openMember: () => {},
      openBranch: (branchId: string) => { openedBranches.push(branchId) },
      newSession: () => {},
      scheduled: () => {},
      openSettings: () => {},
    }))

    const branchTrigger = container.querySelector<HTMLButtonElement>('button[aria-label="Start a line from this message"]')!
    expect(branchTrigger).not.toBeNull()
    await act(async () => {
      branchTrigger.click()
    })

    const titleInput = document.body.querySelector<HTMLInputElement>('.rw-conversation-action input[type="text"]')!
    expect(titleInput).not.toBeNull()
    await act(async () => {
      setInputValue(titleInput, "  IME title  ")
    })
    const submitBtn = document.body.querySelector<HTMLButtonElement>('.rw-conversation-action button[type="submit"]')!
    expect(submitBtn.disabled).toBe(false)

    const nonEnter = new KeyboardEvent("keydown", { key: "a", bubbles: true, cancelable: true })
    await act(async () => {
      titleInput.dispatchEvent(nonEnter)
    })
    expect(nonEnter.defaultPrevented).toBe(false)

    const composingEnter = new KeyboardEvent("keydown", { key: "Enter", isComposing: true, bubbles: true, cancelable: true })
    expect(composingEnter.isComposing).toBe(true)
    await act(async () => {
      titleInput.dispatchEvent(composingEnter)
    })
    expect(composingEnter.defaultPrevented).toBe(true)

    const legacyImeEnter = new KeyboardEvent("keydown", { key: "Enter", keyCode: 229, bubbles: true, cancelable: true })
    expect(legacyImeEnter.keyCode).toBe(229)
    await act(async () => {
      titleInput.dispatchEvent(legacyImeEnter)
    })
    expect(legacyImeEnter.defaultPrevented).toBe(true)

    for (const modifier of [{ shiftKey: true }, { altKey: true }]) {
      const modifiedEnter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...modifier })
      await act(async () => {
        titleInput.dispatchEvent(modifiedEnter)
      })
      expect(modifiedEnter.defaultPrevented).toBe(true)
    }
    expect(rpcCalls.filter((call) => call.method === "session.branch_create")).toHaveLength(0)
    expect(openedBranches).toEqual([])

    const plainEnter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })
    await act(async () => {
      titleInput.dispatchEvent(plainEnter)
    })
    expect(plainEnter.defaultPrevented).toBe(true)
    const branchCalls = rpcCalls.filter((call) => call.method === "session.branch_create")
    expect(branchCalls).toHaveLength(1)
    expect(branchCalls[0]!.params).toEqual({
      sessionId: "s-1",
      parentBranchId: ROOT_BRANCH_ID,
      at: 0,
      prompt: rawPrompt,
      title: "IME title",
      creationKey: expect.stringMatching(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/),
    })
    expect(openedBranches).toEqual(["b-ime"])
    expect(document.body.querySelector(".rw-conversation-action")).toBeNull()
  })

  it("loads sidebar branch details via readSidebar, lets raw creation events override prior trimmed details, and handles failures", async () => {
    const branchGetCalls: string[] = []
    const okReadDone = deferred()
    const failReadDone = deferred()
    const rawExpected = "🎉".repeat(116)
    const trimmedCapped = `${rawExpected}TAIL`
    connection.hello = readHello({ ...connection.hello, daemonProfile: { kind: "configured", modelConfigSha256: "a".repeat(64) } })
    const summary: SessionSummary = {
      sessionId: "s-1",
      cwd: "/repo/dim",
      model: { providerId: "p", modelId: "m" },
      createdAt: 1,
      updatedAt: 2,
      running: false,
      sequence: 5,
      title: "Session one",
      titleSource: "manual",
      titleRevision: 1,
    }
    sessions.summaries = [summary]
    sessions.byId.set("s-1", summary)
    sessions.loaded = true
    window.history.replaceState(null, "", "/chat/new")

    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.branches") {
        const reply = {
          branches: [
            { branchId: ROOT_BRANCH_ID, state: "open", head: 1 },
            { branchId: "b-titled", parentBranchId: ROOT_BRANCH_ID, branchPoint: 1, state: "open", head: 2, title: "CI watch" },
            { branchId: "b-legacy-ok", parentBranchId: ROOT_BRANCH_ID, branchPoint: 2, state: "open", head: 3 },
            { branchId: "b-legacy-fail", parentBranchId: ROOT_BRANCH_ID, branchPoint: 3, state: "open", head: 4 },
          ],
          defaultBranchId: ROOT_BRANCH_ID,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.branch.get") {
        const id = String(params.branchId)
        branchGetCalls.push(id)
        if (id === "b-legacy-fail") {
          failReadDone.resolve()
          throw new Error("detail unavailable")
        }
        const reply = {
          branchId: id,
          parentBranchId: ROOT_BRANCH_ID,
          branchPoint: 2,
          state: "open",
          head: 3,
          purpose: `${trimmedCapped}_EXTRA\nsecond line`,
        }
        okReadDone.resolve()
        return read ? read(reply) : reply
      }
      if (method === "session.attach") return read ? read({ model: { providerId: "p", modelId: "m" } }) : { model: { providerId: "p", modelId: "m" } }
      if (method === "session.methods") {
        const reply = { methods: [{ name: "session.input.pending" }, { name: "session.question.pending" }, { name: "session.turn.get" }] }
        return read ? read(reply) : reply
      }
      if (method === "session.history") {
        const events = params.branchId === ROOT_BRANCH_ID
          ? [{
              id: "e-1",
              sequence: 1,
              create_at: 1,
              type: "branch",
              name: "create",
              data: {
                branch: "b-legacy-ok",
                at: { kind: "sequence", sequence: 0 },
                prompt: `    ${trimmedCapped}_EXTRA\nsecond line`,
                source: { kind: "user", operation_id: "op-1" },
              },
            }]
          : []
        const reply = { events, through: 1, nextAfter: 1, done: true }
        return read ? read(reply) : reply
      }
      if (method === "session.input.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }
      if (method === "session.question.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }
      if (method === "session.turn.get") return read ? read({ branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }) : { branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      if (method === "provider.models.query") return { models: [], next: null }
      if (method === "session.model.preview") return { model: { providerId: "p", modelId: "m" } }
      return {}
    })

    await render(createElement(WorkspaceApp))
    await act(async () => {
      await Promise.all([okReadDone.promise, failReadDone.promise])
    })
    await waitForDom(container, () =>
      [...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")].some(
        (button) => button.textContent?.trim() === trimmedCapped,
      ),
    )

    const branchButtons = [...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")]
    expect(branchButtons.map((button) => button.textContent?.trim())).toEqual([
      "CI watch",
      trimmedCapped,
      "Untitled branch",
    ])
    expect(branchButtons[0]!.getAttribute("aria-label")).toBe("CI watch")
    expect(container.querySelector('[aria-label="Actions for CI watch"]')).not.toBeNull()
    expect(branchGetCalls.sort()).toEqual(["b-legacy-fail", "b-legacy-ok"])

    const sessionRow = container.querySelector<HTMLButtonElement>('.rw-directory-session[aria-label="Session one"]')!
    await act(async () => {
      sessionRow.click()
    })
    await waitForState(() => chat.views["s-1"] !== undefined && chat.views["s-1"].status !== "loading")
    expect(chat.views["s-1"]?.error).toBe("")
    expect(chat.views["s-1"]?.status).toBe("ready")
    await waitForDom(container, () => container.querySelectorAll(".rw-branch-shortcut").length === 4)
    const overviewShortcuts = [...container.querySelectorAll<HTMLButtonElement>(".rw-branch-shortcut")]
      .map((button) => button.querySelector("span")?.textContent)
    expect(overviewShortcuts).toEqual(["Root branch", "CI watch", rawExpected, "Untitled branch"])
    const composer = container.querySelector(".rw-conversation-slot .rw-composer")
    expect(composer?.textContent).toContain("fixed by --model-config")
    expect(composer?.querySelector(".rw-model")?.textContent).toBe("m")
    expect(composer?.querySelector(".rw-model-trigger")).toBeNull()
    const sidebarAfterOpen = [...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")]
      .map((button) => button.textContent?.trim())
    expect(sidebarAfterOpen).toEqual(["CI watch", rawExpected, "Untitled branch"])
    expect(branchGetCalls.sort()).toEqual(["b-legacy-fail", "b-legacy-ok"])

    const directory = container.querySelector<HTMLElement>(".rw-workspaces")!
    directory.scrollTop = 120
    const searchInput = container.querySelector<HTMLInputElement>('.rw-directory-search input[type="search"]')!
    await act(async () => {
      setInputValue(searchInput, "CI watch")
    })
    expect(directory.scrollTop).toBe(0)
    const filteredButtons = [...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")]
    expect(filteredButtons.map((button) => button.textContent?.trim())).toEqual(["CI watch"])
  })

  it("tracks only the visible running member line and ignores replies after switching or stopping", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
    vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
    const reply = { contextWindow: 1000, thresholdTokens: 0, estimatedInputTokens: 996, outputTokens: 0, baselineSource: "model" }
    const pending = deferred<typeof reply>()
    const usage = vi.spyOn(chat, "usage").mockReturnValueOnce(pending.promise)
      .mockRejectedValueOnce(new RpcError(-1, "unavailable", "context_usage_unavailable"))
      .mockResolvedValueOnce({ ...reply, contextWindow: 0 }).mockResolvedValue(reply)
    const line = {
      sessionId: "s-1", defaultBranchId: ROOT_BRANCH_ID, running: true, stopping: false, sessionRunning: true,
      status: "ready", error: "", model: undefined, permission: undefined, permissionVersion: undefined,
      toolMode: undefined, environments: undefined, goal: undefined, retry: undefined, lastTurnEnd: undefined,
      historyError: undefined, rows: [], queued: [], earlier: false, loadingEarlier: false, lines: [], branches: {},
      approvals: [], questions: [], methods: ["session.context.usage"], delegationRevision: 0,
    } satisfies SessionView
    chat.views["s-1"] = { ...line, lines: [
      { id: "other", parentId: ROOT_BRANCH_ID, purpose: "Another", rawPurpose: false, state: { kind: "working" }, cut: null, depth: 1 },
    ], branches: { other: line } }
    const pane = (branch: string, memberParentId?: string) => render(createElement(SessionPane, {
      id: "s-1", branch, active: true, readOnly: true, connected: true, memberParentId, sessionDirectoryError: "",
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    }))
    const advance = async (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    const meter = () => container.querySelector(".rw-member-usage")
    await pane(ROOT_BRANCH_ID)
    await advance(30_000)
    expect(usage).not.toHaveBeenCalled()
    await pane(ROOT_BRANCH_ID, "leader")
    await advance(60_000)
    expect(usage.mock.calls).toEqual([["s-1", ROOT_BRANCH_ID]])
    await pane("other", "leader")
    await advance(0)
    await act(async () => { pending.resolve(reply) })
    expect(usage).toHaveBeenLastCalledWith("s-1", "other")
    expect(meter()?.textContent).toContain("waiting for the next model request")
    await advance(30_000)
    expect(meter()?.textContent).toBe("Context · unavailable")
    await advance(30_000)
    expect(meter()?.textContent).toContain("Context 996 / 1,000 (99%)")
    expect(meter()?.getAttribute("data-warning")).toBe("false")
    await act(async () => { chat.views["s-1"] = { ...chat.views["s-1"]!, branches: { other: { ...line, running: false } } } })
    await advance(60_000)
    expect(usage).toHaveBeenCalledTimes(4)
    expect(meter()).toBeNull()
  })

  it("shows line titles across timeline cross-line notices, overview, header, scheduled reminders, and real delegation panels", async () => {
    const rawExpected = "🎉".repeat(116)
    const lines: LineView[] = [
      { id: ROOT_BRANCH_ID, parentId: null, purpose: "", rawPurpose: false, state: { kind: ROOT_BRANCH_ID }, cut: null, depth: 0 },
      { id: "b-titled", parentId: ROOT_BRANCH_ID, title: "CI watch", purpose: "Check cold start", rawPurpose: false, state: { kind: "waiting" }, cut: { sequence: 1, messages: undefined }, depth: 1 },
      { id: "b-purpose", parentId: ROOT_BRANCH_ID, purpose: "Fallback task", rawPurpose: false, state: { kind: "waiting" }, cut: { sequence: 2, messages: undefined }, depth: 1 },
      { id: "b-raw", parentId: ROOT_BRANCH_ID, purpose: `${rawExpected}TAIL`, rawPurpose: false, state: { kind: "waiting" }, cut: { sequence: 3, messages: undefined }, depth: 1 },
    ]
    const opened: string[] = []
    await render(createElement(Timeline, {
      sessionId: "s-1",
      lines,
      rows: [
        { kind: "line", key: "line-1", branchId: "b-titled", purpose: "Check cold start" },
        { kind: "line", key: "line-2", branchId: "b-purpose", purpose: "Fallback task" },
        { kind: "line", key: "line-3", branchId: "b-raw", purpose: rawExpected },
        { kind: "source-message", key: "notice-3", from: "b-titled", steer: false, final: false, body: "keep body b-titled verbatim" },
        { kind: "source-idle", key: "notice-4", branch: "b-purpose", status: "idle" },
        { kind: "source-ended", key: "notice-5", branch: "b-titled" },
        { kind: "source-ended", key: "notice-6", branch: "b-unknown" },
      ],
      queued: [],
      active: true,
      working: false,
      earlier: false,
      loadingEarlier: false,
      connected: true,
      loadEarlier: async () => {},
      actions: { openLine: (id) => opened.push(id) },
      children: null,
    }))

    const links = [...container.querySelectorAll<HTMLButtonElement>(".rw-line-link")]
    expect(links.map((button) => button.textContent?.trim())).toEqual(["CI watch", "Fallback task", rawExpected])
    await act(async () => {
      links[0]!.click()
    })
    expect(opened).toEqual(["b-titled"])

    const sourceArticle = container.querySelector("article")!
    expect(sourceArticle.querySelector("small")?.textContent).toBe("CI watch")
    expect(sourceArticle.textContent).toContain("keep body b-titled verbatim")
    const notices = [...container.querySelectorAll<HTMLParagraphElement>("p.rw-notice")].map((el) => el.textContent?.trim())
    expect(notices).toContain("Fallback task · idle")
    expect(notices).toContain("CI watch ended")
    expect(notices).toContain("b-unknown ended")

    const branchGetCalls: string[] = []
    const scheduleLoaded = deferred()
    const collabDone = deferred()
    const execDone = deferred()
    const assignment = {
      eventId: "t-collab-purpose-1", startedAt: 2, request: { title: "Purpose subagent", prompt: "Inspect trace" },
      delivery: { status: "ok", agent_id: "native", session_id: "member" },
    }
    let finished = false
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.attach") return read ? read({ model: { providerId: "p", modelId: "m" } }) : { model: { providerId: "p", modelId: "m" } }
      if (method === "session.methods") {
        const reply = {
          methods: [
            { name: "session.input.pending" },
            { name: "session.question.pending" },
            { name: "session.turn.get" },
            { name: "session.collaboration.pending" },
            { name: "session.collaboration.finished" },
            { name: "session.exec.pending" },
            { name: "session.exec.finished" },
          ],
        }
        return read ? read(reply) : reply
      }
      if (method === "session.history") {
        const events = params.branchId === ROOT_BRANCH_ID
          ? [{
              id: "e-purpose",
              sequence: 1,
              create_at: 1,
              type: "branch",
              name: "create",
              data: {
                branch: "b-purpose",
                at: { kind: "sequence", sequence: 0 },
                prompt: "Known purpose line\nmore",
                source: { kind: "user", operation_id: "op-purpose" },
              },
            }]
          : []
        const reply = { events, through: 1, nextAfter: 1, done: true }
        return read ? read(reply) : reply
      }
      if (method === "session.input.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }
      if (method === "session.question.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }
      if (method === "session.turn.get") return read ? read({ branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }) : { branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }
      if (method === "session.branches") {
        const reply = {
          branches: [
            { branchId: ROOT_BRANCH_ID, state: "open", head: 1 },
            { branchId: "b-titled", parentBranchId: ROOT_BRANCH_ID, branchPoint: 1, state: "open", head: 2, title: "CI watch" },
            { branchId: "b-purpose", parentBranchId: ROOT_BRANCH_ID, branchPoint: 2, state: "open", head: 3 },
            { branchId: "b-unknown", parentBranchId: ROOT_BRANCH_ID, branchPoint: 3, state: "open", head: 4 },
          ],
          defaultBranchId: ROOT_BRANCH_ID,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.branch.get") {
        const id = String(params.branchId)
        branchGetCalls.push(id)
        if (id === "b-titled") {
          const reply = { branchId: id, parentBranchId: ROOT_BRANCH_ID, branchPoint: 1, state: "open", head: 2, title: "CI watch" }
          return read ? read(reply) : reply
        }
        throw new Error(`Unexpected branch.get: ${id}`)
      }
      if (method === "schedule.list") {
        const reply = {
          jobs: [
            {
              id: "job-1",
              name: "Nightly check",
              enabled: true,
              schedule: { every_minutes: 60 },
              target: { kind: "session", session_id: "s-1", branch_id: "b-titled", input_mode: "queue" },
              prompt: "check",
              revision: 1,
              created_by: "user",
            },
            {
              id: "job-2",
              name: "Purpose check",
              enabled: true,
              schedule: { every_minutes: 60 },
              target: { kind: "session", session_id: "s-1", branch_id: "b-purpose", input_mode: "queue" },
              prompt: "check",
              revision: 1,
              created_by: "user",
            },
            {
              id: "job-3",
              name: "Unknown check",
              enabled: true,
              schedule: { every_minutes: 60 },
              target: { kind: "session", session_id: "s-1", branch_id: "b-unknown", input_mode: "queue" },
              prompt: "check",
              revision: 1,
              created_by: "user",
            },
          ],
        }
        scheduleLoaded.resolve()
        return read ? read(reply) : reply
      }
      if (method === "session.collaboration.pending") {
        if (params.branchId === "b-titled") {
          const reply = {
            through: 1,
            next: null,
            requests: [{
              eventId: "t-collab-titled",
              startedAt: 1,
              request: { title: "Titled subagent", prompt: "Inspect build" },
              delivery: { status: "ok", agent_id: "a:titled" },
            }],
          }
          return read ? read(reply) : reply
        }
        if (params.branchId === "b-purpose" && params.after === undefined) {
          const reply = {
            through: 1,
            next: "page-2",
            requests: finished ? [] : [assignment],
          }
          return read ? read(reply) : reply
        }
        if (params.branchId === "b-purpose" && params.after === "page-2") {
          const reply = {
            through: 1,
            next: null,
            requests: [{
              eventId: "t-collab-purpose-2",
              startedAt: 3,
              request: { title: "Purpose follow-up", prompt: "Inspect logs" },
              delivery: { status: "ok", agent_id: "a:p2" },
            }],
          }
          return read ? read(reply) : reply
        }
        if (params.branchId === "b-unknown") {
          const reply = {
            through: 1,
            next: null,
            requests: [{
              eventId: "t-collab-unknown",
              startedAt: 4,
              request: { title: "Unknown subagent", prompt: "Inspect fallback" },
              delivery: { status: "ok", agent_id: "a:u1" },
            }],
          }
          return read ? read(reply) : reply
        }
        return read ? read({ through: 1, next: null, requests: [] }) : { through: 1, next: null, requests: [] }
      }
      if (method === "session.collaboration.finished") {
        if (params.branchId === "b-unknown") collabDone.resolve()
        const reply = { requests: finished && params.branchId === "b-purpose"
          ? [{ start: assignment, endedAt: 5, result: { status: "completed", text: "Inspection finished" } }] : [] }
        return read ? read(reply) : reply
      }
      if (method === "session.exec.pending") {
        const tasks = params.branchId === "b-titled"
          ? [{ taskId: "cmd-titled", startedAt: 1, title: "Titled check", description: "Titled check" }]
          : params.branchId === "b-purpose"
            ? [{ taskId: "cmd-purpose", startedAt: 2, title: "Purpose exec", description: "Purpose exec" }]
            : []
        const reply = { through: 1, next: null, tasks }
        return read ? read(reply) : reply
      }
      if (method === "session.exec.finished") {
        if (params.branchId === "b-unknown") execDone.resolve()
        return read ? read({ tasks: [] }) : { tasks: [] }
      }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      throw new Error(`Unexpected call: ${method}`)
    })

    chat.open("s-1")
    await waitForState(() => chat.views["s-1"] !== undefined && chat.views["s-1"].status !== "loading")
    expect(chat.views["s-1"]?.error).toBe("")
    expect(chat.views["s-1"]?.status).toBe("ready")
    expect(chat.views["s-1"]?.lines.find((line) => line.id === "b-purpose")?.purpose).toBe("Known purpose line")
    expect(chat.views["s-1"]?.lines.find((line) => line.id === "b-unknown")?.purpose).toBe("")
    expect(branchGetCalls).toEqual([])

    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
    await render(createElement(SessionPane, {
      id: "s-1",
      active: true,
      branch: "b-titled",
      readOnly: true,
      sessionDirectoryError: "",
      connected: true,
      openSession: () => {},
      openMember: () => {},
      openBranch: () => {},
      newSession: () => {},
      scheduled: () => {},
      openSettings: () => {},
    }))
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100)
      await Promise.all([scheduleLoaded.promise, collabDone.promise, execDone.promise])
    })
    await waitForDom(container, () =>
      [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")].some((button) => button.textContent?.includes("Subagents"))
      && [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")].some((button) => button.textContent?.includes("Background Tasks")),
    )

    expect(container.querySelector(".rw-centered-line span")?.textContent).toBe("CI watch")
    expect(container.querySelector(".rw-centered-line")?.getAttribute("aria-label")).toContain("CI watch")
    const shortcuts = [...container.querySelectorAll<HTMLSpanElement>(".rw-branch-shortcut span")]
    expect(shortcuts.map((label) => [label.title, label.textContent])).toEqual([
      ["Root branch", "Root branch"],
      ["CI watch", "CI watch"],
      ["Known purpose line", "Known purpose line"],
      ["Untitled branch", "Untitled branch"],
    ])
    expect(branchGetCalls).toEqual(["b-titled"])

    const remindersTrigger = [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")]
      .find((button) => button.textContent?.includes("Scheduled reminders"))!
    expect(remindersTrigger).not.toBeNull()
    await act(async () => {
      remindersTrigger.click()
    })
    const reminderRows = [...document.body.querySelectorAll<HTMLButtonElement>(".rw-delegation-row")]
      .map((button) => button.textContent ?? "")
    expect(reminderRows.some((text) => text.includes("Nightly check") && text.includes("CI watch"))).toBe(true)
    expect(reminderRows.some((text) => text.includes("Purpose check") && text.includes("Known purpose line"))).toBe(true)
    expect(reminderRows.some((text) => text.includes("Unknown check") && text.includes("b-unknown"))).toBe(true)

    const subagentsTrigger = [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")]
      .find((button) => button.textContent?.includes("Subagents"))!
    expect(subagentsTrigger).not.toBeNull()
    await act(async () => {
      subagentsTrigger.click()
    })
    const subagentRows = [...document.body.querySelectorAll<HTMLButtonElement>(".rw-delegation-row")]
    const subagentTexts = subagentRows.map((button) => button.textContent ?? "")
    expect(subagentTexts.some((text) => text.includes("Titled subagent") && text.includes("CI watch"))).toBe(true)
    expect(subagentTexts.some((text) => text.includes("Purpose subagent") && text.includes("Known purpose line"))).toBe(true)
    expect(subagentTexts.some((text) => text.includes("Purpose follow-up") && text.includes("Known purpose line"))).toBe(true)
    expect(subagentTexts.some((text) => text.includes("Unknown subagent") && text.includes("b-unknown"))).toBe(true)
    const usage = vi.spyOn(chat, "usage").mockResolvedValue({
      contextWindow: 100000, thresholdTokens: 80000, estimatedInputTokens: 71999.9, outputTokens: 0, baselineSource: "model",
    })
    sessions.summaries = [{
      sessionId: "member", origin: "internal", parentSessionId: "s-1", running: true,
      model: { providerId: "p", modelId: "m" }, sequence: 1, cwd: "/", createdAt: 0, updatedAt: 1,
      title: null, titleRevision: 0, titleSource: null,
      branches: { defaultBranchId: "member-line", branchCount: 2, openBranchCount: 2, hasBranches: true },
    }]
    const taskRow = subagentRows.find((button) => button.textContent?.includes("Purpose subagent"))!
    await act(async () => {
      taskRow.click()
    })
    expect(document.body.querySelector(".rw-delegation-list .rw-muted")?.textContent).toContain("Known purpose line")

    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(usage.mock.calls).toEqual([["member", "member-line"]])
    const meter = () => document.body.querySelector(".rw-member-usage")
    expect(meter()?.textContent).toContain("(72%) · near the compaction threshold")
    expect(meter()?.getAttribute("data-warning")).toBe("true")
    usage.mockRejectedValueOnce(new RpcError(-1, "not configured", "context_not_configured"))
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000) })
    expect(meter()?.textContent).toContain("the model has not answered yet")
    await act(async () => { sessions.summaries = [{ ...sessions.summaries[0]!, closed: true }] })
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(meter()).toBeNull()
    expect(usage).toHaveBeenCalledTimes(2)
    await act(async () => { sessions.summaries = [{ ...sessions.summaries[0]!, closed: false }] })
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(usage).toHaveBeenCalledTimes(3)
    finished = true
    await act(async () => { chat.views["s-1"]!.delegationRevision++ })
    await act(async () => { await vi.advanceTimersByTimeAsync(100) })
    expect(document.body.textContent).toContain("Inspection finished")
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
    expect(meter()).toBeNull()
    expect(usage).toHaveBeenCalledTimes(3)
    finished = false

    const backgroundTrigger = [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")]
      .find((button) => button.textContent?.includes("Background Tasks"))!
    expect(backgroundTrigger).not.toBeNull()
    await act(async () => {
      backgroundTrigger.click()
    })
    const backgroundRows = [...document.body.querySelectorAll<HTMLButtonElement>(".rw-delegation-row")]
    expect(backgroundRows.some((button) => button.textContent?.includes("Titled check") && button.textContent?.includes("CI watch"))).toBe(true)
    const purposeExecRow = backgroundRows.find((button) => button.textContent?.includes("Purpose exec"))!
    expect(purposeExecRow.textContent).toContain("Known purpose line")
    await act(async () => {
      purposeExecRow.click()
    })
    expect(document.body.querySelector(".rw-delegation-list .rw-muted")?.textContent).toContain("Known purpose line")

    const directInventory = await readDelegationInventory("s-1", () => false)
    expect(directInventory.tasks.map((task) => [task.id, task.branchId, task.line])).toEqual([
      ["t-collab-titled", "b-titled", "CI watch"],
      ["t-collab-purpose-1", "b-purpose", "Known purpose line"],
      ["t-collab-purpose-2", "b-purpose", "Known purpose line"],
      ["t-collab-unknown", "b-unknown", "b-unknown"],
    ])
    expect(directInventory.errors).toEqual([])
    expect(branchGetCalls).toEqual(["b-titled"])

    let cancelMidRead = false
    const midReadHeld = deferred<{ through: number; next: null; requests: unknown[] }>()
    const midReadStarted = deferred()
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.branches") {
        const reply = {
          branches: [
            { branchId: "b-titled", parentBranchId: ROOT_BRANCH_ID, branchPoint: 1, state: "open", head: 2, title: "CI watch" },
            { branchId: "b-purpose", parentBranchId: ROOT_BRANCH_ID, branchPoint: 2, state: "open", head: 3 },
            { branchId: "b-unknown", parentBranchId: ROOT_BRANCH_ID, branchPoint: 3, state: "open", head: 4 },
            { branchId: "b-cancel", parentBranchId: ROOT_BRANCH_ID, branchPoint: 4, state: "open", head: 5 },
          ],
          defaultBranchId: ROOT_BRANCH_ID,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.collaboration.pending") {
        if (params.branchId === "b-titled" || params.branchId === "b-purpose" || params.branchId === "b-unknown") {
          throw new Error("pending failed")
        }
        midReadStarted.resolve()
        const reply = await midReadHeld.promise
        return read ? read(reply) : reply
      }
      if (method === "session.collaboration.finished") return read ? read({ requests: [] }) : { requests: [] }
      throw new Error(`Unexpected call: ${method}`)
    })
    const inventoryPromise = readDelegationInventory("s-1", () => cancelMidRead)
    await midReadStarted.promise
    cancelMidRead = true
    midReadHeld.resolve({
      through: 1,
      next: null,
      requests: [{
        eventId: "t-cancel",
        startedAt: 1,
        request: { title: "Cancelled task", prompt: "Stop" },
        delivery: { status: "ok", agent_id: "a:3" },
      }],
    })
    const inventory = await inventoryPromise
    expect(inventory.errors).toEqual([
      "CI watch · pending failed",
      "Known purpose line · pending failed",
      "b-unknown · pending failed",
    ])
    expect(inventory.tasks).toEqual([])
  })

  it("keeps blank authoritative titles unnamed without fetching branch.get and ignores trimmed detail purpose", async () => {
    const blankTitle = " ".repeat(120)
    const branchGetCalls: string[] = []
    const blankDetailDone = deferred()
    const failReadDone = deferred()
    const summary: SessionSummary = {
      sessionId: "s-1",
      cwd: "/repo/dim",
      model: { providerId: "p", modelId: "m" },
      createdAt: 1,
      updatedAt: 2,
      running: false,
      sequence: 5,
      title: "Session one",
      titleSource: "manual",
      titleRevision: 1,
    }
    sessions.summaries = [summary]
    sessions.byId.set("s-1", summary)
    sessions.loaded = true
    window.history.replaceState(null, "", "/chat/new")

    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.branches") {
        const reply = {
          branches: [
            { branchId: ROOT_BRANCH_ID, state: "open", head: 1 },
            { branchId: "b-titled", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 2, title: "CI watch" },
            { branchId: "b-blank-dir", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 3, title: blankTitle },
            { branchId: "b-blank-detail", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 3 },
            { branchId: "b-legacy-fail", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 4 },
          ],
          defaultBranchId: ROOT_BRANCH_ID,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.branch.get") {
        const id = String(params.branchId)
        branchGetCalls.push(id)
        if (id === "b-legacy-fail") {
          failReadDone.resolve()
          throw new Error("detail unavailable")
        }
        const reply = {
          branchId: id,
          parentBranchId: ROOT_BRANCH_ID,
          branchPoint: 0,
          state: "open",
          head: 3,
          title: blankTitle,
          purpose: "TAIL",
        }
        if (id === "b-blank-detail") blankDetailDone.resolve()
        return read ? read(reply) : reply
      }
      if (method === "session.attach") return read ? read({ model: { providerId: "p", modelId: "m" } }) : { model: { providerId: "p", modelId: "m" } }
      if (method === "session.methods") {
        const reply = { methods: [{ name: "session.input.pending" }, { name: "session.question.pending" }, { name: "session.turn.get" }] }
        return read ? read(reply) : reply
      }
      if (method === "session.history") {
        const events = params.branchId === ROOT_BRANCH_ID
          ? [{
              id: "e-1",
              sequence: 1,
              create_at: 1,
              type: "branch",
              name: "create",
              data: {
                branch: "b-blank-dir",
                at: { kind: "sequence", sequence: 0 },
                prompt: `${blankTitle}TAIL`,
                source: { kind: "user", operation_id: "op-1" },
              },
            }]
          : []
        const reply = { events, through: 1, nextAfter: 1, done: true }
        return read ? read(reply) : reply
      }
      if (method === "session.input.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }
      if (method === "session.question.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }
      if (method === "session.turn.get") return read ? read({ branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }) : { branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      if (method === "provider.models.query") return { models: [], next: null }
      if (method === "session.model.preview") return { model: { providerId: "p", modelId: "m" } }
      return {}
    })

    await render(createElement(WorkspaceApp))
    await act(async () => {
      await Promise.all([blankDetailDone.promise, failReadDone.promise])
    })
    await waitForDom(container, () => container.querySelectorAll(".rw-directory-member").length === 4)

    expect(branchGetCalls.sort()).toEqual(["b-blank-detail", "b-legacy-fail"])
    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")].map((button) => button.textContent?.trim())).toEqual([
      "CI watch",
      "Untitled branch",
      "Untitled branch",
      "Untitled branch",
    ])

    const sessionRow = container.querySelector<HTMLButtonElement>('.rw-directory-session[aria-label="Session one"]')!
    await act(async () => {
      sessionRow.click()
    })
    await waitForState(() => chat.views["s-1"] !== undefined && chat.views["s-1"].status !== "loading")
    expect(chat.views["s-1"]?.status).toBe("ready")
    await waitForDom(container, () => container.querySelectorAll(".rw-branch-shortcut").length === 5)

    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")].map((button) => button.textContent?.trim())).toEqual([
      "CI watch",
      "Untitled branch",
      "Untitled branch",
      "Untitled branch",
    ])
    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-branch-shortcut")].map((button) => button.querySelector("span")?.textContent)).toEqual([
      "Root branch",
      "CI watch",
      "Untitled branch",
      "Untitled branch",
      "Untitled branch",
    ])
    expect(container.querySelector(".rw-line-link")?.textContent?.trim()).toBe("Untitled branch")
    expect(branchGetCalls.sort()).toEqual(["b-blank-detail", "b-legacy-fail"])
  })

  it("drops cached legacy sidebar names once a blank raw creation summary is loaded, while keeping 119-space boundary names", async () => {
    const branchGetCalls: string[] = []
    const blankReadDone = deferred()
    const boundaryReadDone = deferred()
    const failReadDone = deferred()
    const summary: SessionSummary = {
      sessionId: "s-1",
      cwd: "/repo/dim",
      model: { providerId: "p", modelId: "m" },
      createdAt: 1,
      updatedAt: 2,
      running: false,
      sequence: 5,
      title: "Session one",
      titleSource: "manual",
      titleRevision: 1,
    }
    sessions.summaries = [summary]
    sessions.byId.set("s-1", summary)
    sessions.loaded = true
    window.history.replaceState(null, "", "/chat/new")

    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.branches") {
        const reply = {
          branches: [
            { branchId: ROOT_BRANCH_ID, state: "open", head: 1 },
            { branchId: "b-titled", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 2, title: "CI watch" },
            { branchId: "b-legacy-blank", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 3 },
            { branchId: "b-legacy-boundary", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 3 },
            { branchId: "b-legacy-fail", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 4 },
          ],
          defaultBranchId: ROOT_BRANCH_ID,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.branch.get") {
        const id = String(params.branchId)
        branchGetCalls.push(id)
        if (id === "b-legacy-fail") {
          failReadDone.resolve()
          throw new Error("detail unavailable")
        }
        const reply = {
          branchId: id,
          parentBranchId: ROOT_BRANCH_ID,
          branchPoint: 0,
          state: "open",
          head: 3,
          purpose: "TAIL",
        }
        if (id === "b-legacy-blank") blankReadDone.resolve()
        if (id === "b-legacy-boundary") boundaryReadDone.resolve()
        return read ? read(reply) : reply
      }
      if (method === "session.attach") return read ? read({ model: { providerId: "p", modelId: "m" } }) : { model: { providerId: "p", modelId: "m" } }
      if (method === "session.methods") {
        const reply = { methods: [{ name: "session.input.pending" }, { name: "session.question.pending" }, { name: "session.turn.get" }] }
        return read ? read(reply) : reply
      }
      if (method === "session.history") {
        const events = params.branchId === ROOT_BRANCH_ID
          ? [
              {
                id: "e-1",
                sequence: 1,
                create_at: 1,
                type: "branch",
                name: "create",
                data: {
                  branch: "b-legacy-blank",
                  at: { kind: "sequence", sequence: 0 },
                  prompt: `${" ".repeat(120)}TAIL`,
                  source: { kind: "user", operation_id: "op-1" },
                },
              },
              {
                id: "e-2",
                sequence: 2,
                create_at: 2,
                type: "branch",
                name: "create",
                data: {
                  branch: "b-legacy-boundary",
                  at: { kind: "sequence", sequence: 0 },
                  prompt: `${" ".repeat(119)}TAIL`,
                  source: { kind: "user", operation_id: "op-2" },
                },
              },
            ]
          : []
        const reply = { events, through: 2, nextAfter: 2, done: true }
        return read ? read(reply) : reply
      }
      if (method === "session.input.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 2, inputs: [], next: null }) : { branchId: params.branchId, through: params.through ?? 2, inputs: [], next: null }
      if (method === "session.question.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 2, batches: [], next: null }) : { branchId: params.branchId, through: params.through ?? 2, batches: [], next: null }
      if (method === "session.turn.get") return read ? read({ branchId: params.branchId, through: params.through ?? 2, turn: null, output: null }) : { branchId: params.branchId, through: params.through ?? 2, turn: null, output: null }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      if (method === "provider.models.query") return { models: [], next: null }
      if (method === "session.model.preview") return { model: { providerId: "p", modelId: "m" } }
      return {}
    })

    await render(createElement(WorkspaceApp))
    await act(async () => {
      await Promise.all([blankReadDone.promise, boundaryReadDone.promise, failReadDone.promise])
    })
    await waitForDom(container, () =>
      [...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")].filter((button) => button.textContent?.trim() === "TAIL").length === 2,
    )
    expect(branchGetCalls.sort()).toEqual(["b-legacy-blank", "b-legacy-boundary", "b-legacy-fail"])

    const sessionRow = container.querySelector<HTMLButtonElement>('.rw-directory-session[aria-label="Session one"]')!
    await act(async () => {
      sessionRow.click()
    })
    await waitForState(() => chat.views["s-1"] !== undefined && chat.views["s-1"].status !== "loading")
    expect(chat.views["s-1"]?.status).toBe("ready")
    await waitForDom(container, () => container.querySelectorAll(".rw-branch-shortcut").length === 5)

    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")].map((button) => button.textContent?.trim())).toEqual([
      "CI watch",
      "Untitled branch",
      "T",
      "Untitled branch",
    ])
    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-branch-shortcut")].map((button) => button.querySelector("span")?.textContent)).toEqual([
      "Root branch",
      "CI watch",
      "Untitled branch",
      "T",
      "Untitled branch",
    ])
    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-line-link")].map((button) => button.textContent?.trim())).toEqual([
      "Untitled branch",
      "T",
    ])

    const searchInput = container.querySelector<HTMLInputElement>('.rw-directory-search input[type="search"]')!
    await act(async () => {
      setInputValue(searchInput, "TAIL")
    })
    expect([...container.querySelectorAll<HTMLButtonElement>(".rw-directory-member")]).toEqual([])
  })

  it("does not fall back to stale trimmed names in delegations when a branch has a blank authoritative summary", async () => {
    const blankTitle = " ".repeat(120)
    const collabDone = deferred()
    let branchCalls = 0
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.attach") return read ? read({ model: { providerId: "p", modelId: "m" } }) : { model: { providerId: "p", modelId: "m" } }
      if (method === "session.methods") {
        const reply = {
          methods: [
            { name: "session.input.pending" },
            { name: "session.question.pending" },
            { name: "session.turn.get" },
            { name: "session.collaboration.pending" },
            { name: "session.collaboration.finished" },
          ],
        }
        return read ? read(reply) : reply
      }
      if (method === "session.history") {
        const events = params.branchId === ROOT_BRANCH_ID
          ? [{
              id: "e-raw-blank",
              sequence: 1,
              create_at: 1,
              type: "branch",
              name: "create",
              data: {
                branch: "b-raw-blank",
                at: { kind: "sequence", sequence: 0 },
                prompt: `${blankTitle}TAIL`,
                source: { kind: "user", operation_id: "op-raw-blank" },
              },
            }]
          : []
        const reply = { events, through: 1, nextAfter: 1, done: true }
        return read ? read(reply) : reply
      }
      if (method === "session.input.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, inputs: [], next: null }
      if (method === "session.question.pending") return read ? read({ branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }) : { branchId: params.branchId, through: params.through ?? 1, batches: [], next: null }
      if (method === "session.turn.get") return read ? read({ branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }) : { branchId: params.branchId, through: params.through ?? 1, turn: null, output: null }
      if (method === "session.branches") {
        branchCalls++
        const reply = {
          branches: [
            { branchId: ROOT_BRANCH_ID, state: "open", head: 1 },
            { branchId: "b-blank-dir", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 2, title: blankTitle, purpose: "TAIL" },
            { branchId: "b-raw-blank", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 2, purpose: "TAIL" },
            { branchId: "b-late-blank", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 2, purpose: "TAIL" },
          ],
          defaultBranchId: ROOT_BRANCH_ID,
        }
        return read ? read(reply) : reply
      }
      if (method === "session.collaboration.pending") {
        const reply = params.branchId === ROOT_BRANCH_ID
          ? { through: 1, next: null, requests: [] }
          : {
              through: 1,
              next: null,
              requests: [{
                eventId: `t-${String(params.branchId)}`,
                startedAt: 1,
                request: { title: `Task ${String(params.branchId)}`, prompt: "Inspect" },
                delivery: { status: "ok", agent_id: `a:${String(params.branchId)}` },
              }],
            }
        return read ? read(reply) : reply
      }
      if (method === "session.collaboration.finished") {
        if (params.branchId === "b-late-blank") collabDone.resolve()
        return read ? read({ requests: [] }) : { requests: [] }
      }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      throw new Error(`Unexpected call: ${method}`)
    })

    chat.open("s-1")
    await waitForState(() => chat.views["s-1"] !== undefined && chat.views["s-1"].status !== "loading")
    expect(chat.views["s-1"]?.status).toBe("ready")

    const direct = await readDelegationInventory("s-1", () => false)
    expect(direct.tasks.map((task) => [task.branchId, task.line])).toEqual([
      ["b-blank-dir", "b-blank-dir"],
      ["b-raw-blank", "b-raw-blank"],
      ["b-late-blank", "TAIL"],
    ])
    expect(branchCalls).toBe(2)

    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })
    await render(createElement(SessionPane, {
      id: "s-1",
      active: true,
      readOnly: true,
      sessionDirectoryError: "",
      connected: true,
      openSession: () => {},
      openMember: () => {},
      openBranch: () => {},
      newSession: () => {},
      scheduled: () => {},
      openSettings: () => {},
    }))
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100)
      await collabDone.promise
    })
    await waitForDom(container, () =>
      [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")].some((button) => button.textContent?.includes("Subagents")),
    )

    chat.receive({
      method: "session.event",
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      event: {
        id: "e-late-blank",
        sequence: 2,
        createAt: 2,
        content: {
          kind: "branch-create",
          branchId: "b-late-blank",
          at: 0,
          prompt: `${blankTitle}TAIL`,
          source: { kind: "user", operationId: "op-late-blank" },
        },
      },
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(100)
    })

    const subagentsTrigger = [...container.querySelectorAll<HTMLButtonElement>(".rw-dock-chip")]
      .find((button) => button.textContent?.includes("Subagents"))!
    await act(async () => {
      subagentsTrigger.click()
    })
    const rowButtons = [...document.body.querySelectorAll<HTMLButtonElement>(".rw-delegation-row")]
    const rows = rowButtons.map((button) => button.textContent ?? "")
    expect(rows.some((text) => text.includes("Task b-blank-dir") && text.includes("b-blank-dir") && !text.includes("TAIL"))).toBe(true)
    expect(rows.some((text) => text.includes("Task b-raw-blank") && text.includes("b-raw-blank") && !text.includes("TAIL"))).toBe(true)
    expect(rows.some((text) => text.includes("Task b-late-blank") && text.includes("b-late-blank") && !text.includes("TAIL"))).toBe(true)
    const lateRow = rowButtons.find((button) => button.textContent?.includes("Task b-late-blank"))!
    await act(async () => {
      lateRow.click()
    })
    const detailText = document.body.querySelector(".rw-delegation-list .rw-muted")?.textContent ?? ""
    expect(detailText).toContain("b-late-blank")
    expect(detailText).not.toContain("TAIL")
  })


  it("starts a line from an inherited message on that message's own branch and cut", async () => {
    const branchCalls: Array<Record<string, unknown>> = []
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.branch_create") {
        branchCalls.push(params)
        const reply = { branch: { branchId: `b-${branchCalls.length}`, parentBranchId: params.parentBranchId, branchPoint: params.at } }
        return read ? read(reply) : reply
      }
      if (method === "schedule.list") return read ? read({ jobs: [] }) : { jobs: [] }
      if (method === "ui.extensions.list") return { revision: 1, extensions: [], errors: [] }
      throw new Error(`Unexpected RPC: ${method}`)
    })

    const view: SessionView = {
      sessionId: "s-1",
      status: "ready",
      error: "",
      defaultBranchId: "child",
      running: false,
      stopping: false,
      sessionRunning: false,
      model: undefined,
      permission: undefined,
      permissionVersion: undefined,
      toolMode: undefined,
      environments: undefined,
      goal: undefined,
      retry: undefined,
      lastTurnEnd: 2,
      historyError: undefined,
      rows: [
        { kind: "user", key: "main:user-4", text: "inherited message", at: 1000, sequence: 4, cut: 3, inputId: "in-main", settled: true, line: ROOT_BRANCH_ID },
        { kind: "user", key: "main:user-32", text: "inherited file", at: 1500, sequence: 32, cut: 31, inputId: "in-file", settled: true, line: ROOT_BRANCH_ID,
          images: [{ type: "image", source: { type: "file", mediaType: "image/png", fileId: "file-1" } }] },
        { kind: "user", key: "user-2", text: "child message", at: 2000, sequence: 2, cut: 1, inputId: "in-child", settled: true },
      ],
      queued: [],
      earlier: false,
      loadingEarlier: false,
      lines: [
        { id: ROOT_BRANCH_ID, parentId: null, purpose: "", rawPurpose: false, state: { kind: ROOT_BRANCH_ID }, cut: null, depth: 0 },
        { id: "child", parentId: ROOT_BRANCH_ID, purpose: "", rawPurpose: false, state: { kind: "waiting" }, cut: { sequence: 2, messages: undefined }, depth: 1 },
      ],
      branches: {},
      approvals: [],
      questions: [],
      methods: [],
      delegationRevision: 0,
    }
    chat.views["s-1"] = view
    vi.spyOn(chat, "ensureLine").mockImplementation(() => {})

    await render(createElement(SessionPane, {
      id: "s-1", active: true, readOnly: false, sessionDirectoryError: "", connected: true,
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    }))

    const start = async (index: number) => {
      const buttons = container.querySelectorAll<HTMLButtonElement>('button[aria-label="Start a line from this message"]')
      await act(async () => { buttons[index]!.click() })
      const submit = document.body.querySelector<HTMLButtonElement>('.rw-conversation-action button[type="submit"]')!
      await act(async () => { submit.click() })
    }

    await start(0)
    expect(branchCalls[0]!.parentBranchId).toBe(ROOT_BRANCH_ID)
    expect(branchCalls[0]!.at).toBe(3)
    await start(1)
    expect(branchCalls[1]!.parentBranchId).toBe(ROOT_BRANCH_ID)
    expect(branchCalls[1]!.at).toBe(31)
    await start(2)
    expect(branchCalls[2]!.parentBranchId).toBe("child")
    expect(branchCalls[2]!.at).toBe(1)
  })

  it.each(["model_generation", "branch_create", "queue", "assistant"] as const)("an inherited %s keeps its own line on the display path", async operation => {
    connection.hello = makeHello([...connection.hello!.features, "session.history.display", "session.history.detail",
      "session.history.display.tail", "session.history.display.transcript", "session.history.display.entries"])
    const calls: unknown[] = []
    const entry = { branchId: "child", parentBranchId: ROOT_BRANCH_ID, branchPoint: 20, state: "open", head: 4 }
    const fact = (sequence: number, type: string, name: string, data: unknown) =>
      ({ id: "event-" + sequence, sequence, create_at: sequence, type, name, data })
    const message = (n: number, text: string, mode = "append") =>
      fact(n, "input", "message", { user: { content: [{ type: "text", text }] }, mode })
    const inherited = {
      model_generation: [fact(7, "step", "model-output-end", { request_id: "r", status: "failed", error: "parent failed" })],
      branch_create: [
        fact(6, "branch", "create", { branch: "failed-line", prompt: "test", source: { kind: "user", operation_id: "op" }, at: { kind: "sequence", sequence: 3 } }),
        fact(7, "branch", "create-failed", { branch: "failed-line", status: "failed", error: "parent failed" }),
      ],
      queue: [
        message(7, "observation"),
        message(8, "consumed steer", "steer"),
        fact(9, "input", "consumed", { input_id: "event-8" }),
        fact(10, "input", "consumed", { input_id: "event-7" }),
        message(19, "steer on parent", "steer"),
        message(20, "only on parent", "queue"),
      ],
      assistant: [
        fact(6, "turn", "start", { turn_id: "t" }),
        fact(7, "step", "text", { request_id: "r", delta: "inherited answer" }),
        fact(8, "step", "model-output-end", { request_id: "r", status: "completed" }),
        fact(9, "turn", "end", { turn_id: "t", status: "completed" }),
      ],
    }
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.report.prepare") {
        calls.push(params.error)
        throw new Error("End of probe")
      }
      if (method === "session.branch_create") calls.push(params)
      const parent = params.branchId === ROOT_BRANCH_ID
      const through = parent ? 20 : 4
      const replies: Record<string, unknown> = {
        "session.attach": { model: { providerId: "p", modelId: "m" } },
        "session.methods": { methods: ["session.input.pending", "session.question.pending", "session.turn.get",
          "session.report.prepare", "session.report.plan", "session.report.generate", "session.report.cancel"].map(name => ({ name })) },
        "session.branches": { branches: [{ branchId: ROOT_BRANCH_ID, state: "open", head: 30 }, entry], defaultBranchId: "child" },
        "session.branch.get": entry,
        "session.history.display": { items: parent ? inherited[operation] : [message(4, "edited")], through, nextAfter: through, done: true },
        "session.input.pending": { ...params, inputs: [], next: null },
        "session.question.pending": { ...params, batches: [], next: null },
        "session.turn.get": { ...params, turn: null, output: null },
        "session.branch_create": { branch: { branchId: "created", parentBranchId: params.parentBranchId, branchPoint: params.at } },
        "ui.extensions.list": { revision: 1, extensions: [], errors: [] },
        "schedule.list": { jobs: [] },
      }
      if (!(method in replies)) throw new Error(`Unexpected RPC: ${method}`)
      return read ? read(replies[method]) : replies[method]
    })
    chat.open("s-1")
    const inheritedRow = operation === "assistant" ? (row: (typeof chat.views)[string]["rows"][number]) => row.kind === "assistant" && row.text === "inherited answer"
      : operation === "queue" ? (row: (typeof chat.views)[string]["rows"][number]) => "text" in row && row.text === "observation"
        : operation === "model_generation" ? (row: (typeof chat.views)[string]["rows"][number]) => row.kind === "error" && row.failure?.operation === "model_generation"
          : (row: (typeof chat.views)[string]["rows"][number]) => row.kind === "line" && row.failed === true
    await waitForState(() => chat.views["s-1"]?.status === "ready" && chat.views["s-1"]?.rows.some(inheritedRow) === true)
    expect(chat.views["s-1"]?.status).toBe("ready")
    await render(createElement(SessionPane, {
      id: "s-1", active: true, readOnly: false, sessionDirectoryError: "", connected: true,
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    }))
    if (operation === "queue") {
      await waitForDom(container, () => container.textContent?.includes("observation") === true)
      expect(chat.views["s-1"]?.queued).toEqual([])
      const text = container.querySelector(".rw-conversation-slot > div:not([hidden]) .rw-timeline")?.textContent
      expect(text).toContain("observation")
      expect(text).toContain("consumed steer")
      expect(text).toContain("edited")
      expect(text).not.toContain("steer on parent")
      expect(text).not.toContain("only on parent")
      return
    }
    if (operation === "assistant") {
      const start = await waitForElement('button[aria-label="Branch at the end of this turn"]')
      await act(async () => { start.click() })
      await act(async () => { setInputValue(document.body.querySelector<HTMLTextAreaElement>(".rw-conversation-action textarea")!, "continue") })
      await act(async () => { document.body.querySelector<HTMLButtonElement>('.rw-conversation-action button[type="submit"]')!.click() })
      await waitForState(() => calls.length > 0)
      expect(calls).toEqual([expect.objectContaining({ parentBranchId: ROOT_BRANCH_ID, at: 9 })])
      return
    }
    const create = await waitForElementByText("Create an error report")
    await act(async () => { create.click() })
    await waitForState(() => calls.length > 0)
    expect(calls).toEqual([expect.objectContaining({ kind: "timeline", branchId: ROOT_BRANCH_ID, sequence: 7 })])
  })

  it.each(["queue", "steer", "append", "source", "middle"] as const)("r2: an inherited %s follows the child's consumption", async operation => {
    connection.hello = makeHello([...connection.hello!.features, "session.history.display", "session.history.detail",
      "session.history.display.tail", "session.history.display.transcript", "session.history.display.entries"])
    const calls: unknown[] = []
    const middle = { branchId: "middle", parentBranchId: ROOT_BRANCH_ID, branchPoint: 0, state: "open", head: 25 }
    const entry = { branchId: "child", parentBranchId: operation === "middle" ? "middle" : ROOT_BRANCH_ID, branchPoint: 20, state: "open", head: 6 }
    const fact = (sequence: number, type: string, name: string, data: unknown) =>
      ({ id: "event-" + sequence, sequence, create_at: sequence, type, name, data })
    const message = (n: number, text: string, mode = "append") =>
      fact(n, "input", "message", { user: { content: [{ type: "text", text }] }, mode })
    const inherited = operation === "middle"
      ? [message(17, "middle input", "queue"), fact(18, "turn", "start", { turn_id: "m" }),
          fact(19, "input", "consumed", { input_id: "event-17" }), fact(20, "turn", "end", { turn_id: "m", status: "completed" })]
      : operation === "source"
        ? [fact(19, "input", "message", { mode: "steer", blocks: [{ type: "raw", text: '<dim-branch-message from="b" to="main">\nonly on parent\n</dim-branch-message>' }] }),
            fact(20, "input", "applied", { mode: "steer", input_id: "event-19" })]
        : [message(19, operation === "append" ? "one copy" : "only on parent", operation),
            fact(20, "input", "applied", { mode: operation, input_id: "event-19" })]
    const child = [
      ...(operation === "append" ? [fact(2, "input", "consumed", { input_id: "event-19" })] : []),
      message(3, "edited", "queue"), fact(4, "turn", "start", { turn_id: "t" }),
      fact(5, "input", "consumed", { input_id: "event-3" }),
      fact(6, "turn", "end", { turn_id: "t", status: "completed" }),
    ]
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      if (method === "session.report.prepare") { calls.push(params.error); throw new Error("End of probe") }
      if (method === "session.branch_create") calls.push(params)
      const parent = params.branchId === entry.parentBranchId
      const through = parent ? 20 : 6
      const replies: Record<string, unknown> = {
        "session.attach": { model: { providerId: "p", modelId: "m" } },
        "session.methods": { methods: ["session.input.pending", "session.question.pending", "session.turn.get",
          "session.report.prepare", "session.report.plan", "session.report.generate", "session.report.cancel"].map(name => ({ name })) },
        "session.branches": { branches: [{ branchId: ROOT_BRANCH_ID, state: "open", head: 30 }, middle, entry], defaultBranchId: "child" },
        "session.branch.get": entry,
        "session.history.display": { items: parent ? inherited : child, through, nextAfter: through, done: true },
        "session.input.pending": { ...params, inputs: [], next: null },
        "session.question.pending": { ...params, batches: [], next: null },
        "session.turn.get": { ...params, turn: null, output: null },
        "session.branch_create": { branch: { branchId: "created", parentBranchId: params.parentBranchId, branchPoint: params.at } },
        "ui.extensions.list": { revision: 1, extensions: [], errors: [] },
        "schedule.list": { jobs: [] },
      }
      if (!(method in replies)) throw new Error(`Unexpected RPC: ${method}`)
      return read ? read(replies[method]) : replies[method]
    })
    chat.open("s-1")
    await waitForState(() => chat.views["s-1"]?.status === "ready" && !chat.views["s-1"]?.loadingEarlier)
    expect(chat.views["s-1"]?.status).toBe("ready")
    await render(createElement(SessionPane, {
      id: "s-1", active: true, readOnly: false, sessionDirectoryError: "", connected: true,
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    }))
    await waitForDom(container, () => container.textContent?.includes("edited") === true)
    const text = container.querySelector(".rw-conversation-slot > div:not([hidden]) .rw-timeline")?.textContent
    expect(text).toContain("edited")
    if (operation === "middle") {
      const start = await waitForElement('button[aria-label="Start a line from this message"]')
      expect(start.closest("article")?.textContent).toContain("middle input")
      expect(container.querySelector('button[aria-label="Fork before this message"]')).toBeNull()
      await act(async () => { start.click() })
      const submit = await waitForElement<HTMLButtonElement>('.rw-conversation-action button[type="submit"]')
      await act(async () => { submit.click() })
      await waitForState(() => calls.length > 0)
      expect(calls).toEqual([expect.objectContaining({ parentBranchId: "middle", at: 16 })])
      return
    }
    if (operation === "append") expect(text?.split("one copy")).toHaveLength(2)
    expect(text).not.toContain("only on parent")
    expect(text).not.toContain("Waiting for the model")
  })

  it.each(["thinking", "text"] as const)("a reconnect keeps a progress-first %s row and its disclosure", async kind => {
    const msg = "checking results"
    let replay = false
    const fact = { id: "piece", sequence: 2, create_at: 2, type: "step", name: kind, data: { request_id: "answer", delta: msg } }
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      const through = replay ? 2 : 0
      const line = { branchId: ROOT_BRANCH_ID, through }
      const replies: Record<string, unknown> = {
        "session.attach": { model: { providerId: "p", modelId: "m" } },
        "session.methods": { methods: ["session.input.pending", "session.question.pending", "session.turn.get"].map(name => ({ name })) },
        "session.branches": { branches: [{ branchId: ROOT_BRANCH_ID, state: "open", head: through }], defaultBranchId: ROOT_BRANCH_ID },
        "session.history": {
          events: replay ? [
            { id: "start", sequence: 1, create_at: 1, type: "turn", name: "start", data: { turn_id: "tid" } },
            fact,
          ] : [],
          through, nextAfter: through, done: true,
        },
        "session.input.pending": { ...line, inputs: [], next: null },
        "session.question.pending": { ...line, batches: [], next: null },
        "session.turn.get": {
          ...line,
          turn: replay ? { sequence: 1, ended: false } : null,
          output: replay ? { requestId: "answer", textCharacters: kind === "text" ? msg.length : 0, thinkingCharacters: kind === "thinking" ? msg.length : 0 } : null,
        },
        "ui.extensions.list": { revision: 1, extensions: [], errors: [] },
        "schedule.list": { jobs: [] },
      }
      if (!(method in replies)) throw new Error("Unexpected RPC " + method)
      return read ? read(replies[method]) : replies[method]
    })
    chat.open("s-1")
    const view = chat.views["s-1"]!
    await waitForState(() => view.status === "ready")
    await render(createElement(SessionPane, {
      id: "s-1", active: true, readOnly: false, sessionDirectoryError: "", connected: true,
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    }))
    const address = { sessionId: "s-1", branchId: ROOT_BRANCH_ID }
    await act(async () => {
      chat.receive({ method: "session.event", ...address, event: { id: "start", sequence: 1, createAt: 1, content: { kind: "turn-start", turnId: "tid" } } })
      chat.receive({ method: "session.model.progress", progress: {
        ...address, requestId: "answer", thinkingPartId: "piece",
        text: kind === "text" ? "checking" : "", textOffset: 0,
        thinking: kind === "thinking" ? "checking" : "", thinkingOffset: 0,
      } })
      await waitForState(() => view.rows.length === 2)
    })
    const selector = kind === "text" ? ".rw-assistant" : ".rw-reasoning"
    const before = await waitForElement(selector)
    const key = view.rows[1]!.key
    if (kind === "thinking") {
      await act(async () => { before.querySelector("button")!.click() })
      expect(before.querySelector("button")!.getAttribute("aria-expanded")).toBe("true")
    }
    await act(async () => {
      chat.receive({ method: "session.event", ...address, event: { id: "piece", sequence: 2, createAt: 2, content: { kind, requestId: "answer", delta: msg } } })
      await waitForState(() => view.rows[1]?.kind === "assistant"
        ? view.rows[1]?.sourceId === "piece"
        : view.rows[1]?.kind === "thinking" && view.rows[1].text === msg)
    })
    expect(view.rows[1]!.key).toBe(key)
    expect(container.querySelector(selector)).toBe(before)
    replay = true
    await act(async () => { await chat.resync() })
    expect(view.status).toBe("ready")
    const after = await waitForElement(selector)
    expect({
      key: view.rows[1]!.key,
      retained: before === after,
      expanded: after.querySelector("button")?.getAttribute("aria-expanded") ?? null,
    }).toEqual({ key, retained: true, expanded: kind === "thinking" ? "true" : null })
  })

  it("an inherited thought keeps its node and disclosure when an earlier page adds its beginning", async () => {
    connection.hello = makeHello([
      "session.branch_create", BRANCH_CREATE_TITLE_FEATURE, BRANCH_CREATE_KEY_FEATURE, "session.fork",
      "session.branches", "session.branch.get", "session.history", "session.history.latestTurn", "session.history.display", "session.history.display.tail",
      "session.history.display.transcript", "session.history.display.entries", "session.history.detail",
      "session.methods", "schedule.list",
    ])
    const thought = (sequence: number, delta: string) => ({
      id: `t${sequence}`, sequence, create_at: sequence, type: "step", name: "thinking", data: { request_id: "long", delta },
    })
    const answer = (sequence: number, delta: string) => ({
      id: `a${sequence}`, sequence, create_at: sequence, type: "step", name: "text", data: { request_id: "long", delta },
    })
    const shown = (sequence: number, delta: string) => sequence < 10 ? thought(sequence, delta) : answer(sequence, delta)
    const prefix = [1, 2, 3, 4, 5, 6].map(sequence => sequence === 1
      ? { id: "start", sequence, create_at: sequence, type: "turn", name: "start", data: { turn_id: "long" } }
      : shown(sequence, "T" + (sequence - 1) + " "))
    const suffix = [
      ...[7, 8, 9].map(sequence => thought(sequence, "T" + (sequence - 1) + " ")),
      answer(10, "A1 "),
    ]
    const pad = (start: number) => Array.from({ length: 100 }, (_, index) => ({
      id: `pad-${start}-${index}`, sequence: start, create_at: start, type: "input", name: "message", data: { blocks: [] },
    }))
    const child = Array.from({ length: 8 }, (_, index) => ({
      id: `c${index}`, sequence: index + 1, create_at: index + 1, type: "input", name: "message",
      data: { user: { content: [{ type: "text", text: "child " + index }] }, blocks: [], mode: "queue" },
    }))
    const page = (items: unknown[], start: number, end: number, done: boolean) => ({
      items: [...items, ...pad(start)],
      through: end, nextAfter: end, done, ...(done ? {} : { nextBefore: start }),
    })
    vi.spyOn(connection.client, "call").mockImplementation(async (method: string, params: Record<string, unknown>, read?: (value: unknown) => unknown) => {
      const branchId = String(params.branchId ?? ROOT_BRANCH_ID)
      const through = Number(params.through ?? 0)
      const line = { branchId, through }
      let reply: unknown
      switch (method) {
        case "session.attach": reply = { model: { providerId: "p", modelId: "m" } }; break
        case "session.methods": reply = { methods: ["session.input.pending", "session.question.pending", "session.turn.get"].map(name => ({ name })) }; break
        case "session.branches":
          reply = {
            branches: [
              { branchId: "worker", parentBranchId: ROOT_BRANCH_ID, branchPoint: 10, state: "open", head: 8 },
              { branchId: ROOT_BRANCH_ID, state: "open", head: 9 },
            ],
            defaultBranchId: "worker",
          }
          break
        case "session.branch.get": reply = { ...params, parentBranchId: ROOT_BRANCH_ID, branchPoint: 10, state: "open", head: 8 }; break
        case "session.history.display": {
          if (branchId === "worker") reply = { items: child, through: 8, nextAfter: 8, done: true }
          else if (params.before === undefined) reply = page(suffix, 7, 10, false)
          else reply = page(prefix, 1, 10, true)
          break
        }
        case "session.input.pending": reply = { ...line, inputs: [], next: null }; break
        case "session.question.pending": reply = { ...line, batches: [], next: null }; break
        case "session.turn.get": reply = { ...line, turn: null, output: null }; break
        case "ui.extensions.list": reply = { revision: 1, extensions: [], errors: [] }; break
        case "schedule.list": reply = { jobs: [] }; break
        default: throw new Error("Unexpected RPC " + method)
      }
      return read ? read(reply) : reply
    })
    chat.open("s-1")
    const view = chat.views["s-1"]!
    await waitForState(() => view.status === "ready" && view.earlier)
    await render(createElement(SessionPane, {
      id: "s-1", active: true, readOnly: false, sessionDirectoryError: "", connected: true,
      openSession() {}, openMember() {}, openBranch() {}, newSession() {}, scheduled() {}, openSettings() {},
    }))
    await act(async () => { expect(await chat.loadEarlier("s-1", "worker")).toBe(true) })
    const before = await waitForElement(".rw-reasoning")
    expect(before.textContent).toContain("T6 ")
    await act(async () => { before.querySelector("button")!.click() })
    expect(before.querySelector("button")!.getAttribute("aria-expanded")).toBe("true")
    const key = view.rows.find(row => row.kind === "thinking")!.key
    await act(async () => { expect(await chat.loadEarlier("s-1", "worker")).toBe(true) })
    await waitForState(() => view.rows.find(row => row.kind === "thinking")?.text.startsWith("T1 ") === true)
    expect(view.rows.find(row => row.kind === "thinking")!.key).toBe(key)
    expect(container.querySelector(".rw-reasoning")).toBe(before)
    expect(before.querySelector("button")!.getAttribute("aria-expanded")).toBe("true")
  })
})
