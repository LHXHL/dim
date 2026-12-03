// Generated from the service declarations; do not edit.

/** What a method's `Err(e)` throws: named after `e`'s type, `code` its variant, `message` its `Display`, `data` its serde value. */
export interface RustError<Name extends string = string, Code extends string = string, Data = unknown> extends Error {
  readonly name: Name
  readonly code: Code
  readonly data: Data
}

export interface AgentLoop {
  /**
   * [`Self::compact`] for a caller that reaches this line by id.
   * @throws {AgentErrorThrown}
   */
  compactCommand(): Promise<number | bigint>
}

export type BranchSource =
  | { kind: "tool"; turn_id: string; request_id: string; call_id: string }
  | /** A host operation: a client's own entry, or a plugin's id. */ { kind: "host"; operation_id: string }
  | /** A line a client opened through `session.branch_create`, whose opener is the user. It is a conversation line, so the core tells it from a plugin's without reading the operation's id. */ { kind: "user"; operation_id: string }

export type ApprovalCallData = {
  name: string
  input: import('./plugin.js').BridgeJsonObject
}

export type ApprovalRequestData = {
  approval_id: string
  source: BranchSource
  call: ApprovalCallData
  reason: string
}

/** Live requests held by one owner and the earliest start among them, in Unix milliseconds. */
export type PendingRequestSummary = {
  count: number | bigint
  oldestAt?: number | bigint | null
}

export type ApprovalDecision = "allow" | "deny"

export interface Approval {
  /**
   * The committed requests no answer or cancellation ended, in request
   * order: what the `approval` face's `pending` reads.
   */
  pending(): Promise<ApprovalRequestData[]>
  /** Counts published, unanswered requests on this branch, with their oldest creation time. */
  pendingSummary(): Promise<PendingRequestSummary>
  /**
   * Answers request `request_id` with `decision`: what the `approval`
   * face's `decide` calls, and answered once the branch dispatched the
   * answer.
   * @throws {ApprovalRespondErrorThrown}
   */
  decide(requestId: string, decision: ApprovalDecision): Promise<void>
}

export type BaselineSource = "provider_baseline" | "full_estimate"

/**
 * What a preparation at the committed head would write into
 * `context/budget`, plus the compaction threshold. Token counts are
 * estimates that travel as JSON numbers and may carry a fraction, so
 * clients decode them as `f64`.
 */
export type ContextUsage = {
  through: number | bigint
  contextWindow: number
  outputTokens: number
  thresholdTokens: number
  estimatedInputTokens: number
  baselineSource: BaselineSource
}

export type ContextUsageErrorKind = "notConfigured" | "notReady" | "model" | "read"

/**
 * Why a usage read answered nothing, as data: the caller maps the kind to the
 * code its own protocol reports.
 */
export type ContextUsageError = {
  kind: ContextUsageErrorKind
  message: string
}

/** The face's service name comes from this type's name. */
export interface ContextPreparation {
  /**
   * The current head's budget, for a caller that reaches this line by
   * id: the owner's own read, ended when the caller drops the call.
   * @throws {ContextUsageErrorThrown}
   */
  usageNow(): Promise<ContextUsage>
}

/** The connections attached to one Session now. */
export type SessionPresenceRequest = {
  sessionId: string
}

/**
 * The channels the model may see. `tui` is a UI leaf; a leaf's underlying
 * connection is not counted again.
 */
export type ClientChannel = "tui" | "cli" | "web" | "acp" | "remote" | "desktop" | "unknown"

/** One attached connection. */
export type ClientPresence = {
  channel: ClientChannel
  /** The client's self-declared `hello.clientName`; never an identity. */
  label?: string | null
}

/** The `presences` reply; an unknown Session is empty. */
export type SessionPresencesReply = {
  presences: ClientPresence[]
}

/**
 * The `connection` face: the connections attached to each Session,
 * as data. The App Server binds its connection and UI registries; a Rust
 * reader calls [`Self::presences`] directly and a part of another language
 * calls the same operation by name.
 */
export interface Connection {
  /** The connections attached to `request.session_id` now. */
  presences(request: SessionPresenceRequest): Promise<SessionPresencesReply>
}

/**
 * One worktree association to record: the Session, the Git common directory
 * and worktree root it belongs to, and the Session's verified subtree. The
 * paths are UTF-8 strings, as every path that crosses is ([service faces
 * §1](../../../docs/design/service-faces.md#1-规则)).
 */
export type WorktreeAssociation = {
  sessionId: string
  repository: string
  root: string
  subtree: string
}

/** What `worktreeAssociations.associate` fails with: `{code, message}`. */
export type WorktreeAssociationError = { code: "failed"; message: string }

/**
 * The `worktreeAssociations` face: the association store records a verified
 * directory and its Session subtree atomically. The owner binds its write; a
 * Rust reader calls [`Self::associate`] directly and a part of another
 * language calls the same operation by name.
 */
export interface WorktreeAssociations {
  /**
   * Records `request`'s directory and Session subtree as one association.
   * @throws {WorktreeAssociationErrorThrown}
   */
  associate(request: WorktreeAssociation): Promise<void>
}

export type AddRoot = {
  path: string
}

export type AddedRoot = {
  root: number | bigint
}

/**
 * The eight failure kinds of the face. `Rejected` carries the code the
 * failing callback threw.
 */
export type FileError =
  | { code: "invalid"; message: string }
  | { code: "missing_parent"; message: string }
  | { code: "too_large"; message: string }
  | { code: "rejected"; reason: string; message: string }
  | { code: "io"; message: string }
  | { code: "unsynced"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "closed"; message: string }

export type RootRef = {
  root: number | bigint
}

export type RootPathReply = {
  path: string
}

export type PathRequest = {
  path: string
}

export type StatKind = "file" | "directory" | "other" | "missing"

/** What `stat` answers. */
export type Stat = {
  kind: StatKind
  /** The file's size; zero for every other kind. */
  size: number | bigint
}

export type ReadRequest = {
  path: string
  offset?: number | bigint | null
  length?: number | bigint | null
}

/**
 * Base64-encoded bytes on the wire. A JSON array would grow every byte into
 * its decimal digits; the contract keeps binary data one string.
 */
export type Bytes = string

export type ReadReply = {
  /** `None` when nothing exists at the path. */
  data?: Bytes | null
  size: number | bigint
  eof: boolean
}

/** Replacements preserve an existing file's mode unless asked otherwise. */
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
  claimId?: string | null
}

export type Updated = {
  applied: boolean
}

/** What a directory entry is, without following links. */
export type EntryKind =
  | "file"
  | "directory"
  | /** A symbolic link, reparse point or special file. Storage operations never follow it. */ "other"

/** One entry of a listing. */
export type Entry = {
  name: import('./plugin.js').FsEntryName
  kind: EntryKind
}

export type Listing = {
  entries: Entry[]
}

export type RemoveTarget = { path: string } | { parent: string; name: import('./plugin.js').FsEntryName }

export type ClaimRequest = {
  path: string
}

export type Claimed = {
  claimId: string
}

export type ReleaseRequest = {
  claimId: string
}

export interface FileStorage {
  /**
   * Registers the host's absolute directory as a root and answers its
   * append-only index.
   * @throws {FileErrorThrown}
   */
  addRoot(request: AddRoot): Promise<AddedRoot>
  /**
   * The absolute path of an authorized root.
   * @throws {FileErrorThrown}
   */
  rootPath(request: RootRef): Promise<RootPathReply>
  /**
   * What exists at `path`, without following links.
   * @throws {FileErrorThrown}
   */
  stat(request: PathRequest): Promise<Stat>
  /**
   * Reads a whole document, capped at 8 MiB, or one 64 KiB page when
   * `offset` and `length` are both given. `offset == size` is an empty
   * last page; `offset > size` is `invalid`.
   * @throws {FileErrorThrown}
   */
  read(request: ReadRequest): Promise<ReadReply>
  /**
   * Replaces `path` with the chunks `source` yields, one chunk at a time,
   * under the file's key. A failing or cancelled source leaves the target
   * as it was and removes the temporary file.
   * @throws {FileErrorThrown}
   */
  write(request: WriteRequest, source: () => Bytes | null | Promise<Bytes | null>): Promise<Written>
  /**
   * Copies a host regular file into `path`, atomically.
   * @throws {FileErrorThrown}
   */
  import(request: ImportRequest): Promise<Written>
  /**
   * Reads the current content under the file's key, lets `change` decide
   * the next content, and writes it back atomically. `change` returning
   * `None` writes nothing. With `claim_id`, the call runs under that claim
   * without taking the marker again.
   * @throws {FileErrorThrown}
   */
  update(request: UpdateRequest, change: (arg0: Bytes | null) => Bytes | null | Promise<Bytes | null>): Promise<Updated>
  /**
   * Creates `path` and every missing parent beneath its root.
   * @throws {FileErrorThrown}
   */
  createDirectory(request: PathRequest): Promise<void>
  /**
   * Lists a directory, sorted by name, without this module's resources.
   * @throws {FileErrorThrown}
   */
  list(request: PathRequest): Promise<Listing>
  /**
   * Removes one entry, a tree for a directory. Waits for a writer's key;
   * cancellation ends the wait with `cancelled`. An absent entry counts as
   * removed.
   * @throws {FileErrorThrown}
   */
  remove(request: RemoveTarget): Promise<void>
  /**
   * Holds the published `auth.json.lock` marker for the calling row.
   * @throws {FileErrorThrown}
   */
  claim(request: ClaimRequest): Promise<Claimed>
  /**
   * Releases this row's claim.
   * @throws {FileErrorThrown}
   */
  release(request: ReleaseRequest): Promise<void>
}

/** The `variables` reply: the names only, never a credential value. */
export type CredentialVariablesReply = {
  variables: string[]
}

/**
 * The `credentialVariablesHost` face: the names of the environment variables
 * the owner reads credentials from. The owner binds its read; a Rust reader
 * calls [`Self::variables`] directly and a part of another language calls the
 * same operation by name.
 */
export interface CredentialVariablesHost {
  /** The names, in the owner's set order. */
  variables(): Promise<CredentialVariablesReply>
}

export type ToolExecutionContext = {
  turnId: string
  requestId: string
  branchId: string
}

export interface ToolHost {
  /**
   * Runs one call through the host's tools as `caller` names the branch's
   * execution. The driver is the implementation; this is the `toolHost`
   * face ([tool contributions §2.1](../../../docs/architecture/rust-agent/tool-contributions.md#21-宿主工具的-toolhost-数据面)).
   *
   * This is raw driver execution: it does not resolve write targets or run
   * Permission or Approval. The caller owns admission; model-driven calls
   * must use the branch ToolExecutor flow before reaching the driver.
   * `caller` identifies execution context and does not grant authority.
   * @throws {HostErrorThrown}
   */
  execute(call: { id: string; name: string; input: { [key: string]: unknown } }, caller: ToolExecutionContext, cancelled: () => void | Promise<void>): Promise<import('./plugin.js').ToolResult>
}

/** Byte limits for a configured command's two streams. */
export type OutputLimits = {
  stdout: number | bigint
  stderr: number | bigint
}

/**
 * The system services a host-owned helper may reach beyond its files. The
 * set is closed: every rule a variant adds is recorded in
 * `docs/architecture/rust-agent/plugins/HostPlatform.md` with the denial it
 * answers.
 */
export type SystemServices =
  | /** No system service: the helper reads the system baseline, its own executable and [`Confinement::read`], and writes [`Confinement::write`]; everything else is denied. */ "none"
  | /** On-device text recognition: Apple Vision, the Apple Neural Engine and the GPU, and the sandbox extension that hands the framework's cache to the neural-engine compiler service. */ "onDeviceRecognition"

/** A request to run one confined helper on this node. */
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

/**
 * A confined helper's bounded result. Success means it stayed within its
 * limits; an output limit is an error, not a truncated reply.
 */
export type ConfinedReply = {
  status?: number | null
  stdout: string
  stderr: string
  confined: boolean
}

/** The output stream that reached its limit. */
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

/**
 * A request to compose the PATH a child process gets. `base` is UTF-8; a
 * result that cannot be represented answers `None`.
 */
export type ChildPathRequest = {
  directories: string[]
  base: string
}

/** A request to remove a persistent-shell output directory. */
export type RemoveOutputDirectoryRequest = {
  path: string
}

/**
 * A request to run one configured command with stdin. `env` is UTF-8; a
 * non-UTF-8 environment belongs to the in-process binding.
 */
export type SpawnWithStdinRequest = {
  /** A shell command. Empty when `program` names the command instead. */
  command?: string
  /** A program started without a shell; exclusive with `command`. */
  program?: string | null
  /** The program's arguments, used only with `program`. */
  args?: string[]
  cwd: string
  env: Record<string, string | null>
  /** Environment names whose values are removed before `env` applies. */
  removeEnvPrefixes?: string[]
  stdin?: string | null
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

export type ShellSource =
  | /** The executable path configured in `exec-shell.json`. */ "explicit"
  | /** A supported login shell (macOS / Linux). */ "login"
  | /** The POSIX fallback chain after an unsupported or missing login shell. */ "fallback"
  | /** The Windows automatic order `pwsh -> Windows PowerShell -> cmd`. */ "automatic"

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

/**
 * Whether a new process can be sandboxed on this host, or why it cannot. The
 * Process isolation control shows this; preparation reads the same backend.
 */
export type SandboxBackend = { state: "available" } | { state: "unavailable"; reason: string }

export type Os = "darwin" | "linux" | "win32"

/** The process facts the `hostPlatform.info` operation answers. */
export type HostInfo = {
  os: Os
  arch: string
  home: string
  timezone?: string | null
  execRoot: string
  platformRoots: string[]
  backend: SandboxBackend
  execShell: ShellStatus
}

/** Whether a started command is confined by the Process isolation switch. */
export type SpawnConfine =
  | /** Follow the host's execution settings. */ "settings"
  | /** Run without the sandbox; for a command the user typed themselves. */ "none"

/** Whether a started command's stdin is connected to a pipe. */
export type SpawnStdin =
  | /** Standard input is closed. */ "null"
  | /** Standard input is a pipe the caller writes with `write`. */ "pipe"

/** Whether a started command's stdout is captured or consumed as a byte stream. */
export type StdoutSink =
  | /** Captured into the task's output and read with `read`/`output`/`tail`. */ "capture"
  | /** A byte stream consumed by `readOutput`; the task captures no stdout. */ "pipe"

/** Where a started command's stderr goes. */
export type StderrSink =
  | /** Merged into the task's captured output, as `exec` reports it. */ "merge"
  | /** The last `bytes` of stderr are kept in memory for `stderrTail`. */ { tail: { bytes: number | bigint } }

/** A request to start a command on this execution node. */
export type SpawnRequest = {
  taskId: string
  /** A shell command. Empty when `program` names the command instead. */
  command?: string
  /** A program started without a shell; exclusive with `command`. */
  program?: string | null
  /** The program's arguments, used only with `program`. */
  args?: string[]
  cwd: string
  workspace: string
  roots: string[]
  outputDir: string
  timeoutMs?: number | bigint | null
  confine?: SpawnConfine
  stdin?: SpawnStdin
  stdout?: StdoutSink
  stderr?: StderrSink
  /** Environment overrides; a `None` value removes the name. */
  env?: Record<string, string | null>
  /** Environment names whose values are removed before `env` applies. */
  removeEnvPrefixes?: string[]
}

export type SpawnReply = {
  taskId: string
  /** The capture path for `stdout: Capture`; absent for `stdout: Pipe`. */
  outputPath?: string | null
}

export type WaitRequest = {
  taskId: string
  timeoutMs?: number | bigint | null
}

/** How a wait reply ended, or that it is still running. */
export type WaitStatus = "running" | "exited" | "signaled" | "timed_out" | "cancelled" | "failed"

/** Why a task reached a failed or cancelled terminal record. */
export type TaskFailure =
  | { code: "output_write_failed"; message: string }
  | { code: "terminate_failed"; message: string }
  | { code: "job_unavailable"; message: string }
  | { code: "shell_exited" }
  | { code: "shell_reset" }
  | { code: "command_failed" }
  | { code: "unknown_exit" }
  | { code: "owner_unloaded" }

/** A wait reply; terminal when the task ended, `running` when the wait deadline elapsed. */
export type WaitReply = {
  status: WaitStatus
  text?: string | null
  exitCode?: number | null
  signal?: string | null
  durationMs: number | bigint
  /** The capture path; absent for a piped stdout. */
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

/** A request to start a persistent PTY shell on this execution node. */
export type ShellRequest = {
  taskId: string
  cwd: string
  workspace: string
  roots: string[]
  outputDir: string
  cols: number
  rows: number
}

export type ShellCommandStart = {
  taskId: string
  startMarker: string
  endMarker: string
}

export type ShellJobStart = {
  taskId: string
  endMarker: string
  /** Absolute path of the job's log; it must be inside the shell output directory. */
  outputPath: string
}

export type ShellWrite = {
  taskId: string
  data: string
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

/** A page of a task's captured output. */
export type OutputPageReply = {
  text: string
  bytes: number | bigint
  totalBytes: number | bigint
  nextCursor?: number | bigint | null
  truncated: boolean
  retainedFrom: number | bigint
  reset?: boolean | null
}

/** A request to consume a task's piped stdout. */
export type ReadOutputRequest = {
  taskId: string
  waitMs?: number | bigint | null
  limit?: number | bigint | null
}

export type ReadOutputReply = {
  /** The consumed bytes, base64. */
  data: string
  /** Stdout closed and this reply drained the last bytes. */
  eof: boolean
}

/** A request for a task's retained stderr tail. */
export type StderrTailRequest = {
  taskId: string
  limit?: number | bigint | null
}

export type StderrTailReply = {
  /** The retained tail bytes, base64. */
  data: string
  /** Bytes before the returned tail were dropped. */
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

/** Process facts and the source of the exec shell preference. */
export interface HostPlatform {
  /**
   * Runs one confined helper and returns its bounded result.
   * @throws {HostPlatformErrorThrown}
   */
  spawnConfined(request: ConfinedRequest, cancelled: () => void | Promise<void>): Promise<ConfinedReply>
  /**
   * Composes the PATH a child process gets, as data. The served base is
   * UTF-8; a non-UTF-8 daemon PATH uses [`Self::child_path_process`] in
   * process and is not expressible through this face.
   */
  childPath(request: ChildPathRequest): Promise<string | null>
  /**
   * Removes a persistent-shell output directory below `execRoot`.
   * @throws {HostPlatformErrorThrown}
   */
  removeOutputDirectory(request: RemoveOutputDirectoryRequest): Promise<void>
  /**
   * Runs one configured command with stdin and returns its bounded result.
   * @throws {HostPlatformErrorThrown}
   */
  spawnWithStdin(request: SpawnWithStdinRequest, cancelled: () => void | Promise<void>): Promise<SpawnWithStdinReply>
  /**
   * Reads the configured exec shell for this invocation without reloading
   * the plugin. Explicitly constructed platforms keep their supplied shell.
   */
  execShell(): Promise<ShellStatus>
  /** The sandbox backend a new process would use. */
  sandboxBackend(): Promise<SandboxBackend>
  /**
   * The directory the persistent shell owns: `<home>/.dim/exec`.
   * @throws {HostPlatformErrorThrown}
   */
  execRoot(): Promise<string>
  /**
   * The process facts a consumer needs, in one call. Resolves the exec
   * shell; in-process callers that need only captured facts read the fields.
   * @throws {HostPlatformErrorThrown}
   */
  info(): Promise<HostInfo>
  /**
   * Starts a command on this node and returns the task id and output path.
   * Requires the plugin-built owner.
   * @throws {HostPlatformErrorThrown}
   */
  spawn(request: SpawnRequest, cancelled: () => void | Promise<void>): Promise<SpawnReply>
  /**
   * Waits for a task's terminal record. `timeoutMs` stops the wait and
   * answers `running`; it never kills the task. `cancelled` ends only the
   * wait. Use `kill` to stop the task.
   * @throws {HostPlatformErrorThrown}
   */
  wait(request: WaitRequest, cancelled: () => void | Promise<void>): Promise<WaitReply>
  /**
   * Closes a started command's stdin pipe, if it has one, so a server that
   * reads until EOF can exit on its own.
   * @throws {HostPlatformErrorThrown}
   */
  closeStdin(request: TaskRequest): Promise<void>
  /**
   * Kills a task's process tree.
   * @throws {HostPlatformErrorThrown}
   */
  kill(request: TaskRequest): Promise<void>
  /**
   * Releases an ended task's record.
   * @throws {HostPlatformErrorThrown}
   */
  settle(request: TaskRequest): Promise<void>
  /**
   * Starts a persistent PTY shell on this node and returns the task id.
   * Requires the plugin-built owner.
   * @throws {HostPlatformErrorThrown}
   */
  shell(request: ShellRequest): Promise<SpawnReply>
  /**
   * Writes bytes to a shell task.
   * @throws {HostPlatformErrorThrown}
   */
  write(request: ShellWrite): Promise<void>
  /**
   * Resizes a shell task's PTY.
   * @throws {HostPlatformErrorThrown}
   */
  resize(request: ShellResize): Promise<void>
  /**
   * Reads a page of a task's captured output.
   * @throws {HostPlatformErrorThrown}
   */
  output(request: OutputRequest): Promise<OutputPageReply>
  /**
   * Consumes a task's piped stdout. Only a task started with
   * `stdout: "pipe"` has a readable stream.
   * @throws {HostPlatformErrorThrown}
   */
  readOutput(request: ReadOutputRequest, cancelled: () => void | Promise<void>): Promise<ReadOutputReply>
  /**
   * Answers the stderr tail a task kept with `stderr: { tail: { bytes } }`.
   * @throws {HostPlatformErrorThrown}
   */
  stderrTail(request: StderrTailRequest): Promise<StderrTailReply>
  /**
   * Writes the captured output to the task's log file and returns its path.
   * @throws {HostPlatformErrorThrown}
   */
  retainOutput(request: TaskRequest): Promise<OutputPathReply>
  /**
   * Reads the bounded live tail of a task.
   * @throws {HostPlatformErrorThrown}
   */
  tail(request: TaskRequest): Promise<OutputTail>
  /**
   * Resolves the persistent shell: bash, zsh, pwsh, or Windows PowerShell.
   * Other shells fall back per the platform rules.
   */
  persistentShell(): Promise<ShellStatus>
}

/** The request of an operation that takes none: the documented `{}`. */
export type Empty = {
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

/**
 * What `execShellSettingsHost.update` selects. An absent `executablePath`
 * restores automatic detection.
 */
export type UpdateExecShellSettings = {
  expectedRevision: string
  executablePath?: string | null
}

/**
 * The `execShellSettingsHost` face: `read` and `update` are its operations,
 * served under the name for any language and called directly by a Rust reader
 * through the binding that holds it. It owns the persisted shell preference
 * and no process.
 */
export interface ExecShellSettingsHost {
  /**
   * Reads the persisted preference and detected choices without changing
   * running shells.
   * @throws {ExecShellSettingsErrorThrown}
   */
  read(request: Empty, cancelled: () => void | Promise<void>): Promise<ExecShellSettings>
  /**
   * Atomically selects an available shell, or automatic detection when the
   * path is absent. New invocations read this preference; existing processes
   * keep their shell.
   * @throws {ExecShellSettingsErrorThrown}
   */
  update(request: UpdateExecShellSettings, cancelled: () => void | Promise<void>): Promise<ExecShellSettings>
}

export type ImageSourceType = "base64" | "url" | "file"

export type ImageSource = {
  fileId?: string | null
  type: ImageSourceType
  mediaType: string
  data?: string | null
  url?: string | null
}

export type ContentBlock = { type: "text"; text: string } | { type: "image"; source: ImageSource }

export type UserInput = {
  content: ContentBlock[]
}

/**
 * Runtime content a capability places in the model context. The renderer
 * puts `text` verbatim as one user message where the input is consumed.
 */
export type InputBlock = { type: "raw"; text: string; key?: string | null; retire?: boolean }

export type InputMode = "queue" | "steer" | "append"

/**
 * The handover one input is addressed to: only the continuation of that
 * handover consumes it, and InputQueue deletes it otherwise.
 */
export type InputHandover = {
  turn_id: string
  request_id: string
}

export type InputMessageData = {
  submission_id?: string | null
  user?: UserInput | null
  blocks?: InputBlock[]
  mode?: InputMode | null
  handover?: InputHandover | null
}

/**
 * A command to withdraw an input InputQueue still holds unapplied. It is
 * never a fact about the input by itself: only `input/deleted` is.
 */
export type InputWithdrawData = {
  input_id: string
  /** Text for clients to show with the deleted input; no decision reads it. */
  reason?: string | null
  /** Checked replacement content, adopted only if withdrawal is accepted. */
  steer?: InputMessageData | null
}

/** InputQueue's answer to one `input/withdraw`. */
export type Withdrawal =
  | /** The input was held: `input/deleted` at this sequence, never applied. */ { status: "deleted"; sequence: number | bigint }
  | /** Unknown, already applied or already deleted: nothing was written. */ { status: "notHeld" }

/**
 * One piece of work a submit check did not do, attributed to the check that
 * raised it (Hooks A.6.2). A caller shows it; the model never reads it.
 */
export type SubmitWarning = {
  /** The name the raising check was registered under. */
  check: string
  /** What it did not do, as one sentence. */
  message: string
}

/**
 * A committed withdrawal, and what a Steer candidate wrote beside it.
 *
 * The withdrawal's own fields stay at the top level, as [`Withdrawal`]
 * answers them, so a caller that reads `status` reads the same reply with or
 * without a candidate. Only a candidate that wrote a replacement adds
 * `replacement` and `warnings`; a plain withdrawal, and a candidate the
 * queue did not hold, write exactly what a plain withdrawal wrote before the
 * checks moved into the owner.
 */
export type WithdrawalOutcome = {
  replacement?: import('./plugin.js').BranchEvent | null
  /** What the submit checks raised for the replacement this call wrote. */
  warnings?: SubmitWarning[]
} & Withdrawal

/** What one `inputQueue.pending` call asks. */
export type PendingRequest = {
  inputId: string
  publishedCutoff?: number | bigint | null
}

/** Whether the queue still held the input at the cutoff. */
export type PendingReply = {
  pending: boolean
}

/**
 * Consumes `input/message` and decides by its mode when Loop may consume
 * it, writing `input/applied` with the mode then: steer and append inputs
 * at once; a queue input when no turn runs or is about to start,
 * otherwise after the turn ends, one per turn. A handover input is never
 * released: it waits for the turn it names and is deleted when that turn
 * ends, or on arrival when no such turn is open. Knows of turns only
 * through `turn/start`, `turn/end` and `stop/interrupt`; Loop decides how
 * to consume what is applied. Consumes `input/withdraw` in order and
 * writes `input/deleted` for an input it still holds unapplied.
 */
export interface InputQueue {
  /**
   * Withdraws a held input, optionally replacing it with a Steer candidate.
   * The candidate runs the Session's submit checks here, through
   * `submitChecks` by name: a part that reaches this operation directly
   * gets the same checks a submission does, so no caller can skip them.
   * @throws {AgentErrorThrown}
   */
  withdraw(command: InputWithdrawData): Promise<WithdrawalOutcome>
  /**
   * Whether `input_id` is still pending: held by this queue and neither
   * consumed nor deleted (session-access §2). An id this queue does not
   * hold is not pending. The answer is this queue's state at
   * `publishedCutoff`, or at the published head this call captures, after
   * dispatch has consumed through that head.
   * @throws {AgentErrorThrown}
   */
  pending(request: PendingRequest): Promise<PendingReply>
}

/** The operator-input entry that asks the submit checks (Hooks A.6.2). */
export type SubmitEntry =
  | /** Rpc `session.submit`. */ "submit"
  | /** Rpc `session.branch_create`, whose prompt becomes the branch's first input. */ "branch"
  | /** `session.input.withdraw` with `steer`. */ "steer"

/** The input an entry is about to write, as its checks see it (Hooks A.6.2). */
export type SubmitCheckRequest = {
  entry: SubmitEntry
  branchId: string
  /** The operator's own content; `session.branch_create` passes the prompt. */
  user?: UserInput | null
  mode: InputMode
}

/** What one check decided for the input (Hooks A.6.2). */
export type SubmitCheckReply =
  | /** The input may be written; these contexts go after the operator's own content, in name order. `warnings` are for the caller to show, never for the model: work the check did not do, which is not a block. */ { kind: "proceed"; blocks: string[]; warnings: string[] }
  | /** The input must not be written; the message is the caller's error. */ { kind: "block"; message: string }

/**
 * What the entry may write after its checks ran (Hooks A.6.2): the input
 * with each check's context placed where the owner decided, and what the
 * checks left undone for the caller to show. A block is
 * [`SubmitCheckError::Blocked`], not an answer.
 */
export type SubmitCheckAnswer = {
  /**
   * The input to write. [`SubmitEntry::Branch`] writes no checked input:
   * a branch's first input is the prompt alone, so its contexts are
   * dropped here.
   */
  user?: UserInput | null
  /** Work a check did not do; the caller shows it and never the model. */
  warnings: SubmitWarning[]
}

/** Why the checks answered no input (Hooks A.6.2). */
export type SubmitCheckError =
  | /** The input must not be written; the message is the caller's error. */ { code: "blocked"; message: string }
  | /** The entry's own call was interrupted while a check ran, so nothing may be written. */ { code: "interrupted" }

/**
 * The Session's registration point for submit checks (Hooks A.6.2), provided
 * by InputQueue's Session part: a part registers a check while it runs, and
 * the operator-input entries ask this face before writing anything. No check
 * is registered unless a part registers one, and then the entries write
 * unchecked.
 *
 * `register` takes the calling row's context, so only a part can add a check
 * and the registration ends with that part; `check` runs the table and places
 * what it produced, so no caller can write an input beside its checks.
 */
export interface SubmitChecks {
  /**
   * Registers `check` under `name` on behalf of the part that owns `ctx`,
   * until that part unloads. A second check of the same name fails.
   * @throws {ErrorThrown}
   */
  register(name: string, check: (arg0: SubmitCheckRequest) => SubmitCheckReply | Promise<SubmitCheckReply>): Promise<void>
  /**
   * Runs every registered check in name order and answers the input to
   * write. The first block in name order is the answer; otherwise every
   * check's contexts are placed after the operator's own content, in name
   * order, and its warnings are returned.
   *
   * The checks' cancellation follows this call: dropping it ends the check
   * that was running, so a caller that abandons the call writes nothing.
   * A caller that disconnects cancels nothing (session-boundary A.1).
   * @throws {SubmitCheckErrorThrown}
   */
  check(request: SubmitCheckRequest): Promise<SubmitCheckAnswer>
}

/**
 * One declared method as the reservation question reads it: the name, whether
 * it mutates and the notification names it may send. `interruption` and
 * `progress` belong to an actual registration, not to the question, so they do
 * not cross.
 */
export type ReservedMethod = {
  name: string
  mutating: boolean
  notifications?: string[]
}

/** A namespace and the declarations it would register. */
export type ReservedMethodsRequest = {
  namespace: string
  declarations?: ReservedMethod[]
}

/** What `reservedMethods` fails with: `{code, message}`. */
export type ReservedMethodsError = { code: "reserved"; message: string }

/**
 * The method names a host keeps from Session namespaces, such as its
 * protocol's built-ins and roots: a process value the Session's table
 * consults when a namespace is registered. A host that serves no protocol
 * names no such value, and its Session tables reserve nothing.
 */
export interface ReservedMethods {
  /**
   * Refuses a namespace and declarations the host keeps for itself.
   * @throws {ReservedMethodsErrorThrown}
   */
  check(request: ReservedMethodsRequest): Promise<void>
}

export type Decision =
  | { decision: "allow" }
  | { decision: "ask"; reason: string }
  | { decision: "deny"; reason: string }

export interface Permission {
  /**
   * Decides `call` now, as the `permission` face's `check` does: the
   * dispatched policy, the file facts and the command rules of the moment,
   * with no advisor (Hooks A.6.1 asks advisors for admission only).
   * @throws {HostErrorThrown}
   */
  check(call: ApprovalCallData, risk: string | null, cancelled: () => void | Promise<void>): Promise<Decision>
}

export type PromptScope =
  | { kind: "branch"; timeline: string }
  | { kind: "turn"; timeline: string; id: string }
  | { kind: "task"; timeline: string; id: string }

export type PromptSourceTarget = {
  source: string
  scope: PromptScope
}

export type ModelId = {
  providerId: string
  modelId: string
}

/** Declared limits of one model request on the selected provider. */
export type ModelInputLimits = {
  maxImages?: number | null
  maxRequestBytes?: number | null
}

/**
 * The adopted capabilities of a model: an exact value a Session carries and
 * ContextCompaction reads. Both limits are required and positive; absence is
 * a property of the catalog, which carries [`CatalogCapabilities`] and
 * converts through [`CatalogCapabilities::declared`].
 */
export type ModelCapabilities = {
  inputLimits?: ModelInputLimits | null
  modalities: string[]
  toolCalling: boolean
  streaming: boolean
  structuredOutput: boolean
  vision: boolean
  audio: boolean
  reasoning: boolean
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

/** The active turn's adopted operator input in the projected model request. */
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

export type StartupAuth = "anonymous" | "apiKey" | "bearer"

/**
 * Non-secret connection declaration. Credentials are rebound in Provider
 * memory; this identity remains valid across Session unload and restore.
 */
export type StartupConnectionSource = {
  id: string
  apiFormat: ModelProtocol
  baseUrl: string
  auth: StartupAuth
  headerNames: string[]
}

/**
 * Adopted startup policy, copied with the model at a branch cut and into
 * newly created native members and summary requests. Contains no secrets.
 */
export type ModelStartup = {
  connection?: StartupConnectionSource | null
  autoCompactWindow?: number | bigint | null
  /**
   * The startup window was adopted from an explicit `--autocompact auto`:
   * it holds no value, yet it is a deliberate choice a persisted
   * compaction setting may not override (#2235 PR 1b). False for explicit
   * token and percentage values, which `auto_compact_window` already
   * carries, so their serialization stays unchanged.
   */
  autoCompactWindowExplicit?: boolean
}

export type RequestMetadata = {
  /** Operator message position for this turn, or background when it has no operator input. */
  turnInput?: TurnInput | null
  sessionId?: string | null
  runId?: string | null
  traceId?: string | null
  turnId?: string | null
  startup?: ModelStartup | null
  /**
   * The Agent profile whose prompt the branch runs: the profile it last
   * adopted. An adoption from a profile records it; a model selection and a
   * preference update carry it into the new configuration, and only
   * another adoption replaces it.
   */
  agentId?: string | null
} & import('./plugin.js').BridgeJsonObject

/**
 * The model-owned part of configuration. Tool declarations and system content
 * are adopted by their own capabilities, not supplied by a provider.
 */
export type ModelSelection = {
  providerId: string
  modelId: string
  capabilitySnapshot?: ModelCapabilitySnapshot | null
  config?: import('./plugin.js').ModelConfig | null
  metadata?: RequestMetadata | null
}

export type ConfigureUpdate = {
  sources: PromptSourceTarget[]
  model?: ModelSelection | null
}

/**
 * What a branch adopts when it opens: the Session's prompt sources, and the
 * model a new Session adopts. Read when the branch opens, so it holds the
 * sources registered then.
 */
export interface InitialPromptConfiguration {
  get(): Promise<ConfigureUpdate | null>
}

export type PromptDelivery =
  | /** Part of the system prompt. */ "system"
  | /** A rule delivered as a `dim-rule` input. */ "context"
  | /** State delivered as a `dim-state` input. */ "state"

export type PromptEntry = {
  source: string
  version: string
  body: string
  scope: PromptScope
  delivery: PromptDelivery
  order: number
}

/** One source an adoption delivers, and the entry it delivers or retires. */
export type PromptSourceAdoption = {
  target: PromptSourceTarget
  entry?: PromptEntry | null
}

/**
 * One adoption a caller asks a line's Prompt for: the model it adopts and the
 * sources it delivers, by target.
 */
export type PromptAdoption = {
  model?: ModelSelection | null
  sources?: PromptSourceAdoption[]
}

export type ConfigureOutcome = "unchanged" | "adopted" | "superseded"

export interface Prompt {
  /**
   * Adopts `adoption` on this line: the same operation the `configure`
   * control performs, as data, for a caller that reaches the line by id.
   * @throws {AgentErrorThrown}
   */
  adoptSources(adoption: PromptAdoption): Promise<ConfigureOutcome>
}

/**
 * Where a registration applies. It is the `scope` of the bridge's request:
 * `"session"`, or `{"branch": "<branch id>"}`
 * ([Prompt §2](../../../docs/design/plugins/Prompt.md#2-the-entry-route)).
 */
export type GuideScope =
  | /** Every branch of the Session. */ "session"
  | /** One branch, by its timeline id. */ { branch: string }

/**
 * One entry of the input guide: the markers it explains and its text. It is
 * the `entry` of the bridge's request as it stands
 * ([Prompt §2](../../../docs/design/plugins/Prompt.md#2-the-entry-route)).
 */
export type GuideEntry = {
  /** The marker element names this entry explains. */
  markers: string[]
  /**
   * The entry's position among the entries; ties break by the first
   * marker's name.
   */
  order: number
  /** The entry, verbatim, as the model reads it. */
  text: string
}

/** A refused registration: its §2 code and the message for the log. */
export type GuideEntryError =
  | /** No marker, a marker outside the grammar, or an empty branch id. */ { code: "invalid_entry"; message: string }
  | /** A marker this entry names already has an entry whose scope meets this one. */ { code: "duplicate_marker"; message: string }
  | /** The entry's text is longer than the limit. */ { code: "too_large"; message: string }

export type CacheControl = { type: "ephemeral" }

export type SystemPromptPart = { type: "text"; text: string; cache_control?: CacheControl | null }

export type SystemPrompt = string | SystemPromptPart[]

/**
 * What a branch's System is composed for: the branch, and the text the guide
 * follows.
 */
export type GuideComposeRequest = {
  branch: string
  /** A missing or empty base is the guide alone. */
  base?: SystemPrompt | null
}

/**
 * The Session's guide entries, and the composition over them. Provided in
 * the Session by the Prompt plugin's `PromptGuide` part.
 */
export interface GuideEntries {
  /**
   * Registers `entry` for `scope` on behalf of the part that owns `ctx`,
   * until that part unloads. Refuses the registration when it would leave a
   * branch with two entries for one marker: an entry whose scope meets
   * this one already explains a marker it names. A session scope meets
   * every scope; two branch scopes meet when they name the same branch.
   * A refusal carries its §2 code in [`GuideEntryError`].
   * @throws {GuideEntryErrorThrown}
   */
  register(scope: GuideScope, entry: GuideEntry): Promise<void>
  /**
   * The System for the branch `request` names, over the entries in force
   * at this moment.
   */
  compose(request: GuideComposeRequest): Promise<SystemPrompt>
  /**
   * Delivers the composition for the branch `request` names to `callback`,
   * now and after every registration or withdrawal that may change it,
   * until the callback fails or the call is dropped.
   *
   * The caller's drop ends the observation, so a part that unloads leaves
   * no listener behind. The registrations are watched before the first
   * composition, so a registration made while it composes is delivered
   * next rather than lost.
   * @throws {HostErrorThrown}
   */
  observe(request: GuideComposeRequest, callback: (arg0: SystemPrompt) => void | Promise<void>): Promise<void>
}

/**
 * The operator's reply-language choices, by their stable wire codes. The
 * names are the ones the operator selects, named in English for the prompt
 * text ([PromptSources §3]).
 *
 * [PromptSources §3]: ../../../docs/design/plugins/PromptSources.md
 */
export type ReplyLanguage = "en" | "zh-CN" | "zh-Hant" | "ja" | "ko" | "id" | "de" | "fr" | "es" | "pt-BR" | "pt-PT"

/**
 * The `get` reply: the Session's reply language when the operator selected
 * one, `null` otherwise.
 */
export type SessionLanguageReply = {
  language?: ReplyLanguage | null
}

/**
 * The Session's reply language, when the operator selected one: the live
 * value the `dim/language` source reads and the App Server's
 * `session.language.*` methods change. It starts from `SessionConfig.language`
 * when the Session is created or restored.
 */
export interface SessionLanguage {
  /**
   * The reply language the operator selected, as data. The App Server's
   * `session.language.get` answers the same value; its update also writes
   * the Session record and has Prompt adopt the source, so changing the
   * value is not this face's operation.
   */
  get(): Promise<SessionLanguageReply>
}

/**
 * The `resolve` request: the model the caller names, if any, and the
 * directory a project's configuration is read from.
 */
export type ResolveRequest = {
  explicit?: ModelId | null
  cwd?: string | null
}

/**
 * What a process model port fails with: `{code, message}`. The owner's
 * [`HostError`] becomes one of these codes where the face is served, so a
 * caller of any language reads the same vocabulary.
 */
export type ModelPortError =
  | /** The caller's request is not one the owner admits. */ { code: "invalid_request"; message: string }
  | /** The model named is not one the owner serves for this use. */ { code: "model_unavailable"; message: string }
  | /** The caller ended the call. */ { code: "cancelled"; message: string }
  | /** The owner is unloading; the call can succeed once it reloads. */ { code: "owner_closed"; message: string }
  | /** The owner's read failed. */ { code: "failed"; message: string }

export type SchemaType = "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"

/**
 * A tool input schema.
 *
 * Deserialization accepts the JSON Schema forms an MCP server may send and
 * stores the canonical shape the v22 format defines: a `type` array of one
 * name becomes that name, two or more names become `anyOf` branches (under
 * `allOf` when the node already has an `anyOf`), and a boolean subschema
 * becomes `{}` or `{"not": {}}`. Keywords the struct does not type, such as
 * `anyOf` branches or `$defs`, stay verbatim in `extensions` and are never
 * walked. A rejected node's error names its path under `inputSchema`.
 */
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

/**
 * One field of a Session preference update: a value sets it and
 * `{action:"clear"}` removes the Session's value.
 */
export type PreferenceUpdate = string | ClearPreference

/** A per-field request to set a preference or use its model-declared value. */
export type ModelPreferenceUpdate = {
  reasoningEffort?: PreferenceUpdate | null
  serviceTier?: PreferenceUpdate | null
}

/**
 * The `preferences` request: the adopted configuration and the per-field
 * patch a client asked for. A cleared field takes the model's declared value.
 */
export type PreferencesRequest = {
  current: ModelConfiguration
  update: ModelPreferenceUpdate
}

/** The `selectable` request; it names no target. */
export type SelectableRequest = {
}

/**
 * One model Provider would select for a non-conversational use, with the
 * `<category>.<operation>` ids its catalog entry declares (Modality §9.2).
 * It carries no limits: such a use does not run a chat request. `protocol`
 * is the model's route: the adapter row a provider resolves to is read from
 * it when its catalog id names no row (Modality A.2).
 */
export type ModalityModelSnapshot = {
  target: ModelId
  /** The declared operation ids, in the catalog's order. */
  operations: string[]
  protocol: ModelProtocol
}

/**
 * The `selectable` reply: one snapshot of what execution would accept, the
 * target it resolves to when the caller names none, and the models a
 * non-conversational use could select.
 */
export type SelectableReply = {
  models: ModelCapabilitySnapshot[]
  default?: ModelId | null
  modality?: ModalityModelSnapshot[]
}

export type Role = "user" | "assistant" | "tool_result"

/** Native continuation facts preserved at the model boundary. */
export type ContentMetadata =
  | { protocol: "bedrock"; signature?: string | null }
  | { protocol: "bedrock-redacted"; data: string }
  | { protocol: "anthropic"; signature: string }
  | { protocol: "anthropic-redacted"; data: string }
  | { protocol: "gemini"; thoughtSignature: string }
  | { protocol: "xai-responses"; itemId: string; encryptedContent?: string | null }
  | { protocol: "openai-responses"; itemId: string; encryptedContent?: string | null; summaryIndex?: number | null; phase?: string | null }

export type ToolContent = string | ContentBlock[]

export type MessagePart =
  | { type: "text"; providerMetadata?: ContentMetadata | null; text: string; startTime?: string | null; endTime?: string | null }
  | { type: "image"; source: ImageSource }
  | { type: "tool_use"; providerMetadata?: ContentMetadata | null; id: string; name: string; input: import('./plugin.js').BridgeJsonObject; startTime?: string | null }
  | { type: "tool_result"; tool_use_id: string; content: ToolContent; structuredContent?: import('./plugin.js').BridgeJsonObject | null; is_error?: boolean | null }
  | { type: "thinking"; providerMetadata?: ContentMetadata | null; thinking: string; startTime?: string | null; endTime?: string | null }

export type MessageContent = string | MessagePart[]

export type Message = {
  role: Role
  content: MessageContent
}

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

/**
 * How one invocation treats retries and model replacement (`report` needs a
 * single paid request; a dialogue retries under the product policy).
 */
export type InvokeMode =
  | /** One request, no retry, no replacement model; a rejected credential is still recovered once with the same request. */ "once"
  | /** The product retry and credential-recovery policy. */ "dialogue"

/** The `invoke` request: a complete model request and the mode it runs in. */
export type InvokeRequest = {
  request: ModelRequest
  mode: InvokeMode
}

export type ModelStopReason = "end_turn" | "tool_use" | "stop_sequence" | "max_tokens"

/** The `invoke` reply: the collected text, its stop reason and usage. */
export type InvokeReply = {
  text: string
  stopReason: ModelStopReason
  usage?: import('./plugin.js').ProviderUsage | null
}

/**
 * The target a startup admission names; both absent means the stored
 * selection or the first candidate.
 */
export type StartupTarget = {
  provider?: string | null
  modelId?: string | null
}

/**
 * The preferences an adoption applies on top of a model's base configuration,
 * in the spelling a client requests them. Derived from an adopted
 * configuration and its protocol when a client reads them back; absent when
 * there are none.
 */
export type ModelPreferences = {
  reasoningEffort?: string | null
  serviceTier?: string | null
}

/**
 * A direct startup connection. Its credential fields are redacted from
 * `Debug` and validated by the owner that admits it.
 */
export type StartupConnectionInput = {
  apiFormat: ModelProtocol
  baseUrl: string
  apiKey?: string | null
  authToken?: string | null
  headers?: Record<string, string>
}

export type AutoWindow = "auto"

/** A startup's auto-compaction window, as the caller wrote it. */
export type AutoCompactWindow = AutoWindow | string | number | bigint

/** The startup declarations a Session may carry on top of its model. */
export type StartupInput = {
  connection?: StartupConnectionInput | null
  contextWindow?: number | bigint | null
  maxOutputTokens?: number | bigint | null
  autoCompactWindow?: AutoCompactWindow | null
}

/**
 * The `prepareStartup` request: a startup model, its declarations and the
 * configuration a resumed Session already carries.
 */
export type PrepareStartupRequest = {
  target: StartupTarget
  cwd: string
  preferences?: ModelPreferences
  input?: StartupInput
  current?: ModelConfiguration | null
  selectionScope?: string | null
}

/**
 * The shaping floor's effect on a startup's auto-compaction window: the
 * parameter as it was requested and the tokens in force after the floor.
 */
export type AutoCompactWindowElevation = {
  requested: AutoCompactWindow
  effectiveTokens: number | bigint
}

/**
 * The `prepareStartup` reply: the model to adopt and the admission a Session
 * must retain (or release) once creation settles.
 */
export type PrepareStartupReply = {
  model: ModelSelection
  admissionId?: string | null
  autoCompactWindowElevation?: AutoCompactWindowElevation | null
}

/**
 * The `retainStartup` request: the generation that adopted `model` keeps the
 * startup connection until the caller releases it or the Session ends.
 */
export type RetainStartupRequest = {
  sessionId: string
  generation?: string | null
  model: ModelSelection
  admissionId?: string | null
}

/**
 * The `releaseStartup` request: give up an admission the caller did not
 * retain (a failed Session creation or an unloaded caller).
 */
export type ReleaseStartupRequest = {
  admissionId: string
}

/**
 * The `mediaRoute` request: the target and the `<category>.<operation>` a
 * non-conversational use serves.
 */
export type MediaRouteRequest = {
  target: ModelId
  operation: string
}

/**
 * The realtime transport a catalog model declares in its entry's
 * `metadata.raw.realtime`: the protocol the adapter speaks and the path under
 * the connection's base URL. The path is declared, never derived from the
 * base URL.
 */
export type RealtimeDeclaration = {
  protocol: string
  path: string
}

/** The route facts a media adapter needs; it carries no credential value. */
export type MediaRouteReply = {
  protocol: ModelProtocol
  /** The model id the route sends to the provider. */
  model: string
  realtime?: RealtimeDeclaration | null
  /** The owner that answers this route's `credential` operation. */
  credentialOwner: string
}

/**
 * The `credential` request: the same target and operation a media route was
 * resolved for.
 */
export type CredentialRequest = {
  target: ModelId
  operation: string
}

/**
 * A route's credential value with its generation. The value is an answer,
 * not a handle: the caller releases nothing, and a rejected generation never
 * signs out its successor.
 */
export type CredentialReply = {
  generation: string
  protocol?: ModelProtocol | null
  baseUrl?: string | null
  headers?: Record<string, string>
  bearer?: string | null
  apiKey?: string | null
}

/**
 * The `providerService` face: one owner's operations behind the name every
 * profile serves.
 */
export interface ProviderService {
  /**
   * The model one request resolves to, with the model's declared
   * defaults: a consumer never inherits a person's chat preference.
   * @throws {ModelPortErrorThrown}
   */
  resolve(request: ResolveRequest): Promise<ModelSelection>
  /**
   * Applies a preference patch to the adopted model without reselecting
   * defaults.
   * @throws {ModelPortErrorThrown}
   */
  preferences(request: PreferencesRequest): Promise<ModelSelection>
  /**
   * One snapshot of the candidates, the target a request with no explicit
   * model resolves to, and the models a non-conversational use could
   * select.
   * @throws {ModelPortErrorThrown}
   */
  selectable(request: SelectableRequest): Promise<SelectableReply>
  /**
   * Runs one complete model request under the mode's retry policy. The
   * caller's `cancelled` completes when it stops waiting; the owner then
   * cancels and settles the call.
   * @throws {ModelPortErrorThrown}
   */
  invoke(request: InvokeRequest, cancelled: () => void | Promise<void>): Promise<InvokeReply>
  /**
   * Resolves a startup model and admits its Session-only declarations,
   * returning the admission the caller retains or releases.
   * @throws {ModelPortErrorThrown}
   */
  prepareStartup(request: PrepareStartupRequest): Promise<PrepareStartupReply>
  /**
   * Keeps a startup admission for the Session generation that adopted it.
   * @throws {ModelPortErrorThrown}
   */
  retainStartup(request: RetainStartupRequest): Promise<void>
  /**
   * Gives up a startup admission the caller did not retain.
   * @throws {ModelPortErrorThrown}
   */
  releaseStartup(request: ReleaseStartupRequest): Promise<void>
  /**
   * The route a non-conversational call uses, without its credential.
   * @throws {ModelPortErrorThrown}
   */
  mediaRoute(request: MediaRouteRequest): Promise<MediaRouteReply>
  /**
   * The route's credential value and generation.
   * @throws {ModelPortErrorThrown}
   */
  credential(request: CredentialRequest): Promise<CredentialReply>
}

/** Identifies the call an event belongs to. */
export type CallContext = {
  turnId: string
  requestId: string
  callId: string
}

/** One command a caller runs on a line, through that line's shell. */
export type ShellCommandRequest = {
  command: string
  context: CallContext
  timeoutMs: number | bigint
  runInBackground: boolean
}

/** Why a shell command did not run: the session it belonged to is gone. */
export type ShellCommandError = {
  reason: string
}

export interface ShellSession {
  /**
   * Runs one command for a caller that reaches this line by id: the same
   * queue and timeout as [`Self::run`], cancelled when the caller drops the
   * call rather than by a token.
   * @throws {ShellCommandErrorThrown}
   */
  runCommand(request: ShellCommandRequest): Promise<import('./plugin.js').ToolResult>
}

/** The `get` reply: the factory instructions text, when the assembly set one. */
export type SkillsConfigReply = {
  instructions?: string | null
}

/**
 * Skills' factory configuration: the text that replaces [`INSTRUCTIONS`]
 * ([model-prompts §9.2](../../../../docs/design/model-prompts.md#92-every-capability-that-writes-model-facing-text)).
 */
export interface SkillsConfig {
  /**
   * The instructions text the assembly configured, as data; `null` means
   * the built-in [`INSTRUCTIONS`].
   */
  get(): Promise<SkillsConfigReply>
}

export type TimelineInfo = {
  id: string
  parent?: string | null
  branch_point?: number | bigint | null
  create_anchor?: number | bigint | null
  source?: BranchSource | null
}

/** Whether a line takes input, is finishing a committed end, or has ended. */
export type BranchDirectoryState =
  | /** The line takes input, and its head is live. */ "open"
  | /** The line's own `branch/end` is committed and its ended row is not: input is refused, and its head is still live. */ "ending"
  | /** The line has ended: its head and its end event are fixed. */ "ended"

/** One line's directory record: its identity, its state, its head and its end. */
export type BranchDirectoryEntry = {
  info: TimelineInfo
  /** The published head while open or ending, the fixed head once ended. */
  head: number | bigint
  state: BranchDirectoryState
  /**
   * The sequence of the line's own `branch/end`: committed while ending,
   * recorded once ended.
   */
  endEvent?: number | bigint | null
}

/**
 * One Session's branch directory: its default line and every line it holds,
 * read under one tree lock so the advertised default is never an identity or
 * lifecycle state from before a competing move or end (design §14).
 */
export type BranchDirectory = {
  default: string
  lines: BranchDirectoryEntry[]
}

/** Which branches a query covers. */
export type TimelineQueryScope =
  | /** The queried branch alone. */ "branch"
  | /** The branch chain: each ancestor up to its cut, root first, then the queried branch. */ "chain"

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
  | /** A superset of rows whose partition's concatenated property contains every term after Unicode lowercasing. Missing partition keys never join different events. Consumers must verify their own text; this condition cannot be negated. */ { op: "text_candidate"; field: string; partition_by: string[]; terms: string[] }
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

/** Direction of one result ordering key. */
export type TimelineQueryDirection =
  | /** Increasing key values; position order runs from root to branch. */ "ascending"
  | /** Decreasing key values. */ "descending"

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

/** Missing properties and array projections retain their shape independently of JSON null. */
export type QueryValue =
  | { kind: "missing" }
  | { kind: "value"; value: import('./plugin.js').BridgeJsonValue }
  | { kind: "elements"; values: QueryValue[] }

/** Continuation data bound to the query and logical scope, without server-side state. */
export type QueryCursor = {
  binding: string
  keys: QueryValue[]
}

export type QueryPage = {
  limit: number | bigint
  after?: QueryCursor | null
}

/** A property read at a fixed branch boundary (ADR 022). */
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

export type BranchOptions = {
  prompt: string
  source: BranchSource
}

/**
 * An open by the `branch` tool: the notice the new line gives its opener when
 * a turn ends quietly, and the Session's cap on open tool lines.
 */
export type ToolOpening = {
  /** Whether the opener gets the quiet-turn notice. */
  idleNotice: boolean
  /** The most tool lines the Session may hold open at this open. */
  maxOpenLines: number | bigint
}

/**
 * One open of a line: the parent it is cut from, the cut, the line's own
 * options, and, for an open the `branch` tool makes, the tool's policy.
 */
export type CreateLine = {
  parent: string
  at: number | bigint
  options: BranchOptions
  /**
   * Present when the `branch` tool opens the line: its eligibility and the
   * Session's cap are charged in the lock that reserves the line (design
   * §4, §6.1).
   */
  open?: ToolOpening | null
}

export type BranchEndData = {
  source: BranchSource
  ancestor?: string | null
  /**
   * The message the parent receives, present only on a tool end, because
   * only a tool end owes one and restore delivers a missing one from it
   * ([timeline branches §10](../../../docs/design/timeline-branches.md#10-ending-a-line)).
   */
  final?: string | null
}

/**
 * One line's directory record with the details of its creation and its end:
 * what its parent recorded when it opened the line, and the `branch/end` the
 * line committed.
 */
export type DirectoryDisplay = {
  entry: BranchDirectoryEntry
  /** The first line of the creation prompt its parent recorded. */
  purpose?: string | null
  end?: BranchEndData | null
}

/** The configuration a line adopted, and the cutoff it was read at. */
export type AdoptedConfiguration = {
  configuration?: ModelConfiguration | null
  through: number | bigint
}

export interface TimelineTree {
  /**
   * The Session's branch directory: the line the conversation is on, and
   * every line the tree holds, open, ending and ended. Both come from one
   * acquisition, so a move or an end that commits while this read holds the
   * lock is either wholly in the answer or wholly out of it (design §14).
   */
  directory(): Promise<BranchDirectory>
  /**
   * One line's directory record. An ended line keeps its record at its
   * fixed head; a line still reserved for its build is not one of the
   * Session's lines yet, so it answers [`AgentError::UnknownBranch`] here and
   * only to its own part through [`TimelineTree::own_record`].
   * @throws {AgentErrorThrown}
   */
  line(id: string): Promise<BranchDirectoryEntry>
  /**
   * Ends the line `id` with `source`; only the target is checked. A tool
   * end's `final_message` rides on the line's `branch/end`, and the parent
   * receives it once the end is admitted (design §10).
   * @throws {AgentErrorThrown}
   */
  end(id: string, source: BranchSource, finalMessage?: string | null): Promise<void>
  /**
   * Moves the default branch to `id` and answers it. The target must be an
   * open conversation line that is not already the default branch, and
   * neither it nor any ancestor of it may be ending or ended. The move
   * writes `branch/default` on the root and one status note to each
   * participant that is not the root (design §4, §10, §14).
   * @throws {AgentErrorThrown}
   */
  setDefault(id: string, source: BranchSource): Promise<string>
  /**
   * One bounded read of a line's history: its own committed facts, or the
   * fields an own-line or chain query selects, at a cutoff that cannot move
   * under the caller. An open line reads what it published; an ended line
   * reads its fixed head, with the same shape and the same visibility. An
   * event read ends on an atomic batch boundary, so the next one can start
   * there.
   * @throws {AgentErrorThrown}
   */
  read(line: string, query: TimelineQuery): Promise<TimelineQueryReply>
  /**
   * Ends a raw-event page on an atomic batch boundary without reading its
   * payloads: the sequence a read of `after..` stops at.
   * @throws {AgentErrorThrown}
   */
  pageEnd(id: string, after: number | bigint, limit: number | bigint, through: number | bigint): Promise<number | bigint>
  /**
   * Checks that `sequence` ends an atomic batch of line `id`, forwarding to
   * its Timeline while open and reading the store once it ends, so a cut
   * there can start a read (ADR 020 D4).
   * @throws {AgentErrorThrown}
   */
  batchEnd(id: string, sequence: number | bigint): Promise<void>
  /**
   * Creates a child of `line.parent` cut at `line.at` and answers its id.
   * `cancelled` is the caller's cancellation as an explicit argument, the
   * form every cross-language contract uses for it (C4's `cancelled`): the
   * creation's admission is cancelled once the future it returns completes,
   * or fails because the caller is gone. Dropping the call cancels it too.
   * TimelineTree records the outcome. Cancellation is observed through that
   * future, so it ends only a creation still open when the future completes:
   * a child already built returns its id, however early the caller's
   * cancellation completed on its own side.
   * @throws {AgentErrorThrown}
   */
  create(line: CreateLine, cancelled: () => void | Promise<void>): Promise<string>
  /**
   * Reads one line's directory record with the creation purpose its parent
   * recorded and the end fact the line committed.
   * @throws {AgentErrorThrown}
   */
  display(id: string): Promise<DirectoryDisplay>
  /**
   * Whether `id`'s own `branch/end` is committed: the line is ending or
   * ended, so its facts answer at the cutoff that fact left even while its
   * scope is closing. An active line answers `false`; an unknown line is an
   * error.
   * @throws {AgentErrorThrown}
   */
  endCommitted(id: string): Promise<boolean>
  /**
   * The configuration `id` adopted at `through`, or at its head when
   * omitted, with that cutoff. An ended line reads at its fixed head and is
   * not reopened.
   * @throws {AgentErrorThrown}
   */
  adoptedConfiguration(id: string, through?: number | bigint | null): Promise<AdoptedConfiguration>
}

export type LineRole =
  | /** The root: the line with no parent. Its wire value stays `main`, the root's id on the wire and in storage. */ "main"
  | "tool"
  | "host"
  | /** A line a client opened through `session.branch_create`: the user is its opener, so it is a conversation line the user ends (design §4). */ "user"

/**
 * What one line's own part publishes about itself: the role and parent its
 * directory record gives it, whether its own end is committed, and where its
 * latest read of each line stopped (design §5, §6).
 */
export type BranchLineView = {
  role: LineRole
  parent?: string | null
  /** The line committed its own `branch/end`: it takes no further writes. */
  ending: boolean
  /** The `nextCursor` of the line's latest successful read of each line. */
  cursors: Record<string, number | bigint>
}

export interface BranchLine {
  /**
   * This line's view of itself, as one value. The cursors are rebuilt from
   * the line's own facts the first time they are asked for in a generation,
   * so a reloaded part continues each read where the line stopped.
   * @throws {AgentErrorThrown}
   */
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

/** What the registry did with each source key, for management views. */
export type ToolSourcesState = Record<string, ToolSourceStatus>

/**
 * Read-only view of the source statuses for hosts; unlike `ToolTable`
 * it exposes no handler, so a Session handle may obtain it.
 */
export interface ToolSourcesView {
  /** The status of every source key now. */
  get(): Promise<ToolSourcesState>
  /**
   * Delivers the statuses now and after each change, until the callback
   * fails or the call is dropped. The view ends with the generation that
   * provided it, so a reloaded registry serves its own statuses.
   * @throws {HostErrorThrown}
   */
  observe(callback: (arg0: ToolSourcesState) => void | Promise<void>): Promise<void>
}

/**
 * Whether a call may run beside the other calls of its batch, as the data
 * face names it.
 */
export type OrderClass = "concurrent" | "exclusive"

/**
 * A registration's ordering option: an execution property of the bound
 * handler, never a declaration field.
 */
export type ToolRegistrationOptions = {
  concurrency?: OrderClass | null
}

/** A contributor's own failure, carried unchanged. */
export type ToolCallbackError = {
  code: string
  message: string
}

/**
 * Why a `toolRegistry` operation did not reach its reply. A tool's own
 * failure is a `ToolResult`, not one of these.
 */
export type ToolError =
  | { code: "invalid"; message: string }
  | { code: "unavailable"; message: string }
  | { code: "callback"; cause: ToolCallbackError }
  | { code: "cancelled" }
  | { code: "closed" }

/**
 * The declarations in force and the source versions they came from, read
 * together for a context fingerprint.
 */
export type Declarations = {
  tools: ToolDefinition[]
  sources: ToolSourceVersion[]
}

/** What the owner did with one source key. */
export type SourceStatus = {
  adopted?: string | null
  rejected?: ToolSourceRejection | null
}

export type SourcesReply = {
  sources: Record<string, SourceStatus>
}

/**
 * The working style a Session runs: which tool surface the model sees. The
 * mode is Session configuration and does not change what the Session mounts;
 * see `docs/design/agent-tool-modes.md`.
 */
export type ToolMode =
  | /** One tool call per decision: every mounted tool except the two entry tools is declared. */ "normal"
  | /** One program per step: only `codemode` and `skill` are declared, and a program may call every mounted tool except `codemode`. */ "codemode"
  | /** One persistent shell: only `execute`, `ask_user`, `goal_update` and `recall` are declared. */ "shell"

/** The generation a request prefix adopted. */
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

/** The calls a request asks the registry to claim before it publishes them. */
export type ClaimCalls = {
  adoption: string
  request: string
  calls: { id: string; name: string; input: { [key: string]: unknown } }[]
  context: ToolExecutionContext
}

export type Claimed2 = {
  claimed: string[]
}

export type ReleaseClaims = {
  request: string
  calls: { id: string; name: string; input: { [key: string]: unknown } }[]
}

export interface ToolRegistry {
  /** @throws {ToolErrorThrown} */
  register(declaration: ToolDefinition, execute: (arg0: { id: string; name: string; input: { [key: string]: unknown } }, arg1: ToolExecutionContext) => import('./plugin.js').ToolResult | Promise<import('./plugin.js').ToolResult>, claim: (arg0: { id: string; name: string; input: { [key: string]: unknown } }, arg1: ToolExecutionContext) => boolean | Promise<boolean>, options?: ToolRegistrationOptions | null): Promise<void>
  declarations(): Promise<Declarations>
  sources(): Promise<SourcesReply>
  /** @throws {ToolErrorThrown} */
  observeSources(listener: (arg0: SourcesReply) => void | Promise<void>): Promise<void>
  visibleDeclarations(): Promise<ToolDefinition[]>
  delegatedDeclarations(): Promise<ToolDefinition[]>
  mode(): Promise<ToolMode>
  effectiveMode(): Promise<ToolMode>
  effectiveModeNow(): Promise<ToolMode>
  setMode(mode: ToolMode): Promise<void>
  /** @throws {ToolErrorThrown} */
  adopt(tools: ToolDefinition[], sources: ToolSourceVersion[]): Promise<Adoption>
  release(adoption: string): Promise<Released>
  /** @throws {ToolErrorThrown} */
  run(request: RunCall, cancelled: () => void | Promise<void>): Promise<import('./plugin.js').ToolResult>
  /** @throws {ToolErrorThrown} */
  resolveWrite(request: ResolveWrite, cancelled: () => void | Promise<void>): Promise<{ id: string; name: string; input: { [key: string]: unknown } }>
  /** @throws {ToolErrorThrown} */
  ordering(adoption: string, call: { id: string; name: string; input: { [key: string]: unknown } }): Promise<OrderClass>
  /** @throws {ToolErrorThrown} */
  claim(request: ClaimCalls): Promise<Claimed2>
  releaseClaims(request: ReleaseClaims): Promise<void>
}

/**
 * One installed runtime in the `list` reply. The two directories are UTF-8
 * paths, as every path that crosses is
 * ([service faces §1](../../../docs/design/service-faces.md#1-规则)).
 */
export type ToolchainView = {
  bin: string
  root: string
}

/**
 * The `list` reply of `toolchainSourceHost`: the installed runtimes, in the
 * fixed order node, python, then uv. An entry whose directory is not a UTF-8
 * path cannot cross: it is left out, so the others still reach a child.
 */
export type ToolchainSourceReply = {
  toolchains: ToolchainView[]
}

/** What `toolchainSourceHost` fails with: `{code, message}`. */
export type ToolchainSourceError = { code: "failed"; message: string }

/**
 * The `toolchainSourceHost` face: `list` is the one operation, served under
 * the name for any language and called directly by a Rust reader through the
 * binding that holds it.
 */
export interface ToolchainSourceHost {
  /**
   * The installed runtimes, in order.
   * @throws {ToolchainSourceErrorThrown}
   */
  list(request: Empty): Promise<ToolchainSourceReply>
}

/**
 * What one `wait` call asks: the task it waits for, and the longest it may
 * wait.
 */
export type WaitRequest2 = {
  taskId?: string | null
  timeoutMs: number | bigint
}

export type WaitResult =
  | { reason: "notification"; taskIds: string[]; waitedMs: number | bigint }
  | { reason: "user_steer"; waitedMs: number | bigint }
  | /** The model already read this task's wake notice in this turn, so the call returned at once instead of waiting for a second notice. */ { reason: "already_notified"; taskIds: string[]; waitedMs: number | bigint }
  | { reason: "timeout"; waitedMs: number | bigint }
  | { reason: "interrupted"; waitedMs: number | bigint }

export interface Wait {
  /**
   * Waits for the next matching arrival, the timeout or the caller's
   * cancellation, as the `wait` tool's call does.
   *
   * The caller cancels the call with `cancelled`; the wait then ends as
   * [`WaitResult::Interrupted`] and that answer stands. A caller that
   * drops the native Rust future releases the single-wait slot. A bridge
   * caller must signal `cancelled` before abandoning its reply. An ended
   * service generation refuses new calls and ends active calls with
   * [`WaitCallError::Reloading`].
   * [`Self::wait`] for a caller that reaches this line by id: the same wait,
   * cancelled when the caller drops the call rather than by a callback.
   * @throws {WaitCallErrorThrown}
   */
  waitFor(request: WaitRequest2): Promise<WaitResult>
  /** @throws {WaitCallErrorThrown} */
  wait(taskId: string | null, timeoutMs: number | bigint, cancelled: () => void | Promise<void>): Promise<WaitResult>
}

export type TaskError =
  | /** Required task facts could not be read. */ { read: [] }
  | /** No matching task or live output on this branch. */ "unknown"
  | /** This instance was unloaded. */ "closed"
  | /** The stop is pending: the owner has not confirmed the task's release, so the task is still running; a later stop reads its result. */ "running"

/**
 * One page of a task's registered output file, as
 * `session.exec.output.page` answers it.
 */
export type OutputPage = {
  /** The page's text, sanitized like the tail preview. */
  text: string
  /**
   * The file bytes this page consumed; a client's next cursor is always
   * `cursor + bytes`. `text` can be shorter because sanitization drops
   * control characters.
   */
  bytes: number | bigint
  /** The total bytes in the source capture or file. */
  totalBytes: number | bigint
  /**
   * Present when the read found at least `limit` bytes, so the client may
   * continue immediately; always `cursor + bytes`. Absent on a shorter or
   * empty page, which does not mean the file ended: the client advances by
   * `bytes` and asks again.
   */
  nextCursor?: number | bigint | null
  /** Whether the output file reached `OUTPUT_FILE_BYTE_LIMIT`. */
  truncated: boolean
}

/** Why one paged read of a task's output answered nothing. */
export type OutputPageError =
  | /** Required task facts could not be read. */ { read: [] }
  | /** No matching task on this branch. */ "unknown"
  | /** The registered output file is gone or unreadable: it was cleaned, or the task's Session was deleted. */ "unavailable"
  | /** This instance was unloaded. */ "closed"
  | /** The page budget was zero. */ "invalidLimit"

export type ExecStatus = "completed" | "failed" | "cancelled"

export type ExecEndedData = {
  task_id: string
  status: ExecStatus
  result: import('./plugin.js').ToolResult
}

/** Why waiting for a task's end answered nothing. */
export type WaitError =
  | /** Required task facts could not be read. */ { read: [] }
  | /** No matching task on this branch. */ "unknown"
  | /** This instance was unloaded, or the task's record was released. */ "closed"
  | /** The wait's own timeout elapsed first. */ "timeout"

export interface BackgroundExec {
  /**
   * Reads the live capture without reconstructing a resource from history:
   * what `backgroundExec.output` answers.
   * @throws {TaskErrorThrown}
   */
  output(taskId: string): Promise<string>
  /**
   * Reads one page of the task's registered output file, by byte offset:
   * what `backgroundExec.outputPage` answers. `limit` rejects 0 and clamps
   * to [`OUTPUT_PAGE_BYTES_MAX`]; a dropped call drops the read.
   * @throws {OutputPageErrorThrown}
   */
  outputPage(taskId: string, cursor: number | bigint, limit: number | bigint): Promise<OutputPage>
  /**
   * Waits until the task ends, or `timeout_ms` elapses: what
   * `backgroundExec.wait` answers. An ended task answers its record at
   * once; a dropped call releases the wait.
   * @throws {WaitErrorThrown}
   */
  wait(taskId: string, timeoutMs: number | bigint): Promise<ExecEndedData>
  /**
   * Stops a task and answers the owner's terminal: a native command or a
   * background job ends `cancelled` and does not wake, while a shell command
   * is interrupted and ends with the interrupted line's own status, so it
   * wakes. Returns once its `exec/ended` is dispatched; a task that already
   * ended keeps its result and its wake. When the owner has not confirmed the
   * release, answers `running`: the task keeps its record and hold, and its
   * terminal follows.
   * @throws {TaskErrorThrown}
   */
  stop(taskId: string): Promise<ExecEndedData>
}

export interface Questions {
  /** Counts answerable `ask_user` calls across the Session, with the oldest registration time. */
  pendingSummary(): Promise<PendingRequestSummary>
  /** Counts published waiters by branch, omitting branches without a pending call. */
  pendingByBranch(): Promise<Record<string, PendingRequestSummary>>
}

/** Phase of one branch's lifecycle. */
export type BranchPhase =
  | /** Its capabilities are loading; it may still fail and never start. */ "loading"
  | /** Fully started and published: background work may begin. */ "active"
  | "closing"
  | "closed"

/**
 * Lifecycle of one branch: provided by its scope, advanced only by the
 * branch's [`crate::TimelineContext`]. Capabilities that spawn background
 * work in `apply` wait for [`Self::activated`] before doing it.
 */
export interface BranchLifecycle {
  /** The committed `branch/end` sequence, `None` before it. */
  endedCommitted(): Promise<number | bigint | null>
  /** Whether `branch/end` committed. */
  isEnded(): Promise<boolean>
  /**
   * This branch's identity as data: the Session it belongs to and its own
   * id, which is its line id. A branch part reads it while assembling,
   * before the line's [`crate::TimelineContext`] row serves the same value.
   */
  identity(): Promise<import('./plugin.js').SessionRef>
  /**
   * Where this branch is in its lifecycle. The waits are [`Self::activated`]
   * and [`Self::closing`].
   */
  phase(): Promise<BranchPhase>
  /**
   * Waits until the branch leaves `Loading`: true when it became Active,
   * false when it closes without ever starting.
   */
  activated(): Promise<boolean>
  /**
   * Waits until the branch starts closing; background work ends then,
   * without waiting for its capability to unload.
   */
  closing(): Promise<void>
}

/**
 * Why the tree refused an operation on a line, named the way the protocol
 * names it: the codes `session.branch_set_default` answers as its `appError`
 * and the codes the branch tool answers as its own result
 * ([timeline branches §11](../../../docs/design/timeline-branches.md#11-the-branch-tool),
 * [§14](../../../docs/design/timeline-branches.md#14-clients)).
 */
export type BranchRefusal =
  | /** The target is already the Session's default branch. */ "already_default"
  | /** The target cannot be the default branch: a plugin line, or a line a client opened before `FORMAT` 53. */ "not_selectable"
  | /** The target or an ancestor of it is ending or ended, so an end already on its way to it wins. */ "protected"
  | /** The target cannot end: the current default branch, or an ancestor of the default branch. The root's own refusal is the operation's input error, which its callers already answer. */ "cannot_end"
  | /** The caller may not open a line: only the root, and the current default branch, open one. */ "not_opener"
  | /** The Session holds its limit of open tool lines, counting the admitted reservations. */ "limit_reached"

/** A failure reported to a Session. Framework failures carry their diagnostic text. */
export type SessionFault =
  | { invalidInput: string }
  | /** A submit check refused the input. */ { inputBlocked: string }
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

export type FaultQuery = {
}

/**
 * Lifecycle of one Session, provided by its scope. Session capabilities that
 * spawn background work in `apply`, such as replacing Session-owned instances
 * or contacting external services, wait for [`Self::activated`] and end that
 * work when [`Self::closing`] returns. A Session whose assembly fails never
 * activates, and readiness of its assembly never depends on that work.
 *
 * It reads the Session's [`SessionActivity`]: the phase, the faults and the
 * holds belong to the Session, and this face serves the waits and the report.
 */
export interface SessionLifecycle {
  /**
   * Whether this Session is leaving by idle instance release rather than by
   * a business close. A part reads it instead of a flag on the identity.
   */
  unloading(): Promise<boolean>
  reportFault(error: SessionFault): Promise<void>
  failure(request: FaultQuery): Promise<SessionFault | null>
  /**
   * Waits until the Session is published or starts closing: true only when
   * it was published and is not closing.
   */
  activated(): Promise<boolean>
  /**
   * Waits until the Session starts closing; background work ends then,
   * without waiting for its capability to unload.
   */
  closing(): Promise<void>
  /**
   * An activity hold for parts in other languages: the id of a hold the
   * calling row owns. It lasts until [`Self::release`] releases it or the
   * calling row unloads, which releases every hold the row still has. No
   * hold (`None`, `null` in TypeScript) once the Session is closing or its
   * idle release is decided.
   */
  hold(): Promise<number | bigint | null>
  /**
   * Observes the current failure and subsequent reports until release or caller unload.
   * @throws {ErrorThrown}
   */
  observeFault(listener: (arg0: SessionFault | null) => void | Promise<void>): Promise<number | bigint>
  /**
   * Releases a hold or fault observation. The caller's unload also releases it.
   * @throws {AgentErrorThrown}
   */
  release(id: number | bigint): Promise<boolean>
}

/**
 * How far one line's dispatch reached and the failure that stopped it, as a
 * read answers it in any language.
 */
export type DispatchSnapshot = {
  sequence: number | bigint
  failure?: SessionFault | null
}

/** Delivers one branch's committed events on that branch's private channel. */
export interface Dispatcher {
  /**
   * Registers an ordered consumer that rebuilds: the subscribe and rebuild
   * steps of the capability reload protocol as one registration (plugin
   * contract §5.2). It subscribes like [`Self::subscribe`] and holds the
   * facts that match the keys, calls `rebuild` once, which reads the facts
   * the part folds through this branch's `timeline` and returns the cutoff
   * that read took, then delivers the held facts and every later matching
   * fact above that cutoff, in sequence order and none twice. Live facts
   * wait until `rebuild` returns, so work it leaves to do, such as terminals
   * for open operations, is done before them. A `rebuild` failure is
   * returned and lets no live fact through; live failures and the lifetime
   * are [`Self::subscribe`]'s.
   * @throws {AgentErrorThrown}
   */
  consume(name: string, keys: string[], rebuild: () => number | bigint | Promise<number | bigint>, handler: (arg0: import('./plugin.js').BranchEvent) => void | Promise<void>): Promise<void>
  /**
   * [`Self::subscribe`] in data form, for parts in other languages: the
   * calling row's `ctx`, owned keys, and a handler taking the committed
   * event by value whose failure is the subscriber's handler failure.
   * @throws {AgentErrorThrown}
   */
  listen(name: string, keys: string[], handler: (arg0: import('./plugin.js').BranchEvent) => void | Promise<void>): Promise<void>
  /**
   * Last sequence assigned on this branch, published or not: the end a
   * rebuild's read reaches, and the position live delivery continues from.
   */
  committed(): Promise<number | bigint>
  sequence(): Promise<number | bigint>
  /**
   * Records the failure that stopped dispatch: a part reports through this
   * operation in any language, and the first report wins.
   */
  fail(fault: SessionFault): Promise<void>
  /** Wakes every observer of this line's dispatch progress. */
  notify(): Promise<void>
  /** How far dispatch reached and the failure that stopped it. */
  dispatch(): Promise<DispatchSnapshot>
  /**
   * Waits until dispatch reached `sequence`: every fact up to it is
   * delivered. It answers the failure that stopped dispatch, and `Closed`
   * once the branch's dispatch is gone.
   * @throws {SessionFaultThrown}
   */
  reached(sequence: number | bigint): Promise<void>
}

/**
 * How far a Timeline's facts are durable, as a read answers it in any
 * language.
 */
export type PublicationState = {
  published: number | bigint
  closed: boolean
}

export interface Timeline {
  branchId(): Promise<string>
  ancestors(): Promise<[string, number | bigint][]>
  /**
   * Appends one event; it is published once its batch commits. Parts in
   * other languages write through it like native capabilities (ADR 001).
   * @throws {AgentErrorThrown}
   */
  append(original: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }): Promise<import('./plugin.js').BranchEvent>
  /**
   * Appends one event stamped with the producer's `create_at`: the fact it
   * records began before the producer could commit it, as a thinking block
   * does with its first delta.
   * @throws {AgentErrorThrown}
   */
  appendWithCreateAt(original: { type: string; name: string; data: unknown; tags?: string[]; context_render?: boolean; context_state?: boolean }, createAt: number | bigint): Promise<import('./plugin.js').BranchEvent>
  /**
   * Published sequence: what is durable and visible to the Dispatcher
   * and to readers outside the branch.
   */
  sequence(): Promise<number | bigint>
  /**
   * Last sequence assigned on this bus, published or not. An event is a
   * fact once it has its sequence; the reads below cover it.
   */
  committed(): Promise<number | bigint>
  /** Pending events participate in idle/close accounting before publication. */
  hasPending(): Promise<boolean>
  /**
   * The failure that stopped this Timeline, as data; a storage fault of the
   * branch is its own.
   */
  failure(): Promise<SessionFault | null>
  /**
   * The last sequence a read may take: `through`, which may not pass the
   * sequence this branch has assigned.
   * @throws {AgentErrorThrown}
   */
  bound(through: number | bigint): Promise<number | bigint>
  /**
   * Computes properties over one fixed branch or ancestry scope.
   * The optional start must name a position inside that scope.
   * @throws {AgentErrorThrown}
   */
  query(query: TimelineQuery): Promise<TimelineQueryReply>
  /**
   * Checks that `sequence` ends an atomic batch: a stored row's structure,
   * not event content, so the store answers it and it is not a query
   * (ADR 020 D4). The check stays out of the service surface because no
   * other language reads batch structure.
   * @throws {AgentErrorThrown}
   */
  batchEnd(sequence: number | bigint): Promise<void>
  /**
   * Returns the containing batch's end, including the branch's committed tail.
   * @throws {AgentErrorThrown}
   */
  batchEndAt(sequence: number | bigint): Promise<number | bigint>
  /**
   * The branch chain the context covers, root first: each ancestor to its
   * fixed cut and the local branch to `through`.
   * @throws {AgentErrorThrown}
   */
  segments(through: number | bigint): Promise<[string, number | bigint][]>
  /**
   * This Timeline's publication progress: the published tail and whether it
   * closed.
   */
  publicationState(): Promise<PublicationState>
  /**
   * Waits for the next publication change and answers the state after it;
   * a Timeline whose channel ended answers its last state.
   */
  nextPublication(): Promise<PublicationState>
  /**
   * Waits until this Timeline published through `sequence`: every fact up to
   * it is durable. It answers the failure that stopped the Timeline, and
   * `Closed` once it closed before reaching the position.
   * @throws {SessionFaultThrown}
   */
  published(sequence: number | bigint): Promise<void>
}

/** The scope a part is registered for. */
export type PartScope = "session" | "branch"

/**
 * The parts plugins register for Sessions and branches. One registry serves
 * every Agent built from an [`AgentBuilder`](crate::AgentBuilder); the host
 * hands it to its process plugins ([`AgentBuilder::parts`](crate::AgentBuilder::parts)).
 * Plugins of other languages reach it by the process name `partRegistry`.
 */
export interface PartRegistry {
  /**
   * Registers a plugin definition for `scope`: every open instance of the
   * scope mounts one copy of it, and so does every later one, each in the
   * runtime that defined it with its `inject` resolved in that instance.
   * `name` is the part's name, as for a generator.
   *
   * The definition belongs to the row that handed it over. When that row
   * unloads, rutis ends every copy first; the registration then goes.
   */
  registerDefinition(scope: PartScope, name: string, definition: import('@arcships/rutis').Plugin | ((ctx: any, config: any) => unknown) | { apply(ctx: any, config: any): unknown }): Promise<void>
}

/** Phase of one Session's lifecycle, ordered like [`BranchPhase`]. */
export type SessionPhase =
  | /** Its capabilities are loading; it may still fail and never be published. */ "loading"
  | /** Built and published by its Agent: background work may begin. */ "active"
  | "closing"
  | "closed"

export type AgentConfig = {
  name: string
  systemPrompt: string
  model: ModelId
}

/**
 * One Session as its own scope describes it: its identity, whether it was
 * restored, the configuration it was created with, and the Agent that owns it.
 */
export type SessionDescription = {
  sessionId: string
  /** True when this Session was loaded from storage rather than newly created. */
  restored: boolean
  config: import('./plugin.js').SessionConfig
  agent: AgentConfig
}

/** Why a routed call did not reach a reply. */
export type RouteError =
  | /** The Session is not there, has no owner, or is closed and cannot load again. Only a process caller receives it; Agents loads and holds a Session that is merely not loaded (ADR 027 D5), so this is final. */ { noSession: string }
  | /** The Session instance is closing, and so is a call to one of its lines. A Session-scoped caller ends its work, and a process caller reads the same answer as `session_closing` and ends the work it was doing. */ { sessionClosing: string }
  | /** Agents is reloading and cannot take calls yet. A process caller retries later. */ { sessionReloading: string }
  | /** The Session exists but cannot be loaded now: its restore failed, or the Agent that owns it is unavailable. The caller reports the reason and does not retry. */ { sessionUnavailable: { session: string; reason: string } }
  | /** The Session is live but the line is closing, closed, or not one of its lines. Final for that line: no hold and no retry. */ { noLine: { session: string; line: string } }
  | /** The Session holds the line, and the line ended: its operations answer `branch_ended`, which is what its callers handle. */ { lineEnded: { session: string; line: string } }
  | /** The Session or line was selected, but no provider of `service` is installed there, for example when its profile leaves the service out. The holder answers it, not an owner; final, no retry. */ { noService: { service: string } }
  | /** The name is not a data face a route resolves there: the assembly marks it internal, it is a mechanism registration point, or it is a scope lifecycle service. A permanent answer: the request is wrong. */ { notDataFace: { service: string } }
  | /** The service is a data face a route resolves, but this operation of it is not: its call needs a cancellation or a cleanup the routed call cannot carry, so only a direct call keeps its lifetime behaviour. */ { methodNotRoutable: { service: string; method: string } }
  | /** The name is a data face, but not of the scope the route reaches. */ { wrongScope: { service: string; group: string } }
  | /** The owner's own failure, with the name, the code it reported and the message it wrote; routing does not restate them. `reloading` is that code's "try again later", so a caller retries exactly what the owner says it may retry. */ { owner: { name: string; code?: string | null; message: string; data?: import('./plugin.js').BridgeJsonValue | null; reloading: boolean } }



/**
 * One Session's own lines and data faces, provided to the Session's parts and
 * their runtimes as the Session name `sessionScope`.
 *
 * It holds its Session and no other: a part of a Session reaches its own
 * Session's lines only. `describe` joins it with base-3.
 */
export interface SessionScope {
  /** This Session's id. */
  sessionId(): Promise<string>
  /**
   * This Session's phase: `Loading` until its Agent publishes it, `Active`
   * while it runs, `Closing` from the moment its close starts, and `Closed`
   * once the runtime settled it. A Session whose instance is gone reads
   * `Closed`.
   */
  phase(): Promise<SessionPhase>
  /**
   * Reports a failure of this Session's own work. The Session's supervisor
   * closes it afterwards; a report that arrives once it closed changes
   * nothing.
   */
  reportFault(fault: SessionFault): Promise<void>
  /**
   * An activity hold for accepted detached work: while any hold exists, an
   * idle release refuses. `hold` belongs to the calling row, so it lasts
   * until [`Self::release`] releases it or the row unloads; `None` once the
   * Session is closing or its idle release is decided. A hold reports and
   * cancels nothing, and never delays or refuses a close.
   */
  hold(): Promise<number | bigint | null>
  /**
   * Releases a hold [`Self::hold`] returned to this row. A hold another row
   * took answers `invalid`, an id already gone answers `false`.
   * @throws {AgentErrorThrown}
   */
  release(id: number | bigint): Promise<boolean>
  /**
   * This Session as its own scope describes it: identity, whether it was
   * restored, the configuration it was created with, and the Agent that owns
   * it. The values are the ones the Session was assembled from, so a part
   * reads them without a second lookup.
   * @throws {RouteErrorThrown}
   */
  describe(): Promise<SessionDescription>
  /**
   * Calls one of this Session's own data faces.
   * @throws {RouteErrorThrown}
   */
  call(call: SessionCall): Promise<import('./plugin.js').BridgeJsonValue | null>
  /**
   * Calls one of this Session's lines' data faces.
   * @throws {RouteErrorThrown}
   */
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

/** The loader anchored in this Session's subtree. */
export interface SessionLoader {
  /** @throws {SessionInstanceErrorThrown} */
  create(definition: SessionInstanceDefinition): Promise<SessionInstance>
  /** @throws {SessionInstanceErrorThrown} */
  remove(instance: SessionInstance): Promise<void>
}

/**
 * One input write as the append under the commit lock decided it: a line
 * holds a submission id once, so only the call that wrote it answers
 * `written`.
 */
export type InputWrite = {
  event: import('./plugin.js').BranchEvent
  written: boolean
}

/**
 * Facade view of one branch, read on query: Loop's execution phase plus
 * branch lifecycle.
 */
export type BranchStatus = {
  running: boolean
  stopping: boolean
  closed: boolean
  failure?: string | null
}

/**
 * The data face of one line ([ADR 027](../../../docs/adr/027-cross-scope-access-by-id.md)
 * D1): what a caller that names `(Session, line)` reaches, with every
 * operation answering data. The runtime owner behind it ([`BranchRuntime`])
 * stays with the branch tree, which opens, publishes and closes the line.
 *
 * `TimelineFactory::build` provides it in the branch scope, and the catalog
 * shares the name across languages, so the same operations serve a Session
 * part (`sessionScope.lineCall`) and a process caller (`sessions.call`).
 */
export interface TimelineContext {
  /** This line's identity as data, for parts in other languages. */
  identity(): Promise<import('./plugin.js').SessionRef>
  /** The Session this line belongs to. */
  sessionId(): Promise<string>
  /** This line's id, which is its branch id. */
  branchId(): Promise<string>
  /**
   * Commits validated input ([`Timeline::input_checked`]), and says whether
   * this call wrote it. Whether it starts a turn is Loop's decision when
   * the input is dispatched.
   * @throws {AgentErrorThrown}
   */
  input(data: InputMessageData): Promise<InputWrite>
  /**
   * [`Self::input`] only while the line's last assigned sequence is still
   * `head`: a fact behind `head` writes nothing and answers `null`, even
   * for a submission id already committed.
   * @throws {AgentErrorThrown}
   */
  inputIfHead(data: InputMessageData, head: number | bigint): Promise<import('./plugin.js').BranchEvent | null>
  /**
   * Commits a batch of input as one atomic commit; see
   * [`BranchRuntime::inputs`] for the contract.
   * @throws {AgentErrorThrown}
   */
  inputs(inputs: InputMessageData[]): Promise<import('./plugin.js').BranchEvent[]>
  /**
   * The published input with submission id `id`; `null` when the line
   * holds none.
   * @throws {AgentErrorThrown}
   */
  lookup(id: string): Promise<import('./plugin.js').BranchEvent | null>
  /**
   * Commits a turn interrupt and answers its sequence without waiting for
   * dispatch or settlement.
   * @throws {AgentErrorThrown}
   */
  interrupt(reason: string): Promise<number | bigint>
  /**
   * Stops the line and answers its confirmed dispatched sequence.
   * @throws {AgentErrorThrown}
   */
  stop(reason: string): Promise<number | bigint>
  /**
   * Waits until dispatch has consumed the line's tail with no unclosed
   * turn, and answers that dispatched sequence.
   * @throws {AgentErrorThrown}
   */
  idle(): Promise<number | bigint>
  /**
   * The line's status as it stands: execution from Loop, failure from
   * dispatch or the owner, closure from the branch lifecycle.
   * @throws {AgentErrorThrown}
   */
  state(): Promise<BranchStatus>
  /**
   * Waits until dispatch has consumed through `through`; a capability that
   * reloads is a restart, so this waits for its successor.
   * @throws {AgentErrorThrown}
   */
  waitDispatched(through: number | bigint): Promise<void>
  /**
   * Waits until the Timeline published `sequence`; a Timeline that closed
   * answers its failure, or `Closed`.
   * @throws {AgentErrorThrown}
   */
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

/** One stored event and its atomic publication boundary. */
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

/**
 * A store failure as data: the variant a caller matches and the message the
 * owner wrote.
 */
export type StoreFault = { invalid: string } | { closed: string } | { cancelled: string } | { storage: string }

export type TimelineSessionRequest = {
  sessionId: string
}

/** One commit outcome as the face reports it. */
export type CommitNotice = {
  subscriptionId: string
  batchId: string
  branchId: string
  through: number | bigint
  failure?: StoreFault | null
}

/** One `timelineStore` subscription. */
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

export type BranchRecord = {
  id: string
  parent?: string | null
  branch_point?: number | bigint | null
  create_anchor?: number | bigint | null
}

export type StoredBranch = {
  info: BranchRecord
  sequence: number | bigint
}

/** Storage address of one Timeline inside an Agent's shared store. */
export type TimelineKey = {
  sessionId: string
  branchId: string
}

export type Page = {
  sessionId: string
  branchId: string
  after: number | bigint
  limit: number | bigint
  through: number | bigint
}

export type Segment = {
  branchId: string
  from: number | bigint
  through: number | bigint
}

export type Segments = {
  sessionId: string
  segments: Segment[]
}

/**
 * One inclusive branch interval. Stored events stop at `stored_through`;
 * the tail supplies the remaining committed events without overlap.
 */
export type TimelineReadSegment = {
  branchId: string
  from: number | bigint
  through: number | bigint
  storedThrough: number | bigint
  tail: import('./plugin.js').BranchEvent[]
}

/** A complete logical scope, captured by the Timeline before storage I/O. */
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

/**
 * The `timelineStore` data face: every store operation as typed data, served
 * by the binding that owns the backend.
 */
export interface TimelineStoreFace {
  /**
   * Commits a batch that another language already validated.
   * @throws {StoreFaultThrown}
   */
  append(request: TimelineAppend): Promise<void>
  /**
   * Subscribes the calling row to the commit completions of one Session: the
   * subscription ends when the row unloads or the caller closes it.
   * @throws {StoreFaultThrown}
   */
  commits(request: TimelineSessionRequest, listener: (arg0: CommitNotice) => void | Promise<void>): Promise<CommitSubscription>
  /**
   * Ends one commit subscription early.
   * @throws {StoreFaultThrown}
   */
  closeCommits(request: CloseCommits): Promise<void>
  /** @throws {StoreFaultThrown} */
  createSession(request: TimelineCreateRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  releaseSession(request: TimelineSessionRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  rollbackSession(request: TimelineSessionRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  sessionConfig(request: TimelineSessionRequest): Promise<import('./plugin.js').SessionConfig | null>
  /** @throws {StoreFaultThrown} */
  branches(request: TimelineSessionRequest): Promise<StoredBranch[]>
  /** @throws {StoreFaultThrown} */
  head(request: TimelineKey): Promise<number | bigint>
  /** @throws {StoreFaultThrown} */
  readPage(request: Page): Promise<StoredEvent[]>
  /** @throws {StoreFaultThrown} */
  readSegments(request: Segments): Promise<StoredEvent[][]>
  /** @throws {StoreFaultThrown} */
  query(request: Query): Promise<QueryResult>
  /** @throws {StoreFaultThrown} */
  trace(request: TimelinePositionRequest): Promise<TimelineTrace | null>
  /** @throws {StoreFaultThrown} */
  batchEnd(request: TimelinePositionRequest): Promise<void>
  /** @throws {StoreFaultThrown} */
  batchEndAt(request: TimelinePositionRequest): Promise<number | bigint>
}

export type AvailabilityReply = {
  available: boolean
}

/** An account operation's failure: the code a caller acts on and its message. */
export type AccountError = {
  code: string
  message: string
}

export type AccountView = {
  issuer: string
  subject: string
  /**
   * The issuer's canonical account identifier, when it reports one.
   * Identity checks keep comparing `issuer` and `subject`.
   */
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

/**
 * The capabilities of a catalog entry. It has the same fields as
 * [`ModelCapabilities`], but either limit is absent until a source declares
 * it (the provider descriptor, a bundled-catalog match, or a user override).
 */
export type CatalogCapabilities = {
  inputLimits?: ModelInputLimits | null
  modalities: string[]
  toolCalling: boolean
  streaming: boolean
  structuredOutput: boolean
  vision: boolean
  audio: boolean
  reasoning: boolean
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

/** One row an ambiguity named. */
export type CandidateId = {
  providerId: string
  modelId: string
}

/**
 * A limit an entry did not declare, the entry that supplied it and how that
 * entry was identified, so a filled value never reads as a declaration.
 */
export type FilledLimit = {
  /** `contextWindow` or `maxOutputTokens`. */
  field: string
  value: number | bigint
  providerId: string
  modelId: string
  /** How the supplying entry was identified. */
  rule: string
}

/** The one model an id named, and the numbers something else supplied. */
export type ModelIdentification = {
  /** The step that named the row, as `Rule`'s own word. */
  rule: string
  /** Step 3's display name settled several canonical hits. */
  narrowedByDisplayName: boolean
  /** The rows a step still disagreed on, when it reported an ambiguity. */
  candidates?: CandidateId[]
  /** The limits this entry did not declare and something else supplied. */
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
  /**
   * How this entry was identified, and what supplied a limit it does not
   * declare. Absent when nothing named the model.
   */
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
  /**
   * Set on a stored descriptor override whose pin set is complete (#2189):
   * every capability the user edited is named in the metadata's
   * `capability_override_fields`, so neither a read nor a row-replacing
   * write may infer further edits from it. Absent on a clone written
   * before this normalization existed, which the inference treats as a
   * legacy clone. Only overrides carry it; catalog rows and user models
   * never do — it is the server's own normalization record, so the inputs
   * that adopt a client descriptor clear it at the boundary instead of
   * storing or echoing what the client wrote. The flag sits beside the
   * descriptor rather than inside the metadata, which the stored record
   * validates field by field: a record an older release reads back ignores
   * the flag and the clone it marks reads as a legacy one, so a downgrade
   * degrades to the conservative inference instead of refusing the record.
   */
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

/**
 * A route's credential value and its generation. `ticket` is the value a
 * rejection names; the caller holds nothing it must release.
 */
export type CredentialReply2 = {
  generation: string
  ticket: string
  protocol: ModelProtocol
  baseUrl: string
  headers: Record<string, string>
  bearer: string
  account: AccountSnapshot
}

export type RejectedRequest = {
  generation: string
  ticket: string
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

/**
 * The Dim account face. Its `search` and `title` operations are the former
 * `managedSearch` and `sessionTitleGenerator` bindings; the rest are the
 * account operations shared with the other account owners.
 */
export interface DimAccount {
  /**
   * Whether the owner currently stores a signed-in account.
   * @throws {AccountErrorThrown}
   */
  availability(): Promise<AvailabilityReply>
  /**
   * Resolves on the owner's next account availability change.
   * @throws {AccountErrorThrown}
   */
  subscribe(cancelled: () => void | Promise<void>): Promise<AvailabilityReply>
  /**
   * The account's relay model catalog.
   * @throws {AccountErrorThrown}
   */
  catalog(cancelled: () => void | Promise<void>): Promise<CatalogReply>
  /**
   * One route's credential value and generation.
   * @throws {AccountErrorThrown}
   */
  credential(request: CredentialRequest2, cancelled: () => void | Promise<void>): Promise<CredentialReply2>
  /**
   * Settles a rejection of `request.ticket`. A stale generation is a
   * no-op, so rejecting it never signs out its successor.
   * @throws {AccountErrorThrown}
   */
  rejected(request: RejectedRequest, cancelled: () => void | Promise<void>): Promise<void>
  /**
   * Searches with the signed-in account.
   * @throws {AccountErrorThrown}
   */
  search(request: WebSearchRequest, cancelled: () => void | Promise<void>): Promise<WebSearchResponse>
  /**
   * One title generation for the signed-in account.
   * @throws {AccountErrorThrown}
   */
  title(request: TitleRequest, cancelled: () => void | Promise<void>): Promise<TitleReply>
}

/** A branch of a Session. */
export type SessionRef = {
  sessionId: string
  branchId: string
}

/**
 * The dispatched policy; `version` is the local sequence of the last
 * `permission/changed` of this branch, 0 when there is none.
 */
export type PermissionState = {
  version: number | bigint
  policy: import('./plugin.js').PermissionPolicy
}

/** A Session service failure; generated exports throw this serde value. */
export type SessionsError =
  | { code: "rejected"; message: string }
  | /** A routed call could not select its target. These are the same codes a Session's own scope answers: `no_session`, `session_closing`, `session_reloading` (retryable), `session_unavailable`, `no_line`, `no_service`, `not_data_face`, `method_not_routable` and `wrong_scope`. */ { code: "no_session"; message: string }
  | { code: "session_closing"; message: string }
  | { code: "session_reloading"; message: string }
  | /** The Session exists but cannot load; `reason` says why. */ { code: "session_unavailable"; message: string; reason: string }
  | /** The line is not the Session's, or it is gone; `line` names it. */ { code: "no_line"; message: string; line: string }
  | /** The target was selected but does not provide `service`. */ { code: "no_service"; message: string; service: string }
  | { code: "not_data_face"; message: string; service: string }
  | { code: "method_not_routable"; message: string; service: string; method: string }
  | { code: "wrong_scope"; message: string; service: string; group: string }
  | /** The target owner's own failure, with the name and message it wrote and whether the owner says it may be retried. */ { code: "routed"; name: string; owner_code?: string | null; message: string; data?: import('./plugin.js').BridgeJsonValue | null; retryable: boolean }
  | { code: "agent_unknown"; message: string }
  | { code: "session_closed"; message: string }
  | { code: "branch_missing"; message: string }
  | { code: "branch_ended"; message: string }
  | { code: "reloading"; message: string }
  | { code: "future_sequence"; message: string }
  | { code: "ambiguous"; message: string }
  | { code: "publication_unknown"; message: string }
  | { code: "failed"; message: string }

/** Read-only policy access through the stable Agents directory. */
export interface SessionPermissions {
  /**
   * Reads the branch's dispatched policy while holding its Session lease.
   * @throws {SessionsErrorThrown}
   */
  permission(request: SessionRef): Promise<PermissionState>
}

/**
 * The creation origins a `sessions.launch` caller may declare: work a saved
 * configuration runs with no person present. A closed enum, so a caller
 * names a purpose the App Server owns rather than a free-form visibility.
 */
export type LaunchOrigin = "automation"

/**
 * The optional managed-worktree request for `session.create` and `sessions.launch`:
 * `cwd` is the source workspace, and the reply names the worktree and the Session's
 * starting directory. Sent only when `hello.features` carries the entry's
 * `session.create.worktree` or `sessions.launch.worktree` feature.
 */
export type CreateWorktree = {
  base?: string | null
  /** Create-only: an existing branch is refused, never attached. */
  branch?: string | null
}

export type LaunchRequest = {
  /** Stable caller key for a retryable launch; absent: create every time. */
  launchId?: string | null
  /** Agent id; absent: the default Agent. */
  agent?: string | null
  cwd: string
  /** Replaces the Agent profile's model. */
  model?: ModelId | null
  /** Capped by the bound; absent: the starter's policy, else read-only. */
  policy?: import('./plugin.js').PermissionPolicy | null
  /**
   * The branch whose current policy bounds the launch; absent: the host's
   * Session defaults.
   */
  starter?: SessionRef | null
  /**
   * The class of work the launch runs; absent: the caller's own work, which
   * makes the Session `internal`.
   */
  origin?: LaunchOrigin | null
  /**
   * The title the caller knows for the Session before its first input
   * (#1421). Agents only checks that it is a string; SessionTitle applies
   * its text rules and writes it as the first manual title.
   */
  title?: string | null
  /**
   * The workspace to create; requires the `sessions.launch.worktree` feature.
   * See [managed worktrees §3](https://github.com/arcships/dim/blob/main/docs/design/worktree-management.md#3-创建).
   */
  worktree?: CreateWorktree | null
}

/**
 * One failed call: the owner's code and message, and whether the caller may
 * retry exactly this call.
 */
export type SessionsFailure = {
  retryable: boolean
} & SessionsError

/**
 * The reply of one `sessions` call: the operation's value, or its failure
 * with the code, the message and whether the caller may retry.
 */
export type SessionsReply<T> = {
  ok: boolean
  value?: T | null
  error?: SessionsFailure | null
}

/**
 * The managed-worktree reply of `session.create` and `sessions.launch`: the
 * task id, the management root, and the directory the Session starts in.
 */
export type CreatedWorktreeReply = {
  taskId: string
  root: string
  cwd: string
  repository: string
  /**
   * The canonical source workspace this creation started from, as the
   * creation records it.
   */
  sourceCwd?: string | null
  base: string
  branch: string
}

export type LaunchReply = {
  sessionId: string
  /** The effective policy the Session was created with. */
  policy: import('./plugin.js').PermissionPolicy
  /**
   * The created workspace for `sessions.launch.worktree`; omitted if not requested.
   * See [managed worktrees §3](https://github.com/arcships/dim/blob/main/docs/design/worktree-management.md#3-创建).
   */
  worktree?: CreatedWorktreeReply | null
}

/**
 * One Session named by its id: `exists` (§6.9) and `defaultBranchId`
 * (§6.10).
 */
export type SessionRequest = {
  sessionId: string
}

export type ExistsReply = {
  exists: boolean
}

export type Empty2 = {
}

/** The line the Session's conversation is on (§6.10). */
export type DefaultBranchReply = {
  defaultBranchId: string
}

export type HistoryRequest = {
  sessionId: string
  branchId: string
  /** Exclusive lower bound that ends a batch; absent: the branch start. */
  after?: number | bigint | null
  /** At most the published head; absent: the head. */
  through?: number | bigint | null
  /**
   * A fixed-prefix read: `through` is the published head, which must
   * reach this sequence.
   */
  atLeast?: number | bigint | null
  /**
   * Events per page before the page runs to the end of its batch;
   * 1 to 256, absent: 256.
   */
  limit?: number | bigint | null
}

/** The branch's own events in `(after, through]`, ending on a batch boundary. */
export type HistoryPage = {
  through: number | bigint
  events: import('./plugin.js').BranchEvent[]
}

/** A call by id to a data face of a Session, or of one of its lines. */
export type CallRequest = {
  sessionId: string
  /** The line whose faces this call reaches; absent: the Session's own. */
  lineId?: string | null
  service: string
  method: string
  /** The method's arguments, in order. */
  args?: import('./plugin.js').BridgeJsonValue[]
}

/**
 * The `sessions` process face: Agents' operations by id, served by name to
 * the process plugins of every language. The face itself never reloads; each
 * call reads the Agents generation that holds the Session now.
 */
export interface Sessions {
  /**
   * Creates a non-interactive Session whose policy is the request capped
   * by the starter branch's current policy, or by the host's Session
   * defaults without a starter.
   */
  launch(request: LaunchRequest): Promise<SessionsReply<LaunchReply>>
  /**
   * Answers whether Session `id` still exists: a closed Session with rows
   * left exists, a deleted one does not.
   */
  exists(request: SessionRequest): Promise<SessionsReply<ExistsReply>>
  /** Deletes Session `id` and its rows; refused while it is in use. */
  delete(request: SessionRequest): Promise<SessionsReply<Empty2>>
  /** The current host bound on a new Session's policy. */
  permissionDefaults(request: Empty2): Promise<SessionsReply<import('./plugin.js').PermissionPolicy>>
  /** The line the Session's conversation is on. */
  defaultBranchId(request: SessionRequest): Promise<SessionsReply<DefaultBranchReply>>
  /** Pages the branch's own events through a fixed sequence. */
  history(request: HistoryRequest): Promise<SessionsReply<HistoryPage>>
  /**
   * Calls one of a Session's data faces, or one of its lines', by id. A
   * routed call from a runtime row is admitted only while that row lives
   * (S2 §6.2).
   */
  call(request: CallRequest): Promise<SessionsReply<import('./plugin.js').BridgeJsonValue>>
}

/**
 * The `agentDescriptions` reply: each description text the assembly
 * configured, absent for the built-in one.
 */
export type AgentDescriptionsReply = {
  leader?: string | null
  member?: string | null
}

export type DestinationRequest = {
  memberSessionId: string
}

/** The active delegation destination and its immutable approval capability flags. */
export type ApprovalDestination = {
  branchId: string
  delegationId: string
  agentId: string
  interactive: boolean
  approvalTools: boolean
}

/**
 * Per-Session collaboration: operations this Session starts and the
 * collaboration facts of its Timeline.
 */
export interface CollaborationSession {
  /**
   * The two `agent` descriptions the assembly configured, each in place of
   * its built-in text; absent means the built-in one.
   */
  agentDescriptions(): Promise<AgentDescriptionsReply>
  /**
   * The active delegation destination and its immutable approval capability
   * flags: the branch an approval for `memberSessionId` is written to. No
   * destination while no delegation is requested or while it closes.
   */
  approvalDestination(request: DestinationRequest): Promise<ApprovalDestination | null>
}

/**
 * One notification: the connection and call it belongs to, its name and its
 * parameters.
 */
export type NotifyRequest = {
  connectionId: string
  callId: string
  method: string
  params?: import('./plugin.js').BridgeJsonObject
}

/** What `callChannel` fails with: the contract's `{code, message}`. */
export type CallChannelError =
  | { code: "undeclared"; message: string }
  | { code: "gone"; message: string }
  | { code: "too_large"; message: string }

/** The connection to wait for. */
export type ClosedRequest = {
  connectionId: string
}

/**
 * The process `callChannel` face (methods contract A.2): the notification
 * a row sends to a connection that called one of its namespaces, and the
 * wait for that connection to close. The index it serves owns the write
 * ports and call records; the serving generation owns the declared names.
 */
export interface CallChannel {
  /**
   * Writes one notification for the calling row's call, after that call's
   * reply.
   * @throws {CallChannelErrorThrown}
   */
  notify(request: NotifyRequest): Promise<void>
  /** Resolves once the calling row's connection closes. */
  closed(request: ClosedRequest): Promise<void>
}

/**
 * A shutdown request: `force` skips the graceful settlement and does not
 * roll back accepted work.
 */
export type ShutdownRequest = {
  force?: boolean
}

/** What a shutdown request settles with: whether cleanup succeeded. */
export type ShutdownReply = {
  success: boolean
}

/**
 * Why a shutdown request was refused: `conflict` when one is already under
 * way.
 */
export type ShutdownError = { code: "conflict"; message: string }

/** The first listener fault of one process, settled with shutdown. */
export type ProcessFault = {
  code: string
  message: string
}

/**
 * The process's admission and lifecycle: the publication gate, shutdown
 * intent and its completion, listener faults, and the holds accepted work
 * keeps until it settles.
 */
export interface ProcessActivity {
  /**
   * Resolves once the host has opened after every required process row
   * became Active. Resolves false when startup fails or shutdown begins
   * before that observation. A row reload does not reset it.
   * Calls after shutdown begins return false, even after an earlier true.
   */
  activated(): Promise<boolean>
  /**
   * Resolves when closing begins; a call made after it begins resolves at
   * once.
   */
  closing(): Promise<void>
  /**
   * Admits process-owned work unless closing has begun. Release the id
   * after settlement. A lost owner leaves admission busy until process
   * shutdown; an unload or crash is not evidence that its accepted work
   * settled.
   */
  hold(): Promise<number | bigint | null>
  /** Releases a settled operation's hold. Already released holds return false. */
  release(id: number | bigint): Promise<boolean>
  /** The accepted work this process still holds. */
  holds(): Promise<number | bigint>
  /**
   * Requests shutdown and resolves once the host has settled it. A second
   * request is `conflict`; the first reply reports whether cleanup
   * succeeded.
   * @throws {ShutdownErrorThrown}
   */
  shutdown(request: ShutdownRequest): Promise<ShutdownReply>
  /**
   * A listener exit is a process failure; the first one is kept and
   * settles with shutdown.
   */
  fault(fault: ProcessFault): Promise<void>
}

/**
 * The switches the host applies at process start: the `execution` settings
 * document, and the `read` reply of `executionSettings`.
 */
export type Switches = {
  sandbox: boolean
  network: boolean
}

/** What `executionSettings` fails with: `{code, message}`. */
export type ExecutionSettingsError = { code: "failed"; message: string }

/**
 * The owner of the `execution` source: the switches on the wire and through
 * the port are the same read.
 */
export interface ExecutionSettingsOwner {
  /**
   * The switches in force now; a read that cannot produce the document
   * fails process preparation rather than running unsandboxed.
   * @throws {ExecutionSettingsErrorThrown}
   */
  read(cancelled: () => void | Promise<void>): Promise<Switches>
}

export type McpSourceState =
  | { state: "disabled" }
  | { state: "connecting" }
  | { state: "ready"; version: string }
  | { state: "failed"; message: string }
  | /** The transport is gone but the last tools stay published and callable. The reason is kept until a connection succeeds. */ { state: "disconnected"; message: string }
  | /** The server needs the user to sign in; clears by itself once the server's credential changes. */ { state: "authRequired"; expired: boolean }

export type McpSessionState = {
  servers: Record<string, McpSourceState>
  catalogError?: string | null
  closed: boolean
}

/**
 * The mount read's reply (MCP Apps §4.1). `text` and `blob` are exclusive;
 * `app` is the document's own `_meta.ui`, which the host applies.
 */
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

/**
 * A view's tool result (MCP Apps §4.2), `_meta` included. It is the reply to
 * the client that asked; the Timeline's `ToolResult` is never built from it.
 */
export type McpAppCallResult = {
  content: ToolContent
  structuredContent?: import('./plugin.js').BridgeJsonObject | null
  isError?: boolean | null
  meta?: import('./plugin.js').BridgeJsonObject | null
}

/** Management view, without credentials, transport handles or registry access. */
export interface McpSession {
  /**
   * This Session's entries and their states: what the `mcpSession`
   * face's `state` reads.
   */
  state(): Promise<McpSessionState>
  /**
   * Requests rediscovery, including external file edits and failed connections.
   * Completion is reflected in state and B's ToolSourcesView, not this return.
   * @throws {McpErrorThrown}
   */
  refresh(): Promise<void>
  /**
   * The widget a published tool declares (MCP Apps D4): its entry, the
   * server's own tool name, the document that entry's connection serves,
   * and the tool definition a host applies to the view. What the
   * `mcpSession` face's `widget` answers; a dropped call cancels the
   * document read.
   * @throws {McpAppErrorThrown}
   */
  widget(published: string): Promise<McpWidgetResult>
  /**
   * One tool call on one entry of this Session, on that entry's own
   * connection (MCP Apps D5). It is the user's action on an enabled entry,
   * not an agent decision: no branch admits it and it writes no fact. What
   * the `mcpSession` face's `call` answers; a dropped call cancels the
   * server request.
   * @throws {McpAppErrorThrown}
   */
  call(server: string, tool: string, arguments: import('./plugin.js').BridgeJsonObject): Promise<McpAppCallResult>
}

export type CommandMatch = "exact" | "prefix"

export type CommandRuleDecision = "allow" | "deny"

/**
 * A user's rule for commands of process-starting tool calls; `command` is
 * compared word by word.
 */
export type CommandRule = {
  command: string
  match: CommandMatch
  decision: CommandRuleDecision
}

/**
 * The `permissionRules` value: the user's command rules as the Permission
 * decision and a session part read them.
 */
export type Rules = {
  rules: CommandRule[]
}

/** What `permissionRules` fails with: `{code, message}`. */
export type PermissionRulesError = { code: "failed"; message: string } | { code: "cancelled"; message: string }

/** Reads the user source on each call; nothing is cached. */
export interface SettingsRules {
  /**
   * The user's command rules in force now.
   * @throws {PermissionRulesErrorThrown}
   */
  rules(cancelled: () => void | Promise<void>): Promise<Rules>
}

export type WithLock = {
  name: string
}

/**
 * What one `withLock` change returns: the replacement text (`None` keeps the
 * file as it is) and the value the operation answers.
 */
export type WithLockChange = {
  text?: string | null
  value: import('./plugin.js').BridgeJsonValue
}

export type Read = {
  name: string
  offset: number | bigint
  length: number | bigint
}

export type ReadReply2 = {
  /** `None` when the file is absent. */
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

/** One entry of a [`PluginFiles::list`] result. */
export type PluginFileEntry = {
  /**
   * The entry's path relative to the authorized root, ready to pass to
   * another operation.
   */
  name: string
  /** What the entry is, without following links. */
  kind: EntryKind
}

/** Plugin-owned files under the configured root. */
export interface PluginFiles {
  /**
   * Runs `change` on the inner text of `name` under the file's key. A
   * missing file passes `None`; the returned text replaces the record, and
   * `None` keeps the file as it is. The answered value is the change's
   * `value`.
   * @throws {PluginFileErrorThrown}
   */
  withLock(request: WithLock, change: (arg0: string | null) => WithLockChange | null | Promise<WithLockChange | null>): Promise<import('./plugin.js').BridgeJsonValue>
  /**
   * One page of `name`: at most 64 KiB from `offset`. An absent file
   * answers `data: null`; `offset > size` is `invalid`.
   * @throws {PluginFileErrorThrown}
   */
  read(request: Read): Promise<ReadReply2>
  /**
   * The whole bytes of `name`, or `None` when it is absent. Over
   * [`MAX_WHOLE_FILE_BYTES`] fails with [`PluginFileError::InvalidData`].
   * @throws {PluginFileErrorThrown}
   */
  readBytes(request: NameRequest): Promise<Bytes | null>
  /**
   * Replaces `name` with `bytes`, at most [`MAX_WHOLE_FILE_BYTES`],
   * atomically under the file's key.
   * @throws {PluginFileErrorThrown}
   */
  replaceBytes(request: WriteRequestBytes): Promise<void>
  /**
   * Replaces `name` with the chunks `source` yields, one at a time, under
   * the file's key. No text envelope is involved.
   * @throws {PluginFileErrorThrown}
   */
  write(request: NameRequest, source: () => Bytes | null | Promise<Bytes | null>): Promise<void>
  /**
   * Makes `name` an existing directory beneath the root, creating every
   * missing parent, and answers its absolute path.
   * @throws {PluginFileErrorThrown}
   */
  createDirectory(request: NameRequest): Promise<string>
  /**
   * The entries directly under `prefix`, sorted by name and named relative
   * to the root. One level; a directory entry is listed, not entered. An
   * entry whose name is not UTF-8 is omitted, because these operations
   * address names as strings.
   * @throws {PluginFileErrorThrown}
   */
  list(request: ListRequest): Promise<PluginFileEntry[]>
  /**
   * Removes `name`: a file, or a directory and everything beneath it.
   * Waits for a writer's key until cancellation; an absent entry counts as
   * removed.
   * @throws {PluginFileErrorThrown}
   */
  remove(request: NameRequest): Promise<void>
}

/**
 * The `read` reply: the text in force, or none when the user set no
 * override for it.
 */
export type PromptText = {
  text?: string | null
}

/** What `promptSettings` fails with: `{code, message}`. */
export type PromptSettingsError = { code: "failed"; message: string }

export interface Storage {
  /**
   * The user's replacement of `dim/base`, when set.
   * @throws {PromptSettingsErrorThrown}
   */
  base(cancelled: () => void | Promise<void>): Promise<PromptText>
  /**
   * The user's replacement of the compaction summary prompt, when set.
   * @throws {PromptSettingsErrorThrown}
   */
  summary(cancelled: () => void | Promise<void>): Promise<PromptText>
  /**
   * The user's replacement of the Skills instructions, when set.
   * @throws {PromptSettingsErrorThrown}
   */
  skills(cancelled: () => void | Promise<void>): Promise<PromptText>
}

/**
 * The `prompt-suggestion` document. The Settings boundary applies the
 * defaults and the range before the part reads it, so both members are
 * present in every document either of them reads; a missing one is an error,
 * never an invented value.
 */
export type PromptSuggestionSettings = {
  enabled: boolean
  maxChars: number
}

/** What `promptSuggestionSettings` fails with: `{code, message}`. */
export type PromptSuggestionSettingsError = { code: "failed"; message: string }

/**
 * The owner of the `prompt-suggestion` source: the value on the wire and
 * through the port are the same read.
 */
export interface PromptSuggestionSettingsOwner {
  /**
   * The feature's switch and length limit in force now.
   * @throws {PromptSuggestionSettingsErrorThrown}
   */
  read(cancelled: () => void | Promise<void>): Promise<PromptSuggestionSettings>
}

/** A JSON Schema source an owner registers (§3.1). */
export type SourceDeclaration = {
  source: string
  userFile: string
  /** Present when the source also has project scope. */
  projectFile?: string | null
  /** JSON Schema (draft 2020-12) whose root is `type: object`. */
  schema: import('./plugin.js').BridgeJsonValue
  /** JSON Pointers to members reachable through `properties`. */
  userOnly?: string[]
}

/**
 * A registered source as its owner names it: the row that registered it and
 * the source name. An id of another row is `invalid` to `read` and `change`.
 */
export type SourceId = {
  instance: string
  source: string
}

/**
 * What `settings` fails with: `{code, message}` (§6). A refused change keeps
 * the fixed code `rejected` and carries the owner's own code in `reason`.
 */
export type SettingsFaceError =
  | { code: "unregistered" }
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

/**
 * `"user"` or `{"project": root}`. `root` is the project root number
 * Settings assigned in this process, never a durable identity.
 */
export type SettingsScope = "user" | { project: number | bigint }

/** `read` request: the owner's binding and the scope it reads. */
export type Read2 = {
  source: SourceId
  scope: SettingsScope
}

/** `change` request: the owner's binding and the scope it changes. */
export type Change = {
  source: SourceId
  scope: SettingsScope
}

/**
 * `read_user`, `replace_user` and `agent_read` requests: a source name, as a
 * client names it.
 */
export type ReadUser = {
  source: string
  scope: SettingsScope
}

export type SettingsSnapshot<D> = {
  revision: string
  document: D
}

/**
 * `replace_user` request: the whole document under the revision the client
 * held when it edited it.
 */
export type ReplaceUser = {
  source: string
  scope: SettingsScope
  expectedRevision: string
  document: import('./plugin.js').BridgeJsonValue
}

/**
 * The document an agent may read (§1.2): `write_only` names the pointers
 * whose member held a value and was hidden.
 */
export type AgentDocument = {
  document: import('./plugin.js').BridgeJsonValue
  writeOnly: string[]
}

/** `agent_set` request: one member to set, by JSON Pointer. */
export type AgentSet = {
  source: string
  scope: SettingsScope
  pointer: string
  value: import('./plugin.js').BridgeJsonValue
}

/** `declared_sources` request: one row, or every row when absent. */
export type DeclaredSources = {
  instance?: string | null
}

/**
 * One declared source as its registration row sees it: the id it reads and
 * changes by, the schema, the user-only pointers and whether any member is
 * hidden from agents.
 */
export type DeclaredSource = {
  id: SourceId
  schema: import('./plugin.js').BridgeJsonValue
  /** Whether the source also has project scope; never its file name. */
  project: boolean
  userOnly: string[]
  writeOnlyHint: boolean
}

/** `authorize_project` request: the working directory to admit. */
export type AuthorizeProject = {
  cwd: string
}

/** A project directory newly authorized for project sources. */
export type ProjectAuthorized = {
  root: number | bigint
  cwd: string
}

/**
 * The `settings` face over the owner's documents (§4.2). `SettingsEngine`
 * holds them; this type is the only way in, for this process and for every
 * other language. Only `register` uses the caller's identity, to withdraw
 * its sources when the calling row unloads; each source has one owner
 * (AGENTS.md rule 11).
 */
export interface Settings {
  /**
   * Registers a declared source until the calling row unloads, and answers
   * the id its owner reads and changes it by. A gone caller row is
   * refused; the row's `apply` fails.
   * @throws {SettingsFaceErrorThrown}
   */
  register(declaration: SourceDeclaration): Promise<SourceId>
  /**
   * The owner's document as it stands: no revision, because an owner
   * states changes, not versions.
   * @throws {SettingsFaceErrorThrown}
   */
  read(request: Read2): Promise<import('./plugin.js').BridgeJsonValue>
  /**
   * A client's draft read: the stored document and the revision it was
   * read at. A write is accepted only at the revision the client held.
   * @throws {SettingsFaceErrorThrown}
   */
  readUser(request: ReadUser): Promise<SettingsSnapshot<import('./plugin.js').BridgeJsonValue>>
  /**
   * A client's whole-document write at the revision it read; a stale
   * revision is `conflict`, and a client may change user-only members.
   * @throws {SettingsFaceErrorThrown}
   */
  replaceUser(request: ReplaceUser): Promise<SettingsSnapshot<import('./plugin.js').BridgeJsonValue>>
  /**
   * The document an agent may read: every `writeOnly` member is hidden and
   * its pointer listed.
   * @throws {SettingsFaceErrorThrown}
   */
  agentRead(request: ReadUser): Promise<AgentDocument>
  /**
   * Sets one member as an agent: user-only and `writeOnly` members are
   * refused, and the answer is the document as `agent_read` returns it.
   * @throws {SettingsFaceErrorThrown}
   */
  agentSet(request: AgentSet): Promise<AgentDocument>
  /**
   * The declared sources the row `instance` registered and still holds,
   * each with the id it reads and changes by. Without `instance`, every
   * declared source of this process.
   */
  declaredSources(request: DeclaredSources): Promise<DeclaredSource[]>
  /**
   * Admits `cwd` as a project root: opens the directory, records the root
   * number and announces the authorization once. The same `cwd` answers the
   * same number.
   * @throws {SettingsFaceErrorThrown}
   */
  authorizeProject(request: AuthorizeProject): Promise<number | bigint>
  /**
   * The authorized projects of this process generation, each with the number
   * its scopes carry. The table only grows; a reload rebuilds it from the
   * admissions.
   */
  authorizedProjects(): Promise<ProjectAuthorized[]>
}

export type WorkflowRoot = { project: string } | { package: string }

export type WorkflowReadRequest = {
  root: WorkflowRoot
  path: string
}

export type WorkflowFilesError =
  | { code: "invalid_path"; message: string }
  | { code: "closed"; message: string }
  | { code: "cancelled"; message: string }
  | { code: "locked"; message: string }
  | { code: "unsupported"; message: string }
  | { code: "unsynced"; message: string }
  | { code: "io"; message: string }
  | { code: "not_found"; message: string }
  | { code: "invalid_data"; message: string }

export type WorkflowDirectoryRequest = {
  root: WorkflowRoot
}

export type WorkflowFileEntry = {
  name: string
  kind: EntryKind
}

export type WorkflowReplaceRequest = {
  root: WorkflowRoot
  path: string
  bytes: Uint8Array
}

/** Generated access to authorized project definitions and the calling row's packages. */
export interface WorkflowFiles {
  /**
   * Reads raw bytes from one .yaml basename; no S10 envelope or text conversion.
   * @throws {WorkflowFilesErrorThrown}
   */
  read(request: WorkflowReadRequest): Promise<Uint8Array>
  /**
   * Lists the fixed definition directory; non-UTF-8 names fail without aliases.
   * @throws {WorkflowFilesErrorThrown}
   */
  list(request: WorkflowDirectoryRequest): Promise<WorkflowFileEntry[]>
  /**
   * Atomically replaces a project definition. Package selectors return invalid_path.
   * @throws {WorkflowFilesErrorThrown}
   */
  replace(request: WorkflowReplaceRequest): Promise<void>
  /**
   * Ensures only the project's .dimcode and .dimcode/workflows directories.
   * @throws {WorkflowFilesErrorThrown}
   */
  createDirectory(request: WorkflowDirectoryRequest): Promise<void>
}

/**
 * The `read` reply: the addresses as UTF-8 text, as every path that crosses
 * is ([service faces §1](../../../docs/design/service-faces.md#1-规则)).
 */
export type BoundAddresses = {
  unixPath?: string | null
  pipeName?: string | null
  websocketAddress?: string | null
}

/** What `listenAddresses.read` fails with: `{code, message}`. */
export type ListenAddressesError = { code: "invalid_path"; message: string }

/** Addresses actually bound by the transport plugin. */
export interface ListenAddresses {
  /**
   * The addresses this process bound, if any.
   * @throws {ListenAddressesErrorThrown}
   */
  read(): Promise<BoundAddresses>
}

/** The registered plugin ids, refused ones included. */
export type PluginsReply = {
  plugins: string[]
}

/** One plugin id, as the content operations name it. */
export type PluginRequest = {
  plugin: string
}

/** One plugin's refusal, if its last registration was refused. */
export type RefusalReply = {
  message?: string | null
}

export type Title = {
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
  title: Title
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

/**
 * The registered package as a data face carries it: the root is a UTF-8
 * host path ([service faces §1](../../../../docs/design/service-faces.md#1-规则)).
 */
export type PackageData =
  | { kind: "supported"; root: string; panels?: Panel[] }
  | { kind: "unsupported"; version: number | bigint }
  | { kind: "rejected"; message: string }

/**
 * Registers a plugin's UI content: the plugin id, its display name and the
 * package declaration. No package withdraws it.
 */
export type RegisterRequest = {
  plugin: string
  name: string
  package?: PackageData | null
}

/** What a content operation refuses with: `{code, message}`. */
export type UiExtensionsError =
  | { code: "invalid_params"; message: string }
  | { code: "resource_unavailable"; message: string }

export interface UiExtensions {
  /** The registered plugin ids. */
  plugins(): Promise<PluginsReply>
  /** The refusal of `request.plugin`'s last registration. */
  refusal(request: PluginRequest): Promise<RefusalReply>
  /** The content directory and its revision. */
  directory(): Promise<Directory>
  /**
   * Registers `request.plugin`'s declaration; a package that cannot be
   * registered withdraws the plugin's old generation and answers the
   * refusal.
   * @throws {UiExtensionsErrorThrown}
   */
  register(request: RegisterRequest): Promise<void>
  /** Withdraws `request.plugin`'s content. */
  withdraw(request: PluginRequest): Promise<void>
}

export type PublishFile = {
  /** Absolute host path inside an already authorized FileStorage root. */
  path: string
  mediaType: string
}

export type ResourceRef = {
  sessionId: string
  id: string
}

export type ResourceError = {
  code: string
  message: string
}

/** The id a stat or read names. */
export type ResourceRequest = {
  id: string
}

/** One resource's size and media type, read before paging. */
export type ResourceStat = {
  total: number | bigint
  mediaType: string
  /** Whether the owner serves it as a download (`Content-Disposition`). */
  attachment: boolean
}

/** One page request: the resource, where the page starts and its limit. */
export type ResourcePageRequest = {
  id: string
  offset?: number | bigint | null
  limit?: number | bigint | null
}

/**
 * One page of a UI resource: the reply both read methods share. `offset` is
 * where the page starts and `data` is `bytes` bytes of the resource from
 * there, base64 encoded, so the next page starts at `offset + bytes`. The
 * resource is immutable and `total` is fixed: a client is done when
 * `offset + bytes == total` and never needs an empty page to learn the end.
 * A page can be empty only when the caller asks for `offset == total`.
 */
export type Page2 = {
  offset: number | bigint
  bytes: number | bigint
  total: number | bigint
  mediaType: string
  data: string
}

export interface UiResources {
  /**
   * Publishes a finalized regular file at a canonical absolute host path
   * inside an already authorized FileStorage root; relative paths are invalid.
   * The calling part owns the reference until withdrawal or unload.
   * @throws {ResourceErrorThrown}
   */
  publishFile(request: PublishFile): Promise<ResourceRef>
  /**
   * Withdraws only a reference this calling part published; waits for reads to end.
   * @throws {ResourceErrorThrown}
   */
  withdraw(reference: ResourceRef): Promise<void>
  /**
   * One resource's size and media type. The value is fixed once published:
   * the resource is immutable and paging never pins a reader.
   * @throws {ResourceErrorThrown}
   */
  stat(request: ResourceRequest): Promise<ResourceStat>
  /**
   * One page of a published resource. A read pins no reader id: the page
   * names its offset, and the reply's `total` and `bytes` tell the caller
   * where to continue.
   * @throws {ResourceErrorThrown}
   */
  read(request: ResourcePageRequest): Promise<Page2>
}

/** What a method returning `Err(AccountError)` throws. */
export type AccountErrorThrown = RustError<"AccountError", string, AccountError>

/** What a method returning `Err(AgentError)` throws. */
export type AgentErrorThrown = RustError<"AgentError", "InvalidInput" | "Closed" | "UnknownBranch" | "InputBlocked" | "BranchEnded" | "BranchRefused" | "Storage" | "PublicationUnknown" | "Build" | "Cancelled" | "Reloading" | "AmbiguousSubmission" | "PartialSubmission" | "Fault" | "Framework" | "Multiple", undefined>

/** What a method returning `Err(ApprovalRespondError)` throws. */
export type ApprovalRespondErrorThrown = RustError<"ApprovalRespondError", "Unknown" | "Cancelled" | "Closed", undefined>

/** What a method returning `Err(CallChannelError)` throws. */
export type CallChannelErrorThrown = RustError<"CallChannelError", "undeclared" | "gone" | "too_large", CallChannelError>

/** What a method returning `Err(ContextUsageError)` throws. */
export type ContextUsageErrorThrown = RustError<"ContextUsageError", string, ContextUsageError>

/** What a method returning `Err(Error)` throws. */
export type ErrorThrown = RustError<"Error", string, undefined>

/** What a method returning `Err(ExecShellSettingsError)` throws. */
export type ExecShellSettingsErrorThrown = RustError<"ExecShellSettingsError", "invalid" | "conflict" | "unavailable" | "storage", ExecShellSettingsError>

/** What a method returning `Err(ExecutionSettingsError)` throws. */
export type ExecutionSettingsErrorThrown = RustError<"ExecutionSettingsError", "failed", ExecutionSettingsError>

/** What a method returning `Err(FileError)` throws. */
export type FileErrorThrown = RustError<"FileError", "invalid" | "missing_parent" | "too_large" | "rejected" | "io" | "unsynced" | "cancelled" | "closed", FileError>

/** What a method returning `Err(GuideEntryError)` throws. */
export type GuideEntryErrorThrown = RustError<"GuideEntryError", "invalid_entry" | "duplicate_marker" | "too_large", GuideEntryError>

/** What a method returning `Err(HostError)` throws. */
export type HostErrorThrown = RustError<"HostError", "Failed" | "Cancelled", undefined>

/** What a method returning `Err(HostPlatformError)` throws. */
export type HostPlatformErrorThrown = RustError<"HostPlatformError", "invalid" | "invalid_path" | "timed_out" | "output_limit" | "task_unknown" | "task_exists" | "task_running" | "task_ended" | "output_unavailable" | "cancelled" | "closed" | "io" | "isolation_config_invalid" | "isolation_unavailable" | "exec_shell_config_invalid" | "exec_shell_unavailable" | "exec_shell_cwd_unsupported" | "cwd_not_found" | "exec_shell_path_mapping_failed" | "failed", HostPlatformError>

/** What a method returning `Err(ListenAddressesError)` throws. */
export type ListenAddressesErrorThrown = RustError<"ListenAddressesError", "invalid_path", ListenAddressesError>

/** What a method returning `Err(McpAppError)` throws. */
export type McpAppErrorThrown = RustError<"McpAppError", "Absent" | "Unsupported" | "NotCallable" | "UnknownServer" | "Unavailable" | "Refused" | "Unknown", undefined>

/** What a method returning `Err(McpError)` throws. */
export type McpErrorThrown = RustError<"McpError", "Settings" | "InvalidId" | "UnknownServer" | "InvalidEntry" | "MoveConflict" | "MovePartial" | "CredentialsAreUserScoped" | "StaleSecretRecord" | "ImportConflict" | "ImportPartial" | "Disabled" | "Unavailable" | "Server" | "Auth" | "Closed" | "Cancelled" | "Worker", undefined>

/** What a method returning `Err(ModelPortError)` throws. */
export type ModelPortErrorThrown = RustError<"ModelPortError", "invalid_request" | "model_unavailable" | "cancelled" | "owner_closed" | "failed", ModelPortError>

/** What a method returning `Err(OutputPageError)` throws. */
export type OutputPageErrorThrown = RustError<"OutputPageError", "read" | "unknown" | "unavailable" | "closed" | "invalidLimit", OutputPageError>

/** What a method returning `Err(PermissionRulesError)` throws. */
export type PermissionRulesErrorThrown = RustError<"PermissionRulesError", "failed" | "cancelled", PermissionRulesError>

/** What a method returning `Err(PluginFileError)` throws. */
export type PluginFileErrorThrown = RustError<"PluginFileError", "Closed" | "Cancelled" | "InvalidPath" | "InvalidData" | "Rejected" | "Unsynced" | "Io", undefined>

/** What a method returning `Err(PromptSettingsError)` throws. */
export type PromptSettingsErrorThrown = RustError<"PromptSettingsError", "failed", PromptSettingsError>

/** What a method returning `Err(PromptSuggestionSettingsError)` throws. */
export type PromptSuggestionSettingsErrorThrown = RustError<"PromptSuggestionSettingsError", "failed", PromptSuggestionSettingsError>

/** What a method returning `Err(ReservedMethodsError)` throws. */
export type ReservedMethodsErrorThrown = RustError<"ReservedMethodsError", "reserved", ReservedMethodsError>

/** What a method returning `Err(ResourceError)` throws. */
export type ResourceErrorThrown = RustError<"ResourceError", string, ResourceError>

/** What a method returning `Err(RouteError)` throws. */
export type RouteErrorThrown = RustError<"RouteError", "noSession" | "sessionClosing" | "sessionReloading" | "sessionUnavailable" | "noLine" | "lineEnded" | "noService" | "notDataFace" | "methodNotRoutable" | "wrongScope" | "owner", RouteError>

/** What a method returning `Err(SessionFault)` throws. */
export type SessionFaultThrown = RustError<"SessionFault", "invalidInput" | "inputBlocked" | "closed" | "unknownBranch" | "branchEnded" | "branchRefused" | "storage" | "publicationUnknown" | "build" | "cancelled" | "reloading" | "ambiguousSubmission" | "partialSubmission" | "fault" | "framework" | "multiple", SessionFault>

/** What a method returning `Err(SessionInstanceError)` throws. */
export type SessionInstanceErrorThrown = RustError<"SessionInstanceError", "Create" | "NotReady" | "Cleanup", undefined>

/** What a method returning `Err(SessionsError)` throws. */
export type SessionsErrorThrown = RustError<"SessionsError", "rejected" | "no_session" | "session_closing" | "session_reloading" | "session_unavailable" | "no_line" | "no_service" | "not_data_face" | "method_not_routable" | "wrong_scope" | "routed" | "agent_unknown" | "session_closed" | "branch_missing" | "branch_ended" | "reloading" | "future_sequence" | "ambiguous" | "publication_unknown" | "failed", SessionsError>

/** What a method returning `Err(SettingsFaceError)` throws. */
export type SettingsFaceErrorThrown = RustError<"SettingsFaceError", "unregistered" | "invalid" | "unknown_source" | "invalid_scope" | "invalid_document" | "user_only" | "conflict" | "rejected" | "unsynced" | "storage" | "closed" | "cancelled", SettingsFaceError>

/** What a method returning `Err(ShellCommandError)` throws. */
export type ShellCommandErrorThrown = RustError<"ShellCommandError", string, ShellCommandError>

/** What a method returning `Err(ShutdownError)` throws. */
export type ShutdownErrorThrown = RustError<"ShutdownError", "conflict", ShutdownError>

/** What a method returning `Err(StoreFault)` throws. */
export type StoreFaultThrown = RustError<"StoreFault", "invalid" | "closed" | "cancelled" | "storage", StoreFault>

/** What a method returning `Err(SubmitCheckError)` throws. */
export type SubmitCheckErrorThrown = RustError<"SubmitCheckError", "blocked" | "interrupted", SubmitCheckError>

/** What a method returning `Err(TaskError)` throws. */
export type TaskErrorThrown = RustError<"TaskError", "read" | "unknown" | "closed" | "running", TaskError>

/** What a method returning `Err(ToolError)` throws. */
export type ToolErrorThrown = RustError<"ToolError", "invalid" | "unavailable" | "callback" | "cancelled" | "closed", ToolError>

/** What a method returning `Err(ToolchainSourceError)` throws. */
export type ToolchainSourceErrorThrown = RustError<"ToolchainSourceError", "failed", ToolchainSourceError>

/** What a method returning `Err(UiExtensionsError)` throws. */
export type UiExtensionsErrorThrown = RustError<"UiExtensionsError", "invalid_params" | "resource_unavailable", UiExtensionsError>

/** What a method returning `Err(WaitCallError)` throws. */
export type WaitCallErrorThrown = RustError<"WaitCallError", "AlreadyWaiting" | "Reloading", undefined>

/** What a method returning `Err(WaitError)` throws. */
export type WaitErrorThrown = RustError<"WaitError", "read" | "unknown" | "closed" | "timeout", WaitError>

/** What a method returning `Err(WorkflowFilesError)` throws. */
export type WorkflowFilesErrorThrown = RustError<"WorkflowFilesError", "invalid_path" | "closed" | "cancelled" | "locked" | "unsupported" | "unsynced" | "io" | "not_found" | "invalid_data", WorkflowFilesError>

/** What a method returning `Err(WorktreeAssociationError)` throws. */
export type WorktreeAssociationErrorThrown = RustError<"WorktreeAssociationError", "failed", WorktreeAssociationError>

/** The exported services by name: `ctx.use<Services['name']>('name')`. */
export interface Services {
  agentLoop: AgentLoop
  approval: Approval
  contextPreparation: ContextPreparation
  connection: Connection
  worktreeAssociations: WorktreeAssociations
  fsHost: FileStorage
  credentialVariablesHost: CredentialVariablesHost
  toolHost: ToolHost
  hostPlatform: HostPlatform
  execShellSettingsHost: ExecShellSettingsHost
  inputQueue: InputQueue
  submitChecks: SubmitChecks
  reservedMethods: ReservedMethods
  permission: Permission
  initialPromptConfiguration: InitialPromptConfiguration
  prompt: Prompt
  guideEntries: GuideEntries
  sessionLanguage: SessionLanguage
  providerService: ProviderService
  shellSession: ShellSession
  skillsConfig: SkillsConfig
  timelineTree: TimelineTree
  branchLine: BranchLine
  toolSourcesView: ToolSourcesView
  toolRegistry: ToolRegistry
  toolchainSourceHost: ToolchainSourceHost
  wait: Wait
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
  dimAccount: DimAccount
  sessionPermissions: SessionPermissions
  sessions: Sessions
  collaborationSession: CollaborationSession
  callChannel: CallChannel
  processActivity: ProcessActivity
  executionSettings: ExecutionSettingsOwner
  mcpSession: McpSession
  permissionRules: SettingsRules
  pluginFiles: PluginFiles
  promptSettings: Storage
  promptSuggestionSettings: PromptSuggestionSettingsOwner
  settings: Settings
  workflowFiles: WorkflowFiles
  listenAddresses: ListenAddresses
  uiExtensions: UiExtensions
  uiResources: UiResources
}

/** The data faces a line reaches. */
export type LineFaces = {
  agentLoop: AgentLoop
  approval: Approval
  backgroundExec: BackgroundExec
  branchLine: BranchLine
  contextPreparation: ContextPreparation
  dispatcher: Omit<Dispatcher, 'consume' | 'listen'>
  inputQueue: InputQueue
  permission: Omit<Permission, 'check'>
  prompt: Prompt
  shellSession: ShellSession
  timeline: Timeline
  timelineContext: TimelineContext
  wait: Omit<Wait, 'wait'>
}

/** The data faces a Session reaches. */
export type SessionFaces = {
  collaborationSession: CollaborationSession
  guideEntries: Omit<GuideEntries, 'observe' | 'register'>
  initialPromptConfiguration: InitialPromptConfiguration
  mcpSession: McpSession
  questions: Questions
  sessionLanguage: SessionLanguage
  sessionLoader: SessionLoader
  skillsConfig: SkillsConfig
  submitChecks: Omit<SubmitChecks, 'register'>
  timelineTree: Omit<TimelineTree, 'create'>
  toolHost: Omit<ToolHost, 'execute'>
  toolRegistry: Omit<ToolRegistry, 'adopt' | 'claim' | 'register' | 'observeSources' | 'resolveWrite' | 'run'>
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
}
