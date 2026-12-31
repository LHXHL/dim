import { Kbd, ListBox } from "@heroui/react"
import { useEffect, useId, useRef, useState } from "react"
import en from "../i18n/en"
import { readSkills } from "../rpc/general-settings"
import { readAck } from "../rpc/read"
import { useToastStore } from "../stores/toast"
import { goalCall, goalObjective, parseGoalRequest } from "../goal"
import { translate } from "./i18n"
import { intervalSeconds, loopReport, parseLoopRequest } from "../loop"
import { namesSkillToken, SKILL_TOKEN_PREFIX, skillCommandQuery } from "../skill-token"
import { candidateListProps, renderCandidate } from "./composer-controls"
import type { PromptSelection } from "./prompt-editor"
import { chat, connection } from "./stores"

type Session = {
  sessionId: string
  branchId: string
  methods: readonly string[]
  efforts?: readonly string[]
  setEffort: (value: string) => Promise<void>
}

type Picker = (onApply: () => void) => void
export type SessionActions = {
  newSession: () => void
  branch?: (words: string) => Promise<void>
  fork?: Picker
  lines?: () => void
  earlier?: () => Promise<void>
}
type Context = Partial<SessionActions> & {
  session?: Session
  models?: Picker
  permissions?: Picker
  settings: (path: string) => void
  scheduled?: () => void
  reload?: () => Promise<void>
}

type Handler = (words: string, apply: () => void) => void | "pending" | Promise<string | void>
type Binding = (context: Context) => Handler | undefined
function command<Name extends string>(name: Name, bind: Binding, aliases: string[] = [], argument?: "required" | "optional" | "inline") {
  return { name, bind, aliases, argument }
}

function picker(open?: Picker): Handler | undefined {
  return open && ((_, apply) => { open(apply); return "pending" })
}

function page(path: string, method?: string): Binding {
  return ({ settings }) => !method || connection.supports(method) ? () => settings(path) : undefined
}

function onLine(method: string, run: (session: Session, words: string) => Promise<string>): Binding {
  return ({ session }) => session?.methods.includes(method) ? words => run(session, words) : undefined
}

export const commands = [
  command("new", context => context.newSession),
  command("models", context => picker(context.models)),
  command("compact", onLine("session.context.compact", (session, words) => contextCommand("compact", session, words)), [], "optional"),
  command("usage", onLine("session.context.usage", session => contextCommand("usage", session))),
  command("effort", ({ session, models }) => {
    const efforts = session?.efforts
    if (!session || !models || !efforts?.length) return
    return async words => {
      if (!words) return translate("command.effortChoices", { choices: efforts.join(", ") })
      if (!efforts.includes(words)) throw new Error(translate(/\s/.test(words) ? "command.effortUsage" : "command.effortUnknown"))
      await session.setEffort(words)
    }
  }, ["reasoning"], "inline"),
  command("permissions", context => picker(context.permissions), ["approvals", "approval"]),
  command("settings", page("/settings")),
  command("branch", context => context.branch, [], "required"),
  command("fork", context => picker(context.fork)),
  command("lines", context => context.lines),
  command("earlier", context => context.earlier),
  command("goal", onLine("session.goal.get", goalCommand), [], "optional"),
  command("loop", onLine("session.loop.list", loopCommand), [], "optional"),
  command("connect", page("/settings/providers", "provider.management.list"), ["provider"]),
  command("login", ({ settings }) => connection.supports("provider.management.list") && connection.supports("account.providers")
    && (connection.supports("account.login.begin") || connection.supports("account.login.browser.begin")) ? () => settings("/settings/account") : undefined),
  command("skills", page("/settings/skills", "skills.catalog")),
  command("reload-skills", context => connection.supports("skills.refresh") ? context.reload : undefined),
  command("mcp", page("/settings/mcp", "mcp.catalog")),
  command("plugins", page("/settings/plugins", "plugin.list"), ["plugin"]),
  command("scheduled", context => connection.supports("schedule.list") ? context.scheduled : undefined, ["schedule"]),
  command("theme", page("/settings/appearance")),
  command("language", page("/settings/appearance"), ["lang", "locale"]),
]

type Command = typeof commands[number]
export type CommandName = Command["name"]
type SkillChoice = { name: string; description: string }
type CommandChoice = { name: CommandName; skill?: false } | { name: string; skill: true; description: string }

function namedCommand(name: string) {
  return commands.find(command => command.name === name || command.aliases.includes(name))
}

function rank({ name, aliases }: Command, query: string): number | undefined {
  if (name === query) return 0
  if (name.startsWith(query)) return 1
  if (aliases.some(alias => alias.startsWith(query))) return 2
  if (name.split(/[-:]/).slice(1).some(part => part.startsWith(query))) return 3
  if (name.includes(query) || aliases.some(alias => alias.includes(query))) return 4
  const key = `composer.command.${name}` as const
  const localized = translate(key).toLowerCase()
  const described = (text: string) => text.split(/[^\p{L}\p{N}]+/u).some(word => word.startsWith(query))
  if (described(en[key].toLowerCase()) || described(localized) || (/[^\x00-\x7f]/.test(query) && localized.includes(query))) return 5
  if (query.length < 3 || query[0] !== name[0]) return
  let index = 0
  for (const letter of name) if (letter === query[index]) index++
  if (index === query.length) return 6
}

export function commandChoices(draft: string, available: ReadonlySet<CommandName>, skills: readonly SkillChoice[]): CommandChoice[] {
  if (draft.startsWith("$")) {
    const query = draft.slice(1).toLowerCase()
    const matches = skills.filter(({ name }) => namesSkillToken(name) && name.toLowerCase().includes(query))
    return matches.sort((a, b) => Number(b.name.toLowerCase().startsWith(query)) - Number(a.name.toLowerCase().startsWith(query)))
      .map((skill) => ({ ...skill, skill: true }))
  }
  if (!/^\/[\p{L}\p{N}_.-]*(?::[\w.-]*)?$/u.test(draft)) return []
  const { name, skillsOnly } = skillCommandQuery(draft)
  const exact = !skillsOnly && namedCommand(name)
  if (exact && !available.has(exact.name)) return []
  const matches = skillsOnly ? [] : commands.flatMap(command => {
    const score = available.has(command.name) ? rank(command, name) : undefined
    return score === undefined ? [] : [{ name: command.name, score }]
  }).sort((a, b) => a.score - b.score)
  const skillNamePrefix = SKILL_TOKEN_PREFIX.startsWith(draft.toLowerCase()) ? "" : name
  return [
    ...matches.map(({ name }) => ({ name } as const)),
    ...skills.filter((skill) => namesSkillToken(skill.name) && skill.name.toLowerCase().startsWith(skillNamePrefix))
      .map((skill) => ({ ...skill, skill: true } as const)),
  ]
}

function useCommandSkills(cwd: string | undefined, session: Session | undefined, focused: boolean, online: boolean) {
  const sessionId = session?.sessionId
  const branchId = session?.branchId
  const available = online && (session ? connection.supports("session.skills") : !!cwd && connection.supports("skills.catalog"))
  const scope = available ? JSON.stringify([cwd, sessionId, branchId]) : undefined
  const [catalog, setCatalog] = useState<{ scope: string; skills: SkillChoice[] }>()
  const request = useRef(0)
  const skills = scope && catalog?.scope === scope ? catalog.skills : undefined

  async function load(refresh: boolean) {
    if (!scope) return
    const id = ++request.current
    if (refresh) await connection.client.call("skills.refresh", { cwd }, readAck)
    if (id !== request.current) return
    const items = sessionId !== undefined
      ? (await chat.sessionSkills(sessionId, branchId)).filter(skill => skill.userInvocable)
      : (await connection.client.call("skills.catalog", { cwd }, readSkills)).entries
        .filter(skill => skill.enabled && skill.userInvocable && skill.shadowedBy === undefined)
    if (id === request.current) setCatalog({ scope, skills: items })
  }

  const loadOnOpen = sessionId !== undefined || focused
  useEffect(() => {
    if (!scope) setCatalog(undefined)
    return () => { request.current++ }
  }, [scope])
  useEffect(() => {
    if (scope && !skills && loadOnOpen) void load(false).catch(() => {})
  }, [scope, skills, loadOnOpen])
  return { skills: skills ?? [], available, reload: available && cwd ? () => load(true) : undefined }
}

type PaletteOptions = Context & {
  cwd?: string
  online: boolean
  focused: boolean
  replace: (from: number, to: number, text: string) => void
  fill: (text: string) => void
  apply: () => void
  operate: (action: () => Promise<void>) => Promise<void>
}

export function useCommandPalette(draft: string, enabled: boolean, slash: boolean, options: PaletteOptions) {
  const { skills, available: skillsAvailable, reload } = useCommandSkills(options.cwd, options.session, options.focused, options.online)
  const context = { ...options, reload }
  const id = useId()
  const [selection, setSelection] = useState<PromptSelection>()
  const [dismissed, setDismissed] = useState<string>()
  const [position, setPosition] = useState<{ query: string; index: number }>()
  const token = skillsAvailable && /(?:^|\s)(\$[A-Za-z0-9_.-]*)$/.exec(selection?.before ?? "")?.[1]
  const skill = token && selection ? { text: token, from: selection.at - token.length, to: selection.at + Number(selection.spaceAfter) } : undefined
  const query = skill?.text ?? draft
  const key = skill ? `${skill.from}:${query}` : query
  const visible = enabled && selection && key !== dismissed && (skill || (slash && draft.startsWith("/")))
  const choices = visible ? commandChoices(query, new Set(commands.filter(command => command.bind(context)).map(command => command.name)), skills) : []
  const open = enabled && selection !== undefined && key !== dismissed && (skill !== undefined || choices.length > 0)
  const selected = Math.min(position?.query === key ? position.index : 0, choices.length - 1)

  function dispatch(command: Command, words: string) {
    void options.operate(async () => {
      const run = command.bind(context)
      if (!run) throw new Error(translate(command.name === "effort" ? "command.effortUnavailable"
        : command.name === "branch" ? "composer.branchUnavailable" : "command.unavailable"))
      if (words && !command.argument) throw new Error(translate("command.noArguments"))
      if (!words && command.argument === "required") return options.fill(`/${command.name} `)
      const result = run(words, options.apply)
      if (result === "pending") return
      const title = await result
      if (title) useToastStore().push({ tone: "info", title, persistent: true })
      options.apply()
    })
  }

  function submit(): boolean {
    if (!slash) return false
    const match = /^\/([^\s]+)(?:\s+([\s\S]*))?$/.exec(draft)
    if (!match) return false
    const command = namedCommand(match[1]!.toLowerCase())
    if (!command) return false
    if (enabled) dispatch(command, match[2]?.trim() ?? "")
    return true
  }

  function choose(index: number, complete = false) {
    const choice = choices[index]
    if (!choice) return
    if (choice.skill) {
      const text = `${SKILL_TOKEN_PREFIX}${choice.name} `
      if (skill) options.replace(skill.from, skill.to, text)
      else options.fill(text)
      return
    }
    const command = namedCommand(choice.name)!
    const space = command.argument !== undefined
    const exactCompact = command.name === "compact" && draft.toLowerCase() === "/compact"
    if (complete || (space && !exactCompact)) options.fill(`/${command.name}${space ? " " : ""}`)
    else dispatch(command, "")
  }

  function keyDown(event: KeyboardEvent) {
    if (!open) return false
    if (event.key === "Escape" && skill) {
      setDismissed(key)
      event.stopPropagation()
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      if (choices.length) setPosition({ query: key, index: (selected + (event.key === "ArrowDown" ? 1 : -1) + choices.length) % choices.length })
    } else if ((event.key === "Enter" || event.key === "Tab") && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
      choose(selected, event.key === "Tab")
    } else return false
    return true
  }

  function update(next?: PromptSelection) {
    if (next?.before !== selection?.before || next?.at !== selection?.at || next?.spaceAfter !== selection?.spaceAfter) {
      setDismissed(undefined)
      if (selection && next) setPosition(undefined)
      setSelection(next)
    }
  }

  return { open, id, choices, selected, skillsOnly: skill !== undefined, choose, keyDown, update, submit,
    activeOption: selected < 0 ? undefined : `${id}-${selected}` }
}

export function CommandPalette({ id, choices, selected, skillsOnly, choose }: {
  id: string
  choices: readonly CommandChoice[]
  selected: number
  skillsOnly: boolean
  choose: (index: number) => void
}) {
  const active = useRef<HTMLDivElement>(null)
  useEffect(() => { active.current?.scrollIntoView({ block: "nearest" }) }, [selected])
  return <div className="rw-command-palette">
    <ListBox {...candidateListProps} id={id} selectedKeys={[selected]}
      aria-label={translate(skillsOnly ? "composer.skills" : "composer.commands")}>
      {choices.map((choice, index) => {
        const name = skillsOnly ? choice.name : `${choice.skill ? SKILL_TOKEN_PREFIX : "/"}${choice.name}`
        const description = choice.skill ? choice.description : translate(`composer.command.${choice.name}`)
        return <ListBox.Item key={index} id={index} textValue={name} ref={selected === index ? active : undefined}
          render={renderCandidate(`${id}-${index}`)} onPress={() => choose(index)}>
          <code title={name}>{name}</code>
          <span title={description}>{description}</span>
        </ListBox.Item>
      })}
    </ListBox>
    {skillsOnly && choices.length === 0 && <p className="rw-command-empty" role="status">{translate("composer.noMatchingSkills")}</p>}
    <small><Kbd>↑ ↓</Kbd><Kbd>Enter</Kbd><Kbd>Tab</Kbd><Kbd>Esc</Kbd></small>
  </div>
}

async function contextCommand(name: "compact" | "usage", { sessionId, branchId }: Session, words?: string): Promise<string> {
  if (name === "compact") {
    const focus = words?.trim() || undefined
    if (focus && new TextEncoder().encode(focus).length > 2048) throw new Error(translate("command.focusTooLong"))
    const result = await chat.compact(sessionId, branchId, focus)
    return result.status === "completed" ? translate("command.compacted") : `${translate("command.compactSkipped")} · ${result.reason}`
  }
  const [reading, totals] = await Promise.all([
    chat.usage(sessionId, branchId),
    chat.usageTotals(sessionId),
  ])
  const input = Math.round(reading.estimatedInputTokens)
  const window = Math.round(reading.contextWindow)
  const contextLine = translate("command.usage", {
    input: input.toLocaleString(),
    window: window.toLocaleString(),
    percent: window > 0 ? Math.floor((input * 100) / window) : 0,
    basis: reading.baselineSource === "provider_baseline" ? translate("command.basisProvider") : translate("command.basisEstimated"),
    output: Math.round(reading.outputTokens).toLocaleString(),
    threshold: Math.round(reading.thresholdTokens).toLocaleString(),
  })
  if (totals === undefined) return contextLine
  const totalTokens = Math.round(totals.total.totalTokens)
  const promptTokens = Math.round(totals.total.promptTokens)
  const completionTokens = Math.round(totals.total.completionTokens)
  const compactionTokens = Math.round(totals.compaction.totalTokens)
  const reviewTokens = Math.round(totals.approvalReview.totalTokens)
  let totalLine = translate("command.usageTotal", {
    total: totalTokens.toLocaleString(),
    input: promptTokens.toLocaleString(),
    output: completionTokens.toLocaleString(),
  })
  if (compactionTokens > 0 || reviewTokens > 0) {
    const parts = [
      translate("command.usageBreakdownConversation", { tokens: Math.round(totals.conversation.totalTokens).toLocaleString() }),
    ]
    if (compactionTokens > 0) {
      parts.push(translate("command.usageBreakdownCompaction", { tokens: compactionTokens.toLocaleString() }))
    }
    if (reviewTokens > 0) {
      parts.push(translate("command.usageBreakdownAutoReview", { tokens: reviewTokens.toLocaleString() }))
    }
    totalLine = `${totalLine} · ${parts.join(" · ")}`
  }
  return `${contextLine}\n${totalLine}`
}

async function goalCommand({ sessionId, branchId, methods }: Session, words: string): Promise<string> {
  const request = parseGoalRequest(words)
  if (request === undefined) return translate("goal.usage")
  const current = await chat.readLineGoal(sessionId, branchId)
  const call = goalCall(request, current)
  if (call !== undefined) {
    if (!methods.includes(`session.goal.${call}`)) throw new Error(translate("command.unavailable"))
    await chat.writeGoal(sessionId, call, goalObjective(request), branchId)
    return translate("goal.sent", { action: translate(`goal.action.${call}`) })
  }
  if (current === undefined) return translate("goal.none")
  const { status, evaluator, objective } = current
  const label = translate(`goal.status.${status.kind}`, status.kind === "paused" ? { reason: status.reason.replaceAll("_", " ") } : undefined)
  return `${translate("goal.line", { status: label })}${evaluator ? ` · ${translate("goal.evaluator")}` : ""}\n${objective}`
}

async function loopCommand({ sessionId, branchId, methods }: Session, words: string): Promise<string> {
  const request = parseLoopRequest(words)
  if (request === undefined) return translate("loop.usage")
  if (request.form === "show") return loopReport(await chat.readLoops(sessionId, branchId)).join("\n")
  if (!methods.includes(`session.loop.${request.form}`)) throw new Error(translate("command.unavailable"))
  if (request.form === "start") {
    const interval = request.interval === undefined ? undefined : intervalSeconds(request.interval)
    const id = await chat.startLoop(sessionId, request.prompt, interval, branchId)
    return translate("loop.started", { id })
  }
  let id = request.loopId
  if (id === undefined) {
    const live = (await chat.readLoops(sessionId, branchId)).filter(({ state }) => state !== "stopped" && state !== "expired")
    if (live.length !== 1) return translate("loop.noSingle")
    id = live[0]!.loopId
  }
  await chat.stopLoop(sessionId, id)
  return translate("loop.stopped", { id })
}
