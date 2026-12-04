# Client Session catalog

Issue: [#556](https://github.com/arcships/dim/issues/556), whose required outcome this page serves: a bounded
`/resume` first page and catalog metadata without decoding full effective-context replacements.
[#557](https://github.com/arcships/dim/issues/557) adds the classification filters this contract reserves a place for;
the fields they select are [Session classification](session-classification.md)'s.
[#2245](https://github.com/arcships/dim/issues/2245) adds the workspace aggregate a project list reads (§3.7).
Overview: [Appendix B.2](../overview.md#b2-app-server-process-plugins), Rpc and SessionStore rows. Scope:
[ADR 002](../../adr/002-plugin-scope.md) process scope, in the existing Agents and Rpc built-ins, with one new Rpc
built-in. Consumers: clients through `session.catalog` and `session.summaries`, first the CLI's `/resume` picker.
Rules: [design rules](../../architecture/rust-agent/principles.md), [ADR 002](../../adr/002-plugin-scope.md).

## 1. Summary

A client lists Sessions with `session.summaries`, and that reply is built from history: for every Session the App
Server reads the batches that start within the first 256 events for a preview and then the last event whole for a
time, one Session after another, and replies one array with no page boundary. An imported Session's last event is a
complete `context/compaction`, so a listing decodes the whole catalog's history, and a client sorts and converts all
of it before it can draw a row.

The catalog read becomes bounded work. SessionStore keeps a projection of what a listing needs — per Session its last
activity time (the time of the newest event on the Session's default branch that is its own activity, §3.2), its first user input as
the preview, and its workspace — written by the creating transaction and then by the transaction that commits each
`main` batch that carries activity. A new built-in, `session.catalog`, pages that projection: 50 rows
by default, an opaque keyset cursor, and `query`, `cwd` and `withPreview` applied in the query before the page
boundary. `session.summaries` keeps its contract and reads the same projection, so neither method reads history.

- **Projection.** SessionStore's, written with its batches and from creation; this page owns only how the catalog is
  read (§4).
- **Method.** `session.catalog` with `limit`, `cursor`, `query`, `cwd`, `withPreview` and `includeClosed` (§3.1).
- **Workspace aggregate.** `session.workspace.summaries` pages workspaces by latest activity with their Session and
  non-ACP counts and earliest creation time, so a project list does not walk the catalog's Session rows (§3.7).
- **Lease-free.** A listing loads no Session, restores none, and starts no model, tool or MCP server (§3.4).
- **Worktree source.** A row of a Session created in a managed worktree names the source workspace it was created
  from (`sourceCwd`, §3.1), so a client groups worktrees with their project without stripping `.git` or running Git.
- **Clients.** The picker pages, searches on the server and drops a pending read (§6).

For a computer's Session picker, `session.active {}` returns an array of
`{sessionId, cwd, title, running, updatedAt?}` across its workspaces. The title
can be null. A visible open Session appears once while any branch is running or
any client is attached. The server reads loaded Sessions and their current
state. An idle Session with its last client detached disappears on the next
read. `updatedAt` is the Session's last activity from the catalog projection;
it is omitted when the daemon has no native store or the Session has no
projection row. The `running` field in the existing catalog continues to
describe the default branch. The picker merges this reply with one bounded
catalog page for its recent rows (§6); the active rule itself is unchanged.

## 2. Scope and non-goals

This page owns the reply contract of `session.catalog`, the catalog read of `session.summaries`, the order, cursor
and page-boundary semantics, and the place where #557's filters apply.

It does not own:

- the projection's table, its indexes, write transaction, delete and fork maintenance, and the upgrade's backfill —
  the [native storage format](native-storage-format.md#556-v23-格式决定) decides those;
- the classification fields, their defaults and their presentation — [Session classification](session-classification.md);
- the picker's interaction and its workspace scopes — the client that adds them (§6);
- `session.attach`, and how a client sorts or presents rows.

## 3. Own contract

### 3.1 `session.catalog`

`session.catalog {limit?, cursor?, query?, cwd?, sessionIds?, withPreview?, withInternal?, withAcpSessions?, withAcpHistory?, withAutomationSessions?, includeClosed?} -> {sessions: SessionSummary[], nextCursor?: string}`

| Item | Rule |
| --- | --- |
| Kind | Rpc built-in. Agents answers it from the catalog projection, joined with the `agent_sessions` rows and the title metadata; Rpc validates the envelope |
| Protocol | v3. v1 and v2 reply `unknown_method` ("Method requires protocol v3"), as they do for `session.summaries` |
| Discovery | `hello.features` lists it only while a native store is open, the condition `session.fork` uses, so a client that does not see it keeps using `session.summaries`. Without a store there is no projection to page, and `session.summaries` answers from the loaded Sessions as today (§3.3). `session.catalog.workspaces` and `session.catalog.includeClosed` are listed beside it, under the same condition: the first tells a client that `cwd` accepts a set, the second that it accepts `includeClosed`, `session.catalog.automation` that it accepts `withAutomationSessions`, and `session.catalog.sessionIds` that it accepts `sessionIds` |
| `limit` | 1 to 200, default 50. A larger one is rejected, not clamped, as `history`'s `limit` is |
| `cursor` | Opaque. It encodes the last returned row's `(updatedAt, sessionId)` and a digest of the request's `query`, `cwd`, `withPreview`, `withInternal`, `withAcpSessions`, `withAcpHistory`, `withAutomationSessions` and `includeClosed`; it pages by keyset, and a client echoes it back unchanged. `cwd` enters the digest as its canonical set: `"a"` and `["a"]` are one filter, and so are `["a","b"]` and `["b","a"]`. `sessionIds` enters it as its set too, so a list, the same list in another order and the same list with a repeated id are one filter. It is not a Session id |
| Order | `updatedAt` descending, then `sessionId` ascending |
| `query` | Case-insensitive, literal substring match over the four fields the picker searches today — the Session id, the workspace, the model id and the preview — plus the title and the provider id, which its search text never holds. At query time a SQL function the store registers on its connection lowercases the query and each field with `str::to_lowercase`, the picker's fold; the match is `instr(fold(field), fold(query)) > 0` field by field, so it is literal and `%` and `_` match only themselves. It is applied in the catalog query before the page boundary. The model is read from the stored Session config, the value `session.summaries` reports, so the query decodes no event |
| `cwd` | Exact match on the workspace, applied before the page boundary. A string selects one workspace; a non-empty array of strings selects any of them, deduplicated and held in path order. An empty array, or an element that is not a string, is refused `invalid_params` |
| `sessionIds` | A non-empty array of at most 200 entries, deduplicated into the set the read filters by. It selects the Sessions it names and no others, as one more condition of the same catalog query before the page boundary: an id the store does not hold is absent, an id another filter hides stays hidden, and a closed id is absent unless `includeClosed` is set. It is a filter, not an order — the page keeps the order of §3.2 and a client applies its own order to the rows it receives. `limit` still bounds the page, so a read of N ids sends `limit: N` when N is above the default. The read seeks the set by the catalog's primary key and sorts at most the page it returns instead of walking the activity or preview index, so its cost follows the set and the page rather than the catalog's size, and it takes no per-id read and no second query. An array of more than 200 entries, duplicates counted, is refused `invalid_params` rather than clamped, as is an empty array or an element that is not a string |
| `withPreview` | Boolean, default `false`. `true` keeps only rows whose preview is not NULL, applied before the page boundary, so a client that hides preview-less rows receives a full page of rows it shows; the projection's partial index over previews keeps that read bounded ([native storage format](native-storage-format.md#556-v23-格式决定)) |
| `withInternal` | Boolean, default `false`. `true` lists the Sessions whose origin is `internal`; `false` drops them, applied before the page boundary. What the class means and who writes it: [Session classification](session-classification.md#35-catalog-visibility) |
| `withAcpSessions` | Boolean, default `false`. `true` lists the Sessions whose origin is `acp`; `false` drops them, applied before the page boundary. A Session of an unknown origin (`unknown`) is always listed |
| `withAcpHistory` | Boolean, default `false`, advertised by `session.catalog.acpHistory`. With `withAcpSessions: true`, ACP rows bypass both `withPreview` and the process-local closed exclusion, so ACP visibility is independent of Session state. All other origins keep those filters. With `withAcpSessions: false`, ACP rows remain excluded. Applied before pagination, included in the cursor digest, and never loads or reopens a Session. Existing callers that omit it are unchanged |
| `withAutomationSessions` | Boolean, default `false`. `true` lists the Sessions whose origin is `automation` — work a saved configuration launched with no person present; `false` drops them, applied before the page boundary. It selects that class alone: it lists neither `internal` rows nor the ACP class, and `withInternal` does not list `automation` rows. What the class means and who writes it: [Session classification §3.5](session-classification.md#35-catalog-visibility) |
| `includeClosed` | Boolean, default `false`, with the meaning `session.summaries` gives it (§3.3): `true` removes the process-local closed filter and marks a closed Session's row `closed: true`. It is part of the cursor's filter set |
| Reply | `SessionSummary` entries, the shape `session.summaries` returns: a `SessionInfo` record — `origin` and `parentSessionId` among its fields ([Session classification](session-classification.md#33-reported-fields)) — with `preview`, `updatedAt` and `closed`, false for a Session this daemon did not close (§3.3), and `sourceCwd` for a Session created in a managed worktree (§3.1 below). `nextCursor` is absent on the last page |

A `cursor` that does not decode, or whose digest does not match the request's `query`, `cwd`, `sessionIds`,
`withPreview`, `withInternal`, `withAcpSessions`, `withAcpHistory`, `withAutomationSessions` and `includeClosed`, is
rejected as `invalid_params` rather than treated as the
first page, so a client cannot silently read the catalog from the start again, or continue one filter set by the key
of another. `cwd`
compares there as its canonical set: a one-element list and a single workspace are the same filter, and so are two
orders of one set. A cursor is not
tagged with a store: one taken from another store's catalog cannot be told apart, and needs no check, because it only
positions a keyset in the same order.

A search with a rare match scans the catalog's rows: the filters read the projection, the stored title and the stored
model, and no filter decodes an event. Registering that function needs rusqlite's `functions` feature and no new
dependency. The fold runs at query time, so no folded value is stored and none has to be kept in step with the title
or the model.

The three classification filters prune rows while the query walks its activity index and the page stops after one row
past its limit, so a filtered page costs one page plus the rows it hides, and visits only the `agent_sessions` row it
already joins. They add no index: the cost and the reason are
[Session classification §3.6](session-classification.md#36-cost-of-a-listing).

**A row of a managed worktree names its source workspace.** A Session created through `session.create`'s or
`sessions.launch`'s `worktree` option carries `sourceCwd`: the canonical source workspace that creation started from,
recorded by the creation transaction as [Managed worktrees §4.1](../worktree-management.md#41-来源工作区sourcecwd)
defines it. The field is read, not derived: the association's `source_cwd` column holds the canonical source the
creation resolved, so a repository with a separate Git directory named `.git` cannot produce a wrong path. One extra
store read answers the whole page with the page's Session ids over the partial index of rows that recorded a source;
it honors the catalog's cancellation, and it visits only those creation associations, not each Session's other
associations. A Session with no such association — created outside a managed worktree, its creating Session deleted,
or an association written before the source was recorded — has no `sourceCwd`; a client then falls back to the row's
workspace, as it does for every Session today. `session.summaries` returns the same rows and so the same field. The
enrichment is optional: an unavailable managed worktree root or a failed read leaves ordinary rows unenriched rather
than failing the listing.

The field is additive and needs no `hello.features` entry: a feature names a method or a request member an older
daemon would refuse, while a client that does not read `sourceCwd` ignores it, and one that reads it sees an absent
field on every daemon that does not answer it.

### 3.2 Order, cursor and paging

The order is the projection's activity time, newest first, with the Session id breaking a tie, so a page is a
contiguous run of one total order and the same store always pages the same way. The cursor is the last row's key, not
a position: a Session that becomes active between two pages moves to the first page, and the later pages neither
repeat nor skip any other Session. It also carries the filters it was taken under (§3.1), so a page boundary can be
continued only by the same `query`, `cwd`, `sessionIds`, `withPreview`, `withInternal`, `withAcpSessions`,
`withAcpHistory`, `withAutomationSessions` and `includeClosed`. A set
of workspaces pages across its Sessions in that one order; its cursor continues under the same set in any order, and
under no other set or single workspace. A single workspace's cursor continues under that workspace written as a one-element list.
A set of Session ids pages under no other set; its cursor continues under the same set in any order.

**The activity time is the Session's own activity on its default branch.** It is the `create_at` of the newest event
on the line the Session's conversation is on that is the Session's own activity: a user `input/message`, a
`turn/end`, a `branch/create` (it records the branch prompt
on the parent) or a `session/forked`. Everything else is housekeeping — a host-injected `input/message` (no user
part), `branch/resume`, `branch/start`, `branch/ended`, `branch/end`, `branch/create-failed`, every
`context`/`prompt`/`model`/`step`/`tool`/`approval`/`stop`/`exec`/`permission`/`collaboration` event, and extension
events — and does not move the row. A Session with no activity event sits at its creation time. The judgement lives
once, beside the projection code, and every writer of the projection uses it; a daemon without a store applies the
same selection in `session.summaries` (§3.3), so the two listings cannot disagree. A persisted `branch/default`
refreshes the row in its own transaction from the new default's newest such event; a line other than the root with no
activity yet is dated by its own opening event, because a tool line switched to while its first turn runs is work in
progress and its opening input carries no user, and the Session's creation time answers only for the root or a line
with no event at all. The switch itself is not activity, so an idle move between lines reports the line it moved to and
never the one it left. The row's `sequence`
stays the root's in both projections, the stored query and the loaded overlay, so loading or unloading a Session
never changes it; `running` and the activity time alone follow the default branch (timeline branches §14).

### 3.3 `session.summaries`

`session.summaries` keeps its reply type and its per-client protocol v3 rule; its parameters gain the optional
`includeClosed` below. With a native store open
it answers from the same projection instead of reading history, and its contents do not change: the projection
applies the preview rule below unchanged, its row exists from the Session's creation (§5), and the read applies
neither classification filter, so a Session of any origin is listed, with the two fields every v3 item now carries. A
daemon without a store has no projection and answers from the loaded Sessions as today; it does not list
`session.catalog` either (§3.1). A row reads its Session's default branch and that line's facts; when a concurrent
move ends the line before the row completes, the row is read again from the Session's new default, so another client
moving the conversation cannot fail the listing. That re-read happens once: a line that ends again while the second
attempt completes answers its error instead of trying a third line. Each attempt decides the line's lifecycle in one
tree lookup, so a move and end that race the attempt classify the line as ended, and take the bounded re-read, rather
than as a branch the Session does not have. So the method is how a client that does not find
`session.catalog` lists, and how clients on a daemon older than this change list; both stay working because the
method's shape does not change.

**Open Sessions and `includeClosed`.** A Session this daemon closed, through `session.close` or ACP's
`session/close`, keeps its stored rows but stays out of a default catalog read: the admission slot's closed flag
([idle unload §6.4](idle-unload.md#64-admission-slots)) filters the same catalog query, so default resume reads avoid
Sessions this daemon refuses to attach. Cleanup reads stored data, which such a Session still has, so
`session.summaries` and `session.catalog` take `includeClosed?: boolean`, default `false`, with the same meaning.
When it is `true`, the same query runs without the closed filter and each row of a closed Session carries
`closed: true`; every row carries `closed`, false for a Session this daemon did not close. One read answers either
way: the flag removes a condition of the query rather than adding a second one. An App Server before this parameter
refuses it `invalid_params` (`deny_unknown_fields`), so a client that needs the closed rows re-reads once without it.
A daemon without a store answers `session.summaries` from its loaded Sessions as before, with the same `closed` fact
from the slot; it lists no catalog (§3.1). `session.catalog` advertises `session.catalog.includeClosed` once it
accepts the member. The ACP-only exception is `withAcpHistory` (§3.1): listing a closed ACP Session does not
make it attachable, and clients must keep visibility separate from available actions.

The closed fact is process-local ([idle unload §6.4](idle-unload.md#64-admission-slots); [session deletion and fork
D5](session-deletion-and-fork.md#16-design-changes-in-implementation)): a restart begins with no closed flags, so the
default read lists every Session again and no row carries `closed: true`. A client cannot read back a close that a
previous process made, and the catalog does not make the flag durable.

The flag is part of the cursor's filter set: a cursor continues only under the filters it was taken under, so one
taken with `includeClosed` is refused by a read without it, and the reverse. Adding the flag to the digest also
refuses, once, every cursor an earlier daemon issued, including one taken with the default: cursors are opaque and
do not outlive the daemon's filter set, so a client reads the first page again.

**The preview keeps today's rule, its batch-complete window included.** The window is the batches that start within
the first 256 `main` events, and it is batch-complete as today's read is: the batch that holds sequence 256 is read
whole, so a user input just past 256 in that batch is inside it. The first `input/message` that carries a user part
among the window's events decides the preview: that part's text blocks joined with newlines, cut to 120 characters and
ending in `…` when the text is longer. A text block after the first that starts with a runtime marker is context a
capability appended after the operator's words (Hooks A.6.2, Skills §9), so it stays out of the preview; the first
block is the operator's whatever it opens with. The decision is final — a first user message whose text is empty (an
image-only message, or one whose text is all appended context, for example) leaves `preview` NULL and no later message
fills it, and a Session with no such message in the window keeps NULL. The projection applies the same rule live as in
the backfill: a batch may set `preview` only while
the row's preview is still undecided and the deciding message lies in the window, and once decided it never changes.
Backfilled and live rows are therefore column-identical
([native storage format](native-storage-format.md#556-v23-格式决定)). Dropping or narrowing the window would be a
separate, visible change to what `session.summaries` lists.

**Both supported host configurations serve `session.summaries`.** Every daemon this repository's executables start in
a product or configured profile opens native storage: `serve` refuses a product home without one, and configured
execution is refused without `--home` or `--database`, so these two profiles always list with the projection. A host
without a native store (`ServerConfig.database_path: None`) is equally supported, not a degenerate one: an embedded
host of the App Server library may start with no store, and a mock daemon started without `--home` or `--database`
runs the same configuration, where the tests exercise the storeless row reads. No native Session is persisted or
restored there: every Session such a host knows was created in the same process, `session.catalog`, `session.fork`
and the `session.history` turn window are not advertised, and no idle unload pass runs, because a Session that
could unload could never be restored — the runtime cannot restore an in-memory Session without a store
([idle unload §1](idle-unload.md#1-summary), [session history window §5.3](session-history-window.md#53-where-the-reads-live)).
The data files of plugins are no part of that persistence: an embedded host can still configure the plugin files
root (`ServerConfig.plugin_files`), and a plugin then writes under the data directory it is given below the root.
So the storeless read path above is first-class contract, not a fallback to be deleted.

**The pieces of the storeless read.** Each row captures one cutoff snapshot for both of its reads: the preview reads
the root through the root's sequence, and the activity and opening time read the default branch through that line's
sequence. When a concurrent move ends that line under the read, the row is read again from the Session's new default,
at most once: the attempt counter of two covers the first read and one re-read, and a line that ends again answers
its error. On a host with a store none of this runs, because the projection answers the listing instead of reading
line facts. The same host answer serves the publish path: a publish whose target omits its branch resolves the
Session's default once per Session per request, failure included, so a Session whose read fails is written up with
one `failed` receipt entry however many entries named it ([EventHub](../plugins/EventHub.md)). On a host without a
store that failure is terminal for the request — a Session the process does not hold is not restorable — and nothing
is cached beyond the request: the next publish resolves again.

### 3.4 Lease-free

A catalog read never loads, restores or starts a Session: the projection answers the stored fields, so a listing costs
no model, tool or MCP startup. `running` and `attachedClients` come from the process's in-memory state, as
`session.summaries` reads them: an unloaded Session reads as not running, and neither field is stored, so reading them
takes no lease and loads nothing.

When `hello.features` includes `session.summaries.attention`, each row of
`session.summaries` and `session.catalog` includes two live counts across all
branches. `pendingApprovalCount` counts unanswered approvals whose request has been published, and
`pendingQuestionCount` counts answerable `ask_user` calls whose tool-call batch is published. One call can ask
several questions and takes one response. `lastAttentionAt` is the oldest
start time among those requests, in Unix milliseconds. With no pending requests
both counts are zero and the timestamp is absent. This includes unloaded Sessions.

A fresh read samples the live owners even if the client has never attached.
Each page samples its own rows. Changes to the counts do not move a row, change
its activity timestamp, or invalidate its pagination cursor. To inspect a
request, open the Session and use the existing approval replay or question read.

### 3.4.1 Watching attention and locating branches

A v3 or later client can opt in once per control connection with
`session.attention.watch {}`. Its empty reply acknowledges registration. The
connection then receives `session.attention.changed` with `sessionId` and the
three summary fields above, including a zero-count update when the last request
settles. Each notice samples the current owners. Rapid changes can coalesce,
and repeated snapshots are valid. Registration takes no Session lease. Each
connection opts in independently and disconnecting ends its subscription.
Approval and Questions emit the process bus signal `agent/session-attention-changed {sessionId}`
when their live state changes. Agents reads their data faces for the snapshot.

`session.attention.list {limit?, cursor?}` returns `{branches, nextCursor?}`.
Each row names a `sessionId` and `branchId` and carries the same three fields
for that branch. Only branches with pending requests are listed. Pages span
all loaded Sessions visible to the negotiated protocol version, including
background Sessions, matching the scope of unfiltered summaries. The default
limit is 50 and the allowed range is 1–200. Rows are ordered by the pair of
IDs. Pass the returned cursor back unchanged to continue strictly after that
pair. Each page is a fresh owner read and the last page omits the cursor.

Install the notice handler before calling watch. On registration or reconnect,
page from the beginning to discover work already pending. Treat notices during
a read as invalidations of the affected Sessions and refresh their displayed
rows. A `session.attention.reset {}` requests a fresh read from the beginning
when a change could not be delivered individually. There is no durable notice
cursor. Clients can discover both methods by name in `hello.features`. A client
opens the identified Session and branch when it needs the approval or question.

### 3.5 Catalog filters (#557)

Visibility filters are conditions of the same catalog query and apply before the page boundary, so a match on a later
page is never hidden by what the page already fetched. [#557](https://github.com/arcships/dim/issues/557) adds two,
`withInternal` and `withAcpSessions` (§3.1), which select the creation origin a Session records; what each class means,
who writes it and why `unknown` is always listed is [Session classification](session-classification.md#35-catalog-visibility).
A row's position, the cursor and the client's row count stay consistent across refreshes with them in place.

### 3.6 Cancelling a read

`session.catalog.cancel {requestId} -> {}` cancels an in-flight `session.catalog`, `session.summaries` or
`session.workspace.summaries` read on the
same connection. An absent, completed or non-catalog request is a no-op. Protocol v3 advertises this method with
the native catalog. Cancellation never addresses another connection or a mutating request. The cancelled read
returns `cancelled`; a result already completed remains completed.

Closing a connection also cancels its reads. SessionStore checks cancellation before executing a queued read and
interrupts an executing SQLite catalog query. It removes the query's cancellation hook before releasing the shared
connection, so cancellation cannot interrupt a later write. PostgreSQL sends a driver cancellation request over the
configured transport, retires the connection from its pool and waits for the outstanding read to settle. RPC ownership
lasts until the SQL operation settles.

The PostgreSQL catalog is verified on PostgreSQL 17 with a UTF-8 database and the ICU `pg_catalog.unicode` collation. It uses ICU root-locale lowercase for literal search and the `C` collation for bytewise cursor tie-breaks. Title and preview columns store UTF-8 bytes to preserve embedded U+0000. The catalog folds each NUL-delimited segment before matching the query bytes. The catalog projection, its indexes and revisioned titles belong to the same PostgreSQL database as the Session records.

### 3.7 `session.workspace.summaries`

`session.workspace.summaries {cwds?, limit?, cursor?} -> {workspaces: WorkspaceSummary[], nextCursor?: string}`

`WorkspaceSummary = {cwd: string, sessionCount: number, nonAcpSessionCount: number, createdAt: number, latestUpdatedAt: number}`

| Item | Rule |
| --- | --- |
| Kind | Rpc built-in. Agents answers it from the catalog projection and the stored Session records, through SessionStore; Rpc validates the envelope |
| Protocol | v3. v1 and v2 reply `unknown_method` ("Method requires protocol v3"), as they do for `session.catalog` |
| Discovery | `hello.features` lists it only while a native store is open, beside `session.catalog` and under the same condition; a client that does not see it keeps walking the catalog. The method is its own capability: there is no separate flag |
| `cwds` | Exact workspace paths, applied before the page boundary, with the shape and the canonical set `cwd` has for the catalog (§3.1): a string selects one workspace; a non-empty array of strings selects any of them, deduplicated and held in path order. An empty array, or an element that is not a string, is refused `invalid_params`. Without it a page lists workspaces from the whole catalog |
| `limit` | 1 to 200, default 50. A larger one is rejected, not clamped, as `history`'s `limit` is |
| `cursor` | Opaque. It encodes the last returned workspace's `(latestUpdatedAt, cwd)`, a digest of the request's `cwds`, and a digest of the ordering it was taken under: every listed workspace's `(latestUpdatedAt, cwd)` in order. It pages by keyset, and a client echoes it back unchanged. `cwds` enters the digest as its canonical set. It is not a workspace path and not a Session id |
| Order | `latestUpdatedAt` descending, then `cwd` ascending |
| Counted Sessions | The origins `client`, `unknown`, `acp` and `automation`, and no other: `internal` Sessions belong to another Session and are not counted. A Session this daemon closed is not counted either, because the default catalog read omits it (§3.3); this method has no `includeClosed`, and a client that needs closed rows reads `session.catalog {includeClosed: true}`. The row must also be one the catalog can decode: its stored config names a model provider and model id as text, the fields a `SessionSummary` requires. A row whose config is not JSON or lacks either field is skipped by the catalog and not counted here, so it moves no count, time or position |
| `sessionCount` | The counted Sessions whose workspace is exactly `cwd` |
| `nonAcpSessionCount` | Those of them whose origin is not `acp`, so `sessionCount - nonAcpSessionCount` is the ACP count; a client that hides ACP work needs no second read |
| `createdAt` | The earliest `createdAt` among the counted Sessions, the value `session.catalog` reports |
| `latestUpdatedAt` | The newest `updatedAt` among them, the catalog's activity time (§3.2) |
| Reply | `WorkspaceSummary` entries, one per workspace with at least one counted Session, and `nextCursor`, absent on the last page. No Session id, title, preview or other content beyond these fields |

A `cursor` that does not decode, or whose digest does not match the request's `cwds`, is rejected as `invalid_params`
rather than treated as the first page. A continuation also compares the ordering digest: when any listed workspace's
`latestUpdatedAt` changes — new activity, a default-branch switch to an older line, a close, a delete or a host
leaving — a workspace can fall behind the boundary and be returned twice. The read refuses such a cursor as
`invalid_params` with a message telling the client to restart from the first page, so the earlier page is never
repeated. The digest is computed from the same read as the page, so a concurrent commit cannot slip between the check
and the page. Ties alone do not change it and continue in ascending path order. A cursor taken under a set of
workspaces continues under the same set in any order, and under no other set or single workspace; a cursor taken under
a single workspace is accepted under that workspace written as a one-element list.

The read never loads or restores a Session, as the catalog read does not (§3.4): it groups the projection's rows and
the stored creation and origin records. A read with `cwds` is bounded by those workspaces: `session_catalog_by_workspace`
indexes `(cwd, updated_at_ms DESC, session_id)`, so it visits the counted Sessions of the requested workspaces and no
other ([native storage format](native-storage-format.md#2245-v56工作区聚合索引)). A read without `cwds` walks the projection
once to group it, then pages the sorted workspace list. Either way the reply carries one row per workspace, not one per
Session, so a project list's cost no longer grows with the number of Sessions it groups.

**Project scope (#1956).** A project list groups the Sessions of one source workspace, worktrees included. That
identity is `sourceCwd`, the managed worktree's canonical source workspace, which
[#1956](https://github.com/arcships/dim/issues/1956) adds to the catalog row; this method does not derive it a second
time. When #1956 is available this method gains `projectCwd?: string`: it selects Sessions whose project is exactly
that workspace — a Session's project is its `sourceCwd` when it has one and its own `cwd` otherwise — and each item
reports the `projectCwd` it was grouped under. It is an exact workspace path, not a prefix: a worktree's own
workspace does not match its project, and no path matches by prefix. Until then the method has no project dimension
and lists workspaces by `cwd` alone.

## 4. Events and state

This part writes no event and owns no state. The projection is derived state: every column follows from events the
Timeline already holds, and the upgrade rebuilds it once for the whole store from them
([native storage format](native-storage-format.md#556-v23-格式决定)). The creation class and the parent are not taken
from the projection: they are creation input, recorded on the stored Session record and read from the row this query
already joins ([Session classification §4](session-classification.md#4-events-and-state)). The workspace aggregate
(§3.7) only groups the same rows; its new index is derived state and holds no fact of its own. Nothing here enters the
Timeline: the catalog is display data for a picker, which
[design rules §4 rule 9](../../architecture/rust-agent/principles.md) keeps out of it.

## 5. Dependencies

| Dependency | What this part requires |
| --- | --- |
| SessionStore catalog projection | One row per Session with the last activity time, the preview and the workspace, written by the creation transaction with the creation time and no preview, kept by the transaction of every later batch on the default branch that carries activity, and by the transaction that records a `branch/default` (§3.2), and absent for a Session that does not exist: the row is 1:1 with `agent_sessions` from creation, so a new Session lists as `session.summaries` lists it today |
| Stored Session record (`agent_sessions`) | The creation origin and the leader link of every listed Session, read from the row the query joins, and the filter of §3.5 ([Session classification](session-classification.md#31-the-origin)) |
| [Title metadata](session-title-metadata.md) | The stored title of a Session, joined for display and for `query`, never read from a Session |
| `hello.features` (App Server) | The method list a client discovers the catalog through: the catalog is listed under the conditions that list `session.summaries`, plus the native-store condition `session.fork` also requires |
| Agents' catalog read | The agent filtering, and the protocol-version bound: a Session is listed when its recorded version does not exceed the connection's, as `session.summaries` applies it |
| Agents' index and the connection hub | The live `running` and `attachedClients` of the listed Sessions, read from the process's state without a lease, as `session.summaries` reads them; the process-local closed set the aggregate leaves out of its counts (§3.7) |
| [Managed worktrees](../worktree-management.md#41-来源工作区sourcecwd) | The managed worktree root, and each listed Session's recorded creation source (`session_worktrees.source_cwd`, set by the creation transaction). Read after the page, for the page's Session ids, through the partial index over rows that recorded a source; cancellation is honored, and absent where the process has no managed root or the read fails. |
| SessionStore workspace index | `session_catalog_by_workspace` over `(cwd, updated_at_ms DESC, session_id)`, written and maintained with the projection's table ([native storage format](native-storage-format.md#2245-v56工作区聚合索引)); it bounds a requested-workspace aggregate to those workspaces |
| [Approval](../../architecture/rust-agent/plugins/Permission.md#approval-data-face) and [Questions](../plugins/Questions.md#2-data-and-state) | Agents reads each live owner's pending summary through the loaded Session to count requests and select the oldest start. |

The page read takes no lease and no other plugin service. After it, Agents reads the recorded `sourceCwd` of the
page's Sessions from the ManagedWorktrees part, and reads each loaded Session's pending approvals and questions
for the attention fields; both reach the row as reply data, not as another catalog query.

## 6. Clients

The picker behind `/resume` is the first consumer, and this page states what it requires of a client; the client's
own design owns its interaction.

- **First page.** The catalog requires nothing of the filter a client's first page carries: `cwd` applies before the page boundary, so the first page is full of the rows the chosen scope shows. A client sends the same `cwd` with every page of one scope, and `/resume` opens on the launch workspace's exact path ([CLI commands](../cli-commands.md#the-resume-picker)).
- **Pages.** The picker asks for the next page as the selection nears the end of the loaded rows, and keeps the
  server's order across pages. It sends `withPreview`, because it hides rows without a preview today, so its first
  page is a full page of rows it shows and the trigger near the end always has rows. Every cold launch creates a
  Session that may never get a message, so without the filter the newest rows would often be ones it hides.
- **Search.** Its filter goes to the server as a debounced `query`, instead of narrowing only the rows it holds, and
  the server matches the fields it searches today — the Session id, the workspace, the model id and the preview —
  plus the title and the provider id, under the same Unicode fold, so a match on a page it has not fetched still
  appears.
- **Cancellation.** Closing, refreshing or replacing a search sends `session.catalog.cancel` for the pending read
  when advertised, then drops its local request identity. A command entered afterwards does not wait for the obsolete
  query. An older daemon without cancellation discovery retains its existing behavior.
- **Pinned rows.** A client that lists a known set of Sessions sends them as `sessionIds`, when
  `session.catalog.sessionIds` is advertised, instead of walking the pages and filtering them: one bounded read answers
  the set in the catalog's own order, and the client applies its pin order to the rows it receives. It sends a `limit`
  at least the size of the set, and reads another page only when the reply carries `nextCursor`.
- **Visibility.** The picker asks for conversations: `withInternal` off, and `withAcpSessions` from its persisted
  "Show ACP sessions" preference, off by default. It sends either only when `session.catalog.origins` is advertised,
  labels a row by the origin it reports, and shows the parent of an internal row it lists
  ([Session classification §3.8](session-classification.md#38-client-requirements)). The automation class is a filter
  this picker does not send in this change: a client that lists it sends `withAutomationSessions: true` only when
  `session.catalog.automation` is advertised.
- **Project lists.** A client that draws a workspace or project list asks the owner for its counts and latest activity
  instead of walking the catalog: one `session.workspace.summaries` page covers a batch of declared workspaces, and the
  cursor pages the rest. It reads the method only when advertised and keeps its own archive or pin state, which the
  owner does not know. A daemon without the method is served by paging `session.catalog` for the requested workspaces,
  as such a client does today.
- **Fallback.** A daemon that does not advertise the method is listed through `session.summaries`.
- **Computer picker.** The native `/devices` picker reads one `session.active {}` and one `session.catalog
  {limit: 20 + active count, withPreview: true}` page per open, with no `cwd` and no visibility members. It merges
  the two by `sessionId`, keeps every active Session, drops active ids from the catalog rows, keeps at most 20
  recent rows, and sorts timed rows by `updatedAt` descending (Session id ascending); active rows without
  `updatedAt` follow the timed rows. The picker requires `session.catalog` and has no `session.summaries` fallback;
  a catalog read failure keeps the active rows and reports the error as a note. Listing attaches nothing; selecting
  a row uses the ordinary attach path. `session.active.running` stays in the reply for the active contract, but
  this picker does not render it.

```text
/resume -> [saved Sessions | search...]
             Esc       -> cancel read -> composer
             Ctrl+R    -> cancel read -> refreshed first page
             new query -> cancel read -> matching first page
```

Which Sessions a client lists first is its own decision: `cwd` exists in this contract for it and applies before the
page boundary. The CLI's `/resume` owns its scopes and the key that cycles them
([CLI commands](../cli-commands.md#the-resume-picker)); a client that lists every workspace keeps sending no `cwd`.
[Clients](../clients.md#32-session-management) records what each client covers.

## 7. Decisions

| # | Decision | Rejected alternative | Why |
| --- | --- | --- | --- |
| C1 | The cursor is opaque and pages by keyset on `(updatedAt, sessionId)` | Offset paging with `offset` or `skip` | An insert shifts every later row, so an offset page repeats or skips Sessions the client already showed |
| C2 | A new built-in, `session.catalog` | Adding `limit` and `cursor` to `session.summaries` in place | Its reply is an array; changing it breaks every protocol v3 client of that method, and an array has no page boundary to keep |
| C3 | The preview and the activity time are read from the projection, the activity time as the newest event on the default branch that is the Session's own activity (§3.2) | Computing them per request from history | That is the cost this design removes: it reads every Session's history, and an imported Session's last event is a complete compaction replacement |
| C4 | `query` and `cwd` are applied in the catalog query | Filtering the rows the client already loaded | It hides matches on pages the client has not fetched |
| C5 | `session.summaries` keeps its contract and reads the same projection | Leaving it on the history read; removing it | It is how a client lists without the new method, and once the projection answers both, keeping its contract costs nothing |
| C6 | Neither method takes a Session lease | One lease per listed Session | A lease restores and pins every listed Session; the projection, and the process's live state for `running` and `attachedClients`, answer without one |
| C7 | The preview is today's rule over its batch-complete window, applied identically by a live batch and by the backfill | An unbounded live rule, writing the preview with the batch that carries the first user input; a strict cutoff after sequence 256 | It changes what `session.summaries` lists for a Session whose first user message follows the window, or whose first user input is just past sequence 256 in the batch that holds 256, and leaves backfilled and live rows different. Dropping or narrowing the window is a separate, visible change |
| C8 | `withPreview` drops preview-less rows in the catalog query, over the projection's partial index | A client that fetches pages until it holds enough rows it shows | A cold launch creates a Session that may never get a message, so the newest rows are often preview-less and that loop reads an unbounded run of them; the partial index keeps the server read bounded |
| C9 | `query` folds both sides with Unicode `str::to_lowercase` at query time, as the picker does | ASCII-only matching through SQLite's `LIKE`, which folds ASCII alone | It would silently miss accented and non-Latin case pairs the picker finds today |
| C10 | The default page lists `client` and `unknown` origins; `internal` and `acp` are opt-in through the two filters | Filtering every non-`client` origin out by default | An imported or otherwise unmapped Session must not disappear from the only list a user has; the crowding this issue fixes comes from the two classes whose records exist |
| C11 | `sessionIds` is one more condition of the catalog query, bounded at 200 entries and looked up by the catalog's primary key | A read per Session id, or a client index built from the pages it fetched | A known set would cost one owner read per id, and an index over pages the client already holds reads rows the set never names and still misses a pin on a page it never fetched; the filter answers the set in one read, in the catalog's own order, and the primary-key lookup keeps that read's cost on the set rather than the catalog |
| C12 | Workspace counts are one grouped read of the same projection, served by a new `(cwd, updated_at_ms DESC, session_id)` index; no workspace table | A workspace summary table kept by every catalog write, or a client that walks the catalog per requested workspace | The counts derive from the rows the catalog already maintains; a second table would need the same write transactions and could disagree with them, and a client walk costs every Session's row per refresh in every window. The index bounds a requested set's read to those workspaces |
| C13 | The counts include `client`, `unknown`, `acp` and `automation`, and exclude `internal` and Sessions this daemon closed | One user-only count, a separate count per origin class, or an `includeClosed` flag | A project list shows the Sessions a resume list shows plus the ACP and automation work that appears in it today, while an `internal` Session belongs to another Session's work. The ACP split is one subtraction, so a client that hides ACP work needs no second read; closed Sessions are not attachable in this process, and a client that must see them reads the catalog with `includeClosed` |

## 8. Changes to other documents

- [Session classification](session-classification.md): the origin and parent fields, the creation entries that write
  them, the v30 storage column and what a client does with them; this page keeps the query they select and their place
  before the page boundary.
- [Native storage format](native-storage-format.md#557-v30-格式决定): the `agent_sessions.origin` column and its upgrade
  step, beside the catalog table, its two indexes, the same-transaction write from creation on, delete and fork
  maintenance, and the upgrade's backfill and its one-time cost.
- [Native storage format](native-storage-format.md#2245-v56工作区聚合索引): the `(cwd, updated_at_ms DESC, session_id)`
  index the workspace aggregate reads, and the v56 step that adds it to an existing store.
- [Session deletion and fork](session-deletion-and-fork.md#32-sequence): its delete and fork row lists name
  `session_catalog` beside the other rows they remove and write.
- [Documentation index](../../INDEX.md) lists this page.
- [Clients](../clients.md#32-session-management) §5 names `session.catalog` where the live Session list row names
  `session.summaries`, and the CLI documents `/resume`'s paging, server search and cancellation. Both describe
  behaviour that exists only once the client ships them, so the client's implementation makes those two edits.

## 9. Rule check

| Rule | Answer |
| --- | --- |
| §4 rule 1 (a command changes another owner's state) | Nothing is written. The catalog reads rows SessionStore owns, through Agents |
| §4 rule 2 (handover) | None: a read hands nothing to another module |
| §4 rule 3 (before callbacks) | None |
| §4 rule 4 (no business meaning in core) | No core change; the projection is SessionStore's business row |
| §4 rule 5 (batch) | The row is written in SessionStore's existing batch transaction; the catalog adds no batch and no event |
| §4 rule 6 (model context) | Unchanged: no event, so no context path |
| §4 rule 7 (public events and services) | Agents answers from SessionStore's stored rows, as `session.summaries` does; Rpc reaches neither the store nor another plugin's state directly |
| §4 rule 8 (infrastructure unchanged) | The Timeline, Dispatcher, event envelope and format, assembly and the Session facade are unchanged. The store gains a derived table and its indexes, and no event, by the storage page's own format decisions |
| §4 rule 9 (only facts later decisions use enter the Timeline) | The catalog is picker display data, so it stays out of the Timeline; no event is added |
| ADR 002 D2 (no wiring module) | No new plugin: Rpc's built-in and Agents' existing directory answer it |
| ADR 002 D5 (language-neutral contracts) | §3 is the contract as data; the Rust spelling is the implementation's |

## 10. Acceptance (flow tests)

- A first page of 50 by default, an explicit `limit` within 1 to 200, and a last page without `nextCursor`.
- Paging by the returned cursor returns every remaining Session exactly once in the stated order, including when a
  Session is updated between two pages.
- `query` finds a Session by each of its six fields — the title, the preview, the Session id, the workspace, the
  model id and the provider id — without regard to case, including a case pair outside ASCII, and finds a Session
  that is only on a later page; `cwd` matches the workspace exactly; `withPreview` leaves out a Session with no
  preview; all apply before the page boundary.
- A `%` or `_` in `query` matches only that character.
- A page with `withPreview` returns `limit` rows even when many preview-less Sessions precede them in the order.
- A cursor returned for one combination of `query`, `cwd`, `withPreview`, `withInternal`, `withAcpSessions`,
  `withAutomationSessions` and `includeClosed` is rejected as `invalid_params` when replayed with another.
- A page with a two-workspace `cwd` lists both workspaces' Sessions in the stated order, and paging with a small
  `limit` crosses from one workspace into the other.
- A cursor taken under a `cwd` set is accepted under the same set in another order, and refused under any other set or
  single workspace; a cursor taken under a single workspace is accepted under that workspace written as a one-element
  list.
- A read that names `sessionIds` in an order other than the catalog's replies the rows it finds in catalog order, leaves
  out an id the store does not hold, and answers a row that lies past the first page of the catalog.
- A requested id another filter hides stays hidden: an `internal` id is absent from a `sessionIds` read without
  `withInternal` and listed with it, and a requested id this daemon closed is absent without `includeClosed` and
  listed with `closed: true` under it.
- A read of 200 entries is accepted, and one of 201 entries — 201 copies of one id included — an empty array or an
  element that is not a string is refused `invalid_params` rather than clamped; a repeated id within the bound is one
  filter entry.
- A named read costs the set and the page, not the catalog: at 100,000 stored Sessions a one-id miss, a hit on the
  oldest row and a cursor continuation take the same statement steps as at 100 rows, and the plan seeks
  `session_catalog` by its primary key instead of scanning the activity index.
- A cursor taken under a set of Session ids is accepted under the same set written in another order, and refused under
  another set; a daemon with a native store advertises `session.catalog.sessionIds` beside `session.catalog`.
- An empty `cwd` array, and an array with an element that is not a string, are refused `invalid_params`.
- A daemon with a native store advertises `session.catalog.workspaces`, `session.catalog.includeClosed` and
  `session.catalog.automation` beside `session.catalog`.
- `includeClosed` lists a Session this daemon closed with `closed: true`, and the default read leaves it out; a read
  after a restart on the same store lists it again with no closed mark.
- A page holds rows of the classes it asked for: with 60 internal Sessions newer than 50 conversations, a 50-row page
  with `withInternal` off holds 50 conversations, and paging returns the rest exactly once; `withAcpSessions` behaves
  the same for ACP rows, and `unknown` rows are always listed. `withAutomationSessions` selects its own class alone:
  it lists no `internal` row, and `withInternal` lists no `automation` row.
- `session.summaries` still lists every stored Session, internal and ACP ones included, with the two fields every v3
  item carries.
- A Session created and never written to is listed from its creation with `updatedAt` equal to its creation time and
  no preview, as `session.summaries` lists it today.
- The preview keeps its batch-complete window and its finality: a user input just past sequence 256 in the batch that
  holds 256 lists as the preview, both live and after a backfill; a Session whose first user message is in a batch
  that starts after sequence 256 lists with no preview; and one whose first user message is image-only lists with no
  preview that a later message fills.
- A daemon with no native store does not list `session.catalog`, and its `session.summaries` answers from the loaded
  Sessions as today.
- A Session whose `main` ends in a full `context/compaction` is listed with its stored preview without decoding that
  event.
- A Session created in a managed worktree lists with `sourceCwd` equal to the canonical source workspace, and
  `session.summaries` and `worktree.list` report the same value; a worktree of a repository subdirectory reports that
  subdirectory, one launched through a symlinked path reports its real path, and one created from a repository whose
  Git directory is a separate `.git` directory reports the real source, not the Git directory's parent. A Session
  with no managed worktree association has no `sourceCwd`, and an unavailable managed root leaves ordinary rows
  listed rather than failing the read.
- A listing taken while the Session is idle unloaded replies the same stored fields as while it is loaded, reads it
  as not running, and starts no model, tool or MCP server.
- `session.summaries` keeps its reply shape for protocol v3; its contents widen to the Sessions of every recorded version at or below the connection's.
- A workspace page of 50 by default, an explicit `limit` within 1 to 200, and a last page without `nextCursor`;
  paging by the cursor returns every remaining workspace exactly once in `latestUpdatedAt`-then-`cwd` order.
- A workspace holding one Session of each origin reports `sessionCount` for `client`, `unknown`, `acp` and
  `automation` and excludes `internal`, and `nonAcpSessionCount` is that count minus the ACP Sessions; `createdAt` is
  the earliest creation and `latestUpdatedAt` the newest activity time the catalog reports for the same workspace.
- A Session this daemon closed leaves the counts and does not move `latestUpdatedAt`, as it leaves the default catalog
  page; after a restart it is counted again. A workspace listed on a page whose newest Session closes before the next
  page is not listed again: the cursor is refused with a message telling the client to restart from the first page,
  including when another workspace's rising activity would cancel the close's effect on any count.
- Four workspaces with one activity time page in ascending path order and the cursor continues to the fourth, without
  a restart.
- A workspace whose latest activity changes between pages — new activity or a default-branch switch to an older line —
  invalidates the cursor, which is refused with a message telling the client to restart from the first page.
- A stored Session whose config lacks the model provider or model id the catalog decodes is absent from the catalog
  and does not change a count, `createdAt`, `latestUpdatedAt` or the workspace order, including a workspace that only
  holds such rows.
- `cwds` selects exactly the named workspaces; an empty array and an element that is not a string are refused
  `invalid_params`; a cursor taken under one canonical set is refused under another, and accepted under the same set in
  any order and under a single workspace written as a one-element list.
- A workspace summary agrees with the `session.catalog` rows of the same workspace: the counted rows, the earliest
  `createdAt` and the newest `updatedAt` are the same facts.
- The query for a requested `cwds` set reads through `session_catalog_by_workspace` and does not scan the whole
  catalog.
- A daemon without a native store does not advertise `session.workspace.summaries`.
