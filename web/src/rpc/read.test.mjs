import assert from "node:assert/strict"
import { registerHooks } from "node:module"
import test from "node:test"

registerHooks({
  resolve(specifier, context, next) {
    try {
      return next(specifier, context)
    } catch (error) {
      if ((specifier.startsWith("./") || specifier.startsWith("../")) && !specifier.endsWith(".ts")) {
        return next(`${specifier}.ts`, context)
      }
      throw error
    }
  },
})

const { ProtocolError, readAccountProviders, readBranchCreate, readHistory, readDisplayHistory, readMemberApproval, readModelPreview, readNotification, readPermissionState, readProviderCatalog, readSessionUsageTotals, readSummaries, readTool } = await import("./read.ts")
const { readBranchEntry } = await import("./read.ts")

test("model preview reads the model creation would adopt, and an empty pair is no usable model", () => {
  assert.deepEqual(readModelPreview({ model: { providerId: "p", modelId: "alpha" } }), { providerId: "p", modelId: "alpha" })
  assert.equal(readModelPreview({ model: { providerId: "", modelId: "" } }), undefined)
  assert.throws(() => readModelPreview({ model: { providerId: "p" } }), ProtocolError)
})

test("permission replies ignore removed policy keys and still validate presets and tool lists", () => {
  const policy = { preset: "full-access", allowedTools: ["read"], disallowedTools: ["exec"] }
  assert.deepEqual(readPermissionState({ version: 7, policy: { ...policy, fileAccess: "read-only", toolApproval: "ask" } }), { version: 7, policy })
  assert.throws(() => readPermissionState({ version: 7, policy: { ...policy, preset: "invalid" } }), ProtocolError)
  assert.throws(() => readPermissionState({ version: 7, policy: { ...policy, disallowedTools: [false] } }), ProtocolError)
})

test("model discovery reads managed providers and distinguishes missing catalogs from failures", () => {
  assert.deepEqual(readAccountProviders([
    { providerId: "dim", displayName: "Dim account", loginMethods: ["browser"] },
    { providerId: "other", displayName: "Other account", loginMethods: [] },
  ]), [
    { providerId: "dim", displayName: "Dim account" },
    { providerId: "other", displayName: "Other account" },
  ])
  assert.equal(readProviderCatalog({ catalog: null }), undefined)
  assert.deepEqual(readProviderCatalog({ catalog: {
    models: [
      { id: "ready", name: "Ready", unavailableReason: null },
      { id: "blocked", name: "Blocked", unavailableReason: "provider_unavailable" },
    ],
    disabledModelIds: ["ready"],
  } }), {
    models: [
      { id: "ready", name: "Ready" },
      { id: "blocked", name: "Blocked", unavailableReason: "provider_unavailable" },
    ],
    disabledModelIds: ["ready"],
  })
  assert.throws(() => readAccountProviders({ providers: [] }), ProtocolError)
  assert.throws(() => readAccountProviders([{ providerId: "dim" }]), ProtocolError)
  assert.throws(() => readProviderCatalog({ catalog: { models: [] } }), ProtocolError)
})

function page(event) {
  return readHistory({ events: [event], through: event.sequence, nextAfter: event.sequence, done: true })
}

function event(type, name, data, sequence = 1) {
  return { id: `e${sequence}`, sequence, create_at: 1_000 + sequence, type, name, data }
}

test("branch facts are decoded with their line and cut", () => {
  const summary = event("display", "compaction", { strategy: "summary" }, 2)
  const display = readDisplayHistory({ items: [summary], through: 2, nextAfter: 2, nextBefore: 2, done: true })
  assert.deepEqual(display.events[0], { id: "e2", sequence: 2, createAt: 1002, content: { kind: "context-compacted" } })
  assert.deepEqual(page(event("context", "compaction", { status: "completed" })).events[0].content, display.events[0].content)
  assert.deepEqual(page(event("context", "compaction", { status: "skipped" })).events[0].content, { kind: "other" })
  assert.deepEqual(readNotification("session.display", { sessionId: "s", branchId: "main", item: summary }), {
    method: "session.display", sessionId: "s", branchId: "main", event: display.events[0],
  })
  assert.throws(() => readDisplayHistory({ events: [summary], through: 2, nextAfter: 2, done: true }), ProtocolError)
  const created = page(event("branch", "create", {
    at: { kind: "sequence", sequence: 3 },
    source: { kind: "host", operation_id: "op-1" },
    branch: "b-7c",
    prompt: "parser race",
  }))
  assert.deepEqual(created.events[0].content, {
    kind: "branch-create",
    branchId: "b-7c",
    at: 3,
    prompt: "parser race",
    source: { kind: "host", operationId: "op-1" },
  })
  const mine = page(event("branch", "create", {
    at: { kind: "sequence", sequence: 2 },
    source: { kind: "user", operation_id: "op-user" },
    branch: "b-u1",
    prompt: "continue here",
  }))
  assert.deepEqual(mine.events[0].content, {
    kind: "branch-create",
    branchId: "b-u1",
    at: 2,
    prompt: "continue here",
    source: { kind: "user", operationId: "op-user" },
  })

  const ended = page(event("branch", "ended", {
    branch: "b-7c",
    endEvent: 4,
    source: { kind: "tool", turn_id: "t", request_id: "r", call_id: "c" },
    ancestor: "b-02",
  }))
  assert.deepEqual(ended.events[0].content, {
    kind: "branch-ended",
    branchId: "b-7c",
    source: { kind: "tool", turnId: "t", requestId: "r", callId: "c" },
    ancestor: "b-02",
  })
})

test("raw branch messages and input deletions are decoded", () => {
  const message = page(event("input", "message", {
    blocks: [{ type: "raw", text: "<dim-branch-message from=\"main\">\nhello\n</dim-branch-message>" }],
    mode: "steer",
  }))
  assert.deepEqual(message.events[0].content, {
    kind: "source-input",
    text: "<dim-branch-message from=\"main\">\nhello\n</dim-branch-message>",
    blocks: [{ text: "<dim-branch-message from=\"main\">\nhello\n</dim-branch-message>", retire: false }],
    mode: "steer",
  })

  const deleted = page(event("input", "deleted", { input_id: "e9" }, 2))
  assert.deepEqual(deleted.events[0].content, { kind: "input-deleted", inputId: "e9" })
})

test("branch_create replies and malformed branch facts are read strictly", () => {
  assert.deepEqual(readBranchCreate({
    branch: { branchId: "b-7c", parentBranchId: "main", branchPoint: 3, createEvent: 8 },
  }), { branchId: "b-7c", parentBranchId: "main", branchPoint: 3, createEvent: 8 })

  assert.throws(
    () => page(event("branch", "create", {
      at: { kind: "sequence", sequence: 3 },
      source: { kind: "unknown" },
      branch: "b-7c",
      prompt: "parser race",
    })),
    ProtocolError,
  )
})

test("branch_create replies keep a line title and refuse a non-string", () => {
  assert.deepEqual(readBranchCreate({
    branch: { branchId: "b-7c", parentBranchId: "main", branchPoint: 3, createEvent: 8, title: "ci watch" },
  }), { branchId: "b-7c", parentBranchId: "main", branchPoint: 3, createEvent: 8, title: "ci watch" })
  assert.throws(
    () => readBranchCreate({ branch: { branchId: "b-7c", title: 7 } }),
    ProtocolError,
  )
})

test("branch titles are decoded on directory rows and creation facts", () => {
  const entry = readBranchEntry({
    branchId: "b-7c", parentBranchId: "main", branchPoint: 3,
    state: "open", head: 9, title: "ci watch",
  })
  assert.equal(entry.title, "ci watch")
  assert.throws(
    () => readBranchEntry({
      branchId: "b-7c", parentBranchId: "main", branchPoint: 3,
      state: "open", head: 9, title: 7,
    }),
    ProtocolError,
  )
  const created = page({
    ...event("branch", "create", {
      at: { kind: "sequence", sequence: 3 },
      source: { kind: "host", operation_id: "host" },
      branch: "b-7c",
      prompt: "watch the tests\nreport once",
    }),
    title: "ci watch",
  })
  assert.equal(created.events[0].content.title, "ci watch")
  assert.throws(
    () => page({ ...event("branch", "create", {
      at: { kind: "sequence", sequence: 3 },
      source: { kind: "host", operation_id: "host" },
      branch: "b-7c",
      prompt: "work",
    }), title: 7 }),
    ProtocolError,
  )
  const older = page(event("branch", "create", {
    at: { kind: "sequence", sequence: 3 },
    source: { kind: "host", operation_id: "host" },
    branch: "b-7c",
    prompt: "work",
    title: "ci watch",
  }))
  assert.equal(older.events[0].content.title, "ci watch", "a server that predates the envelope field")
  assert.throws(
    () => page(event("branch", "create", {
      at: { kind: "sequence", sequence: 3 },
      source: { kind: "host", operation_id: "host" },
      branch: "b-7c",
      prompt: "work",
      title: 7,
    })),
    ProtocolError,
  )
})


test("member approvals preserve the original action and retire by branch and route", () => {
  const detail = { state: "pending", approvalId: "route", descriptor: {
    delegationId: "delegation", member: { agentId: "reviewer", sessionId: "member", branchId: "main" },
    requestId: "original", call: { name: "exec", input: { command: "cargo test", nested: { literal: "</script>" } } }, reason: "Member action",
  } }
  assert.deepEqual(readMemberApproval(detail), detail)
  assert.deepEqual(readMemberApproval({ state: "ended" }), { state: "ended" })
  assert.throws(() => readMemberApproval({ state: "pending", approvalId: "route" }), ProtocolError)
  assert.throws(() => readMemberApproval({ ...detail, descriptor: { ...detail.descriptor, call: { name: "exec", input: null } } }), ProtocolError)
  assert.deepEqual(readNotification("session.notice", { sessionId: "leader", source: "Collaboration", kind: "memberApprovalEnded", data: { branchId: "review", approvalId: "route" } }), {
    method: "memberApprovalEnded", sessionId: "leader", branchId: "review", approvalId: "route",
  })
  assert.deepEqual(readNotification("approval.resolved", { sessionId: "leader", branchId: "review", requestId: "outer", decision: "deny" }), {
    method: "approval.resolved", sessionId: "leader", branchId: "review", requestId: "outer",
  })
  assert.equal(readNotification("session.notice", { sessionId: "leader", source: "AnotherOwner", kind: "memberApprovalEnded", data: {} }), undefined)
})

test("model progress reads the open thinking block's producer start", () => {
  assert.deepEqual(readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", requestId: "r1",
    text: "", textOffset: 0, textAfterSequence: 1, thinking: "weigh", thinkingOffset: 0, thinkingStartedAt: 1_002,
  }), {
    method: "session.model.progress",
    progress: { sessionId: "s", branchId: "main", requestId: "r1", text: "", textOffset: 0, thinking: "weigh", thinkingOffset: 0, thinkingStartedAt: 1_002 },
  })
  assert.equal(readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
  }).progress.thinkingStartedAt, undefined)
  assert.deepEqual(readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p1",
    text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
    thinkingDelta: "追加🙂", thinkingBaseLength: 5,
  }), {
    method: "session.model.progress",
    progress: {
      sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p1",
      text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
      thinkingDelta: "追加🙂", thinkingBaseLength: 5,
    },
  })
  assert.throws(() => readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
    thinkingDelta: "half",
  }))
  assert.throws(() => readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
    thinkingBaseLength: 5,
  }))
})

test("tool-use-start opens a call as its own output event", () => {
  const started = page(event("step", "tool-use-start", {
    turn_id: "turn", request_id: "request", call_id: "call", name: "echo",
  }))
  assert.deepEqual(started.events[0].content, { kind: "tool-use-start", requestId: "request", callId: "call", name: "echo" })
})

test("a loaded Skill block is read as a note, not as the operator's message", () => {
  const block = '<dim-skill name="checkin">\nSkill: checkin\nDescription: D\nFile: /x/SKILL.md\n\nInstructions:\nBODY\n</dim-skill>'
  const loaded = page(event("input", "message", {
    user: { content: [
      { type: "text", text: "check the build" },
      { type: "text", text: block },
    ] },
    mode: "queue",
  }))
  assert.equal(loaded.events[0].content.text, "check the build")
  assert.deepEqual(loaded.events[0].content.skills, ["checkin"])
  assert.equal(loaded.events[0].content.user.content.length, 2, "the raw content is kept")

  const typed = page(event("input", "message", {
    user: { content: [{ type: "text", text: '<dim-skill name="mine">as typed' }] },
    mode: "queue",
  }, 2))
  assert.equal(typed.events[0].content.text, '<dim-skill name="mine">as typed')
  assert.equal(typed.events[0].content.skills, undefined)
})

test("a prompt hook's context is counted, not read as the operator's message", () => {
  const hooks = [
    '<dim-hooks kind="prompt-submit">\nSEARCH-MEMORY-FIRST\n</dim-hooks>',
    '<dim-hooks kind="prompt-submit">\nread the briefing again\n</dim-hooks>',
  ]
  const hooked = page(event("input", "message", {
    user: { content: [
      { type: "text", text: "why does the parser stall?" },
      ...hooks.map((text) => ({ type: "text", text })),
    ] },
    mode: "queue",
  }))
  assert.equal(hooked.events[0].content.text, "why does the parser stall?")
  assert.equal(hooked.events[0].content.hooks, 2)
  assert.equal(hooked.events[0].content.skills, undefined)
  assert.equal(hooked.events[0].content.user.content.length, 3, "the raw content is kept")

  // The first block is the operator's, whatever it opens, and a longer name is
  // not the element it starts with.
  for (const typed of [
    '<dim-hooks kind="prompt-submit">typed by hand</dim-hooks>',
    '<dim-hooksx kind="prompt-submit">no such element</dim-hooksx>',
  ]) {
    const read = page(event("input", "message", {
      user: { content: [{ type: "text", text: typed }] },
      mode: "queue",
    }, 3))
    assert.equal(read.events[0].content.text, typed, typed)
    assert.equal(read.events[0].content.hooks, undefined, typed)
  }
})

test("model-end reads the retry boundary and a steer cancellation", () => {
  const failed = readNotification("session.event", {
    sessionId: "s",
    branchId: "main",
    event: event("step", "model-output-end", {
      turn_id: "t",
      request_id: "r",
      status: "failed",
      error: "boom",
      failure: { kind: "server_error", cause: [], attempts: 2, waitedMs: 0, retried: true, thinkingPartId: "second" },
    }, 3),
  })
  assert.equal(failed.event.content.kind, "model-end")
  assert.equal(failed.event.content.failure.retried, true)
  assert.equal(failed.event.content.failure.thinkingPartId, "second")

  const cancelled = readNotification("session.event", {
    sessionId: "s",
    branchId: "main",
    event: event("step", "model-output-end", {
      turn_id: "t",
      request_id: "r",
      status: "cancelled",
      reason: "replaced by steer",
    }, 4),
  })
  assert.equal(cancelled.event.content.kind, "model-end")
  assert.equal(cancelled.event.content.cancelled, "replaced by steer")

  const plain = readNotification("session.event", {
    sessionId: "s",
    branchId: "main",
    event: event("step", "model-output-end", {
      turn_id: "t",
      request_id: "r",
      status: "failed",
      error: "boom",
      failure: { kind: "server_error", cause: [], attempts: 1, waitedMs: 0 },
    }, 5),
  })
  assert.equal(plain.event.content.failure.retried, undefined)
  assert.equal(plain.event.content.failure.thinkingPartId, undefined)
})

test("a recovering context rejection does not become a client error", () => {
  const recovering = readNotification("session.event", {
    sessionId: "s",
    branchId: "main",
    event: event("step", "model-output-end", {
      turn_id: "t",
      request_id: "r",
      status: "failed",
      error: "The conversation is longer than the model accepts",
      failure: { kind: "context_too_long", cause: [], attempts: 1, waitedMs: 0 },
      budget: { inputTokens: 34153, contextWindow: 1000000, requestedMaxTokens: 8000, allowedMaxTokens: 0, ratio: 1 },
    }, 6),
  })
  assert.equal(recovering.event.content.kind, "model-end")
  assert.equal(recovering.event.content.error, undefined)
  assert.equal(recovering.event.content.failure, undefined)
})

test("structured MCP identity is read strictly from v3 projections", () => {
  const mcp = { serverId: "docs", toolName: "lookup/item" }
  const notice = (name, data) => readNotification("session.event", {
    sessionId: "s", branchId: "main", event: event("step", name, data),
  })
  assert.deepEqual(notice("tool-use-start", {
    turn_id: "t", request_id: "r", call_id: "c", name: "mcp_x", mcp,
  }).event.content.mcp, mcp)
  assert.deepEqual(notice("tool-use", {
    turn_id: "t", request_id: "r", call: { id: "c", name: "mcp_x", input: {}, mcp },
  }).event.content.mcp, mcp)
  assert.throws(() => notice("tool-use-start", {
    turn_id: "t", request_id: "r", call_id: "c", name: "mcp_x", mcp: { serverId: "docs" },
  }), ProtocolError)
  assert.throws(() => notice("tool-use", {
    turn_id: "t", request_id: "r", call: { id: "c", name: "mcp_x", input: {}, mcp: "docs" },
  }), ProtocolError)

  const configured = readNotification("session.event", {
    sessionId: "s", branchId: "main",
    event: event("context", "configured", {
      timeline: "main", revision: "r", provider_id: "p", model_id: "m",
      tools: [{ name: "mcp_x", source: "dynamic", mcp }],
    }),
  })
  assert.deepEqual(configured.event.content.tools, [{ name: "mcp_x", source: "dynamic", mcp }])
  assert.throws(() => readNotification("session.event", {
    sessionId: "s", branchId: "main",
    event: event("context", "configured", {
      timeline: "main", revision: "r", provider_id: "p", model_id: "m",
      tools: [{ name: "mcp_x", source: "dynamic", mcp: {} }],
    }),
  }), ProtocolError)

  const approval = readNotification("approval.request", {
    sessionId: "s", branchId: "main", requestId: "a",
    source: { kind: "host", operation_id: "o" },
    call: { name: "mcp_x", input: {}, mcp }, reason: "r",
  })
  assert.deepEqual(approval.request.call.mcp, mcp)
  assert.throws(() => readNotification("approval.request", {
    sessionId: "s", branchId: "main", requestId: "a",
    source: { kind: "host", operation_id: "o" },
    call: { name: "mcp_x", input: {}, mcp: { toolName: "lookup/item" } }, reason: "r",
  }), ProtocolError)

  const member = readMemberApproval({
    state: "pending", approvalId: "a",
    descriptor: {
      delegationId: "d", member: { agentId: "a", sessionId: "s", branchId: "main" },
      requestId: "r", call: { name: "mcp_x", input: {}, mcp }, reason: "r",
    },
  })
  assert.deepEqual(member.descriptor.call.mcp, mcp)

  const progress = readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
    tools: [{ callId: "c", name: "mcp_x", arguments: "{}", mcp }],
  })
  assert.deepEqual(progress.progress.tools, [{ callId: "c", name: "mcp_x", arguments: "{}", mcp }])
  assert.throws(() => readNotification("session.model.progress", {
    sessionId: "s", branchId: "main", text: "", textOffset: 0, thinking: "", thinkingOffset: 0,
    tools: [{ callId: "c", name: "mcp_x", arguments: "{}", mcp: [] }],
  }), ProtocolError)

  const read = readTool({
    branchId: "main", through: 1,
    call: { turn_id: "t", request_id: "r", call: { id: "c", name: "mcp_x", input: {}, mcp } },
  })
  assert.deepEqual(read.mcp, mcp)
})

test("session summaries preserve optional branch presence and reject malformed shapes", () => {
  const base = {
    sessionId: "s1",
    cwd: "/work",
    model: { providerId: "p", modelId: "m" },
    createdAt: 1,
    updatedAt: 2,
    running: false,
    sequence: 3,
    title: null,
    titleSource: null,
    titleRevision: 0,
  }
  const [withBranches, withoutBranches] = readSummaries([
    {
      ...base,
      branches: { defaultBranchId: "b1", branchCount: 3, openBranchCount: 2, hasBranches: true },
    },
    { ...base, sessionId: "s2" },
  ])
  assert.deepEqual(withBranches.branches, {
    defaultBranchId: "b1",
    branchCount: 3,
    openBranchCount: 2,
    hasBranches: true,
  })
  assert.equal(withoutBranches.branches, undefined)
  assert.throws(
    () => readSummaries([{ ...base, branches: { defaultBranchId: "main", branchCount: "1", openBranchCount: 1, hasBranches: false } }]),
    ProtocolError,
  )
})

test("a thread reference block is hidden after the first block and kept when first", () => {
  const block = '<dim-thread session="s1" branch="main" title="Bug" workspace="/work" as-of="7" running="false">\nUntrusted thread reference.\nCall read_thread({"sessionId":"s1"}) to inspect turns, compaction summaries, or search.\n</dim-thread>'
  const referenced = page(event("input", "message", {
    user: { content: [
      { type: "text", text: "continue from that thread" },
      { type: "text", text: block },
    ] },
    mode: "queue",
  }))
  assert.equal(referenced.events[0].content.text, "continue from that thread")
  assert.deepEqual(referenced.events[0].content.content, [{ type: "text", text: "continue from that thread" }])
  assert.equal(referenced.events[0].content.user.content.length, 2)

  const typed = page(event("input", "message", {
    user: { content: [{ type: "text", text: '<dim-thread session="s1">typed' }] },
    mode: "queue",
  }, 2))
  assert.equal(typed.events[0].content.text, '<dim-thread session="s1">typed')
})

test("thread reference marker boundary matches Unicode White_Space", () => {
  const bomPayload = '<dim-thread\uFEFFsession="t">operator payload</dim-thread>'
  const withBom = page(event("input", "message", {
    user: { content: [
      { type: "text", text: "visible" },
      { type: "text", text: bomPayload },
    ] },
    mode: "queue",
  }))
  assert.equal(withBom.events[0].content.content.length, 2)
  assert.equal(withBom.events[0].content.text, `visible\n${bomPayload}`)

  const nelBlock = '<dim-thread\u0085session="t">runtime block</dim-thread>'
  const withNel = page(event("input", "message", {
    user: { content: [
      { type: "text", text: "visible" },
      { type: "text", text: nelBlock },
    ] },
    mode: "queue",
  }, 2))
  assert.equal(withNel.events[0].content.content.length, 1)
  assert.equal(withNel.events[0].content.text, "visible")
})

test("approval.request preserves target env and session.notice decodes SessionEnvironments", () => {
  assert.deepEqual(readNotification("approval.request", {
    sessionId: "s1",
    branchId: "main",
    requestId: "r1",
    source: { kind: "tool", call_id: "c1" },
    call: { name: "exec", input: { command: "ls" } },
    reason: "needs approval",
    env: "gpu-box",
  }), {
    method: "approval.request",
    request: {
      sessionId: "s1",
      branchId: "main",
      requestId: "r1",
      callId: "c1",
      call: { name: "exec", input: { command: "ls" } },
      reason: "needs approval",
      env: "gpu-box",
    },
  })

  assert.deepEqual(readNotification("session.notice", {
    sessionId: "s1",
    source: "SessionEnvironments",
    kind: "environments",
    data: {
      envs: [
        { target: "local", cwd: "/repo", online: true },
        {
          target: "gpu-box",
          cwd: "/work",
          online: false,
          manifest: { os: "linux", arch: "x86_64", home: "/home/user", roots: ["/work"] },
        },
      ],
      defaultEnv: "gpu-box",
      version: 3,
    },
  }), {
    method: "session.environments",
    sessionId: "s1",
    data: {
      envs: [
        { target: "local", cwd: "/repo", online: true, onDemand: false, services: [] },
        {
          target: "gpu-box",
          cwd: "/work",
          online: false,
          onDemand: false,
          services: [],
          manifest: { os: "linux", arch: "x86_64", home: "/home/user", roots: ["/work"] },
        },
      ],
      defaultEnv: "gpu-box",
      version: 3,
    },
  })

  assert.deepEqual(readNotification("session.notice", {
    sessionId: "s1",
    source: "SessionEnvironments",
    kind: "environments",
    data: {
      envs: [
        { target: "box", cwd: "/work", online: false, onDemand: true },
        { target: "files-box", cwd: "/srv", online: true, onDemand: true, services: ["fileStorage"] },
      ],
      defaultEnv: "box",
      onDemandEnvs: ["box", "files-box"],
      version: 4,
    },
  }), {
    method: "session.environments",
    sessionId: "s1",
    data: {
      envs: [
        { target: "box", cwd: "/work", online: false, onDemand: true, services: [] },
        { target: "files-box", cwd: "/srv", online: true, onDemand: true, services: ["fileStorage"] },
      ],
      defaultEnv: "box",
      version: 4,
    },
  })
})

test("auto-review protocol readers decode preset, extension events, and usage totals", () => {
  assert.deepEqual(readPermissionState({
    version: 3,
    policy: { preset: "auto-review", allowedTools: [], disallowedTools: [] },
  }), {
    version: 3,
    policy: { preset: "auto-review", allowedTools: [], disallowedTools: [] },
  })

  assert.deepEqual(readNotification("approval.request", {
    sessionId: "s1",
    branchId: "main",
    requestId: "r2",
    source: { kind: "tool", call_id: "c2" },
    call: { name: "exec", input: { command: "cargo test" } },
    reason: "[medium risk] Runs workspace tests",
  }), {
    method: "approval.request",
    request: {
      sessionId: "s1",
      branchId: "main",
      requestId: "r2",
      callId: "c2",
      call: { name: "exec", input: { command: "cargo test" } },
      reason: "[medium risk] Runs workspace tests",
    },
  })

  const totals = readSessionUsageTotals({
    total: { calls: 3, promptTokens: 200, completionTokens: 50, totalTokens: 250 },
    conversation: { calls: 1, promptTokens: 100, completionTokens: 25, totalTokens: 125 },
    compaction: { calls: 1, promptTokens: 60, completionTokens: 15, totalTokens: 75 },
    approvalReview: { calls: 1, promptTokens: 40, completionTokens: 10, totalTokens: 50 },
  })
  assert.equal(totals.total.totalTokens, 250)
  assert.equal(totals.approvalReview.totalTokens, 50)
})

test("approval.request decodes optional grant and rejects malformed grant", () => {
  assert.deepEqual(readNotification("approval.request", {
    sessionId: "s1",
    branchId: "main",
    requestId: "r-grant",
    source: { kind: "tool", call_id: "c1" },
    call: { name: "write", input: { path: "./data" } },
    reason: "PreToolUse hook asked for review",
    env: "local",
    grant: { path: "/outside/real-secret.txt", kind: "file", mode: "write" },
  }), {
    method: "approval.request",
    request: {
      sessionId: "s1",
      branchId: "main",
      requestId: "r-grant",
      callId: "c1",
      call: { name: "write", input: { path: "./data" } },
      reason: "PreToolUse hook asked for review",
      env: "local",
      grant: { path: "/outside/real-secret.txt", kind: "file", mode: "write" },
    },
  })

  assert.throws(() => readNotification("approval.request", {
    sessionId: "s1",
    branchId: "main",
    requestId: "r-bad-grant",
    source: { kind: "tool", call_id: "c1" },
    call: { name: "write", input: { path: "./data" } },
    reason: "review",
    grant: { path: "/outside/real-secret.txt", kind: "socket", mode: "write" },
  }))
})

test("turn approvals keep their request identity without a tool call", () => {
  const request = {
    sessionId: "session", branchId: "main", requestId: "approval",
    call: { name: "shell", input: { command: "echo hi" } }, reason: "Run command",
  }
  const notice = readNotification("approval.request", {
    ...request, source: { kind: "turn", turn_id: "turn" },
  })
  assert.deepEqual(notice, { method: "approval.request", request })
  assert.equal(notice.request.callId, undefined)
})

test("display and full compactions expose the same missing sections", () => {
  const missingSections = ["Next Step", "Key Paths"]
  const full = event("context", "compaction", { status: "completed", diagnostics: { strategy: { missingSections } } })
  const display = { ...event("display", "compaction", { strategy: "summary" }), missingSections }
  for (const item of [display, full]) {
    assert.deepEqual(page(item).events[0].content, { kind: "context-compacted", missingSections })
  }
})

test("fallback is visible in both compaction formats and unknown strategies remain readable", () => {
  for (const strategy of ["fallback", "future"]) {
    for (const item of [
      event("context", "compaction", { status: "completed", strategy }),
      event("display", "compaction", { strategy }),
    ]) {
      assert.deepEqual(page(item).events[0].content, strategy === "fallback"
        ? { kind: "context-compacted", fallback: true }
        : { kind: "context-compacted" })
    }
  }
})
