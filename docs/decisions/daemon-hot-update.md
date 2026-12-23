# Daemon Hot Update and Client Handover

Status: **Accepted** (see [decision ledger](README.md) — Decision 029). High-level decision governing zero-manual-intervention daemon updates, drained shutdown, installation lock ownership, replacement daemon handover, and interactive client reconnection.

## Problem

Updating an active installation previously dead-ended whenever any client or Session was open: packaged CLI clients held a lifetime shared lock on the installation directory, bare updates failed instead of draining the daemon, TUI updates required an idle daemon and recovered only the initiating window, and no process started the replacement daemon after replacement.

## Decisions

### 1. Turn Interruption Is Accepted Semantics

Tool side effects are not idempotent, so an in-flight turn cannot be replayed or resumed across a binary replacement with correctness guarantees. When an active turn does not finish within the drain window, the update interrupts it through the existing graceful-stop path: the interruption is recorded as a Timeline fact, unexecuted tool calls receive terminal results, partial output stays visible, and the user continues the conversation after re-attaching. Memory snapshotting or replay mechanisms to hide this boundary are rejected.

### 2. Update Orchestration Stays in the Initiating Client

The daemon never updates itself, never spawns a supervisor, and never gains a second lifecycle mechanism. The client invoked by the user (standalone update command or TUI `/update`) orchestrates the full sequence—stage and verify, drain and stop, commit replacement, start replacement daemon, and resume—inside the existing protected local-transport trust boundary. Updates never force-kill any process.

### 3. Stage Before Drain, Then Drain Before Stop

- **Stage and verify first:** For staged installations, the updater downloads, unpacks, and verifies the replacement candidate while the current daemon remains undisturbed, serializing concurrent updaters separately from the runtime installation lock. If staging or verification fails, the running daemon and Sessions are untouched.
- **The new version owns store compatibility:** The updater never compares the installed store format with the candidate. The new version checks the store when it starts, migrating a supported older store and refusing one it cannot read. A refusal preserves the store but leaves the daemon offline until the user runs a version that can read it.
- **Drained shutdown:** Daemon shutdown supports a feature-gated drained-stop mode. While draining, the daemon rejects new connections, new Sessions, attaches, forks, and mutating inputs while letting active turns and settling actions (approvals, interactive question answers, stop requests) complete naturally up to a bounded deadline (default `30 s`, overridable by user timeout or immediate `--no-wait`). Work still active at the deadline settles through ordinary graceful shutdown. Older daemons without drained-stop fall back to idle-only shutdown.

### 4. Installation Lock Split Protects Replacement, Not Execution

On Unix staged installations, running executables survive directory replacement by inode and packaged CLI clients do not depend on installation-directory files after startup. The installation lock is therefore split:

- the **daemon** keeps a shared lock so store and socket ownership never overlap across versions;
- the **updater** takes the exclusive lock only during installation switch-in;
- ordinary **CLI/TUI clients** drop their lifetime shared lock and no longer block updates.

Windows and in-place (non-staged) installations retain shared installation locking to protect against package-manager corruption.

### 5. Sequential Replacement Daemon Handover

After a successful replacement—or on post-drain commit failure after rollback—the orchestrating client starts the replacement (or restored) daemon itself before exiting, so reconnecting clients immediately find a live server. Handover is strictly sequential (old daemon settled, then new daemon bound) because the store lease and local socket are single-owner. In-place installations perform the same drain, stop, install, and start-daemon sequence and omit only client self-restart. Adopting a running daemon never downgrades a newer compatible daemon.

### 6. Bounded Interactive Client Reconnect

Interactive CLI and TUI clients auto-reconnect on transport disconnect or daemon shutdown instead of dying immediately:

- Reconnect retries with bounded exponential backoff (`250 ms` → `2 s`, `60 s` total budget; `Ctrl+C` exits immediately with `130`), preserving transcript and composer drafts (including across the initiating TUI's `/update` self-restart).
- Uncertain in-flight submissions are never blindly re-sent.
- Reattached clients catch up incrementally from their last consumed Timeline sequence and re-register their UI presence with the live daemon; if the budget expires, the TUI falls back to its disconnected draft-preserved state naming the resume command.
- Non-interactive runs (`exec`, piped stdin, `--prompt`) remain non-reconnecting and exit `1` on transport disconnect.

### 7. Instance-Aware Recovery of Pending Interactions

Recovery after reconnect is partitioned by daemon instance identity:

- **Different daemon instance (restart or update):** Queued unconsumed inputs remain queued, interrupted turns appear closed as cancelled facts with partial output intact, and pending approvals and interactive questions settle cancelled/failed on reload without re-asking; the UI clears stale prompts, retains the composer draft, and shows a concise continuation notice.
- **Same daemon instance (transient disconnect):** Live pending approvals and interactive questions are still active on the daemon and are restored on re-attach so the user can continue answering them.

## Rejected Alternatives

- Zero-loss continuation of in-flight turns via memory snapshotting or replay (violates rebuildable-state invariants and non-idempotent tool semantics).
- Daemon self-update or an external supervisor process (introduces a second lifecycle tree and circular wait risks).
- Force-killing active daemons or sessions during update.
- Dropping the installation lock on Windows or in-place package-managed installs where executable files cannot safely be replaced underneath live readers.
- Re-asking pending approvals or interactive questions across a daemon restart (conflicts with reload settlement guarantees).
- Auto-reconnecting headless `exec` runs (hides transport failures in automation scripts).
