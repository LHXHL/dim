# Scheduler and Workflow native access

Status: Accepted in [#256](https://github.com/arcships/dim/pull/256).
Read-only permission access (§2) and native input settlement (§4) are implemented. Applies to
[Scheduler #70](https://github.com/arcships/dim/issues/70) and
[Workflow #71](https://github.com/arcships/dim/issues/71). Readiness follows each
owner's design document; neither business package is implemented. This document
specifies repository-local bindings and their acceptance.

The run-store API and its [public composition](process-typescript.md#52-public-pluginfiles-binding)
use the existing native provider with the authorized product root. Actual Node
flows cover public process and Session-only storage, missing roots/parents and
scope drain. Workflow owns its report-specific evidence and remaining package
acceptance in [§3.4 and Appendix D](plugins/Workflow.md). Readiness follows each
owner's design; the storage binding does not implement either business package.

## 1. Problem and existing mechanisms

| Consumer | Required behavior | Existing mechanism | Missing repository work |
| --- | --- | --- | --- |
| Scheduler launching under a preset | Cap the saved preset against the live host bound at launch | S2's `sessions.launch` admission takes `policy?`, caps it and replies with the effective policy ([S2 D4/D6](appserver/sessions-service.md#3-decisions)) | None: Scheduler stores the preset and reads no permission state ([Scheduler §3.3](plugins/Scheduler.md#33-permission-of-a-run)) |
| Workflow definitions | Read user and project scripts; save project scripts within file authority | The Workflow owner reads and writes its own script files ([Workflow](plugins/Workflow.md#4-script-definition)) | None: no cross-language definition binding |
| Workflow report recovery | Retry a report whose reply was lost without writing it twice | S2 input with the branch accepting each `submissionId` once | Retain admitted native input work through settlement; verify resubmission across row and runtime replacement in actual Node flows |

Creation configuration is not live Permission state. Published history is not a
replacement for the owner's dispatched state. `pluginFiles` is a versioned
private text store, not a project/package reader. An abandoned JavaScript Promise
does not prove that its native write ended.

The locked rutis 0.16.0 release already exposes
[`caller_row` and `CallerRow`](https://github.com/arcships/rutis/blob/v0.16.0/crates/rutis-bridge/src/session/services.rs).
`sessions` stays hand-written and does not capture its caller (§4). New services use generated exports, which capture
the row context for a Rust `&Ctx` parameter. An effect on that context belongs
to its original loader row. No rutis
upgrade, new lifecycle event, cancellation protocol or host-epoch service is
part of this binding.

## 2. Read-only permission access

The [target process binding](contracts/process-owner-operations.md) moves both reads to `sessions` and retires `sessionPermissions`. The following is the pre-migration generated binding.

Agents' stable directory provides one plain Rust `SessionPermissions(Ctx)` value.
Its two public asynchronous methods look up the current `AgentIndex` per call,
so consumers do not reload with that index. Export the type as
`sessionPermissions` through the existing generator (§5), rather than adding
methods to the hand-written `sessions` dispatcher. Each method takes one serde
request object and returns `std::result::Result<_, SessionsError>`:

| Method | Request | Value |
| --- | --- | --- |
| `permission` | `{sessionId, branchId}` | `{version, policy}`, with the same fields and meanings as native `session.permission.get` |
| `permissionDefaults` | `{}` | The current index's `ServerConfig.session_defaults.permission_policy`, as the existing `PermissionPolicy` |

`permission` returns the existing `PermissionState` with serde serialization
added at its owner; do not introduce a second version/policy data type.
`permission_defaults` returns the existing `PermissionPolicy`. Preserve the
generator's integer representation for `version` (`number | bigint` in TS).

Generated calls return the value directly. An `Err(SessionsError)` rejects with
`RustError`: `name` is `SessionsError`, `code` is the existing snake-case error
code, `message` is its Display text and `data` is its serde value. There is no
`ok` envelope or new `retryable` field. A read failure is handled by its code and
leaves the Scheduler save unchanged; it does not start an automatic retry.

To preserve those codes, make the existing `SessionsError` a Display-capable,
serde-tagged enum with `code` as the tag and the existing message payload. The
locked generator would give the current non-serializable struct the constant
code `SessionsError`; simply deriving Serialize on its multi-field shape also
does not select its `code` field. The owner error representation must therefore
support the generator. The existing `sessions` wire envelope and codes stay
unchanged at its boundary; do not add a second permission-error hierarchy.

`permission` acquires/restores the target through Agents, retains its existing
per-call Session lease, and reads `PermissionState` from that branch. It reads
no private field, reconstructs no policy and adds no watcher or cache. A missing
Permission throws code `reloading`; missing/closed Sessions and branches retain S2's
existing errors. `permissionDefaults` needs no Session. Both look up the current
index per call; an unavailable index throws code `reloading`. Neither mutates policy
or grants authority.

Scheduler declares no `sessionPermissions` and reads no permission state: a `session` target carries no policy, and a save only stores a `launch` target's optional preset. A launch passes that preset to `sessions.launch`, and Agents caps it against the live host bound as it does for every launch. The save, launch and recorded-policy rules are in [Scheduler §3.3](plugins/Scheduler.md#33-permission-of-a-run): a failed save leaves the job unchanged and a stale CAS is returned without retry. No policy is captured, compared or read before the write.

Workflow A17 continues to use the first actual launch reply's policy for a tool-started run. A
management-started run has no starting branch, so it reads `permissionDefaults` when the run is
created and records that policy before its first stage. These methods add no other pre-launch
policy capture; the Lifetime rule reads `sessionPermissions.permission` before every stage
admission to check that the starting branch is still present.
Full Access selection, CLI permission management and independent model approval
are separate product work; none is implemented by these reads.

## 3. Workflow definitions

Retired with the script-only Workflow. A Workflow definition is one JavaScript
script, and the Workflow owner reads and writes it itself: user scripts under
`<product>/workflow/scripts/<name>.js`, project scripts under
`<workspace>/.dimcode/workflows/<name>.js` and their per-workspace enablement in
`<product>/workflow/enabled.json` ([Workflow](plugins/Workflow.md#4-script-definition)).
No cross-language file binding is exported, so there is no `workflowFiles`
service, no Settings `workflow` source and no `.yaml` definition path.

## 4. Native report settlement

### 4.1 One report per submission id

Use the existing S2 `input` operation and Workflow's inner-v2 report record. No
new report service or operation id is introduced. The destination branch accepts
each `submissionId` once ([sessions §6.2](appserver/sessions-service.md#62-input)):
a resubmission writes nothing and replies the first input's receipt, also while
that input is still unpublished. A report retry therefore needs no proof that an
earlier writer ended.

The S2 contract is in [sessions §6.2](appserver/sessions-service.md#62-input)
and [§8.3–8.4](appserver/sessions-service.md#83-agents-index-reload), with matching
[session-access A.6 / Appendix B](contracts/session-access.md#a6-errors) and Chinese
copies. For every caller, typed Rust or named service, the admitted task retains
the actual append/publication work and lease until its own outcome; index reload
cannot substitute an early `reloading` reply, and dropping a result does not end
it. `sessions` captures its calling row only to refuse input from a row that stopped
before admission (`reloading`, nothing written); it does not hold the row: a row
reloads without waiting for the inputs it admitted, and its next generation
resubmits. Request, reply, input
event and publication contracts are unchanged.

### 4.2 Recovery order

One configured Workflow process row owns its run store and report tasks. The
next generation starts recovery after the ordinary row lifecycle allows its
business work to start. It resubmits each pending report with its stored
`submissionId`, as [Workflow §3.4](plugins/Workflow.md#34-report-ownership-and-recovery)
requires; the reply settles the record. `ambiguous` (several inputs written before
branches accepted each id once) settles it delivered with a violation log.

No host epoch or row key is stored. The persisted file stays inner v2; no field,
version reuse or migration changes. `attempt_open` is still written but no
longer decides recovery; removing it needs an explicit format decision.
Workflow still owns record writes and waits for their success/error before
closing storage.

## 5. Implementation ownership and acceptance

| Owner | Repository-local implementation |
| --- | --- |
| Agents / S2 | Provide `SessionPermissions`; make the existing owner error exportable with stable codes; preserve S2's envelope; implement admitted `input` lifetime |
| TypeScript assembly / SDK | List `sessionPermissions` in existing `build.rs` exports; commit generated declarations and SDK re-exports |
| Workflow / Scheduler | Concrete owner rows and business flows; actual recovery evidence |

Use the existing `rutis_bridge::build::Exports` list in
[`crates/dim-app-server/build.rs`](../../crates/dim-app-server/build.rs):
`.service("sessionPermissions", "crate::agents::SessionPermissions")`.
`catalog.export_all(exports::all())` already installs that route. The owner
plugins provide the typed values; no hand-written dispatch or additional wiring
plugin is introduced. New exports use `&Ctx` wherever the original caller's row
is needed. The existing `sessions` service keeps its hand-written dispatcher under §4,
rather than changing the S2 service's binding contract.

Implementation regenerates [`npm/branch-services.d.ts`](../../npm/branch-services.d.ts)
through the same Exports list and re-exports its generated service/data types
from `dimcode/plugin`. Do not hand-write TS interfaces or commit declarations
for methods not implemented. Spell exported fallible returns as
`std::result::Result<T, ErrorType>`, following the current generator's alias
limitation documented in [C5](branch-typescript.md#open). The proposal adds no
rutis marker mechanism or dependency on a future export facility.

Architecture review belongs to eric8810; Agents/storage review to yyhhyyyyyy;
binding and plugin delivery to zerob13. These are requested repository-owner
reviews, not requests for rutis to add an API.

Delivery order: accept this contract, implement the native bindings with their
Node fixtures, confirm each plugin's remaining Ready choices, then implement
the business package. The binding fixtures demonstrate reads, source authority
and native I/O ownership without implementing a Scheduler/Workflow engine.
Complete save/list/start/report behavior remains the plugin implementation's
acceptance, after Ready. #126 can proceed once either consumer is Ready and
must land before repeated-Session shipping.

Required flow evidence, with disposable homes and the real Node binding (the
business assertions are completed with the subsequent plugin implementation):

1. Use generated `sessionPermissions` from a real Node row. Narrow a branch after creation; `permission` reads dispatched state, not config. Missing index or Permission rejects with `RustError`/`SessionsError` code `reloading`, not an `ok:false` envelope. Check the other owner codes and serde error data. Cover index/Permission reload and host defaults.
2. Hold report input before admission, after admission before append and during
   publication. Index stop before admission returns `reloading` with no write.
   After admission, typed Rust and named calls return their own result across
   index reload. Dropping a Rust result does not cancel admitted input. A row
   reload does not wait for its admitted input; the next generation's
   resubmission, during and after the held write, replies the same receipt.
3. Crash Node while the old native report write is held. The replacement row
   resubmits; once the write is released it is answered with that input, and the
   branch holds one report. Crash between the marker write and native invocation:
   recovery writes the report once. Repeat over host restart.
4. Hold a store replacement during unload, including a failed replacement of
   the reply state. Storage closes only after admitted writes settle; recovery
   resubmits and does not duplicate a report.

Compile the packed SDK fixtures against regenerated types, using both permission
methods and all four file methods. Verify the export list and methods are present;
a generator warning that omits a required method does not satisfy acceptance.
Reuse the existing public SDK and Node flows for this evidence.

The generated permission export is covered by `node_session_permissions_reads_live_policy_and_survives_index_reload` and the packed SDK fixture: live branch updates, host defaults, owner errors and serde error data, missing Permission during index reload, and unchanged consumer generation. Existing S2 flows protect the legacy error envelope. Scheduler reads no permission state, so no Scheduler acceptance depends on the export ([Scheduler §3.3](plugins/Scheduler.md#33-permission-of-a-run)).

The file binding has a real Node source/authority flow for PluginFiles and packed
SDK checks for all four generated methods. It covers raw Bytes, directory kinds,
fixed-prefix writes and preserved modes, row isolation, host-root validation,
traversal/numeric-root/symlink refusal and dependency reload. The non-UTF-8 name
case is Linux-only and is not covered by local macOS verification.

Native input flows cover a row reload during Session restoration, index reload
during publication, row reload before append, input from a cleanup during unload,
and a real Node crash while native append is held. A resubmission during and after
the held write replies the first receipt, and the branch holds one input. Rust
named-service calls retain admitted work when their result is dropped; a native
full-server flow also directly drops the typed Rust future after admission and
verifies its input still publishes once.

The native input tests hold the public TimelineStore I/O port and existing Session
restore assembly, with no production hook. Workflow records its report-specific
evidence and remaining real-package acceptance in [§3.4 and Appendix D](plugins/Workflow.md);
#234/#237 alone establish process placement and dependency behavior. Readiness
follows each owner's design document. #126 remains a shipping prerequisite after
Ready; #248/#255 optional-tool work is independent of these source and authority reads.

## 6. Rule check and ablation

| Rule | Answer |
| --- | --- |
| §4.1 | Policy/file reads change no owner's state; report input goes through S2 and InputQueue. |
| §4.2 | Accepted input is never recalled; interruption uses existing withdrawal/stop semantics. |
| §4.3 | No before callback, asynchronous commit hook or publication phase. |
| §4.4 | Native services know no Scheduler job or Workflow run/report marker; they expose reads and own admitted I/O. |
| §4.5 | No new event/batch; Workflow's existing file transaction precedes each guarded effect. |
| §4.6 | Definition text enters context only in existing adopted stage inputs or tool results. |
| §4.7 | PermissionState and S2 are read through their owners; Settings restricts file access to definition directories without exposing another owner's files. |
| §4.8 | All changes close in repository-owned bindings; the requirement table below gives owners and alternatives. |
| §4.9 | No new Timeline fact, host epoch, task log or persisted root/row handle. |
| §1 | No App Server scheduler/workflow engine; its changes are access and assembly. |
| ADR 002 D1 | Run state stays process-owned; optional tools remain Session parts. |
| ADR 002 D2 | Existing Agents and Settings providers supply ordinary typed services; rutis generates their exports, without a wiring/adapter plugin. |
| ADR 002 D3 | Native readiness depends on no optional package; the file binding shares the already-injected Settings owner. |
| ADR 002 D4 | Definitions/enablement remain business sources; installed package paths alone are structural options. |
| ADR 002 D5 | Rust serde types and public methods generate the named dispatch and TS contract; failures are generated RustError, Bytes is Uint8Array; no hand-written new binding. |

Ablation: keep two distinct policy reads to avoid an implicit fallback from a
missing branch to host authority. Four file methods serve read/list/save and
fixed-directory creation. Selectors replace raw root indices and an unnecessary
root lookup method; native checks enforce directory and write authority.
Do not export root registration, removal, chmod or generic leases. Two plain Rust
types reuse the existing export generator and its caller-context/error handling;
there is no separate permission/file wire envelope or dispatch implementation.
One immutable package scope on the original row is required for per-row file
authority; it is not a global root registry. Reuse the native EntryKind instead
of defining a second wire enum. Root equality with canonical host roots already
guarantees absolute paths, so no second absolute-path check is needed.
The admitted input task keeps native I/O alive across a dropped bridge result or
Rust future. Other S2 methods keep their existing cancellation behavior. The
branch accepting each `submissionId` once replaces a row drain, pending-call
registry, host epoch and report queue. Keep the existing transactions; the
attempt marker stays in the agreed format until a format decision removes it.

## 7. Requirements raised to mechanism owners

| Item | Problem, existing alternatives and requested change | Ordering / owner |
| --- | --- | --- |
| Public run-store binding | Process-typescript §5.2 supplies the existing provider at the authorized product root, preserving the API and FileStorage authority. Public Node storage acceptance is implemented; report-specific evidence and package acceptance follow Workflow §3.4/Appendix D. | App Server binding delivered; business acceptance remains under #70/#71 |
| Permission reads | Config/history do not provide dispatched Permission. Agents supplies `SessionPermissions` through generated exports (§2). Scheduler reads none: a launch passes its preset to `sessions.launch`, which caps it (§2, [Scheduler §3.3](plugins/Scheduler.md#33-permission-of-a-run)). | Binding delivered by #259; no Scheduler acceptance depends on it |
| Native input settlement | An early index-unload reply or dropped bridge result is not a writer-termination proof. Retain admitted native input; the destination branch accepts each `submissionId` once, so a retry resubmits; verify §5. | Before P7 report acceptance; Agents and TS binding owners, #71 |

No external capability request is established. If an actual acceptance flow
cannot be implemented with the locked APIs, record the reproduction, the
existing API that fails, required generic behavior, ordering effect and owner
in a Dim issue before proposing a rutis dependency. Do not turn untested
behavior into a request for a new protocol.
