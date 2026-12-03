import type { AgentEvent, JsonValue, JsonObject } from "./client-protocol.js";
export type { AgentEvent, JsonValue, JsonObject } from "./client-protocol.js";
/** Named services implemented by Dim's App Server. No runtime code is exported. */
export type FileError = 'closed' | 'exists' | 'invalid_data' | 'invalid_path' | 'internal' | 'io' | 'locked';
export type FileResult<T> = { ok: true; value: T } | { ok: false; error: FileError };

export type FileKind = 'file' | 'directory' | 'other';
/** One entry of `FileScope.list`: a path relative to the authorized root, ready
 * for another operation, and what it is without following links. */
export interface FileEntry { name: string; kind: FileKind }

export interface FileLease {
  read(): Promise<FileResult<string | null>>;
  replace(text: string): Promise<FileResult<null>>;
  backup(suffix: string): Promise<FileResult<null>>;
  /** The raw file, envelope included, up to 8 MiB; null when absent. Text
   * files are read as their stored envelope bytes. */
  readBytes(): Promise<FileResult<Uint8Array | null>>;
  /** Replaces the file with raw bytes, up to 8 MiB, atomically. No envelope. */
  replaceBytes(bytes: Uint8Array): Promise<FileResult<null>>;
}

export interface FileScope {
  writeStream(name: string, next: () => Uint8Array | null | Promise<Uint8Array | null>): Promise<FileResult<null>>;
  directory(name: string): Promise<FileResult<string>>;
  openRead(name: string): Promise<FileResult<Awaited<ReturnType<FsHost["openRead"]>> | null>>;
  withLock<T>(path: string, work: (file: FileLease) => T | Promise<T>, cancelled?: Promise<void>): Promise<FileResult<T>>;
  /** One level of the directory `prefix`, sorted, never entering a directory
   * entry and never listing the root itself. */
  list(prefix: string): Promise<FileResult<FileEntry[]>>;
  /** Removes a file, or a directory and everything beneath it; `locked` while
   * a lease holds it or a file beneath it. */
  remove(name: string): Promise<FileResult<null>>;
  quiesce(): null;
  close(): Promise<null>;
}

export interface PluginFiles {
  open(): Promise<FileScope>;
}

/** JSON data carried by the native bridge. Integers outside JavaScript's safe range
 * arrive as bigint; sending back bigint requires a signed or unsigned 64-bit value.
 * Numbers must be finite. This is not the external client's JSON encoding. */
export type BridgeJsonValue = null | boolean | number | bigint | string | BridgeJsonValue[] | BridgeJsonObject;
export type BridgeJsonObject = { [key: string]: BridgeJsonValue };

/** Project roots are process-local numbers, not durable identities. */
export type SettingsScope = 'user' | { project: number };
export interface SettingsSnapshot { revision: string; document: JsonObject }
export type SettingsErrorCode = 'unknown_source' | 'invalid_scope' | 'invalid_document' |
  'user_only_field' | 'conflict' | 'unsynced' | 'failed' | 'closed' | 'cancelled';
export type SettingsResult<T> = { ok: true; value: T } |
  { ok: false; error: { code: SettingsErrorCode; message: string } };

/** A JSON Schema source: `schema` is draft 2020-12 with an object root; `userOnly` lists
 * JSON Pointers to members only the user changes. */
export interface SourceDeclaration {
  source: string; userFile: string; projectFile?: string; schema: JsonObject; userOnly?: string[];
}

/** Process service `settings`. */
export interface Settings {
  declaredBy(request: { instanceId: string }): SourceDeclaration[];
  /** Registers a source for as long as the calling row is loaded; its documents stay in the
   * home when the row unloads. Rejects (failing the caller's apply) when the declaration is
   * invalid or its name or a file is registered already. Call it from a row's own `apply`. */
  register(declaration: SourceDeclaration): Promise<void>;
  read(request: { source: string; scope: SettingsScope }): Promise<SettingsResult<SettingsSnapshot>>;
  update(request: { source: string; scope: SettingsScope; expectedRevision: string; document: JsonObject }): Promise<SettingsResult<SettingsSnapshot>>;
  projects(request: Record<string, never>): SettingsResult<{ projects: { root: number; cwd: string }[] }>;
}

export type TitleSource = 'auto' | 'manual';
export interface Title { text: string; source: TitleSource }
/** `revision` counts committed title writes; 0 means never written. */
export interface SessionMetadataSnapshot { revision: number; title: Title | null }
export type SessionMetadataResult<T> = { ok: true; value: T } |
  { ok: false; error: { code: 'conflict' | 'not_found' | 'storage'; message: string } };
/** Process service `sessionMetadata`, provided by SessionStore. `setTitle` is handed over
 * when the host receives it: a lost reply neither cancels nor undoes it, so read again. */
export interface SessionMetadata {
  read(request: { sessionId: string }): Promise<SessionMetadataResult<SessionMetadataSnapshot>>;
  setTitle(request: { sessionId: string; expectedRevision: number; title: Title | null }):
    Promise<SessionMetadataResult<{ revision: number }>>;
}

export interface ModelId { providerId: string; modelId: string }
export interface ProviderUsage {
  promptTokens: number; completionTokens: number; totalTokens: number;
  cacheReadTokens?: number; cacheWriteTokens?: number;
  /** The part of `completionTokens` spent thinking, already inside it and
   * in `totalTokens`. It is the count the protocol adapter gives: absent
   * when the adapter gives none, and zero when Gemini or a Responses adapter
   * reads a missing field as zero, as it does for the cached count. */
  reasoningTokens?: number;
  cost?: number; currency?: string;
}
/** The model owner's process service; credentials and request lifetime stay with it. */
export interface ProviderService {
  /** The model a request resolves to, with the model's declared defaults. */
  resolve(request: { explicit?: ModelId | null; cwd?: string | null }): Promise<JsonObject>;
  /** Applies a per-field preference patch to an adopted configuration. */
  preferences(request: { current: JsonObject; update: JsonObject }): Promise<JsonObject>;
  /** One snapshot of the candidates, the default target and the modality candidates. */
  selectable(request: Record<string, never>): Promise<JsonObject>;
  /** Resolving or rejecting `cancelled` cancels and joins the original call. */
  invoke(request: ProviderInvokeRequest, cancelled?: () => Promise<void>): Promise<ProviderInvokeReply>;
  prepareStartup(request: JsonObject): Promise<JsonObject>;
  retainStartup(request: JsonObject): Promise<void>;
  releaseStartup(request: JsonObject): Promise<void>;
  mediaRoute(request: JsonObject): Promise<JsonObject>;
  credential(request: JsonObject): Promise<JsonObject>;
}

export type ModalityTargetReply =
  { status: 'resolved'; target: ModelId } |
  { status: 'unavailable'; reasons: { dimension: string; detail: string }[] };
export interface ModalityTargetError extends Error {
  code: 'invalid_params' | 'modality_unknown_operation' | 'modality_failed' |
    'operation_interrupted' | 'service_reloading';
}
/** Process service `modalityTargets`; current operation selection, without credentials or execution. */
export interface ModalityTargets {
  resolve(request: { category: string; operation: string; model?: ModelId | null }, cancelled?: () => Promise<void>): Promise<ModalityTargetReply>;
}

export type PermissionPreset = 'read-only' | 'workspace-write' | 'full-access';
/** Session command-rule read; the owner checks the current user source on each call. */
export type CommandRule = { command: string; match: 'exact' | 'prefix'; decision: 'allow' | 'deny' }
export type CommandRulesReply = { rules: CommandRule[] }
export interface CommandRulesError extends Error { code: 'unavailable' | 'cancelled' }
export interface CommandRules { read(request: Record<string, never>): Promise<CommandRulesReply> }

/** Model configuration's existing serde form; numeric fields are finite numbers. */
export interface ModelConfig {
  temperature?: number; maxTokens?: number; topP?: number; topK?: number;
  stopSequences?: string[];
  reasoning?: {
    enabled?: true; effort?: string; budgetTokens?: number;
    summary?: 'auto' | 'concise' | 'detailed'; includeThoughts?: boolean; interleavedThinking?: boolean;
  };
  providerOptions?: {
    openai?: {
      reasoningEffort?: string; serviceTier?: string; summary?: 'auto' | 'concise' | 'detailed';
      interleavedThinking?: boolean;
    };
    'openai-compatible'?: {
      reasoningEffort?: string; serviceTier?: string; interleavedThinking?: boolean;
      thinking?: { type?: 'enabled' | 'disabled' }; enable_thinking?: boolean;
    };
    anthropic?: {
      effort?: string; thinking?: { type?: 'adaptive' | 'enabled' | 'disabled'; budgetTokens?: number };
      sendReasoning?: boolean; interleavedThinking?: boolean;
    };
    gemini?: { thinkingConfig?: { thinkingBudget?: number; includeThoughts?: boolean } };
    deepseek?: EffortProviderOptions; moonshotai?: EffortProviderOptions; xai?: EffortProviderOptions;
    zenmux?: EffortProviderOptions; aihubmix?: EffortProviderOptions;
  };
}
export interface EffortProviderOptions { reasoningEffort?: string; interleavedThinking?: boolean }

/** One source's loaded prompt value, using the same target identity. */
export interface PromptEntry {
  source: string; version: string; body: string;
  scope: import('./branch-services.js').PromptScope;
  delivery: 'system' | 'context' | 'state'; order: number;
}
export interface PromptLoadError extends Error { code: 'failed' | 'cancelled' }
export interface PromptHost {
  /** Explicit cancellation or caller-row unload notifies the source and waits for its own result.
   * Abandoning the returned Promise does not cancel an accepted load. */
  load(target: import('./branch-services.js').PromptSourceTarget, cancelled: () => Promise<void>): Promise<PromptEntry | null>;
}
export interface PromptRegistrationError extends Error { code: 'failed' }
export interface PromptRegistry {
  names(): string[];
  /** Withdrawal removes future lookups; accepted loads keep their original callback. */
  register(name: string, load: (target: import('./branch-services.js').PromptSourceTarget, cancelled: () => Promise<void>) => Promise<PromptEntry | null>): Promise<void>;
}

export interface PermissionPolicy {
  preset: PermissionPreset;
  allowedTools: string[];
  disallowedTools: string[];
}

export interface ImageSource {
  type: 'base64' | 'url';
  mediaType: string;
  data?: string;
  url?: string;
}
export type ContentBlock = { type: 'text'; text: string } | { type: 'image'; source: ImageSource };
export interface SessionRef { sessionId: string; branchId: string }
/** A managed worktree to create with the Session (worktree management §3).
 * Advertised as `sessions.launch.worktree`; absent: an ordinary Session. */
export interface WorktreeRequest {
  base?: string;
  branch?: string;
}
/** The created worktree (worktree management §3): the task id, the management
 * root, the directory the Session starts in and the canonical source workspace
 * it was created from. */
export interface WorktreeReply {
  taskId: string;
  root: string;
  cwd: string;
  repository: string;
  /** The canonical source workspace the creation started from; absent only in a
   * reply from a daemon that predates the field. */
  sourceCwd?: string;
  base: string;
  branch: string;
}
export interface LaunchRequest {
  /** Stable retry key; absent: create every time. */
  launchId?: string | null;
  agent?: string | null;
  cwd: string;
  model?: ModelId | null;
  policy?: Partial<PermissionPolicy> | null;
  starter?: SessionRef | null;
  /** The class of work the launch runs; absent: the caller's own, `internal`. */
  origin?: 'automation' | null;
  /** The label a picker shows before the first input; SessionTitle writes it. */
  title?: string | null;
  /** Create the Session in a new managed worktree instead of `cwd`; requires
   * `sessions.launch.worktree`. */
  worktree?: WorktreeRequest;
}
export interface LaunchReply {
  sessionId: string;
  policy: PermissionPolicy;
  /** The created worktree; omitted when the request did not ask for one. */
  worktree?: WorktreeReply;
}
export interface HistoryRequest extends SessionRef {
  after?: number | null;
  through?: number | null;
  atLeast?: number | null;
  limit?: number | null;
}

/** Native C5 bridge events retain number | bigint sequences. */
export type BranchEvent = Omit<AgentEvent, 'sequence' | 'data'> & {
  sequence: number | bigint;
  data: Record<string, unknown>;
};
/** The services Dim's Rust types serve to other languages, by name:
 * `ctx.use<Services['name']>('name')`. */
export type {
  AgentErrorThrown, BranchLifecycle, Dispatcher, PartRegistry, PartScope, ProcessActivity, Services, SessionDescription, SessionFault, SessionLifecycle,
  TimelineTree, PermissionState, SessionPermissions, SessionsErrorThrown,
  HostPlatform, HostInfo, ShellStatus, SandboxBackend, ExecShellRuntime, Os, ShellEdition,
  ShellSource, OutputEncoding, OutputPage, OutputTail, OutputPathReply,
  SpawnRequest, SpawnReply, WaitRequest, WaitReply, TaskRequest, OutputRequest, HostPlatformError,
  ShellRequest, ShellWrite, ShellCommandStart, ShellJobStart, ShellResize, OutputLimits,
  SpawnWithStdinRequest, SpawnWithStdinReply, ConfinedRequest, ConfinedReply, ChildPathRequest,
  RemoveOutputDirectoryRequest,
  WorkflowFiles, WorkflowFileEntry, WorkflowRoot, WorkflowFilesErrorThrown,
  UiResources, PublishFile, ResourceRef, ResourceErrorThrown,
} from './branch-services.js';
export interface HistoryPage { through: number; events: AgentEvent[] }
export type SessionsErrorCode = import('./branch-services.js').SessionsErrorThrown['code'];
/** The failure a `sessions` call reports: the generated union, so each code carries
 * the details the server sends (`reason`, `line`, `service`, `name`, `data`), plus
 * the envelope's own `retryable`, which every code answers. */
export type SessionsError = import('./branch-services.js').SessionsError & { retryable: boolean };
export type SessionsResult<T> = { ok: true; value: T } | { ok: false; error: SessionsError };

/** Process service `sessions`; these methods are not terminal RPC methods. */
export interface Sessions {
  launch(request: LaunchRequest): Promise<SessionsResult<LaunchReply>>;
  /** Whether the id still exists: absent means deleted, and a closed,
   * restorable Session exists. Reads only; never acquires or restores a
   * Session. */
  exists(request: { sessionId: string }): Promise<SessionsResult<{ exists: boolean }>>;
  /** The current host bound on a new Session's policy. */
  permissionDefaults(request: Record<string, never>): Promise<SessionsResult<import('./branch-services.js').PermissionPolicy>>;
  /** The line the Session's conversation is on; reads the tree's current
   * default and no history page. */
  defaultBranchId(request: { sessionId: string }): Promise<SessionsResult<{ defaultBranchId: string }>>;
  history(request: HistoryRequest): Promise<SessionsResult<HistoryPage>>;
  delete(request: { sessionId: string }): Promise<SessionsResult<Record<string, never>>>;
  /** Calls a data face of a live Session, or of one of its lines, by id
   * (#2127). Agents loads and holds the Session for the call. A target that
   * cannot be selected answers `no_session`, `session_closing`,
   * `session_reloading` (retry later), `session_unavailable` (report the
   * reason), `no_line` or `no_service` (the target does not provide the
   * service); the target owner's own failure is `routed` with its name and
   * message. */
  call<C extends import('./branch-services.js').SessionsCall>(
    request: C,
  ): Promise<SessionsResult<import('./branch-services.js').ReplyOf<C>>>;
}

/** One type an `eventHub` source declares (design A.1). */
export interface EventHubType {
  type: string;
  description: string;
  mode: 'queue' | 'steer' | 'append';
}
/** `eventHub.declare`: a source whose declaration lasts while the calling row
 * is loaded (design A.1). */
export interface EventHubDeclaration {
  source: string;
  guide: string;
  types: EventHubType[];
}
/** One explicit target of a publish (design A.2). */
export interface EventHubTarget {
  sessionId: string;
  /** Defaults to the Session's current default branch. */
  branchId?: string;
  mode?: 'queue' | 'steer' | 'append';
}
/** `eventHub.publish` (design A.2). */
export interface EventHubPublishRequest {
  source: string;
  type: string;
  /** At most 128 bytes; absent: a UUID. Retrying with the same id is idempotent per branch. */
  id?: string;
  title?: string;
  body: string;
  attributes?: Record<string, string>;
  to?: EventHubTarget[];
}
/** One target branch's outcome of a publish (design 2.3). */
export type EventHubDelivery =
  | { status: 'delivered'; sessionId: string; branchId: string; subscriptionIds: string[];
      inputId: string; sequence: number; truncated?: boolean; repeated?: boolean }
  | { status: 'gone'; sessionId: string; branchId: string; subscriptionIds: string[];
      code: 'branch_missing' | 'branch_ended' }
  | { status: 'failed'; sessionId: string;
      /** Absent when an omitted branch could not be resolved: the target names no line. */
      branchId?: string; subscriptionIds: string[];
      code: 'session_closed' | 'reloading' | 'rejected' | 'ambiguous' |
        'publication_unknown' | 'transport' | 'failed'; message: string };
/** `publish`'s reply, after every target has an outcome (design A.2). */
export interface EventHubPublishReply { eventId: string; deliveries: EventHubDelivery[] }
/** The codes the `eventHub` service throws (design Appendix C): its own and
 * the `sessions` codes it answers unchanged. */
export type EventHubErrorThrown = import('./branch-services.js').RustError<'EventHubError',
  'invalid_params' | 'invalid_event' | 'invalid_declaration' | 'duplicate_source' |
  'no_caller_row' | 'unknown_source' | 'unknown_type' | 'too_large' | 'storage' |
  'transport' | 'failed' | 'session_closed' | 'branch_missing' | 'branch_ended' |
  'reloading' | 'rejected' | 'ambiguous' | 'publication_unknown', undefined>;
/** `eventHub.sources` (design A.3): the declared sources and their types. */
export interface EventHubSource {
  source: string;
  guide: string;
  types: Array<{ type: string; description: string; mode: 'queue' | 'steer' | 'append' }>;
}
export interface EventHubSourcesReply {
  sources: EventHubSource[];
}
/** Where a subscription was created (design §2.2). */
export type EventHubOrigin = 'tool' | 'client';
/** `eventHub.subscribe` (design A.3): the origin travels with the request. */
export interface EventHubSubscribeRequest {
  origin: EventHubOrigin;
  types: string[];
  match?: Record<string, string>;
  target: { sessionId: string; /** Defaults to the Session's current default branch. */ branchId?: string };
  mode?: 'queue' | 'steer' | 'append';
}
/** `eventHub.subscribe`'s reply (design A.3). */
export interface EventHubSubscribeReply {
  subscriptionId: string;
}
/** `eventHub.unsubscribe` (design A.3). */
export interface EventHubUnsubscribeRequest {
  sessionId: string;
  subscriptionId: string;
}
/** `eventHub.list`: the Session whose subscriptions to answer; absent: all. */
export interface EventHubListRequest {
  sessionId?: string;
}
/** One stored subscription as `eventHub.list` answers it (design A.3). */
export interface EventHubSubscription {
  id: string;
  types: string[];
  match?: Record<string, string>;
  target: { sessionId: string; branchId: string };
  mode?: 'queue' | 'steer' | 'append';
  origin: EventHubOrigin;
  createdAt: string;
  lastFailure?: { code: string; at: string };
}
export interface EventHubSubscriptionsReply {
  subscriptions: EventHubSubscription[];
}
/** Process service `eventHub`, provided by EventHub: one owner for the
 * producer operations (`declare`, `publish`) and the subscription operations
 * the `events` tool drives (design Appendix F). A `definePlugin` row injects
 * `eventHub` and reads it with `ctx.use<EventHub>('eventHub')`: the row loads
 * only while EventHub runs, and declares at `apply`. */
export interface EventHub {
  declare(declaration: EventHubDeclaration): Promise<void>;
  publish(request: EventHubPublishRequest): Promise<EventHubPublishReply>;
  sources(): EventHubSourcesReply;
  subscribe(request: EventHubSubscribeRequest): Promise<EventHubSubscribeReply>;
  unsubscribe(request: EventHubUnsubscribeRequest): Promise<void>;
  list(request: EventHubListRequest): EventHubSubscriptionsReply;
}

/** The host's creation-time snapshot (`sessionConfig.get()`, `ToolCall.config`);
 * provider-owned nested objects remain JSON. */
export interface SessionConfig {
  readonly permissionPolicy: PermissionPolicy;
  readonly cwd: string;
  readonly model: Readonly<ModelId & {
    capabilitySnapshot?: JsonObject;
    config?: JsonObject;
    metadata?: JsonObject;
  }>;
  readonly systemPrompt: string;
  /** The Session's mount list; absent: every tool the process provides is declared. */
  readonly tools?: readonly string[];
  readonly collaborationRole: 'leader' | 'member';
  /** Native serde omits true; absence means interactive. */
  readonly interactive?: false;
  readonly excludedTools?: readonly string[];
  readonly language?: import('./branch-services.js').ReplyLanguage;
  readonly initialTitle?: string;
}

/**
 * A record on `session/{sessionId}`, the Session's channel on the bus: a row
 * listens with ``ctx.on(`session/${sessionId}`, listener)``. `event` carries one
 * dispatched branch event (envelope and data unchanged); the other kinds
 * belong to their owners and a row that only observes events skips them.
 */
export type SessionBroadcast =
  | { kind: 'event'; branchId: string; event: AgentEvent }
  | { kind: 'notice'; notice: { source: string; kind: string; data: JsonValue } }
  | { kind: 'fence'; recipient: string; token: number }
  | { kind: 'closed' };
export type JsonSchema = JsonObject & {
  type?: 'object' | 'array' | 'string' | 'number' | 'integer' | 'boolean' | 'null';
  properties?: Record<string, JsonSchema>;
  items?: JsonSchema;
  required?: string[];
  enum?: JsonValue[];
  description?: string;
};
export type ToolMetadata = JsonObject & {
  version?: string;
  author?: string;
  docsUrl?: string;
  sourcePluginId?: string;
  mcpServerId?: string;
  mcpOriginalToolName?: string;
};
export interface ToolDefinition {
  name: string;
  description: string;
  inputSchema: JsonSchema;
  source: 'static' | 'builtin' | 'extension' | 'dynamic';
  /** Nonempty; Permission recognises read_filesystem, write_filesystem, execute_process,
   * network and session. Other strings are unclassified. */
  risk: string;
  metadata?: ToolMetadata;
  fileChanges?: {
    preExecutePaths?: { selector: 'path' | 'affectedPaths' };
    postExecutePaths?: 'path' | 'affectedPaths';
  };
}
export interface ToolCall extends SessionRef {
  turnId: string;
  callId: string;
  arguments: JsonObject;
  config: SessionConfig;
}
export type ToolContent = string | ContentBlock[];
export interface BlobRef {
  blobId: string;
  sessionId: string;
  kind: 'text' | 'binary' | 'file' | 'stream' | 'remote';
  path: string;
  ref?: string;
  mimeType?: string;
  sizeBytes?: number;
}
export interface BackgroundTaskInfo {
  taskId: string;
  wakePolicy: 'auto' | 'manual';
  outputPath?: string;
  description?: string;
}
export type ContentMetadata =
  { protocol: 'bedrock'; signature?: string } |
  { protocol: 'bedrock-redacted' | 'anthropic-redacted'; data: string } |
  { protocol: 'anthropic'; signature: string } |
  { protocol: 'gemini'; thoughtSignature: string } |
  { protocol: 'xai-responses'; itemId: string; encryptedContent?: string } |
  { protocol: 'openai-responses'; itemId: string; encryptedContent?: string; summaryIndex?: number; phase?: string };
export type MessagePart =
  { type: 'text'; text: string; providerMetadata?: ContentMetadata; startTime?: string; endTime?: string } |
  { type: 'image'; source: ImageSource } |
  { type: 'tool_use'; id: string; name: string; input: JsonObject; providerMetadata?: ContentMetadata; startTime?: string } |
  { type: 'tool_result'; tool_use_id: string; content: ToolContent; structuredContent?: JsonObject; is_error?: boolean } |
  { type: 'thinking'; thinking: string; providerMetadata?: ContentMetadata; startTime?: string; endTime?: string };
export interface Message {
  role: 'user' | 'assistant' | 'tool_result';
  content: string | MessagePart[];
}
/** What a tool's call did, declared on the result it returns (session boundary
 * A.6). The vocabulary is closed: a kind or a field outside it is refused when
 * the bridge decodes the result. */
export type ToolEffect =
  { kind: 'fileWritten'; path: string } |
  { kind: 'commandRun'; command: string; exitCode?: number; signal?: string };
export interface ToolResult {
  content: ToolContent;
  structuredContent?: JsonObject;
  isError?: boolean;
  blobRefs?: BlobRef[];
  backgroundTask?: BackgroundTaskInfo;
  contextMessages?: Message[];
  effects?: ToolEffect[];
}
/** How a registered tool runs a call; `cancelled` settles when the call is cancelled. */
export type ToolExecute = (call: ToolCall, cancelled: Promise<void>) => Promise<ToolResult>;
/** Whether a registered tool's call needs a registration before it is
 * published. A tool whose effects begin when it runs answers false. */
export type ToolClaim = (call: ToolCall) => Promise<boolean>;
/** What a registration says besides its declaration and its function. It is an
 * execution property of the bound handler, not part of the persisted
 * `ToolDefinition`. */
export interface ToolRegistrationOptions {
  /** `'concurrent'` lets this tool's calls share a step with the calls around
   * them. Absent means the tool's calls run alone, in the order the model wrote
   * them, which is what a tool whose effects are not declared needs. */
  concurrency?: 'concurrent';
}
/** Session service `toolRegistry`: a Session row registers each of its tools,
 * which stays registered until the row unloads. The declaration must name its risk. */
export interface ToolRegistry {
  register(declaration: ToolDefinition, execute: ToolExecute, claim: ToolClaim, options?: ToolRegistrationOptions): Promise<void>;
}

/** One entry of the input guide: the markers it explains, its position among
 * the entries (ties break by the first marker's name) and its text, verbatim. */
export interface GuideEntry {
  markers: string[];
  order: number;
  text: string;
}
/** Where an entry applies: every branch of the Session, or one branch by id. */
export type GuideScope = 'session' | { branch: string };
/** What a refused registration throws; the codes are the ones the registry
 * carries, `closed` when the effect cannot outlive its caller, and
 * `no_caller_row` for a call made outside a row. */
export interface GuideEntryError extends Error {
  code: 'invalid_entry' | 'duplicate_marker' | 'too_large';
}
/** What a branch's System is composed for: the branch, and the text the guide
 * follows. */
export interface GuideComposeRequest {
  branch: string;
  base?: import('./branch-services.js').SystemPrompt | null;
}
/** Session service `guideEntries`: a Session row registers the entry for a
 * marker it writes, which stays registered until the row unloads. The call
 * resolves with no value; a refusal throws a `GuideEntryError`. `compose`
 * answers the System for one branch, and `observe` delivers it now and after
 * every change until the callback fails or the call is dropped. */
export interface GuideEntries {
  register(scope: GuideScope, entry: GuideEntry): Promise<void>;
  compose(request: GuideComposeRequest): Promise<import('./branch-services.js').SystemPrompt>;
  observe(request: GuideComposeRequest, callback: (system: import('./branch-services.js').SystemPrompt) => Promise<void>): Promise<void>;
}

export interface MethodDeclaration {
  name: string;
  mutating: boolean;
  interruption: 'report' | 'drain';
  progress: boolean;
  /** Notification names inside the namespace, unique across the declaration
   * set. A row may send only names a namespace it registered declares. */
  notifications?: string[];
}
export interface MethodCall {
  callId: string;
  method: string;
  params: BridgeJsonValue;
  /** The connection that called, when a client connection made the call. */
  origin?: { connectionId: string };
}
export interface SessionMethodCall extends MethodCall {
  params: BridgeJsonObject & { sessionId: string; branchId?: string };
}
/** A method's failure as data; Rpc maps `code` to the wire error. A method may
 * instead rethrow a service error it received. */
export interface MethodError { code: string; message: string }
export type MethodReply<T = BridgeJsonValue> = { kind: 'value'; value?: T } | MethodError;
/** Checks data fields without requiring interfaces to declare an index signature. */
export type CheckedData<T> = T extends BridgeJsonValue | undefined ? T
  : T extends ((...args: never[]) => unknown) | (abstract new (...args: never[]) => unknown) ? never
  : T extends object ? keyof T extends never ? never : { [K in keyof T]: CheckedData<T[K]> } : never;
export type MethodProgress = <T>(data: T & CheckedData<T>) => Promise<void>;
export type SessionMethodDeclaration = MethodDeclaration;
export type SessionMethodReply<T = BridgeJsonValue> = MethodReply<T>;
/** How a registered management namespace serves one call. */
export type MethodHandler<T = BridgeJsonValue> = (call: MethodCall, cancelled: Promise<void>, progress: MethodProgress) => Promise<MethodReply<T>>;
/** How a registered Session namespace serves one call. */
export type SessionMethodHandler<T = BridgeJsonValue> = (call: SessionMethodCall, cancelled: Promise<void>, progress: MethodProgress) => Promise<SessionMethodReply<T>>;
export type SubmitCheckRequest = {
  entry: 'submit' | 'branch' | 'steer'; branchId: string;
  user?: import('./branch-services.js').UserInput | null; mode: import('./branch-services.js').InputMode;
};
export type SubmitCheckResult<W> = { kind: 'proceed'; blocks: string[]; warnings: W[] }
  | { kind: 'block'; message: string };
/** What the entry may write after its checks ran: the input with each check's
 * context placed after the operator's own content, and the work a check did not
 * do. A block is rejected instead. */
export type SubmitCheckAnswer = {
  user?: import('./branch-services.js').UserInput | null;
  warnings: { check: string; message: string }[];
};
export interface SubmitChecks {
  register(name: string, check: (request: SubmitCheckRequest, cancelled: () => Promise<void>) => Promise<SubmitCheckResult<string>>): Promise<void>;
  check(request: SubmitCheckRequest): Promise<SubmitCheckAnswer>;
}

/** Process service `managementMethods` (protected-local v3 only): a process row
 * registers each of its namespaces, which stays registered until the row unloads. */
export interface ManagementMethods {
  register<T extends MethodReply<unknown>>(namespace: string, declarations: MethodDeclaration[], call: (call: MethodCall, cancelled: Promise<void>, progress: MethodProgress) => Promise<T & CheckedData<T>>): Promise<void>;
}
/** Session service `sessionMethods`: a Session row registers each of its
 * namespaces, which stays registered until the row unloads. */
export interface SessionMethods {
  register<T extends SessionMethodReply<unknown>>(namespace: string, declarations: SessionMethodDeclaration[], call: (call: SessionMethodCall, cancelled: Promise<void>, progress: MethodProgress) => Promise<T & CheckedData<T>>): Promise<void>;
}

export type CallChannelErrorCode = 'undeclared' | 'gone' | 'too_large';
/** The error `notify` rejects with: `undeclared` names a notification no
 * namespace that served the connection declared, `gone` a connection that
 * has closed, a load that has unloaded, or one the row received no call
 * from, and `too_large` one over the frame limit. */
export interface CallChannelError extends Error { code: CallChannelErrorCode }
/** Process service `callChannel`, provided by App Server (session boundary A.2): the
 * notifications a row sends to a connection that called one of its
 * namespaces, and the wait for that connection to close. `connectionId` is
 * the `origin.connectionId` of a call, and stays valid until the connection
 * closes. */
export interface CallChannel {
  /** The notification is written to that connection only, after the reply of
   * the call named by `callId`, the `MethodCall.callId` of the work it
   * reports. Once that reply is written, a notification with its id is
   * written directly. */
  notify(request: { connectionId: string; callId: string; method: string; params: JsonObject }): Promise<Record<string, never>>;
  /** Resolves when the connection closes or the Rpc load that admitted the
   * call unloads. An id the row never received a call from rejects `gone`. */
  closed(request: { connectionId: string }): Promise<void>;
}

/** Process data face `sessionFiles`; errors reject with SessionFileError {code,message}. */
export interface SessionFiles {
  put(request: { sessionId: string; name: string; content: string }): Promise<StoredSessionFile>;
  import(request: { sessionId: string; name: string; source: string }): Promise<StoredSessionFile>;
  read(request: { sessionId: string; fileId: string; offset: number }): Promise<{ data: string; eof: boolean }>;
  size(request: { sessionId: string; fileId: string }): Promise<number | bigint>;
  register(request: { sessionId: string; path: string }): Promise<Record<string, never>>;
  owns(request: { sessionId: string; path: string }): Promise<{ owned: boolean }>;
  owned_paths(request: { sessionId: string }): Promise<{ paths: string[] }>;
}
export interface StoredSessionFile { fileId: string; path: string; bytes: number }

export type AccountTitleReply =
  { kind: 'generated'; title: string } |
  { kind: 'unavailable'; reason: 'unsupported_provider' | 'account_unavailable' | 'disabled' | 'not_entitled' | 'quota_exhausted' | 'service_reloading' } |
  { kind: 'failed' } |
  { kind: 'cancelled' };
/** A route's credential value and generation; `ticket` is the value a rejection names. */
export interface AccountCredential {
  generation: string; ticket: string;
  protocol: string; baseUrl: string; headers: Record<string, string>; bearer: string;
  account: JsonObject;
}
/** The Dim account owner's process data face; credentials remain with the owner. */
export interface DimAccount {
  availability(): Promise<{ available: boolean }>;
  /** Resolves on the owner's next availability change. */
  subscribe(cancelled?: () => Promise<void>): Promise<{ available: boolean }>;
  catalog(cancelled?: () => Promise<void>): Promise<{ account: JsonObject; models: JsonObject[] }>;
  credential(request: { providerId: string; modelId: string }, cancelled?: () => Promise<void>): Promise<AccountCredential>;
  /** A stale generation is a no-op, so it never signs out its successor. */
  rejected(request: { generation: string; ticket: string }, cancelled?: () => Promise<void>): Promise<void>;
  /** Rejects with unavailable or failed; abandoning the call cancels the request. */
  search(request: { query: string; count: number }, cancelled?: () => Promise<void>): Promise<{
    results: { title: string; url: string; snippet: string; publishedAt?: string }[]
  }>;
  title(request: { providerId: string; text: string }, cancelled?: () => Promise<void>): Promise<AccountTitleReply>;
}

export interface WorktreeDirectory { repository: string; root: string }
/** One Session's recorded managed-worktree creation: the Session, the directory's Git common directory and root, and the canonical source workspace the worktree was created from. */
export type WorktreeOrigin = { sessionId: string; repository: string; root: string; source: string }
export interface TimelineReadScope {
  key: { sessionId: string; branchId: string };
  through: number;
  segments: { branchId: string; from: number; through: number; storedThrough: number; tail: AgentEvent[] }[];
}
export type StoredAgentProfile = {
  name: string; description: string; systemPrompt: string; tools?: string[]; model?: ModelId;
};
export type StoredProviderSelection = { provider_id: string; model_id: string; version: number };
export interface SqliteStorage extends Pick<TimelineStore, "createSession" | "sessionConfig" | "branches" | "head" | "batchEnd" | "batchEndAt"> {
  commitTimelineRound(request: { batches: TimelineAppend[] }): Promise<{ sessions: { sessionId: string; result: { Ok: null } | { Err: { code: string; message: string } } }[] }>;
  readSelection(request: { scope: string }): Promise<StoredProviderSelection | null>;
  writeSelection(request: { scope: string; expectedVersion?: number | null; selection: ModelId }): Promise<StoredProviderSelection>;
  /** Plugins write through sessionFiles. Only the SessionFiles owner supplies its active generation for reserve, commit and abandon. */
  reserveFile(request: { sessionId: string; fileId: string; generation: string }): Promise<boolean>;
  commitFile(request: { sessionId: string; fileId: string; generation: string }): Promise<"owned" | "sessionGone" | "superseded">;
  abandonFile(request: { fileId: string; generation: string }): Promise<number>;
  ownsFile(request: { sessionId: string; fileId: string }): Promise<boolean>;
  ownsOutput(request: { sessionId: string; path: string }): Promise<boolean>;
  ownedPaths(request: { sessionId: string }): Promise<[string[], string[]]>;
  /** Supply a resolved absolute UTF-8 path under the Session command-output directory or a persistent shell output directory below the host execution root. */
  registerOutput(request: { sessionId: string; path: string }): Promise<boolean>;
  readPreferences(request: { providerId: string; modelId: string }): Promise<{ reasoningEffort?: string; serviceTier?: string } | null>;
  agents(request: Record<string, never>): Promise<{ id: string; profile: { Ok: StoredAgentProfile } | { Err: string }; default: boolean; owner: string | null }[]>;
  owners(request: Record<string, never>): Promise<{ sessionId: string; owner: [string, number] | null; error: string | null }[]>;
  save(request: { id: string; profile: StoredAgentProfile; default: boolean; owner?: string | null }): Promise<void>;
  delete(request: { id: string }): Promise<void>;
  members(request: Record<string, never>): Promise<[string, string][]>;
  ledMembers(request: { leader: string }): Promise<string[]>;
  ownedAgents(request: { owner: string }): Promise<string[]>;
  memberSessions(request: { agent: string }): Promise<string[]>;
  agentOwner(request: { agent: string }): Promise<string | null>;
  unfinishedOwned(request: Record<string, never>): Promise<{ incomplete: string[]; orphaned: string[] }>;
  replaceUser(request: { source: string; expectedVersion: number | bigint; decision: { kind: 'write'; document: string } | { kind: 'reject'; field: string } }): Promise<{ version: number | bigint }>;
  importUserIfAbsent(request: { source: string; document: string; importedRevision: string }): Promise<{ version: number | bigint; document: string }>;
  readUser(request: { source: string }): Promise<{ version: number | bigint; document: string } | null>;
  storageReport(request: Record<string, never>): Promise<{ databaseBytes: number; walBytes: number; reclaimableBytes: number }>;
}

/** Process repository operations for trusted plugins; ids are not scoped to the caller. Create/fork admit only lowercase ASCII ids — one to sixty-four characters of `[a-z0-9_-]`, never a Windows reserved device name — and reject an id that differs from a stored one only by case or would share its output directory with a stored legacy id under a supported filesystem's identity rules; delete applies only the single normal path component check. */
export interface Store {
  query(request: { scope: TimelineReadScope; query: import('./branch-services.js').QuerySpec; page?: import('./branch-services.js').QueryPage | null }): Promise<{ result: import('./branch-services.js').QueryOutput; next: import('./branch-services.js').QueryCursor | null }>;
  /** Stored page: database sequence and closed=false; the lifecycle owner supplies live enrichment. */
  catalog(request: { request: { limit?: number; cursor?: string; query?: string; cwd?: string | string[]; withPreview?: boolean; withInternal?: boolean; withAcpSessions?: boolean; withAutomationSessions?: boolean; includeClosed?: boolean }; agent?: string | null; version: number; hosts: string[]; closed: string[] }): Promise<{ sessions: import('./client-protocol.js').SessionSummary[]; nextCursor?: string }>;

  addGrant(request: { sessionId: string; path: string; kind: 'file' | 'dir'; mode: 'read' | 'write' }): Promise<{}>;
  removeGrant(request: { sessionId: string; path: string }): Promise<{}>;
  grants(request: { sessionId: string }): Promise<{ grants: { path: string; kind: 'file' | 'dir'; mode: 'read' | 'write' }[] }>;
  setSessionLanguage(request: { sessionId: string; language: import('./branch-services.js').ReplyLanguage | null }): Promise<{}>;
  creationRecord(request: { sessionId: string }): Promise<{ origin: 'client' | 'acp' | 'internal' | 'unknown' | 'automation'; leaderSessionId: string | null }>;
  owner(request: { sessionId: string }): Promise<{ agentId: string | null }>;
  hasRecords(request: { sessionId: string }): Promise<{ exists: boolean }>;
  /** Storage removal after the lifecycle owner has closed the Session and settled its producers. */
  delete(request: { sessionId: string }): Promise<{ removed: boolean }>;
  /** Prepared row copy after role/cut/context/rest validation; configText is source text with initialTitle removed. */
  fork(request: { sourceSessionId: string; sessionId: string; at: number; configText: string }): Promise<{}>;
  sessionConfigText(request: { sessionId: string }): Promise<{ configText: string | null }>;
  sessionConfig(request: { sessionId: string }): Promise<{ config: SessionConfig | null }>;
  /** Prepare rows after admission, supported-version/configuration checks and protocol feature restrictions; caller initializes/publishes or rolls back. */
  createOwnedSession(request: { sessionId: string; config: SessionConfig; agentId: string; protocolVersion: number; leaderSessionId: string | null; origin: 'client' | 'acp' | 'internal' | 'unknown' | 'automation'; worktree: (WorktreeDirectory & { subtree: string; source: string }) | null }): Promise<{}>;
  worktreeDirectories(request: {}): Promise<{ directories: (WorktreeDirectory & { lastUsedAtMs: number | null })[] }>;
  sessionsUnderWorkspace(request: { root: string }): Promise<{ sessionIds: string[] }>;
  removeWorktreeDirectory(request: WorktreeDirectory): Promise<{ removed: boolean }>;
  worktreeUsages(request: WorktreeDirectory): Promise<{ usages: { sessionId: string; subtree: string }[] }>;
  /** Each given Session's recorded managed-worktree creation, with its canonical source workspace; Sessions without one are absent. */
  worktreeOrigins(request: { sessionIds: string[] }): Promise<{ origins: WorktreeOrigin[] }>;
  /** The root is checked and registered under the native ownership mutex, then the callback runs outside it; creation, fork, association, directory-record deletion and removal at, under or above the root stay refused until it returns. */
  removeWorktree(request: WorktreeDirectory, remove: (path: string) => Promise<void>): Promise<{ removed: boolean }>;
  /** Removes an unregistered directory after the final workspace check; the callback runs outside the native ownership mutex and the path stays refused as above until it returns. */
  removeUnregisteredDirectory(request: { root: string }, remove: (path: string) => Promise<void>): Promise<{ removed: boolean }>;
}

/** Session Timeline storage binding; resource-faces §5. Native append stays beside its state owner. */
export interface StoredTimelineEvent {
  event: import('./client-protocol.js').AgentEvent;
  trace: TimelineTrace | null;
  batchEnd: number;
}
export interface TimelineTrace {
  event_id: string;
  original: Omit<import('./client-protocol.js').AgentEvent, 'id' | 'sequence' | 'create_at'>;
  steps: { handler: string; result?: Omit<import('./client-protocol.js').AgentEvent, 'id' | 'sequence' | 'create_at'> }[];
}
export interface StoredTimelineBranch {
  info: { id: string; parent?: string; branch_point?: number; create_anchor?: number };
  sequence: number;
}
export interface TimelineRecoverySnapshot {
  sequence: number;
  event_id: string;
  interpreter: string;
  state: string;
}
export interface TimelineStoreCompletion {
  subscriptionId: string;
  batchId: string;
  branchId: string;
  through: number;
  result: 'committed' | { code: string; message: string };
}
export type TimelineAppend = { sessionId: string; branchId: string; batchId: string; events: StoredTimelineEvent[] };
export interface TimelineStore {
  /** Synchronous admission is host-local; callers across a link are rejected. */
  append(request: TimelineAppend): { accepted: true };
  /** Registration completes before return; observe later admissions, without replay of earlier batches. */
  commits(request: { sessionId: string }, listener: (completion: TimelineStoreCompletion) => void | Promise<void>): Promise<{ subscriptionId: string }>;
  closeCommits(request: { subscriptionId: string }): Promise<{}>;
  /** Prepare the backend record; the lifecycle owner initializes and publishes the Agent Session.
   * The id is caller-selected and admits the same rule as create/fork targets: one to sixty-four characters of `[a-z0-9_-]`, never a Windows reserved device name, rejected with `invalid` before anything is written, as is an id differing from a stored one only by case or sharing its output directory with a stored legacy id; a byte-identical duplicate rejects `storage`. Ids already stored stay readable, deletable and usable as fork sources unchanged. */
  createSession(request: { sessionId: string; config: SessionConfig }): Promise<{}>;
  sessionConfig(request: { sessionId: string }): Promise<{ config: SessionConfig | null }>;
  /** Drain accepted storage writes; does not close the Agent Session or its admission. */
  releaseSession(request: { sessionId: string }): Promise<{}>;
  /** Undo a prepared creation after failed initialization and stopped producers; not general Session deletion. */
  rollbackSession(request: { sessionId: string }): Promise<{}>;
  branches(request: { sessionId: string }): Promise<{ branches: StoredTimelineBranch[] }>;
  head(request: { sessionId: string; branchId: string }): Promise<{ sequence: number }>;
  readPage(request: { sessionId: string; branchId: string; after: number; limit: number; through: number }): Promise<{ events: StoredTimelineEvent[] }>;
  readSegments(request: { sessionId: string; segments: { branchId: string; from: number; through: number }[] }): Promise<{ segments: StoredTimelineEvent[][] }>;
  query: Store['query'];
  trace(request: { sessionId: string; branchId: string; sequence: number }): Promise<{ trace: TimelineTrace | null }>;
  batchEnd(request: { sessionId: string; branchId: string; sequence: number }): Promise<{}>;
  batchEndAt(request: { sessionId: string; branchId: string; sequence: number }): Promise<{ sequence: number }>;
  saveSnapshot(request: { sessionId: string; branchId: string; snapshot: TimelineRecoverySnapshot }): Promise<{}>;
  latestSnapshot(request: { sessionId: string; branchId: string; through: number; interpreter: string }): Promise<{ snapshot: TimelineRecoverySnapshot | null }>;
}

export type FsEntryName = string | { Unix: number[] } | { Windows: number[] };
/** Directory operations and pinned reads on the filesystem owner; see resource-faces §4.1. */
export interface FsHost {
  stat(request: { path: string }): Promise<{ kind: 'file'; size: number } | { kind: 'directory' | 'other' | 'missing' }>;
  replace(request: { path: string; bytes: string; permissions?: 'preserve' | 'private' | 'privateReadOnly'; leaseId?: string }): Promise<Record<string, never>>;
  backup(request: { leaseId: string; suffix: string; permissions?: 'preserve' | 'private' }): Promise<Record<string, never>>;
  lock(request: { path: string }): Promise<{ leaseId: string }>;
  unlock(request: { leaseId: string }): Promise<Record<string, never>>;
  readBytes(request: { path: string; limit: number; leaseId?: string }): Promise<{ size: number; bytes: string }>;
  createDirectory(request: { path: string }): Promise<Record<string, never>>;
  list(request: { path: string }): Promise<{ entries: { name: FsEntryName; kind: 'file' | 'directory' | 'other' }[] }>;
  remove(request: { path: string } | { parent: string; name: FsEntryName }): Promise<Record<string, never>>;
  openRead(request: { path: string }): Promise<{ readId: string; size: number }>;
  readAt(request: { readId: string; offset: number; limit: number }): Promise<{ bytes: string }>;
  closeRead(request: { readId: string }): Promise<Record<string, never>>;
}

/** One enabled Skill in the current Session view. */
export type SkillSummary = { id: string; name: string; description: string; userInvocable: boolean };
/** Branch service backed by its Session Skills owner. */
export interface SkillsBranch {
  list(request: Record<string, never>): SkillSummary[];
}

export type ApprovalDestination = {
  branchId: string;
  delegationId: string;
  agentId: string;
  interactive: boolean;
  approvalTools: boolean;
};
export type AgentDescriptionsReply = {
  leader?: string;
  member?: string;
};
/** Session service owned by Collaboration; reads an active delegation without changing it. */
export interface CollaborationSession {
  approvalDestination(request: { memberSessionId: string }): ApprovalDestination | null;
  /** The two `agent` descriptions the assembly configured, each in place of its
   * built-in text; absent means the built-in one. */
  agentDescriptions(): AgentDescriptionsReply;
}

/** Process MCP owner operations for PluginManager content; credentials and connections stay private. */
export interface McpService {
  register(request: { plugin: string; dir: string; document: JsonValue }): Promise<null>;
  withdraw(request: { plugin: string }): Promise<null>;
  plugins(request: Record<string, never>): Promise<string[]>;
  refusal(request: { plugin: string }): [string, string | null] | null;
}

export type SkillIssue =
  | { kind: 'invalidManifest'; path: string; reason: string }
  | { kind: 'unreadable'; path: string; reason: string }
  | { kind: 'rootUnreadable'; root: string; reason: string }
  | { kind: 'scanLimitReached'; root: string };
/** Process Skills owner operations for plugin content; discovery state stays private. */
export interface SkillsCatalog {
  register(request: { plugin: string; root: string }): Promise<SkillIssue[]>;
  withdraw(request: { plugin: string }): Promise<null>;
  plugins(request: Record<string, never>): Promise<string[]>;
  issues(request: { plugin: string }): Promise<SkillIssue[]>;
}

/** The existing user override; null keeps the consumer's factory or built-in text. */
export interface BasePromptSettingsHost {
  base(request: Record<string, never>): Promise<string | null>;
}
export interface SkillsInstructionsSettingsHost {
  instructions(request: Record<string, never>): Promise<string | null>;
}
export interface SummaryPromptSettingsHost {
  systemPrompt(request: Record<string, never>): Promise<string | null>;
}

/** Hooks-owned plugin content registration; see Hooks A.2. */
export interface HooksService {
  register(request: { plugin: string; dir: string; document: JsonValue }): Promise<null>;
  withdraw(request: { plugin: string }): Promise<null>;
  plugins(request: Record<string, never>): Promise<string[]>;
  refusal(request: { plugin: string }): [error: string, reason: string | null] | null;
}

/** The ToolRegistry owner's read-only source status view. */
export interface ToolSourceRejection { version: string; reason: string }
export interface ToolSourceStatus { adopted: string | null; rejected: ToolSourceRejection | null }
export type ToolSourcesState = Record<string, ToolSourceStatus>
export interface ToolSourcesView {
  get(): ToolSourcesState
  observe(onState: (state: ToolSourcesState) => void | Promise<void>): Promise<void>
}
