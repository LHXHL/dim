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
  if (!Range.prototype.getClientRects) Object.assign(Range.prototype, {
    getClientRects: () => [], getBoundingClientRect: () => new DOMRect(),
  })
})

import { ROOT_BRANCH_ID, type ApprovalRequest } from "../rpc/protocol"
import type { SessionView } from "../stores/chat"
import { Composer } from "./composer"
import { connection, sessions } from "./stores"

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

function makeSession(approval: ApprovalRequest): SessionView {
  const line = {
    status: "ready" as const,
    rows: [],
    model: undefined,
    running: false,
    stopping: false,
    retry: undefined,
    queued: [],
    error: "",
    lastTurnEnd: undefined,
    earlier: false,
    loadingEarlier: false,
    historyError: undefined,
  }
  return {
    ...line,
    sessionId: "s-1",
    defaultBranchId: ROOT_BRANCH_ID,
    sessionRunning: false,
    approvals: [approval],
    questions: [],
    methods: ["session.grants.add"],
    delegationRevision: 0,
    permission: undefined,
    permissionVersion: undefined,
    toolMode: undefined,
    environments: undefined,
    goal: undefined,
    lines: [],
    branches: {},
  }
}

describe("Approval resolved grant path", () => {
  let container: HTMLDivElement
  let root: Root

  beforeEach(() => {
    container = document.createElement("div")
    document.body.appendChild(container)
    root = createRoot(container)
    connection.hello = {
      instanceId: "test-daemon",
      serverVersion: "0.0.0-test",
      protocolVersion: 4,
      features: ["session.approval.grant", "workspace.grants.add"],
    }
    sessions.byId.set("s-1", {
      sessionId: "s-1",
      cwd: "/repo",
      createdAt: 1,
      updatedAt: 1,
      running: false,
      sequence: 0,
      title: "Session",
      titleSource: "manual",
      titleRevision: 1,
      model: { providerId: "p", modelId: "m" },
    })
  })

  afterEach(async () => {
    await act(async () => { root.unmount() })
    container.remove()
    sessions.byId.clear()
    connection.hello = undefined
  })

  async function renderApproval(approval: ApprovalRequest) {
    await act(async () => {
      root.render(createElement(Composer, {
        session: makeSession(approval),
        connected: true,
        branchId: ROOT_BRANCH_ID,
        actions: { newSession: vi.fn(), scheduled: vi.fn(), settings: vi.fn() },
      }))
    })
  }

  it("shows the resolved grant path when a symlink differs and a hook replaced the reason", async () => {
    await renderApproval({
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      requestId: "req-hook",
      call: { name: "write", input: { path: "./data", content: "hello" } },
      reason: "PreToolUse hook asked for confirmation",
      env: "local",
      grant: { path: "/outside/real-secret.txt", kind: "file", mode: "write" },
    })
    const card = container.querySelector(".rw-approval")
    expect(card?.textContent).toContain("PreToolUse hook asked for confirmation")
    expect(card?.querySelector(".rw-approval-resolved")?.textContent).toBe(
      "Resolves to: /outside/real-secret.txt",
    )
  })

  it("shows the resolved grant path when auto-review replaced the reason", async () => {
    await renderApproval({
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      requestId: "req-auto",
      call: { name: "request_resource_access", input: { path: "./data", kind: "dir", mode: "read", reason: "inspect" } },
      reason: "[medium risk] Requests read access behind symlink",
      env: "local",
      grant: { path: "/outside/real-dir", kind: "dir", mode: "read" },
    })
    const card = container.querySelector(".rw-approval")
    expect(card?.textContent).toContain("[medium risk] Requests read access behind symlink")
    expect(card?.querySelector(".rw-approval-resolved")?.textContent).toBe(
      "Resolves to: /outside/real-dir",
    )
  })

  it("omits the resolved path line when grant is absent or matches the call path", async () => {
    await renderApproval({
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      requestId: "req-same",
      call: { name: "write", input: { path: "/outside/same.txt", content: "hello" } },
      reason: "PreToolUse hook asked for confirmation",
      env: "local",
      grant: { path: "/outside/same.txt", kind: "file", mode: "write" },
    })
    expect(container.querySelector(".rw-approval-resolved")).toBeNull()

    await renderApproval({
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      requestId: "req-remote",
      call: { name: "write", input: { path: "./data", content: "hello" } },
      reason: "Remote write",
      env: "e2b-1",
    })
    expect(container.querySelector(".rw-approval-resolved")).toBeNull()
  })

  it("strips Windows verbatim prefixes and sanitizes control and bidi characters", async () => {
    await renderApproval({
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      requestId: "req-win-same",
      call: { name: "write", input: { path: "C:\\work\\note.txt", content: "hello" } },
      reason: "PreToolUse hook asked for confirmation",
      env: "local",
      grant: { path: "\\\\?\\C:\\work\\note.txt", kind: "file", mode: "write" },
    })
    expect(container.querySelector(".rw-approval-resolved")).toBeNull()

    await renderApproval({
      sessionId: "s-1",
      branchId: ROOT_BRANCH_ID,
      requestId: "req-win-diff",
      call: { name: "write", input: { path: "C:\\work\\link.txt", content: "hello" } },
      reason: "PreToolUse hook asked for confirmation",
      env: "local",
      grant: { path: "\\\\?\\C:\\outside\\\u202esecret\n\u0007.txt\u2069", kind: "file", mode: "write" },
    })
    expect(container.querySelector(".rw-approval-resolved")?.textContent).toBe(
      "Resolves to: C:\\outside\\secret .txt",
    )
  })
})
