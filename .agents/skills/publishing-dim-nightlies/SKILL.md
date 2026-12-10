---
name: publishing-dim-nightlies
description: Prepare, publish, and verify Dim nightly CLI releases for the curl channel (tag push, manual Actions dispatch, or rolling release inspection). Not for npm alpha releases.
---

# Publish a Dim nightly

Channel constraints and retention rules live in [release rules](../../../docs/rules/release.md). Read `.github/workflows/nightly.yml` and `scripts/install-nightly.sh` directly for workflow details.

## Prerequisites and preparation

- Confirm `.github/workflows/nightly.yml` and `scripts/install-nightly.sh` exist on `origin/main`; if either is missing, report the missing prerequisite instead of using the alpha workflow.
- Fetch `origin/main` and inspect remote nightly tags (`git ls-remote --tags --refs origin 'refs/tags/v*-nightly.*'`). Use the workspace `X.Y.Z` core unless specified otherwise, and pick `.1` or `max(N) + 1` numerically across all tags in that core (including expired ones).
- **Preparation-only gate:** a preparation request reports only the proposed tag and target source SHA without pushing a tag or dispatching a workflow.

## Authorized publication entry points

Choose one entry point when publication is authorized:

- **Current `main` head by tag push:** push only the new `vX.Y.Z-nightly.N` tag. (Do not tag-push a historical commit; dispatch from `main` instead so the current workflow runs.)
- **Manual Actions dispatch:** run **Publish curl nightly** from `main` with the unused tag (and full commit SHA in `source` when pinning a historical commit). Let the workflow create the tag; do not push it manually.

## Prohibitions and verification

- Never move or reuse a taken tag.
- On failure, report the failed job and run URL; do not automatically rerun or trigger a replacement build (select the next number on the next request).
- On success, inspect the rolling `Nightly` release against the retention rule and report the tag, source SHA, release URL, and verified platforms. Report mismatches instead of deleting releases by hand.
- Nightly runs never publish to npm.
