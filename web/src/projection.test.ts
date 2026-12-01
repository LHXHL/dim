import { expect, test } from "vitest"
import { Projection } from "./projection"
import type { SessionEvent } from "./rpc/protocol"

function event(sequence: number, content: SessionEvent["content"], id = `event-${sequence}`): SessionEvent {
  return { id, sequence, createAt: sequence, content }
}

/** An `input/message` event, whose own id is the `inputId` the later facts name. */
function message(sequence: number, id: string, text: string): SessionEvent {
  return event(sequence, { kind: "input", text, user: { content: [{ type: "text", text }] }, content: [{ type: "text", text }], blocks: [] }, id)
}

const userRows = (projection: Projection) => projection.rows.filter((row) => row.kind === "user")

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
