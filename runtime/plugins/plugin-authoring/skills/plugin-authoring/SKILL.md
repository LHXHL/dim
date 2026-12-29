---
name: plugin-authoring
description: Write a TypeScript Dim plugin that adds tools, settings, prompts, submit checks, methods, or Web UI panels, then install and reload it with the `plugin` tool. Use when asked to write, create, change or install a Dim plugin or a new agent tool.
---

# Writing a Dim plugin

A plugin is a directory. Dim loads its code in its Node runtime; you install it with the
`plugin` tool and reload it after each edit, without restarting Dim.

## Layout

```
echo-plugin/
  dim-plugin.json    the manifest
  index.ts           the entry module (TypeScript, loaded as is; no build step)
  package.json       pins the rutis SDK and optional dimcode type packages
  node_modules/      from `npm install`
```

`dim-plugin.json`:

```json
{
  "name": "echo-plugin",
  "description": "Adds the echo tool",
  "code": { "entry": "index.ts", "inject": ["partRegistry", "settings"] }
}
```

- `name`: the plugin's name. Installing a plugin with the name of an existing one replaces it, so
  pick a new name.
- `code.entry`: the entry file, relative to the directory. It always runs in **`process`** scope.
- `code.inject`: every `process`-scope service the entry's default export injects, matching its
  `inject` array. Services in `session` or `branch` scope must be consumed inside a part registered
  via `partRegistry.registerDefinition(scope, name, part)`.

`package.json` (the SDK version must be exactly the one Dim runs):

```json
{
  "name": "echo-plugin",
  "private": true,
  "type": "module",
  "dependencies": { "@arcships/rutis": "0.26.0" }
}
```

Run `npm install` in the directory before installing the plugin.

## Scope & Extension-Point Matrix

`dimcode/plugin` exports scope-partitioned structural types (`ProcessServices`, `SessionServices`,
`BranchServices`, `ProcessContext`, `SessionContext`, `BranchContext`, `ProcessPluginSpec`,
`SessionPluginSpec`, `BranchPluginSpec`) with zero runtime overhead:

| Scope | Where it runs | Common services |
| --- | --- | --- |
| `process` | Default export of `code.entry` | `partRegistry`, `settings`, `managementMethods`, `pluginFiles`, `store`, `uiExtensions`, `sessions`, `sessionFiles`, `fileStorage`, `toolchains`, `execShellSettings`, `credentialVariables` |
| `session` | `partRegistry.registerDefinition('session', ...)` | `toolRegistry`, `sessionMethods`, `submitChecks`, `promptSources`, `guideEntries`, `sessionLanguage`, `uiResources`, `permissionRules` |
| `branch` | `partRegistry.registerDefinition('branch', ...)` | `prompt`, `inputQueue`, `agentLoop`, `contextPreparation`, `branchLine`, `modelProvider`, `shellSession` |

If `code.inject` names a `session` or `branch` service, plugin loading fails with an error
directing you to inject `"partRegistry"` and register a part in that scope.

## Recipe 1: Tool + Settings

```ts
import { definePlugin } from '@arcships/rutis'
import type {
  ProcessContext,
  ProcessPluginSpec,
  ProcessServices,
  SessionContext,
  SessionPluginSpec,
  SourceId,
  ToolCall,
  ToolResult,
} from 'dimcode/plugin'

const settingsDeclaration = {
  source: 'echo-plugin',
  userFile: 'echo-plugin.json',
  schema: {
    type: 'object',
    properties: { prefix: { type: 'string', default: '' } },
    additionalProperties: false,
  },
}

const toolsPart = (source: SourceId, settings: ProcessServices['settings']) =>
  definePlugin({
    name: 'EchoTools',
    inject: ['toolRegistry'],
    async apply(ctx: SessionContext) {
      await ctx.use('toolRegistry').register(
        {
          name: 'echo',
          description: 'Echo the given text',
          source: 'extension',
          risk: 'session',
          inputSchema: {
            type: 'object',
            properties: { text: { type: 'string' } },
            required: ['text'],
            additionalProperties: false,
          },
        },
        async (call: ToolCall, cancelled: Promise<void>): Promise<ToolResult> => {
          const text = call.arguments.text
          if (typeof text !== 'string') {
            return { content: 'text must be a string', isError: true }
          }
          const doc = await settings.read({ source, scope: 'user' }, () => cancelled)
          const prefix =
            typeof doc === 'object' && doc !== null && !Array.isArray(doc) && typeof doc.prefix === 'string'
              ? doc.prefix
              : ''
          return { content: prefix + text }
        },
      )
    },
  } satisfies SessionPluginSpec)

export default definePlugin({
  name: 'EchoPlugin',
  inject: ['partRegistry', 'settings'],
  async apply(ctx: ProcessContext) {
    const settings = ctx.use('settings')
    const source = await settings.register(settingsDeclaration)
    await ctx.use('partRegistry').registerDefinition('session', 'EchoTools', toolsPart(source, settings))
  },
} satisfies ProcessPluginSpec)
```

## Recipe 2: Prompt Guide + Submit Check

```ts
import { definePlugin } from '@arcships/rutis'
import type {
  ProcessContext,
  ProcessPluginSpec,
  SessionContext,
  SessionPluginSpec,
} from 'dimcode/plugin'

const guidePart = definePlugin({
  name: 'PolicyGuide',
  inject: ['guideEntries'],
  async apply(ctx: SessionContext) {
    await ctx.use('guideEntries').register('session', {
      markers: ['policy-guide'],
      order: 100,
      text: 'Always explain destructive commands before running them.',
    })
  },
} satisfies SessionPluginSpec)

const submitCheckPart = definePlugin({
  name: 'PolicySubmitCheck',
  inject: ['submitChecks'],
  async apply(ctx: SessionContext) {
    await ctx.use('submitChecks').register('policy-check', async (request, _cancelled) => {
      const hasText = request.user?.content.some(
        block => block.type === 'text' && block.text.trim().length > 0,
      )
      if (!hasText) {
        return { kind: 'block', message: 'Empty prompts are not allowed.' }
      }
      return { kind: 'proceed', blocks: [], warnings: [] }
    })
  },
} satisfies SessionPluginSpec)

export default definePlugin({
  name: 'PolicyPlugin',
  inject: ['partRegistry'],
  async apply(ctx: ProcessContext) {
    const parts = ctx.use('partRegistry')
    await parts.registerDefinition('session', 'PolicySubmitCheck', submitCheckPart)
    await parts.registerDefinition('session', 'PolicyGuide', guidePart)
  },
} satisfies ProcessPluginSpec)
```

## Recipe 3: Session / Management Methods + Web UI Panel (`dimcode/ui`)

All cross-language service methods take a single typed request object (empty requests take `{}`).
`uiExtensions.register` requires an **absolute** `package.root` path (matching the `ui` folder):

```ts
import { fileURLToPath } from 'node:url'
import { definePlugin } from '@arcships/rutis'
import type {
  MethodCall,
  MethodReply,
  ProcessContext,
  ProcessPluginSpec,
  SessionContext,
  SessionMethodCall,
  SessionMethodReply,
  SessionPluginSpec,
} from 'dimcode/plugin'

const sessionMethodsPart = definePlugin({
  name: 'NotesSessionMethods',
  inject: ['sessionMethods'],
  async apply(ctx: SessionContext) {
    await ctx.use('sessionMethods').register(
      'notes',
      [{ name: 'notes.ping', mutating: false, interruption: 'report', progress: false }],
      async (call: SessionMethodCall): Promise<SessionMethodReply> => ({
        kind: 'value',
        value: { sessionId: call.params.sessionId, ok: true },
      }),
    )
  },
} satisfies SessionPluginSpec)

export default definePlugin({
  name: 'NotesPlugin',
  inject: ['partRegistry', 'managementMethods', 'store', 'uiExtensions'],
  async apply(ctx: ProcessContext) {
    const store = ctx.use('store')
    await ctx.use('managementMethods').register(
      'notes',
      [{ name: 'notes.storage', mutating: false, interruption: 'report', progress: false }],
      async (_call: MethodCall): Promise<MethodReply> => {
        const report = await store.storageReport({})
        return {
          kind: 'value',
          value: {
            databaseBytes: report.databaseBytes,
            walBytes: report.walBytes,
            reclaimableBytes: report.reclaimableBytes,
          },
        }
      },
    )
    const uiRoot = fileURLToPath(new URL('./ui', import.meta.url))
    await ctx.use('uiExtensions').register({
      plugin: 'notes-plugin',
      name: 'notes-plugin',
      package: {
        kind: 'supported',
        root: uiRoot,
        panels: [{
          id: 'notes-panel',
          title: { default: 'Notes' },
          entry: 'panel.js',
          placement: 'session-panel',
          requires: [],
          methods: [{ name: 'notes.ping', scope: 'session' }],
        }],
      },
    })
    await ctx.use('partRegistry').registerDefinition('session', 'NotesSessionMethods', sessionMethodsPart)
  },
} satisfies ProcessPluginSpec)
```

Also declare a version-1 `"ui"` manifest in `dim-plugin.json` when shipping a content-managed UI bundle:

```json
{
  "ui": {
    "version": 1,
    "root": "ui",
    "panels": [{
      "id": "notes-panel",
      "title": { "default": "Notes" },
      "entry": "panel.js",
      "placement": "session-panel",
      "requires": [],
      "methods": [{ "name": "notes.ping", "scope": "session" }]
    }]
  }
}
```

Ship plain JavaScript in `ui/panel.js` (no TypeScript syntax) and pass `{}` so the host injects the bound Session ID:

```js
export function mount(root, context) {
  context.methods['notes.ping']({})
    .then(reply => { root.textContent = JSON.stringify(reply) })
  return () => { root.textContent = '' }
}
```

## Runtime & Slot Replacement

- **Node / Python runtime:** run `dimcode runtime install node` (or `python`) to acquire the runtime and persist `auto=on` across daemon restarts. Use `dimcode runtime enable <name>` or `dimcode runtime disable <name>` as explicit aliases for `dimcode runtime config <name> --auto on|off`.
- **Discovering & replacing built-in non-locked slots:** run `dimcode plugin slots` to list replaceable slots and required `provides`, scaffold with `dimcode plugin init <dir> --template slot --slot <SlotName>`, validate offline with `dimcode plugin check <dir>`, and install in one step with `dimcode plugin install <dir> --replace <SlotName>` (or switch candidates with `plugin enable <SlotName> --use <id>`).
- **`run_js` visibility:** `run_js` is active only in `ToolMode::Codemode` and is hidden in `ToolMode::Normal` (switch with `session.tool_mode.update`).

## Cross-Plugin Services, Payloads & Cancellation

- **Providing services:** call `ctx.provide(...)`, declare exported service keys in `code.provides` in `dim-plugin.json`, and type the default export with `ProcessPluginSpec<Config, ExtraServices>`.
- **Binary payloads:** use `Base64String` for binary data across the bridge.
- **Cancellation (`CancelSignal`):** in tool handlers pass `() => cancelled`; when an operation cannot be cancelled pass `() => new Promise<void>(() => {})` — never `() => {}`.

## Hooks (`hooks/hooks.json`, `hooks.registerRuntime` & `hooks.registerCallback`)

- Hook commands run with `cwd` set to the Session workspace. Prefix bundled scripts with `$DIM_PLUGIN_ROOT/` (bare `./` or `../` paths are rejected).
- Add `"$schema": "https://raw.githubusercontent.com/arcships/dim/main/npm/schemas/hooks.schema.json"` to `hooks/hooks.json` for editor validation and field completion.
- Default `onFailure` is `"continue"`; set `"onFailure": "block"` for security guardrails.
- From `PostToolUse`, emit `{"hookSpecificOutput":{"additionalContext":"..."}}` to attach model-visible context, register command documents dynamically via `hooks.registerRuntime`, or register in-process async callbacks via `hooks.registerCallback({ plugin, event, matcher, timeoutMs, onFailure }, async (event, cancelled) => ({ additionalContext }))` for `PreToolUse`, `PostToolUse`, `SessionStart`, and `Stop` (auto-unregistered on plugin reload/disable).
- Hook `additionalContext` above 16384 bytes is truncated on a UTF-8 character boundary with an explicit `[truncated by Dim: ...]` marker and a `WARN` log entry.

## Storage & Remote Environment Services

- **Sessions vs store:** prefer high-level `sessions` for Session operations; use low-level `store` for storage reports/maintenance.
- **Plugin files:** use `pluginFiles.withLock` for versioned text CAS updates; use `pluginFiles.write` / `pluginFiles.readBytes` for raw bytes.
- **Remote manifests:** `EnvManifestService` is exposed on the wire as `env@<target>`.

## Rules

- **Tools.** A tool name is 1–64 letters, digits, `_` or `-`, and must not be taken. `risk` is
  required: `read_filesystem`, `write_filesystem`, `execute_process`, `network` or `session`,
  whichever matches what the tool does; Permission decides each call by it. The handler gets
  `call.arguments` (validate them) and returns `{ content: string, isError?: boolean }`;
  `content` is the only text the model reads.
- **Settings** (optional). Register each source in the default export's `apply` with
  `settings.register(declaration)`: `source` (lowercase letters, digits, `-`, `_`), `userFile`
  (a file name), `schema` (JSON Schema with root `type: object` and `default` values), and
  optional `userOnly` JSON Pointers. Mark secrets with `"writeOnly": true` and list them in
  `userOnly` so `plugin config` never prints or writes them. `register` returns a `SourceId`
  (`{ instance, source }`); `read({ source, scope }, cancelled)` returns the stored document
  directly and rejects on error.
- **Single-request calls.** Every data-face method accepts one typed request object (use `{}`
  for empty requests such as `store.storageReport({})`). Do not pass positional arguments.
- **Lifetime.** Do no work at module top level besides imports and constants. Register in
  `apply`; registrations end when the plugin is reloaded, turned off or removed. Write
  diagnostics with `console.warn` / `console.error` (they go to Dim's log).
- **Reload** imports `index.ts` again but not modules it imports, so keep edited code in `index.ts`.

## Install, test, change

Use the `plugin` tool (`help <command>` shows details):

1. `install <path to the directory>`: `status` is `running` when loaded. On `failed`, read
   `error`, fix the code and run `reload <name>`. `pending` with `waitingFor` means a dependency
   or the Node runtime is not available yet.
2. New tools are offered on the next model request in this Session; call one to test it.
3. After editing, `reload <name>`.
4. `config <name>` shows Settings; `config <name> set <key> <value>` changes one.
5. `list` shows every plugin and its status; `disable <name>` turns one off; `remove <id>`
   uninstalls one.
