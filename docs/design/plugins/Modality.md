# Modality

Status: Draft. Overall design: [overview §4 Plugin catalog](../overview.md#4-plugin-catalog), [ADR 002](../../adr/002-plugin-scope.md). Phase: P3. Language: TypeScript first for provider-executed categories ([overview Appendix C](../overview.md#appendix-c-implementation-language)).

> **Adapters are resolved per provider, per call.** [#40](https://github.com/arcships/dim/issues/40) decided in [#19](https://github.com/arcships/dim/issues/19) that Modality resolves an adapter when a task needs it instead of collecting adapters as dependencies. It first reads the model's provider copy, then the family fallback (A.2). The built-in provides only the family copy, leaving provider keys free for specialized adapters. A resolved copy's `operations` answer decides what it serves; fallback resolution alone does not imply support for an unknown provider. If neither read yields a copy, only the affected operations are unavailable and Modality stays Active. These optional reads create no dependency or reload relation.

> **P3: redesign with rutis' existing capabilities.** rutis is an external dependency; the requirements this document raises to rutis are withdrawn ([principles §4 rule 8](../../architecture/rust-agent/principles.md)).

Modality is a process plugin ([ADR 002](../../adr/002-plugin-scope.md): tasks and provider connections are shared across Sessions) and the single entry for non-conversational multimodal work in nine categories: image, video, speech, music, audio, 3D asset, motion, realtime and OCR. It reports availability per category with reasons, resolves the default model per operation from its own `modality` settings document (explicit, then configured default, then automatic through Provider's selection), runs asynchronous tasks (submit, status, wait, cancel) stored through `pluginFiles` (extended), and holds realtime connections bound to the opening client connection. Provider adapters are built into Modality, or supplied by an in-process Rust adapter plugin as process copies of `modalityAdapter`; a foreign-language adapter cannot execute media at all until Provider exposes an execution operation, which it does not ([provider management §3.8](../appserver/provider-management.md#38-media-execution-for-adapters)), because `submit`, `wait`, `cancelRemote` and `realtimeOpen` carry the non-serializable `ModalityConnection`; OCR runs as a host task on the control node, which starts the resolved target's helper — the build's own `dimcode` helper for Apple Vision, or one a process plugin supplies — through HostPlatform's confined spawn. Its methods are the namespace `modality`, which it registers with `managementMethods`: process-plugin methods about the host, which Rpc dispatches and never served to paired remote devices. Modality's settings, including its operation defaults, are business configuration in its own Settings business source, written through Settings typed operations and read at use time. Its Session side is one part and one branch part ([#2242](https://github.com/arcships/dim/issues/2242)): a Session part named `modality` that contributes one model-visible `modality` tool (actions `capabilities`, `submit`, `status`, `wait` and `cancel`; an open `params` object the owner validates; no category or adapter schema in the declaration) and a branch part that adds the billing and non-cancellable-video facts to the approval prompt where Permission already asks. The tool reads and submits through `modalityTasks` and owns no modality state; the task, its concurrency, billing, polling, cancellation, recovery and retention stay here, and the Timeline records only the tool call and its text result. A Session without the process plugin declares no tool. The Rust implementation is the `dim-modality` crate, which depends on the App Server for the Settings service and management methods; the OCR helper's contract and Apple Vision engine live in the `dim-ocr` crate; the product's installer adds them, together with the built-in `dim-modality-aimux` adapter that executes the media operations aimux serves (A.2), to the process assembly.

## 1. Structure

```mermaid
flowchart LR
  subgraph PROC["Process (control node)"]
    Mod["Modality: catalog, tasks, realtime,<br/>built-in adapters"]:::new
    AdPlug["Adapter plugins<br/>modalityAdapter services"]
    Rpc["Rpc<br/>reads managementMethods"]
    Prov["Provider: model selection,<br/>connection resolution"]
    Set["Settings business source modality"]
    Store["pluginFiles (extended), incl. binary"]
  end
  subgraph NODE["Control node"]
    HP["HostPlatform of the control node"]
    OCR["OCR helper: dimcode (Apple Vision)"]
  end
  CLI["CLI dimcode modality, image, ocr, realtime"]
  AdPlug -->|"resolved per provider"| Mod
  Mod -->|"per OCR task"| HP
  HP --> OCR
  Mod -->|"check model, resolve connection"| Prov
  Mod -->|"records, inputs, results"| Store
  Mod -->|"read at use time"| Set
  Rpc -->|"modality.* managementMethods"| Mod
  CLI -->|"modality.* methods"| Rpc
  classDef new fill:#d3f9d8,stroke:#2b8a3e,color:#000
```

All dependencies are process services at the same scope ([ADR 002 D3](../../adr/002-plugin-scope.md)). Adapter lookup is the per-task resolution [#40](https://github.com/arcships/dim/issues/40) decided in [#19](https://github.com/arcships/dim/issues/19): Modality reads the calling model's provider copy on each call and the family copy after it, declares no adapter dependency, and gets nothing while the copy it would use is absent, Pending, Failed or reloading, so a reload is seen by the next call and neither gates nor reloads Modality. That gives each provider at most one adapter; whether the adapter serves the operation is still the adapter's own answer (A.2 `operations`). §9.1 records why this needed no runtime change. Rpc looks up Modality's `modality` namespace in `managementMethods` per call and does not reload with it ([methods §3.2](../contracts/session-boundary.md#32-management-method)). The Session and branch parts of A.3.1 are the only parts that depend on Modality, and only through `modalityTasks`; no Session or branch part depends on any other Modality surface.

| Part | Scope | Depends on | Provides |
| --- | --- | --- | --- |
| `Modality` | Process (control node) | Provider model selection (`ModelSelectionHost`) and non-conversational connection resolution; `pluginFiles` (UTF-8 and binary), `pluginFiles.read` for paged reads; Settings business source `modality`; the per-provider adapter copy read per call, with the family copy behind it ([#40](https://github.com/arcships/dim/issues/40) decided it, A.2); HostPlatform of the control node (OCR); diagnostics | `modalityTasks` and `modalityTargets` process services; registers `modality` (`modality.*`) with `managementMethods` |
| Adapter plugins | Process | their own provider dependencies | `modalityAdapter` provider copies at their provider ids; the built-in supplies only the family fallback (A.2) |
| `ModalitySession` | Session | `toolRegistry`, `sessionScope` (cwd and Session id); `fileAccessFacts` read per call; `modalityTasks` read optionally at apply | the one `modality` tool (A.3.1) |
| `ModalityApproval` | Branch | `permission` (the advice it registers ends with the part) | the approval advice that states billing and the non-cancellable video job where Permission asks (A.3.1) |

**Contracts depended on:** the [methods](../contracts/session-boundary.md) contract (namespaces registered with `managementMethods`, per-call progress sink, connection-bound notifications); the per-provider adapter copy read per call, with the family copy behind it ([#40](https://github.com/arcships/dim/issues/40) decided it, §1 and A.2); Provider's model selection (`ResolveModelSelection::resolve`, which rejects an unselectable explicit model; [AuxiliaryModel](../appserver/auxiliary-model.md)), its selectable-model read for the option list (§9.2), and, for every adapter operation and realtime session, its non-conversational connection resolution ([overview Appendix B.2](../overview.md#b2-app-server-process-plugins), §9.3); `pluginFiles` (extended) with binary atomic replace and a format version ([App Server README](../../../crates/dim-app-server/README.md#trusted-plugin-storage)); HostPlatform spawn with isolation ([HostPlatform](../../architecture/rust-agent/plugins/HostPlatform.md), isolation supplement in [overview Appendix B.1](../overview.md#b1-session-and-branch-capabilities)).
**Contracts defined here:** category and operation identifiers; default keys `modality.<category>` and `modality.<category>.<operation>` in the `modality` settings document (Modality's own; Provider holds none); the `modalityAdapter` and `modalityTasks` services (A.2 and A.3; `modalityAdapter` is an in-process Rust binding today because its calls carry the non-serializable `ModalityConnection`, while `modalityTasks` is language-neutral; Rust binding in Appendix G); the `modality` settings document and its schema; task record and result formats (the record is format 1 for a management submission and 2 for a Session submission); the `modality.*` methods and the `modality.realtime.event` and `modality.realtime.ended` notifications. Provider knows nothing about modalities; Modality knows no provider-specific semantics outside its adapters.

## 2. Data and state

```mermaid
flowchart TB
  subgraph PS["pluginFiles (extended), Modality root (control node)"]
    Rec["tasks/id/task.json: record v1 with revision"]
    In["tasks/id/input/: owned input files (binary)"]
    Res["tasks/id/result/: result files (binary)"]
    Work["tasks/id/work/: the executor's work directory"]
  end
  subgraph SET["Settings business source modality"]
    Cfg["Operation defaults modality.image.* and<br/>modality.ocr,<br/>concurrency and retention limits"]
  end
  subgraph MEM["Modality memory (not persisted)"]
    Idx["client_task_id index"]
    Run["Running work: tokens, poll loops, child processes"]
    RT["Realtime sessions: connection_id, owner connection, channel"]
    Av["Availability snapshot per category and dimension"]
  end
  Mod["Modality"] -->|"atomic replace under per-task lock"| Rec
  Mod --> In
  Mod --> Res
  Mod -->|"one work directory per job"| Work
  Mod -->|"modality.configure via Settings owner write (CAS)"| Cfg
  Rec -->|"rebuilt on apply"| Idx
  Cfg -->|"read at use time"| Mod
```

Task records are the only durable state; the index is rebuilt from them on `apply`, and non-terminal records are settled by the startup rule (§4). Running work and realtime connections are never rebuilt. Modality settings, the operation defaults included, are business configuration ([ADR 002 D4](../../adr/002-plugin-scope.md)), written through Settings typed operations into the `modality` business source under the schema Modality declares: a change is a data update with a notification, read at the next use, never a reload (A16). The set of adapter plugins is structural configuration in loader rows. An adapter may provide one `modalityAdapter` copy per catalog provider it serves, at that provider's id, and a family copy that serves any provider without one; Modality reads the two on every call without declaring a dependency (§1, A.2). A task's `node` names the node its executor runs on (A15); OCR runs on the control node, and a task naming another node fails `node_unavailable` because no other node's HostPlatform is reachable. No Timeline state, no `StateCell`; ordering of competing writes uses the record `revision` under the per-task lock.

The `defaults` member holds one entry per operation key, each a Provider model reference. Image operations use per-operation keys and have no category fallback in this design; the `modality.` prefix names the setting, not another nesting level:

```json
{
  "defaults": {
    "modality.image.generate": {"providerId": "openai", "modelId": "gpt-image-2"},
    "modality.image.edit": {"providerId": "openai", "modelId": "gpt-image-2"}
  }
}
```

## 3. Flows

### 3.1 Submit, wait and retrieve (`dimcode image generate`)

```mermaid
sequenceDiagram
  participant C as CLI
  participant R as Rpc
  participant D as Modality
  participant P as Provider
  participant A as Adapter
  participant S as pluginFiles
  C->>R: modality.task.submit with inline files
  R->>D: call
  D->>P: check model (explicit or operation default from settings), resolve connection
  D->>S: write record queued rev 1 and input files
  D-->>C: task
  D->>S: write running with resolved executor
  D->>A: submit(job, connection, cancel)
  A-->>D: remote_handle
  D->>S: write remote_handle
  C->>R: modality.task.wait
  A-->>D: output files and data
  D->>S: terminal write under lock, revision compared
  D-->>C: task succeeded
  C->>R: modality.task.result chunks
  C->>C: write --out file
```

The CLI reads inputs and writes outputs itself; Modality writes only inside its storage root (A7).

### 3.2 OCR on the control node

```mermaid
sequenceDiagram
  participant C as CLI
  participant D as Modality
  participant H as HostPlatform of the control node
  participant E as helper of the resolved target
  C->>D: modality.task.submit ocr.recognize
  D->>D: read the target's description (A.2)
  D->>H: spawn the description's executable and args (confined)
  H->>E: run
  H-->>D: result.json, text.txt, page-NNNN.png (layout)
  D-->>C: task succeeded with data.pages
```

Modality has no Session, so OCR runs on the control node. The `node` parameter and `node_unavailable` stay in the contract: a task that names a node other than the control node fails `node_unavailable`, because no other node's HostPlatform is reachable.

An OCR target is a host target: `local/apple-vision`, the build's own helper, or `local/pp-ocr`, a helper a process plugin supplies (A.2). Modality starts either the same way: it reads the target's description — the executable, its arguments and the paths it must read — and starts it through HostPlatform's confined spawn (§7, A.14); its artifacts and parameters are in A.1 and A.2. Modality names no product executable of its own: the description is the target's, and the Apple Vision target's description is the build's.

### 3.3 Realtime connection

```mermaid
sequenceDiagram
  participant C as CLI connection
  participant R as Rpc
  participant D as Modality
  participant A as Adapter
  C->>R: modality.realtime.open
  R->>D: call with connection notification sink
  D->>A: realtimeOpen(connection, params, cancel)
  A-->>D: channel, transport, connection?
  D-->>C: { connection_id, transport, connection? }
  C->>R: modality.realtime.send frame
  A-->>D: provider event
  D-->>C: modality.realtime.event notification, opening connection only
  C->>R: modality.realtime.close
  D-->>C: modality.realtime.ended notification { connection_id, reason }
```

A session ends on `close`; when the opening client connection ends, silently, because nothing can be written to it; when the provider ends it; at a direct connection's `expires_at`; after 10 minutes without a `send` or a provider event (A9); on Modality unload, reported best-effort as `unloaded`; and on process exit. A slow client is disconnected by the transport's held allowance, and its sessions end with it. A session has no task record, is never stored and is never resumed after a daemon restart. Frames are bounded: a `send` of more than 1 MiB of decoded data fails `invalid_input` and the session stays open, while a provider message over the socket's own limit, the WebSocket library's default, is a socket failure that ends the session with `ended {reason: "error"}`. At most four sessions are open per process; `open` past it fails `realtime_limit` before any provider call. `send` and `close` from a connection other than the opening one answer `not_found`.

### 3.4 Capability listing and default model

`dimcode modality` and the Web settings page call `modality.capabilities`, which returns every category and operation with its availability reasons, selectable options, the persisted default and the model a task or consumer would use now. Nothing is hidden and there is no `--all`. Each unavailable category or operation is shown with its reason per dimension, for example "not in this build", "Apple Vision needs macOS 12 or later on Apple Silicon", "the PP-OCR plugin is not running", "the PP-OCR plugin needs an update", "no adapter", "not configured", "no adapter for the configured model" (decision E16). The last is derived from business configuration Modality has adopted (the default in the `modality` settings document or an explicit model, and its Provider connection) against the adapters Modality can resolve (§9.1).

The image operations are the first implementation slice, and the product build now ships an adapter for part of it: the built-in `dim-modality-aimux` adapter (A.2) serves `generate` and, where the provider's package reads an edit's input files, `edit` through aimux, and `enhance` remains an adapter operation no build serves, so it reports `unavailable` with an `adapter` reason. Availability is a property of the runtime and is answered per model: `available` is true once the adapter is installed, and `operations` decides what it serves for the model a task names. The built-in family copy answers image `operations` for the bundled catalog providers listed in A.2. A created provider whose UUID has no provider copy still resolves the family copy, and that copy's `operations` answers by the model's protocol family (A.2): a model routed to the OpenAI-compatible family is served, and a model routed outside it reports the `adapter` reason. A resolved adapter that serves none of the models Provider lists is not a missing adapter and says so: the image operations keep the `adapter` dimension with "the adapter serves no image model Provider lists", and their options are the declared models, each `available: false` with the reason no adapter runs it, so an option never claims a run its operation refuses. `understand` resolves the target for its Session consumer (§9.4). Configurability is a property of settings: `configure` accepts a default for every A.1 operation that has a default key whenever the model is in that operation's options, served or not, so defaults can be persisted before a runtime lands; the saved default then reads `available: false` with its reason, and an operation this build cannot run keeps `available: false` with its `build` or `adapter` reason. A host target is the exception: it is configurable only while it can run here (A.2.1). Flow tests configure the fixture adapter to serve the adapter operations they exercise, and the end-to-end flows run the built-in adapter against a stub provider.

When Modality resolves no adapter for any Provider candidate, the image task operation, its declared options and any default among those options all report `adapter` with "No image adapter in this build".

Availability names the missing fact, not its nearest symptom. An adapter declares the categories it implements through `categories` (A.2), independent of any model. A category no resolved adapter declares reports `build`; the music, audio, asset and motion categories have no implementation at all. A category an adapter declares but no Provider model serves reports `configuration` with "No configured model serves `<category>.<operation>`"; the ChatGPT plan preview names its own missing image generation when it is the only configured Provider (#1929). Candidate models whose provider binding does not serve the operation report `adapter` with "No available adapter serves `<category>.<operation>`". The image operations keep the wording above and the rule in the preceding paragraph: an image operation with no image adapter in the build reports `adapter` with "No image adapter in this build", while an image operation no Provider model declares reports `configuration`.

Realtime options follow Provider's transport declarations: the list is not narrowed through the resolved adapter's `operations`, so a specialized provider copy that does not serve realtime leaves a declared model in it. Each model's availability still comes from its own binding, live and serving that exact operation; the model stays listed `available: false` with that binding's reason, and `realtime.open` refuses it as `unavailable`. Resolution does not retry the family copy when a present provider copy lacks an operation. With no declared realtime model at all, an implemented realtime category reports `configuration`; once any realtime candidate exists, an operation no candidate's binding serves keeps the `adapter` dimension naming the operation, while a binding that serves it but is unavailable reports `runtime`.

`dimcode modality set-default image.generate <provider>/<model>` and the Web page call `modality.configure`, which validates the model against the operation's options (A.3). A Provider model offered for the operation can be saved with `available: false`. An OCR host target must be able to run on this host (A.2.1). It then writes the operation key in Modality's own `modality` settings document through its owner write (Settings CAS). `model: null` clears that key. The reply is the same snapshot `modality.capabilities` returns, including the new `revision`, so a client applies it without a second read.

A task uses the explicit `model` in the request, then the persisted default for the operation key if no model is given. With neither, automatic resolution uses Provider's global default selection when it is an available option for the operation. Otherwise it uses the first available option. For adapter-backed operations, the options follow the order of Provider's modality declarations (§9.2). An explicit model or a persisted default that is no longer selectable fails the task (`model_unavailable` or `default_unavailable`); an operation with no available adapter for the resolved model fails `unavailable`. Modality never substitutes another model. Only an absent default reaches automatic resolution, so clearing a default restores it. The resolved model is written into the task record and does not change when the default changes later.

`image.understand` uses the same resolution but has no task: Modality exposes the effective target in `modality.capabilities` and through `modalityTargets`. Its Session consumer is [ImageUnderstanding](ImageUnderstanding.md), which resolves the target per tool call (§9.4), independently of the conversational model.

The `modality` source is user scope only: operation defaults belong to the user, not a project. A missing source reads as empty defaults. The methods are additive protocol-v3 management methods; an older daemon answers `unknown_method` and a client shows the category unavailable. The legacy product's `modality-settings.json` is not imported; a later migration would be its own change. Provider records, model descriptors and the chat default selection are unchanged; Modality stores no Provider or Session state and writes no Timeline event.

## 4. Timing and conflicts

Modality is not branch work: turn and branch facts never affect tasks. Races are decided by the task record `revision` under the per-task lock.

Startup recovery reports completed listing, record reads, settlement and retention removals as real opening progress under the [startup inactivity contract](../rutis-usage.md#a3-settled-questions). A large task store can take multiple intervals to recover; a blocked operation still consumes the existing inactivity bound. This adds no heartbeat, service or durable event.

```mermaid
sequenceDiagram
  participant C as Client
  participant D as Modality
  participant A as Adapter
  participant S as Task record
  Note over C,S: Case 1, cancel races completion
  C->>D: modality.task.cancel
  A-->>D: output ready
  D->>S: first terminal write holds the lock and wins
  D->>S: second write sees a terminal revision, discarded, its files removed
  Note over D,S: Case 2, reload or restart with a running provider task
  D->>S: apply reads records
  alt running with remote_handle and its adapter available
    D->>A: wait(handle) observation only, never resubmit
  else queued, host task, or no handle
    D->>S: interrupted, did not survive recovery
  end
```

The adapter row holds for every adapter copy; the other rows hold today.

| Scenario | Outcome | Owner |
| --- | --- | --- |
| Adapter plugin reloads | Modality never reloads with an adapter. A running adapter call may be interrupted; its task becomes `interrupted` and is never resubmitted. New calls resolve the model's provider copy and then the family copy, so a reload affects only the operations that adapter served. Tasks with a handle resume polling only through their recorded copy, never another copy; realtime connections close | Modality |
| Modality reload | `modality.*` returns `unknown_method` until Modality is active again, and Rpc does not reload; in-flight calls follow the [methods](../contracts/session-boundary.md) contract; disposer cancels local work, terminates running OCR helpers, closes realtime connections, writes `interrupted` for host tasks and tasks without handle | Rpc, Modality |
| Settings change | Read at next use; availability recomputed; existing tasks keep their resolved executor; no reload | Modality |
| Duplicate `submit` with the same `client_task_id` | Existing task returned | Modality |
| Client detach while waiting | Task continues; that client's realtime connections close | Modality |

Full table in Appendix B.

## 5. Context mapping

The Session tool (A.3.1) makes a task visible to a model as an ordinary tool call and its result. The result's text names the task id, its state, the executor, the result files' names, media types, sizes and real paths, and bounded transcription or OCR text; `structuredContent` carries `{ taskId, state, files: [{ name, mediaType, bytes }] }` for a client that does not parse the text. Neither is a Session source and nothing is copied: a result file becomes a Session file only when a client imports it ([Session sources](../appserver/session-sources.md#committed-representation-and-compatibility)). No image block reaches the context, and the model never sees another Session's records, progress or diagnostics. Availability and defaults reach the model only through the tool's `capabilities` reply. Compaction, child branches and non-interactive Sessions are unaffected.

## 6. Interfaces (summary)

| Interface | Kind | Purpose |
| --- | --- | --- |
| `modality.capabilities` | Management method | Every category and operation with availability reasons, selectable options, persisted default, effective model and settings revision |
| `modality.configure` | Management method | Validate, then set or clear one operation default in Modality's `modality` settings document (owner write, Settings CAS); returns the new snapshot |
| `modality.task.submit/status/list/wait/cancel/result` | Management methods | Task lifecycle; chunked binary result retrieval |
| `modality.realtime.open/send/close`, `modality.realtime.event`, `modality.realtime.ended` | Management methods and connection-bound notifications | Realtime sessions |
| `modalityTasks` | Process service, no key | Same operations as the task methods, for other process plugins |
| `modalityTargets` | Process service, no key | One operation's resolved target for a process consumer, or the reason it is unavailable (§9.4); no task, no credential |
| `modalityAdapter` | In-process Rust binding (A.2), process service, a provider copy at the provider id and the family copy; read per call without an adapter dependency (§1, A.2) | Provider-executed categories |
| `ocrHelper` | Process service, no key, provided by a plugin's process row; Modality reads it per call (§9.1) | The description of the `local/pp-ocr` target: executable, args, read paths (A.2.1) |
| `modality` settings document | Business configuration (Settings source, schema declared by Modality, written through Settings typed operations) | Operation defaults, limits; read at use time |
| `dimcode modality`, `image`, `video`, `speech`, `music`, `audio`, `asset`, `motion`, `ocr`, `realtime` | CLI | Thin clients of the methods |

Details in Appendix A.

## 7. Security

- All `modality.*` methods are management methods (they spend provider credit and run host processes): only a process plugin provides them, and they are never served to paired remote devices ([methods](../contracts/session-boundary.md)); RemoteGateway never serves them.
- The authenticated loopback Web entry serves `modality.capabilities`, `modality.configure` and `modality.task.status/list/wait/cancel/result`. Browser task submission and result-to-Session transfer use the [Web file HTTP API](../web-workspace.md#modality-file-http-api). Source-path export is a trusted local/host operation.
- Credentials are resolved by Provider per call; never in records, results, diagnostics or errors.
- The Apple Vision helper is this build's own `dimcode` executable, started by Modality through HostPlatform's confined spawn: the input readable; the task's work and temp directories and the OCR cache writable; no network; a timeout and output caps (A14). Its path is the running binary, never request data.
- A plugin-supplied OCR helper is started from that plugin's description (A.2): the executable, its arguments and its read paths come from the plugin's process service, never from request data. Modality adds the task's input to those read paths and makes the task's work directory the helper's only write path; no network; `SystemServices::None`; the operation's timeout and output caps (A14).
- A platform without confinement — Windows, and Linux without `bubblewrap` on the captured `PATH` — runs the helper unconfined, as agent commands do there; the task's executor records `confined: false` (A.4, A14).
- Inputs are size-checked and imported into the task directory before submission succeeds; OCR helpers and provider adapters read the owned copy. Modality never writes outside its storage root; files are owner-only.
- Realtime events go only to the opening connection.

## 8. Rule check

Rules: [principles §1 and §4](../../architecture/rust-agent/principles.md), [ADR 002](../../adr/002-plugin-scope.md) D1–D5.

| Rule | How this document complies |
| --- | --- |
| §4.1 Command events for state owned by others | Modality changes only its own task records; operation defaults are Modality's own business configuration, written through Settings' typed owner write (CAS) on its `modality` source, with no Timeline. |
| §4.2 No withdrawal after handover | Not applicable: Modality hands no Timeline object to another module; a task's terminal state is decided once under its lock. |
| §4.3 Intervene before a write only through before callbacks | Not applicable: Modality registers no before callback and adds no check at a Session or RPC entry; it validates only its own method parameters. |
| §4.4 Core mechanisms carry no business meaning | Modality asks no change of Timeline, Dispatcher or Rpc; Provider holds no per-consumer keys; Modality passes the model explicitly. |
| §4.5 Read the whole batch before deciding | Not applicable: Modality reads no Timeline event. |
| §4.6 Model context only from handed-over events | The Session tool's call and its text result are the only model-visible facts; Modality itself writes nothing to context, and a result reaches a model as the tool result's text and paths (A.3.1). |
| §4.7 Plugins interact only through public events and services | Modality uses Provider, Settings, `pluginFiles`, HostPlatform, the `modalityAdapter` copy of the model's provider and then the family copy (§1, A.2), and the `ocrHelper` service a plugin provides, all through their public services only. |
| §4.8 Generic requirements to mechanism owners | Provider's selectable-model read and Provider's non-conversational connection are raised in §9. The adapter lookup needs no mechanism change (§9.1). |
| §4.9 Only facts later decisions use enter the Timeline | Modality writes no Timeline event; task records stay in `pluginFiles`, the operation defaults and other settings in its Settings business source. |
| §1 Capability and App Server boundary | Modality is a process plugin, not a Capability; its business code lives in its own package, and the App Server only dispatches the namespace it registers with `managementMethods`. Its Session part contributes a tool and owns no modality state (A.3.1). |
| ADR 002 D1 Scope follows the owner | Tasks and provider connections are shared across Sessions, so Modality is process-scoped; the tool part has no state of its own and reads the owner through `modalityTasks`. |
| ADR 002 D2 No wiring modules | Adapter lookup is a read at the model's provider copy and then at the family key (A.2); this design adds no wiring module. |
| ADR 002 D3 Dependencies follow scope | All dependencies are process services. Adapters are read per call at the model's provider copy with the family copy behind it, so a missing adapter affects only its operations. |
| ADR 002 D4 Structural and business configuration | Adapter plugins are loader rows; the operation defaults and the limits are business configuration in the `modality` source, written through Settings and read at use time. |
| ADR 002 D5 Language-neutral contracts | `modalityTasks` and the methods are given in neutral form. `modalityAdapter` is not, while its calls carry `ModalityConnection` (§9.3, [#1613](https://github.com/arcships/dim/issues/1613)): the service has no wire form until Provider exposes an execution operation, so Appendix G is its binding today. |

## 9. Requirements raised to mechanism owners

Rules: [principles §4 rule 8](../../architecture/rust-agent/principles.md). Each entry states the problem, the existing mechanisms considered, the generic capability, the impact on ordering and reload, and the owner/issue.

| Requirement | Owner | Five items |
| --- | --- | --- |
| Services imported from a peer node stay registered while the link is down and fail calls with `node_unavailable` | rutis, [#5](https://github.com/arcships/dim/issues/5) | [ExternalAgent §9](ExternalAgent.md#9-requirements-raised-to-mechanism-owners) |
| Runtime services exposed by name to non-Rust plugins | runtime, [#4](https://github.com/arcships/dim/issues/4) | [session access §9](../contracts/session-access.md#9-requirements-raised-to-mechanism-owners); needed only for a TypeScript implementation of Modality |
| Provider read-only contract for selectable models and declared capabilities | Provider, [#790](https://github.com/arcships/dim/issues/790) | [§9.2](#92-provider-read-only-contract) |
| Provider non-conversational connection | Provider, [#799](https://github.com/arcships/dim/issues/799) | [§9.3](#93-provider-non-conversational-connection) |
| Session image-understanding consumer of `modality.image.understand` | Modality provides the target read; Agent/Prompt owns the consumer, [#798](https://github.com/arcships/dim/issues/798) | [§9.4](#94-session-image-understanding-consumer) |

The Settings business source and the `pluginFiles` supplement are changes to other plugins, listed in [overview Appendix B.2](../overview.md#b2-app-server-process-plugins).

### 9.1 Per-task adapter lookup

**Withdrawn: the runtime already provides it.** The requirement was a per-call resolution of a process service that does not gate the consumer and creates no reload relation. The runtime's optional read at an explicit key does exactly that, and Dim already places several copies of one contract at dynamic keys — a Session's `McpServer` and a skill `Contribution` ([rutis usage §3.5](../rutis-usage.md#35-how-each-runtime-resolves-a-name)). Naming each copy by the provider it serves also removes the one thing the requirement added, enumerating the active providers: Modality always knows the provider of the model it is routing and never needs a list. §1 and A.2 state the resulting contract; no runtime or rutis change is raised.

Adapter capability derivation uses the selected copy's `available` and `operations` (A.2). The separate `ocrHelper` read is also optional per call: a missing, Pending, Failed or reloading helper hides only its target, without gating or reloading Modality (A.2.1).

### 9.2 Provider read-only contract

- **Problem.** `modality.capabilities` must compute `options` and automatic resolution from the models Provider can select. Provider's model-selection port resolves one model, and the catalog reads are client management methods, so a process owner cannot enumerate the selectable set with its declared capabilities.
- **Existing mechanisms.** The single-model selection port cannot filter by an operation's capability. A new client method would expose management to the owner and duplicate the catalog. The Provider-side read-only contract is tracked separately by [#790](https://github.com/arcships/dim/issues/790). Delivered: the process host port `SelectableModelsHost` in `dim-agent-capabilities`, provided by Provider and by the configured model profile, whose `selectableModels` read enumerates the models execution would accept with their declared capabilities.
- **Needed capability.** That read is shaped for execution: a model without a `text` modality, a non-chat model and a model whose text limits are undeclared never appear, so the image, video, speech, music, audio, asset, motion and realtime models Modality routes to are all missing. Provider adds one read to the same port, `selectableForModality`, returning each model it would select for a non-conversational use with the `<category>.<operation>` ids its catalog entry declares and the `ModelProtocol` of the route the catalog resolves it to, which a protocol-family resolution dispatches on (A.2). It applies the same provider, account, model, route, credential and status rules as `selectableModels`, without those three chat requirements.
- **Ordering impact.** Read at each `capabilities` call and task submission; no reload and no Timeline.
- **Owner/issue.** Provider, [#790](https://github.com/arcships/dim/issues/790) and this change.

### 9.3 Provider non-conversational connection

- **Problem.** Image generation and editing adapters need a model's endpoint, protocol and credential material per call. Provider resolves connections only for a `ModelRequest`.
- **Existing mechanisms.** `ProviderConnectionResolver` is tied to `ModelRequest`; adapters cannot own Provider credentials, and Modality must not store them.
- **Needed capability.** A per-call resolution of a model's non-conversational connection, owned by Provider, used only for that call and never persisted or returned to a client. Provider defines the contract on its own page ([provider management §3.6](../appserver/provider-management.md#36-selectable-models-for-process-owners)): the input, the reply, the selectability and credential rules, and the lifetime. The port is `ResolveModalityConnection` and `ModalityConnectionHost` in `dim-agent-capabilities` with `ModalityTarget` carrying the model identity and the operation; Modality resolves it per adapter call (`submit`, `wait`, `cancel_remote`) and passes the connection to the adapter. Adapters call it and hold no credentials.
- **Ordering impact.** Resolved at submit; no reload; credentials never enter task records, results, diagnostics or errors.
- **Owner/issue.** Provider, [#799](https://github.com/arcships/dim/issues/799).

### 9.4 Session image-understanding consumer

- **Problem.** The Session image-understanding consumer needs Modality's current operation target, independently of the conversational model.
- **Existing mechanisms.** `session.model.update` and Prompt's adopted configuration choose the conversational model, not the image-understanding target. Choosing in the browser would be the browser-only default the requirement excludes.
- **Needed capability.** The Session image-understanding path resolves its model through Modality's `modality.image.understand` default (explicit → default → automatic), or an equivalent typed handoff. The handoff is one typed read: the process service `modalityTargets` answers the target one operation resolves to now, or the reason it is unavailable, with `modality.capabilities`' own precedence and reason vocabulary, per call, without gating or reloading Modality and without returning a credential. Modality owns and provides that read (its process service, its scope); the consumer is [ImageUnderstanding](ImageUnderstanding.md), which owns the tool and its request.
- **Ordering impact.** Per tool call; no new event type (ordinary tool-call and tool-result facts); no reload.
- **Owner/issue.** Modality provides `modalityTargets`; the Agent/Prompt owner owns the consumer, [#798](https://github.com/arcships/dim/issues/798).

## Appendix A. Interface details

### A.1 Categories and operations

| Category | CLI | Operations | Input | Result | Executor | Default key |
| --- | --- | --- | --- | --- | --- | --- |
| `image` | `image` | `generate`, `edit` (image, optional mask), `enhance` (`upscale`, `restore`, `denoise`, `sharpen`, `remove_background`, `colorize`), `understand` (image; selection only, consumer is the Session image-understanding path) | prompt, files; image for `understand` | image files; text for `understand` | Provider | `modality.image.generate`, `modality.image.edit`, `modality.image.enhance`, `modality.image.understand` |
| `video` | `video` | `generate`, `edit`, `enhance` | prompt, files | video file | Provider | `modality.video` |
| `speech` | `speech` | `synthesize`, `transcribe` | text or audio | audio file; or `data: { text, segments: [{ start_ms, end_ms, text }] }` plus `transcript.txt` | Provider | `modality.speech.synthesize`, `modality.speech.transcribe` |
| `music` | `music` | `generate` | prompt | audio file | Provider | `modality.music` |
| `audio` | `audio` | `generate` | prompt | audio file | Provider | `modality.audio` |
| `asset` | `asset` | `generate` | prompt, optional images | 3D file | Provider | `modality.asset` |
| `motion` | `motion` | `generate` | prompt | motion data file | Provider | `modality.motion` |
| `realtime` | `realtime` | `voice`, `transcribe`, `avatar` | — | session | Provider | `modality.realtime` |
| `ocr` | `ocr` | `recognize` | image or PDF | `data: { pages: [{ page, text? }], textTruncated? }`, whose page texts stay within 1 MiB and whose later pages carry only `page`; `result.json`; `text.txt`; in `layout` mode `page-NNNN.png` per rasterized page | Host helper (`local/apple-vision`, or a target a plugin supplies) | `modality.ocr` |

Image understanding is an image operation whose default is resolved by Modality (`modality.image.understand`). Its consumer is [ImageUnderstanding](ImageUnderstanding.md), through the typed handoff in §9.4. Image operations use per-operation keys and have no category fallback in this design; other categories resolve a per-operation key before their category key (A3). Operation parameters beyond the input are declared by each adapter and validated at submission (A4); a host operation declares its own: `ocr.recognize` accepts `params.outputMode`, `"text"` (the default) or `"layout"` (A.2). The CLI types exactly the inputs A.1 declares — the prompt or text, the input files, `image edit --mask` (an input file whose name is `params.mask`) and `image enhance MODE` (`params.mode`) — and takes every other parameter as `--param KEY=VALUE`.

The canonical capability id of an operation is `<category>.<operation>`, for example `image.generate` and `realtime.voice`; Provider's `modalityCapabilities` declarations use the same strings, and the snapshot carries the two fields rather than repeating the id. There is no alias (`image.read` is not one) and no id for a realtime sub-call: `open`, `send`, `close` and `event` are methods, and `realtime.voice`, `realtime.transcribe` and `realtime.avatar` are the realtime capabilities. This build serves `realtime.voice` through the built-in adapter; the other two report the `adapter` dimension, and their detail names the operation, as "No available adapter serves realtime.transcribe".

### A.2 Adapters and OCR

Service `modalityAdapter`, scope process, has two levels of copy: provider copies keyed by provider id and a family fallback for providers whose copy cannot be read. Modality reads the model's provider copy first, then the family copy, without declaring an adapter dependency. A missing, Pending, Failed or reloading provider copy can therefore fall back; if neither read returns a copy, the affected operations are unavailable and Modality stays Active. Each key has one binding. A duplicate provider key fails the adapter row that tries to bind it; a required row's failure fails assembly, while an optional row's failure stays local. The built-in provides only the family copy, leaving provider keys free for specialized adapters.

The connection-bearing calls carry credential material for one call, not serializable data, so media adapters are in-process Rust bindings. A foreign-language adapter serves no media operation until Provider exposes an execution operation ([provider management §3.8](../appserver/provider-management.md#38-media-execution-for-adapters), [#1613](https://github.com/arcships/dim/issues/1613)). The selected copy's `operations` decides whether it serves an operation; a present provider copy that lacks it does not trigger family fallback. `categories` is the model-independent declaration availability reads: it separates a category this build implements from one it does not, while `operations` remains the per-model answer. Cancellation drops the call (or sends the binding's cancel request), and the adapter stops local work. Errors are data `{ code, message }`, with `code` one of `invalid_input`, `unavailable`, `provider_error`.

| Method | Kind | Request | Reply |
| --- | --- | --- | --- |
| `available` | sync | `{}` | `{ available: bool, reason? }`; read at each use, no reload on change |
| `categories` | sync | `{}` | `[category]`: the A.1 categories this adapter implements, independent of any model; the availability classification reads it (§3.4) |
| `operations` | sync | `{ model: {providerId, modelId}, protocol }`; `protocol` is the resolved connection's `ModelProtocol` when the caller knows the route, absent at startup recovery | `[{ category, operation, params_schema }]` |
| `submit` | async | `{ job: Job, connection: ModalityConnection }` | `{ remote_handle? }` |
| `wait` | async | `{ task_id, remote_handle?, connection }`; progress as `{ fraction?, message? }` notifications on the call | `{ files: [{ name, media_type, path }], data? }`; `path` inside the job's work directory |
| `cancelRemote` | async | `{ remote_handle, connection }` | `{ outcome: "cancelled" \| "unsupported" \| "already_finished" }` |
| `realtimeOpen` | async | `{ connection, params }`; provider events as `{ channel_id, event }` notifications on the call until closed | `{ channel_id, transport, connection? }`; `transport` is `relay` or `direct`, and `connection` is a `direct` session's short-lived provider material, `{ kind, url?, token?, offer?, ice_servers?, expires_at? }` |
| `realtimeSend` | async | `{ channel_id, frame: { kind: "text" \| "audio" \| "control", data } }` | `{}` |
| `realtimeClose` | async | `{ channel_id }` | `{}` |

`Job` is `{ task_id, category, operation, model: {providerId, modelId}, params, files: [{ name, media_type, path }], work_dir }`. Every input's `path` is the absolute path of the file Modality stored at `modality/tasks/<task_id>/input/<name>`. A `node_path` source is opened once without following a final symlink, bounded by the submission budget, copied through `pluginFiles`, and hashed while copying. Source removal or replacement after submission cannot change the accepted input. `work_dir` is the task's `modality/tasks/<task_id>/work` directory, created before the call; every result file resolves to a regular file inside it. The `connection` a call carries is `ModalityConnection`, the Rust shape Provider's non-conversational connection resolution returns (`kind`, `provider_id`, `model`, endpoint and credential material, and the catalog entry's `realtime: { protocol, path }` declaration for a `realtime.*` use). It is not data: it is passed by value for one call, never stored, logged, returned or serialized, which is why the adapter service is in-process today (A.2, [#1613](https://github.com/arcships/dim/issues/1613)). The declaration is Provider's read of the entry's `metadata.raw.realtime`; a model whose entry declares none, and a configured-model profile, which never carries one, is refused `unavailable` with "The model declares no realtime transport" before the adapter is called. The relay takes the socket URL from the connection's base URL, the declared `path` and the model id, so the path is declared by the catalog entry and never derived.

The product's built-in adapter is the `dim-modality-aimux` crate: aimux vocabulary stays inside the adapter. It serves `image.generate`, `image.edit`, `video.generate`, `speech.synthesize` and `speech.transcribe`, bound by catalog provider id, and `realtime.voice` for any model whose entry declares the openai-realtime transport: a realtime session is built from the connection, not from a vendor row. The relay connects to the connection's base URL with the declared path and the model id as its query, `http` and `https` becoming `ws` and `wss`; it sends the connection's headers and its bearer, connects through the connection's proxy, writes text frames as JSON and audio frames as the decoded bytes, and ends the session on a provider close, a socket failure or a frame it cannot write within ten seconds. It carries no control frames; those belong to a `direct` transport. A row exists for each bundled catalog provider whose media models an aimux vendor package executes (openai, google, xai, grok-build, elevenlabs, fal, deepgram, assemblyai, cartesia, gladia, groq, replicate, stability-ai, recraft, black-forest-labs, luma-ai, runway, kling, hume-ai, mistral-ai, rev-ai, minimax, minimax-cn, minimax-coding-plan, minimax-cn-coding-plan, bytedance); the other bundled vendor-role providers have no rows and serve no media operation. Each row serves only what its package implements, and a row that does not serve the asked operation refuses it; nothing falls back from a row. The four MiniMax rows narrow per model: their aimux provider routes the native H3 media ids — `MiniMax-H3`, `MiniMax-H3-Highspeed`, `MiniMax-H3-Lite` and `MiniMax-H3-Max` for video, `MiniMax-H3-Image` and `MiniMax-H3-Image-Highspeed` for image — to the package and falls every other id back to the OpenAI-compatible base preset, which would execute it with real credentials, so the rows answer available for the native ids and refuse every other one, the legacy `image-01` and `video-01` included (#1928). Their catalog auth carries the credential as an `x-api-key` header while the package sends a Bearer token, so the provider construction bridges the value across — same source, same request, and the header never joins it on the wire. The bytedance row's package takes any model id as the relay aliases show it needs no narrowing. A provider whose id names no row falls back to the family only when the whitelist admits it: a created provider's canonical lowercase UUID, the Dim account relay (`dimcode-api-oauth`), or one of the two aggregator gateways this build carries contract tests for (`aihubmix`, `zenmux`). Every other rowless bundled id reports the `adapter` reason for its media models whatever they declare: the vendors behind those ids document neither the endpoints nor the response shapes the compatible packages can consume, so a model listed available there could bill a request whose result never reads back. An admitted provider resolves by the model's protocol family, which the selectable-modality snapshot carries per model and every adapter call carries from the connection's resolution: a model routed to the OpenAI-compatible family is served — video generation and the image operations through the openai-compatible package, speech synthesis and transcription through the openai one, which is the only aimux package that serves them for this family — and a model routed outside it carries no media binding and reports the `adapter` reason. The fallback answers per model as well as per family: a video generation model whose id names the Ark word family — `seedance` or `doubao-seedance` as a word after the provider-resolution splitting — binds to the bytedance package on the Dim account relay alone (#1927), because the Ark video API is a different route from the compatible family's `/videos` (`/contents/generations/tasks`, an asynchronous task the package creates and polls, and the relay's ids are the aliases the package accepts); on aihubmix, zenmux and a created provider the same ids are refused by operations and submit alike, because nothing there documents the Ark wire shape. An image model whose id names the Seedream word family — `seedream` or `doubao-seedream` as a word after the same splitting — is refused by operations, submit and wait alike on every rowless provider, because a Seedream endpoint answers image URLs by default while the compatible package reads inline `b64_json` alone; the bytedance vendor row is its per-model route, and the relay keeps its OpenAI image package (#1927). On a created provider's UUID an image model whose id starts with `gpt-image-` or `chatgpt-image-` after the vendor namespace is refused on the whole image operation — operations, submit and wait alike — because a bare UUID carries no verified response contract: the binding strips `response_format` for those ids, so a gateway that answers image URLs by default would bill a generation whose answer never reads back, and nothing distinguishes it from a passthrough that answers bytes. The two whitelisted gateways answer one check more: a cataloged image entry is refused unless its endpoint documentation proves the inline shape — an id starting with `gpt-image-` or `chatgpt-image-` after the vendor namespace, whose models answer base64 by the OpenAI Image API both gateways pass through, or one of the aihubmix entries whose published endpoint schema (`/call/schema/models/{id}/endpoints`) lists `response_format` with the inline value for `/v1/images/generations` — and an entry the gateway's own schema service answers `model_not_found` for is refused whatever its family documents. An entry that verifies neither — a schema listing `url` alone, no `/v1/images/generations` endpoint, no documented schema at all, or zenmux's non-prefixed rows, which no public schema describes — lists unavailable with the `adapter` reason, because a model listed available there could bill a generation whose answer never reads back. The relay's image generation is the one exception: its gateway answers the OpenAI Image API itself, so the image operations stay on the openai package for it, and the adapter does not automatically retry the relay's image requests because a failed response can follow the start of a paid job. The compatible image binding asks its gateway for the same inline bytes by default — the call sends `response_format: "b64_json"` through the provider options, and a model id starting with `gpt-image-` or `chatgpt-image-` after the vendor namespace sends nothing because those models answer inline bytes without the field. The inline format is the only `response_format` a caller may pass on this binding, whichever spelling carries it: any other value is an answer shape the package cannot read, so operations refuse it as invalid input at submit, before any request — the same reason a caller cannot ask for `url` is why the word families above are excluded. On the same prefixed ids the accepted inline value is dropped with the default: a strict GPT Image endpoint rejects the field's presence, and the answer is the same bytes without it. An admitted gateway that ignores the field and answers `data[].url` alone despite its documented contract is still unreadable and reports no images after HTTP 200, a documented limitation until the upstream package learns to download image URLs. `openai-codex` has no row: the aimux codex package answers `NoSuchModel` for image models, so its declared image models report the `adapter` reason. `image.edit` is served only by a package that reads the bytes an edit sends: openai (and so the Dim account relay), google, fal, replicate and black-forest-labs do, while stability-ai, recraft and luma-ai serve `image.generate` alone; a package that reports no file input for a given model drops edit for that model too. xAI's image models report `adapter` because that package answers `NoSuchModel`, and its transcription and synthesis models are served. A created provider's declared media models are served or refused by the model's protocol family, per the fallback above. The other A.1 categories (music, audio, 3D asset, motion) have no rows and keep the `build` reason. Amazon Bedrock has no media declaration in the bundled catalog, so a Bedrock connection serves no media operation. `available` answers true once the adapter is installed; what it serves is answered per model by `operations`, so an unreachable endpoint is a call's failure, not a capability. Video is the one resumable operation: `submit` stores the provider's operation reference as the handle and `wait` polls it and streams the result to a file, so a restart resumes the same job instead of starting another; a job that has not settled one hour after its start fails `provider_error`, which keeps a never-settling job from holding a scheduler slot. The hour also bounds a status request in flight and the wait between polls, so a stalled request fails at the deadline rather than running out the connection's longer timeout. aimux exposes no cancel for a started video job, so `cancelRemote` answers `unsupported` and the provider job runs to completion and is billed on its side. An output file's media type is read from the returned bytes, so a provider that answers a format other than the requested one is recorded by what it returned.

`available` reports runtime availability without a reload (for example, a provider endpoint unreachable). An operation whose available adapters do not serve the configured or explicit model is reported as "no adapter for the configured model", and its submits fail `unavailable`. `image.understand` is not an adapter operation: it is served by a selectable vision model and is selection-only. OCR is not an adapter: it is a host task whose target is one of the host targets this build offers, `local/apple-vision` or `local/pp-ocr`, and both are started from a description the target publishes (A.2.1); when `local/pp-ocr` is not offered, it is not an option and `modality.ocr` still resolves `local/apple-vision`. A task naming a node other than the control node fails `node_unavailable`. `wait` names its job by `task_id`; when `submit` returned a `remote_handle`, the adapter may use it instead. `wait` with a stored `remote_handle` must work in a new generation; an adapter that returns no handle keys its own in-flight work by `task_id`, and only within one generation, so it cannot be resumed.

The helper is called with the target's description (A.2.1): its `executable` and `args`, followed by `--input <path> --artifacts <dir> --output-mode <text|layout>`. It prints one JSON line: `{"ok": true, "pageCount": N}` and exits 0 on success, or `{"ok": false, "error": {"code", "message"}}` and exits 2 for a typed refusal; any other exit is a failure. Its artifacts are `result.json`, `text.txt` (the document's `text`) and, in `layout` mode only, one `page-NNNN.png` per rasterized page. All names are single components, so `settle_output` needs no exception. `result.json` is `{ text, pageCount, pages: [{ page, text, width, height, imagePath?, regions: [{ text, confidence, polygon }] }] }`: `page` is 1-based, the same field and numbering as `data.pages`; `imagePath` names that page's image file and is absent in `text` mode, where a rasterized page's image is discarded; `regions` are present in both modes, with `confidence` in [0, 1] and each polygon inside the page bounds. The error codes are `invalid_input`, `encrypted_pdf`, `resource_limit_exceeded`, `local_runtime_unavailable` and `local_runtime_failed`. The input type is sniffed from the bytes, never from the declared media type. The limits are 500 pages, 25,000,000 pixels per page, 1 GiB of artifacts per task and 100 MiB of input; the artifact bound is charged as each file is written, so the directory never holds more than it. Modality builds `data.pages` from one streaming parse of `result.json`, never decoding the document's `text` member and keeping at most `MAX_DATA_TEXT_BYTES` (1 MiB) of page text; a page whose text would cross that budget keeps its number without a `text`, and `data.textTruncated: true` tells the client to read `text.txt` for the whole text. The daemon opens each artifact through the plugin files storage, whose walk never follows a link and accepts only a regular file, so a FIFO or a link left at an artifact name is refused rather than read; it counts each artifact when it is opened and refuses the task before copying the artifact that would pass the 1 GiB bound, discarding what it already published; at most one artifact is open per task, and a read never exceeds the length pinned when the file was opened.

#### A.2.1 OCR targets

Two targets share one contract. `local/apple-vision` is the build's own: its description names the product's own executable and the `ocr-helper` argument, so the executable is never request data. `local/pp-ocr` is supplied by a plugin: the plugin's process row provides the process-wide service `ocrHelper` (no key), and Modality reads it per call (§9.1) without declaring a dependency. While the service is absent — the plugin is not installed, or its row is off, Pending, Failed or reloading — the target is not listed and nothing else in Modality changes; a task already running keeps the description it read at its start. That description names a directory PluginManager keeps on disk until the process exits, so an update, a re-acquisition or a removal affects only later calls ([PluginManager §7](PluginManager.md#7-security)). If the copy is unreadable when the helper starts — for example, a user deleted it by hand — the spawn refuses the vanished path, the task settles `executor_error`, and its work directory is removed.

| Method | Kind | Request | Reply |
| --- | --- | --- | --- |
| `describe` | async | `{}` | `{ contract: 1, target: {providerId: "local", modelId}, executable, args, read }` or `null` |

`describe` returns the description or null. It is `async` and answers with a future, so starting it never blocks the calling thread. Before calling, Modality reads the service's declared method kinds: only a `describe` declared `async` is called; a service that declares it with any other kind is never called and reads as needing an update, because that package does not implement the contract's `async` method; a service that does not declare `describe`, or declares no methods, reads as absent. Modality waits at most 500 ms for the reply — the row already holds the value — and a reply that misses the bound, a failed call, or a call cancelled with its caller reads as absent: the target is not listed and an explicit submission fails `unavailable` with the one `runtime` reason "The PP-OCR plugin is not running". Giving up on the wait cancels the call and a late reply is discarded, so a stalled row leaves nothing behind. Modality reads it only where the OCR target matters: when it builds a snapshot or a `configure` reply (both carry every category, the OCR one included), for a submission that resolves to a host OCR operation, and at the start of an OCR task. Another category's request, a realtime session and a non-OCR submission never call it. It never caches the description across calls and never stores it in the task record. `contract` is the helper-contract version the plugin implements: Modality offers the target only when it is `1`, its own version, and otherwise marks the target unavailable with the `runtime` reason "the PP-OCR plugin needs an update". `target` gives the model id the service provides (`pp-ocr`), so the target is `local/pp-ocr`; `executable` is an absolute path; `args` are the arguments that precede `--input`, each one argument; `read` lists absolute paths the helper must read — the canonical Node installation root and the plugin directory, each resolved through real paths — and Modality adds the task's input to them.

A task on a plugin-supplied target starts `executable args… --input <path> --artifacts <dir> --output-mode <text|layout>` through `HostPlatform::spawn_confined` with `Confinement { read: the description's read paths plus the input, write: [the task's work directory], timeout: 30 minutes, stdout_limit: 64 KiB, stderr_limit: 64 KiB, services: SystemServices::None }`. The helper writes its temporary files inside the artifact directory, because nothing else outside the work directory is writable. Its artifacts, JSON line, error codes and limits are the ones below; untrusted input is parsed only in that helper, never in Modality or the daemon, and Modality never names the engine — it reads the description and publishes what the helper wrote.

Targets by platform:

| Platform | `local/apple-vision` | `local/pp-ocr` |
| --- | --- | --- |
| macOS arm64 12+ | yes | yes |
| macOS x64 (Intel) | absent, `platform` | yes |
| Linux x64/arm64 (glibc) | absent, `platform` | yes |
| Linux x64/arm64 (musl) | absent, `platform` | yes |
| Windows x64/arm64 | absent, `platform` | yes |

`local/pp-ocr` is offered wherever the plugin's engine publishes a platform package and Node is available; a platform where the plugin is not installed, or its row is not serving, lists only `local/apple-vision`. `local/apple-vision` stays Apple Silicon only because its recognition path needs Apple Silicon I/O clients, and reports the `platform` reason elsewhere, as it does today. Modality reads only the `ocrHelper` service, so it cannot and does not tell "the plugin is not installed" from "its row is not serving": a persisted default naming `local/pp-ocr` while the target is not offered stays in the snapshot's options marked unavailable with the one `runtime` reason "the PP-OCR plugin is not running". `configure` accepts a target the snapshot currently offers and never answers `modality_unavailable`; an explicit model that is neither host target fails `model_unavailable`.

Text mode differs between the targets: `local/apple-vision` prefers a PDF's embedded text layer through PDFKit and recognizes only the pages it must, while `local/pp-ocr` has no native-text path and rasterizes every page, so the same PDF can yield different text. `text` joins page texts with one newline; `local/apple-vision` joins them with a blank line. Both obey the same limits and produce the same `result.json` shape.

### A.3 Methods

Namespace `modality`, registered with the process's `managementMethods` (declarations and `call` per the [methods](../contracts/session-boundary.md) contract); every method is a management method. `modalityTasks` (process, no key) is a data face: `submit`, `status`, `list`, `wait`, `cancel`, `export` and `result` carry the task methods' requests and replies, and `capabilities` answers the `modality.capabilities` snapshot at call time (A.3.2). A task method takes the calling row's context: a Session caller sees the tasks it submitted and a process caller sees every task (A.3.2). A routed `wait` carries no progress sink; the management method's per-call sink stays its own. Realtime uses connection-bound notifications ([methods](../contracts/session-boundary.md)).

#### A.3.1 Session side

The Session part registers one tool, `modality`, with `toolRegistry`, `source: extension`, `risk: network`. Its declaration names the five actions and takes `params` as an open object; it never lists categories, adapter schemas or candidate models, because availability is the owner's answer at call time (`capabilities`). It resolves `modalityTasks` on every call, so a reload of the process owner is served by the live generation and an absent owner answers `service_reloading`; the process owner is optional, and a Session that started without it declares no tool.

A call acts as its Session. `submit` records that Session in the task (A.4), and `status`, `wait`, `cancel` and `export` answer `not_found` for a task another Session submitted unless this Session holds a file grant on the task's directory: a read grant admits `status` and `wait`, and a write grant also admits `cancel` (Appendix D). A process caller — the management methods and the Web entry — sees every task.

`submit` settles each local path against the Session's working directory and asks the Session's `fileAccessFacts` read boundary, so a path outside the workspace, the system roots, a Session-owned file or a grant is refused with nothing sent. It then opens the authorized file from the root one directory at a time without following a link, compares the opened handle's identity with the file the boundary was asked about, and hands the owner that handle: a file replaced between the check and the open is refused, and the owner imports the exact bytes it was authorized for instead of reopening a path. A local input that the process `node_path` channel imports takes the same no-follow open from its parent directory; a symbolic link named as the file itself is refused. On Windows, where the opened handle's identity cannot be compared with the file the boundary admitted, a Session file input is refused with `invalid_input` after the boundary answers and before anything is opened or sent; the `dimcode` CLI submits the same files through `node_path`.

The reply is text: the task id, state, operation, executor, `remote_handle`, `remote_cancel`, every result file's real path from `export`, and the transcription or OCR text bounded with the file's path for the rest; `structuredContent` carries the same identity and file names. No image content block and no file copy reaches the Session. Outside `full-access`, reading a result path is a workspace-outside read and asks for approval, so a shell-free client retrieves results by task id and file name through the Web entry (Appendix D); a paired remote client has no result download route.

The branch part registers one `AdviseTool` with `permission`. It answers `Ask` with the billing and non-cancellable-video reason only when the call is `modality`, its risk is `network` and Permission's own decision already asks; every other tier is unchanged, so `full-access` passes and `read-only` denies, where `allowedTools: ["modality"]` admits it.

#### A.3.2 `modalityTasks` methods

The face serves `capabilities(cancelled)` with no request and `submit`, `status`, `list`, `wait`, `cancel`, `export` and `result` with the requests and replies of the `modality.task.*` rows below; `export` takes `{ task_id, name }` and answers a result file's real path without copying it. `list` may omit its request, which lists the default page. `capabilities`, `submit`, `wait`, `cancel` and `result` take the caller's cancellation function as their last argument (the declarations require it); `status`, `list` and `export` do not. A cancelled `capabilities`, `wait` or `submit` that has not reached its record reports `operation_interrupted`; a cancelled `wait` only releases the wait and leaves the record alone, and a submission the owner accepted stands. A cancelled `result` stops its page reads; each page is one `pluginFiles.read` request and no read stays open. `cancel` is different: once the owner accepts the request it settles the task even if the caller stops waiting, because the terminal write does not depend on the reply reaching the caller, and the caller may not receive it. A task method takes the calling row's context and applies the access rule above: a Session sees the tasks it submitted, a process caller sees every task, and an unauthorized task is `not_found`. A call on a generation that is unloading answers `service_reloading` instead of writing or reading a stale slot. Errors are the internally tagged `ModalityTasksError` whose variant names are the owner's codes; the face methods answer the subset they can produce, and the type lists every code the owner produces (`invalid_input`, `invalid_params`, `not_found`, `unavailable`, `modality_unavailable`, `modality_unknown_operation`, `modality_invalid_selection`, `modality_conflict`, `model_unavailable`, `default_unavailable`, `no_default_model`, `provider_error`, `realtime_limit`, `storage_error`, `operation_interrupted`, `service_reloading`, `modality_failed`), with `modality_failed` as the fallback for a code outside this set; a Rust reader and the wire receive the same code and message.

The `modalityTargets` data face (process, no key) offers one async method,
`resolve({ category, operation, model? })`. Its reply is
`{ status: "resolved", target: { providerId, modelId } }` or
`{ status: "unavailable", reasons: [{ dimension, detail }] }`. It uses the
snapshot's options and effective target: an explicit model takes precedence over
the persisted default, and only an absent default permits automatic selection.
An unavailable explicit model or default returns its own reason; otherwise an
unavailable operation returns the snapshot's operation reasons, even when its
declared models can be configured. `image.understand` needs no media adapter.
Each call reads current business settings and Provider state, without creating a
task, resolving a connection, writing a Timeline fact or adding an adapter gate
or reload edge. The reply contains no credential. Errors are `{ code, message }`:
`invalid_params` for malformed wire arguments, `modality_unknown_operation` for
an unknown category or operation, `modality_failed` for an owner read failure,
`operation_interrupted` for caller cancellation and `service_reloading` for an ended owner
generation. Dropping the call cancels its own pending reads, not other calls.

| Method | Parameters | Result |
| --- | --- | --- |
| `modality.capabilities` | `{}` | The default snapshot below; every category present |
| `modality.configure` | `{ expectedRevision, category, operation?, model: {providerId, modelId} \| null }` (`model` is required; `null` clears) | The same snapshot after the write; `modality_conflict`, `modality_invalid_selection`, `modality_unknown_operation` or `modality_failed` on failure |
| `modality.task.submit` | `{ category, operation, params, files?: [{ name, media_type, data_base64 } \| { node_path }], model?, node?, client_task_id? }` | `{ task }`; an existing `client_task_id` returns the existing task. `image.understand` is selection-only and has no task; its consumer is the Session image-understanding path (§9.4) |
| `modality.task.status` | `{ task_id }` | `{ task }` |
| `modality.task.list` | `{ state?, category?, limit? (≤100), after? }` | `{ tasks, next? }`, newest first |
| `modality.task.wait` | `{ task_id, timeout_ms? (≤600000, default 600000) }` | `{ task }` when terminal or at timeout (not an error); progress on the call's progress sink |
| `modality.task.cancel` | `{ task_id }` | `{ task }`; idempotent |
| `modality.task.result` | `{ task_id, name, offset, length (≤4 MiB) }` | `{ data_base64, eof }` |
| `modality.realtime.open` | `{ operation, model?, params }`; `params` is validated against the adapter's schema, which for the relay accepts no field | `{ connectionId, transport, connection? }`; `connection` is present for `direct` only |
| `modality.realtime.send` | `{ connectionId, frame: { kind: "text" \| "audio" \| "control", data } }` | `{}` |
| `modality.realtime.close` | `{ connectionId }` | `{}` |
| `modality.realtime.event` | Notification `{ connectionId, event }` | To the opening connection only |
| `modality.realtime.ended` | Notification `{ connectionId, reason: "closed" \| "provider" \| "expired" \| "idle" \| "unloaded" \| "error" }` | To the opening connection only |

`open` resolves the model as a task does (explicit → the `modality.realtime` default → automatic), requires an available adapter to serve the operation for it, counts the process's sessions, resolves the connection and rejects a model without a `realtime` declaration, and only then calls the adapter. A session belongs to the connection that opened it: `send` and `close` from another connection, and both for an unknown id, answer `not_found`. `close` on a session that already ended answers `not_found` too. Every `realtime.*` operation is a non-task: `modality.task.submit` answers `modality_unknown_operation`, because a session has no record to store.

The default snapshot is the one shape both methods return. A model reference is `{providerId, modelId}`; a reason is `{dimension: "build" | "platform" | "runtime" | "adapter" | "configuration" | "provider", detail}` and `detail` is the owner's English display text, never parsed or translated by a client.

```json
{
  "revision": "native:user/modality:7",
  "categories": [{
    "category": "image",
    "available": true,
    "reasons": [],
    "operations": [{
      "operation": "generate",
      "key": "modality.image.generate",
      "available": true,
      "reasons": [],
      "default": {"providerId": "p", "modelId": "m", "available": true},
      "effective": {"providerId": "p", "modelId": "m", "source": "default"},
      "options": [{"providerId": "p", "modelId": "m", "available": true}]
    }]
  }, {
    "category": "ocr",
    "available": true,
    "reasons": [],
    "operations": [{
      "operation": "recognize",
      "key": "modality.ocr",
      "available": true,
      "reasons": [],
      "default": null,
      "effective": {"providerId": "local", "modelId": "apple-vision", "source": "automatic"},
      "options": [{"providerId": "local", "modelId": "apple-vision", "available": true}]
    }]
  }]
}
```

- `revision` is the `modality` settings document revision; one CAS covers every operation key in that document, so a `configure` for one operation also invalidates a client holding a draft for another. Only `configure` consumes it.
- `default` is the persisted choice or `null`. An unavailable default has `available: false` and a `reason` such as `provider` for a model no longer selectable, `configuration` for a known model outside the operation's options, `runtime` when an adapter serving the model for this operation is unavailable, `build` for a category this build has no adapter for, or `adapter` when no adapter serves the model for the operation. For example, a category-wide default that only declares `video.generate` has a `configuration` reason on the `video.edit` row.
- `effective` is the model a task or consumer would use now: it is resolved from the available options only, so it is `null` while no option can run, and a client never names a model the operation would refuse. It is the default when available. When `default` is `null`, it follows automatic resolution in §3.4 and `source` is `"automatic"` if a model is selected. An unavailable default yields `effective: null`, never a substituted model.
- `options` lists the models that serve the operation. The candidates come from Provider's non-conversational read (`selectableForModality`, §9.2), so a media model execution rejects — a non-chat model, or one whose text limits are undeclared — is a candidate when its catalog entry declares the operation. For every other operation the options are the models whose Provider catalog entry declares that `<category>.<operation>` id, in Provider's order, and an operation nothing declares has none; each is `available` only when an available adapter's `operations` serves it for that operation, and is otherwise listed `available: false` with the reason no adapter runs it. For adapter-backed tasks, the operation is available when one of its options is available. If none is available and a declared option reports `runtime`, the operation reports that reason. For `image.understand` a selectable vision model serves instead, from Provider's `vision` capability. For a realtime operation the options are the models whose entry declares that `<category>.<operation>` id, in Provider's order: the session's adapter is handed the transport the entry declares, and each model is available only when its own binding is live and serves the operation; a declared model that has no transport stays listed and `open` refuses it. The owner computes the candidates from Provider's declared capabilities so clients never derive them. The current default is included when it is no longer an option, marked with its reason. The owner computes them at read time from Provider's read-only contract (§9.2) and the available adapters. An option carries only `{providerId, modelId, available, reason?}`: #790 returns ids and capabilities, not display names, so the client joins names from its existing Provider list or catalog reads by `{providerId, modelId}` and shows the ids when a name is unavailable.
- `configure` validates against the options the operation offers before the snapshot appends a persisted default. When `operation` is omitted for a category key, any operation in the category may offer the model. A declared Provider option is configurable even when it is unavailable. `image.understand` offers selectable vision models, and `ocr.recognize` requires a host target that can run here (A.2.1). It then writes or clears the default key through Settings' owner write with CAS. It accepts every A.1 operation that has a default key and never answers `modality_unavailable`: configuring is a settings write, not a runtime claim. An unknown category or operation answers `modality_unknown_operation`; `operation` is required where the operation has its own key (image, speech, OCR) and may be absent only for a category-keyed category. `model: null` clears that key (for OCR, `modality.ocr`); clearing restores automatic resolution, and a missing `model` is `invalid_params`. The write happens before the reply is sent, so a success means the default is persisted, and the reply is the same snapshot a following `modality.capabilities` call returns unless Provider changed in between.
- Configurable and available are different properties: the first belongs to settings, the second to the runtime. A persisted default can name a model of an operation this build cannot run; the snapshot stays honest by keeping that operation's `available: false` and its `build` or `adapter` reason. Clients read the resolved model from `effective`.

Boundary validation: every input of one submission shares a single 100 MiB raw-byte budget (A5). An inline input's base64 length is checked against the remaining budget before it is decoded, and the decoded bytes are streamed into `modality/tasks/<task_id>/input/<name>`; a `node_path` is an absolute path of an existing regular file on the control node whose last component is not a link (earlier links are resolved), its opened file length is compared with the remaining budget before it is read, and the copy rejects growth or truncation; both are hashed while they are copied. An input that cannot be opened at admission, is not valid base64, or changes length while it is copied fails `invalid_input`; a source read error or a storage write failure during the copy fails `storage_error`, and the task directory is removed before any record is created. Media types follow A.1's input column: image operations accept `image/*`, video operations `image/*` and `video/*`, `speech.transcribe` `audio/*`, and `asset` `image/*`; an operation whose input names no file refuses files. Each file name is one component, a valid pluginFiles name, distinct within the submission. `node` is refused `invalid_input` for a provider category, and for a host category it names the executing node, which is the control node (A15). Parameters are validated at submission against the adapter's `params_schema`; invalid parameters fail `invalid_input` and write nothing. Availability is checked before model resolution: an operation this build cannot run fails with the `reasons` `modality.capabilities` shows for it (Appendix C), so a missing adapter is never reported as a missing model. Model selection: explicit `model`; else the operation default; else automatic resolution; else `no_default_model`. An explicit model that is not selectable fails `model_unavailable`, an unavailable default fails `default_unavailable`, and a resolved model no available adapter serves fails `unavailable`; none of them falls back to another model. The resolved model is fixed in the record. `image.understand` and every `realtime.*` operation are not tasks: a submission for any of them fails `modality_unknown_operation`. `ocr.recognize` is a host task (§3.2): it takes exactly one input file of `image/*` or `application/pdf`, accepts `params.outputMode` `"text"` (the default) or `"layout"`, and validates no adapter schema. Its options are the host targets this host offers (A.2.1) and its default is `modality.ocr`; an explicit model that is neither `local/apple-vision` nor `local/pp-ocr` fails `model_unavailable`, and a host target this host cannot run fails `submit` `unavailable` with the operation's `platform` or `runtime` reason. A `node` other than the control node fails the task `node_unavailable`. At most 4 running tasks per category; others stay `queued` in submission order (A6).

### A.4 Task record (`pluginFiles` (extended), format versions 1 and 2)

| Field | Type |
| --- | --- |
| `version` | `1`, or `2` for a Session submission |
| `task_id` | `mt_<uuid>` |
| `client_task_id` | string or null |
| `session_id` | the submitting Session (format 2 only; omitted in format 1) |
| `revision` | integer, incremented on every write |
| `category`, `operation` | identifiers from A.1 |
| `executor` | `{ kind: "provider", provider, adapter }` where `provider` is `{providerId, modelId}`, or `{ kind: "host", node, target, confined }` where `node` is the requested node or null, `target` is `{providerId, modelId}`, and `confined` is the confinement result HostPlatform reported for the helper's run, `true` or `false` (A14), or null when no result was recorded: the helper never started, or its run ended without one, as when it is killed at its timeout |
| `params` | validated object; input files replaced by `{ name, media_type, bytes, sha256 }` for a file stored under `input/`, (older records can retain `node_path` for their original external source) |
| `state` | `queued`, `running`, `succeeded`, `failed`, `cancelled`, `interrupted` |
| `remote_handle` | string or null; written before `running` progress is reported |
| `progress` | `{ fraction?, message? }` or null; written at most once per second (A10) |
| `result` | `{ files: [{ name, media_type, bytes, sha256 }], data? }` or null |
| `error` | `{ code, message }` or null |
| `remote_cancel` | `"cancelled"`, `"unsupported"`, `"already_finished"` or null |
| `created_at`, `updated_at`, `finished_at` | RFC 3339 |

For a provider executor, `adapter` identifies the serving copy: its provider id for a provider copy, or `modalityAdapter` for the family copy. Existing family-name records keep that meaning. Wait and remote cancel use the pinned copy that issued the handle, not a newly preferred copy. Restart recovery reads the recorded copy; if it is unavailable, the task is interrupted rather than handing its handle to the fallback.

Records and result files use `pluginFiles` (extended): per-plugin root, UTF-8 and binary atomic replace, lock, format version. Retention: on every `apply` and after every terminal write, terminal tasks older than 30 days or beyond the newest 200 are deleted with their files, oldest first (A2); non-terminal tasks never.

The record is `modality/tasks/<task_id>/task.json` in the host's version 1 text envelope. The record itself is format 1 or 2: a management submission writes format 1, byte for byte as before, and a Session submission writes format 2, which adds `session_id` naming the submitting Session. A reader accepts both; format 1 with `session_id` and format 2 without it are invalid records. Every write takes that file's lock and compares `revision`: the first terminal write wins, and a later terminal outcome is discarded together with the result files it wrote. `params` carries the input files as a `files` array of their metadata; each accepted input is stored under `input/`, with its saved byte count and SHA-256 recorded. The `files` key is reserved: a caller's `params.files` is refused with `invalid_input`, and the record always carries the validated metadata, an empty array when the submission has no files. `wait` streams the files an adapter returns from the job's work directory into `result/<name>` while computing `bytes` and `sha256`, and the work directory is removed afterwards.

### A.5 CLI

| Command | Behavior |
| --- | --- |
| `dimcode modality [--json]` | Table of every category and operation: availability, the reasons as `dimension: detail` lines, the default and the effective model; `--json` prints the `modality.capabilities` reply unchanged. A daemon that does not advertise the method says it serves no Modality |
| `dimcode modality set-default <category>[.<operation>] <provider>/<model>` / `--clear` | `modality.configure` with the revision read immediately before; a `modality_conflict` is reread and retried once; prints the operation's row, or the reply under `--json` |
| `dimcode modality task list [--state S] [--category C] [--limit N] [--after ID]`, `task status ID`, `task wait ID [--out DIR]`, `task cancel ID` | The task methods (A.3). `list` prints `ID STATE OPERATION MODEL CREATED` for one page, newest first, and `More: --after <id>` on stderr when another page exists; `status` prints the row, the progress, the error and one line per result file; `wait` is the submission's wait, writing results only when `--out` names a directory; `cancel` reports the state the owner returned, so an already-terminal task says it is unchanged. `--json` prints the reply unchanged |
| `dimcode image generate\|edit PROMPT [FILE...]`, `image edit --mask PATH`, `image enhance MODE [FILE...]`, `video generate\|edit\|enhance PROMPT [FILE...]`, `speech synthesize TEXT`, `speech transcribe FILE`, `music\|audio\|motion generate PROMPT`, `asset generate PROMPT [FILE...]` | Submit `modality.task.submit`, with `--model PROVIDER/MODEL` when named and `--param KEY=VALUE` for every other adapter parameter (the value is JSON when it parses as JSON and a string otherwise, so a value that would parse as JSON is written quoted); the inputs, including masks, are imported by `node_path`. By default waits and writes the result files to `--out`, a directory that defaults to `.`; an existing file is never replaced: nothing is written, the files are named, and `dimcode modality task wait <id> --out <dir>` fetches them elsewhere. `--no-wait` prints the id; `--json` prints the record. Exit codes: 0 succeeded, 1 transport, RPC, unavailable, interrupted or an existing target, 2 the task failed, 130 Ctrl+C or cancelled |
| `dimcode ocr FILE [--output-mode text\|layout] [--out DIR]` | Submit `ocr.recognize`. In text mode a `text.txt` of at most 64 KiB and at most 30,000 UTF-16 units is printed and nothing is written; the printed text has terminal controls removed, while a written `text.txt` and the `--json` record keep the exact bytes. A longer one is written (to `--out`, or the current directory) and the command prints a 2,000-character preview and `Full text: <path>`. `--out` also asks for the result set beside the printed text, and `--output-mode layout` writes the page images and prints every written path. Writing follows the existing-target rule above. `--json` prints the record, `--no-wait` the id |
| `dimcode realtime [--operation <operation>] [--model <provider>/<model>]` | `realtime.open` with `params: {}`; relay stdin lines as text frames, print events and `ended` as JSON lines, and close on EOF or Ctrl+C; a `direct` reply prints its connection and holds ([CLI commands](../cli-commands.md#realtime-sessions)) |

A video submission's adapter parameters follow the route the model resolves to (#1927, #1928): the compatible family's pixel resolution (`--param resolution 1280x720`) validates against the seedance and MiniMax routes as a refusal, because theirs are the endpoints' own tier enums — `480p`/`720p`/`1080p` on the bytedance route, `768P`/`2K` on `MiniMax-H3`, `480P`/`768P` on the other three tiers — and `aspectRatio` gains the `adaptive` value, which the packages read for a frame-driven ratio. `durationSeconds` is validated against the selected Seedance model's own documented range — 2–12 seconds for Seedance 1.0 pro and 1.0 pro fast, 4–15 for the 2.0 series and 4–30 for the 2.5 series — and the Dim account relay's aliases (`seedance-2.0`, `seedance-2.0-fast`, `seedance-2.5`) read the range of the family each names, because the relay publishes no duration contract of its own; an id outside those families carries no model-specific duration limit, and its only bounds are the range the adapter can represent and send, 1 to 4,294,967,295 seconds (the package's unsigned 32-bit duration), so a value outside that range is refused at submission as invalid input before any request. `lastFrame` names the final frame of a two-frame generation: the name of one input file (`dimcode video generate PROMPT FIRST.png LAST.png --param lastFrame LAST.png`) or an `http(s)` URL or data URI passed through as it is. A native-route video takes at most one unclaimed input beside the named last frame, and a second one refuses before anything is billed.

An image submission's adapter parameters follow the route as well (#1927, #1928): the bytedance Seedream route takes one image per call, a prompt on generation and reference-image editing alike, `size`, `seed` and provider options, and it names no mask or aspect ratio because the package refuses masks and only warns about the ratio; the MiniMax H3 image route takes one image per call, a prompt of up to 32,000 characters, `size`, `aspectRatio` (`X:Y`; `auto` is available through `providerOptions.minimax.aspectRatio`) and its own provider options, and it names no seed because the package only warns and drops it. `outputFormat` on these routes does not choose the provider's encoding: it only names a result whose returned bytes carry no recognizable image format. The relay's OpenAI image schema and the other vendor image schemas keep the generic parameters.

Invoking an unavailable category prints the same reason as the listing. The first Ctrl+C during a foreground wait stops waiting and prints the task id; the task continues (A8). A Ctrl+C during a result transfer stops the transfer, removes the partial file, writes nothing at a target name, prints `Stopped; the task keeps its results. Fetch them with: dimcode modality task wait <id> --out <dir>`, and exits 130.

### A.6 Task mechanics

| Step | Mechanism |
| --- | --- |
| Submit | Validate at the boundary; write `queued` (revision 1) and input files; return. The scheduler registered with `ctx.effect` (Cordis's effect mechanism, [rutis lifecycle](../rutis-usage.md#4-lifecycle-rutis-provides)) starts it when a slot frees; the scheduler and every running task are effect work, so the plugin's unload cleans them up |
| Start | Write `running` with the resolved executor; resolve the operation's adapter at the model's provider key, then the family name (A.2); call `submit`; write `remote_handle` as soon as known |
| Terminal | One write under the per-task lock comparing `revision`; first terminal write wins; later outcomes discarded and their files removed. Retention applies after the write, before the state is visible to `wait`/`status` |
| Retention | On every `apply` and after every terminal write: terminal tasks older than 30 days or beyond the newest 200, deleted with their files, oldest first (A.4, A2) |
| Cancel | Mark requested; cancel the local token (aborts HTTP, or kills the OCR helper's process tree through HostPlatform). A drive keeps waiting for `submit` after a cancel, so a job the executor accepted yields its handle; the cancel waits for the submit phase to end (both bounded by 3 s, below rutis's unload bound of 10 s). Then re-read the record, `cancel_remote` when a handle exists (raced against the call's token and the generation's stop, so a hung provider neither holds the client nor an unload), release resources, and write `cancelled` with the executor's answer or `null` | An executor that answers `unsupported` leaves the provider job running and billed; the record keeps `unsupported` and Modality stops waiting on it
| Unload (own reload or Provider reload) | Disposer cancels local work, kills the OCR helper's process tree through HostPlatform, closes realtime connections, writes `interrupted` for host tasks and provider tasks without handle; tasks with handle stay `running` |
| Startup (every `apply`) | `queued` → `interrupted` (never started later, A11); `running` host task → `interrupted`; `running` provider task with handle and its adapter available → continue `wait` (observation only, A12); otherwise `interrupted` "did not survive recovery" |
| Configuration change | `modality` settings change (defaults included): data update and notification, read at next use; availability recomputed; existing tasks keep their resolved executor; no reload |

## Appendix B. Full conflict table

The adapter row holds for every adapter copy; the other rows hold today.

| Scenario | Order | Outcome | Owner |
| --- | --- | --- | --- |
| Turn `stop/interrupt` or branch close in any Session | — | No effect; tasks are not branch work | — |
| Session unload, restore, close; compaction; child branch; Steer/Queue/Append; `input/withdraw`, `input/deleted` | — | No effect; no model-visible output | — |
| Cancel before start | `queued` < cancel | `cancelled` without contacting the executor | Modality |
| Cancel races completion | lock order | First terminal write wins | Modality (revision) |
| Cancel on a terminal task | terminal < cancel | Unchanged record returned | Modality |
| Duplicate `submit` with same `client_task_id` | second after first | Existing task returned | Modality |
| Duplicate `cancel` | — | Idempotent | Modality |
| `wait` during Modality reload | wait pending | Interrupted per the methods contract; client calls `wait` again after reconnecting | Rpc, client |
| Adapter plugin reloads or is removed | Modality never reloads with an adapter | A running call interrupted by the unload leaves its task `interrupted` and never resubmits; a task not yet started fails `unavailable` if its adapter is gone. Adapters resolve at the model's provider key, then the family name, on every call, so a reload or removal affects only the operations that adapter served | Modality |
| Adapter reports unavailable at runtime | flag false | New submits for it `unavailable`; running tasks continue | Modality |
| Process restart mid-task | `running` record | Startup rule; never resubmitted | Modality |
| Retention deletes a task a client still references | — | Terminal tasks only; `result` fails `not_found` | Modality |
| OCR task names a node other than the control node | — | Task `failed` `node_unavailable` | Modality |
| OCR helper fails to start or is unavailable | — | Task `failed` with the mapped code, `unavailable` or `executor_error` (Appendix C) | Modality |
| Client detach while waiting | — | Task continues; that client's realtime connections close | Modality |
| Provider credentials removed mid-task | — | Adapter call fails; `failed` `provider_error` | Modality |
| Default model changed after submission | — | Task keeps its recorded model | Modality |
| Realtime send after the owner connection closed | close < send | `not_found` | Modality |

## Appendix C. Errors and recovery

| Code | Meaning |
| --- | --- |
| `invalid_input` | Unknown category or operation, parameter or file violation |
| `unavailable` | Category or operation unavailable; the message names the operation and gives each reason from `modality.capabilities` as a `dimension: detail` line, which clients display and never parse |
| `no_default_model` | No explicit model, no operation default, and automatic resolution found no serving model |
| `default_unavailable` | The persisted operation default is no longer selectable; clear or replace it |
| `model_unavailable` | An explicit model is not selectable |
| `realtime_limit` | At most four realtime sessions run per process; close one and retry |
| `modality_conflict` | The settings revision is stale; reread and retry |
| `modality_invalid_selection` | The model is outside the options offered for the configured operation or category, or the OCR target cannot run on this host. The reply carries the reason. |
| `modality_unknown_operation` | Unknown operation or default key |
| `modality_unavailable` | `modality.task.submit` answers it for a known category or operation that this build does not implement: one of its `modality.capabilities` reasons has the `build` dimension, and the message names the operation and gives each reason as a `dimension: detail` line (A.3) |
| `modality_failed` | An unexpected Settings or Provider failure while reading or writing the owner's configuration |
| `node_unavailable` | The requested node is not the control node, whose HostPlatform is the only one reachable |
| `provider_error` | Adapter or provider failure; message stripped of secrets |
| `executor_error` | The OCR helper failed or produced invalid output |
| `not_found` | Unknown or deleted task, result file or connection |
| `storage_error` | Record or file write failed, or a source read failed while an input was copied; the task is marked `failed` if possible, else settled at next startup; an import that fails before its record is written removes the task directory |
| `unknown_method`, `service_reloading` | Modality absent or reloading ([methods](../contracts/session-boundary.md)) |

Billing side effects of provider jobs submitted and then interrupted are not undone; the record states `interrupted` and the `remote_handle` if known.

## Appendix D. Acceptance

Flow tests through `modality.*` methods with a fake adapter plugin (controllable handle, delays, cancel support) and a fixture OCR helper:

1. `modality.capabilities` lists all nine categories with reasons per dimension; every image operation carries its default, effective model, options and the settings revision; the CLI shows every category, unavailable ones with their reason; there is no `--all`.
2. `configure` writes the `modality` settings document through Settings' owner write and returns the new snapshot; submit without `model` uses the default; a task keeps its model after the default changes; `model: null` clears it and a later task uses automatic resolution.
3. Submit, status, list, wait (terminal and timeout, progress received), chunked binary result with matching `sha256`.
4. Concurrency limit queues the fifth task of a category.
5. Cancel before start, during run (local abort, remote cancel, unsupported), on a terminal task; cancel racing completion yields one terminal state.
6. Duplicate `client_task_id` returns the same task.
7. Restart: host task `interrupted`; provider task with handle resumes without a second `submit`; without handle `interrupted`; `queued` `interrupted`.
8. Adapter reload and removal: Modality never reloads with an adapter. Adapters resolve at the model's provider key, then the family name, on every call, so reloading or removing an adapter plugin affects only the operations that adapter served; a running call interrupted by the unload leaves its task `interrupted`. With no adapter copy left for the configured model and a configured default naming it, `modality.capabilities` reports "no adapter for the configured model" and other operations remain available.
9. OCR on the control node. `local/apple-vision` appears on Apple Silicon and is absent with its `platform` reason elsewhere, where a submit of it fails `unavailable`; a task runs the fixture Apple Vision helper through confined spawn and publishes its artifacts, cancel kills it, and a task naming another node fails `node_unavailable`. `local/pp-ocr` is exercised with a fixture plugin whose process row provides `ocrHelper` and whose helper is a stub — no engine, no downloaded file is ever loaded: (a) present: the target is listed beside `local/apple-vision`, a task runs the stub through confined spawn with the description's read paths, and its artifacts and `data.pages` are published; (b) absent: with the fixture plugin not installed the target is not listed, Apple Vision stays available, and a submit naming `local/pp-ocr` fails `unavailable` with its `runtime` reason; (b2) an older contract: a fixture plugin whose `describe` reports another `contract` keeps the target unavailable with "the PP-OCR plugin needs an update" and the submit fails `unavailable`; (c) the provider is removed after the task read the description and before the stub helper starts: a snapshot taken after the removal lists only Apple Vision, the next submit naming `local/pp-ocr` fails, and the admitted task still succeeds from the old copy; the fixture's description names a test-owned gate executable outside the plugin directory, which writes a ready marker into the work directory and waits for a go marker before it execs the stub helper from the plugin directory, and the flow test removes the fixture plugin at the ready marker and writes the go marker afterwards, so the removal lands in that window; a second variant updates the fixture plugin at the ready marker instead, and the task still finishes from the old copy; the gate and the stub are test code under `crates/dim-modality/tests/`, so no production hook is added; the stub reads a file from its plugin directory at start, so a copy deleted in that window would fail the task; (d) the helper fails: a typed refusal becomes the task's error code, an unexpected exit becomes the task's `executor_error`, and the work directory is removed; (e) the description names a directory the test deletes before spawn: the spawn refuses the vanished path, the task settles `executor_error`, and its work directory is removed; (f) a stalled row: the fixture's `describe` never answers, an image submission completes without reading it, and a snapshot still answers within the bound, listing no plugin target and leaving `local/apple-vision` as it was; (g) cancellation: a `local/pp-ocr` task cancelled while its start-time `describe` is still pending settles `cancelled` and the read is dropped.
10. Realtime: a session opens with `{ connectionId, transport }`, relays text, audio and control frames to the adapter, and emits provider events only to the opening connection; it ends on `close`, on the opening connection ending, on the provider ending it, at a direct connection's `expires_at`, on the idle bound and on unload, each with its own `ended` reason; a frame over the bound is `invalid_input` and leaves the session open; five sessions fail the fifth with `realtime_limit`; another connection's `send` and `close` are `not_found`; a model without a declaration fails `open` before the adapter is called; every `realtime.*` submission is `modality_unknown_operation`.
11. The `modality` tool's result carries the task id, state, executor, each result file's name, media type, size and real path, and bounded transcription or OCR text, with `structuredContent` `{ taskId, state, files: [{ name, mediaType, bytes }] }`; no image block and no file copy reaches the Session; without `dim-modality` the Session declares no tool.
12. Changing the `modality` settings document (operation defaults, limits) applies at the next use without reloading Modality.
13. Disabling or deleting the default model, its Provider or its adapter makes `default.available` false with a reason; for a task operation, submit fails `default_unavailable`; clearing the default restores automatic resolution; no other operation is disabled.
14. Two `configure` calls with the same revision: the second fails `modality_conflict` and writes nothing; a reread shows the first writer's value.
15. Automatic resolution with no explicit model or persisted default follows §3.4. When an available option is selected, `effective` names it with `source: "automatic"`.
16. Web admission: the authenticated loopback Web entry can call `modality.capabilities`, `modality.configure` and `modality.task.status/list/wait/cancel/result`; `modality.task.submit`, `modality.task.export` and the realtime methods are not admitted as RPCs; the bare and unauthenticated WebSocket cannot call any of them; advertisement matches dispatch. An authenticated client retrieves a generated file by `{ task_id, name }` through `POST /api/sessions/{id}/modality-results`, which imports it into the Session, and reads the same bytes from `GET /api/sessions/{id}/files/{attachmentId}`.
17. Web rendering: wide and compact layouts show owner options, automatic effective model and unavailable reasons; the understanding row explains that it configures `image_understand`, not the conversational model. A conflict keeps the typed draft and offers reload; a Provider or model mutation made in the Web session refreshes the page; replies carry no credentials.
18. `image.understand` resolves and displays a default through `modality.capabilities`/`modality.configure`. A fixture [image-understanding flow](ImageUnderstanding.md#9-acceptance) uses the configured default, clearing it restores automatic resolution, and an unavailable default never falls back.
19. Task access through the Session tool: two Sessions, including a restricted one, read, wait on and cancel only the tasks they submitted (`not_found` otherwise, also after a reconnect); branches of one Session share its tasks; the management methods and the Web entry reach every task; a `session.grants.add` grant on `modality/tasks/<task_id>` admits `status` and `wait` and, for a write grant, `cancel`; deduplication by `client_task_id` never crosses Sessions; a Session submission writes record format 2 with its `session_id` while a management submission stays format 1 without that key.
20. The Session tool follows its owner: after `Modality` reloads, an open Session reads the recovered tasks and every acknowledged submission from the live owner, and an input file replaced between its read-boundary check and its open is refused with nothing submitted. The shipped Skill's batch loop waits on the ids it submitted with their own destinations, not on the shared queued list.

## Appendix E. Assumptions

| # | Assumption | Basis | Effect if rejected |
| --- | --- | --- | --- |
| A2 | Retention 30 days or 200 terminal tasks | Judgment | Disk use differs |
| A3 | Operation defaults: image and speech use per-operation keys; other categories use a category key. Image has no category fallback in this design | Overview §4; judgment | Image operations would share one default, or a fallback would hide a cleared operation key |
| A4 | Operation parameters declared by adapters, validated at submission | Judgment | Fixed schema per operation |
| A5 | Every input of one submission, 100 MiB of raw bytes in total; an inline input is length-checked before decoding and streamed into the task directory | Judgment | Limits change |
| A6 | At most 4 running tasks per category | Judgment | Other concurrency |
| A7 | The CLI sends local inputs by `node_path`, and writes outputs; Modality writes only its storage root | Overview §4; judgment | Modality needs write access to caller paths |
| A8 | Ctrl+C during a CLI wait detaches rather than cancels | Judgment | Ctrl+C cancels costly tasks |
| A9 | Realtime idle timeout 10 minutes | Judgment | Connections outlive clients |
| A10 | Progress written at most once per second | Judgment | More storage writes |
| A11 | `queued` tasks are not started after restart or reload | Overview §6.2 constraint 4, extended | Queued tasks start after restart |
| A12 | A running provider task with a stored handle is resumed by polling (observation, not re-execution) | Decision E16 | All running tasks `interrupted` on restart |
| A13 | The main surface is the CLI and the Skill; one `modality` tool covers Sessions without a shell | Decision E16, [#2242](https://github.com/arcships/dim/issues/2242) | Such Sessions cannot generate media |
| A14 | The OCR helper runs confined: the input readable, the artifact and temp directories writable, no network. On a platform where HostPlatform confines nothing (Windows; Linux without bubblewrap) the helper runs unconfined, like agent commands there, and the task records `confined: false`; every other platform records `true`. Measured on macOS arm64 with the CPU provider: the read set {Node installation root, plugin directory, input}, the task's work directory as the only write path and `SystemServices::None` are sufficient; the helper writes nothing outside the work directory and creates no Core ML cache | Judgment; overview isolation supplement; HostPlatform isolation table; measured confined run | Weaker isolation, and a task record that cannot say which it had |
| A15 | OCR runs on the control node; a task naming another node fails `node_unavailable` | The task owner and its HostPlatform are process state; no other node's HostPlatform is reachable | A remote node needs an imported HostPlatform, as ExternalAgent's bridges have |
| A16 | Modality settings (operation defaults, concurrency and retention limits) are business configuration in a Settings business source `modality` | ADR 002 D4; a change is read at the next use and changes no loaded row | A settings change would reload Modality as a structural loader field |

## Appendix G. Rust binding

The method names, requests and results in A.2 are normative; the `connection` a call carries is the Rust `ModalityConnection`, so this binding is the only form a media adapter has today. The types below live in `dim-modality`; the connection is the one Provider's non-conversational resolution returns per call, passed to the adapter and never stored, logged or returned.

```rust
/// In-process adapter binding: provider copies at their ids, built-in family fallback.
pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AdapterError>> + Send + 'a>>;
pub struct AdapterOperation { pub category: String, pub operation: String, pub params_schema: Value }
pub struct JobFile { pub name: String, pub media_type: String, pub path: PathBuf }
pub struct Job {
    pub task_id: String,
    pub category: String,
    pub operation: String,
    pub model: ModelId,
    pub params: Value,
    pub files: Vec<JobFile>,
    pub work_dir: PathBuf,
}
pub struct Submitted { pub remote_handle: Option<String> }
pub struct AdapterOutput { pub files: Vec<JobFile>, pub data: Option<Value> }
pub struct AdapterError { pub code: AdapterErrorCode, pub message: String }
pub enum AdapterErrorCode { InvalidInput, Unavailable, ProviderError }
pub enum RemoteCancel { Cancelled, Unsupported, AlreadyFinished }
pub struct AdapterProgress { pub fraction: Option<f64>, pub message: Option<String> }
pub struct ProgressSink(Arc<dyn Fn(AdapterProgress) + Send + Sync>);

pub struct RealtimeFrame { pub kind: RealtimeFrameKind, pub data: Value }
pub enum RealtimeFrameKind { Text, Audio, Control }
pub enum RealtimeTransport { Relay, Direct }
pub struct RealtimeConnection {
    pub kind: String,
    pub url: Option<String>,
    pub token: Option<String>,
    pub offer: Option<Value>,
    pub ice_servers: Option<Value>,
    pub expires_at: Option<String>,
}
pub struct RealtimeOpened {
    pub channel_id: String,
    pub transport: RealtimeTransport,
    pub connection: Option<RealtimeConnection>,
}
pub enum RealtimeEvent { Event(Value), Ended(RealtimeEnd) }
pub enum RealtimeEnd { Provider, Error(String) }

pub trait ModalityAdapter: Send + Sync + 'static {
    fn available(&self) -> bool;
    fn categories(&self) -> Vec<String>;
    fn operations(&self, model: &ModelId) -> Vec<AdapterOperation>;
    fn submit(&self, job: Job, connection: ModalityConnection, cancel: CancellationToken)
        -> AdapterFuture<'_, Submitted>;
    fn wait(&self, task_id: &str, handle: Option<&str>, connection: ModalityConnection,
        progress: ProgressSink, cancel: CancellationToken) -> AdapterFuture<'_, AdapterOutput>;
    fn cancel_remote(&self, handle: &str, connection: ModalityConnection)
        -> AdapterFuture<'_, RemoteCancel>;
    fn realtime_open(&self, connection: ModalityConnection, params: Value,
        events: mpsc::Sender<RealtimeEvent>, cancel: CancellationToken)
        -> AdapterFuture<'_, RealtimeOpened>;
    fn realtime_send(&self, channel_id: &str, frame: RealtimeFrame, cancel: CancellationToken)
        -> AdapterFuture<'_, ()>;
    fn realtime_close(&self, channel_id: &str) -> AdapterFuture<'_, ()>;
}
```

The realtime operations of A.2 map to the realtime methods and bind with them: an adapter reports an event on `events`, and reports `Ended(Provider)` when the provider closed the session or `Ended(Error(message))` when its protocol failed; the message is logged and never written to the connection. Modality calls `realtime_close` on every session it ends, bounded at five seconds, and an adapter drops the session when it cannot.

The built-in provides the family copy at `Key::<ModalityAdapterService>::of()`. A specialized adapter provides a provider copy at `adapter_key(provider_id)`, which is `Key::<ModalityAdapterService>::dynamic(provider_id.to_owned())`. The Rust catalog registration `names::register::<ModalityAdapterService>` derives `modalityAdapterService`; `modalityAdapter` is the contract and persisted family-executor name, not a string key to pass to `Key::named`. This is an in-process binding, not a wire face. How copies are selected is A.2's contract.

Modality's own `managementMethods` use the bindings of the [methods](../contracts/session-boundary.md) contract. The `modalityTasks` service is provided by the same implementation at `TypeKey::named("modalityTasks")`, with one method per `modality.task.*` declaration and the same request and reply types:

```rust
impl ModalityTasks {
    pub async fn submit(&self, params: TaskSubmit, cancel: &CancellationToken)
        -> Result<TaskReply, RpcError>;
    pub async fn status(&self, params: TaskStatus) -> Result<TaskReply, RpcError>;
    pub async fn list(&self, params: TaskList) -> Result<TaskListReply, RpcError>;
    pub async fn wait(&self, params: TaskWait, cancel: &CancellationToken,
        progress: Option<&Progress>) -> Result<TaskReply, RpcError>;
    pub async fn cancel(&self, params: TaskCancel, cancel: &CancellationToken)
        -> Result<TaskReply, RpcError>;
    pub async fn result(&self, params: TaskResultQuery, cancel: &CancellationToken)
        -> Result<TaskResultReply, RpcError>;
}
```

The types are the serde types the methods use. This binding is Rust-only: there is no foreign form, because a non-Rust consumer reaches named runtime services only through the runtime-services-by-name requirement ([#4](https://github.com/arcships/dim/issues/4), §9).

### Task result export

`modality.task.export {task_id, name}` returns the shared `TaskFileSource`
shape `{path, image}` for a result listed in the task record. The source remains
owned by task retention. A caller transfers it through [Session attachment
import](Attachments.md#file-import-and-read) before publishing a chat reference;
that import creates independent Session ownership. Missing results fail
`not_found`; task-file access failures fail `storage`. WebEntry invokes export
internally as described by its HTTP contract.
