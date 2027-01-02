# Harness Foundation, Extension Events, and Recovery

Status: **Accepted** (see [decision ledger](README.md) — consolidates Decisions 001 and 019–022). High-level decisions governing Dim's extensible event model, history recovery and compaction semantics, standalone runtime boundary, cross-process trust, and bounded Timeline reads.

## 1. Opaque Extension Events and Reserved Core Domains

- **Question:** How should an extensible coding-agent harness support extension domain events without locking extensions into a closed core schema, leaking arbitrary events into model context, or breaking history when an extension is later uninstalled?
- **Decision:**
  - Runtime facts, public capability events, and extension domain events share one envelope and persistence path. Core defines typed events only inside reserved core domains; unknown keys are stored and carried as opaque data.
  - The Timeline checks only envelope structure and rejects opaque writes into reserved core domains (protecting restore decodability). It keeps no runtime event-type registry and does not validate extension payloads—producers guarantee validity. Reserving a new core domain requires a formal decision so core never collides with extension keys.
  - Dispatcher subscriptions are pure key-prefix delivery filters; capability event declarations are descriptive contracts, never enforced at runtime. Event keys use stable namespaced names (ownership convention, not authentication), never generated or process-local IDs.
  - History keeps events whose writer is gone unchanged. Unknown payloads remain readable as data and are never executed; reading or importing history never installs code, grants permissions, or resumes external work. Legacy client protocols expose only allowlisted core events; dynamic protocols expose opaque events only after host visibility filtering.
  - Storage encoding, snapshot interpretation, and business semantics evolve on separate compatibility boundaries rather than one universal event version number.
- **Rejected alternatives:**
  - *Closed core event enum:* traps extension ownership inside core.
  - *Universal executable projection language into model context:* introduces a second context-input path and couples history to live plugin interpreters.
  - *Runtime event-type registry with write checks:* readers must handle unknown keys regardless, multiple legitimate writers may emit one event kind, live registration cannot prevent historical collisions, and it adds a second lifecycle/storage system without changing capability decisions.

## 2. Durable Compaction Facts vs Disposable Recovery Snapshots

- **Question:** How should history remain losslessly reconstructible across compaction and fast recovery without coupling history to live plugins or corrupting state when caches age out?
- **Decision:**
  - Historical interpretation requires only supported host semantics and complete referenced content, never live plugin execution. Persistent rules retire via explicit retirement facts rather than mutating history.
  - Compaction alters only the model-context view without deleting Timeline facts or altering other capabilities' replay inputs. Compaction facts durably record source prefix, inclusive cut, replacement summary, and retained baseline while preserving suffixes, subsequent rule changes, and branch ancestry boundaries.
  - Recovery snapshots are optional, disposable accelerations carrying an anchor identity, an upfront interpreter compatibility contract, and an integrity envelope. Missing, damaged, or incompatible snapshots are bypassed cleanly without migrating or rewriting history; valid compaction facts cannot be bypassed. Full replay and snapshot-accelerated replay must agree without re-invoking models; damaged required facts or missing referenced content fail explicitly.
- **Rejected alternatives:**
  - Treating recovery snapshots as authoritative state or migrating/rewriting stored history to salvage damaged or legacy snapshots.

## 3. Standalone Core and Cross-Process Execution Boundary

- **Question:** What must stay outside the core agent runtime, and what semantic boundaries govern configuration, persistence, and cross-process calls?
- **Decision:**
  - The core runtime remains usable standalone without the App Server, SQLite, Node, a TUI, or account plugins; model providers are a selection dimension rather than distinct feature sets.
  - Configuration edits target an explicit source rather than writing back a merged view; accepted intent, persisted revision, applied revision, runtime state, and business settlement are reported distinctly.
  - Cross-language/cross-process operations share public business semantics over serializable data with explicit acknowledgement levels (accepted, committed, completed). Caller abandonment is not rollback, unknown external outcomes are not blindly retried, and cross-process calls are never awaited inside synchronous Timeline commit sections.
  - Trust, authorization, and OS isolation remain separate concerns; host safety settings never enter replayable Timeline history, and resolved secrets stay out of replies, diagnostics, declarations, and history.

## 4. Bounded Timeline Read Surface and Owner-Scoped Queries

- **Question:** Exposing one consumer-shaped Timeline read method per feature coupled the runtime to feature concepts, kept unbounded startup replays alive, and forced callers reading metadata or projections to reconstruct full event bodies. How should Timeline reads be bounded and owned?
- **Decision:**
  - **One bounded query entry; replay removed:** The Timeline exposes one language-neutral bounded query supporting event reads, multi-predicate property queries, correlation, counting, ordering, grouping, and on-demand body reads (fetching bodies only when filtering, computing, or returning body data—never returning body-stripped fake events as property results). The Dispatcher delivers live events only; parts rebuild by subscribing first, capturing the cutoff, querying up to it, and releasing held live events above it.
  - **Reads follow the state owner:** Facades forward bounded queries within the published range rather than inventing parallel store bypasses; readers ask the object that owns the state (live branch/Session for active state, owner read surface for ended lines or persisted Sessions) while storage owns index selection and business consumers own body interpretation (text candidates may over-match but never miss contract hits).
- **Rejected alternatives:**
  - Maintaining per-consumer read methods on the Timeline service, whole-branch Dispatcher startup replays, or returning partially populated event objects in place of property projections.

## 5. Additive Approval-Denial Reason and Store Format Markers (Proposed — #2995)

- **Status:** Proposed (`#2995` / PR `#3000`, awaiting maintainer acceptance).
- **Question:** Persisted approval response records reject unknown fields on decode, so adding an optional denial reason produces records that older builds cannot read. How should store format markers and backup recovery guard this change?
- **Decision:**
  - **Additive denial reason:** Approval response records gain an optional additive denial reason (bounded to 2 KiB, persisted only for non-empty denials, omitted when absent so legacy records without a reason remain valid and unchanged).
  - **Store format markers (`SQLite v66`, `PostgreSQL v6`):** Adding the optional denial reason advances the native SQLite store format marker from `v65` to `v66` and the PostgreSQL Session store format marker from `v5` to `v6` as pure marker upgrades with no table-layout changes. New builds admit and upgrade older stores in place (preserving legacy records and retaining denial reasons across reopen), while older builds reject newer format markers up front rather than opening the store and failing later on history reads.
  - **Backup recovery path:** File backup restoration admits archives from earlier supported native store formats (including pre-upgrade `v65` backups) whenever the archive manifest, database format marker, schema, checksums, and owned Session files all match, restoring them without modifying the archive so the next store open upgrades the restored database in place. Future or mismatched backup formats are rejected up front.
- **Rejected alternatives:**
  - Leaving store format markers at `v65`/`v5` (lets older builds open stores containing denial reasons and fail mid-history on unknown-field decode errors).
  - Requiring exact current-format equality during backup restoration (blocks restoring intact pre-upgrade backups after updating).

## 6. Auto-Review Permission Preset and Store Format Markers (`SQLite v68` / `PostgreSQL v8`)

- **Status:** Accepted (`#2991` / PR `#3005`, confirmed by `@eric8810`).
- **Question:** Persisted permission-change decoders reject unknown preset enum values on read. Introducing the `auto-review` permission preset produces permission records that older builds cannot replay. How should store format markers guard this change while keeping auto-review audit facts out of the core event schema?
- **Decision:**
  - **Core preset + opaque extension audit:** Permission changes admit the `auto-review` preset alongside existing bounded and full-access modes. Auto-review decision audit records and token usage persist through the existing opaque extension event envelope (Decision 001) rather than adding new core event variants or approval-request payload fields.
  - **Store format markers (`SQLite v68`, `PostgreSQL v8`):** Advance the native SQLite store format marker from `v67` to `v68` and the PostgreSQL Session store format marker from `v7` to `v8` as pure marker upgrades with no table-layout changes beyond `v67`/`v7`. New builds upgrade supported older stores (including `v67`/`v7`) in place and preserve all existing history, grants, and new facts across reopen, while older builds reject `v68`/`v8` up front before reading history.
  - **Backup recovery path:** Pre-upgrade native store backups (including `v67` archives) remain directly restorable without modifying the archive so the next open upgrades the restored store in place to `v68`; future or mismatched archive markers are rejected up front.
- **Rejected alternatives:**
  - Leaving store format markers at `v67`/`v7` (lets older builds open stores containing `auto-review` permission changes and fail mid-history during replay).

## 7. Server-Side Session Archiving and Store Format Markers (`SQLite v69` / `PostgreSQL v9`)

- **Status:** Proposed (`#3066`).
- **Question:** Supporting persistent, reversible, lease-free Session archiving across clients requires storing an optional archive timestamp per Session and filtering archived Sessions out of default catalog, summary, and workspace aggregation reads. How should store format markers and migrations accommodate this column?
- **Decision:**
  - **Additive archive column:** Sessions persist a nullable non-negative archive timestamp on the primary Session table (`NULL` when active, Unix epoch milliseconds when archived). Archiving never mutates or deletes Timeline history, branches, titles, grants, files, or worktrees, and refuses collaborative member Sessions.
  - **Store format markers (`SQLite v69`, `PostgreSQL v9`):** Advance the native SQLite store format from `v68` to `v69` and the PostgreSQL Session store format from `v8` to `v9` via an additive in-place column migration. Supported older stores upgrade cleanly on open without rewriting existing rows, offline pre-v62 SQLite migrations preserve explicit column mapping, SQLite-to-PostgreSQL imports project `NULL` for pre-v69 SQLite databases, and older builds reject `v69`/`v9` up front.
- **Rejected alternatives:**
  - Client-local hidden lists (drift across clients, break server-side keyset pagination, and skew workspace counts).
  - Reusing `v68`/`v8` for a schema with an additional column (breaks exact SQLite schema validation and older-build detection).

## 8. Per-Agent Skill Selection and Store Format Markers (`SQLite v70` / `PostgreSQL v10`)

- **Status:** Proposed (`#3089` / PR `#3113`, awaiting maintainer acceptance).
- **Question:** Persisted custom Agent configurations can carry a Skill selection that older builds cannot decode. How should a store stay safe when a build without this feature opens it?
- **Decision:**
  - **Custom Agent Skill selection:** A custom Agent may persist a Skill selection, and Sessions created from it inherit that selection at creation. Existing Sessions keep the selection recorded at their creation when the Agent changes later.
  - **Store format markers (`SQLite v70`, `PostgreSQL v10`):** Advance the native SQLite store format marker from `v69` to `v70` and the PostgreSQL Session store format marker from `v9` to `v10` after Decision 033's additive archive timestamp upgrade. Stores at `v68`/`v8` first receive the archive timestamp and then move to `v70`/`v10`; stores at `v69`/`v9` already have it and only move their marker. The step changes no table layout and preserves existing Agents, Sessions, archived state, history, and Skill selections across reopen, while older builds reject `v70`/`v10` up front before reading Agents or Sessions. The first open upgrades every supported store, including one that never had a Skill selection. After that, older builds cannot open the upgraded store directly, so returning to an older build requires a backup taken before the upgrade.
  - **Backup recovery path:** Pre-upgrade native store backups (including `v68` and `v69` archives) remain directly restorable without modifying the archive so the next open upgrades the restored store in place to `v70`; future or mismatched archive markers are rejected up front.
- **Rejected alternatives:**
  - Leaving the store format markers at `v69`/`v9` (lets older builds open the store, fail to decode the custom Agent, and later fail Session reads).
  - Reusing `v69`/`v9` for a store that lacks the archive timestamp (breaks exact schema validation and older-build detection).
  - Requiring an offline migration, a manual export, or a separate database before the selection can be persisted.
  - Upgrading only after a Skill selection is actually stored (keeps never-selected stores rollback-compatible, but needs a conditional marker rewrite that conflicts with exact schema validation, backup and migration checks, and leaves two compatibility behaviors behind one format-marker scheme).

## 9. In-Place Instruction Source Disabling and Store Format Markers (`SQLite v71` / `PostgreSQL v11`)

- **Status:** Proposed (`#2986` / PR `#3124`, awaiting maintainer acceptance).
- **Question:** Existing Sessions can persist an in-place disable of project or user `AGENTS.md` loading in host-configuration update events while their creation record still says `auto`. A build that does not understand those fields would ignore the persisted disable and reload the workspace or user file on reopen. How should store admission prevent an incompatible build from silently violating that safety boundary?
- **Decision:**
  - **Store format markers (`SQLite v71`, `PostgreSQL v11`):** Advance the native SQLite store format marker from `v70` to `v71` and the PostgreSQL Session store format marker from `v10` to `v11`. The step changes no table layout and preserves existing Agents, Sessions, archived state, history, Skill selections, and host configurations across reopen, while older builds reject `v71`/`v11` up front before reading Sessions or loading instruction files. The first open upgrades every supported store, including one that never disabled an instruction source in place. After that, older builds cannot open the upgraded store directly, so returning to an older build requires a backup taken before the upgrade.
  - **Backup recovery path:** Pre-upgrade native store backups (including `v70` archives and earlier supported formats) remain directly restorable without modifying the archive so the next open upgrades the restored store in place to `v71`; future or mismatched archive markers are rejected up front.
- **Rejected alternatives:**
  - Leaving the store format markers at `v70`/`v10` (lets an older build open the store, ignore persisted in-place `off` updates, and reload disabled `AGENTS.md` files into model context).
  - Adding mixed-version write-back recovery on restore instead of refusing incompatible readers at admission (cannot undo instruction exposure that occurred while the older build ran).

## 10. In-Place Instruction Source Reopening and Store Format Markers (`SQLite v73` / `PostgreSQL v13`)

- **Status:** Accepted (`#3147` / PR `#3220`, confirmed by `@eric8810`).
- **Question:** An existing Session can turn a project or user `AGENTS.md` source from `off` back to automatic loading. That changes saved host configuration, inherited member state, and previously revoked prompt history, so how should store admission admit builds that do not understand the new update while preserving the safety boundary of a source a host deliberately disabled?
- **Decision:**
  - **Reopening an existing source:** A host-configuration update may change a source from `off` to `auto` in place. The reopen is recorded with the same generation and origin rules as a disable, takes effect at the next turn start, leaves the active turn, its retries, and tool continuations unchanged, and can be settled by an idle refresh without duplicating a shared-file user copy. A read that a reopen discards, for either source and including one from a periodic check, a turn stopped before adoption, or a user read that started before the reopen but writes while the turn still shows the old switch, is owed and re-read at the next turn start even when the host configuration is already settled, unless a successful read of that source already covers the change in between. A member may record its own `off` while the parent is off, stays off when the parent later reopens, and cannot reopen a source the parent keeps off.
  - **Store format markers (`SQLite v73`, `PostgreSQL v13`):** Advance the native SQLite store format marker to `v73` and the PostgreSQL Session store format marker to `v13`. The step changes no table layout and preserves existing Agents, Sessions, archived state, history, Skill selections, and host configurations across reopen, while older builds reject `v73`/`v13` up front before reading Sessions or loading instruction files. The first open upgrades every supported store, including one that never reopened an instruction source. After that, older builds cannot open the upgraded store directly, so returning to an older build requires a backup taken before the upgrade.
  - **Backup recovery path:** Pre-upgrade native store backups (including `v72` archives and earlier supported formats) remain directly restorable without modifying the archive so the next open upgrades the restored store in place to `v73`; future or mismatched archive markers are rejected up front.
- **Rejected alternatives:**
  - Keeping the previous format markers (lets an older build open the store, ignore persisted `off` history and reopened generations, and expose a different instruction set to the model).
  - Requiring a new Session to reopen a source (forces users to abandon history and member branches for a reversible host configuration change).
  - Reopening only through a separate API (splits one host-configuration update into two timing and version paths with different stale-read rules).

## 11. Pluggable Payload Blob Storage and Additive Output References

- **Status:** Proposed (`#3265`, awaiting maintainer acceptance).
- **Question:** Running the App Server with PostgreSQL on ephemeral or containerized hosts loses host-local Session attachment files and spilled command output logs across host replacements while Session metadata and Timeline history survive. How should payload storage abstract across local disk and S3-compatible object storage without breaking existing single-machine stores or changing database schemas?
- **Decision:**
  - **Pluggable payload storage boundary:** Delegate Session attachment persistence, byte-range reads, size inspection, deletion, and unowned-object sweeps behind an internal payload storage contract with a local filesystem default preserving today's directory layout and file permissions, plus an opt-in S3-compatible object storage backend configured explicitly via server options (bucket, region, endpoint URL, key prefix, path-style toggle, and environment or mode-`0600` credential file).
  - **Metadata source of truth and crash safety:** Relational file and output ownership tables remain the authoritative metadata records. Partial uploads continue to rely on writer reservation, commit, abandonment, and orphan sweeps; session deletion commits metadata removal before issuing best-effort object deletes so failed cleanups never delete logs still owned by a surviving Session; absent objects surface as missing payloads so missing-image fallback continues to work unchanged. When external object storage is enabled, object payloads are bucket-managed outside SQLite-local backup archives.
  - **Additive `blob:` output references without schema or marker bumps:** Local-disk deployments continue storing canonical absolute local paths in output ownership records and execution events with zero persisted changes. When external object storage is explicitly enabled, spilled command output ownership records and execution output references store `blob:exec-output/<session>/<name>` keys (and attachment path labels use `blob:session-files/<id>/<name>`), clearly distinguished from absolute filesystem paths so forked Sessions share output objects per object key, unowned objects are removed on Session deletion and orphan sweep, and SQLite (`v73`) and PostgreSQL (`v13`) table layouts and format markers remain backward-compatible.
- **Rejected alternatives:**
  - Requiring shared host-mounted network filesystems alongside PostgreSQL (keeps the App Server tied to stateful volumes and host-specific paths).
  - Storing multi-megabyte attachment and command output payloads directly as database large objects (bloats transactional WAL, backups, and connection pools).
  - Replacing local output paths with `blob:` references on default local-disk installs (breaks direct local file access and existing single-machine expectations).

## 12. In-Place Session Skill Selection Updates and Store Format Markers (`SQLite v74` / `PostgreSQL v14`)

- **Status:** Proposed (`#3223`, awaiting maintainer acceptance).
- **Question:** Existing Sessions can persist an in-place Skill selection replacement or clearing in host-configuration update events while their creation record still holds the initial selection. A build without this feature silently ignores the unknown update field, falls back to the creation record, re-offers Skills the host removed, and drops the stored selection if it writes a later host-configuration snapshot. How should store admission prevent an incompatible build from silently violating that capability boundary?
- **Decision:**
  - **In-place Skill selection updates:** A host-configuration update may replace an existing Session's Skill selection with an explicit list of distinct non-blank names or an empty list offering no Skills, while omitting the field keeps the current selection. Each branch adopts the updated selection at its next turn start—updating the Skill list and Skills usage instructions together—while leaving the active turn, its retries, and its tool continuations on the selection captured when that turn started. Restoring a non-empty selection after an empty list restores the Session's stored or creation Skills instructions without reading unrefreshed user settings, and parent updates do not alter existing or future member Sessions. Skill references expand once when an input is submitted or edited, and promoting a queued message is rejected—leaving it queued—when it carries an expanded Skill outside the branch's active selection. A Session that has never been given a Skill selection has no active selection to enforce and keeps expanding Skill references when a queued message is promoted.
  - **Store format markers (`SQLite v74`, `PostgreSQL v14`):** Advance the native SQLite store format marker from `v73` to `v74` and the PostgreSQL Session store format marker from `v13` to `v14` with no table layout changes. New builds upgrade supported older stores in place and preserve existing Agents, Sessions, archived state, history, Skill selections, and host configurations across reopen, while older builds reject `v74`/`v14` up front before reading Sessions or offering Skills. The first open upgrades every supported store, including one that never updated a Skill selection in place; returning to an older build requires a backup taken before the upgrade.
  - **Backup recovery path:** Pre-upgrade native store backups (including `v73` archives and earlier supported formats) remain directly restorable without modifying the archive so the next open upgrades the restored store in place to `v74`; future or mismatched archive markers are rejected up front.
- **Rejected alternatives:**
  - Reusing `v73`/`v13` or leaving the store format markers unchanged (lets builds from commits without in-place Skill selection updates open the store, ignore the persisted update, re-offer removed Skills, and overwrite the stored selection on a subsequent host-configuration write).
  - Mutating the Session's persisted creation configuration in place (breaks append-only history and corrupts forks cut before the update).

## 13. Turn-Scoped Approvals and Store Format Markers (`SQLite v75` / `PostgreSQL v15`)

**Accepted** for `#3527` / PR `#3577`, confirmed by `@yyhhyyyyyy`.

An external driver can request a decision before any tool call exists. Recording a made-up call ID gives readers a reference they cannot resolve. Inferring the source from the absence of a matching call would make the answer depend on which part of the history a reader has seen.

Record the turn as the source of such approvals. Keep branch sources unchanged. Preserve earlier approval records as written, including synthetic identifiers. Readers associate approvals with tools only when the recorded identifiers match a real call.

For approval requests, scripts should use `approval_id` as the stable key to match `Notification` and `PermissionRequest` hook payloads. For turn and tool approvals, `turn_id` identifies the turn that requested approval. Several requests can share a turn. Host and user approvals omit `turn_id`. Only approvals for actual tool calls include `tool_use_id`, so scripts must handle its absence.

Older readers reject an unfamiliar approval source. Advance the SQLite marker from `v74` to `v75` and the PostgreSQL marker from `v14` to `v15` without changing business tables. The first open upgrades supported stores in place, even if no Session has used turn approvals. Older builds then refuse the store before reading Sessions and leave it intact. Returning to an older build requires a pre-upgrade backup. The portable Session archive version stays at `1` because older readers already reject an unfamiliar source before import.

## 14. Reading Session History Without Opening a Session

**Accepted** for [#3632](https://github.com/arcships/dim/issues/3632#issuecomment-8259464270), confirmed by `@eric8810`.

Opening a Session to browse its past can start plugins, trigger recovery writes and extend its lifetime. Exporting it instead changes event identities and omits facts that cannot travel between installations. Keep browsing separate from both operations.

Fix the path and its endpoints on the first read. Use the current default of a loaded Session. For a stored Session, apply the same rule as model preview. Use the recorded default only if every branch on its path completed creation and remains open, falling back to the root otherwise. Each ancestor contributes its prefix through the next fork. The last branch contributes published events through its head, even during a turn. Immutable prefixes let readers continue across a restart without keeping a server-side cursor or waiting for the turn to finish.

Use the same per-Session admission lock as load, idle unload and deletion. Hold it for one page or one stored attachment chunk, releasing it before sending the reply. Deletion can remove rows in stages, so a check before acquiring the lock could mistake partial deletion for the end of history. Check the Session under the lock and fail if a requested endpoint is missing. A delete between pages leaves the reader with a closed or unknown Session error.

## 15. Scheduled Work and Session Store Formats (`SQLite v76` / `PostgreSQL v16`)

**Proposed** for [#3497](https://github.com/arcships/dim/issues/3497).

A job definition alone cannot tell a restored host which windows already ran or which Sessions still have deadlines. Keep jobs, loops and run history in the same database as their Sessions. Leave credentials, unrelated settings and event subscriptions on the original host.

Give plugins a general way to commit related records together. The scheduler owns the meaning of a window and the rules for delivery. A server must claim a window before delivery, including when two servers briefly overlap during a rollout. Keeping the latest window for each job prevents history retention from reopening it. A claim and delivery are separate steps, so recovery still needs evidence of the outcome.

Import existing work together on first use. Once the database has taken ownership, deleting the last item must leave the old files inactive. When moving older local jobs to PostgreSQL, start the upgraded version in the original home first so it can collect the history and loops that the database alone cannot supply.

Advance SQLite from `v75` to `v76` and PostgreSQL from `v15` to `v16`. The first open upgrades supported stores in place. Older builds cannot open the upgraded database.
