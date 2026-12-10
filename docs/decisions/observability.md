# Observability

Status: **Accepted** (see [decision ledger](README.md) — consolidates Decisions 005 and 016). High-level decisions governing how Dim exposes run data for evaluation, debugging, and wire-level model latency diagnosis.

## 1. Two Default Layers: Timeline Export and Structured Process Logs

- **Question:** How should Dim provide complete run data for external evaluation and troubleshooting without a parallel per-Session trace archive that duplicates Timeline facts and destabilizes long runs?
- **Decision:**
  - Dim observes runs through **two layers by default**:
    1. **Timeline** for all committed business facts (including synchronous `before` transform traces and event timestamps), accessed externally via a versioned JSONL Timeline export. The export reads read-only through Dim's own store reader (staying aligned with storage format changes and rejecting unsupported versions), includes only the requested Session's Timeline (never provider, credential, or settings tables), and reuses Timeline event serialization with no second business schema.
    2. **Process logs** for runtime behavior (operation timing spans, assembly/close progress, errors) via standard structured logging, dynamically filterable at any time with no per-Session dispatcher.
  - Timeline yields elapsed intervals between named endpoint facts (including dispatch, retries, and approval waits); process log spans time internal operations without adding Timeline facts. Log span names and fields are diagnostic output, not a compatibility contract.
  - Per-Session diagnostics channels, trace archives, session-creation trace flags, and idle-unload trace exceptions are permanently removed.
  - *(Trade-offs: per-Session component lifecycle events and failed-assembly rollbacks are not persisted; Timeline exports contain sensitive prompts, code, and tool outputs and must be reviewed before sharing.)*
- **Rejected alternatives:**
  - Keeping the per-Session diagnostics channel and trace archive (duplicated Timeline facts, required enabling at Session creation and missed unplanned bugs/restores, grew quadratically with unbounded queues, blocked idle unload, required pervasive wiring).
  - Letting external evaluation or viewer tools query SQLite tables directly (couples tools to internal storage formats and risks exposing non-Timeline credentials).
  - Maintaining separate custom export schemas per consumer (evaluation, viewer, debugging).

## 2. Opt-In User-Only Model Request Log

- **Question:** Without a trace archive, how can users diagnose wire-level model latency (separating proxy wait before headers, provider wait before first streamed chunk, and generation time) without polluting durable Timeline history?
- **Decision:**
  - Narrowly amend "no third channel" to "no third channel **by default**" for one strictly diagnostic, opt-in per-call model request log written outside the Timeline.
  - **Strictly diagnostic:** meant only for people and external tools; never read back into history, context, prompts, replay, or evaluation, and no subsystem may depend on its existence.
  - **User authority only:** off by default; only user-local configuration may enable it (never project-scoped configuration), and credentials must be redacted. *(Trade-off: when enabled, the log grows with traffic and stores sensitive prompt/tool payloads, so opt-in user control is the safety boundary.)*
- **Rejected alternatives:**
  - Recording raw wire bytes or per-chunk timing in the Timeline (not business state; inflates the durable store loaded by every reader).
  - Reopening a general diagnostics channel or letting project configuration enable request logging.
