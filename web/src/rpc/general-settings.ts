import { ProtocolError } from "./read"
import type { ModelId } from "./protocol"

type ObjectValue = Record<string, unknown>

function object(value: unknown): ObjectValue {
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new ProtocolError("Invalid settings reply: expected object")
  return value as ObjectValue
}
function string(value: unknown): string {
  if (typeof value !== "string") throw new ProtocolError("Invalid settings reply: expected string")
  return value
}
function boolean(value: unknown): boolean {
  if (typeof value !== "boolean") throw new ProtocolError("Invalid settings reply: expected boolean")
  return value
}
function number(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new ProtocolError("Invalid settings reply: expected nonnegative integer")
  return value
}
function array<T>(value: unknown, read: (item: unknown) => T): T[] {
  if (!Array.isArray(value)) throw new ProtocolError("Invalid settings reply: expected array")
  return value.map(read)
}
function optionalString(value: unknown): string | undefined {
  return value === undefined || value === null ? undefined : string(value)
}
function optionalBoolean(value: unknown): boolean | undefined {
  return value === undefined || value === null ? undefined : boolean(value)
}
function choice<const T extends readonly string[]>(value: unknown, choices: T): T[number] {
  const text = string(value)
  if (!choices.includes(text)) throw new ProtocolError("Invalid settings reply: unknown option")
  return text as T[number]
}

export interface DefaultSelection extends ModelId { version: number }
export function readDefaultSelection(value: unknown): DefaultSelection | undefined {
  const source = object(value)
  return source.selection === null ? undefined : readSelectedModel(source.selection)
}
export function readSelectedModel(value: unknown): DefaultSelection {
  const source = object(value)
  return { providerId: string(source.provider_id), modelId: string(source.model_id), version: number(source.version) }
}

export type ModelPolicy = { mode: "agent" | "inherit" } | { mode: "fixed"; model: ModelId }
export type ModelPolicyView = { revision: string; policy: ModelPolicy }
export function readModelPolicy(value: unknown): ModelPolicyView {
  const source = object(value)
  const policy = object(source.policy)
  const mode = choice(policy.mode, ["agent", "inherit", "fixed"])
  if (mode !== "fixed") return { revision: string(source.revision), policy: { mode } }
  const model = object(policy.model)
  return { revision: string(source.revision), policy: { mode, model: { providerId: string(model.providerId), modelId: string(model.modelId) } } }
}

export type ExecShellView = { revision: string; executablePath: string | undefined; configError: string | undefined; shells: { executablePath: string; name: string }[] }
export function readExecShell(value: unknown): ExecShellView {
  const source = object(value)
  return { revision: string(source.revision), executablePath: optionalString(source.executablePath), configError: optionalString(source.configError), shells: array(source.shells, (item) => {
    const shell = object(item)
    return { executablePath: string(shell.executablePath), name: string(shell.name) }
  }) }
}

export type CommandRule = { command: string; match: "exact" | "prefix"; decision: "allow" | "deny" }
export type RulesView = { revision: string; commandRules: CommandRule[] }
export function readRules(value: unknown): RulesView {
  const source = object(value)
  return { revision: string(source.revision), commandRules: array(source.commandRules, (item) => {
    const rule = object(item)
    return { command: string(rule.command), match: choice(rule.match, ["exact", "prefix"]), decision: choice(rule.decision, ["allow", "deny"]) }
  }) }
}
export type WorkspaceGrant = { workspaceRoot: string; path: string; kind: "file" | "dir"; mode: "read" | "write" }
export function readWorkspaceGrants(value: unknown): WorkspaceGrant[] {
  const source = object(value)
  return array(source.grants, (item) => {
    const grant = object(item)
    return {
      workspaceRoot: string(grant.workspaceRoot),
      path: string(grant.path),
      kind: choice(grant.kind, ["file", "dir"]),
      mode: choice(grant.mode, ["read", "write"]),
    }
  })
}
export function readRevision(value: unknown): string { return string(object(value).revision) }

export type SkillEntry = { id: string; name: string; description: string; filePath: string; allowedTools: string[]; enabled: boolean; shadowedBy: string | undefined; userInvocable: boolean }
export type SkillIssue = { path: string; message: string }
export type SkillsView = { version: number; entries: SkillEntry[]; issues: SkillIssue[] }
export function readSkills(value: unknown): SkillsView {
  const source = object(value)
  return { version: number(source.version), entries: array(source.entries, (item) => {
    const skill = object(item)
    return { id: string(skill.id), name: string(skill.name), description: string(skill.description), filePath: string(skill.filePath), allowedTools: array(skill.allowedTools, string), enabled: boolean(skill.enabled), shadowedBy: optionalString(skill.shadowedBy), userInvocable: skill.userInvocable === undefined ? true : boolean(skill.userInvocable) }
  }), issues: array(source.issues, (item) => {
    const issue = object(item)
    return { path: string(issue.path), message: string(issue.message) }
  }) }
}

export type PluginEntry = {
  name: string; use: string | undefined; off: boolean; locked: boolean; status: string | undefined; error: string | undefined
  optional: boolean | undefined
  candidates: { id: string; kinds: string[]; git: string | undefined; optionalSource?: string }[]
  refused: { kind: string; error: string }[]
}
export function readPlugins(value: unknown): PluginEntry[] {
  return array(value, (item) => {
    const plugin = object(item)
    return {
      name: string(plugin.name), use: optionalString(plugin.use), off: boolean(plugin.off), locked: boolean(plugin.locked), status: optionalString(plugin.status), error: optionalString(plugin.error), optional: optionalBoolean(plugin.optional),
      candidates: array(plugin.candidates, (item) => {
        const candidate = object(item)
        const source = candidate.source === undefined ? undefined : object(candidate.source)
        const optionalSource = optionalString(source?.optional)
        return { id: string(candidate.id), kinds: array(candidate.kinds, string), git: optionalString(source?.git),
          ...(optionalSource === undefined ? {} : { optionalSource }) }
      }),
      refused: plugin.refused === undefined ? [] : array(plugin.refused, (item) => {
        const refusal = object(item)
        return { kind: string(refusal.kind), error: string(refusal.error) }
      }),
    }
  })
}

export type McpEntry = { id: string; source: "user" | "project" | "plugin"; enabled: boolean; transport: string; auth: string | undefined; referencedVariables: string[]; unsetVariables: string[] }
export type McpInvalidEntry = { id: string; source: "user" | "project" | "plugin"; error: string }
export type McpView = { userRevision: string; projectRevision: string | undefined; servers: McpEntry[]; invalid: McpInvalidEntry[]; errors: string[] }
export function readMcp(value: unknown): McpView {
  const source = object(value)
  return {
    userRevision: string(source.userRevision), projectRevision: optionalString(source.projectRevision),
    servers: array(source.servers, (item) => {
      const server = object(item)
      // A daemon older than these fields reports none.
      const variables = (value: unknown) => value === undefined ? [] : array(value, string)
      return { id: string(server.id), source: choice(server.source, ["user", "project", "plugin"]), enabled: boolean(server.enabled), transport: string(server.transport), auth: server.auth === undefined ? undefined : string(object(server.auth).status), referencedVariables: variables(server.referencedVariables), unsetVariables: variables(server.unsetVariables) }
    }),
    // A daemon older than this list reports no broken entries.
    invalid: source.invalid === undefined ? [] : array(source.invalid, (item) => {
      const entry = object(item)
      return { id: string(entry.id), source: choice(entry.source, ["user", "project", "plugin"]), error: string(entry.error) }
    }),
    errors: [source.userApplication, source.pluginApplication, source.projectApplication].flatMap((item) => {
      if (item === null) return []
      const state = object(item)
      return [optionalString(state.error), optionalString(state.cleanupError)].filter((error): error is string => error !== undefined)
    }),
  }
}

export type McpOAuthConfiguration = { clientId: string | undefined; callbackPort: number | undefined; scopes: string | undefined; metadataConfigured: boolean }
export type McpOAuthInput = { clientId?: string; callbackPort?: number; scopes?: string; authServerMetadataUrl?: string }
export type McpConfigurationPatch = {
  command?: string; args?: string[]; cwd?: string; url?: string; timeout?: number | null
  env?: Record<string, string | null>; headers?: Record<string, string | null>
  bearer?: { action: "set"; token: string } | { action: "remove" }
  oauth?: { action: "remove" } | { action: "set"; clientId?: string | null; callbackPort?: number | null; scopes?: string | null; authServerMetadataUrl?: string | null }
}
export type McpServerInput =
  | { type: "stdio"; command: string; args: string[]; cwd?: string; env: Record<string, string>; enabled: boolean; timeout?: number }
  | { type: "http" | "sse"; url: string; headers: Record<string, string>; enabled: boolean; auth?: { type: "bearer"; token: string }; oauth?: McpOAuthInput; timeout?: number }
export type McpConfiguration =
  | { type: "stdio"; command: string; argsCount: number; cwd: string | undefined; envNames: string[]; timeout: number | undefined; referencedVariables: string[]; unsetVariables: string[] }
  | { type: "http" | "sse"; endpoint: string; headerNames: string[]; authConfigured: boolean; oauthConfigured: boolean; oauth: McpOAuthConfiguration | undefined; timeout: number | undefined; referencedVariables: string[]; unsetVariables: string[] }
export function readMcpConfiguration(value: unknown): McpConfiguration {
  const source = object(value)
  const type = choice(source.type, ["stdio", "http", "sse"])
  const referencedVariables = source.referencedVariables === undefined ? [] : array(source.referencedVariables, string)
  const unsetVariables = source.unsetVariables === undefined ? [] : array(source.unsetVariables, string)
  const timeout = source.timeout === undefined || source.timeout === null ? undefined : number(source.timeout)
  if (type === "stdio") return { type, command: string(source.command), argsCount: number(source.argsCount), cwd: optionalString(source.cwd), envNames: array(source.envNames, string), timeout, referencedVariables, unsetVariables }
  const oauth = source.oauth === null ? undefined : object(source.oauth)
  return { type, endpoint: string(source.endpoint), headerNames: array(source.headerNames, string), authConfigured: boolean(source.authConfigured), oauthConfigured: boolean(source.oauthConfigured), oauth: oauth === undefined ? undefined : { clientId: optionalString(oauth.clientId), callbackPort: oauth.callbackPort === null ? undefined : number(oauth.callbackPort), scopes: optionalString(oauth.scopes), metadataConfigured: boolean(oauth.metadataConfigured) }, timeout, referencedVariables, unsetVariables }
}
export type McpEditableEntry = { revision: string | undefined; enabled: boolean; secretsInUserScope: boolean; configuration: McpConfiguration }
export function readMcpEditableEntry(value: unknown): McpEditableEntry {
  const source = object(value)
  return { revision: optionalString(source.revision), enabled: boolean(source.enabled), secretsInUserScope: source.secretsInUserScope === true, configuration: readMcpConfiguration(source.configuration) }
}
export type McpTool = { name: string; description: string | undefined }
function readMcpTool(value: unknown): McpTool {
  const source = object(value)
  return { name: string(source.name), description: optionalString(source.description) }
}
export type McpInspection = { enabled: boolean; configuration: McpConfiguration; connections: { state: string; expired: boolean | undefined; tools: McpTool[] | undefined }[] }
export function readMcpInspection(value: unknown): McpInspection {
  const source = object(value)
  return { enabled: boolean(source.enabled), configuration: readMcpConfiguration(source.configuration), connections: array(source.connections, (value) => {
    const connection = object(value)
    const state = object(connection.state)
    const status = choice(state.status, ["disconnected", "connecting", "connected", "failed", "closed", "auth_required"])
    return { state: status, expired: status === "auth_required" ? boolean(state.expired) : undefined, tools: connection.tools === null ? undefined : array(connection.tools, readMcpTool) }
  }) }
}
export type McpProbe = {
  status: "connected" | "authRequired" | "failed"; latencyMs: number
  tools: McpTool[] | undefined; expired: boolean | undefined; missingScopes: string[] | undefined
  reason: string | undefined; message: string | undefined
}
export function readMcpTest(value: unknown): McpProbe {
  const source = object(value)
  return {
    status: choice(source.status, ["connected", "authRequired", "failed"]),
    latencyMs: number(source.latencyMs),
    tools: source.tools === null ? undefined : array(source.tools, readMcpTool),
    expired: source.expired === undefined ? undefined : boolean(source.expired),
    missingScopes: source.missingScopes === undefined ? undefined : array(source.missingScopes, string),
    reason: optionalString(source.reason), message: optionalString(source.message),
  }
}
export function readMcpAuthStart(value: unknown): { attemptId: string; authorizationUrl: string; redirectUri: string; expiresAt: number } {
  const source = object(value)
  const authorizationUrl = string(source.authorizationUrl)
  let url: URL
  try { url = new URL(authorizationUrl) } catch { throw new ProtocolError("Invalid MCP authorization URL") }
  if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) throw new ProtocolError("Invalid MCP authorization URL")
  return { attemptId: string(source.attemptId), authorizationUrl, redirectUri: string(source.redirectUri), expiresAt: number(source.expiresAt) }
}

export type McpImportSourceState = "ready" | "absent" | "unreadable" | "too-large" | "malformed"
/** One known store of another local client: its identity, the file read, its
 * state and the count or the owner's message. Never an entry or a value. */
export type McpImportSource = {
  id: string; client: string; scope: string; path: string; state: McpImportSourceState
  entries: number | undefined; error: string | undefined
}
export function readMcpImportSources(value: unknown): McpImportSource[] {
  const source = object(value)
  return array(source.sources, (item) => {
    const row = object(item)
    return {
      id: string(row.id),
      client: string(row.client),
      scope: string(row.scope),
      path: string(row.path),
      state: choice(row.state, ["ready", "absent", "unreadable", "too-large", "malformed"]),
      entries: row.entries === undefined ? undefined : number(row.entries),
      error: optionalString(row.error),
    }
  })
}

export type McpImportStatus = "identical" | "changed" | "conflict" | "invalid"
export type McpImportField = { field: string; kind: string }
export type McpImportUnsupported = { field: string; effect: "kept-unused" | "dropped" }
export type McpImportEntry = {
  id: string; transport: string | undefined; status: McpImportStatus
  changes: McpImportField[]; unsupported: McpImportUnsupported[]; omitted: number
  error: string | undefined
}
/** The owner's preview of a standard `mcpServers` document: names and kinds,
 * never a value. */
export type McpImportPreviewSource = { id: string; client: string; scope: string; path: string }
export type McpImportPreview = { revision: string; sourceRevision: string | undefined; store: McpImportPreviewSource | undefined; entries: McpImportEntry[]; unknownTopLevel: string[] }
export function readMcpImportPreview(value: unknown): McpImportPreview {
  const source = object(value)
  return {
    revision: string(source.revision),
    sourceRevision: optionalString(source.sourceRevision),
    store: source.store === undefined ? undefined : (() => {
      const row = object(source.store)
      return { id: string(row.id), client: string(row.client), scope: string(row.scope), path: string(row.path) }
    })(),
    entries: array(source.entries, (item) => {
      const entry = object(item)
      return {
        id: string(entry.id),
        transport: optionalString(entry.transport),
        status: choice(entry.status, ["identical", "changed", "conflict", "invalid"]),
        changes: array(entry.changes, (item) => {
          const field = object(item)
          return { field: string(field.field), kind: string(field.kind) }
        }),
        unsupported: array(entry.unsupported, (item) => {
          const field = object(item)
          return { field: string(field.field), effect: choice(field.effect, ["kept-unused", "dropped"]) }
        }),
        omitted: number(entry.omitted),
        error: optionalString(entry.error),
      }
    }),
    unknownTopLevel: array(source.unknownTopLevel, string),
  }
}
export type McpImportAction = "import" | "skip" | "replace" | "rename"
export type McpImportResolution = { id: string; action: McpImportAction; newId?: string }
/** The apply's reply: the source revision the import wrote. */
export function readMcpImportApplied(value: unknown): string { return string(object(value).revision) }

export function readPing(value: unknown): { sessions: number; connections: number; serverVersion: string } {
  const source = object(value)
  return { sessions: number(source.sessions), connections: number(source.connections), serverVersion: string(source.serverVersion) }
}

export type ModelRecording = { revision: string; enabled: boolean }
export function readModelRecording(value: unknown): ModelRecording {
  const source = object(value)
  return { revision: string(source.revision), enabled: boolean(object(source.document).enabled) }
}

export type ExecutionSettings = { revision: string; sandbox: boolean; network: boolean; strict?: boolean; env?: string[] }
export function readExecutionSettings(value: unknown): ExecutionSettings {
  const source = object(value)
  const document = object(source.document)
  const strict = document.strict === undefined ? undefined : boolean(document.strict)
  const env = document.env === undefined ? undefined : array(document.env, string)
  return {
    revision: string(source.revision),
    sandbox: boolean(document.sandbox),
    network: boolean(document.network),
    ...(strict !== undefined ? { strict } : {}),
    ...(env !== undefined ? { env } : {}),
  }
}
export function buildIsolationDocument(
  execution: Pick<ExecutionSettings, "strict" | "env">,
  isolation: Pick<ExecutionSettings, "sandbox" | "network">,
  reset: boolean,
): { sandbox: boolean; network: boolean; strict?: boolean; env?: string[] } {
  const document: { sandbox: boolean; network: boolean; strict?: boolean; env?: string[] } = reset
    ? { sandbox: true, network: true }
    : { sandbox: isolation.sandbox, network: isolation.network }
  if (execution.strict) {
    document.strict = true
  }
  if (execution.env && execution.env.length > 0) {
    document.env = execution.env
  }
  return document
}

export type SandboxBackend =
  | { available: true; writeOnly: false }
  | { available: true; writeOnly: true; reason: string }
  | { available: false; reason: string }
export function readSandboxBackend(value: unknown): SandboxBackend {
  const source = object(value)
  if (!boolean(source.available)) {
    return { available: false, reason: string(source.reason) }
  }
  const writeOnly = source.writeOnly === undefined ? false : boolean(source.writeOnly)
  return writeOnly
    ? { available: true, writeOnly: true, reason: string(source.reason) }
    : { available: true, writeOnly: false }
}
export type IsolationBanner = { kind: "error" | "note"; message: string }
export function writeOnlyIsolationBanner(
  backend: SandboxBackend | undefined,
  execution: Pick<ExecutionSettings, "sandbox" | "network"> | undefined,
  text: (en: string, zh: string) => string,
): IsolationBanner | undefined {
  if (!backend?.available || !backend.writeOnly || execution === undefined) return undefined
  if (!execution.sandbox) {
    return {
      kind: "note",
      message: text(
        `Process isolation is currently off; local commands run directly on the host without a sandbox. This host's backend is write-only and cannot block credential reads or disable network access. (${backend.reason})`,
        `当前进程隔离已关闭，本地命令将在无沙盒环境下直接本机运行。此主机可用的沙盒后端仅限制写入，无法屏蔽凭据读取，也不支持关闭网络。（${backend.reason}）`,
      ),
    }
  }
  if (!execution.network) {
    return {
      kind: "error",
      message: text(
        `New commands are currently refused while saved network access is off on this write-only sandbox. Save with network access enabled or process isolation off to run commands. (${backend.reason})`,
        `当前已保存的设置关闭了网络访问，此仅写沙盒会拒绝启动新命令。请保存为允许网络或关闭进程隔离后再运行命令。（${backend.reason}）`,
      ),
    }
  }
  return {
    kind: "note",
    message: text(
      `Active boundary: write-only sandbox on this host (writes stay confined, credential reads are not blocked, and network-off is unsupported and refuses commands). (${backend.reason})`,
      `当前生效边界：此主机使用仅写沙盒（写入受限于工作区与授权路径，无法屏蔽凭据读取，且不支持关闭网络，关闭网络将拒绝命令）。（${backend.reason}）`,
    ),
  }
}
export function isolationModeOptions(
  backend: SandboxBackend | undefined,
  execution: Pick<ExecutionSettings, "sandbox" | "network"> | undefined,
  isolation: Pick<ExecutionSettings, "sandbox" | "network">,
  text: (en: string, zh: string) => string,
): Array<{ value: string; label: string }> {
  const writeOnly = backend?.available === true && backend.writeOnly
  if (!writeOnly) {
    return [
      { value: "off", label: text("Off · Host files and network", "关闭 · 使用主机文件和网络") },
      { value: "isolated", label: text("Sandboxed · No network", "沙盒隔离 · 禁止网络") },
      { value: "network", label: text("Sandboxed · Network allowed", "沙盒隔离 · 允许网络") },
    ]
  }
  const showSavedNetworkOff = (execution !== undefined && execution.sandbox && !execution.network)
    || (isolation.sandbox && !isolation.network)
  return [
    { value: "off", label: text("Off · Host files and network", "关闭 · 使用主机文件和网络") },
    ...(showSavedNetworkOff
      ? [{ value: "isolated", label: text("Write-only sandbox · Network off (refuses commands)", "仅写沙盒 · 关闭网络（拒绝命令）") }]
      : []),
    { value: "network", label: text("Write-only sandbox · Network allowed (reads not masked)", "仅写沙盒 · 允许网络（不屏蔽读取）") },
  ]
}

export type ApprovalReviewSettings = { revision: string; model?: ModelId; decisionModel?: ModelId }
function readOptionalModelId(value: unknown): ModelId | undefined {
  if (value === undefined || value === null) return undefined
  const model = object(value)
  return { providerId: string(model.providerId), modelId: string(model.modelId) }
}
export function readApprovalReviewSettings(value: unknown): ApprovalReviewSettings {
  const source = object(value)
  const document = object(source.document)
  const model = readOptionalModelId(document.model)
  const decisionModel = readOptionalModelId(document.decisionModel)
  return {
    revision: string(source.revision),
    ...(model === undefined ? {} : { model }),
    ...(decisionModel === undefined ? {} : { decisionModel }),
  }
}

export type ModalityReason = { dimension: string; detail: string }
export type ModalityOption = ModelId & { available: boolean; reason?: ModalityReason }
export type ModalityEffective = ModelId & { source: "default" | "automatic" }
export type ModalityOperation = {
  operation: string
  key?: string
  available: boolean
  reasons: ModalityReason[]
  default?: ModalityOption
  effective?: ModalityEffective
  options: ModalityOption[]
}
export type ModalityCategory = { category: string; available: boolean; reasons: ModalityReason[]; operations: ModalityOperation[] }
export type ModalitySnapshot = { revision: string; categories: ModalityCategory[] }
function readModalityReason(value: unknown): ModalityReason {
  const source = object(value)
  return { dimension: string(source.dimension), detail: string(source.detail) }
}
function readModalityOption(value: unknown): ModalityOption {
  const source = object(value)
  const reason = source.reason === null || source.reason === undefined ? undefined : readModalityReason(source.reason)
  return { providerId: string(source.providerId), modelId: string(source.modelId), available: boolean(source.available), ...(reason === undefined ? {} : { reason }) }
}
function readModalityOperation(value: unknown): ModalityOperation {
  const source = object(value)
  const key = optionalString(source.key)
  const effective = source.effective === null || source.effective === undefined ? undefined : object(source.effective)
  return {
    operation: string(source.operation),
    ...(key === undefined ? {} : { key }),
    available: boolean(source.available),
    reasons: array(source.reasons, readModalityReason),
    ...(source.default === null || source.default === undefined ? {} : { default: readModalityOption(source.default) }),
    ...(effective === undefined ? {} : { effective: { providerId: string(effective.providerId), modelId: string(effective.modelId), source: choice(effective.source, ["default", "automatic"]) } }),
    options: array(source.options, readModalityOption),
  }
}
export function readModalitySnapshot(value: unknown): ModalitySnapshot {
  const source = object(value)
  return {
    revision: string(source.revision),
    categories: array(source.categories, (item) => {
      const category = object(item)
      return {
        category: string(category.category),
        available: boolean(category.available),
        reasons: array(category.reasons, readModalityReason),
        operations: array(category.operations, readModalityOperation),
      }
    }),
  }
}
