# PostgreSQL Session storage

A daemon selects one authoritative store for its Sessions. An installation can keep its existing SQLite backend or select PostgreSQL at startup. The PostgreSQL database belongs to one daemon. The process owns the database connections and the local file root. A client connection, a Session plugin and a project setting cannot select a database. See [the delivery decision](https://github.com/arcships/dim/issues/2400#issuecomment-7373765723), [the portability contract](https://github.com/arcships/dim/issues/2415) and [the backend contract](https://github.com/arcships/dim/issues/1298).

## Persistence and access

| Surface | SQLite | PostgreSQL |
| --- | --- | --- |
| Session creation and fork | Native Session store transaction | One transaction writes the directory record, owner, initial branch, launch key and applicable worktree and file associations. Fork publishes the copied history and ownership together. |
| Timeline | Native v57 codec, writer rounds and indexes | Versioned tables store branch boundaries, event positions, batch boundaries and event bodies. The append transaction checks the durable branch position. A retry after an uncertain commit compares the stored facts before acknowledging the batch. |
| Identity and rendering | The reader reconstructs the stored event and preserves its public ID | Branch sequence determines order. Public IDs and references, including those supplied by callers and read from a v57 store, must round trip. Rendering messages from stored inputs, requests and tool results belongs to their existing renderer (D1, D3). |
| Queries | SQLite implements `QuerySpec` on the visible branch history | Typed column predicates narrow the candidate range. The application evaluates remaining payload conditions (D4). A correlated inner query sees its entire visible scope, including the tail. The outer page never bounds that scope. Text candidates must include every exact match. |
| Payload layout and compression | The v57 codec can merge output deltas in one physical row and share content-addressed request components. | Each logical event has one position and one wire payload. Four partitions hold input, output, tool result and other facts. Large `BYTEA` values use PostgreSQL TOAST. |
| Text candidates | The contentless FTS5 trigram index accelerates supported paths. | Core predicates select a superset of candidates. The shared evaluator checks the payload and reconstructs text across a partition when required. This may read more rows for a text-only query. |
| Indexes and writes | Primary-key ranges, expression and partial indexes, and a local WAL writer support v57. | B-tree ranges support branch history. Equality indexes cover selected identifiers, including long caller-supplied IDs. A streaming writer groups batches using a measured round trip clamped to 1–20 ms. |
| Catalog, titles, grants and file records | Native tables | Rows belong to the same database as the Session. Session file bytes and command output remain with the resource node. A database's persistent identity binds these bytes to their owner before file cleanup runs. |
| Provider and global configuration | Local settings and provider tables | The daemon continues to use the local SQLite store for these settings. |

An operator selects PostgreSQL by setting `DIM_SESSION_POSTGRES_URL_FILE` to a private file containing a PostgreSQL connection URL. The process reads the connection details from that file. Connection failures must be reported without the URL. The PostgreSQL backend has its own format marker. A database with an unknown format cannot be initialized over existing records. The marker is a format version: a daemon creates format 4; opening a format 1 or format 2 store first runs the format 3 request-content step, and any store below format 4 then applies the format 4 title step, all inside the same startup transaction. The format 4 step adds `timeline_branches.title BYTEA`, holding UTF-8 bytes as stored Session titles and previews do so a branch name round-trips every string a branch accepts, including U+0000, with `CHECK (branch_id <> 'main' OR title IS NULL)`. It fills each child's title from the stored `branch/create` body in keyset pages of 64 rows, writing each page back with one array `UPDATE`; a child without its creation body fails the upgrade. The marker moves only after every page is written, so a failure rolls back the column, the names and the marker together. The store identity and every event stay as they are. An older daemon that knows only formats 1 to 3 refuses a format 4 store at open, before it reads any stored event. Failure to reach PostgreSQL fails the storage operation, and a restarted Session reads its durable branch position from PostgreSQL.

## Request content and format admission

PostgreSQL format 3 implements [the #2612 format decision](https://github.com/arcships/dim/issues/2612#issuecomment-7462019047), and PostgreSQL format 4 adds the branch title described above. SQLite retains its own format sequence.

The content table is keyed by Session ID and the v57 digest of the content kind and its JSON wire bytes. A message node carries its parent address and one complete message. `context/prepare`, `model/call` and request drafts in `before` traces store a list tail and length, plus independent optional addresses for `tools` and `system`. Request metadata and all other event properties remain inline. Identity includes object key order, numeric representation and escaped text. The writer computes the addresses from the incoming wire values, probes back from the roots until it finds a stored ancestor, and sends missing nodes and fixed values inside the append transaction. This bounds network traffic for a fixed suffix. Client-side serialization and hashing still visit the supplied prefix. Reconciliation under the branch head lock restores and compares the entire committed batch.

Page readers collect the roots and fetch their ancestors in one recursive SQL statement. A trace read starts at its own draft roots. A query reads external bodies when its result or any of its property dependencies observes those fields, including inner predicates and partition keys. A Session fork copies just the closure reachable from the copied events and traces, in the fork transaction. Deletion cascades from the owning Session.

Startup reads the PostgreSQL store identity before opening either store for writes. While holding the native SQLite lease it checks the local binding and, for a new binding, that the local Session tables are empty. It then rechecks the target identity under PostgreSQL’s format admission lock and converts existing v1/v2 rows to format 3 and then to format 4 in that transaction, preserving the store identity and SQLite import receipts. It advances the marker after converting all affected payloads, traces and branch titles. A conversion failure rolls the transaction back. Unknown formats are rejected. Plan for the update of existing large histories during daemon downtime and retain a backup before upgrade.

## Running a daemon

Use a dedicated PostgreSQL 17 database with UTF-8 encoding and the built-in ICU `pg_catalog.unicode` collation. Give the daemon's database role permission to create and use its tables, indexes and functions. Start only one daemon against that database, including during maintenance. Use the same local Dim home on restart. The local database, its `.session-store` binding and its `.session-files` directory identify the files the daemon may clean up.

Set the URL file on the process that launches the daemon. The default TLS connection verifies the server certificate and hostname. For a disposable PostgreSQL container bound to loopback, the URL can explicitly include `sslmode=disable`. For example, a local run with a mock model can use these commands after provisioning the database and its private URL file.

```sh
export DIM_SESSION_POSTGRES_URL_FILE="$PWD/pg-url.private"
export DIMCODE_HOME="$PWD/test-home"
dimcode app-server --home "$DIMCODE_HOME" --mock-model
```

The Agents service accesses Session ownership and launch records through the selected `SessionStore`. File contents stay on the resource node, so take backups of the local file directories alongside PostgreSQL. The database uses a separate flag for canonical UUID event IDs stored as 16 bytes. Other ID spellings and historical IDs retain their original bytes, including when copied through a fork.

## One-time import

Stop the daemon before import. Import uses the existing SQLite store and its Session file directory at the same paths. It reads the original history through the native decoder and preserves Session and branch IDs, event IDs, ordering, batch boundaries, directory metadata, ownership, grants and file references. The importer holds the SQLite lease and a validated read-only snapshot while checking the target. For an existing PostgreSQL store, the same transaction checks its receipt or emptiness under lock before converting its format and copying or confirming the snapshot. A fresh schema receives a durable store ID before transfer so an interrupted commit can be retried against the same identity. The transfer commits the source fingerprint with the imported rows and can recognize a completed import after a lost response. A conflicting source or a populated unrelated target must be reported before modifying either store. The same local database continues to supply global settings and providers. Keep a pre-import backup for running an older daemon with its original file tree.

Run the import with the daemon stopped and the same PostgreSQL URL file as the daemon. Pass the path of the existing SQLite v57 through v60 database. All source formats are validated and opened read-only. Import preserves the wire values that the source can return. The [SQLite prefix comparison](request-delta-storage.md#51-lists-and-the-previous-request) can retain the first object key order when two values compare equal.

```sh
dimcode app-server --import-postgres --database /path/to/existing.sqlite
```

Before the target can commit, the local `.session-store` sidecar records a pending import for that PostgreSQL store identity. Daemon startup refuses a pending import before opening writable storage, with or without PostgreSQL configured. If the import is interrupted, run it again with the original target. A matching receipt completes the local binding. If the retry acquires the target import lock and finds no receipt, it clears the pending state before attempting the transfer again. A failure before the new transfer reaches commit then leaves SQLite available. A v57 or v58 source has no branch titles; v59 and v60 sources may carry them. A copied child without one is named in the target from the first line of its prompt, and the target checks that every child carries a title and the root none. The target stores each name as UTF-8 bytes, so a source name keeps every character a branch accepts, including U+0000. Both sources go through the same read-only import and pending recovery, and the source is never rewritten.

After the command reports the imported Session count, restart the daemon with the same local database and URL file.

## Rule check

- **Principles §1, §4.4, §4.7–9 and ADR 002 D1–D5.** Storage is process scoped. The daemon chooses the backend where it assembles its existing storage owners. Sessions and plugins use their existing store operations. Credentials and connection handles stay private to the process. The integration creates no model tool, Session method or cross-language wire schema.
- **§4.1–3, §4.6.** Plugins continue to determine their own commands, handover and model context. Storage accepts committed facts with their existing types and does not participate in `before` callbacks or synthesize handover events.
- **§4.5.** A writer round persists its events atomically. Publication follows commit. Restart, fork and ambiguous acknowledgements must preserve this boundary.

## Requirements raised to mechanism owners

The existing `TimelineStore` and `QuerySpec` contracts define the observable behavior for both databases. Any extraction of the in-memory query evaluator must preserve its inputs, scope and result semantics for existing callers. PostgreSQL-specific configuration, SQL and retry policy belong to the App Server storage owner.

## Local acceptance

Run this block from the workspace root with Docker, OpenSSL and the [Rust build environment](../../architecture/build.md). It starts PostgreSQL 17.12 on a dynamically assigned loopback port, creates a private URL file and Dim home, and removes the container, its data volume and the temporary directory when the shell exits. The test harness reads `DIM_TEST_POSTGRES_URL_FILE`.

```sh
sh <<'SH'
set -eu
umask 077
work=$(mktemp -d "${TMPDIR:-/tmp}/dim-postgres.XXXXXXXX")
cleanup() {
    if [ -s "$work/container.id" ]; then
        docker rm -fv "$(cat "$work/container.id")" >/dev/null
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

openssl rand -hex 32 > "$work/password"
docker run --detach --cidfile "$work/container.id" \
    --publish 127.0.0.1::5432 \
    --mount "type=bind,src=$work/password,dst=/run/secrets/pg-password,readonly" \
    --env POSTGRES_PASSWORD_FILE=/run/secrets/pg-password \
    --env POSTGRES_USER=dim_test --env POSTGRES_DB=dim_test \
    --env 'POSTGRES_INITDB_ARGS=--encoding=UTF8 --auth-host=scram-sha-256 --auth-local=scram-sha-256' \
    postgres:17-alpine@sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73 >/dev/null
pg=$(cat "$work/container.id")
for attempt in $(seq 1 60); do
    docker exec "$pg" pg_isready -q -h 127.0.0.1 -U dim_test && break
    sleep 1
done
docker exec "$pg" pg_isready -h 127.0.0.1 -U dim_test

address=$(docker port "$pg" 5432/tcp)
export DIM_TEST_POSTGRES_URL_FILE="$work/postgres.url"
{
    printf 'postgresql://dim_test:'
    tr -d '\n' < "$work/password"
    printf '@%s/dim_test?sslmode=disable\n' "$address"
} > "$DIM_TEST_POSTGRES_URL_FILE"
export DIMCODE_HOME="$work/dim-home"
mkdir "$DIMCODE_HOME"
unset RUSTC_WRAPPER
export CARGO_INCREMENTAL=0
cargo test --locked -p dim-app-server --lib --test app_server_flow --test transport_flow \
    postgres -- --ignored --test-threads=1
SH
```

Use a disposable Docker PostgreSQL database and an isolated Dim home. Exercise Session creation, append, scoped queries across a fork and its live tail, pagination, restart, grants, titles, a file reference and deletion through the same operations used by SQLite. Inspect the PG rows after the client disconnects. Reconnect after interruption and verify that replaying a committed batch neither duplicates it nor accepts different facts at the same position. For import, compare a fresh SQLite fixture with the restored PG Session, including the file bytes read through the original reference. Record the PostgreSQL version, commands, observations and any remaining gaps in the draft PR. CI continues to exercise SQLite and the memory store.
