# SessionImport

Overall design: [overview](../overview.md). Scope: process ([ADR 002](../../adr/002-plugin-scope.md) D1).
Rules: [design rules](../../architecture/rust-agent/principles.md), [plugin contract](../plugin-contract.md)
([ADR 006](../../adr/006-plugin-contract.md)), [session access](../contracts/session-access.md).
Issue: [#2585](https://github.com/arcships/dim/issues/2585). Delivery status belongs in the issue.

A foreign conversation cannot become native history today except through [Migration](Migration.md),
whose writer is private to its own task engine and source. SessionImport turns that writer into a
contract: a source-agnostic module that receives a canonical transcript as data and produces the
Session's facts. Parsing stays with the importer. The extraction centralizes fact synthesis,
provenance and refusals. The online design adds identity and receipt handling once §7 is available.

## 1. Layer, and why not a plugin face

The deliverable is a **core crate**, `crates/dim-import`, whose face any caller reaches in process
(the Rust API) or across languages (the `sessionImport` data face). It is not a face that a plugin
provides:

- `timeline.append` rejects the core domains (`input`, `step`, `model`, `turn`), so a plugin cannot
  write history, by design ([plugin contract §5.1](../plugin-contract.md#51-timeline-facts));
- the writer needs the store, which a plugin does not own.

So the part that writes imported history must itself be an owner. What a plugin *can* do is call the
face with data, as proposed for the second adapter.

## 2. Use and scope

The extraction gives [Migration](Migration.md) the transcript contract, fact synthesis including
paired tools and the continuation baseline, per-source provenance and refusals. Migration keeps
its legacy parsing, settings, providers, accounts, scheduler, task engine, ledger and terminal.
The service face is mounted in test hosts for `preview` and `apply` validation (§7).

In the target design, source importers call `preview` and `apply` with a canonical transcript.
OpenWebUI is the planned first foreign adapter. The CLI reaches the same methods through the
importer, with one command per export file. SessionImport will define identity and digest outcomes
(§6), and SessionStore will own atomic publication and receipt persistence (§7). Source parsing,
discovery, UI, task records, credentials, and historical execution stay with their respective owners.

Not a Capability: it folds no branch state and rebuilds nothing.

## 3. The canonical transcript

The contract at the seam is data, versioned, with no prose and no heuristics. It carries native
parts, because the imported context baseline replays each record verbatim:

```text
ImportedSession {
  version,
  source, sourceId,              // identity, e.g. "openwebui", the chat id
  cwd, title?, model?,
  provenance?,                   // §4; absent: the module's own names
  records: [ Record ]
}
Record {
  role: user | assistant | tool,
  at: unix millis,
  sourceId,                      // the source message id
  inContext,                     // default true
  parts: [ MessagePart ],        // the native part type
  content?                       // the original MessageContent, when the source has one
}
```

Tool calls and results pair by call id, and a call id may be used again once its result settled. A
result closes an outstanding call. A result without one, a second call while its id is open, a
call left open at the end, an incompatible part or a native event above the existing 8 MiB limit
produces a refusal with its zero-based record index. Both sides of each pair must agree on
`inContext`. A call included without its result is unfinished. A result included without its call
is unpaired. Fully archived pairs stay in history and are omitted from the continuation context.
If supplied, `content` must encode the same native message as `parts` so that the stored history
and the context used for continuation agree.
A session-wide provenance or compaction fact above that limit rejects the transcript as a whole.

## 4. Provenance belongs to the source

A source that predates this contract already writes names other readers may depend on: Migration
opens its history with `migration/imported`, tags facts `migration:legacy-import` and
`legacy-message:{id}`, and records its baseline under strategy `migration`, with
`legacy-effective-context` as the compaction diagnostics source. The transcript carries these
names in `Provenance { event, data, tag, recordTag, strategy, contextSource?, label }`.
If `contextSource` is absent, the diagnostics use the transcript's `source`. A transcript with
no `provenance` gets `import/imported`, `import:{source}`, `import-record`, and `strategy` and
`label` equal to its source name.

## 5. The face

`sessionImport` is a process service: a catalog name and a `HostDispatch` at `host_key("sessionImport")`,
so a TypeScript or Python row calls it by name with JSON data and adds no binding of its own.

```text
sessionImport.preview(ImportedSession) -> { session, refusals: [ { record, kind } ] }
sessionImport.apply(ImportedSession)   -> { sessionId, outcome: imported | already_imported | conflict }
```

`preview` writes nothing and answers what the Session would contain and which records it refuses —
the same refusals, by the same kind and record, that `apply` reports. `apply` commits one Session per
call once the publishing owner provides the operation in §7. For the extraction, `preview`
returns the canonical transcript as `session`. A refused `apply` carries the same indexed
`refusals` in its error data (`code: refused_records`). Invalid transcript envelopes carry
`invalid_transcript`. A valid `apply` carries `publish_unavailable` until SessionStore can commit
the Session, facts, provenance and receipt together.

## 6. Identity, receipts and conflicts

In the online design, `source` + `sourceId` identifies the import and the digest identifies its
content. A repeat with the same identity and digest answers `already_imported` without writing.
The same identity with a different digest answers `conflict` without writing. Receipts are private
persisted data in the existing
generic document store, as Migration's are, and they survive the deletion of the Session they name: a
retry after the user deleted the target answers `Deleted` and does not resurrect it.

## 7. Who publishes the Session

The offline writer Migration uses takes an exclusive lease on `dimcode.sqlite.lock`, so a running
daemon cannot share it. Offline publication is available through Migration. Online publication is
future work, so a valid `apply` returns `publish_unavailable`. The extraction computes no transcript
digest and records no import receipt.

- **Offline (Migration today).** The module converts and the caller's leased store publishes, as
  Migration does now.
- **Online (the goal).** The module validates and converts; SessionStore accepts and publishes,
  committing history, catalog, ownership and receipt atomically. [#2455](https://github.com/arcships/dim/issues/2455)
  proposes `prepareSession` / `stageSessionBatch` / `publishSession`; this design does not invent a
  second publish path and waits for that owner. Acceptance then includes two concurrent imports of one
  identity, a commit whose reply is lost, and a retry that lands on the same target while clients see
  zero or one complete Session.

## 8. What the Session looks like

Creation composes the ordinary configuration. Imported Sessions take `origin: unknown`, which the
default catalog page already lists, and the `SessionConfig.interactive` default of `true`
([classification](../appserver/session-classification.md), [session access §A.1](../contracts/session-access.md));
a source that must be classified otherwise is the classification owner's decision. The `cwd` is the
caller's, and project authorization is the ordinary `session.create` check.

The facts are the ones Migration writes today, and the ordinary renderer, context read, compaction
and query see nothing special:

```text
{provenance}                        // §4
input/message (append) + input/applied + input/consumed     per user record
step/text | step/thinking, model/content, model/output-end  per assistant record
step/tool-use-start, step/tool-use                         per tool call in an assistant record
step/tool-result                                           per tool result, paired by call id
context/compact + context/compaction-start + context/compaction   once, over the records
```

Turn boundaries are not part of it. Each fact carries its source timestamp and the record's batch;
no model request, tool dispatch, approval, permission decision or usage measurement is produced, and
no historical tool runs.

## 9. Verification

The extraction has the following checks.

- Migration flow tests compare the event sequence, source times, batches and tags with the old
  writer. The characterization checks that dynamic IDs still refer to the correct facts and that
  compaction diagnostics preserve `legacy-effective-context`.
- A JSON round trip through the face preserves the compaction diagnostics source. When
  `contextSource` is omitted, the Rust conversion uses the transcript's `source`.
- Call IDs can be reused after settlement. Each result keeps the turn that issued its call. An ID
  reused while the first call is open is refused as `DuplicateCallId` by preview and fact synthesis.
- The host dispatch flow checks both mixed `inContext` directions through `preview` and `apply`,
  including reuse of a settled call ID. Both operations report the same refused record and kind.
  Fully included pairs appear in the continuation context and fully archived pairs stay in history.
  Valid `apply` requests reach `publish_unavailable`.
- The `foreign_import_face` flow checks TypeScript and Python lookup of the fixture-mounted face
  and the same `preview` reply in both runtimes. CI runs it in the existing Python plugin step
  when Node checks are selected and `DIM_CI_PYTHON_PLUGINS` is enabled. A local run needs
  `DIM_TEST_NODE`, `DIM_TEST_JS_RUNTIME` and `DIM_TEST_PYTHON`.

Once online publication is available, import a foreign fixture with tool results and verify it
appears in the default catalog. Submit one sentence and verify that the first model request carries
each role, message and pair once and dispatches no historical tools. Repeat `apply` to verify
`already_imported`, then change the transcript under the same identity to verify `conflict`.

## 10. Rejected alternatives

- **A second source inside `dim-migration`.** Keeps the writer private, so the next source is again a
  product change; the seam stays hypothetical.
- **An owner-provided write operation on `timeline`.** Would let any plugin write core domains and
  abandon the ownership rule in [plugin contract §5.1](../plugin-contract.md#51-timeline-facts).
- **A plugin-provided data face.** Cannot hold the store; §1.

Fallback: if no second adapter follows, this extraction is reverted — one adapter does not justify a
seam.

## 11. Rule check

- §1 and ADR 002 D1–D3. The process service owns the transcript contract. Migration depends on that
  core converter and retains its own lease, ledger and transaction. Session and branch parts gain
  no dependency. The extraction defines a process part and mounts it in test hosts. Production
  registration belongs to the online design.
- §4.1–4.3. Conversion requests no state change from a running branch. Historical `input/applied`
  and `input/consumed` keep their original handover. No `before` handler participates.
- §4.4–4.7. Existing readers consume ordinary native events and the committed effective-context
  baseline. Each source record ends an atomic batch. No historical command runs, and the
  converter reads only its input data.
- §4.8–4.9. Publication remains with the store owner. Only history needed to read and continue the
  conversation enters the timeline. Process configuration and UI status stay with their owners.
- ADR 002 D4–D5. The process part carries no business configuration. JSON defines the transcript,
  preview and refusal data. The test hosts exercise the same `sessionImport` name from Rust,
  TypeScript and Python.
- Ablation. One conversion computes both the facts and their record refusals. It replaces the
  separate tool-pair scan in preview. The second-adapter condition in §10 still applies.

## 12. Requirements raised to mechanism owners

| Owner and issue | Problem and existing contract | Required capability and effect on ordering, interruption and reload |
| --- | --- | --- |
| Session/Store, [#2455](https://github.com/arcships/dim/issues/2455) and [#2585](https://github.com/arcships/dim/issues/2585) | The offline writer holds the database lease. Ordinary Session input would execute history. `timeline.append` excludes core domains. | Confirm the face and per-source provenance. For online adoption, commit an ordered history, ownership, catalog and receipt in one publication. Concurrent or interrupted callers must see zero or one complete Session and recover the same receipt after reload. |
| Agents, [#2585](https://github.com/arcships/dim/issues/2585) | A source `cwd` is data. Imported history cannot grant access to an external workspace or choose its permission profile. | Apply normal configuration and workspace authorization before creation. Keep the accepted `origin: unknown` and `interactive: true` defaults. The decision precedes all writes and adds no timeline event or recovery state. |
