import {
  ExternalAgentDriverError,
  type ApprovalCallData,
  type AvailabilityState,
  type CodexAskForApproval,
  type CodexModel,
  type CodexSandboxMode,
  type CodexSandboxPolicy,
  type CodexThreadItemBase,
  type CodexTokenUsageBreakdown,
  type CodexUserInput,
  type CodexUserInputQuestion,
  type DescribeReply,
  type ExternalModelEntry,
  type ExternalModelUsage,
  type ExternalStepFact,
  type ExternalToolResult,
  type JsonObject,
  type JsonValue,
  type PermissionPreset,
  type QuestionItem,
  type RequestQuestionReply,
  type TurnRunRequest,
  type UserInput,
} from './types.mts'

export const DRIVER_ID = 'codex'
export const SERVICE_NAME = `externalAgent@${DRIVER_ID}`
export const PROTOCOL_VERSION = 1

export const CLIENT_INFO = {
  name: 'dim-codex',
  title: 'Dim Codex Driver',
  version: '0.1.0',
} as const

const MAX_QUESTIONS = 4
const MAX_HEADER_CHARS = 40
const MAX_QUESTION_OPTIONS = 6
const MIN_QUESTION_OPTIONS = 2

export function describeDriver(): DescribeReply {
  return {
    driverId: DRIVER_ID,
    displayName: 'Codex',
    description: 'OpenAI Codex CLI driver via codex app-server',
    protocolVersion: PROTOCOL_VERSION,
    multiRootCwd: false,
    subagents: false,
    priorHistory: false,
  }
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function toJsonValue(value: unknown, depth = 0): JsonValue {
  if (depth > 8) {
    return String(value)
  }
  if (value === null || typeof value === 'string' || typeof value === 'boolean') {
    return value
  }
  if (typeof value === 'number') {
    return Number.isFinite(value) ? value : String(value)
  }
  if (Array.isArray(value)) {
    return value.map(item => toJsonValue(item, depth + 1))
  }
  if (isRecord(value)) {
    const out: JsonObject = {}
    for (const [key, item] of Object.entries(value)) {
      if (item !== undefined) {
        out[key] = toJsonValue(item, depth + 1)
      }
    }
    return out
  }
  return String(value)
}

export function toJsonObject(value: unknown): JsonObject {
  const converted = toJsonValue(value)
  if (isRecord(converted)) {
    return converted as JsonObject
  }
  return { value: converted }
}

export function parseCliVersion(stdout: string): string | undefined {
  const trimmed = stdout.trim()
  if (!trimmed) {
    return undefined
  }
  const match = /\b(\d+\.\d+\.\d+(?:[-+][A-Za-z0-9.-]+)?)\b/.exec(trimmed)
  return match ? match[1] : trimmed
}

export function validateUtf8Path(rawPath: unknown, label: string): string {
  if (typeof rawPath !== 'string' || rawPath.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', `${label} must not be empty`)
  }
  if (rawPath.includes('\0')) {
    throw new ExternalAgentDriverError('invalid_input', `${label} must not contain NUL bytes`)
  }
  if (rawPath.startsWith('\\\\?\\')) {
    throw new ExternalAgentDriverError(
      'invalid_input',
      `${label} must not use the Windows verbatim \\\\?\\ prefix`,
    )
  }
  return rawPath
}

export function validateTurnRequest(request: TurnRunRequest): void {
  if (!isRecord(request)) {
    throw new ExternalAgentDriverError('invalid_input', 'turnRun request must be an object')
  }
  if (typeof request.sessionId !== 'string' || request.sessionId.trim().length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'sessionId must not be empty')
  }
  if (typeof request.turnId !== 'string' || request.turnId.trim().length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'turnId must not be empty')
  }
  if (!isRecord(request.execution)) {
    throw new ExternalAgentDriverError('invalid_input', 'execution context is required')
  }
  if (typeof request.execution.env !== 'string' || request.execution.env.trim().length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'execution.env must not be empty')
  }
  if (request.execution.env !== 'local') {
    throw new ExternalAgentDriverError(
      'unsupported',
      `Codex CLI driver only supports local execution; got environment \`${request.execution.env}\``,
    )
  }
  validateUtf8Path(request.execution.cwd, 'execution.cwd')
  if (Array.isArray(request.execution.additionalRoots) && request.execution.additionalRoots.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Codex CLI driver does not support multi-root workspaces (execution.additionalRoots)',
    )
  }
  if (Array.isArray(request.priorHistory) && request.priorHistory.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Codex CLI driver does not support injecting prior history',
    )
  }
  if (Array.isArray(request.ephemeralMcpServers) && request.ephemeralMcpServers.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Codex CLI driver does not support ephemeral MCP servers',
    )
  }
  if (
    request.permissionPreset !== 'read-only' &&
    request.permissionPreset !== 'workspace-write' &&
    request.permissionPreset !== 'auto-review' &&
    request.permissionPreset !== 'full-access'
  ) {
    throw new ExternalAgentDriverError(
      'invalid_input',
      `unknown permissionPreset \`${String(request.permissionPreset)}\``,
    )
  }
}

export function mapUserInput(input: UserInput): CodexUserInput[] {
  if (!isRecord(input) || !Array.isArray(input.content) || input.content.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'input.content must be a non-empty array')
  }
  const items: CodexUserInput[] = []
  for (const block of input.content) {
    if (!isRecord(block) || typeof block.type !== 'string') {
      throw new ExternalAgentDriverError('invalid_input', 'input.content contains an invalid block')
    }
    if (block.type === 'text' || block.type === 'attachment') {
      if (typeof block.text !== 'string') {
        throw new ExternalAgentDriverError('invalid_input', `${block.type} block requires string text`)
      }
      if (block.text.length > 0) {
        items.push({ type: 'text', text: block.text, text_elements: [] })
      }
      continue
    }
    if (block.type === 'image') {
      const source = block.source
      if (!isRecord(source) || typeof source.type !== 'string') {
        throw new ExternalAgentDriverError('invalid_input', 'image block requires source')
      }
      if (source.type === 'url' && typeof source.url === 'string' && source.url.length > 0) {
        items.push({ type: 'image', url: source.url })
        continue
      }
      if (
        source.type === 'base64' &&
        typeof source.data === 'string' &&
        source.data.length > 0 &&
        typeof source.mediaType === 'string' &&
        source.mediaType.length > 0
      ) {
        items.push({
          type: 'image',
          url: `data:${source.mediaType};base64,${source.data}`,
        })
        continue
      }
      throw new ExternalAgentDriverError(
        'unsupported',
        `Codex CLI driver does not support image source type \`${source.type}\``,
      )
    }
    throw new ExternalAgentDriverError(
      'unsupported',
      `Codex CLI driver does not support input block type \`${block.type}\``,
    )
  }
  if (items.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'input must contain non-empty content')
  }
  return items
}

export interface CodexPermissionMapping {
  approvalPolicy: CodexAskForApproval
  approvalsReviewer: 'user'
  sandbox: CodexSandboxMode
  sandboxPolicy: CodexSandboxPolicy
}

export function mapPermissionPreset(
  preset: PermissionPreset,
  cwd: string,
): CodexPermissionMapping {
  switch (preset) {
    case 'read-only':
      return {
        approvalPolicy: 'untrusted',
        approvalsReviewer: 'user',
        sandbox: 'read-only',
        sandboxPolicy: { type: 'readOnly', networkAccess: false },
      }
    case 'workspace-write':
    case 'auto-review':
      return {
        approvalPolicy: 'on-request',
        approvalsReviewer: 'user',
        sandbox: 'workspace-write',
        sandboxPolicy: {
          type: 'workspaceWrite',
          writableRoots: [cwd],
          networkAccess: false,
          excludeTmpdirEnvVar: false,
          excludeSlashTmp: false,
        },
      }
    case 'full-access':
      return {
        approvalPolicy: 'never',
        approvalsReviewer: 'user',
        sandbox: 'danger-full-access',
        sandboxPolicy: { type: 'dangerFullAccess' },
      }
  }
}

export function mapCodexModels(rawModels: CodexModel[]): {
  models: ExternalModelEntry[]
  defaultModelId?: string
} {
  const models: ExternalModelEntry[] = []
  let defaultModelId: string | undefined
  const seen = new Set<string>()
  for (const raw of rawModels) {
    if (!isRecord(raw) || raw.hidden === true) {
      continue
    }
    const modelId =
      typeof raw.model === 'string' && raw.model.trim().length > 0
        ? raw.model.trim()
        : typeof raw.id === 'string' && raw.id.trim().length > 0
          ? raw.id.trim()
          : ''
    if (!modelId || seen.has(modelId)) {
      continue
    }
    seen.add(modelId)
    const displayName =
      typeof raw.displayName === 'string' && raw.displayName.trim().length > 0
        ? raw.displayName.trim()
        : modelId
    const efforts = Array.isArray(raw.supportedReasoningEfforts)
      ? raw.supportedReasoningEfforts
          .map(entry => (isRecord(entry) && typeof entry.reasoningEffort === 'string' ? entry.reasoningEffort : ''))
          .filter(value => value.length > 0)
      : []
    const entry: ExternalModelEntry = {
      modelId,
      displayName,
    }
    if (efforts.length > 0) {
      entry.reasoningEfforts = [...new Set(efforts)]
    }
    if (typeof raw.contextWindow === 'number' && Number.isFinite(raw.contextWindow) && raw.contextWindow > 0) {
      entry.contextWindow = Math.trunc(raw.contextWindow)
    }
    models.push(entry)
    if (raw.isDefault === true && !defaultModelId) {
      defaultModelId = modelId
    }
  }
  if (!defaultModelId && models.length > 0) {
    defaultModelId = models[0].modelId
  }
  return { models, defaultModelId }
}

const AUTH_ERROR_PATTERN =
  /\b(401|unauthorized|unauthenticated|auth(?:entication)?\s+required|not\s+logged\s+in|sign\s+in|codex\s+login|missing\s+api\s+key|invalid\s+api\s+key|token\s+expired)\b/i

const OFFLINE_ERROR_PATTERN =
  /\b(econnrefused|enotfound|etimedout|enetunreach|eai_again|network\s+error|dns|offline|failed\s+to\s+connect|connection\s+refused|could\s+not\s+resolve)\b/i

export function classifyProbeError(error: unknown): {
  availability: AvailabilityState
  detail: string
} {
  if (error instanceof ExternalAgentDriverError) {
    if (error.code === 'not_installed') {
      return { availability: 'not_installed', detail: error.message }
    }
    if (error.code === 'auth_required') {
      return { availability: 'auth_required', detail: error.message }
    }
  }
  const message = error instanceof Error ? error.message : String(error)
  if (AUTH_ERROR_PATTERN.test(message)) {
    return { availability: 'auth_required', detail: message }
  }
  if (OFFLINE_ERROR_PATTERN.test(message)) {
    return { availability: 'offline', detail: message }
  }
  return { availability: 'misconfigured', detail: message }
}

export function mapCodexErrorToDriverError(error: unknown): ExternalAgentDriverError {
  if (error instanceof ExternalAgentDriverError) {
    return error
  }
  const message = error instanceof Error ? error.message : String(error)
  if (AUTH_ERROR_PATTERN.test(message)) {
    return new ExternalAgentDriverError('auth_required', message)
  }
  return new ExternalAgentDriverError('process_failed', message)
}

export function extractReasoningText(
  item: CodexThreadItemBase,
  streamedDelta?: string,
): string {
  const parts: string[] = []
  if (Array.isArray(item.summary)) {
    for (const entry of item.summary) {
      if (typeof entry === 'string' && entry.length > 0) {
        parts.push(entry)
      }
    }
  }
  if (parts.length === 0 && Array.isArray(item.content)) {
    for (const entry of item.content) {
      if (typeof entry === 'string' && entry.length > 0) {
        parts.push(entry)
      }
    }
  }
  if (parts.length > 0) {
    return parts.join('\n')
  }
  return streamedDelta ?? ''
}

export function extractAgentMessageText(
  item: CodexThreadItemBase,
  streamedDelta?: string,
): string {
  if (typeof item.text === 'string' && item.text.length > 0) {
    return item.text
  }
  return streamedDelta ?? ''
}

function buildToolFacts(
  callId: string,
  name: string,
  input: JsonObject,
  result: ExternalToolResult,
): ExternalStepFact[] {
  return [
    { kind: 'tool_use_start', callId, name },
    { kind: 'tool_call', calls: [{ id: callId, name, input }] },
    { kind: 'tool_completed', callId, result },
    { kind: 'tool_result', results: [{ callId, result }] },
  ]
}

export function mapToolItemFacts(
  item: CodexThreadItemBase,
  callId: string,
  denialReason?: string,
  streamedOutput?: string,
): ExternalStepFact[] | null {
  switch (item.type) {
    case 'commandExecution': {
      const command = typeof item.command === 'string' ? item.command : ''
      const cwd = typeof item.cwd === 'string' ? item.cwd : ''
      const status = typeof item.status === 'string' ? item.status : 'completed'
      const exitCode = typeof item.exitCode === 'number' ? item.exitCode : undefined
      const output =
        typeof item.aggregatedOutput === 'string' && item.aggregatedOutput.length > 0
          ? item.aggregatedOutput
          : streamedOutput ?? ''
      const input: JsonObject = { command }
      if (cwd) {
        input.cwd = cwd
      }
      const isDeclined = status === 'declined'
      const isError =
        isDeclined || status === 'failed' || (exitCode !== undefined && exitCode !== 0)
      let content = output
      if (isDeclined) {
        content = denialReason
          ? `Command declined by user: ${denialReason}`
          : 'Command declined by user.'
      } else if (!content) {
        content =
          exitCode !== undefined
            ? `Command ${status} with exit code ${exitCode}`
            : `Command ${status}`
      }
      const structuredContent: JsonObject = { status }
      if (exitCode !== undefined) {
        structuredContent.exitCode = exitCode
      }
      if (typeof item.durationMs === 'number' && Number.isFinite(item.durationMs)) {
        structuredContent.durationMs = item.durationMs
      }
      if (denialReason) {
        structuredContent.denialReason = denialReason
      }
      const result: ExternalToolResult = {
        content,
        structuredContent,
        ...(isError ? { isError: true } : {}),
      }
      return buildToolFacts(callId, 'command_execution', input, result)
    }
    case 'fileChange': {
      const status = typeof item.status === 'string' ? item.status : 'completed'
      const changes = Array.isArray(item.changes) ? item.changes : []
      const paths = changes
        .map(change => (isRecord(change) && typeof change.path === 'string' ? change.path : ''))
        .filter(Boolean)
      const input: JsonObject = {
        changes: toJsonValue(changes),
      }
      const isDeclined = status === 'declined'
      const isError = isDeclined || status === 'failed'
      const content = isDeclined
        ? denialReason
          ? `File change declined by user: ${denialReason}`
          : 'File change declined by user.'
        : paths.length > 0
          ? `File changes (${status}): ${paths.join(', ')}`
          : `File changes (${status})`
      const result: ExternalToolResult = {
        content,
        structuredContent: {
          status,
          paths,
          ...(denialReason ? { denialReason } : {}),
        },
        ...(isError ? { isError: true } : {}),
      }
      return buildToolFacts(callId, 'file_change', input, result)
    }
    case 'mcpToolCall': {
      const server = typeof item.server === 'string' ? item.server : 'mcp'
      const tool = typeof item.tool === 'string' ? item.tool : 'tool'
      const name = `mcp:${server}/${tool}`
      const status = typeof item.status === 'string' ? item.status : 'completed'
      const input = toJsonObject(item.arguments ?? {})
      const isError = status === 'failed' || Boolean(item.error)
      const content = item.error
        ? JSON.stringify(item.error)
        : item.result
          ? JSON.stringify(item.result)
          : `MCP tool ${status}`
      const result: ExternalToolResult = {
        content,
        structuredContent: toJsonObject({
          server,
          tool,
          status,
          ...(item.result ? { result: item.result } : {}),
          ...(item.error ? { error: item.error } : {}),
        }),
        ...(isError ? { isError: true } : {}),
      }
      return buildToolFacts(callId, name, input, result)
    }
    case 'dynamicToolCall': {
      const tool = typeof item.tool === 'string' ? item.tool : 'tool'
      const status = typeof item.status === 'string' ? item.status : 'completed'
      const input = toJsonObject(item.arguments ?? {})
      const isError = status === 'failed' || item.success === false
      const content = Array.isArray(item.contentItems)
        ? JSON.stringify(item.contentItems)
        : `Dynamic tool ${status}`
      const result: ExternalToolResult = {
        content,
        ...(isError ? { isError: true } : {}),
      }
      return buildToolFacts(callId, tool, input, result)
    }
    case 'webSearch': {
      const query = typeof item.query === 'string' ? item.query : ''
      const input: JsonObject = query ? { query } : toJsonObject(item)
      const result: ExternalToolResult = {
        content: query ? `Web search completed for: ${query}` : 'Web search completed',
        structuredContent: toJsonObject(item),
      }
      return buildToolFacts(callId, 'web_search', input, result)
    }
    case 'imageView': {
      const imagePath = typeof item.path === 'string' ? item.path : ''
      const result: ExternalToolResult = {
        content: imagePath ? `Viewed image: ${imagePath}` : 'Viewed image',
      }
      return buildToolFacts(callId, 'image_view', { path: imagePath }, result)
    }
    case 'imageGeneration': {
      const prompt = typeof item.revisedPrompt === 'string' ? item.revisedPrompt : ''
      const status = typeof item.status === 'string' ? item.status : 'completed'
      const result: ExternalToolResult = {
        content: prompt ? `Image generation (${status}): ${prompt}` : `Image generation (${status})`,
        ...(status === 'failed' ? { isError: true } : {}),
      }
      return buildToolFacts(callId, 'image_generation', prompt ? { prompt } : {}, result)
    }
    default:
      return null
  }
}

function nonNegativeNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : 0
}

export function normalizeTokenUsageBreakdown(
  breakdown: CodexTokenUsageBreakdown,
): CodexTokenUsageBreakdown {
  return {
    totalTokens: nonNegativeNumber(breakdown.totalTokens),
    inputTokens: nonNegativeNumber(breakdown.inputTokens),
    cachedInputTokens: nonNegativeNumber(breakdown.cachedInputTokens),
    cacheWriteInputTokens: nonNegativeNumber(breakdown.cacheWriteInputTokens),
    outputTokens: nonNegativeNumber(breakdown.outputTokens),
    reasoningOutputTokens: nonNegativeNumber(breakdown.reasoningOutputTokens),
  }
}

export function mapTokenUsageDelta(
  total: CodexTokenUsageBreakdown,
  last: CodexTokenUsageBreakdown | undefined,
  previousTotal: CodexTokenUsageBreakdown | null,
): { usage: ExternalModelUsage | null; nextTotal: CodexTokenUsageBreakdown } {
  const nextTotal = normalizeTokenUsageBreakdown(total)

  let step: CodexTokenUsageBreakdown
  if (
    previousTotal !== null &&
    nextTotal.totalTokens >= previousTotal.totalTokens &&
    nextTotal.inputTokens >= previousTotal.inputTokens &&
    nextTotal.outputTokens >= previousTotal.outputTokens
  ) {
    step = {
      totalTokens: nextTotal.totalTokens - previousTotal.totalTokens,
      inputTokens: nextTotal.inputTokens - previousTotal.inputTokens,
      cachedInputTokens: Math.max(
        0,
        (nextTotal.cachedInputTokens ?? 0) - (previousTotal.cachedInputTokens ?? 0),
      ),
      cacheWriteInputTokens: Math.max(
        0,
        (nextTotal.cacheWriteInputTokens ?? 0) - (previousTotal.cacheWriteInputTokens ?? 0),
      ),
      outputTokens: nextTotal.outputTokens - previousTotal.outputTokens,
      reasoningOutputTokens: Math.max(
        0,
        (nextTotal.reasoningOutputTokens ?? 0) - (previousTotal.reasoningOutputTokens ?? 0),
      ),
    }
  } else if (last) {
    step = {
      totalTokens: nonNegativeNumber(last.totalTokens),
      inputTokens: nonNegativeNumber(last.inputTokens),
      cachedInputTokens: nonNegativeNumber(last.cachedInputTokens),
      cacheWriteInputTokens: nonNegativeNumber(last.cacheWriteInputTokens),
      outputTokens: nonNegativeNumber(last.outputTokens),
      reasoningOutputTokens: nonNegativeNumber(last.reasoningOutputTokens),
    }
  } else {
    step = nextTotal
  }

  const promptTokens = step.inputTokens
  const completionTokens = step.outputTokens
  const totalTokens = step.totalTokens > 0 ? step.totalTokens : promptTokens + completionTokens

  if (promptTokens === 0 && completionTokens === 0 && totalTokens === 0) {
    return { usage: null, nextTotal }
  }

  const usage: ExternalModelUsage = {
    promptTokens,
    completionTokens,
    totalTokens,
  }
  if ((step.cachedInputTokens ?? 0) > 0) {
    usage.cacheReadTokens = step.cachedInputTokens
  }
  if ((step.cacheWriteInputTokens ?? 0) > 0) {
    usage.cacheWriteTokens = step.cacheWriteInputTokens
  }
  if ((step.reasoningOutputTokens ?? 0) > 0) {
    usage.reasoningTokens = step.reasoningOutputTokens
  }
  return { usage, nextTotal }
}

export type MappedApprovalRequest =
  | {
      kind: 'prompt'
      call: ApprovalCallData
      reason: string
      summary: string
      itemId?: string
    }
  | {
      kind: 'decline'
      reason: string
      summary: string
      itemId?: string
    }

type PermissionProfileInspection =
  | { status: 'empty' }
  | { status: 'ok'; normalized: JsonObject; descriptions: string[] }
  | { status: 'unsupported'; detail: string }

function formatSandboxEntryPath(rawPath: unknown): string | null {
  if (typeof rawPath === 'string' && rawPath.trim().length > 0) {
    return rawPath.trim()
  }
  if (isRecord(rawPath)) {
    const serialized = JSON.stringify(toJsonValue(rawPath))
    return serialized.length > 0 ? serialized : null
  }
  return null
}

function parseNonEmptyStringArray(raw: unknown): string[] | null {
  if (!Array.isArray(raw)) {
    return null
  }
  const values: string[] = []
  for (const entry of raw) {
    if (typeof entry !== 'string' || entry.trim().length === 0) {
      return null
    }
    values.push(entry.trim())
  }
  return values
}

export function inspectPermissionProfile(raw: unknown): PermissionProfileInspection {
  if (raw === null || raw === undefined) {
    return { status: 'empty' }
  }
  if (!isRecord(raw)) {
    return { status: 'unsupported', detail: 'permission profile must be an object' }
  }
  for (const [key, value] of Object.entries(raw)) {
    if (value === null || value === undefined) {
      continue
    }
    if (key !== 'network' && key !== 'fileSystem') {
      return { status: 'unsupported', detail: `unsupported permission category \`${key}\`` }
    }
  }

  const normalized: JsonObject = {}
  const descriptions: string[] = []

  if (raw.network !== null && raw.network !== undefined) {
    if (!isRecord(raw.network)) {
      return { status: 'unsupported', detail: 'network permissions must be an object' }
    }
    for (const [key, value] of Object.entries(raw.network)) {
      if (value === null || value === undefined) {
        continue
      }
      if (key !== 'enabled') {
        return {
          status: 'unsupported',
          detail: `unsupported network permission field \`${key}\``,
        }
      }
      if (typeof value !== 'boolean') {
        return { status: 'unsupported', detail: 'network.enabled must be a boolean' }
      }
    }
    if (raw.network.enabled === true) {
      normalized.network = { enabled: true }
      descriptions.push('network access')
    }
  }

  if (raw.fileSystem !== null && raw.fileSystem !== undefined) {
    if (!isRecord(raw.fileSystem)) {
      return { status: 'unsupported', detail: 'fileSystem permissions must be an object' }
    }
    for (const [key, value] of Object.entries(raw.fileSystem)) {
      if (value === null || value === undefined) {
        continue
      }
      if (key !== 'read' && key !== 'write' && key !== 'globScanMaxDepth' && key !== 'entries') {
        return {
          status: 'unsupported',
          detail: `unsupported fileSystem permission field \`${key}\``,
        }
      }
    }
    const fsDescriptions: string[] = []
    if (raw.fileSystem.read !== null && raw.fileSystem.read !== undefined) {
      const readPaths = parseNonEmptyStringArray(raw.fileSystem.read)
      if (!readPaths) {
        return { status: 'unsupported', detail: 'fileSystem.read must be an array of paths' }
      }
      if (readPaths.length > 0) {
        fsDescriptions.push(`read ${readPaths.join(', ')}`)
      }
    }
    if (raw.fileSystem.write !== null && raw.fileSystem.write !== undefined) {
      const writePaths = parseNonEmptyStringArray(raw.fileSystem.write)
      if (!writePaths) {
        return { status: 'unsupported', detail: 'fileSystem.write must be an array of paths' }
      }
      if (writePaths.length > 0) {
        fsDescriptions.push(`write ${writePaths.join(', ')}`)
      }
    }
    if (raw.fileSystem.entries !== null && raw.fileSystem.entries !== undefined) {
      if (!Array.isArray(raw.fileSystem.entries)) {
        return { status: 'unsupported', detail: 'fileSystem.entries must be an array' }
      }
      const entryLabels: string[] = []
      for (const entry of raw.fileSystem.entries) {
        if (!isRecord(entry) || typeof entry.access !== 'string' || entry.access.trim().length === 0) {
          return {
            status: 'unsupported',
            detail: 'fileSystem.entries contains an invalid entry',
          }
        }
        const formattedPath = formatSandboxEntryPath(entry.path)
        if (!formattedPath) {
          return {
            status: 'unsupported',
            detail: 'fileSystem.entries entry is missing path',
          }
        }
        entryLabels.push(`${entry.access.trim()} ${formattedPath}`)
      }
      if (entryLabels.length > 0) {
        fsDescriptions.push(entryLabels.join(', '))
      }
    }
    if (raw.fileSystem.globScanMaxDepth !== null && raw.fileSystem.globScanMaxDepth !== undefined) {
      if (
        typeof raw.fileSystem.globScanMaxDepth !== 'number' ||
        !Number.isFinite(raw.fileSystem.globScanMaxDepth)
      ) {
        return {
          status: 'unsupported',
          detail: 'fileSystem.globScanMaxDepth must be a finite number',
        }
      }
      if (fsDescriptions.length === 0) {
        fsDescriptions.push(`globScanMaxDepth=${raw.fileSystem.globScanMaxDepth}`)
      }
    }
    if (fsDescriptions.length > 0) {
      normalized.fileSystem = toJsonObject(raw.fileSystem)
      descriptions.push(...fsDescriptions)
    }
  }

  if (descriptions.length === 0) {
    return { status: 'empty' }
  }
  return { status: 'ok', normalized, descriptions }
}

function parseNetworkApprovalContext(
  raw: unknown,
): { status: 'absent' } | { status: 'ok'; host: string; protocol: string } | { status: 'invalid' } {
  if (raw === null || raw === undefined) {
    return { status: 'absent' }
  }
  if (!isRecord(raw)) {
    return { status: 'invalid' }
  }
  const host = typeof raw.host === 'string' ? raw.host.trim() : ''
  const protocol = typeof raw.protocol === 'string' ? raw.protocol.trim() : ''
  if (!host || !protocol) {
    return { status: 'invalid' }
  }
  return { status: 'ok', host, protocol }
}

function appendScopeToReason(baseReason: string | undefined, scopeDetail: string): string {
  if (!baseReason) {
    return scopeDetail
  }
  return `${baseReason} (${scopeDetail})`
}

export function mapApprovalRequest(
  method: string,
  params: Record<string, unknown>,
  startedItem?: CodexThreadItemBase,
): MappedApprovalRequest {
  const itemId = typeof params.itemId === 'string' ? params.itemId : undefined
  const providedReason =
    typeof params.reason === 'string' && params.reason.trim().length > 0
      ? params.reason.trim()
      : undefined

  if (method === 'item/commandExecution/requestApproval' || method === 'execCommandApproval') {
    const approvalKind = typeof params.kind === 'string' ? params.kind : undefined
    if (
      method === 'item/commandExecution/requestApproval' &&
      approvalKind !== undefined &&
      approvalKind !== 'command' &&
      approvalKind !== 'humanCommand'
    ) {
      return {
        kind: 'decline',
        reason: `Unsupported command approval kind \`${approvalKind}\``,
        summary: `unsupported approval (${approvalKind})`,
        itemId,
      }
    }

    const permissionExpansion = inspectPermissionProfile(params.additionalPermissions)
    if (permissionExpansion.status === 'unsupported') {
      return {
        kind: 'decline',
        reason: `Unsupported permission expansion in approval request: ${permissionExpansion.detail}`,
        summary: 'unsupported permission expansion',
        itemId,
      }
    }

    const networkContext = parseNetworkApprovalContext(params.networkApprovalContext)
    if (networkContext.status === 'invalid') {
      return {
        kind: 'decline',
        reason: 'Malformed networkApprovalContext in approval request',
        summary: 'malformed network approval',
        itemId,
      }
    }

    const command =
      typeof params.command === 'string'
        ? params.command.trim()
        : Array.isArray(params.command)
          ? params.command.map(String).join(' ').trim()
          : ''
    const cwd =
      typeof params.cwd === 'string' && params.cwd.trim().length > 0
        ? params.cwd.trim()
        : undefined

    const input: JsonObject = {}
    if (networkContext.status === 'ok') {
      input.networkApprovalContext = {
        host: networkContext.host,
        protocol: networkContext.protocol,
      }
    }
    if (command) {
      input.command = command
    }
    if (cwd) {
      input.cwd = cwd
    }
    if (approvalKind) {
      input.kind = approvalKind
    }
    if (Array.isArray(params.commandActions) && params.commandActions.length > 0) {
      input.commandActions = toJsonValue(params.commandActions)
    }
    if (permissionExpansion.status === 'ok') {
      input.additionalPermissions = permissionExpansion.normalized
    }

    const permissionSuffix =
      permissionExpansion.status === 'ok'
        ? `additional permissions: ${permissionExpansion.descriptions.join('; ')}`
        : undefined

    if (networkContext.status === 'ok') {
      const target = `${networkContext.protocol} access to ${networkContext.host}`
      const scopeDetail = permissionSuffix ? `${target}; ${permissionSuffix}` : target
      const summary = permissionExpansion.status === 'ok'
        ? `network access (${networkContext.protocol} ${networkContext.host}) with additional permissions (${permissionExpansion.descriptions.join(', ')})`
        : `network access (${networkContext.protocol} ${networkContext.host})`
      return {
        kind: 'prompt',
        call: { name: 'network_access', input },
        reason: providedReason
          ? appendScopeToReason(providedReason, scopeDetail)
          : `Approve ${scopeDetail}`,
        summary,
        itemId,
      }
    }

    if (command) {
      const summary = permissionExpansion.status === 'ok'
        ? `command \`${command}\` with additional permissions (${permissionExpansion.descriptions.join(', ')})`
        : `command \`${command}\``
      const baseReason = providedReason ?? `Approve command execution: ${command}`
      const reason = permissionSuffix
        ? appendScopeToReason(baseReason, permissionSuffix)
        : baseReason
      return {
        kind: 'prompt',
        call: { name: 'command_execution', input },
        reason,
        summary,
        itemId,
      }
    }

    if (permissionExpansion.status === 'ok') {
      const permDetail = permissionExpansion.descriptions.join('; ')
      return {
        kind: 'prompt',
        call: { name: 'permissions', input },
        reason: providedReason
          ? appendScopeToReason(providedReason, `additional permissions: ${permDetail}`)
          : `Approve additional permissions: ${permDetail}`,
        summary: `additional permissions (${permissionExpansion.descriptions.join(', ')})`,
        itemId,
      }
    }

    return {
      kind: 'decline',
      reason: 'Approval request is missing command, network, and permission details',
      summary: 'opaque approval request',
      itemId,
    }
  }

  if (method === 'item/fileChange/requestApproval' || method === 'applyPatchApproval') {
    const input: JsonObject = {}
    if (itemId) {
      input.itemId = itemId
    }
    const grantRoot =
      typeof params.grantRoot === 'string' && params.grantRoot.trim().length > 0
        ? params.grantRoot.trim()
        : undefined
    if (grantRoot) {
      input.grantRoot = grantRoot
    }
    let hasChanges = false
    if (Array.isArray(startedItem?.changes) && startedItem.changes.length > 0) {
      input.changes = toJsonValue(startedItem.changes)
      hasChanges = true
    } else if (isRecord(params.fileChanges) && Object.keys(params.fileChanges).length > 0) {
      input.changes = toJsonValue(params.fileChanges)
      hasChanges = true
    }
    if (!hasChanges && !grantRoot) {
      return {
        kind: 'decline',
        reason: 'File change approval request is missing change and grantRoot details',
        summary: 'opaque file change approval',
        itemId,
      }
    }
    const baseReason = providedReason ?? 'Approve file changes'
    const reason = grantRoot
      ? appendScopeToReason(baseReason, `grant write root: ${grantRoot}`)
      : baseReason
    const summary = grantRoot ? `file change (grantRoot: ${grantRoot})` : 'file change'
    return {
      kind: 'prompt',
      call: { name: 'file_change', input },
      reason,
      summary,
      itemId,
    }
  }

  if (method === 'item/permissions/requestApproval') {
    const inspected = inspectPermissionProfile(params.permissions)
    if (inspected.status !== 'ok') {
      const detail =
        inspected.status === 'unsupported'
          ? inspected.detail
          : 'requested permissions are empty'
      return {
        kind: 'decline',
        reason: `Unsupported permissions approval request: ${detail}`,
        summary: 'unsupported permission escalation',
        itemId,
      }
    }
    const input: JsonObject = {
      permissions: inspected.normalized,
    }
    if (typeof params.cwd === 'string' && params.cwd.trim().length > 0) {
      input.cwd = params.cwd.trim()
    }
    const permDetail = inspected.descriptions.join('; ')
    return {
      kind: 'prompt',
      call: { name: 'permissions', input },
      reason: providedReason
        ? appendScopeToReason(providedReason, `permissions: ${permDetail}`)
        : `Approve requested permissions: ${permDetail}`,
      summary: `permissions (${inspected.descriptions.join(', ')})`,
      itemId,
    }
  }

  return {
    kind: 'decline',
    reason: `Unsupported approval method \`${method}\``,
    summary: method,
    itemId,
  }
}

export function formatDenialSteerText(summary: string, reason: string): string {
  return `User denied approval for ${summary}. Reason: ${reason}`
}

export function mapGrantedPermissions(
  requested: unknown,
): { network?: JsonValue; fileSystem?: JsonValue } {
  if (!isRecord(requested)) {
    return {}
  }
  const granted: { network?: JsonValue; fileSystem?: JsonValue } = {}
  if (requested.network !== null && requested.network !== undefined) {
    granted.network = toJsonValue(requested.network)
  }
  if (requested.fileSystem !== null && requested.fileSystem !== undefined) {
    granted.fileSystem = toJsonValue(requested.fileSystem)
  }
  return granted
}

function truncateChars(value: string, maxChars: number): string {
  const chars = [...value]
  return chars.length <= maxChars ? value : chars.slice(0, maxChars).join('')
}

export function hasSecretQuestion(rawQuestions: unknown[]): boolean {
  return rawQuestions.some(raw => isRecord(raw) && raw.isSecret === true)
}

export function mapQuestionItems(rawQuestions: CodexUserInputQuestion[]): QuestionItem[] {
  if (hasSecretQuestion(rawQuestions)) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Secret user input questions are not supported by Dim',
    )
  }
  const mapped: QuestionItem[] = []
  const seenIds = new Set<string>()
  for (const raw of rawQuestions.slice(0, MAX_QUESTIONS)) {
    if (!isRecord(raw) || typeof raw.question !== 'string' || raw.question.trim().length === 0) {
      continue
    }
    let id =
      typeof raw.id === 'string' && raw.id.trim().length > 0
        ? raw.id.trim()
        : String(mapped.length + 1)
    if (seenIds.has(id)) {
      id = `${id}-${mapped.length + 1}`
    }
    seenIds.add(id)

    const options: { label: string; description?: string }[] = []
    const seenLabels = new Set<string>()
    if (Array.isArray(raw.options)) {
      for (const option of raw.options) {
        if (options.length >= MAX_QUESTION_OPTIONS) {
          break
        }
        if (!isRecord(option) || typeof option.label !== 'string') {
          continue
        }
        const label = option.label.trim()
        const folded = label.toLowerCase()
        if (!label || seenLabels.has(folded)) {
          continue
        }
        seenLabels.add(folded)
        options.push({
          label,
          ...(typeof option.description === 'string' && option.description.trim().length > 0
            ? { description: option.description.trim() }
            : {}),
        })
      }
    }
    while (options.length < MIN_QUESTION_OPTIONS) {
      const fallback = options.length === 0 ? 'Continue' : 'Skip'
      if (!seenLabels.has(fallback.toLowerCase())) {
        seenLabels.add(fallback.toLowerCase())
        options.push({ label: fallback })
      } else {
        const extra = `Option ${options.length + 1}`
        seenLabels.add(extra.toLowerCase())
        options.push({ label: extra })
      }
    }

    const header =
      typeof raw.header === 'string' && raw.header.trim().length > 0
        ? truncateChars(raw.header.trim(), MAX_HEADER_CHARS)
        : undefined

    mapped.push({
      id,
      ...(header ? { header } : {}),
      question: raw.question.trim(),
      options,
      multiSelect: false,
      allowCustom: raw.isOther !== false,
    })
  }
  return mapped
}

export function mapQuestionReply(reply: RequestQuestionReply): {
  answers: Record<string, { answers: string[] }>
} {
  if (reply.declined || !Array.isArray(reply.answers)) {
    return { answers: {} }
  }
  const mapped: Record<string, { answers: string[] }> = {}
  for (const answer of reply.answers) {
    const values: string[] = []
    if (Array.isArray(answer.selected)) {
      for (const item of answer.selected) {
        if (typeof item === 'string' && item.length > 0) {
          values.push(item)
        }
      }
    }
    if (typeof answer.custom === 'string' && answer.custom.trim().length > 0) {
      values.push(answer.custom.trim())
    }
    mapped[answer.questionId] = { answers: values }
  }
  return { answers: mapped }
}
