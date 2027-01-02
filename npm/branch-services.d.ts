// Generated from the service declarations; do not edit.

/** Base64-encoded binary payload (standard RFC 4648 alphabet). */
export type Base64String = string;

/** What a method's `Err(e)` throws: named after `e`'s type, `code` its variant, `message` its `Display`, `data` its serde value. */
export interface RustError<Name extends string = string, Code extends string = string, Data = unknown> extends Error {
  readonly name: Name
  readonly code: Code
  readonly data: Data
}

export type LoopOperationError =
  | { code: "closed"; message: string }
  | { code: "reloading"; message: string }
  | { code: "commit"; message: string }

export type LoopPhase = "idle" | "running" | "stopping"

export type LoopSnapshot = {
  phase: LoopPhase
  turnId?: string | null
}

export interface AgentLoop {
  /** @throws {LoopOperationErrorThrown} */
  compact(): Promise<number | bigint>
  /** @throws {LoopOperationErrorThrown} */
  stopTurn(turnId: string, reason: string): Promise<number | bigint | null>
  state(): Promise<LoopSnapshot>
  observe(listener: (arg0: LoopSnapshot) => void | Promise<void>, cancelled: () => Promise<void>): Promise<void>
}

export type SessionPresenceRequest = {
  sessionId: string
}

export type ClientChannel = "tui" | "cli" | "web" | "acp" | "remote" | "desktop" | "unknown"

export type ClientPresence = {
  channel: ClientChannel
  label?: string | null
}

export type SessionPresencesReply = {
  presences: ClientPresence[]
}

export interface Connection {
  presences(request: SessionPresenceRequest): Promise<SessionPresencesReply>
}

export type ImageSourceType = "base64" | "url" | "file"

export type ImageSource = {
  fileId?: string | null
  type: ImageSourceType
  mediaType: string
  data?: string | null
  url?: string | null
}

export type ContentBlock =
  | { type: "text"; text: string }
  | { type: "attachment"; text: string; fileId: string; name: string; mediaType?: string | null; bytes: number | bigint }
  | { type: "image"; source: ImageSource }

export type UserInput = {
  content: ContentBlock[]
}

export type InputBlock = { type: "raw"; text: string; key?: string | null; retire?: boolean }

export type InputMode = "queue" | "steer" | "append"

export type InputHandover = {
  turn_id: string
  request_id: string
}

export type InputReference = { kind: "session"; sessionId: string }

export type InputMessageData = {
  submission_id?: string | null
  user?: UserInput | null
  blocks?: InputBlock[]
  mode?: InputMode | null
  web_search?: boolean
  handover?: InputHandover | null
  references?: InputReference[]
}

export type InputWithdrawData = {
  input_id: string
  reason?: string | null
  steer?: InputMessageData | null
}

export type Withdrawal = { status: "deleted"; sequence: number | bigint } | { status: "notHeld" }

export type ThreadRefWarningCode =
  | "closed"
  | "deleted"
  | "self"
  | "internal"
  | "automation"
  | "acp"
  | "cross_workspace"
  | "running"
  | "truncated"
  | "over_limit"

export type SubmitWarning = {
  check: string
  message: string
  code?: ThreadRefWarningCode | null
}

export type WithdrawalOutcome = {
  replacement?: import('./plugin.js').BranchEvent | null
  warnings?: SubmitWarning[]
} & Withdrawal

export type InputUpdateRequest = {
  inputId: string
  user: UserInput
  references?: InputReference[]
}

export type InputUpdate =
  | { status: "updated"; inputId: string; sequence: number | bigint }
  | { status: "notHeld" }

export type InputUpdateOutcome = {
  warnings?: SubmitWarning[]
} & InputUpdate

export type PendingRequest = {
  inputId: string
  publishedCutoff?: number | bigint | null
}

export type PendingReply = {
  pending: boolean
}

export interface InputQueue {
  /** @throws {AgentErrorThrown} */
  withdraw(command: InputWithdrawData): Promise<WithdrawalOutcome>
  /** @throws {AgentErrorThrown} */
  update(request: InputUpdateRequest): Promise<InputUpdateOutcome>
  /** @throws {AgentErrorThrown} */
  pending(request: PendingRequest): Promise<PendingReply>
}

export type SubmitEntry = "submit" | "branch" | "steer"

export type SubmitCheckRequest = {
  entry: SubmitEntry
  branchId: string
  user?: UserInput | null
  mode: InputMode
  references?: InputReference[]
}

export type SubmitCheckReply =
  | { kind: "proceed"; blocks: string[]; warnings: string[] }
  | { kind: "block"; message: string }

export type SubmitCheckRegistrationError =
  | { code: "duplicate"; name: string }
  | { code: "invalid"; message: string }
  | { code: "closed"; message: string }

export type SubmitCheckAnswer = {
  user?: UserInput | null
  warnings: SubmitWarning[]
  references?: InputReference[]
}

export type SubmitCheckError =
  | { code: "blocked"; message: string }
  | { code: "interrupted"; message: string }
  | { code: "closed"; message: string }

export interface SubmitChecks {
  /** @throws {SubmitCheckRegistrationErrorThrown} */
  register(name: string, check: (arg0: SubmitCheckRequest, arg1: () => Promise<void>) => SubmitCheckReply | Promise<SubmitCheckReply>): Promise<void>
  /** @throws {SubmitCheckErrorThrown} */
  check(request: SubmitCheckRequest, cancelled: () => Promise<void>): Promise<SubmitCheckAnswer>
}

export type PromptSuggestionConfig = {
  enabled: boolean
  maxChars: number
  maxUnused?: number
}

export type PromptSuggestionSettingsError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

export interface PromptSuggestionSettings {
  /** @throws {PromptSuggestionSettingsErrorThrown} */
  read(cancelled: () => Promise<void>): Promise<PromptSuggestionConfig>
}

export type WaitCallRequest = {
  taskId?: string | null
  timeoutMs: number | bigint
}

export type WaitResult =
  | { reason: "notification"; taskIds: string[]; waitedMs: number | bigint }
  | { reason: "user_steer"; waitedMs: number | bigint }
  | { reason: "already_notified"; taskIds: string[]; waitedMs: number | bigint }
  | { reason: "timeout"; waitedMs: number | bigint }
  | { reason: "interrupted"; waitedMs: number | bigint }

export interface Wait {
  /** @throws {WaitCallErrorThrown} */
  wait(request: WaitCallRequest): Promise<WaitResult>
}

export type BaselineSource = "provider_baseline" | "full_estimate"

export type ContextUsage = {
  through: number | bigint
  contextWindow: number
  outputTokens: number
  thresholdTokens: number
  estimatedInputTokens: number
  baselineSource: BaselineSource
}

export type ContextUsageError =
  | { code: "not_configured"; message: string }
  | { code: "not_ready"; message: string }
  | { code: "model"; message: string }
  | { code: "read"; message: string }
  | { code: "closed"; message: string }
  | { code: "reloading"; message: string }

export interface ContextPreparation {
  /** @throws {ContextUsageErrorThrown} */
  usage(): Promise<ContextUsage>
}

export type Os = "darwin" | "linux" | "win32"

export type EnvironmentManifest = {
  target: string
  os: Os
  arch: string
  home: string
  roots: string[]
  services: string[]
}

export interface EnvManifestService {
  describe(): Promise<EnvironmentManifest>
}

export type SessionEnvEntry = {
  cwd: string
}

export type SessionEnvironmentsState = {
  envs: Record<string, SessionEnvEntry>
  defaultEnv: string
  onDemandEnvs?: string[]
  version: number | bigint
  invalid?: string | null
}

export type SessionEnvironmentsConfig = {
  envs: Record<string, SessionEnvEntry>
  defaultEnv: string
}

export type SessionEnvError =
  | { code: "not_allowed"; target: string }
  | { code: "offline"; target: string }
  | { code: "last_environment" }
  | { code: "invalid"; message: string }

export interface SessionEnvironments {
  get(): Promise<SessionEnvironmentsState>
  /** @throws {SessionEnvErrorThrown} */
  set(config: SessionEnvironmentsConfig): Promise<SessionEnvironmentsState>
}

export type PutSessionFile = {
  sessionId: string
  name: string
  content: Base64String
}

export type StoredSessionFile = {
  fileId: string
  path: string
  bytes: number | bigint
}

export type SessionFileFailure =
  | { code: "not_found"; message: string }
  | { code: "invalid"; message: string }
  | { code: "too_large"; message: string }
  | { code: "node_unavailable"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "storage"; message: string }

export type ImportSessionFile = {
  sessionId: string
  name: string
  source: string
}

export type SessionFileRef = {
  sessionId: string
  fileId: string
}

export type ReadSessionFile = {
  sessionId: string
  fileId: string
  offset: number | bigint
}

export type SessionFilePage = {
  data: string
  eof: boolean
}

export type SessionFilePath = {
  sessionId: string
  path: string
}

export type SessionFileRegistered = Record<string, never>

export type SessionFileOwns = {
  owned: boolean
}

export type SessionFileSession = {
  sessionId: string
}

export type SessionFilePaths = {
  paths: string[]
}

export interface SessionFiles {
  /** @throws {SessionFileFailureThrown} */
  put(request: PutSessionFile): Promise<StoredSessionFile>
  /** @throws {SessionFileFailureThrown} */
  import(request: ImportSessionFile): Promise<StoredSessionFile>
  /** @throws {SessionFileFailureThrown} */
  size(request: SessionFileRef): Promise<number | bigint>
  /** @throws {SessionFileFailureThrown} */
  read(request: ReadSessionFile): Promise<SessionFilePage>
  /** @throws {SessionFileFailureThrown} */
  register(request: SessionFilePath): Promise<SessionFileRegistered>
  /** @throws {SessionFileFailureThrown} */
  owns(request: SessionFilePath): Promise<SessionFileOwns>
  /** @throws {SessionFileFailureThrown} */
  ownedPaths(request: SessionFileSession): Promise<SessionFilePaths>
}

export type WithLock = {
  name: string
}

export type WithLockChange = {
  text?: string | null
  value: import('./plugin.js').BridgeJsonValue
}

export type PluginFileError =
  | { code: "closed" }
  | { code: "cancelled" }
  | { code: "invalid_path" }
  | { code: "invalid_data" }
  | { code: "raw_file_not_versioned_text"; message: string }
  | { code: "versioned_text_not_raw"; message: string }
  | { code: "rejected"; message: { reason: string; message: string } }
  | { code: "unsynced"; message: string }
  | { code: "io"; message: string }

export type Read = {
  name: string
  offset: number | bigint
  length: number | bigint
}

export type Bytes = Base64String

export type ReadReply = {
  data?: Bytes | null
  size: number | bigint
  eof: boolean
}

export type NameRequest = {
  name: string
}

export type WriteRequestBytes = {
  name: string
  bytes: Bytes
}

export type ListRequest = {
  prefix: string
}

export type EntryKind = "file" | "directory" | "other"

export type PluginFileEntry = {
  name: string
  kind: EntryKind
}

export interface PluginFiles {
  /** @throws {PluginFileErrorThrown} */
  withLock(request: WithLock, change: (arg0: string | null) => WithLockChange | null | Promise<WithLockChange | null>): Promise<import('./plugin.js').BridgeJsonValue>
  /** @throws {PluginFileErrorThrown} */
  read(request: Read): Promise<ReadReply>
  /** @throws {PluginFileErrorThrown} */
  readBytes(request: NameRequest): Promise<Bytes | null>
  /** @throws {PluginFileErrorThrown} */
  replaceBytes(request: WriteRequestBytes): Promise<void>
  /** @throws {PluginFileErrorThrown} */
  write(request: NameRequest, source: () => Bytes | null | Promise<Bytes | null>): Promise<void>
  /** @throws {PluginFileErrorThrown} */
  createDirectory(request: NameRequest): Promise<string>
  /** @throws {PluginFileErrorThrown} */
  list(request: ListRequest): Promise<PluginFileEntry[]>
  /** @throws {PluginFileErrorThrown} */
  remove(request: NameRequest): Promise<void>
}

export type ReadRecords = {
  store: string
  after?: string | null
  at?: string | null
  limit: number
}

export type PluginRecord = {
  key: string
  revision: string
  body: string
}

export type RecordPage = {
  revision: string
  records: PluginRecord[]
  next?: string | null
  shared: boolean
}

export type RecordError =
  | { code: "invalid" }
  | { code: "conflict" }
  | { code: "corrupt" }
  | { code: "closed" }
  | { code: "busy" }
  | { code: "cancelled" }
  | { code: "storage"; message: string }
  | { code: "commit_unknown"; message: string }

export type RecordChange =
  | { op: "insert"; key: string; body: string }
  | { op: "replace"; key: string; body: string }
  | { op: "delete"; key: string }

export type CommitRecords = {
  store: string
  base: string
  changes: RecordChange[]
}

export type RecordsCommitted = {
  revision: string
}

export interface PluginRecords {
  /** @throws {RecordErrorThrown} */
  read(request: ReadRecords): Promise<RecordPage>
  /** @throws {RecordErrorThrown} */
  commit(request: CommitRecords): Promise<RecordsCommitted>
}

export type ReadRequest = {
  path: string
  offset?: number | bigint | null
  length?: number | bigint | null
}

export type ReadReply2 = {
  data?: Bytes | null
  size: number | bigint
  eof: boolean
}

export type FileError =
  | { code: "invalid"; message: string }
  | { code: "missing_parent"; message: string }
  | { code: "too_large"; message: string }
  | { code: "rejected"; reason: string; message: string }
  | { code: "io"; message: string }
  | { code: "unsynced"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "closed"; message: string }

export type RootPathReply = {
  path: string
}

export type PathRequest = {
  path: string
}

export type StatKind = "file" | "directory" | "other" | "missing"

export type Stat = {
  kind: StatKind
  size: number | bigint
}

export type Permissions = "preserve" | "private" | "privateReadOnly"

export type WriteRequest = {
  path: string
  permissions?: Permissions
}

export type Written = {
  size: number | bigint
}

export type ImportRequest = {
  path: string
  source: string
  maxBytes: number | bigint
  permissions?: Permissions
}

export type UpdateRequest = {
  path: string
}

export type Updated = {
  applied: boolean
}

export type Entry = {
  name: import('./plugin.js').FsEntryName
  kind: EntryKind
}

export type Listing = {
  entries: Entry[]
}

export type RemoveTarget = { path: string } | { parent: string; name: import('./plugin.js').FsEntryName }

export type DirectoryIdentity = {
  device: number | bigint
  inode: number | bigint
}

export type WorkspaceResolveRootInput = {
  root: string
  subtree: string
  identity?: DirectoryIdentity | null
}

export type WorkspaceBoundary = {
  workspace: string
  home: string
  writeRoots?: string[]
  readOnlyRoots?: string[]
}

export type WorkspaceResolveRequest = {
  path: string
  cwd: string
  workspace: string
  roots?: WorkspaceResolveRootInput[]
  recognize?: boolean
  boundary?: WorkspaceBoundary | null
}

export type WorkspaceResolveRootReply = {
  root: string
  contains: boolean
  valid: boolean
}

export type WorktreeCandidate = {
  repository: string
  root: string
  subtree: string
  rootIdentity?: DirectoryIdentity | null
}

export type WorkspaceResolveReply = {
  path: string
  workspace: boolean
  system: boolean
  roots?: WorkspaceResolveRootReply[]
  worktree?: WorktreeCandidate | null
  discoveryError?: string | null
}

export type WorkspaceToolRequest = {
  cwd: string
  input: import('./plugin.js').BridgeJsonObject
  boundary?: WorkspaceBoundary | null
}

export type EncodingSource = "bom" | "user" | "utf8Policy"

export type Bom = "none" | "utf8" | "utf16Le" | "utf16Be"

export type Eol = "none" | "lf" | "crlf" | "mixed"

export type TextFileBinding = {
  rawRevision: number[]
  encoding: { kind: "utf8" } | { kind: "utf16Le" } | { kind: "utf16Be" } | { kind: "legacy"; name: string }
  encodingSource: EncodingSource
  bom: Bom
  eol: Eol
}

export type WorkspaceReadReply = {
  result: import('./plugin.js').ToolResult
  path: string
  binding?: TextFileBinding | null
}

export type WriteBindingInput =
  | { state: "none" }
  | { state: "compacted" }
  | { state: "text"; binding: TextFileBinding }

export type WorkspaceWriteRequest = {
  cwd: string
  input: import('./plugin.js').BridgeJsonObject
  binding?: WriteBindingInput | null
  boundary?: WorkspaceBoundary | null
}

export type WorkspaceWriteReply = {
  result: import('./plugin.js').ToolResult
  path: string
  binding?: TextFileBinding | null
}

export type WorkspaceEditRequest = {
  cwd: string
  input: import('./plugin.js').BridgeJsonObject
  binding?: TextFileBinding | null
  boundary?: WorkspaceBoundary | null
}

export type MentionsRequest = {
  cwd: string
  query: string
  limit?: number | bigint | null
}

export type MentionCandidate = {
  relativePath: string
  absolutePath: string
  dir: boolean
}

export type MentionsReply = {
  candidates: MentionCandidate[]
}

export type StageSessionFileRequest = {
  sessionId: string
  key: string
  name: string
  readOnly?: boolean
}

export type StageSessionFileReply = {
  path: string
  bytes: number | bigint
}

export interface FileStorage {
  /** @throws {FileErrorThrown} */
  read(request: ReadRequest): Promise<ReadReply2>
  /** @throws {FileErrorThrown} */
  rootPath(request: import('./plugin.js').RootRef): Promise<RootPathReply>
  /** @throws {FileErrorThrown} */
  stat(request: PathRequest): Promise<Stat>
  /** @throws {FileErrorThrown} */
  write(request: WriteRequest, source: () => Bytes | null | Promise<Bytes | null>): Promise<Written>
  /** @throws {FileErrorThrown} */
  import(request: ImportRequest): Promise<Written>
  /** @throws {FileErrorThrown} */
  update(request: UpdateRequest, change: (arg0: Bytes | null) => Bytes | null | Promise<Bytes | null>): Promise<Updated>
  /** @throws {FileErrorThrown} */
  createDirectory(request: PathRequest): Promise<void>
  /** @throws {FileErrorThrown} */
  list(request: PathRequest): Promise<Listing>
  /** @throws {FileErrorThrown} */
  remove(request: RemoveTarget): Promise<void>
  /** @throws {FileErrorThrown} */
  resolve(request: WorkspaceResolveRequest): Promise<WorkspaceResolveReply>
  /** @throws {FileErrorThrown} */
  workspaceRead(request: WorkspaceToolRequest): Promise<WorkspaceReadReply>
  /** @throws {FileErrorThrown} */
  workspaceWrite(request: WorkspaceWriteRequest): Promise<WorkspaceWriteReply>
  /** @throws {FileErrorThrown} */
  edit(request: WorkspaceEditRequest): Promise<WorkspaceWriteReply>
  /** @throws {FileErrorThrown} */
  glob(request: WorkspaceToolRequest): Promise<import('./plugin.js').ToolResult>
  /** @throws {FileErrorThrown} */
  grep(request: WorkspaceToolRequest): Promise<import('./plugin.js').ToolResult>
  /** @throws {FileErrorThrown} */
  mentions(request: MentionsRequest): Promise<MentionsReply>
  /** @throws {FileErrorThrown} */
  stageSessionFile(request: StageSessionFileRequest, source: () => Bytes | null | Promise<Bytes | null>): Promise<StageSessionFileReply>
}

export type ReadHookSourcesRequest = {
  cwd?: string | null
}

export type HookSourcesSnapshot = {
  sources: import('./plugin.js').HookSourceSnapshot[]
}

export type HookSourcesError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

export interface HookSources {
  /** @throws {HookSourcesErrorThrown} */
  read(request: ReadHookSourcesRequest, cancelled: () => Promise<void>): Promise<HookSourcesSnapshot>
}

export type CredentialVariablesReply = {
  variables: string[]
}

export interface CredentialVariables {
  variables(): Promise<CredentialVariablesReply>
}

export type ToolExecutionContext = {
  turnId: string
  requestId: string
  branchId: string
  envCwd?: string | null
}

export type SchemaType = "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"

export type JsonSchema = {
  type?: SchemaType | null
  properties?: Record<string, JsonSchema> | null
  items?: JsonSchema | null
  required?: string[] | null
  enum?: import('./plugin.js').BridgeJsonValue[] | null
  description?: string | null
} & import('./plugin.js').BridgeJsonObject

export type ToolSource = "static" | "builtin" | "extension" | "dynamic"

export type ToolMetadata = {
  version?: string | null
  author?: string | null
  docsUrl?: string | null
  sourcePluginId?: string | null
  mcpServerId?: string | null
  mcpOriginalToolName?: string | null
} & import('./plugin.js').BridgeJsonObject

export type ToolFilePathSelector = "path" | "affectedPaths"

export type ToolPreExecutePaths = {
  selector: ToolFilePathSelector
}

export type ToolFileChangeDeclaration = {
  preExecutePaths?: ToolPreExecutePaths | null
  postExecutePaths?: ToolFilePathSelector | null
}

export type ToolDefinition = {
  name: string
  description: string
  inputSchema: JsonSchema
  source: ToolSource
  risk?: string | null
  metadata?: ToolMetadata | null
  fileChanges?: ToolFileChangeDeclaration | null
}

export type ToolConcurrency = "concurrent" | "exclusive"

export interface ToolHost {
  /** @throws {HostErrorThrown} */
  execute(call: { id: string; name: string; input: { [key: string]: unknown } }, caller: ToolExecutionContext, cancelled: () => Promise<void>): Promise<import('./plugin.js').ToolResult>
  declarations(): Promise<ToolDefinition[]>
  /** @throws {HostErrorThrown} */
  resolveWrite(call: { id: string; name: string; input: { [key: string]: unknown } }, cancelled: () => Promise<void>): Promise<{ id: string; name: string; input: { [key: string]: unknown } }>
  ordering(call: { id: string; name: string; input: { [key: string]: unknown } }): Promise<ToolConcurrency>
}

export type ProcessActivityError =
  | { code: "paused"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "work_failed"; message: string; causeCode?: string | null; causeData?: import('./plugin.js').BridgeJsonValue | null }

export type ShutdownRequest = {
  force?: boolean
}

export type ShutdownReply = {
  success: boolean
}

export type ShutdownError = { code: "conflict"; message: string }

export type ProcessFault = {
  code: string
  message: string
}

export interface ProcessActivity {
  activated(): Promise<boolean>
  closing(): Promise<void>
  /** @throws {ProcessActivityErrorThrown} */
  keep(work: () => import('./plugin.js').BridgeJsonValue | Promise<import('./plugin.js').BridgeJsonValue>): Promise<import('./plugin.js').BridgeJsonValue>
  holds(): Promise<number | bigint>
  /** @throws {ShutdownErrorThrown} */
  shutdown(request: ShutdownRequest): Promise<ShutdownReply>
  fault(fault: ProcessFault): Promise<void>
}

export type SessionRef = {
  sessionId: string
  branchId: string
}

export type PermissionState = {
  version: number | bigint
  policy: import('./plugin.js').PermissionPolicy
}

export type SessionsError =
  | { code: "rejected"; message: string }
  | { code: "no_session"; message: string }
  | { code: "session_closing"; message: string }
  | { code: "session_reloading"; message: string }
  | { code: "session_unavailable"; message: string; reason: string }
  | { code: "no_line"; message: string; line: string }
  | { code: "no_service"; message: string; service: string }
  | { code: "not_data_face"; message: string; service: string }
  | { code: "method_not_routable"; message: string; service: string; method: string }
  | { code: "wrong_scope"; message: string; service: string; group: string }
  | { code: "routed"; name: string; owner_code?: string | null; message: string; data?: import('./plugin.js').BridgeJsonValue | null; retryable: boolean }
  | { code: "agent_unknown"; message: string }
  | { code: "session_closed"; message: string }
  | { code: "branch_missing"; message: string }
  | { code: "branch_ended"; message: string }
  | { code: "reloading"; message: string }
  | { code: "future_sequence"; message: string }
  | { code: "ambiguous"; message: string }
  | { code: "publication_unknown"; message: string }
  | { code: "failed"; message: string }

export interface SessionPermissions {
  /** @throws {SessionsErrorThrown} */
  permission(request: SessionRef): Promise<PermissionState>
}

export type ModelId = {
  providerId: string
  modelId: string
}

export type LaunchOrigin = "automation"

export type CreateWorktree = {
  base?: string | null
  branch?: string | null
}

export type LaunchRequest = {
  launchId?: string | null
  agent?: string | null
  cwd: string
  model?: ModelId | null
  reasoningEffort?: string
  policy?: Partial<import('./plugin.js').PermissionPolicy> | null
  starter?: SessionRef | null
  origin?: LaunchOrigin | null
  title?: string | null
  tools?: string[] | null
  skills?: string[] | null
  worktree?: CreateWorktree | null
}

export type CreatedWorktreeReply = {
  taskId: string
  root: string
  cwd: string
  repository: string
  sourceCwd?: string | null
  base: string
  branch: string
}

export type LaunchReply = {
  sessionId: string
  policy: import('./plugin.js').PermissionPolicy
  worktree?: CreatedWorktreeReply | null
}

export type LaunchModelRequest = {
  cwd: string
  agent?: string | null
  model?: ModelId | null
  reasoningEffort?: string
}

export type SessionRequest = {
  sessionId: string
}

export type ExistsReply = {
  exists: boolean
}

export type Empty = Record<string, never>

export type DefaultBranchReply = {
  defaultBranchId: string
}

export type HistoryRequest = {
  sessionId: string
  branchId: string
  after?: number | bigint | null
  through?: number | bigint | null
  atLeast?: number | bigint | null
  limit?: number | bigint | null
}

export type HistoryPage = {
  through: number | bigint
  events: import('./plugin.js').BranchEvent[]
}

export type CallRequest = {
  sessionId: string
  lineId?: string | null
  service: string
  method: string
  args?: import('./plugin.js').BridgeJsonValue[]
}

export interface Sessions {
  /** @throws {SessionsErrorThrown} */
  launch(request: LaunchRequest): Promise<LaunchReply>
  /** @throws {SessionsErrorThrown} */
  validateLaunchModel(request: LaunchModelRequest): Promise<void>
  /** @throws {SessionsErrorThrown} */
  exists(request: SessionRequest): Promise<ExistsReply>
  /** @throws {SessionsErrorThrown} */
  delete(request: SessionRequest): Promise<Empty>
  /** @throws {SessionsErrorThrown} */
  permissionDefaults(request: Empty): Promise<import('./plugin.js').PermissionPolicy>
  /** @throws {SessionsErrorThrown} */
  defaultBranchId(request: SessionRequest): Promise<DefaultBranchReply>
  /** @throws {SessionsErrorThrown} */
  history(request: HistoryRequest): Promise<HistoryPage>
}

export type OutputLimits = {
  stdout: number | bigint
  stderr: number | bigint
}

export type SystemServices = "none" | "onDeviceRecognition"

export type ConfinedRequest = {
  program: string
  args: string[]
  read: string[]
  write: string[]
  env?: Record<string, string>
  timeoutMs: number | bigint
  outputLimit: OutputLimits
  services: SystemServices
}

export type ConfinedReply = {
  status?: number | null
  stdout: string
  stderr: string
  confined: boolean
}

export type ConfinedStream = "stdout" | "stderr"

export type HostPlatformError =
  | { invalid: string }
  | { invalid_path: { path: string; reason: string } }
  | "timed_out"
  | { output_limit: { stream: ConfinedStream } }
  | "task_unknown"
  | "task_exists"
  | "task_running"
  | "task_ended"
  | { output_unavailable: string }
  | "cancelled"
  | "closed"
  | { io: string }
  | { isolation_config_invalid: string }
  | { isolation_unavailable: string }
  | { exec_shell_config_invalid: string }
  | { exec_shell_unavailable: string }
  | { exec_shell_cwd_unsupported: string }
  | { cwd_not_found: string }
  | { exec_shell_path_mapping_failed: string }
  | { failed: string }

export type ChildPathRequest = {
  directories: string[]
  base: string
}

export type RemoveOutputDirectoryRequest = {
  path: string
}

export type SpawnWithStdinRequest = {
  command?: string
  program?: string | null
  args?: string[]
  cwd: string
  env: Record<string, string | null>
  removeEnvPrefixes?: string[]
  stdin?: Base64String | null
  timeoutMs: number | bigint
  limits: OutputLimits
}

export type SpawnWithStdinStatus = "exited" | "signaled" | "cancelled" | "timed_out"

export type SpawnWithStdinReply = {
  status: SpawnWithStdinStatus
  exitCode?: number | null
  signal?: string | null
  durationMs: number | bigint
  stdout: string
  stderr: string
  stdoutTruncated: boolean
  stderrTruncated: boolean
}

export type ShellEdition = "bash" | "zsh" | "sh" | "dash" | "ksh" | "git-bash" | "pwsh" | "windows-powershell" | "cmd"

export type ShellSource = "explicit" | "login" | "fallback" | "automatic"

export type OutputEncoding = "utf8" | "unknown"

export type ExecShellRuntime = {
  executable: string
  edition: ShellEdition
  source: ShellSource
  outputEncoding: OutputEncoding
}

export type ShellStatus =
  | { state: "available" } & ExecShellRuntime
  | { state: "unavailable"; code: string; reason: string }

export type SandboxBackend =
  | { state: "available" }
  | { state: "write_only"; reason: string }
  | { state: "unavailable"; reason: string }
  | { state: "failed"; reason: string }

export type SandboxBackendRequest = {
  network?: boolean
}

export type HostInfo = {
  os: Os
  arch: string
  home: string
  timezone?: string | null
  execRoot: string
  platformRoots: string[]
  protectedProductHomes?: string[]
  backend: SandboxBackend
  execShell: ShellStatus
}

export type GrantKind = "file" | "dir"

export type GrantMode = "read" | "write"

export type SandboxGrant = {
  path: string
  kind: GrantKind
  mode: GrantMode
}

export type SpawnConfine = "settings" | "unsandboxed" | "none"

export type SpawnStdin = "null" | "pipe"

export type StdoutSink = "capture" | "pipe"

export type StderrSink = "merge" | { tail: { bytes: number | bigint } }

export type SpawnRequest = {
  taskId: string
  command?: string
  program?: string | null
  args?: string[]
  cwd: string
  workspace: string
  roots: string[]
  grants?: SandboxGrant[]
  outputDir: string
  timeoutMs?: number | bigint | null
  confine?: SpawnConfine
  stdin?: SpawnStdin
  stdout?: StdoutSink
  stderr?: StderrSink
  env?: Record<string, string | null>
  removeEnvPrefixes?: string[]
  tempScope?: string | null
}

export type SpawnReply = {
  taskId: string
  outputPath?: string | null
}

export type WaitRequest = {
  taskId: string
  timeoutMs?: number | bigint | null
}

export type WaitStatus = "running" | "exited" | "signaled" | "timed_out" | "cancelled" | "failed"

export type TaskFailure =
  | { code: "output_write_failed"; message: string }
  | { code: "terminate_failed"; message: string }
  | { code: "job_unavailable"; message: string }
  | { code: "shell_exited" }
  | { code: "shell_reset" }
  | { code: "command_failed" }
  | { code: "unknown_exit" }
  | { code: "owner_unloaded" }

export type WaitReply = {
  status: WaitStatus
  text?: string | null
  exitCode?: number | null
  signal?: string | null
  durationMs: number | bigint
  outputPath?: string | null
  outputBytes: number | bigint
  outputTruncated: boolean
  preview: string
  previewTruncated: boolean
  failure?: TaskFailure | null
  failureNote?: string | null
}

export type TaskRequest = {
  taskId: string
}

export type ShellRequest = {
  taskId: string
  cwd: string
  workspace: string
  roots: string[]
  grants?: SandboxGrant[]
  outputDir: string
  cols: number
  rows: number
  confine?: SpawnConfine
  tempScope?: string | null
}

export type TempScopeRequest = {
  tempScope: string
}

export type ShellCommandStart = {
  taskId: string
  startMarker: string
  endMarker: string
}

export type ShellJobStart = {
  taskId: string
  endMarker: string
  outputPath: string
}

export type ShellWrite = {
  taskId: string
  data: Base64String
  command?: ShellCommandStart | null
  job?: ShellJobStart | null
}

export type ShellResize = {
  taskId: string
  cols: number
  rows: number
}

export type OutputRequest = {
  taskId: string
  cursor?: number | bigint | null
  limit?: number | bigint | null
}

export type OutputPageReply = {
  text: string
  bytes: number | bigint
  totalBytes: number | bigint
  nextCursor?: number | bigint | null
  truncated: boolean
  retainedFrom: number | bigint
  reset?: boolean | null
}

export type OutputFileRequest = {
  path: string
  cursor?: number | bigint | null
  limit?: number | bigint | null
}

export type ReadOutputRequest = {
  taskId: string
  waitMs?: number | bigint | null
  limit?: number | bigint | null
}

export type ReadOutputReply = {
  data: Base64String
  eof: boolean
}

export type StderrTailRequest = {
  taskId: string
  limit?: number | bigint | null
}

export type StderrTailReply = {
  data: string
  truncated: boolean
}

export type OutputPathReply = {
  outputPath: string
}

export type OutputTail = {
  text: string
  totalBytes: number | bigint
  truncated: boolean
}

export interface HostPlatform {
  hasStrictBoundary(): Promise<boolean>
  /** @throws {HostPlatformErrorThrown} */
  spawnConfined(request: ConfinedRequest, cancelled: () => Promise<void>): Promise<ConfinedReply>
  childPath(request: ChildPathRequest): Promise<string | null>
  /** @throws {HostPlatformErrorThrown} */
  removeOutputDirectory(request: RemoveOutputDirectoryRequest): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  spawnWithStdin(request: SpawnWithStdinRequest, cancelled: () => Promise<void>): Promise<SpawnWithStdinReply>
  execShell(): Promise<ShellStatus>
  sandboxBackend(): Promise<SandboxBackend>
  /** @throws {HostPlatformErrorThrown} */
  sandboxBackendFor(request: SandboxBackendRequest, cancelled: () => Promise<void>): Promise<SandboxBackend>
  /** @throws {HostPlatformErrorThrown} */
  execRoot(): Promise<string>
  /** @throws {HostPlatformErrorThrown} */
  info(): Promise<HostInfo>
  /** @throws {HostPlatformErrorThrown} */
  spawn(request: SpawnRequest, cancelled: () => Promise<void>): Promise<SpawnReply>
  /** @throws {HostPlatformErrorThrown} */
  wait(request: WaitRequest, cancelled: () => Promise<void>): Promise<WaitReply>
  /** @throws {HostPlatformErrorThrown} */
  closeStdin(request: TaskRequest): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  kill(request: TaskRequest): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  settle(request: TaskRequest): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  shell(request: ShellRequest): Promise<SpawnReply>
  /** @throws {HostPlatformErrorThrown} */
  releaseTempScope(request: TempScopeRequest): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  write(request: ShellWrite): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  resize(request: ShellResize): Promise<void>
  /** @throws {HostPlatformErrorThrown} */
  output(request: OutputRequest): Promise<OutputPageReply>
  /** @throws {HostPlatformErrorThrown} */
  outputFile(request: OutputFileRequest): Promise<OutputPageReply>
  /** @throws {HostPlatformErrorThrown} */
  readOutput(request: ReadOutputRequest, cancelled: () => Promise<void>): Promise<ReadOutputReply>
  /** @throws {HostPlatformErrorThrown} */
  stderrTail(request: StderrTailRequest): Promise<StderrTailReply>
  /** @throws {HostPlatformErrorThrown} */
  retainOutput(request: TaskRequest): Promise<OutputPathReply>
  /** @throws {HostPlatformErrorThrown} */
  tail(request: TaskRequest): Promise<OutputTail>
  persistentShell(): Promise<ShellStatus>
}

export type Switches = {
  sandbox?: boolean
  network?: boolean
  strict?: boolean
  env?: string[]
}

export type ExecutionSettingsError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

export interface ExecutionSettings {
  /** @throws {ExecutionSettingsErrorThrown} */
  read(cancelled: () => Promise<void>): Promise<Switches>
}

export type ToolchainView = {
  bin: string
  root: string
}

export type ToolchainSourceReply = {
  toolchains: ToolchainView[]
}

export type ToolchainSourceError = { code: "invalid"; message: string } | { code: "failed"; message: string }

export type RegisterToolchainRequest = {
  plugin: string
  bin: string
  root: string
}

export type WithdrawToolchainRequest = {
  plugin: string
}

export interface Toolchains {
  /** @throws {ToolchainSourceErrorThrown} */
  list(request: Empty): Promise<ToolchainSourceReply>
  /** @throws {ToolchainSourceErrorThrown} */
  registerRuntime(request: RegisterToolchainRequest): Promise<void>
  /** @throws {ToolchainSourceErrorThrown} */
  withdrawRuntime(request: WithdrawToolchainRequest): Promise<void>
}

export type ShellChoice = {
  executablePath: string
  name: string
}

export type ExecShellSettings = {
  revision: string
  executablePath?: string | null
  shells: ShellChoice[]
  configError?: string | null
}

export type ExecShellSettingsError =
  | { code: "invalid"; message: string }
  | { code: "conflict" }
  | { code: "unavailable" }
  | { code: "storage"; message: string }

export type UpdateExecShellSettings = {
  expectedRevision: string
  executablePath?: string | null
}

export interface ExecShellSettingsService {
  /** @throws {ExecShellSettingsErrorThrown} */
  read(request: Empty, cancelled: () => Promise<void>): Promise<ExecShellSettings>
  /** @throws {ExecShellSettingsErrorThrown} */
  update(request: UpdateExecShellSettings, cancelled: () => Promise<void>): Promise<ExecShellSettings>
}

export type ReservedMethod = {
  name: string
  mutating: boolean
  notifications?: string[]
}

export type ReservedMethodsRequest = {
  namespace: string
  declarations?: ReservedMethod[]
}

export type ReservedMethodsError = { code: "reserved"; message: string }

export interface ReservedMethods {
  /** @throws {ReservedMethodsErrorThrown} */
  check(request: ReservedMethodsRequest): Promise<void>
}

export type Interruption = "report" | "drain"

export type MethodDecl = {
  name: string
  mutating: boolean
  interruption: Interruption
  progress: boolean
  notifications?: string[]
}

export type MethodCallOrigin = {
  connectionId: string
}

export type ForeignMethodCall = {
  callId: string
  method: string
  params: import('./plugin.js').BridgeJsonValue
  origin?: MethodCallOrigin | null
}

export type DirectReply = "value"

export type ForeignMethodReply =
  | { kind: DirectReply; value?: import('./plugin.js').BridgeJsonValue }
  | { code: string; message: string }

export type MethodRegistrationError =
  | { code: "invalid"; message: string }
  | { code: "reserved"; message: string }
  | { code: "duplicate"; namespace: string; message: string }
  | { code: "closed"; message: string }

export type MethodListed = {
  name: string
  mutating: boolean
}

export interface SessionMethods {
  /** @throws {MethodRegistrationErrorThrown} */
  register(namespace: string, declarations: MethodDecl[], call: (arg0: ForeignMethodCall) => ForeignMethodReply | Promise<ForeignMethodReply>): Promise<void>
  cancelled(callId: string): Promise<boolean>
  progress(callId: string, data: import('./plugin.js').BridgeJsonValue): Promise<void>
  holds(name: string): Promise<boolean>
  listed(): Promise<MethodListed[]>
}

export interface ManagementMethods {
  /** @throws {MethodRegistrationErrorThrown} */
  register(namespace: string, declarations: MethodDecl[], call: (arg0: ForeignMethodCall) => ForeignMethodReply | Promise<ForeignMethodReply>): Promise<void>
  cancelled(callId: string): Promise<boolean>
  progress(callId: string, data: import('./plugin.js').BridgeJsonValue): Promise<void>
  holds(name: string): Promise<boolean>
  listed(): Promise<MethodListed[]>
}

export type ToolProgress = {
  callId: string
  name: string
  arguments: string
}

export type ModelFailureKind =
  | "network"
  | "rate_limited"
  | "server_error"
  | "malformed_response"
  | "auth_rejected"
  | "quota_exhausted"
  | "not_found"
  | "context_too_long"
  | "content_filtered"
  | "invalid_request"
  | "output_limit"
  | "unknown"

export type RetryProgress = {
  attempt: number
  maxAttempts: number
  retryAtMs: number | bigint
  kind: ModelFailureKind
  reason?: string | null
}

export type ModelProgress = {
  turnId?: string | null
  requestId?: string | null
  textPartId?: string | null
  thinkingPartId?: string | null
  thinkingStartedAt?: number | bigint | null
  text: string
  textOffset: number | bigint
  textAfterSequence?: number | bigint | null
  thinking: string
  thinkingOffset: number | bigint
  tools: ToolProgress[]
  retry?: RetryProgress | null
}

export interface ModelProvider {
  progress(): Promise<ModelProgress>
  observe(listener: (arg0: ModelProgress) => void | Promise<void>, cancelled: () => Promise<void>): Promise<void>
}

export type ResolveRequest = {
  explicit?: ModelId | null
  cwd?: string | null
  reasoningEffort?: string | null
}

export type ModelInputLimits = {
  maxImages?: number | null
  maxRequestBytes?: number | null
}

export type ModelCapabilities = {
  inputLimits?: ModelInputLimits | null
  modalities: string[]
  toolCalling: boolean
  streaming: boolean
  structuredOutput: boolean
  vision: boolean
  audio: boolean
  reasoning: boolean
  providerWebSearch?: boolean
  decision?: boolean
  contextWindow: number | bigint
  maxOutputTokens: number | bigint
  providerState?: import('./plugin.js').BridgeJsonObject | null
}

export type ReasoningBudget = {
  min?: number | null
  max?: number | null
  default?: number | null
  unit?: string | null
}

export type ReasoningOff =
  | { kind: "thinking_type"; value: string }
  | { kind: "thinking_budget"; value: number | bigint }
  | { kind: "enable_thinking"; value: boolean }
  | { kind: "chat_template_kwargs"; keys: string[] }

export type ModelReasoning = {
  supported: boolean
  defaultEnabled?: boolean | null
  mode?: string | null
  effort?: string | null
  effortOptions?: string[] | null
  level?: string | null
  levelOptions?: string[] | null
  verbosity?: string | null
  verbosityOptions?: string[] | null
  interleaved?: boolean | null
  summaries?: boolean | null
  visibility?: string | null
  continuation?: string[] | null
  budget?: ReasoningBudget | null
  notes?: string[] | null
  off?: ReasoningOff | null
}

export type ModelServiceTier = {
  supported: boolean
  default?: string | null
  options?: string[]
}

export type ModelCapabilitySnapshot = {
  target: ModelId
  capabilities: ModelCapabilities
  reasoning?: ModelReasoning | null
  serviceTier?: ModelServiceTier | null
}

export type TurnInput = "background" | { operator: number | bigint }

export type ModelProtocol =
  | "openai-chat"
  | "openai-compatible"
  | "openai-responses"
  | "xai"
  | "xai-responses"
  | "anthropic"
  | "gemini"
  | "bedrock"
  | "jev"

export type StartupAuth = "anonymous" | "apiKey" | "bearer"

export type StartupConnectionSource = {
  id: string
  apiFormat: ModelProtocol
  baseUrl: string
  auth: StartupAuth
  headerNames: string[]
}

export type ModelStartup = {
  connection?: StartupConnectionSource | null
  autoCompactWindow?: number | bigint | null
  autoCompactWindowExplicit?: boolean
}

export type RequestMetadata = {
  turnInput?: TurnInput | null
  webSearch?: boolean
  sessionId?: string | null
  runId?: string | null
  traceId?: string | null
  turnId?: string | null
  startup?: ModelStartup | null
  agentId?: string | null
} & import('./plugin.js').BridgeJsonObject

export type ModelSelection = {
  providerId: string
  modelId: string
  capabilitySnapshot?: ModelCapabilitySnapshot | null
  config?: import('./plugin.js').ModelConfig | null
  metadata?: RequestMetadata | null
}

export type ModelPortError =
  | { code: "invalid_request"; message: string }
  | { code: "model_unavailable"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "owner_closed"; message: string }
  | { code: "failed"; message: string }

export type ToolSourceVersion = {
  key: string
  version: string
}

export type ModelConfiguration = {
  providerId: string
  modelId: string
  capabilitySnapshot?: ModelCapabilitySnapshot | null
  tools?: ToolDefinition[] | null
  toolSources?: ToolSourceVersion[]
  config?: import('./plugin.js').ModelConfig | null
  metadata?: RequestMetadata | null
}

export type ClearAction = "clear"

export type ClearPreference = {
  action: ClearAction
}

export type PreferenceUpdate = string | ClearPreference

export type ModelPreferenceUpdate = {
  reasoningEffort?: PreferenceUpdate | null
  serviceTier?: PreferenceUpdate | null
}

export type PreferencesRequest = {
  current: ModelConfiguration
  update: ModelPreferenceUpdate
}

export type SelectableRequest = Record<string, never>

export type ModalityModelSnapshot = {
  target: ModelId
  operations: string[]
  protocol: ModelProtocol
}

export type SelectableReply = {
  models: ModelCapabilitySnapshot[]
  default?: ModelId | null
  modality?: ModalityModelSnapshot[]
}

export type Role = "user" | "assistant" | "tool_result"

export type ContentMetadata =
  | { protocol: "bedrock"; signature?: string | null }
  | { protocol: "bedrock-redacted"; data: string }
  | { protocol: "anthropic"; signature: string }
  | { protocol: "anthropic-redacted"; data: string }
  | { protocol: "gemini"; thoughtSignature: string }
  | { protocol: "xai-responses"; itemId: string; encryptedContent?: string | null }
  | { protocol: "openai-responses"; itemId: string; encryptedContent?: string | null; summaryIndex?: number | null; phase?: string | null }

export type ToolContentBlock = { type: "text"; text: string } | { type: "image"; source: ImageSource }

export type ToolContent = string | ToolContentBlock[]

export type MessagePart =
  | { type: "text"; providerMetadata?: ContentMetadata | null; text: string; startTime?: string | null; endTime?: string | null }
  | { type: "image"; source: ImageSource }
  | { type: "tool_use"; providerMetadata?: ContentMetadata | null; id: string; name: string; input: import('./plugin.js').BridgeJsonObject; startTime?: string | null }
  | { type: "tool_result"; tool_use_id: string; content: ToolContent; structuredContent?: import('./plugin.js').BridgeJsonObject | null; is_error?: boolean | null }
  | { type: "thinking"; providerMetadata?: ContentMetadata | null; thinking: string; startTime?: string | null; endTime?: string | null }

export type MessageContent = string | MessagePart[]

export type ProviderResponseOutput = {
  modelId: string
  endpoint: string
  items: import('./plugin.js').BridgeJsonObject[]
}

export type Message = {
  role: Role
  content: MessageContent
  response_output?: ProviderResponseOutput | null
}

export type CacheControl = { type: "ephemeral" }

export type SystemPromptPart = { type: "text"; text: string; cache_control?: CacheControl | null }

export type SystemPrompt = string | SystemPromptPart[]

export type ModelRequest = {
  providerId: string
  modelId: string
  capabilitySnapshot?: ModelCapabilitySnapshot | null
  messages: Message[]
  tools?: ToolDefinition[] | null
  system?: SystemPrompt | null
  config?: import('./plugin.js').ModelConfig | null
  metadata?: RequestMetadata | null
}

export type InvokeMode = "once" | "dialogue"

export type InvokeRequest = {
  request: ModelRequest
  mode: InvokeMode
}

export type ModelStopReason = "end_turn" | "tool_use" | "stop_sequence" | "max_tokens"

export type InvokeReply = {
  text: string
  stopReason: ModelStopReason
  usage?: import('./plugin.js').ProviderUsage | null
}

export type DecisionOption = {
  id: string
  description: string
}

export type DecisionQuestionSpec = {
  id: string
  instructions: string
  options: DecisionOption[]
}

export type ModelDecisionRequest = {
  providerId: string
  modelId: string
  state: string
  questions: DecisionQuestionSpec[]
  images?: ImageSource[]
}

export type DecisionChoiceAnswer = {
  choice: string
  probabilities?: Record<string, number> | null
}

export type ModelDecisionReply = {
  answers: Record<string, DecisionChoiceAnswer>
  usage?: import('./plugin.js').ProviderUsage | null
}

export type StartupTarget = {
  provider?: string | null
  modelId?: string | null
}

export type ModelPreferences = {
  reasoningEffort?: string | null
  serviceTier?: string | null
}

export type StartupConnectionInput = {
  apiFormat: ModelProtocol
  baseUrl: string
  apiKey?: string | null
  authToken?: string | null
  headers?: Record<string, string>
}

export type AutoWindow = "auto"

export type AutoCompactWindow = AutoWindow | string | number | bigint

export type StartupInput = {
  connection?: StartupConnectionInput | null
  contextWindow?: number | bigint | null
  maxOutputTokens?: number | bigint | null
  autoCompactWindow?: AutoCompactWindow | null
}

export type AdoptStartupRequest = {
  target: StartupTarget
  cwd: string
  preferences?: ModelPreferences
  input?: StartupInput
  current?: ModelConfiguration | null
  selectionScope?: string | null
}

export type AdoptStartupAdopted = {
  sessionId: string
  generation?: string | null
}

export type AutoCompactWindowElevation = {
  requested: AutoCompactWindow
  effectiveTokens: number | bigint
}

export type AdoptStartupReply = {
  model: ModelSelection
  autoCompactWindowElevation?: AutoCompactWindowElevation | null
  adopted: AdoptStartupAdopted
}

export type RetainStartupRequest = {
  sessionId: string
  generation?: string | null
  model: ModelSelection
}

export type MediaRouteRequest = {
  target: ModelId
  operation: string
}

export type RealtimeDeclaration = {
  protocol: string
  path: string
}

export type MediaRouteReply = {
  protocol: ModelProtocol
  model: string
  realtime?: RealtimeDeclaration | null
  credentialOwner: string
}

export type CredentialRequest = {
  target: ModelId
  operation: string
}

export type CredentialReply = {
  generation: string
  protocol?: ModelProtocol | null
  baseUrl?: string | null
  headers?: Record<string, string>
  bearer?: string | null
  apiKey?: string | null
}

export interface ProviderService {
  /** @throws {ModelPortErrorThrown} */
  resolve(request: ResolveRequest): Promise<ModelSelection>
  /** @throws {ModelPortErrorThrown} */
  preferences(request: PreferencesRequest): Promise<ModelSelection>
  /** @throws {ModelPortErrorThrown} */
  selectable(request: SelectableRequest): Promise<SelectableReply>
  /** @throws {ModelPortErrorThrown} */
  invoke(request: InvokeRequest, cancelled: () => Promise<void>): Promise<InvokeReply>
  /** @throws {ModelPortErrorThrown} */
  decide(request: ModelDecisionRequest, cancelled: () => Promise<void>): Promise<ModelDecisionReply>
  /** @throws {ModelPortErrorThrown} */
  adoptStartup(request: AdoptStartupRequest, adopt: (arg0: ModelSelection) => AdoptStartupAdopted | Promise<AdoptStartupAdopted>): Promise<AdoptStartupReply>
  /** @throws {ModelPortErrorThrown} */
  retainStartup(request: RetainStartupRequest): Promise<void>
  /** @throws {ModelPortErrorThrown} */
  mediaRoute(request: MediaRouteRequest): Promise<MediaRouteReply>
  /** @throws {ModelPortErrorThrown} */
  credential(request: CredentialRequest): Promise<CredentialReply>
}

export type CommandMatch = "exact" | "prefix"

export type CommandRuleDecision = "allow" | "deny"

export type CommandRule = {
  command: string
  match: CommandMatch
  decision: CommandRuleDecision
}

export type PermissionRulesReply = {
  rules: CommandRule[]
}

export type PermissionRulesError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

export interface PermissionRules {
  /** @throws {PermissionRulesErrorThrown} */
  rules(cancelled: () => Promise<void>): Promise<PermissionRulesReply>
}

export type ApprovalCallData = {
  name: string
  input: import('./plugin.js').BridgeJsonObject
}

export type DecisionRequest = {
  call: ApprovalCallData
  risk?: string | null
}

export type Decision =
  | { decision: "allow" }
  | { decision: "ask"; reason: string }
  | { decision: "deny"; reason: string }

export type DecisionError = { cancelled: { reason: string } } | "closed"

export type ApprovalSource =
  | { kind: "tool"; turn_id: string; request_id: string; call_id: string }
  | { kind: "turn"; turn_id: string }
  | { kind: "host"; operation_id: string }
  | { kind: "user"; operation_id: string }

export type AdmitDecisionRequest = {
  call: ApprovalCallData
  risk?: string | null
  source: ApprovalSource
}

export type DecisionReply = {
  decision: Decision
  advisorApproval: boolean
}

export type AdviceRequest = {
  source: ApprovalSource
  call: ApprovalCallData
  risk?: string | null
  decision: Decision
}

export type AdviceReply =
  | { advice: "none" }
  | { advice: "allow" }
  | { advice: "ask"; reason: string }
  | { advice: "deny"; reason: string }

export type PermissionUpdateError = { conflict: { current: number | bigint } } | "closed" | { failed: string }

export interface Permission {
  state(): Promise<PermissionState>
  /** @throws {DecisionErrorThrown} */
  decide(request: DecisionRequest, cancelled: () => Promise<void>): Promise<Decision>
  /** @throws {DecisionErrorThrown} */
  admitDecision(request: AdmitDecisionRequest, cancelled: () => Promise<void>): Promise<DecisionReply>
  /** @throws {ErrorThrown} */
  advise(name: string, advise: (arg0: AdviceRequest) => AdviceReply | Promise<AdviceReply>): Promise<void>
  /** @throws {PermissionUpdateErrorThrown} */
  update(expected: number | bigint, policy: import('./plugin.js').PermissionPolicy): Promise<number | bigint>
}

export type ApprovalRequestData = {
  approval_id: string
  source: ApprovalSource
  call: ApprovalCallData
  reason: string
  env?: string | null
}

export type PendingRequestSummary = {
  count: number | bigint
  oldestAt?: number | bigint | null
}

export type ApprovalDecision = "allow" | "deny"

export type GrantScope = "session" | "workspace"

export type DecideRequest = {
  approvalId: string
  decision: ApprovalDecision
  delegated?: boolean
  grantScope?: GrantScope | null
  reason?: string | null
}

export type DecideError =
  | "unknown"
  | "cancelled"
  | "humanRequired"
  | { invalidGrant: { reason: string } }
  | { grantFailed: { reason: string } }
  | "closed"
  | { invalid: { reason: string } }

export type AdmitRequest = {
  call: ApprovalCallData
  source: ApprovalSource
  risk?: string | null
  env?: string | null
}

export type AdmitError = { denied: { reason: string } } | { cancelled: { reason: string } } | "closed"

export type PromptRequest = {
  call: ApprovalCallData
  source: ApprovalSource
  reason: string
  risk?: string | null
  env?: string | null
}

export interface Approval {
  pending(): Promise<ApprovalRequestData[]>
  pendingSummary(): Promise<PendingRequestSummary>
  /** @throws {DecideErrorThrown} */
  decide(request: DecideRequest): Promise<void>
  /** @throws {AdmitErrorThrown} */
  admit(request: AdmitRequest, cancelled: () => Promise<void>): Promise<void>
  /** @throws {AdmitErrorThrown} */
  prompt(request: PromptRequest, cancelled: () => Promise<void>): Promise<void>
}

export type WorktreeAssociation = {
  sessionId: string
  repository: string
  root: string
  subtree: string
}

export type WorktreeAssociationError = { code: "failed"; message: string }

export interface WorktreeAssociations {
  /** @throws {WorktreeAssociationErrorThrown} */
  associate(request: WorktreeAssociation): Promise<void>
}

export type SessionGrant = {
  path: string
  kind: GrantKind
  mode: GrantMode
}

export type SessionGrantsSnapshot = {
  grants: SessionGrant[]
  revision: number | bigint
}

export type SessionGrantsError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

export interface SessionGrants {
  additionalDirectories(): Promise<string[]>
  /** @throws {SessionGrantsErrorThrown} */
  read(request: Empty, cancelled: () => Promise<void>): Promise<SessionGrantsSnapshot>
}

export type PromptScope =
  | { kind: "branch"; timeline: string }
  | { kind: "turn"; timeline: string; id: string }
  | { kind: "task"; timeline: string; id: string }

export type PromptSourceTarget = {
  source: string
  scope: PromptScope
}

export type PromptDelivery = "system" | "context" | "state"

export type PromptEntry = {
  source: string
  version: string
  body: string
  scope: PromptScope
  delivery: PromptDelivery
  order: number
}

export type PromptSourceAdoption = {
  target: PromptSourceTarget
  entry?: PromptEntry | null
  version?: number | bigint | null
}

export type PromptConfigure = {
  model?: ModelSelection | null
  sources?: PromptSourceAdoption[]
  reload?: PromptSourceTarget[]
}

export type ConfigureOutcome = "unchanged" | "adopted" | "superseded"

export type PromptConfigureError =
  | { code: "invalid_input"; message: string }
  | { code: "source_failed"; message: string }
  | { code: "closed"; message: string }
  | { code: "reloading"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "commit"; message: string }

export interface Prompt {
  adoptedVersion(target: PromptSourceTarget): Promise<number | bigint | null>
  /** @throws {PromptConfigureErrorThrown} */
  configure(request: PromptConfigure): Promise<ConfigureOutcome>
}

export type GuideScope = "session" | { branch: string }

export type GuideEntry = {
  markers: string[]
  order: number
  text: string
}

export type GuideEntryError =
  | { code: "invalid_entry"; message: string }
  | { code: "duplicate_marker"; message: string }
  | { code: "too_large"; message: string }
  | { code: "closed"; message: string }

export type GuideComposeRequest = {
  branch: string
  base?: SystemPrompt | null
}

export type GuideObserveError =
  | { code: "callback"; message: string; causeCode?: string | null; causeData?: import('./plugin.js').BridgeJsonValue | null }

export interface GuideEntries {
  /** @throws {GuideEntryErrorThrown} */
  register(scope: GuideScope, entry: GuideEntry): Promise<void>
  compose(request: GuideComposeRequest): Promise<SystemPrompt>
  /** @throws {GuideObserveErrorThrown} */
  observe(request: GuideComposeRequest, callback: (arg0: SystemPrompt) => void | Promise<void>): Promise<void>
}

export type PromptText = {
  text?: string | null
}

export type PromptSettingsError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

export interface PromptSettings {
  /** @throws {PromptSettingsErrorThrown} */
  base(cancelled: () => Promise<void>): Promise<PromptText>
  /** @throws {PromptSettingsErrorThrown} */
  summary(cancelled: () => Promise<void>): Promise<PromptText>
  /** @throws {PromptSettingsErrorThrown} */
  skills(cancelled: () => Promise<void>): Promise<PromptText>
}

export type ReplyLanguage = "en" | "zh-CN" | "zh-Hant" | "ja" | "ko" | "id" | "de" | "fr" | "es" | "pt-BR" | "pt-PT"

export type SessionLanguageReply = {
  language?: ReplyLanguage | null
  version: number | bigint
}

export type SessionLanguageChange = {
  previous?: ReplyLanguage | null
  version: number | bigint
}

export interface SessionLanguage {
  get(): Promise<SessionLanguageReply>
  set(language?: ReplyLanguage | null): Promise<SessionLanguageChange>
}

export type PromptRegistrationError =
  | { code: "duplicate"; name: string }
  | { code: "closed"; message: string }
  | { code: "fixed"; message: string }

export type PromptLoadError =
  | { code: "unknown"; name: string }
  | { code: "cancelled"; message: string }
  | { code: "closed"; message: string }
  | { code: "failed"; message: string; causeCode?: string | null; causeData?: import('./plugin.js').BridgeJsonValue | null }

export type ConfigureUpdate = {
  sources: PromptSourceTarget[]
  model?: ModelSelection | null
}

export interface PromptSources {
  /** @throws {PromptRegistrationErrorThrown} */
  register(name: string, load: (arg0: PromptSourceTarget, arg1: string) => PromptEntry | null | Promise<PromptEntry | null>): Promise<void>
  /** @throws {PromptLoadErrorThrown} */
  load(target: PromptSourceTarget, cancelled: () => Promise<void>): Promise<PromptEntry | null>
  cancelled(loadId: string): Promise<boolean>
  initial(): Promise<ConfigureUpdate | null>
}

export type SourceDeclaration = {
  source: string
  userFile: string
  projectFile?: string | null
  schema: import('./plugin.js').BridgeJsonValue
  userOnly?: string[]
}

export type SourceId = {
  instance: string
  source: string
}

export type SettingsFaceError =
  | { code: "invalid" }
  | { code: "unknown_source" }
  | { code: "invalid_scope"; message: string }
  | { code: "invalid_document"; message: string }
  | { code: "user_only"; pointer: string }
  | { code: "conflict" }
  | { code: "rejected"; reason: string; message: string }
  | { code: "unsynced"; message: string }
  | { code: "storage"; message: string }
  | { code: "closed" }
  | { code: "cancelled" }

export type SettingsScope = "user" | { project: number | bigint }

export type ReadSettings = {
  source: SourceId
  scope: SettingsScope
}

export type Change = {
  source: SourceId
  scope: SettingsScope
}

export type ReadUser = {
  source: string
  scope: SettingsScope
}

export type SettingsSnapshot<D> = {
  revision: string
  document: D
}

export type ReplaceUser = {
  source: string
  scope: SettingsScope
  expectedRevision: string
  document: import('./plugin.js').BridgeJsonValue
}

export type AgentDocument = {
  document: import('./plugin.js').BridgeJsonValue
  writeOnly: string[]
}

export type AgentSet = {
  source: string
  scope: SettingsScope
  pointer: string
  value: import('./plugin.js').BridgeJsonValue
}

export type DeclaredSources = {
  instance?: string | null
}

export type DeclaredSource = {
  id: SourceId
  schema: import('./plugin.js').BridgeJsonValue
  project: boolean
  userOnly: string[]
  writeOnlyHint: boolean
}

export type AuthorizeProject = {
  cwd: string
}

export type ProjectAuthorized = {
  root: number | bigint
  cwd: string
}

export interface Settings {
  /** @throws {SettingsFaceErrorThrown} */
  register(declaration: SourceDeclaration): Promise<SourceId>
  /** @throws {SettingsFaceErrorThrown} */
  read(request: ReadSettings, cancelled: () => Promise<void>): Promise<import('./plugin.js').BridgeJsonValue>
  /** @throws {SettingsFaceErrorThrown} */
  change(request: Change, change: (arg0: import('./plugin.js').BridgeJsonValue) => import('./plugin.js').BridgeJsonValue | Promise<import('./plugin.js').BridgeJsonValue>, cancelled: () => Promise<void>): Promise<import('./plugin.js').BridgeJsonValue>
  /** @throws {SettingsFaceErrorThrown} */
  readUser(request: ReadUser, cancelled: () => Promise<void>): Promise<SettingsSnapshot<import('./plugin.js').BridgeJsonValue>>
  /** @throws {SettingsFaceErrorThrown} */
  replaceUser(request: ReplaceUser, cancelled: () => Promise<void>): Promise<SettingsSnapshot<import('./plugin.js').BridgeJsonValue>>
  /** @throws {SettingsFaceErrorThrown} */
  agentRead(request: ReadUser, cancelled: () => Promise<void>): Promise<AgentDocument>
  /** @throws {SettingsFaceErrorThrown} */
  agentSet(request: AgentSet, cancelled: () => Promise<void>): Promise<AgentDocument>
  declaredSources(request: DeclaredSources): Promise<DeclaredSource[]>
  /** @throws {SettingsFaceErrorThrown} */
  authorizeProject(request: AuthorizeProject, cancelled: () => Promise<void>): Promise<number | bigint>
  authorizedProjects(): Promise<ProjectAuthorized[]>
}

export type CallContext = {
  turnId: string
  requestId: string
  callId: string
}

export type ShellCommandRequest = {
  command: string
  title?: string | null
  context: CallContext
  timeoutMs: number | bigint
  runInBackground: boolean
  env?: string | null
  expectedCwd?: string | null
}

export type ShellCommandError =
  | { code: "invalid_title"; message: string }
  | { code: "environment"; message: string }
  | { code: "closed"; message: string }
  | { code: "failed"; message: string }

export interface ShellSession {
  /** @throws {ShellCommandErrorThrown} */
  runCommand(request: ShellCommandRequest): Promise<import('./plugin.js').ToolResult>
}

export type SkillRoot = {
  plugin: string
  root: string
}

export type SkillsFaceError =
  | { code: "closed" }
  | { code: "skills_unavailable"; message: string }
  | { code: "skills_write_failed"; message: string }
  | { code: "skills_conflict"; message: string }
  | { code: "skills_sync_failed"; message: string }

export type PluginRoot = {
  plugin: string
}

export type SkillSummary = {
  id: string
  name: string
  description: string
  userInvocable: boolean
}

export type SetSkillEnabled = {
  id: string
  enabled: boolean
}

export interface SkillsCatalog {
  /** @throws {SkillsFaceErrorThrown} */
  register(request: SkillRoot): Promise<import('./plugin.js').SkillIssue[]>
  /** @throws {SkillsFaceErrorThrown} */
  withdraw(request: PluginRoot): Promise<void>
  /** @throws {SkillsFaceErrorThrown} */
  registerRuntime(request: SkillRoot): Promise<import('./plugin.js').SkillIssue[]>
  /** @throws {SkillsFaceErrorThrown} */
  withdrawRuntime(request: PluginRoot): Promise<void>
  /** @throws {SkillsFaceErrorThrown} */
  pluginSkills(request: PluginRoot): Promise<SkillSummary[]>
  /** @throws {SkillsFaceErrorThrown} */
  setSkillEnabled(request: SetSkillEnabled): Promise<void>
  /** @throws {SkillsFaceErrorThrown} */
  plugins(): Promise<string[]>
  /** @throws {SkillsFaceErrorThrown} */
  issues(request: PluginRoot): Promise<import('./plugin.js').SkillIssue[]>
  instructions(): Promise<string | null>
}

export interface SkillsBranch {
  /** @throws {SkillsFaceErrorThrown} */
  list(): Promise<SkillSummary[]>
}

export type BranchSource =
  | { kind: "tool"; turn_id: string; request_id: string; call_id: string }
  | { kind: "host"; operation_id: string }
  | { kind: "user"; operation_id: string }

export type TimelineInfo = {
  id: string
  parent?: string | null
  branch_point?: number | bigint | null
  create_anchor?: number | bigint | null
  source?: BranchSource | null
  title?: string
}

export type BranchDirectoryState = "open" | "ending" | "ended"

export type BranchDirectoryEntry = {
  info: TimelineInfo
  head: number | bigint
  state: BranchDirectoryState
  endEvent?: number | bigint | null
}

export type BranchDirectory = {
  default: string
  lines: BranchDirectoryEntry[]
}

export type BranchOptions = {
  prompt: string
  source: BranchSource
  title?: string
}

export type ToolOpening = {
  idleNotice: boolean
  maxOpenLines: number | bigint
}

export type CreateLine = {
  parent: string
  at: number | bigint
  options: BranchOptions
  open?: ToolOpening | null
  creationKey?: string | null
}

export type TimelineQueryScope = "branch" | "chain"

export type QueryOperand =
  | { kind: "field"; path: string }
  | { kind: "outer"; path: string }
  | { kind: "root"; path: string }
  | { kind: "concat"; parts: QueryOperand[] }
  | { kind: "element"; path: string }
  | { kind: "value"; value: import('./plugin.js').BridgeJsonValue }

export type QueryComparison = "eq" | "ne" | "lt" | "le" | "gt" | "ge"

export type QueryFilter =
  | { op: "compare"; left: QueryOperand; comparison: QueryComparison; right: QueryOperand }
  | { op: "in"; value: QueryOperand; values: import('./plugin.js').BridgeJsonValue[] }
  | { op: "present"; value: QueryOperand }
  | { op: "prefix"; value: QueryOperand; prefix: string }
  | { op: "contains"; value: QueryOperand; text: string }
  | { op: "text_candidate"; field: string; partition_by: string[]; terms: string[] }
  | { op: "and"; conditions: QueryFilter[] }
  | { op: "or"; conditions: QueryFilter[] }
  | { op: "not"; condition: QueryFilter }
  | { op: "exists"; condition: QueryFilter }
  | { op: "any"; field: string; condition: QueryFilter }

export type QuerySelect =
  | { kind: "fields"; fields: string[] }
  | { kind: "events" }
  | { kind: "count" }
  | { kind: "characters"; field: string }
  | { kind: "exists" }

export type QueryPick = "first" | "last"

export type QueryOrderKey = { kind: "position" } | { kind: "field"; path: string } | { kind: "count" }

export type TimelineQueryDirection = "ascending" | "descending"

export type QueryOrder = {
  key: QueryOrderKey
  direction: TimelineQueryDirection
}

export type QuerySpec = {
  filter?: QueryFilter | null
  select: QuerySelect
  group_by?: string[]
  pick?: QueryPick | null
  order_by?: QueryOrder[]
}

export type QueryValue =
  | { kind: "missing" }
  | { kind: "value"; value: import('./plugin.js').BridgeJsonValue }
  | { kind: "elements"; values: QueryValue[] }

export type QueryCursor = {
  binding: string
  keys: QueryValue[]
}

export type QueryPage = {
  limit: number | bigint
  after?: QueryCursor | null
}

export type TimelineQuery = {
  scope: TimelineQueryScope
  from?: { branch_id: string; sequence: number | bigint } | null
  through?: number | bigint | null
  include_publishing?: boolean
  query: QuerySpec
  page?: QueryPage | null
}

export type QueryRow = {
  group: QueryValue[]
  values: QueryValue[]
}

export type QueryEvent = {
  group: QueryValue[]
  position: { branch_id: string; sequence: number | bigint }
  event: import('./plugin.js').BranchEvent
}

export type QueryOutput =
  | { kind: "rows"; rows: QueryRow[] }
  | { kind: "events"; events: QueryEvent[] }
  | { kind: "count"; count: number | bigint }
  | { kind: "exists"; exists: boolean }

export type TimelineQueryReply = {
  through: number | bigint
  result: QueryOutput
  next?: QueryCursor | null
}

export type BranchEndData = {
  source: BranchSource
  ancestor?: string | null
  final?: string | null
}

export type DirectoryDisplay = {
  entry: BranchDirectoryEntry
  purpose?: string | null
  end?: BranchEndData | null
}

export type AdoptedConfiguration = {
  configuration?: ModelConfiguration | null
  through: number | bigint
}

export interface TimelineTree {
  directory(): Promise<BranchDirectory>
  /** @throws {AgentErrorThrown} */
  resolveExisting(line: CreateLine, cancelled: () => Promise<void>): Promise<string | null>
  /** @throws {AgentErrorThrown} */
  line(id: string): Promise<BranchDirectoryEntry>
  /** @throws {AgentErrorThrown} */
  dispatchedHead(id: string): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  end(id: string, source: BranchSource, finalMessage?: string | null): Promise<void>
  /** @throws {AgentErrorThrown} */
  setDefault(id: string, source: BranchSource): Promise<string>
  /** @throws {AgentErrorThrown} */
  rename(id: string, title: string): Promise<BranchDirectoryEntry>
  /** @throws {AgentErrorThrown} */
  read(line: string, query: TimelineQuery): Promise<TimelineQueryReply>
  /** @throws {AgentErrorThrown} */
  pageEnd(id: string, after: number | bigint, limit: number | bigint, through: number | bigint): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  batchEnd(id: string, sequence: number | bigint): Promise<void>
  /** @throws {AgentErrorThrown} */
  create(line: CreateLine, cancelled: () => Promise<void>): Promise<string>
  /** @throws {AgentErrorThrown} */
  display(id: string): Promise<DirectoryDisplay>
  /** @throws {AgentErrorThrown} */
  endCommitted(id: string): Promise<boolean>
  /** @throws {AgentErrorThrown} */
  adoptedConfiguration(id: string, through?: number | bigint | null): Promise<AdoptedConfiguration>
}

export type LineRole = "main" | "tool" | "host" | "user"

export type BranchLineView = {
  role: LineRole
  parent?: string | null
  ending: boolean
  cursors: Record<string, number | bigint>
}

export interface BranchLine {
  /** @throws {AgentErrorThrown} */
  view(): Promise<BranchLineView>
}

export type ToolSourceRejection = {
  version: string
  reason: string
}

export type ToolSourceStatus = {
  adopted?: string | null
  rejected?: ToolSourceRejection | null
}

export type ToolSourcesState = Record<string, ToolSourceStatus>

export type ToolSourcesObserveError =
  | { code: "callback"; message: string; causeCode?: string | null; causeData?: import('./plugin.js').BridgeJsonValue | null }

export interface ToolSourcesView {
  get(): Promise<ToolSourcesState>
  /** @throws {ToolSourcesObserveErrorThrown} */
  observe(notify: (arg0: ToolSourcesState) => void | Promise<void>): Promise<void>
}

export type ForeignToolCall = {
  sessionId: string
  branchId: string
  turnId: string
  callId: string
  arguments: import('./plugin.js').BridgeJsonObject
  config: import('./plugin.js').SessionConfig
}

export type ToolRegistrationOptions = {
  concurrency?: ToolConcurrency | null
}

export type ToolError =
  | { code: "invalid"; message: string }
  | { code: "duplicate"; message: string }
  | { code: "unavailable"; message: string }
  | { code: "reloading"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "execution_failed"; message: string; causeCode?: string | null; causeData?: import('./plugin.js').BridgeJsonValue | null }
  | { code: "closed"; message: string }

export type Declarations = {
  tools: ToolDefinition[]
  sources: ToolSourceVersion[]
}

export type ToolMode = "normal" | "codemode" | "shell"

export type Adoption = {
  adoption: string
}

export type Released = {
  released: boolean
}

export type RunCall = {
  adoption: string
  call: { id: string; name: string; input: { [key: string]: unknown } }
  caller: ToolExecutionContext
}

export type ResolveWrite = {
  adoption: string
  call: { id: string; name: string; input: { [key: string]: unknown } }
}

export type ClaimCalls = {
  adoption: string
  calls: { id: string; name: string; input: { [key: string]: unknown } }[]
  context: ToolExecutionContext
}

export type Claimed = {
  claimed: string[]
}

export type ReleaseClaims = {
  branchId: string
  requestId: string
  callIds: string[]
}

export interface ToolRegistry {
  /** @throws {ToolErrorThrown} */
  register(declaration: import('./plugin.js').ToolDefinition, execute: import('./plugin.js').ToolExecute, options?: ToolRegistrationOptions | null): Promise<void>
  declarations(): Promise<Declarations>
  sources(): Promise<ToolSourcesState>
  visibleDeclarations(): Promise<ToolDefinition[]>
  delegatedDeclarations(): Promise<ToolDefinition[]>
  mode(): Promise<ToolMode>
  effectiveMode(): Promise<ToolMode>
  /** @throws {ToolErrorThrown} */
  setMode(mode: ToolMode): Promise<void>
  /** @throws {ToolErrorThrown} */
  adopt(tools: ToolDefinition[], sources: ToolSourceVersion[]): Promise<Adoption>
  release(adoption: string): Promise<Released>
  /** @throws {ToolErrorThrown} */
  run(request: RunCall, cancelled: () => Promise<void>): Promise<import('./plugin.js').ToolResult>
  /** @throws {ToolErrorThrown} */
  resolveWrite(request: ResolveWrite, cancelled: () => Promise<void>): Promise<{ id: string; name: string; input: { [key: string]: unknown } }>
  /** @throws {ToolErrorThrown} */
  ordering(adoption: string, call: { id: string; name: string; input: { [key: string]: unknown } }): Promise<ToolConcurrency>
  /** @throws {ToolErrorThrown} */
  claim(request: ClaimCalls): Promise<Claimed>
  releaseClaims(request: ReleaseClaims): Promise<void>
}

export type AdoptRequest = {
  turnId: string
  requestId: string
  callId: string
  taskId: string
  hostTaskId: string
  description: string
  title?: string | null
  outputPath: string
  env?: string | null
}

export type AdoptError = "closing" | { envOffline: { target: string } } | { timeline: { reason: string } }

export type TaskError = { read: [] } | "unknown" | { envOffline: { target: string } } | "closed" | "running"

export type OutputPage = {
  text: string
  bytes: number | bigint
  totalBytes: number | bigint
  nextCursor?: number | bigint | null
  truncated: boolean
}

export type OutputPageError =
  | { read: [] }
  | "unknown"
  | "unavailable"
  | { envOffline: { target: string } }
  | "closed"
  | "invalidLimit"

export type ExecStatus = "completed" | "failed" | "cancelled"

export type ExecEndedData = {
  task_id: string
  status: ExecStatus
  result: import('./plugin.js').ToolResult
}

export type WaitError = { read: [] } | "unknown" | "closed" | "timeout"

export interface BackgroundExec {
  /** @throws {AdoptErrorThrown} */
  adopt(request: AdoptRequest): Promise<string>
  /** @throws {TaskErrorThrown} */
  output(taskId: string): Promise<string>
  /** @throws {OutputPageErrorThrown} */
  outputPage(taskId: string, cursor: number | bigint, limit: number | bigint): Promise<OutputPage>
  /** @throws {WaitErrorThrown} */
  wait(taskId: string, timeoutMs: number | bigint): Promise<ExecEndedData>
  /** @throws {TaskErrorThrown} */
  stop(taskId: string): Promise<ExecEndedData>
}

export type QuestionOption = {
  label: string
  description?: string | null
}

export type QuestionItem = {
  id?: string | null
  header?: string | null
  question: string
  options: QuestionOption[]
  multiSelect?: boolean
  allowCustom?: boolean
}

export type AskQuestionsRequest = {
  branchId: string
  requestId: string
  callId: string
  questions: QuestionItem[]
}

export type QuestionAnswer = {
  questionId: string
  selected: string[]
  custom?: string | null
}

export type AskQuestionsReply = {
  answers?: QuestionAnswer[] | null
  declined?: boolean
  isError?: boolean | null
  resultText: string
}

export type AskQuestionsError =
  | { code: "invalid_input"; message: string }
  | { code: "non_interactive"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "closed"; message: string }

export interface Questions {
  pendingSummary(): Promise<PendingRequestSummary>
  pendingByBranch(): Promise<Record<string, PendingRequestSummary>>
  /** @throws {AskQuestionsErrorThrown} */
  askInteractive(request: AskQuestionsRequest, cancelled: () => Promise<void>): Promise<AskQuestionsReply>
}

export type BranchPhase = "loading" | "active" | "closing" | "closed"

export interface BranchLifecycle {
  endedCommitted(): Promise<number | bigint | null>
  isEnded(): Promise<boolean>
  identity(): Promise<import('./plugin.js').SessionRef>
  phase(): Promise<BranchPhase>
  activated(): Promise<boolean>
  closing(): Promise<void>
}

export type BranchRefusal =
  | "already_default"
  | "not_selectable"
  | "protected"
  | "cannot_end"
  | "not_opener"
  | "limit_reached"
  | "creation_conflict"

export type SessionFault =
  | { invalidInput: string }
  | { inputBlocked: string }
  | { closed: string }
  | { unknownBranch: string }
  | { branchEnded: string }
  | { branchRefused: { refusal: BranchRefusal; message: string } }
  | { storage: string }
  | { publicationUnknown: string }
  | { build: string }
  | { cancelled: string }
  | { reloading: string }
  | { ambiguousSubmission: string }
  | { partialSubmission: string }
  | { fault: { component: string; message: string } }
  | { framework: string }
  | { multiple: SessionFault[] }

export type FaultQuery = Record<string, never>

export interface SessionLifecycle {
  unloading(): Promise<boolean>
  reportFault(error: SessionFault): Promise<void>
  failure(request: FaultQuery): Promise<SessionFault | null>
  activated(): Promise<boolean>
  closing(): Promise<void>
  /** @throws {ErrorThrown} */
  observeFault(listener: (arg0: SessionFault | null) => void | Promise<void>): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  release(id: number | bigint): Promise<boolean>
}

export type DispatchSnapshot = {
  sequence: number | bigint
  failure?: SessionFault | null
}

export interface Dispatcher {
  /** @throws {AgentErrorThrown} */
  consume<Extra = never>(name: string, keys: string[], rebuild: () => number | bigint | Promise<number | bigint>, handler: (event: import('./plugin.js').BranchEvent<Extra>) => void | Promise<void>): Promise<void>
  /** @throws {AgentErrorThrown} */
  listen<Extra = never>(name: string, keys: string[], handler: (event: import('./plugin.js').BranchEvent<Extra>) => void | Promise<void>): Promise<void>
  committed(): Promise<number | bigint>
  sequence(): Promise<number | bigint>
  fail(fault: SessionFault): Promise<void>
  notify(): Promise<void>
  dispatch(): Promise<DispatchSnapshot>
  /** @throws {SessionFaultThrown} */
  reached(sequence: number | bigint): Promise<void>
}

/** A recovery snapshot and the event it is anchored to. */
export type AnchoredSnapshot = {
  snapshot: import('./plugin.js').TimelineRecoverySnapshot
  anchor: import('./plugin.js').BranchEvent
}

export type PublicationState = {
  published: number | bigint
  closed: boolean
}

export interface Timeline {
  branchId(): Promise<string>
  ancestors(): Promise<[string, number | bigint][]>
  /** @throws {AgentErrorThrown} */
  append(original: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }): Promise<import('./plugin.js').BranchEvent>
  /** @throws {AgentErrorThrown} */
  appendWithCreateAt(original: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }, createAt: number | bigint): Promise<import('./plugin.js').BranchEvent>
  /**
   * Writes a batch of events, all or none.
   * @throws {AgentErrorThrown}
   */
  appendBatch(originals: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }[]): Promise<import('./plugin.js').BranchEvent[]>
  /**
   * Writes a batch only while the last allocated sequence is still
   * `expected`.
   *
   * When another batch was written after `expected`, published or not, it
   * writes nothing and returns no events.
   * @throws {AgentErrorThrown}
   */
  appendAt(expected: number | bigint, originals: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }[]): Promise<import('./plugin.js').BranchEvent[] | null>
  sequence(): Promise<number | bigint>
  committed(): Promise<number | bigint>
  hasPending(): Promise<boolean>
  failure(): Promise<SessionFault | null>
  /** @throws {AgentErrorThrown} */
  bound(through: number | bigint): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  query(query: TimelineQuery): Promise<TimelineQueryReply>
  /** @throws {AgentErrorThrown} */
  batchEnd(sequence: number | bigint): Promise<void>
  /** @throws {AgentErrorThrown} */
  batchEndAt(sequence: number | bigint): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  segments(through: number | bigint): Promise<[string, number | bigint][]>
  /**
   * The newest recovery snapshot saved by `interpreter` on `branch` at or
   * below `cut`, with the event it is anchored to.
   *
   * `branch` is this line or one of its ancestors, and `cut` lies within
   * that segment of this line's history. A snapshot whose anchor event is
   * missing or has another identity is not returned. Reading the
   * snapshot's state is the interpreter's job.
   * @throws {AgentErrorThrown}
   */
  snapshot(branch: string, cut: number | bigint, interpreter: string): Promise<AnchoredSnapshot | null>
  /** @throws {AgentErrorThrown} */
  saveSnapshot(snapshot: import('./plugin.js').TimelineRecoverySnapshot): Promise<void>
  publicationState(): Promise<PublicationState>
  /** @throws {SessionFaultThrown} */
  published(sequence: number | bigint): Promise<void>
}

export type PartScope = "session" | "branch"

export interface PartRegistry {
  registerDefinition(scope: PartScope, name: string, definition: import('@arcships/rutis').Plugin | ((ctx: any, config: any) => unknown) | { apply(ctx: any, config: any): unknown }): Promise<void>
}

export type SessionPhase = "loading" | "active" | "closing" | "closed"

export type AgentConfig = {
  name: string
  systemPrompt: string
  model: ModelId
}

export type SessionDescription = {
  sessionId: string
  restored: boolean
  config: import('./plugin.js').SessionConfig
  agent: AgentConfig
}

export type RouteError =
  | { noSession: string }
  | { sessionClosing: string }
  | { sessionReloading: string }
  | { sessionUnavailable: { session: string; reason: string } }
  | { noLine: { session: string; line: string } }
  | { lineEnded: { session: string; line: string } }
  | { noService: { service: string } }
  | { notDataFace: { service: string } }
  | { methodNotRoutable: { service: string; method: string } }
  | { wrongScope: { service: string; group: string } }
  | { owner: { name: string; code?: string | null; message: string; data?: import('./plugin.js').BridgeJsonValue | null; reloading: boolean } }



export interface SessionScope {
  sessionId(): Promise<string>
  phase(): Promise<SessionPhase>
  reportFault(fault: SessionFault): Promise<void>
  failure(): Promise<SessionFault | null>
  /** @throws {AgentErrorThrown} */
  keep(work: () => import('./plugin.js').BridgeJsonValue | Promise<import('./plugin.js').BridgeJsonValue>): Promise<import('./plugin.js').BridgeJsonValue>
  /** @throws {RouteErrorThrown} */
  describe(): Promise<SessionDescription>
  /** @throws {RouteErrorThrown} */
  call(call: SessionCall): Promise<import('./plugin.js').BridgeJsonValue | null>
  /** @throws {RouteErrorThrown} */
  lineCall(call: LineCall): Promise<import('./plugin.js').BridgeJsonValue | null>
}

export type SessionInstanceDefinition = {
  group: string
  definitionId: string
  instanceData: import('./plugin.js').BridgeJsonValue
}

export type SessionInstance = {
  instanceId: number | bigint
}

export interface SessionLoader {
  /** @throws {SessionInstanceErrorThrown} */
  create(definition: SessionInstanceDefinition): Promise<SessionInstance>
  /** @throws {SessionInstanceErrorThrown} */
  remove(instance: SessionInstance): Promise<void>
}

export type InputWrite = {
  event: import('./plugin.js').BranchEvent
  written: boolean
}

export type BranchStatus = {
  running: boolean
  stopping: boolean
  closed: boolean
  failure?: string | null
  turnId?: string | null
}

export interface TimelineContext {
  identity(): Promise<import('./plugin.js').SessionRef>
  sessionId(): Promise<string>
  branchId(): Promise<string>
  /** @throws {AgentErrorThrown} */
  input(data: InputMessageData): Promise<InputWrite>
  /** @throws {AgentErrorThrown} */
  inputIfHead(data: InputMessageData, head: number | bigint): Promise<import('./plugin.js').BranchEvent | null>
  /** @throws {AgentErrorThrown} */
  inputs(inputs: InputMessageData[]): Promise<import('./plugin.js').BranchEvent[]>
  /** @throws {AgentErrorThrown} */
  lookup(id: string): Promise<import('./plugin.js').BranchEvent | null>
  /** @throws {AgentErrorThrown} */
  interrupt(reason: string): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  stop(reason: string): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  idle(): Promise<number | bigint>
  /** @throws {AgentErrorThrown} */
  state(): Promise<BranchStatus>
  /** @throws {AgentErrorThrown} */
  waitDispatched(through: number | bigint): Promise<void>
  /** @throws {AgentErrorThrown} */
  waitPublished(sequence: number | bigint): Promise<void>
}

export type TraceStep = {
  handler: string
  result?: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean } | null
}

export type TimelineTrace = {
  event_id: string
  original: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }
  steps: TraceStep[]
}

export type StoredEvent = {
  event: import('./plugin.js').BranchEvent
  trace?: TimelineTrace | null
  batchEnd: number | bigint
}

export type TimelineAppend = {
  sessionId: string
  branchId: string
  batchId: string
  events: StoredEvent[]
}

export type StoreFault = { invalid: string } | { closed: string } | { cancelled: string } | { storage: string }

export type TimelineSessionRequest = {
  sessionId: string
}

export type CommitNotice = {
  subscriptionId: string
  batchId: string
  branchId: string
  through: number | bigint
  failure?: StoreFault | null
}

export type CommitSubscription = {
  subscriptionId: string
}

export type CloseCommits = {
  subscriptionId: string
}

export type TimelineCreateRequest = {
  sessionId: string
  config: import('./plugin.js').SessionConfig
}

export type SaveSnapshot = {
  sessionId: string
  branchId: string
  snapshot: import('./plugin.js').TimelineRecoverySnapshot
}

export type BranchRecord = {
  id: string
  parent?: string | null
  branch_point?: number | bigint | null
  create_anchor?: number | bigint | null
  title?: string | null
}

export type StoredBranch = {
  info: BranchRecord
  sequence: number | bigint
}

export type TimelineKey = {
  sessionId: string
  branchId: string
}

export type TimelineReadSegment = {
  branchId: string
  from: number | bigint
  through: number | bigint
  storedThrough: number | bigint
  tail: import('./plugin.js').BranchEvent[]
}

export type TimelineReadScope = {
  key: TimelineKey
  through: number | bigint
  segments: TimelineReadSegment[]
}

export type Query = {
  scope: TimelineReadScope
  query: QuerySpec
  page?: QueryPage | null
}

export type QueryResult = {
  result: QueryOutput
  next?: QueryCursor | null
}

export type TimelinePositionRequest = {
  sessionId: string
  branchId: string
  sequence: number | bigint
}

export type Snapshot = {
  sessionId: string
  branchId: string
  through: number | bigint
  interpreter: string
}

export type SetBranchTitle = {
  sessionId: string
  branchId: string
  title: string
}

export interface TimelineStoreFace {
  /** @throws {StoreFaultThrown} */
  append(request: TimelineAppend): Promise<void>
  /** @throws {StoreFaultThrown} */
  commits(request: TimelineSessionRequest, listener: (arg0: CommitNotice) => void | Promise<void>): Promise<CommitSubscription>
  /** @throws {StoreFaultThrown} */
  closeCommits(request: CloseCommits): Promise<void>
  /** @throws {StoreFaultThrown} */
  createSession(request: TimelineCreateRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  releaseSession(request: TimelineSessionRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  rollbackSession(request: TimelineSessionRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  saveSnapshot(request: SaveSnapshot): Promise<void>
  /** @throws {StoreFaultThrown} */
  sessionConfig(request: TimelineSessionRequest): Promise<import('./plugin.js').SessionConfig | null>
  /** @throws {StoreFaultThrown} */
  branches(request: TimelineSessionRequest): Promise<StoredBranch[]>
  /** @throws {StoreFaultThrown} */
  head(request: TimelineKey): Promise<number | bigint>
  /** @throws {StoreFaultThrown} */
  query(request: Query): Promise<QueryResult>
  /** @throws {StoreFaultThrown} */
  trace(request: TimelinePositionRequest): Promise<TimelineTrace | null>
  /** @throws {StoreFaultThrown} */
  batchEnd(request: TimelinePositionRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  batchEndAt(request: TimelinePositionRequest): Promise<number | bigint>
  /** @throws {StoreFaultThrown} */
  latestSnapshot(request: Snapshot): Promise<import('./plugin.js').TimelineRecoverySnapshot | null>
  /** @throws {StoreFaultThrown} */
  setBranchTitle(request: SetBranchTitle): Promise<void>
}

export type JobListRequest = Record<string, never>

export type CronSchedule = {
  cron: string
  tz?: string | null
}

export type EverySchedule = {
  every_minutes: number
}

export type Schedule = CronSchedule | EverySchedule | { at: string }

export type PermissionPreset = "read-only" | "workspace-write" | "auto-review" | "full-access"

export type Target =
  | { kind: "session"; session_id: string; branch_id?: string; input_mode?: InputMode }
  | { kind: "launch"; cwd: string; agent_id?: string | null; model?: ModelId | null; reasoning_effort?: string | null; policy?: PermissionPreset | null; max_run_minutes?: number }

export type DisabledReason = {
  code: string
  at: string
}

export type Origin = "user" | { tool: { session_id: string; branch_id: string } }

export type JobView = {
  id: string
  name: string
  schedule: Schedule
  prompt: string
  target?: Target | null
  disabled_reason?: DisabledReason | null
  enabled: boolean
  enabled_at?: string | null
  revision: number | bigint
  created_by: Origin
  schedule_text: string
}

export type DeliveryState =
  | "delivering"
  | "delivered"
  | "failed"
  | "lost"
  | "missed"
  | "skipped"
  | "launching"
  | "submitted"
  | "running"
  | "completed"
  | "cancelled"
  | "timed_out"

export type ReportTo = {
  session_id: string
  branch_id: string
}

export type Delivery = {
  run_id: string
  job_id: string
  window: string
  state: DeliveryState
  deadline_at?: string | null
  session_id?: string | null
  branch_id?: string | null
  session_origin?: "launch" | "reuse" | null
  policy?: import('./plugin.js').PermissionPolicy | null
  input_event_id?: string | null
  submission_id: string
  report_to?: ReportTo | null
  created_at: string
  ended_at?: string | null
  detail: string
  attempts?: number | null
  released?: boolean
  job_revision?: number | bigint | null
}

export type JobListItem = {
  next_window?: string | null
  schedule_error?: string | null
  last_run?: Delivery | null
} & JobView

export type JobListReply = {
  jobs: JobListItem[]
  launch_model_overrides: boolean
}

export type SchedulerError =
  | { code: "schedule_invalid"; message: string }
  | { code: "schedule_not_found"; message: string }
  | { code: "schedule_conflict"; message: string }
  | { code: "invalid_data"; message: string }
  | { code: "invalid_params"; message: string }
  | { code: "loop_invalid"; message: string }
  | { code: "loop_limit"; message: string }
  | { code: "loop_not_found"; message: string }
  | { code: "session_closed"; message: string }
  | { code: "service_reloading"; message: string }
  | { code: "service_unavailable"; message: string }
  | { code: "io"; message: string }
  | { code: "unsynced"; message: string }
  | { code: "storage"; message: string }
  | { code: "cancelled"; message: string }

export type JobRequest = {
  jobId: string
}

export type JobReply = {
  job: JobView
}

export type Caller = {
  sessionId: string
  branchId: string
}

export type TargetInput =
  | { kind: "session"; session_id: string; branch_id?: string | null; input_mode?: InputMode }
  | { kind: "launch"; cwd: string; agent_id?: string | null; model?: ModelId | null; reasoning_effort?: string | null; policy?: PermissionPreset | null; max_run_minutes?: number }

export type JobWriteRequest = {
  caller?: Caller | null
  jobId?: string | null
  revision?: number | bigint | null
  name?: string | null
  schedule?: Schedule | null
  prompt?: string | null
  inputMode?: InputMode | null
  target?: TargetInput | null
  enabled?: boolean | null
}

export type DeleteJobReply = {
  job_id: string
}

export type SetEnabledRequest = {
  jobId: string
  enabled: boolean
}

export type JobHistoryRequest = {
  jobId: string
  limit?: number | null
}

export type JobHistoryReply = {
  runs: Delivery[]
}

export interface ScheduleJobs {
  /** @throws {SchedulerErrorThrown} */
  list(request: JobListRequest, cancelled: () => Promise<void>): Promise<JobListReply>
  /** @throws {SchedulerErrorThrown} */
  get(request: JobRequest, cancelled: () => Promise<void>): Promise<JobReply>
  /** @throws {SchedulerErrorThrown} */
  create(request: JobWriteRequest): Promise<JobReply>
  /** @throws {SchedulerErrorThrown} */
  update(request: JobWriteRequest): Promise<JobReply>
  /** @throws {SchedulerErrorThrown} */
  delete(request: JobRequest): Promise<DeleteJobReply>
  /** @throws {SchedulerErrorThrown} */
  setEnabled(request: SetEnabledRequest): Promise<JobReply>
  /** @throws {SchedulerErrorThrown} */
  runNow(request: JobRequest): Promise<Delivery>
  /** @throws {SchedulerErrorThrown} */
  history(request: JobHistoryRequest, cancelled: () => Promise<void>): Promise<JobHistoryReply>
}

export type ProgressKind = "text" | "thinking" | "tool_output"

export type EmitProgressRequest = {
  turnId: string
  kind: ProgressKind
  partId: string
  callId?: string | null
  delta: string
}

export type EmitProgressReply = Record<string, never>

export type ExternalAgentError =
  | { code: "not_installed"; message: string }
  | { code: "auth_required"; message: string }
  | { code: "invalid_input"; message: string }
  | { code: "unsupported"; message: string }
  | { code: "already_running"; message: string }
  | { code: "turn_inactive"; message: string }
  | { code: "revision_conflict"; message: string }
  | { code: "process_failed"; message: string }
  | { code: "cleanup_timeout"; message: string }
  | { code: "unavailable"; message: string }

export type ExternalToolCallResult = {
  callId: string
  result: import('./plugin.js').ToolResult
}

export type ExternalStepFact =
  | { kind: "thinking"; delta: string }
  | { kind: "text"; delta: string }
  | { kind: "tool_use_start"; callId: string; name: string }
  | { kind: "tool_call"; calls: { id: string; name: string; input: { [key: string]: unknown } }[] }
  | { kind: "tool_completed"; callId: string; result: import('./plugin.js').ToolResult }
  | { kind: "tool_result"; results: ExternalToolCallResult[] }
  | { kind: "model_usage"; usage: import('./plugin.js').ProviderUsage }

export type CommitBatchRequest = {
  turnId: string
  events: ExternalStepFact[]
}

export type CommitBatchReply = Record<string, never>

export type RequestApprovalRequest = {
  turnId: string
  call: ApprovalCallData
  reason: string
  env?: string | null
}

export type ExternalApprovalDecision = "allow" | "deny"

export type RequestApprovalReply = {
  decision: ExternalApprovalDecision
  reason?: string | null
}

export type RequestQuestionRequest = {
  turnId: string
  questions: QuestionItem[]
}

export type RequestQuestionReply = {
  answers?: QuestionAnswer[] | null
  declined?: boolean
}

export interface ExternalTurnSink {
  /** @throws {ExternalAgentErrorThrown} */
  emitProgress(request: EmitProgressRequest): Promise<EmitProgressReply>
  /** @throws {ExternalAgentErrorThrown} */
  commitBatch(request: CommitBatchRequest): Promise<CommitBatchReply>
  /** @throws {ExternalAgentErrorThrown} */
  requestApproval(request: RequestApprovalRequest): Promise<RequestApprovalReply>
  /** @throws {ExternalAgentErrorThrown} */
  requestQuestion(request: RequestQuestionRequest): Promise<RequestQuestionReply>
}

export type AgentDescriptionsReply = {
  leader?: string | null
  member?: string | null
}

export type DestinationRequest = {
  memberSessionId: string
}

export type ApprovalDestination = {
  branchId: string
  delegationId: string
  agentId: string
  interactive: boolean
  approvalTools: boolean
}

export interface CollaborationSession {
  agentDescriptions(): Promise<AgentDescriptionsReply>
  approvalDestination(request: DestinationRequest): Promise<ApprovalDestination | null>
}

export type CollaborationMessageMode = "append" | "steer"

export type MemberReadQuery = {
  about?: string | null
  tool?: string | null
  before?: string | null
  open?: string | null
  offset?: number | bigint | null
}

export type MemberCall =
  | { op: "catalog"; leaderSessionId: string }
  | { op: "members"; leaderSessionId: string }
  | { op: "start"; leaderSessionId: string; requestId: string; agentId: string; sessionId?: string | null; cwd: string; senderAgentId: string; senderName: string; prompt: string }
  | { op: "wait"; leaderSessionId: string; agentId: string; sessionId: string; inputId: string }
  | { op: "cancel"; leaderSessionId: string; agentId: string; sessionId: string; inputId?: string | null; reason: string }
  | { op: "message"; leaderSessionId: string; senderAgentId: string; senderName: string; relation: string; agentId: string; sessionId: string; content: string; mode: CollaborationMessageMode }
  | { op: "read"; leaderSessionId: string; agentId: string; sessionId: string; query: MemberReadQuery }
  | { op: "close"; leaderSessionId: string; agentId: string; sessionId: string }

export type MemberProfile = {
  name: string
  description: string
  systemPrompt?: string
  tools?: string[] | null
  model?: ModelId | null
}

export type MemberCatalogEntry = {
  agentId: string
  name: string
  description: string
  profile: MemberProfile
}

export type MemberStatus = "working" | "idle" | "closed"

export type MemberParticipant = {
  agentId: string
  sessionId: string
  name: string
  status: MemberStatus
}

export type CollaborationOutcome =
  | { status: "completed" }
  | { status: "failed"; reason: string }
  | { status: "cancelled"; reason: string }

export type MemberReply =
  | { kind: "catalog"; agents: MemberCatalogEntry[] }
  | { kind: "members"; members: MemberParticipant[] }
  | { kind: "started"; agentId: string; sessionId: string; inputId: string }
  | { kind: "settled"; lastTurnId?: string | null; text: string; outcome: CollaborationOutcome }
  | { kind: "delivered"; inputId: string }
  | { kind: "read"; text: string }
  | { kind: "ack" }

export type MemberRegistrationError =
  | { code: "invalid"; message: string }
  | { code: "duplicate"; message: string }
  | { code: "closed"; message: string }

export interface CollaborationMembers {
  /** @throws {MemberRegistrationErrorThrown} */
  register(namespace: string, dispatch: (arg0: MemberCall) => MemberReply | Promise<MemberReply>): Promise<void>
  registered(): Promise<string[]>
}

export type MemberError =
  | { code: "agent_not_found"; message: string }
  | { code: "member_not_found"; message: string }
  | { code: "busy"; message: string }
  | { code: "member_closed"; message: string }
  | { code: "unavailable"; message: string }
  | { code: "invalid_input"; message: string }
  | { code: "failed"; message: string }

export interface PeerMemberService {
  /** @throws {MemberErrorThrown} */
  call(request: MemberCall): Promise<MemberReply>
}

export type NotifyRequest = {
  connectionId: string
  callId: string
  method: string
  params?: import('./plugin.js').BridgeJsonObject
}

export type CallChannelError =
  | { code: "undeclared"; message: string }
  | { code: "gone"; message: string }
  | { code: "too_large"; message: string }

export type ClosedRequest = {
  connectionId: string
}

/** Process service `callChannel` for connection-bound notifications and close waiting. */
export interface CallChannel {
  /**
   * Sends one notification to the calling row's connection after `request.callId`'s reply.
   * @throws {CallChannelErrorThrown}
   */
  notify(request: NotifyRequest): Promise<void>
  /** @throws {CallChannelErrorThrown} */
  closed(request: ClosedRequest): Promise<void>
}

export type EnvService = "fileStorage" | "hostPlatform"

export type EnvironmentWakeRequest = {
  target: string
  service: EnvService
  timeoutMs?: number | bigint | null
}

export type EnvironmentWakeReply = { status: "ready" } | { status: "not_registered" }

export type EnvironmentWakeError =
  | { code: "invalid"; message: string }
  | { code: "timeout"; target: string; service: EnvService }
  | { code: "cancelled"; target: string; service: EnvService }
  | { code: "failed"; target: string; service: EnvService; message: string }

export interface EnvironmentWake {
  /** @throws {EnvironmentWakeErrorThrown} */
  wake(request: EnvironmentWakeRequest, cancelled: () => Promise<void>): Promise<EnvironmentWakeReply>
}

export type CreateWorktreeRequest = {
  source: string
  base?: string | null
  branch?: string | null
}

export type WorktreeServiceError =
  | { code: "worktree_unavailable"; message: string }
  | { code: "worktree_invalid"; message: string }
  | { code: "worktree_branch_exists"; message: string }
  | { code: "worktree_not_found"; message: string }
  | { code: "worktree_in_use"; message: string }
  | { code: "worktree_git_failed"; message: string }
  | { code: "worktree_store_failed"; message: string }
  | { code: "worktree_interrupted"; message: string }
  | { code: "start_failed"; message: string }

export type Empty2 = Record<string, never>

export type WorktreeView = {
  taskId: string
  repository?: string | null
  sourceCwd?: string | null
  root: string
  branch?: string | null
  head?: string | null
  dirty: number | bigint
  untracked: number | bigint
  lastUsedAtMs?: number | bigint | null
  sessions: string[]
  missing: boolean
  gitMissing: boolean
  unknown: boolean
  unregistered: boolean
}

export type WorktreeListReply = {
  worktrees: WorktreeView[]
}

export type PruneSelectionRequest = {
  olderThanMs?: number | bigint | null
  keep?: number | bigint | null
  force: boolean
}

export type KeptWorktree = {
  worktree: WorktreeView
  reason: string
}

export type PruneSelection = {
  candidates: WorktreeView[]
  kept: KeptWorktree[]
}

export type RemoveWorktreeRequest = {
  taskId: string
  force: boolean
}

export type RemoveWorktreeReply = {
  removed: boolean
}

export interface ManagedWorktreesService {
  /** @throws {WorktreeServiceErrorThrown} */
  create(request: CreateWorktreeRequest, start: (arg0: CreatedWorktreeReply) => import('./plugin.js').BridgeJsonValue | Promise<import('./plugin.js').BridgeJsonValue>, discard: () => void | Promise<void>): Promise<{ worktree: CreatedWorktreeReply; result: import('./plugin.js').BridgeJsonValue }>
  /** @throws {WorktreeServiceErrorThrown} */
  list(request: Empty2): Promise<WorktreeListReply>
  /** @throws {WorktreeServiceErrorThrown} */
  pruneSelection(request: PruneSelectionRequest): Promise<PruneSelection>
  /** @throws {WorktreeServiceErrorThrown} */
  remove(request: RemoveWorktreeRequest): Promise<RemoveWorktreeReply>
}

export type RegisterMcpPlugin = {
  plugin: string
  dir: string
  document: import('./plugin.js').BridgeJsonValue
}

export type McpFaceError =
  | { code: "mcp_invalid_config"; message: string; reason?: string | null }
  | { code: "mcp_settings_conflict"; message: string }
  | { code: "mcp_settings_read"; message: string }
  | { code: "service_reloading" }
  | { code: "operation_interrupted"; message: string }
  | { code: "mcp_local_stdio_disabled"; message: string }
  | { code: "mcp_target_not_allowed"; message: string }
  | { code: "mcp_target_offline"; message: string }
  | { code: "mcp_unavailable"; message: string }

export type McpPluginRequest = {
  plugin: string
}

export interface McpService {
  /** @throws {McpFaceErrorThrown} */
  register(request: RegisterMcpPlugin): Promise<void>
  /** @throws {McpFaceErrorThrown} */
  withdraw(request: McpPluginRequest): Promise<void>
  /** @throws {McpFaceErrorThrown} */
  registerRuntime(request: RegisterMcpPlugin): Promise<void>
  /** @throws {McpFaceErrorThrown} */
  withdrawRuntime(request: McpPluginRequest): Promise<void>
  /** @throws {McpFaceErrorThrown} */
  plugins(): Promise<string[]>
  refusal(request: McpPluginRequest): Promise<[string, string | null] | null>
}

export type McpSourceState =
  | { state: "disabled" }
  | { state: "connecting" }
  | { state: "ready"; version: string }
  | { state: "failed"; message: string }
  | { state: "disconnected"; message: string }
  | { state: "authRequired"; expired: boolean }

export type McpSessionState = {
  servers: Record<string, McpSourceState>
  catalogError?: string | null
  closed: boolean
}

export type McpWidgetResult = {
  server: string
  name: string
  description?: string | null
  inputSchema: JsonSchema
  uri: string
  mimeType: string
  text?: string | null
  blob?: string | null
  app?: import('./plugin.js').BridgeJsonObject | null
}

export type McpAppCallResult = {
  content: ToolContent
  structuredContent?: import('./plugin.js').BridgeJsonObject | null
  isError?: boolean | null
  meta?: import('./plugin.js').BridgeJsonObject | null
}

export interface McpSession {
  state(): Promise<McpSessionState>
  /** @throws {McpErrorThrown} */
  refresh(): Promise<void>
  /** @throws {McpAppErrorThrown} */
  widget(published: string): Promise<McpWidgetResult>
  /** @throws {McpAppErrorThrown} */
  call(server: string, tool: string, arguments: import('./plugin.js').BridgeJsonObject): Promise<McpAppCallResult>
}

export type RegisterHooksPlugin = {
  plugin: string
  dir: string
  document: import('./plugin.js').BridgeJsonValue
}

export type HooksFaceError =
  | { code: "unknown_source"; message: string }
  | { code: "invalid"; message: string }
  | { code: "invalid_scope"; message: string }
  | { code: "invalid_document"; message: string; reason?: string | null }
  | { code: "user_only"; message: string }
  | { code: "conflict"; message: string }
  | { code: "unsynced"; message: string }
  | { code: "closed"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "storage"; message: string }

export type HooksPluginRequest = {
  plugin: string
}

export type CallbackHookEvent = "PreToolUse" | "PostToolUse" | "SessionStart" | "Stop"

export type OnFailure = "continue" | "block"

export type RegisterHookCallback = {
  plugin: string
  event: CallbackHookEvent
  matcher?: string | null
  timeoutMs?: number | bigint | null
  onFailure?: OnFailure | null
}

export type HookCallbackToolResponse = {
  content: ToolContent
  isError: boolean
}

export type HookCallbackEvent = {
  event: CallbackHookEvent
  sessionId: string
  cwd: string
  permissionMode: string
  branchId: string
  collaborationRole: string
  dimSource: string
  source?: string | null
  toolName?: string | null
  toolInput?: import('./plugin.js').BridgeJsonObject | null
  toolUseId?: string | null
  turnId?: string | null
  risk?: string | null
  permissionDecision?: string | null
  toolResponse?: HookCallbackToolResponse | null
  stopHookActive?: boolean | null
}

export type HookCallbackDecision = "allow" | "deny" | "ask" | "defer" | "approve" | "block"

export type HookCallbackReply = {
  decision?: HookCallbackDecision | null
  reason?: string | null
  additionalContext?: string | null
}

export type HookRefusal = {
  detail: string
  reason?: string | null
}

export type HookSourcesRequest = {
  cwd: string
}

export interface HooksService {
  /** @throws {HooksFaceErrorThrown} */
  register(request: RegisterHooksPlugin): Promise<void>
  /** @throws {HooksFaceErrorThrown} */
  withdraw(request: HooksPluginRequest): Promise<void>
  /** @throws {HooksFaceErrorThrown} */
  registerRuntime(request: RegisterHooksPlugin): Promise<void>
  /** @throws {HooksFaceErrorThrown} */
  withdrawRuntime(request: HooksPluginRequest): Promise<void>
  /** @throws {HooksFaceErrorThrown} */
  registerCallback(declaration: RegisterHookCallback, handler: (arg0: HookCallbackEvent, arg1: () => Promise<void>) => HookCallbackReply | Promise<HookCallbackReply>): Promise<void>
  /** @throws {HooksFaceErrorThrown} */
  plugins(): Promise<string[]>
  refusal(request: HooksPluginRequest): Promise<HookRefusal | null>
  /** @throws {HooksFaceErrorThrown} */
  sources(request: HookSourcesRequest): Promise<HookSourcesSnapshot>
}

export type AvailabilityReply = {
  available: boolean
}

export type AccountError =
  | { code: "unavailable"; message: string }
  | { code: "search_failed"; message: string }
  | { code: "invalid_request"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "reloading"; message: string }
  | { code: "failed"; message: string }

export type AccountView = {
  issuer: string
  subject: string
  uid?: string | null
  email?: string | null
  name?: string | null
  grantedScopes: string[]
}

export type AccountSnapshot = {
  credentialEpoch: string
  generation: number | bigint
  account?: AccountView | null
}

export type ModelStatus = "active" | "beta" | "deprecated" | "unavailable"

export type CatalogCapabilities = {
  inputLimits?: ModelInputLimits | null
  modalities: string[]
  toolCalling: boolean
  streaming: boolean
  structuredOutput: boolean
  vision: boolean
  audio: boolean
  reasoning: boolean
  providerWebSearch?: boolean
  decision?: boolean
  contextWindow?: number | bigint | null
  maxOutputTokens?: number | bigint | null
  providerState?: import('./plugin.js').BridgeJsonObject | null
}

export type ModelPricing = {
  inputTokenPrice?: number | null
  outputTokenPrice?: number | null
  currency?: string | null
}

export type RateLimit = {
  requestsPerMinute?: number | bigint | null
  tokensPerMinute?: number | bigint | null
}

export type CandidateId = {
  providerId: string
  modelId: string
}

export type FilledLimit = {
  field: string
  value: number | bigint
  providerId: string
  modelId: string
  rule: string
}

export type ModelIdentification = {
  rule: string
  narrowedByDisplayName: boolean
  candidates?: CandidateId[]
  filled?: FilledLimit[]
}

export type ModelMetadata = {
  description?: string | null
  releaseDate?: string | null
  pricing?: ModelPricing | null
  rateLimit?: RateLimit | null
  reasoning?: ModelReasoning | null
  serviceTier?: ModelServiceTier | null
  metadataSource?: string | null
  matchedProviderId?: string | null
  matchedModelId?: string | null
  matchStrategy?: string | null
  matchScore?: number | null
  metadataMatchReason?: string | null
  identification?: ModelIdentification | null
  capabilityOverrideFields?: string[]
  raw?: import('./plugin.js').BridgeJsonObject
}

export type ModelEntry = {
  modelId: string
  displayName: string
  status: ModelStatus
  capabilities: CatalogCapabilities
  modelGuidePrompt?: string | null
  metadata?: ModelMetadata | null
  normalizedOverride?: boolean
}

export type ManagedModel = {
  entry: ModelEntry
  protocol: ModelProtocol
  unavailableReason?: string | null
  zdr: boolean
}

export type CatalogReply = {
  account: AccountSnapshot
  models: ManagedModel[]
}

export type CredentialRequest2 = {
  providerId: string
  modelId: string
}

export type CredentialReply2 = {
  generation: string
  protocol: ModelProtocol
  baseUrl: string
  headers: Record<string, string>
  bearer: string
  account: AccountSnapshot
}

export type RejectedRequest = {
  generation: string
}

export type WebSearchRequest = {
  query: string
  count: number
}

export type WebSearchHit = {
  title: string
  url: string
  snippet: string
  publishedAt?: string | null
}

export type WebSearchResponse = {
  results: WebSearchHit[]
}

export type TitleRequest = {
  providerId: string
  text: string
}

export type TitleUnavailableReason =
  | "unsupported_provider"
  | "account_unavailable"
  | "disabled"
  | "not_entitled"
  | "quota_exhausted"
  | "service_reloading"

export type TitleReply =
  | { kind: "generated"; title: string }
  | { kind: "unavailable"; reason: TitleUnavailableReason }
  | { kind: "failed" }
  | { kind: "cancelled" }

export interface DimAccount {
  /** @throws {AccountErrorThrown} */
  availability(): Promise<AvailabilityReply>
  /** @throws {AccountErrorThrown} */
  subscribe(cancelled: () => Promise<void>): Promise<AvailabilityReply>
  /** @throws {AccountErrorThrown} */
  catalog(cancelled: () => Promise<void>): Promise<CatalogReply>
  /** @throws {AccountErrorThrown} */
  credential(request: CredentialRequest2, cancelled: () => Promise<void>): Promise<CredentialReply2>
  /** @throws {AccountErrorThrown} */
  rejected(request: RejectedRequest, cancelled: () => Promise<void>): Promise<void>
  /** @throws {AccountErrorThrown} */
  search(request: WebSearchRequest, cancelled: () => Promise<void>): Promise<WebSearchResponse>
  /** @throws {AccountErrorThrown} */
  title(request: TitleRequest, cancelled: () => Promise<void>): Promise<TitleReply>
}

export type CatalogRequest = {
  request?: import('./plugin.js').StoreCatalogRequest
  agent?: string | null
  version?: number
  hosts?: string[]
  closed?: string[]
}

export type CatalogResult = {
  sessions: import('./plugin.js').StoreSessionSummary[]
  nextCursor?: string | null
}

export type StoreError =
  | { code: "invalid_input"; message: string }
  | { code: "in_use"; message: string }
  | { code: "closed"; message: string }
  | { code: "not_found"; message: string }
  | { code: "conflict"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "storage"; message: string }
  | { code: "storage_unavailable"; message: string }

export type SessionIdRequest = {
  sessionId: string
}

export type KeyedQueryScope = {
  key: TimelineKey
  through?: number | bigint | null
  segments?: TimelineReadSegment[] | null
}

export type BranchQueryScope = {
  sessionId: string
  branchId: string
  through?: number | bigint | null
}

export type StoreQueryScope = KeyedQueryScope | BranchQueryScope

export type TimelineQueryRequest = {
  scope: StoreQueryScope
  query: QuerySpec
  page?: QueryPage | null
}

export type TitleSource = "auto" | "manual"

export type Title = {
  text: string
  source: TitleSource
}

export type SessionMetadata = {
  revision: number | bigint
  title?: Title | null
}

export type SetTitleRequest = {
  sessionId: string
  expectedRevision: number | bigint
  title?: Title | null
}

export type EmptyRequest = Record<string, never>

export type StorageReport = {
  databaseBytes: number | bigint
  walBytes: number | bigint
  reclaimableBytes: number | bigint
}

export interface StoreService {
  /** @throws {StoreErrorThrown} */
  catalog(request: CatalogRequest, cancelled: () => Promise<void>): Promise<CatalogResult>
  /** @throws {StoreErrorThrown} */
  sessionConfig(request: SessionIdRequest): Promise<import('./plugin.js').SessionConfig | null>
  /** @throws {StoreErrorThrown} */
  query(request: TimelineQueryRequest): Promise<TimelineQueryReply>
  /** @throws {StoreErrorThrown} */
  metadata(request: SessionIdRequest): Promise<SessionMetadata>
  /** @throws {StoreErrorThrown} */
  setTitle(request: SetTitleRequest): Promise<number | bigint>
  /** @throws {StoreErrorThrown} */
  storageReport(request: EmptyRequest): Promise<StorageReport>
}

export type BoundAddresses = {
  unixPath?: string | null
  pipeName?: string | null
  websocketAddress?: string | null
}

export type ListenAddressesError = { code: "invalid_path"; message: string }

export interface ListenAddresses {
  /** @throws {ListenAddressesErrorThrown} */
  read(): Promise<BoundAddresses>
}

export type PluginRequest = {
  plugin: string
}

export type PanelTitle = {
  default: string
  translations?: Record<string, string>
}

export type MethodScope = "session" | "branch"

export type Method = {
  name: string
  scope: MethodScope
}

export type Panel = {
  id: string
  title: PanelTitle
  icon?: string | null
  entry: string
  placement: string
  requires: string[]
  methods: Method[]
}

export type Extension = {
  pluginName: string
  generation: string
  panels: Panel[]
}

export type Unavailable = {
  pluginName: string
  message: string
}

export type Directory = {
  revision: number | bigint
  extensions: Extension[]
  errors: Unavailable[]
}

export type Package =
  | { kind: "supported"; root: string; panels: Panel[] }
  | { kind: "unsupported"; version: number | bigint }
  | { kind: "rejected"; message: string }

export type RegisterRequest = {
  plugin: string
  name: string
  package?: Package | null
}

export type UiExtensionsError =
  | { code: "invalid_params"; message: string }
  | { code: "closed"; message: string }
  | { code: "unsupported_version"; version: number | bigint; message: string }
  | { code: "rejected"; message: string }
  | { code: "resource_gone"; message: string }
  | { code: "resource_unavailable"; message: string }

export type ExtensionResourceRequest = {
  generation: string
  path: string
}

export type ResourceStat = {
  total: number | bigint
  mediaType: string
  attachment: boolean
}

export type ExtensionPageRequest = {
  generation: string
  path: string
  offset?: number | bigint | null
  limit?: number | bigint | null
}

export type ResourcePage = {
  offset: number | bigint
  bytes: number | bigint
  total: number | bigint
  mediaType: string
  data: string
}

export interface UiExtensions {
  plugins(): Promise<string[]>
  refusal(request: PluginRequest): Promise<string | null>
  directory(): Promise<Directory>
  /** @throws {UiExtensionsErrorThrown} */
  register(request: RegisterRequest): Promise<void>
  withdraw(request: PluginRequest): Promise<void>
  /** @throws {UiExtensionsErrorThrown} */
  stat(request: ExtensionResourceRequest): Promise<ResourceStat>
  /** @throws {UiExtensionsErrorThrown} */
  read(request: ExtensionPageRequest): Promise<ResourcePage>
}

export type PublishFile = {
  path: string
  mediaType: string
}

export type ResourceRef = {
  sessionId: string
  id: string
}

export type ResourceError =
  | { code: "invalid_params"; message: string }
  | { code: "resource_gone"; message: string }
  | { code: "resource_unavailable"; message: string }
  | { code: "resource_closed"; message: string }

export type ResourceRequest = {
  id: string
}

export type ResourcePageRequest = {
  id: string
  offset?: number | bigint | null
  limit?: number | bigint | null
}

export interface UiResources {
  /** @throws {ResourceErrorThrown} */
  publishFile(request: PublishFile): Promise<ResourceRef>
  /** @throws {ResourceErrorThrown} */
  withdraw(reference: ResourceRef): Promise<void>
  /** @throws {ResourceErrorThrown} */
  stat(request: ResourceRequest): Promise<ResourceStat>
  /** @throws {ResourceErrorThrown} */
  read(request: ResourcePageRequest): Promise<ResourcePage>
}

export type RunProgram = {
  outerCallId: string
  code: string
  context: ToolExecutionContext
}

export type CodeModeError =
  | { code: "invalid_input"; message: string }
  | { code: "closed"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "runtime"; message: string }

export interface CodeModeLine {
  /** @throws {CodeModeErrorThrown} */
  run(request: RunProgram): Promise<import('./plugin.js').ToolResult>
}

export type CodeModeSlotsError =
  | { code: "closed"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "work_failed"; message: string; causeCode?: string | null; causeData?: import('./plugin.js').BridgeJsonValue | null }

export interface CodeModeSlots {
  /** @throws {CodeModeSlotsErrorThrown} */
  run(work: () => import('./plugin.js').BridgeJsonValue | Promise<import('./plugin.js').BridgeJsonValue>, cancelled: () => Promise<void>): Promise<import('./plugin.js').BridgeJsonValue>
}

export type TypeDeclaration = {
  type: string
  description: string
  mode: InputMode
}

export type DeclareRequest = {
  source: string
  guide: string
  types: TypeDeclaration[]
}

export type EventHubError =
  | { code: "duplicate_source"; message: string }
  | { code: "invalid_declaration"; message: string }
  | { code: "invalid_event"; message: string }
  | { code: "invalid_params"; message: string }
  | { code: "limit_reached"; message: string }
  | { code: "subscription_unknown"; message: string }
  | { code: "service_reloading"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "no_caller_row"; message: string }
  | { code: "unknown_source"; message: string }
  | { code: "unknown_type"; message: string }
  | { code: "too_large"; message: string }
  | { code: "storage"; message: string }
  | { code: "transport"; message: string }
  | { code: "failed"; message: string }
  | { code: "session_closed"; message: string }
  | { code: "branch_missing"; message: string }
  | { code: "branch_ended"; message: string }
  | { code: "reloading"; message: string }
  | { code: "rejected"; message: string }
  | { code: "ambiguous"; message: string }
  | { code: "publication_unknown"; message: string }

export type PublishRequest = {
  source: string
  type: string
  id?: string | null
  title?: string | null
  body: string
  attributes?: Record<string, string>
}

export type GoneCode = "branch_missing" | "branch_ended"

export type FailedCode =
  | "session_closed"
  | "branch_missing"
  | "branch_ended"
  | "reloading"
  | "rejected"
  | "ambiguous"
  | "publication_unknown"
  | "transport"
  | "failed"

export type Delivery2 =
  | { status: "delivered"; sessionId: string; branchId: string; subscriptionIds: string[]; inputId: string; sequence: number | bigint; truncated?: boolean | null; repeated?: boolean | null }
  | { status: "gone"; sessionId: string; branchId: string; subscriptionIds: string[]; code: GoneCode }
  | { status: "failed"; sessionId: string; branchId: string; subscriptionIds: string[]; code: FailedCode; message: string }

export type Receipt = {
  eventId: string
  deliveries: Delivery2[]
}

export type TypeReport = {
  type: string
  description: string
  mode: InputMode
}

export type SourceReport = {
  source: string
  guide: string
  types: TypeReport[]
}

export type SourcesReply = {
  sources: SourceReport[]
}

export type Origin2 = "tool" | "client"

export type SubscribeTarget = {
  sessionId?: string
  branchId?: string | null
}

export type SubscribeRequest = {
  origin: Origin2
  types: string[]
  match?: Record<string, string> | null
  target?: SubscribeTarget
  mode?: InputMode | null
}

export type SubscribeReply = {
  subscriptionId: string
}

export type UnsubscribeRequest = {
  sessionId: string
  subscriptionId: string
}

export type ListSubscriptionsRequest = {
  sessionId?: string | null
}

export type Target2 = {
  sessionId: string
  branchId: string
}

export type LastFailure = {
  code: string
  at: string
}

export type Subscription = {
  id: string
  types: string[]
  match?: Record<string, string> | null
  target: Target2
  mode?: InputMode | null
  origin: Origin2
  createdAt: string
  lastFailure?: LastFailure | null
}

export type SubscriptionsReply = {
  subscriptions: Subscription[]
}

export interface EventHub {
  /** @throws {EventHubErrorThrown} */
  declare(request: DeclareRequest): Promise<void>
  /** @throws {EventHubErrorThrown} */
  publish(request: PublishRequest): Promise<Receipt>
  sources(): Promise<SourcesReply>
  /** @throws {EventHubErrorThrown} */
  subscribe(request: SubscribeRequest): Promise<SubscribeReply>
  /** @throws {EventHubErrorThrown} */
  unsubscribe(request: UnsubscribeRequest): Promise<void>
  list(request: ListSubscriptionsRequest): Promise<SubscriptionsReply>
}

export type GoalLineFailure =
  | { InvalidInput: string }
  | { NoGoal: string }
  | { RunNotActive: string }
  | { InUse: string }
  | { Closed: string }
  | { UnknownBranch: string }
  | { InputBlocked: string }
  | { BranchEnded: string }
  | { BranchRefused: { refusal: BranchRefusal; message: string } }
  | { Storage: string }
  | { StorageBusy: string }
  | { PublicationUnknown: string }
  | { Build: string }
  | { Cancelled: string }
  | { Reloading: string }
  | { AmbiguousSubmission: string }
  | { PartialSubmission: string }
  | { Fault: { component: string; message: string } }
  | { Framework: { message: string; plugin?: GoalLineFailure | null } }
  | { Multiple: GoalLineFailure[] }

export type GoalRun =
  | { status: "active" }
  | { status: "stopped"; turnId?: string | null }
  | { status: "unknown" }

export type GoalRunRead = {
  run?: GoalRun | null
} & import('./plugin.js').GoalRead

export type Judge = "model" | "evaluator"

export type Change2 =
  | { op: "set"; objective: string; judge: Judge }
  | { op: "edit"; objective: string }
  | { op: "pause"; run?: number | bigint | null }
  | { op: "resume" }
  | { op: "clear" }
  | { op: "report"; completed: boolean; summary: string }

export interface GoalLine {
  /** @throws {GoalLineFailureThrown} */
  read(): Promise<import('./plugin.js').GoalRead>
  /** @throws {GoalLineFailureThrown} */
  readRun(sequence: number | bigint): Promise<GoalRunRead>
  /** @throws {GoalLineFailureThrown} */
  change(change: Change2): Promise<number | bigint>
}

export type Reason = {
  dimension: string
  detail: string
}

export type OptionSnapshot = {
  providerId: string
  modelId: string
  available: boolean
  reason?: Reason | null
}

export type Effective = {
  providerId: string
  modelId: string
  source: string
}

export type OperationSnapshot = {
  operation: string
  key?: string | null
  available: boolean
  reasons: Reason[]
  default?: OptionSnapshot | null
  effective?: Effective | null
  options: OptionSnapshot[]
}

export type CategorySnapshot = {
  category: string
  available: boolean
  reasons: Reason[]
  operations: OperationSnapshot[]
}

export type Snapshot2 = {
  revision: string
  categories: CategorySnapshot[]
}

export type ModalityTasksError =
  | { code: "invalid_input"; message: string }
  | { code: "invalid_params"; message: string }
  | { code: "not_found"; message: string }
  | { code: "unavailable"; message: string }
  | { code: "modality_unavailable"; message: string }
  | { code: "modality_unknown_operation"; message: string }
  | { code: "modality_invalid_selection"; message: string }
  | { code: "modality_conflict"; message: string }
  | { code: "model_unavailable"; message: string }
  | { code: "default_unavailable"; message: string }
  | { code: "no_default_model"; message: string }
  | { code: "provider_error"; message: string }
  | { code: "realtime_limit"; message: string }
  | { code: "storage_error"; message: string }
  | { code: "operation_interrupted"; message: string }
  | { code: "service_reloading"; message: string }
  | { code: "modality_failed"; message: string }

export type TaskInput = {
  name: string
  media_type: string
  data_base64?: string | null
  node_path?: string | null
}

export type TaskSubmit = {
  category: string
  operation: string
  params?: import('./plugin.js').BridgeJsonValue
  files?: TaskInput[]
  model?: ModelId | null
  node?: string | null
  client_task_id?: string | null
}

export type HostTarget = {
  providerId: string
  modelId: string
}

export type Executor =
  | { kind: "provider"; provider: ModelId; adapter: string }
  | { kind: "host"; node?: string | null; target: HostTarget; confined?: boolean | null }

export type TaskState = "queued" | "running" | "succeeded" | "failed" | "cancelled" | "interrupted"

export type AdapterProgress = {
  fraction?: number | null
  message?: string | null
}

export type ResultFile = {
  name: string
  media_type: string
  bytes: number | bigint
  sha256: string
}

export type TaskResult = {
  files: ResultFile[]
  data?: import('./plugin.js').BridgeJsonValue | null
}

export type TaskError2 = {
  code: string
  message: string
}

export type TaskRecord = {
  version: number
  task_id: string
  client_task_id?: string | null
  session_id?: string | null
  revision: number | bigint
  category: string
  operation: string
  executor: Executor
  params: import('./plugin.js').BridgeJsonValue
  state: TaskState
  remote_handle?: string | null
  progress?: AdapterProgress | null
  result?: TaskResult | null
  error?: TaskError2 | null
  remote_cancel?: string | null
  created_at: string
  updated_at: string
  finished_at?: string | null
}

export type TaskReply = {
  task: TaskRecord
}

export type TaskStatus = {
  task_id: string
}

export type TaskList = {
  state?: string | null
  category?: string | null
  limit?: number | bigint | null
  after?: string | null
}

export type TaskListReply = {
  tasks: TaskRecord[]
  next?: string | null
}

export type TaskWait = {
  task_id: string
  timeout_ms?: number | bigint | null
}

export type TaskCancel = {
  task_id: string
}

export type TaskExport = {
  task_id: string
  name: string
}

export type TaskFileSource = {
  path: string
  image: boolean
}

export type TaskResultQuery = {
  task_id: string
  name: string
  offset?: number | bigint
  length: number | bigint
}

export type TaskResultReply = {
  data_base64: string
  eof: boolean
}

export interface ModalityTasks {
  /** @throws {ModalityTasksErrorThrown} */
  capabilities(cancelled: () => Promise<void>): Promise<Snapshot2>
  /** @throws {ModalityTasksErrorThrown} */
  submit(request: TaskSubmit, cancelled: () => Promise<void>): Promise<TaskReply>
  /** @throws {ModalityTasksErrorThrown} */
  status(request: TaskStatus): Promise<TaskReply>
  /** @throws {ModalityTasksErrorThrown} */
  list(request?: TaskList | null): Promise<TaskListReply>
  /** @throws {ModalityTasksErrorThrown} */
  wait(request: TaskWait, cancelled: () => Promise<void>): Promise<TaskReply>
  /** @throws {ModalityTasksErrorThrown} */
  cancel(request: TaskCancel, cancelled: () => Promise<void>): Promise<TaskReply>
  /** @throws {ModalityTasksErrorThrown} */
  export(request: TaskExport): Promise<TaskFileSource>
  /** @throws {ModalityTasksErrorThrown} */
  result(request: TaskResultQuery, cancelled: () => Promise<void>): Promise<TaskResultReply>
}

export type TargetRequest = {
  category: string
  operation: string
  model?: ModelId | null
}

export type TargetReply =
  | { status: "resolved"; target: ModelId }
  | { status: "unavailable"; reasons: Reason[] }

export type TargetError =
  | { code: "invalid_params"; message: string }
  | { code: "modality_unknown_operation"; message: string }
  | { code: "modality_failed"; message: string }
  | { code: "operation_interrupted"; message: string }
  | { code: "service_reloading"; message: string }

export interface ModalityTargets {
  /** @throws {TargetErrorThrown} */
  resolve(request: TargetRequest, cancelled: () => Promise<void>): Promise<TargetReply>
}

export type RunAction = "list" | "start" | "submit" | "status" | "read" | "control"

export type RunSource = "submit" | "project" | "user"

export type ControlAction = "pause" | "resume" | "stop"

export type Caller2 = {
  sessionId: string
  branchId: string
  callId: string
  cwd: string
}

export type RunRequest = {
  action: RunAction
  name?: string | null
  source?: RunSource | null
  params?: import('./plugin.js').BridgeJsonObject | null
  script?: string | null
  args?: import('./plugin.js').BridgeJsonValue | null
  run_id?: string | null
  call_index?: number | null
  attempt?: number | null
  offset?: number | bigint | null
  control?: ControlAction | null
  cursor?: string | null
  limit?: number | null
  caller: Caller2
}

export interface WorkflowRuns {
  call(request: RunRequest): Promise<import('./plugin.js').BridgeJsonValue>
}

/** What a method returning `Err(AccountError)` throws. */
export type AccountErrorThrown = RustError<"AccountError", "unavailable" | "search_failed" | "invalid_request" | "cancelled" | "reloading" | "failed", AccountError>

/** What a method returning `Err(AdmitError)` throws. */
export type AdmitErrorThrown = RustError<"AdmitError", "denied" | "cancelled" | "closed", AdmitError>

/** What a method returning `Err(AdoptError)` throws. */
export type AdoptErrorThrown = RustError<"AdoptError", "closing" | "envOffline" | "timeline", AdoptError>

/** What a method returning `Err(AgentError)` throws. */
export type AgentErrorThrown = RustError<"AgentError", "InvalidInput" | "InUse" | "Closed" | "UnknownBranch" | "InputBlocked" | "BranchEnded" | "BranchRefused" | "Storage" | "StorageBusy" | "PublicationUnknown" | "Build" | "Cancelled" | "Reloading" | "AmbiguousSubmission" | "PartialSubmission" | "Fault" | "Framework" | "Multiple", undefined>

/** What a method returning `Err(AskQuestionsError)` throws. */
export type AskQuestionsErrorThrown = RustError<"AskQuestionsError", "invalid_input" | "non_interactive" | "cancelled" | "closed", AskQuestionsError>

/** What a method returning `Err(CallChannelError)` throws. */
export type CallChannelErrorThrown = RustError<"CallChannelError", "undeclared" | "gone" | "too_large", CallChannelError>

/** What a method returning `Err(CodeModeError)` throws. */
export type CodeModeErrorThrown = RustError<"CodeModeError", "invalid_input" | "closed" | "cancelled" | "runtime", CodeModeError>

/** What a method returning `Err(CodeModeSlotsError)` throws. */
export type CodeModeSlotsErrorThrown = RustError<"CodeModeSlotsError", "closed" | "cancelled" | "work_failed", CodeModeSlotsError>

/** What a method returning `Err(ContextUsageError)` throws. */
export type ContextUsageErrorThrown = RustError<"ContextUsageError", "not_configured" | "not_ready" | "model" | "read" | "closed" | "reloading", ContextUsageError>

/** What a method returning `Err(DecideError)` throws. */
export type DecideErrorThrown = RustError<"DecideError", "unknown" | "cancelled" | "humanRequired" | "invalidGrant" | "grantFailed" | "closed" | "invalid", DecideError>

/** What a method returning `Err(DecisionError)` throws. */
export type DecisionErrorThrown = RustError<"DecisionError", "cancelled" | "closed", DecisionError>

/** What a method returning `Err(EnvironmentWakeError)` throws. */
export type EnvironmentWakeErrorThrown = RustError<"EnvironmentWakeError", "invalid" | "timeout" | "cancelled" | "failed", EnvironmentWakeError>

/** What a method returning `Err(Error)` throws. */
export type ErrorThrown = RustError<"Error", string, undefined>

/** What a method returning `Err(EventHubError)` throws. */
export type EventHubErrorThrown = RustError<"EventHubError", "duplicate_source" | "invalid_declaration" | "invalid_event" | "invalid_params" | "limit_reached" | "subscription_unknown" | "service_reloading" | "cancelled" | "no_caller_row" | "unknown_source" | "unknown_type" | "too_large" | "storage" | "transport" | "failed" | "session_closed" | "branch_missing" | "branch_ended" | "reloading" | "rejected" | "ambiguous" | "publication_unknown", EventHubError>

/** What a method returning `Err(ExecShellSettingsError)` throws. */
export type ExecShellSettingsErrorThrown = RustError<"ExecShellSettingsError", "invalid" | "conflict" | "unavailable" | "storage", ExecShellSettingsError>

/** What a method returning `Err(ExecutionSettingsError)` throws. */
export type ExecutionSettingsErrorThrown = RustError<"ExecutionSettingsError", "failed" | "cancelled", ExecutionSettingsError>

/** What a method returning `Err(ExternalAgentError)` throws. */
export type ExternalAgentErrorThrown = RustError<"ExternalAgentError", "not_installed" | "auth_required" | "invalid_input" | "unsupported" | "already_running" | "turn_inactive" | "revision_conflict" | "process_failed" | "cleanup_timeout" | "unavailable", ExternalAgentError>

/** What a method returning `Err(FileError)` throws. */
export type FileErrorThrown = RustError<"FileError", "invalid" | "missing_parent" | "too_large" | "rejected" | "io" | "unsynced" | "cancelled" | "closed", FileError>

/** What a method returning `Err(GoalLineFailure)` throws. */
export type GoalLineFailureThrown = RustError<"GoalLineFailure", "InvalidInput" | "NoGoal" | "RunNotActive" | "InUse" | "Closed" | "UnknownBranch" | "InputBlocked" | "BranchEnded" | "BranchRefused" | "Storage" | "StorageBusy" | "PublicationUnknown" | "Build" | "Cancelled" | "Reloading" | "AmbiguousSubmission" | "PartialSubmission" | "Fault" | "Framework" | "Multiple", GoalLineFailure>

/** What a method returning `Err(GuideEntryError)` throws. */
export type GuideEntryErrorThrown = RustError<"GuideEntryError", "invalid_entry" | "duplicate_marker" | "too_large" | "closed", GuideEntryError>

/** What a method returning `Err(GuideObserveError)` throws. */
export type GuideObserveErrorThrown = RustError<"GuideObserveError", "callback", GuideObserveError>

/** What a method returning `Err(HookSourcesError)` throws. */
export type HookSourcesErrorThrown = RustError<"HookSourcesError", "failed" | "cancelled", HookSourcesError>

/** What a method returning `Err(HooksFaceError)` throws. */
export type HooksFaceErrorThrown = RustError<"HooksFaceError", "unknown_source" | "invalid" | "invalid_scope" | "invalid_document" | "user_only" | "conflict" | "unsynced" | "closed" | "cancelled" | "storage", HooksFaceError>

/** What a method returning `Err(HostError)` throws. */
export type HostErrorThrown = RustError<"HostError", "Failed" | "Cancelled", undefined>

/** What a method returning `Err(HostPlatformError)` throws. */
export type HostPlatformErrorThrown = RustError<"HostPlatformError", "invalid" | "invalid_path" | "timed_out" | "output_limit" | "task_unknown" | "task_exists" | "task_running" | "task_ended" | "output_unavailable" | "cancelled" | "closed" | "io" | "isolation_config_invalid" | "isolation_unavailable" | "exec_shell_config_invalid" | "exec_shell_unavailable" | "exec_shell_cwd_unsupported" | "cwd_not_found" | "exec_shell_path_mapping_failed" | "failed", HostPlatformError>

/** What a method returning `Err(ListenAddressesError)` throws. */
export type ListenAddressesErrorThrown = RustError<"ListenAddressesError", "invalid_path", ListenAddressesError>

/** What a method returning `Err(LoopOperationError)` throws. */
export type LoopOperationErrorThrown = RustError<"LoopOperationError", "closed" | "reloading" | "commit", LoopOperationError>

/** What a method returning `Err(McpAppError)` throws. */
export type McpAppErrorThrown = RustError<"McpAppError", "Absent" | "Unsupported" | "NotCallable" | "UnknownServer" | "Unavailable" | "Refused" | "Unknown", undefined>

/** What a method returning `Err(McpError)` throws. */
export type McpErrorThrown = RustError<"McpError", "Settings" | "InvalidId" | "UnknownServer" | "InvalidEntry" | "MoveConflict" | "MovePartial" | "CredentialsAreUserScoped" | "StaleSecretRecord" | "ImportConflict" | "ImportPartial" | "Disabled" | "Unavailable" | "Server" | "Auth" | "Closed" | "Cancelled" | "Worker", undefined>

/** What a method returning `Err(McpFaceError)` throws. */
export type McpFaceErrorThrown = RustError<"McpFaceError", "mcp_invalid_config" | "mcp_settings_conflict" | "mcp_settings_read" | "service_reloading" | "operation_interrupted" | "mcp_local_stdio_disabled" | "mcp_target_not_allowed" | "mcp_target_offline" | "mcp_unavailable", McpFaceError>

/** What a method returning `Err(MemberError)` throws. */
export type MemberErrorThrown = RustError<"MemberError", "agent_not_found" | "member_not_found" | "busy" | "member_closed" | "unavailable" | "invalid_input" | "failed", MemberError>

/** What a method returning `Err(MemberRegistrationError)` throws. */
export type MemberRegistrationErrorThrown = RustError<"MemberRegistrationError", "invalid" | "duplicate" | "closed", MemberRegistrationError>

/** What a method returning `Err(MethodRegistrationError)` throws. */
export type MethodRegistrationErrorThrown = RustError<"MethodRegistrationError", "invalid" | "reserved" | "duplicate" | "closed", MethodRegistrationError>

/** What a method returning `Err(ModalityTasksError)` throws. */
export type ModalityTasksErrorThrown = RustError<"ModalityTasksError", "invalid_input" | "invalid_params" | "not_found" | "unavailable" | "modality_unavailable" | "modality_unknown_operation" | "modality_invalid_selection" | "modality_conflict" | "model_unavailable" | "default_unavailable" | "no_default_model" | "provider_error" | "realtime_limit" | "storage_error" | "operation_interrupted" | "service_reloading" | "modality_failed", ModalityTasksError>

/** What a method returning `Err(ModelPortError)` throws. */
export type ModelPortErrorThrown = RustError<"ModelPortError", "invalid_request" | "model_unavailable" | "cancelled" | "owner_closed" | "failed", ModelPortError>

/** What a method returning `Err(OutputPageError)` throws. */
export type OutputPageErrorThrown = RustError<"OutputPageError", "read" | "unknown" | "unavailable" | "envOffline" | "closed" | "invalidLimit", OutputPageError>

/** What a method returning `Err(PermissionRulesError)` throws. */
export type PermissionRulesErrorThrown = RustError<"PermissionRulesError", "failed" | "cancelled", PermissionRulesError>

/** What a method returning `Err(PermissionUpdateError)` throws. */
export type PermissionUpdateErrorThrown = RustError<"PermissionUpdateError", "conflict" | "closed" | "failed", PermissionUpdateError>

/** What a method returning `Err(PluginFileError)` throws. */
export type PluginFileErrorThrown = RustError<"PluginFileError", "closed" | "cancelled" | "invalid_path" | "invalid_data" | "raw_file_not_versioned_text" | "versioned_text_not_raw" | "rejected" | "unsynced" | "io", PluginFileError>

/** What a method returning `Err(ProcessActivityError)` throws. */
export type ProcessActivityErrorThrown = RustError<"ProcessActivityError", "paused" | "cancelled" | "work_failed", ProcessActivityError>

/** What a method returning `Err(PromptConfigureError)` throws. */
export type PromptConfigureErrorThrown = RustError<"PromptConfigureError", "invalid_input" | "source_failed" | "closed" | "reloading" | "cancelled" | "commit", PromptConfigureError>

/** What a method returning `Err(PromptLoadError)` throws. */
export type PromptLoadErrorThrown = RustError<"PromptLoadError", "unknown" | "cancelled" | "closed" | "failed", PromptLoadError>

/** What a method returning `Err(PromptRegistrationError)` throws. */
export type PromptRegistrationErrorThrown = RustError<"PromptRegistrationError", "duplicate" | "closed" | "fixed", PromptRegistrationError>

/** What a method returning `Err(PromptSettingsError)` throws. */
export type PromptSettingsErrorThrown = RustError<"PromptSettingsError", "failed" | "cancelled", PromptSettingsError>

/** What a method returning `Err(PromptSuggestionSettingsError)` throws. */
export type PromptSuggestionSettingsErrorThrown = RustError<"PromptSuggestionSettingsError", "failed" | "cancelled", PromptSuggestionSettingsError>

/** What a method returning `Err(RecordError)` throws. */
export type RecordErrorThrown = RustError<"RecordError", "invalid" | "conflict" | "corrupt" | "closed" | "busy" | "cancelled" | "storage" | "commit_unknown", RecordError>

/** What a method returning `Err(ReservedMethodsError)` throws. */
export type ReservedMethodsErrorThrown = RustError<"ReservedMethodsError", "reserved", ReservedMethodsError>

/** What a method returning `Err(ResourceError)` throws. */
export type ResourceErrorThrown = RustError<"ResourceError", "invalid_params" | "resource_gone" | "resource_unavailable" | "resource_closed", ResourceError>

/** What a method returning `Err(RouteError)` throws. */
export type RouteErrorThrown = RustError<"RouteError", "noSession" | "sessionClosing" | "sessionReloading" | "sessionUnavailable" | "noLine" | "lineEnded" | "noService" | "notDataFace" | "methodNotRoutable" | "wrongScope" | "owner", RouteError>

/** What a method returning `Err(SchedulerError)` throws. */
export type SchedulerErrorThrown = RustError<"SchedulerError", "schedule_invalid" | "schedule_not_found" | "schedule_conflict" | "invalid_data" | "invalid_params" | "loop_invalid" | "loop_limit" | "loop_not_found" | "session_closed" | "service_reloading" | "service_unavailable" | "io" | "unsynced" | "storage" | "cancelled", SchedulerError>

/** What a method returning `Err(SessionEnvError)` throws. */
export type SessionEnvErrorThrown = RustError<"SessionEnvError", "not_allowed" | "offline" | "last_environment" | "invalid", SessionEnvError>

/** What a method returning `Err(SessionFault)` throws. */
export type SessionFaultThrown = RustError<"SessionFault", "invalidInput" | "inputBlocked" | "closed" | "unknownBranch" | "branchEnded" | "branchRefused" | "storage" | "publicationUnknown" | "build" | "cancelled" | "reloading" | "ambiguousSubmission" | "partialSubmission" | "fault" | "framework" | "multiple", SessionFault>

/** What a method returning `Err(SessionFileFailure)` throws. */
export type SessionFileFailureThrown = RustError<"SessionFileFailure", "not_found" | "invalid" | "too_large" | "node_unavailable" | "cancelled" | "storage", SessionFileFailure>

/** What a method returning `Err(SessionGrantsError)` throws. */
export type SessionGrantsErrorThrown = RustError<"SessionGrantsError", "failed" | "cancelled", SessionGrantsError>

/** What a method returning `Err(SessionInstanceError)` throws. */
export type SessionInstanceErrorThrown = RustError<"SessionInstanceError", "Create" | "NotReady" | "Cleanup", undefined>

/** What a method returning `Err(SessionsError)` throws. */
export type SessionsErrorThrown = RustError<"SessionsError", "rejected" | "no_session" | "session_closing" | "session_reloading" | "session_unavailable" | "no_line" | "no_service" | "not_data_face" | "method_not_routable" | "wrong_scope" | "routed" | "agent_unknown" | "session_closed" | "branch_missing" | "branch_ended" | "reloading" | "future_sequence" | "ambiguous" | "publication_unknown" | "failed", SessionsError>

/** What a method returning `Err(SettingsFaceError)` throws. */
export type SettingsFaceErrorThrown = RustError<"SettingsFaceError", "invalid" | "unknown_source" | "invalid_scope" | "invalid_document" | "user_only" | "conflict" | "rejected" | "unsynced" | "storage" | "closed" | "cancelled", SettingsFaceError>

/** What a method returning `Err(ShellCommandError)` throws. */
export type ShellCommandErrorThrown = RustError<"ShellCommandError", "invalid_title" | "environment" | "closed" | "failed", ShellCommandError>

/** What a method returning `Err(ShutdownError)` throws. */
export type ShutdownErrorThrown = RustError<"ShutdownError", "conflict", ShutdownError>

/** What a method returning `Err(SkillsFaceError)` throws. */
export type SkillsFaceErrorThrown = RustError<"SkillsFaceError", "closed" | "skills_unavailable" | "skills_write_failed" | "skills_conflict" | "skills_sync_failed", SkillsFaceError>

/** What a method returning `Err(StoreError)` throws. */
export type StoreErrorThrown = RustError<"StoreError", "invalid_input" | "in_use" | "closed" | "not_found" | "conflict" | "cancelled" | "storage" | "storage_unavailable", StoreError>

/** What a method returning `Err(StoreFault)` throws. */
export type StoreFaultThrown = RustError<"StoreFault", "invalid" | "closed" | "cancelled" | "storage", StoreFault>

/** What a method returning `Err(SubmitCheckError)` throws. */
export type SubmitCheckErrorThrown = RustError<"SubmitCheckError", "blocked" | "interrupted" | "closed", SubmitCheckError>

/** What a method returning `Err(SubmitCheckRegistrationError)` throws. */
export type SubmitCheckRegistrationErrorThrown = RustError<"SubmitCheckRegistrationError", "duplicate" | "invalid" | "closed", SubmitCheckRegistrationError>

/** What a method returning `Err(TargetError)` throws. */
export type TargetErrorThrown = RustError<"TargetError", "invalid_params" | "modality_unknown_operation" | "modality_failed" | "operation_interrupted" | "service_reloading", TargetError>

/** What a method returning `Err(TaskError)` throws. */
export type TaskErrorThrown = RustError<"TaskError", "read" | "unknown" | "envOffline" | "closed" | "running", TaskError>

/** What a method returning `Err(ToolError)` throws. */
export type ToolErrorThrown = RustError<"ToolError", "invalid" | "duplicate" | "unavailable" | "reloading" | "cancelled" | "execution_failed" | "closed", ToolError>

/** What a method returning `Err(ToolSourcesObserveError)` throws. */
export type ToolSourcesObserveErrorThrown = RustError<"ToolSourcesObserveError", "callback", ToolSourcesObserveError>

/** What a method returning `Err(ToolchainSourceError)` throws. */
export type ToolchainSourceErrorThrown = RustError<"ToolchainSourceError", "invalid" | "failed", ToolchainSourceError>

/** What a method returning `Err(UiExtensionsError)` throws. */
export type UiExtensionsErrorThrown = RustError<"UiExtensionsError", "invalid_params" | "closed" | "unsupported_version" | "rejected" | "resource_gone" | "resource_unavailable", UiExtensionsError>

/** What a method returning `Err(WaitCallError)` throws. */
export type WaitCallErrorThrown = RustError<"WaitCallError", "AlreadyWaiting" | "Reloading", undefined>

/** What a method returning `Err(WaitError)` throws. */
export type WaitErrorThrown = RustError<"WaitError", "read" | "unknown" | "closed" | "timeout", WaitError>

/** What a method returning `Err(WorktreeAssociationError)` throws. */
export type WorktreeAssociationErrorThrown = RustError<"WorktreeAssociationError", "failed", WorktreeAssociationError>

/** What a method returning `Err(WorktreeServiceError)` throws. */
export type WorktreeServiceErrorThrown = RustError<"WorktreeServiceError", "worktree_unavailable" | "worktree_invalid" | "worktree_branch_exists" | "worktree_not_found" | "worktree_in_use" | "worktree_git_failed" | "worktree_store_failed" | "worktree_interrupted" | "start_failed", WorktreeServiceError>

/** The exported services by name: `ctx.use<Services['name']>('name')`. */
export interface Services {
  agentLoop: AgentLoop
  connection: Connection
  inputQueue: InputQueue
  submitChecks: SubmitChecks
  promptSuggestionSettings: PromptSuggestionSettings
  wait: Wait
  contextPreparation: ContextPreparation
  envManifest: EnvManifestService
  sessionEnvironments: SessionEnvironments
  sessionFiles: SessionFiles
  pluginFiles: PluginFiles
  pluginRecords: PluginRecords
  fileStorage: FileStorage
  hookSources: HookSources
  credentialVariables: CredentialVariables
  toolHost: ToolHost
  processActivity: ProcessActivity
  sessionPermissions: SessionPermissions
  sessions: Sessions
  hostPlatform: HostPlatform
  executionSettings: ExecutionSettings
  toolchains: Toolchains
  execShellSettings: ExecShellSettingsService
  reservedMethods: ReservedMethods
  sessionMethods: SessionMethods
  managementMethods: ManagementMethods
  modelProvider: ModelProvider
  providerService: ProviderService
  permissionRules: PermissionRules
  permission: Permission
  approval: Approval
  worktreeAssociations: WorktreeAssociations
  sessionGrants: SessionGrants
  prompt: Prompt
  guideEntries: GuideEntries
  promptSettings: PromptSettings
  sessionLanguage: SessionLanguage
  promptSources: PromptSources
  settings: Settings
  shellSession: ShellSession
  skillsCatalog: SkillsCatalog
  skillsBranch: SkillsBranch
  timelineTree: TimelineTree
  branchLine: BranchLine
  toolSourcesView: ToolSourcesView
  toolRegistry: ToolRegistry
  backgroundExec: BackgroundExec
  questions: Questions
  branchLifecycle: BranchLifecycle
  sessionLifecycle: SessionLifecycle
  dispatcher: Dispatcher
  timeline: Timeline
  partRegistry: PartRegistry
  sessionScope: SessionScope
  sessionLoader: SessionLoader
  timelineContext: TimelineContext
  timelineStore: TimelineStoreFace
  scheduleJobs: ScheduleJobs
  externalTurnSink: ExternalTurnSink
  collaborationSession: CollaborationSession
  collaborationMembers: CollaborationMembers
  collaborationMember: PeerMemberService
  callChannel: CallChannel
  environmentWake: EnvironmentWake
  managedWorktrees: ManagedWorktreesService
  mcpService: McpService
  mcpSession: McpSession
  hooksService: HooksService
  dimAccount: DimAccount
  store: StoreService
  listenAddresses: ListenAddresses
  uiExtensions: UiExtensions
  uiResources: UiResources
  codeModeLine: CodeModeLine
  codeModeSlots: CodeModeSlots
  eventHub: EventHub
  goalLine: GoalLine
  modalityTasks: ModalityTasks
  modalityTargets: ModalityTargets
  workflowRuns: WorkflowRuns
}

/** Services available in process scope. */
export type ProcessServices = {
  callChannel: CallChannel
  codeModeSlots: CodeModeSlots
  collaborationMember: PeerMemberService
  collaborationMembers: CollaborationMembers
  connection: Connection
  credentialVariables: CredentialVariables
  dimAccount: DimAccount
  envManifest: EnvManifestService
  environmentWake: EnvironmentWake
  eventHub: EventHub
  execShellSettings: ExecShellSettingsService
  executionSettings: ExecutionSettings
  externalTurnSink: ExternalTurnSink
  fileStorage: FileStorage
  hooksService: HooksService
  hostPlatform: HostPlatform
  listenAddresses: ListenAddresses
  managedWorktrees: ManagedWorktreesService
  managementMethods: ManagementMethods
  mcpService: McpService
  modalityTargets: ModalityTargets
  modalityTasks: ModalityTasks
  partRegistry: PartRegistry
  pluginFiles: PluginFiles
  pluginRecords: PluginRecords
  processActivity: ProcessActivity
  promptSettings: PromptSettings
  promptSuggestionSettings: PromptSuggestionSettings
  providerService: ProviderService
  reservedMethods: ReservedMethods
  scheduleJobs: ScheduleJobs
  sessionFiles: SessionFiles
  sessionPermissions: SessionPermissions
  sessions: Sessions
  settings: Settings
  skillsCatalog: SkillsCatalog
  store: StoreService
  toolchains: Toolchains
  uiExtensions: UiExtensions
  workflowRuns: WorkflowRuns
  worktreeAssociations: WorktreeAssociations
}

/** Services available in Session scope. */
export type SessionServices = {
  collaborationSession: CollaborationSession
  guideEntries: GuideEntries
  hookSources: HookSources
  mcpSession: McpSession
  permissionRules: PermissionRules
  promptSources: PromptSources
  questions: Questions
  sessionEnvironments: SessionEnvironments
  sessionGrants: SessionGrants
  sessionLanguage: SessionLanguage
  sessionLifecycle: SessionLifecycle
  sessionLoader: SessionLoader
  sessionMethods: SessionMethods
  sessionScope: SessionScope
  submitChecks: SubmitChecks
  timelineStore: TimelineStoreFace
  timelineTree: TimelineTree
  toolHost: ToolHost
  toolRegistry: ToolRegistry
  toolSourcesView: ToolSourcesView
  uiResources: UiResources
}

/** Services available in branch scope. */
export type BranchServices = {
  agentLoop: AgentLoop
  approval: Approval
  backgroundExec: BackgroundExec
  branchLifecycle: BranchLifecycle
  branchLine: BranchLine
  codeModeLine: CodeModeLine
  contextPreparation: ContextPreparation
  dispatcher: Dispatcher
  goalLine: GoalLine
  inputQueue: InputQueue
  modelProvider: ModelProvider
  permission: Permission
  prompt: Prompt
  shellSession: ShellSession
  skillsBranch: SkillsBranch
  timeline: Timeline
  timelineContext: TimelineContext
  wait: Wait
}

/** The data faces a line reaches. */
export type LineFaces = {
  agentLoop: Omit<AgentLoop, 'observe'>
  approval: Omit<Approval, 'admit' | 'prompt'>
  backgroundExec: BackgroundExec
  branchLine: BranchLine
  codeModeLine: CodeModeLine
  contextPreparation: ContextPreparation
  dispatcher: Omit<Dispatcher, 'consume' | 'listen'>
  goalLine: GoalLine
  inputQueue: InputQueue
  modelProvider: Omit<ModelProvider, 'observe'>
  permission: Omit<Permission, 'admitDecision' | 'advise' | 'decide'>
  prompt: Prompt
  shellSession: ShellSession
  skillsBranch: SkillsBranch
  timeline: Timeline
  timelineContext: TimelineContext
  wait: Wait
}

/** The data faces a Session reaches. */
export type SessionFaces = {
  collaborationSession: CollaborationSession
  guideEntries: Omit<GuideEntries, 'observe' | 'register'>
  hookSources: Omit<HookSources, 'read'>
  mcpSession: McpSession
  permissionRules: Omit<PermissionRules, 'rules'>
  promptSources: Omit<PromptSources, 'load' | 'register'>
  questions: Omit<Questions, 'askInteractive'>
  sessionEnvironments: SessionEnvironments
  sessionGrants: Omit<SessionGrants, 'read'>
  sessionLanguage: SessionLanguage
  sessionLoader: SessionLoader
  timelineStore: Omit<TimelineStoreFace, 'commits'>
  timelineTree: Omit<TimelineTree, 'create' | 'resolveExisting'>
  toolHost: Omit<ToolHost, 'execute' | 'resolveWrite'>
  toolRegistry: Omit<ToolRegistry, 'adopt' | 'claim' | 'register' | 'resolveWrite' | 'run'>
  toolSourcesView: Omit<ToolSourcesView, 'observe'>
  uiResources: Omit<UiResources, 'publishFile' | 'withdraw'>
}

/** One call a route resolves: `service` and `method` name a data face and one of its methods, and `args` are that method's parameters. */
type Call<Faces, Address> = {
  [S in keyof Faces]: {
    [M in keyof Faces[S]]: Address & {
      service: S
      method: M
      args: Faces[S][M] extends (...args: infer A) => unknown ? A : never
    }
  }[keyof Faces[S]]
}[keyof Faces]

/** A call to one of the caller's own Session's lines. */
export type LineCall = Call<LineFaces, { lineId: string; sessionId?: never }>

/** A call to one of the caller's own Session's data faces. */
export type SessionCall = Call<SessionFaces, { lineId?: never; sessionId?: never }>

/** A call through Agents: a Session's face, or one of its lines' faces. A Session
 * face takes no `lineId`. */
export type SessionsCall =
  | Call<LineFaces, { sessionId: string; lineId: string }>
  | Call<SessionFaces, { sessionId: string; lineId?: never }>

/** The reply of one call: the target method's own return type. */
export type ReplyOf<C> = C extends { service: infer S; method: infer M }
  ? S extends keyof (LineFaces & SessionFaces)
    ? M extends keyof (LineFaces & SessionFaces)[S]
      ? Awaited<
          (LineFaces & SessionFaces)[S][M] extends (...args: never[]) => infer R ? R : never
        >
      : never
    : never
  : never

/** What a routed call answers: a method that replies nothing reaches the caller as `null`, while a direct call to it returns `undefined`. */
export type RoutedReply<C> = ReplyOf<C> extends void ? null : ReplyOf<C>

/** A Session's own faces, typed per operation: `service` and `method` choose the reply. */
export interface SessionScope {
  call<C extends SessionCall>(call: C): Promise<RoutedReply<C>>
  lineCall<C extends LineCall>(call: C): Promise<RoutedReply<C>>
  keep<T extends import('./plugin.js').BridgeJsonValue>(work: () => T | Promise<T>): Promise<T>
  keep(work: () => void | Promise<void>): Promise<null>
}

export interface ProcessActivity {
  keep<T extends import('./plugin.js').BridgeJsonValue>(work: () => T | Promise<T>): Promise<T>
  keep(work: () => void | Promise<void>): Promise<null>
}

export interface CodeModeSlots {
  run<T extends import('./plugin.js').BridgeJsonValue>(work: () => T | Promise<T>, cancelled: () => Promise<void>): Promise<T>
  run(work: () => void | Promise<void>, cancelled: () => Promise<void>): Promise<null>
}

export interface ManagementMethods {
  register<T extends import('./plugin.js').MethodReply<unknown>>(namespace: string, declarations: MethodDecl[], call: (call: ForeignMethodCall) => Promise<T & import('./plugin.js').CheckedData<T>> | (T & import('./plugin.js').CheckedData<T>)): Promise<void>
  progress<T>(callId: string, data: T & import('./plugin.js').CheckedData<T>): Promise<void>
}

export interface SessionMethods {
  register<T extends import('./plugin.js').SessionMethodReply<unknown>>(namespace: string, declarations: MethodDecl[], call: (call: import('./plugin.js').SessionMethodCall) => Promise<T & import('./plugin.js').CheckedData<T>> | (T & import('./plugin.js').CheckedData<T>)): Promise<void>
  progress<T>(callId: string, data: T & import('./plugin.js').CheckedData<T>): Promise<void>
}

export interface Sessions {
  call<C extends SessionsCall>(request: C): Promise<RoutedReply<C>>
}

export type InputAppliedData = {
  input_id: string
  mode?: InputMode
}

export type InputConsumedData = {
  input_id: string
}

export type InputDeletedData = {
  input_id: string
}

export type InterruptScope = "turn" | "branch"

export type StopInterruptData = {
  reason: string
  scope: InterruptScope
}

export type ApprovalRespondData = {
  approval_id: string
  decision: ApprovalDecision
  reason?: string
}

export type ApprovalCancelledData = {
  approval_id: string
  reason: string
}

export type PermissionChangedData = {
  policy: import('./plugin.js').PermissionPolicy
}

export type ExecStartedData = {
  turn_id: string
  request_id: string
  call_id: string
  task_id: string
  description: string
  title?: string
  output_path: string
  env?: string
}

export type TurnStartData = {
  turn_id: string
}

export type TurnOutcome =
  | { status: "completed"; reason: string }
  | { status: "failed"; error: string }
  | { status: "cancelled"; reason: string }

export type TurnEndData = {
  turn_id: string
} & TurnOutcome

export type PromptReference = {
  timeline: string
  revision: string
}

export type PromptChangeReason = "initialize" | "refresh"

export type PromptChange =
  | { op: "set"; entry: PromptEntry }
  | { op: "revoke"; source: string; scope: PromptScope }

export type PromptChangedData = {
  timeline: string
  revision: string
  previous?: PromptReference
  reason: PromptChangeReason
  changes: PromptChange[]
  inputs?: string[]
}

export type PromptConfigureControlData = {
  operation_id: string
}

export type ContextConfiguredData = {
  timeline: string
  revision: string
  previous?: PromptReference
  prompt?: PromptReference
  settings: ModelConfiguration
  system?: SystemPrompt
  system_source?: string
}

export type ContextScopeStatus = "started" | "ended"

export type ContextScopeData = {
  scope: PromptScope
  status: ContextScopeStatus
}

export type ProviderOutputBudgetFacts = {
  inputTokens: number
  contextWindow: number
  requestedMaxTokens: number
  allowedMaxTokens: number
  ratio: number
}

export type FailureChain = {
  from_request_id: string
  attempts: number
  waited_ms: number | bigint
}

export type ContextPrepareData = {
  turn_id: string
  request_id: string
  through: number | bigint
  request: ModelRequest
  configuration?: PromptReference
  prompt?: PromptReference
  recovery?: ProviderOutputBudgetFacts
  failure_chain?: FailureChain
}

export type ContextCompactData = Record<string, never>

export type CompactionTrigger = "threshold" | "provider_output_budget_exhausted" | "manual"

export type ContextCompactionStartData = {
  turn_id?: string
  request_id?: string
  command?: number | bigint
  through: number | bigint
  trigger: CompactionTrigger
  strategy: string
}

export type CompactionReason = "auto" | "manual"

export type InsufficientSpacePartName = "systemPrompt" | "tools" | "appendedMessages" | "keyedBaseline" | "pinnedInputs" | "digest" | "summary"

export type InsufficientSpacePart = {
  part: InsufficientSpacePartName
  tokens: number
}

export type InsufficientSpace = {
  parts: InsufficientSpacePart[]
}

export type CompactionStrategyRecord = {
  kind: string
} & import('./plugin.js').BridgeJsonObject

export type CompactionDiagnosticsRecord = {
  reason: CompactionReason
  trigger: CompactionTrigger
  retainFrom?: string
  retainLimit?: string
  estimatedInputTokens: number
  estimatedOutputTokens?: number
  entriesReplaced: number | bigint
  modelCallCount: number | bigint
  durationMs: number | bigint
  modelUsage?: import('./plugin.js').ProviderUsage
  insufficientSpace?: InsufficientSpace
  strategy: CompactionStrategyRecord
}

export type ContextBaselineEntry = {
  key: string
  sourceEvent: string
  message: Message
}

export type ReplacementParts = {
  strategy: number | bigint
  digest: number | bigint
}

export type DigestEntries = {
  entries: import('./plugin.js').ToolEffect[]
  dropped: boolean
}

export type ContextCompactionResult =
  | { status: "completed"; retain_from: string; replacement: Message[]; strategy: string; diagnostics: CompactionDiagnosticsRecord; context_baseline?: ContextBaselineEntry[]; replacement_parts?: ReplacementParts; pinned_inputs?: string[]; digest_entries?: DigestEntries }
  | { status: "skipped"; reason: string; diagnostics: CompactionDiagnosticsRecord }
  | { status: "failed"; error: string; diagnostics?: CompactionDiagnosticsRecord }
  | { status: "cancelled"; reason: string }

export type ContextCompactionData = {
  turn_id?: string
  request_id?: string
  command?: number | bigint
  start?: number | bigint
  through: number | bigint
} & ContextCompactionResult

export type ContextBudgetData = {
  turn_id: string
  request_id: string
  boundary?: string
  estimatedInputTokens: number
  baselineSource: BaselineSource
  baselinePromptTokens?: number
  deltaTokens?: number
  contextWindow: number
  outputTokens: number
}

export type ModelCallData = {
  turn_id: string
  request_id: string
  request: ModelRequest
  configuration?: PromptReference
  prompt?: PromptReference
  failure_chain?: FailureChain
}

export type ModelUsageData = {
  turn_id: string
  request_id: string
  usage: import('./plugin.js').ProviderUsage
}

export type StepData = {
  turn_id: string
  request_id: string
}

export type ModelStartData = StepData

export type DeltaData = {
  turn_id: string
  request_id: string
  delta: string
}

export type ThinkingData = DeltaData

export type TextData = DeltaData

export type ToolUseStartData = {
  turn_id: string
  request_id: string
  call_id: string
  name: string
}

export type ToolUseData = {
  turn_id: string
  request_id: string
  call: { id: string; name: string; input: { [key: string]: unknown } }
}

export type ModelContentData = {
  turn_id: string
  request_id: string
  content: MessagePart[]
  response_output?: ProviderResponseOutput
}

export type FinishReason = "end_turn" | "tool_use" | "stop_sequence"

export type ProviderPresentation = {
  source: string
  reason: string
  serverMessage?: string
  requestId?: string
  action?: string
}

export type ModelFailure = {
  kind: ModelFailureKind
  status?: number
  providerCode?: string
  requestId?: string
  reason?: string
  cause?: string[]
  attempts: number
  waitedMs: number | bigint
  retryAfterMs?: number | bigint
  retryForbidden?: boolean
  retried?: boolean
  thinkingPartId?: string
}

export type ModelOutputOutcome =
  | { status: "completed"; finish_reason: FinishReason }
  | { status: "failed"; error: string; budget?: ProviderOutputBudgetFacts; presentation?: ProviderPresentation; failure?: ModelFailure }
  | { status: "cancelled"; reason: string }

export type ModelOutputEndData = {
  turn_id: string
  request_id: string
} & ModelOutputOutcome

export type ProviderToolOutput = {
  callId: string
  name: string
  input: import('./plugin.js').BridgeJsonObject
  output: import('./plugin.js').BridgeJsonObject
  isError: boolean
}

export type ProviderToolData = {
  turn_id: string
  request_id: string
  call: ProviderToolOutput
}

export type SourceReference = {
  id: string
  url: string
  title?: string
  providerMetadata?: import('./plugin.js').BridgeJsonObject
}

export type SourceData = {
  turn_id: string
  request_id: string
  source: SourceReference
}

export type ToolCallData = {
  turn_id: string
  request_id: string
  calls: ({ id: string; name: string; input: { [key: string]: unknown } })[]
}

export type ToolStartData = {
  turn_id: string
  request_id: string
  call_event_id: string
  call_id: string
}

export type ToolCompletedData = {
  turn_id: string
  request_id: string
  call_id: string
  result: import('./plugin.js').ToolResult
  call_event_id: string
}

export type ToolCallResult = {
  call_id: string
  result: import('./plugin.js').ToolResult
}

export type ToolResultData = {
  turn_id: string
  request_id: string
  call_event_id?: string
  results: ToolCallResult[]
}

export type BranchCreateAt =
  | { kind: "sequence"; sequence: number | bigint }
  | { kind: "create" }

export type BranchCreateData = {
  at: BranchCreateAt
  source: BranchSource
  branch: string
  prompt: string
  title?: string
  creation_key?: string
  replace?: boolean
}

export type BranchStartData = {
  parent?: string
  createEvent?: number | bigint
}

export type BranchResumeData = Record<string, never>

export type BranchCreateFailedData =
  | { status: "failed"; branch: string; createEvent: number | bigint; error: string }
  | { status: "cancelled"; branch: string; createEvent: number | bigint; reason: string }

export type BranchEndedData = {
  branch: string
  endEvent: number | bigint
  source: BranchSource
  ancestor?: string
}

export type BranchDefaultData = {
  branch: string
  from?: string
  source: BranchSource
}

export type CollaborationTarget =
  | { kind: "agent"; agent_id: string }
  | { kind: "temporary"; profile: import('./plugin.js').AgentProfile }
  | { kind: "member"; agent_id: string; session_id: string }

export type CollaborationRequestData = {
  turn_id: string
  request_id: string
  call_id: string
  target: CollaborationTarget
  prompt: string
  title?: string
}

export type CollaborationPeerData = {
  turn_id: string
  request_id: string
  call_id: string
  agent_id: string
  session_id: string
}

export type CollaborationMessageData = {
  turn_id: string
  request_id: string
  call_id: string
  agent_id: string
  session_id: string
  mode: CollaborationMessageMode
  content: string
}

export type CollaborationCancelOutcome = "cancelled" | "idle"

export type CollaborationErrorCode = "invalid_input" | "agent_not_found" | "member_create_failed" | "team_member_not_found" | "busy" | "member_closed" | "interrupted" | "closed"

export type CollaborationDelivery =
  | { status: "ok"; agent_id: string; session_id: string; input_event_id?: string; outcome?: CollaborationCancelOutcome }
  | { status: "error"; error: CollaborationErrorCode }

export type CollaborationDeliveredData = {
  op_event_id: string
} & CollaborationDelivery

export type CollaborationResultData = {
  request_event_id: string
  agent_id: string
  session_id: string
  last_turn_id?: string
  text: string
} & CollaborationOutcome

export type SessionForkedData = Record<string, never>

export type InputAttachmentRef = {
  blockIndex: number | bigint
  fileId: string
  name: string
  mediaType?: string
  bytes: number | bigint
}

export type ReferencedAttachments = {
  inputId: string
  attachments: InputAttachmentRef[]
}

export type SteerCandidateAttachments = {
  withdrawId: string
  attachments: InputAttachmentRef[]
}

export type ReviewOutcome = "allow" | "deny" | "require_user_approval" | "fallback"

export type ReviewRisk = "low" | "medium" | "high"

export type AutoReviewDecisionRecord = {
  callId?: string
  toolName: string
  outcome: ReviewOutcome
  reason: string
  risk?: ReviewRisk
  model?: ModelId
  decisionModel?: ModelId
  usage?: import('./plugin.js').ProviderUsage
}

export type GoalEventState =
  | { kind: "active" }
  | { kind: "paused"; text: string }
  | { kind: "completed"; text: string }
  | { kind: "blocked"; text: string }
  | { kind: "none" }

export type GoalEventJudge = "model" | "evaluator"

export type GoalStateData = {
  schema: string
  operation: string
  objective: string | null
  state: GoalEventState
  judge: GoalEventJudge
  input_id: string | null
}

export type BranchExternalCursor = {
  dimSessionId: string
  dimBranchId: string
  externalSessionId: string
  resumeToken?: string
}

export type HostConfigCreatedData = {
  appendBytes: number | bigint | null
}

export type HostConfigOrigin = "created" | "update" | "text"

export type InstructionMode = "auto" | "off"

export type HostConfigSettings = {
  tools?: string[]
  origin?: HostConfigOrigin
  appendSystemPrompt?: string
  basePrompt?: string
  skillsInstructions?: string
  skills?: string[]
  projectInstructions?: InstructionMode
  userInstructions?: InstructionMode
  projectGeneration?: number | bigint
  userGeneration?: number | bigint
}

export type HostConfigUpdatedData = {
  settings: HostConfigSettings
  creation: HostConfigCreatedData | null
}

export type HostConfigAdoptedData = {
  separated: boolean
  version: number | bigint
  tools: string[] | null
  skills?: string[]
}

export type TimelinePosition = {
  branch_id: string
  sequence: number | bigint
}

export type PromptEntryReference = {
  source: string
  scope: PromptScope
  event_id: string
  element_index: number | bigint
}

export type PromptRecoveryState = {
  entries: PromptEntryReference[]
  revision: PromptReference | null
  system_revision: PromptReference | null
}

export type PromptStateRecoveredData = {
  schema: string
  changed_through: TimelinePosition | null
  state: PromptRecoveryState
}

export type ContextUsageCoveredData = {
  schema: string
  result_id: string
  source_through: number | bigint
}

export type ContextUsageRecoveredData = import('./plugin.js').BridgeJsonObject & {
  schema: string
  source_through: number | bigint
}

export type PortableImportProvenanceData = {
  formatVersion: number | bigint
  source: string
  importedEventCount: number | bigint
  meaning: string
  sourceSessionId?: string
  sourceBranchId?: string
  cutSeq?: number | bigint
  exportedAtMs?: number | bigint
}

export type MigrationImportProvenanceData = {
  version: number | bigint
  source: string
  sourceId: string
  meaning: string
}

export type ImportProvenanceData = PortableImportProvenanceData | MigrationImportProvenanceData

export type LegacyMigrationProvenanceData = {
  version: number | bigint
  source: string
  sourceSessionId: string
  meaning: string
}

export type BranchEventEnvelope = {
  id: string
  sequence: number | bigint
  create_at: number | bigint
  tags?: string[]
  parent_call_id?: string
}

export type CoreBranchEvent =
  | (BranchEventEnvelope & { type: "input"; name: "message"; data: InputMessageData })
  | (BranchEventEnvelope & { type: "input"; name: "applied"; data: InputAppliedData })
  | (BranchEventEnvelope & { type: "input"; name: "consumed"; data: InputConsumedData })
  | (BranchEventEnvelope & { type: "input"; name: "withdraw"; data: InputWithdrawData })
  | (BranchEventEnvelope & { type: "input"; name: "deleted"; data: InputDeletedData })
  | (BranchEventEnvelope & { type: "stop"; name: "interrupt"; data: StopInterruptData })
  | (BranchEventEnvelope & { type: "approval"; name: "request"; data: ApprovalRequestData })
  | (BranchEventEnvelope & { type: "approval"; name: "respond"; data: ApprovalRespondData })
  | (BranchEventEnvelope & { type: "approval"; name: "cancelled"; data: ApprovalCancelledData })
  | (BranchEventEnvelope & { type: "permission"; name: "changed"; data: PermissionChangedData })
  | (BranchEventEnvelope & { type: "exec"; name: "started"; data: ExecStartedData })
  | (BranchEventEnvelope & { type: "exec"; name: "ended"; data: ExecEndedData })
  | (BranchEventEnvelope & { type: "turn"; name: "start"; data: TurnStartData })
  | (BranchEventEnvelope & { type: "turn"; name: "end"; data: TurnEndData })
  | (BranchEventEnvelope & { type: "prompt"; name: "changed"; data: PromptChangedData })
  | (BranchEventEnvelope & { type: "prompt"; name: "configure-request"; data: PromptConfigureControlData })
  | (BranchEventEnvelope & { type: "prompt"; name: "configure-result"; data: PromptConfigureControlData })
  | (BranchEventEnvelope & { type: "context"; name: "configured"; data: ContextConfiguredData })
  | (BranchEventEnvelope & { type: "context"; name: "scope"; data: ContextScopeData })
  | (BranchEventEnvelope & { type: "context"; name: "prepare"; data: ContextPrepareData })
  | (BranchEventEnvelope & { type: "context"; name: "compact"; data: ContextCompactData })
  | (BranchEventEnvelope & { type: "context"; name: "compaction-start"; data: ContextCompactionStartData })
  | (BranchEventEnvelope & { type: "context"; name: "compaction"; data: ContextCompactionData })
  | (BranchEventEnvelope & { type: "context"; name: "budget"; data: ContextBudgetData })
  | (BranchEventEnvelope & { type: "model"; name: "call"; data: ModelCallData })
  | (BranchEventEnvelope & { type: "model"; name: "usage"; data: ModelUsageData })
  | (BranchEventEnvelope & { type: "step"; name: "model-start"; data: ModelStartData })
  | (BranchEventEnvelope & { type: "step"; name: "thinking"; data: ThinkingData })
  | (BranchEventEnvelope & { type: "step"; name: "text"; data: TextData })
  | (BranchEventEnvelope & { type: "step"; name: "tool-use-start"; data: ToolUseStartData })
  | (BranchEventEnvelope & { type: "step"; name: "tool-use"; data: ToolUseData })
  | (BranchEventEnvelope & { type: "step"; name: "model-content"; data: ModelContentData })
  | (BranchEventEnvelope & { type: "step"; name: "model-output-end"; data: ModelOutputEndData })
  | (BranchEventEnvelope & { type: "step"; name: "provider-tool"; data: ProviderToolData })
  | (BranchEventEnvelope & { type: "step"; name: "source"; data: SourceData })
  | (BranchEventEnvelope & { type: "step"; name: "tool-call"; data: ToolCallData })
  | (BranchEventEnvelope & { type: "step"; name: "tool-start"; data: ToolStartData })
  | (BranchEventEnvelope & { type: "step"; name: "tool-completed"; data: ToolCompletedData })
  | (BranchEventEnvelope & { type: "step"; name: "tool-result"; data: ToolResultData })
  | (BranchEventEnvelope & { type: "branch"; name: "create"; data: BranchCreateData })
  | (BranchEventEnvelope & { type: "branch"; name: "start"; data: BranchStartData })
  | (BranchEventEnvelope & { type: "branch"; name: "resume"; data: BranchResumeData })
  | (BranchEventEnvelope & { type: "branch"; name: "create-failed"; data: BranchCreateFailedData })
  | (BranchEventEnvelope & { type: "branch"; name: "end"; data: BranchEndData })
  | (BranchEventEnvelope & { type: "branch"; name: "ended"; data: BranchEndedData })
  | (BranchEventEnvelope & { type: "branch"; name: "default"; data: BranchDefaultData })
  | (BranchEventEnvelope & { type: "collaboration"; name: "request"; data: CollaborationRequestData })
  | (BranchEventEnvelope & { type: "collaboration"; name: "cancel"; data: CollaborationPeerData })
  | (BranchEventEnvelope & { type: "collaboration"; name: "close"; data: CollaborationPeerData })
  | (BranchEventEnvelope & { type: "collaboration"; name: "message"; data: CollaborationMessageData })
  | (BranchEventEnvelope & { type: "collaboration"; name: "delivered"; data: CollaborationDeliveredData })
  | (BranchEventEnvelope & { type: "collaboration"; name: "result"; data: CollaborationResultData })
  | (BranchEventEnvelope & { type: "session"; name: "forked"; data: SessionForkedData })

export type BuiltinExtensionBranchEvent =
  | (BranchEventEnvelope & { type: "attachments"; name: "referenced"; data: ReferencedAttachments; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "attachments"; name: "steer-candidate"; data: SteerCandidateAttachments; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "auto-review"; name: "decision"; data: AutoReviewDecisionRecord; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "goal"; name: "state"; data: GoalStateData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "external_agent"; name: "cursor"; data: BranchExternalCursor; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "host-config"; name: "created"; data: HostConfigCreatedData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "host-config"; name: "updated"; data: HostConfigUpdatedData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "host-config"; name: "adopted"; data: HostConfigAdoptedData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "prompt-state"; name: "recovered"; data: PromptStateRecoveredData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "context-usage"; name: "covered"; data: ContextUsageCoveredData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "context-usage"; name: "recovered"; data: ContextUsageRecoveredData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "import"; name: "imported"; data: ImportProvenanceData; context_render?: boolean; context_state?: boolean })
  | (BranchEventEnvelope & { type: "migration"; name: "imported"; data: LegacyMigrationProvenanceData; context_render?: boolean; context_state?: boolean })

export type KnownBranchEvent = CoreBranchEvent | BuiltinExtensionBranchEvent

export type ReservedEventDomain = CoreBranchEvent['type']

type InvalidEventSegment = '' | `${string}/${string}` | `${string}*${string}`

export type CustomBranchEvent<
  Domain extends string,
  Name extends string,
  Data = import('./plugin.js').BridgeJsonObject,
> = Domain extends ReservedEventDomain | InvalidEventSegment
  ? never
  : Name extends InvalidEventSegment
    ? never
    : BranchEventEnvelope & {
        type: Domain
        name: Name
        data: Data
        context_render?: boolean
        context_state?: boolean
      }
