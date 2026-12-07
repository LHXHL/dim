# Timeline storage acceptance baseline

This document adapts the v57 acceptance baseline introduced for #2499 to the
current `main`. The observed numbers keep three separate vintages: the original
v53 Python experiment in #2400, the v57 SQLite/Memory baseline on the
`timeline-storage` integration branch, and the current native format measured
here. They use different formats, writers and durability settings and are not
directly comparable.

## Observable contracts

`main@630af900f` creates native format 60: top-level content addressing for
`capability-snapshot` and `response-output`, unified reachability, and a column
snapshot anchor. `timeline_events` still stores ordinary rows and packed output,
`timeline_content` supplies request lists and array values, and the query
compiler can use derived text documents, association indexes and member
indexes. v60 is an incremental format step; v57 and later rows remain readable.
[Native format](native-storage-format.md) · [Measurement and integration plan](https://github.com/arcships/dim/issues/2400)

| Boundary | Oracle |
| --- | --- |
| Durable event | `committed_history_round_trips_requests_outputs_traces_and_branch_directory` reopens SQLite and compares committed events, trace drafts and each batch end with the append input. `request_lists_round_trip_with_the_same_bytes_however_writes_meet_rounds` and `array_reads` exercise externalized lists and arrays. The replay adds linked legacy string IDs, tool calls and results to every Session. |
| Property queries | `storage_flow/property_queries`, `position_queries` and `member_queries` compare two stores across fixed ranges, branch ancestry, grouping, relations, ordering, limits and cursors. `five_identity_queries_preserve_verified_hits_and_misses_across_stores` covers the three branch-tree reads, unfinished collaboration delivery and inherited Goal block, including the user's exact property checks after the text hint. Narrative search has its own full-projection oracle in `storage_flow/recall`. |
| GUI display | `display_windows_and_live_compaction_use_one_typed_detail_with_a_frame_budget` checks typed detail and compaction at the RPC boundary. `display_tail_pages_inside_a_batch` checks displayed items and pagination across a partial batch. |
| Model request | `storage_flow` compares stored prepare/call request bodies across reopen. `keyed_block_baseline_belongs_to_each_entry_not_the_latest_prefix` checks per-entry baselines. `prepared_model_call_keeps_its_configuration_while_later_turn_uses_refresh` and `restoring_a_session_keeps_its_adopted_system_and_model` check the actual messages and configuration used by the next model request. |

## Reproducible workload

The `replay` mode of `timeline_acceptance` writes 100 independent synthetic
Sessions to a freshly created directory. The workload has fixed event IDs,
timestamps, tool traffic, growing request lists and thinking deltas, with an
identical event schedule across runs. The public writer chooses commit rounds.
Reopen and compare each decoded event with its input. The same run copies each
timeline through the public store into a temporary database and verifies the
copy after reopen. Retain the generated, closed source database as a disposable
migration input. After conversion, `verify-replay DATABASE` makes a read-only
SQLite backup and checks the restored history against the deterministic input.
No production database, transcript or credentials are inputs. For commands and
metric units see the [acceptance program](../../../crates/dim-app-server/examples/timeline_acceptance/README.md).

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

#2622 removed `TimelineStore::read`, so the adapter reconstructs stored records
through the public query, `trace` and `batch_end_at` operations. The primary
`replay` read measurement covers the event range query; trace and batch-end
verification runs afterwards. `copySeconds` covers the complete record
reconstruction and destination write.

## Current v60 measurement

One run on an Apple M4, macOS 27.0.1, release with thin LTO and default SQLite
durability, adapted at `main@630af900f`. The synthetic 300 steps completed in
18.154 s (16.5 steps/s). The database and WAL are disposable and live under a
temporary `TIMELINE_ACCEPTANCE_ROOT`.

| Metric | Observed |
| --- | ---: |
| Logical events / physical event rows | 4,500 / 2,400 |
| WAL bytes / seconds | 214,656,272 / 18.154 |
| WAL throughput, decimal MB/s | 11.824 |
| WAL pages / commit rounds (4,096-byte pages) | 52,091 / 1,210 (43.05 pages/round) |
| Reopened Session event reads, VFS bytes | 12,772,480 |
| Event-body JSON parse, thread CPU | 5.199 ms for 4,757,570 bytes |
| Max additional allocation during one Session event read, Rust / SQLite | 182,880 / 616,240 bytes |
| Closed main database | 10,694,656 bytes |
| `timeline_events` / `timeline_content` / `timeline_text_fts_data` | 6,320,128 / 1,658,880 / 278,528 bytes |
| Serial timeline copy and destination close | 1.964 s (50.9 Sessions/s) |

`verify-replay` reopened the source read-only, backed it up, and compared all
4,500 events plus every trace and batch end with the deterministic input. The
source database kept its SHA-256 across repeated verification.

The current writer records 1,210 commit rounds for 300 step batches. That
counter includes the writer's own coalescing and derived writes, and v57 used a
different coalescing path, so `walPagesPerRound` and WAL totals are not
format-neutral comparisons. Compare candidate changes with this same tool and
writer, not with the v57 table alone.

## Historical v57 baseline

The following v57 numbers are the original #2499 observations. They were taken
on an Apple M4, macOS 27.0.1, release with thin LTO, default durability and
integration base `f0dc4d442`, while workspace checks shared the host. They are
retained for traceability, not as the current expectation.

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

The v57 copy and independent read-only backup verification both reopened all
4,500 events and compared the original fields, references, trace and batch ends.

## Identity lookups

Each shape reads one matching row or zero rows for the miss. Measurements use a
fresh connection with the SQLite page cache cold. The VFS read-byte counts
exclude short-read calls. The current corpus is the same 165-event fixture used
by `five_identity_queries_preserve_verified_hits_and_misses_across_stores`; on
this corpus v60 produced the same VFS byte counts as v57. The application-scan
column is the separate full range reconstruction plus `MemoryTimelineStore`
exact query, in hit/miss order; its `readBytes` includes the later trace and
batch-end reconstruction.

| Consumer | Hit with hint | Hit without | Miss with hint | Miss without | Application scan, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Branch terminal | 168,036 | 110,692 | 86,116 | 110,692 | 13.71 / 8.56 |
| Branch block | 159,844 | 118,884 | 159,844 | 118,884 | 9.53 / 8.47 |
| Branch read cursor | 180,324 | 122,980 | 98,404 | 118,884 | 9.30 / 8.29 |
| Collaboration delivery | 180,324 | 122,980 | 86,116 | 122,980 | 8.66 / 8.34 |
| Inherited Goal | 114,788 | 122,980 | 86,116 | 118,884 | 8.73 / 8.39 |

On these 165 events, removing the hint reduced read volume for four positive
lookups but increased read volume for four misses. Re-evaluate the five
consumers separately at larger history sizes before selecting any index
replacement. The existing paged `property_query_cost` example also covers late
candidates in long histories.

The application-scan times include 165 per-event `trace` and `batch_end_at`
calls that the removed single range read used to serve directly. They measure
the current public reconstruction path, not the old `read` cost.

## Historical v53 experiment

The original #2400 experiment used a different event mix, a Python writer and
`synchronous=OFF`; its 20.4 MB/s WAL figure describes that experiment alone.
The v57 and v60 workloads use the native writer and default durability.

## Scope and limitations

- The workload is synthetic and contains only generated events, tool traffic
  and content. It uses no production database, transcript or credentials.
- SQLite is the measured backend. `MemoryTimelineStore` is the exact reference
  interpreter for the identity corpus. PostgreSQL has its own schema and
  query-plan tests and is outside this adapter; it can reuse the corpus when a
  local Docker comparison is wanted.
- Timing, WAL and VFS bytes are observations, not CI thresholds. SQLite
  scheduling, physical layout and OS caches can vary between runs.
- The corpus covers 100 relatively small Sessions. Larger Sessions, very long
  tool results and different branch distributions need their own runs.
- A future format converter must measure its encoding, migration journal,
  auxiliary tables, crash recovery and backup behaviour separately. This tool
  only measures the current writer, range reads, records reconstruction and a
  store-to-store copy.
- The identity fixture pins the five consumer query shapes and expected hits.
  It does not decide which index or storage design replaces them.
