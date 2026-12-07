import type { AgentEvent, JsonValue, JsonObject } from "./client-protocol.js";
export type { AgentEvent, JsonValue, JsonObject } from "./client-protocol.js";
/** Named services implemented by Dim's App Server. No runtime code is exported. */
export type FileKind = 'file' | 'directory' | 'other';
/** One entry of `PluginFiles.list`: a path relative to the authorized root,
 * ready for another operation, and what it is without following links. */
export interface FileEntry { name: string; kind: FileKind }

/** Process data face `pluginFiles`; errors reject with PluginFileError {code,message}. */
export interface PluginFiles {
  /** Runs `work` on the file's current inner text (`null` when absent) under its
   * key. `text` writes the next inner text; a missing `text` leaves the file as
   * it is. Answers the callback's `value`. */
  withLock(request: { name: string }, work: (text: string | null) =>
    { text?: string | null; value: BridgeJsonValue } | null |
    Promise<{ text?: string | null; value: BridgeJsonValue } | null>): Promise<BridgeJsonValue>;
  /** One page of at most 64 KiB from `offset`, with the file's size and whether
   * the page reaches its end. An absent file answers `data: null`. */
  read(request: { name: string; offset: number | bigint; length: number | bigint }):
    Promise<{ data?: string | null; size: number | bigint; eof: boolean }>;
  /** The whole file as base64, or null when absent; refuses over 8 MiB. */
  readBytes(request: { name: string }): Promise<string | null>;
  /** Replaces the file with base64 bytes, at most 8 MiB, atomically. */
  replaceBytes(request: { name: string; bytes: string }): Promise<void>;
  /** Pulls base64 chunks from `source` until it answers null. */
  write(request: { name: string }, source: () => string | null | Promise<string | null>): Promise<void>;
  /** Creates `name` and its missing parents and answers the absolute path. */
  createDirectory(request: { name: string }): Promise<string>;
  /** One level under `prefix`, sorted by name and named relative to the root. */
  list(request: { prefix: string }): Promise<FileEntry[]>;
  remove(request: { name: string }): Promise<void>;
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



/** One managed worktree in `managedWorktrees.list`. */
export interface ManagedWorktreeView {
  taskId: string;
  repository?: string;
  sourceCwd?: string;
  root: string;
  branch?: string;
  head?: string;
  dirty: number;
  untracked: number;
  lastUsedAtMs?: number | null;
  sessions: string[];
  missing: boolean;
  gitMissing: boolean;
  unknown: boolean;
  unregistered: boolean;
}

/** Process owner for the managed worktree root and its Git operations.
 * `create` builds the worktree and calls `start` with it before releasing the
 * path. `start` creates the Session and answers `{result, discard?}`; `discard`
 * is the callback's own cleanup, awaited before a dropped caller's rollback.
 * A rejected `start` must delete its Session itself. The owner never deletes a
 * Session, so a disconnected callback leaves its Session and the worktree. */
export interface ManagedWorktrees {
  create(
    request: { source: string; base?: string | null; branch?: string | null },
    start: (worktree: WorktreeReply) => Promise<{
      result: unknown;
      discard?: () => Promise<void>;
    }>,
  ): Promise<{ worktree: WorktreeReply; result: unknown }>;
  list(request: {}): Promise<{ worktrees: ManagedWorktreeView[] }>;
  pruneSelection(request: { olderThanMs?: number | null; keep?: number | null; force: boolean }): Promise<{
    candidates: ManagedWorktreeView[];
    kept: { worktree: ManagedWorktreeView; reason: string }[];
  }>;
  remove(request: { taskId: string; force: boolean }): Promise<{ removed: boolean }>;
}
export interface ModelId { providerId: string; modelId: string }
export interface AuxiliaryRequest {
  system?: string | null;
  /** Serialized dim-agent-types Message values, validated by Provider. */
  messages: JsonObject[];
  maxOutputTokens?: number | null;
}
export interface AuxiliaryReply {
  text: string;
  stopReason: 'end_turn' | 'max_tokens' | 'stop_sequence';
  usage?: {
    promptTokens: number; completionTokens: number; totalTokens: number;
    cacheReadTokens?: number; cacheWriteTokens?: number;
    /** The part of `completionTokens` spent thinking, already inside it and
     * in `totalTokens`. It is the count the protocol adapter gives: absent
     * when the adapter gives none, and zero when Gemini or a Responses adapter
     * reads a missing field as zero, as it does for the cached count. */
    reasoningTokens?: number;
    cost?: number; currency?: string;
  };
}
export interface AuxiliaryError extends Error {
  code: 'invalid_request' | 'model_unavailable' | 'failed' | 'cancelled';
}
/** Provider-owned process service; credentials and request lifetime stay with Provider. */
export interface AuxiliaryModel {
  /** Resolving or rejecting cancelled cancels and joins the original model call. */
  complete(call: { model: ModelId; request: AuxiliaryRequest }, cancelled?: () => Promise<void>): Promise<AuxiliaryReply>;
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
  resolve(request: { category: string; operation: string; model?: ModelId | null }): Promise<ModalityTargetReply>;
}

/** Why an operation is unavailable, by dimension: `build`, `configuration` or `adapter`. */
export interface ModalityReason { dimension: string; detail: string }
/** The persisted choice, or `null` when none was saved. */
export interface ModalityOption {
  providerId: string; modelId: string; available: boolean; reason?: ModalityReason | null;
}
export interface ModalityOperation {
  operation: string; key?: string | null; available: boolean; reasons: ModalityReason[];
  default: ModalityOption | null;
  effective: { providerId: string; modelId: string; source: 'default' | 'automatic' } | null;
  options: ModalityOption[];
}
export interface ModalityCategory {
  category: string; available: boolean; reasons: ModalityReason[]; operations: ModalityOperation[];
}
/** The one shape `capabilities` and `modality.capabilities` answer. */
export interface ModalitySnapshot { revision: string; categories: ModalityCategory[] }
export type ModalityTaskState = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'interrupted';
/**
 * A task record (format 1 or 2): Modality's own, with every write's `revision`.
 * A Session submission writes format 2 and names that Session; a management
 * submission writes format 1 and omits `session_id`.
 */
export interface ModalityTaskRecord {
  version: number; task_id: string; client_task_id?: string | null; session_id?: string | null; revision: number;
  category: string; operation: string;
  executor: { kind: 'provider'; provider: ModelId; adapter: string } |
    { kind: 'host'; node?: string | null; target: { providerId: string; modelId: string }; confined?: boolean | null };
  params: JsonObject; state: ModalityTaskState; remote_handle?: string | null;
  progress?: { fraction?: number; message?: string } | null;
  result?: { files: { name: string; media_type: string; bytes: number; sha256: string }[]; data?: JsonValue } | null;
  error?: { code: string; message: string } | null; remote_cancel?: string | null;
  created_at: string; updated_at: string; finished_at?: string | null;
}
/** A result file's real path under the Modality root; the file is not copied. */
export interface ModalityTaskFileSource { path: string; image: boolean }
export interface ModalityTasksError extends Error {
  code: 'invalid_input' | 'invalid_params' | 'not_found' | 'unavailable' |
    'modality_unavailable' | 'modality_unknown_operation' | 'modality_invalid_selection' |
    'modality_conflict' | 'model_unavailable' | 'default_unavailable' | 'no_default_model' |
    'provider_error' | 'realtime_limit' | 'storage_error' | 'operation_interrupted' |
    'service_reloading' | 'modality_failed';
}
/** Process service `modalityTasks`: the task operations, owned by Modality, and the
 * availability snapshot. A submission takes input files as their absolute paths and
 * never copies a result; `wait` reaches a terminal record or its timeout. A task
 * belongs to the Session that submitted it; `list` may omit its request, and a
 * method that can wait takes the caller's cancellation function. */
export interface ModalityTasks {
  capabilities(cancelled: () => Promise<void>): Promise<ModalitySnapshot>;
  submit(request: {
    category: string; operation: string; params?: JsonObject;
    files?: { name: string; media_type: string; data_base64?: string | null; node_path?: string | null }[];
    model?: ModelId | null; node?: string | null; client_task_id?: string | null;
  }, cancelled: () => Promise<void>): Promise<{ task: ModalityTaskRecord }>;
  status(request: { task_id: string }): Promise<{ task: ModalityTaskRecord }>;
  list(request?: { state?: string | null; category?: string | null; limit?: number | null; after?: string | null }):
    Promise<{ tasks: ModalityTaskRecord[]; next?: string | null }>;
  wait(request: { task_id: string; timeout_ms?: number | null }, cancelled: () => Promise<void>):
    Promise<{ task: ModalityTaskRecord }>;
  cancel(request: { task_id: string }, cancelled: () => Promise<void>): Promise<{ task: ModalityTaskRecord }>;
  export(request: { task_id: string; name: string }): Promise<ModalityTaskFileSource>;
  result(request: { task_id: string; name: string; offset?: number; length: number }, cancelled: () => Promise<void>):
    Promise<{ data_base64: string; eof: boolean }>;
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
export interface LaunchModelRequest {
  cwd: string;
  agent?: string | null;
  model?: ModelId | null;
  /** Requested effort for the selected model. Omission uses the catalog default. */
  reasoningEffort?: string;
}
export interface LaunchRequest extends LaunchModelRequest {
  /** Stable retry key; absent: create every time. */
  launchId?: string | null;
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
  /** Validates the selection against the live model catalog without creating a Session. */
  validateLaunchModel(request: LaunchModelRequest): Promise<SessionsResult<null>>;
  /** Whether the id still exists: absent means deleted, and a closed,
   * restorable Session exists. Reads only; never acquires or restores a
   * Session. */
  exists(request: { sessionId: string }): Promise<SessionsResult<{ exists: boolean }>>;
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
/** Process service `eventHub`, provided by EventHub to producer rows. A
 * `definePlugin` row injects `eventHub` and reads it with
 * `ctx.use<EventHub>('eventHub')`: the row loads only while EventHub runs,
 * and declares at `apply`. */
export interface EventHub {
  declare(declaration: EventHubDeclaration): Promise<void>;
  publish(request: EventHubPublishRequest): Promise<EventHubPublishReply>;
}

/** `eventSubscriptions.subscribe`: the subscription the calling row creates
 * for one Session (design A.3, §3.3). */
export interface EventSubscriptionCall {
  sessionId: string;
  types: string[];
  match?: Record<string, string>;
  mode?: 'queue' | 'steer' | 'append';
  /** Defaults to the Session's current default branch. */
  branchId?: string;
}
/** `eventSubscriptions.unsubscribe` (design A.3). */
export interface EventUnsubscribeCall {
  sessionId: string;
  subscriptionId: string;
}
/** Process service `eventSubscriptions`, EventHub's subscription core: a row
 * of any language manages the subscriptions of the Session it names, as
 * `eventhub.subscribe`, `eventhub.unsubscribe` and `eventhub.subscriptions`
 * do (design Appendix F). */
export interface EventSubscriptions {
  sources(): Promise<unknown>;
  subscribe(call: EventSubscriptionCall): Promise<unknown>;
  unsubscribe(call: EventUnsubscribeCall): Promise<unknown>;
  list(call: { sessionId: string }): Promise<unknown>;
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
  register(declaration: ToolDefinition, execute: ToolExecute, options?: ToolRegistrationOptions): Promise<void>;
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
  code: 'invalid_entry' | 'duplicate_marker' | 'too_large' | 'closed' | 'no_caller_row';
}
/** Session service `guideEntries`: a Session row registers the entry for a
 * marker it writes, which stays registered until the row unloads. The call
 * resolves with no value; a refusal throws a `GuideEntryError`. */
export interface GuideEntries {
  register(scope: GuideScope, entry: GuideEntry): Promise<void>;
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
export interface SubmitChecks {
  register(name: string, check: (request: SubmitCheckRequest, cancelled: () => Promise<void>) => Promise<SubmitCheckResult<string>>): Promise<void>;
  check(request: SubmitCheckRequest, cancelled: () => Promise<void>): Promise<SubmitCheckResult<{check: string; message: string}>>;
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

/** Process data face `sessionFiles`; errors reject with SessionFileFailure {code,message}. */
export interface SessionFiles {
  put(request: { sessionId: string; name: string; content: string }): Promise<StoredSessionFile>;
  import(request: { sessionId: string; name: string; source: string }): Promise<StoredSessionFile>;
  read(request: { sessionId: string; fileId: string; offset: number }): Promise<{ data: string; eof: boolean }>;
  size(request: { sessionId: string; fileId: string }): Promise<number | bigint>;
  register(request: { sessionId: string; path: string }): Promise<{}>;
  owns(request: { sessionId: string; path: string }): Promise<{ owned: boolean }>;
  ownedPaths(request: { sessionId: string }): Promise<{ paths: string[] }>;
}
export interface StoredSessionFile { fileId: string; path: string; bytes: number }

/** Process data face owned by the managed provider; credentials remain with the owner. */
export interface ManagedSearch {
  /** Rejects with unavailable or search_failed; abandoning the call cancels the request. */
  search(request: { query: string; count: number }): Promise<{
    results: { title: string; url: string; snippet: string; publishedAt?: string }[]
  }>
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
export interface SqliteStorage {
  storageReport(request: Record<string, never>): Promise<{ databaseBytes: number; walBytes: number; reclaimableBytes: number }>;
}

/** Process repository operations for trusted plugins, generated from SessionStore's
 * methods: Rust callers and other languages call the same operations. Ids are not
 * scoped to the caller. Create/fork admit only lowercase ASCII ids — one to
 * sixty-four characters of `[a-z0-9_-]`, never a Windows reserved device name;
 * delete applies only the single normal path component check. */
export type Store = import('./branch-services.js').SessionStore;

/** `store.catalog`'s request (`protocol::Catalog`). Declared by hand because the
 * generator cannot read its decoding: the optional fields may be omitted but not
 * `null`, and `cwd` is one workspace path or a non-empty list of them. */
export type StoreCatalogRequest = {
  limit?: number;
  cursor?: string;
  query?: string;
  cwd?: string | string[];
  /** The Sessions this read selects, as a set of ids (#2246). */
  sessionIds?: string[];
  withPreview?: boolean;
  withInternal?: boolean;
  withAcpSessions?: boolean;
  withAcpHistory?: boolean;
  withAutomationSessions?: boolean;
  includeClosed?: boolean;
};
/** A stored Session row's fields (`protocol::SessionInfo`). The title fields are
 * one flattened group, all present or all absent. */
export type StoreSessionInfo = {
  sessionId: string;
  cwd: string;
  model: import('./branch-services.js').ModelId;
  createdAt: number | bigint;
  running: boolean;
  sequence: number | bigint;
  attachedClients: number | bigint;
  agentId?: string;
  origin?: import('./branch-services.js').SessionOrigin;
  parentSessionId?: string;
} & Partial<{
  title: string | null;
  titleSource: 'auto' | 'manual' | null;
  titleRevision: number | bigint;
}>;
/** One `store.catalog` row (`protocol::SessionSummary`): the Session's fields,
 * the attention counts as a flattened group that is all present or all absent,
 * and the row's own fields. */
export type StoreSessionSummary = StoreSessionInfo
  & Partial<{
    pendingApprovalCount: number | bigint;
    pendingQuestionCount: number | bigint;
    lastAttentionAt: number | bigint;
  }>
  & {
    preview?: string;
    updatedAt: number | bigint;
    /** Whether this daemon closed the Session; only a read that asked for closed Sessions lists it. */
    closed: boolean;
    /** The canonical source workspace of the managed worktree the Session was created in. */
    sourceCwd?: string;
  };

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
  info: { id: string; parent?: string; branch_point?: number; create_anchor?: number; title?: string };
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
  query(request: { scope: TimelineReadScope; query: import('./branch-services.js').QuerySpec; page?: import('./branch-services.js').QueryPage | null }): Promise<{ result: import('./branch-services.js').QueryOutput; next: import('./branch-services.js').QueryCursor | null }>;
  trace(request: { sessionId: string; branchId: string; sequence: number }): Promise<{ trace: TimelineTrace | null }>;
  batchEnd(request: { sessionId: string; branchId: string; sequence: number }): Promise<{}>;
  batchEndAt(request: { sessionId: string; branchId: string; sequence: number }): Promise<{ sequence: number }>;
  saveSnapshot(request: { sessionId: string; branchId: string; snapshot: TimelineRecoverySnapshot }): Promise<{}>;
  latestSnapshot(request: { sessionId: string; branchId: string; through: number; interpreter: string }): Promise<{ snapshot: TimelineRecoverySnapshot | null }>;
}

export type FsEntryName = string | { Unix: number[] } | { Windows: number[] };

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
/** Session service owned by Collaboration; reads an active delegation without changing it. */
export interface CollaborationSession {
  approvalDestination(request: { memberSessionId: string }): ApprovalDestination | null;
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
  get(request: Record<string, never>): ToolSourcesState
  observe(request: Record<string, never>, onState: (state: ToolSourcesState) => void | Promise<void>): Promise<void>
}
