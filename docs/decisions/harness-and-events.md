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
