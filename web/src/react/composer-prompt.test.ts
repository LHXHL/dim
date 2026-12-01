import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { expect, test, vi } from "vitest"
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
  HTMLElement.prototype.scrollIntoView = () => {}
  vi.spyOn(connection, "supports").mockImplementation(() => false)
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  await act(async () => root.render(createElement(Composer, {
    key: session.sessionId, connected: true, session, branchId: "main",
    actions: { newSession: vi.fn(), scheduled: vi.fn() },
  })))
  return {
    host,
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
