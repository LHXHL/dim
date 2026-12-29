# Developer Documentation Rules

How Dim structures, writes, and verifies outward developer documentation (`DEVELOPERS.md`, package READMEs, and the bundled `plugin-authoring` skill). Complements [Decision 028](../decisions/documentation-and-governance.md) and [Architecture Rules](architecture.md).

## 1. Two Environments, Clear Boundaries

- **Repository developer entry (`DEVELOPERS.md`, `README.md`, `npm/README.md`):** gives humans and coding agents the concepts and entry points for all four directions—**customization (plugins)**, **plugin porting (compat packs)**, **integration (ACP, JSON-RPC v4, remote endpoints, source-checkout Rust embedding)**, and **contribution**—without duplicating generated API tables or schemas.
- **Release-bundled `plugin-authoring` skill (`runtime/plugins/plugin-authoring/skills/plugin-authoring/`):** ships inside Dim's release artifacts so both Dim itself and third-party coding agents can build, port, and debug plugins **without cloning Dim's open-source repository**. Every file inside this skill must be 100% self-contained: zero repo-relative links to `docs/` or `examples/`, zero `xtask` references, zero unpublished workspace crate instructions, and zero reliance on reading host source code.
- **Expose only ready, supported public surfaces.** Never advertise unfinished or undocumented authoring surfaces (such as undocumented Python scaffolds or internal daemon flags) as supported external workflows, and label source-checkout-only Rust crates honestly.
- **Single language, no mirrors.** Maintain outward developer documentation once in English with no parallel translated copies.

## 2. Prioritization & Writing Discipline

1. **Common path first, advanced topics clearly separated.** Put declarative packs, minimal TypeScript tools, Web UI panels, and ACP/client integration first; separate slot replacement, advanced host services, and source-checkout Rust embedding so basic workflows stay short and scannable.
2. **Show real input and real output first, then explain why.** Present the concrete command, manifest, or code snippet alongside its verbatim stdout, reply, or error payload before explaining the mechanism behind it.
3. **Describe Dim directly.** Explain how Dim works and what breaks when a contract is violated. Only compare with another tool or framework when explaining both sides (such as migrating `.claude-plugin` / `.codex-plugin` packs).
4. **Never write a bare "do not".** Every restriction states what is disallowed, the exact error code or failure mode it triggers, and what to use instead.
5. **Plain prose, no meta-commentary, no intra-page repetition.** Write strictly for the reader—never talk about internal doc rules or what a page omits, and never repeat the same point across multiple sections of one file.
6. **Progressive disclosure & isolated commands.** Keep `DEVELOPERS.md` (`<= 240` lines), `SKILL.md` (`<= 120` lines), and each `references/*.md` (`<= 220` lines) concise. Label execution surfaces explicitly (host shell CLI vs in-session `plugin` tool vs browser `ShadowRoot`). Every runnable command uses an isolated `--home` or `DIMCODE_HOME` (never `~/.dimcode`) and never runs `cargo` under a temporary `HOME`.

## 3. Authoritative Contracts & Verification

- **Never duplicate generated contracts.** Point directly to generated `.d.ts` declarations (`dimcode/plugin`, `dimcode/branch-services`, `dimcode/ui`, `dimcode/client-protocol`, `dimcode/acp`), version-pinned local JSON Schemas (`./node_modules/dimcode/schemas/*.json`), and live CLI introspection (`dimcode --help`, `dimcode acp --help`, `dimcode plugin check | slots | inspect | list`).
- **Verify every fact against current code.** Confirm every tool name, service name, CLI subcommand, diagnostic severity (`ERROR` vs `WARN`), log path, and error code directly in current source code—never copy blindly from older prose. Run `cargo run --locked -p xtask-check` and `node --test scripts/release.test.mjs` after changes.
- **Source-restricted agent blind test.** Before finalizing new or refactored outward documentation, verify with a fresh coding agent forbidden from reading internal host source trees (using only outward docs, published `.d.ts`, local JSON Schemas, and `dimcode` CLI output) that it can complete both a quickstart task and a novel composite design task without guessing APIs.
- **Low-churn updates.** Routine additions of service methods or schema fields update generated declarations only; revise outward prose only when workflows, contracts, error codes, or supported surfaces change.
