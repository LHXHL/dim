# Adaptation Patterns & Real Failure Modes

Every pattern below preserves a **zero-invasive single-repo multi-host layout**: upstream source files stay unchanged (`git status --short` lists only `dim-plugin.json` and `dim/` for declarative packs, plus root `package.json` and `package-lock.json` when `"dependencies": "npm"` is required), so the same additive commit serves both a maintained fork and a clean upstream PR.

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

## Pattern 3: Non-npm Repos (`pnpm` / `bun` / `yarn`) & Dependency Boundaries

Dim's Git installer supports `"dependencies": "npm"` only when both `package.json` and `package-lock.json` exist at the plugin root.

- **Declarative packs (`skills`, `hooks`, `mcp` with zero extra runtime packages):** require no `"dependencies"` field and no lockfile changes, so non-npm repos stay 100% untouched.
- **Executable TypeScript `"code"` plugins:** Dim's supported public contract is `import { definePlugin } from '@arcships/rutis'` pinned to the exact version in [../../plugin-authoring/SKILL.md](../../plugin-authoring/SKILL.md), declared in `package.json` `dependencies` (not `devDependencies`, because Git installs run `npm ci --ignore-scripts --omit=dev`), locked in `package-lock.json`, and enabled via `"dependencies": "npm"`. If an upstream non-npm repo refuses adding `package.json` / `package-lock.json` beside `pnpm-lock.yaml` or `bun.lock`, either stay on a declarative layer or host the thin Dim wrapper in a dedicated repository rather than hardcoding private internal runtime symbols (which bypass version checks and break silently on runtime upgrades).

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
| `Cannot find package '@arcships/rutis'` on load | Code plugin lacks `node_modules` or `"dependencies": "npm"` + `package-lock.json` | Pin `@arcships/rutis` per `plugin-authoring`, run `npm ci --ignore-scripts` locally, and set `"dependencies": "npm"` for Git installs |
| MCP server registers in `mcp list` but exposes 0 tools locally | Local path install skips `npm ci`, leaving `node_modules` missing, or turn queried before async discovery | Run `npm ci --ignore-scripts` locally and probe with `dimcode mcp test <plugin>:<server>` |
| `Plugin acquisition failed (RPC -32000, acquire_failed)` with `--ref <40-char-sha>` | Dim acquires Git plugins via `git clone --branch <ref>`, which rejects raw commit SHAs | Pin `--ref` to an immutable Git tag or branch name (record commit SHA separately for audit) |
| `unknown_method` or missing `sessionId` inside `sessionMethods` | Called `sessionLifecycle.identity()` or omitted `<namespace>.` prefix in method names | Read `call.params.sessionId` directly and prefix every method with `<namespace>.` |
| `ERROR [outside_instance_scope]` on `prompt` or `toolRegistry` | Injected a `branch`/`session` service in the wrong scope | Register `session` parts (`guideEntries`, `toolRegistry`) and `branch` parts (`prompt`) via `partRegistry.registerDefinition` |
| State disappears after `dimcode plugin reload <name>` | Kept session state in a module-level `Map` | Persist state via `pluginFiles.withLock` (UTF-8 JSON) or `settings` |
