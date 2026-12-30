<div align="center">

<img src="assets/dimagent-banner.png" alt="DimAgent logo above a green wave of light" width="760">

# Dim

**Dim is a paradigm for general-purpose agents that grow into the environments they inhabit.**

[![main CI](https://img.shields.io/github/actions/workflow/status/arcships/dim/ci.yml?branch=main&event=push&label=main%20CI&logo=github)](https://github.com/arcships/dim/actions/workflows/ci.yml?query=branch%3Amain+event%3Apush) [![Rust toolchain 1.100.1](https://img.shields.io/badge/Rust-1.100.1-93450a.svg?logo=rust)](rust-toolchain.toml) [![npm alpha version](https://img.shields.io/npm/v/dimcode-alpha/alpha.svg?label=npm%20alpha)](https://www.npmjs.com/package/dimcode-alpha?activeTab=versions) [![MIT license](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE) [![Discord](https://img.shields.io/badge/Discord-Join%20the%20community-5865F2?logo=discord&logoColor=white)](https://discord.gg/cZx3MycCm5)

<a href="https://trendshift.io/repositories/336256?utm_source=trendshift-badge&amp;utm_medium=badge&amp;utm_campaign=badge-trendshift-336256" target="_blank" rel="noopener noreferrer"><img src="https://trendshift.io/api/badge/trendshift/repositories/336256/daily?language=Rust" alt="arcships/dim on Trendshift" width="250" height="55"></a>

</div>

An event-driven Timeline connects what an agent senses to what it does next. The runtime is built entirely from plugins. A plugin written in Rust, TypeScript or Python can give the agent a new way to act and the vocabulary to understand when to use it.

In the Rust alpha, you can ask Dim to write a TypeScript tool for itself in a session with permission to do so. Once the plugin loads, Dim can call the tool on its next model request, edit the implementation and reload it in the same session. [Build on Dim (DEVELOPERS.md)](DEVELOPERS.md) · [Plugin authoring skill](runtime/plugins/plugin-authoring/skills/plugin-authoring/SKILL.md)

## Install

Once the **Rust beta** (`0.6.0-beta.0` or later) is published, install it from the `dimcode` package and launch it with `dim` or `dimcode`. The `latest` tag still installs the legacy TypeScript CLI.

With Node.js `^22.19.0 || >=23.11.0` and npm optional dependencies enabled, run this from a repository you want to explore:

```sh
npm install -g dimcode@beta
dim
```

If you used the legacy v2 CLI, upgrading with `npm install -g dimcode@beta` shows a one-time notice when beta finds a legacy database. You can keep using beta and postpone the import indefinitely. When ready, close the legacy CLI and Desktop, then run `dimcode migration`. Use `dimcode migration list` to check progress or `dimcode migration retry TASK` to resume an interrupted import.

When Dim starts its bundled App Server and the native store needs an offline rewrite, it asks before starting the rewrite. Press Ctrl+C to leave the store unchanged. In a noninteractive environment, startup stops and asks you to run `dimcode daemon migrate` separately. An App Server selected explicitly or started separately keeps its own migration behavior.

To stay on the **Rust alpha**, install `dimcode-alpha` and launch it with `dima`:

```sh
npm install -g dimcode-alpha@alpha
dima
```

The bare npm package name `dim` is an unrelated package and does not install Dim; the beta is published as `dimcode` and the alpha as `dimcode-alpha`.

Alpha keeps its data under `~/.dimcode-alpha`; beta uses `~/.dimcode`. By design, `dima` stays on alpha when it updates and does not automatically switch to beta, and beta does not move alpha sessions or account files.

For the independent nightly build on macOS or GNU/Linux, run the curl installer (see [nightly release rules](docs/rules/release.md#2-nightly-channel-curl)) and launch `dim-nightly` (or `dimn` if the shortcut is available). Rerun the same command to upgrade without changing your npm alpha installation:

```sh
curl -fsSL https://raw.githubusercontent.com/arcships/dim/main/scripts/install-nightly.sh | sh
```

Add a provider with `/connect` (or `/provider`), sign in to DimAgent with `/login`, or select a configured model with `/models`.

To connect a local Magpie gateway, start it and configure its models first, following the [Magpie documentation](https://github.com/yetone/magpie). In Dim, run `/connect`, choose the built-in **Magpie** provider, and confirm that **Base URL** and **API Key** match the gateway configuration. Select **Test + apply**, then choose a model with `/models`.

Type `ls` in the chat and press Enter. In this session Dim asks to run `ls -la` in `runtime/plugins`. Choosing **Allow once** lets it list the three plugin directories.

<img src="assets/cli-ls.gif" alt="A user sends ls in Dim chat, approves one directory listing, and gets goal, plugin-authoring and workflow." width="760">

For a read-only investigation, start `dima --permission read-only` in the [retry example workspace](xtask/scenario-eval/timeline-branches/sibling-relay/workspace) and ask:

> Read src/retry.py to see what happens when every attempt fails. Open a branch to read tests/test_retry.py. Does the existing test cover that case?

Use `/lines` to follow either investigation. To inspect the events that connect them, see [Observability](docs/decisions/observability.md).

**Safety.** Read-only mode allows workspace reads and refuses agent file writes and shell commands. Process isolation is configured separately. Plugins, hooks and MCP servers can execute code when enabled. Project-supplied entries start disabled until you enable them locally. [Permissions and sandbox](docs/requirements/permissions-sandbox-and-worktrees.md) · [Trust and approval decisions](docs/decisions/permission-sandbox-and-access.md)

## How Dim adapts

- **Grow across languages.** A Python plugin can provide a service that a TypeScript or Rust part calls by name. The service contract stays the same when its implementation changes. [Architecture rules](docs/rules/architecture.md) · [Plugin authoring](runtime/plugins/plugin-authoring/skills/plugin-authoring/SKILL.md)
- **Let events drive behavior.** Each branch commits facts to its Timeline in sequence. Subscribed parts act on those facts and record the outcome, so a later part can pick up where the first left off. On restart, a part can recover its state without repeating a past action. [Architecture rules](docs/rules/architecture.md) · [Harness and events](docs/decisions/harness-and-events.md)
- **Discover what the environment means.** A plugin can introduce an action, describe when to use it, and register a guide entry for the signals it sends. Each branch adopts its own tool declarations. An input guide explains the eight channels of model-facing text, including how to distinguish an operator’s instruction from a reading or a tool result. A plugin can also record an event for another part to consume without putting it in the model’s context. [Context and model prompts](docs/requirements/context-compaction-and-prompts.md) · [Harness and events](docs/decisions/harness-and-events.md)
- **Follow two leads as one agent.** A child branch inherits the parent’s history through a specific event. From there each line builds and compacts its own model context. Parent and child share a workspace and can exchange findings while they work. [Sessions and branches](docs/requirements/sessions-and-branches.md)

## Clients, tools and model protocols

The Rust harness can be embedded as a library. The App Server hosts it with persistence and workspace tools, and exposes sessions to clients. The terminal CLI is one such client. [Architecture rules](docs/rules/architecture.md) · [Harness and events](docs/decisions/harness-and-events.md)

| Entry point | What it connects |
| --- | --- |
| Native CLI and Web | The CLI keeps output in terminal scrollback. Open `/web` for the Web workspace, `/resume` to reconnect to a saved session, or use `dima --prompt TEXT` for a single turn. [Clients and interaction](docs/requirements/clients-and-interaction.md) |
| Agent Client Protocol (ACP) | ACP clients such as acpx can launch `dima acp` over stdio. The gateway connects to the local App Server and handles protocol I/O, session projection and reconnection. Model selection and managed login depend on the daemon’s capabilities. [ACP gateway contract](docs/requirements/clients-and-interaction.md#3-acp-gateway-contract) |
| Model Context Protocol (MCP) | MCP servers supply tools alongside native tools. Servers supplied by an ACP client are scoped to its session and their configuration is discarded afterwards. Older daemons without this capability ignore the list. The gateway supports one workspace root. [Providers and extensions](docs/requirements/providers-extensions-and-capabilities.md#2-mcp-skills-hooks-plugins-and-runtime-manager) |
| Model providers | Aimux connects the harness to OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, Gemini GenerateContent and compatible chat endpoints. The optional Dim account plugin supplies managed login. [Model host](crates/dim-agent-aimux) · [Dim account plugin](crates/dim-app-server/src/managed_provider/dim_oauth) |

An ACP client can also start a source-built binary with an explicit home and model configuration:

```sh
./target/debug/dimcode acp \
  --home /absolute/path/to/isolated-home \
  --model-config /absolute/path/to/model.json
```

`dimcode acp` defaults to ACP v1. To try the ACP v2 preview, set the client’s launch command to `dimcode acp --protocol auto` and reconnect. Clients requesting v1 still get v1. The version stays fixed for the connection. To return to v1 only, remove `--protocol auto` and reconnect.

With v2, you can send another message while a turn runs. If your client saved a v1 model name without its provider, new v2 sessions use the default model. Select the model again to save the provider-qualified name.

## API-key setup

For Bash, from a source checkout:

```sh
mkdir -p .dev
cp crates/dim-agent-aimux/examples/openai.json .dev/model.json
export OPENAI_API_KEY=your-key
```

In `.dev/model.json`, set the provider endpoint and credential environment-variable name. Set both `defaultModel.modelId` and the corresponding model entry’s `id` to a model your account can use. Start the installed alpha with that configuration:

```sh
dima --model-config "$PWD/.dev/model.json" --permission read-only
```

API-key providers work independently of the account plugin. [Alpha package and platform details](npm/README.alpha.md) · [App Server](crates/dim-app-server)

## Daily development

To contribute a change, see [Contributing to Dim](CONTRIBUTING.md).

Install Rust through rustup. Cargo selects the version pinned in `rust-toolchain.toml`. The native API-key build needs no Node or pnpm. Run the following from the repository root. [Build and verification rules](docs/rules/build-and-verification.md)

```sh
./dev --model-config "$PWD/.dev/model.json"
```

To use the same configuration on later runs, copy `.env.example` to the ignored `.env.dev` and set `DIMCODE_MODEL_CONFIG` to the absolute JSON path. Leave `DIMCODE_PROVIDER` and `DIMCODE_MODEL` unset to use its default, or set both to select a catalog entry. The launcher rebuilds the native executable, restarts the development daemon and retains sessions under `~/.dimcode-dev`. Use `DIMCODE_HOME` or `--home` for another isolated home and `--cwd` for another workspace. [Build and verification rules](docs/rules/build-and-verification.md)

```sh
./dev --prompt "Explain this project"  # run one turn, then detach
./dev --resume SESSION_ID             # reconnect to the saved session
./dev restart                         # rebuild and restart
./dev stop                            # stop without building
./dev web                             # serve the Web workspace until Ctrl+C
./dev check                           # run formatting and compilation checks
```

To build without the launcher:

```sh
cargo build --locked -p dimcode
./target/debug/dimcode --home /absolute/path/to/isolated-home \
  --model-config "$PWD/.dev/model.json"
```

The CLI also accepts redirected stdin for a single turn. Ctrl+C during a turn requests a stop and waits for it to settle. At idle, Ctrl+C or EOF detaches. Empty approval answers deny the action, and a noninteractive run that needs approval exits with a nonzero status. `dimcode --help` and `--version` work without starting a daemon.

### Workspace

| Code | Responsibility |
| --- | --- |
| [Runtime](crates/dim-agent-runtime), [types](crates/dim-agent-types), [capabilities](crates/dim-agent-capabilities) | Agent and session lifecycles, Timelines, event contracts, input, model execution, permissions and branches |
| [App Server](crates/dim-app-server), [client](crates/dim-client), [ACP gateway](crates/dim-acp) | Session hosting, persistence, RPC transport, product events, questions and protocol adapters |
| [dimcode](crates/dimcode), [native CLI](crates/dim-cli), [npm](npm/) | One executable for the CLI and its `app-server` subcommand, plus platform packaging and command aliases |
| [Model host](crates/dim-agent-aimux), [Dim account](crates/dim-app-server/src/managed_provider/dim_oauth) | Model protocols and account-enabled builds. Account OAuth client IDs are supplied at build time |
| [Tests](tests/), [xtask](xtask/) | Extension and integration flows, architecture boundary checks, generated graphs and measurements |

### Verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p xtask -- check
node --test scripts/*.test.mjs
```

Public source verification uses local HTTP fixtures for model flows. For standalone binaries, `node scripts/build-all.mjs` builds the release targets or accepts a single target such as `--target darwin-arm64`. The resulting `dist/dimcode-<platform>` executable includes the App Server. Web assets can be installed separately or compiled in with the `embedded-web` Cargo feature. Cross-compiling the script’s Linux and Windows targets requires Zig, `cargo-zigbuild` and the corresponding Rust target. Self-hosted and GitHub-hosted runners build the draft GitHub Releases. [Build and verification rules](docs/rules/build-and-verification.md) · [Release rules](docs/rules/release.md) · [Release procedure](.agents/skills/dim-release/SKILL.md)

## Third-party components and licenses

Dim’s original source is licensed under [MIT](LICENSE). The distribution retains upstream licenses and copyright notices. [Distribution notices](NOTICE)

| Component | Use and attribution |
| --- | --- |
| rutis | Plugin loading, named services and cross-language bindings. [Plugin model decisions](docs/decisions/plugin-model-and-routing.md) |
| Aimux | Model protocol implementations, taken from crates.io as `aimux-core`, `aimux-devtools`, `aimux-provider`, `aimux-provider-utils` and `aimux-providers`, distributed under MIT. [Upstream](https://github.com/arcships/aimux) |
| grok-build and Ratatui | The native terminal uses components from xAI’s grok-build, including its Ratatui-derived inline terminal. The distribution carries the Apache-2.0 license and upstream attributions under `licenses/grok-build/`. [Source and revision](vendor/grok-build/SOURCE.md) · [Notices](vendor/grok-build/NOTICE) |
| Rust, Web and plugin dependencies | Native archives include `licenses/RUST-THIRD-PARTY-NOTICES.txt`, which covers the Rust dependency licenses, aimux among them. The Web workspace ships `THIRD-PARTY-NOTICES.txt`, including the SIL Open Font License for Geist and Geist Mono. Bundled TypeScript plugins retain their npm license files. [Full inventory](NOTICE) |

## 💬 Join the Community

Building with Dim? We'd love to hear from you.

Join our [Discord community](https://discord.gg/cZx3MycCm5) to ask questions, share feedback, explore ideas, and connect with other Dim users and contributors.
