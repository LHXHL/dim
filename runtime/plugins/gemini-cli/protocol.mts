import {
  ExternalAgentDriverError,
  type AcpModelInfo,
  type AcpPermissionOption,
  type AcpPromptBlock,
  type AcpPromptUsage,
  type AcpToolCallInfo,
  type ApprovalCallData,
  type AvailabilityState,
  type DescribeReply,
  type ExternalModelEntry,
  type ExternalModelUsage,
  type ExternalStepFact,
  type ExternalToolResult,
  type GeminiApprovalMode,
  type JsonObject,
  type JsonValue,
  type PermissionPreset,
  type TurnRunRequest,
  type UserInput,
} from './types.mts'

export const DRIVER_ID = 'gemini-cli'
export const SERVICE_NAME = `externalAgent@${DRIVER_ID}`
export const PROTOCOL_VERSION = 1

export const READ_ONLY_BUILTIN_TOOLS = [
  'read_file',
  'read_many_files',
  'list_directory',
  'glob',
  'grep_search',
  'google_web_search',
  'get_internal_docs',
  'write_todos',
  'tracker_create_task',
  'tracker_update_task',
  'tracker_get_task',
  'tracker_list_tasks',
  'tracker_add_dependency',
  'tracker_visualize',
  'update_topic',
  'complete_task',
] as const

export const FILE_WRITE_TOOLS = ['write_file', 'replace'] as const

const DISABLED_MODE_AND_AGENT_TOOLS = [
  'enter_plan_mode',
  'exit_plan_mode',
  'invoke_agent',
  'activate_skill',
  'ask_user',
] as const

const KNOWN_TOOL_PREFIXES = [
  'run_shell_command',
  'write_file',
  'replace',
  'read_file',
  'read_many_files',
  'list_directory',
  'glob',
  'grep_search',
  'web_fetch',
  'google_web_search',
  'get_internal_docs',
  'write_todos',
  'tracker_create_task',
  'tracker_update_task',
  'tracker_get_task',
  'tracker_list_tasks',
  'tracker_add_dependency',
  'tracker_visualize',
  'update_topic',
  'complete_task',
  'take_snapshot',
] as const

export function describeDriver(): DescribeReply {
  return {
    driverId: DRIVER_ID,
    displayName: 'Gemini CLI',
    description: 'Google Gemini CLI driver via ACP',
    protocolVersion: PROTOCOL_VERSION,
    multiRootCwd: false,
    subagents: false,
    priorHistory: false,
  }
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function nonEmptyString(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined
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
      `Gemini CLI driver only supports local execution; got environment \`${request.execution.env}\``,
    )
  }
  validateUtf8Path(request.execution.cwd, 'execution.cwd')
  if (Array.isArray(request.execution.additionalRoots) && request.execution.additionalRoots.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Gemini CLI driver does not support multi-root workspaces (execution.additionalRoots)',
    )
  }
  if (Array.isArray(request.priorHistory) && request.priorHistory.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Gemini CLI driver does not support injecting prior history',
    )
  }
  if (Array.isArray(request.ephemeralMcpServers) && request.ephemeralMcpServers.length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Gemini CLI driver does not support ephemeral MCP servers',
    )
  }
  if (typeof request.reasoningEffort === 'string' && request.reasoningEffort.trim().length > 0) {
    throw new ExternalAgentDriverError(
      'unsupported',
      'Gemini CLI driver does not support reasoningEffort overrides',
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

export function mapUserInput(input: UserInput): AcpPromptBlock[] {
  if (!isRecord(input) || !Array.isArray(input.content) || input.content.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'input.content must be a non-empty array')
  }
  const items: AcpPromptBlock[] = []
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
          mimeType: source.mediaType,
          data: source.data,
        })
        continue
      }
      throw new ExternalAgentDriverError(
        'unsupported',
        `Gemini CLI driver does not support image source type \`${source.type}\``,
      )
    }
    throw new ExternalAgentDriverError(
      'unsupported',
      `Gemini CLI driver does not support input block type \`${block.type}\``,
    )
  }
  if (items.length === 0) {
    throw new ExternalAgentDriverError('invalid_input', 'input must contain non-empty content')
  }
  return items
}

function tomlStringArray(items: readonly string[]): string {
  return `[${items.map(item => JSON.stringify(item)).join(', ')}]`
}

export interface GeminiPermissionMapping {
  approvalMode: GeminiApprovalMode
  policyToml: string
}

export function isBoundedPermissionPreset(preset: PermissionPreset): boolean {
  return preset !== 'full-access'
}

export function mapPermissionPreset(preset: PermissionPreset): GeminiPermissionMapping {
  const readOnlyArray = tomlStringArray(READ_ONLY_BUILTIN_TOOLS)
  const writeArray = tomlStringArray(FILE_WRITE_TOOLS)
  const disabledArray = tomlStringArray(DISABLED_MODE_AND_AGENT_TOOLS)

  switch (preset) {
    case 'read-only':
      return {
        approvalMode: 'default',
        policyToml: [
          '[[rule]]',
          'toolName = "*"',
          'decision = "ask_user"',
          'priority = 800',
          '',
          '[[rule]]',
          `toolName = ${readOnlyArray}`,
          'decision = "allow"',
          'priority = 850',
          '',
          '[[rule]]',
          'toolName = "run_shell_command"',
          'argsPattern = ".*"',
          'decision = "ask_user"',
          'priority = 950',
          '',
          '[[rule]]',
          'toolName = "web_fetch"',
          'decision = "ask_user"',
          'priority = 950',
          '',
          '[[rule]]',
          `toolName = ${writeArray}`,
          'decision = "deny"',
          'priority = 950',
          'denyMessage = "File writes are not allowed in read-only mode."',
          '',
          '[[rule]]',
          `toolName = ${disabledArray}`,
          'decision = "deny"',
          'priority = 950',
          '',
          '[[rule]]',
          'toolName = "*"',
          'mcpName = "*"',
          'decision = "deny"',
          'priority = 950',
          '',
        ].join('\n'),
      }
    case 'workspace-write':
    case 'auto-review':
      return {
        approvalMode: 'default',
        policyToml: [
          '[[rule]]',
          'toolName = "*"',
          'decision = "ask_user"',
          'priority = 800',
          '',
          '[[rule]]',
          `toolName = ${readOnlyArray}`,
          'decision = "allow"',
          'priority = 850',
          '',
          '[[rule]]',
          'toolName = "run_shell_command"',
          'argsPattern = ".*"',
          'decision = "ask_user"',
          'priority = 950',
          '',
          '[[rule]]',
          `toolName = ${tomlStringArray([...FILE_WRITE_TOOLS, 'web_fetch'])}`,
          'decision = "ask_user"',
          'priority = 950',
          '',
          '[[rule]]',
          `toolName = ${disabledArray}`,
          'decision = "deny"',
          'priority = 950',
          '',
          '[[rule]]',
          'toolName = "*"',
          'mcpName = "*"',
          'decision = "deny"',
          'priority = 950',
          '',
        ].join('\n'),
      }
    case 'full-access':
      return {
        approvalMode: 'yolo',
        policyToml: [
          '[[rule]]',
          `toolName = ${disabledArray}`,
          'decision = "deny"',
          'priority = 950',
          '',
          '[[rule]]',
          'toolName = "*"',
          'mcpName = "*"',
          'decision = "deny"',
          'priority = 950',
          '',
        ].join('\n'),
      }
  }
}

export function mapGeminiModels(
  rawModels: unknown,
  currentModelId?: unknown,
): { models: ExternalModelEntry[]; defaultModelId?: string } {
  const models: ExternalModelEntry[] = []
  const seen = new Set<string>()
  if (Array.isArray(rawModels)) {
    for (const raw of rawModels) {
      if (!isRecord(raw)) {
        continue
      }
      const entry = raw as AcpModelInfo
      const modelId = nonEmptyString(entry.modelId) ?? nonEmptyString(entry.id)
      if (!modelId || seen.has(modelId)) {
        continue
      }
      seen.add(modelId)
      const displayName =
        nonEmptyString(entry.displayName) ?? nonEmptyString(entry.name) ?? modelId
      const mapped: ExternalModelEntry = {
        modelId,
        displayName,
      }
      const contextWindow = entry.contextLimits?.inputTokens
      if (typeof contextWindow === 'number' && Number.isFinite(contextWindow) && contextWindow > 0) {
        mapped.contextWindow = Math.trunc(contextWindow)
      }
      models.push(mapped)
    }
  }

  let defaultModelId = nonEmptyString(currentModelId)
  if (defaultModelId && models.length > 0 && !seen.has(defaultModelId)) {
    defaultModelId = models[0].modelId
  }
  if (!defaultModelId && models.length > 0) {
    defaultModelId = models[0].modelId
  }
  return { models, defaultModelId }
}

const AUTH_ERROR_PATTERN =
  /\b(401|unauthorized|unauthenticated|auth(?:entication)?\s+(?:required|failed)|not\s+logged\s+in|sign\s+in|missing\s+(?:or\s+not\s+configured\s+)?(?:gemini\s+)?api\s+key|api\s+key\s+is\s+missing|invalid\s+api\s+key|token\s+expired|oauth|please\s+set\s+an\s+auth\s+method)\b/i

const OFFLINE_ERROR_PATTERN =
  /\b(econnrefused|enotfound|etimedout|enetunreach|eai_again|network\s+error|dns|offline|failed\s+to\s+connect|connection\s+refused|could\s+not\s+resolve|fetch\s+failed)\b/i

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

export function mapGeminiErrorToDriverError(error: unknown): ExternalAgentDriverError {
  if (error instanceof ExternalAgentDriverError) {
    return error
  }
  const message = error instanceof Error ? error.message : String(error)
  if (AUTH_ERROR_PATTERN.test(message)) {
    return new ExternalAgentDriverError('auth_required', message)
  }
  return new ExternalAgentDriverError('process_failed', message)
}

export function detectEnvAuthType(env?: NodeJS.ProcessEnv): string | undefined {
  const source = env ?? process.env
  if (source.GOOGLE_GENAI_USE_GCA === 'true') {
    return 'oauth-personal'
  }
  if (source.GOOGLE_GENAI_USE_VERTEXAI === 'true') {
    return 'vertex-ai'
  }
  if (nonEmptyString(source.GOOGLE_GEMINI_BASE_URL)) {
    return 'gateway'
  }
  if (nonEmptyString(source.GEMINI_API_KEY)) {
    return 'gemini-api-key'
  }
  return undefined
}

export function extractToolName(toolCall: AcpToolCallInfo): string {
  const meta = isRecord(toolCall._meta) ? toolCall._meta : null
  const geminiMeta = meta && isRecord(meta['gemini-cli']) ? meta['gemini-cli'] : null
  const mcpMeta = geminiMeta && isRecord(geminiMeta.mcp) ? geminiMeta.mcp : null
  const mcpToolName = nonEmptyString(mcpMeta?.tool_name)
  if (mcpToolName) {
    const serverName = nonEmptyString(mcpMeta?.server_name)
    return serverName ? `mcp:${serverName}:${mcpToolName}` : `mcp:${mcpToolName}`
  }

  const callId = nonEmptyString(toolCall.toolCallId)
  if (callId) {
    const doubleUnderscore = callId.indexOf('__')
    if (doubleUnderscore > 0) {
      const prefix = callId.slice(0, doubleUnderscore).trim()
      if (prefix) {
        return prefix
      }
    }
    for (const known of KNOWN_TOOL_PREFIXES) {
      if (callId === known || callId.startsWith(`${known}_`)) {
        return known
      }
    }
  }

  const kind = nonEmptyString(toolCall.kind)?.toLowerCase()
  switch (kind) {
    case 'execute':
      return 'run_shell_command'
    case 'edit':
      return 'write_file'
    case 'read':
      return 'read_file'
    case 'search':
      return 'grep_search'
    case 'fetch':
      return 'web_fetch'
    case 'delete':
      return 'delete_file'
    case 'move':
      return 'move_file'
    default:
      return nonEmptyString(toolCall.title) ?? 'tool'
  }
}

export function isFileWriteTool(toolName: string, kind?: string): boolean {
  const lowerName = toolName.trim().toLowerCase()
  if (
    lowerName === 'write_file' ||
    lowerName === 'replace' ||
    lowerName === 'edit' ||
    lowerName === 'write'
  ) {
    return true
  }
  const lowerKind = kind?.trim().toLowerCase()
  return lowerKind === 'edit' || lowerKind === 'delete' || lowerKind === 'move'
}

export function extractFileWriteTargetPaths(toolCall: AcpToolCallInfo): string[] {
  const paths: string[] = []
  const seen = new Set<string>()
  const addPath = (raw: unknown) => {
    const candidate = nonEmptyString(raw)
    if (candidate && !seen.has(candidate)) {
      seen.add(candidate)
      paths.push(candidate)
    }
  }

  if (Array.isArray(toolCall.locations)) {
    for (const loc of toolCall.locations) {
      if (isRecord(loc)) {
        addPath(loc.path)
      }
    }
  }

  if (Array.isArray(toolCall.content)) {
    for (const block of toolCall.content) {
      if (isRecord(block) && block.type === 'diff') {
        addPath(block.path)
      }
    }
  }

  if (isRecord(toolCall.rawInput)) {
    addPath(toolCall.rawInput.file_path)
    addPath(toolCall.rawInput.path)
  }

  return paths
}

export function extractToolContentText(content: unknown): string {
  if (typeof content === 'string') {
    return content
  }
  if (!Array.isArray(content)) {
    if (content === null || content === undefined) {
      return ''
    }
    return JSON.stringify(toJsonValue(content))
  }
  const parts: string[] = []
  for (const item of content) {
    if (typeof item === 'string') {
      if (item.length > 0) {
        parts.push(item)
      }
      continue
    }
    if (!isRecord(item)) {
      continue
    }
    if (item.type === 'content' && isRecord(item.content)) {
      if (item.content.type === 'text' && typeof item.content.text === 'string') {
        if (item.content.text.length > 0) {
          parts.push(item.content.text)
        }
        continue
      }
    }
    if (item.type === 'diff') {
      const target = nonEmptyString(item.path) ?? 'file'
      const meta = isRecord(item._meta) ? item._meta : null
      const diffKind = nonEmptyString(meta?.kind) ?? 'modify'
      parts.push(`diff(${diffKind}): ${target}`)
      continue
    }
    if (typeof item.text === 'string' && item.text.length > 0) {
      parts.push(item.text)
      continue
    }
    parts.push(JSON.stringify(toJsonValue(item)))
  }
  return parts.join('\n')
}

export function buildToolInput(
  toolCall: AcpToolCallInfo,
  toolName: string,
  options?: { includeContent?: boolean },
): JsonObject {
  const input: JsonObject = isRecord(toolCall.rawInput) ? toJsonObject(toolCall.rawInput) : {}
  const title = nonEmptyString(toolCall.title)
  const kind = nonEmptyString(toolCall.kind)
  const paths = extractFileWriteTargetPaths(toolCall)

  if (toolName === 'run_shell_command' && input.command === undefined && title) {
    input.command = title
  } else if (title && input.title === undefined) {
    input.title = title
  }
  if (kind && input.kind === undefined) {
    input.kind = kind
  }
  if (paths.length === 1 && input.file_path === undefined && isFileWriteTool(toolName, kind)) {
    input.file_path = paths[0]
  }
  if (paths.length > 0 && input.locations === undefined) {
    input.locations = paths
  }
  if (options?.includeContent !== false) {
    const contentText = extractToolContentText(toolCall.content)
    if (contentText && input.detail === undefined) {
      input.detail = contentText
    }
  }
  return input
}

export interface SelectedPermissionOptions {
  allowOnceOptionId?: string
  rejectOnceOptionId?: string
}

export function selectPermissionOptions(rawOptions: unknown): SelectedPermissionOptions {
  if (!Array.isArray(rawOptions)) {
    return {}
  }
  const options = rawOptions.filter((entry): entry is AcpPermissionOption => isRecord(entry))
  const allowOnce =
    options.find(opt => opt.optionId === 'proceed_once') ??
    options.find(opt => opt.kind === 'allow_once' && nonEmptyString(opt.optionId) !== undefined)
  const rejectOnce =
    options.find(opt => opt.optionId === 'cancel') ??
    options.find(opt => opt.kind === 'reject_once' && nonEmptyString(opt.optionId) !== undefined)
  return {
    allowOnceOptionId: nonEmptyString(allowOnce?.optionId),
    rejectOnceOptionId: nonEmptyString(rejectOnce?.optionId),
  }
}

export type MappedPermissionRequest =
  | {
      kind: 'prompt'
      toolCallId: string
      toolName: string
      toolKind?: string
      targetPaths: string[]
      allowOnceOptionId: string
      rejectOnceOptionId?: string
      call: ApprovalCallData
      reason: string
      summary: string
    }
  | {
      kind: 'decline'
      toolCallId?: string
      rejectOnceOptionId?: string
      reason: string
    }

export function mapPermissionRequest(params: unknown): MappedPermissionRequest {
  if (!isRecord(params)) {
    return {
      kind: 'decline',
      reason: 'Permission request payload is malformed',
    }
  }
  const { allowOnceOptionId, rejectOnceOptionId } = selectPermissionOptions(params.options)
  if (!isRecord(params.toolCall)) {
    return {
      kind: 'decline',
      rejectOnceOptionId,
      reason: 'Permission request is missing toolCall metadata',
    }
  }
  const toolCall = params.toolCall as AcpToolCallInfo
  const toolCallId = nonEmptyString(toolCall.toolCallId)
  if (!toolCallId) {
    return {
      kind: 'decline',
      rejectOnceOptionId,
      reason: 'Permission request is missing toolCallId',
    }
  }
  if (!allowOnceOptionId) {
    return {
      kind: 'decline',
      toolCallId,
      rejectOnceOptionId,
      reason: 'Permission request offers no single-call allow option',
    }
  }

  const title = nonEmptyString(toolCall.title)
  const toolKind = nonEmptyString(toolCall.kind)
  const targetPaths = extractFileWriteTargetPaths(toolCall)
  const contentText = extractToolContentText(toolCall.content)

  if (!title && targetPaths.length === 0 && !contentText) {
    return {
      kind: 'decline',
      toolCallId,
      rejectOnceOptionId,
      reason: 'Permission request is missing identifiable action details',
    }
  }

  const toolName = extractToolName(toolCall)
  const input = buildToolInput(toolCall, toolName)
  const lowerTool = toolName.toLowerCase()

  if (lowerTool === 'run_shell_command' || toolKind === 'execute') {
    const command = nonEmptyString(input.command) ?? title
    if (!command) {
      return {
        kind: 'decline',
        toolCallId,
        rejectOnceOptionId,
        reason: 'Permission request for shell command is missing command text',
      }
    }
    return {
      kind: 'prompt',
      toolCallId,
      toolName,
      toolKind,
      targetPaths,
      allowOnceOptionId,
      rejectOnceOptionId,
      call: { name: toolName, input },
      reason: `Approve shell command: ${command}`,
      summary: `run_shell_command (${command})`,
    }
  }

  if (isFileWriteTool(toolName, toolKind)) {
    const label = targetPaths.length > 0 ? targetPaths.join(', ') : (title ?? toolName)
    return {
      kind: 'prompt',
      toolCallId,
      toolName,
      toolKind,
      targetPaths,
      allowOnceOptionId,
      rejectOnceOptionId,
      call: { name: toolName, input },
      reason: `Approve ${toolName} on ${label}`,
      summary: `${toolName} (${label})`,
    }
  }

  const summaryTarget = title ?? (targetPaths.length > 0 ? targetPaths.join(', ') : toolName)
  return {
    kind: 'prompt',
    toolCallId,
    toolName,
    toolKind,
    targetPaths,
    allowOnceOptionId,
    rejectOnceOptionId,
    call: { name: toolName, input },
    reason: `Approve ${toolName}: ${summaryTarget}`,
    summary: `${toolName} (${summaryTarget})`,
  }
}

export function buildToolStepFacts(params: {
  callId: string
  name: string
  input: JsonObject
  rawContent: unknown
  isError: boolean
  denialReason?: string
}): ExternalStepFact[] {
  const extracted = extractToolContentText(params.rawContent)
  const isDeclined = params.denialReason !== undefined
  const isError = params.isError || isDeclined
  let content = extracted
  if (isDeclined && params.denialReason && !content.includes(params.denialReason)) {
    content = content
      ? `${content} (Denied: ${params.denialReason})`
      : `Tool declined by user: ${params.denialReason}`
  } else if (!content) {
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

function nonNegativeNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : 0
}

export function mapTurnUsage(rawUsage: unknown): ExternalModelUsage | null {
  if (!isRecord(rawUsage)) {
    return null
  }
  const u = rawUsage as AcpPromptUsage
  const promptTokens = nonNegativeNumber(u.inputTokens)
  const completionTokens = nonNegativeNumber(u.outputTokens)
  const totalTokens =
    typeof u.totalTokens === 'number' && Number.isFinite(u.totalTokens) && u.totalTokens > 0
      ? u.totalTokens
      : promptTokens + completionTokens
  if (promptTokens === 0 && completionTokens === 0 && totalTokens === 0) {
    return null
  }
  const cacheReadTokens = nonNegativeNumber(u.cachedReadTokens)
  const cacheWriteTokens = nonNegativeNumber(u.cachedWriteTokens)
  const reasoningTokens = nonNegativeNumber(u.thoughtTokens)
  const usage: ExternalModelUsage = {
    promptTokens,
    completionTokens,
    totalTokens,
  }
  if (cacheReadTokens > 0) {
    usage.cacheReadTokens = cacheReadTokens
  }
  if (cacheWriteTokens > 0) {
    usage.cacheWriteTokens = cacheWriteTokens
  }
  if (reasoningTokens > 0) {
    usage.reasoningTokens = reasoningTokens
  }
  return usage
}

export function formatDenialFeedback(
  denials: readonly { summary: string; reason: string }[],
): string {
  const lines = denials.map(
    entry => `User denied approval for ${entry.summary}. Reason: ${entry.reason}`,
  )
  return lines.join('\n')
}
