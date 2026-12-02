# ExternalAgent

Scope: optional App Server process plugin. Design proposal for [#1898](https://github.com/arcships/dim/issues/1898). [中文](../../zh/design/plugins/ExternalAgent.md)

## 1. Use and scope

A Dim leader delegates a coding task to an enabled, locally installed agent in its current workspace. For example, the leader asks Codex to fix a failing test, continues its own work, receives Codex's final answer and can ask the same Codex conversation a follow-up. The external agent uses its own account, model, tools and history. Changing the leader's model has no bearing on an external member.

The package contributes one member kind, `external-agent`, to [Collaboration](Collaboration.md). Installation and activation are optional. A desktop distribution can offer the package and its settings. The base CLI needs no package or special command. On a shared daemon, availability follows the server configuration and the Session's existing admission of the `agent` tool. Client connection lifetime has no execution meaning.

```text
leader branch -> agent request -> Collaboration -> ExternalAgent -> hostPlatform -> agent CLI
                                    |                  ^                            |
                                    |                  +---- native protocol -------+
                                    +---- delivery, approval, result -> leader branch
```

| Owner | Responsibility |
| --- | --- |
| Collaboration | Owns delegation identity, team addressing, leader hold, delivery, decisions, cancellation intent and exactly one terminal settlement for a delivered request. Its report wakes the requesting branch. |
| ExternalAgent | Owns the enabled catalog, leader-to-external-conversation binding, active protocol exchanges and their cleanup. One private adapter per protocol family translates operations and replies. |
| Execution host | Owns process tasks, stdio, workspace confinement and process-tree termination. ExternalAgent retains the task ID needed to operate each child it starts. |
| External agent | Owns its conversation and the actions it takes in the specified cwd. Its native conversation ID is opaque to Dim. |
| Client | Reads availability, existing Collaboration facts and exposed activity. A client may edit settings through the protected management API. |

## 2. Registration, identity and storage

One process row suffices for a local workspace. In its apply phase it registers cleanup, its Settings source, its management namespace, and its member handler with Collaboration. These registrations have the calling row's lifetime. Duplicate member kinds fail registration. Collaboration has no dependency on an installed provider. Withdrawal stops new calls and the retiring generation settles or releases its accepted work. The package needs no Session or branch part, tool declaration, model provider, scheduler or separate adapter loader. A TypeScript package can ship independently and uses the same data faces as a native implementation.

| Process face consumed | Owner and use |
| --- | --- |
| `collaborationMembers.register(kind, dispatch)` **proposed** | Collaboration owns the registration. One generation-bound handler receives the typed operations in §6. The callback is the callable contribution in [rutis usage R6](../rutis-usage.md#r6-contributions-register-with-their-owner). The kind is a routing key. |
| `hostPlatform` | The workspace execution host. Use program and argv, host confinement, piped stdin/stdout and a separate bounded stderr tail. Use the owner's write/read, wait, kill and settle operations. [Resource faces](../resource-faces.md#3-process-and-task-services) |
| `settings`, `managementMethods` | Register the user-scoped source and protected-local methods in Appendix A.1. Settings owns revision checks. [Settings](../appserver/settings-service.md) · [Management methods](../../typescript-plugin-authoring.md#process-owners-and-management-methods) |
| `pluginFiles` | Acquire a row-scoped file lease for atomic read/change/replace of the member mapping. [Storage binding](../../typescript-plugin-authoring.md#process-storage) |

The row provides its behavior through these owner registrations. The only proposed new named service is Collaboration's registration face. It must have the same catalog name and dispatched operations for Rust and package callers under the [service-face contract](../service-faces.md). A registered handler and a per-run event callback are the only callable references in the member protocol. All payloads, results and errors are data. Callbacks run outside file leases and Timeline commit locks.

An agent address is `external-agent:<node>:<agent>`. A member address pairs it with the vendor's `extSessionId`. Authorize the pair against the calling leader for **every** operation. A different leader, including a fork, sees an unknown member. An ID collision cannot transfer ownership. Keep the leader's Session and branch identity on the request. A continuation uses the stored cwd on the stored agent's node. Reject a different workspace or endpoint before launch. The external ID never goes to Dim's Session attach, stop or history APIs.

Persist the format-1 payload `{format: 1, members: [{leaderSessionId, agentId, extSessionId, cwd}]}` in `external-agent/members.json`. Prepare the directory through the storage owner. With the lease held, a missing file means an empty catalog of members. Reject an unreadable file, an invalid or unknown format, and preserve its bytes. Changing the mapping is atomic across concurrent members. A task ID, PID, request ID, pending decision, vendor transcript and credential have no place in this file. Collaboration's Timeline holds the durable delegation outcome. The vendor retains the conversation.

## 3. Lifecycle

### 3.1 Delegation

1. Collaboration admits the existing `agent` call, records its request and dispatches `run` in its own task. ExternalAgent claims the request and member before asynchronous I/O. A second run for a busy member fails before sending a prompt. Distinct members may edit the same workspace. Assignment of separate worktrees, when desired, belongs to the caller.
2. ExternalAgent checks enablement, endpoint, cwd and storage. It opens or resumes the native conversation, persists the binding and hands off the prompt. For Codex the handoff is the accepted turn ID. ACP has no early prompt acknowledgement: handoff is the complete prompt frame written to the initialized session. This acknowledges local delivery only. A driver that learns the native ID during submission must retain its first events until the mapping is durable. ExternalAgent calls `started` at this boundary. Collaboration commits delivery, acknowledges the callback and returns the member address in tool-result content. Serialize the first ask and the terminal reply behind delivery, including when an agent immediately asks or finishes. A driver that needs approval before it can establish this handoff must decline that launch.
3. Once delivered, the task survives the end of the leader's turn. Progress is bounded, in-memory, scoped to this request. The terminal reply carries the vendor's final assistant text for the last prompt. Prefer an explicit final-answer field. For a protocol with deltas, assemble the corresponding assistant message exactly once. Tool output, stderr, reasoning, replayed history and earlier turns never become the answer. If the final answer is empty, report that honestly.
4. A rejection before `started` is a delivery error. A runtime failure after delivery is a failed member result. Collaboration commits the result and sends its existing report input. Losing the process, handler or reply after a prompt may have reached the agent leaves effects uncertain. Do not resend it. Release the child when reachable and preserve an established binding. A later, explicit request may resume the conversation.

### 3.2 Permission asks

Route each pending vendor ask, including the requested action and its reviewable arguments, to the **requesting branch** through [member approval](../subagent-tool-approval.md). The leader's decision tool runs under that branch's Permission and Approval. ExternalAgent maps the admitted decision back to the specific live ask. Scope the ask by leader, request and native ask ID. Select a one-use response, and explicitly reject or cancel if it cannot express the decision. A stale or duplicate decision returns `not_pending`. Withdraw unresolved asks on cancellation, terminal reply or disconnect. A question requesting user input is a different protocol operation and cannot be answered as an approval.

Enablement authorizes offering the integration. External tools run with the vendor's own account and the host's effective confinement. A driver must preserve that boundary: use its asking mode or a mode that refuses operations requiring a decision it cannot obtain. Never silently answer approval requests, select persistent grants, disable sandboxing or forward arbitrary user flags/env that override these choices. The authorization of individual operations the agent never asks about depends on execution-host confinement, not Dim's approval dialog. [Approval scope](../../adr/003-approval-scope.md)

### 3.3 Cancellation and close

| Operation or race | Observable outcome |
| --- | --- |
| Turn interruption before delivery | Collaboration suppresses pending delivery. A cancelled launch sends no prompt if still unsent. Any racing native acceptance is cleaned up and never resubmitted. |
| Turn interruption after delivery or UI detach | The task continues. A branch stop, explicit member cancellation or leader close goes through Collaboration's detached-work rules. |
| Cancel a running request | Address the exact request even before the external ID is known. Send the native interrupt, end pending asks and await the adapter's terminal signal. A cancel acknowledgement alone cannot establish the outcome. Preserve a completion that already won the race. A stuck process can be ended by explicit close. |
| Close the member | Stop its work, reap and settle the owned process, then atomically remove the mapping. After removal, another close returns the same absent-member response without a second side effect. A multiplexed transport releases only the addressed member and reaps the shared process when its last user leaves. A vendor conversation may still exist in the vendor's history. |
| Provider unload or process/transport failure | Stop admission and outstanding asks, end the children of the retiring generation and settle calls. Collaboration reconciles against its committed delivery and terminal facts. A late reply cannot issue a second report or change a newer request. |
| Leader close, idle unload, deletion, server restart | Collaboration settles its own work. The plugin retains established member bindings until explicit close. A deleted leader's binding is inaccessible to other leaders. |

### 3.4 Execution placement

For the local package, the selected workspace and its `hostPlatform` are on the same execution endpoint. Use host-supplied workspace, cwd and authorized roots. A driver only interprets the vendor protocol. It cannot choose another host, widen roots or take a shell-command string from the model. A client disconnect leaves the execution host in place. A lost **execution** endpoint fails just its affected requests. The protected cleanup path must reap plugin-started process trees even if the package runtime dies while the host stays up (§9).

An independently deployed execution endpoint would need its own placement and lifecycle under the [endpoint contract](../execution-environments.md). A remote bridge, when needed, is a structural loader row managed by PluginManager. No local loopback bridge, node directory or cross-App-Server transport is required to delegate to a local binary. Delegating to another Dim App Server is a separate [member kind](https://github.com/arcships/dim/issues/2382).

### 3.5 Restore after reload or restart

Load the mapping without starting processes. A new request to an idle stored member must reopen the exact native ID and cwd, using ACP `session/load` or the vendor's native resume operation. Suppress replayed updates and old asks during load. Send the new prompt only after restore succeeds. A missing conversation, changed credentials or incompatible executable returns `restore_failed` with a bounded reason and preserves the record. Never substitute a new conversation. A restart does not replay an unfinished request. An unacknowledged first delivery may leave an idle mapping; listing that leader's members allows inspection, explicit reuse or close.

## 4. Protocol adapters

Keep one private adapter per wire protocol in the package. It opens or resumes the native conversation, sends the task, identifies the final answer and terminates the correct turn. Protocol frames, command-line flags and vendor authentication stay inside the adapter. A binary name and a different argv do not justify another adapter.

| Integration candidate | Public entry point | What the adapter must establish |
| --- | --- | --- |
| Codex | Start `codex app-server --listen stdio://` and initialize its JSON-RPC connection. A thread names the conversation and a turn names one execution. | Use `thread/start` or `thread/resume`, then `turn/start`. Collect the final assistant item and settle on its turn's `turn/completed`. After `turn/interrupt`, wait for the actual terminal status. Route command and file decisions through the requesting branch. [Codex App Server](https://developers.openai.com/codex/app-server) |
| OpenCode and Kimi Code via ACP | Launch `opencode acp` or `kimi acp`. Both expose a JSON-RPC agent on stdio. [OpenCode ACP](https://opencode.ai/docs/cli/acp/) · [Kimi Code ACP](https://moonshotai.github.io/kimi-code/en/reference/kimi-acp.html) | Share initialization, new/load, prompt, update and permission handling. Only advertise client capabilities actually implemented. A prompt response concludes the turn. Cancel the pending prompt explicitly. Updates outside that request cannot settle or wake a different delegation. Qualify each binary's native restore and permission behavior independently. [ACP session setup](https://agentclientprotocol.com/protocol/session-setup) · [ACP prompt turns](https://agentclientprotocol.com/protocol/prompt-turn) |
| Claude Code | Use print mode with stream-json input and output plus verbose output. Pass the explicit native session ID to `--resume` when continuing. [Claude Code CLI](https://code.claude.com/docs/en/cli-reference) | Keep input acknowledgement, streamed content and terminal result separate. Qualify a permission channel or a mode that denies unanswered asks. Confirm terminal status and reap the child. Selecting the most recent conversation in a directory is ambiguous when two members share a cwd. |

Start with Codex to verify end-to-end delegation. Add a second protocol when an actual integration needs it. Documented commands identify candidates. An integration enters the eligible catalog only after the §7 flow passes on a pinned version, the executable is detected on the workspace host and the user enables it. A newly detected or incompatible binary is not offered to the model.

## 5. What the model sees

In this example the local endpoint is named `local`. After acceptance, the `agent` tool result includes, for example, `{"status":"running","agentId":"external-agent:local:codex","extSessionId":"<native-id>"}`. The leader continues working. On completion, Collaboration’s `dim-agent-report` reaches the requesting branch. The leader can use `result` for the full answer, `read` for activity or the same member address for another task. The parent receives no raw stdout or history replay. The external agent receives the task text and explicit team messages.

## 6. Interfaces (summary)

Proposed provider dispatch required from Collaboration. The leader identity and execution context are supplied by the host. The model supplies a target and its task or message. Calls selecting a member include both address fields. External members remain addressable in the existing delivery format: `agentId` selects the provider, and its native ID occupies the delivery's existing `sessionId` field.

| Operation | Required inputs → result |
| --- | --- |
| `catalog`, `members` | Leader and execution endpoint → eligible agent addresses, or that leader's member addresses with running/idle state. Report `running` for active work, `idle` for a live idle conversation and `not_running` for a stored member with no live process. |
| `run` | Leader branch, request ID, target, optional external ID, trusted execution scope and prompt, plus an async event receiver → `{outcome, text, reason?}` or a typed delivery error. Outcomes are `completed`, `failed` and `cancelled`. Events: `started(extSessionId)`, `ask(askId, action)`, `askEnded(askId, outcome)`. Ordered per request. |
| `cancel`, `close` | Leader and request ID → stop that request. Leader and member address → close that conversation binding. Cleanup remains available after disabling a driver. |
| `answer` | Leader branch, request, member, ask ID and admitted one-time decision → applied or `not_pending`. |
| `message` | Leader, member, authenticated sender and append/steer text → accepted in the active request or `member_not_running`. Append follows the current prompt in the same conversation. Steer first interrupts that prompt, waits for its terminal response, then sends the follow-up. Keep the member busy until the last queued prompt ends. Explicit cancel discards pending follow-ups. |
| `read` | Leader, member, request cursor and limit → bounded activity page with next cursor. A new request resets the live view. Unavailable activity after unload is explicit; durable final text remains with Collaboration's result. |

Errors distinguish `not_enabled`, `not_installed`, `wrong_node`, `node_unavailable`, `auth_required`, `storage_unavailable`, `launch_failed`, `not_in_team`, `busy`, `restore_failed`, `not_pending` and protocol failure. Unknown or foreign member lookup has one caller-visible refusal. Diagnostics identify agent and operation and omit credentials and raw transcripts. A refusal by the vendor or an abnormal exit after delivery produces a failed report with the relevant reason.

## 7. Acceptance

- Without the package, a native member still works. Installing registers one member kind; enabling a detected driver makes it visible through the ordinary `agent` tool. A disabled driver, missing binary, wrong endpoint, or corrupt store refuses launch without prompting a vendor.
- In a disposable workspace, delegate a real file edit to a pinned agent. Observe the edit, the running address and exactly one report on the requesting branch. Close the client during the run, reconnect and read the same result. A fork or second leader cannot read, resume, answer or close it.
- Exercise an allow and a refusal, a late answer after cancellation, and a protocol offering only a permanent grant. Verify the vendor receives only the admitted decision and the denied edit never happens.
- Race cancel before acceptance, completion against cancel, a second request to a busy member and provider loss after the native agent accepted work. Check leader settlement, absence of duplicate prompts/reports and process-tree cleanup. Repeat with a killed package runtime while the App Server survives.
- Restart the server, send an explicit follow-up referring to a fact supplied only in the first task and verify the same native ID. Force a failed restore, then repair it and retry. No new conversation is opened on failure. Confirm explicit close removes the binding.
- Replay recorded driver frames with fragmented or combined reads, repeated deltas/final items, unrelated turn IDs, bounded stderr and premature EOF. Verify one final answer or a typed failure. For a shared vendor host, cancelling member A must leave member B's conversation usable.

## 8. Rule check

| Rule | Application |
| --- | --- |
| Principles §1, §7.2; ADR 002 D1/D2 | One process plugin owns conversation bindings, protocol I/O and their lifetime. It contributes a member implementation, consumes no Timeline, and adds no Timeline Capability. Collaboration owns the branch behavior. Adapters are private to the plugin. |
| §4 rules 1–3 | Delegate and settle through Collaboration. A handed-off action can only be cancelled. No before callback, synchronous commit-lock call or direct write into a leader branch. |
| §4 rules 4–7 | Core mechanisms carry no vendor knowledge. ExternalAgent reads no Timeline batches. Adopted inputs and tool results carry model-visible content. Cross-owner access uses only declared public operations. |
| §4 rules 8–9 | §9 identifies the required owner operations. Progress and partial text are transient. No new Timeline fact or context channel. |
| ADR 002 D3–D5 | Dependencies point from the optional contributor to stable owners. Installation belongs to PluginManager, enabled entries to Settings, native conversation bindings to pluginFiles. The registered member contract uses data plus scoped callbacks in every binding. |

## 9. Requirements raised to mechanism owners

### 9.1 TypeScript binding of Session notices

An optional `externalAgent.activity` notice carries `{agentId, extSessionId, requestId, entry}` through the [Session notices owner](../appserver/session-notices.md) to attached clients. A per-connection management callback cannot broadcast to the leader's subscribers. A foreign owner needs a supported emitter before advertising this view. No replay, new Timeline event or dependency on a desktop window. Delegation, approval, final reports and the pull-based activity read work independently.

### 9.2 Collaboration member providers

[#1898](https://github.com/arcships/dim/issues/1898), Collaboration. Native membership currently addresses Dim Sessions. Its read-only directory cannot register behavior. Supply the owner registration and dispatch in §2/§6, using the existing contribution lifetime, typed binding and wire parity. A second tool or a search through loader rows would duplicate admission and settlement. Keep current Timeline batches and make a single owner reconcile the delivery/cancel/reload races in §3.

### 9.3 Member-approval route accepts provider asks

[#1898](https://github.com/arcships/dim/issues/1898), Collaboration. The native approval path addresses a member Session. It must also carry a registered provider's request-scoped ask, review details, answer and withdrawal. Reuse the [approval route](../subagent-tool-approval.md) and the leader's existing input/withdraw semantics. Loss of the provider expires the ask. No additional decision tool or direct client prompt.

### Execution-host cleanup

[#1898](https://github.com/arcships/dim/issues/1898), ExternalAgent with HostPlatform. Piped argv execution, explicit kill, wait and settle already have a face. Dropping a wait cancels that wait only. Demonstrate owner-side cleanup when a foreign runtime dies, including a launch whose reply was lost. If row-scoped cleanup cannot be composed, raise that precise process-lifetime requirement with HostPlatform before qualifying such a binding. Never infer termination from a socket closing. This affects resource reclamation; leader facts retain their existing order.

## Appendix A. Management

### A.1 Management methods

Register protected-local `external_agents.list` (optional refresh), `external_agents.set_enabled` and `external_agents.configure` through managementMethods. List returns the user Settings revision, availability, node, detected agent, protocol, version and enabled state. Mutations take node, agent and optional `expectedRevision`; configure accepts the executable and supported adapter options. With a revision, a stale write yields a conflict. Otherwise use an owner read followed by CAS. Enabling an entry takes effect on the next admission; disabling stops new runs, keeps established bindings and permits cleanup. Only the trusted user source can configure executables. Detection honors an explicit path, otherwise searches trusted installation locations; never discover an executable from the project directory. Protect secret options under the [Settings owner contract](../appserver/settings-service.md#12-decision-secrets-belong-to-their-owner) and exclude their values from list replies. Clients discover these methods through the [client contract](../clients.md).
