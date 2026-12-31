---
name: plugin-porting
description: Evaluate whether an external agent or tool plugin belongs on Dim, redesign it natively on the lightest Dim layer, add a non-invasive single-repo Dim adaptation, verify it offline and end-to-end, and prepare a respectful upstream PR. Use when porting a third-party plugin repository to Dim or assessing external ecosystem packages.
---

# Porting External Plugins to Dim

Read the guide that matches the current stage:

| Stage | Reference |
| --- | --- |
| Non-invasive layout, adaptation patterns, and exact failure modes | [references/adaptation-patterns.md](references/adaptation-patterns.md) |
| Open-source license gate, safety disclosures, Fork -> Upstream handoff, and PR checklist | [references/open-source-and-handoff.md](references/open-source-and-handoff.md) |
| General Dim plugin APIs, scopes, storage, and slot replacement | [../plugin-authoring/SKILL.md](../plugin-authoring/SKILL.md) |

## Stage 1: Creator-Perspective Two-Step Evaluation

Never start with 1:1 foreign-API translation. Judge from the **original creator's product goal** and real value to Dim users:

1. **Is the goal useful on Dim?**
   - Already covered natively by Dim (branches, archiving, sandbox/permissions, scheduling, workflows, remote sharing): do not port; improve native ergonomics instead.
   - Only patches a foreign host's quirks or layout bugs: do not port; file a Dim client issue only if Dim has the same gap.
   - Solves a real user need absent from native Dim: proceed to step 2.
2. **What is the lightest native Dim layer that achieves the goal?**
   - If the repo already ships `.claude-plugin/plugin.json` or `.codex-plugin/plugin.json`, run `dimcode plugin inspect "$PWD" --json` first. Stay on `--format compat` when every required skill, hook, and MCP server translates cleanly (see [declarative-and-compat.md](../plugin-authoring/references/declarative-and-compat.md)); add native `dim-plugin.json` only when you need TypeScript code, `settings`, Web `ui`, `commandWindows`, or a native redesign.
   - Prefer declarative content (**Skill / Hook / MCP**) over resident code, and declarative **`settings`** over custom forms.
   - Do not ask for or work around Dim kernel changes to mimic a foreign host's private lifecycle or mutate model streams in flight; classify incompatible foreign internals honestly as unsupported.

### Classify UI Needs by Intent (Never One Bucket)

| Foreign UI category | Native Dim target |
| --- | --- |
| **1. Pseudo-UI** (options, toggles, API keys, status forms) | Drop custom frontend; register schema-backed declarative `settings` managed via `dimcode settings` and the in-session `plugin config` tool |
| **2. Host ergonomic patches** (foreign sidebar, scroll, keybinding fixes) | Do not port as a plugin |
| **3. Themes / visual skins** (palettes, typography, wallpapers) | Target client theme/skin contracts, not business plugin scripts |
| **4. New functional surfaces** (interactive panels, DAG editors, custom viewers) | Use declarative `ui` v1 (`placement: "session-panel"`) or MCP Apps; keep state in backend data faces and declare supported clients honestly |

## Stage 2: Non-Invasive Adaptation & Verification Loop

Confirm the upstream repo is reachable and carries an open-source license permitting modification and redistribution before writing code. Keep every upstream source file untouched—add only `dim-plugin.json` and `dim/` for declarative packs and zero-dependency TypeScript adapters (Dim's Node runtime resolves `@arcships/rutis` automatically), plus root `package.json` and `package-lock.json` only when `"dependencies": "npm"` is needed for third-party npm packages. Always isolate Dim state with `DIMCODE_HOME` (never `~/.dimcode`):

```sh
git ls-remote --exit-code https://github.com/OWNER/REPO.git HEAD
export DIMCODE_HOME=/tmp/dim-port-dev
dimcode runtime install node                      # only when dim-plugin.json declares "code"
dimcode plugin check "$PWD" --json
git status --short                                # dim-plugin.json & dim/ only (plus package.json/package-lock.json if "dependencies": "npm")
```

Expected output from `dimcode plugin check .`:

```text
Checking . ...
  manifest   ok  name="example-plugin" (code, skills)
Check passed: 0 errors, 0 warnings.
```

Install locally and run an isolated smoke test (pass `--format native` when the repo also contains `.claude-plugin/` or `.codex-plugin/`):

```sh
dimcode plugin install "$PWD" --format native     # omit --format native when no compat manifest exists
dimcode plugin list
dimcode --home "$DIMCODE_HOME" --model-config /abs/path/model.json --cwd /tmp/dim-port-ws exec -p "Exercise the ported capability"
dimcode plugin reload example-plugin              # after editing dim/index.ts or dim/ui/panel.js
dimcode --home "$DIMCODE_HOME" daemon stop && rm -rf "$DIMCODE_HOME" /tmp/dim-port-ws
```

## Exact Contracts Without Dim's Source Repo

- Inspect exact TypeScript interfaces and JSON Schemas from the installed `dimcode` package (`./node_modules/dimcode/` or `$(npm root -g)/dimcode/`): `plugin.d.ts`, `branch-services.d.ts`, `ui.d.ts`, `schemas/dim-plugin.schema.json`, `schemas/hooks.schema.json`.
- Read plugin `console.warn` / `console.error` output and daemon load diagnostics in **`$DIMCODE_HOME/rust/daemon.log`**.
- Use the sibling [plugin-authoring](../plugin-authoring/SKILL.md) skill for detailed service APIs, reload lifetime, `pluginFiles` locking, and Web `ShadowRoot` panel mounting.
