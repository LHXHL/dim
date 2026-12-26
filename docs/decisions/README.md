# Architecture and Product Decisions

This directory holds Dim's active high-level architectural and product trade-off decisions, organized by topic. Implementation status lives in GitHub issues and code, never here.

## Decision Lifecycle

Governed by [Decision 028](documentation-and-governance.md#028-code-is-the-primary-context-orthogonal-documentation-and-living-decisions):

- **Statuses:**
  - `Proposed`: documented direction awaiting maintainer/owner confirmation; not binding on implementation.
  - `Accepted`: confirmed by a repository maintainer or authorized product-direction owner; binding until revised or superseded.
  - `Superseded`: replaced by a newer accepted decision; preserved in Git history and recorded in the ledger below.
- **Authority:** Only a repository maintainer or authorized product-direction owner may transition a decision from `Proposed` to `Accepted`, revise an `Accepted` decision's normative clauses, or mark a decision `Superseded`. Consolidation or wording cleanup never approves a proposal on its own.
- **Revisions and supersessions:** Never silently rewrite an `Accepted` decision. Update the active topic document in place, record the change in the **Revision and Supersession Log** below with date, issue/PR reference, accepting owner, and superseded clauses, and rely on Git history for historical snapshots.

## Active Decision Documents

| Document | Scope | Status |
| --- | --- | --- |
| [documentation-and-governance.md](documentation-and-governance.md) | Code-primary boundary, orthogonal `docs/`, living decision lifecycle (028) | Accepted |
| [harness-and-events.md](harness-and-events.md) | Opaque extension events, compaction vs snapshots, standalone core, bounded Timeline reads, additive event format markers (030 Proposed, 031 Accepted) | Accepted (030 Proposed) |
| [plugin-model-and-routing.md](plugin-model-and-routing.md) | Language-neutral plugin model, PluginManager vs runtime ownership, Session MCP/settings, by-ID cross-scope access | Accepted |
| [permission-sandbox-and-access.md](permission-sandbox-and-access.md) | Agent-only approval, single-preset permission, default-on write-isolated sandbox, file facts/session+workspace grants/outputs, direct-human grant widening, web-fetch address policy, tool consolidation (032 Proposed) | Accepted (032 Proposed) |
| [observability.md](observability.md) | Timeline export + structured process logs, opt-in user-only model request log | Accepted |
| [context-usage.md](context-usage.md) | Dedicated branch capability for incremental effective context usage | Accepted |
| [daemon-hot-update.md](daemon-hot-update.md) | Drained daemon shutdown, Unix staged lock split, sequential handover, bounded interactive reconnect, instance-aware recovery (029) | Accepted |

## Decision Ledger (001–034)

One-time consolidation ledger mapping the 27 historical ADRs (`001`–`027`) and Decision `028`. Under `#2670` / `#2673` (2026-12-08), maintainer `@eric8810` explicitly confirmed and promoted all remaining active decisions from formerly `Proposed` ADRs to **Accepted** (retaining prior supersessions).

| ID | Topic | Status before #2673 | Current status | Owner / Accepter | Current location & relationship |
| --- | --- | --- | --- | --- | --- |
| 001 | Extensible harness foundation | Partial (recovery/config Accepted; event/dependency-loss Proposed) | **Accepted** | `@eric8810` | [harness-and-events.md](harness-and-events.md) §§1–3 (project MCP approval superseded by 003; MCP ownership superseded by 004; #3 direction withdrawn by 007) |
| 002 | Plugin scope assignment and configuration placement | Proposed | **Accepted** | `@eric8810` | [architecture rules](../rules/architecture.md) §1, [plugin-model-and-routing.md](plugin-model-and-routing.md) (D4 corrected by 007; D2 cross-Session reach superseded by 027) |
| 003 | Approval covers agent decisions only | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §1 (D5 preset clause superseded by 009) |
| 004 | Session-owned MCP and business configuration | Accepted (owner) | **Accepted** | Repository owner | [plugin-model-and-routing.md](plugin-model-and-routing.md) §3 (MCP connection mechanism superseded by 015) |
| 005 | Observe runs through the Timeline and process logs | Proposed | **Accepted** | `@eric8810` | [observability.md](observability.md) §1 (D1 no-third-channel narrowed by 016 for opt-in request log) |
| 006 | Plugin contract is concepts and conventions, not types | Accepted (owner) | **Accepted** (D1/D9 doc-layer clauses **Superseded by 028**) | Repository owner / `@eric8810` | [plugin-model-and-routing.md](plugin-model-and-routing.md) §1 (D3 first point corrected by 007; D1/D9 doc-layer authority, Rule check, and PR template paperwork superseded by 028) |
| 007 | PluginManager keeps configuration; runtime & content owners keep state | Accepted (owner) | **Accepted** | Repository owner | [plugin-model-and-routing.md](plugin-model-and-routing.md) §2 |
| 008 | Documentation ownership and immutable ADRs | Proposed | **Superseded by 028** | `@eric8810` | Replaced by [documentation-and-governance.md](documentation-and-governance.md) |
| 009 | Permission decides; HostPlatform enforces | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §2 (D3 stored-grant sentence superseded by 012) |
| 010 | The sandbox is opt-in | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3 |
| 011 | Execution settings | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3 (visible Execution UI replaced by 017/018; settings contract retained) |
| 012 | Session grants | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §4 |
| 013 | Command output ownership | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §4 |
| 014 | File access facts | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §4 |
| 015 | Sessions, branches and their content are plugins, not loader instances | Proposed | **Accepted** | `@eric8810` | [plugin-model-and-routing.md](plugin-model-and-routing.md) §1 |
| 016 | Opt-in request record for model calls | Accepted (owner) | **Accepted** | Repository owner | [observability.md](observability.md) §2 |
| 017 | Independent file access and tool approval | Accepted | **Accepted** (D1 overrides & D3 **Superseded by 018**) | Repository owner | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §2 (narrowed by 018) |
| 018 | Permission is the preset; file scope and isolation are sandbox settings | Accepted | **Accepted** | Repository owner | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §2 |
| 019 | One bounded event query is the Timeline read surface | Proposed | **Accepted** | `@eric8810` | [harness-and-events.md](harness-and-events.md) §4 (event-only/skip paging/start-only superseded by 022) |
| 020 | Timeline reads converge on the event query and replay is removed | Proposed | **Accepted** | `@eric8810` | [harness-and-events.md](harness-and-events.md) §4 (unloaded-Session clause superseded by 021; single-predicate limit superseded by 022) |
| 021 | A read follows the object that owns the state | Proposed | **Accepted** | `@eric8810` | [harness-and-events.md](harness-and-events.md) §4 |
| 022 | Timeline property queries and body reconstruction | Proposed | **Accepted** | `@eric8810` | [harness-and-events.md](harness-and-events.md) §4 |
| 023 | Context usage maintained by dedicated branch part | Accepted | **Accepted** | Repository owner | [context-usage.md](context-usage.md) |
| 024 | Web fetch uses request library; address policy runs pre-request | Proposed | **Accepted** | `@eric8810` | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §5 |
| 025 | Single pinned plugin runtime release and direct adoption | Proposed | **Accepted** | `@eric8810` | [plugin-model-and-routing.md](plugin-model-and-routing.md) §1 |
| 026 | Verification tiers, test coverage and CI governance | Proposed | **Accepted** (doc checkers **Superseded by 028**) | `@eric8810` | [build-and-verification.md](../rules/build-and-verification.md) §4 |
| 027 | Cross-scope access reaches owner directly by ID | Proposed | **Accepted** | `@eric8810` | [plugin-model-and-routing.md](plugin-model-and-routing.md) §4 |
| 028 | Code is the primary context; orthogonal documentation and living decisions | New | **Accepted** | `@eric8810` | [documentation-and-governance.md](documentation-and-governance.md) (supersedes 006 D1/D9 doc-layer clauses, 008, and 026 doc checkers) |
| 029 | Daemon hot update, drained handover, and bounded interactive client reconnect | New | **Accepted** | `@zerob13` | [daemon-hot-update.md](daemon-hot-update.md) (revises non-reconnecting interactive client clause in [clients-and-interaction.md](../requirements/clients-and-interaction.md) §1.4) |
| 030 | Additive approval-denial reason, store format markers (`SQLite v66` / `PostgreSQL v6`), and pre-upgrade backup restoration | New | **Proposed** | Pending maintainer (`#2995` / PR `#3000`) | [harness-and-events.md](harness-and-events.md) §5 |
| 031 | Auto-review permission preset and store format markers (`SQLite v68` / `PostgreSQL v8`) | New | **Accepted** | `@eric8810` | [harness-and-events.md](harness-and-events.md) §6 |
| 032 | Image fallback and separate member approval decisions | New | **Proposed** | Pending maintainer ([#2389](https://github.com/arcships/dim/issues/2389)) | [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §6 (complements 003 and 018) |
| 033 | Server-side Session archiving and store format markers (`SQLite v69` / `PostgreSQL v9`) | New | **Proposed** | Pending maintainer ([#3066](https://github.com/arcships/dim/issues/3066)) | [harness-and-events.md](harness-and-events.md) §7 |
| 034 | Per-Agent Skill selection and store format markers (`SQLite v70` / `PostgreSQL v10`) | New | **Proposed** | Pending maintainer (`#3089` / PR `#3113`) | [harness-and-events.md](harness-and-events.md) §8 |
| 035 | In-place instruction source disabling and store format markers (`SQLite v71` / `PostgreSQL v11`) | New | **Proposed** | Pending maintainer (`#2986` / PR `#3124`) | [harness-and-events.md](harness-and-events.md) §9 |

## Revision and Supersession Log

| Date | Issue / PR | Accepter | Summary |
| --- | --- | --- | --- |
| 2026-12-08 | `#2670`, `#2673` | `@eric8810` | Adopted Decision 028 (superseding ADR 006 D1/D9 documentation-layer authority/Rule check/PR template clauses, ADR 008 immutable ADR directory and `docs/zh/` mirrors, and ADR 026 doc checkers); consolidated active ADRs 001–027 into `docs/decisions/` and `docs/rules/` and promoted all remaining formerly `Proposed` active decisions to `Accepted`. |
| 2026-12-12 | `#2821` | `@eric8810`, `@zerob13` | Narrowed [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3 so one-shot agent commands and persistent agent shells use the default environment allowlist plus user-scoped explicit opt-in regardless of sandbox state, deferring host rc loading under `HOME` to private `HOME`. |
| 2026-12-13 | `#2759` | `@zerob13` | Adopted Decision 029 ([daemon-hot-update.md](daemon-hot-update.md)): stage-before-drain update orchestration, feature-gated drained daemon shutdown (`30 s` default with `--drain-timeout` / `--no-wait`), Unix staged installation lock split, sequential replacement daemon handover, bounded interactive client auto-reconnect (`250 ms` → `2 s`, `60 s` budget; headless `exec` stays non-reconnecting), and daemon-instance-aware recovery of pending approvals/questions; updated [clients-and-interaction.md](../requirements/clients-and-interaction.md) §1.4 accordingly. |
| 2026-12-16 | [#2651](https://github.com/arcships/dim/issues/2651#issuecomment-7755844958) | `@eric8810` | Extended the sandbox confinement clause in [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3 to include private temporary storage per process tree on Linux as on macOS, keeping shared `/tmp` out of the Linux namespace. |
| 2026-12-19 | `#2988`, `#2990`, `#2994` | `@eric8810` | Revised [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §§2–4 (superseding the opt-in/deny-all-reads/preset-independent sandbox clauses of Decisions 010 and 018 and the session-only grant clause of Decision 012): local OS sandboxing acts as the enforcement mechanism of bounded permission modes (`workspace-write` and Phase 2 `auto-review`) with default-on write allowlist, compact sensitive-read denylist, default-open network, and visible degradation when no OS sandbox backend exists, while `full-access` runs local commands and file writes directly on the host without OS sandbox or product-home path confinement (retaining explicit deny rules, env allowlist, and refusing persisted product-home write grants); unified session and workspace path grants keyed by `(path, kind)` (advancing store formats to `SQLite v67` / `PostgreSQL v7` with in-place upgrade from prior supported stores including `v66`/`v6`) with strict separation between grant widening and command re-execution (no post-start auto-rerun); and direct-human approval boundary for explicit out-of-boundary resource access requests (refusing non-interactive/member sessions and delegated member replies). |
| 2026-12-21 | `#2991`, PR `#3005` | `@eric8810` | Adopted Decision 031 ([harness-and-events.md](harness-and-events.md) §6): adding the `auto-review` permission preset advances native SQLite to `v68` and PostgreSQL to `v8` as pure format-marker upgrades with in-place upgrade from supported older stores (`v67`/`v7` and earlier), pre-upgrade backup restoration, and upfront rejection of newer markers by older builds; auto-review audit records and usage persist through opaque extension events (Decision 001). |
| 2026-12-23 | [#3076](https://github.com/arcships/dim/issues/3076), PR [#3077](https://github.com/arcships/dim/pull/3077) | `@eric8810` | Revised Decision 029 ([daemon-hot-update.md](daemon-hot-update.md) §3), superseding its pre-drain store-format compatibility gate: the new version alone checks the store at startup, and a refusal preserves the store but leaves the daemon offline. |
| 2026-12-25 | [#3174](https://github.com/arcships/dim/issues/3174) | `@eric8810` | Revised [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3, superseding the sandbox boundary hint on failed commands: the execution state in the Session context is the only statement of the effective boundary, and command output is not annotated. |
| 2026-12-25 | [#3180](https://github.com/arcships/dim/issues/3180) | `@eric8810` | Clarified [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3: sandboxed commands can read their own Session's attachments and saved output under Dim's product home. |
| 2026-12-25 | [#3198](https://github.com/arcships/dim/issues/3198) | `@eric8810` | Extended [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3 so bounded Model A macOS sandboxes allow default file writes under `/private/tmp` (excluding Unix domain sockets and overridden by the sensitive denylist) plus standard POSIX device streams, matching Linux's private writable `/tmp` and `/dev`, and stated `/tmp` and its platform-specific lifetime in the execution state snapshot. |
| 2026-12-26 | [#3202](https://github.com/arcships/dim/issues/3202), [#3204](https://github.com/arcships/dim/issues/3204) | `@eric8810` | Extended [permission-sandbox-and-access.md](permission-sandbox-and-access.md) §3 for bounded macOS sandboxes: allowed same-sandbox signals, child pseudo-terminals, POSIX semaphores and shared memory (recording the host-shared macOS POSIX shared-memory trade-off alongside `/private/tmp`), safe system-configuration writes, online user-preference reads, and the single narrow offline user-identity lookup exception (`com.apple.system.opendirectoryd.libinfo`, recording the enterprise LDAP/Active Directory caveat while keeping group-membership and per-user temp-dir lookup services denied), plus ancestor-directory unlink/rename protection above denylisted paths and read-only descriptor file-control hardening; strict workspace-rooted sandboxes and independently confined helpers remain unchanged. |
