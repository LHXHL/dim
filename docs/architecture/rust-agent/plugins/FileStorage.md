# FileStorage

Owner: [file_storage.rs](../../../../crates/dim-agent-capabilities/src/file_storage.rs),
[service.rs](../../../../crates/dim-agent-capabilities/src/file_storage/service.rs)
and [windows.rs](../../../../crates/dim-agent-capabilities/src/file_storage/windows.rs).

Provides the process-scoped `fsHost` data face: authorized-root file operations,
atomic replacement under one lock, account-marker claims and directory
management. Business owners choose authorization, document formats and
permissions.

## Dependencies

No injected services (`Deps = ()`).

## Events and lifetime

No Timeline events. Each `apply` opens fresh root-directory handles; blocking
operations are tracked by that generation. Close stops admission, drains
accepted operations and claims, releases every root descriptor and every claim
marker. Retained old service handles reject new operations. Clone the plugin to
preserve append-only authorized-root indices across reload; rebuilding from the
original list could reuse indices. Cancellation is checked before commit, not
treated as rollback after installation. Roots reject symlinked traversal; this
is a trusted host storage boundary, not isolation from the host or same-user
processes. Do not automatically retry an uncertain committed mutation. The
native `open` used by each operation receives exactly one already validated path
component, never a multi-part path, so `..` or an intermediate symlink cannot
escape the held parent handle. Native Windows opens leave
`OBJECT_ATTRIBUTES.Attributes` at 0 so the actual directory's case-sensitivity
setting governs lookup; forcing `OBJ_CASE_INSENSITIVE` or folding names would
break case-sensitive directories and their aliases.

## Operations

`fsHost` is the only public face. Every operation takes an absolute path inside
an authorized root; `add_root` and `root_path` are host values, not permissions.
The Rust binding is the same `FileStorage` methods, called directly.

| Operation | Request | Reply |
| --- | --- | --- |
| `add_root` | `{path}` | `{root}` |
| `root_path` | `{root}` | `{path}` |
| `stat` | `{path}` | `{kind, size}` |
| `read` | `{path, offset?, length?}` | `{data?, size, eof}` |
| `write` | `{path, permissions?}` and a `source` callback | `{size}` |
| `import` | `{path, source, maxBytes, permissions?}` | `{size}` |
| `update` | `{path, claimId?}` and a `change` callback | `{applied}` |
| `create_directory` | `{path}` | — |
| `list` | `{path}` | `{entries}` |
| `remove` | `{path}` or `{parent, name}` | — |
| `claim` | `{path}` | `{claimId}` |
| `release` | `{claimId}` | — |

`stat` answers `file` with its size, `directory`, `other` (a link, reparse point
or special file, never followed) or `missing`. `list` answers each entry's
`name` and `kind`, sorted by name, without this module's lock, temporary and
marker resources. A Unicode name is a string; other names keep their original
Unix bytes or Windows UTF-16 code units. A listed name is passed unchanged to
`remove({parent, name})`, which accepts one component below the listed
directory.

`read` is stateless: a whole document when neither `offset` nor `length` is
given, limited to 8 MiB; otherwise one page, where `length` is at most 64 KiB
and the reply carries the file's `size` and whether the page reaches its end.
`offset == size` is an empty last page, `offset > size` is `invalid`, and an
absent file answers `data: null`. There is no read id or handle; a caller that
pages supplies the offset itself.

`write` pulls `source` after the key is held, one chunk at a time, each at most
8 MiB, and replaces the target atomically. A source failure or cancellation
removes the temporary file and leaves the target as it was. `import` copies a
host regular file, opening it nonblocking and rejecting a symlink on Unix; a
source that is missing, not a regular file or larger than `maxBytes` is
`invalid`.

`update` reads the current content while holding the file's key, passes it to
`change`, and writes the returned bytes atomically. `change` returning `None`
writes nothing: an existing file keeps its content, a missing file stays
missing (`applied: false`). With `claim_id`, the call runs under that claim,
takes no second lock and verifies the marker's nonce.

`claim` creates the published `auth.json.lock` marker beside `auth.json` and
answers a claim id bound to the calling row. `release` removes only the marker
carrying this claim's nonce. `write`, `import` and `remove` take the marker in
their own call and wait for any holder, including the same row; a row holding a
claim writes only through `update(claimId)` and must release before other
operations. Row unload waits for admitted claim-carrying updates to settle, then
releases the claim; owner close drains accepted operations before releasing
every claim.

Errors are one `FileError` value with a `code`: `invalid`, `missing_parent`,
`too_large`, `rejected`, `io`, `unsynced`, `cancelled` or `closed`.
`rejected` carries the code the failing callback threw in `reason`. A callback
failure crossing the language bridge keeps that code.

## Authorized roots

A root is its index and its path. Both are append-only: an index always names
the same path. Registering an already registered path opens the directory the
path names now and keeps the index: the root keeps serving the same directory
when the path still names it, serves the new one when the path names another,
and holds none when the path cannot be opened. Reading the directory's identity
can fail, on a volume that does not report file IDs or while a deletion is
pending; that comparison failing is not a registration failure, and the newly
opened descriptor, whose component-wise walk already rejected links, serves the
path. The root records no directory for that observation, so a later
registration cannot mistake the path for one the root served before the failed
read.

Every observation of one root is serialized with the slot transition it
publishes, so an observation never overtakes or is overtaken by another. A
normal operation uses the descriptor the root last held; it does not check the
path's current identity. A directory another process replaces at the path is
therefore reached when that path is registered again or after a release, not by
every operation on the root.

`release_root(index)` (host binding only, used by the App Server's project
ownership settlement) drops the descriptor and keeps the index and its path. The
next operation opens the directory the path names then, so a release withdraws
no authorization and changes no index. A released root costs no descriptor until
then, and an open that began before a release does not put its descriptor back.

A root's slot is Open or Unavailable, at a generation. The generation advances
when an observation reads an identity for the path that differs from the one the
root serves, and when it reads one after none was recorded. An observation that
opens the path and reads the directory the root served before it restores the
generation; one that opens another directory, or cannot read one, starts a new
one.

The App Server releases a project's root once the last Session loaded from its
cwd settles. `session.close`, `session.delete`, a Collaboration member's close,
an idle unload and `agent.close` each end one Session's ownership; a load
records it before the Session appears in an Agent's Session list, so a Session
still restoring owns the root. A restore that loaded no Session ends the
ownership it registered itself, before its caller can be told either way, so a
caller that stopped waiting leaves none behind. `session.detach` ends no
ownership. An authorization no Session used, from `hooks.catalog` or MCP
management, owns nothing and keeps its descriptor until the next settlement on
the same cwd or the process closes.

## Locks and markers

A writer locks a key file with the target's name in the reserved
`.dim-file-storage-locks` directory beside the target, so the filesystem's own
case and Unicode aliases of one name share one key. An operation waits while
another writer holds the key and ends the wait by cancelling. Releasing a key
keeps it; only directory removal unlinks keys, one at a time while holding each.
A lock counts only if its key is still linked once held. A key linked when
locked stays linked while held, because only its holder unlinks it. A key
unlinked before it was held is stale: the current key is resolved once more, and
a second stale key counts as held. Without that check, a lock racing a failed
removal admitted a second holder:

```text
B: lock(d/x)              remove(d)                    C: lock(d/x)
open key x (inode 1)
                          lock, unlink every key,
                          rmdir the lock directory
                                                       recreate the lock directory,
                                                       create and lock key x (inode 2)
                          rmdir d fails, release keys
lock inode 1              -> before: B and C both hold d/x
                          -> now: inode 1 is unlinked, so B reopens key x,
                             finds inode 2 held and waits
```

Creating a nonexclusive key creates it once and then opens that inode:
concurrent creation can return `ENOENT` on macOS even after the winner
created the key.

A replacement writes its temporary file in
`.dim-file-storage-locks/.dim-file-storage-temps` under its key's name, so only
that key's holder writes or removes it. A leftover from an interrupted
replacement is discarded by the next replacement of that name. `write` and
`import` pull their source one chunk at a time into that temporary file with the
same permissions, rename and durability rules, so a replacement need not be
held whole; a source that fails or is cancelled before the rename removes the
temporary file and leaves the target as it was.

`auth.json` also takes the TypeScript-compatible `auth.json.lock` marker. Marker
creation and reclamation both run under the `auth.json` key, so the marker is
the one external lock. A marker is stale once it is older than 30 seconds and
has no verified owner: its recorded PID must still be running and have started
no later than the marker's recorded creation time. A reused PID, a
permission-denied process probe or a missing PID or creation time does not
establish ownership. The exception is a marker this process failed to release:
it keeps the owner record, whose nonce only that marker carries, and reclaims
the marker at once, so removal and locking need not wait for the process to
exit. The marker is the external TypeScript wire format: PID, milliseconds since
the Unix epoch (`Date.now()` in TypeScript), nonce and a trailing newline, with
no other fields. Writers must use milliseconds, not seconds.

The start-time comparison on macOS, Linux, Android and Windows assumes
wall-clock adjustments do not make the reported process start later than marker
creation; otherwise a live owner's marker can be reclaimed after the grace
period. Other Unix targets retain the marker conservatively while its PID probe
succeeds.

On Windows, releasing a physical lock unlocks its byte range explicitly before
release completes, because `CloseHandle` may defer the implicit unlock; a later
generation would otherwise see a stale held lock.

## Directory creation

`create_directory` makes a path below an authorized root an existing business
directory tree, one component at a time: every missing parent beneath the root
is created with mode `0700` on Unix (`mkdirat`) and the parent's inherited DACL
on Windows (`NtCreateFile` with `FILE_CREATE`). An existing business directory
counts as created, so a retry is safe; a file, link, reparse point or special
file at any existing component fails `invalid` and is left untouched. The call
answers no path; callers that need an absolute work directory join it to
`root_path`.

Aliases are checked before anything is created. The parent's reserved directory
is ensured first, so a name the filesystem equates with it is recognized by
identity. Then the key for `auth.json.lock` is ensured and the key for the name
is opened if it exists; if they are the same file, the name is an alias of the
account marker. Both fail `invalid`. The name's key is never created, so making
a directory leaves no key behind in a parent that may never be removed, such as
SessionStore's Session-files directory.

In both the created and the existing case the parent is synced before the call
returns, so a retry after `unsynced` confirms durability. Windows has no
directory sync, as for replacement. Cancellation is checked before each level,
and levels already created stay.

## Listing and removal

`list` returns the entries of a directory below an authorized root, sorted by
name, each a `file`, `directory` or `other`. FileStorage's lock, temporary and
account-marker resources are omitted, including names the filesystem equates
with them. Native entry names remain `OsString`; the exporting boundary chooses
its UTF-8 policy, and one that returns a path-shaped name joins the resolved
components with `/`, so the name round-trips through its own path resolution: on
Unix a backslash is part of a name, and on Windows it is a separator.

`remove` makes an entry absent. Files, including those beneath a directory, are
removed under the key writers use, waiting for a holder until cancellation ends
the wait with `cancelled`. A link is removed itself. A directory is emptied
depth first through directory handles, without following links or entering a
filesystem mounted at or inside it (a Linux bind mount of the same filesystem is
not detected). An explicit stack replaces recursion, so depth costs no thread
stack. On Unix, removal holds one directory descriptor at a time: it returns to
each parent through `..` and fails if that is no longer the directory it
descended from, or starts again from the target if a concurrent removal deleted
it. Windows holds a handle per level, since it cannot reopen a parent from a
handle without a path.

Before emptying a directory, removal clears the leftovers that would stop
every file in it from being locked: a non-directory in place of the lock
directory or of the temporary directory inside it, and in the lock directory
any link, or any directory other than the temporary one, such as a directory
in place of a key. Keys are regular files and no path reaches inside the lock
directory, so no writer holds these. The one exception is a regular file in
place of the temporary directory, which can be a key, so it goes under its
lock. Trees there are removed without locks, entering directories with
reserved names as well, but never another filesystem. The temporary
directory, however it is spelled, is never taken for such a tree: that is
checked on the handle the removal walks, so a temporary directory created
meanwhile is not either.

Then the directory's other leftovers go first: entries with a reserved name,
or with the identity of the lock directory or the account marker but another
type. Examples are a resource from an earlier version and a marker that is a
directory or a link. They follow the business rules, since on a
case-insensitive volume an alias of a reserved name can be written. Going first
means a stray marker cannot block locking `auth.json` beside it. A file whose
key the filesystem equates with the temporary directory, such as a file named
`.dim-file-storage-temps`, or `.DIM-FILE-STORAGE-TEMPS` on a case-insensitive
volume, cannot be locked, so no writer holds it; it is unlinked without a lock
unless it is the account marker under another name. The directory's FileStorage
resources go last and hold one key at a time, however many names the directory
has used:

```text
remove(d), per directory, before its entries:
  a non-directory in place of .dim-file-storage-locks  -> unlink it
  in .dim-file-storage-locks:
    a file in place of temps                           -> lock it as a key, unlink
    any link                                           -> unlink it
    any directory but temps                            -> remove it as a tree
remove(d), once d's other entries are gone:
  auth.json.lock: holding key auth.json, reclaim it if stale; live -> Locked
  for each key k in .dim-file-storage-locks:
    lock k                                             held -> wait or cancel
    k unlinked by a concurrent removal?                -> skip it
    remove temps/k (a directory as a tree), unlink k, release k
  for each temps/t still left (written under a key taken since,
  or named at random by an earlier version): the same, under key t,
  or without a key if key t would be temps itself
  rmdir temps, rmdir .dim-file-storage-locks, rmdir d
                    an entry or key created meanwhile -> DirectoryNotEmpty
remove(p), once p is absent (also when it already was):
  fsync p's parent                                     fails -> Unsynced
```

A link or special file is unlinked only while it still is one. If a key or
file has replaced it since it was listed, removal fails instead. Windows
checks the type through the handle that deletes the entry; Unix checks it
just before unlinking, which narrows the race without closing it.

Locking and replacement never delete leftovers. A non-directory in place of
the lock or temporary directory, or a directory in place of a key or a
temporary file, makes a write or replacement fail with an I/O error, without
following or writing through it, until the directory is removed.

On Windows the replacement's temporary file is created with the target ACL in
the create call, never under the maintenance directory's inherited ACL and
tightened afterwards. Native replacement does not merge alternate data streams,
so a target with a non-default stream fails explicitly. Its rename uses
`NtSetInformationFile` with the held parent handle and a basename, without
resolving an absolute path again, so a parent or symlink replaced after
validation cannot be followed.

Removal therefore never unlinks a key or temporary file that a holder has
locked. An absent entry counts as removed. Removal is not atomic: an error or
cancellation can leave part of a tree, retrying is safe, and an owner that must
not leak files after a crash reconciles by listing. Once the entry is absent,
removal syncs its parent before it returns, also when the entry was already
absent, so a completed removal survives a crash and a retry after `unsynced`
confirms durability; an owner can order a commit after it, as SessionStore's
Session delete does ([S5c](../../../design/appserver/session-deletion-and-fork.md#4-crash-convergence)).
Windows has no directory sync, as for replacement. Removal is ordered after the
directory's writers; entries or keys created meanwhile make it fail. A
replacement racing the removal of its directory still commits: if removal
deleted the empty temporary directory first, the replacement creates it again.
Roots, the reserved directory and the account marker cannot be listed or
removed.

On Windows, every reparse point is listed as `other` and never entered. Removal
deletes a junction or symbolic link itself, but refuses a volume mount point
(a mount-point reparse point whose target is a `\??\Volume{…}` path) with
`CrossesDevices`, as Unix refuses a directory on another filesystem; Unix lists
such a directory as `directory`. Listing and removal need a volume that reports
file IDs during enumeration, such as NTFS or ReFS. Elsewhere, such as on FAT,
exFAT or some network shares, they fail with an `Unsupported` I/O error rather
than list entries whose aliases of reserved names could not be recognized.

A directory deleted while an operation runs inside it has the same effect on
both platforms. Unix fails an operation in a deleted directory, or on a deleted
entry, with not found. Windows fails it with access denied, as it does a real
denial (`STATUS_DELETE_PENDING` or `STATUS_FILE_DELETED`). FileStorage then
checks whether the handle's directory or entry is pending deletion and, if
so, reports not found. A real denial in a live directory stays an error. A
file deleted while a key resolves its stored name counts as missing, rather
than taking the name NTFS gives deleted files, and a key that fails to lock
once a removal unlinked it is stale on either platform. A writer racing the
removal of its directory therefore resolves its key again or waits, or gets
not found once the directory is gone. A removal racing another removal of the
same tree treats what the other deleted as removed, and starts again from its
target if a directory it returns to was deleted.

## Import

`import(path, source, max_bytes, permissions)` copies a host absolute source
file into the authorized destination under the destination's key. It opens and
pins the source with `O_NONBLOCK | O_NOFOLLOW` on Unix, requires a regular file
within `max_bytes`, and rejects length changes during copying. The source may
lie outside every authorized root: the caller names a host file and the root
constrains only the destination. The destination follows the replacement,
permissions and cancellation contract above, and the operation answers the
copied byte count.

## Tests

[file_storage_flow.rs](../../../../crates/dim-agent-capabilities/tests/file_storage_flow.rs):
the face's contract flow covers whole and paged reads (`size`, `eof`, an absent
file, `too_large`, `offset == size`, `offset > size`), the four `stat` kinds,
`write` chunk pulling and cleanup on a failing or cancelled source, `update`
returning `None` and `Rejected` leaving the file unchanged, `import` of a
missing, non-regular or oversized source, `create_directory` creating the whole
tree beneath a missing parent, `list` omitting reserved resources, and `remove`
waiting for a writer or ending with `cancelled`. The unit tests
`a_generation_follows_the_directory_an_observation_reads`,
`an_observation_a_release_overtook_installs_no_descriptor` and
`lock_keys_stay_exclusive_across_concurrent_directory_removal` in the owner
module cover the slot transitions and the lock, removal and temporary-file
interleavings that the public API cannot produce reliably. The App Server flows
`an_unloaded_session_releases_its_project_root`,
`a_closed_session_releases_its_project_root`,
`a_deleted_session_releases_its_project_root`,
`a_runtime_close_releases_the_project_root_a_load_registers`,
`an_agent_close_releases_its_sessions_project_roots`,
`one_of_two_sessions_in_a_project_keeps_its_root_in_use` and
`a_replaced_project_directory_is_served_after_a_session_is_created`
([idle_unload.rs](../../../../crates/dim-app-server/tests/transport_flow/idle_unload.rs))
check that a Session ending its use of a project releases the descriptor once no
Session uses it, and that a replacement is served once the path is registered
again. The unit test `a_closing_session_does_not_release_the_root_a_restore_owns`
([slots.rs](../../../../crates/dim-app-server/src/agents/tests/slots.rs)) holds a
restore inside its Session part and closes another Session on the same cwd, and
`a_refused_restore_settles_the_ownership_of_its_cancelled_caller` ends the
ownership a restore registered when its caller stopped waiting.

## Managed OAuth

The two managed providers (`managed_oauth.rs`) and DimOAuth use `claim`,
`read`, `update(claimId)` and `release`. A refresh that is already admitted
finishes writing before the row unload releases the claim; cancellation waits
for the write it started to settle. A refresh whose write-back fails with
`io`, `closed`, `rejected` or `claim-lost` reports the failure and releases;
`unsynced` counts as success. When the provider has rotated a refresh token and
the record is unchanged, the next refresh is refused with `rejected` and the
record becomes `rejected` until the user signs in again
([managed_oauth.rs](../../../../crates/dim-app-server/src/managed_oauth.rs)).
