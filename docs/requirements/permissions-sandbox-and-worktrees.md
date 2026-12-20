# Permissions, Sandbox, Execution, and Worktrees

Product requirements for Session tool surfaces, tool modes, command allow/deny rules, multi-endpoint execution, OS process isolation UX, background task recovery/output access, direct user shell input, workspace/Git worktree boundaries, and CodeMode. Core architectural trade-offs (single-preset permission, opt-in user-only sandbox, fixed file-access facts, per-session grants, command output ownership) live in [permission, sandbox, and access decisions](../decisions/permission-sandbox-and-access.md).

## 1. Tool Surface, Tool Modes, Command Rules, and Approval

### 1.1 Session-Kind Tool Surface
A Session's eligible tool surface is fixed at creation from two immutable attributes (**role**: `leader` vs delegated `member`; **interactivity**: `interactive` vs `non-interactive`) and copied on restore/fork so prompt cache prefixes remain stable:
- **Interactive leader:** full product tool set (goals, loops/schedules, external events, user questions, member-approval tools).
- **Delegated member:** omits leader-only or unanswerable tools (goal mutations, scheduling/loops, external event subscriptions, user questions, member-approval tools); goals remain inspectable read-only.
- **Non-interactive leader:** omits live-human tools (user questions, interactive loops/schedules, member-approval tools—member approval asks auto-deny with explanation), retaining goals and external events for unattended completion.
- Per-Session and member-profile tool lists can only **narrow** the eligible surface, never re-add excluded tools.

### 1.2 Agent Tool Modes
Three mutually exclusive operator-selected modes govern how the agent acts without loading/unloading plugins:
- **`normal` (default):** declares all eligible work tools except `codemode` and persistent-shell `execute`.
- **`codemode`:** top-level declares only `codemode` and `skill`; bounded programs discover and call all other eligible tools except `codemode` and persistent-shell `execute`.
- **`shell`:** declares persistent branch-scoped `execute` plus minimal dialogue/context tools (`ask_user`, `goal_update`, `recall`), excluding all other tools.

Admission strictly separates top-level visible tools from delegated-only (CodeMode) tools; calls from the wrong origin fail as unknown before side effects. Only operators may switch modes (remembered locally per client; shared by all branches of a Session; applies on the next prepared request; copied on fork and initial member creation). If a chosen mode's entry tool is unavailable or unsupported by the client, the preference is kept while the Session transparently runs `normal` and displays the effective fallback explicitly. Background tasks stay controllable across mode switches.

### 1.3 Unified Admission Order and Command Rules
Command execution presets: `read-only` denies; `workspace-write` asks; `full-access` allows (subject to deny rules and sandbox if enabled). Admission evaluates strictly in order:
1. Tool disallow list → **Deny**.
2. Live user command rules (for process tools; unreadable/invalid rules fail closed to **Deny**): any matching `deny` rule → **Deny** under every preset including `full-access`.
3. Fixed canonical file-access facts (for file tools) → **Deny** / **Ask** / continue.
4. Tool allow list → **Allow** (never bypasses step 3).
5. Session preset risk rules → **Allow** / **Ask** / **Deny**.
6. If step 5 answered `Ask` and an `allow` command rule matches a simple command → **Allow** (never lifting `read-only`, policy `Deny`, or file-scope checks).

Approval-time rechecks re-evaluate live policy and command rules before execution so newly added denies abort pending approvals.

- **Command rules:** one user-owned host-wide list stored outside history (local management only; never readable/writable by remote devices or models, never listed in prompts—only the matched rule appears in denial text). Matches whitespace-split words (`exact` or whole-word `prefix`, `*` literal, no shell AST or globs). Separator characters (`;`, `&`, `|`, backtick, `(`, `)`, `<`, `>`, `$`, newlines) split segments: **`allow` matches only simple commands with zero separators**, while **`deny` checks every segment** and always beats `allow`.
- **Approval actions:** runtime approval is strictly binary (`Allow once` / `Deny`). Denials may carry an optional bounded (2 KiB) user reason persisted on the approval response record and returned to the model in the denied tool result (absent/empty omitted; ignored on allow; oversized reasons rejected). Clients offer "Always allow" only for simple commands (saving an editable exact/prefix rule via CAS before answering allow) and "Allow for this session" for files (saving a per-session canonical grant before answering allow).

## 2. Execution Environments, OS Sandbox, Background Tasks, and User Shell

### 2.1 Multi-Endpoint Execution Model and Environment Awareness
- **Kernel vs peer endpoints:** the kernel owns Sessions, history, models, permissions, approvals, and context; all file, process, PTY, and machine operations run on cryptographically enrolled user-configured endpoints (devices, servers, disposable sandboxes) with explicit targeting (`<endpoint>:<absolute-path>`, no implicit defaults or silent fallbacks). Cross-endpoint transfer requires independent source-read and destination-write authorization. Approvals bind to verified endpoint identity, generation, and scope. Disconnect/revocation after dispatch records an **unknown** outcome without auto-retrying or fabricating cancellation.
- **Environment awareness:** passive state snapshots (attached client channels/claimed labels, effective sandbox/network settings—never secrets or revisions) enter context at branch open and only when changed, without waking idle branches. A read-only `settings` tool lets the model inspect non-secret settings under normal admission.
- **Session target selection:** each Session keeps its own allowed execution targets and optional default; attaching or detaching a target changes that Session only, while host-level environment management remains separate. Disconnecting a host-managed sandbox terminates that sandbox and is not equivalent to detaching a Session; detaching a Session-owned disposable sandbox also releases that sandbox. An unavailable target is reported as unavailable, never silently replaced by the local endpoint. Approval and availability presentation names the target that will actually perform the operation.
- **Paired remote execution:** pairing is a prerequisite for remote execution, and the remote host must explicitly expose execution before it can be used. Execution is one-way unless the other direction is separately paired and exposed. Alias or target conflicts, failed handshakes, revoked exposure, disconnects, and unavailable peers fail closed; a connection mounts only the remote capabilities admitted for that pairing.
- **Owned transfer and remote output:** while a remote request is prepared, files owned by the Session and referenced in the request's retained history—including attachments from earlier turns—may be staged automatically to the selected target as read-only copies. Remote operations never implicitly upload unrelated workspace paths or files outside Session ownership. Output and background work identify their execution target, and clients distinguish an offline target from a staging failure.
- **Disposable target ownership:** a provisioned disposable target is not owned by a Session until Session creation or attachment commits. Failed, cancelled, timed-out, or closed provisioning releases the temporary target, and clients distinguish provisioning from ready, unavailable, and failed states.

### 2.2 OS Sandbox User Experience and Platform Boundaries
- Configured in `/settings` as **Process isolation** (`Off` default, `Sandboxed · No network`, or `Sandboxed · Network allowed`) and mentioned in `/permissions` as a link to `/settings` (kept outside permission preset controls per [permission decisions](../decisions/permission-sandbox-and-access.md#2-single-admission-authority-and-single-preset-permission-model)). Applies to new agent `exec`, background handoffs, and persistent shells (running processes keep their startup boundary); never wraps user `!`/`!!` commands, daemon, MCP servers, hooks, or trusted plugins. Host internal helpers (e.g., local OCR) always confine independently where supported.
- **Platform behavior:**
  - *macOS:* deny-by-default sandbox profile with read-only OS roots, active Command Line Tools, and file-by-file global Git config/ignore/attributes (excluding credentials and `~/.ssh`), safe filtered env, and optional IP/DNS network access.
  - *Linux:* `bubblewrap` from host `PATH` with private mount/user/PID/IPC/UTS namespaces, private `/proc`, dropped capabilities, read-only system roots (home and `/tmp` unmounted by default), and optional network namespace sharing; fails closed if absent.
  - *Windows:* no OS sandbox backend; enabling sandbox fails closed immediately.
- On macOS/Linux, execution tool descriptions and sandbox denial hints identify `$TMPDIR` as writable alongside the workspace and point to the user-controlled Process isolation settings.

### 2.3 Background Handoff, Recovery, Task List, and Output Access
- **Unified ownership and recovery:** foreground `exec` and persistent-shell `execute` handoffs share background ownership and stop controls (delegated member commands stay foreground so member interrupts cancel them). Turning off a turn never kills background tasks; explicit `&` is refused in agent `exec`. On restart/reload, nothing re-executes: unfinished tasks settle once as failed/unknown, completed tasks missing wake notices deliver the notice once, cancelled tasks emit no wake, and forked tasks are never adopted or re-notified.
- **Task list (`/tasks`) and composer chips:** rebuilt purely from branch histories across the Session, keeping all unfinished rows plus the 50 most recent finished commands/delegations in stable dispatch order, plus workflow runs. Only authoritative terminal facts mark rows finished. Stop-all (`Ctrl+X`) snapshots unfinished commands and delivered member Sessions (disabled while branch history loads/fails) without interrupting the leader or closing Sessions, and discloses its limits explicitly.
- **Task-scoped output access:** clients address outputs solely by `(Session, branch, task)` (never arbitrary paths). Running tasks expose a throttled, bounded sanitized live tail (last 2,000 lines within 50 KiB); active, finished, and crash-recovered tasks expose cursor-paged UTF-8-safe sanitized reads (1–4 MiB chunks, 64 MiB capture cap) distinguishing unknown tasks from missing files.

### 2.4 Direct User Shell Input (`!` / `!!`)
- `!command` streams live output and appends one bounded sanitized record (last 2,000 lines / 50 KiB) for the next model turn without starting one; `!!command` returns output privately to the caller only.
- User-initiated: outside Permission/Approval and OS sandbox; runs as the daemon service user in the Session's `cwd` with null stdin, no timeout, 64 KiB command cap, at most one active shell run per Session (idempotent per client run ID), and best-effort throttled progress. Callable by any client with Session access (including paired remote devices). Unlike agent `exec`, `&` detached children survive shell exit untracked. Survives client disconnect and pins the Session against idle unload; first `Ctrl+C` stops the shell run before a second interrupts a model turn.

## 3. Workspace and Git Worktree Trust Boundaries

### 3.1 Same-Repo External Worktree Access
- Accessing a path outside the original workspace probes only that target directory on demand to check whether it is a valid worktree of the **same Git repository** (verified via canonical shared Git common dir and bidirectional worktree linkage—never remote URL, repo name, clones, bare repos, or submodules).
- **Subtree mapping & symlink hardening:** a repo-root workspace expands to the target worktree root; a subdirectory workspace expands **only** to the matching relative subtree (siblings still require approval). Any symlink redirection along the mapped root disqualifies expansion.
- Confirmed roots follow the calling branch's live permission policy, never alter `cwd`/grants/project-config enablement (project MCP/hooks in worktrees remain disabled), never mount the shared Git common dir in sandboxes, fail closed to manual approval on Git errors, re-check host directory identity on cache reuse, clear on close/reload, and never inherit on fork. Persisted usage associations never authorize automatic deletion.

### 3.2 Managed Worktree Lifecycle
- **Root and creation:** managed worktrees live exclusively under `<product-home>/worktrees/<task-id>/<repo-name>` (6-char base32 task ID, default branch `dim/<task-id>`, explicit branch strictly create-new), created atomically with a Session from a non-bare Git workspace while recording canonical **source workspace** and applying any relative subdirectory offset. Post-checkout failures roll back safely without deleting foreign content.
- **Host-only management (local users only; never agent tools or remote devices):**
  - *Listing:* joins live Git status with stored records and associations strictly under the managed root (external worktrees never appear).
  - *Removal & dirty protection:* refuses removal if any Session still holds an association or `cwd` under the root, if replaced by a symlink, or if uncommitted/untracked changes exist. `--force` overrides **only** the dirty check (never active Session associations/`cwd`). Preserves the Git branch when removing the checkout. Unregistered managed-root directories must be clean and free of `.git` entries (Windows requires `--force` for unregistered directories).
  - *Concurrency & pruning:* overlapping creates/deletes serialize by path ancestry; removals survive caller disconnect. Pruning targets only unassociated managed records matching age/keep filters using preview-then-confirm scoped strictly to previewed task IDs with pre-delete re-verification.

## 4. CodeMode Execution Model and Safety Boundaries
- **One-shot bounded orchestration:** each call runs a fresh async JavaScript context (zero host filesystem, network, process, env, timer, or module access) exposing only tool search, list, schema, and call over the request's pinned delegated tool set (`codemode` and `execute` excluded). Only the outer return value enters model context; confirmed child effects propagate in sequence order for compaction digests. Handed-off async child work (background commands, loops, branches, delegations) survives program completion.
- **Hard host limits:** 256 KiB source, 600 s wall-clock runtime, 4,096 child calls (16 concurrent), 1,024 MiB memory, 2 concurrent programs/daemon, 4 MiB child result, 16 MiB outer return. Count UTF-8 bytes of the serialized outer JSON before rebuilding images. An exact fit succeeds. Any excess rejects the whole return.
- **Image passthrough:** returning a child result or its content preserves images only when every field and value of the image block matches one delivered in successful tool content during this program. Failed or oversized child results confer no access. Unmatched blocks remain JSON text. Normal model routing applies, including a reference when available or an omission notice for non-vision models.
- **Two-tier independent authorization:** approving `codemode` (`session` risk) **never** authorizes child calls—every child call is recorded as a parented call, evaluated by Hooks, and independently gated by its own risk, preset, command rules, file facts, and single-call approval.
- **Parent gate & crash safety:** on exit, error, timeout, or cancel, the parent halts new child admission, cancels running children/approvals/questions, and waits up to 5 s for committed children to settle while preserving confirmed child effects and warning that side effects may have occurred. No child call is ever replayed on restart/reload. Requires clients capable of displaying and answering parented child calls (older clients fall back to `normal` mode).
- **Progressive discovery:** CodeMode discovers the currently eligible tools at runtime rather than relying on a permanent model-side snapshot. Listing is the authoritative discovery view for the request, while search is only a narrowing aid and may omit a tool whose names or descriptions do not match the query. Schema inspection is the authoritative way to learn a tool's current input requirements; unknown tools cannot be assumed callable.
- **Discovery invalidation and recovery:** when the eligible tool set changes, earlier discovery results are stale and the model must rediscover before using the affected tool. Invalid arguments or input validation failures direct the model to inspect the current schema before retrying; clients and models must not turn an old schema into repeated blind attempts.

## 5. Non-Goals
- No project-scoped command rules, glob/regex/AST command matching, or per-command `ask` rules; no adopting external `git worktree add` directories into managed lifecycle or auto-pruning timers; no persistent cross-turn CodeMode REPL or recursive CodeMode; no silent mode/sandbox fallback.
