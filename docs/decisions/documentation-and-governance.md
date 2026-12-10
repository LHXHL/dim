# Documentation and Governance Decisions

Status: **Accepted** (confirmed by repository maintainer `@eric8810` in [#2670](https://github.com/arcships/dim/issues/2670) and [#2673](https://github.com/arcships/dim/issues/2673), 2026-12-08). See [decisions index and ledger](README.md).

## 028. Code Is the Primary Context; Orthogonal Documentation and Living Decisions

- **Status:** Accepted (`@eric8810`, 2026-12-08, `#2670` / `#2673`).
- **Supersedes:**
  - **ADR 006 D1 (documentation-layer authority over code) and D9** (design-document "Rule check" sections and preserving the legacy PR template ADR/design-rule paperwork);
  - **ADR 008** (immutable `docs/adr/` snapshot directory, `adr-check.mjs` freeze gate, `adr-erratum` workflow, `docs/design/` and `docs/architecture/` shadow trees, and `docs/zh/` translation mirrors);
  - **ADR 026** form-only documentation/comment-link/plugin-doc checkers (`xtask` `plugin_docs`, `xtask-check` `comment_links`, `scripts/adr-check.mjs`).
- **Question:** Maintaining shadow architecture descriptions, per-plugin generated pages, design-doc Rule checks, immutable ADR files, and Chinese mirror copies under `docs/` duplicated structures already defined by Rust types, tests, and live assembly—drifting out of date and consuming CI and agent context on prose checks rather than real contracts. How should code and documentation divide authority, and how should high-level decisions stay governed without immutable snapshot files?
- **Decision:**
  1. **Orthogonal code/documentation partition:** Code (source, types, tests, and on-demand `xtask graph`) is the sole primary context for module structure, wire protocols, schemas, SQL storage formats and migrations, CLI flags/menus, assembly graphs, and local invariants. `docs/` holds only what code cannot express, written once in a single language (English or Chinese; no `docs/zh/` mirrors), organized into three buckets:
     - `docs/rules/`: stable engineering, build/verification, release, and issue-maintenance rules;
     - `docs/decisions/`: active high-level architectural and product trade-off decisions and their lifecycle ledger;
     - `docs/requirements/`: non-code product requirements, user interaction contracts, and security/trust boundaries.
  2. **Decoupled verification and comments:** Automated checkers (`xtask-check`, `xtask check`, CI routing) verify code, dependencies, and runtime contracts only. Documentation edits (`docs/**`, top-level `*.md`) select no Rust/Node/Web build group. Code comments carry only `// SAFETY:` preconditions, lint attributes, and required license/generated headers—never doc paths, ADR numbers, or restating narration.
  3. **Lightweight PR governance:** `.github/pull_request_template.md` verifies active scope/ownership, Timeline/Dispatcher, public data-face, ablation/comment, and verification invariants directly instead of ADR-freeze or design-doc Rule-check checklists.
  4. **Living decision lifecycle (replaces ADR 008 immutable files):**
     - Decisions live by topic in `docs/decisions/` and are indexed in [docs/decisions/README.md](README.md).
     - Every decision has an explicit status (`Proposed`, `Accepted`, or `Superseded`), an accepting maintainer/owner, and an explicit relationship to prior decisions.
     - Only a repository maintainer or authorized product-direction owner may promote a decision from `Proposed` to `Accepted`, revise an `Accepted` decision, or mark one `Superseded`.
     - Changing or superseding an `Accepted` decision is never silent: update the active topic document in place, add a dated entry (with issue/PR reference, accepter, and what changed or was superseded) to the ledger and revision log in [docs/decisions/README.md](README.md), and rely on Git history rather than retaining dead immutable files.
  5. **One-time consolidation and acceptance of ADRs 001–027:** The active non-superseded architectural and product decisions from ADRs 001–027—including the formerly `Proposed` proposals (001 refinements, 002, 003, 005, 009–015, 019–022, 024–027)—are consolidated into `docs/decisions/` and `docs/rules/` and explicitly promoted to **Accepted** by maintainer `@eric8810` (`#2670` / `#2673`, 2026-12-08), while clauses superseded by later ADRs or by Decision 028 are recorded as `Superseded` in the [decision ledger](README.md).
- **Rejected alternatives:**
  - Retaining immutable `docs/adr/` files and `adr-check.mjs` alongside `docs/decisions/` (creates two competing decision authorities).
  - Keeping per-crate shadow architecture docs, generated plugin pages, or `docs/zh/` translation mirrors (duplicates code and drifts).
  - Dropping decision status and supersession tracking completely (makes accepted decisions indistinguishable from unapproved proposals and allows silent rewrites).
