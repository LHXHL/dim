# TypeScript Runtime Plugins & Web UI Panels

Build executable TypeScript/JavaScript (Node) plugins—tools, Web UI panels, typed `settings`, `pluginFiles`, `hooksService` callbacks, and Session/management RPC methods. For static skills/hooks/compat packs use [Declarative & compat packs](declarative-and-compat.md); for replacing built-in slots use [Built-in slot replacement](slot-replacement.md); read [Core plugin rules](plugin-rules.md) for scope, reload, and storage rules.

## Anatomy

```mermaid
flowchart LR
  Manifest["dim-plugin.json (code.entry, code.inject, optional ui)"]
  Manifest --> Process["index.ts — process scope (partRegistry, settings, pluginFiles, hooksService)"]
  Process -->|partRegistry.registerDefinition| Session["Session part (toolRegistry, sessionMethods, submitChecks, guideEntries, uiResources)"]
  Manifest -.->|declarative ui block| Panel["ui/panel.js in ShadowRoot (dimcode/ui) -> calls declared sessionMethods"]
```

Check `ProcessServices`, `SessionServices`, and `BranchServices` in `dimcode/branch-services` (`branch-services.d.ts`) for every service interface and thrown error union. `code.inject` in `dim-plugin.json` accepts required `process` services only (use `ctx.get(...)` for optional reads). Set `"dependencies": "npm"` in `dim-plugin.json` (with both `package.json` and `package-lock.json`) so `dimcode plugin install` installs npm dependencies automatically.

## Part 1: Minimal Tool Plugin (Common Path)

```sh
export DIMCODE_HOME=/tmp/dim-tool-dev   # isolated home; never touch ~/.dimcode
dimcode runtime install node
dimcode plugin init ./echo-tool --template tool
cd ./echo-tool && npm install && npm install -D dimcode@npm:dimcode-alpha@alpha typescript
npx tsc --noEmit && dimcode plugin check .
```

Expected output from `dimcode plugin check .`:

```text
Checking . ...
  manifest   ok  name="echo-tool" (code)
Check passed: 0 errors, 0 warnings.
```

Minimal `index.ts` registering one Session tool:

```ts
import { definePlugin } from '@arcships/rutis'
import type {
  ProcessContext, ProcessPluginSpec,
  SessionContext, SessionPluginSpec, ToolCall, ToolResult,
} from 'dimcode/plugin'

const toolsPart = definePlugin({
  name: 'EchoTools',
  inject: ['toolRegistry'],
  async apply(ctx: SessionContext) {
    await ctx.use('toolRegistry').register(
      {
        name: 'echo_text',
        description: 'Echo input text',
        source: 'extension',
        risk: 'session', // read_filesystem | write_filesystem | execute_process | network | session
        inputSchema: {
          type: 'object',
          properties: { text: { type: 'string' } },
          required: ['text'],
          additionalProperties: false,
        },
      },
      async (call: ToolCall): Promise<ToolResult> => {
        if (typeof call.arguments.text !== 'string') {
          return { content: 'text must be a string', isError: true }
        }
        return { content: call.arguments.text } // only `content` is model-facing
      },
    )
  },
} satisfies SessionPluginSpec)

export default definePlugin({
  name: 'EchoTool',
  inject: ['partRegistry'],
  async apply(ctx: ProcessContext) {
    await ctx.use('partRegistry').registerDefinition('session', 'EchoTools', toolsPart)
  },
} satisfies ProcessPluginSpec)
```

Install with `dimcode plugin install "$PWD"`, reload edits with `dimcode plugin reload echo-tool`, and inspect plugin logs in `$DIMCODE_HOME/rust/daemon.log`. Inside a chat turn, the agent uses the **in-session `plugin` tool**: `install <path>`, `reload <name>`, `config <name>`, `list`.

## Part 2: Web UI Panel (`dimcode/ui`)

Scaffold with `dimcode plugin init ./notes-ui --template ui`. Declare `"ui"` in `dim-plugin.json` (`entry` resolves relative to `ui.root`) so the host manages panel registration—do **not** also call `uiExtensions.register` in `index.ts` for the same plugin name.

In `sessionMethods.register(namespace, declarations, handler)`, each `MethodDecl.name` **must equal `namespace` or start with `<namespace>.`** (bare `'status'` under `'notes_ui'` is rejected):

```ts
// Backend Session part (`inject: ['sessionMethods']`)
await ctx.use('sessionMethods').register(
  'notes_ui',
  [{ name: 'notes_ui.status', mutating: false, interruption: 'report', progress: false }],
  async (_call) => ({ kind: 'value', value: { ok: true } }),
)
```

`ui/panel.js` runs in a **browser `ShadowRoot`** as plain ES module JavaScript (no TypeScript syntax):

```js
// Browser ShadowRoot (`import type { PanelModule } from 'dimcode/ui'`)
export function mount(root, context) {
  context.methods['notes_ui.status']({}) // pass {}; host injects bound sessionId/branchId
    .then(reply => { if (!context.signal.aborted) root.textContent = JSON.stringify(reply) })
  return () => { root.textContent = '' } // host aborts context.signal before calling cleanup
}
```

To serve a host file to a panel, resolve an authorized absolute path with `fileStorage.rootPath({ root: 'workspace' })`, call `uiResources.publishFile({ path, mediaType })` in a Session part, return the `{ sessionId, id }` `ResourceRef` from a declared Session method, declare `"resources"` in `ui.panels[].requires`, and convert it with `context.services.resources.url(ref)`. (Relative `pluginFiles` paths are rejected with `invalid_params`.)

## Part 3: Advanced Capabilities (Add Only When Needed)

Request payloads are single typed objects (`{}` when empty); callbacks and cancellation signals are trailing arguments. Pass `() => cancelled` inside `ToolExecute` (`Promise<void>`) and pass `() => new Promise<void>(() => {})` when uncancellable—never `() => {}`.

- **Typed settings & write-only secrets (`inject: ['settings']`):** call `const source = await settings.register({ source: 'my-plugin', userFile: 'my-plugin.json', userOnly: ['/apiToken'], schema: { type: 'object', properties: { apiToken: { type: 'string', default: '', writeOnly: true } }, additionalProperties: false } })`, then `await settings.read({ source, scope: 'user' }, () => cancelled)`. `writeOnly: true` + `userOnly` keeps secrets out of project config and `plugin config` output.
- **Concurrent plugin files (`inject: ['pluginFiles']`):** `withLock({ name }, fn)` locks UTF-8 text (up to 16 MiB); returning `{ text, value }` writes atomically, omitting `text` (`return { value }`) reads without writing, and returning `null` writes nothing. For binary payloads over the 8 MiB `replaceBytes`/`readBytes` cap, stream via `pluginFiles.write({ name }, source)` returning `null` at EOF—always on a separate filename from `withLock`.
- **In-process hook callbacks (`inject: ['hooksService']`):** `hooksService.registerCallback({ plugin, event, matcher, onFailure }, async (event, cancelled) => ({ decision, additionalContext }))` supports `PreToolUse`, `PostToolUse`, `SessionStart`, and `Stop` (auto-unregistered on reload/disable; `cancelled` is already `() => Promise<void>`; `decision` accepts `'allow' | 'approve'`, `'deny' | 'block'`, `'ask'`, `'defer'`).
- **Prompt gates & guides (`session` scope):** use `submitChecks` to block/enrich user prompts before a turn starts; use `guideEntries` to append Session instructions.
- **Sessions vs store (`process` scope):** prefer `sessions` for Session operations; use `store` only for storage reports or catalog maintenance.

## Troubleshooting

| Symptom or code | Stage | Cause & fix |
| --- | --- | --- |
| `ERROR [outside_instance_scope]` in `plugin check` | Static | Put a `session` or `branch` service in `dim-plugin.json` `code.inject`. Inject `"partRegistry"` and call `partRegistry.registerDefinition('session' \| 'branch', ...)`. |
| `WARN [rutis_version_mismatch]` in `plugin check` | Static | `package.json` used a range (`^`/`~`) or mismatched `@arcships/rutis` version. Pin to the exact version in [SKILL.md](../SKILL.md). |
| `ERROR [invalid_ui_placement \| invalid_ui_requires \| invalid_ui_method_name]` | Static | Panel `placement` must be `"session-panel"`, capabilities must come from `PanelCapability`, and method names must be dot-separated lowercase (`foo.bar`). |
| `pending` with `waitingFor` in `plugin list` | Load | Missing upstream service or Node runtime disabled. Run `dimcode runtime install node` and check `code.inject`. |
| `PluginFileError` `versioned_text_not_raw` or `raw_file_not_versioned_text` | Runtime | Mixed `pluginFiles.withLock` and raw-byte methods on one filename. Use distinct filenames or call `pluginFiles.remove` first. |
| Service call immediately throws `cancelled` | Runtime | Passed `() => {}` as `CancelSignal` (resolves immediately). Pass `() => cancelled` in tools or `() => new Promise<void>(() => {})` when uncancellable. |
| Edits in a sibling `.ts` helper do not update on `reload <name>` | Runtime | Shared Node reload re-imports `index.ts` only. Keep hot-edited code in `index.ts`, or set `"isolated": true` under `dim-plugin.json` `code`. |
