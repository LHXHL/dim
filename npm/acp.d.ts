import type {
  ApprovalToolMeta,
  McpToolOrigin,
  McpToolOwner,
  McpToolSource,
  PermissionPreset,
  PermissionRisk,
} from "./client-protocol.js";

export type {
  ApprovalToolMeta,
  McpToolOrigin,
  McpToolOwner,
  McpToolSource,
  PermissionPreset,
  PermissionRisk,
} from "./client-protocol.js";

/** Dim's `_meta.dim` extension payload carried on ACP permission requests and prompt responses. */
export interface DimAcpMeta {
  /** Structured tool identity attached to ACP permission requests. */
  tool?: ApprovalToolMeta;
  /** Set on cancelled `session/prompt` responses when native cancellation could not be confirmed. */
  nativeCancellation?: "unconfirmed";
}

/** History cursor metadata attached under `_meta["dim/history"]` on session open/reload frames. */
export interface DimAcpHistoryMeta {
  through: number;
  before: number | null;
  complete: boolean;
  replace?: true;
}

/** Goal control action names supported by ACP `_meta.lody.goalControl`. */
export type LodyGoalAction = "set" | "pause" | "resume" | "clear";

/** Client-to-agent goal control payload under `_meta.lody.goalControl`. */
export type LodyGoalControl =
  | { version: 1; action: "set"; objective: string }
  | { version: 1; action: "pause" | "resume" | "clear" };

/** Agent-to-client goal snapshot carried under `_meta.lody.goal`. */
export interface LodyGoalSnapshot {
  objective: string;
  status: "active" | "complete" | "blocked" | "paused";
  lastReason?: string;
}

/** Startup configuration values under `_meta.lody.sessionConfig.configOptionValues`. */
export interface LodySessionConfigOptionValues {
  model?: string;
  mode?: PermissionPreset;
  effort?: string;
}

/** Client-to-agent session configuration payload under `_meta.lody.sessionConfig`. */
export interface LodySessionConfig {
  version: 1;
  modelId?: string;
  configOptionValues: LodySessionConfigOptionValues;
}

/** Client-to-agent fork anchor under `_meta.lody.forkAtTurn`. */
export interface LodyForkAtTurn {
  version: 1;
  turnId?: string;
}

/** Per-model reasoning effort declarations under `_meta.lody.modelCapabilities`. */
export interface LodyModelCapabilities {
  version: 1;
  models: Record<string, { effortValues: string[] }>;
}

/** Client capability declarations sent under `initialize.clientCapabilities._meta.lody`. */
export interface LodyClientCapabilitiesMeta {
  usage?: { version: 1 };
  subagentEvents?: { version: 1 };
  elicitation?: { version: 1 };
  sessionHistory?: { version: 1 | 2 };
  promptSuggestions?: { version: 1 };
}

/** Agent capability declarations returned under `initialize.agentCapabilities._meta.lody`. */
export interface LodyAgentCapabilitiesMeta {
  compaction: { version: 1 };
  tasks: { version: 1; background: true };
  subagentEvents: { version: 1 };
  usage?: { version: 1 };
  goal?: {
    version: 1;
    actions: LodyGoalAction[];
    controlActions: ("pause" | "clear")[];
    promptActions: LodyGoalAction[];
  };
  sessionTitle?: { version: 1 };
  promptSuggestions?: { version: 1 };
  sessionHistory?: { version: 1 | 2 };
  forkAtTurn?: { version: 1 };
  rateLimits?: { version: 1; query: true };
}

/** Elicitation metadata attached under `_meta.lody.elicitation`. */
export interface LodyElicitationMeta {
  version: 1;
  customAnswerFor?: string;
}

/** Background task projection metadata under `_meta.lody.task`. */
export type LodyBackgroundTaskMeta =
  | {
      version: 1;
      taskId: string;
      kind: "background";
      status: "in_progress";
      description: string;
      parentToolCallId: string;
      startedAtEpochSeconds: number;
    }
  | {
      version: 1;
      taskId: string;
      kind: "background";
      status: "completed" | "failed";
      endedAtEpochSeconds: number;
      summary: string;
    };

/** Context compaction activity metadata under `_meta.lody.activity`. */
export interface LodyCompactionActivityMeta {
  version: 1;
  kind: "context_compaction";
  automatic?: boolean;
  usedTokensBefore?: number;
  usedTokensAfter?: number;
  durationMs?: number;
  failureReason?: string;
}

/** Legacy `_meta.lody` compatibility extension payload. */
export interface LodyAcpMeta {
  turnId?: string;
  titleSource?: "generated" | "explicit";
  goal?: LodyGoalSnapshot | null;
  goalControl?: LodyGoalControl;
  sessionConfig?: LodySessionConfig;
  forkAtTurn?: LodyForkAtTurn;
  modelCapabilities?: LodyModelCapabilities;
  elicitation?: LodyElicitationMeta;
  usageScopeId?: string;
  task?: LodyBackgroundTaskMeta;
  activity?: LodyCompactionActivityMeta;
}

/** Top-level ACP `_meta` envelope for Dim and legacy Lody extensions. */
export interface AcpMeta {
  dim?: DimAcpMeta;
  "dim/history"?: DimAcpHistoryMeta;
  fileId?: string;
  "terminal-auth"?: boolean;
  lody?: LodyAcpMeta | LodyClientCapabilitiesMeta | LodyAgentCapabilitiesMeta;
  "ai.lody/elicitation"?: { version: 1 };
}

/** JSON-RPC `-32600` error `data` returned when a single NDJSON line exceeds the 16 MiB ACP frame limit. */
export interface AcpFrameTooLargeErrorData {
  code: "frame_too_large";
  maxBytes: number;
}

/** JSON-RPC `-32001` error `data` returned when no model provider is configured for ACP session creation. */
export interface AcpNoAvailableModelErrorData {
  code: "no_available_model";
  nativeAppError: "provider_failed";
}

/** JSON-RPC error `data` forwarded from native App Server failures. */
export interface AcpNativeErrorData {
  code: "native_error";
  nativeAppError: string | null;
}

/** JSON-RPC `-32602` error `data` returned when an unsupported `_meta.lody` control field is sent. */
export interface AcpUnsupportedControlErrorData {
  code: "unsupported_control";
  field: string;
}

/** JSON-RPC `-32002` error `data` returned by ACP v2 when a session is missing or closed (no `data.code`; check JSON-RPC `error.code`). */
export interface AcpSessionNotFoundErrorData {
  sessionId: string;
  code?: never;
}

/** JSON-RPC `-32002` error `data` returned by ACP v1 when a resource or session is missing (no `data.code`; check JSON-RPC `error.code`). */
export interface AcpResourceNotFoundErrorData {
  uri: string;
  code?: never;
}

/** Documented subset of structured `error.data` payloads produced by `dimcode acp`, including standard ACP `-32002` payloads and Dim-coded payloads. */
export type AcpKnownGatewayErrorData =
  | AcpFrameTooLargeErrorData
  | AcpNoAvailableModelErrorData
  | AcpNativeErrorData
  | AcpUnsupportedControlErrorData
  | AcpSessionNotFoundErrorData
  | AcpResourceNotFoundErrorData
  | { code: "daemon_unavailable"; sessionId?: string }
  | { code: "session_busy" }
  | { code: "session_closed" }
  | { code: "connection_closing" }
  | { code: "request_too_large" }
  | { code: "unsupported_content" }
  | { code: "unsupported_additional_directories" }
  | { code: "unsupported_history_version"; version: number }
  | { code: "conversation_changed"; sessionId: string }
  | { code: "submission_unknown"; sessionId: string; submissionId: string }
  | { code: "turn_failed"; errorKind?: "rate_limit" }
  | { code: "turn_outcome_unavailable"; inputId: string; turnId: string }
  | { code: "invalid_native_response"; method: string }
  | { code: "invalid_native_notification"; detail: string }
  | { code: "invalid_history_cursor"; detail?: string }
  | { code: "input_turn_lookup_unavailable" }
  | { code: "checked_attach_unavailable" }
  | { code: "bounded_history_unavailable" }
  | { code: "model_get_answered_another_line" }
  | { code: "authentication_failed" };

/** Open structured `error.data` envelope produced by `dimcode acp`. Standard ACP errors carry their code in JSON-RPC `error.code` and omit `data.code`; Dim-specific errors set `data.code`. */
export type AcpGatewayErrorData =
  | AcpKnownGatewayErrorData
  | { code?: string & {}; [key: string]: unknown };
