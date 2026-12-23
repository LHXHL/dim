export type ExternalAgentErrorCode =
  | 'not_installed'
  | 'auth_required'
  | 'invalid_input'
  | 'unsupported'
  | 'already_running'
  | 'turn_inactive'
  | 'revision_conflict'
  | 'process_failed'
  | 'cleanup_timeout'
  | 'unavailable'

export class ExternalAgentDriverError extends Error {
  readonly code: ExternalAgentErrorCode
  readonly data: { code: ExternalAgentErrorCode; message: string }

  constructor(code: ExternalAgentErrorCode, message: string) {
    super(message)
    this.name = 'ExternalAgentError'
    this.code = code
    this.data = { code, message }
  }
}

export type JsonPrimitive = string | number | boolean | null
export type JsonValue = JsonPrimitive | JsonObject | JsonValue[]
export type JsonObject = { [key: string]: JsonValue }

export interface DescribeRequest {}

export interface DescribeReply {
  driverId: string
  displayName: string
  description: string
  protocolVersion: number
  configDomains?: string[]
  multiRootCwd: boolean
  subagents: boolean
  priorHistory: boolean
}

export interface ProbeRequest {}

export type AvailabilityState =
  | 'ready'
  | 'not_installed'
  | 'auth_required'
  | 'misconfigured'
  | 'offline'

export interface ExternalModelEntry {
  modelId: string
  displayName: string
  reasoningEfforts?: string[]
  contextWindow?: number
}

export interface ProbeReply {
  availability: AvailabilityState
  cliVersion?: string
  detail?: string
  models?: ExternalModelEntry[]
  defaultModelId?: string
}

export type PermissionPreset =
  | 'read-only'
  | 'workspace-write'
  | 'auto-review'
  | 'full-access'

export interface ExecutionContext {
  env: string
  cwd: string
  additionalRoots?: string[]
}

export interface ImageSource {
  fileId?: string
  type: 'base64' | 'url' | 'file'
  mediaType: string
  data?: string
  url?: string
}

export type ContentBlock =
  | { type: 'text'; text: string }
  | {
      type: 'attachment'
      text: string
      fileId: string
      name: string
      mediaType?: string
      bytes: number
    }
  | { type: 'image'; source: ImageSource }

export interface UserInput {
  content: ContentBlock[]
}

export interface EphemeralMcpEndpoint {
  name: string
  url: string
  headers?: Record<string, string>
}

export interface TurnRunRequest {
  sessionId: string
  turnId: string
  input: UserInput
  modelId?: string
  reasoningEffort?: string
  permissionPreset: PermissionPreset
  execution: ExecutionContext
  resumeToken?: string
  priorHistory?: unknown[]
  ephemeralMcpServers?: EphemeralMcpEndpoint[]
}

export type TurnOutcome = 'completed' | 'cancelled'

export interface TurnRunReply {
  outcome: TurnOutcome
  resumeToken?: string
}

export interface SessionCloseRequest {
  sessionId: string
}

export interface SessionCloseReply {}

export interface ConfigListRequest {
  domain: string
  cwd?: string
}

export interface ConfigPatchRequest {
  domain: string
  scope: 'user' | 'project'
  entryId: string
  patch: JsonValue
  expectedRevision?: string
}

export type ProgressKind = 'text' | 'thinking' | 'tool_output'

export interface EmitProgressRequest {
  turnId: string
  kind: ProgressKind
  partId: string
  callId?: string
  delta: string
}

export interface ExternalToolCall {
  id: string
  name: string
  input: JsonObject
}

export interface ExternalToolResult {
  content: string
  structuredContent?: JsonObject
  isError?: boolean
}

export interface ExternalModelUsage {
  promptTokens: number
  completionTokens: number
  totalTokens: number
  cacheReadTokens?: number
  cacheWriteTokens?: number
  reasoningTokens?: number
  cost?: number
  currency?: string
}

export type ExternalStepFact =
  | { kind: 'thinking'; delta: string }
  | { kind: 'text'; delta: string }
  | { kind: 'tool_use_start'; callId: string; name: string }
  | { kind: 'tool_call'; calls: ExternalToolCall[] }
  | { kind: 'tool_completed'; callId: string; result: ExternalToolResult }
  | { kind: 'tool_result'; results: { callId: string; result: ExternalToolResult }[] }
  | { kind: 'model_usage'; usage: ExternalModelUsage }

export interface CommitBatchRequest {
  turnId: string
  events: ExternalStepFact[]
}

export interface ApprovalCallData {
  name: string
  input: JsonObject
}

export interface RequestApprovalRequest {
  turnId: string
  call: ApprovalCallData
  reason: string
  env?: string
}

export interface RequestApprovalReply {
  decision: 'allow' | 'deny'
  reason?: string
}

export interface QuestionOption {
  label: string
  description?: string
}

export interface QuestionItem {
  id?: string
  header?: string
  question: string
  options: QuestionOption[]
  multiSelect?: boolean
  allowCustom?: boolean
}

export interface QuestionAnswer {
  questionId: string
  selected: string[]
  custom?: string
}

export interface RequestQuestionRequest {
  turnId: string
  questions: QuestionItem[]
}

export interface RequestQuestionReply {
  answers?: QuestionAnswer[]
  declined?: boolean
}

export interface ExternalTurnSink {
  emitProgress(request: EmitProgressRequest): Promise<Record<string, never>>
  commitBatch(request: CommitBatchRequest): Promise<Record<string, never>>
  requestApproval(request: RequestApprovalRequest): Promise<RequestApprovalReply>
  requestQuestion(request: RequestQuestionRequest): Promise<RequestQuestionReply>
}

export type GeminiApprovalMode = 'default' | 'yolo'

export type AcpPromptBlock =
  | { type: 'text'; text: string }
  | { type: 'image'; mimeType: string; data: string }

export interface AcpModelInfo {
  modelId?: string
  id?: string
  name?: string
  displayName?: string
  description?: string
  contextLimits?: {
    inputTokens?: number
    outputTokens?: number
  }
}

export interface AcpInitializeResponse {
  protocolVersion?: number
  agentInfo?: {
    name?: string
    title?: string
    version?: string
  }
  agentCapabilities?: {
    loadSession?: boolean
  }
}

export interface AcpSessionModelsState {
  availableModels?: AcpModelInfo[]
  currentModelId?: string
}

export interface AcpSessionNewResponse {
  sessionId?: string
  models?: AcpSessionModelsState
}

export interface AcpSessionLoadResponse {
  sessionId?: string
  models?: AcpSessionModelsState
}

export interface AcpPromptUsage {
  inputTokens?: number
  outputTokens?: number
  cachedReadTokens?: number
  cachedWriteTokens?: number
  thoughtTokens?: number
  totalTokens?: number
}

export interface AcpPromptResponse {
  stopReason?: string
  sessionId?: string
  usage?: AcpPromptUsage
  _meta?: Record<string, unknown>
}

export interface AcpPermissionOption {
  optionId?: string
  name?: string
  kind?: string
}

export interface AcpToolLocation {
  path?: string
  line?: number
}

export interface AcpToolCallInfo {
  toolCallId?: string
  status?: string
  title?: string
  kind?: string
  content?: unknown[]
  locations?: AcpToolLocation[]
  rawInput?: Record<string, unknown>
  _meta?: Record<string, unknown>
}
