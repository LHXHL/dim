---
name: plugin-authoring
description: Author, validate, install, reload, and debug Dim plugins—declarative skills/hooks/MCP packs, Claude Code/Codex compatibility packs, TypeScript tools/settings/callbacks, Web UI panels, and built-in slot replacements—using only an installed Dim runtime without Dim's source repository.
---

# Dim Plugin Authoring

Read the guide that matches the task:

| Task | Reference |
| --- | --- |
| Core plugin rules (reload lifetime, 3 scopes, `pluginFiles`, `ToolResult.content`, project enablement) | [references/plugin-rules.md](references/plugin-rules.md) |
| Declarative skills, `hooks/hooks.json`, MCP config, or porting `.claude-plugin` / `.codex-plugin` packs | [references/declarative-and-compat.md](references/declarative-and-compat.md) |
| TypeScript plugins (tools, settings, `pluginFiles`, `hooksService` callbacks, methods) & Web UI panels | [references/runtime-plugins-and-ui.md](references/runtime-plugins-and-ui.md) |
| Replacing a built-in non-locked runtime slot (advanced) | [references/slot-replacement.md](references/slot-replacement.md) |
| Evaluating and porting third-party external plugin repos (non-invasive layout, license gate, upstream PR) | [../plugin-porting/SKILL.md](../plugin-porting/SKILL.md) |

## Self-Contained Dev & Debug Loop (No Source Repo Needed)

Use this workflow whether you are Dim running in a session or a third-party coding agent working on a user machine with only an installed `dimcode` CLI. Always isolate state with `DIMCODE_HOME` so `~/.dimcode` stays untouched.

```sh
export DIMCODE_HOME=/tmp/dim-dev-home
dimcode runtime install node                      # enables Node runtime (persists auto=on)
dimcode plugin init ./my-plugin --template tool   # templates: tool | ui | pack | slot
cd ./my-plugin && npm install
dimcode plugin check . --json                     # offline manifest, scope, hook, UI & version check
dimcode plugin install "$PWD"
dimcode plugin list
```

### Inspecting Exact Interfaces & Debugging at Runtime

- **TypeScript declarations & JSON Schemas:** read directly from the installed `dimcode` npm package (`./node_modules/dimcode/` or `$(npm root -g)/dimcode/`):
  - `dimcode/plugin` (`plugin.d.ts`) — `ProcessContext`, `SessionContext`, `BranchContext`, plugin specs, `CancelSignal`, `RemoteTargetServices`
  - `dimcode/branch-services` (`branch-services.d.ts`) — complete `ProcessServices`, `SessionServices`, `BranchServices` interfaces and thrown error unions
  - `dimcode/ui` (`ui.d.ts`) — browser `ShadowRoot` `PanelModule`, `PanelContext`, `PanelCapability`
  - `./node_modules/dimcode/schemas/dim-plugin.schema.json` and `./node_modules/dimcode/schemas/hooks.schema.json`
- **Live runtime introspection:** `dimcode plugin list`, `dimcode plugin inspect <path|id> --json`, `dimcode plugin slots --json`, `dimcode --help`.
- **Hot reload & smoke test:** after editing `index.ts` or `ui/panel.js`, run `dimcode plugin reload <name>`. For a non-interactive smoke test, run `dimcode --home /tmp/dim-dev-home --model-config /abs/path/model.json --prompt "..."`.
- **Runtime logs:** `console.warn` / `console.error` from your plugin and daemon load errors are written to **`$DIMCODE_HOME/rust/daemon.log`**.

## Package Pinning (`package.json`)

Pin `@arcships/rutis` to the exact version Dim runs (`0.26.0`, no `^` or `~`). Add the aliased alpha package (`"dimcode": "npm:dimcode-alpha@alpha"`) and `typescript` to `devDependencies` so `import type ... from 'dimcode/plugin'`, local `$schema` validation, and `npx tsc --noEmit` resolve locally (`dimcode plugin init` also generates `tsconfig.json`):

```json
{
  "name": "my-plugin",
  "version": "0.1.0",
  "private": true,
  "type": "module",
  "dependencies": {
    "@arcships/rutis": "0.26.0"
  },
  "devDependencies": {
    "dimcode": "npm:dimcode-alpha@alpha",
    "typescript": "^5.9.3"
  }
}
```

## Host Shell CLI vs In-Session `plugin` Tool

| Surface | Where it runs | Commands |
| --- | --- | --- |
| **Host shell CLI** | Terminal (`dimcode ...`) | `dimcode plugin init <dir>`, `dimcode plugin check [dir] [--json]`, `dimcode plugin slots [--json]`, `dimcode plugin inspect <path\|id> [--json]`, `dimcode plugin install <path> [--replace <SLOT>] [--format native\|compat]`, `dimcode plugin enable <name> [--use <id\|builtin\|default>]`, `dimcode plugin reload <name>`, `dimcode plugin list`, `dimcode plugin remove <id\|name>` |
| **In-session `plugin` tool** | Agent chat turn (`help <command>`) | `install <path>`, `reload <name>`, `list`, `config <name>`, `config <name> set <key> <value>`, `disable <name>`, `remove <id>` |
