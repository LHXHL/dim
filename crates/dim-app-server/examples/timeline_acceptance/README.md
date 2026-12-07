# Timeline SQLite acceptance

This opt-in program uses public TimelineStore/Agent/Session interfaces and a test SQLite VFS. Each run creates an independent database. Set `TIMELINE_ACCEPTANCE_ROOT` to a dedicated test directory; the default is `/mnt/data/timeline-acceptance`.

Build from the repository root, then run one workload at a time:

```sh
cargo build --locked --release -p dim-app-server --example timeline_acceptance
TIMELINE_ACCEPTANCE_ROOT=/absolute/test-directory \
  ./target/release/examples/timeline_acceptance rounds 11
```

| Command | Workload |
| --- | --- |
| `memory 2000` | Long Agent history with context preparation/compaction and allocation measurement |
| `reads` | Cold history/context reads and interrupt delivery during reads |
| `paged-reads` | Paged recovery while appending events |
| `rounds [BRANCHES [PER_SECOND [CHAINS [EVENT]]]]` | BRANCHES streaming Sessions (default 64) writing PER_SECOND deltas each (a positive rate, default 200) and CHAINS Sessions (default 0) whose EVENT writes each wait for the previous one's publication: write rounds, WAL bytes/syncs, delta publication latency, and each chain step's latency and throughput. EVENT is `turn` (a `turn/start`, the default) or `consumed` (an `input/consumed` the renderer and the checkpoint both index), which measures distinct ~200-byte rows. Arguments are positional, so EVENT needs the three before it: `rounds 11 30`, `rounds 64 200 1`, `rounds 0 200 64 consumed` |
| `replay` | Replay the fixed synthetic 100-Session schedule through the native writer, reopen and check all fields. Print one JSON object including the path of the closed migration sample, per-object database bytes, WAL, read and CPU measurements. |
| `verify-replay DATABASE` | Check a generated or converted replay database against the deterministic event oracle. SQLite opens the source read-only and verifies a temporary backup. |
| `identity-reads` | For each of the five identity consumers, measure VFS read bytes for one hit and one miss, with and without its text hint. Each query starts with a fresh SQLite store and page cache. |
| `crashes` | Process termination at transaction/publication barriers and continuity after recovery |
| `powerloss` | Restore only successfully synced main/WAL images and verify recovery continuity |
| `read-load [STREAMS [PER_SECOND [EVENTS]]]` | STREAMS streaming Sessions (default 8) writing PER_SECOND deltas each (default 100) while two readers read a Session of EVENTS 2 KiB events (default 12000) and two chains publish dependent writes: read and publication latency over an idle window, during a fork of the large Session and during a delete of the fork |

For an isolated #2400 run, set `DIMCODE_HOME` and `TIMELINE_ACCEPTANCE_ROOT` to fresh temporary directories, build once and run `replay` and `identity-reads` separately. To verify a migration, save the generated `dimcode.sqlite`, convert a copy, then run `verify-replay /path/to/converted/dimcode.sqlite`. The stored facts have deterministic IDs, timestamps and content. SQLite scheduling, physical layout and timing can vary. The corpus contains 3 steps per Session, 15 events per step, 8 thinking deltas per step, a 60 ms stagger between Sessions and 6 s between steps in the same Session. Appends respect publication backpressure. This synthetic mix and the original v53 timestamp replay have different event distributions and durability settings. [Acceptance design](../../../../docs/design/appserver/timeline-storage-baseline.md)

`copySeconds` measures a serial copy of the 100 timeline histories between two stores of the current format through the public reader and writer. The timer includes creating the destination Sessions, committing their histories and closing the destination. The tool then reopens the copy and checks every event, trace and batch boundary. A future converter adds its own transformations and durability requirements. `identity-reads` also runs the same exact predicates on `MemoryTimelineStore` after a cold full range read. Its `application-filter` records include range decoding, staging the rows and executing the query on the 165-event corpus.

`walPageWrites` counts complete WAL frame ends written (including overwrites), and `walPagesPerRound` divides that by the writer's recorded number of commit rounds. `readBytes` sums the requested byte counts of SQLite VFS `xRead` calls that return `SQLITE_OK`, including reads served by the OS cache. `SQLITE_IOERR_SHORT_READ` supplies no byte count and zero-fills the unread part of the buffer, so the entire call is excluded. After #2622 removed the single full-record range read, `replay` and `verify-replay` count only the head calls and the event range query used for the primary comparison; per-event trace and batch-end checks run afterwards and are outside that window. `identity-reads` counts each SQLite query, or the range reconstruction used by the application filter. Opening and copying databases fall outside these read windows. `jsonParseCpuMs` times only serde's parse of stored event bodies into `Value` on the current thread and is null where a thread CPU clock is unavailable. `verified` reports the maximum extra Rust and SQLite allocation observed during one whole-Session event range read; the later trace and batch-end reconstruction is excluded. Allocator totals exclude the oracle built before each measurement. `databaseBytes` counts the closed main file. `btreeBytes` comes from `dbstat`, with one entry per table/index; free pages lie outside those entries. Times and byte counts are observations, with no CI performance thresholds.

`rounds` reports `walBytesPerEvent` over all output deltas and chain writes, and
`checkpointSyncs` counts successful main-database syncs during the measured WAL
traffic. On Unix, `writerCpuMs` is the syncing writer thread’s CPU time between
its first and last WAL sync; it excludes setup and work outside that span. It is
`null` on unsupported platforms or if multiple threads sync the WAL, rather than
reporting process-wide CPU as writer CPU.

In `crashes` and `powerloss` the interrupted batch is an input and the request prepared from it. Recovery validates the Session, including every request list's nodes, reads the recovered events back, and writes a request extending it; the Session's rows must then equal those of the same events written without interruption.

On macOS, `TIMELINE_ACCEPTANCE_PLAIN_FSYNC=1` turns SQLite's F_FULLFSYNC into a plain fsync, a model of a disk whose sync is fast; elsewhere SQLite does not use F_FULLFSYNC and the variable changes nothing.

The power-loss model assumes fsync reports durable writes honestly; it does not model torn sectors or macOS fullfsync. Rust allocation measurements exclude SQLite allocations and are not RSS. Routine storage behavior remains protected by the normal flow tests; these workloads are optional resource measurements.
