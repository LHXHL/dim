import type { AgentEvent, JsonValue, JsonObject } from "./client-protocol.js";
export type { AgentEvent, JsonValue, JsonObject } from "./client-protocol.js";
/** Named services implemented by Dim's App Server. No runtime code is exported. */
export type FileKind = import('./branch-services.js').EntryKind;
export type FileEntry = import('./branch-services.js').PluginFileEntry;

/** JSON data carried by the native bridge. Integers outside JavaScript's safe range
 * arrive as bigint; sending back bigint requires a signed or unsigned 64-bit value.
 * Numbers must be finite. This is not the external client's JSON encoding. */
export type BridgeJsonValue = null | boolean | number | bigint | string | BridgeJsonValue[] | BridgeJsonObject;
export type BridgeJsonObject = { [key: string]: BridgeJsonValue };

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
 * `create(request, start, discard)` builds the worktree and calls `start` with
 * it before releasing the path. `start` creates the Session and returns its
 * result directly; `discard` is the separate required third argument invoked
 * before a dropped caller's rollback.
 * A rejected `start` must delete its Session itself. The owner never deletes a
 * Session, so a disconnected callback leaves its Session and the worktree. */
export type ManagedWorktrees = import('./branch-services.js').ManagedWorktreesService;
export interface ModelId { providerId: string; modelId: string }
export interface ProviderUsage {
  promptTokens: number; completionTokens: number; totalTokens: number;
  cacheReadTokens?: number; cacheWriteTokens?: number;
  /** The part of `completionTokens` spent thinking, already inside it and
   * in `totalTokens`. */
  reasoningTokens?: number;
  cost?: number; currency?: string;
}
export type ProviderInvokeRequest = import('./branch-services.js').InvokeRequest;
export type ProviderInvokeReply = import('./branch-services.js').InvokeReply;

export type ModalityTargetReply = import('./branch-services.js').TargetReply;
export type ModalityTargetError = import('./branch-services.js').TargetErrorThrown;
export type ModalityReason = import('./branch-services.js').Reason;
export type ModalityOption = import('./branch-services.js').OptionSnapshot;
export type ModalityOperation = import('./branch-services.js').OperationSnapshot;
export type ModalityCategory = import('./branch-services.js').CategorySnapshot;
export type ModalitySnapshot = Awaited<ReturnType<import('./branch-services.js').ModalityTasks['capabilities']>>;
export type ModalityTaskState = import('./branch-services.js').TaskState;
export type ModalityTaskRecord = import('./branch-services.js').TaskRecord;
export type ModalityTaskFileSource = import('./branch-services.js').TaskFileSource;

export type PermissionPreset = 'read-only' | 'workspace-write' | 'full-access';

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
export type WorktreeRequest = import('./branch-services.js').CreateWorktree;
export type WorktreeReply = import('./branch-services.js').CreatedWorktreeReply;

export type GoalViewStatus =
  | { kind: 'active' }
  | { kind: 'paused'; reason: string }
  | { kind: 'completed' }
  | { kind: 'blocked' }
  | { kind: 'none' };
export interface GoalView {
  objective: string;
  status: GoalViewStatus;
  evaluator: boolean;
}
export interface GoalRead {
  branchId: string;
  through: number | bigint;
  goal: GoalView | null;
}

/** Named workspace root index (wire-compatible with numeric `0` and named `'workspace'`). */
export type WORKSPACE_ROOT = 0;
export type NamedRoot = 'workspace';
export type FileStorageRoot = number | bigint | NamedRoot;
export type RootRef = { root: FileStorageRoot };

export type {
  BranchEventEnvelope,
  CoreBranchEvent,
  BuiltinExtensionBranchEvent,
  KnownBranchEvent,
  ReservedEventDomain,
  CustomBranchEvent,
  ModelCallData,
  ModelUsageData,
  ModelStartData,
  ModelOutputEndData,
  ToolCallData,
  ToolResultData,
  TurnStartData,
  TurnEndData,
  BranchCreateData,
  InputMessageData,
  RootPathReply,
  StoreQueryScope,
  KeyedQueryScope,
  BranchQueryScope,
  CatalogRequest,
  TimelineQueryRequest,
} from './branch-services.js';

/** Native C5 bridge events retain number | bigint sequences and narrow by `(type, name)`. */
export type BranchEvent<Extra = never> = import('./branch-services.js').KnownBranchEvent | Extra;
/** The services Dim's Rust types serve to other languages, by name:
 * `ctx.use<Services['name']>('name')`. */
export type {
  AgentErrorThrown, AgentLoop, LoopPhase, LoopSnapshot, LoopOperationError, LoopOperationErrorThrown,
  AgentDescriptionsReply, ApprovalDestination, CollaborationSession, DestinationRequest,
  CollaborationMembers, PeerMemberService, CollaborationMessageMode, CollaborationOutcome,
  MemberProfile, MemberReadQuery, MemberCall, MemberCatalogEntry, MemberStatus,
  MemberParticipant, MemberReply, MemberError, MemberErrorThrown,
  MemberRegistrationError, MemberRegistrationErrorThrown,
  ModelProvider, ModelProgress, ModelFailureKind, RetryProgress, ToolProgress,
  BranchLifecycle, Dispatcher, PartRegistry, PartScope,
  ProcessActivity, ProcessActivityError, ProcessActivityErrorThrown, ProcessFault,
  ShutdownRequest, ShutdownReply, ShutdownError, ShutdownErrorThrown,
  ReservedMethods, ReservedMethodsRequest, ReservedMethod, ReservedMethodsError, ReservedMethodsErrorThrown,
  ManagementMethods, SessionMethods, Interruption, MethodDecl, MethodCallOrigin,
  ForeignMethodCall, DirectReply, ForeignMethodReply, MethodListed,
  MethodRegistrationError, MethodRegistrationErrorThrown,
  CallChannel, NotifyRequest, ClosedRequest, CallChannelError, CallChannelErrorThrown,
  Connection, SessionPresenceRequest, SessionPresencesReply, ClientPresence, ClientChannel,
  ListenAddresses, BoundAddresses, ListenAddressesError, ListenAddressesErrorThrown,
  Services, SessionDescription, SessionFault, SessionLifecycle, SessionScope, SessionLoader,
  TimelineTree, Timeline, TimelineContext, TimelineStoreFace, BranchLine,
  PermissionState, SessionPermissions, Sessions, SessionsErrorThrown,
  LaunchRequest, LaunchModelRequest, LaunchReply, HistoryRequest, HistoryPage,
  Approval, InputQueue, Wait, BackgroundExec, Questions, ShellSession,
  WorktreeAssociations, FileStorage, CredentialVariables, ToolHost, ExecShellSettingsService, Toolchains,
  HostPlatform, HostInfo, ShellStatus, SandboxBackend, ExecShellRuntime, Os, ShellEdition,
  ShellSource, OutputEncoding, OutputPage, OutputTail, OutputPathReply,
  SpawnRequest, SpawnReply, WaitRequest, WaitReply, TaskRequest, OutputRequest, HostPlatformError,
  ShellRequest, ShellWrite, ShellCommandStart, ShellJobStart, ShellResize, OutputLimits,
  SpawnWithStdinRequest, SpawnWithStdinReply, ConfinedRequest, ConfinedReply, ChildPathRequest,
  RemoveOutputDirectoryRequest,
  UiExtensions, PluginRequest, RegisterRequest, ExtensionResourceRequest, ExtensionPageRequest,
  Package, Panel, PanelTitle, Method, MethodScope, Extension, Unavailable, Directory,
  UiExtensionsError, UiExtensionsErrorThrown,
  UiResources, PublishFile, ResourceRef, ResourceRequest, ResourceStat, ResourcePageRequest,
  ResourcePage, ResourceError, ResourceErrorThrown,
  Settings, SourceDeclaration, SourceId, SettingsScope, SettingsSnapshot, ReadSettings, Change,
  ReadUser, ReplaceUser, AgentDocument, AgentSet, DeclaredSources, DeclaredSource,
  AuthorizeProject, ProjectAuthorized, SettingsFaceError, SettingsFaceErrorThrown,
  ExecutionSettings, Switches, ExecutionSettingsError, ExecutionSettingsErrorThrown,
  PromptSettings, PromptText, PromptSettingsError, PromptSettingsErrorThrown,
  PromptSuggestionConfig, PromptSuggestionSettings,
  PromptSuggestionSettingsError, PromptSuggestionSettingsErrorThrown,
  HookSources, ReadHookSourcesRequest, HookSourcesError, HookSourcesErrorThrown,
  PermissionRules, PermissionRulesReply, PermissionRulesError, PermissionRulesErrorThrown,
  SessionGrants, SessionGrant, SessionGrantsSnapshot, SessionGrantsError, SessionGrantsErrorThrown,
  CommandRule, CommandMatch, CommandRuleDecision,
  Permission,
  SkillsCatalog, SkillRoot, PluginRoot, SkillsBranch, SkillSummary,
  SkillsFaceError, SkillsFaceErrorThrown,
  HooksService, RegisterHooksPlugin, RegisterHookCallback, CallbackHookEvent,
  HookCallbackEvent, HookCallbackToolResponse, HookCallbackReply, HookCallbackDecision,
  OnFailure, HooksPluginRequest, HookRefusal, HookSourcesRequest,
  HookSourcesSnapshot, HooksFaceError, HooksFaceErrorThrown,
  McpService, McpSession, RegisterMcpPlugin, McpPluginRequest, McpFaceError, McpFaceErrorThrown,
  McpErrorThrown,
  CodeModeLine, RunProgram, CodeModeError, CodeModeErrorThrown,
  CodeModeSlots, CodeModeSlotsError, CodeModeSlotsErrorThrown,
  SubmitChecks, SubmitCheckRequest, SubmitCheckAnswer, SubmitCheckReply, SubmitCheckError, SubmitCheckErrorThrown,
  SubmitCheckRegistrationError, SubmitCheckRegistrationErrorThrown,
  GuideEntries, GuideEntry, GuideScope, GuideComposeRequest, GuideEntryError, GuideEntryErrorThrown,
  GuideObserveError, GuideObserveErrorThrown, SystemPrompt,
  ToolSourcesView, ToolSourceRejection, ToolSourceStatus, ToolSourcesState,
  ToolSourcesObserveError, ToolSourcesObserveErrorThrown,
  ToolRegistry, ToolRegistrationOptions, Declarations, Adoption, Released, Claimed, RunCall, ResolveWrite, ClaimCalls, ReleaseClaims,
  ToolConcurrency, ToolMode, ToolError, ToolErrorThrown,
  PluginFiles, PluginFileError, PluginFileErrorThrown,
  PluginRecords, RecordError, RecordErrorThrown,
  SessionFiles, StoredSessionFile, SessionFileFailure, SessionFileFailureThrown,
  StoreService, StoreError, StoreErrorThrown,
  ManagedWorktreesService, WorktreeServiceError, WorktreeServiceErrorThrown,
  DimAccount, AccountError, AccountErrorThrown,
  ProviderService, ModelPortError, ModelPortErrorThrown,
  EventHub, EventHubError, EventHubErrorThrown,
  ScheduleJobs, SchedulerError, SchedulerErrorThrown,
  ModalityTasks, ModalityTasksError, ModalityTasksErrorThrown,
  ModalityTargets, TargetError, TargetErrorThrown,
  GoalLine, GoalLineFailure, GoalLineFailureThrown,
  WorkflowRuns,
} from './branch-services.js';
export type {
  Prompt, PromptConfigure, PromptSourceAdoption, ConfigureOutcome, ConfigureUpdate,
  PromptConfigureError, PromptConfigureErrorThrown,
  ContextPreparation, ContextUsage, BaselineSource,
  ContextUsageError, ContextUsageErrorThrown,
} from './branch-services.js';
/** Registered `PromptSources` loaders receive `(target, loadId)` and observe caller cancellation or owner close via `promptSources.cancelled(loadId)` while settling their returned result. */
export type {
  PromptEntry, PromptDelivery, PromptScope, PromptSourceTarget,
  PromptSources, PromptLoadError, PromptLoadErrorThrown,
  PromptRegistrationError, PromptRegistrationErrorThrown,
} from './branch-services.js';
/** `SessionLanguage.set` updates the in-memory session cell and returns `{ previous, version }`; callers persisting or adopting a language change must also write the session record and trigger `dim/language` prompt adoption with that version. */
export type {
  SessionLanguage, SessionLanguageReply, SessionLanguageChange, ReplyLanguage,
  SessionEnvironments, SessionEnvironmentsState, SessionEnvironmentsConfig, SessionEnvEntry,
  SessionEnvError, SessionEnvErrorThrown,
} from './branch-services.js';
export type SessionsErrorCode = import('./branch-services.js').SessionsErrorThrown['code'];

export type EventHubType = import('./branch-services.js').TypeDeclaration;
export type EventHubDeclaration = import('./branch-services.js').DeclareRequest;
export type EventHubSource = import('./branch-services.js').SourceReport;
export type EventHubSourcesReply = import('./branch-services.js').SourcesReply;
export type EventHubOrigin = EventHubSubscription['origin'];
export type EventHubSubscribeTarget = import('./branch-services.js').SubscribeTarget;
export type EventHubSubscribeRequest = import('./branch-services.js').SubscribeRequest;
export type EventHubSubscribeReply = import('./branch-services.js').SubscribeReply;
export type EventHubUnsubscribeRequest = import('./branch-services.js').UnsubscribeRequest;
export type EventHubListRequest = import('./branch-services.js').ListSubscriptionsRequest;
export type EventHubLastFailure = import('./branch-services.js').LastFailure;
export type EventHubSubscription = import('./branch-services.js').Subscription;
export type EventHubSubscriptionsReply = import('./branch-services.js').SubscriptionsReply;
export type EventHubPublishRequest = import('./branch-services.js').PublishRequest;
export type EventHubGoneCode = import('./branch-services.js').GoneCode;
export type EventHubFailedCode = import('./branch-services.js').FailedCode;
export type EventHubDelivery = EventHubPublishReply['deliveries'][number];
export type EventHubPublishReply = import('./branch-services.js').Receipt;
export type EventHubErrorCode = import('./branch-services.js').EventHubErrorThrown['code'];

export type ScheduleJobCaller = NonNullable<Parameters<import('./branch-services.js').ScheduleJobs['create']>[0]['caller']>;
export type ScheduleJobSchedule = import('./branch-services.js').Schedule;
export type ScheduleJobTargetInput = import('./branch-services.js').TargetInput;
export type ScheduleJobListRequest = import('./branch-services.js').JobListRequest;
export type ScheduleJobRequest = import('./branch-services.js').JobRequest;
export type ScheduleJobSetEnabledRequest = import('./branch-services.js').SetEnabledRequest;
export type ScheduleJobHistoryRequest = import('./branch-services.js').JobHistoryRequest;
export type ScheduleJobWriteRequest = import('./branch-services.js').JobWriteRequest;
export type SchedulerErrorCode = import('./branch-services.js').SchedulerErrorThrown['code'];
export type ScheduleJobOrigin = ScheduleJobView['created_by'];
export type ScheduleJobTarget = NonNullable<ScheduleJobView['target']>;
export type ScheduleJobDisabledReason = import('./branch-services.js').DisabledReason;
export type ScheduleJobView = import('./branch-services.js').JobView;
export type ScheduleDeliveryState = import('./branch-services.js').DeliveryState;
export type ScheduleSessionOrigin = 'launch' | 'reuse';
export type ScheduleReportTo = import('./branch-services.js').ReportTo;
export type ScheduleDelivery = ScheduleJobHistoryReply['runs'][number];
export type ScheduleJobListItem = import('./branch-services.js').JobListItem;
export type ScheduleJobListReply = import('./branch-services.js').JobListReply;
export type ScheduleJobReply = import('./branch-services.js').JobReply;
export type ScheduleJobDeleteReply = import('./branch-services.js').DeleteJobReply;
export type ScheduleJobHistoryReply = import('./branch-services.js').JobHistoryReply;

/** The host's creation-time snapshot (`sessionConfig.get()`, `ToolCall.config`);
 * provider-owned nested objects remain JSON. */
export interface SessionConfig {
  readonly projectInstructions?: 'auto' | 'off';
  readonly userInstructions?: 'auto' | 'off';
  readonly environmentContext?: 'auto' | 'off';
  readonly inputGuide?: 'auto' | 'off';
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
  /** The Session's creation-time Skill selection snapshot; absent: creation set no selection limit, so every enabled Skill is offered. Do not re-resolve the current Agent or host default. */
  readonly skills?: readonly string[];
  readonly collaborationRole: 'leader' | 'member';
  /** Native serde omits true; absence means interactive. */
  readonly interactive?: false;
  readonly excludedTools?: readonly string[];
  readonly language?: import('./branch-services.js').ReplyLanguage;
  readonly initialTitle?: string;
  readonly onDemandEnvs?: readonly string[];
}

/**
 * A record on `session/{sessionId}`, the Session's channel on the bus: a row
 * listens with ``ctx.on(`session/${sessionId}`, listener)``. `event` carries one
 * dispatched branch event (envelope and data unchanged); the other kinds
 * belong to their owners and a row that only observes events skips them.
 */
export type SessionBroadcast<Extra = never> =
  | { kind: 'event'; branchId: string; event: BranchEvent<Extra> }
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
  mcpServerId?: never;
  mcpOriginalToolName?: never;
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
export type ToolCall = import('./branch-services.js').ForeignToolCall;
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
export type ToolExecute = (call: ToolCall, cancelled: Promise<void>) => ToolResult | Promise<ToolResult>;

export type MethodCall = import('./branch-services.js').ForeignMethodCall;
export interface SessionMethodCall extends Omit<MethodCall, 'params'> {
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
export type MethodDeclaration = import('./branch-services.js').MethodDecl;
export type SessionMethodDeclaration = MethodDeclaration;
export type SessionMethodReply<T = BridgeJsonValue> = MethodReply<T>;
/** How a registered management namespace serves one call; observe cancellation via `managementMethods.cancelled(call.callId)` and stream progress via `managementMethods.progress(call.callId, data)`. */
export type MethodHandler<T = BridgeJsonValue> = (call: MethodCall) => Promise<MethodReply<T>>;
/** How a registered Session namespace serves one call; observe cancellation via `sessionMethods.cancelled(call.callId)` and stream progress via `sessionMethods.progress(call.callId, data)`. */
export type SessionMethodHandler<T = BridgeJsonValue> = (call: SessionMethodCall) => Promise<SessionMethodReply<T>>;
export type SubmitCheckResult<W> = { kind: 'proceed'; blocks: string[]; warnings: W[] }
  | { kind: 'block'; message: string };

export type CallChannelErrorCode = import('./branch-services.js').CallChannelError['code'];

export type AccountTitleReply = import('./branch-services.js').TitleReply;
export type AccountCredential = Awaited<ReturnType<import('./branch-services.js').DimAccount['credential']>>;

export interface WorktreeDirectory { repository: string; root: string }
/** One Session's recorded managed-worktree creation: the Session, the directory's Git common directory and root, and the canonical source workspace the worktree was created from. */
export type WorktreeOrigin = { sessionId: string; repository: string; root: string; source: string }
export type TimelineReadScope = import('./branch-services.js').TimelineReadScope;
export type StoredAgentProfile = {
  name: string; description: string; systemPrompt: string; tools?: string[]; skills?: string[]; model?: ModelId;
};
/** A full Agent profile; member catalogs carry the skill-free MemberProfile. */
export type AgentProfile = import('./branch-services.js').MemberProfile & {
  skills?: string[];
};
export type StoredProviderSelection = { provider_id: string; model_id: string; version: number };

export type Store = import('./branch-services.js').StoreService;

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
  archived?: 'exclude' | 'include' | 'only';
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
  origin?: 'client' | 'acp' | 'internal' | 'unknown' | 'automation';
  parentSessionId?: string;
  archivedAt?: number | bigint;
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
    branches?: {
      defaultBranchId: string;
      branchCount: number | bigint;
      openBranchCount: number | bigint;
      hasBranches: boolean;
    };
  };

/** Session Timeline storage binding; resource-faces §5. Generated from TimelineStoreFace's
 * methods; native append stays beside its state owner. */
export type StoredTimelineEvent = import('./branch-services.js').StoredEvent;
export type TimelineTrace = import('./branch-services.js').TimelineTrace;
export type StoredTimelineBranch = import('./branch-services.js').StoredBranch;
export interface TimelineRecoverySnapshot {
  sequence: number | bigint;
  event_id: string;
  interpreter: string;
  state: string;
}
export type TimelineStoreCompletion = import('./branch-services.js').CommitNotice;
export type TimelineAppend = import('./branch-services.js').TimelineAppend;
export type TimelineStore = import('./branch-services.js').TimelineStoreFace;

export type FsEntryName = string | { Unix: number[] } | { Windows: number[] };

export type SkillIssue =
  | { kind: 'invalidManifest'; path: string; reason: string }
  | { kind: 'unreadable'; path: string; reason: string }
  | { kind: 'rootUnreadable'; root: string; reason: string }
  | { kind: 'scanLimitReached'; root: string };

export type HookSourceSnapshot = {
  id: string;
  path: FsEntryName | null;
  enabled: boolean;
  state: 'ok' | 'missing' | { invalid: string };
  document: BridgeJsonValue | null;
};

export type EnvironmentManifest = import('./branch-services.js').EnvironmentManifest;
export type EnvManifestService = import('./branch-services.js').EnvManifestService;
export type EnvironmentWake = import('./branch-services.js').EnvironmentWake;
export type ExternalTurnSink = import('./branch-services.js').ExternalTurnSink;

/** Remote endpoint services registered per mounted target name `<target>` by `dim-endpoint`. */
export type RemoteTargetServices<T extends string> = {
  [K in T as `env@${K}`]: import('./branch-services.js').EnvManifestService;
} & {
  [K in T as `hostPlatform@${K}`]: import('./branch-services.js').HostPlatform;
} & {
  [K in T as `fileStorage@${K}`]: import('./branch-services.js').FileStorage;
};
export type {
  AdviceRequest,
  AdviceReply,
  TimelineQuery,
  TimelineQueryScope,
  QuerySpec,
  QueryFilter,
  QueryOperand,
  QuerySelect,
  QueryPage,
  QueryResult,
  QueryOutput,
  ProcessServices,
  SessionServices,
  BranchServices,
} from './branch-services.js';

/** Function returning a Promise that stays pending until the call is cancelled (pass `() => cancelled` inside ToolExecute, or `() => new Promise<void>(() => {})` when uncancellable; never pass `() => {}`). */
export type CancelSignal = () => Promise<void>;

export type VisibleProcessServices = import('./branch-services.js').ProcessServices;
export type VisibleSessionServices =
  & import('./branch-services.js').ProcessServices
  & import('./branch-services.js').SessionServices;
export type VisibleBranchServices =
  & import('./branch-services.js').ProcessServices
  & import('./branch-services.js').SessionServices
  & import('./branch-services.js').BranchServices;

export interface ScopedContext<S, Extra extends Record<string, unknown> = Record<never, never>> {
  use<K extends keyof (S & Extra)>(name: K): (S & Extra)[K];
  get<K extends keyof (S & Extra)>(name: K): (S & Extra)[K] | undefined;
  provide(name: string, value: unknown): () => unknown;
  on<Extra = never>(event: `session/${string}`, listener: (event: SessionBroadcast<Extra>) => void | Promise<void>): () => void;
  on(event: string, listener: (...args: any[]) => unknown): () => void;
  emit(event: string, ...args: unknown[]): void;
  effect(cleanup: () => unknown): void;
}
export type ProcessContext<Extra extends Record<string, unknown> = Record<never, never>> =
  ScopedContext<VisibleProcessServices, Extra>;
export type SessionContext<Extra extends Record<string, unknown> = Record<never, never>> =
  ScopedContext<VisibleSessionServices, Extra>;
export type BranchContext<Extra extends Record<string, unknown> = Record<never, never>> =
  ScopedContext<VisibleBranchServices, Extra>;

export interface ScopedPluginSpec<S, C = unknown, Extra extends Record<string, unknown> = Record<never, never>> {
  name?: string;
  inject: readonly (keyof (S & Extra) & string)[];
  optional?: readonly (keyof (S & Extra) & string)[];
  provides?: Record<string, Record<string, 'sync' | 'async'>>;
  apply(ctx: ScopedContext<S, Extra>, config: C): void | (() => unknown) | Promise<void | (() => unknown)>;
}
export type ProcessPluginSpec<C = unknown, Extra extends Record<string, unknown> = Record<never, never>> =
  ScopedPluginSpec<VisibleProcessServices, C, Extra>;
export type SessionPluginSpec<C = unknown, Extra extends Record<string, unknown> = Record<never, never>> =
  ScopedPluginSpec<VisibleSessionServices, C, Extra>;
export type BranchPluginSpec<C = unknown, Extra extends Record<string, unknown> = Record<never, never>> =
  ScopedPluginSpec<VisibleBranchServices, C, Extra>;
