# Workflow

Status: script-only design. This document replaces the steps, `dim.workflow/v1` and
`dim.workflow/v2` design. Implementation detail is in
[Workflow script implementation contract](../research/workflow-script-implementation-contract.md).

## 1. Scope

- The agent is the primary author.
- A workflow is one JavaScript script.
- Saved scripts are `.js` files with strict JSON metadata.
- There is no steps model, no DSL, no v1/v2 compatibility reader, and no migration.
- The first version supports stage calls, progress annotations, pause, resume, stop and final
  report. It does not support node-level retry/skip, artifacts, holes, nested workflows or
  changing a run's script.

## 2. Ownership

`dim-workflow` owns the script catalog, script snapshots, runs, activities and reports.

The process owner provides `workflowRuns`, the management methods, the run archive
and the stage Session service, and offers the authoring Skill through the process
Skills catalog. The Session part provides the `workflow` tool. Scripts, snapshots
and run records are the owner's own files under the product home; no cross-language
file binding is used.

A stage is a non-interactive Session created by the run. A stage cannot start another workflow.

## 3. Modules

| Module | Responsibility |
| --- | --- |
| Script management | Submit, save, select, enable and copy a script into a run-owned snapshot |
| Run | Execute the script, create stages, wait for results and form the final result |
| Run archive | Persist run/activity state, answer queries, expose events, pause/resume/stop |

The run archive is the only state authority. A query never writes. A control request is handled
by the run's single writer.

## 4. Script definition

```js
export const meta = {
  "schema": "dim.workflow/script/v1",
  "name": "review-changes",
  "description": "Review changed files",
  "phases": [{ "title": "Review" }]
};

const result = await workflow.stage({
  prompt: "Review src/a.ts",
  label: "review:a",
  phase: "Review"
});
return { result };
```

`meta` must be the first statement and must be strict JSON. The host extracts and parses it
without executing the script.

A stage may set `agent`, `model`, `tools` and `skills`. These fields are part of the activity
record and the input hash. A launched stage is immutable; changing them requires a new run.

`agent` and `model` choose what runs the stage. `tools` is the stage Session's mount list: the
names it declares, still capped by the run's effective policy, and a name no tool source offers
fails the launch instead of running the stage without it. `skills` is the stage Session's Skill
selection: the Skills its `skill` tool and list offer. Both reach the Session through
`sessions.launch`, which the stage runner is the only caller of that sets them.

The script has only `args`, `workflow.stage`, `workflow.log` and `workflow.phase`. The script
has no filesystem, network, process, environment, timer, clock or random source.

Saved scripts:

```text
<workspace>/.dimcode/workflows/<name>.js
<product>/workflow/scripts/<name>.js
```

Project scripts are disabled by default. Enablement is stored per workspace in
`<product>/workflow/enabled.json`.

## 5. Run and activity

Run states:

```text
running | paused | stopping | stopped | failed | completed
```

Activity states:

```text
queued | running | completed | failed | cancelled | lost
```

A run owns an immutable `script.js` and `args.json` snapshot. A stage is identified by
`(call_index, attempt)`; `call_index` is assigned when the script invokes `workflow.stage`,
before dispatch.

**Policy.** A stage Session runs under the policy its run captured. Every stage of a tool-started
run names the starting branch as its starter, so the Session service caps it by that branch's
current policy; the first launch records the effective policy in `run.json`, and every later stage
carries the same starter and the recorded policy. A later change of the starting branch can
therefore only narrow a stage, never widen it. The first launch of an attempt is admitted alone
until that policy and the child's identity are recorded: parallel siblings wait for its
acknowledgement, and its input is written only after the cap and the `running` record exist. A
launch that created a child before the run recorded its cap leaves `launch_reserved` on the
activity, so a replay repeats that original no-policy request and the Session service answers the
same child; a queued stage without that mark is admitted for the first time and carries the
recorded cap. A management-started run names no starter: it reads the host's Session default
through `sessionPermissions.permissionDefaults` when the run is created, records it as the run's
policy cap before any stage starts, and every stage carries the recorded policy.

**Lifetime.** A tool-started run belongs to the branch that started it. Before a stage is admitted
and before the terminal run record is written, the run checks that branch through
`sessionPermissions.permission`. If the Session or branch is gone, no new stage is admitted:
in-flight stages settle, the run is stopped without a report, and a completion, failure or pause
that raced it is not written. A resumed stage whose recorded child exists is released instead of
being admitted again, so no stage Session outlives the record that names it. A stage already
running when the branch closes still settles, and the run stops after it. A check that cannot be
read because the Sessions service is reloading is retried briefly and then treated as unknown, and
the next check or the terminal check tries again. The bounded check replaces A17's starter lifetime;
the maintainer decision is recorded in [#2510](https://github.com/arcships/dim/issues/2510) and
[PR #2513](https://github.com/arcships/dim/pull/2513).
A management-started run has no starting branch and is unaffected by a Session close.

Pause terminates the script runtime and stops new dispatch. In-flight stages settle. Resume
creates a new runtime and replays from the snapshot; completed activities with the same input
hash return their recorded result. Stop cancels in-flight stages and settles the run.

The first version has no node-level retry or skip. A completed result cannot be rewound.

**Retention.** Run records and their activities are permanent. A stage Session is not: once the run
is terminal (`stopped`, `failed` or `completed`), the owner deletes every Session its activities
recorded through `sessions.delete`, independently of report delivery. The activity keeps `session_id`
as history, and that id is not guaranteed to resolve. A Session that is already gone is success, so a
repeated delete is harmless; a refused delete is logged and leaves the id.

The run's task cleans after the terminal write. `run.json` stores a cleanup marker once every
recorded Session of a terminal run is confirmed deleted. Startup recovery skips a marked run and
returns the unmarked terminal runs, and the owner cleans them in its own background work after the
management methods and the pending reports are available: a refused or unconfirmed delete leaves the
marker false and is retried at the next start, and report delivery never waits for cleanup. A run
that is not terminal keeps its stages. The bounded starter-lifetime check above replaces A17's
starter lifetime, and this terminal cleanup adds the cleanup step; both owner decisions are recorded
in [#2510](https://github.com/arcships/dim/issues/2510) and
[PR #2513](https://github.com/arcships/dim/pull/2513).

`runs/index.json` is a bounded cache of the newest runs, not the run list. The run directories are
the authority: a status read with a run id opens the run directory, so a run that has fallen out of
the cache is still readable, and startup recovery scans every run directory.

## 6. Flows

### Submit or start

1. Read a script or resolve a saved script.
2. Parse metadata and args.
3. Write `script.js` and `args.json` into the run directory.
4. Write `run.json` with state `running`.
5. Return the run id. The result arrives as a report.

### Stage

1. Assign `call_index`.
2. Write the activity as `queued` with a stable submission id.
3. Create or attach the stage Session.
4. Record the launch reservation (a child launched before the run had a cap) and the effective
   policy in `run.json`.
5. Write `running` with the Session id.
6. Write the input to the Session.
7. Write the terminal activity state.
8. Return the result or error to the script.

A cap or identity write that fails releases the child and settles the run as `storage_error`
without writing its input. A delivery whose publication cannot be confirmed settles the activity as
`lost` with its Session id, and a replay reconciles it by submission id instead of replaying a
failure.

### Report

The terminal write stores the result, terminal run state and `report.state=pending` together.
The run owner retries delivery on a timer and on startup. Status queries never trigger delivery.
Only `completed` and `failed` runs report. Delivery does not depend on a stage Session: the report
names the run, and its stages are read from the archive.

## 7. Interfaces

The `workflow` tool has `list`, `start`, `submit`, `status` and `control`.

`control` has `pause`, `resume` and `stop`.

Management methods:

```text
workflow.list
workflow.save
workflow.enable
workflow.start
workflow.submit
workflow.status
workflow.control
```

Management requests are JSON-RPC calls whose `params` are the fields below; replies are the
listed data objects. `workflow.control` is the discovery signal for the script-only API: a client
that supports the new surface checks for this method, not the removed `workflow.stop`.

| Method | Request | Reply |
| --- | --- | --- |
| `workflow.list` | `{cwd}` | `{scripts, invalid, ignored}` |
| `workflow.save` | `{source, name, script, overwrite?, cwd?}` | saved script summary |
| `workflow.enable` | `{cwd, name, enabled, expected_revision?}` | enablement state |
| `workflow.start` | `{name, source?, args?, cwd, report_to?}` | `{run_id, state}` |
| `workflow.submit` | `{script, args?, cwd, report_to?}` | `{run_id, state}` |
| `workflow.status` | `{run_id?, session_id?, cursor?, limit?}` | `{run, activities}` or `{runs, total, truncated}` |
| `workflow.control` | `{run_id, action}` | run summary |

`workflow.list` returns script entries, not step definitions. `workflow.status` with a `run_id`
returns one run summary plus a bounded activity page; without a `run_id` it returns recent runs.
`workflow.start` and `workflow.submit` use `args`, not `params`. `workflow.save` takes `name` and
`script`, not a `document`. Stop is `workflow.control {action: "stop"}`.

`submit` is a normal high-risk tool action. Permission presets that ask will ask; `FullAccess`
allows it without an extra prompt.

`list` reports the saved scripts and, without opening them, the legacy artifacts this version
keeps: the old `workflow/runs.json` store, the old `workflow.json` Settings document and old
`.yaml` project scripts. Detection checks fixed paths and lists one directory; it never recurses.
Each artifact is logged once and appears in the `list` result.

Status returns a run summary, a bounded activity page and the event sequence captured before the
summary's state was read, so a snapshot never stamps older state with a newer sequence. A status
read without a run id lists recent runs: a request that names a Session gets the runs visible to
it, so a management-started run that reports to that Session is found after reattach, while a
read without a Session answers from the recent-run cache. The run archive is authoritative. Session
events (`run.changed`, `activity.changed`, `progress.log`, `progress.phase`, `report.changed`)
are notifications for the GUI and never enter model context. Startup recovery restores the event
target of a recovered paused run and of a pending report, so their next change is announced.
A reconnecting client reads status first and ignores events at or below the snapshot sequence.

## 8. Security

- The script is not a security boundary and has no direct host capabilities.
- A stage Session runs with its own captured permission policy.
- Project scripts require explicit enablement.
- A stage cannot start a workflow or another agent.
- Run archives are private files under the product home.

## 9. Prompt

The tool description is short and always visible: routing, explicit opt-in, the five actions,
start versus submit, the result report and status/control.

The on-demand `workflow-authoring` guide is a Skill the owner ships: the crate carries its
`SKILL.md`, the owner materializes it under `<product>/workflow/skills/workflow-authoring/` and
registers that root with the process Skills catalog as plugin `workflow`, withdrawing it when the
owner unloads. The model reads it only when it loads the Skill; `list`, `start`, `submit`, `status`
and `control` never require it. The guide covers script metadata, stage options, concurrency,
pause/resume, replay and anti-patterns.

## 10. Rule check

| Rule | Answer |
| --- | --- |
| Capability/scope | The process owner owns runs; a Session part owns the tool; stages are Session-scoped operations |
| Facts and events | Run/activity/report changes are persisted before Session events are emitted; events are UI notifications, not model context |
| Input and context | Script args enter through the run snapshot; stage inputs enter through the Session input boundary |
| State ownership | `dim-workflow` owns run/archive state; child Sessions own their own state |
| Crate dependencies | `dim-workflow` uses the existing plugin files and Session services; `xtask check` covers the boundary |
| Tests | Script parsing, runtime, file recovery, control, status, events and tool flows are required |
| Design order | This document and the implementation contract are read before code |
| Settlement | Accepted stage work settles before a run becomes terminal; reports retry without rerunning the script |
| Publication | Run/activity writes commit before events; a read never repairs or rewrites a record |
| Trust | A plugin is not sandboxed; script execution has no host capability and stage Sessions carry their own policy |

## 11. Requirements raised to mechanism owners

- **Session:** expose workflow run/activity/progress/report changes as a Session notice
  (`source` `workflow`, `kind` `event`) on the owning Session connection, with per-run sequence
  and a status snapshot for reconnect.
- **Permission:** treat `submit` as a normal high-risk tool action; no separate approval path.
- **Plugin files:** keep atomic whole-file replacement and directory creation for run snapshots,
  activities, result and index.
- **Sessions:** keep stage Sessions non-interactive, expose cancellation/settlement facts, and keep
  `delete` idempotent so a terminal run can remove the Sessions it created.
- **Service faces:** update `workflowRuns` and the generated TypeScript declarations.

## 12. Acceptance

- A script can be submitted, runs one or more stages, and reports its result.
- A paused run resumes by replaying the snapshot; completed stages are reused.
- A stopped run settles without rerunning the script.
- Every crash point in the archive protocol has a recovery test.
- Status and events show the same run/activity state.
- No code path reads steps, v1/v2 definitions or the old `runs.json`.
