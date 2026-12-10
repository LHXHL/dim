# Plugin Model, Ownership, and Cross-Scope Routing

Status: **Accepted** (see [decision ledger](README.md) — consolidates Decisions 002, 004, 006, 007, 015, 025, and 027). High-level decisions governing Dim's language-neutral plugin contract, runtime release alignment, plugin configuration vs state ownership, Session-owned MCP and business settings, and direct by-id cross-scope access.

## 1. Concepts and Conventions, Not Language Wrapper Types

- **Question:** Encoding Dim's plugin architecture as language-specific wrapper types, marker traits, and host-side placement inference forced foreign runtimes into diverging relays and duplicated consumer protocols. How should all languages share one plugin model?
- **Decision:**
  - The underlying plugin runtime owns lifecycle, dependency gating, named/grouped services, language runtimes, and a flat root-wide event bus. Dim defines only its instance tree (agent, session, branch), part registry, Timeline, service/event catalog, conventions, and assembly profiles—adding no custom plugin trait, author-facing scope wrappers, second service directory, second bus, or per-language relays.
  - Each feature is one process plugin registering its Session and branch parts with the part registry (withdrawn on unload); opening instances mount their parts directly. Assembly profiles (never plugins) decide which parts are required before publication; optional parts fail locally. *(Trade-off: foreign plugin definitions mount a copy per instance and idle by business configuration rather than skipping instantiation conditionally.)*
  - Every shared service has one camelCase name in one scope group (process, session, or branch) with no fallback. Contributions (tools, prompt sources, method namespaces) register directly with their owner rather than occupying service catalog names. Repeated consumer protocols (subscribe-before-rebuild dispatch, uniform lifecycle services, boundary error mapping) live in mechanism owners rather than per-language SDK helpers.
  - *Capability* is narrowed to an unenforced design-review convention denoting branch-Timeline state machines (since dependency declarations never isolate trusted in-process code on a flat bus).
  - **Single pinned plugin runtime release:** Host crates, type generation, bundled Node/Python runtimes, repository plugins, and peer dependencies pin and upgrade one runtime release together with no dual-version mode, compatibility shims, or runtime fallbacks.
- **Rejected alternatives:**
  - Retaining language-specific layer wrapper types or typed service sugar alongside names (creates dual identities and host placement inference).
  - Loader-enforced Capability roles (gives the illusion of security isolation while adding privileged-service lists).
  - Per-layer cross-language bindings, event relays, or SDK-replicated protocols (drifts across languages).
  - Configuring Session/branch parts as separate loader rows, holding per-Session maps inside process-only plugins, or letting plugins mount themselves via Session-created hooks (breaks ownership, readiness gating, and failure isolation).

## 2. Plugin Manager Keeps Configuration; Runtime and Content Owners Keep State

- **Question:** Where should plugin installation, active selection, and non-code assets bundled in plugins (skills, MCP configs, hooks) live?
- **Decision:**
  - The plugin manager owns only Dim's plugin configuration record (installed plugins, provenance, active selection per name, disabled names, plus default/locked names from host defaults). It never mirrors runtime state.
  - The plugin runtime solely owns code-plugin live state (loaded, running, failed).
  - Non-code assets (skills, MCP configs, hooks) are distinct from code plugins: the plugin manager registers them with their respective domain owners when enabled and withdraws them when stopped; domain owners own their registered content and never scan for plugins.
  - Multiple plugins with the same name may be installed with one active at a time; enabling another replaces the active selection (built-in and default plugins can be disabled or replaced unless locked, though built-in native code cannot hot-reload). Plugins self-register their own business settings sources at runtime.
- **Rejected alternatives:**
  - Storing install records in the loader's editable layer or modeling static non-code assets as code-plugin rows (leaks product state into infrastructure and couples static content to code lifecycles).
  - Mirroring runtime status in the plugin manager or adding pre-replacement conflict checks (duplicates runtime state and duplicate-provider checks).

## 3. Session-Owned MCP and Source-Local Business Configuration

- **Question:** How should MCP connections be owned and updated across Sessions, and how should business configuration divide persistence, validation, and secret ownership?
- **Decision:**
  - **Session-owned MCP lifecycle:** MCP connections belong to each Session rather than being shared process-wide or per workspace. Each connection generation holds immutable configuration; closing a Session closes only its own generations, and discovery starts only after Session publication. Config updates create replacement generations automatically while keeping active bindings on the superseded generation so in-flight calls are never broken; disabling or removing an entry in a readable source retires all its generations across every Session (unreadable sources retire nothing; shadowed unused generations close). Explicit disconnect drains affected generations and reports cleanup errors independently of persistence.
  - **Source-local CAS settings and owner-held secrets:** A generic settings owner provides per-source compare-and-swap persistence and change notifications without domain interpretation or connections. Domain owners retain their schemas, validation, and secrets—there is **no central credential service**. User-scoped legacy files migrate once lazily and atomically (preserving originals, never falling back to empty on invalid files); project sources retain workspace-file authority and content CAS. Persistence acknowledgement precedes notifications and never certifies downstream discovery or cleanup. Each persisted namespace/file has one exclusive owner; unsupported storage formats fail closed and are preserved untouched.
  - **Project MCP enablement trade-off:** Enablement is stored user-locally keyed by canonical workspace path and server ID, ignoring project-file enabled flags and storing no command snapshot. *(Accepted trade-off: an enablement record outlives a deleted workspace directory, so a new repository later cloned at the exact same path with the same server ID inherits that entry's enablement unless explicitly disabled.)*
  - **Decoupled management namespaces:** Process owners register management namespaces consulted per call without hard dependencies; unloading interrupts report-style calls and drains drain-style calls.
- **Rejected alternatives:**
  - Process-shared MCP connections across Sessions or a second lifecycle manager alongside the plugin runtime.
  - Storing business documents or secrets in structural loader rows, writing back merged cross-scope views, or building a centralized credential service.

## 4. Direct By-ID Cross-Scope Access

- **Question:** Because scope rules restrict injection to a part's own or outer scopes, calling inner-scope owners previously required per-operation forwarding wrappers that duplicated contracts and re-translated errors. How should outer scopes invoke inner-scope owners cleanly across languages?
- **Decision:**
  - Outer-scope callers invoke inner-scope shared data faces directly by ID through the existing instance holder (process callers address Session faces by Session ID and branch faces by Session + branch ID; Session callers address branch faces by branch ID), passing service name, method name, and arguments verbatim with zero forwarding wrappers and zero error/result rewriting.
  - Instance holders look up targets in their existing tables (no extra router or secondary index); instance keys never leave their instance and callers never hold live service handles. Branches become selectable only after publication and become permanently unselectable once ended.
  - Pre-invocation lookup distinguishes absent/closed Session, closing Session, absent/ended branch, retryable holder reloading, and stored-Session restore failure.
  - Only shared data faces are reachable—never generation-local mechanism registration tables or lifecycle services, and external RPC clients remain outside this path behind the RPC method table and Session authorization.
  - By-id invocation is not a declared dependency (preserving outer-to-inner dependency order) and is resolved fresh per call. Process calls load idle persisted Sessions for the call duration and release them afterward (existence checks do not load); the Session holder retains only its own lifecycle/admission operations and generic by-id dispatch.
- **Rejected alternatives:**
  - Adding per-operation forwarding wrappers on Session/branch facades (duplicates contracts and breaks direct owner access).
  - Exposing instance keys or live handles across scopes/languages, modifying the plugin runtime for bespoke cross-scope primitives, or building a separate cross-scope router index.
