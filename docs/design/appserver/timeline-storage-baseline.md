# Timeline storage acceptance baseline

At the start of #2400 the native writer uses v57. `timeline_events` contains ordinary rows and packed output, `timeline_content` supplies request lists and array values, and the query compiler can use derived text documents, association indexes and member indexes. The `session_launch_keys` step is the last schema decision on the integration base. The v53 aggregates in the issue describe a different dataset and driver. [Native format](native-storage-format.md) · [Measurement and integration plan](https://github.com/arcships/dim/issues/2400)

## Observable contracts

| Boundary | v57 oracle |
| --- | --- |
| Durable event | `committed_history_round_trips_requests_outputs_traces_and_branch_directory` reopens SQLite and compares committed events, trace drafts and each batch end with the append input. `request_lists_round_trip_with_the_same_bytes_however_writes_meet_rounds` and `array_reads` exercise externalized lists and arrays. The replay adds linked legacy string IDs, tool calls and results to every Session. |
| Property queries | `storage_flow/property_queries`, `position_queries` and `member_queries` compare two stores across fixed ranges, branch ancestry, grouping, relations, ordering, limits and cursors. The identity corpus covers the three branch-tree reads, unfinished collaboration delivery and inherited Goal block, including the user's exact property checks after the text hint. Narrative search has its own full-projection oracle in `storage_flow/recall`. |
| GUI display | `display_windows_and_live_compaction_use_one_typed_detail_with_a_frame_budget` checks typed detail and compaction at the RPC boundary. `display_tail_pages_inside_a_batch` checks displayed items and pagination across a partial batch. |
| Model request | `storage_flow` compares stored prepare/call request bodies across reopen. `keyed_block_baseline_belongs_to_each_entry_not_the_latest_prefix` checks per-entry baselines. `prepared_model_call_keeps_its_configuration_while_later_turn_uses_refresh` and `restoring_a_session_keeps_its_adopted_system_and_model` check the actual messages and configuration used by the next model request. |

## Reproducible workload

The `replay` mode of `timeline_acceptance` writes 100 independent synthetic Sessions to a freshly created directory. The workload has fixed event IDs, timestamps, tool traffic, growing request lists and thinking deltas, with an identical event schedule across runs. The public writer chooses commit rounds. Reopen and compare each decoded event with its input. The same run copies each timeline through the public store into a temporary v57 database and verifies the copy after reopen. Retain the generated, closed source database as a disposable migration input. After conversion, `verify-replay DATABASE` makes a read-only SQLite backup and checks the restored history against the deterministic input. No production database, transcript or credentials are inputs. For commands and metric units see the [acceptance program](../../../crates/dim-app-server/examples/timeline_acceptance/README.md).

```sh
root=$(mktemp -d)
export DIMCODE_HOME="$root/home" TIMELINE_ACCEPTANCE_ROOT="$root/samples"
export CARGO_PROFILE_RELEASE_LTO=thin
cargo build --locked --release -p dim-app-server --example timeline_acceptance
exe=./target/release/examples/timeline_acceptance
"$exe" replay > "$root/replay.json"
"$exe" identity-reads > "$root/identity.jsonl"
"$exe" verify-replay "$(jq -r .database "$root/replay.json")"
```

## v57 measurement

One run on an Apple M4, macOS 27.0.1, `rustc 1.100.1`, release with thin LTO and default SQLite durability, using integration base `f0dc4d442`. Workspace checks were running on the same host. The synthetic 300 steps completed in 18.877 s (15.9 steps/s). The original v53 issue experiment used a different mix, a Python writer and `synchronous=OFF`. Its 20.4 MB/s WAL figure describes that experiment alone.

| Metric | Observed |
| --- | ---: |
| Logical events / physical event rows | 4,500 / 2,400 |
| WAL bytes / seconds | 117,281,976 / 18.877 |
| WAL throughput, decimal MB/s | 6.213 |
| WAL pages / commit rounds (4,096-byte pages) | 28,450 / 311 (91.48 pages/round) |
| Reopened Session reads, VFS bytes | 8,274,546 |
| Event-body JSON parse, thread CPU | 5.502 ms for 4,757,570 bytes |
| Max additional allocation during one Session read, Rust / SQLite | 187,829 / 109,408 bytes |
| Closed main database | 10,539,008 bytes |
| `timeline_events` / `timeline_content` / `timeline_text_fts_data` | 6,164,480 / 1,658,880 / 278,528 bytes |
| Serial v57 timeline copy and destination close | 6.912 s (14.47 Sessions/s) |

The full JSON includes the size of each table and index. The copy and independent read-only backup verification both reopened all 4,500 events and compared the original fields, references, trace and batch ends. The copy time is a v57-to-v57 decode/write measurement. A future conversion must measure its new encoding, migration journal, auxiliary tables and recovery costs independently.

Each identity shape below read one matching row or zero rows for the miss. The identity measurements use a fresh connection with the SQLite page cache cold. The VFS read-byte counts in this document follow the example's [`readBytes` definition](../../../crates/dim-app-server/examples/timeline_acceptance/README.md), which excludes short-read calls. The SQLite results include the exact property verifier. The application-scan column gives elapsed time for the separate full read plus `MemoryTimelineStore` exact query, in hit/miss order. Each full scan read 110,692 bytes on this corpus.

| Consumer | Hit with hint | Hit without | Miss with hint | Miss without | Application scan, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Branch terminal | 168,036 | 110,692 | 86,116 | 110,692 | 5.22 / 4.33 |
| Branch block | 159,844 | 118,884 | 159,844 | 118,884 | 0.95 / 3.03 |
| Branch read cursor | 180,324 | 122,980 | 98,404 | 118,884 | 3.22 / 2.01 |
| Collaboration delivery | 180,324 | 122,980 | 86,116 | 122,980 | 3.94 / 4.16 |
| Inherited Goal | 114,788 | 122,980 | 86,116 | 118,884 | 3.10 / 0.99 |

On these 165 events, removing the hint reduced read volume for four positive lookups but increased read volume for four misses. Re-evaluate the five consumers separately at larger history sizes before selecting any index replacement. The existing paged `property_query_cost` example also covers late candidates in long histories.

## Decisions still open

The old event ID and its stored references remain opaque at read and import boundaries. Rules for admitting newly appended IDs, the format marker, headers, references, indexes and conversion contract require package ⑥ and explicit D1–D5 decisions. Measure subsequent candidates with the same workload, build profile and machine. G4 additionally covers representative migration, old-reader refusal, export, mixed-encoding backup and end-to-end restore, and records the actual integration commit. The PostgreSQL candidate and SQLite import use this same observable corpus when available, with local Docker verification under #1298.
