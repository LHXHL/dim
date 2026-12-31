# Build on Dim

Start from your direction—customizing Dim with plugins, porting existing plugin packs, integrating external clients/hosts, or contributing to Dim itself.

## Four Directions

| Direction | What you want to do | Core surfaces | Where to go |
| --- | --- | --- | --- |
| **Customize (Plugins)** | Add skills, shell guardrails, MCP servers, TypeScript tools, Web UI panels, or replace built-in non-locked slots | `dimcode plugin init / check / slots / install / reload`, `dimcode/plugin`, `dimcode/ui` | [Plugin authoring skill](runtime/plugins/plugin-authoring/skills/plugin-authoring/SKILL.md) |
| **Port Plugins** | Evaluate and adapt third-party repos non-invasively, or load `.claude-plugin` / `.codex-plugin` packs via `--format compat` | `dimcode plugin check / inspect / install`, `scripts/check-plugin-port.mjs` | [Plugin porting skill](runtime/plugins/plugin-authoring/skills/plugin-porting/SKILL.md) · [Declarative & compat packs](runtime/plugins/plugin-authoring/skills/plugin-authoring/references/declarative-and-compat.md) |
| **Integrate** | Connect an IDE (`dimcode acp`), build a JSON-RPC v4 client, mount a remote host (`dim-endpoint`), or embed Dim in Rust | `dimcode/acp`, `dimcode/client-protocol`, `dim-endpoint`, `dim-agent-runtime` (source) | [Integration](#integration) below |
| **Contribute** | Modify Dim's runtime, App Server, CLI, or built-in capabilities | Timeline, Dispatcher, 3 scopes, pure data faces | [Contributing](#contributing-to-dim) below |

## Core Concepts

```mermaid
flowchart LR
  Clients["External Clients & Hosts (ACP / JSON-RPC v4 / dim-endpoint)"] <--> Process
  subgraph Process["process scope (host daemon, settings, pluginFiles, hooks)"]
    subgraph Session["Session scope (identity, workspace, permissions, tools, Web UI)"]
      Branch["branch scope (one Timeline line of action)"]
    end
  end
  Packs["Declarative & Compat Packs (skills, hooks, MCP)"] --> Session
  Plugins["TypeScript Plugins & Slot Replacements"] --> Process
  UI["Web UI Panels (ShadowRoot)"] -.-> Session
```

Four rules apply across every Dim extension:
- **Three ownership scopes:** cross-Session state lives in `process`; identity, workspace, permissions, tools, and UI live in `Session`; one conversation line's Timeline lives in `branch`. Branches share their enclosing Session's permissions and tools.
- **Persistent state survives reloads only in host storage:** `reload <name>` clears module-level variables; store plugin configuration in `settings` and files in `pluginFiles`.
- **Model-facing output goes in `ToolResult.content`:** `structuredContent` is for persistence, UI rendering, and internal logic.
- **Project-scoped entries start disabled:** workspace hooks, MCP servers, and plugins require explicit user-local enablement before running.

## Developing & Debugging Plugins Without Dim's Source Repo

Both **Dim itself** (inside a user session) and **third-party coding agents** (Claude Code, Codex, Cursor, etc.) can build and debug Dim plugins using only an installed `dimcode` CLI and the `dimcode` npm package—no clone of `arcships/dim` required:

1. **Read bundled guidance & exact contracts:**
   - Load the bundled `plugin-authoring` ([SKILL.md](runtime/plugins/plugin-authoring/skills/plugin-authoring/SKILL.md)) and `plugin-porting` ([SKILL.md](runtime/plugins/plugin-authoring/skills/plugin-porting/SKILL.md)) skills and their self-contained `references/`:
     - [Plugin rules](runtime/plugins/plugin-authoring/skills/plugin-authoring/references/plugin-rules.md)
     - [Declarative & compat packs](runtime/plugins/plugin-authoring/skills/plugin-authoring/references/declarative-and-compat.md)
     - [Runtime plugins & Web UI](runtime/plugins/plugin-authoring/skills/plugin-authoring/references/runtime-plugins-and-ui.md)
     - [Built-in slot replacement (advanced)](runtime/plugins/plugin-authoring/skills/plugin-authoring/references/slot-replacement.md)
   - Inspect exact types and JSON Schemas from the installed `dimcode` package (`node_modules/dimcode/` or `$(npm root -g)/dimcode/`): `plugin.d.ts`, `branch-services.d.ts`, `ui.d.ts`, `schemas/dim-plugin.schema.json`, `schemas/hooks.schema.json`.
2. **Scaffold, validate, and test in an isolated `DIMCODE_HOME`** (never touch `~/.dimcode`):

```sh
export DIMCODE_HOME=/tmp/dim-dev-home
dimcode plugin init ./hello-tool --template tool   # templates: tool | ui | pack | slot
cd ./hello-tool && npm install
dimcode plugin check . --json                      # static manifest, scope, hook, UI & version checks
dimcode plugin install "$PWD"
dimcode plugin list
```

3. **Debug at runtime without source code:**
   - Inspect live plugins, compat translation, and replaceable slots: `dimcode plugin list`, `dimcode plugin inspect <path|id> --json`, `dimcode plugin slots --json`.
   - Edit and hot-reload: `dimcode plugin reload <name>`.
   - Smoke-test a single non-interactive turn: `dimcode --home /tmp/dim-dev-home --model-config /abs/path/model.json --prompt "..."`.
   - Read plugin `console.warn` / `console.error` output and daemon diagnostics in **`$DIMCODE_HOME/rust/daemon.log`**.
   - Clean up: `rm -rf /tmp/dim-dev-home`.

## Integration

### 1. IDE / Editor Gateway (`dimcode acp`, `dimcode/acp`)

Run `dimcode acp --help` for flags. ACP v1 runs over newline-delimited JSON-RPC 2.0 on stdio (logs go to stderr; max single frame size is **16 MiB**, returning JSON-RPC `-32600` with `data.code = "frame_too_large"`):

```sh
dimcode --home /tmp/dim-acp-dev --model-config /abs/path/model.json acp
```

When handling errors typed with `AcpGatewayErrorData` (`dimcode/acp`), check JSON-RPC `error.code === -32002` **before** reading `error.data.code`: standard ACP `-32002` payloads (`{ sessionId }` or `{ uri }`) omit `data.code`.

### 2. Direct App Server Client (JSON-RPC v4, `dimcode/client-protocol`)

Run `dimcode app-server --help` for socket and listener flags (`--unix`, `--pipe`, `--ws`, `--no-ws`, `--home`, `--model-config`). External clients handshake with `HelloParams` (`protocolVersion: 4`), check `HelloResult.features`, and interact via `CreateParams` / `SubmitParams`:
- **Raw wire frames:** type raw JSON-RPC 2.0 frames against `WireNotification`, `WireApprovalRequest`, `WireBranchCreateResult`, and `WireModelProgress` (not `Notification` / `ApprovalRequest`, which are Web UI view types).
- **Disconnect is detach, never close:** closing a connection leaves the Session alive. Generate a stable `submissionId` (and set `acrossBranches: true`, `requireDefault: true`, and explicit `branchId` when `HelloResult.features` includes `"session.input.acrossBranches"`). On mid-submit disconnect, reconnect and check `session.input_lookup` or `session.history` before retrying.
- **New providers:** For `provider.create` and `provider.probe` with a new connection, set `providerId` to a canonical lowercase UUID such as `018ec73f-0000-7000-8000-0000000000aa`. Reuse the same ID when saving a probed connection.
- **Default model selection:** Read `provider.selection` with the same `cwd` you will use for `provider.select` (omit `cwd` for the global default). Pass `selection.version` as `expectedVersion`. Omit it only when `selection` is null. On `provider_conflict`, read the selection again before retrying.
- **Trust boundary:** Dim IDs (`sessionId`, `branchId`, `fileId`) are values, never authorization tokens; account, provider, and host management RPCs require local same-user transport and are refused over paired remote connections. Isolate untrusted tenants in separate `--home` daemons behind your own gateway auth.

### 3. Remote Execution & Filesystem Hosts (`dim-endpoint`)

Expose a remote machine or container's workspace over stdio (for example over SSH or container exec) using `dimcode endpoint` or the standalone `dim-endpoint` / `dim-app-server endpoint` binaries:

```sh
dim-endpoint --stdio --name build-box --root /srv/workspace --home /srv/dim-endpoint-home
```

Connected targets mount `env@<target>`, `hostPlatform@<target>`, and `fileStorage@<target>` (typed in TS plugins via `RemoteTargetServices<'build-box'>` from `dimcode/plugin`, read dynamically with `ctx.get(...)`) and are selected on Session creation via `CreateParams.envs` / `defaultEnv`.

### 4. Rust Harness Embedding (Source Checkout)

Workspace crates (`dim-agent-runtime`, `dim-agent-types`, `dim-client`) are not yet published to crates.io; embed them from a source checkout:
- Start an embedded runtime with `AgentBuilder`, `TimelineStoreBinding`, and `EmbeddedHost::start(&builder)` (or `EmbeddedHost::start_with(&builder, |root, builtins| ...)` to register Rust builtin modules); always await `host.close().await` on shutdown.
- Custom `TimelineStore` implementations validate unpublished tails with `scope.validate_tails()?`, delegate queries to `dim_agent_runtime::evaluate_store_query`, and invoke `PublishCallback` only after durable atomic commit.
- Attach permissions with `ToolDefinition::with_risk(ToolRisk::...)`, and run compile-time checked queries with `host.agent().query_scalar` (`TypedQuery::count` / `exists` / `characters`) or `query_rows` (`TypedQuery::events` / `grouped_count` with `QueryPage`). Extension event `type` and `name` must be non-empty without `/` or `*` and outside reserved core domains (`QueryFilter` matches `"kind"` as `"<type>/<name>"`, or `"type"` / `"name"` / `"data.<field>"`).

## Contributing to Dim

Before modifying Dim's core runtime, App Server, or CLI:
- Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) for workflow, isolated-home testing, comment discipline, and PR gates.
- Core runtime invariants (single ownership tree, Timeline sequence causality, non-blocking Dispatcher handlers, rebuildable state, pure cross-language data faces, trust boundaries) live in [Architecture Rules](docs/rules/architecture.md) and [Decisions Ledger](docs/decisions/README.md).
- Inspect live workspace assembly and dependency graphs with `cargo run --locked -p xtask -- graph`.

## Package Type & Schema Contracts

- `dimcode/plugin` ([npm/plugin.d.ts](npm/plugin.d.ts)) · `dimcode/branch-services` ([npm/branch-services.d.ts](npm/branch-services.d.ts)) · `dimcode/ui` ([npm/ui.d.ts](npm/ui.d.ts)) · `dimcode/client-protocol` ([npm/client-protocol.d.ts](npm/client-protocol.d.ts)) · `dimcode/acp` ([npm/acp.d.ts](npm/acp.d.ts))
- Local JSON Schemas: [dim-plugin.schema.json](npm/schemas/dim-plugin.schema.json) · [hooks.schema.json](npm/schemas/hooks.schema.json)
