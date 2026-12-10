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

## 3. Opt-In, User-Only, Fail-Closed Sandbox

- **Question:** Should OS sandboxing be on by default with model-selectable escape hatches, or opt-in user configuration?
- **Decision:**
  - Sandbox isolation and its nested network switch are **user-scoped settings, both off by default** (network toggle applies only while the sandbox is on), stored under standard CAS-versioned user settings with **no project-scoped file**.
  - When off, commands and persistent shells run directly on the host with the user's environment and network. When on, they run confined to the workspace, platform system roots, session-owned artifacts, and session grants; if enabled on a platform without a sandbox backend or when settings cannot be read, process preparation **fails closed** rather than silently running unsandboxed.
  - **Models cannot choose boundaries:** execution tools accept no `sandbox`, `paths`, or `network` arguments (such arguments are rejected as invalid requests). `full-access` means "no tool prompts" only and never disables or widens the sandbox. Legacy node isolation policy files are ignored without migration (emitting a startup diagnostic if present).
  - *(Trust-boundary qualification: because execution switches are persisted user configuration, a model authorized to write the user's settings store—under `full-access` or an approved out-of-workspace write—can modify them for subsequent process starts, equivalent to the user changing settings directly. Users requiring a boundary must not approve writes to the settings store.)*
- **Rejected alternatives:**
  - Default-on network-off sandbox requiring a manual node policy file to escape (unusable out of the box for everyday local development).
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
  - **Per-session grants:** Stored per Session outside the Timeline by canonical path with kind (`file` exact match, `dir` component-prefix match) and mode (`read` or `write`, where `write` implies `read`, upgrading never downgrading). Grants survive restore, delete atomically with the Session, and are **never inherited by forked or delegated member Sessions**. Permission consults grants only at the `Ask` step (never overriding `Deny`). Approval remains strictly binary (clients persist the grant before answering allow, falling back to allow-once on failure). Any client authorized on Session methods may write grants; models (including leader agents answering member approvals) can never write grants. Sandboxed processes mount write grants writable and read grants read-only at process start.
  - **Command output ownership:** Tracked separately from attachments (outputs lack attachment IDs, grow while running, and delete as directories), feeding the same `session-owned` fact. Producers must register every output path under their own root before returning it to the model (registration failure fails the call; canonical exact-path matching fails closed). Forking snapshots current ownership records (live post-fork growth is accepted without file copying). Deleting a Session deletes its own and inherited parent output directories only when no other Session in the same database still owns a path under them, syncing directory deletion before committing record removal so crashes leave no orphaned directories. Owned outputs outside already-writable roots mount read-only per file at sandboxed process start.
- **Rejected alternatives:**
  - Unrestricted file reads outside facts under `read-only`/`workspace-write`, prompted writes to system roots or session artifacts under `workspace-write`, or letting tool allowlists override path facts.
  - Cross-session/user-wide grants, glob/pattern path rules, inheriting grants on fork/delegation, model-writable grants, embedding grant flags in Approval, or storing grants in Timeline history.
  - Unconditionally deleting a Session's output directory on delete (broke forked Sessions), merging attachments and outputs into one polymorphic table, or backfilling pre-upgrade outputs.

## 5. Web Fetch Transport and Pre-Request Address Policy

- **Question:** Should built-in web fetching maintain a custom socket/TLS/CONNECT transport solely to enforce private-address blocking on every dial attempt, or delegate HTTP/TLS transport to a standard request library?
- **Decision:**
  - Web fetch uses a standard HTTP request library (redirects handled explicitly per hop by the tool, bounded response size and timeouts, explicit proxy resolution precedence).
  - When private-address blocking is enabled, hostname resolution and blocked-range checks execute **before** issuing the request (pinning an allowed address when no proxy is used; skipped when disabled). This is explicitly a pre-request policy check, not a connection-layer firewall guarantee.
- **Rejected alternatives:**
  - Maintaining a custom hand-written TCP/TLS/CONNECT stack for two web tools after private-address blocking became optional.
