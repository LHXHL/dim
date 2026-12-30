# Declarative Extensions & Porting Compatibility Packs

Ship `SKILL.md` guides, `hooks/hooks.json` shell guardrails, MCP server entries, or port existing `.claude-plugin` / `.codex-plugin` packs without writing host code. For stateful tools, callbacks, or Web UI panels use [Runtime plugins & UI](runtime-plugins-and-ui.md); for replacing built-in slots use [Built-in slot replacement](slot-replacement.md).

## Execution & Trust Boundary

```mermaid
flowchart LR
  Proj["Project config (.dimcode/hooks.json, workspace pack)"] -->|Starts DISABLED| Gate["User-local enablement record"]
  User["User-installed plugin (dimcode plugin install)"] --> Gate
  Gate -->|Enabled| Skills["Skills catalog (model-loaded prompts)"]
  Gate -->|Enabled| Hooks["Hook runner (cwd = Session workspace, 16384 B cap)"]
  Gate -->|Enabled| MCP["MCP servers (isolated per Session)"]
```

## Quickstart: Native Declarative Pack

Run from your terminal with an isolated `DIMCODE_HOME` (never touch `~/.dimcode`):

```sh
export DIMCODE_HOME=/tmp/dim-pack-dev
dimcode plugin init ./guard-pack --template pack
dimcode plugin check ./guard-pack
```

Expected output:

```text
Checking ./guard-pack ...
  manifest   ok  name="guard-pack" (skills, hooks)
  hooks      ok  1 handler (PreToolUse, onFailure=block)
Check passed: 0 errors, 0 warnings.
```

Generated layout (no `node_modules` or build step):

```text
guard-pack/
  dim-plugin.json      declares "skills": "skills" and "hooks": "hooks/hooks.json"
  skills/SKILL.md      frontmatter (name, description) + markdown instructions
  hooks/hooks.json     command hooks prefixed with $DIM_PLUGIN_ROOT/scripts/...
  scripts/guard.sh     Unix hook script (executable)
  scripts/guard.ps1    Windows hook script (invoked via commandWindows)
```

Point `$schema` in `hooks/hooks.json` to the local package schema (built-in workspace tools are `read`, `write`, `edit`, `glob`, `grep`, `exec`, `exec_stop`, `request_resource_access`, plus `execute` in shell mode and `run_js` in codemode):

```json
{
  "$schema": "./node_modules/dimcode/schemas/hooks.schema.json",
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "exec|execute",
        "hooks": [
          {
            "type": "command",
            "command": "sh \"$DIM_PLUGIN_ROOT/scripts/guard.sh\"",
            "onFailure": "block",
            "timeout": 10
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "sh \"$DIM_PLUGIN_ROOT/scripts/annotate.sh\""
          }
        ]
      }
    ]
  }
}
```

To attach model-visible text from `PostToolUse`, write one JSON object to stdout:

```json
{"hookSpecificOutput":{"additionalContext":"Lint passed on modified files."}}
```

Install, inspect, and verify:

```sh
dimcode plugin install ./guard-pack
dimcode plugin inspect ./guard-pack --json
dimcode plugin list
```

## Porting a Claude Code or Codex Compatibility Pack

Dim can load `.claude-plugin/plugin.json` and `.codex-plugin/plugin.json` packs directly via `--format compat`. Pass the **package root** (not the `.claude-plugin` or `.codex-plugin` subdirectory):

```sh
# 1. Audit translated skills, hooks, and MCP entries before installing
dimcode plugin inspect ./existing-pack --json

# 2. Install in compatibility mode
dimcode plugin install ./existing-pack --format compat
dimcode plugin list
```

### Staying on `--format compat` vs Converting to Native `dim-plugin.json`

- **Keep `--format compat`** when sharing one repository across Claude Code/Codex and Dim and `dimcode plugin inspect` shows all required skills, hooks, and MCP servers translate cleanly.
- **Convert to native `dim-plugin.json`** when you need `commandWindows`, Web UI panels (`"ui"`), TypeScript runtime tools/callbacks, `settings`, or built-in slot replacement.
- **Hook vs runtime plugin:** keep stateless shell checks in `hooks/hooks.json` (no Node runtime required); switch to a TypeScript plugin (`hooksService.registerCallback` or `toolRegistry`) when you need persistent state (`pluginFiles.withLock`), Dim service calls, or in-process callbacks without subprocess startup overhead.

## Troubleshooting

| Symptom or code | Stage | Cause & fix |
| --- | --- | --- |
| `ERROR [invalid_relative_hook]` in `plugin check` | Static | Plugin hook command used bare `./script.sh` or `../script.sh`. Hook `cwd` is the Session workspace, not the plugin directory—prefix plugin scripts with `"$DIM_PLUGIN_ROOT/..."`. (In workspace `.dimcode/hooks.json`, `cwd` is already the workspace root.) |
| `WARN [unsupported_hook_event]` in `plugin check` | Static | Event name is outside the 8 supported events (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `PostToolUseFailure`, `Stop`, `Notification`). `plugin check` emits a warning (`Check passed: 0 errors, 1 warning`) and ignores unsupported events. |
| `".claude-plugin" is a plugin metadata subdirectory; pass the package root instead` | Load | Passed `.claude-plugin` or `.codex-plugin` directly. Pass the parent directory to `inspect` / `install`. |
| Project `.dimcode/hooks.json` or workspace MCP never runs | Policy | Project-scoped entries start **disabled** regardless of flags inside the repo file. Enable the entry explicitly in user-local config. |
| Hook crashes or times out, yet the tool still executes | Policy | Default `onFailure` is `"continue"`. Set `"onFailure": "block"` on security guardrails (and exit `2` to block intentionally). |
| Model sees `[truncated by Dim: hook output was <N> bytes, limit is 16384 bytes]` | Payload | `additionalContext` exceeded `16384` bytes and was truncated on a UTF-8 boundary (logged to `$DIMCODE_HOME/rust/daemon.log`). Summarize inside the script or write details to a file and return its path. |

Never place secrets in hook templates or project files; keep credentials in host secret owners or environment variables. Local schemas ship at `./node_modules/dimcode/schemas/dim-plugin.schema.json` and `./node_modules/dimcode/schemas/hooks.schema.json`.
