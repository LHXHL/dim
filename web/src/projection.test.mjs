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

const { Projection } = await import("./projection.ts")

function event(sequence, content) {
  return { id: `e${sequence}`, sequence, createAt: 1_000 + sequence, content }
}

test("a user message carries the cut a child line opens at", () => {
  const projection = new Projection()
  projection.apply(event(5, { kind: "input", text: "try RwLock\nfor the cache lock", content: [{ type: "text", text: "try RwLock\nfor the cache lock" }], blocks: [] }))
  projection.apply(event(6, {
    kind: "branch-create",
    branchId: "b-7c",
    at: 4,
    prompt: "parser race",
    source: { kind: "host", operationId: "op" },
  }))

  const [user, line] = projection.rows
  assert.equal(user.kind, "user")
  assert.equal(user.sequence, 5)
  assert.equal(user.cut, 4)
  assert.equal(line.kind, "line")
  assert.equal(line.branchId, "b-7c")
  assert.equal(line.purpose, "parser race")
  assert.equal(line.before, "try RwLock")
  assert.equal(line.failed, undefined)

  projection.apply(event(7, {
    kind: "branch-create-failed",
    branchId: "b-7c",
    status: "failed",
    error: "boom",
  }))
  assert.equal(projection.rows[1].failed, true)
})

test("a thought settles with the span of its block, not the time to its first event", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "model-start", requestId: "r1" }))
  projection.apply(event(2, { kind: "thinking", requestId: "r1", delta: "weigh" }))
  assert.equal(projection.rows[0].kind, "thinking")
  assert.equal(projection.rows[0].streaming, true)
  assert.equal(projection.rows[0].elapsedMs, undefined)

  projection.apply(event(5, { kind: "text", requestId: "r1", delta: "answer" }))
  const thought = projection.rows[0]
  assert.equal(thought.streaming, false)
  assert.equal(thought.elapsedMs, 3)
})

test("a thought opened only by progress settles from its producer start", () => {
  const projection = new Projection()
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: "", textOffset: 0, thinking: "weigh", thinkingOffset: 0, thinkingStartedAt: 1_002 })
  assert.equal(projection.rows[0].kind, "thinking")
  assert.equal(projection.rows[0].text, "weigh")
  assert.equal(projection.rows[0].elapsedMs, undefined)

  projection.apply(event(5, { kind: "model-end", requestId: "r1" }))
  assert.equal(projection.rows[0].streaming, false)
  assert.equal(projection.rows[0].elapsedMs, 3)
})

test("a coalesced clear rebuilds the replaced attempt's thought row", () => {
  const projection = new Projection()
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "first", text: "", textOffset: 0, thinking: "failed attempt", thinkingOffset: 0, thinkingStartedAt: 1_000 })
  const first = projection.rows[0]
  assert.equal(first.kind, "thinking")
  // The clear frame was coalesced away; the next notice is the new attempt's.
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "second", text: "", textOffset: 0, thinking: "a longer successful thought", thinkingOffset: 0, thinkingStartedAt: 1_002 })
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.notEqual(thoughts[0].key, first.key, "the rebuilt thought row has a new identity")
  assert.equal(thoughts[0].text, "a longer successful thought")

  projection.apply({ id: "second", sequence: 4, createAt: 1_003, content: { kind: "thinking", requestId: "r1", delta: "a longer successful thought" } })
  projection.apply(event(5, { kind: "text", requestId: "r1", delta: "Done." }))
  const thought = projection.rows.find((row) => row.kind === "thinking")
  assert.equal(thought.elapsedMs, 3, "the span starts at the new attempt")
})

test("a coalesced clear before text leaves no empty thought row", () => {
  const projection = new Projection()
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "first", text: "", textOffset: 0, thinking: "failed attempt", thinkingOffset: 0, thinkingStartedAt: 1_000 })
  // The clear frame was coalesced away; the next notice starts the new attempt's text.
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: "partial answer", textOffset: 0, thinking: "", thinkingOffset: 0 })
  projection.apply(event(5, { kind: "text", requestId: "r1", delta: "partial answer" }))
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 0, JSON.stringify(projection.rows))
  assert.equal(projection.rows.find((row) => row.kind === "assistant").text, "partial answer")
})

function failedThought() {
  return { sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "first", text: "", textOffset: 0, thinking: "failed attempt", thinkingOffset: 0, thinkingStartedAt: 1_000 }
}

test("a durable thought before the retry notice rebuilds the row", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "model-start", requestId: "r1" }))
  projection.progress(failedThought())
  const replaced = projection.rows[0]
  // The progress notice is coalesced; the retry's first committed thought arrives first.
  projection.apply({ id: "second", sequence: 2, createAt: 1_002, content: { kind: "thinking", requestId: "r1", delta: "a longer successful thought" } })
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.notEqual(thoughts[0].key, replaced.key, "the rebuilt thought row has a new identity")
  assert.equal(thoughts[0].text, "a longer successful thought")
  projection.apply(event(3, { kind: "text", requestId: "r1", delta: "Done." }))
  assert.equal(projection.rows.find((row) => row.kind === "thinking").elapsedMs, 1, "the span starts at the new attempt")
})

test("a durable text before the retry notice leaves no empty thought row", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "model-start", requestId: "r1" }))
  projection.progress(failedThought())
  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "answer" }))
  assert.equal(projection.rows.filter((row) => row.kind === "thinking").length, 0, JSON.stringify(projection.rows))
  assert.equal(projection.rows.find((row) => row.kind === "assistant").text, "answer")
})

test("a durable tool event before the retry notice leaves no empty thought row", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "model-start", requestId: "r1" }))
  projection.progress(failedThought())
  projection.apply(event(2, { kind: "tool-use-start", requestId: "r1", callId: "call", name: "echo" }))
  assert.equal(projection.rows.filter((row) => row.kind === "thinking").length, 0, JSON.stringify(projection.rows))
  projection.apply(event(3, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  const row = projection.rows.at(-1)
  assert.equal(row.kind, "error")
  assert.ok(!row.text.startsWith("The response above is incomplete."), row.text)

  const second = new Projection()
  second.apply(event(1, { kind: "model-start", requestId: "r1" }))
  second.progress(failedThought())
  second.apply(event(2, { kind: "tool-use", requestId: "r1", callId: "call", name: "echo", input: {} }))
  assert.equal(second.rows.filter((row) => row.kind === "thinking").length, 0, JSON.stringify(second.rows))
})

test("a stale progress snapshot does not reopen a replaced thought", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "model-start", requestId: "r1" }))
  const failed = failedThought()
  projection.progress(failed)
  projection.apply({ id: "second", sequence: 2, createAt: 1_002, content: { kind: "thinking", requestId: "r1", delta: "success" } })
  // The page replays its cached snapshot, still the replaced attempt's.
  projection.progress(failed)
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.equal(thoughts[0].text, "success", "the stale snapshot leaves the new attempt's thought alone")
})

test("a tool start settles a thought before its arguments arrive", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "thinking", requestId: "r1", delta: "weigh" }))
  projection.apply(event(3, { kind: "tool-use-start", requestId: "r1", callId: "call", name: "echo" }))
  assert.equal(projection.rows[0].streaming, false)
  assert.equal(projection.rows[0].elapsedMs, 1)

  projection.apply(event(50, { kind: "tool-use", requestId: "r1", callId: "call", name: "echo", input: {} }))
  assert.equal(projection.rows[0].elapsedMs, 1, "the completed call does not move the settled span")
})

test("a live answer keeps its row when its text commits", () => {
  const projection = new Projection()
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: "Hel", textOffset: 0, thinking: "", thinkingOffset: 0 })
  const live = projection.rows.filter((row) => row.kind === "assistant")
  assert.equal(live.length, 1)
  const key = live[0].key
  assert.equal(live[0].streaming, true)

  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "Hello" }))
  const committed = projection.rows.filter((row) => row.kind === "assistant")
  assert.deepEqual(committed.map((row) => [row.key, row.text, row.streaming]), [[key, "Hello", true]])

  projection.apply(event(3, { kind: "model-end", requestId: "r1" }))
  const settled = projection.rows.filter((row) => row.kind === "assistant")
  assert.deepEqual(settled.map((row) => [row.key, row.text, row.streaming]), [[key, "Hello", false]])
})

test("a live thought keeps its row when its text commits", () => {
  const projection = new Projection()
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: "", textOffset: 0, thinking: "weigh", thinkingOffset: 0, thinkingStartedAt: 1_000 })
  const live = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(live.length, 1)
  const key = live[0].key

  projection.apply(event(2, { kind: "thinking", requestId: "r1", delta: "weigh" }))
  const committed = projection.rows.filter((row) => row.kind === "thinking")
  assert.deepEqual(committed.map((row) => [row.key, row.text, row.streaming]), [[key, "weigh", true]])

  projection.apply(event(3, { kind: "text", requestId: "r1", delta: "answer" }))
  const settled = projection.rows.filter((row) => row.kind === "thinking")
  assert.deepEqual(settled.map((row) => [row.key, row.streaming]), [[key, false]])
})

test("an answer that continues after a tool call shows its new segment instead of an empty row", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "Write the file" }))
  projection.apply(event(3, { kind: "tool-use", requestId: "r1", callId: "call", name: "exec", input: {} }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: " and run it", textOffset: 14, thinking: "", thinkingOffset: 0 })

  const answers = () => projection.rows.filter((row) => row.kind === "assistant").map((row) => [row.text, row.streaming])
  assert.deepEqual(answers(), [["Write the file", false], [" and run it", true]])

  projection.apply(event(4, { kind: "text", requestId: "r1", delta: " and run it" }))
  assert.deepEqual(answers(), [["Write the file", false], [" and run it", true]], "the committed segment settles its own progress once, without repeating the earlier segment")

  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: " now", textOffset: 25, thinking: "", thinkingOffset: 0 })
  assert.deepEqual(answers(), [["Write the file", false], [" and run it now", true]], "progress offsets count from the request's start, across the tool call")

  projection.apply(event(5, { kind: "text", requestId: "r1", delta: " now" }))
  projection.apply(event(6, { kind: "model-end", requestId: "r1" }))
  assert.deepEqual(answers(), [["Write the file", false], [" and run it now", false]])
})

test("a thought that continues after a tool call shows its new segment", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "thinking", requestId: "r1", delta: "weigh" }))
  projection.apply(event(3, { kind: "tool-use-start", requestId: "r1", callId: "call", name: "exec" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: "", textOffset: 0, thinking: " the options", thinkingOffset: 5, thinkingStartedAt: 1_004 })

  const thoughts = projection.rows.filter((row) => row.kind === "thinking").map((row) => [row.text, row.streaming])
  assert.deepEqual(thoughts, [["weigh", false], [" the options", true]])
})

test("a history read's counts cover the rows of a request that began before its window", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "thinking", requestId: "r1", delta: "options" }))
  projection.apply(event(3, { kind: "tool-use-start", requestId: "r1", callId: "call", name: "exec" }))
  projection.apply(event(4, { kind: "text", requestId: "r1", delta: "file" }))
  projection.apply(event(5, { kind: "tool-use", requestId: "r1", callId: "call", name: "exec", input: {} }))
  projection.activeOutput({ requestId: "r1", textCharacters: 14, thinkingCharacters: 12 })
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: " and run it", textOffset: 14, thinking: " again", thinkingOffset: 12, thinkingStartedAt: 1_006 })

  const rows = projection.rows.map((row) => [row.kind, row.text, row.streaming])
  assert.deepEqual(rows, [
    ["thinking", "options", false],
    ["assistant", "file", false],
    ["tool", undefined, undefined],
    ["thinking", " again", true],
    ["assistant", " and run it", true],
  ])
})

test("an empty notice keeps a request's committed counts", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "Write the file" }))
  projection.apply(event(3, { kind: "tool-use", requestId: "r1", callId: "call", name: "exec", input: {} }))
  // The producer opens every request with an empty notice at offset zero; it is not a restart.
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: "", textOffset: 0, thinking: "", thinkingOffset: 0 })
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: " and run it", textOffset: 14, thinking: "", thinkingOffset: 0 })

  const answers = projection.rows.filter((row) => row.kind === "assistant").map((row) => [row.text, row.streaming])
  assert.deepEqual(answers, [["Write the file", false], [" and run it", true]], "the notice keeps the committed count, so the tail beyond it draws")
})

test("a progress frame that arrives after its turn ended draws no row", () => {
  const shown = (projection) => projection.rows.map((row) => [row.kind, row.text, row.streaming])

  const projection = new Projection()
  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "Write the file" }))
  projection.apply(event(3, { kind: "tool-use", requestId: "r1", callId: "call", name: "exec", input: {} }))
  projection.apply(event(4, { kind: "turn-end", outcome: "completed" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: " and run it", textOffset: 14, thinking: " the options", thinkingOffset: 6, thinkingStartedAt: 1_004 })
  assert.deepEqual(shown(projection), [
    ["assistant", "Write the file", false],
    ["tool", undefined, undefined],
  ], "the rows the turn ended keep what they showed, and its late frame neither opens nor reopens one")

  projection.progress({ sessionId: "s", branchId: "main", requestId: "r2", text: "next turn", textOffset: 0, thinking: "", thinkingOffset: 0 })
  assert.deepEqual(shown(projection).at(-1), ["assistant", "next turn", true], "the next turn's request is another id, so its own frame still opens a row")

  const thought = new Projection()
  thought.progress({ sessionId: "s", branchId: "main", requestId: "r3", text: "", textOffset: 0, thinking: "weigh", thinkingOffset: 0, thinkingStartedAt: 1_000 })
  thought.apply(event(2, { kind: "turn-end", outcome: "completed" }))
  thought.progress({ sessionId: "s", branchId: "main", requestId: "r3", text: "", textOffset: 0, thinking: " and more", thinkingOffset: 5 })
  assert.equal(thought.rows.length, 1, "the late frame of a request only a frame showed opens no row")
  assert.equal(thought.rows[0].streaming, false, "and the row its turn closed stays closed")

  const read = new Projection()
  read.activeOutput({ requestId: "r4", textCharacters: 21, thinkingCharacters: 5 })
  read.apply(event(2, { kind: "turn-end", outcome: "completed" }))
  read.progress({ sessionId: "s", branchId: "main", requestId: "r4", text: " and run it", textOffset: 21, thinking: "weigh", thinkingOffset: 5 })
  read.activeOutput({ requestId: "r4", textCharacters: 21, thinkingCharacters: 5 })
  assert.deepEqual(read.rows, [], "a window that opens inside its request and closes with its turn draws nothing for its late frame")
  assert.equal(read.committed.size, 0, "and a read that still reports the request leaves no count behind")

  const called = new Projection()
  for (const item of [
    event(2, { kind: "model-start", requestId: "r5" }),
    event(3, { kind: "tool-use-start", requestId: "r5", callId: "call", name: "exec" }),
    event(4, { kind: "tool-use", requestId: "r5", callId: "call", name: "exec", input: {} }),
    event(5, { kind: "model-end", requestId: "r5" }),
    event(6, { kind: "turn-end", outcome: "completed" }),
  ]) called.apply(item)
  called.progress({ sessionId: "s", branchId: "main", requestId: "r5", text: "late text", textOffset: 0, thinking: "", thinkingOffset: 0 })
  assert.deepEqual(shown(called), [["tool", undefined, undefined]], "a request whose output was a call draws no answer for its late frame")
})

test("a progress frame that arrives after its request ended draws no row", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "done" }))
  projection.apply(event(3, { kind: "model-end", requestId: "r1" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", text: " later", textOffset: 4, thinking: "", thinkingOffset: 0 })
  assert.deepEqual(
    projection.rows.map((row) => [row.kind, row.text, row.streaming]),
    [["assistant", "done", false]],
    "the request's own end closes its rows before its turn ends, and its late frame leaves them alone",
  )
})

test("branch messages, ends and the last turn end become rows", () => {
  const projection = new Projection()
  projection.apply(event(1, {
    kind: "source-input",
    text: "<dim-branch-message from=\"b-7c\" to=\"main\">\nStop &amp;&amp; look at parser.rs.\n</dim-branch-message>",
    blocks: [],
    mode: "steer",
  }))
  projection.apply(event(2, {
    kind: "branch-end",
    source: { kind: "host", operationId: "op" },
  }))
  projection.apply(event(3, { kind: "turn-end", outcome: "completed" }))

  const [message, ended] = projection.rows
  assert.deepEqual(message, {
    kind: "source-message",
    key: "notice-1",
    from: "b-7c",
    steer: true,
    final: false,
    body: "Stop && look at parser.rs.",
  })
  assert.equal(ended.kind, "line-ended")
  assert.equal(ended.issuer, "operation")
  assert.equal(projection.lastTurnEnd, 3)
})

test("replayed events do not duplicate rows", () => {
  const projection = new Projection()
  const input = event(1, { kind: "input", text: "hello", content: [{ type: "text", text: "hello" }], blocks: [] })
  assert.equal(projection.apply(input), true)
  assert.equal(projection.apply(input), false)
  assert.equal(projection.rows.length, 1)
})

test("a user row carries the Skills its message loaded", () => {
  const projection = new Projection()
  projection.apply(event(5, { kind: "input", text: "check the build", content: [{ type: "text", text: "check the build" }], skills: ["checkin"], blocks: [] }))
  assert.deepEqual(projection.rows, [{
    kind: "user",
    key: "user-5",
    text: "check the build",
    skills: ["checkin"],
    at: 1_005,
    sequence: 5,
    cut: 4,
    inputId: "e5",
    settled: false,
  }])
})

test("a hook-bearing user row carries the number of hook contexts", () => {
  const projection = new Projection()
  projection.apply(event(5, { kind: "input", text: "check the build", content: [{ type: "text", text: "check the build" }], skills: ["checkin"], hooks: 2, blocks: [] }))
  assert.deepEqual(projection.rows, [{
    kind: "user",
    key: "user-5",
    text: "check the build",
    skills: ["checkin"],
    hooks: 2,
    at: 1_005,
    sequence: 5,
    cut: 4,
    inputId: "e5",
    settled: false,
  }])
})

function failure(fields = {}) {
  return {
    kind: "server_error",
    status: 503,
    providerCode: "overloaded",
    requestId: "req_1",
    reason: "The server is overloaded",
    cause: [],
    attempts: 1,
    waitedMs: 0,
    ...fields,
  }
}

test("a failure row is one line and keeps its details", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  const row = projection.rows.at(-1)
  assert.equal(row.kind, "error")
  assert.equal(row.text, "The provider reported a server error: The server is overloaded. Try again later or choose another model.")
  assert.equal(row.details.kind, "server_error")
})

test("a Dim plan action survives projection without changing the failure line or details", () => {
  const base = { kind: "model-end", requestId: "r1", error: "provider error", failure: failure({ kind: "quota_exhausted", status: 402 }) }
  const expected = new Projection()
  expected.apply(event(2, base))
  const actual = new Projection()
  const presentation = { source: "dim_oauth_relay", reason: "quota_exhausted", action: "view_plan" }
  actual.apply(event(2, { ...base, presentation }))
  assert.deepEqual(actual.rows, [{ ...expected.rows[0], presentation }])
})

test("a failure after a text row starts with the incomplete sentence", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "text", requestId: "r1", delta: "partial" }))
  projection.apply(event(3, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  const row = projection.rows.at(-1)
  assert.equal(row.kind, "error")
  assert.ok(row.text.startsWith("The response above is incomplete. The provider reported a server error"), row.text)
})

test("a shown model failure is forgotten at every turn end", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  projection.apply(event(3, { kind: "turn-end", outcome: "completed" }))
  projection.apply(event(4, { kind: "turn-end", outcome: "failed", error: "boom" }))
  assert.equal(projection.rows.filter((row) => row.kind === "error").length, 2)
})

test("a cancelled turn end forgets the model failure too", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  projection.apply(event(3, { kind: "turn-end", outcome: "cancelled" }))
  projection.apply(event(4, { kind: "turn-end", outcome: "failed", error: "boom" }))
  assert.deepEqual(
    projection.rows.filter((row) => row.kind === "error" || row.kind === "stopped").map((row) => row.kind),
    ["error", "stopped", "error"],
  )
})

test("the turn repeat of a model failure is dropped", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  projection.apply(event(3, { kind: "turn-end", outcome: "failed", error: "boom" }))
  assert.equal(projection.rows.filter((row) => row.kind === "error").length, 1)
})

test("the final failure names what occupies the context", () => {
  const note = "Largest estimated parts: messages 34153 tokens, tools 5120 tokens"
  const reason = `This model's maximum context length is 1000000 tokens. ${note}`
  const error = `The conversation is longer than the model accepts: ${reason}. Compact the conversation or start a new session.`
  const projection = new Projection()
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error, failure: failure({ kind: "context_too_long", reason }) }))
  projection.apply(event(3, { kind: "turn-end", outcome: "failed", error }))
  const errors = projection.rows.filter((row) => row.kind === "error")
  assert.equal(errors.length, 1)
  assert.ok(errors[0].text.includes(note), errors[0].text)
})

test("a turn failure that is not the model failure still prints", () => {
  const projection = new Projection()
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  projection.apply(event(3, { kind: "turn-end", outcome: "failed", error: "tool crashed" }))
  const errors = projection.rows.filter((row) => row.kind === "error")
  assert.deepEqual(errors.map((row) => row.text), ["The provider reported a server error: The server is overloaded. Try again later or choose another model.", "tool crashed"])
})

test("a Stop hook's follow-up is a notice row, not the operator's words", () => {
  const projection = new Projection()
  projection.apply(event(5, {
    kind: "source-input",
    text: '<dim-hooks kind="follow-up">\nrun the suite\nfix parser::tests\nif a &lt; b &gt; c &amp;&amp; d, keep the diff small\n</dim-hooks>',
    blocks: [],
    mode: "queue",
  }))
  assert.deepEqual(projection.rows, [{
    kind: "hook-follow-up",
    key: "notice-5",
    body: "run the suite\nfix parser::tests\nif a < b > c && d, keep the diff small",
    lines: 3,
  }])

  // The same channel carries SessionStart and PostToolUse context, and a Goal
  // continuation; none of them draws a row.
  for (const text of [
    '<dim-hooks kind="session-start">\nthe project conventions\n</dim-hooks>',
    '<dim-hooks kind="post-tool" call_id="c1" tool="exec">\nthe command failed\n</dim-hooks>',
    '<dim-goal kind="continuation" branch="main">\nkeep going\n</dim-goal>',
    '<dim-hooks>\nthe hook body mentions kind="follow-up"\n</dim-hooks>',
    '<dim-hooks-extra kind="follow-up">\nnot a follow-up\n</dim-hooks-extra>',
  ]) {
    projection.apply(event(projection.cursor + 1, { kind: "source-input", text, blocks: [] }))
    assert.equal(projection.rows.length, 1, text)
  }
})

test("a user row is settled by the turn end after its consumption, across an earlier window", () => {
  const say = (sequence, text) => event(sequence, { kind: "input", text, content: [{ type: "text", text }], blocks: [] })
  const applied = (sequence, input) => event(sequence, { kind: "input-applied", inputId: `e${input}` })
  const consumed = (sequence, input) => event(sequence, { kind: "input-consumed", inputId: `e${input}` })
  const settled = (projection) => Object.fromEntries(projection.rows.filter(row => row.kind === "user").map(row => [row.text, row.settled]))

  const earlier = new Projection()
  for (const item of [say(1, "first"), applied(2, 1), consumed(3, 1), say(4, "queued")]) earlier.apply(item)
  assert.deepEqual(settled(earlier), { first: false, queued: false })

  const latest = new Projection()
  for (const item of [
    event(5, { kind: "turn-end", outcome: "completed" }),
    applied(6, 4),
    consumed(7, 4),
    say(8, "steered"),
    applied(9, 8),
  ]) latest.apply(item)
  latest.prepend(earlier, "before-5")
  assert.deepEqual(settled(latest), { first: true, queued: false, steered: false }, "the queued input was consumed after the turn end that settled the first")

  latest.apply(event(10, { kind: "turn-end", outcome: "cancelled" }))
  assert.deepEqual(settled(latest), { first: true, queued: true, steered: false }, "a stop ends the turn before a request consumes the steer")

  latest.apply(say(11, "next"))
  latest.apply(applied(12, 11))
  latest.apply(consumed(13, 8))
  latest.apply(consumed(14, 11))
  assert.deepEqual(settled(latest), { first: true, queued: true, steered: false, next: false })
  latest.apply(event(15, { kind: "turn-end", outcome: "completed" }))
  assert.deepEqual(settled(latest), { first: true, queued: true, steered: true, next: true })
})

test("a zero-output retry takes the replaced thought on its terminal fact", () => {
  const projection = new Projection()
  projection.progress(failedThought())
  projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "boom", failure: failure({ attempts: 2, retried: true }) }))
  assert.equal(projection.rows.filter((row) => row.kind === "thinking").length, 0, JSON.stringify(projection.rows))
  const row = projection.rows.at(-1)
  assert.equal(row.kind, "error")
  assert.ok(!row.text.startsWith("The response above is incomplete."), row.text)
})

test("a retry that showed its own thought keeps it on the terminal fact", () => {
  const projection = new Projection()
  projection.progress(failedThought())
  projection.progress({ ...failedThought(), thinkingPartId: "second", thinking: "final thought", thinkingStartedAt: 2_000 })
  projection.apply(event(3, { kind: "model-end", requestId: "r1", error: "boom", failure: failure({ attempts: 2, retried: true, thinkingPartId: "second" }) }))
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.equal(thoughts[0].streaming, false)
  assert.equal(thoughts[0].text, "", "only progress showed it")
  const row = projection.rows.at(-1)
  assert.ok(row.text.startsWith("The response above is incomplete. The provider reported a server error"), row.text)
})

test("a steer cancellation takes the replaced thought on its terminal fact", () => {
  const projection = new Projection()
  projection.progress(failedThought())
  projection.apply(event(2, { kind: "model-end", requestId: "r1", cancelled: "replaced by steer" }))
  assert.equal(projection.rows.filter((row) => row.kind === "thinking").length, 0, JSON.stringify(projection.rows))
})

test("a delayed snapshot cannot reopen a thought after committed text", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "text", requestId: "r1", delta: "answer" }))
  projection.progress(failedThought())
  assert.equal(projection.rows.filter((row) => row.kind === "thinking").length, 0, JSON.stringify(projection.rows))
  assert.equal(projection.rows.find((row) => row.kind === "assistant").text, "answer")
})

test("a delayed snapshot cannot extend a shorter committed thought", () => {
  const projection = new Projection()
  projection.apply({ id: "second", sequence: 1, createAt: 1_001, content: { kind: "thinking", requestId: "r1", delta: "new" } })
  projection.progress(failedThought())
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.equal(thoughts[0].text, "new")
})

test("a new thought block after committed text is kept", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "text", requestId: "r1", delta: "answer" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "next", text: "", textOffset: 6, thinking: "next thought", thinkingOffset: 0 })
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.equal(thoughts[0].text, "next thought")
})

test("committed text keeps the terminal's incomplete claim through a new thought", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "text", requestId: "r1", delta: "answer" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "next", text: "", textOffset: 6, thinking: "next thought", thinkingOffset: 0 })
  projection.apply(event(3, { kind: "tool-use-start", requestId: "r1", callId: "call", name: "echo" }))
  projection.apply(event(4, { kind: "model-end", requestId: "r1", error: "boom", failure: failure() }))
  const row = projection.rows.at(-1)
  assert.equal(row.kind, "error")
  assert.ok(row.text.startsWith("The response above is incomplete. The provider reported a server error"), row.text)
})

test("a committed thought does not hold back the same notice's text", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "thinking", requestId: "r1", delta: "weigh" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "e1", text: "hello", textOffset: 0, thinking: "weigh", thinkingOffset: 0 })
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.equal(thoughts[0].text, "weigh", "the committed thought is not shown twice")
  assert.equal(projection.rows.find((row) => row.kind === "assistant")?.text, "hello", "the same notice's text is not held back by the thought")
})

test("a closed thought does not hold back the same notice's text", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "thinking", requestId: "r1", delta: "weigh" }))
  projection.apply(event(2, { kind: "tool-use-start", requestId: "r1", callId: "call", name: "read_file" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "e1", text: "hello", textOffset: 0, thinking: "weigh", thinkingOffset: 0 })
  assert.equal(projection.rows.filter((row) => row.kind === "thinking").length, 1, JSON.stringify(projection.rows))
  assert.equal(projection.rows.find((row) => row.kind === "assistant")?.text, "hello", "the tool start does not swallow the text after it")
})

test("committed text does not hold back the same notice's thought", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "text", requestId: "r1", delta: "hi" }))
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "next", text: "hi", textOffset: 0, thinking: "weigh", thinkingOffset: 0 })
  assert.equal(projection.rows.find((row) => row.kind === "assistant")?.text, "hi")
  const thoughts = projection.rows.filter((row) => row.kind === "thinking")
  assert.equal(thoughts.length, 1, JSON.stringify(projection.rows))
  assert.equal(thoughts[0].text, "weigh", "the same notice's thought is not held back by the text")
})

test("thinking deltas reconstruct Unicode scalar continuations and reset on snapshot", () => {
  const projection = new Projection()
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p1", text: "", textOffset: 0, thinking: "思考🚀", thinkingOffset: 0, thinkingStartedAt: 1_000 })
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p1", text: "", textOffset: 0, thinking: "", thinkingOffset: 0, thinkingDelta: "一步", thinkingBaseLength: 3 })
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p1", text: "answer", textOffset: 0, thinking: "", thinkingOffset: 0, thinkingDelta: "", thinkingBaseLength: 5 })
  assert.equal(projection.rows.find((row) => row.kind === "thinking")?.text, "思考🚀一步")
  assert.equal(projection.rows.find((row) => row.kind === "assistant")?.text, "answer")
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p1", text: "answer", textOffset: 0, thinking: "", thinkingOffset: 0, thinkingDelta: "改写", thinkingBaseLength: 3 })
  assert.equal(projection.rows.find((row) => row.kind === "thinking")?.text, "思考🚀改写")
  projection.progress({ sessionId: "s", branchId: "main", requestId: "r1", thinkingPartId: "p2", text: "answer", textOffset: 0, thinking: "新块", thinkingOffset: 0 })
  assert.equal(projection.rows.find((row) => row.kind === "thinking")?.text, "新块")
})

test("a branch-create event keeps its title on the line row and omits it when untitled", () => {
  const projection = new Projection()
  projection.apply(event(2, {
    kind: "branch-create",
    branchId: "b-titled",
    at: 1,
    prompt: "check cold start\nmore",
    title: "CI watch",
    source: { kind: "user", operationId: "op-1" },
  }))
  projection.apply(event(3, {
    kind: "branch-create",
    branchId: "b-untitled",
    at: 2,
    prompt: "review docs\nmore",
    source: { kind: "user", operationId: "op-2" },
  }))

  const [titled, untitled] = projection.rows
  assert.equal(titled.kind, "line")
  assert.equal(titled.title, "CI watch")
  assert.equal(titled.purpose, "check cold start")
  assert.equal(untitled.kind, "line")
  assert.equal(untitled.title, undefined)
  assert.equal(untitled.purpose, "review docs")
})

test("an untitled branch-create row caps its raw first-line purpose at 120 Unicode scalar values", () => {
  const projection = new Projection()
  projection.apply(event(2, {
    kind: "branch-create",
    branchId: "b-long",
    at: 1,
    prompt: `${"🎉".repeat(121)}\nbody`,
    source: { kind: "user", operationId: "op-long" },
  }))
  projection.apply(event(3, {
    kind: "branch-create",
    branchId: "b-indent",
    at: 2,
    prompt: `    ${"🎉".repeat(116)}TAIL\nbody`,
    source: { kind: "user", operationId: "op-indent" },
  }))
  const [longRow, indentRow] = projection.rows
  assert.equal(longRow.kind, "line")
  assert.equal(longRow.title, undefined)
  assert.equal(longRow.purpose, "🎉".repeat(120))
  assert.equal(indentRow.kind, "line")
  assert.equal(indentRow.purpose, "🎉".repeat(116))
})

function withoutKeys(rows) {
  return rows.map(({ key: _key, ...rest }) => rest)
}

function projectAll(events) {
  const projection = new Projection()
  for (const item of events) projection.apply(item)
  return projection
}

test("prepending an earlier window matches single-pass projection for queued and withdrawn inputs at every split", () => {
  const say = (sequence, text, mode) => event(sequence, { kind: "input", text, content: [{ type: "text", text }], blocks: [], ...(mode === undefined ? {} : { mode }) })
  const applied = (sequence, input) => event(sequence, { kind: "input-applied", inputId: `e${input}` })
  const consumed = (sequence, input) => event(sequence, { kind: "input-consumed", inputId: `e${input}` })
  const deleted = (sequence, input) => event(sequence, { kind: "input-deleted", inputId: `e${input}` })

  const events = [
    say(1, "first"),
    applied(2, 1),
    consumed(3, 1),
    event(4, { kind: "turn-start", turnId: "t1" }),
    event(5, { kind: "text", requestId: "r1", delta: "reply 1 part 1" }),
    say(6, "withdrawn"),
    say(7, "queued A"),
    say(8, "queued B", "steer"),
    event(9, { kind: "tool-use", requestId: "r1", callId: "c1", name: "read_file", input: { path: "a.ts" } }),
    event(10, { kind: "tool-completed", requestId: "r1", callId: "c1", result: { content: [{ type: "text", text: "ok" }] } }),
    event(11, { kind: "text", requestId: "r2", delta: "reply 1 part 2" }),
    event(12, { kind: "model-end", requestId: "r2" }),
    event(13, { kind: "turn-end", turnId: "t1", outcome: "completed" }),
    deleted(14, 6),
    applied(15, 7),
    applied(16, 8),
    consumed(17, 7),
    consumed(18, 8),
    event(19, { kind: "turn-start", turnId: "t2" }),
    event(20, { kind: "text", requestId: "r3", delta: "reply 2" }),
    event(21, { kind: "model-end", requestId: "r3" }),
    event(22, { kind: "turn-end", turnId: "t2", outcome: "completed" }),
    say(23, "still applied"),
    applied(24, 23),
  ]

  const whole = projectAll(events)
  for (let split = 1; split < events.length; split++) {
    const earlier = projectAll(events.slice(0, split))
    const paged = new Projection()
    for (const item of events.slice(split)) {
      if (item.content.kind === "tool-completed" && !paged.rows.some(row => row.kind === "tool" && row.callId === item.content.callId)) {
        paged.rows.push({ kind: "tool", key: `tool-${item.content.callId}`, callId: item.content.callId, name: "read_file", input: { path: "a.ts" }, pending: false, result: item.content.result })
      }
      paged.apply(item)
    }
    paged.prepend(earlier, `before-${split}`)
    assert.deepEqual(withoutKeys(paged.rows), withoutKeys(whole.rows), `split at ${split}`)
    assert.equal(paged.lastTurnEnd, whole.lastTurnEnd, `lastTurnEnd at split ${split}`)
  }
})

test("prepending across three windows preserves ordering, withdrawal, and settlement at every split pair", () => {
  const say = (sequence, text) => event(sequence, { kind: "input", text, content: [{ type: "text", text }], blocks: [] })
  const applied = (sequence, input) => event(sequence, { kind: "input-applied", inputId: `e${input}` })
  const consumed = (sequence, input) => event(sequence, { kind: "input-consumed", inputId: `e${input}` })
  const deleted = (sequence, input) => event(sequence, { kind: "input-deleted", inputId: `e${input}` })

  const cases = [
    [
      say(1, "m1"),
      applied(2, 1),
      consumed(3, 1),
      event(4, { kind: "text", requestId: "r1", delta: "a1" }),
      event(5, { kind: "model-end", requestId: "r1" }),
      say(6, "withdrawn-across-3"),
      say(7, "queued-1-to-3"),
      say(8, "queued-1-to-2"),
      event(9, { kind: "turn-end", turnId: "t1", outcome: "completed" }),
      applied(10, 8),
      consumed(11, 8),
      event(12, { kind: "text", requestId: "r2", delta: "a2" }),
      event(13, { kind: "model-end", requestId: "r2" }),
      say(14, "queued-2-to-3"),
      event(15, { kind: "turn-end", turnId: "t2", outcome: "completed" }),
      deleted(16, 6),
      applied(17, 7),
      applied(18, 14),
      consumed(19, 7),
      consumed(20, 14),
      event(21, { kind: "text", requestId: "r3", delta: "a3" }),
      event(22, { kind: "model-end", requestId: "r3" }),
    ],
    [
      say(1, "p1-early"),
      say(2, "p1-late"),
      event(3, { kind: "text", requestId: "r1", delta: "r1" }),
      event(4, { kind: "model-end", requestId: "r1" }),
      say(5, "p2-mid"),
      event(6, { kind: "turn-end", turnId: "t1", outcome: "completed" }),
      applied(7, 5),
      applied(8, 1),
      applied(9, 2),
      event(10, { kind: "text", requestId: "r2", delta: "r2" }),
      event(11, { kind: "model-end", requestId: "r2" }),
    ],
  ]

  for (const events of cases) {
    const whole = projectAll(events)
    for (let first = 1; first < events.length - 1; first++) {
      for (let second = first + 1; second < events.length; second++) {
        const page1 = projectAll(events.slice(0, first))
        const page2 = projectAll(events.slice(first, second))
        const paged = projectAll(events.slice(second))
        paged.prepend(page2, `before-${second}`)
        paged.prepend(page1, `before-${first}`)
        assert.deepEqual(withoutKeys(paged.rows), withoutKeys(whole.rows), `splits ${first}/${second}`)
        assert.equal(paged.lastTurnEnd, whole.lastTurnEnd, `lastTurnEnd at ${first}/${second}`)
      }
    }
  }
})

test("relocating a queued user row keeps live tool, line, and stream indices aligned", () => {
  const say = (sequence, text) => event(sequence, { kind: "input", text, content: [{ type: "text", text }], blocks: [] })
  const earlierEvents = [
    say(1, "queued"),
  ]
  const newerEvents = [
    event(2, { kind: "turn-end", turnId: "t1", outcome: "completed" }),
    event(3, { kind: "input-applied", inputId: "e1" }),
    event(4, { kind: "input-consumed", inputId: "e1" }),
    event(5, { kind: "tool-use", requestId: "r1", callId: "c1", name: "exec", input: {} }),
    event(6, { kind: "branch-create", branchId: "b1", at: 2, prompt: "side", source: { kind: "host", operationId: "op" } }),
    event(7, { kind: "thinking", requestId: "r1", delta: "weigh" }),
    event(8, { kind: "text", requestId: "r1", delta: "answer" }),
  ]
  const liveEvents = [
    event(9, { kind: "tool-completed", requestId: "r1", callId: "c1", result: { content: [{ type: "text", text: "done" }] } }),
    event(10, { kind: "branch-create-failed", branchId: "b1", status: "failed", error: "boom" }),
    event(11, { kind: "text", requestId: "r1", delta: " more" }),
    event(12, { kind: "model-end", requestId: "r1" }),
    event(13, { kind: "turn-end", turnId: "t2", outcome: "completed" }),
  ]

  const whole = projectAll([...earlierEvents, ...newerEvents, ...liveEvents])
  const paged = projectAll(newerEvents)
  paged.prepend(projectAll(earlierEvents), "before-2")
  for (const item of liveEvents) paged.apply(item)
  assert.deepEqual(withoutKeys(paged.rows), withoutKeys(whole.rows))
})

test("removing rows around a pending applied slot keeps the relocated row at its applied index", () => {
  const say = (sequence, text) => event(sequence, { kind: "input", text, content: [{ type: "text", text }], blocks: [] })
  const applied = (sequence, input) => event(sequence, { kind: "input-applied", inputId: `e${input}` })
  const deleted = (sequence, input) => event(sequence, { kind: "input-deleted", inputId: `e${input}` })

  const events = [
    say(1, "queued"),
    say(2, "removed-before"),
    applied(3, 1),
    say(4, "removed-after"),
    event(5, { kind: "text", requestId: "r1", delta: "reply" }),
    event(6, { kind: "model-end", requestId: "r1" }),
    deleted(7, 2),
    deleted(8, 4),
  ]

  const whole = projectAll(events)
  const paged = projectAll(events.slice(1))
  paged.prepend(projectAll(events.slice(0, 1)), "before-2")
  assert.deepEqual(withoutKeys(paged.rows), withoutKeys(whole.rows))
})

test("only incomplete compactions add a missing section notice", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "context-compacted" }))
  projection.apply(event(2, { kind: "context-compacted", missingSections: ["Next Step"] }))
  assert.deepEqual(projection.rows, [
    { kind: "compaction", key: "compaction-1", missingSections: [] },
    { kind: "compaction", key: "compaction-2", missingSections: ["Next Step"] },
  ])
})

test("fallback compactions add a notice even without missing sections", () => {
  const projection = new Projection()
  projection.apply(event(1, { kind: "context-compacted", fallback: true }))
  assert.deepEqual(projection.rows, [{ kind: "compaction", key: "compaction-1", fallback: true }])
})

test("a page boundary before the new answer preserves the full answer or the terminal window warning", () => {
  const draft = [
    event(1, { kind: "turn-start", turnId: "t" }),
    event(2, { kind: "text", requestId: "draft", delta: "DO NOT " }),
    event(3, { kind: "tool-use", requestId: "draft", callId: "cut", name: "echo", input: {} }),
    event(4, { kind: "text", requestId: "draft", delta: "EVER " }),
    event(5, { kind: "tool-completed", requestId: "draft", callId: "cut",
      result: { content: [{ type: "text", text: "not executed" }], isError: true } }),
    event(6, { kind: "model-end", requestId: "draft" }),
  ]
  for (const success of [false, true]) {
    const result = success ? [
      event(7, { kind: "context-compacted" }),
      event(8, { kind: "text", requestId: "retry", delta: "DO NOT DEPLOY" }),
      event(9, { kind: "model-end", requestId: "retry" }),
    ] : [
      event(9, { kind: "model-end", requestId: "retry", error: "full",
        failure: { kind: "output_limit", providerCode: "model_context_window_exceeded", attempts: 1, waitedMs: 0 } }),
    ]
    const events = [...draft, ...result, event(10, { kind: "turn-end", turnId: "t", outcome: "completed" })]
    for (let split = 1; split < events.length; split++) {
      const page = projectAll(events.slice(split))
      page.prepend(projectAll(events.slice(0, split)), "earlier")
      const answers = page.rows.filter(row => row.kind === "assistant" && row.turnEnd)
      assert.deepEqual(answers.map(row => row.text), [success ? "DO NOT DEPLOY" : "EVER "])
      assert.equal(page.rows.filter(row => row.kind === "compaction").length, Number(success))
      assert.deepEqual(page.rows.filter(row => row.kind === "error").map(row => row.text),
        success ? [] : ["The context window is full. Compact the conversation or start a new session."])
    }
  }
})
