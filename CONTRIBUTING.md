# Contributing to Dim

## Set up and build

Follow [build and verification rules](docs/rules/build-and-verification.md) for toolchain setup, isolated `DIMCODE_HOME` / `--home` usage, and secret boundaries. Build the native CLI from the repository root with `cargo build --locked -p dimcode`. For quick local setup and API-key runs, see [README.md](README.md).

## Run checks

Use `./dev check` for local Rust formatting and Clippy checks, and run the checks covering your change from [AGENTS.md](AGENTS.md#verification-commands).

The [PR workflow](.github/workflows/ci.yml) runs only for branches in `arcships/dim`. For pull requests from a fork, share local verification results and ask a maintainer how to proceed with required checks.

## Open an issue or pull request

Search [open issues](https://github.com/arcships/dim/issues) and [pull requests](https://github.com/arcships/dim/pulls) first, and coordinate in any already-assigned issue. Use the [issue forms](https://github.com/arcships/dim/issues/new/choose) for bug reports and proposals.

Every pull request must link a primary accepted issue (`Fixes #N` or `Refs #N`) via the [PR template](.github/pull_request_template.md); routine fixes also need a lightweight issue for `issue-gate`. Engineering rules live in [AGENTS.md](AGENTS.md), issue rules in [docs/rules/issue-maintenance.md](docs/rules/issue-maintenance.md), and technical review criteria in [REVIEW.md](REVIEW.md).
