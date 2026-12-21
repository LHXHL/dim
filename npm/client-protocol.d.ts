/**
 * App Server protocol v3: the methods and notifications the web workspace uses.
 *
 * Hand-written from `crates/dim-app-server/src/protocol.rs` and
 * `tree_protocol.rs`. Values of these types come only from the readers in
 * `read.ts`; the rest of the app uses them as they are.
 */


/** The Session's main line; other branches are its lines. */

export type ModelId = { providerId: string; modelId: string }

export type SessionTitle = {
  title: string | null
  titleSource: "auto" | "manual" | null
  titleRevision: number
}

export type HelloResult = {
  instanceId: string
  serverVersion: string
  /** The daemon's artifact stamp; absent when its build left none. */
  buildId?: string
  daemonProfile?: { kind: "product" | "mock" } | { kind: "configured"; modelConfigSha256: string }
  protocolVersion: number
  /** Methods and capabilities this connection may use (v3 always sends the list). */
  features: string[]
}

/** Counts of live, answerable requests. Times are Unix milliseconds. */
export type SessionAttention = {
  pendingApprovalCount: number
  pendingQuestionCount: number
  lastAttentionAt?: number
}

/** Params of session.attention.changed on a subscribed control connection. */
export type SessionAttentionChanged = SessionAttention & { sessionId: string }

export type AttentionCursor = { sessionId: string; branchId: string }
export type AttentionPage = {
  branches: (AttentionCursor & SessionAttention)[]
  nextCursor?: AttentionCursor
}

export type BranchSummary = {
  defaultBranchId: string
  branchCount: number
  openBranchCount: number
  hasBranches: boolean
}

/** `session.summaries`: SessionInfo flattened with the summary fields. */
export type SessionSummary = SessionTitle & Partial<SessionAttention> & {
  sessionId: string
  cwd: string
  model: ModelId
  /** Unix milliseconds. */
  createdAt: number
  running: boolean
  sequence: number
  preview?: string
  origin?: "client" | "acp" | "internal" | "unknown" | "automation"
  parentSessionId?: string
  /** Unix milliseconds of the last main-branch event. */
  updatedAt: number
  /** Whether this daemon closed the Session, reported by a read that asked for closed rows. */
  closed?: boolean
  /** The canonical source workspace of the managed worktree this Session was created in; absent outside one. */
  sourceCwd?: string
  branches?: BranchSummary
}

export type CreateResult = { sessionId: string; model: ModelId; sequence: number }

export type HistoryPage = {
  nextBefore?: number
  turnStart?: number
  events: SessionEvent[]
  through: number
  nextAfter: number
  done: boolean
}

export type ModelUpdateResult = { model: ModelId; outcome: string }

/** `provider.list` entry; the reply carries no credentials. */
export type ProviderSummary = {
  providerId: string
  displayName: string
  enabled: boolean
  credentialConfigured: boolean
}

export type ProviderModel = {
  id: string
  name: string
  /** Set when the model cannot be selected right now. */
  unavailableReason?: string
  /** The reasoning effort values the model accepts, when it advertises reasoning preferences. */
  reasoningEfforts?: string[]
}

export type ProviderCatalog = {
  models: ProviderModel[]
  disabledModelIds: string[]
}

export type ApprovalDecision = "allow" | "deny"

export type BranchSource =
  | { kind: "tool"; turnId: string; requestId: string; callId: string }
  | { kind: "host"; operationId: string }
  | { kind: "user"; operationId: string }

export type ToolResult = {
  /** Text and durable images from the tool result. */
  text: string
  images?: ImageBlock[]
  isError: boolean
  /** The edit tool's display diff (`structuredContent.diff`). */
  diff?: string
}

/** The Timeline facts the projection folds; every other kind is `other`. */
export type RawBlock = { text: string; key?: string; retire: boolean }

/** A user message as the server holds it: content blocks forwarded unchanged to `session.input.withdraw`. */
export type UserInput = { content: Array<Record<string, unknown>> }

/** A stored image content block. */
export type ImageBlock = { type: "image"; source: { type: "file"; mediaType: string; fileId: string } }

/** The text shown for a stored attachment and its durable Session file reference. */
export type AttachmentBlock = { type: "attachment"; text: string; fileId: string; name: string; mediaType?: string; bytes: number }

/** A user message's own content in the order it was written. */
export type OperatorBlock = { type: "text"; text: string } | ImageBlock | AttachmentBlock

/** A stored image a withdrawn message carried, and the offset it keeps its place at in the draft. */
export type RestoredImage = { at: number; image: ImageBlock }
export type RestoredBlock = RestoredImage | { at: number; attachment: AttachmentBlock }

/**
 * Local files and pasted text held until the message is accepted, plus the
 * stored files a withdrawn queue message carried, which retain their identities.
 */
export type DraftAttachments = { images: File[]; files?: File[]; pastes: string[]; restored?: RestoredBlock[]; onProgress?: (percent: number) => void }

/** `session.submit.mode`: held for the next turn, or steered into the running one. */
export type SubmitMode = "queue" | "steer"

/** A file or directory the `@` mention picker offers: its path under the workspace and its absolute path. */
export type FileCandidate = { relativePath: string; absolutePath: string; dir: boolean }

/** The session permission presets, named as the server's `PermissionPreset` serializes them. */
export type PermissionPreset = "read-only" | "workspace-write" | "auto-review" | "full-access"

/** The preset and explicit tool exceptions of `main`. */
export type PermissionPolicy = {
  preset: PermissionPreset
  allowedTools: string[]
  disallowedTools: string[]
}

/** `session.permission.get`: the policy of `main` and the version a change must expect. */
export type PermissionState = { version: number; policy: PermissionPolicy }

/** The Session tool modes, named as the server's `ToolMode` serializes them. */
export type ToolMode = "normal" | "codemode" | "shell"

/** `session.tool_mode.get` and `.update`: the chosen mode and the mode in force. */
export type ToolModeState = { mode: ToolMode; effective: ToolMode }

/** A message the server holds in the queue of a running branch: the operator's own blocks in order, one line of them, its Skills and its stored images. */
export type QueuedInput = { id: string; sequence: number; text: string; skills?: string[]; hooks?: number; content: OperatorBlock[]; user: UserInput }

/** Replacement for `session.input.withdraw`: provide new content or reuse the original input at its branch sequence. */
export type WithdrawSteer = { steer: UserInput; steerSequence?: never } | { steerSequence: number; steer?: never }

/**
 * `session.input.withdraw`: the queued input was removed, or the server had already adopted it.
 * `warnings` is present only when the call wrote a replacement Steer, and describes that replacement.
 */
export type WithdrawResult =
  | { status: "deleted"; warnings?: SubmitWarning[] }
  | { status: "notHeld"; warnings?: SubmitWarning[] }

/** The Timeline facts the projection folds; every other kind is `other`. */
/** A published MCP tool's entry and server-side name; v3+ projections only. */
export type McpToolIdentity = { serverId: string; toolName: string }

/** The risk vocabulary a permission decision reports; an unknown value means reject. */
export type PermissionRisk =
  | "read_filesystem"
  | "write_filesystem"
  | "execute_process"
  | "network"
  | "session"
  | "unclassified"

/** Where an MCP tool's entry came from. */
export type McpToolSource = "temporary" | "user" | "project" | "plugin"

/**
 * Which connection supplied a temporary MCP tool, relative to the connection
 * reading the approval: `self` supplied it, `other` is another live
 * connection, and `unknown` means no connection is recorded or the recorded
 * one has closed.
 */
export type McpToolOwner = "self" | "other" | "unknown"

/** The entry and server-side tool name an approval's MCP tool came from; `owner` is present only for `temporary`. */
export type McpToolOrigin = { source: McpToolSource; server: string; tool: string; owner?: McpToolOwner }

/** An approval's structured tool identity; `risk` is absent only from a daemon that predates it. */
export type ApprovalToolMeta = { name: string; risk?: PermissionRisk; mcp?: McpToolOrigin }

/** One tool declaration in `context/configured`'s lightweight projection. */
export type ConfiguredTool = { name: string; source: string; mcp?: McpToolIdentity }

export type ApprovalReviewRisk = "low" | "medium" | "high"
export type ApprovalReviewOutcome = "allow" | "deny" | "require_user_approval" | "fallback"
export type RuleSuggestion =
  | { kind: "workspace_grant"; path: string; grantKind: "file" | "dir"; mode: "read" | "write" }
  | { kind: "command_rule"; command: string; match: "exact" | "prefix" }
export type ApprovalReviewSummary = {
  risk: ApprovalReviewRisk
  summary: string
  suggestedRule?: RuleSuggestion
}
export type ActiveReview = {
  callId: string
  toolName: string
  startedAt: number
}

export type UsageTotals = {
  calls: number
  promptTokens: number
  completionTokens: number
  totalTokens: number
  cacheReadTokens?: number
  cacheWriteTokens?: number
  cost?: number
  currency?: string
}

export type SessionUsageSummary = {
  total: UsageTotals
  conversation: UsageTotals
  compaction: UsageTotals
  approvalReview: UsageTotals
}

export type EventContent =
  | { kind: "delegation-changed"; delivered: boolean }
  | { kind: "input"; text?: string; user?: UserInput; mode?: SubmitMode | "append"; content: OperatorBlock[]; skills?: string[]; hooks?: number; blocks: RawBlock[] }
  | { kind: "source-input"; text: string; mode?: string; blocks: RawBlock[] }
  | { kind: "input-consumed"; inputId: string }
  | { kind: "input-applied"; inputId: string }
  | { kind: "input-deleted"; inputId: string }
  | { kind: "permission-changed"; policy: PermissionPolicy }
  | { kind: "branch-start" }
  | { kind: "session-forked" }
  | { kind: "branch-create"; branchId: string; at: number | undefined; prompt: string; title?: string; source: BranchSource }
  | { kind: "branch-default"; branchId: string }
  | { kind: "branch-create-failed"; branchId: string; status: "failed" | "cancelled"; error: string }
  | { kind: "branch-end"; source: BranchSource; ancestor?: string }
  | { kind: "branch-ended"; branchId: string; source: BranchSource; ancestor?: string }
  | { kind: "turn-start"; turnId: string }
  | { kind: "turn-end"; turnId?: string; outcome: "completed" | "failed" | "cancelled"; error?: string }
  | { kind: "model-start"; requestId: string }
  | { kind: "thinking"; requestId: string; delta: string }
  | { kind: "text"; requestId: string; delta: string }
  | { kind: "tool-use-start"; requestId: string; callId: string; name: string; mcp?: McpToolIdentity }
  | { kind: "tool-use"; requestId: string; callId: string; name: string; input: Record<string, unknown>; mcp?: McpToolIdentity }
  | { kind: "tool-call"; requestId: string; asks: AskCall[] }
  | { kind: "tool-completed"; requestId: string; callId: string; result: ToolResult }
  | { kind: "tool-result"; requestId: string; results: Array<{ callId: string; result: ToolResult }> }
  | { kind: "model-end"; requestId: string; error?: string; presentation?: ProviderPresentation; failure?: ModelFailure; cancelled?: string }
  | { kind: "context-configured"; model: ModelId; tools?: ConfiguredTool[] }
  | { kind: "approval-review"; callId: string; toolName: string; outcome: ApprovalReviewOutcome; reason: string; approvalId?: string }
  | { kind: "other" }

/** A provider's own wording for a failure; it wins over the kind's line. */
export type ProviderPresentation = {
  source: string
  reason: string
  serverMessage?: string
  requestId?: string
  action?: string
}

/** Why a model request failed, as the terminal fact records it. */
export type ModelFailure = {
  kind: string
  status?: number
  providerCode?: string
  requestId?: string
  reason?: string
  cause: string[]
  attempts: number
  waitedMs: number
  retryAfterMs?: number
  /** A retry replaced an earlier attempt of this request; absent otherwise. */
  retried?: boolean
  /** The thinking block the final attempt left open, when it streamed one; written only with `retried`. */
  thinkingPartId?: string
}

export type SessionEvent = {
  id: string
  sequence: number
  /** Unix milliseconds at which the event's fact was recorded: the commit time, except a thinking block's first `step/thinking`, which carries the block's start. Order by `sequence`, not this field. */
  createAt: number
  /** v4 only: the outer call of a child tool batch. */
  parentCallId?: string
  content: EventContent
}

/** `session.branch_create`: the new line and where it was cut. */
export type BranchCreateResult = {
  branchId: string
  parentBranchId?: string
  branchPoint?: number
  createEvent?: number
  /** The line's short name; absent on the root and on older servers. */
  title?: string
  /** Work a submit check did not do; absent when it raised none. */
  warnings?: SubmitWarning[]
}


/**
 * Model output of a request not written to the Timeline yet.
 *
 * Continuation frames for an open thinking block omit the cumulative text
 * (`thinking: ""`) and carry `thinkingDelta` plus `thinkingBaseLength`
 * (Unicode scalar values from block start, `thinkingOffset + prevThinkingScalars`).
 * Clients retain `[0, thinkingBaseLength)` of the open block and append `thinkingDelta`.
 * First frames, attaches/reconnects, `thinkingOffset` handoffs, `thinkingPartId` switches,
 * non-prefix replacements, and retry/clear resets send a full `thinking` snapshot without
 * `thinkingDelta` or `thinkingBaseLength`.
 */
export type ModelProgress = {
  sessionId: string
  branchId: string
  requestId?: string
  /** Stable identity of the open thinking block, when one exists. */
  thinkingPartId?: string
  text: string
  /** Unicode scalar values of the request's `step/text` deltas before `text`. */
  textOffset: number
  thinking: string
  /** Unicode scalar values of the request's `step/thinking` deltas before `thinking`. */
  thinkingOffset: number
  /** Appended thinking suffix on continuation frames; absent on snapshot frames. */
  thinkingDelta?: string
  /** Unicode scalar position in the open thinking block where `thinkingDelta` begins (`thinkingOffset + prevThinkingScalars`). */
  thinkingBaseLength?: number
  /** Unix milliseconds at which the open thinking block started; absent when no block is open. */
  thinkingStartedAt?: number
  /** The retry this request is waiting to make, while it sleeps. */
  retry?: ModelRetryProgress
  /** Started calls whose arguments are not complete, in start order. */
  tools?: ModelProgressTool[]
}

/** A started call whose arguments are not complete. */
export type ModelProgressTool = { callId: string; name: string; arguments: string; mcp?: McpToolIdentity }

/** A retry a request is waiting for, shown while it sleeps. */
export type ModelRetryProgress = {
  /** The attempt about to run, at least 2. */
  attempt: number
  /** The total cap on attempts. */
  maxAttempts: number
  /** Unix milliseconds at which the attempt starts. */
  retryAtMs: number
  kind: string
  /** The failure's bounded reason. */
  reason?: string
}

export type ApprovalRequest = {
  sessionId: string
  branchId: string
  requestId: string
  /** The tool call that asks, when a tool asks. */
  callId?: string
  call: { name: string; input: Record<string, unknown>; mcp?: McpToolIdentity }
  reason: string
  env?: string
  /** Present only when the connection declared "session.approval.tool". */
  tool?: ApprovalToolMeta
  review?: ApprovalReviewSummary
  reviewFallback?: string
  unsandboxed?: boolean
}

export type EnvironmentManifest = {
  os: string
  arch: string
  home: string
  roots: string[]
}

export type SessionEnvView = {
  target: string
  cwd: string
  online: boolean
  manifest?: EnvironmentManifest
}

export type SessionEnvironmentsReply = {
  envs: SessionEnvView[]
  defaultEnv: string
  version: number
  outcome?: string
}

/** One question of an `ask_user` call, as the model wrote it and the boundary checked it. */
export type AskQuestion = {
  id: string
  header?: string
  question: string
  options: Array<{ label: string; description?: string }>
  multiSelect: boolean
  allowCustom: boolean
}

/** An `ask_user` call of a `step/tool-call` that waits for the user's answer. */
export type AskCall = { callId: string; questions: AskQuestion[] }

/** A waiting question, named by the branch, the batch's `requestId` and its call. */
export type PendingQuestion = { branchId: string; requestId: string; callId: string; questions: AskQuestion[] }

/** One answer per question; `custom` is the typed text. */
export type QuestionAnswer = { questionId: string; selected: string[]; custom?: string }

/** `session.context.compact`: the run finished, or the Session skipped it with a reason. */
export type CompactResult = { status: "completed" } | { status: "skipped"; reason: string }

/** `session.context.usage` of the main line; `baselineSource` says how the input count was made. */
export type ContextUsage = {
  contextWindow: number
  outputTokens: number
  thresholdTokens: number
  estimatedInputTokens: number
  baselineSource: string
}

export type MemberApprovalDescriptor = {
  delegationId: string
  member: { agentId: string; sessionId: string; branchId: string }
  requestId: string
  call: { name: string; input: Record<string, unknown>; mcp?: McpToolIdentity }
  reason: string
}
export type MemberApprovalDetail = { state: "pending"; approvalId: string; descriptor: MemberApprovalDescriptor } | { state: "ended" }

/** `turnId` is the active turn on protocol v3 and later, absent while the line is idle or reloading (#2290). */
export type StateNotice = { sessionId: string; branchId: string; running: boolean; stopping: boolean; turnId?: string }
export type HistoryQuery = { after?: number; through?: number; limit: number }
export type SubmitInput = { user: UserInput; mode: "queue" | "steer"; submissionId: string }
export type JsonValue = null | boolean | number | string | JsonValue[] | JsonObject;
export interface JsonObject { [key: string]: JsonValue }

/** Current native event envelope; each event owner defines its data fields. */
export interface AgentEvent {
  id: string;
  sequence: number;
  create_at: number;
  tags?: string[];
  type: string;
  name: string;
  data: JsonObject;
  /** v3 and later on `branch/create`: the line's title, carried in the envelope because the event data keeps the shape earlier clients decode. */
  title?: string;
  /** v4 only: the outer call of a child tool batch. */
  parent_call_id?: string;
  /** Extension events only: the producer's reading switches. */
  context_render?: boolean;
  context_state?: boolean;
}
export type TimelinePage = Omit<HistoryPage, "events"> & { events: AgentEvent[] }
/** Work a submit check did not do, for the caller to show (Hooks A.6.2). */
export type SubmitWarning = { check: string; message: string }
/** `warnings` is absent when no check raised one, and on protocol v1 and v2. */
export type SubmitResult = { event: AgentEvent; warnings?: SubmitWarning[] }
export type StopResult = { sequence: number }

export type Notification =
  | ({ method: "session.attention.changed" } & SessionAttentionChanged)
  | { method: "session.attention.reset" }
  | { method: "ui.extensions.changed"; revision: number }
  | { method: "session.event" | "session.display"; sessionId: string; branchId: string; event: SessionEvent }
  | ({ method: "session.state" } & StateNotice)
  | { method: "session.model.progress"; progress: ModelProgress }
  | { method: "approval.request"; request: ApprovalRequest }
  | { method: "approval.review_progress"; sessionId: string; branchId: string; reviews: ActiveReview[] }
  | { method: "approval.cancelled" | "approval.resolved"; sessionId: string; branchId: string; requestId: string }
  | { method: "memberApprovalEnded"; sessionId: string; branchId: string; approvalId: string }
  | { method: "session.title"; sessionId: string; data: SessionTitle }
  | { method: "session.environments"; sessionId: string; data: SessionEnvironmentsReply }
  | { method: "session.closed"; sessionId: string; reason?: string }
