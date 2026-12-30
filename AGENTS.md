# AGENTS.md

Dim is a Rust coding agent, its App Server, and the native `dimcode` CLI. See [README](README.md) for product overview and setup.

## Code and documentation boundary

Code and documentation form an orthogonal partition with zero redundancy ([Decision 028](docs/decisions/documentation-and-governance.md)):

- **Code is the sole primary context** for structure, protocols, schemas, SQL formats and migrations, CLI flags and menus, assembly graphs, control flow, and local invariants. Read source, types, tests, and on-demand `xtask graph` output rather than prose summaries.
- **Documentation (`docs/`) holds only what code cannot express**, stated once in a single language (English or Chinese, no translation mirrors):
  - `docs/rules/`: stable maintenance, ecosystem, verification, release, and architecture-invariant rules;
  - `docs/decisions/`: active high-level architectural and product trade-offs and their lifecycle ledger ([docs/decisions/README.md](docs/decisions/README.md) — never silently rewrite an accepted decision; record revisions and supersessions with owner confirmation);
  - `docs/requirements/`: non-code product requirements, user interaction contracts, and security/trust boundaries.
- Never couple `docs/` to internal Rust type/function names, source paths, SQL DDL, JSON Schema copies, or language-binding appendices.

## Comments

- Code must be self-explanatory through types, naming, and module structure.
- Do not write narrating or restating comments (`///`, `//!`, or `//`), section dividers, test-narration comments, or links/references to `docs/` or `ADR` numbers.
- Convert functionally coupled comments into code:
  - physical units (timeouts, budgets, byte limits) -> `Duration`, newtypes, or explicit unit-suffixed names;
  - valid state combinations -> explicit `enum` types;
  - unclear identifiers -> precise domain names;
  - internal preconditions and invariants -> type boundaries, `debug_assert!`, or clear test assertion messages.
- The only allowed comments are concise `// SAFETY:` preconditions on `unsafe` blocks, compiler/Clippy lint attributes (such as `#[allow(..., reason = "...")]`), and required license or generated-file headers.

## Working conventions

- Write code, comments, and commit messages in English.
- Illustrate terminal UI and interaction changes with ASCII diagrams.
- **Ablation review:** after each design or implementation, check whether every change is necessary and prefer removing unnecessary abstractions, wrappers, intermediate state, and extra branches. Confirm simplifications still satisfy requirements and contracts; state the purpose of required structure instead of inventing experiments.
- **Proportional effort:** handle ordinary changes directly and delegate only independent, complex work.
- **Isolated home:** development and tests always use an isolated `--home` or `DIMCODE_HOME`; never touch `~/.dimcode`. When a check needs a clean user `HOME`, build first in the real environment (`cargo build --locked -p dimcode`), run `target/debug/dimcode` under the temporary `HOME`, and delete it afterwards. Never run `cargo` under a temporary `HOME`. In a bounded sandbox, `$TMPDIR` (`%TEMP%` on Windows) is private to the Session—shared across commands, background processes, and persistent shells in the same Session, isolated from other Sessions, and removed on Session close or daemon shutdown (in Model A on Linux, `/tmp` remains private to each command or persistent shell and removed when it ends; on macOS `/tmp` is host-shared; strict workspace-rooted sandboxes do not open `/tmp`). Keep a persistent workspace-local `HOME` (for example `.dev/home`) for toolchain caches and config across Sessions, and a workspace-local `TMPDIR` (for example `.dev/tmp`) if temporary files must survive across Sessions or daemon restarts.
- **Public repository boundary:** build-time secrets (OAuth client IDs, remote credentials) stay out of the repository. See [build and verification rules](docs/rules/build-and-verification.md).
- **Issues and PRs:** every PR links a primary issue (`Fixes #N` or `Refs #N`; routine fixes also need a lightweight issue for `issue-gate`). Search existing issues/PRs before starting, assign the issue to yourself before opening a PR, keep incomplete work as a draft PR, and never expand scope mid-review. When fixing review findings or recurring defects, classify the root layer first (design, structure, or local bug) and escalate instead of stacking flags, locks, or workaround branches. See [issue maintenance rules](docs/rules/issue-maintenance.md) and [REVIEW.md](REVIEW.md).
- **Plugin ecosystem:** evaluate external plugins from the creator's goal and Dim's native layering, keep ecosystem compatibility from driving kernel changes, separate UI intents (settings, host patches, themes/skins, new functional surfaces), and follow the surface-stability, disclosure, Fork/PR-back/Claim/Adoption, and three-stage retirement rules in [plugin ecosystem rules](docs/rules/plugin-ecosystem.md).
- For third-party patch handoffs, follow the [maintainer integration steps](CONTRIBUTING.md#integrate-a-third-party-patch).
- Review correctness, security, compatibility, and unnecessary abstraction before committing. Never commit secrets or scratch files.

## Data and interface contracts

- Each internal data kind has one type definition. Producers guarantee the contract; consumers use it directly without re-validating, converting, or masking with field aliases, defaults, or wrappers.
- Parse, validate, and convert external data once at the system boundary (user input, network responses, persisted files).
- Outgoing protocol messages use typed structs, not `json!` literals.
- Error enums distinguish failures by kind rather than carrying message-only catch-all variants.
- `ToolResult.content` is the only text the model can read; handles, cursors, and state the model needs later must go into `content`. `structuredContent` is only for persistence, UI, and internal logic.
- Incompatible persistence changes require an explicit format decision; never reuse a version for incompatible committed formats. Validate only against disposable databases, never a user's store.

## Architecture invariants

Full rules live in [docs/rules/architecture.md](docs/rules/architecture.md). Every change preserves these invariants:

1. **Scope and ownership:** split features by state owner (`process`, `Session`, or `branch`); declare every dependency. Start input consumption and background work only after publication and stop on closing without waiting for unload.
2. **Timeline and Dispatcher:** behavior with critical effects writes facts to the Timeline and consumes them through the Dispatcher. Event handlers register their own tasks and return without blocking; on cancellation, release resources first, then write terminal state.
3. **Rebuildable state:** business memory state is owned by its part and rebuildable from Timeline facts; I/O resources settle to a terminal state on reload. Recovery snapshots are optional derived state and never replace required facts. Publish events only after atomic batch commit.
4. **Model context boundary:** events reach model context only through adopted inputs and tool results; never add a second context-input path.
5. **Cross-language data faces:** every public service is a pure data face (shared catalog name + host dispatch) whose parameters, replies, and errors are data. Rust bindings share the owner's logic directly with binding/wire parity tests; do not add adapter layers or duplicate logic.
6. **Trust and approval boundary:** dependency declarations do not sandbox trusted in-process plugins. Approval and Permission govern only agent-decided tool calls; configured commands run when enabled (project-scoped entries start disabled until enabled in user configuration).
7. **Compatibility baseline:** frozen event fixtures under `crates/dim-agent-types/tests/fixtures/` must not change as a side effect of other work.

## Testing and verification

- Verify affected user flows and interfaces, reusing relevant tests and valid prior evidence.
- Automated tests protect architectural flows, public interfaces, cross-crate contracts, persistence formats, user flows, and release artifacts. Keep private-helper assertions inside the nearest flow test rather than standalone unit tests (except security, data-loss/migration, protocol compatibility, or release-artifact scenarios that cannot be triggered reliably in a flow test).
- Run native TUI terminal-interaction E2E checks through the local tmux suite (never in CI). Details and verification tiers live in [build and verification rules](docs/rules/build-and-verification.md).

### Verification commands

Run at the workspace root:

| Command | When |
| --- | --- |
| `./dev check` | Daily: formatting and Clippy for CLI and App Server |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Before merging |
| `cargo test --workspace --locked` | Before merging |
| `cargo run --locked -p xtask-check` | Pure static checks (crate/module boundaries, `npm/branch-services.d.ts`, plugin locks, skill versions, i18n keys, Rust branch ID literals, retired names) |
| `npm run lint:branch-id --prefix web` | Check branch ID literals in Web application code |
| `cargo run --locked -p xtask -- check` | After changing capabilities, assembly, or dependencies (`xtask-check` plus live service-face checks) |
| `node --test scripts/*.test.mjs` | After changing development or release scripts |
| `cargo build --locked -p dimcode -p dim-app-server && node scripts/tui-tmux/run.mjs` | Before and after changing terminal UI behavior (local only) |

When retiring a name without a compatibility alias, add its old spelling and replacement to [the retired-name list](xtask/retired-names.json).

The full CI pipeline is defined in `.github/workflows/ci.yml`. Release preparation and publication follow [docs/rules/release.md](docs/rules/release.md) and [.agents/skills/dim-release/SKILL.md](.agents/skills/dim-release/SKILL.md).

### Additional development commands

| Command | Purpose |
| --- | --- |
| `cargo run --locked -p xtask -- types` | Regenerate `npm/branch-services.d.ts` after changing exported services or types |
| `cargo run --locked -p xtask -- graph` | Introspect live runtime assembly, dependency graphs, and service catalog into `target/architecture/` |
| `cargo run --release --locked -p xtask -- measure` | Resource measurement (`--model-config PATH` optional) |
| `cargo run --release --locked -p xtask -- context-replay` | Context memory baseline against a temporary SQLite store |
| `cargo run --release --locked -p xtask -- restore-replay DB SESSION` | Measure restore/prepare/close memory on a disposable copy |
| `cargo run --release --locked -p xtask -- context-breakdown DB SESSION` | Split prepare memory across read/project/messages/request |
