# Workflow: script-only 决策

Status: **Accepted, 2026-12-02.** Implementation is not part of this record.


## Context

The current native Workflow supports two definition shapes:

- `kind: steps`: a declarative stage/parallel model;
- `kind: script`: a JavaScript program that creates stages at run time.

The agent-facing `workflow` tool only lists, starts, inspects and stops saved definitions. It
cannot author or submit a workflow. The product therefore has an execution engine but no
agent authoring path.

The requirements for the next step are:

1. the agent is the primary author;
2. a script is the authoring format;
3. a child process is acceptable later, but not required for the first slice;
4. runs must be recoverable, and individual activities must be controllable;
5. the always-visible description carries the basic routing; a skill carries deeper
   authoring guidance and is loaded only when needed.

`kind: steps` has no users. Maintaining it would keep a second parser, validator, execution
model, prompt surface, test matrix, recovery model and control model.

## Decision

### D1. The product is agent-first

The primary author is the agent in an interactive Session. Human management surfaces
(CLI, panel, saved definitions) remain, but they are not the definition of the product.

### D2. Workflow definitions are script-only

`kind: steps` is removed. There is no new DSL, no compatibility parser for steps, and no
second authoring frontend.

A saved definition and a one-off submission both contain a script. The agent may start a
saved script or submit a new script.

### D3. Steps are removed everywhere, not only from the native owner

No owner may keep a steps execution path. The TypeScript package owner is removed; keeping it
would preserve a second steps implementation.

### D4. The script-only schema gets its own format decision

Removing steps is an incompatible change. `dim.workflow/v2` must not be silently reused with
a different meaning merely because it already supports `kind: script`.

The implementation must choose an explicit script-only version, for example
`dim.workflow/v3`, or a new script schema name. v1 and the steps-capable v2 are removed.

### D5. No compatibility layer at all

There is no compatibility reader, legacy decoder, fallback path or read-only steps mode.

- Old `dim.workflow/v1` definitions are not read.
- Old `dim.workflow/v2` steps definitions are not read.
- Step-shaped run records are not interpreted by the new runtime.
- No migration converts old definitions or runs.
- No package owner may expose a steps compatibility path.

The implementation may fail with a clear incompatible-store/incompatible-definition error or
start a fresh store; it must not silently reinterpret old data. This is intentionally
destructive in exchange for one script-only semantics.

### D6. Scripts run directly; there is no static plan IR

A script is not lowered to a language-neutral DAG before execution. It runs in the workflow
runtime and emits durable activity records at host-call boundaries.

A static workflow IR is not required. The script runs directly and records activities.

### D7. Every run owns an immutable script snapshot

Before a run starts, the exact script bytes, language and exact args are written atomically to
run-owned storage. A script supplied by path is copied; the original path is not the recovery
source. A missing or corrupt snapshot fails closed.

The snapshot is not version management and has no version number or history. A hash is only an
integrity/equality check; it cannot substitute for the bytes.

### D8. Recovery and control use an activity journal

Every host call receives a deterministic `callIndex` at invocation, before dispatch. The
activity identity is `(runId, callIndex)`. The activity record stores kind, input hash, state,
child Session and output/error.

The activity identity is the idempotency key for stage input, child launch and other external
effects. On resume, the script is replayed from the snapshot; completed activities with the
same input hash return cached results, and unsettled activities are reconciled or redispatched.

Control is replay-based:

- `pause`: terminate the script runtime, stop new dispatch, let in-flight activities settle;
- `resume`: create a new runtime and replay from the snapshot;
- `stop`: cancel in-flight activities and settle.

The first version has no node-level retry or skip. A CPU-bound script with no host call is
interrupted by the runtime; the contract does not promise arbitrary-line pause.

### D9. The agent tool surface is list/start/submit/status/control

`start` runs a saved script. `submit` accepts a new script. `status` and `control` expose
`callIndex`, kind, label/phase, state, attempt and child Session. The exact action names are
provisional.

The always-visible description covers routing, explicit opt-in, actions and the result
contract. A `workflow-authoring` skill covers script hooks, topology, recovery, control and
anti-patterns, and is loaded only when authoring a new script.

### D10. The execution runtime is an adapter

The first slice uses rquickjs in the existing process. The engine consumes a runtime interface
so a dedicated thread, child process or another JS runtime can replace it later. The runtime
must support interruption, cancellation, disposal and the activity boundaries above.

### D11. Events and retention

Run/activity/progress/report changes are exposed through the initiating Session's event
channel; a status snapshot is authoritative on reconnect. Events are not model context.

Run archives are retained permanently. Paused runs do not count against run admission.

## Consequences

- Delete the steps decoder/validator/executor and its definition examples.
- Delete or rewrite steps tests, CLI/panel examples and documentation.
- Remove the steps path from every owner. Delete the TypeScript package owner.
- Introduce an explicit script-only schema version; do not reuse v2 with different semantics.
- Add run-owned script/args snapshots, an activity journal and replay.
- Add `submit` and `control` to the agent-facing surface.
- Add a description and a gated authoring skill.
- Delete the steps decoder, executor, examples and tests; do not add a legacy reader.
- Do not read v1, v2 steps definitions or step-shaped run records.
- No migration is provided. An old store either fails with a clear incompatible-format error
  or is replaced by a fresh store; it is never reinterpreted.

## Non-goals

- No new DSL or declarative stage model.
- No steps compatibility layer.
- No static plan IR.
- No child process in the first slice.
- No holes, amend, artifacts or saved-workflow version history in the first slice; those may
  follow after the script + journal + control contract works.

## Open decisions

- The exact script-only schema name and the old-store failure/reset behavior.
- The exact status/event payloads and the ordinary-permission approval text for `submit`.
- The removal order for the old settings source; the TypeScript package owner is removed.
