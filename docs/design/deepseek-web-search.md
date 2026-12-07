# Provider web search on the official DeepSeek Responses route

Scope: process, Session and branch. Issue: #1835. Delivery status belongs in
the issue. [中文](../../zh/design/deepseek-web-search.md)

## 1. Use and scope

DeepChat reaches Dim through the App Server and needs a search button that works
for one message without changing the Session. On the official DeepSeek
Responses endpoint (`https://api.deepseek.com/responses`) with
`deepseek-flash`, the provider runs `deepseek_web_search` itself and streams
search calls, results and URL citations as model output. Dim neither executes
those calls nor asks for approval; it stores the provider's replay record and
hands it back unchanged on the next request to the same endpoint and model, so a
follow-up after reopening the Session sends the same record without searching
again. Whether the search snippets enter the later model context depends on the
upstream endpoint; in practice the reply keeps the answer text, not the
snippets.

The route is deliberately one combination. The built-in DeepSeek Chat
connection, another Responses endpoint, a proxy base URL that serves the same
model id, and a connection that overrides `Host` are unchanged. `aimux-providers
= "=0.7.0"` already implements the wire contract; this feature is the Dim side
of it.

The owners are the Provider (route and catalog fact), the aimux adapter (request
and stream translation), the Loop (turn switch), ModelProvider/Output (model
output facts), the App Server (client projection) and the SQLite/PostgreSQL
store (format marker).

## 2. Route and capability

`deepseek_responses_base_url(protocol, base_url, model_id, has_host_header)` in
`dim-agent-types` is the single predicate: `OpenaiResponses`, the normalized
endpoint exactly `https://api.deepseek.com/responses` (trailing `/` and one
trailing `/responses` removed, query ignored), `deepseek-flash`, and no `Host`
header. It returns the base URL the Open Responses model appends `/responses`
to.

- The aimux adapter builds `create_open_responses("deepseek", base)` and its
  `providerOptions` namespace is therefore `deepseek`; every other
  `OpenaiResponses` connection keeps the OpenAI-specific Responses provider.
- The Provider catalog derives `providerWebSearch` (`CatalogCapabilities` and
  `ModelCapabilities`, false and omitted by default) from that predicate when it
  serves a static record. It is a route fact, not an editable capability and not
  stored in the provider record, so changing the base URL moves it. The adopted
  `ModelCapabilitySnapshot` of a model the Provider catalog selected carries it
  to clients through `context/configured`; a configured model file
  (`--model-config`) snapshot does not carry the field, and
  `session.submit.webSearch` remains available either way.

## 3. Per-turn switch

`session.submit` gains optional `webSearch`; the daemon advertises
`session.submit.webSearch` in `HelloResult.features`, and a client sends the
parameter only when it sees that feature. The input persists it as
`InputMessageData.web_search` (snake_case like the rest of that struct).

The Loop owns the value for a turn: an input that states a value replaces the
turn value for the next request; an input that states none keeps it. A
`steerSequence` replacement carries the queued input's declared `web_search`;
an explicit `steer` replacement carries content only and therefore keeps the
turn's current value. The first request of a turn, every local-tool
continuation request and a request that replaces a steered one therefore carry
the current value; `turn/end` ends it and the next turn starts from its own
inputs (absent means off). The value is written to
`ModelRequest.metadata.webSearch`, so `context/prepare`/`model/call` record what
each request used.

The request boundary reads that field. `true` off the official route fails with
`invalid_request` before any exchange, and `true` on the route adds
`providerOptions.deepseek.deepseekWebSearch: true`; absent or `false` declares
nothing. Combining the switch with a legacy `web_search` provider tool is
rejected by the locked provider before the exchange; Dim never sends provider
tools.

The official-route request omits `tool_choice` when the turn offers no function
tools, so the provider-declared `deepseek_web_search` stays selectable; a
request that offers function tools keeps its `auto` choice. DeepSeek's Responses
API disables every tool under `tool_choice: none` and cannot name a web tool in
`tool_choice`.

## 4. Model output

Two v3+ product events, neither with context reading flags and neither part of
open tool state:

| Event | Data | Meaning |
| --- | --- | --- |
| `step/provider-tool` | `turn_id`, `request_id`, `call: {callId, name, input, output, isError}` | one provider-executed call and the result the provider reported |
| `step/source` | `turn_id`, `request_id`, `source: {id, url, title?, providerMetadata?}` | one citation; `providerMetadata` keeps the provider's placement data (DeepSeek sends Unicode code-point offsets) |

The aimux adapter accepts provider-executed calls, results and URL citations
only on the official route, pairs each call with its result, and emits them as
`ModelChunk::ProviderTool` / `ModelChunk::Source`. Other protocols keep the
existing rejection. `Output` commits the events in stream order; a
provider-executed call never becomes a `MessagePart::ToolUse`, so the local
executor and approvals are never called. A source-only or search-only reply is
not an empty reply: a reply that carries only a URL citation completes normally
with that citation.

## 5. Replay record

The terminal `Finish.provider_metadata.deepseek.responseOutput` value
`{modelId, endpoint, items}` is `ProviderResponseOutput`. The adapter measures
its compact UTF-8 JSON (`serde_json::to_vec`) and fails the request with
`RequestTooLarge` when it exceeds 4 × 1024 × 1024 bytes; the record is never
truncated. It is stored on `step/model-content.response_output` and on the folded
assistant `Message.response_output` for every completed official-route turn,
including a turn with search off (whose terminal `items` may be `[]`).

A later request hands it back as the assistant message's
`providerOptions.deepseek.responseOutput` only on the official route that
produced it and for its model: the request reaches the official DeepSeek
Responses endpoint, and the record names that endpoint and the request's model
id. Any other route — another protocol, endpoint or proxy, or a connection that
overrides `Host` — omits it silently and the ordinary content parts are used.
Fork copies the events, and compaction replays only the messages retained from
`retain_from` onward, so the record follows its message.

The route fact is the one the connection already states. A request that carries
a temporary connection (a startup direct connection or a scoped route) reads
that source — its protocol, base URL and header names — which is exactly what
the connection resolver rebuilds the sending connection from. A Provider
catalog request reads the adopted snapshot's `providerWebSearch`, derived from
the same record route, base URL and effective connection headers, including a
credential header named `Host`. A configured model file reads its entry's
protocol, base URL and headers, as the adapter resolves the connection from
them. Counting and sending therefore judge one connection the same way, and a
credential header named `Host` is off the route for both. A Provider catalog
selection records the route fact it was adopted on in its internal metadata
(`providerWebSearch`); a later edit that changes the record's route fact (its
base URL, headers or a credential header) is refused when the Session's request
resolves, with the existing route-change error, until the model is selected
again. The context model the host resolves for that request applies the same
admission check before it builds the window facts, so a drifted record is
refused before any context budget is counted or auto-compaction starts. An
edit that leaves the route fact alone resolves as before. A selection saved
before the fact existed has no `providerWebSearch`, so it is admitted on the
record's live route: an unchanged route resolves its ordinary turn, and the
context model and the sending connection read that same live route. Selecting
the model again records the fact, and a later route edit is refused.

When a message carries a record, the context budget counts the larger of its
plain content bytes and the record's compact JSON bytes only when that request
hands the record back, using the same eligibility as the projection above; a
request that omits the record is charged its plain content only. A record near
the 4 MiB cap, or a very small declared context window, can exhaust the input
budget of the official route; auto-compaction then cannot shrink the retained
message carrying the record (it never downgrades a record to plain content) and
the turn fails. Another model or endpoint does not replay the record, so it is
not charged for it either; turning search off does not omit the record on the
official route.

The usage a Session reports and the budget of its next request are one
accumulated count. Plain content and record bytes are accumulated separately:
the saved count keeps the message content, and a second number keeps the record
bytes this history would hand back on the official route. Each read folds that
second number in only when the route it resolves now hands the record back, so
the reported usage and the next budget are the current route's count without
recounting history or replacing the saved epoch. A different model or a
connection off the official route drops the record bytes; selecting the official
route again adds them back.

## 6. Client compatibility

`input/message` is the only projected member change. A connection receives
`web_search` only at protocol v3 or later and only when its `Hello.features`
names `session.submit.webSearch`; the same gate applies to the `session.submit`
and `session.input_lookup` receipts, which project the event through the same
view as subscriptions and history. An old strict decoder therefore accepts
every input event, including a resubmission and lookup of an input written by a
new client. v1 keeps its frozen `{text, mode}` shape, and the v1
`context/prepare`/`model/call` projection strips `response_output` like other
provider continuation data.

The two new step events join `V3_EVENT_KINDS`; v2 and earlier never receive
them, and the in-repo client maps them to `EventContent::Other`. The v1 event
set excludes them.

## 7. Storage

SQLite `57→58` and PostgreSQL `1→2`, marker-only: no table, column or row
changes. A v57 daemon cannot decode the two new event kinds or the optional
fields, and startup decodes no stored event, so the marker makes it refuse the
store at open. The PostgreSQL admission transaction rewrites the marker, keeping
`store_id` and every row. The export envelope stays v1; its header reports
`store_format: 58`.

## 8. Not changed

`aimux-providers` and its lock, the export envelope version, and every other
provider's request, stream and rejection behavior.

## 9. Verification

Fixtures only (no key, no real model):

- An aimux adapter fixture with a scripted fetch at the official URL: the first
  turn declares `{"type":"deepseek_web_search"}` and yields the provider tool,
  citation (non-ASCII offsets intact) and response record; reopening and asking
  with search off declares no tool and replays the items in order, including
  `kind` and `signature`. A separate fixture pins the pre-request rejection off
  the route, the legacy-tool conflict against the locked crate, and the 4 MiB
  refusal.
- An App Server flow: capability discovery across the four route neighbors;
  the declared and undeclared connections across submit resubmission, lookup,
  live subscription and history; v3+ event visibility; the switch through the
  first call, a local-tool continuation, a steer and a new turn;
  `step/model-content` storage and the empty terminal array; zero local tool
  executions and approvals.
- A compaction projection test keeps the record only on retained messages; a
  storage test upgrades v57 in place, forks and exports a record; the
  PostgreSQL test upgrades a v1 store on a disposable database.

## 10. Rule check

- Capabilities and owners: Provider owns the route fact and catalog capability;
  the aimux adapter is the model boundary; Loop owns the turn switch;
  ModelProvider/Output owns the two output facts and the model content;
  SessionBroadcast and the App Server own projection; the store owns the format
  marker. Each part lives in the scope that owns its state (process for the
  catalog and provider adapter, Session for the Loop and history, branch for the
  events).
- Timeline: the switch and the provider-output facts are written where they are
  used (`model/call`, `step/provider-tool`, `step/source`, `step/model-content`);
  consumers read the Timeline. The replay record is a message property folded
  from `step/model-content`, never a side channel.
- Rebuild: the turn switch is derived from persisted inputs and requests; the
  record is derived from persisted events. No new durable state lives outside
  the Timeline.
- Compatibility: the hello feature is the only negotiation; the store marker is
  the only incompatible persistence change, and it follows the format decision
  rule.
- §4 rule 8: no new mechanism requirement; the wire semantics are the locked
  `aimux-providers` 0.7.0 contract.
