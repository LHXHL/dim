# PromptSources

The PromptSources part provides the Session's `promptSources` face and registers the seven sources this capability owns; the branch part checks the changing ones.

## PromptSources

Owner: [prompt_sources.rs](../../../../crates/dim-agent-capabilities/src/prompt_sources.rs).
Keeps the Session's prompt sources, which parts register with it by name, loads
them for a branch, and answers the configuration a new branch adopts. A profile
that binds its own host provides the same face over that host
(`PromptSources::over`), so one face serves every assembly.

### Dependencies

| Service | Purpose |
| --- | --- |
| `S:SessionScope` | The Session's own scope: `describe()` gives its id, restoration, configuration and owning Agent.
| `S:HostPlatform` | Environment reads for the built-in sources.
| `S:ToolRegistry` | The tool mode the environment entry names.

### Events and lifetime

No events, worker tasks or I/O ownership. A part registers a source with
`register(ctx, name, source)` from its own `apply`; the registration is
withdrawn when that part unloads, and a name registered already fails
([rutis usage R6](../../../design/rutis-usage.md#r6-contributions-register-with-their-owner)).
Loads forward the call's cancellation to the registered source; a name nothing
registers, and an assembly without a host, fails explicitly. `initial` is read
when a branch opens: it targets every source registered then, in name order,
with main's branch scope, inherited by derived branches; a profile that binds
its own host answers what it fixed at assembly. A part depends on
`promptSources` to register with it, so a reloaded owner reloads the parts
registered with it. Construction is not adoption and does not independently
refresh branch context.

### Data face

The Session owner provides `promptSources` as a
[data face](../../../design/service-faces.md).

| Operation | Result |
| --- | --- |
| `register(name, load)` | Register the calling row's source until withdrawal; a duplicate fails |
| `load(target, cancelled)` | The source's `PromptEntry` or `null`; an unknown source fails |
| `initial()` | Current source targets and the selected model, or `null` for a host with no initial adoption |

A target is `{source, scope}`. `scope` is the existing branch, turn or task
scope. An entry carries the same target identity plus `version`, `body`,
`delivery` and `order`; `null` means that source has no entry for the target.
The load callback accepts the same target and a `cancelled()` function that
settles when the call is dropped or the calling row unloads. Cancellation
notifies an accepted load and waits for that load's own result. Source
withdrawal removes future lookups; it does not cancel or discard an already
accepted load. Its retained callback settles normally, including when the
source row has unloaded. A source remains responsible for how its own lifecycle
affects its I/O.

`PromptLoadError` carries `{code, message}`, with `failed` or `cancelled`.
Registration failures carry `PromptRegistrationError` with `failed`. Invalid
wire argument shapes fail before calling the owner. Callbacks run outside the
registration and Prompt commit locks. These operations do not adopt text or
write Timeline facts.

The native loading binding calls the same source directly and preserves
synchronous future construction and cancellation tokens. Registry registration
uses the same `Registrations` lifetime for native sources and foreign callbacks;
there is no second registry or generation cancellation rule.

### Tests

The Node Prompt source flow in
[session_typescript.rs](../../../../crates/dim-app-server/tests/transport_flow/session_typescript.rs)
checks native/wire load parity, current initial targets, duplicate and unknown
sources, cancellation followed by settlement, source withdrawal during a held
callback, and isolation between two Sessions.

[skills.rs](../../../../tests/integration/tests/skills.rs) verifies list
injection; [prompt_sources.rs](../../../../tests/integration/tests/prompt_sources.rs)
checks `system_is_static_and_instructions_and_environment_arrive_as_inputs`.

## PromptSources

Owner: [prompt_sources.rs](../../../../crates/dim-agent-capabilities/src/prompt_sources.rs).
Provides named base, Session, environment/date, reply-language and
user/project instruction sources for promptSources; source loading is separate
from branch adoption.

### Dependencies

| Service | Purpose |
| --- | --- |
| `P:HostPlatform` | Home, environment and shell/platform context. |
| `S:ToolRegistry` | The effective tool mode: `shell` drops the Windows file-encoding guidance. |
| `S:SessionScope` | The Session's own scope: `describe()` gives its id, restoration, configuration and owning Agent.
| `S:promptSources` | Register each of its sources by name, until this part unloads. |

The Session's live reply-language cell is `S:SessionLanguage`; its `get` is the `sessionLanguage`
data face, which a part of another language reads by name. The face has no write: an update also
writes the Session record and has Prompt adopt the source, which stays the App Server's method.

The policy texts — `dim/base`'s identity and rules, the shell guidance and the
file-encoding guidance — are the plugin's factory configuration: an optional
member each, the built-in text in force when none is set. The product installs
the plugin without a configuration, so its texts are the built-in ones; a
candidate is installed through the shipped assembly with one, never by patching
text at a request boundary
([PromptSources design §2](../../../design/plugins/PromptSources.md#2-policy-at-the-factory-configuration)).
The shell and file-encoding guidance stay inside the environment state block,
where the model reads them today.

The product profile sets no factory text, so the App Server may fill `base` from
its `prompts` setting through `BasePromptSettingsHost`. The port is optional and
read while the part applies; the factory configuration stays authoritative, a
read failure keeps the built-in text, and a change applies to Sessions loaded
after it.

### Events and lifetime

No Timeline subscriptions/production or background tasks in this Session plugin.
Each source shares a generation cancellation token and checks it on load.
Reload publishes new source handles; PromptSourcesBranch checks mutable sources.
Instructions come from the public AGENTS.md search logic, not private agent
documentation. Sources must be loaded then adopted by Prompt before reaching
model context. Polling does not guarantee immediate visibility of file changes.
The environment source reads `HostPlatform::exec_shell()` on each load, so the
existing refresh/adoption flow also picks up exec shell preference changes.
Explicit refresh, like periodic checks, refreshes only instructions, environment
and date. Base and Session System entries stay adopted. Profile adoption uses
`session_entry` to construct or revoke the same `dim/session` entry as creation.
The part provides the Session's `SessionLanguage` face, initialized from
`SessionConfig.language`; the language source reads that live value on each
load. The App Server's `session.language.update` writes the Session record, then
calls `sessionLanguage.set`, then has each loaded line adopt the source; a check
that read the value before an update compares `sessionLanguage.version()` and
reads again rather than adopting an older value.

### Rule check

§1 and ADR 002 D1–D3: the existing Session source retains its owner, dependencies
and lifecycle; no wiring module is added. §4 rules 1–6 and 9: the existing prompt
refresh and adoption path is unchanged, with no new events or context path.
§4 rule 7 and ADR 002 D4: shell data comes from HostPlatform's public read-at-use
API, not its private source. ADR 002 D5: no new service or wire contract is added.

### Requirements raised to mechanism owners

None (§4 rule 8). Existing source refresh and adoption cover shell changes.

### Tests

[prompt_sources.rs](../../../../tests/integration/tests/prompt_sources.rs):
`system_is_static_and_instructions_and_environment_arrive_as_inputs`,
`user_instructions_appear_once_and_absent_files_produce_no_entry`,
`a_restored_session_receives_the_changed_environment_once`.

[session_language_flow.rs](../../../../crates/dim-app-server/tests/session_language_flow.rs)
covers the reply language end to end, including a branch opened after the value
was applied (`a_branch_opened_after_the_value_was_applied_holds_one_block`).

## PromptSourcesBranch

Owner: [prompt_sources.rs](../../../../crates/dim-agent-capabilities/src/prompt_sources.rs).
Periodically compares checked instruction, environment, date and reply-language
sources against the branch's adopted prompt entries and asks Prompt to adopt
differences.

### Dependencies

| Service | Purpose |
| --- | --- |
| `S:promptSources` | Load the current source contents. |
| `B:BranchLifecycle` | This branch\'s phase, and its `session_id`/`branch_id` for Rust-only reads.
| `B:StateCell<PromptSnapshot>` | Compare with already adopted entries. |
| `B:Prompt` | Adopt already loaded changed source values through the existing Prompt owner. |
| `S:SessionLanguage` | The Session's reply language and its version, so an update that lands during a check wins. |

### Events and lifetime

No direct event production or subscription. The tracked polling task starts at
activation, checks immediately and then at the configured interval. Closing is
observed between checks; generation cancellation can end an in-flight check.
Cleanup joins the task. Reload restarts comparison from current adopted state.
Source/check errors are logged and retried next time. This is polling of the
configured checked set, not automatic adoption of every possible source.

### Tests

[prompt_sources.rs](../../../../tests/integration/tests/prompt_sources.rs):
`agents_md_changes_arrive_as_rules_from_the_periodic_check`,
`unreadable_project_instructions_keep_the_adopted_version`,
`a_loaded_branch_appends_a_date_reminder_when_the_day_changes`.
