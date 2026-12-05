# App Server startup contention profile

This measurement slice of [#2548](https://github.com/arcships/dim/issues/2548) distinguishes provider overview work from the Session reads that run beside it. Desktop `sessions.open` includes connection setup, attach, a fixed-position history window, and follow-up reads. Its reported duration covers that complete sequence. The earlier [cold attach profile](cold-attach-profile.md) measured the App Server attach call under a different restore implementation.

## Timing boundaries

Enable `RUST_LOG=warn,dim_app_server::startup_timing=trace` on the App Server process. The existing subscriber writes close events for trace spans to stderr. A span's wall time is its busy plus idle time. The new diagnostics include stage names, timestamps, and durations. They carry no request, Session, provider, configuration, database path, or error values.

| Stage | Boundary |
| --- | --- |
| `provider.management.list` | Build the provider overview, including the account descriptor wait and the SQLite request. |
| `provider.management.list.accounts` | Wait for account provider descriptors. |
| `provider.management.list.transaction` | Trace event for a completed SQLite listing transaction. `transaction_us` includes commit and `adoptions_us` gives the durations of its individual persistence adoptions in order. |
| `session.attach.acquire` | Acquire the Session lease, including cold restore when required. |
| `session.attach` | Read the Session and install subscription state through the attach reply. |
| `session.history.acquire` | Acquire the Session lease before the history handler. |
| `session.history` | Select the fixed position, wait for dispatch as required, and read and project the history page. |
| `sqlite.connection` | Trace event with `access`, `queue_us`, `acquire_us`, and `hold_us`. `queue_us` covers dispatch to the blocking executor, `acquire_us` covers waiting for a connection or opening a reader on demand, and `hold_us` covers the work until releasing the connection. |

`access` is `write` for the writer, `read` for a pooled reader, or `read_export` for the single-connection read-only export. The SQLite timings describe individual leases without identifying requests. Use the named RPC spans to align the intervals and controlled runs to isolate which concurrent reads contribute to a delay. This instrumentation leaves the protocol, leases, query paths, and transaction ordering as they are.

## Compare startup cases

Use a fresh disposable store and daemon for each cold sample. Preserve the 81-message Session and 12-message window from the issue. Run five cold samples and one warm sample for each case:

1. Restore the Session and read its fixed-position history with the other display reads deferred.
2. Run the same restore and history with provider overview in flight.
3. Add the single-provider/model and other Session reads from the startup sequence.

Use the same build and fixed cursor in each case. Keep the Desktop process alive long enough to capture late completion, and record five-second restore and first-paint counts alongside the App Server intervals. If the writer queue explains the difference, use that evidence in the separate read-isolation proposal. Keep Desktop timeout recovery with the Desktop owner.
