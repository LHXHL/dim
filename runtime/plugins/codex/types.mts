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

export type CodexAskForApproval = 'untrusted' | 'on-request' | 'never'
export type CodexSandboxMode = 'read-only' | 'workspace-write' | 'danger-full-access'
export type CodexSandboxPolicy =
  | { type: 'readOnly'; networkAccess: boolean }
  | {
      type: 'workspaceWrite'
      writableRoots: string[]
      networkAccess: boolean
      excludeTmpdirEnvVar: boolean
      excludeSlashTmp: boolean
    }
  | { type: 'dangerFullAccess' }

export type CodexUserInput =
  | { type: 'text'; text: string; text_elements: [] }
  | { type: 'image'; url: string }

export interface CodexReasoningEffortOption {
  reasoningEffort: string
  description?: string
}

export interface CodexModel {
  id: string
  model?: string
  displayName?: string
  hidden?: boolean
  isDefault?: boolean
  contextWindow?: number | null
  supportedReasoningEfforts?: CodexReasoningEffortOption[]
}

export interface CodexTokenUsageBreakdown {
  totalTokens: number
  inputTokens: number
  cachedInputTokens?: number
  cacheWriteInputTokens?: number
  outputTokens: number
  reasoningOutputTokens?: number
}

export interface CodexUserInputOption {
  label: string
  description?: string
}

export interface CodexUserInputQuestion {
  id: string
  header?: string
  question: string
  isOther?: boolean
  isSecret?: boolean
  options?: CodexUserInputOption[] | null
}

export interface CodexThreadItemBase {
  type: string
  id?: string
  [key: string]: unknown
}
