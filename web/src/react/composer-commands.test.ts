import { expect, it, vi } from "vitest"
import { commandChoices, commands, type CommandName } from "./composer-commands"
import { chat } from "./stores"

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

it("leaves successful compaction to the timeline and reports skips and failures", async () => {
  const compact = vi.spyOn(chat, "compact")
    .mockResolvedValueOnce({ status: "completed" })
    .mockResolvedValueOnce({ status: "skipped", reason: "nothing to compact" })
    .mockRejectedValueOnce(new Error("offline"))
  const run = commands.find(command => command.name === "compact")!.bind({
    session: { sessionId: "s", branchId: "line", methods: ["session.context.compact"], setEffort: vi.fn() },
    settings: vi.fn(),
  })!
  try {
    expect(await run("", vi.fn())).toBeUndefined()
    expect(await run("", vi.fn())).toContain("nothing to compact")
    await expect(run("", vi.fn())).rejects.toThrow("offline")
  } finally {
    compact.mockRestore()
  }
})
