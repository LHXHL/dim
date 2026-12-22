import { expect, it, vi } from "vitest"
import { commandChoices, type CommandName } from "./composer-commands"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => Object.assign(new EventTarget(), { matches: false })))

it("keeps Skills in the slash palette while typing their namespace, then narrows by name", () => {
  const commands = new Set<CommandName>(["scheduled", "compact"])
  const skills = ["status", "codex-import", "invalid."].map((name) => ({ name, description: "" }))
  const choices = (draft: string) => commandChoices(draft, commands, skills).map((choice) => choice.name)

  expect(choices("/")).toEqual(["compact", "scheduled", "status", "codex-import"])
  expect(choices("/s")).toEqual(["scheduled", "status", "codex-import"])
  for (const draft of ["/sk", "/ski", "/skil", "/skill", "/SKILL", "/skill:"]) {
    expect(choices(draft), draft).toEqual(["status", "codex-import"])
  }
  expect(choices("/SKILL:co")).toEqual(["codex-import"])
  expect(choices("/skill:s")).toEqual(["status"])
  expect(choices("/co")).toEqual(["compact", "codex-import"])
  expect(choices("$s")).toEqual(["status"])
})
