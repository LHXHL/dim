/**
 * Which extra answers a tool approval offers, following the TUI's
 * `crates/dim-cli/src/permission.rs` (`always_command`) and `ui/prompts.rs`
 * (`grant_for`). The App Server enforces every rule and grant; these checks
 * only decide what the prompt shows.
 */
import type { ApprovalRequest } from "./rpc/protocol"
import type { CommandRule } from "./rpc/general-settings"

/** Characters that make a command more than one simple command. */
const COMMAND_SEPARATORS = /[;&|`()<>$\r\n]/

/** The simple command an "always allow" answer may save, or `undefined`. */
export function alwaysCommand(request: ApprovalRequest): string | undefined {
  if (request.call.name !== "exec" && request.call.name !== "execute") return undefined
  const command = request.call.input.command
  if (typeof command !== "string" || COMMAND_SEPARATORS.test(command) || command.trim() === "") return undefined
  return command
}

/** The exact allow rule for a simple command: its words, one space apart. */
export function alwaysRule(command: string): CommandRule {
  return { command: command.split(/\s+/).filter((word) => word !== "").join(" "), match: "exact", decision: "allow" }
}

/** Whether `existing` already allows exactly what `rule` allows. */
export function sameRule(existing: CommandRule, rule: CommandRule): boolean {
  return existing.decision === rule.decision && existing.match === rule.match && existing.command.split(/\s+/).filter((word) => word !== "").join(" ") === rule.command
}

/** Validates a command allow rule against the pending approval's simple command. */
export function commandRuleMatchesPending(request: ApprovalRequest, rule: CommandRule): CommandRule | undefined {
  const pending = alwaysCommand(request)
  if (pending === undefined) return undefined
  if (rule.decision !== "allow" || (rule.match !== "exact" && rule.match !== "prefix")) return undefined
  if (COMMAND_SEPARATORS.test(rule.command)) return undefined
  const pendingWords = pending.split(/\s+/).filter((word) => word !== "")
  const ruleWords = rule.command.split(/\s+/).filter((word) => word !== "")
  if (pendingWords.length === 0 || ruleWords.length === 0) return undefined
  const matches = rule.match === "exact"
    ? pendingWords.length === ruleWords.length && ruleWords.every((word, index) => pendingWords[index] === word)
    : ruleWords.length <= pendingWords.length && ruleWords.every((word, index) => pendingWords[index] === word)
  if (!matches) return undefined
  return { command: ruleWords.join(" "), match: rule.match, decision: "allow" }
}

/** Validated command rule suggested by auto-review, or `undefined` if absent or unrelated. */
export function suggestedCommandRule(request: ApprovalRequest): CommandRule | undefined {
  const suggested = request.review?.suggestedRule
  if (suggested?.kind !== "command_rule") return undefined
  return commandRuleMatchesPending(request, {
    command: suggested.command,
    match: suggested.match,
    decision: "allow",
  })
}

/** Whether an approval is verified to target the local environment. */
export function isVerifiedLocalApproval(env: string | undefined, environmentsSupported: boolean): boolean {
  if (env !== undefined) return env === "local"
  return !environmentsSupported
}

export const REQUEST_RESOURCE_ACCESS_TOOL = "request_resource_access"

export function isResourceAccessRequest(request: ApprovalRequest): boolean {
  return request.call.name === REQUEST_RESOURCE_ACCESS_TOOL
}

export function resourceAccessGrant(
  request: ApprovalRequest,
): { path: string; kind: "file" | "dir"; mode: "read" | "write"; reason: string } | undefined {
  if (!isResourceAccessRequest(request)) return undefined
  const { path, kind, mode, reason } = request.call.input
  if (typeof path !== "string" || path.trim() === "") return undefined
  if (kind !== "file" && kind !== "dir") return undefined
  if (mode !== "read" && mode !== "write") return undefined
  if (typeof reason !== "string" || reason.trim() === "") return undefined
  return { path, kind, mode, reason }
}

/** The session grant a file tool's approval may add: its path, read or write. */
export function fileGrant(
  request: ApprovalRequest,
  options?: { environmentsSupported?: boolean },
): { path: string; kind: "file"; mode: "read" | "write" } | undefined {
  if (!isVerifiedLocalApproval(request.env, options?.environmentsSupported ?? false)) return undefined
  const tool = request.call.name
  if (tool !== "read" && tool !== "write" && tool !== "edit") return undefined
  const path = request.call.input.path
  if (typeof path !== "string" || path.trim() === "") return undefined
  return { path, kind: "file", mode: tool === "read" ? "read" : "write" }
}
