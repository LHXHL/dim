# Built-In Slot Replacements (Advanced)

Replace a built-in non-locked runtime plugin (such as model logging, review, or codemode) while keeping the rest of Dim intact. To add tools, hooks, or UI panels alongside defaults, use [Runtime plugins & UI](runtime-plugins-and-ui.md) instead.

## Lifecycle

```mermaid
flowchart LR
  Slots["1. dimcode plugin slots (inspect non-locked slots & REQUIRED PROVIDES)"]
  Init["2. dimcode plugin init <dir> --slot <SLOT>"]
  Check["3. dimcode plugin check <dir>"]
  Install["4. dimcode plugin install <dir> --replace <SLOT>"]
  Reload["Structural reload -> dependents settle & reload"]
  Rollback["5. dimcode plugin enable <SLOT> --use builtin (instant rollback)"]
  Slots --> Init --> Check --> Install --> Reload --> Rollback
```

## Quickstart (Host Shell CLI)

### 1. Inspect Replaceable Slots & Required Contracts

```sh
export DIMCODE_HOME=/tmp/dim-slot-dev   # isolated home; never touch ~/.dimcode
dimcode plugin slots
```

Table output:

```text
SLOT        ACTIVE   STATUS   REQUIRED PROVIDES      REPLACE EXAMPLE
<SlotName>  builtin  running  <serviceA, serviceB>   dimcode plugin install <dir> --replace <SlotName>
```

JSON output (`dimcode plugin slots --json`):

```json
[
  {
    "slot": "ExampleSlot",
    "active": "builtin",
    "status": "running",
    "requiredProvides": ["exampleService"],
    "replaceExample": "dimcode plugin install <dir> --replace ExampleSlot"
  }
]
```

### 2. Scaffold, Implement Parity & Install

```sh
dimcode plugin init ./my-slot --template slot --slot <SlotName>
cd ./my-slot && npm install && npm install -D dimcode@npm:dimcode-alpha@alpha typescript
```

Provide every service listed in `requiredProvides`:
- **Process-scope service:** declare `"provides": { "<serviceName>": { "<methodName>": "sync" | "async" } }` under `dim-plugin.json` `code` and on the default export, then call `ctx.provide('<serviceName>', impl)` inside `apply`.
- **Session- or branch-scope service:** declare `"instanceNames": { "<serviceName>": "session" | "branch" }` under `dim-plugin.json` `code` (leave process `code.provides` empty unless the process entry also provides a process service), put `provides` on the scoped part registered with `partRegistry.registerDefinition`, and call `ctx.provide('<serviceName>', impl)` inside that part. (`ctx.provide` withdraws automatically when the plugin or part disposes.)

Example Session-scoped slot replacement (`dim-plugin.json` + `index.ts`):

```json
{
  "$schema": "./node_modules/dimcode/schemas/dim-plugin.schema.json",
  "name": "<SlotName>",
  "version": "0.1.0",
  "description": "Custom replacement for <SlotName>",
  "code": {
    "entry": "index.ts",
    "inject": ["partRegistry"],
    "instanceNames": { "exampleService": "session" }
  }
}
```

```ts
import { definePlugin } from '@arcships/rutis'
import type { ProcessContext, ProcessPluginSpec, SessionContext, SessionPluginSpec } from 'dimcode/plugin'

type Extra = { exampleService: { record(req: { ok: boolean }): Promise<void> } }

const sessionPart = definePlugin({
  name: 'ExampleSlotSession',
  inject: [],
  provides: { exampleService: { record: 'async' } },
  async apply(ctx: SessionContext<Extra>) {
    ctx.provide('exampleService', { async record(_req: { ok: boolean }) {} })
  },
} satisfies SessionPluginSpec<unknown, Extra>)

export default definePlugin({
  name: 'ExampleSlot',
  inject: ['partRegistry'],
  async apply(ctx: ProcessContext) {
    await ctx.use('partRegistry').registerDefinition('session', 'ExampleSlotSession', sessionPart)
  },
} satisfies ProcessPluginSpec)
```

Validate offline and install (`--replace <SlotName>` binds your plugin as a candidate for `<SlotName>`; pass `--id <ID>` or check `dimcode plugin list` for the assigned candidate ID):

```sh
npx tsc --noEmit && dimcode plugin check .
dimcode plugin install "$PWD" --replace <SlotName>
dimcode plugin slots
```

### 3. Switch Candidates or Roll Back

Replacing a slot keeps the shipped candidate (`builtin` for compiled-in Rust slots, `default` for bundled JS/content slots):

```sh
dimcode plugin enable <SlotName> --use builtin   # roll back (or --use default for bundled plugins)
dimcode plugin enable <SlotName> --use <id>      # re-activate your replacement
```

## Choosing Between Options

- **Regular runtime plugin vs slot replacement:** add a regular runtime plugin when observing public Timeline events (`ModelStartData`, `ModelOutputEndData`, `ModelUsageData`) or registering a hook callback alongside defaults (no structural reload of downstream dependents). Replace a built-in slot when you need to own `requiredProvides` or suppress the default implementation so it does not run twice.
- **Codemode (`run_js`) slot visibility:** `run_js` is active **only** in `ToolMode::Codemode` and hidden in `ToolMode::Normal` (switch with `session.tool_mode.update`). `dimcode plugin check` prints `WARN [run_js_normal_mode]` whenever plugin code registers `run_js`.

## Troubleshooting

| Symptom or error | Stage | Cause & fix |
| --- | --- | --- |
| Slot missing from `dimcode plugin slots` | Load | The slot is `locked` (core infrastructure) or not a shipped replaceable slot and cannot be replaced by an external plugin. |
| Preflight fails with missing provider / dependent errors | Load | Omitted a `requiredProvides` service in `code.provides`, `code.instanceNames`, or `ctx.provide`. Match `dimcode plugin slots --json`; failed replacement preserves the prior active generation. |
| In-flight turns fail when running `--replace` or `--use` | Reload | Expected structural reload behavior: swapping a slot reloads dependent generations and settles in-flight turns. |
| Custom event write rejected on Timeline | Runtime | Wrote into a reserved core domain (`ReservedEventDomain` in `dimcode/branch-services`) or used `/` or `*`. Use `CustomBranchEvent<'your_domain', 'event_name', Data>` (resolves to `never` at compile time on invalid segments). |
| `plugin list` shows `pending` with `waitingFor` | Load | Required service in `code.inject` is missing or cyclic. Inspect `dimcode plugin list` and `$DIMCODE_HOME/rust/daemon.log`. |
