import { expect, it, vi } from "vitest"
import { chat } from "./stores"
import { commands, commandChoices, type CommandName } from "./composer-commands"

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

it("passes an optional compaction focus and rejects an oversized UTF-8 topic before sending", async () => {
  const command = commands.find(entry => entry.name === "compact")!
  const compact = vi.spyOn(chat, "compact").mockResolvedValue({ status: "skipped", reason: "a compaction is already in progress" })
  try {
    const run = command.bind({ settings: vi.fn(), session: {
      sessionId: "session", branchId: "main", methods: ["session.context.compact"], setEffort: vi.fn(),
    } })!
    expect(command.argument).toBe("optional")
    expect(await run("  public API changes  ", vi.fn())).toContain("a compaction is already in progress")
    expect(compact).toHaveBeenCalledWith("session", "main", "public API changes")
    await run("", vi.fn())
    expect(compact).toHaveBeenLastCalledWith("session", "main", undefined)
    await expect(run("界".repeat(683), vi.fn())).rejects.toThrow(/2048/)
    expect(compact).toHaveBeenCalledTimes(2)
  } finally {
    compact.mockRestore()
  }
})
