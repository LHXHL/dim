# Workflows in the CLI task view

Status: script-only task view. This replaces the steps-based Workflow task view. The workflow
design is [Workflow](plugins/Workflow.md); the implementation contract is
[Workflow script implementation contract](research/workflow-script-implementation-contract.md).

## 1. Scope

The existing `/tasks` (`/background`) panel lists Workflow runs alongside commands and members.
Opening a Workflow shows its run state, activities, progress and report state. The panel can
pause, resume and stop a run.

The panel does not create or edit scripts, install packages or submit new scripts.

## 2. Data sources

| Interface | Use |
| --- | --- |
| `hello.features` | Discover `workflow.status` and `workflow.control` |
| `session.notice` (`source` `workflow`) | Live `run.changed`, `activity.changed`, `progress.log`, `progress.phase`, `report.changed` |
| `workflow.status { run_id }` | Authoritative snapshot and activity page |
| `workflow.status {}` | Recent run summaries from the bounded recent-run cache (`runs/index.json`); a run outside it is read by id |
| `workflow.control` | Pause, resume or stop one run |

The run archive is authoritative. `session.notice` notifications are not authoritative; a missed event is recovered
by reading status.

A status reply returns:

```json
{
  "run": {
    "run_id": "run_...",
    "name": "review-changes",
    "state": "running",
    "cwd": "/workspace",
    "created_at": "...",
    "updated_at": "...",
    "ended_at": null,
    "event_sequence": 42,
    "report": { "state": "pending" },
    "result": { "preview": "...", "truncated": false, "bytes": 120 },
    "error": null
  },
  "activities": {
    "items": [
      {
        "call_index": 0,
        "attempt": 0,
        "label": "review:a",
        "phase": "Review",
        "state": "running",
        "session_id": "...",
        "output_preview": "...",
        "output_truncated": false,
        "error": null,
        "started_at": "...",
        "ended_at": null
      }
    ],
    "next_cursor": "0:0",
    "total": 12,
    "truncated": true
  }
}
```

The panel requests at most 50 activities per page. Stage result previews are bounded to 2 KiB;
the final result preview is bounded to 4 KiB. The complete record stays in the response's
structured data.

## 3. Association and refresh

A run belongs to the displayed Session when either:

- `started_by` is `tool` and the caller Session matches; or
- `report_to.session_id` matches.

Management-started runs without a matching report recipient are not shown.

On panel open:

1. Read the recent run summaries.
2. Select runs associated with the displayed Session.
3. Read `workflow.status { run_id }` for each associated unfinished run.
4. The connection automatically receives `session.notice` events with `source` `workflow` for this Session.

On an event:

- `run.changed`: update the run row; `event_sequence` advances.
- `activity.changed`: update the activity row.
- `progress.log` / `progress.phase`: update the detail view only.
- `report.changed`: update the report row.

A status snapshot is accepted only when its `event_sequence` is not older than the sequence
already applied for that run. Events at or below the snapshot sequence are ignored.

There is no per-second polling of every run. A terminal run may receive one final status read to
confirm the stored result. A missing status method leaves command/member rows unchanged.

## 4. Layout

```text
+-- Background tasks ---------------------------------------------+
| > nightly-check       workflow   Running      02:13              |
|   cargo build         command    Running      00:18              |
|   inspect imports     agent      Completed    00:42              |
| Enter details  x stop selected  Ctrl+X stop all  Esc close        |
+-----------------------------------------------------------------+

+-- nightly-check - workflow -------------------------------------+
| Run: <run_id>              Source: submit             Running    |
| call  try  label       phase     state       session             |
| 0     0    review:a    Review    completed   <session_id>        |
| 1     0    review:b    Review    running     <session_id>        |
| 2     0    verify      Verify    queued      -                   |
| result: <stored result preview>                                  |
| log: <recent progress lines>                                     |
| report: pending                                                  |
| p pause  r resume  x stop  Up/Down/PgUp/PgDn scroll  Esc back     |
+-----------------------------------------------------------------+
```

- `p`, `r` and `x` operate on the selected run.
- Completed rows remain readable.
- Stage Session ids are historical labels, not navigation targets: a terminal run deletes the Sessions
  its stages ran in.
- Terminal sanitization, wrapping, theme and localization follow the existing panel.

## 5. Controls

| Key | Method | Allowed state |
| --- | --- | --- |
| `p` | `workflow.control { action: "pause" }` | running |
| `r` | `workflow.control { action: "resume" }` | paused |
| `x` | `workflow.control { action: "stop" }` | running, paused |

There is no retry or skip in the first version.

An optimistic row state is shown as `Pausing`, `Resuming` or `Stopping` until the next status
reply confirms the stored state. A failed control request restores the last confirmed state and
shows the error.

## 6. Events and reconnect

`session.notice` with `source` `workflow` carries `data`:

```text
run_id
sequence
type
at
state
call_index?
attempt?
preview?
```

The panel subscribes before reading the first snapshot. A snapshot accepted with
`event_sequence=N` causes the panel to discard queued events with sequence ≤ N. After a
disconnect, the next attach repeats the snapshot-then-events sequence.

Events do not enter model context. A missing event is not repaired by the panel; the next
status read is authoritative.

## 7. Errors and lifetime

- A missing `workflow.status`: omit Workflow rows.
- A missing `workflow.control`: show rows without pause/resume/stop.
- Reload or decode failure: keep the last confirmed rows and show the error; do not clear to
  empty.
- A deleted or unavailable run: show it as unavailable; do not invent a terminal state.
- A stop on an unsettled stage: the reply may remain `stopping`; the panel keeps the row until a
  terminal status arrives.
- Session replacement cancels the old subscription and status request. The new attach starts a
  new snapshot.

## 8. Acceptance

- A submitted run appears in `/tasks` with its state and activities.
- Pause, resume and stop change the stored state and the row.
- A reconnect shows the same run/activity state from status.
- A missed event does not leave a permanent stale row.
- No code path reads the old `Stage`, `step` index or `runs.json`.
