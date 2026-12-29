# Build and Verification Rules

Stable rules for building, isolating local state, protecting secrets, stratifying verification, and governing CI. Concrete scripts, workflow YAML, and test targets live in code.

## 1. Build Environment and Workspace Hygiene

- **Pinned toolchains and locked builds.** Run Cargo commands from the workspace root with `--locked`. Rust version, `rustfmt`, and `clippy` are pinned in `rust-toolchain.toml`; Node is pinned in `.node-version`. Formatting fails on overflow (`cargo fmt --all -- --check --config error_on_line_overflow=true`).
- **Per-worktree build directories.** Each Git worktree owns its own `target/` directory; never copy `target/` across worktrees. CI and baseline builds set `CARGO_INCREMENTAL=0`; local `./dev` keeps incremental builds.
- **Release profile bounds.** Release build profiles follow the channel: `alpha` builds without LTO and with `codegen-units = 16` — build time is the dominant cost of the daily channel and alpha artifacts are not size or RSS acceptance gates; `beta` and `stable` builds use thin LTO with a single codegen unit, keeping cross-crate dead-code elimination for the channels users commit to. fat LTO is retired. Size and RSS baselines are channel-specific: an alpha binary is not a bit-identical preview of the beta or stable build from the same commit, and baselines must not be compared across channels.
- **Decoupled Web, Node, and native sharing.**
  - Building `dim-app-server` and `dimcode` requires neither Node nor npm (the Web frontend is a separate artifact unless built with the optional embedded-web feature).
  - Node is required only for Web builds, script/packaging checks, provider catalog sync, local tmux E2E, and TypeScript plugin tests/runtime (`runtime/package-lock.json` pins runtime dependencies; staging uses `--ignore-scripts`).
  - Source builds that exercise native sharing also build the transport binary and pinned Go sharing helper.
- **Platform baselines.** Every supported platform must record and verify its OS/libc baseline before claiming support: Linux (C compiler, standard Unix tools, user-namespace bubblewrap for confined tests, Docker + digest-pinned manylinux 2.28 for release/image builds), macOS (Xcode Command Line Tools), Windows (MSVC build tools, Windows SDK, Git Bash, PowerShell, system `tar`, NASM on x64, `clang-cl` on ARM64). Cross-compiled binaries check architecture during staging, but runtime acceptance requires native hardware.
- **Opt-in native code layout.** Runs on native hardware only, preserves the channel's release profile and account build flags, trains exclusively against disposable homes and loopback fixtures, regenerates layout order every build without committing profiles or order files, and emits no artifact on failure. Linux x64 releases ship layout-ordered executables; all other targets ship regular Cargo release executables.
- **Provider catalog boundary.** The bundled provider catalog compiles directly into the binary from committed source data. Syncing the catalog is an independent maintenance change and never blocks release preparation; offline checks enforce override parity and forbid defaults colliding with unavailable-for-chat rules.

## 2. Isolated Home and Clean `HOME` Discipline

- **Never touch the product home (`~/.dimcode`).** Development runs, automated tests, code-layout training, and local E2E harnesses must always pass an isolated `--home` or `DIMCODE_HOME`. `./dev` defaults to a short repo-scoped development home so logins and sessions stay isolated from product state.
- **Never run `cargo` under a temporary `HOME`.** When a test or harness requires a clean user `HOME` and `TMPDIR` (shell integration, history, TUI E2E):
  1. Build first under the real environment (`cargo build --locked ...`).
  2. Run the compiled binary under a short temporary `HOME` (respecting Unix socket path limits).
  3. Remove the temporary directory on exit or signal.
  Running `cargo` under a temporary `HOME` moves toolchain and build-cache stores, triggering full workspace rebuilds and leaving gigabytes behind.
- **Sandboxed builds need a persistent workspace-local `HOME` (and `TMPDIR` across Sessions).** In a bounded sandbox, the real host `HOME` is read-only while the workspace, active worktrees, and sandbox temp directories are writable. The sandbox's `$TMPDIR` (`%TEMP%` on Windows) is private to the Session: shared across commands, background processes, and persistent shells in the same Session, isolated from other Sessions, and removed when the Session closes or on daemon shutdown (with stale directories from crashed daemons swept on next startup). In a bounded Model A (non-strict) sandbox on Linux, `/tmp` remains private to each command or persistent shell and deleted when it ends; on macOS, `/tmp` is shared with the host; strict workspace-rooted sandboxes do not open `/tmp` and expose only the Session's private `$TMPDIR` (`%TEMP%` on Windows). Keep a persistent workspace-local `HOME` (for example `.dev/home`) for toolchain caches and config across Sessions, and a workspace-local `TMPDIR` (for example `.dev/tmp`) if temporary files must survive across Sessions or daemon restarts, exported in every fresh shell; where `/tmp` is writable, it does not replace either of them. This is distinct from a temporary `HOME` used only to run compiled tests or binaries, and from the isolated `--home`/`DIMCODE_HOME` passed to Dim runs.

## 3. Public Repository and Build-Time Secret Boundaries

- This repository is public (MIT). OAuth client IDs and deployment secrets **never** enter Git or release manifests; they enter only via build-time environment variables (locally from Git-ignored `.env.dev` or inherited env, with CLI flags > inherited env > `.env.dev`; in CI from repository secrets).
- **Dim account builds:** controlled by `DIM_OAUTH_CLIENT_ID_CN` and `DIM_OAUTH_CLIENT_ID_GLOBAL`. Both set produces an account-enabled build; neither set produces an API-key-only build; setting only one fails the build.
- **Google AI Ultra boundary:** public release and nightly builds set `DIM_RELEASE_BUILD` and omit Google client inputs. Source builds opt in only when both `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SEC` are set (setting only one fails the build).
- **Remote access profiles:** optional build-time `DIM_REMOTE_ACCESS_PROFILES` stays out of Git; LAN and Tailscale sharing work without it.
- **Sandbox policy defaults:** default sensitive-read denylist, environment allowlist, and platform read-only roots live in the committed declarative manifest and compile into the binary. Optional build-time `DIM_SANDBOX_POLICY_FILE` replaces the base manifest and `DIM_SANDBOX_POLICY_OVERLAY` appends deduplicated entries on top of the active base (relative paths resolve against the workspace root; empty values are treated as unset; invalid or non-UTF-8 inputs fail the build closed; hard product-home protections remain enforced in code).
- **Build identity:** release builds (`DIM_RELEASE_BUILD=1`) report exact version `X.Y.Z-alpha.N` and embed a fresh `DIM_BUILD_ID` for artifact identity checks; source builds append a display-only `-source+<sha>` suffix and omit `DIM_BUILD_ID`.

## 4. Verification Tiers (L0–L4) and CI Governance

### Operational States

Every verification asset belongs to one operational state:

1. **Active gate:** runs synchronously on PRs under recorded wall-clock and resource budgets, protecting high-frequency contracts and affected reverse-dependency closures.
2. **Retained:** stays in the repository without gating ordinary PRs; runs when its own files change, on scheduled sweeps, before release, or on demand. Retained Rust tests remain compiled to prevent bitrot; external-toolchain checks stay out of everyday builds.
3. **Dev / exploratory:** temporary probes or local experiments ablated before merge (enduring coverage moves to Active gate; reusable reproducers move to Retained; scaffolding is deleted).

### Verification Tiers

| Tier | Scope | Default State |
| --- | --- | --- |
| **L0 — Formal** | Executable formal specifications (`models/`) verifying abstract protocol, handover, and recovery invariants | Retained (manual / on-demand for model edits and architectural handover reviews; not CI-gated) |
| **L1 — Static** | Formatting, Clippy, pure static structural checks (`xtask-check`), frontend typecheck/lint, `cargo-deny` | Active gate (fail-first; physically isolated from compiling business crates) |
| **L2 — Business flows** | Unit and in-process/loopback flow tests plus live structural checks (`xtask check`) | Active gate on primary Linux runner for affected scope; heavy/soak cases Retained |
| **L3 — Real environment** | OS-native boundary slices, real daemon + plugin runtimes, interactive terminal E2E, external registry checks | Split: narrow OS-native slices Active on platform/client edits; full secondary OS & external registry Retained (`main`/sweep/release); interactive tmux TUI E2E Retained local-only |
| **L4 — Quality, perf & release** | Model evaluations, memory/startup measurements, native code layout, release builds & registry/image acceptance | Execution always Retained; edits to L4 harness code run their own L1/L2 checks in Active gate |

### Test Placement and CI Discipline

- **Deterministic automated checks only.** Automated checks enforce low-false-positive structural and form invariants, never prose judgment or brittle allowlist-backed text scanners. Keep committed generated artifacts minimal (downstream-consumed type declarations only).
- **Lowest proving layer, one owning layer.** Place assertions at the lowest flow or contract layer that proves them; keep private-helper checks inside the nearest flow test. Each behavior has one owning verification layer; migrating coverage retires or demotes the superseded active CI test in the same change.
- **Runtime injection over compile-flag churn.** Inject test-only variants (build IDs, clocks, endpoints, faults) at runtime/test boundaries—strictly unreachable in release builds—rather than toggling compile flags that recompile upstream crates in CI. Keep integration tests consolidated into balanced binaries.
- **Latency budgets and cost disclosure.** Approaching or exceeding an active-gate budget is a regression resolved by narrowing path scope, optimizing slow tests, improving parallelism, or demoting heavy cases—never merely raising timeouts. PRs adding required checks or widening triggers disclose wall-clock cost, compile dependencies, and runner pool impact. Lightweight checks stay physically isolated on Linux x64 so they never contend for heavy or scarce macOS/Windows pools.
- **Routing: PR vs `main` push vs daily sweep.**
  - **PRs:** path-routed to affected groups on Linux (`verify (linux)`) plus targeted OS-native boundary slices; `ci-ok` aggregates every selected job. Pure documentation edits trigger no build group.
  - **`main` pushes:** run to completion without cancelling earlier `main` pushes. Non-code push ranges skip build groups; checked code pushes run full macOS verification (`verify (macos)`) and external registry acceptance, leaving `verify (linux)` to PRs, the daily sweep, and manual dispatch so `main` pushes avoid redundant Linux runner hours while keeping continuous macOS coverage. Narrowing `main` pushes further is allowed only while an active scheduled full sweep runs with defined triage and bisection ownership.
  - **Daily scheduled sweep & manual dispatch:** run every group across both Linux and macOS (scheduled off the top of the UTC hour to reduce cron contention).
  - **Authoritative Linux evidence on `main`:** exact-SHA Linux readiness is judged strictly by a completed successful `verify (linux)` check-run on that exact commit (produced by manual workflow dispatch on `main` or a completed sweep on that commit), never by `ci-ok` alone.
  - New top-level directories must be explicitly classified in CI path routing rather than silently falling through to full-workspace runs.
- **CI trust model and Action pinning.** Self-hosted runners are shared between PR checks and production releases: PR workflows execute only for same-repository head branches with read-only permissions and no release or OAuth secrets. Every external GitHub Action in workflows and composite actions must be pinned to a full commit SHA.

## 5. Native TUI End-to-End Gating

- **Strictly local-only.** The tmux TUI suite (`scripts/tui-tmux/run.mjs`) runs locally on Unix (tmux ≥ 3.2, isolated short `/tmp` home/HOME/TMPDIR, dedicated tmux server, loopback model fixture, no network) before and after terminal UI changes. **No CI workflow may invoke it.**
- **CI vs local tmux split:**
  - **CI retains:** component render/keyboard tests, terminal flows driven by a scripted stand-in daemon (the non-ignored `cli_tui_flow` and `cli_flow` cases), terminal negotiation behaviors tmux cannot reproduce (startup probes, kitty flag stacks, theme detection), App Server protocol/transport tests, line-mode and non-TUI CLI flows (`--no-tui`, `exec`, piped input, ACP, named production line-mode flows), backpressure/disconnect/latency edge cases, Windows terminal boundaries, and debug-build update/startup acceptances.
  - **Local tmux owns:** full interactive TUI end-to-end flows driving pre-built production binaries with real terminal input, synchronized resizes, raw escape inspection, and signal/exit verification.
- **Replacement rule:** an existing TUI case stays active in CI: a tmux scenario runs only locally, so it does not justify marking the case ignored. The case may be marked ignored when a component or protocol test that CI runs covers the same user-visible behavior, or when its runtime is demoted under the latency and budget rules in section 4. It stays compiled to avoid bitrot, and it is deleted only when the underlying product promise is explicitly retired. New TUI E2E flows are added directly as tmux scenarios.
- **Teardown guarantee:** every tmux run must close its tmux server, cleanly stop its daemon, terminate remaining processes for that isolated home, and remove temporary directories on exit or signal (retaining artifacts only on failure or explicit request).
