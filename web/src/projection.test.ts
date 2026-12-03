import { expect, test } from "vitest"
import { Projection } from "./projection"
import type { SessionEvent } from "./rpc/protocol"
import { readDisplayHistory } from "./rpc/read"

function event(sequence: number, content: SessionEvent["content"], id = `event-${sequence}`): SessionEvent {
  return { id, sequence, createAt: sequence, content }
}

/** An `input/message` event, whose own id is the `inputId` the later facts name. */
function message(sequence: number, id: string, text: string): SessionEvent {
  return event(sequence, { kind: "input", text, user: { content: [{ type: "text", text }] }, content: [{ type: "text", text }], blocks: [] }, id)
}

const userRows = (projection: Projection) => projection.rows.filter((row) => row.kind === "user")

test("replayed citation metadata marks only its own text run and keeps the operator's Markdown", () => {
  const quote = "> 通过 🧪"
  const citedText = `${quote}\n\nComment: 再试一次。`
  const prefix = `普通引用：\n\n${quote}`
  const page = readDisplayHistory({ through: 1, nextAfter: 1, done: true, items: [{
    id: "input", sequence: 1, create_at: 1, type: "input", name: "message", data: { user: {
      content: [{ type: "text", text: prefix }, { type: "image", source: { type: "file", fileId: "image", mediaType: "image/png" } },
        { type: "text", text: citedText }, { type: "text", text: "继续。" }],
      citations: [{ sourceId: "reply", sourceOffset: 27, block: 2, start: 0, quoteEnd: quote.length, end: citedText.length }],
    } },
  }] })
  const projection = new Projection()
  projection.apply(page.events[0]!)
  expect(userRows(projection)).toMatchObject([{ text: `${prefix}\n${citedText}\n继续。`, citations: [{
    sourceId: "reply", sourceOffset: 27, start: prefix.length + 1, quoteEnd: prefix.length + 1 + quote.length, end: prefix.length + 1 + citedText.length,
  }] }])
  expect(projection.queued()[0]?.user.citations).toEqual([
    { sourceId: "reply", sourceOffset: 27, block: 2, start: 0, quoteEnd: quote.length, end: citedText.length },
  ])
})

test("a withdrawn queue message leaves no timeline row", () => {
  const projection = new Projection()
  projection.apply(message(1, "held", "follow up 1"))
  expect(userRows(projection)).toHaveLength(1)
  expect(projection.queued().map((input) => input.id)).toEqual(["held"])

  projection.apply(event(2, { kind: "input-deleted", inputId: "held" }))
  expect(userRows(projection)).toHaveLength(0)
  expect(projection.queued()).toHaveLength(0)
})

test("a Steer withdrawal keeps the message's new input as the only row", () => {
  const projection = new Projection()
  projection.apply(message(1, "held", "follow up 1"))
  projection.apply(message(2, "steer", "follow up 1"))
  projection.apply(event(3, { kind: "input-deleted", inputId: "held" }))
  expect(userRows(projection).map((row) => row.kind === "user" && row.text)).toEqual(["follow up 1"])
})

test("a consumed input keeps its row and settles with the turn end", () => {
  const projection = new Projection()
  projection.apply(message(1, "first", "run the tests"))
  projection.apply(event(2, { kind: "input-consumed", inputId: "first" }))
  expect(userRows(projection).map((row) => row.kind === "user" && row.settled)).toEqual([false])

  projection.apply(event(3, { kind: "turn-end", outcome: "completed" }))
  expect(userRows(projection).map((row) => row.kind === "user" && row.settled)).toEqual([true])
})

test("the last assistant reply gets the actual fork cut only when its turn ends", () => {
  const projection = new Projection()
  const replies = () => projection.rows.filter(row => row.kind === "assistant").map(({ text, at, turnEnd }) => ({ text, at, turnEnd }))
  projection.apply(event(2, { kind: "text", requestId: "first", delta: "Checking." }))
  projection.apply(event(4, { kind: "model-end", requestId: "first" }))
  projection.apply(event(8, { kind: "text", requestId: "second", delta: "Tests passed." }))
  projection.apply(event(10, { kind: "model-end", requestId: "second" }))
  expect(replies().map(row => row.turnEnd)).toEqual([undefined, undefined])
  projection.apply(event(17, { kind: "turn-end", outcome: "completed" }))
  projection.apply(event(24, { kind: "turn-end", outcome: "completed" }))
  expect(replies()).toEqual([
    { text: "Checking.", at: 2, turnEnd: undefined },
    { text: "Tests passed.", at: 8, turnEnd: 17 },
  ])
})
