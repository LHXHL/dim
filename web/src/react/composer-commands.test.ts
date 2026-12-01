import { expect, test, vi } from "vitest"
import { commandChoices, commandOrder, type CommandName, type SkillChoice } from "./composer-commands"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

const all = new Set<CommandName>(commandOrder)
const skills: SkillChoice[] = [
  { name: "dim-release", description: "Prepare a release" },
  { name: "review", description: "Review the change" },
  { name: "Status.Check", description: "Check the status" },
]
const names = (draft: string, available = all) => commandChoices(draft, available, skills)

test("a hyphen in the query keeps the menu open for a skill it matches", () => {
  expect(names("/dim")!.map((choice) => choice.name)).toEqual(["dim-release"])
  expect(names("/dim-").map((choice) => choice.name)).toEqual(["dim-release"])
})

test("the skill namespace is read whatever its case and narrows to skills", () => {
  expect(names("/SKILL:dim").map((choice) => choice.name)).toEqual(["dim-release"])
  expect(names("/skill:re").map((choice) => choice.name)).toEqual(["review"])
  expect(names("/skill:ST").map((choice) => choice.name)).toEqual(["Status.Check"])
})

test("a bare slash lists the commands and then every skill", () => {
  expect(names("/").map((choice) => choice.name)).toEqual([...commandOrder, "dim-release", "review", "Status.Check"])
})

test("a command query never lists a skill that does not match it", () => {
  expect(names("/co").map((choice) => choice.name)).toEqual(["compact"])
  expect(names("/nope")).toEqual([])
})

test("a query that is not a command prefix closes the menu", () => {
  expect(names("run /skill:dim")).toEqual([])
})

test("the bare namespace lists every skill and no command", () => {
  expect(names("/skill:").map((choice) => choice.name)).toEqual(["dim-release", "review", "Status.Check"])
})
