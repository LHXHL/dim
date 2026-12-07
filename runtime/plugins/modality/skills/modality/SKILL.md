---
name: modality
description: Generate or edit images, generate video, synthesize or transcribe speech, and read the text of images and PDFs with the dimcode modality commands; when the Session has no shell, use the modality tool instead. Use when the user asks you to make, change or read media in the conversation.
---

# Media generation and reading

Modality owns the task: it resolves the model, submits, polls, cancels, recovers after a
restart and keeps the results. You submit and read. The commands below are thin clients of the
daemon; results are files it owns, and you reach them with `read`.

## Discover

```bash
dimcode modality --json
```

Every category and operation, whether this build serves it, its availability reasons
(`build`, `configuration`, `adapter`), its default model and the model it would use now. Read
this before choosing a category, an operation or a `--param`: which parameters exist is the
adapter's schema, and only the daemon can answer it.

## Submit one task

```bash
dimcode image generate "a paper boat on a window sill" --out ./out
dimcode image edit "make it dusk" photo.png --out ./out
dimcode video generate "a paper boat drifting" --out ./out --param durationSeconds=6
dimcode speech synthesize "The build is green" --out ./out
dimcode speech transcribe meeting.m4a --out ./out
dimcode ocr scan.pdf --out ./out
```

- `--out DIR` writes the result files there (the current directory by default).
- `--param KEY=VALUE` is one adapter parameter. The value is JSON when it parses as JSON and a
  string otherwise, so a string that would parse as JSON is quoted: `--param 'label="true"`.
- `--no-wait` prints the task id and returns; use it for long jobs.
- A non-zero exit means the task failed; the message names the owner's error code and, for an
  unavailable operation, its availability reason.

## Watch, wait and cancel

```bash
dimcode modality task list --state running
dimcode modality task status TASK_ID
dimcode modality task wait TASK_ID --out ./out
dimcode modality task cancel TASK_ID
```

`status` and `wait` print the state, progress and result files. `wait` writes the results with
`--out`. `cancel` is best effort on the provider's side: a started video job cannot be cancelled
there, and the record then says `remote_cancel: unsupported`.

## Batch: one program, not one call per file

Put the loop in a script and run it once. Each line of `inputs.tsv` is an input row. Keep every
returned task id with the destination it was submitted for, and wait on those pairs: a shared
`task list` of queued tasks includes other clients' work and misses this batch's tasks that have
already started or finished.

```bash
while IFS=$'\t' read -r prompt file; do
  out="out/$(basename "${file%.*}")"
  id=$(dimcode image edit "$prompt" "$file" --no-wait)
  printf '%s\t%s\n' "$id" "$out"
done < inputs.tsv > tasks.tsv
while IFS=$'\t' read -r id out; do
  dimcode modality task wait "$id" --out "$out"
done < tasks.tsv
```

This submits the whole batch first and waits afterwards, so the provider works on it
concurrently. With `--no-wait` each submission prints its task id and returns; `--out` on `wait`
is what writes the result files, so each row's destination travels with its id in `tasks.tsv`. Run
the submitting loop with `wait` instead when each result is needed before the next row. Paginate
with `--after ID` when a `task list` fills.

## When there is no shell

If this Session has no `exec`/`execute` tool, or process isolation prevents it from reaching the
daemon socket, call the `modality` tool instead. It offers the same work as five actions:

- `capabilities` returns the snapshot above as JSON.
- `submit` names the `category`, `operation` and open `params` object, plus `files` as
  `{name, mediaType, path}` for local inputs. It returns the task id and the state.
- `status` and `wait` read one task by `taskId`; `wait` takes `timeoutMs`.
- `cancel` cancels it by `taskId`.

The tool returns the task id, the state and the result files' names, media types, sizes and
paths, plus transcription or OCR text; it does not attach pixels, so `read` an image path to look
at it. Outside full-access, reading a result path asks for approval, because the result lives in
Modality's own files. Without a shell, a Web client imports the result into the Session by task id
and file name (`modality-results`); a paired remote client has no download route, so it submits,
reads the state and the text, and waits. Input files must be inside the Session's file access; a
path outside it, including a symbolic link that leaves it, is refused before anything is
submitted. On Windows this tool refuses file inputs because it cannot verify that the opened file
is the one the Session authorized; use the `dimcode` CLI there.

## Costs

Every submission is billed by the provider. Video jobs keep running and billing after a cancel
attempt because the provider offers no cancel, so state the cost and the operation to the user
before a large job.
