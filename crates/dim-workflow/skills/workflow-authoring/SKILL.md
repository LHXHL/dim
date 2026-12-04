---
name: workflow-authoring
description: Write or change a workflow script for the workflow tool. Use before the workflow tool's submit action, or when a saved script has to change.
---

# Workflow authoring

A workflow is one JavaScript file. The run executes it once; each `workflow.stage` call creates
a non-interactive stage Session and returns that stage's answer. The script's `return` value is
the run's final result, and the run reports it back to the Session that started it.

## File

```js
export const meta = {
  "schema": "dim.workflow/script/v1",
  "name": "review-changes",
  "description": "Review changed files",
  "phases": [{ "title": "Review" }, { "title": "Verify" }]
};

const files = args.files;
const reviews = await Promise.all(files.map((file) =>
  workflow.stage({ prompt: `Review ${file}`, label: file, phase: "Review" })
));
return { reviews };
```

- `meta` is the file's first statement and its value is strict JSON: double quotes, no
  comments, no variables, no templates.
- `schema` is `dim.workflow/script/v1`. `name` matches `[a-z0-9][a-z0-9-]{0,63}`.
  `description` is 1 to 256 characters. `phases` is optional, at most 32 entries, each with a
  unique `title` of 1 to 64 characters and an optional `detail`.
- The body is JavaScript, not TypeScript. Top-level `await` works.
- The body returns a JSON-serializable value; `undefined` becomes `null`. A function, a cycle,
  a non-finite number or anything unserializable fails the run with `script_result_invalid`.
- The script has no clock, randomness, timers, network, files, process or credentials. It has
  `args`, `workflow.stage`, `workflow.log` and `workflow.phase` only.
- Limits: 256 KiB script, 256 KiB args, 64 KiB final result, 32 KiB per stage result, 1000 log
  entries of 512 bytes, 256 stage calls, 8 concurrent stages, 24 hours per run, 2 hours per
  stage. Exceeding one fails with `limit_exceeded`; nothing is truncated.

## Stages

`workflow.stage(options)` returns the stage's result text and throws on failure:

| Field | Meaning |
| --- | --- |
| `prompt` | Required, 1 to 32 KiB: the stage's whole task |
| `label` | Display name, 1 to 128 characters |
| `phase` | A `meta.phases` title; defaults to the current `workflow.phase` |
| `agent` | The agent that runs the stage |
| `model` | The model that runs the stage |
| `tools` | The tools the stage Session declares |
| `skills` | The Skills the stage offers |

Stage options enter the activity record and the input hash. A launched stage is immutable:
changing one requires a new run.

The call index is assigned when the script calls `workflow.stage`, before the stage starts, so
replay can match a call to its record. Uncaught errors fail the run; the error object carries
`code` (`stage_failed`, `stage_cancelled`, `stage_lost`, `limit_exceeded`) and `message`.

`workflow.log("...")` adds a progress line. `workflow.phase("Verify")` moves the current phase
title. Both are display only and are not replayed.

## Control and replay

- `pause` stops new stages and ends the script runtime; running stages finish. `resume` starts a
  new runtime and replays the script from the snapshot: a completed call with the same input
  hash returns its recorded result, and a later call with a different hash re-runs that call and
  everything after it.
- `stop` cancels in-flight stages; a stopped run does not report.
- A zero-stage loop still reaches `pause` and `stop`: the runtime interrupts the script.
- The script snapshot is immutable. Editing a script means starting a new run.

## Anti-patterns

- Do not fan out to hundreds of stages to parallelize work the model could do in one stage.
- Do not put the same instruction in the script and in every stage prompt; the stage gets one
  prompt and no other context.
- Do not label stages with their call index; use `label` for what a reader cares about.
- Do not use a stage to ask the operator a question: a stage is non-interactive.
- Do not retry a failed stage by re-running the run; handle the thrown error in the script.
