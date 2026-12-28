---
name: dim-release
description: Prepare Dim alpha or beta release PRs, dispatch GitHub CI builds and publications (GitHub Release, npm OIDC, GHCR container image), or run the explicit local Mac alpha route and release recovery.
---

# Dim release

Channel constraints and artifact immutability rules live in [release rules](../../../docs/rules/release.md). Read `.github/workflows/release.yml`, `.github/workflows/npm-publish.yml`, `.github/workflows/image-publish.yml`, or `scripts/publish-alpha.mjs` directly for workflow and script internals instead of assuming behavior.

## Route selection

- **GitHub CI (default for `alpha`, `beta`, and `stable`):** alpha stamps `main` through a version PR; beta dispatches `release.yml` from `main` with `-f channel=beta` and never stamps a version onto `main`; stable stamps a protected `release/X.Y` branch and dispatches from `main` with the stable tag. Every route: `release.yml` build & draft -> GitHub Release publication -> separate manual dispatch for `npm-publish.yml` and `image-publish.yml`.
- **Local Mac alternative (`scripts/publish-alpha.mjs`, `alpha` only):** run only when the user explicitly selects a local Mac build or publish for `alpha`. Publishes `dimcode-alpha` on `alpha` only (no `latest` alignment, no mirror sync, no GitHub Release tag, no CI dual-entry acceptance). Beta releases never use the local Mac route.
- Never switch routes to bypass a failure or missing authorization.

## Stage authorization and human gates

Honor explicit end-to-end authorization already given; otherwise stop at each stage boundary:

- **Version bump / release PR:** ends with a reviewable PR. Show the target channel (`alpha` or `beta`), chosen version, included commits, and verification results, then ask before opening the PR. Never merge, tag, build, or publish.
- **Build & draft inspection:** builds targets and inspects the draft and assets only; does not authorize publishing the GitHub Release, npm packages, or container images.
- **GitHub Release publication:** requires explicit authorization; npm and container publication require a non-draft published Release.
- **npm publication:** requires explicit authorization, the channel switch enabled (`NPM_ALPHA_PUBLISH_ENABLED=true` for `alpha`, or `NPM_BETA_PUBLISH_ENABLED=true` for `beta`), confirmed OIDC trusted publishers (`dimcode-alpha` or `dimcode`, `dimcode-web`, and all six `dimcode-<platform>` packages) in the `npm-release` environment, and `-f publish=true`. Never silently enable either switch.
- **Container image publication:** requires explicit authorization, the `image-release` environment, and `-f publish=true`. Promotes `ghcr.io/arcships/dim:alpha` for alpha tags and `ghcr.io/arcships/dim:beta` for beta tags.
- **Local Mac publication (`alpha` only):** default to handing the publish command to the user's terminal (npm login / OTP). Run it yourself only when explicitly asked and already authenticated (`npm whoami`).
- **Read-only reviews:** skill and config checks never trigger release workflows or `publish-alpha.mjs --dry-run` (dry runs execute real builds).

## Standard entry points

Provider catalog syncing (`node scripts/update-provider-catalog.ts --sync`) is a separate change and never blocks a release.

1. **Prepare the release (CI route, `alpha`, `beta`, or `stable`):**
   - `alpha`: continue any existing open release PR or branch for the target version; otherwise branch from clean `origin/main`. Allocate the target version with `node scripts/alpha-version.mjs --channel alpha` (`X.Y.Z-alpha.N`, strictly below the newest `dimcode` beta). `beta`: no version PR and no stamp on `main`; the workflow allocates `X.Y.Z-beta.N` (floor `0.6.0-beta.0`) at dispatch. `stable`: cut `release/X.Y` at the beta commit to promote, cherry-pick stabilization fixes, then stamp the branch.
   - Version allocation scans npm (`dimcode`, `dimcode-alpha`, `dimcode-web`, and all six `dimcode-<platform>` packages — only E404 means absent), local and remote tags, GitHub Releases (including drafts), and open release PRs (per [release rules](../../../docs/rules/release.md#1-alpha-beta-and-stable-channels-npm-and-github-releases)). Stable allocation promotes the newest `dimcode` beta core and must advance past every published stable.
   - Alpha and stable stamp and synchronize `VERSION` across `[workspace.package]` in `Cargo.toml`, `npm/package.json` (`version` and every exact `optionalDependencies` entry), `runtime/package.json`, and `runtime/package-lock.json` (`version` and `packages[""].version`) via `node scripts/alpha-version.mjs VERSION`, which refreshes `Cargo.lock` with `cargo metadata --format-version 1` (never `--no-deps`, never text-substitute lockfiles, never bump explicitly versioned crates such as `dim-agent-types`). Run `node scripts/alpha-version.mjs --verify VERSION`, `cargo metadata --format-version 1 --locked --offline > /dev/null`, and `git diff --check`, then commit as `chore: prepare vVERSION`. Alpha commits onto `main` through a release PR; stable commits onto the `release/*` branch, whose head receives the `vX.Y.Z` tag.
2. **Dispatch CI build & draft (after PR merges to `origin/main`):**
   - Confirm a completed `verify (linux)` check-run succeeded on the exact `origin/main` head SHA (do not judge Linux readiness by `ci-ok` alone). The gate reads the check-run by name and SHA, not by run identity (`main` `push` runs verify macOS only and never schedule `verify (linux)`): when a manual-dispatch (`workflow_dispatch`) or scheduled-sweep (`schedule`) `ci.yml` run already exists on that SHA, wait for it if still running or repair transient job failures with `gh run rerun <run-id> --failed` and wait for `verify (linux)` to pass there — a repaired complete result is valid gate evidence. Run `gh workflow run ci.yml --ref main` when no manual-dispatch or scheduled-sweep `ci.yml` run exists on that SHA (for example when the SHA's only run is a `push` run).
   - `gh workflow run release.yml --ref main` (`preflight` checks `verify (linux)` on the exact `main` SHA and allocates the release; `-f channel=beta` runs a beta release from an alpha-committed `main` without stamping it; add `-f repair_nightly=true` when authorized to reuse a complete published build for that exact SHA; use `-f tag=vVERSION` for recovery, a feature-branch build-only preview against an existing tag, or the stable release built from its `release/*` branch tag).
   - Inspect all 17 draft attachments, checksums, and release notes before publishing.
3. **Dispatch npm verification / publication:**
   - Dry run: `gh workflow run npm-publish.yml --ref main -f release_tag=vVERSION`
   - Publish: add `-f publish=true` (or `-f source_commit=FULL_MAIN_SHA -f channel=alpha|beta -f publish=true` to repair dist-tags for a complete publication on `main`). Alpha converges `alpha` and `latest` on `dimcode-alpha`; beta converges only `beta` on `dimcode` and leaves `dimcode@latest`, `dimcode@stable`, and `dimcode@alpha` untouched; stable converges `stable` and `latest` on `dimcode` (the first stable moves `latest` off legacy `0.5.38` — enabling `NPM_STABLE_PUBLISH_ENABLED=true` is that decision).
4. **Dispatch container image verification / publication:**
   - Dry run: `gh workflow run image-publish.yml --ref main -f release_tag=vVERSION`
   - Publish: add `-f publish=true`. Stable releases promote the `stable` container pointer beside the version tag.
5. **Local Mac build / publication (explicit `alpha` route only):**
   - `node scripts/publish-alpha.mjs [VERSION] [--dry-run] [--platform <target>]`
   - Account-enabled builds require both `DIM_OAUTH_CLIENT_ID_CN` and `DIM_OAUTH_CLIENT_ID_GLOBAL` in the environment; never commit secrets.

## Prohibitions and recovery

- Never force-push `main` or a protected `release/*` branch, move or reuse a release tag, rebuild or replace assets in a published Release, move `dimcode@latest` or `dimcode@alpha` outside a stable release, or weaken packaging guards.
- Source changes require a new version and tag.
- Retries for an unchanged CI tag reuse its existing run, Release, and immutable archives; incomplete drafts may be deleted only when authorized (keep the tag). After a partial local alpha publish, abandon that version on the next local invocation.
- Test release-workflow fixes against an existing tag from the fix branch before merging, then re-dispatch from `main`.
