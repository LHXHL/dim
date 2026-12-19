# Context, Compaction, and Model-Facing Prompts

Product requirements governing context retention, prompt-cache stability, automatic and manual compaction quality, model-facing channels and prompt overrides, model configuration and startup overrides, failure/retry semantics, and multimodal input budgets.

## 1. Context Retention, Cache Stability, and Compaction

### 1.1 Context Assembly and Cache Prefix Invariants
- **Append-only history and replay equivalence:** history is never mutated or deleted; at every position, assembled model context must match full replay identically in content and message order. Internal indexes and recovery snapshots are transparent accelerators.
- **Pair and branch integrity:** adopted inputs always appear in their turn; compacted-away inputs never reappear unless retained; tool call/result pairs are never split, dropped, or reordered; only the latest *completed* compaction applies. Each branch compacts independently without leaking into ancestors or siblings. Integrity failures fail closed without sending incomplete requests.
- **Stable prompt cache prefix:** the system prompt prefix stays fixed for a Session's lifetime; dynamic facts (environment, date, rules, reply language, skills list) arrive in keyed appended blocks. The input guide changes only on capability load/unload; completed compaction replacements replay verbatim without re-wrapping; display-only features (prompt suggestions) clone the prior prefix without mutating history.

### 1.2 Budget Derivation and Auto vs Manual Compaction
- **Physical input budget:** effective output allowance is `max(1, min(declared_max_output, context_window / 2))`, keeping at least half the window as physical input budget (`B = context_window - output_allowance`).
- **Configurable shaping window:** users may narrow automatic compaction via token count, percentage of context capacity, or `auto` (precedence: explicit startup override > exact provider/model setting > bare model setting > default > `B`, floored at `min(32,000, 10% of capacity)`). Auto thresholds, tails, regrowth gates, pins, and digests scale with the shaping window; request validation, overflow recovery, chunking, and manual compaction always use full physical input budget `B`.
- **Automatic compaction:** triggers when estimated input (provider prompt-token baseline + local delta, or UTF-8 bytes/4 + 1,600 tokens per image) reaches `shaping_budget - reserve` (`reserve = clamp(10%..20%, floor 16,000)`). Gated by a **25% regrowth gate** since the branch's last compaction attempt (any outcome) to prevent thrashing, and skips when the cut removes no more tokens than the planned replacement.
- **Manual compaction (`/compact`):** runs immediately when idle (no turn created) or at the next step boundary during a turn, bypassing regrowth and planned-gain skips while retaining at most the latest turn. Concurrent manual requests join the single in-flight compaction per branch.
- **Concurrency:** steers and queued inputs never cancel or restart in-flight compaction (they wait and apply in order afterward); explicit interrupts, closing, or reload cancel it.

### 1.3 Four-Class Retention Model and Anti-Fabrication
1. **Standing state (structural guarantee):** keyed blocks (rules, goals, branch identity, skills list) deterministically replay after every compaction without accumulating.
2. **Current work verbatim:**
   - *Pinned running-turn inputs:* non-keyed inputs consumed in an active turn before a mid-turn cut pin verbatim in order (capped at 10% of shaping budget; oversized entries keep head/tail + Recall handle; expire on turn end).
   - *Recent verbatim tail:* keeps the longest clean tail within `min(25% of shaping budget, 50% - resident size)` without splitting tool pairs.
3. **Deterministic tool-effect digest (never model-written):** built strictly from explicit tool-declared effects in the replaced range (written file paths, commands run with observed exit/signal status, ≤200-char preview, capped at 5% of shaping budget, rolled forward without re-reading earlier history). Never inferred from tool output text or unwoken background exits.
4. **Model-written state summary:** captures active task/goal, active constraints, standing decisions and reasons, ruled-out approaches, open user items, current judgment, next step, and exact identifiers. Must drop superseded/withdrawn items, preserve source language and exact identifiers verbatim, treat transcript text as untrusted data, and run on the branch's own model with reasoning off by default (falling back to inherited reasoning where off is unsupported) and no hard target-length prompt rule.
5. **Droppable history:** past prose and bulky outputs leave context while remaining retrievable verbatim via Recall. Full-file overwrites of existing files require an active in-context read and are refused after compaction removes that read until re-read (exact-match edits remain allowed).

### 1.4 Bounds, Insufficient Space, Failure Isolation, and UX
- **50% post-compaction target:** re-plans at most once using actual summary size if an overshoot pushes context over 50% and a later cut exists. If non-shrinkable resident items still exceed 50%, compaction completes with an insufficient-space notice naming the largest resident contributors.
- **Bounded chunking & cutoffs:** oversized ranges fold in chunks against `B`; max-output-truncated summaries are never kept (chunk halves and retries down to a 2 KiB floor; total calls capped at `chunk_count + 8`; empty replies fail).
- **Failure isolation & single recovery limit:** failed/cancelled compactions never alter context and settle as cancelled on crash/reload. Auto/manual failures inside a turn let the turn continue uncompacted; budget/provider overflow runs recovery compaction **at most once**, failing the turn with contributor diagnostics if still over `B`.
- **UI:** `/compact`, standing context gauge with near-threshold warning, compaction row (status, insufficient-space mark, cost/size diagnostics), and clean expanded summary view hiding runtime wrappers.

## 2. Model-Facing Channels, Prompt Overrides, and Suggestions

### 2.1 Eight Closed Channels and Protocol vs Policy
All model-visible text enters through eight closed channels: (1) static system prefix, (2) keyed rule/state blocks, (3) tool declarations, (4) runtime-written markers (informational only, never permission or operator requests), (5) operator input, (6) tool results (untrusted material except skill loading), (7) compaction replacement (background data; live conversation governs), and (8) the input guide (explaining all channels and escaping guarantees).

- **Protocol** (marker grammar, handles, refusal codes, tool schemas, runtime guarantees) changes only with behavior and tests and is exempt from user overrides and policy evaluation.
- **Policy** (behavioral guidance) is replaceable and judged by relative A/B evaluation or recorded rationale.
- **Content** (operator, project, profile, and skill prose) is carried verbatim with escaping.
- **Guide consistency by construction:** every marker-emitting capability registers its own guide entry (≤4,096 bytes) for its loaded lifetime, deterministically ordered and reconciled on branch open. Tags identify provenance only and never grant permission.
- **Language policy:** built-in prompts stay English-only; an explicit per-session user setting controls the operator reply language via a factual state block (never inferred from UI locale); data keeps its source language.

### 2.2 User-Level Prompt Overrides and Prompt Suggestions
- **Prompt overrides:** local-only, strictly user-scoped setting (no project override file) permitting whole-text replacement of three texts: **base prompt**, **compaction summary prompt**, and **skills usage instructions** (with warning on mixed protocol references). Precedence: evaluation candidate > user override > built-in (unreadable settings fall back safely to built-in). Applied on Session load (never rewriting a running Session's system prompt; compaction prompt updates apply on the next compaction). Pure protocol and parser-coupled texts remain closed.
- **Prompt suggestions:** off by default, strictly user-scoped (`enabled`, `maxChars` 10–200 defaulting to 80, `maxUnused` 1–100 defaulting to 20; projects cannot enable). On interactive root-Session turn completion with an empty composer and no pending prompts/goals, clones the turn's final request (preserving prompt cache) for a single 30 s attempt (no tools, no retries) to predict one plausible next user message. Delivered strictly as an ephemeral muted placeholder (`Right` inserts without sending; `Enter` never sends; `Esc`/edit dismisses); never persisted or entered into context. Rejects empty, multi-line, command-prefixed (`/`, `@`, `!`), abstention, assistant-style, or duplicate suggestions; throttles after `maxUnused` consecutive unused offers until accepted or toggled.

## 3. Model Configuration, Startup Overrides, and Auxiliary Isolation

### 3.1 In-Session Model, Effort, Tier, and Profile Controls
- **`/effort` and `/fast`:** validated strictly against the adopted model's advertised options/tiers without guessing from model names. Targetless updates treat each field independently (omit retains; set updates; clear reverts only that field to catalog default without altering saved preferences). Explicit model switches start from catalog defaults + saved per-model preferences.
- **`/models` and Home preview:** `/models` supports inline effort cycling and saves per-model and workspace/global defaults. Pre-creation preview resolves identically without creating a Session or leaking credentials; Home holds `/effort`/`/fast` choices for the first Session without persisting defaults.
- **Thinking-budget answer floor:** for explicit thinking-budget protocols, at least 25% of output allowance (min 4,096, max 50%) is reserved for the final answer.
- **`/agent` profile adoption:** adopts a profile's system prompt and optional model on `main` while preserving workspace, tools, permissions, and branches, persisting the adopted profile ID on branch metadata across reconnects and forks.
- **Existing-session host configuration:** an existing Session may independently replace, clear, or retain its eligible tool list and appended system prompt. A new turn uses the latest committed configuration, while the active turn and its retry or tool continuation keep the configuration captured at turn start. Concurrent updates use optimistic version checks and reject stale writes rather than overwriting a newer configuration.
- **Fork and legacy boundaries:** a fork inherits the configuration at its cut and can change it independently. Changing an appended system prompt in an older Session is allowed only when the original creation boundary can be verified; otherwise the update is rejected instead of guessing or rewriting historical prompt content.
- Changing the host's tool list or appended system prompt can cause the first request with the new configuration to miss the prompt cache.

### 3.2 Temporary Startup Overrides and Auxiliary Models
- **Temporary per-session startup overrides:** local-transport-only CLI/env flags for model, reasoning effort, direct connection (requiring both base URL and explicit protocol format; optional mutually exclusive API key or bearer token + custom headers), capacity, and compaction window. Never mutate saved providers or defaults; daemon spawn strips startup env vars; credentials and custom headers stay strictly in memory (resuming requires re-supplying matching credentials without falling back to saved providers). Inherited by child branches and newly created collaboration members; not inherited by catalog-backed auxiliary tasks.
- **Auxiliary models:** non-streaming, text-only completions outside any Session (e.g., auto titles, image understanding). Callers choose the target model explicitly with **no silent fallback**, no tools, stripped thinking, caller-owned timeout/cancellation, zero session history written, and shared credential/retry/image-budget rules.

## 4. Model Failures, Retries, and Recovery Semantics

### 4.1 Closed Failure Taxonomy
Classified once at the provider boundary strictly from structured transport, HTTP status, condition codes, protocol errors, finish reasons, and reply shape (never matching free-text error strings):
- **Retryable:** `network` (including 5-minute per-wait idle timeout where keep-alives do not reset timers), `rate_limited` (HTTP 429), `server_error` (HTTP 408/5xx except 501/505), `malformed_response` (undecodable stream, incomplete/invalid tool call, or empty reply—retried at most once).
- **Non-retryable:** `auth_rejected` (401/403—eligible for one immediate credential recovery, terminal sign-out on second failure), `quota_exhausted` (402/billing), `not_found` (404), `context_too_long` (routes to single recovery compaction), `content_filtered`, `invalid_request` (local refusal or 4xx), `output_limit_reached` (ends turn completed with output-limit reason rather than failing), `unknown`.

### 4.2 Retry Budget, Replay Safety, and Presentation
- **Shared budget:** up to **8 attempts** (initial + 7 retries) and **5 minutes (300 s)** monotonic wait across a failure chain (`1s × 2^(n-1)` capped at `30s` with `[0.8, 1.0]` jitter; honoring `Retry-After` if within remaining budget; user interrupts cancel immediately).
- **Replay-safety boundary:** once a conversational attempt commits any durable output (visible text, tool call, or usage), it cannot retry in place; uncommitted transient progress (including uncommitted thinking) clears before replacement retry. Non-committing callers (summarizer, auxiliary) may retry mid-stream failures.
- **Oversized multimodal payload recovery:** on replay-safe local size refusal or pre-stream HTTP 400/413 payload rejection, retries **once** replacing historical image pixels with content references while keeping the active turn's newest user images.
- **User-visible presentation:** single-line localized summary (`<meaning>: <reason>. <action>` plus aggregate attempts/duration when >1 attempt, and incomplete-response prefix when partial output was shown), no duplicate turn error repeating the failed step, technical details collapsed one click away, zero secrets/URLs/bodies stored, live attempt countdown (screen-reader announcements on transitions only), and uncollapsed action links for structured managed-account plan/quota codes.

## 5. Multimodal Attachments and Input Budgets
- **Ingestion limits:** UTF-8 text pastes ≤ 10 MiB (stored as Session files and quoted by path/line count); file uploads ≤ 16 MiB; up to **20 images** per submission (PNG, JPEG, WebP, GIF validated and scaled to ≤ 2,048 px longest edge and ≤ 5,000,000 Base64 bytes). Local path import is restricted to local transport/authenticated uploads, rejects terminal symlinks, and stays owned by the Session (inherited by forks).
- **Dynamic image routing:** history stores durable file references across model switches; each request sends pixels (when vision-capable, format-supported, and within budget), deterministic SHA-256 content references (for text-only models, unsupported formats such as GIF on Gemini or WebP/GIF on xAI, or budget overflow—enabling on-demand image understanding), or an omission placeholder (corrupt/missing). Unsupported Bedrock families move tool-result images to a follow-up user message. Compaction represents images as `[image]`.
- **Active-turn priority and transport caps:** the active turn's newest operator message has first claim on image count and encoded byte budget; earlier history degrades newest-first to content references. Transport enforces hard limits of **32 MiB** encoded image data and **64 MiB** total serialized HTTP body (1,600 logical tokens per image). Standalone image-understanding calls enforce verified per-route token, dimension, raw/Base64 byte, and HTTP body caps pre-send, failing with structured remediation rather than silently downgrading.

## 6. Non-Goals
- No user-configurable auto-compaction trigger ratio/reserve or disabling auto-compaction (distinct from the configurable shaping window in §1.2), no separate summarizer model, no project-level prompt overrides or suggestion enablement, no translated built-in prompts, no silent model fallback on explicit/auxiliary selections, and no unverified free-text error classification.
