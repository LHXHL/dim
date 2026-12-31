# Adaptation Patterns & Real Failure Modes

Every pattern below preserves a **zero-invasive single-repo multi-host layout**: upstream source files stay unchanged (`git status --short` lists only `dim-plugin.json` and `dim/` for declarative packs and zero-dependency TypeScript adapters, plus root `package.json` and `package-lock.json` only when `"dependencies": "npm"` is needed for third-party npm packages), so the same additive commit serves both a maintained fork and a clean upstream PR.

```text
upstream-repo/
  LICENSE                  preserved verbatim
  lib/ or src/             reused directly without modification
  skills/                  reused directly when SKILL.md format already matches
  dim-plugin.json          added at package root
  dim/                     all Dim-specific glue (hooks.json, mcp.json, index.ts, ui/)
```

When `dimcode` is installed in `devDependencies`, point `$schema` in `dim-plugin.json` and `dim/hooks.json` to the version-pinned local files (`./node_modules/dimcode/schemas/dim-plugin.schema.json` and `./node_modules/dimcode/schemas/hooks.schema.json`). Omit `$schema` in zero-dependency declarative packs rather than pointing at an unpinned remote branch URL.

## Pattern 1: Stateless Guardrail (Declarative Hook + Skill)

Use when the upstream plugin inspects tool calls or files without needing resident daemon state. No Node runtime or `package.json` changes are required unless the hook script itself invokes Node.

`dim-plugin.json`:

```json
{
  "name": "cc-safety-net",
  "version": "0.1.0",
  "description": "Block destructive shell commands and secret file reads via PreToolUse hooks.",
  "skills": "skills",
  "hooks": "dim/hooks.json"
}
```

`dim/hooks.json` (prefix plugin scripts with `$DIM_PLUGIN_ROOT`, set `"onFailure": "block"` on security guardrails, and exit `2` to block intentionally):

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "exec|execute|read|write|edit",
        "hooks": [
          {
            "type": "command",
            "command": "node \"$DIM_PLUGIN_ROOT/dim/hook.mjs\"",
            "onFailure": "block",
            "timeout": 10
          }
        ]
      }
    ]
  }
}
```

- When a repo also ships `.claude-plugin/plugin.json` or `.codex-plugin/plugin.json`, `dimcode plugin install "$PWD"` fails with `directory contains both dim-plugin.json and a Codex/Claude manifest; pass --format native or --format compat`. Pass `--format native` to load `dim-plugin.json`.
- Dim enforces `disable-model-invocation: true` in `SKILL.md` frontmatter strictly: those skills stay hidden from model prompts while remaining available to operators via `/skill:<name>`.

## Pattern 2: Pure Logic Tools, Workspace Containment & Declarative Settings

Use when the upstream plugin exposes domain tools or wraps configuration in a foreign host's pseudo-UI:

- Import the upstream core module directly from `dim/index.ts` instead of copying its logic.
- Confine workspace file paths with `fileStorage.resolve` (passing `{ path, cwd, workspace }`, not `{ root }`):

```ts
const resolved = await fileStorage.resolve({
  path: rawPath,
  cwd: call.config.cwd,
  workspace: call.config.cwd,
})
if (!resolved.workspace) return { content: `path escapes workspace: ${rawPath}`, isError: true }
```

- Collapse foreign settings dialogs into `settings.register({ source, userFile, schema })`, test them directly from the CLI with `dimcode settings list`, `dimcode settings get <source>`, and `dimcode settings set <source> <file>`, and subscribe to live edits with `ctx.on(\`settings/${source}\`, ...)`.
- Keep prompt-scope separation explicit: use `guideEntries` in **`session`** scope for dynamic Session instructions; use `promptSources` (`session` scope) together with `prompt.configure` (**`branch`** scope) only when replacing or reloading prompt sources. Injecting `prompt` in a `session` part fails with `outside_instance_scope`.
- Enforce strict JSON Schema on every registered tool `inputSchema`: top-level `type: "object"` with `additionalProperties: false`, no top-level `oneOf` / `anyOf` / `allOf` / `enum` / `const` / `not`, no mixing `type` with combinators, and no boolean `required` inside individual property objects.

## Pattern 3: Non-npm Repos (`pnpm` / `bun` / `yarn`) & Zero-Dependency TypeScript Adapters

Dim's Node plugin runtime (`session-node` and isolated `iso-node-*`) resolves bare `@arcships/rutis` and `@arcships/rutis/*` imports from the host runtime automatically whenever the plugin does not ship its own `node_modules/@arcships/rutis` (without exposing unrelated host dependencies).

- **Declarative packs and zero-dependency TypeScript `"code"` adapters:** import `definePlugin` directly from `'@arcships/rutis'` with **no** `package.json` edits, **no** `package-lock.json`, and **no** `"dependencies": "npm"`, leaving `pnpm-lock.yaml` / `bun.lock` / lockfile-free upstream repos 100% untouched. Do not hardcode private internal runtime symbols (`Symbol.for('rutis.leaf-plugin')`).
- **Adapters requiring third-party npm packages:** declare `"dependencies": "npm"` in `dim-plugin.json` with root `package.json` and `package-lock.json` (Git installs run `npm ci --ignore-scripts --omit=dev`). If a plugin also pins `@arcships/rutis` in its own `package.json`, match the exact version in [../../plugin-authoring/SKILL.md](../../plugin-authoring/SKILL.md).

## Pattern 4: Third-Party npm Dependencies + Declarative MCP Server

Use when the upstream repository already ships a standard stdio MCP server with `package.json` + `package-lock.json`:

`dim-plugin.json`:

```json
{
  "name": "example-mcp",
  "version": "1.0.0",
  "description": "Connect an upstream stdio MCP server cleanly inside Dim.",
  "dependencies": "npm",
  "mcp": "dim/mcp.json"
}
```

`dim/mcp.json`:

```json
{
  "mcpServers": {
    "server": {
      "command": "node",
      "args": ["src/mcp.js"],
      "cwd": "."
    }
  }
}
```

- **Local path vs Git install dependency behavior:** installing via `https://` Git runs locked `npm ci --ignore-scripts` automatically when `"dependencies": "npm"` is set. Installing from a local directory (`dimcode plugin install "$PWD"`) runs in-place without running `npm ci`, so run `npm ci --ignore-scripts` locally first.
- **Confinement & direct CLI probe:** `cwd` must resolve inside the plugin root (`"."` is safest). Probe discovered tools directly with `dimcode mcp list` and `dimcode mcp test <plugin>:<server>` (no model config required). Inside live Sessions, MCP discovery runs asynchronously after publication, and `dimcode plugin disable <name>` tears down the child process cleanly.

## Pattern 5: Functional Web UI Panel + Shared Backend State

Use only for genuine new display/interaction surfaces (category 4 UI), never for simple settings forms:

- Declare `"ui"` v1 in `dim-plugin.json` (`placement: "session-panel"`, `root: "dim/ui"`, `entry: "panel.js"`, explicit `requires` and `methods`). The host auto-registers declared panels—calling `uiExtensions.register` again in `dim/index.ts` conflicts with manifest registration.
- Expose backend logic through both `sessionMethods` (for Web panels) and `toolRegistry` (for CLI/TUI and agent turns) backed by one `pluginFiles.withLock` file so state survives `dimcode plugin reload <name>` across clients.
- Read the active session ID directly from `call.params.sessionId` in `sessionMethods` and `call.sessionId` in `toolRegistry`—never call `ctx.use('sessionLifecycle').identity()` (only `BranchLifecycle` exposes `.identity()`):

```ts
await ctx.use('sessionMethods').register(
  'canvas',
  [{ name: 'canvas.get', mutating: false, interruption: 'report', progress: false }],
  async (call) => {
    const params = call.params && typeof call.params === 'object' ? (call.params as Record<string, unknown>) : {}
    if (typeof params.sessionId !== 'string') return { code: 'invalid_params', message: 'sessionId is required' }
    const data = await pluginFiles.withLock({ name: 'canvas-state.json' }, (text) => ({ value: text ? JSON.parse(text) : {} }))
    return { kind: 'value', value: data }
  },
)
```

## Real Failure Modes & Fixes

| Observed symptom or error | Cause | Fix |
| --- | --- | --- |
| `directory contains both dim-plugin.json and a Codex/Claude manifest` | Multi-host repo also has `.claude-plugin/` or `.codex-plugin/` | Pass `--format native` on `dimcode plugin install` |
| `Cannot find package '<third-party-pkg>'` on load | Code plugin imports a third-party npm package without `"dependencies": "npm"` + `package-lock.json` (host runtime resolves `@arcships/rutis` only) | Declare the package in `package.json` `dependencies`, commit `package-lock.json`, set `"dependencies": "npm"`, and run `npm ci --ignore-scripts` locally |
| MCP server registers in `mcp list` but exposes 0 tools locally | Local path install skips `npm ci`, leaving `node_modules` missing, or turn queried before async discovery | Run `npm ci --ignore-scripts` locally and probe with `dimcode mcp test <plugin>:<server>` |
| `Plugin acquisition failed (RPC -32000, acquire_failed)` with `--ref <40-char-sha>` | Dim acquires Git plugins via `git clone --branch <ref>`, which rejects raw commit SHAs | Pin `--ref` to an immutable Git tag or branch name (record commit SHA separately for audit) |
| `unknown_method` or missing `sessionId` inside `sessionMethods` | Called `sessionLifecycle.identity()` or omitted `<namespace>.` prefix in method names | Read `call.params.sessionId` directly and prefix every method with `<namespace>.` |
| `ERROR [outside_instance_scope]` on `prompt` or `toolRegistry` | Injected a `branch`/`session` service in the wrong scope | Register `session` parts (`guideEntries`, `toolRegistry`) and `branch` parts (`prompt`) via `partRegistry.registerDefinition` |
| State disappears after `dimcode plugin reload <name>` | Kept session state in a module-level `Map` | Persist state via `pluginFiles.withLock` (UTF-8 JSON) or `settings` |
