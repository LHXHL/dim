# Core Plugin Rules

Five runtime rules that govern every Dim plugin.

## 1. Reload Resets Module Memory

On `reload <name>`, Dim disposes the running plugin generation and re-imports `index.ts`. Any state held in a module-level `Map` or variable is lost, and top-level I/O or timers leak across reloads.

- Do no I/O or background work at module top level—start work inside `apply` and register teardown with `ctx.effect(...)`.
- Store durable configuration in `settings` and persistent plugin data in `pluginFiles`.
- In the shared Node runtime, `reload <name>` re-imports `index.ts` only, not cached imported sibling modules—keep hot-edited code in `index.ts`, or set `"isolated": true` under `dim-plugin.json` `code` so reload restarts an isolated Node runtime.

## 2. Three Ownership Scopes (`process`, `Session`, `branch`)

`code.entry` always runs in **`process`** scope. Putting a `session` or `branch` service in `dim-plugin.json` `code.inject` fails at load (and fails `dimcode plugin check` offline with `outside_instance_scope` for checked scoped services).

| Scope | Registered where | Owns | Common services |
| --- | --- | --- | --- |
| **`process`** | Default export of `code.entry` | Cross-Session catalogs, plugin storage, hooks registration | `partRegistry`, `settings`, `pluginFiles`, `hooksService`, `sessions`, `fileStorage`, `managementMethods`, `uiExtensions` |
| **`session`** | `partRegistry.registerDefinition('session', ...)` | One identity, workspace, permission ceiling, toolset, UI surface | `toolRegistry`, `sessionMethods`, `submitChecks`, `promptSources`, `guideEntries`, `uiResources`, `permissionRules` |
| **`branch`** | `partRegistry.registerDefinition('branch', ...)` | One Timeline line of action | `prompt`, `inputQueue`, `agentLoop`, `branchLine`, `modelProvider`, `shellSession` |

Branches share their enclosing Session's identity, workspace, tools, and permissions, and cannot call sibling branches directly. Need a separate permission or tool profile? Start a new Session.

## 3. Separate Storage Carriers (`settings` vs `pluginFiles`)

`pluginFiles` stores versioned UTF-8 text and raw binary bytes in **incompatible on-disk formats per filename**. Mixing them on the same filename fails:
- Calling raw methods (`readBytes`, `replaceBytes`, `read`, `write`) on a `withLock` file throws `PluginFileError` `versioned_text_not_raw`.
- Calling `withLock` on a raw file throws `PluginFileError` `raw_file_not_versioned_text`.

| Data kind | Carrier | Notes |
| --- | --- | --- |
| User preferences or write-only secrets | `settings` (`register` + `read`) | JSON Schema defaults, `plugin config` CLI, `userOnly` + `writeOnly` hides secrets |
| Concurrent read-modify-write UTF-8 text (JSON index, Markdown) | `pluginFiles.withLock` (up to 16 MiB) | Host lock prevents concurrent clobbering |
| Binary blobs / attachments | `pluginFiles.replaceBytes` / `readBytes` (up to 8 MiB) or `pluginFiles.write` / `read` (streamed/ranged) | Always use a distinct filename from `withLock` files (or call `pluginFiles.remove` before switching) |
| Transient progress or status | Memory or `sessionMethods.progress` | Observe Session bus events via `ctx.on(\`session/${sessionId}\`, ...)` |

## 4. `ToolResult.content` vs `structuredContent`

- `ToolResult.content` (and adopted inputs) is the model-facing channel. Put every handle, ID, cursor, and error detail the model needs on later turns directly in `content`.
- Reserve `structuredContent` for persistence, UI rendering, and internal logic—never rely on `structuredContent` to pass data to the model.

## 5. Project-Scoped Enablement & Reload Scope

- **Project-scoped entries start disabled:** executable or external entries from workspace/project files (`.dimcode/hooks.json`, project MCP servers, workspace packs) start disabled regardless of flags inside the repo file. Enablement lives strictly in user-local config keyed by canonical workspace and entry ID.
- **Approval vs configured commands:** Approval/Permission gates agent-decided tool calls only; once a user enables a project hook or MCP server locally, configured commands run without per-call approval prompts.
- **Business vs structural updates:** editing business config (providers, hooks, MCP entries, skills, `settings` values) updates owner state with **no plugin or Session reload**. Structural changes (enabling, disabling, reloading plugin code, or replacing a slot) reload dependent plugin generations and may cancel in-flight turns.
