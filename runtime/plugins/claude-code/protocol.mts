import {
  ExternalAgentDriverError,
  type ApprovalCallData,
  type AvailabilityState,
  type ClaudeAskUserQuestion,
  type ClaudeModelInfo,
  type ClaudePermissionMode,
  type ClaudeUsageTotals,
  type ClaudeUserContentBlock,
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

export const DRIVER_ID = 'claude-code'
export const SERVICE_NAME = `externalAgent@${DRIVER_ID}`
export const PROTOCOL_VERSION = 1

const MAX_QUESTIONS = 4
const MAX_HEADER_CHARS = 40
const MAX_QUESTION_OPTIONS = 6
const MIN_QUESTION_OPTIONS = 2

export function describeDriver(): DescribeReply {
  return {
    driverId: DRIVER_ID,
    displayName: 'Claude Code',
    description: 'Anthropic Claude Code CLI driver via stream-json',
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
      `Claude Code CLI driver only supports local execution; got environment \`${request.execution.env}\``,
    )
  }
  validateUtf8Path(request.execution.cwd, 'execution.cwd')
  if (Array.isArray(request.execution.additionalRoots) && request.execution.additionalRoots.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Claude Code CLI driver does not support multi-root workspaces (execution.additionalRoots)',
    )
  }
  if (Array.isArray(request.priorHistory) && request.priorHistory.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Claude Code CLI driver does not support injecting prior history',
    )
  }
  if (Array.isArray(request.ephemeralMcpServers) && request.ephemeralMcpServers.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Claude Code CLI driver does not support ephemeral MCP servers',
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

export function mapUserInput(input: UserInput): ClaudeUserContentBlock[] {
  if (!isRecord(input) || !Array.isArray(input.content) || input.content.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'input.content must be a non-empty array')
  }
  const items: ClaudeUserContentBlock[] = []
  for (const block of input.content) {
    if (!isRecord(block) || typeof block.type !== 'string') {
      throw new ExternalAgentDriverError('invalid_input', 'input.content contains an invalid block')
    }
    if (block.type === 'text' || block.type === 'attachment') {
      if (typeof block.text !== 'string') {
        throw new ExternalAgentDriverError('invalid_input', `${block.type} block requires string text`)
      }
      if (block.text.length > 0) {
        items.push({ type: 'text', text: block.text })
      }
      continue
    }
    if (block.type === 'image') {
      const source = block.source
      if (!isRecord(source) || typeof source.type !== 'string') {
        throw new ExternalAgentDriverError('invalid_input', 'image block requires source')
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
          source: {
            type: 'base64',
            media_type: source.mediaType,
            data: source.data,
          },
        })
        continue
      }
      if (source.type === 'url' && typeof source.url === 'string' && source.url.length > 0) {
        items.push({
          type: 'image',
          source: {
            type: 'url',
            url: source.url,
          },
        })
        continue
      }
      throw new ExternalAgentDriverError(
        'unsupported',
        `Claude Code CLI driver does not support image source type \`${source.type}\``,
      )
    }
    throw new ExternalAgentDriverError(
      'unsupported',
      `Claude Code CLI driver does not support input block type \`${block.type}\``,
    )
  }
  if (items.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'input must contain non-empty content')
  }
  return items
}

export const FILE_WRITE_TOOLS = ['Write', 'Edit', 'MultiEdit', 'NotebookEdit'] as const

export interface ClaudeSettingsConfig {
  permissions?: {
    defaultMode?: ClaudePermissionMode
    deny?: string[]
  }
  sandbox?: {
    enabled: boolean
    autoAllowBashIfSandboxed: boolean
    allowUnsandboxedCommands: boolean
    failIfUnavailable: boolean
    filesystem?: {
      denyWrite?: string[]
    }
  }
}

export interface ClaudePermissionMapping {
  permissionMode: ClaudePermissionMode
  allowDangerouslySkipPermissions: boolean
  settings?: ClaudeSettingsConfig
}

export function isFileWriteTool(toolName: string): boolean {
  const lower = toolName.trim().toLowerCase()
  return (
    lower === 'write' ||
    lower === 'edit' ||
    lower === 'multiedit' ||
    lower === 'notebookedit'
  )
}

export function extractFileWriteTargetPath(
  toolName: string,
  rawInput: Record<string, unknown>,
): string | undefined {
  const lower = toolName.trim().toLowerCase()
  if (lower === 'notebookedit') {
    return nonEmptyString(rawInput.notebook_path) ?? nonEmptyString(rawInput.file_path)
  }
  if (lower === 'write' || lower === 'edit' || lower === 'multiedit') {
    return nonEmptyString(rawInput.file_path) ?? nonEmptyString(rawInput.path)
  }
  return undefined
}

export function mapPermissionPreset(
  preset: PermissionPreset,
  workspacePaths?: readonly string[],
): ClaudePermissionMapping {
  switch (preset) {
    case 'read-only': {
      const denyWrite = [...new Set((workspacePaths ?? []).filter(entry => entry.length > 0))]
      return {
        permissionMode: 'default',
        allowDangerouslySkipPermissions: false,
        settings: {
          permissions: {
            defaultMode: 'default',
            deny: [...FILE_WRITE_TOOLS],
          },
          sandbox: {
            enabled: true,
            autoAllowBashIfSandboxed: false,
            allowUnsandboxedCommands: false,
            failIfUnavailable: true,
            ...(denyWrite.length > 0 ? { filesystem: { denyWrite } } : {}),
          },
        },
      }
    }
    case 'workspace-write':
    case 'auto-review':
      return {
        permissionMode: 'default',
        allowDangerouslySkipPermissions: false,
        settings: {
          permissions: {
            defaultMode: 'default',
          },
          sandbox: {
            enabled: true,
            autoAllowBashIfSandboxed: false,
            allowUnsandboxedCommands: false,
            failIfUnavailable: true,
          },
        },
      }
    case 'full-access':
      return {
        permissionMode: 'bypassPermissions',
        allowDangerouslySkipPermissions: true,
      }
  }
}

function resolveModelIdentifier(raw: ClaudeModelInfo): string {
  if (typeof raw.resolvedModel === 'string' && raw.resolvedModel.trim().length > 0) {
    return raw.resolvedModel.trim()
  }
  if (typeof raw.value === 'string' && raw.value.trim().length > 0) {
    return raw.value.trim()
  }
  return ''
}

export function mapClaudeModels(rawModels: unknown): {
  models: ExternalModelEntry[]
  defaultModelId?: string
} {
  if (!Array.isArray(rawModels)) {
    return { models: [] }
  }
  const entries = rawModels.filter((item): item is ClaudeModelInfo => isRecord(item))
  let defaultModelId: string | undefined
  const nonDefaultIds = new Set<string>()
  for (const raw of entries) {
    const id = resolveModelIdentifier(raw)
    if (!id) {
      continue
    }
    if (raw.value === 'default') {
      if (!defaultModelId && typeof raw.resolvedModel === 'string' && raw.resolvedModel.trim().length > 0) {
        defaultModelId = raw.resolvedModel.trim()
      }
    } else {
      nonDefaultIds.add(id)
    }
  }

  const models: ExternalModelEntry[] = []
  const seen = new Set<string>()
  for (const raw of entries) {
    const modelId = resolveModelIdentifier(raw)
    if (!modelId) {
      continue
    }
    if (raw.value === 'default' && nonDefaultIds.has(modelId)) {
      continue
    }
    if (seen.has(modelId)) {
      continue
    }
    seen.add(modelId)

    const displayName =
      typeof raw.displayName === 'string' && raw.displayName.trim().length > 0
        ? raw.displayName.trim()
        : modelId
    const efforts =
      raw.supportsEffort !== false && Array.isArray(raw.supportedEffortLevels)
        ? raw.supportedEffortLevels
            .filter((level): level is string => typeof level === 'string' && level.trim().length > 0)
            .map(level => level.trim())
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
  }

  if (!defaultModelId && models.length > 0) {
    defaultModelId = models[0].modelId
  }
  return { models, defaultModelId }
}

const AUTH_ERROR_PATTERN =
  /\b(401|unauthorized|unauthenticated|authentication_failed|auth(?:entication)?\s+(?:required|failed)|not\s+logged\s+in|sign\s+in|claude\s+auth\s+login|missing\s+api\s+key|invalid\s+api\s+key|invalid\s+x-api-key|token\s+expired|oauth\s+token)\b/i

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

export function mapClaudeErrorToDriverError(error: unknown): ExternalAgentDriverError {
  if (error instanceof ExternalAgentDriverError) {
    return error
  }
  const message = error instanceof Error ? error.message : String(error)
  if (AUTH_ERROR_PATTERN.test(message)) {
    return new ExternalAgentDriverError('auth_required', message)
  }
  return new ExternalAgentDriverError('process_failed', message)
}

function nonNegativeNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : 0
}

export function sumModelUsageMap(rawMap: unknown): ClaudeUsageTotals | null {
  if (!isRecord(rawMap)) {
    return null
  }
  const entries = Object.values(rawMap).filter(isRecord)
  if (entries.length === 0) {
    return null
  }
  const totals: ClaudeUsageTotals = {
    inputTokens: 0,
    outputTokens: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    reasoningTokens: 0,
    costUsd: 0,
  }
  for (const entry of entries) {
    totals.inputTokens += nonNegativeNumber(entry.inputTokens ?? entry.input_tokens)
    totals.outputTokens += nonNegativeNumber(entry.outputTokens ?? entry.output_tokens)
    totals.cacheReadTokens += nonNegativeNumber(
      entry.cacheReadInputTokens ?? entry.cache_read_input_tokens,
    )
    totals.cacheWriteTokens += nonNegativeNumber(
      entry.cacheCreationInputTokens ?? entry.cache_creation_input_tokens,
    )
    totals.reasoningTokens += nonNegativeNumber(entry.thinkingTokens ?? entry.thinking_tokens)
    totals.costUsd += nonNegativeNumber(entry.costUSD ?? entry.cost_usd)
  }
  return totals
}

export function parseRawUsageTotals(rawUsage: unknown): ClaudeUsageTotals | null {
  if (!isRecord(rawUsage)) {
    return null
  }
  const details = isRecord(rawUsage.output_tokens_details) ? rawUsage.output_tokens_details : null
  const totals: ClaudeUsageTotals = {
    inputTokens: nonNegativeNumber(rawUsage.input_tokens ?? rawUsage.inputTokens),
    outputTokens: nonNegativeNumber(rawUsage.output_tokens ?? rawUsage.outputTokens),
    cacheReadTokens: nonNegativeNumber(
      rawUsage.cache_read_input_tokens ?? rawUsage.cacheReadInputTokens,
    ),
    cacheWriteTokens: nonNegativeNumber(
      rawUsage.cache_creation_input_tokens ?? rawUsage.cacheCreationInputTokens,
    ),
    reasoningTokens: nonNegativeNumber(
      details?.thinking_tokens ?? rawUsage.thinking_tokens ?? rawUsage.thinkingTokens,
    ),
    costUsd: 0,
  }
  return totals
}

function toExternalUsage(totals: ClaudeUsageTotals): ExternalModelUsage | null {
  const promptTokens = totals.inputTokens + totals.cacheReadTokens + totals.cacheWriteTokens
  const completionTokens = totals.outputTokens
  const totalTokens = promptTokens + completionTokens
  if (promptTokens === 0 && completionTokens === 0 && totalTokens === 0) {
    return null
  }
  const usage: ExternalModelUsage = {
    promptTokens,
    completionTokens,
    totalTokens,
  }
  if (totals.cacheReadTokens > 0) {
    usage.cacheReadTokens = totals.cacheReadTokens
  }
  if (totals.cacheWriteTokens > 0) {
    usage.cacheWriteTokens = totals.cacheWriteTokens
  }
  if (totals.reasoningTokens > 0) {
    usage.reasoningTokens = totals.reasoningTokens
  }
  if (totals.costUsd > 0) {
    usage.cost = totals.costUsd
    usage.currency = 'USD'
  }
  return usage
}

function subtractUsageTotals(
  next: ClaudeUsageTotals,
  previous: ClaudeUsageTotals | null,
): ClaudeUsageTotals {
  if (
    previous !== null &&
    next.inputTokens >= previous.inputTokens &&
    next.outputTokens >= previous.outputTokens &&
    next.cacheReadTokens >= previous.cacheReadTokens &&
    next.cacheWriteTokens >= previous.cacheWriteTokens
  ) {
    return {
      inputTokens: next.inputTokens - previous.inputTokens,
      outputTokens: next.outputTokens - previous.outputTokens,
      cacheReadTokens: next.cacheReadTokens - previous.cacheReadTokens,
      cacheWriteTokens: next.cacheWriteTokens - previous.cacheWriteTokens,
      reasoningTokens: Math.max(0, next.reasoningTokens - previous.reasoningTokens),
      costUsd: Math.max(0, next.costUsd - previous.costUsd),
    }
  }
  return next
}

export function extractTurnUsage(
  resultMessage: Record<string, unknown>,
  previousCumulative: ClaudeUsageTotals | null,
): { usage: ExternalModelUsage | null; nextCumulative: ClaudeUsageTotals | null } {
  const cumulativeModelUsage = sumModelUsageMap(resultMessage.modelUsage)
  const nextCumulative = cumulativeModelUsage ?? previousCumulative

  const sinceLast = sumModelUsageMap(resultMessage.model_usage_since_last_result)
  if (sinceLast) {
    const mapped = toExternalUsage(sinceLast)
    if (mapped) {
      return { usage: mapped, nextCumulative }
    }
  }

  const perTurnUsage = parseRawUsageTotals(resultMessage.usage)
  if (perTurnUsage) {
    const mapped = toExternalUsage(perTurnUsage)
    if (mapped) {
      return { usage: mapped, nextCumulative }
    }
  }

  if (cumulativeModelUsage) {
    const delta = subtractUsageTotals(cumulativeModelUsage, previousCumulative)
    return { usage: toExternalUsage(delta), nextCumulative: cumulativeModelUsage }
  }

  return { usage: null, nextCumulative }
}

export function extractToolResultText(content: unknown): string {
  if (typeof content === 'string') {
    return content
  }
  if (Array.isArray(content)) {
    const parts: string[] = []
    for (const block of content) {
      if (typeof block === 'string') {
        if (block.length > 0) {
          parts.push(block)
        }
      } else if (isRecord(block)) {
        if (typeof block.text === 'string' && block.text.length > 0) {
          parts.push(block.text)
        } else {
          parts.push(JSON.stringify(toJsonValue(block)))
        }
      }
    }
    return parts.join('\n')
  }
  if (content === null || content === undefined) {
    return ''
  }
  return JSON.stringify(toJsonValue(content))
}

export function buildToolStepFacts(params: {
  callId: string
  name: string
  input: JsonObject
  rawContent: unknown
  isError: boolean
  denialReason?: string
}): ExternalStepFact[] {
  const extracted = extractToolResultText(params.rawContent)
  const isDeclined = params.denialReason !== undefined
  const isError = params.isError || isDeclined
  let content = extracted
  if (!content) {
    if (isDeclined) {
      content = params.denialReason
        ? `Tool declined by user: ${params.denialReason}`
        : 'Tool declined by user.'
    } else {
      content = isError ? `${params.name} failed` : `${params.name} completed`
    }
  }
  const structuredContent: JsonObject = {
    status: isDeclined ? 'declined' : isError ? 'failed' : 'completed',
  }
  if (params.denialReason) {
    structuredContent.denialReason = params.denialReason
  }
  const result: ExternalToolResult = {
    content,
    structuredContent,
    ...(isError ? { isError: true } : {}),
  }
  return [
    { kind: 'tool_use_start', callId: params.callId, name: params.name },
    { kind: 'tool_call', calls: [{ id: params.callId, name: params.name, input: params.input }] },
    { kind: 'tool_completed', callId: params.callId, result },
    { kind: 'tool_result', results: [{ callId: params.callId, result }] },
  ]
}

export type MappedPermissionRequest =
  | {
      kind: 'question'
      toolUseId?: string
      rawInput: Record<string, unknown>
      rawQuestions: ClaudeAskUserQuestion[]
    }
  | {
      kind: 'prompt'
      toolName: string
      toolUseId?: string
      blockedPath?: string
      rawInput: Record<string, unknown>
      call: ApprovalCallData
      reason: string
    }
  | {
      kind: 'decline'
      toolUseId?: string
      reason: string
    }

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined
}

function appendDetail(base: string, detail: string): string {
  return `${base} (${detail})`
}

export function mapPermissionRequest(
  request: Record<string, unknown>,
): MappedPermissionRequest {
  const toolUseId = nonEmptyString(request.tool_use_id)
  const toolName = nonEmptyString(request.tool_name)
  if (!toolName) {
    return {
      kind: 'decline',
      toolUseId,
      reason: 'Permission request is missing tool_name',
    }
  }
  if (!isRecord(request.input)) {
    return {
      kind: 'decline',
      toolUseId,
      reason: `Permission request for \`${toolName}\` is missing structured input`,
    }
  }

  const rawInput = request.input
  if (toolName === 'AskUserQuestion') {
    if (!Array.isArray(rawInput.questions) || rawInput.questions.length === 0) {
      return {
        kind: 'decline',
        toolUseId,
        reason: 'AskUserQuestion request is missing questions',
      }
    }
    return {
      kind: 'question',
      toolUseId,
      rawInput,
      rawQuestions: rawInput.questions as ClaudeAskUserQuestion[],
    }
  }

  const blockedPath = nonEmptyString(request.blocked_path)
  const decisionReason = nonEmptyString(request.decision_reason)
  const description = nonEmptyString(request.description)
  const normalizedInput = toJsonObject(rawInput)
  if (blockedPath && normalizedInput.blockedPath === undefined) {
    normalizedInput.blockedPath = blockedPath
  }

  const lowerTool = toolName.toLowerCase()
  if (lowerTool === 'bash' || lowerTool === 'powershell') {
    const command = nonEmptyString(rawInput.command)
    if (!command) {
      return {
        kind: 'decline',
        toolUseId,
        reason: `Permission request for \`${toolName}\` is missing command`,
      }
    }
    let reason = decisionReason ?? `Approve ${toolName} command: ${command}`
    if (blockedPath && !reason.includes(blockedPath)) {
      reason = appendDetail(reason, `path: ${blockedPath}`)
    }
    return {
      kind: 'prompt',
      toolName,
      toolUseId,
      blockedPath,
      rawInput,
      call: { name: toolName, input: normalizedInput },
      reason,
    }
  }

  if (lowerTool === 'write' || lowerTool === 'edit' || lowerTool === 'multiedit') {
    const filePath = nonEmptyString(rawInput.file_path) ?? nonEmptyString(rawInput.path)
    if (!filePath) {
      return {
        kind: 'decline',
        toolUseId,
        reason: `Permission request for \`${toolName}\` is missing target file path`,
      }
    }
    let reason = decisionReason ?? `Approve ${toolName} on ${filePath}`
    if (blockedPath && blockedPath !== filePath && !reason.includes(blockedPath)) {
      reason = appendDetail(reason, `blocked path: ${blockedPath}`)
    }
    return {
      kind: 'prompt',
      toolName,
      toolUseId,
      blockedPath,
      rawInput,
      call: { name: toolName, input: normalizedInput },
      reason,
    }
  }

  if (lowerTool === 'notebookedit') {
    const notebookPath =
      nonEmptyString(rawInput.notebook_path) ?? nonEmptyString(rawInput.file_path)
    if (!notebookPath) {
      return {
        kind: 'decline',
        toolUseId,
        reason: 'Permission request for `NotebookEdit` is missing notebook path',
      }
    }
    let reason = decisionReason ?? `Approve NotebookEdit on ${notebookPath}`
    if (blockedPath && blockedPath !== notebookPath && !reason.includes(blockedPath)) {
      reason = appendDetail(reason, `blocked path: ${blockedPath}`)
    }
    return {
      kind: 'prompt',
      toolName,
      toolUseId,
      blockedPath,
      rawInput,
      call: { name: toolName, input: normalizedInput },
      reason,
    }
  }

  if (lowerTool === 'webfetch') {
    const url = nonEmptyString(rawInput.url)
    if (!url) {
      return {
        kind: 'decline',
        toolUseId,
        reason: 'Permission request for `WebFetch` is missing url',
      }
    }
    return {
      kind: 'prompt',
      toolName,
      toolUseId,
      blockedPath,
      rawInput,
      call: { name: toolName, input: normalizedInput },
      reason: decisionReason ?? `Approve WebFetch for ${url}`,
    }
  }

  if (lowerTool === 'websearch') {
    const query = nonEmptyString(rawInput.query)
    if (!query) {
      return {
        kind: 'decline',
        toolUseId,
        reason: 'Permission request for `WebSearch` is missing query',
      }
    }
    return {
      kind: 'prompt',
      toolName,
      toolUseId,
      blockedPath,
      rawInput,
      call: { name: toolName, input: normalizedInput },
      reason: decisionReason ?? `Approve WebSearch for ${query}`,
    }
  }

  const hasStructuredKeys = Object.keys(rawInput).length > 0
  if (!hasStructuredKeys && !description && !decisionReason && !blockedPath) {
    return {
      kind: 'decline',
      toolUseId,
      reason: `Opaque permission request for \`${toolName}\` without input or scope details`,
    }
  }

  let reason = decisionReason ?? (description ? `Approve ${toolName}: ${description}` : `Approve tool ${toolName}`)
  if (blockedPath && !reason.includes(blockedPath)) {
    reason = appendDetail(reason, `path: ${blockedPath}`)
  }
  return {
    kind: 'prompt',
    toolName,
    toolUseId,
    blockedPath,
    rawInput,
    call: { name: toolName, input: normalizedInput },
    reason,
  }
}

export function formatDenialMessage(toolName: string, reason?: string): string {
  if (reason && reason.trim().length > 0) {
    return `User denied tool ${toolName}: ${reason.trim()}`
  }
  return `User denied tool ${toolName}.`
}

function truncateChars(value: string, maxChars: number): string {
  const chars = [...value]
  return chars.length <= maxChars ? value : chars.slice(0, maxChars).join('')
}

export function hasSecretQuestion(rawQuestions: unknown[]): boolean {
  return rawQuestions.some(raw => {
    if (!isRecord(raw)) {
      return false
    }
    return (
      raw.isSecret === true ||
      raw.secret === true ||
      raw.sensitive === true ||
      raw.mask === true ||
      raw.isPassword === true ||
      raw.type === 'password' ||
      raw.inputType === 'password'
    )
  })
}

export interface MappedQuestions {
  items: QuestionItem[]
  questionTextById: Map<string, string>
}

export function mapQuestionItems(rawQuestions: ClaudeAskUserQuestion[]): MappedQuestions {
  if (hasSecretQuestion(rawQuestions)) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Secret user input questions are not supported by Dim',
    )
  }
  const items: QuestionItem[] = []
  const questionTextById = new Map<string, string>()
  const seenIds = new Set<string>()

  for (const raw of rawQuestions.slice(0, MAX_QUESTIONS)) {
    if (!isRecord(raw) || typeof raw.question !== 'string' || raw.question.trim().length === 0) {
      continue
    }
    const questionText = raw.question.trim()
    let id =
      typeof raw.id === 'string' && raw.id.trim().length > 0
        ? raw.id.trim()
        : String(items.length + 1)
    if (seenIds.has(id)) {
      id = `${id}-${items.length + 1}`
    }
    seenIds.add(id)
    questionTextById.set(id, questionText)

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

    items.push({
      id,
      ...(header ? { header } : {}),
      question: questionText,
      options,
      multiSelect: raw.multiSelect === true,
      allowCustom: raw.allowCustom !== false && raw.isOther !== false,
    })
  }
  return { items, questionTextById }
}

export function mapQuestionAnswers(
  reply: RequestQuestionReply,
  questionTextById: Map<string, string>,
): Record<string, string> | null {
  if (reply.declined || !Array.isArray(reply.answers)) {
    return null
  }
  const answers: Record<string, string> = {}
  for (const answer of reply.answers) {
    const key = questionTextById.get(answer.questionId) ?? answer.questionId
    const values: string[] = []
    if (Array.isArray(answer.selected)) {
      for (const item of answer.selected) {
        if (typeof item === 'string' && item.trim().length > 0) {
          values.push(item.trim())
        }
      }
    }
    if (typeof answer.custom === 'string' && answer.custom.trim().length > 0) {
      values.push(answer.custom.trim())
    }
    if (values.length > 0) {
      answers[key] = values.join(', ')
    }
  }
  return answers
}
