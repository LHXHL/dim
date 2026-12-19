# Permission, Sandbox, File Access, and Grants

Status: **Accepted** (see [decision ledger](README.md) — consolidates Decisions 003, 009–014, 017–018, and 024). High-level product and security decisions governing tool admission, OS process isolation, file-access boundaries, per-session grants, command output ownership, and web-fetch address policy.

## 1. Approval Governs Agent Decisions Only

- **Question:** Should configuration-driven execution (project MCP servers, hooks, workflows, plugin packages) require host-local approval grants and configuration fingerprints like model tool calls do?
- **Decision:**
  - Approval and Permission govern **only actions decided by the agent** (model tool calls, including calls to MCP tools).
  - Configuration-driven execution runs whenever enabled with no host-local approval flow, grant records, or configuration fingerprints.
  - Entries sourced from project/workspace files start disabled by default and cannot enable themselves; user-local configuration keyed by workspace and entry ID is the sole enablement authority.
  - *(Accepted trade-off: once a user enables a project entry, later edits to that entry's command or arguments in project files take effect without re-prompting. Enabling expresses trust in that project's configuration for the entry; OS isolation is handled separately.)*
- **Rejected alternatives:**
  - Replicating host-local grant records and configuration fingerprints across MCP, hooks, workflows, and plugins (mixed agent admission with configuration enablement without actually sandboxing executables or runtimes).

## 2. Single Admission Authority and Single-Preset Permission Model

- **Question:** How should tool admission divide authority between Permission and the host execution layer, and what controls should users configure for permissions?
- **Decision:**
  - **Permission decides; host execution enforces:** Permission is the sole authority deciding whether a tool call may run. The host execution layer enforces the environment it is given and never vetoes an already-admitted call through a second policy gate. Running processes keep the environment they started with.
  - **One permission control—the preset:** Permission is governed solely by three presets (`read-only`, `workspace-write`, `full-access`) plus tool allow/deny lists; presets jointly determine what runs and what prompts. Process isolation belongs under execution/sandbox settings rather than the permission menu.
  - **Authority caps:** Scheduled jobs and workflows bound child authority solely by preset and tool allow/deny lists (more restrictive preset wins, allowed tools intersect, disallowed tools union).
  - **Historical policy compatibility:** Independent file-access and tool-approval overrides (previously tried and reversed) are removed. To read older persisted policy records without rejecting or mutating history on read, the embedded policy record ignores unknown keys rather than failing strictly. *(Accepted trade-offs: typos inside the embedded policy record fall back to defaults while surrounding documents stay strict; existing sessions previously narrowed by a removed override now run under their preset.)*
- **Rejected alternatives:**
  - Keeping a second host-platform escalation veto backed by a separate node policy file (contradicted `full-access` and forced users to edit hidden files).
  - Splitting permission into three controls (independent file-access override, tool-approval override, and process isolation on one panel)—rejected because it produced unusable combinations (e.g., unrestricted file scope while still prompting on every call) and mixed execution ownership into permissions.

## 3. Default-On Write-Isolated Sandbox and Compact Sensitive-Read Denylist

- **Question:** Should OS sandboxing deny all reads outside system roots by default and require curated host read allowlists, or default on with write isolation and a compact sensitive-read denylist?
- **Decision:**
  - Sandbox isolation, its network switch, and explicit environment variable opt-in are **user-scoped settings** stored under standard CAS-versioned user settings with **no project-scoped file**. By default, **sandbox isolation is on and network access is open**; users can restrict network access to off or disable the sandbox entirely.
  - **Agent command and persistent shell environment:** Regardless of whether OS sandboxing is on or off, one-shot agent commands and persistent agent shells start with a default allowlist of OS/runtime essentials, credential-free toolchain paths, proxy variables without embedded URL credentials, and forced non-interactive terminal/pager settings, rather than inheriting the daemon's full environment. Additional host environment variables (or proxy variables whose values embed URL credentials) require explicit opt-in by name in user-scoped execution settings. *(User-initiated `!`/`!!` commands, hooks, and configured MCP servers remain outside this allowlist.)*
  - **Write isolation with compact sensitive-read denylist:** When OS sandboxing is on and an OS sandbox backend is available (macOS and Linux with bubblewrap), agent commands and persistent shells are confined to:
    - **Writable roots (strict allowlist):** the workspace and associated worktrees, session command output directories, per-command private `0700` temporary storage (`TMPDIR`), and explicitly granted local write paths.
    - **Readable roots (allow-by-default minus compact sensitive denylist):** host system roots and local developer toolchains are readable without curated host allowlists, while standard credential/state stores (Dim's product home, SSH/GPG/cloud/VCS/package credential stores, OS keychains, and browser profiles) are blocked by default (failing explicitly on access) unless a specific child path is explicitly granted or is an exempted workspace/output/runtime subtree.
  - **Unavailable backends and unreadable settings:** If execution settings cannot be read or parsed, process preparation **fails closed**. On hosts without an OS sandbox backend (Windows or Linux without bubblewrap), default execution degrades visibly—reporting OS isolation unavailable while retaining the filtered environment and permission admission—so local usage is not blocked out of the box; explicit strict isolation fails closed when no backend exists.
  - **Private temporary storage:** Each sandboxed agent command or persistent shell on Linux and macOS receives an empty, writable `0700` directory under the host temporary directory. `TMPDIR` points to it inside the sandbox. Linux mounts a private temporary filesystem over `/tmp` to prevent communication through the host shared temporary directory. Creation failure prevents launch. The process tree owns the directory across background handoff and all commands in a persistent shell. Failed launch or tree teardown triggers immediate best-effort cleanup, which can finish asynchronously. There is no separate quota, so a command can exhaust host disk space. This grants file tools no additional access. Independently confined host helpers keep their strict allowlist read/write directories.
  - **Granting and re-execution are strictly separate:** Because default-open network access and granted writable directories can produce irreversible side effects before a command exits, a local sandboxed command **never auto-reruns** after process start. Failed sandboxed runs return their output with a sandbox boundary hint; widening path access and running a subsequent command are always independent actions.
  - **Models cannot choose boundaries silently:** Execution tools accept no `sandbox`, `paths`, `network`, or `env` arguments (such arguments are rejected as invalid requests). `full-access` skips preset tool prompts only and never disables or widens the OS sandbox, environment allowlist, or direct-human grant widening boundary. Legacy node isolation policy files are ignored without migration (emitting a startup diagnostic if present).
  - *(Trust-boundary qualification: writes to Dim's product home—holding settings, credentials, and session stores—are hard-blocked for both file tools and local sandbox grants. With default-open network and default-open reads outside the compact sensitive denylist, secrets placed in arbitrary non-standard locations remain readable unless the user turns network off or runs untrusted workloads in an isolated execution environment such as a container or remote sandbox.)*
- **Rejected alternatives:**
  - Denying all `$HOME` reads by default with a static closed-vocabulary host read allowlist (unmaintainable across developer toolchains, confusing to configure, and read-only mounts of configs or agent sockets still expose credentials and signing authority).
  - Automatic post-failure command rerunning based on workspace-mutation heuristics (cannot detect external network or granted-directory side effects).
  - Model-supplied sandbox/path/network tool arguments, coupling `full-access` to disabling the sandbox, project-scoped sandbox settings, or failing open when settings are unreadable.

## 4. Fixed File-Access Facts, Session Grants, and Command Output Ownership

- **Question:** How should file tools evaluate path boundaries consistently, persist "for this session" approvals safely, and preserve command outputs across Session forks and deletions?
- **Decision:**
  - **Four fixed file-access facts** (queried statelessly at admission; lookup errors fail closed):
    1. **Workspace** (from Session configuration).
    2. **Platform system roots** (fixed OS-specific list shared identically with sandbox setup and active even when the sandbox is off; excludes per-process tool conveniences like developer tool directories or global git config).
    3. **Session-owned artifacts** (attachments and registered command outputs).
    4. **User session grants** (per-session persisted canonical-path grants).
  - **Unified file-tool access matrix:**
    - `read-only`: reads inside facts allowed; reads outside facts ask; all writes denied (write grants inert).
    - `workspace-write`: reads inside facts allowed; writes allowed only inside workspace and write grants; writes to system roots or session-owned artifacts **denied** (never asked); reads and writes outside facts ask.
    - `full-access`: file reads and writes allowed anywhere without prompt (process/network execution remains governed separately).
  - **Universal canonical resolution and rule order:** Every path-taking file tool canonicalizes working directory, home shortcuts, traversals, and symlinks before admission (symlink escapes do not match workspace; symlinked workspace roots match via longest-existing-prefix canonical comparison). Path-fact evaluation runs **before** tool allowlists so allowing a tool never bypasses a path boundary.
  - **Session and workspace path grants:** Path grants exist at two user-controlled scopes stored outside the Timeline by canonical path with kind (`file` exact match, `dir` component-prefix match) and mode (`read` or `write`, where `write` implies `read`, upgrading never downgrading):
    - *Session grants:* scoped to a single Session, survive restore, delete atomically with the Session, and are **never inherited by forked or delegated member Sessions**.
    - *Workspace grants:* persisted per canonical workspace root, inspectable and revocable across Sessions in the same workspace.
    - Writes inside Dim's product home are hard-blocked and can never be granted. Permission consults merged session and workspace grants only at the `Ask` step (never overriding `Deny`). Approval remains strictly binary (clients persist the grant before answering allow). Local sandboxed processes mount merged write grants writable and unmask merged read grants read-only at process start, and idle local persistent shells cleanly refresh on the next command after any grant change. Local grants are **never** forwarded to remote execution endpoints.
  - **Direct-human boundary for explicit resource grant requests:** Agents may submit a structured out-of-boundary path grant request, but widening access requires a **direct human approval channel**. Non-interactive Sessions, delegated member Sessions, and unattended runs refuse grant-widening requests immediately with an explicit reason; approval refuses delegated member answers; waiting requests remain pending across preset changes (including switching to `full-access`); late replies after cancellation never persist grants; and completion verifies that the exact requested path, kind, and mode are persisted before reporting success. Normal delegated member tool approvals remain governed by the leader Session's own permission mode and never write grants.
  - **Command output ownership:** Tracked separately from attachments (outputs lack attachment IDs, grow while running, and delete as directories), feeding the same `session-owned` fact. Producers must register every output path under their own root before returning it to the model (registration failure fails the call; canonical exact-path matching fails closed). Forking snapshots current ownership records (live post-fork growth is accepted without file copying). Deleting a Session deletes its own and inherited parent output directories only when no other Session in the same database still owns a path under them, syncing directory deletion before committing record removal so crashes leave no orphaned directories. Owned outputs outside already-writable roots mount read-only per file at sandboxed process start.
- **Rejected alternatives:**
  - Unrestricted file reads outside facts under `read-only`/`workspace-write`, prompted writes to system roots or session artifacts under `workspace-write`, or letting tool allowlists override path facts.
  - Glob/pattern path rules, inheriting session grants on fork/delegation, model-writable grants, delegated member answers widening sandbox grants, embedding grant flags in Approval, or storing grants in Timeline history.
  - Unconditionally deleting a Session's output directory on delete (broke forked Sessions), merging attachments and outputs into one polymorphic table, or backfilling pre-upgrade outputs.

## 5. Web Fetch Transport and Pre-Request Address Policy

- **Question:** Should built-in web fetching maintain a custom socket/TLS/CONNECT transport solely to enforce private-address blocking on every dial attempt, or delegate HTTP/TLS transport to a standard request library?
- **Decision:**
  - Web fetch uses a standard HTTP request library (redirects handled explicitly per hop by the tool, bounded response size and timeouts, explicit proxy resolution precedence).
  - When private-address blocking is enabled, hostname resolution and blocked-range checks execute **before** issuing the request (pinning an allowed address when no proxy is used; skipped when disabled). This is explicitly a pre-request policy check, not a connection-layer firewall guarantee.
- **Rejected alternatives:**
  - Maintaining a custom hand-written TCP/TLS/CONNECT stack for two web tools after private-address blocking became optional.
