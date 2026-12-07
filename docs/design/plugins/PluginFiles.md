# PluginFiles

Owner: [plugin_files.rs](../../../crates/dim-app-server/src/plugin_files.rs).

Provides the process-scoped `pluginFiles` data face: one versioned text-record
format and raw byte files under the host-selected plugin root. It owns the
`{version, text}` envelope, the 8 MiB whole-buffer limit and the 16 MiB inner-text limit
and the fixed error codes. Locks, generations and durability belong to
[FileStorage](../architecture/rust-agent/plugins/FileStorage.md).

## Dependencies

Injects `fsHost` ([FileStorage](../architecture/rust-agent/plugins/FileStorage.md)).
The composition root chooses the root; JS cannot register roots.

## Events and lifetime

No Timeline events. The root is a host value, not a permission. Each operation
admits against the generation's stop signal; close drains accepted operations
and waits for them. A failed operation leaves the file unchanged. There is no
per-scope close: a row's drain is its unload, and the generation's drain is its
plugin close.

## Operations

`pluginFiles` is a data face on `PluginFiles`. Each operation names a path
relative to the configured root; there is no scope, lease or reader object.

| Operation | Request | Reply |
| --- | --- | --- |
| `withLock` | `{name}` and a `work` callback | the callback's `value` |
| `read` | `{name, offset, length}` | `{data?, size, eof}` |
| `readBytes` | `{name}` | base64 bytes, or null when absent |
| `replaceBytes` | `{name, bytes}` | — |
| `write` | `{name}` and a `source` callback | — |
| `createDirectory` | `{name}` | the absolute path |
| `list` | `{prefix}` | `{name, kind}` entries |
| `remove` | `{name}` | — |

`withLock` runs `work` under the file's key with the current inner text
(`null` when the file is absent) and answers `{text, value}`: a `text` of
`null` writes nothing, and the operation answers `value`. A file that is not a
version 1 envelope fails with `invalid_data` and is left as it was; the
callback is called once.

`read` returns one page of at most 64 KiB from `offset`, with the file's `size`
and whether the page reaches the end. An absent file answers `data: null`.
`readBytes` answers the whole file, refusing one over 8 MiB with
`invalid_data`; `replaceBytes` writes at most 8 MiB in one atomic replacement.
`write` pulls its source one chunk at a time, each at most 8 MiB, with the same replacement rules.

`createDirectory` creates `name` and every missing parent with mode `0700` and
answers the absolute path, for handing a work directory to a helper process.
`list` lists one level under `prefix`, sorted, with each name relative to the
root and ready to pass to another operation; an entry whose name is not UTF-8
is omitted. `remove` removes a file or a directory tree, waits for a writer's
key until cancellation, and treats an absent entry as removed.

There is no `backup` and no plain `replace`; a transaction is one `withLock`
and a byte replacement is one `replaceBytes`.

## Errors

One `PluginFileError` with a code: `closed`, `cancelled`, `invalid_path`,
`invalid_data`, `rejected` (a `withLock` or `write` source failure, with its own
`reason`) and `unsynced` (the change is visible but its durability was not
confirmed). `io` covers the remaining storage failures. A cancelled operation
is `cancelled`, never `closed`.

## Consumers

Scheduler (`scheduler/loops.json`, `scheduler/runs.json`), EventHub
(`eventhub/subscriptions.json`), Modality (`modality/tasks/...`), Workflow
(`workflow/runs.json`, `workflow/runs.version`) and PluginManager call the
operations directly. Each keeps its own document format and revision checks
inside `withLock`.

## Tests

[plugin_files_flow.rs](../../../crates/dim-app-server/tests/plugin_files_flow.rs):
the face's contract flow covers `withLock` writing and not writing, an invalid
envelope, `read` pages and `readBytes`'s limit, `replaceBytes`, `write`
chunking, `createDirectory`, `list` and `remove`.
