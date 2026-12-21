/**
 * Strict readers for App Server replies and notifications: the one place the
 * web workspace parses wire data. A value that does not match its contract
 * throws a ProtocolError here; nothing past this file re-checks shapes.
 */
import type {
  ActiveReview,
  ApprovalRequest,
  ApprovalReviewOutcome,
  ApprovalReviewRisk,
  ApprovalReviewSummary,
  AskCall,
  AskQuestion,
  CompactResult,
  ContextUsage,
  FileCandidate,
  PermissionPolicy,
  PermissionPreset,
  PermissionState,
  MemberApprovalDetail,
  BranchCreateResult,
  BranchSource,
  BranchSummary,
  CreateResult,
  Delegation,
  EventContent,
  HelloResult,
  HistoryPage,
  ModelFailure,
  ModelId,
  ModelRetryProgress,
  ModelUpdateResult,
  Notification,
  OperatorBlock,
  ProviderCatalog,
  ProviderModel,
  ProviderPresentation,
  ProviderSummary,
  RawBlock,
  RuleSuggestion,
  SessionEnvironmentsReply,
  SessionEvent,
  SessionSummary,
  SessionTitle,
  SessionUsageSummary,
  ToolMode,
  ToolModeState,
  ToolResult,
  UsageTotals,
  UserInput,
  WithdrawResult,
} from "./protocol"
import { ROOT_BRANCH_ID } from "./protocol"

export class ProtocolError extends Error {
  override name = "ProtocolError"
}

type Json = Record<string, unknown>

function readMcp(value: unknown, at: string): import("./protocol").McpToolIdentity | undefined {
  if (value === undefined || value === null) return undefined
  const source = obj(value, at)
  return { serverId: str(source, "serverId", at), toolName: str(source, "toolName", at) }
}

function fail(at: string, expected: string): never {
  throw new ProtocolError(`Invalid ${at}: expected ${expected}`)
}

function obj(value: unknown, at: string): Json {
  if (value === null || typeof value !== "object" || Array.isArray(value)) fail(at, "an object")
  return value as Json
}

function arr(value: unknown, at: string): unknown[] {
  if (!Array.isArray(value)) fail(at, "an array")
  return value
}

function str(source: Json, key: string, at: string): string {
  const value = source[key]
  if (typeof value !== "string") fail(`${at}.${key}`, "a string")
  return value
}

function optStr(source: Json, key: string, at: string): string | undefined {
  return source[key] === undefined || source[key] === null ? undefined : str(source, key, at)
}

function num(source: Json, key: string, at: string): number {
  const value = source[key]
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) fail(`${at}.${key}`, "a nonnegative safe integer")
  return value
}

function optNum(source: Json, key: string, at: string): number | undefined {
  return source[key] === undefined || source[key] === null ? undefined : num(source, key, at)
}

/** A nonnegative finite number; token counts are floats on the wire. */
function finite(source: Json, key: string, at: string): number {
  const value = source[key]
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) fail(`${at}.${key}`, "a nonnegative number")
  return value
}

function bool(source: Json, key: string, at: string): boolean {
  const value = source[key]
  if (typeof value !== "boolean") fail(`${at}.${key}`, "a boolean")
  return value
}

function modelId(value: unknown, at: string): ModelId {
  const source = obj(value, at)
  return { providerId: str(source, "providerId", at), modelId: str(source, "modelId", at) }
}

/** A provider's own wording for a failure; absent when the host supplied none. */
function readPresentation(value: unknown, at: string): ProviderPresentation | undefined {
  if (value === undefined || value === null) return undefined
  const source = obj(value, at)
  const serverMessage = optStr(source, "serverMessage", at)
  const requestId = optStr(source, "requestId", at)
  const action = optStr(source, "action", at)
  return {
    source: str(source, "source", at),
    reason: str(source, "reason", at),
    ...(serverMessage === undefined ? {} : { serverMessage }),
    ...(requestId === undefined ? {} : { requestId }),
    ...(action === undefined ? {} : { action }),
  }
}

/** Why a model request failed; absent on events written before the fact existed. */
function readModelFailure(value: unknown, at: string): ModelFailure | undefined {
  if (value === undefined || value === null) return undefined
  const source = obj(value, at)
  const status = source.status === undefined || source.status === null ? undefined : num(source, "status", at)
  const providerCode = optStr(source, "providerCode", at)
  const requestId = optStr(source, "requestId", at)
  const reason = optStr(source, "reason", at)
  const retryAfterMs = source.retryAfterMs === undefined || source.retryAfterMs === null ? undefined : num(source, "retryAfterMs", at)
  const retried = source.retried === undefined || source.retried === null ? undefined : bool(source, "retried", at)
  const thinkingPartId = optStr(source, "thinkingPartId", at)
  const cause = source.cause === undefined || source.cause === null ? [] : arr(source.cause, `${at}.cause`).map((frame, index) => {
    if (typeof frame !== "string") fail(`${at}.cause[${index}]`, "a string")
    return frame
  })
  return {
    kind: str(source, "kind", at),
    ...(status === undefined ? {} : { status }),
    ...(providerCode === undefined ? {} : { providerCode }),
    ...(requestId === undefined ? {} : { requestId }),
    ...(reason === undefined ? {} : { reason }),
    cause,
    attempts: num(source, "attempts", at),
    waitedMs: num(source, "waitedMs", at),
    ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
    ...(retried === undefined ? {} : { retried }),
    ...(thinkingPartId === undefined ? {} : { thinkingPartId }),
  }
}

/** The retry a model request is waiting to make; absent when none is pending. */
function readRetryProgress(value: unknown, at: string): ModelRetryProgress | undefined {
  if (value === undefined || value === null) return undefined
  const source = obj(value, at)
  const reason = optStr(source, "reason", at)
  return {
    attempt: num(source, "attempt", at),
    maxAttempts: num(source, "maxAttempts", at),
    retryAtMs: num(source, "retryAtMs", at),
    kind: str(source, "kind", at),
    ...(reason === undefined ? {} : { reason }),
  }
}

export function readHello(value: unknown): HelloResult {
  const source = obj(value, "hello")
  let daemonProfile: HelloResult["daemonProfile"]
  if (source.daemonProfile !== undefined) {
    const profile = obj(source.daemonProfile, "hello.daemonProfile")
    const kind = str(profile, "kind", "hello.daemonProfile")
    if (kind === "configured") daemonProfile = { kind, modelConfigSha256: str(profile, "modelConfigSha256", "hello.daemonProfile") }
    else if (kind === "product" || kind === "mock") daemonProfile = { kind }
  }
  return {
    ...(daemonProfile && { daemonProfile }),
    instanceId: str(source, "instanceId", "hello"),
    serverVersion: str(source, "serverVersion", "hello"),
    protocolVersion: num(source, "protocolVersion", "hello"),
    features: arr(source.features, "hello.features").map((feature, index) => {
      if (typeof feature !== "string") fail(`hello.features[${index}]`, "a string")
      return feature
    }),
  }
}

/** A reply whose content the caller does not use (`{}`, a barrier, the submitted event). */
export function readAck(value: unknown): void {
  obj(value, "reply")
}

function reportFiles(value: unknown) {
  const source = obj(value, "report.files")
  return { "report.md": str(source, "report.md", "report.files"), "diagnostics.json": str(source, "diagnostics.json", "report.files") }
}

export function readLocalReportPlan(value: unknown) {
  const plan = obj(value, "report.plan")
  if (obj(plan.generation, "report.plan.generation").kind !== "local") fail("report.plan.generation.kind", "local")
  return { planId: str(plan, "planId", "report.plan"), files: reportFiles(plan.files) }
}

export function readPreparedReport(value: unknown) {
  const source = obj(value, "session.report.prepare")
  return { reportId: str(source, "reportId", "report"), plan: readLocalReportPlan(source.plan) }
}

export function readGeneratedReport(value: unknown) {
  const source = obj(value, "session.report.generate")
  const archive = obj(source.archive, "report.archive")
  const bytes = Uint8Array.from(atob(str(archive, "base64", "report.archive")), ch => ch.charCodeAt(0))
  return {
    body: str(source, "body", "report"), files: reportFiles(source.files),
    filename: str(archive, "filename", "report.archive"), zip: new Blob([bytes], { type: "application/zip" }),
  }
}

/** `session.methods` of one Session: the method names it serves. */
/** `session.skills`: the Skills the palettes offer, with the operator-invocable flag. */
export function readSessionSkills(value: unknown): Array<{ name: string; description: string; userInvocable: boolean }> {
  const at = "session.skills"
  const source = obj(value, at)
  return arr(source.skills, `${at}.skills`).map((item, index) => {
    const rowAt = `${at}.skills[${index}]`
    const skill = obj(item, rowAt)
    return {
      name: str(skill, "name", rowAt),
      description: str(skill, "description", rowAt),
      userInvocable: skill.userInvocable === undefined ? true : bool(skill, "userInvocable", rowAt),
    }
  })
}

export function readSessionMethods(value: unknown): string[] {
  const at = "session.methods"
  return arr(obj(value, at).methods, `${at}.methods`).map((item, index) => str(obj(item, `${at}.methods[${index}]`), "name", `${at}.methods[${index}]`))
}

export function readCompactResult(value: unknown): CompactResult {
  const at = "session.context.compact"
  const source = obj(value, at)
  const status = str(source, "status", at)
  if (status === "completed") return { status }
  if (status === "skipped") return { status, reason: str(source, "reason", at) }
  fail(`${at}.status`, "completed or skipped")
}

export function readContextUsage(value: unknown): ContextUsage {
  const at = "session.context.usage"
  const source = obj(value, at)
  return {
    contextWindow: finite(source, "contextWindow", at),
    outputTokens: finite(source, "outputTokens", at),
    thresholdTokens: finite(source, "thresholdTokens", at),
    estimatedInputTokens: finite(source, "estimatedInputTokens", at),
    baselineSource: str(source, "baselineSource", at),
  }
}

function readUsageTotals(value: unknown, at: string): UsageTotals {
  const source = obj(value, at)
  const cacheReadTokens = source.cacheReadTokens === undefined || source.cacheReadTokens === null ? undefined : finite(source, "cacheReadTokens", at)
  const cacheWriteTokens = source.cacheWriteTokens === undefined || source.cacheWriteTokens === null ? undefined : finite(source, "cacheWriteTokens", at)
  const cost = source.cost === undefined || source.cost === null ? undefined : finite(source, "cost", at)
  const currency = optStr(source, "currency", at)
  return {
    calls: num(source, "calls", at),
    promptTokens: finite(source, "promptTokens", at),
    completionTokens: finite(source, "completionTokens", at),
    totalTokens: finite(source, "totalTokens", at),
    ...(cacheReadTokens === undefined ? {} : { cacheReadTokens }),
    ...(cacheWriteTokens === undefined ? {} : { cacheWriteTokens }),
    ...(cost === undefined ? {} : { cost }),
    ...(currency === undefined ? {} : { currency }),
  }
}

export function readSessionUsageTotals(value: unknown): SessionUsageSummary {
  const at = "session.context.totals"
  const source = obj(value, at)
  return {
    total: readUsageTotals(source.total, `${at}.total`),
    conversation: readUsageTotals(source.conversation, `${at}.conversation`),
    compaction: readUsageTotals(source.compaction, `${at}.compaction`),
    approvalReview: readUsageTotals(source.approvalReview, `${at}.approvalReview`),
  }
}

/** `session.fork`: the new Session's id. */
export function readForkedSessionId(value: unknown): string {
  return str(obj(value, "session.fork"), "sessionId", "session.fork")
}

function readSessionTitle(source: Json, at: string): SessionTitle {
  const title = source.title === null ? null : str(source, "title", at)
  const titleSource = source.titleSource
  if (titleSource !== null && titleSource !== "auto" && titleSource !== "manual") fail(`${at}.titleSource`, "auto, manual or null")
  if ((title === null) !== (titleSource === null)) fail(`${at}.titleSource`, "null exactly when title is null")
  return { title, titleSource, titleRevision: num(source, "titleRevision", at) }
}

function readBranchSummary(value: unknown, at: string): BranchSummary {
  const source = obj(value, at)
  return {
    defaultBranchId: str(source, "defaultBranchId", at),
    branchCount: num(source, "branchCount", at),
    openBranchCount: num(source, "openBranchCount", at),
    hasBranches: bool(source, "hasBranches", at),
  }
}

export function readSummaries(value: unknown): SessionSummary[] {
  return arr(value, "session.summaries").map((item, index) => {
    const at = `session.summaries[${index}]`
    const source = obj(item, at)
    const preview = optStr(source, "preview", at)
    const pendingApprovalCount = optNum(source, "pendingApprovalCount", at)
    const pendingQuestionCount = optNum(source, "pendingQuestionCount", at)
    const lastAttentionAt = optNum(source, "lastAttentionAt", at)
    const origin = optStr(source, "origin", at)
    if (origin !== undefined && origin !== "client" && origin !== "acp" && origin !== "internal" && origin !== "unknown" && origin !== "automation") fail(`${at}.origin`, "client, acp, internal, unknown or automation")
    const parentSessionId = optStr(source, "parentSessionId", at)
    const closed = source.closed
    if (closed !== undefined && typeof closed !== "boolean") fail(`${at}.closed`, "a boolean")
    const sourceCwd = optStr(source, "sourceCwd", at)
    const branches = source.branches === undefined ? undefined : readBranchSummary(source.branches, `${at}.branches`)
    return {
      ...readSessionTitle(source, at),
      sessionId: str(source, "sessionId", at),
      cwd: str(source, "cwd", at),
      model: modelId(source.model, `${at}.model`),
      createdAt: num(source, "createdAt", at),
      running: bool(source, "running", at),
      sequence: num(source, "sequence", at),
      ...(preview === undefined ? {} : { preview }),
      ...(pendingApprovalCount === undefined ? {} : { pendingApprovalCount }),
      ...(pendingQuestionCount === undefined ? {} : { pendingQuestionCount }),
      ...(lastAttentionAt === undefined ? {} : { lastAttentionAt }),
      ...(origin === undefined ? {} : { origin }),
      ...(parentSessionId === undefined ? {} : { parentSessionId }),
      ...(closed === undefined ? {} : { closed: closed as boolean }),
      ...(sourceCwd === undefined ? {} : { sourceCwd }),
      ...(branches === undefined ? {} : { branches }),
      updatedAt: num(source, "updatedAt", at),
    }
  })
}

export function readCreate(value: unknown): CreateResult {
  const source = obj(value, "session.create")
  return {
    sessionId: str(source, "sessionId", "session.create"),
    model: modelId(source.model, "session.create.model"),
    sequence: num(source, "sequence", "session.create"),
  }
}

export function readBranchCreate(value: unknown): BranchCreateResult {
  const source = obj(value, "session.branch_create")
  const branch = obj(source.branch, "session.branch_create.branch")
  const at = "session.branch_create.branch"
  return {
    branchId: str(branch, "branchId", at),
    ...(branch.parentBranchId === undefined || branch.parentBranchId === null ? {} : { parentBranchId: str(branch, "parentBranchId", at) }),
    ...(branch.branchPoint === undefined || branch.branchPoint === null ? {} : { branchPoint: num(branch, "branchPoint", at) }),
    ...(branch.createEvent === undefined || branch.createEvent === null ? {} : { createEvent: num(branch, "createEvent", at) }),
    ...(branch.title === undefined || branch.title === null ? {} : { title: str(branch, "title", at) }),
  }
}

export function readHistory(value: unknown): HistoryPage {
  const source = obj(value, "session.history")
  return {
    events: arr(source.events, "session.history.events").map((event, index) => readEvent(event, `session.history.events[${index}]`)),
    through: num(source, "through", "session.history"),
    nextAfter: num(source, "nextAfter", "session.history"),
    done: bool(source, "done", "session.history"),
    ...(source.nextBefore === undefined ? {} : { nextBefore: num(source, "nextBefore", "session.history") }),
    ...(source.turnStart === undefined ? {} : { turnStart: num(source, "turnStart", "session.history") }),
  }
}

export function readDisplayHistory(value: unknown): HistoryPage {
  const at = "session.history.display"
  const source = obj(value, at)
  return {
    events: arr(source.items, `${at}.items`).map((item, index) => readEvent(item, `${at}.items[${index}]`)),
    through: num(source, "through", at),
    nextAfter: num(source, "nextAfter", at),
    done: bool(source, "done", at),
    ...(source.nextBefore === undefined ? {} : { nextBefore: num(source, "nextBefore", at) }),
    ...(source.turnStart === undefined ? {} : { turnStart: num(source, "turnStart", at) }),
  }
}

export function readModelUpdate(value: unknown): ModelUpdateResult {
  const source = obj(value, "session.model.update")
  return { model: modelId(source.model, "session.model.update.model"), outcome: str(source, "outcome", "session.model.update") }
}

/** `session.model.get`: one line's adopted configuration at that line's own committed cutoff (design §14). */
export type AdoptedConfiguration = { branchId: string; through: number; configuration?: { model: ModelId } }

export function readAdoptedConfiguration(value: unknown): AdoptedConfiguration {
  const at = "session.model.get"
  const source = obj(value, at)
  const configuration = source.configuration === undefined || source.configuration === null ? undefined : obj(source.configuration, `${at}.configuration`)
  return {
    branchId: str(source, "branchId", at),
    through: num(source, "through", at),
    ...(configuration === undefined ? {} : { configuration: { model: modelId(configuration.model, `${at}.configuration.model`) } }),
  }
}

/** A permission preset as the server names it; anything else is a protocol error. */
function readPreset(value: unknown, at: string): PermissionPreset {
  if (value === "read-only" || value === "workspace-write" || value === "auto-review" || value === "full-access") return value
  return fail(at, "a permission preset")
}

export function readPermissionPolicy(value: unknown, at: string): PermissionPolicy {
  const policy = obj(value, at)
  const list = (key: string) => arr(policy[key], `${at}.${key}`).map((item, index) => {
    if (typeof item !== "string") fail(`${at}.${key}[${index}]`, "a string")
    return item
  })
  return {
    preset: readPreset(policy.preset, `${at}.preset`),
    allowedTools: list("allowedTools"),
    disallowedTools: list("disallowedTools"),
  }
}

/** `session.permission.get`: the default branch's policy and the version a change must expect. */
export function readPermissionState(value: unknown): PermissionState {
  const at = "session.permission.get"
  const source = obj(value, at)
  return { version: num(source, "version", at), policy: readPermissionPolicy(source.policy, `${at}.policy`) }
}

/** A tool mode as the server names it; anything else is a protocol error. */
function readMode(value: unknown, at: string): ToolMode {
  if (value === "normal" || value === "codemode" || value === "shell") return value
  return fail(at, "a tool mode")
}

/** `session.tool_mode.get` and `.update`: the chosen mode and the mode in force. */
export function readToolModeState(value: unknown): ToolModeState {
  const at = "session.tool_mode"
  const source = obj(value, at)
  return { mode: readMode(source.mode, `${at}.mode`), effective: readMode(source.effective, `${at}.effective`) }
}

/** `session.permission.update`: the version the new policy is stored under. */
export function readPermissionVersion(value: unknown): number {
  return num(obj(value, "session.permission.update"), "version", "session.permission.update")
}

/** `session.files.search`: the files an `@` mention offers, best first. */
export function readFileCandidates(value: unknown): FileCandidate[] {
  const at = "session.files.search"
  return arr(obj(value, at).candidates, `${at}.candidates`).map((item, index) => {
    const entry = `${at}.candidates[${index}]`
    const source = obj(item, entry)
    return { relativePath: str(source, "relativePath", entry), absolutePath: str(source, "absolutePath", entry), dir: bool(source, "dir", entry) }
  })
}

export type ChangedFile = { path: string; status: "added" | "modified" }
export type WorkspaceChanges = { kind: "not_repository" } | { kind: "repository"; files: ChangedFile[] }

export function readWorkspaceChanges(value: unknown): WorkspaceChanges {
  const at = "session.files.changes"
  const source = obj(value, at)
  const kind = str(source, "kind", at)
  if (kind === "not_repository") return { kind }
  if (kind !== "repository") return fail(`${at}.kind`, "a workspace status")
  const files = arr(source.files, `${at}.files`).map((value, index): ChangedFile => {
    const entry = `${at}.files[${index}]`
    const file = obj(value, entry)
    const path = str(file, "path", entry)
    if (path.split("/").some((name) => name === "" || name === "." || name === "..")) return fail(`${entry}.path`, "a relative path")
    const status = str(file, "status", entry)
    if (status !== "added" && status !== "modified") return fail(`${entry}.status`, "a file change")
    return { path, status }
  })
  return { kind, files }
}

/** The file reference returned by the Web Session upload endpoint. */
export function readUploadedFile(value: unknown): { path: string; fileId: string; bytes: number } {
  const file = obj(value, "upload")
  return { path: str(file, "path", "upload"), fileId: str(file, "attachmentId", "upload"), bytes: num(file, "bytes", "upload") }
}

/** The `outcome` of a `session.model.update` that only changes preferences. */
export function readConfigurationOutcome(value: unknown): string {
  return str(obj(value, "session.model.update"), "outcome", "session.model.update")
}

export function readAccountProviders(value: unknown): Pick<ProviderSummary, "providerId" | "displayName">[] {
  return arr(value, "account.providers").map((item, index) => {
    const at = `account.providers[${index}]`
    const provider = obj(item, at)
    return { providerId: str(provider, "providerId", at), displayName: str(provider, "displayName", at) }
  })
}

/** `provider.catalog`: `{catalog: null}` when the provider has no catalog. */
/**
 * The reasoning effort values a catalog model accepts. Undefined unless the
 * model advertises reasoning preferences, as `/effort` requires (`configure.rs`).
 */
function readReasoningEfforts(model: Json, at: string): string[] | undefined {
  const metadata = model.metadata === undefined || model.metadata === null ? undefined : obj(model.metadata, `${at}.metadata`)
  const reasoning = metadata?.reasoning === undefined || metadata.reasoning === null ? undefined : obj(metadata.reasoning, `${at}.metadata.reasoning`)
  if (reasoning === undefined || reasoning.supported !== true) return undefined
  const capabilities = obj(model.capabilities, `${at}.capabilities`)
  if (capabilities.reasoning !== true) return undefined
  const efforts = reasoning.effortOptions === undefined || reasoning.effortOptions === null
    ? []
    : arr(reasoning.effortOptions, `${at}.metadata.reasoning.effortOptions`).map((effort, index) => {
      if (typeof effort !== "string") fail(`${at}.metadata.reasoning.effortOptions[${index}]`, "a string")
      return effort
    })
  if (reasoning.off !== undefined && reasoning.off !== null && !efforts.includes("none")) efforts.push("none")
  return efforts
}

export function readModelPage(value: unknown): { models: Array<{ providerId: string; providerName: string; model: ProviderModel; disabled: boolean }>; next?: ModelId } {
  const page = obj(value, "provider.models.query")
  const next = page.next === null ? undefined : modelId(page.next, "provider.models.query.next")
  return {
    models: arr(page.models, "provider.models.query.models").map((value, index) => {
      const at = `provider.models.query.models[${index}]`
      const row = obj(value, at)
      const model = obj(row.model, `${at}.model`)
      const efforts = readReasoningEfforts(model, `${at}.model`)
      return { providerId: str(row, "providerId", at), providerName: str(row, "providerName", at), disabled: bool(row, "disabled", at), model: { id: str(model, "id", at), name: str(model, "name", at), ...(optStr(model, "unavailableReason", at) === undefined ? {} : { unavailableReason: optStr(model, "unavailableReason", at) }), ...(efforts === undefined ? {} : { reasoningEfforts: efforts }) } }
    }),
    ...(next === undefined ? {} : { next }),
  }
}

export function readProviderCatalog(value: unknown): ProviderCatalog | undefined {
  const source = obj(value, "provider.catalog")
  if (source.catalog === null) return undefined
  const catalog = obj(source.catalog, "provider.catalog.catalog")
  return {
    models: arr(catalog.models, "provider.catalog.models").map((item, index) => {
      const at = `provider.catalog.models[${index}]`
      const model = obj(item, at)
      const unavailableReason = optStr(model, "unavailableReason", at)
      const reasoningEfforts = readReasoningEfforts(model, at)
      return {
        id: str(model, "id", at),
        name: str(model, "name", at),
        ...(unavailableReason === undefined ? {} : { unavailableReason }),
        ...(reasoningEfforts === undefined ? {} : { reasoningEfforts }),
      }
    }),
    disabledModelIds: arr(catalog.disabledModelIds, "provider.catalog.disabledModelIds").map((id, index) => {
      if (typeof id !== "string") fail(`provider.catalog.disabledModelIds[${index}]`, "a string")
      return id
    }),
  }
}

/**
 * `session.model.preview`: the model a Session created now would adopt, or
 * `undefined` when the owner resolves no usable model.
 */
export function readModelPreview(value: unknown): ModelId | undefined {
  const at = "session.model.preview"
  const model = modelId(obj(value, at).model, `${at}.model`)
  return model.providerId === "" || model.modelId === "" ? undefined : model
}


/** A user message's content blocks, kept as the server wrote them so a steer can resend them unchanged. */
function readUserInput(user: Json, at: string): UserInput {
  const content = arr(user.content, `${at}.content`).map((item, index) => obj(item, `${at}.content[${index}]`))
  return { content }
}

/** `session.input.withdraw`'s status; a steer adds a replacement input that arrives as its own event. */
export function readWithdrawResult(value: unknown): WithdrawResult {
  const at = "session.input.withdraw"
  const status = str(obj(value, at), "status", at)
  if (status === "deleted" || status === "notHeld") return { status }
  fail(`${at}.status`, "deleted or notHeld")
}

const SKILL_BLOCK = '<dim-skill name="'

/** A loaded Skill's block names it after the marker (Skills §9). */
function loadedSkill(text: string): string | undefined {
  if (!text.startsWith(SKILL_BLOCK)) return undefined
  const end = text.indexOf('"', SKILL_BLOCK.length)
  if (end < 0) return undefined
  return text.slice(SKILL_BLOCK.length, end)
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&quot;", '"')
    .replaceAll("&amp;", "&")
}

/**
 * The element names a submit check can append to a message, as
 * `crates/dim-agent-types/src/markup.rs` writes them: that crate owns the
 * vocabulary, and this is the one client that cannot link it. A name matches a
 * whole element, so a longer name that starts with one does not match.
 */
const RUNTIME_MARKERS = ["dim-hooks", "dim-skill", "dim-thread"] as const

/** The element `text` opens, when it opens one of those after the first block. */
function runtimeElement(index: number, text: string): (typeof RUNTIME_MARKERS)[number] | undefined {
  if (index === 0 || !text.startsWith("<")) return undefined
  return RUNTIME_MARKERS.find((name) => {
    if (!text.startsWith(`<${name}`)) return false
    const rest = text.slice(name.length + 1)
    return rest.startsWith(">") || /^\p{White_Space}/u.test(rest)
  })
}

/**
 * The operator's own content of a message in the order the server holds it:
 * each text run as it was written and each stored image where it stands, plus
 * the one line the message shows, the Skills its blocks loaded and how many
 * hook contexts it carries. A text block after the first that opens a runtime
 * element is not their words: a Skill shows as one line and a hook's context as
 * a count, so neither joins the content.
 */
function operatorContent(user: UserInput, at: string) {
  const content: OperatorBlock[] = []
  const runs: string[] = []
  const skills: string[] = []
  let hooks = 0
  user.content.forEach((block, index) => {
    if (block.type === "image") {
      const image = fileImage(block, `${at}[${index}]`)
      if (image !== undefined) content.push(image)
      return
    }
    if (block.type === "attachment") {
      const location = `${at}[${index}]`
      const text = str(block, "text", location)
      const mediaType = optStr(block, "mediaType", location)
      content.push({ type: "attachment", text, fileId: str(block, "fileId", location), name: str(block, "name", location), ...(mediaType === undefined ? {} : { mediaType }), bytes: num(block, "bytes", location) })
      runs.push(text)
      return
    }
    if (block.type !== "text" || typeof block.text !== "string") return
    const element = runtimeElement(index, block.text)
    if (element === "dim-skill") {
      const skill = loadedSkill(block.text)
      if (skill !== undefined) {
        skills.push(skill)
        return
      }
    }
    if (element === "dim-hooks") {
      hooks += 1
      return
    }
    if (element === "dim-thread") {
      return
    }
    content.push({ type: "text", text: block.text })
    runs.push(block.text)
  })
  return { content, text: runs.join("\n"), skills, hooks }
}

function textOf(blocks: unknown, at: string): string {
  return arr(blocks, at).flatMap((item, index) => {
    const block = obj(item, `${at}[${index}]`)
    return block.type === "text" || block.type === "attachment" ? [str(block, "text", `${at}[${index}]`)] : []
  }).join("\n")
}

/** One image block as the stored file reference a message can resend; another kind or source is not one. */
function fileImage(block: Json, at: string): import("./protocol").ImageBlock | undefined {
  if (block.type !== "image") return undefined
  const source = obj(block.source, `${at}.source`)
  if (source.type !== "file") return undefined
  return { type: "image", source: readUploadedImage({ image: source }) }
}

function fileImages(value: unknown, at: string): import("./protocol").ImageBlock[] {
  if (typeof value === "string") return []
  return arr(value, at).flatMap((item, index) => {
    const image = fileImage(obj(item, `${at}[${index}]`), `${at}[${index}]`)
    return image === undefined ? [] : [image]
  })
}

function toolResult(value: unknown, at: string): ToolResult {
  const source = obj(value, at)
  const text = typeof source.content === "string" ? source.content : textOf(source.content, `${at}.content`)
  const structured = source.structuredContent === undefined || source.structuredContent === null ? undefined : obj(source.structuredContent, `${at}.structuredContent`)
  const diff = typeof structured?.diff === "string" ? structured.diff : undefined
  const images = fileImages(source.content, `${at}.content`)
  return { text, ...(images.length === 0 ? {} : { images }), isError: source.isError === true, ...(diff === undefined ? {} : { diff }) }
}

function rawBlocks(blocks: unknown, at: string): RawBlock[] {
  if (blocks === undefined || blocks === null) return []
  return arr(blocks, at).flatMap((item, index) => {
    const block = obj(item, `${at}[${index}]`)
    if (block.type !== "raw") return []
    const key = optStr(block, "key", `${at}[${index}]`)
    return [{ text: str(block, "text", `${at}[${index}]`), ...(key === undefined ? {} : { key }), retire: block.retire === true }]
  })
}

function branchSource(value: unknown, at: string): BranchSource {
  const source = obj(value, at)
  const kind = str(source, "kind", at)
  if (kind === "tool") {
    return {
      kind,
      turnId: str(source, "turn_id", at),
      requestId: str(source, "request_id", at),
      callId: str(source, "call_id", at),
    }
  }
  if (kind === "host" || kind === "user") return { kind, operationId: str(source, "operation_id", at) }
  return fail(at, "a branch source")
}

function branchCut(value: unknown, at: string): number | undefined {
  const source = obj(value, at)
  switch (str(source, "kind", at)) {
    case "sequence": return num(source, "sequence", at)
    case "create": return undefined
    default: return fail(at, "a branch cut")
  }
}

function inputMode(value: unknown, at: string) {
  if (value === "queue" || value === "steer" || value === "append") return value
  return fail(at, "an input mode")
}

function content(type: string, name: string, data: Json, at: string, envelopeTitle?: string): EventContent {
  switch (`${type}/${name}`) {
    case "exec/started":
    case "exec/ended":
    case "collaboration/request":
    case "collaboration/result":
      return { kind: "delegation-changed", delivered: false }
    case "collaboration/delivered":
      return { kind: "delegation-changed", delivered: data.status === "ok" }
    case "input/message": {
      const blocks = rawBlocks(data.blocks, `${at}.blocks`)
      if (data.user === undefined || data.user === null) {
        if (blocks.length === 0) return { kind: "input", content: [], blocks }
        const mode = optStr(data, "mode", at)
        const text = blocks.map((block) => block.text).find((value) => value.startsWith("<dim-branch-")) ?? blocks[0]!.text
        return { kind: "source-input", text, blocks, ...(mode === undefined ? {} : { mode }) }
      }
      const user = readUserInput(obj(data.user, `${at}.user`), `${at}.user`)
      const { content: operator, text, skills, hooks } = operatorContent(user, `${at}.user.content`)
      const mode = data.mode == null ? "queue" : inputMode(data.mode, `${at}.mode`)
      return { kind: "input", text, user, mode, content: operator, skills: skills.length === 0 ? undefined : skills, ...(hooks === 0 ? {} : { hooks }), blocks }
    }
    case "input/applied":
      return { kind: "input-applied", inputId: str(data, "input_id", at) }
    case "input/consumed":
      return { kind: "input-consumed", inputId: str(data, "input_id", at) }
    case "permission/changed":
      return { kind: "permission-changed", policy: readPermissionPolicy(data.policy, `${at}.policy`) }
    case "approval/review": {
      const outcome = str(data, "outcome", at)
      if (outcome !== "allow" && outcome !== "deny" && outcome !== "require_user_approval" && outcome !== "fallback") {
        return fail(`${at}.outcome`, "a review outcome")
      }
      const approvalId = optStr(data, "approval_id", at)
      return {
        kind: "approval-review",
        callId: str(data, "call_id", at),
        toolName: str(data, "tool_name", at),
        outcome: outcome as ApprovalReviewOutcome,
        reason: str(data, "reason", at),
        ...(approvalId === undefined ? {} : { approvalId }),
      }
    }
    case "input/deleted":
      return { kind: "input-deleted", inputId: str(data, "input_id", at) }
    case "branch/start":
      return { kind: "branch-start" }
    case "branch/default":
      return { kind: "branch-default", branchId: str(data, "branch", at) }
    case "session/forked":
      return { kind: "session-forked" }
    case "branch/create": {
      const dataTitle = data.title === undefined || data.title === null ? undefined : str(data, "title", at)
      const title = envelopeTitle ?? dataTitle
      return {
        kind: "branch-create",
        branchId: str(data, "branch", at),
        at: branchCut(data.at, `${at}.at`),
        prompt: str(data, "prompt", at),
        ...(title === undefined ? {} : { title }),
        source: branchSource(data.source, `${at}.source`),
      }
    }
    case "branch/create-failed": {
      const status = str(data, "status", at)
      if (status !== "failed" && status !== "cancelled") fail(`${at}.status`, "a creation outcome")
      return {
        kind: "branch-create-failed",
        branchId: str(data, "branch", at),
        status,
        error: str(data, status === "failed" ? "error" : "reason", at),
      }
    }
    case "branch/end":
      return {
        kind: "branch-end",
        source: branchSource(data.source, `${at}.source`),
        ...(data.ancestor === undefined || data.ancestor === null ? {} : { ancestor: str(data, "ancestor", at) }),
      }
    case "branch/ended":
      return {
        kind: "branch-ended",
        branchId: str(data, "branch", at),
        source: branchSource(data.source, `${at}.source`),
        ...(data.ancestor === undefined || data.ancestor === null ? {} : { ancestor: str(data, "ancestor", at) }),
      }
    case "turn/start":
      return { kind: "turn-start", turnId: str(data, "turn_id", at) }
    case "turn/end": {
      const status = str(data, "status", at)
      if (status !== "completed" && status !== "failed" && status !== "cancelled") fail(`${at}.status`, "a turn outcome")
      const error = status === "failed" ? str(data, "error", at) : undefined
      const turnId = data.turn_id === undefined ? undefined : str(data, "turn_id", at)
      return { kind: "turn-end", outcome: status, ...(turnId === undefined ? {} : { turnId }), ...(error === undefined ? {} : { error }) }
    }
    case "step/model-start":
      return { kind: "model-start", requestId: str(data, "request_id", at) }
    case "step/thinking":
      return { kind: "thinking", requestId: str(data, "request_id", at), delta: str(data, "delta", at) }
    case "step/text":
      return { kind: "text", requestId: str(data, "request_id", at), delta: str(data, "delta", at) }
    case "step/tool-use-start": {
      const mcp = readMcp(data.mcp, `${at}.mcp`)
      return { kind: "tool-use-start", requestId: str(data, "request_id", at), callId: str(data, "call_id", at), name: str(data, "name", at), ...(mcp === undefined ? {} : { mcp }) }
    }
    case "step/tool-call":
      return { kind: "tool-call", requestId: str(data, "request_id", at), asks: readAsks(arr(data.calls, `${at}.calls`), `${at}.calls`) }
    case "step/tool-use": {
      const call = obj(data.call, `${at}.call`)
      const mcp = readMcp(call.mcp, `${at}.call.mcp`)
      return {
        kind: "tool-use",
        requestId: str(data, "request_id", at),
        callId: str(call, "id", `${at}.call`),
        name: str(call, "name", `${at}.call`),
        input: obj(call.input, `${at}.call.input`),
        ...(mcp === undefined ? {} : { mcp }),
      }
    }
    case "step/tool-completed":
      return { kind: "tool-completed", requestId: str(data, "request_id", at), callId: str(data, "call_id", at), result: toolResult(data.result, `${at}.result`) }
    case "step/tool-result":
      return {
        kind: "tool-result",
        requestId: str(data, "request_id", at),
        results: arr(data.results, `${at}.results`).map((item, index) => {
          const result = obj(item, `${at}.results[${index}]`)
          return { callId: str(result, "call_id", `${at}.results[${index}]`), result: toolResult(result.result, `${at}.results[${index}].result`) }
        }),
      }
    case "step/model-output-end": {
      const status = str(data, "status", at)
      const failed = status === "failed"
      const error = failed ? str(data, "error", at) : undefined
      const presentation = failed ? readPresentation(data.presentation, `${at}.presentation`) : undefined
      const failure = failed ? readModelFailure(data.failure, `${at}.failure`) : undefined
      const cancelled = status === "cancelled" ? str(data, "reason", at) : undefined
      return {
        kind: "model-end",
        requestId: str(data, "request_id", at),
        ...(error === undefined ? {} : { error }),
        ...(presentation === undefined ? {} : { presentation }),
        ...(failure === undefined ? {} : { failure }),
        ...(cancelled === undefined ? {} : { cancelled }),
      }
    }
    case "context/configured": {
      const tools = data.tools === undefined || data.tools === null
        ? undefined
        : arr(data.tools, `${at}.tools`).map((item, index) => {
          const tool = obj(item, `${at}.tools[${index}]`)
          const mcp = readMcp(tool.mcp, `${at}.tools[${index}].mcp`)
          return {
            name: str(tool, "name", `${at}.tools[${index}]`),
            source: str(tool, "source", `${at}.tools[${index}]`),
            ...(mcp === undefined ? {} : { mcp }),
          }
        })
      return { kind: "context-configured", model: { providerId: str(data, "provider_id", at), modelId: str(data, "model_id", at) }, ...(tools === undefined ? {} : { tools }) }
    }
    default:
      return { kind: "other" }
  }
}

/**
 * The `ask_user` input as Questions A.1 checks it. `undefined` when the input
 * breaks a rule: the server rejects such a call at once, so it gets no prompt.
 */
function readAskQuestions(input: Json): AskQuestion[] | undefined {
  if (!Array.isArray(input.questions) || input.questions.length < 1 || input.questions.length > 4) return undefined
  const ids = new Set<string>()
  const questions: AskQuestion[] = []
  for (const [index, item] of input.questions.entries()) {
    const question = askQuestion(item, String(index + 1))
    if (question === undefined || ids.has(question.id)) return undefined
    ids.add(question.id)
    questions.push(question)
  }
  return questions
}

function askQuestion(value: unknown, defaultId: string): AskQuestion | undefined {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return undefined
  const source = value as Json
  const id = source.id ?? defaultId
  if (typeof id !== "string" || id === "") return undefined
  if (source.header !== undefined && typeof source.header !== "string") return undefined
  if (typeof source.header === "string" && [...source.header].length > 40) return undefined
  if (typeof source.question !== "string" || source.question.trim() === "") return undefined
  if (!Array.isArray(source.options) || source.options.length < 2 || source.options.length > 6) return undefined
  const labels = new Set<string>()
  const options: AskQuestion["options"] = []
  for (const item of source.options) {
    if (item === null || typeof item !== "object" || Array.isArray(item)) return undefined
    const option = item as Json
    if (typeof option.label !== "string" || option.label.trim() === "" || labels.has(option.label)) return undefined
    if (option.description !== undefined && typeof option.description !== "string") return undefined
    labels.add(option.label)
    options.push({ label: option.label, ...(typeof option.description === "string" ? { description: option.description } : {}) })
  }
  if ((source.multiSelect !== undefined && typeof source.multiSelect !== "boolean") || (source.allowCustom !== undefined && typeof source.allowCustom !== "boolean")) return undefined
  return {
    id,
    ...(typeof source.header === "string" ? { header: source.header } : {}),
    question: source.question,
    options,
    multiSelect: source.multiSelect === true,
    allowCustom: source.allowCustom !== false,
  }
}

function readAsks(calls: unknown[], at: string): AskCall[] {
  const asks: AskCall[] = []
  for (const [index, item] of calls.entries()) {
    const call = obj(item, `${at}[${index}]`)
    readMcp(call.mcp, `${at}[${index}].mcp`)
    if (str(call, "name", `${at}[${index}]`) !== "ask_user") continue
    const questions = readAskQuestions(obj(call.input, `${at}[${index}].input`))
    if (questions !== undefined) asks.push({ callId: str(call, "id", `${at}[${index}]`), questions })
  }
  return asks
}

function readEvent(value: unknown, at: string): SessionEvent {
  const source = obj(value, at)
  const type = str(source, "type", at)
  const name = str(source, "name", at)
  const parent = source.parent_call_id === undefined || source.parent_call_id === null
    ? undefined
    : str(source, "parent_call_id", at)
  const envelopeTitle = source.title === undefined || source.title === null
    ? undefined
    : str(source, "title", at)
  return {
    id: str(source, "id", at),
    sequence: num(source, "sequence", at),
    createAt: num(source, "create_at", at),
    ...(parent === undefined ? {} : { parentCallId: parent }),
    content: content(type, name, obj(source.data, `${at}.data`), `${at}.data`, envelopeTitle),
  }
}


function readRuleSuggestion(value: unknown, at: string): RuleSuggestion {
  const source = obj(value, at)
  const kind = str(source, "kind", at)
  if (kind === "workspace_grant") {
    const grantKind = str(source, "grant_kind", at)
    if (grantKind !== "file" && grantKind !== "dir") fail(`${at}.grant_kind`, "file or dir")
    const mode = str(source, "mode", at)
    if (mode !== "read" && mode !== "write") fail(`${at}.mode`, "read or write")
    return { kind, path: str(source, "path", at), grantKind, mode }
  }
  if (kind === "command_rule") {
    const match = str(source, "match", at)
    if (match !== "exact" && match !== "prefix") fail(`${at}.match`, "exact or prefix")
    return { kind, command: str(source, "command", at), match }
  }
  return fail(`${at}.kind`, "workspace_grant or command_rule")
}

function readReviewSummary(value: unknown, at: string): ApprovalReviewSummary {
  const source = obj(value, at)
  const risk = str(source, "risk", at)
  if (risk !== "low" && risk !== "medium" && risk !== "high") fail(`${at}.risk`, "low, medium or high")
  const suggested = source.suggested_rule === undefined || source.suggested_rule === null
    ? undefined
    : readRuleSuggestion(source.suggested_rule, `${at}.suggested_rule`)
  return {
    risk: risk as ApprovalReviewRisk,
    summary: str(source, "summary", at),
    ...(suggested === undefined ? {} : { suggestedRule: suggested }),
  }
}

function readApproval(params: Json): ApprovalRequest {
  const at = "approval.request"
  const call = obj(params.call, `${at}.call`)
  const source = obj(params.source, `${at}.source`)
  const callId = source.kind === "tool" ? str(source, "call_id", `${at}.source`) : undefined
  const env = optStr(params, "env", at)
  const mcp = readMcp(call.mcp, `${at}.call.mcp`)
  const review = params.review === undefined || params.review === null
    ? undefined
    : readReviewSummary(params.review, `${at}.review`)
  const reviewFallback = optStr(params, "reviewFallback", at)
  const unsandboxed = params.unsandboxed === undefined ? undefined : bool(params, "unsandboxed", at)
  return {
    sessionId: str(params, "sessionId", at),
    branchId: str(params, "branchId", at),
    requestId: str(params, "requestId", at),
    ...(callId === undefined ? {} : { callId }),
    call: { name: str(call, "name", `${at}.call`), input: obj(call.input, `${at}.call.input`), ...(mcp === undefined ? {} : { mcp }) },
    reason: str(params, "reason", at),
    ...(env === undefined ? {} : { env }),
    ...(review === undefined ? {} : { review }),
    ...(reviewFallback === undefined ? {} : { reviewFallback }),
    ...(unsandboxed ? { unsandboxed: true } : {}),
  }
}

export function readSessionEnvironments(value: unknown): SessionEnvironmentsReply {
  const at = "session.env"
  const source = obj(value, at)
  const envs = arr(source.envs, `${at}.envs`).map((item, index) => {
    const entry = obj(item, `${at}.envs[${index}]`)
    const manifestRaw = entry.manifest === undefined || entry.manifest === null
      ? undefined
      : obj(entry.manifest, `${at}.envs[${index}].manifest`)
    const manifest = manifestRaw === undefined ? undefined : {
      os: str(manifestRaw, "os", `${at}.envs[${index}].manifest`),
      arch: str(manifestRaw, "arch", `${at}.envs[${index}].manifest`),
      home: str(manifestRaw, "home", `${at}.envs[${index}].manifest`),
      roots: arr(manifestRaw.roots, `${at}.envs[${index}].manifest.roots`).map((root) => {
        if (typeof root !== "string") fail(`${at}.envs[${index}].manifest.roots`, "strings")
        return root
      }),
    }
    return {
      target: str(entry, "target", `${at}.envs[${index}]`),
      cwd: str(entry, "cwd", `${at}.envs[${index}]`),
      online: bool(entry, "online", `${at}.envs[${index}]`),
      ...(manifest === undefined ? {} : { manifest }),
    }
  })
  const outcome = optStr(source, "outcome", at)
  return {
    envs,
    defaultEnv: str(source, "defaultEnv", at),
    version: num(source, "version", at),
    ...(outcome === undefined ? {} : { outcome }),
  }
}

export function readMemberApproval(value: unknown): MemberApprovalDetail {
  const at = "session.collaboration.approval.get"
  const source = obj(value, at)
  if (source.state === "ended") return { state: "ended" }
  if (source.state !== "pending") fail(at, "pending or ended")
  const descriptor = obj(source.descriptor, `${at}.descriptor`)
  const member = obj(descriptor.member, `${at}.member`)
  const call = obj(descriptor.call, `${at}.call`)
  const mcp = readMcp(call.mcp, `${at}.call.mcp`)
  return { state: "pending", approvalId: str(source, "approvalId", at), descriptor: {
    delegationId: str(descriptor, "delegationId", at), requestId: str(descriptor, "requestId", at), reason: str(descriptor, "reason", at),
    member: { agentId: str(member, "agentId", at), sessionId: str(member, "sessionId", at), branchId: str(member, "branchId", at) },
    call: { name: str(call, "name", at), input: obj(call.input, at), ...(mcp === undefined ? {} : { mcp }) },
  } }
}

/** Decodes a server notification; methods the web workspace does not use read as undefined. */
export function readNotification(method: string, value: unknown): Notification | undefined {
  const params = obj(value ?? {}, method)
  switch (method) {
    case "session.attention.changed": {
      const lastAttentionAt = optNum(params, "lastAttentionAt", method)
      return {
        method,
        sessionId: str(params, "sessionId", method),
        pendingApprovalCount: num(params, "pendingApprovalCount", method),
        pendingQuestionCount: num(params, "pendingQuestionCount", method),
        ...(lastAttentionAt === undefined ? {} : { lastAttentionAt }),
      }
    }
    case "session.attention.reset":
      return { method }
    case "ui.extensions.changed":
      return { method, revision: num(params, "revision", method) }
    case "session.event":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        event: readEvent(params.event, `${method}.event`),
      }
    case "session.display":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        event: readEvent(params.item, `${method}.item`),
      }
    case "session.state": {
      const turnId = optStr(params, "turnId", method)
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        running: bool(params, "running", method),
        stopping: bool(params, "stopping", method),
        ...(turnId === undefined ? {} : { turnId }),
      }
    }
    case "session.model.progress": {
      const requestId = optStr(params, "requestId", method)
      const thinkingPartId = optStr(params, "thinkingPartId", method)
      const thinkingDelta = optStr(params, "thinkingDelta", method)
      const thinkingBaseLength = optNum(params, "thinkingBaseLength", method)
      if ((thinkingDelta === undefined) !== (thinkingBaseLength === undefined)) {
        fail(method, "thinkingDelta and thinkingBaseLength together")
      }
      const retry = readRetryProgress(params.retry, `${method}.retry`)
      const thinkingStartedAt = optNum(params, "thinkingStartedAt", method)
      const tools = params.tools === undefined || params.tools === null
        ? undefined
        : arr(params.tools, `${method}.tools`).map((item, index) => {
          const tool = obj(item, `${method}.tools[${index}]`)
          const mcp = readMcp(tool.mcp, `${method}.tools[${index}].mcp`)
          return {
            callId: str(tool, "callId", `${method}.tools[${index}]`),
            name: str(tool, "name", `${method}.tools[${index}]`),
            arguments: str(tool, "arguments", `${method}.tools[${index}]`),
            ...(mcp === undefined ? {} : { mcp }),
          }
        })
      return {
        method,
        progress: {
          sessionId: str(params, "sessionId", method),
          branchId: str(params, "branchId", method),
          ...(requestId === undefined ? {} : { requestId }),
          ...(thinkingPartId === undefined ? {} : { thinkingPartId }),
          text: str(params, "text", method),
          textOffset: num(params, "textOffset", method),
          thinking: str(params, "thinking", method),
          thinkingOffset: num(params, "thinkingOffset", method),
          ...(thinkingDelta === undefined ? {} : { thinkingDelta, thinkingBaseLength }),
          ...(thinkingStartedAt === undefined ? {} : { thinkingStartedAt }),
          ...(retry === undefined ? {} : { retry }),
          ...(tools === undefined ? {} : { tools }),
        },
      }
    }
    case "approval.request":
      return { method, request: readApproval(params) }
    case "approval.review_progress":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        reviews: arr(params.reviews, `${method}.reviews`).map((item, index): ActiveReview => {
          const entry = obj(item, `${method}.reviews[${index}]`)
          return {
            callId: str(entry, "callId", `${method}.reviews[${index}]`),
            toolName: str(entry, "toolName", `${method}.reviews[${index}]`),
            startedAt: num(entry, "startedAt", `${method}.reviews[${index}]`),
          }
        }),
      }
    case "approval.resolved":
    case "approval.cancelled":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        requestId: str(params, "requestId", method),
      }
    case "session.notice": {
      if (params.source === "SessionStore" && params.kind === "title") {
        return { method: "session.title", sessionId: str(params, "sessionId", method), data: readSessionTitle(obj(params.data, `${method}.data`), `${method}.data`) }
      }
      if (params.source === "SessionEnvironments" && params.kind === "environments") {
        return { method: "session.environments", sessionId: str(params, "sessionId", method), data: readSessionEnvironments(params.data) }
      }
      if (params.source !== "Collaboration" || params.kind !== "memberApprovalEnded") return undefined
      const data = obj(params.data, method)
      return { method: "memberApprovalEnded", sessionId: str(params, "sessionId", method), branchId: str(data, "branchId", method), approvalId: str(data, "approvalId", method) }
    }
    case "session.closed": {
      const reason = optStr(params, "reason", method)
      return { method, sessionId: str(params, "sessionId", method), ...(reason === undefined ? {} : { reason }) }
    }
    default:
      return undefined
  }
}

export function readExtensions(value: unknown): import("../../../npm/ui").ExtensionDirectory {
  const source = obj(value, "ui.extensions.list")
  return {
    revision: num(source, "revision", "ui.extensions.list"),
    extensions: arr(source.extensions, "extensions").map(value => {
      const extension = obj(value, "extension")
      return {
        pluginName: str(extension, "pluginName", "extension"),
        generation: str(extension, "generation", "extension"),
        panels: arr(extension.panels, "panels").map(value => {
          const panel = obj(value, "panel")
          const title = obj(panel.title, "title")
          const translations = title.translations === undefined ? undefined : obj(title.translations, "translations")
          return {
            id: str(panel, "id", "panel"),
            title: { default: str(title, "default", "title"), translations: translations === undefined ? undefined : Object.fromEntries(Object.entries(translations).map(([key]) => [key, str(translations, key, "translations")])) },
            icon: optStr(panel, "icon", "panel"),
            entry: str(panel, "entry", "panel"),
            placement: str(panel, "placement", "panel"),
            requires: arr(panel.requires, "requires").map(value => typeof value === "string" ? value : fail("requires", "strings")),
            methods: arr(panel.methods, "methods").map(value => {
              const method = obj(value, "method")
              const scope = method.scope
              if (scope !== "session" && scope !== "branch") fail("scope", "session or branch")
              return { name: str(method, "name", "method"), scope }
            }),
          }
        }),
      }
    }),
    errors: arr(source.errors, "errors").map(value => {
      const error = obj(value, "error")
      return { pluginName: str(error, "pluginName", "error"), message: str(error, "message", "error") }
    }),
  }
}

function readAgentEvent(value: unknown): import("./protocol").AgentEvent {
  const event = obj(value, "event")
  return {
    id: str(event, "id", "event"), sequence: num(event, "sequence", "event"), create_at: num(event, "create_at", "event"),
    type: str(event, "type", "event"), name: str(event, "name", "event"), data: obj(event.data, "event.data") as import("./protocol").JsonObject,
    ...(event.tags === undefined ? {} : { tags: arr(event.tags, "event.tags").map(tag => typeof tag === "string" ? tag : fail("event.tags", "strings")) }),
    ...(event.context_render === undefined ? {} : { context_render: bool(event, "context_render", "event") }),
    ...(event.context_state === undefined ? {} : { context_state: bool(event, "context_state", "event") }),
  }
}

export function readTimelinePage(value: unknown): import("./protocol").TimelinePage {
  const page = obj(value, "session.history")
  return { events: arr(page.events, "events").map(readAgentEvent), through: num(page, "through", "history"), nextAfter: num(page, "nextAfter", "history"), done: bool(page, "done", "history") }
}
export function readSubmit(value: unknown): import("./protocol").SubmitResult {
  return { event: readAgentEvent(obj(value, "session.submit").event) }
}
export function readStop(value: unknown): import("./protocol").StopResult {
  return { sequence: num(obj(value, "session.stop"), "sequence", "session.stop") }
}

export type BranchEntry = {
  branchId: string
  parentBranchId?: string
  branchPoint?: number
  title?: string
  state: string
  head: number
  purpose?: string
  cutMessages?: number
  end?: { source: { kind: string }; ancestor?: string }
}

export function readBranchEntry(value: unknown): BranchEntry {
  const at = "branch"
  const source = obj(value, at)
  const branchId = str(source, "branchId", at)
  const end = source.end === undefined || source.end === null ? undefined : obj(source.end, `${at}.end`)
  return {
    branchId,
    parentBranchId: branchId === ROOT_BRANCH_ID ? undefined : str(source, "parentBranchId", at),
    branchPoint: branchId === ROOT_BRANCH_ID ? undefined : num(source, "branchPoint", at),
    state: str(source, "state", at), head: num(source, "head", at),
    title: optStr(source, "title", at),
    purpose: optStr(source, "purpose", at),
    cutMessages: source.cutMessages === undefined || source.cutMessages === null ? undefined : num(source, "cutMessages", at),
    end: end === undefined ? undefined : {
      source: { kind: str(obj(end.source, `${at}.end.source`), "kind", `${at}.end.source`) },
      ancestor: optStr(end, "ancestor", `${at}.end`),
    },
  }
}

export type BranchDirectory = { branches: BranchEntry[]; defaultBranchId: string }

export function readBranches(value: unknown): BranchDirectory {
  const at = "session.branches"
  const source = obj(value, at)
  // A server that predates `session.branch_set_default` reports no line the
  // conversation is on, and such a Session is on its root (design §4).
  const defaultBranchId = source.defaultBranchId === undefined || source.defaultBranchId === null ? ROOT_BRANCH_ID : str(source, "defaultBranchId", at)
  return { branches: arr(source.branches, `${at}.branches`).map(readBranchEntry), defaultBranchId }
}

export function readDefaultBranch(value: unknown): string {
  return str(obj(value, "session.branch_set_default"), "defaultBranchId", "session.branch_set_default")
}

export function readBranchDetail(value: unknown): BranchEntry {
  return readBranchEntry(value)
}

export function readAttached(value: unknown): ModelId {
  const at = "session.attach"
  const source = obj(value, at)
  optStr(source, "turnId", at)
  return modelId(source.model, `${at}.model`)
}

export type InputPage = { branchId: string; through: number; inputs: import("./protocol").QueuedInput[]; applied: string[]; next: unknown }

function delegation(start: Json, at: string): Delegation {
  const request = obj(start.request, `${at}.request`)
  const prompt = str(request, "prompt", at)
  const delivery = start.delivery === null ? undefined : obj(start.delivery, `${at}.delivery`)
  const status = delivery === undefined ? undefined : str(delivery, "status", at)
  if (status !== undefined && status !== "ok" && status !== "error") fail(`${at}.delivery.status`, "ok or error")
  const agentId = status === "ok" ? str(delivery!, "agent_id", at) : undefined
  return {
    id: str(start, "eventId", at),
    title: optStr(request, "title", at)?.trim() || prompt.trim().split("\n", 1)[0] || "",
    prompt,
    at: num(start, "startedAt", at),
    state: status === undefined ? "starting" : status === "ok" ? "running" : "failed",
    agentId,
    memberId: agentId !== undefined && !agentId.includes(":") ? str(delivery!, "session_id", at) : undefined,
    reason: status === "error" ? str(delivery!, "error", at) : undefined,
  }
}

export function readPendingDelegations(value: unknown) {
  const at = "session.collaboration.pending"
  const page = obj(value, at)
  return { through: num(page, "through", at), next: page.next,
    tasks: arr(page.requests, `${at}.requests`).map((item) => delegation(obj(item, at), at)) }
}

export function readFinishedDelegations(value: unknown): Delegation[] {
  const at = "session.collaboration.finished"
  return arr(obj(value, at).requests, `${at}.requests`).map((item) => {
    const entry = obj(item, at)
    const start = delegation(obj(entry.start, at), at)
    const ended = { ...start, at: num(entry, "endedAt", at) }
    if (entry.result === null) return ended
    const result = obj(entry.result, `${at}.result`)
    const state = str(result, "status", at)
    if (state !== "completed" && state !== "failed" && state !== "cancelled") fail(`${at}.result.status`, "completed, failed or cancelled")
    return { ...ended, state, result: str(result, "text", at), reason: optStr(result, "reason", at) }
  })
}

export type BackgroundTask = {
  id: string
  title: string
  description: string
  at: number
  state: "running" | "completed" | "failed" | "cancelled"
  result?: string
}

function backgroundTask(value: unknown, at: string): BackgroundTask {
  const start = obj(value, at)
  const description = str(start, "description", at)
  return { id: str(start, "taskId", at), title: optStr(start, "title", at)?.trim() || description,
    description, at: num(start, "startedAt", at), state: "running" }
}

export function readPendingBackgroundTasks(value: unknown) {
  const at = "session.exec.pending"
  const page = obj(value, at)
  return { through: num(page, "through", at), next: page.next,
    tasks: arr(page.tasks, `${at}.tasks`).map((task) => backgroundTask(task, `${at}.tasks`)) }
}

export function readFinishedBackgroundTasks(value: unknown): BackgroundTask[] {
  const at = "session.exec.finished"
  return arr(obj(value, at).tasks, `${at}.tasks`).map((task) => {
    const entry = obj(task, at)
    const end = obj(entry.end, `${at}.end`)
    const state = str(end, "status", `${at}.end`)
    if (state !== "completed" && state !== "failed" && state !== "cancelled") fail(`${at}.end.status`, "completed, failed or cancelled")
    return { ...backgroundTask(entry.start, `${at}.start`), at: num(entry, "endedAt", at),
      state, result: toolResult(end.result, `${at}.end.result`).text }
  })
}

export function readPendingInputs(value: unknown): InputPage {
  const at = "session.input.pending"
  const source = obj(value, at)
  const applied: string[] = []
  const inputs = arr(source.inputs, `${at}.inputs`).flatMap((item, index) => {
    const rowAt = `${at}.inputs[${index}]`
    const row = obj(item, rowAt)
    if (row.user === null) return []
    const id = str(row, "inputId", rowAt)
    if (bool(row, "applied", rowAt)) {
      applied.push(id)
      return []
    }
    if (inputMode(row.mode, `${rowAt}.mode`) !== "queue" || row.hasRawBlocks === true) return []
    const user = readUserInput(obj(row.user, `${rowAt}.user`), `${rowAt}.user`)
    const { content, text, skills, hooks } = operatorContent(user, `${rowAt}.user.content`)
    return [{ id, sequence: num(row, "sequence", rowAt), text, skills, ...(hooks === 0 ? {} : { hooks }), content, user }]
  })
  return { branchId: str(source, "branchId", at), through: num(source, "through", at), inputs, applied, next: source.next }
}

export type QuestionPage = { branchId: string; through: number; asks: Array<{ requestId: string; callId: string; questions: AskQuestion[] }>; next: unknown }

export function readPendingQuestions(value: unknown): QuestionPage {
  const at = "session.question.pending"
  const source = obj(value, at)
  const asks = arr(source.batches, `${at}.batches`).flatMap((item, index) => {
    const rowAt = `${at}.batches[${index}]`
    const batch = obj(item, rowAt)
    return readAsks(arr(batch.calls, `${rowAt}.calls`), `${rowAt}.calls`).map(ask => ({ requestId: str(batch, "requestId", rowAt), ...ask }))
  })
  return { branchId: str(source, "branchId", at), through: num(source, "through", at), asks, next: source.next }
}

export function readTurn(value: unknown) {
  const at = "session.turn.get"
  const source = obj(value, at)
  const turn = source.turn === null ? undefined : obj(source.turn, `${at}.turn`)
  const output = source.output === null ? undefined : obj(source.output, `${at}.output`)
  return {
    branchId: str(source, "branchId", at), through: num(source, "through", at),
    turn: turn === undefined ? undefined : { sequence: num(turn, "sequence", `${at}.turn`), ended: bool(turn, "ended", `${at}.turn`) },
    output: output === undefined ? undefined : { requestId: str(output, "requestId", `${at}.output`), textCharacters: num(output, "textCharacters", `${at}.output`), thinkingCharacters: num(output, "thinkingCharacters", `${at}.output`) },
  }
}

export function readGoal(value: unknown): import("../goal").Goal | undefined {
  const at = "session.goal.get"
  const source = obj(value, at)
  if (source.goal === null) return undefined
  const goal = obj(source.goal, `${at}.goal`)
  const status = obj(goal.status, `${at}.goal.status`)
  const kind = str(status, "kind", `${at}.goal.status`)
  if (!["active", "paused", "completed", "blocked", "none"].includes(kind)) return fail(`${at}.goal.status.kind`, "a goal status")
  return {
    objective: str(goal, "objective", `${at}.goal`), evaluator: bool(goal, "evaluator", `${at}.goal`),
    status: kind === "paused" ? { kind, reason: str(status, "reason", `${at}.goal.status`) } : { kind: kind as "active" | "completed" | "blocked" | "none" },
  }
}

export function readTool(value: unknown) {
  const at = "session.tool.get"
  const source = obj(value, at)
  if (source.call === null) return undefined
  const data = obj(source.call, `${at}.call`)
  const call = obj(data.call, `${at}.call.call`)
  const mcp = readMcp(call.mcp, `${at}.call.call.mcp`)
  return { requestId: str(data, "request_id", `${at}.call`), callId: str(call, "id", `${at}.call.call`), name: str(call, "name", `${at}.call.call`), input: obj(call.input, `${at}.call.call.input`), ...(mcp === undefined ? {} : { mcp }) }
}

export function readUploadedImage(value: unknown): { type: "file"; mediaType: string; fileId: string } {
  const reply = obj(value, "upload")
  const source = obj(reply.image, "upload.image")
  if (str(source, "type", "upload.image") !== "file") throw new Error("Invalid uploaded image source")
  return { type: "file", mediaType: str(source, "mediaType", "upload.image"), fileId: str(source, "fileId", "upload.image") }
}
