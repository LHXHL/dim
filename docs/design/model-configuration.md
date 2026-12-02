# Model preferences and Agent configuration

Implementation contract for [F3 #74](https://github.com/arcships/dim/issues/74).
It follows the [design rules](../architecture/rust-agent/principles.md),
[plugin scope](../adr/002-plugin-scope.md) and existing
[Prompt](../architecture/rust-agent/plugins/Prompt.md) contracts.

## Scope and owners

`/effort` changes reasoning effort, `/fast` selects a supported service tier, and
`/agent` adopts an existing Agent profile's prompt and optional model on the current
Session's `main` branch. The profile is a configuration template for this operation,
and the configuration it produces records the profile's id, so a client can read back
which profile a branch is configured with (§Agent configuration adoption). The Session
keeps its Agent owner, identity, workspace, tools, permissions, capabilities and
existing branches. `AgentProfile.tools` is not applied.

| Owner | Responsibility |
| --- | --- |
| Agents, process | Resolve immutable profiles by exact ID from the existing directory; no second mode catalog. |
| Provider, process | Validate advertised effort/tier support and produce typed model configuration. |
| Agents, Session entry | Serve profile adoption and its readback through `sessionMethods`; the record rides on the adopted configuration, so the entry keeps no adopted state and no background reconciler. |
| Prompt, branch | Order configuration commands, supersede work, atomically publish facts and rebuild state. |
| PromptSources, Session | Construct the existing `dim/session` System entry from the selected text. |
| CLI | Parse commands, list choices and render replies; no preference authority or shadow configuration. |

The Session entry extends Agents' public entry surface. Its factory captures only
configuration and instance identity; services come from `Deps`. Provider remains a
per-call lookup. Rpc's generic Session-method dispatch does not implement modes.

`AgentsSession` injects process `AgentIndex` and Session `TimelineTree` and
`sessionMethods`, registers the namespace `session.agent` with `sessionMethods`
from its `apply`, and reads the addressed branch's public Prompt service and
published `PromptSnapshot` per call. The Session's method table owns admission,
tasks and cleanup of the registration; unload reports interruption and releases the
waiter without revoking committed Prompt commands. The entry stores no adopted
configuration and no profile record of its own. Its implementation is
[Agents' configuration entry](../../crates/dim-app-server/src/agents/configuration.rs).

## Existing mechanisms

- `session.model.update` already validates `ModelPreferences` through Provider and
  configures a model. Its explicit target starts from catalog defaults, so omitted
  preferences do not preserve previous Session choices.
- `ConfigureUpdate` carries source targets and a model. Prompt owns the existing
  configure-request/result commands, pending records and serial adoption queue.
- `ConfigurationPublisher` publishes prompt/model changes atomically and retains
  the previous tool part.
- `Prompt::open` already preserves System entries and the adopted model on resume
  and child creation. No opening/recovery extension is needed.
- PromptSources' periodic checks already refresh project/user instructions,
  environment and date.
- `Branch::get` reads a capability's published StateCell. The existing
  `PromptSnapshot` contains prompt entries and revisions, but no adopted model
  configuration; F3 adds that derived value to this owner-held snapshot.

## Model preview before creation

The `session.model.preview` read accepts `{cwd, agentId?, model?,
modelPreferences?, startup?}` with the same field shapes and resolution rules as
`session.create`. It returns `{model: {providerId, modelId}, modelPreferences?}`,
using the effective preferences described below. It is advertised in v3/v4
`hello.features` for trusted Session-execution clients, in both the product and
model-config profiles. Clients call it only when advertised.

Its authority is the creation authority of the connection's entry. The owner
connection may state every field, `startup` included. The authenticated Web
entry creates Sessions, so it may preview the fields a browser states; it is
refused `startup` with `local_transport_required`, because [model
startup](model-startup.md) is a protected-local launch channel and a browser
holds no launch input. The unauthenticated connection is refused whatever the
fields. No entry gains authority its `session.create` does not already imply.

The read resolves through the same model owner as creation, including Agent
profile selection, workspace/global defaults, automatic selection and startup
overrides. It creates no Session, UI registration or Timeline facts, saves no
selection or preference, and releases any temporary connection admission before
returning. Credentials and connection details are not returned. A direct
connection's preview identity is temporary, not an identity to reuse for creation.
Errors use the ordinary model-resolution errors and leave creation available.

When a product preview cleanly exhausts its default candidates, the ordinary
`provider_failed` reply includes `data.defaultCandidatesExhausted: true`.
Startup preferences alone do not change this; explicit models and direct
connections are not default candidates.
Home can then send `account.plan.expiration` without waiting for it if the
protected-local method appears in `hello.features`. The method takes
`{providerId, deadlineUnixMs}` and returns an optional `expiration` containing
`subscriptionUrl`, `credentialEpoch`, and `generation` for confirmed expiry.
Preview and diagnosis share the original five-second startup budget. When it
runs out, Home shows the ordinary preview error and ignores late results; the
daemon does not start a lookup for a request whose deadline has passed.
The diagnostic requires an already-published model directory for the same login;
it does not fetch or refresh that directory to check expiry.
The [account owner](../../crates/dim-oauth/docs/runtime-contract.md#account-billing-and-referrals)
owns the decision and request budget. Successful default or fallback previews,
explicit launches, creation and model updates do not request the diagnostic.
A signed-out account or a missing current directory makes no upstream usage request.

The initial TUI Home displays this preview without adopting it as a model choice.
Submission still resolves the original launch inputs against the current defaults;
the attached Session's adopted configuration replaces the preview. A preview is
not a reservation: another client's settings changes may alter the eventual model.
An older daemon without this read keeps the existing selection/attachment display.

## Temporary startup adoption

[Model startup](model-startup.md) adds optional `startup` to the protected-local
creation and model-update entries. Its connection admission belongs to
[Provider](appserver/provider-management.md#session-local-startup-connections).
With `startup` present, an update may name a model without a Provider, or omit
both to keep the adopted model. Explicit resume input is resolved and adopted
through Prompt before the CLI accepts its first user input. Ordinary requests
without `startup` keep the target/preference rules below. Startup cannot clear
preferences with the ordinary patch syntax; it accepts set values only.

Protected-local product `session.create` also accepts `modelFromSession: string`,
the source Session ID. It is mutually exclusive with `model`, `startup` and
`modelPreferences`, even empty objects. The source passes ordinary Session
authorization and acquisition and stays acquired through creation. The new
Session copies the current adopted `main` model, capability snapshot, config
and metadata, not the source's creation config or saved Provider preferences.
Request identities (`sessionId`, `runId`, `traceId`, `turnId`) are omitted;
startup policy and other model extensions are preserved. No history, tools or
system prompt is copied by this option. Provider retains any bound startup
connection for the new Session before returning; an unbound source is rejected
without creating a Session. Ordinary configured selections are copied too,
and execution keeps Provider's availability, disabled-model and route checks.
The protected-local product entry advertises
`session.create.modelFromSession` alongside `session.create` in v3 discovery;
other entries do not. Clients send this option only when advertised.

The complete adopted selection carries optional `metadata.startup`: a non-secret
connection source and an optional automatic-compaction window. Its presence,
including an empty object for a configured model, marks the startup inheritance
policy. Prompt persists and restores it with the existing model configuration;
it does not resolve credentials. Child branches retain their parent's cut, and
later explicit model selection can replace that configuration normally.

The persistence decision is additive within the existing open `RequestMetadata`
map: reserve the `startup` extension as a typed optional value. Absence retains
the old meaning and serialized bytes; old readers retain it as opaque extension
data. There is no new SQL schema, Timeline event or storage-version change.
An old binary does not implement this startup policy or connection rebinding;
temporary sources cannot silently become saved Provider credentials. Credential
and header values are never included. Frozen event fixtures remain unchanged;
restoration is validated against disposable stores.

## Model parameters

The ordinary model-update request is:

```text
session.model.update {
  sessionId, branchId, providerId?, modelId?,
  modelPreferences?: {
    reasoningEffort?: string | {action:"clear"},
    serviceTier?:     string | {action:"clear"}
  }
} -> {model: {providerId, modelId}, outcome: "adopted" | "unchanged"}
```

A protected local client with `session.model.update.requireExpiredRoute` may send `requireExpiredRoute: true` together with both target IDs and without `startup`. The update requires an expired temporary route and exclusive, idle Session admission. It adopts the explicit shared catalog model even if the caller has its own route for that Provider. A live route owned by another connection yields `provider_route_conflict`. A selection without an expired route yields `provider_route_not_expired`. See [Provider route ownership](appserver/provider-management.md#connection-scoped-provider-routes).

A plain string sets the field. `{action:"clear"}` clears it and needs no
`value`; any other action, including `{action:"set"}`, any extra field, null and
an empty string are invalid. An omitted field keeps its adopted value.
[Clearing one preference](#clearing-one-preference) gives the clear semantics.

Without a target, at least one preference field is required; an empty update is invalid.
Both target fields are present or both absent; partial targets and explicit null
are invalid. Explicit-target requests keep their current semantics. Without a
target, read the current adopted configuration from Prompt's branch snapshot and apply
only supplied preferences to that captured base. Other configuration values remain
unchanged. Provider owns validation and native reasoning-off/tier mapping; the CLI
does not reconstruct complete preferences from provider-specific request fields.
Changing effort replaces mutually exclusive reasoning enable/budget controls;
unrelated sampling, token limits, service tier and metadata are preserved.

This extends the business request's choice of base configuration. `ConfigureUpdate`,
`ModelSelection`, Timeline events and Session facades remain unchanged. No change
returns `unchanged` without a new adopted configuration fact. Requests still support `main` only. An older
daemon rejects the new request form normally; the client does not retry with a
guessed complete selection.

`/effort VALUE`, alias `/reasoning VALUE`, sends `reasoningEffort` without a target.
The `/models` picker cycles a model's advertised efforts with ←/→, including while
filtering. Ctrl+B/F moves the filter cursor without changing effort. It draws the
effort the row would send: the cycled one, then the saved one, then the entry's
declared default, and `—` when the row advertises efforts and has none of the
three. A row advertising no effort draws no cell. Enter saves a
cycled effort as that model's `reasoningEffort`, then adopts the model with its
saved preferences — the server reads the value just saved, which is why the save
completes before the adoption is sent. Enter also writes the default the next Session in the launch
workspace reads — the workspace's own row when the folder has one, else `global`
([provider management §4](appserver/provider-management.md#4-client-integration)).
Values come from declared `effortOptions` and the existing reasoning-off declaration.
The CLI reads the adopted provider/model identity and `capability_snapshot` from
the public `context/configured` view and takes choices from that declaration.
When an older server omits the declaration, the existing `provider.catalog`
response supplies choices. The same view carries `model_preferences` (`reasoningEffort`,
`serviceTier`): the effective values the adopted configuration sends, derived
from the event's stored config and the `providerProtocol` recorded with it when
the view is read. The field is absent when the configuration carries neither
value, and when the recorded protocol is missing or unreadable; no protocol is
guessed. Nothing new is stored and the storage format is unchanged. The
`session.create` reply names these preferences from its creation configuration;
the `session.attach` reply names the model and the preferences from the
Session's latest adopted configuration, falling back to the creation
configuration while the Session has not adopted one. A Session therefore shows
its effort before publishing its first `context/configured` fact, and a reopened
Session shows the current model and values after any update. The event data
spells the field `model_preferences` and the two replies spell it
`modelPreferences`; each keeps its layer's naming and the inner fields match.
The CLI draws the effort from that field and keeps no preference state of its
own. The attach reply also carries the adopted declaration as `capabilitySnapshot`,
so temporary connections support preference commands before their first input
without requiring a saved Provider catalog. For scoped routes, the attach reply and the `session.model.get` configuration
add `catalogProviderId` and the event adds `catalog_provider_id` for catalog
selection and display. Both keep the adopted Provider ID as the execution identity. Other internal model settings remain
private. Advertised choices are display data; Provider validates each update.
An adoption starts from the model's declared configuration with the model's own
catalog defaults applied: when no preference names an effort and that
configuration carries none, Provider applies the declared `reasoning.effort`
through the same mapping an explicit value uses, and likewise for a declared
default service tier. A declared default applies only when the model advertises
the value (one of `effortOptions`, or `none` beside a reasoning-off declaration)
and the protocol can express it; otherwise the adoption starts unchanged, and a
default never fails an adoption. A declaration that states reasoning is off by
default (`defaultEnabled: false`) adopts off through the declaration's own
reasoning-off mapping, never the `effort` beside it: that effort names a
strength the model does not use until something turns reasoning on. Without
such a mapping the adoption sends no reasoning at all, even where
`effortOptions` lists `none`, because the model is already off and the request
keeps the model's own default. A missing `defaultEnabled` is not read as off.
`none` needs that declaration or an advertised native `none`. Unsupported values
fail without adoption; no value is guessed from a model name.

Which `metadata.reasoning` declarations configure a request, and which only
describe the model, follows one rule: a declaration configures a request when a
field in the typed configuration carries it, the request builder sends that
field for some protocol after validation, and the vendor adapter that receives
it changes the bytes it writes. The applied set is the declared effort, the
declared service tier and the declared reasoning summary.

| Declaration | Effect | Why |
| --- | --- | --- |
| `effort`, `effortOptions` | configures | the effort mapping, validated against the advertised options |
| `defaultEnabled`, `off`, `supported` | configures | they select or deny the effort control and send nothing themselves |
| `serviceTier` | configures | the tier mapping, validated against the advertised options |
| `summaries` | configures | the summary style, in the one body that carries it |
| `budget` | configures | `max` lowers and `min` floors a Gemini thinking budget that the split derives or caps; `default` and `unit` are not read |
| `mode`, `level`, `levelOptions`, `verbosity`, `verbosityOptions` | not applied | no field exists on any request path; they would need their own control dispatch |
| `visibility`, `continuation`, `notes` | describes | no reader; they are upstream prose |
| `interleaved` | describes | not expressible on any dim protocol path |

A summary reaches the wire only in the OpenAI Responses body, and only beside a
reasoning effort other than `none`. It follows the effort the adopted
configuration finally sends, so it is recomputed whenever a configuration is
finalized rather than stored once: an update to `none` sends none, and clearing
the effort back to the declared default brings it back with the effort. Without
an effort the declaration adds nothing, because a summary alone would put the
adapter into reasoning mode and change the system role, temperature and top-p
along with it.

Dim's request builder accepts `reasoning.summary` on xAI Responses as well, and
writes `reasoningSummary` for it, but the xAI adapter treats that field as
deprecated and sends no `reasoning` key; the vendor test
`accepts_deprecated_reasoning_summary_without_sending_it` pins that. Applying the
declaration there would change no bytes, so it is not applied: only the OpenAI
Responses body carries the style.

The rule reads a style from either field that reaches the wire,
`provider_options.openai.summary` first and then `reasoning.summary`, because the
generic field is a valid way to configure one. It writes only the provider option
and clears the generic field, so the two never disagree. A style other than
`detailed` in either field is the configuration's own and is left as set; a
`detailed` cannot be told apart from the derived one, so it follows the effort
and is dropped beside `none`, because that request contradicts itself. A model
that does not declare `summaries`, and every protocol but OpenAI Responses, are
left entirely alone.

The generic field is reachable, which is why it is read: `session.model.update`
starts from the Session's stored configuration, and a store written under a
`--model-config` profile can carry a style in the model's own configuration there.
Reading only the provider option would overwrite a configured `concise` with
`detailed`.

A configured `detailed` in either field is re-derived rather than kept. A stored
value cannot say whether a user or an earlier derivation wrote it, so a stored
`detailed` and the derived one are indistinguishable and both follow the effort
the finalized configuration sends: beside `none`, and when the configuration
carries no effort at all, it sends no summary. A model that declares a default
effort supplies one, so `detailed` survives there; the case that loses it is a
model whose declaration offers no effort, or a stored configuration left without
one. This is a behaviour change for a stored model-configuration profile that
asks for `detailed` explicitly, and it is the only style that changes: `auto` and
`concise` stay as configured.

`interleaved` is not applied. The wire field that would carry it,
`interleavedThinking`, is rejected before a request leaves, on every protocol,
and no vendor adapter reads it; the Anthropic control it stands for is
`thinking.type: "between_tools"`, which dim's thinking type cannot spell.
Wiring that control and retiring the dead request field are separate work.

The adopted configuration's output allowance is not a preference: Provider derives
`maxTokens` from the model's declared pair as `max(1, min(declared maxOutputTokens,
131,072, contextWindow / 2))`, so the input budget that compaction uses is at least
half the window even when a source declares an output at or above it; the declared
maximum stays in the capability snapshot
([ContextCompaction §5.1](plugins/ContextCompaction.md#51-productcontextmodel)).
A Session that stored another value reads it back through the same rule when a
request is prepared, and the stored fact is left unchanged.

That allowance is also split: `answer_tokens` keeps a quarter of it for the
answer, at least 4096 tokens and never more than half, and `thinking_tokens` is
the rest, so a reply that thinks can never spend the whole allowance on
thinking. The split is provisional, like the compaction trigger reserve.

It applies only where a request already thinks with a budget, so no model starts
thinking because of it. Anthropic and Bedrock take a budget when the
configuration carries `reasoning.budgetTokens` or `reasoning.enabled`; a model
that thinks with an effort alone keeps no budget. Gemini takes the thinking room
on a budget-mode model whose declaration does not say thinking is off, on a
request that states no effort, because an effort is a thinking level that a
budget cannot sit beside. On Anthropic the request sends the answer room as
`max_tokens` and the budget as `thinking.budget_tokens`, which the adapter sums
back into the allowance; Bedrock sends the allowance as `maxTokens` with the
budget beside it; Gemini keeps `maxOutputTokens` at the allowance and sends the
room as `thinkingBudget`, lowered to the model's declared maximum; a room below
the declared minimum sends no budget, and the paragraph below gives the rule.

A configured budget is an upper bound: it is validated as it always was, then
capped by the thinking room, so the answer never falls below `answer_tokens`. It
is refused only when the room itself is below the protocol's floor. A request
with no output allowance keeps the request it had. The effort-only protocols
(`openai-chat`, `openai-compatible`, `openai-responses`, `xai`, `xai-responses`),
adaptive-thinking Anthropic models and level-mode Gemini models have no field to
carry a reserve, so there thinking and the answer share one cap as before.

Gemini states its budget's floor too, and the split never turns thinking off or
changes its default: a derived room below the model's declared minimum sends no
budget, so the model keeps its own, and a configured budget the room lowers
below that minimum is refused, naming the allowance. A configured budget already
below the minimum without the cap keeps the path it had. A configured `0` or
`-1` is sent as it is, because those are Gemini's own off and dynamic settings
rather than a size, and a budget the provider declares natively is sent as
given, uncapped like Anthropic's native budget.

`/fast on` sends `serviceTier: "priority"`; `/fast off` sends
`serviceTier: "default"`. The shortcut requires both advertised values and a
protocol supporting this preference. Other tier names do not implicitly mean fast
mode. Effort, token limits and other settings from the captured base are retained.
There is no persisted `fast` flag.

The snapshot field uses the existing `ModelConfiguration` type.
`ModelConfiguration` keeps the fields it already had; the preferences are not
stored beside it, and a replayed fact derives the same values a live one does
from the same config and protocol. Prompt's
projection updates it from adopted `context/configured` facts, and initializes it
from the existing context/checkpoint reconstruction when a branch opens or
restores. `Branch::get::<PromptSnapshot>()` supplies the latest published value;
a missing or reloading state follows the existing unavailable/error behavior.
An available snapshot without adopted model configuration rejects an absent-target
request with the existing `invalid_params` error; the caller can supply an explicit
provider/model target. This is not a service reload.
Preference commands do not call `Branch::context`, replay history or fill missing
configuration with defaults. This adds no service key, runtime state, persisted
field or second adopted-configuration type.

[Provider management](appserver/provider-management.md#33-probe-preference-adoption-and-usage)
stores per-model `ModelPreferences`. The server applies them on a client
adoption: for each field the request leaves unstated, `session.create`,
`session.model.preview` and a targeted `session.model.update` take the value saved
for that `{providerId, modelId}`, then the model's declared default. A stated field
wins. A saved value the model no longer accepts is dropped for that field and the
declared default stands, with one warning; a stated value it rejects still fails
the adoption. Clients include the exact `{providerId, modelId}`; an unavailable
target fails without retrying with an implicit selection. `/fast` changes only the
current Session. A saved `serviceTier` takes effect on the same terms as a saved
effort; no persisted `fast` boolean or additional F3 adoption path is introduced.
`sessions.launch` and every other consumer model keep catalog defaults and do not
inherit these preferences.

## Clearing one preference

A preference-only update may clear one field without reselecting the model and
without changing the other field. Without a target, the fields are independent:

| Request value | Meaning | Adopted configuration | Readback |
| --- | --- | --- | --- |
| field omitted | keep the adopted value | that field unchanged | the value it already carried |
| `"high"` | apply the value | the model sends `high` | `"high"` |
| `{"action":"clear"}` | remove the Session's value for the field | the model's declared configuration for that field, or no value when it declares none | the declared value, or absent |

Direct startup has no saved Provider configuration. Its preference-only updates
use the adopted capability declaration and captured connection; clearing removes
the explicit native preference controls and restores any declared catalog
default, as a direct adoption without that preference would. Capacity, output
budget and startup metadata remain unchanged.

Clear is not a value: `reasoningEffort:"none"` selects the model's reasoning-off
declaration and `serviceTier:"default"` selects an advertised tier; neither
clears anything. The sibling preference and every other adopted model setting
stay. A cleared field carries the value an explicit adoption of the same model
with no preference for that field would carry, so reselecting the model is no
longer needed to clear one field. The value comes from the model's declared
configuration, including the catalog's own defaults applied when it declares
one, not from a per-model preference saved through
[Provider management](appserver/provider-management.md#33-probe-preference-adoption-and-usage);
a Session clear neither reads nor changes those saved values.

Clearing is meaningful only without a target. With `providerId` and `modelId`,
both fields start from the target's declared configuration as for any explicit
adoption, so a clear there is accepted and adds nothing to that adoption; the
adoption can still change the model. An omitted sibling is reset by that
adoption. A client that clears one field and keeps the other sends no target.
On servers advertising `session.create.clearModelPreferences`, an ordinary product
`session.create` accepts `{action:"clear"}` for an individual preference to
use that field's catalog-declared configuration and bypass the saved preference.
An omitted sibling still uses its saved preference and then its declared default.
This uses the creation's model resolution and leaves saved preferences untouched.
The `startup` and preview inputs keep their set-only contract. An in-Session
clear follows the same admission, supersession and cancellation behavior as a set.

`session.model.update` still requires at least one preference field and returns
its existing `{model, outcome}` reply. A clear that leaves the adopted
configuration unchanged returns `unchanged` and writes no fact. A clear that
changes it is a configure request like a set: Prompt adopts it and publishes one
`context/configured` fact in the existing atomic batch. Attached clients receive
that event, `session.history` replays it, and a later `session.attach` reply
names the same values. The update reply is not a readback.

The request patch is a distinct type from `ModelPreferences`: one is what a
client asks to change, the other the effective values a configuration sends.
One request patch type serves `session.model.update`; Provider management's
saved-per-model patch keeps its own type and target. `ModelPreferences` keeps
its readback spelling and the readback stays derived from the stored
configuration.

### What a client sees

| Step | Result |
| --- | --- |
| Sends | one field `{"action":"clear"}`, the sibling omitted |
| Reply | `{model, outcome:"adopted"}`, or `"unchanged"` when that field already carried the declared value |
| Live | one `context/configured` event whose `data.model_preferences` omits the cleared field, or names the declared value |
| Reopen | the same model and `model_preferences` from `session.history`; the `session.attach` reply names the same values |
| Failure | the error a failed set gives; no fact, the adopted configuration unchanged |

Absence in the readback has one meaning: the configuration sends no value for
that field, so the provider's default applies. That is the state after clearing
a field the model declares no value for, and also the state of a field no one
set. A field the model declares a value for reports that value after a clear; it
does not become absent.

An older daemon rejects the action object as invalid parameters; the client does
not retry with a guessed complete selection. Plain strings remain accepted in
both request fields, and the readback still spells set values as plain strings,
so a client can send back what it read.

## Agent configuration adoption

Add one mutating Session method and one read, contributed by Agents in namespace
`session.agent`:

```text
session.agent.update {sessionId, branchId, agentId}
  -> {outcome: "adopted" | "unchanged"}
session.agent.get {sessionId, branchId}
  -> {agentId?}
```

The update uses existing `sessionMethods` admission/cancellation and supports `main` only.
Agents resolves a currently available profile by exact ID. Its `systemPrompt`
replaces the `dim/session` entry. An absent profile model preserves the adopted
model and preferences. A specified model adopts the resolved target's defaults,
including when it names the current model. Names/descriptions remain UI data.
No tool list, permission or Session ownership record is written.

PromptSources constructs the entry with its current identity, main branch scope,
System delivery, order and content hash. Empty prompt text revokes the entry. Base
instructions, Skills, AGENTS.md and environment sources keep their own entries.

Prompt's existing branch service gains a resolved-source operation. Its data is an
optional `ModelSelection` and a list of `{target: PromptSourceTarget, entry:
PromptEntry | null}`; null revokes that target. The Rust binding reuses these types
and Prompt's current loaded-source representation, derives the configure targets
and freezes the values in the existing operation's pending record. Each non-null entry
must match its target source/scope; System entries require branch scope, matching
the ordinary source-loading contract. It writes the
existing configure command, enters the same Dispatcher/queue and publishes through
the existing result path. The caller never writes the adopted result directly.

The service keeps the existing branch `Prompt` key and branch instance identity.
`configureLoaded` is asynchronous and returns the existing configuration outcome;
dropping its waiter does not revoke a committed command. Prompt owns cancellation
on supersession/unload. This adds no second service key or named-service adapter;
cross-language exposure remains C4's work, not an assumed F3 prerequisite.

**The record and its readback.** The adoption stamps the profile's id into
`metadata` of the `context/configured` settings it publishes, materializing the
previous configuration when the profile names no model. The record names the
profile this branch last adopted, whose prompt the branch runs. A model selection
or a preference update carries it into the new configuration, so `/model`,
`/effort` and `/fast` keep it. Only another adoption replaces it, including the
adoption of a profile that names no model: that adoption records its own id and
keeps the current model and preferences. An identical adoption still writes
nothing and reports `unchanged`: the record is part of the settings the
comparison covers.
The record is the adopted configuration's own metadata, not a new identity —
`SessionInfo.agentId` stays the Session's creation agent.

The record can name a profile a client cannot resolve through `agent.list`: one
that has since been removed or closed, or a Team-owned profile, which
`agent.list` does not list. The branch still runs that profile's prompt, so
`session.agent.get` still answers its id. A client that does not find the id in
`agent.list` shows it as a profile it cannot resolve, not as
`SessionInfo.agentId`, whose prompt is not the one that runs.

`session.agent.get` answers the record from the branch's published `PromptSnapshot`,
the derived value `session.attach` reads its `model` from, so a child cut after the
adoption answers the parent's profile and one cut before answers none. Absent means
the branch's effective configuration was never adopted from a profile; the client
then shows `SessionInfo.agentId`. An ended branch answers `branch_ended`, the error
the Session already gives for an operation on it, an unknown branch
`session_invalid_input`, and a missing branch id is refused `invalid_params`. Both
methods are v3 and are listed through `session.methods`: a v1 or v2 client has
`unknown_method`.

This is Prompt configuration behavior, not runtime infrastructure. `ConfigureUpdate`
stays what a branch adopts when it opens; the runtime change goes through Prompt's
`configure` operation. Source-name-only loading cannot
carry selected profile text without mutating a shared source behind another
request's back; frozen values avoid that staging state and additional locks.

```text
/agent ID -> existing sessionMethods dispatch
          -> Agents resolves profile; Provider resolves optional model
          -> Prompt registers frozen values and writes configure-request
          -> existing Dispatcher, adoption queue and atomic publication
          -> Prompt consumes facts; reply adopted/unchanged
          -> later requests use the configuration and existing tools
```

PromptSources' explicit refresh uses its existing dynamic `CHECKED` sources,
matching periodic refresh. It does not reload static base/Session sources and so
cannot restore the creation-time prompt after a switch. Opening already preserves
System entries. Restored Sessions retain adopted prompt/model facts; new branches
inherit their cut, and existing branches do not follow later main changes.

### Decisions

| # | Decision | Rejected alternative | Why |
| --- | --- | --- | --- |
| D1 | An adoption from a profile records, in the adopted configuration's `metadata`, the id of the profile whose prompt the branch runs; a model selection or a preference update carries it and only another adoption replaces it, and `session.agent.get` answers it | A profile reference kept by the Agents Session entry, a new adoption event, or a write-only profile | Clients need a readback that survives another client, reconnect and restart, and the adopted configuration is already the branch's durable fact; its metadata is descriptive data on that fact, not a new identity beside `SessionInfo.agentId`. The record rides the configuration because the profile's prompt does: clearing it on a model change would label the branch with a creation agent whose prompt is not running. Entry state would be lost on unload and would need its own event, and a write-only profile leaves the client unable to tell which profile the branch runs |

## Ordering and failure

Already prepared requests and their tool handlers are unchanged. Later preparations
use adopted facts. Resolution/validation failure leaves configuration intact.
Prompt retains its existing supersession, cleanup and unchanged outcomes;
supersession uses the existing configuration error behavior. A lost response is
not automatically retried because adoption may have committed. Closing a profile
after copying its values does not revoke adopted content. Provider credentials are
not copied into prompts or persisted configuration facts.

One CLI awaits each command before sending another command/input. Across clients,
a preference candidate can be prepared from a prefix preceding another client's
change; Prompt ordering can then adopt that candidate's older base model/settings.
This is a known limit, not a concurrent patch guarantee. Record it for consolidated
configuration design. A clear is a preference candidate too and has the same
limit; it never resets the sibling. Moving the read into Prompt's queue would also require
validating the delta against whichever model that queue then contains. The
current Provider operation asynchronously resolves catalog/protocol metadata in
the App Server and returns a complete typed selection; Prompt's queue accepts
that selection, not Provider's business preference type or a resolver callback.
Adding a Provider dependency or a new deferred validation/patch contract is not
part of this design. Keep the captured-candidate semantics without revisions,
CAS, retries, a global lock or another serialization layer.

Errors reuse existing invalid-parameter, Agent-unknown, model/provider,
configuration-superseded, reload/interruption and Session-closed contracts.

## Scrollback interaction

Both native TUI modes draw the model label and its effective reasoning effort
in the theme's highlight colour on the right side of the composer's top border.
With fullscreen mouse reporting enabled, clicking the visible model label opens
the existing `/models` picker without discarding the draft. Only a press and
release on the same label cell counts; dragging, resizing, a hidden label or an
open overlay cannot activate it. Esc closes the picker and returns to the draft.

```text
╭────────────────────── provider / model · high ─╮
│ draft                 [click model label]     │
╰───────────────────────────────────────────────╯
                         ↓
               /models picker · Esc returns
```

Commands run at the existing idle prompt. Bare `/effort` and `/fast` read the
adopted provider/model identity from public `context/configured` history/notifications
and show supported choices from the existing `provider.catalog` response, without
mutation or a new query method. Bare `/agent` uses existing `agent.list` IDs, names
and descriptions; selection uses an exact ID. Empty/unavailable choices are explicit.

At Home there is no adopted model yet: the top border's preview is the model the first
message's Session adopts, so the same commands act on it. Bare `/effort` and `/fast`
list that model's advertised choices, and a value is held for the Session the first
message creates instead of writing the shown one. The preview reported the model's
saved reasoning effort, which the dialog marks current; a value chosen here replaces
that member and leaves the other one alone. The first creation carries the held
members as its `modelPreferences`, over the member `--effort` named, because the
Home choice came after the launch flag. An inherited model (`/new` after a Session)
keeps its `modelFromSession` creation, which states no preferences: a valued form
there is refused with `The next Session inherits its model; run the command there.`,
while the bare forms still list the shown model's choices. Nothing is saved as a
default at Home: neither a choice nor the dialog writes provider preferences.
The held value is dropped once the Session exists, and by a `/models` pick at Home,
because it was chosen for the model that pick replaced. Until then it stays held: a
second value for the same member replaces the first and keeps the other member, and
a first message whose creation fails leaves it held, so the next message's creation
carries it. A Home showing no model at all answers that there is nothing to configure
and names `/login` and `/models`.

In both native TUI modes, bare `/effort` (alias `/reasoning`) opens an inline
single-choice dialog in place of the composer, using the AskUser prompt's border
and numbered rows. It lists only the adopted model's advertised efforts, including
the model's declared reasoning-off option. The effective effort is marked
current and initially focused; an absent preference is shown as Model default,
without inventing an effective value. ↑/↓ or 1–9 move the selection, Enter applies
it through the same command as `/effort VALUE`, and Esc closes without a write.
Loading, an empty choice list and catalog errors are visible in the dialog and
remain cancellable. A selection from a different adopted model is not applied;
the user reopens `/effort` for that model. The dialog does not save model defaults
or answer a pending AskUser question; that question resumes when it closes.
The line client still prints choices, and explicit-value forms are unchanged.

```text
╭─ Reasoning effort ────────────────────────────────╮
│ relay / reasoner                                  │
│ Current: medium                                   │
│                                                   │
│   1 ( ) low                                       │
│ › 2 (•) medium                                    │
│   3 ( ) high                                      │
│   4 ( ) none                                      │
│ ↑↓ move · 1-9 select · Enter apply · Esc cancel     │
╰───────────────────────────────────────────────────╯
```

```text
> /effort high
Reasoning effort configuration adopted: high
> /fast off
Service tier configuration adopted: off
> /agent
ID                 NAME              DESCRIPTION
<agent-id>         Reviewer          Review changes
> /agent <agent-id>
Agent prompt/model configuration adopted; Session tools unchanged.
> /fast on
Error: this model does not advertise priority/default service tiers.
> _
```

Enter submits a command; errors keep the prompt and Session. Ctrl+C/EOF keep the
existing behavior for turns. Ctrl+C during configuration waits for its accepted
operation's result before another line; the reply may describe an already adopted
change. Further interrupts keep waiting and are consumed before returning to the
editor rather than clearing or exiting the next draft. Lines wrap at terminal width and use existing escaping. The
line client has no dialog, input queue or typeahead change. Command text does not
become model input; headless prompt/stdin content keeps its literal meaning.

## Impact and verification

| Area | Necessary change |
| --- | --- |
| Provider / current model-update entry | Apply preferences to an adopted base when no target is supplied; apply the per-field set/clear patch, clearing one field from the model's declared configuration while keeping the sibling; preserve explicit-target behavior. |
| App Server `session.attach` | Derive the reply's `model` and `modelPreferences` from the latest adopted configuration, falling back to the creation configuration. |
| App Server `session.model.preview` / TUI Home | Read the prospective model without creating a Session; stored-selection reads cannot resolve startup overrides or automatic fallback. Reuse creation's resolver. |
| Agents Session entry | Resolve a profile and submit prompt/model through one contributed method, and answer a branch's recorded profile from its published snapshot. |
| Prompt | Accept frozen sources through its current command/adoption path; expose adopted ModelConfiguration in its existing published snapshot. |
| PromptSources | Reuse System-entry construction and refresh dynamic sources only. |
| CLI | Three commands, choice display and replies. |

New public content is the absent-target model-update semantics, the per-field
clear action and the attach reply's current source, the Agent Session methods and
the adopted configuration's profile record, Prompt's resolved-source operation
and its derived configuration snapshot field, plus the pre-creation model read.
Each serves the operations above.
No core port, durable event, persistence format, loader option, lifecycle stage,
dependency manager or general configuration registry is added.

Reuse public flows: actual Provider HTTP requests check effort/off/tier mapping and
untouched settings; transport checks both model-update forms, the per-field
clear applied beside a set and a clear that changes nothing, and rejection
without adoption; Prompt lifecycle checks atomic adoption, supersession, failure,
unchanged and restoration; CLI binary/PTY flows check routing and recovery. Include absent
and present profile models, empty prompts, unchanged tools/permissions/owner,
refresh after switching, child cut inheritance and an already bound request.
Verify that preference reads use the published snapshot after adoption and
restore, without history replay on each command; concurrent clients retain the
documented complete-candidate ordering rather than a delta-merge guarantee.
Do not test private queue/helper calls. Run graph/check when implementing the
Session entry registration, not for this design document.

The clear flow runs through the existing transport product-protocol test: adopt
a model with both preferences, clear one and observe the sibling and the other
settings unchanged, clear the other and observe the field absent, repeat the
same clear and observe `unchanged` with no new `context/configured`, then
re-attach and read the same model and values from the reply and from history.
Switch to another model and re-attach to observe the reply's `model` follow the
adopted one. Each malformed action is rejected without adoption.

Ablation: existing profiles replace a mode store; facts replace a preferences cache;
existing model-update fields replace a separate parameter method; frozen values
replace mutable staging; existing Prompt ordering/opening replaces new lifecycle
logic. The Session entry serves the user operation and the resolved-source path
supplies immutable content. Neither owns another module's state.

## Rule check

| Rule | Application |
| --- | --- |
| §4.1 | Existing Prompt commands request changes; Prompt writes adopted facts. A clear is a configure request like a set. |
| §4.2 | Prepared requests/bindings retain handed-over configuration. |
| §4.3 | No before callback or entry-side adoption; entries check shape and scope. |
| §4.4 | No core business branch; Provider owns mapping and Prompt owns adoption. |
| §4.5 | ConfigurationPublisher commits prompt/model facts atomically. |
| §4.6 | Context follows existing adopted configuration and consumed inputs/results. |
| §4.7 | Public profiles, model resolution, published Prompt state and Prompt operations. |
| §4.8 | Existing infrastructure suffices; no mechanism-owner requirement. |
| §4.9 | Only adopted facts are durable; names, choices and replies remain UI data. A clear stores no state; the readback stays derived. |
| §1 / D1 | Process catalogs, Session entry and branch state keep their owners; App Server entries expose adoption and pre-creation resolution without owning model state. The preview is not a Capability. |
| D2 | No registry/manager wiring part; the entry serves profile adoption. |
| D3 | Dependencies point outward; Provider lookup per call does not gate core loading. |
| D4 | Business changes adopt data without loader edits/reloads. |
| D5 | Client methods and the resolved-source operation have data-only contracts; Rust uses existing types. No new cross-language framework contract is assumed. |

## Requirements raised to mechanism owners

None. Timeline, Dispatcher, envelopes, assembly/lifecycle and Session/branch
facades remain unchanged. The known concurrent-candidate limit is not a request
for new infrastructure.
