import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { expect, it, vi } from "vitest"
import { commandChoices, commands } from "./composer-commands"
import { setAppLocale } from "./i18n"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => Object.assign(new EventTarget(), { matches: false })))

it("keeps shared slash names, aliases, ordering and argument completion aligned with the TUI", () => {
  const source = readFileSync(resolve(import.meta.dirname, "../../../crates/dim-cli/src/ui/commands.rs"), "utf8")
  const rows = source.split("pub const COMMANDS:")[1]!.split(/^    (?=slash\(|Command \{|action\()/m)
  const tui = rows.flatMap(row => {
    const name = /(?:slash\(|name:)\s*"([^"]+)"/.exec(row)?.[1]
    if (!name || !commands.some(command => command.name === name)) return []
    const aliases = [...row.match(/&\[([^\]]*)\]/)![1]!.matchAll(/"([^"]+)"/g)].map(match => match[1])
    const argument = /argument:\s*Some\(/.test(row) ? /argument_optional:\s*true/.test(row) ? "optional" : "required"
      : name === "goal" ? "optional" : name === "effort" ? "inline" : undefined
    return [{ name, aliases, argument }]
  })
  expect(tui).toHaveLength(22)
  expect(commands.map(({ name, aliases, argument }) => ({ name, aliases, argument }))).toEqual(tui)
})

it("ranks available commands before Skill rows, including aliases, segments, descriptions and ordered letters", async () => {
  const available = new Set(commands.map(command => command.name))
  const names = (query: string) => commandChoices(query, available, []).map(choice => choice.name)
  expect(names("/rel").slice(0, 2)).toEqual(["reload-skills", "plugins"])
  expect(names("/sk")).toEqual(["skills", "reload-skills"])
  expect(names("/se")).toEqual(["settings", "new", "models", "effort", "fork", "lines", "mcp"])
  expect(names("/schedule")[0]).toBe("scheduled")
  expect(names("/APPROV")[0]).toBe("permissions")
  expect(names("/loc")[0]).toBe("language")
  expect(names("/oad")[0]).toBe("reload-skills")
  expect(names("/rsk")).toEqual(["reload-skills"])
  expect(names("/skl")).toEqual(["skills"])
  expect(names("/list")).toEqual(["loop", "skills", "plugins", "scheduled"])
  expect(commandChoices("/sk", available, [{ name: "skip", description: "" }]).map(row => row.name))
    .toEqual(["skills", "reload-skills", "skip"])
  await setAppLocale("zh-CN")
  try {
    expect(names("/扫描")).toEqual(["reload-skills"])
    expect(names("/rescan")).toEqual(["reload-skills"])
  } finally { await setAppLocale("en") }
})
