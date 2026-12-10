# Release Rules

Channel contracts, version-commit consistency, and artifact immutability rules across Alpha, Nightly, and Container Image releases. Step-by-step release procedures and authorization gates live in [.agents/skills/dim-release/SKILL.md](../../.agents/skills/dim-release/SKILL.md) and [.agents/skills/publishing-dim-nightlies/SKILL.md](../../.agents/skills/publishing-dim-nightlies/SKILL.md).

## 1. Alpha Channel (npm and GitHub Prerelease)

- **Package surface and legacy boundary.**
  - Eight synchronized npm packages share one exact version `X.Y.Z-alpha.N` (Git tag `vX.Y.Z-alpha.N`): wrapper `dimcode-alpha`, Web workspace `dimcode-web`, and six platform packages (`darwin-arm64`, `darwin-x64`, `linux-arm64`, `linux-x64`, `windows-arm64`, `windows-x64`).
  - `dimcode-alpha` installs only `dima` and defaults to `~/.dimcode-alpha`. Source templates keep `dimcode`/`dim`; packaging transforms them for the alpha channel.
  - Legacy `dimcode` is never published or retagged by alpha workflows; its dist-tags are snapshotted before publish and must remain unchanged.
  - **Beta ceiling guard:** every alpha version must remain strictly below the newest legacy `dimcode` beta on npm so existing beta installs do not unexpectedly jump to an alpha.
- **Payload and provenance contract.**
  - Every CI alpha build embeds both Dim OAuth client IDs (account-enabled; missing either fails the build), sets `DIM_RELEASE_BUILD=1` and a unique `DIM_BUILD_ID`, and omits Google AI Ultra inputs.
  - Executables carry no embedded Web frontend; `dimcode-web` ships static assets plus a protocol/commit manifest. Node and Python runtimes are not bundled (installed on demand by the runtime manager with auto-download disabled in shipped defaults).
  - Each platform archive ships the CLI binary, native sharing helpers, default/optional plugins (portable staging rejects platform-specific lockfile deps), license/third-party notices (Web and Rust; empty or missing notices fail staging), and `release-manifest.json` recording provenance, account flag, store formats, and digests.
  - Thin npm wrappers execute no install scripts and download no binaries.
  - A complete GitHub prerelease draft carries 17 attachments: 7 native archives (6 platforms + Web), 8 original npm tarballs, `release-manifest.json`, and `SHA256SUMS`. Native acceptance runs on target hardware (including Intel macOS for cross-built `darwin-x64`).
- **Version-commit consistency on `main`.**
  - Every CI alpha release starts from a single-commit release PR into `main` synchronizing `X.Y.Z-alpha.N` across workspace Cargo metadata, `Cargo.lock`, npm wrapper + exact optional dependencies, and runtime package/lock root versions (leaving explicitly versioned crates untouched and never bundling unrelated dependency or provider-catalog updates).
  - Version allocation scans all 8 alpha packages, legacy `dimcode`, remote tags, GitHub Releases (including drafts and partial publishes), and open release PRs, incrementing numerically.
  - Dispatching release builds from `main` verifies that the allocated version matches the version committed on that `main` SHA before building anything. Reuse/repair is permitted only when a complete published build already exists for that exact `main` SHA; a bare Git tag never skips a build, and registry/network errors abort preflight rather than implying absence.
- **OIDC publication gate, dual-tag convergence, and acceptance.**
  - Build/draft assembly and npm publication are separate authorized stages. New npm publication requires a published, non-draft GitHub Release (`release_tag`), mutually exclusive with exact-SHA tag repair (`source_commit`).
  - Publication runs only from `main` on a GitHub-hosted runner using npm OIDC trusted publishing (no static npm tokens), and only when both `publish=true` and `NPM_ALPHA_PUBLISH_ENABLED=true` are enabled.
  - All 8 original tarballs and manifests are re-downloaded from the GitHub Release and re-validated before any registry write. Platform packages and `dimcode-web` publish on `alpha` first; `dimcode-alpha` is published only under the transient `alpha-staging` tag, which holds the version until the pointers below move. Only explicit 404 permits a new publish; retries skip versions whose registry SHA-512 matches the original archive and fail on byte mismatch.
  - After all 8 packages and provenance verify, `dimcode-alpha`'s `alpha` and `latest` dist-tags converge monotonically on `X.Y.Z-alpha.N` (aborting on concurrent writes and refusing backward moves; `latest` is an install default only, while `dima` continues checking `alpha` updates), and `alpha-staging` is removed. Protected tags across all packages must remain unchanged. A publication whose verification failed leaves only `alpha-staging`, so exact-SHA repair reuses it instead of rebuilding.
  - Acceptance runs fresh isolated installs of both `dimcode-alpha` and `dimcode-alpha@alpha` verifying installed version and `dima --version` on npm and, after mirror sync, on Alibaba npmmirror (10-minute visibility window each). Mirror lag or any mismatch fails acceptance.
  - Local Mac builds (`scripts/publish-alpha.mjs`) are alpha-only, never commit version bumps, and are not equivalent to CI dual-tag acceptance.

## 2. Nightly Channel (curl)

- **Install and upgrade command (macOS and GNU/Linux):**
  ```sh
  curl -fsSL https://raw.githubusercontent.com/arcships/dim/main/scripts/install-nightly.sh | sh
  ```
  Rerunning the same command upgrades `dim-nightly` in place without touching npm installations.
- **Identity and isolation.** Installs standalone `dim-nightly` (and optional `dimn` if untaken) with default home `~/.dimcode-nightly`, completely isolated from npm installs and never checking npm for updates. Nightly workflows **never** publish to npm or GHCR.
- **Independent versioning and build matrix.** Versioned independently as `X.Y.Z-nightly.N` (`vX.Y.Z-nightly.N`) without a version PR, triggered by pushing an unused tag at `main` head or dispatching from `main` (historical commits must use dispatch so current `main` workflow runs). Builds 4 targets (macOS arm64/x64, GNU/Linux arm64/x64) fail-fast with native `--version` checks; publishes only when all 4 archives and checksums succeed. Failed runs are never retried on the same tag—the tag stays reserved and the next release increments `N`.
- **Rolling `Nightly` release and retention.** Publishes version-named assets to one mutable rolling GitHub prerelease (`Nightly`, never marked `Latest`, never touching alpha releases or tags). Publication is serialized: upload complete asset set before updating the advertised version, never promote an older build over a newer one, and prune old assets only after promotion. Only the **latest complete nightly version** is retained on the rolling release; **Git source tags are retained for all builds**.
- **Installer safety.** Verifies SHA-256 before switching binaries, retries once on HTTP 404 during promotion, never retries checksum failures, and leaves the existing installation intact on error.

## 3. Container Image Channel (GHCR)

- **Multi-arch index and repackage-only byte parity.** Publishes a two-platform OCI index (`linux/amd64`, `linux/arm64`) to `ghcr.io/arcships/dim` assembled strictly from a published, non-draft alpha GitHub Release's verified Linux and Web archives and `SHA256SUMS`—never rebuilt from source.
- **Archive and runtime security boundary.** Rejects mismatched checksums, manifests, protocols, platforms, symlinks, hard links, special files, and archive-escaping paths before extraction. Uses a digest-pinned `debian:bookworm-slim` base with `tini` as PID 1 and runs as non-root UID/GID `1000` (`/home/dim`, `/workspace`, `/opt/dim`, CLI symlinks `dim` and `dimcode`). Node and Python runtimes are not bundled; credentials enter only via runtime environment or mounted home volumes, never baked into images.
- **Immutability, provenance, and promotion.** Version tag `X.Y.Z-alpha.N` is immutable (existing tag fails the run) and pushed with provenance and SBOM. Moving tag `alpha` promotes **only after** native `amd64` and `arm64` runners pull that exact index digest and verify `dimcode --version`, OCI labels, UID `1000`, CLI symlinks, and Web assets, asserting the promoted digest matches unchanged. Write permissions (`packages: write`) are confined to the protected image-release environment.

## 4. Cross-Channel Immutability and Credential Hygiene

- **Strict immutability.** Git version tags, published GitHub Release attachments, published npm package bytes, and GHCR version tags are immutable. Any source change after tagging requires a new version and tag. Existing GitHub Releases (including drafts) refuse overwrites; incomplete drafts require explicit inspection and authorized removal before retrying the unchanged tag.
- **No rebuild on publish or retry.** npm publication and container image packaging consume only immutable attachments from the published GitHub Release; retries reuse original archives instead of allocating a new version.
- **Monotonic moving pointers.** Channel pointers (`dimcode-alpha` `alpha`/`latest`, rolling `Nightly`, GHCR `alpha`) update only after verification/acceptance, run serialized, abort on concurrent writes, and never move backward.
- **Scoped credentials and public export.** Credentials stay confined to the minimal job needing them and never appear in CLI arguments, shell traces, or manifests. Public source archives export a tracked allowlist from `HEAD` without `.git`, private plugins, caches, or staging directories.
