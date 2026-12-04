import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { expect, test, vi } from "vitest"
import { RpcError } from "../rpc/client"
import type { ApprovalRequest, PendingQuestion } from "../rpc/protocol"
import type { BranchView, SessionView } from "../stores/chat"
import { Composer } from "./composer"
import { chat, connection } from "./stores"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

const scrollIntoView = HTMLElement.prototype.scrollIntoView
const question: PendingQuestion = { requestId: "req", callId: "call", branchId: "main", questions: [
  { id: "q-1", question: "Which line?", options: [{ label: "Main" }, { label: "Worker" }], multiSelect: false, allowCustom: true },
] }

function sessionOf(id: string, overrides: Partial<SessionView> = {}): SessionView {
  const line: BranchView = { status: "ready", rows: [], queued: [], running: true, stopping: false, retry: undefined,
    error: "", model: undefined, lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: "" }
  return { ...line, sessionId: id, defaultBranchId: "main", lines: [], branches: {}, retry: undefined,
    sessionRunning: true, methods: [], approvals: [], questions: [], delegationRevision: 0,
    permission: undefined, permissionVersion: undefined, toolMode: undefined, goal: undefined, ...overrides }
}

async function mount(session: SessionView) {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.stubGlobal("CSS", { escape: (value: string) => value })
  HTMLElement.prototype.scrollIntoView = () => {}
  vi.spyOn(connection, "supports").mockImplementation((method) => session.methods.includes(method))
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const render = (next: SessionView) => act(async () => root.render(createElement(Composer, {
    key: next.sessionId, connected: true, session: next, branchId: "main",
    actions: { newSession: vi.fn(), scheduled: vi.fn() },
  })))
  await render(session)
  return {
    host, render,
    button: (label: string) => [...host.querySelectorAll("button")].find((element) => element.textContent === label),
    unmount: async () => {
      await act(async () => root.unmount())
      host.remove()
      vi.restoreAllMocks()
      vi.unstubAllGlobals()
      HTMLElement.prototype.scrollIntoView = scrollIntoView
    },
  }
}

test("an answered question sends once and says which control sent it", async () => {
  const answer = vi.spyOn(chat, "answerQuestion").mockResolvedValue()
  const page = await mount(sessionOf("answered", { questions: [question] }))
  try {
    const radio = page.host.querySelector<HTMLInputElement>('input[type="radio"]')!
    await act(async () => radio.click())
    await act(async () => page.button("Send answers")!.click())
    expect(answer).toHaveBeenCalledTimes(1)
    expect(page.button("Sent")).toBeDefined()
    expect(page.button("Decline")!.hasAttribute("disabled")).toBe(true)
    await act(async () => page.button("Decline")!.click())
    expect(answer).toHaveBeenCalledTimes(1)
  } finally {
    await page.unmount()
  }
})

test("declining marks the decline control, not the send control", async () => {
  const answer = vi.spyOn(chat, "answerQuestion").mockResolvedValue()
  const page = await mount(sessionOf("declined", { questions: [question] }))
  try {
    await act(async () => page.button("Decline")!.click())
    expect(answer).toHaveBeenCalledWith("declined", question, undefined)
    expect(page.button("Declined")).toBeDefined()
    expect(page.button("Send answers")).toBeDefined()
  } finally {
    await page.unmount()
  }
})

test("the run behind a waiting prompt can still be stopped", async () => {
  const request: ApprovalRequest = { sessionId: "stopping", requestId: "req", branchId: "main", reason: "Run the tests", call: { name: "exec", input: { command: "cargo test" } } }
  const stop = vi.spyOn(chat, "stop").mockResolvedValue()
  const page = await mount(sessionOf("stopping", { approvals: [request] }))
  try {
    expect(page.host.querySelector(".rw-prompt")).not.toBeNull()
    const control = page.host.querySelector<HTMLButtonElement>(".rw-prompt-stop button")!
    expect(control.textContent).toBe("Stop response")
    await act(async () => control.click())
    expect(stop).toHaveBeenCalledExactlyOnceWith("stopping", "main")
  } finally {
    await page.unmount()
  }
})

test("an arriving approval closes the permission menu and its Full access action saves before allowing", async () => {
  const request: ApprovalRequest = { sessionId: "approval-permission", requestId: "approve-exec", branchId: "main",
    reason: "Starting processes requires approval", call: { name: "exec", input: { command: "pwd; ls" } } }
  const policy = { preset: "workspace-write" as const, allowedTools: [], disallowedTools: ["write"] }
  const session = sessionOf(request.sessionId, { permission: policy, methods: ["session.permission.get", "session.permission.update"] })
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method) => {
    if (method === "session.permission.get") return { version: 3, policy }
    if (method === "session.permission.update") throw new RpcError(-32000, "Policy changed", "permission_conflict")
    throw new Error(`Unexpected RPC: ${method}`)
  })
  const page = await mount(session)
  const press = (label: string) => act(async () => page.button(label)!.click())
  const sent = () => call.mock.calls.map(([method, params]) => [method, params])
  try {
    const trigger = page.host.querySelector<HTMLButtonElement>('button[aria-label$=": Workspace write"]')!
    await act(async () => trigger.click())
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Full access")
    await page.render({ ...session, approvals: [request] })
    expect(document.querySelector('[role="dialog"]')).toBeNull()
    await press("Full access…")
    await press("Cancel")
    expect(sent()).toEqual([])
    await press("Full access…")
    await press("Enable Full access and allow")
    expect(page.host.querySelector('[role="alert"]')).not.toBeNull()
    const line = { sessionId: request.sessionId, branchId: "main" }
    const get = ["session.permission.get", line]
    const update = ["session.permission.update", { ...line, expectedVersion: 3, policy: { ...policy, preset: "full-access" } }]
    expect(sent()).toEqual([get, update, get])
    call.mockClear()
    call.mockImplementation(async (method) => {
      if (method === "session.permission.get") return { version: 3, policy }
      if (method === "session.permission.update") return 4
      if (method === "approval.respond") return
      throw new Error(`Unexpected RPC: ${method}`)
    })
    await press("Enable Full access and allow")
    expect(sent()).toEqual([get, update, ["approval.respond", { ...line, requestId: request.requestId, decision: "allow" }]])
  } finally {
    await page.unmount()
  }
})
