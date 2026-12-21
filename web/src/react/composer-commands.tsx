import { Kbd, ListBox } from "@heroui/react"
import { useEffect, useId, useRef, useState } from "react"
import { goalCall, goalObjective, parseGoalRequest } from "../goal"
import { translate } from "./i18n"
import { intervalSeconds, loopReport, parseLoopRequest } from "../loop"
import { namesSkillToken, SKILL_TOKEN_PREFIX, skillCommandQuery } from "../skill-token"
import { candidateListProps, renderCandidate } from "./composer-controls"
import type { PromptSelection } from "./prompt-editor"
import { chat } from "./stores"

export const commandOrder = [
  "new", "models", "compact", "usage", "effort", "permissions", "branch", "fork", "goal", "loop", "scheduled",
] as const
export type CommandName = typeof commandOrder[number]
export type SkillChoice = { name: string; description: string }
export type CommandChoice = { name: CommandName; skill?: false } | { name: string; skill: true; description: string }

export function takesWords(name: CommandName): boolean {
  return name === "branch" || name === "goal" || name === "loop" || name === "effort"
}

export function commandChoices(draft: string, available: ReadonlySet<CommandName>, skills: readonly SkillChoice[]): CommandChoice[] {
  if (draft.startsWith("$")) {
    const query = draft.slice(1).toLowerCase()
    const matches = skills.filter(({ name }) => namesSkillToken(name) && name.toLowerCase().includes(query))
    return matches.sort((a, b) => Number(b.name.toLowerCase().startsWith(query)) - Number(a.name.toLowerCase().startsWith(query)))
      .map((skill) => ({ ...skill, skill: true }))
  }
  if (!/^\/[A-Za-z0-9_.-]*(?::[A-Za-z0-9_.-]*)?$/.test(draft)) return []
  const { name, skillsOnly } = skillCommandQuery(draft)
  const commands = skillsOnly ? [] : commandOrder.filter((command) => available.has(command) && command.startsWith(name))
  const skillNamePrefix = SKILL_TOKEN_PREFIX.startsWith(draft.toLowerCase()) ? "" : name
  return [
    ...commands.map((name) => ({ name } as const)),
    ...skills.filter((skill) => namesSkillToken(skill.name) && skill.name.toLowerCase().startsWith(skillNamePrefix))
      .map((skill) => ({ ...skill, skill: true } as const)),
  ]
}

export function useCommandPalette(draft: string, enabled: boolean, slash: boolean, available: ReadonlySet<CommandName>,
  skills: readonly SkillChoice[], skillsAvailable: boolean, replace: (from: number, to: number, text: string) => void,
  select: (choice: CommandChoice, complete: boolean) => void) {
  const id = useId()
  const [selection, setSelection] = useState<PromptSelection>()
  const [dismissed, setDismissed] = useState<string>()
  const [position, setPosition] = useState<{ query: string; index: number }>()
  const token = skillsAvailable && /(?:^|\s)(\$[A-Za-z0-9_.-]*)$/.exec(selection?.before ?? "")?.[1]
  const skill = token && selection ? { text: token, from: selection.at - token.length, to: selection.at + Number(selection.spaceAfter) } : undefined
  const query = skill?.text ?? draft
  const key = skill ? `${skill.from}:${query}` : query
  const choices = enabled && selection && key !== dismissed && (skill || (slash && draft.startsWith("/"))) ? commandChoices(query, available, skills) : []
  const open = enabled && selection !== undefined && key !== dismissed && (skill !== undefined || choices.length > 0)
  const selected = Math.min(position?.query === key ? position.index : 0, choices.length - 1)

  function choose(index: number, complete = false) {
    const choice = choices[index]
    if (!choice) return
    if (skill && choice.skill) replace(skill.from, skill.to, `${SKILL_TOKEN_PREFIX}${choice.name} `)
    else select(choice, complete)
  }

  function keyDown(event: KeyboardEvent, dismissSlash = false) {
    if (!open) return false
    if (event.key === "Escape" && (skill || dismissSlash)) {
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

  return { open, id, choices, selected, skillsOnly: skill !== undefined, choose, keyDown, update,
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

export async function contextCommand(name: "compact" | "usage", sessionId: string, branchId: string): Promise<string> {
  if (name === "compact") {
    const result = await chat.compact(sessionId, branchId)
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

export async function goalCommand(sessionId: string, branchId: string, words: string): Promise<string> {
  const request = parseGoalRequest(words)
  if (request === undefined) return translate("goal.usage")
  const current = await chat.readLineGoal(sessionId, branchId)
  const call = goalCall(request, current)
  if (call !== undefined) {
    await chat.writeGoal(sessionId, call, goalObjective(request), branchId)
    return translate("goal.sent", { action: translate(`goal.action.${call}`) })
  }
  if (current === undefined) return translate("goal.none")
  const { status, evaluator, objective } = current
  const label = translate(`goal.status.${status.kind}`, status.kind === "paused" ? { reason: status.reason.replaceAll("_", " ") } : undefined)
  return `${translate("goal.line", { status: label })}${evaluator ? ` · ${translate("goal.evaluator")}` : ""}\n${objective}`
}

export async function loopCommand(sessionId: string, branchId: string, words: string): Promise<string> {
  const request = parseLoopRequest(words)
  if (request === undefined) return translate("loop.usage")
  if (request.form === "show") return loopReport(await chat.readLoops(sessionId, branchId)).join("\n")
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
