import { expect, test } from "vitest"
import { linkMentions, mentionTrigger } from "./mentions"

const notes = { label: "@notes.md", path: "/work/notes.md" }

test("a mention links its own token and leaves a word that merely ends with it", () => {
  expect(linkMentions("read @notes.md", [notes])).toBe("read [@notes.md](/work/notes.md)")
  expect(linkMentions("see foo@notes.md", [notes])).toBe("see foo@notes.md")
})

test("a mention links after a boundary and at the start of the message", () => {
  expect(linkMentions("@notes.md then @notes.md", [notes])).toBe("[@notes.md](/work/notes.md) then [@notes.md](/work/notes.md)")
  expect(linkMentions("read @notes.md, please", [notes])).toBe("read [@notes.md](/work/notes.md), please")
})

test("the trigger sits on the @ the caret is in", () => {
  expect(mentionTrigger("@no", 3)).toEqual({ start: 0, query: "no" })
  expect(mentionTrigger("read @no", 8)).toEqual({ start: 5, query: "no" })
  expect(mentionTrigger("foo@no", 6)).toBeUndefined()
})
