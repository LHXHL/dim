# Thread overview inventories

Scope: Session-scoped Attachments and CollaborationSession reads over existing file and branch facts.
Issue: [#2514](https://github.com/arcships/dim/issues/2514). Delivery status belongs in the issue.

This is the owner design for the bounded reads used by Desktop, Web and TUI thread overviews. The
first delivery is split into [#2511](https://github.com/arcships/dim/issues/2511), which supplies
sources and generated media, and [#2512](https://github.com/arcships/dim/issues/2512), which supplies
finished delegation history. Those issues own their concrete method names, wire fields and cursor
encoding. This document fixes the shared behavior without prescribing those bindings.

## Use and scope

A newly attached client needs a compact, read-only account of what a Session consumed, produced and
delegated without walking all history, maintaining a device-local ledger or reading daemon files.
The proposal adds two public reads:

- **Sources and outputs:** Attachments lists ordinary uploaded attachments, screenshots and
  generated media with recorded, readable file references. It returns metadata and references for
  the existing byte read.
- **Finished delegations:** CollaborationSession lists terminal delegation records. A client can
  fold them into the existing unfinished-request projection.

These reads serve any authorized client. `session.history`, `attachment.read`, child Session
attach/history, `session.exec.*` and live notices keep their current contracts. Branch titles,
external web/MCP usage, PR watches and source-control state are outside the first cut.
`session.branch.get` remains the on-demand read for a branch's `purpose`.

The proposed reads use the existing Session method table. The two owners build their own projections
from existing facts. The design adds no Capability, overview store, UI-only Timeline fact, client
persistence or model-context path.

## Own contract and dependencies

### Shared read contract

Every page uses existing [Session method admission](../contracts/session-boundary.md#a1-method-contributions).
Rpc authorizes and acquires the named Session. The provider resolves the requested branch where
applicable before reading its rows. A cursor and returned IDs convey no authority.

A first page accepts an optional `through` at or below the owner's published head for the requested
scope. It defaults to that head. A client may supply the corresponding published cutoff of its
attached display window. The owner rejects an invalid cutoff, including one beyond the published
head. Cutoffs apply to their declared scope. A branch position does not establish a Session-wide
ordering across branches.

The first page fixes and returns `through`. When paging can continue, the response also returns an
opaque cursor. A continuation supplies that cursor and the original `through` from the reply. The
server admits each call using the current connection's access. On any authorized connection, the
same inventory, Session, branch/scope, query and cutoff identify the same window. A mismatched
continuation fails.

Eligibility and sort position, including the stable tie-breaker, are determined as of that cutoff.
Only committed facts published through the cutoff can establish eligibility or satisfy required
correlations. A row that becomes eligible after the cutoff can appear only in a fresh bounded window,
even if it would sort ahead of the current cursor. Later pages and retries traverse
the same deterministic newest-first order. Each owner bounds both scanned candidates and returned
rows. A sparse or empty page can still have a continuation. The owner's terminal indication is
authoritative.

Each row keeps its origin Session/branch and the originating message, turn, request or tool identity
when recorded. Optional provenance may be absent. The owner supplies a stable row identity so clients
can fold retry, history and live observations of the same occurrence into one row. Invalid input and
interruption end the read with an error and create no fact. The implementation issues define concrete
limits and error replies using the existing Session method contract.

### Sources and outputs (Attachments)

[Attachments](../plugins/Attachments.md) currently contributes `attachment.put`, `attachment.import`
and `attachment.read` to `sessionMethods`. In the proposed design it also owns the Session source
inventory. To implement that operation, the Session part adds a declared dependency on the
[`timelineTree` data face](../../architecture/rust-agent/plugins/TimelineTree.md#events-and-lifetime)
and calls `read` on the selected branch at the page's cutoff. It already uses SessionStore's process
[`sessionFiles` data face](session-files.md#9-interface) for Session-owned file data. SessionStore continues to own file IDs, immutable bytes, ownership, fork
sharing and deletion. The inventory returns a consistent page of values in one call. Attachments
validates the query and owns interruption and settlement under the Session method lifecycle.

The read covers user-uploaded files, screenshots and generated media whose recorded reference can be
opened with the published [`attachment.read`](../plugins/Attachments.md#file-import-and-read).
Rows retain the existing `fileId` and any recorded metadata such as name, MIME type, size and time.
The byte read continues to check that the named Session owns the file. Media with no compatible
reference stays in its existing history representation. Old hand-written paths remain message text.
For newly submitted ordinary uploads, #2511 owns retaining the file ID while preserving text
presentation. [CLI attachment input](../cli-attachment-input.md) describes the submission path.

Within the source Session and branch where recorded, identity is the originating committed record
plus a stable item identity within that record. A Session file fact serving as the origin uses its
existing file ID. History and live projections use the same key for the same occurrence. Distinct
occurrences can reference the same file, and several items can share one origin. #2511 owns the
concrete key fields and how they are derived from the recorded facts.

### Finished delegation history (CollaborationSession)

[CollaborationSession](../collaboration-timeline.md#unfinished-delegation-read) owns the proposed
paged history operation on its existing `sessionMethods` face. It already calls `timelineTree.read`
for the selected branch. Its existing durable inputs are the request, delivery and result facts.
Collaboration retains task execution and settlement. The read returns a consistent page without
changing the lifetime of a request or child Session. CollaborationSession owns interruption and
settlement of admitted page calls under the Session method lifecycle.

The proposed read preserves the terminal semantics of the existing `session.collaboration.finished`.
Every committed `collaboration/result` is terminal, including completed, failed and cancelled
outcomes. An explicitly failed request delivery is also terminal. In-flight requests belong in the
existing `session.collaboration.pending` read. The terminal row keeps its outcome plus any recorded
child Session, member identity, task title, model/provider and start/end timestamps. A failed delivery
can have no child Session. Unknown fields stay absent.

The row key is the parent Session/branch and the `collaboration/request` event ID, exposed as
`eventId` by `session.collaboration.pending`. Two requests to the same member are two rows. Clients
fold pending, finished and live observations by that key. The inventory returns summary values and
child identity when recorded. Child content still goes through existing Session attach/history
admission. The returned ID grants no additional access and implies no parent-child admission check.

### Lifecycle, recovery and authorization

An attach, reconnect or Session switch replaces the client's local projection. The client discards
in-flight replies addressed to the previous projection. After reconnect it may resume the last
accepted cutoff and cursor for the same scope, folding rows by identity. To include later facts it
requests a new first page at the current head. If a continuation fails, the client surfaces the
error and starts a new bounded window only on a fresh request.

Each provider settles an admitted read under the existing interruption and unload rules. An
interruption or applicable timeout stops the page read. Detach and disconnect drop the client
projection and do not cancel Session or Collaboration work. Session deletion, fork and file ownership
follow their existing owner contracts.

## Client use and compatibility

Clients request the initial page after attach alongside existing owner reads, without delaying input
or execution. They stop at the owner's terminal indication and fold accepted pages with loaded
history and live notices by row identity. A terminal summary settles the matching pending request in
the client projection.

Discover a contributed read through [`session.methods`](../contracts/session-boundary.md#a1-method-contributions).
Without the source read, show supported references in the already loaded [history window](session-history-window.md).
For finished delegations, [#2524](https://github.com/arcships/dim/pull/2524) introduces
`session.collaboration.history` as a discoverable summary read. If it is absent, clients can call
`session.collaboration.finished` for its most recent 50 detailed rows. The method name alone does
not indicate paging support. Continue only when the reply supplies `next`, using its `through`.
If neither method is present, use terminal facts in the loaded window. Keep
`session.collaboration.pending` as the unfinished baseline where supported and show the bounds of
each fallback.

## Verification

The implementation issues own flow tests for observable behavior:

1. A first page accepts an older published cutoff or defaults to the published head. Invalid
   cutoffs, including one above the head, are rejected. Retries and continuations preserve eligibility
   and sort position and neither duplicate nor skip rows across sparse pages.
   Make a previously uncorrelatable row settle after the cutoff with a sort position ahead of the
   old cursor. It stays absent when the first page is replayed and when paging continues. A fresh
   window includes it once. Disconnect after page one, authorize a fresh connection to the same
   scope and resume the stored cursor and cutoff. Paging to the end returns each remaining row in
   the original window once. Discard delayed replies to the old projection.
2. Every page goes through existing Session admission and branch resolution. Foreign file IDs fail
   the ownership check in `attachment.read`. The inventories return neither bytes nor transcripts.
   Child content continues through existing Session attach/history admission.
3. The source read returns ordinary uploads and readable generated media through existing file IDs,
   preserves known provenance and ignores old hand-written paths. Fold an occurrence seen in the
   overview and live/history into one row, while retaining multiple items from the same origin.
4. Finished delegation rows distinguish completed, failed and cancelled results from failed
   delivery and preserve one row per parent branch and request event. Leave unknown child/model
   fields absent. A pending row settles in place when the matching terminal fact is seen.
5. On older daemons each fallback stays visibly bounded, with no added history scan.

Use isolated `--home`/`DIMCODE_HOME` for local checks. Reuse existing App Server/integration flows.

## Ablation review

A single Attachments read covers the shared Session authorization and byte references of uploads
and generated media. A separate CollaborationSession read follows the ownership and correlation
rules of delegation facts. The cutoff fixes eligible rows and sort order, and the cursor resumes
that order without exposed storage details. Existing discovery, byte reads, delegation reads and
notices cover the rest of the flow without another store, wrapper or worker.

## Rule check

See [design rules §1, §4, §5 and §7](../../architecture/rust-agent/principles.md) and
[ADR 002 D1–D5](../../adr/002-plugin-scope.md).

| Rule | Application |
| --- | --- |
| §1, parts and Capability | Attachments and CollaborationSession contribute Session methods. The added reads do not fold or write Timeline state and add no Capability. Rpc routes calls to the owner. |
| §4 rule 1, commands for another owner's state | The projections are read-only and issue no state-changing commands. |
| §4 rule 2, handover | Live-to-terminal reconciliation consumes already published facts and needs no handover event. |
| §4 rule 3, before callbacks | The read path needs no Timeline before callback. |
| §4 rule 4, core mechanism | Timeline, Dispatcher, lifecycle and Session facades remain generic. |
| §4 rule 5, atomic batch | Eligibility uses published committed facts and the existing batch boundary at the cutoff. |
| §4 rule 6, model context | Inventory values are UI reads and never enter model context. |
| §4 rule 7, public interaction | Providers use public owner operations. Rpc only routes the contributed methods. |
| §4 rule 8, mechanism requirements | Existing history and file reads, method registration and interruption provide the mechanism. |
| §4 rule 9, facts in Timeline | Existing facts drive projections and live notices. The reads add no UI-only fact. |
| §5, responsibility | Each provider owns its query and cancellation. SessionStore owns file storage and ownership, and Collaboration owns delegation settlement. |
| §7.2, owner calls and values | Each call reaches the owning operation. File data uses the SessionStore face, and the inventory returns values and IDs without transferring handles. Callers cannot assemble a consistent bounded inventory from bytes or notices. Cutoffs and cursors carry paging intent while the provider keeps correlation and ordering internal. |
| §7.2, lifecycle and interface | Providers own cross-scope read settlement under the Session method lifecycle. These additive queries serve new read intents on existing owner faces. There is no replaced face to retire. |
| ADR 002 D1–D3 | Session owners contribute their own reads, with no wiring part or core dependency on optional owners. Attachments uses the enclosing process file service. |
| ADR 002 D4–D5 and ADR 008 | No loader or business settings are added. Requests, replies and errors are language-neutral data. Implementation issues own the bindings and deliverables. Accepted ADRs are unchanged. |

## Requirements raised to mechanism owners

None. #2511 and #2512 own the proposed read contracts, concrete method names, fields, cursor encoding
and flow tests.
