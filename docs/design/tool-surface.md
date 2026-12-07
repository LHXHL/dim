# Tool surface by Session kind

Scope: Session (which tools, guide entries and methods a Session mounts), with changes to the
Collaboration, Goal, Scheduler, EventHub and Questions Session parts.
Issue: [#2389](https://github.com/arcships/dim/issues/2389). Scheduler cadence and permission
semantics are left to [#2388](https://github.com/arcships/dim/issues/2388) and #2559. Delivery status belongs in the issue.

A Session declares every tool every enabled plugin registers, whatever the Session is for. A
member delegated to survey a crate declares `goal_update`, `schedule`, `loop`, `events`
and `ask_user`: the Scheduler tools refuse it at the handler, no client sets a member's goal,
no route answers a member's question, and following external events is not its task. An automation
Session that no one can answer declares `ask_user`, the Scheduler tools and the approval decisions.
This design fixes the tool set once, when the Session is created, from what the Session is: each
plugin decides from the Session's creation configuration whether its tool part mounts, and keeps
its guide entries and the controls of work it already persisted wherever they still apply.

## 1. Use and scope

### 1.1 What a Session declares today

Measured at `main@f3fa806` with `target/debug/dimcode` built at that commit, in a disposable
`--home`, with no MCP server and no search service. A local `openai-chat` endpoint recorded every
model request and answered with a fixed reply. The script drove the daemon over its socket:

1. `session.create {permissionPolicy: {preset: "full-access"}}` for the leader, then
   `session.submit`. The endpoint answered the leader's first request with one `agent` call,
   `{action: "request", profile: {name, description}, prompt, title}`, without `profile.tools`;
   full-access lets that call run without an approval prompt.
2. The member's first request is the one whose last user message carries the delegated prompt.
3. `session.create {interactive: false}`, then `session.submit`, for the non-interactive Session.

Bytes are the serialized OpenAI `tools[]` entry of each tool. One-time wakeups were subsequently
retired on `main` (#2388; `wakeup`, 652 B, was removed from `SchedulerSession`), so the baseline
tables below subtract that retired declaration from the `main@f3fa806` capture; §4 re-runs the
capture on the implementing head.

| Session | Tools | Declaration bytes | Guide entries of this design's parts |
| --- | --- | --- | --- |
| Interactive leader | 23 | 32 787 | `dim-goal`, `dim-scheduler`, `dim-event`, `dim-agent-approval` |
| Collaboration member, no `profile.tools` | 21 | 26 175 | `dim-goal`, `dim-scheduler`, `dim-event` |
| Non-interactive leader | 23 | 32 787 | `dim-goal`, `dim-scheduler`, `dim-event`, `dim-agent-approval` |

| Tool | Leader bytes | Member bytes | Today in a member | Today in a non-interactive leader |
| --- | --- | --- | --- | --- |
| `agent` | 8 983 | 3 077 | member actions only | leader actions |
| `schedule` | 1 942 | 1 942 | refused (`schedule is available only in interactive leader Sessions.`) | refused |
| `loop` | 1 461 | 1 461 | refused | refused |
| `events` | 1 362 | 1 362 | declared and usable | declared and usable |
| `goal_update` | 347 | 347 | declared; no product client sets a member's goal (§3.2) | declared and usable |
| `ask_user` | 1 456 | 1 456 | declared; no route answers it (§3.4) | declared; answers "No one is available to answer questions in this session." |
| `member_approval_allow` | 392 | — | not registered | declared; every forwarded ask is denied first (§3.5) |
| `member_approval_reject` | 314 | — | not registered | declared; as above |

The other 15 tools (`read`, `write`, `edit`, `glob`, `grep`, `exec`, `exec_stop`, `branch`,
`image_understand`, `plugin`, `recall`, `settings`, `skill`, `wait`, `web_fetch`) are outside this
design.

### 1.2 Callers and intended behavior

| Caller | Wants | After this design |
| --- | --- | --- |
| User in a client Session | Every capability the product offers | All 23 current tools, including both member approval tools |
| Leader delegating a survey, review or analysis | A member that sees the tools for the work | No Goal, Scheduler, EventHub or Questions tool; the `session.goal.get` read stays; every guide entry whose marker can reach it stays |
| Scheduler and Workflow launches (`sessions.launch`) | An unattended run | No `ask_user`, no Scheduler tool, no approval decision; keeps Goal and EventHub |
| `session.create {interactive: false}` | Same as a launch | Same as a launch |
| Fork of a Session | Same prefix as the source | Unchanged: the fork copies the configuration, so it mounts the same parts |

### 1.3 What this design owns and does not own

This design defines the creation-time mounting rule and the per-part decisions in §3.

It does not own the mount list contract ([session access A.3](contracts/session-access.md#a3-sessionconfig-fields)),
ToolRegistry's declaration order and adoption ([tool contributions](../architecture/rust-agent/tool-contributions.md)),
the part registry ([ADR 006 D3](../adr/006-plugin-contract.md#d3-a-plugin-is-one-row-each-instance-mounts-the-parts-registered-for-it)),
tool modes ([agent tool modes](agent-tool-modes.md)) or Scheduler's cadence and
permission semantics (#2388, #2559). The affected owners and their decisions are listed in §6.

No part this design touches becomes or stops being a Capability. GoalBranch is a Capability and
stays mounted on every branch (§3.2); every Session part listed here registers tools, guide
entries or methods and folds no branch facts.

### 1.4 Not in scope

- **Merging member approval into `agent`.** [#2389](https://github.com/arcships/dim/issues/2389)
  tracks that proposal separately. The mounting rule uses the existing
  [decision tools](subagent-tool-approval.md#5-decision-tools-and-detail-query).
- **Runtime exposure.** Declaring a tool when a goal is set, a member appears or an image arrives
  changes the tool set mid-Session, so the next request misses the prompt cache and the model sees
  a tool appear. The tool set changes only through a configuration the user changes on purpose
  (tool mode, model), which already invalidates the prefix.
- **`exec_stop`, `glob`/`grep`, `image_understand`.** Measured but not changed; #2389 keeps them
  for an evaluation.
- **Scheduler cadence and permission semantics.** Left to #2388 and #2559. This design only stops
  declaring `schedule` and `loop` where their handlers refuse.

## 2. The rule

**A Session's tool surface is a function of its creation configuration.** A plugin's Session part
generator may read two `SessionConfig` fields that are fixed at creation, and returns no part for
a Session its feature does not serve:

| Field | Set by | Default | Meaning used here |
| --- | --- | --- | --- |
| `collaboration_role` | Collaboration sets `member` when it creates a member | `leader` (every client, exec, launch and fork Session) | `member`: the Session works for a leader agent |
| `interactive` | `session.create {interactive: false}`, `sessions.launch` | `true`; a stored record without it reads `true` | `false`: no counterpart answers its questions or approvals |

The mount list `tools` keeps its own contract and is not a generator input: it narrows what the
Session declares among the parts that mounted (§3.6).

A generator that returns no part contributes nothing to that Session: no tool, no guide entry, no
`sessionMethods` namespace and no service of its own. The part registry already supports this
(`Generator` returns `Option`, [parts.rs](../../crates/dim-agent-runtime/src/parts.rs)); no product
generator uses it yet.

**A guide entry follows the marker, not the tool.** A guide entry explains a marker the model can
receive. Where another part of the plugin (a process part or a branch part) can write the marker
into a Session that does not mount the tool part, the plugin keeps the guide entry, and any
method that manages what it wrote, in an unconditional part. Goal, Scheduler and EventHub each
have such a part (§3.1 to §3.3). A marker moves with the tool part only when every writer of
the marker can reach only Sessions that mount the tool part. `dim-agent-approval` is such a
marker: Collaboration's forwarding writes it, not a tool call, but only into a leader branch that
offers both decision tools (§3.5).

**A `sessionMethods` namespace has one registrar.** `SessionMethods` fails a second registration
of a namespace ([methods.rs](../../crates/dim-agent-capabilities/src/methods.rs) `register`), so a
namespace cannot be split between a conditional and an unconditional part. Where a namespace
mixes methods every Session keeps with methods only some Sessions offer, the unconditional part
registers the namespace: it lists the methods every Session keeps, and either lists the
conditional ones too and answers with an error where they are not offered (§3.1), or omits them
(§3.2).

Why the generator and not a central table:

- The plugin that owns the feature knows whether its feature serves a member or an unattended
  run. A table in ToolRegistry or assembly would name every feature's tools, which
  [ADR 002 D2](../adr/002-plugin-scope.md#d2-no-wiring-modules) and [design rules §3](../architecture/rust-agent/principles.md)
  forbid.
- The methods follow their tool, except where a Session kind must keep a read. A mount list or
  exclusion list removes only the declaration, leaving a callable `session.goal.set` in a Session
  that can never finish a goal; the part decides instead, and where a read must stay the
  unconditional part lists the read and omits the change methods there (§3.2).

Why it keeps the prompt cache:

- Both fields are fixed at creation and stored with the Session record, so restoring a Session
  created under this rule mounts the same parts.
- A fork copies the stored configuration byte for byte ([session access A.3](contracts/session-access.md#a3-sessionconfig-fields)),
  so the fork mounts the same parts and keeps the source's prefix. A member cannot be forked
  ([agents.rs](../../crates/dim-app-server/src/agents.rs) refuses it).
- A plugin enabled or disabled while Sessions are open mounts or unmounts its parts as it does
  today ([session access §9.4](contracts/session-access.md#94-optional-parts-per-enabled-plugin)).

**One-time change at upgrade.** A member or non-interactive Session created before this change
restores with fewer tools than it last declared. Its next request carries a different tool list,
so that one request misses the prompt cache, and the model no longer sees tools that its history
may show it calling. The Scheduler tools and `ask_user` could not complete their work in those
Sessions (§1.1). The two approval decision tools could not complete their work in a non-interactive
leader either: forwarding denies the ask before creating a route (§3.5). `events` and `goal_update`
could: a member could subscribe itself, and could report a goal that an external client had set on
it. The persisted work of the removed tools, and of the methods narrowed with them, is settled in
§3.1 (loops), §3.2 (goals) and §3.3 (subscriptions); the Goal current-state read stays available
where `goal_update` does not mount (§3.2).

### 2.1 Change to an existing contract

[Session access §9.4](contracts/session-access.md#94-optional-parts-per-enabled-plugin) states
that no generator chooses its part by `SessionConfig` fields such as `interactive`; it was decided
in [#30](https://github.com/arcships/dim/issues/30) so that a fork keeps the tool set and prompt
prefix. [Overview constraint 15](overview.md) states that assembly does not depend on
`interactive` and that `ask_user` stays declared in non-interactive Sessions.

This design asks for a new permission; it is not covered by what #30 allowed. #30 lets plugins
read `interactive` to change behaviour (Questions' refusal, SessionTitle), not to choose their
parts. What still holds from #30:

1. Assembly carries no business switch. Assembly and ToolRegistry read nothing new; each plugin's
   own generator decides for its own part.
2. A fork keeps the tool set and prompt prefix. The fork copies both fields the generators read.

The new permission and the contract text it changes are R1 (§6). They need maintainer
confirmation before implementation.

## 3. Per-part decisions

| Part (plugin) | Mounts when | Removed where it does not mount | Stays everywhere |
| --- | --- | --- | --- |
| `GoalSession` (Goal) | every Session (unchanged) | — | the `dim-goal` entry and the `session.goal` namespace: a member lists only `session.goal.get`; the change methods register where `GoalTools` mounts |
| `GoalTools` (Goal) | `collaboration_role == leader` | `goal_update` | — |
| `SchedulerTools` (Scheduler) | `interactive && collaboration_role == leader` | `schedule`, `loop` | `SchedulerSession`: the `dim-scheduler` entry and the `session.loop` namespace, whose `session.loop.start` answers `scheduler_unavailable` where the tools do not mount |
| `EventHubSession` (EventHub) | `collaboration_role == leader` | `events` | new `EventHubGuide` part: the `dim-event` / `dim-event-guide` entry |
| `Questions` (Questions) | `interactive && collaboration_role == leader` | `ask_user`, `session.question.*` | — |
| Member approval tools (Collaboration, §3.5) | `interactive && collaboration_role == leader` | `member_approval_allow`, `member_approval_reject` and their guide entry | Other Collaboration contributions keep their own registration rules |

Resulting surfaces, computed from the §1.1 baseline (adjusted for the retired `wakeup` tool) by removing the measured entries:

| Session | Tools | Declaration bytes | Change |
| --- | --- | --- | --- |
| Interactive leader | 23 | 32 787 | All current declarations retained |
| Member, no `profile.tools` | 16 | 19 607 | −6 568, −25 % |
| Non-interactive leader | 18 | 27 222 | −5 565, −17 % |

Member: 26 175 − 3 403 (Scheduler: `schedule` + `loop`) − 1 362 (`events`) − 347 (`goal_update`) − 1 456 (`ask_user`).
Non-interactive leader: 32 787 − 3 403 − 1 456 − 706 (two approval tools); it keeps `goal_update`
and `events` (§3.2, §3.3). The `dim-goal`, `dim-scheduler` and `dim-event` entries stay in every
Session (§2). An interactive leader keeps `dim-agent-approval` when its mount list permits both decision tools (§3.5).

### 3.1 Scheduler

Its tool handlers already refuse exactly these Sessions (`!interactive || member`,
[session.rs](../../crates/dim-agent-scheduler/src/session.rs)); the declarations are cost with no
use. Scheduler exposes `schedule` and `loop` as two separate tools, matching the current
[#2388 direction](https://github.com/arcships/dim/issues/2388#issuecomment-7385307204); cadence
and permission semantics remain in #2388 and #2559, and one-time wakeups are already retired on
`main` as legacy history.

**One part keeps the guide and the methods.** A `launch` job's Session is non-interactive and
receives `<dim-scheduler kind="scheduled-run" ...>` from the process part
([engine.rs](../../crates/dim-agent-scheduler/src/engine.rs) `marker`), and a loop
created before the upgrade can still deliver its marker into a member or non-interactive Session.
Today `SchedulerSession` registers the `dim-scheduler` entry, `schedule` and `loop`, and the
`session.loop` method namespace in every Session. After the change:

- `SchedulerSession` stays unconditional. It keeps the `dim-scheduler` entry and registers the
  `session.loop` namespace whole, because a namespace has one registrar (§2).
- A new `SchedulerTools` part mounts only in interactive leaders and registers `schedule` and
  `loop`.

**Existing work stays manageable.** Removing the tools in a Session must not remove control of
work already persisted for it:

| Method | Interactive leader | Member or non-interactive Session |
| --- | --- | --- |
| `session.loop.list`, `session.loop.stop` | works | works |
| `session.loop.start` | works | `scheduler_unavailable`: "Scheduling is available only in interactive leader Sessions." |

The `loops` process data face is unchanged and remains the owner operation these methods call
([Scheduler §12.6](plugins/Scheduler.md#126-interfaces)). Jobs are unaffected: `schedule.*` are
management methods and keep working on every job, whatever its target.

**This removes a working capability.** Today `session.loop.start` has no Session-kind check: only
the tool handlers refuse ([session.rs](../../crates/dim-agent-scheduler/src/session.rs)). A client
can start a loop in a member or non-interactive Session, which is how the records in the upgrade
case below can exist. After the change `session.loop.start` answers `scheduler_unavailable` there.
No client in this repository makes that call outside an interactive leader: the CLI and Web `/loop`
run in client Sessions, which are interactive leaders, and Scheduler's job delivery writes
through `timelineContext.input`. Scheduler §12.6, which says the methods refuse such Sessions,
is corrected to match (R4).

**Upgrade case.** For a loop that targets a member or non-interactive Session and was created
before the upgrade:

| Record | After the restore | How it ends |
| --- | --- | --- |
| Fixed-cadence loop | Keeps firing: the timer pass is the process part's, and each round arms the next window itself | `session.loop.stop`; the next pass writes nothing for it |
| Self-paced loop | Delivers the round already armed, then waits: only the `loop` tool's `next` arms another round, and that tool is not mounted | `session.loop.stop` |

A loop's seven-day expiry still applies, but it is a bound, not the way such a record is stopped.

**The retained guide entry must be true without the tool.** The `dim-scheduler` entry ends "the
loop continues only through the model's `loop` action=next"
([session.rs](../../crates/dim-agent-scheduler/src/session.rs) `ENTRY`). In a Session without the
`loop` tool that sentence names a tool the model does not have. The entry gains one sentence and
the guide part registers the matching text for the Session it serves:

- interactive leader: unchanged;
- otherwise: "…and the loop continues only through the model's `loop` action=next, which this
  Session does not offer, so a self-paced loop here delivers no further round."

The text is a protocol change of Scheduler's model-facing texts ([Scheduler §5.1](plugins/Scheduler.md#51-model-facing-texts));
it ships with the flow test that asserts it (R4).

### 3.2 Goal

Goal's design does not mention roles, and `session.goal.*` has no role check
([session.rs](../../crates/dim-goal/src/session.rs)). No product client sets a member's goal: the
CLI and Web show a member conversation read-only ([member conversations](member-conversation.md)),
and the leader cannot reach the member's Goal through `agent`. The model tool moves; the read
stays.

- **The tool moves.** `goal_update` moves to a new `GoalTools` Session part, registered only for
  `collaboration_role == leader`. A member stops declaring the tool. `GoalSession` keeps the rest
  of its registrations.
- **The read stays.** `session.goal.get` returns current state, not history: after a reload it
  returns the in-memory `paused` with reason `interrupted_reload` for a goal whose last persisted
  state is `active`, and the contract says a history page cannot substitute for the current-state
  API ([Goal state](plugins/Goal-state-read.md) §4.2). `GoalSession` therefore keeps the whole
  `session.goal` namespace in every Session, and the namespace keeps its one registrar (§2).
  Clients already gate on the method table: the CLI's member observation reads the goal only when
  `session.goal.get` is listed ([member.rs](../../crates/dim-cli/src/session_host/member.rs)),
  Web reads it on the same condition ([chat.ts](../../web/src/stores/chat.ts)), and the CLI and
  Web offer goal editing only when `session.goal.set` is listed
  ([goal.rs](../../crates/dim-cli/src/goal.rs), [ChatPage.vue](../../web/src/features/chat/ChatPage.vue)).
  A member keeps showing its goal read-only instead of losing it.
- **Change methods are not listed in a member.** `set`, `edit`, `pause`, `resume` and `clear`
  register only where `GoalTools` mounts, so a member's method table lists `session.goal.get` and
  no change method. A member has no `goal_update`, so a model-judged goal set there could not
  complete, and no product route sets one. R2 records the restriction; it narrows writes only and
  adds no read: `session.goal.get` keeps its existing Session-scoped visibility, and a client
  that gates its edit control on `session.goal.set` offers no edit in a member. An external client
  that changes a member's goal today loses those calls after the upgrade; the read is unaffected.
- `GoalBranch` stays mounted on every branch: it folds `goal/*` facts and owns the goal's state and
  tasks. On a member branch with no goal it writes no marker: it clears an inherited goal only
  when the branch's history has one ([branch.rs](../../crates/dim-goal/src/branch.rs)
  `decide_start`), and a member's history starts with its own Session.
- **The guide stays.** `GoalBranch` writes `<dim-goal>` state, continuation and clear blocks
  ([branch.rs](../../crates/dim-goal/src/branch.rs); marker text in [text.rs](../../crates/dim-goal/src/text.rs)),
  and its only registrar is `GoalSession`, which mounts everywhere under this design. The entry
  names `goal_update` as the source of `op="completed"` and `op="blocked"` blocks. Those blocks
  still describe history correctly in a member, and a member cannot start a goal, so the text is
  unchanged.
- **A goal set on a member before the upgrade** (only an external client can have set it). The
  upgrade restarts the daemon, so the member is restored by a new Goal instance. Goal's reload rule
  applies: the new instance reads the last state, and an `active` goal becomes `paused` in memory
  with reason `interrupted_reload`; only a new `set` or `resume` starts it again
  ([Goal state](plugins/Goal-state-read.md), items 3 and 4). `session.goal.get` reports that
  `paused` state while the persisted `active` stays in history; a member lists no change method,
  so nothing can resume it. The goal ends paused. Its remaining work is not done. This is a
  deliberate restriction of the change methods, stated by R2; the read is retained.
- A non-interactive leader keeps Goal: `GoalTools` mounts there, Workflow or a future launch may
  set a goal on an unattended run, and the evaluator judge needs no answering counterpart.

### 3.3 EventHub

A member is delegated a bounded task; following external events is a standing choice of the
user's own Session ([EventHub](plugins/EventHub.md): "Subscribe only when the user asks you to
follow events"). A non-interactive leader keeps the tool: a launched Session may wait for a CI
event within its run.

**The guide stays.** A client can subscribe any Session through `eventhub.subscribe`, a member
included. The process part then writes `<dim-event-guide>` when the subscription is created
([subscribe.rs](../../crates/dim-event-hub/src/subscribe.rs)) and `<dim-event>` with each delivery
([publish.rs](../../crates/dim-event-hub/src/publish.rs)). The generic entry, including its
sentence that event content does not bind, is registered today only by `EventHubSession`
([session.rs](../../crates/dim-event-hub/src/session.rs)). EventHub splits it: a new `EventHubGuide`
Session part, registered without a condition, registers the entry; `EventHubSession` keeps the
`events` tool.

**Removing a member's subscription.** EventHub removes a subscription only through `unsubscribe`, a
`gone` delivery and deletion of the target Session ([EventHub §2.2](plugins/EventHub.md));
Collaboration's `close` keeps the member restorable ([Collaboration](plugins/Collaboration.md)), so
a closed member's subscriptions stay. Without the tool a member cannot unsubscribe itself. The path
is the management method `eventhub.unsubscribe {subscriptionId}` after `eventhub.subscriptions`,
which a client can call for any Session; deleting the member also removes its subscriptions. This
design adds no close-time removal; a subscription created before the upgrade by the member's own
`events` call is ended the same way.

### 3.4 Questions

A question is a pending `step/tool-call` that only `session.question.respond` answers. No product
route answers a member's question: Collaboration forwards `approval/request`, not questions, the
CLI never turns a member's question into a leader control ([CLI commands](cli-commands.md)), and the
member detail exposes no question action ([member conversations](member-conversation.md)). A member
that calls `ask_user` waits until it is interrupted or closed. In a non-interactive Session the
call returns a fixed refusal ([Questions §3.3](plugins/Questions.md#33-non-interactive-sessions)).
Questions therefore mounts only in interactive leaders.

- `session.question.*` becomes `unknown_method` in a member or non-interactive Session. The
  attention read ([attention.rs](../../crates/dim-app-server/src/agents/attention.rs)) already
  treats a missing Questions service as zero pending questions.
- `dimcode exec` creates an interactive Session and keeps `ask_user`: the CLI sends no
  `interactive` field, the default is `true`, and exec answers a question itself by stopping the
  turn and exiting 3 ([CLI commands](cli-commands.md#execution-and-jsonl-output),
  [Questions](plugins/Questions.md)). Overview constraint 15 says otherwise, and R1 corrects it.
- A question pending in a member when it is upgraded and restored: Questions' waiters live in the
  Session part's own table and end when the part unloads ([Questions](plugins/Questions.md)), so a
  restore already drops them and nothing changes.
- If a member-question route is added later, Questions widens its condition to members in the same
  change.

### 3.5 Collaboration decision tools

Collaboration registers `member_approval_allow` and `member_approval_reject` in interactive
leader Sessions. The condition applies only to these two tool registrations and their guide.
The `agent` tool and the `session.collaboration` namespace keep their existing registration rules.

In an interactive leader, the mount list still selects each tool by name. Forwarding and the
`dim-agent-approval` guide require both decision tools. A non-interactive leader already denies
a forwarded ask and tells the member why before creating any leader approval input. Its tool
surface therefore omits both names and the guide. The [member approval contract](subagent-tool-approval.md#5-decision-tools-and-detail-query)
governs the tool inputs, permissions and client responses. R3 covers the mounting rule.

The existing [`collaborationSession.approvalDestination`](subagent-tool-approval.md#31-data-face)
read keeps reporting whether both decision tools are mounted. Its owner derives `approvalTools`
from the registration condition and the mount list together: it is `true` only for an interactive
leader whose mount list permits both tools. A non-interactive leader reports `false` even when
its stored list names both tools. Native and wire reads use this same owner operation; the reply
shape and the separate `interactive` field keep their existing contracts.

### 3.6 Profile and member mount lists

A part that does not mount cannot be named back by a mount list: a member `profile.tools` that
lists `schedule` gets no `schedule`, and ToolRegistry reports the missing name once as it does for
any unregistered name ([tool contributions §6](../architecture/rust-agent/tool-contributions.md)).
`profile.tools` keeps narrowing within what the Session kind offers, and Collaboration's "an omitted
list mounts the full tool set" now means the full set a member Session offers (R3).

## 4. Verification

| What | How |
| --- | --- |
| Member surface | Collaboration flow test: an `agent request` without `profile.tools` creates a member whose first request declares none of `goal_update`, `schedule`, `loop`, `events`, `ask_user`; its method table lists `session.goal.get` and no `session.goal` change method; its input guide keeps the `dim-goal`, `dim-scheduler` and `dim-event` entries, and its `dim-scheduler` entry carries the sentence for a Session without the `loop` tool (§3.1) |
| Launch surface | Flow test: a `sessions.launch` Session declares `goal_update` and `events` and none of `ask_user`, the Scheduler tools or the two member approval tools; `session.question.pending` answers `unknown_method` |
| Scheduled launch guide | Flow test: a `launch` job's Session receives `<dim-scheduler kind="scheduled-run">` and its first request carries the `dim-scheduler` entry |
| Subscribed member guide | Flow test: `eventhub.subscribe` on a member, then a publish; the member's request carries `<dim-event>` and the generic `dim-event` entry |
| Persisted work across upgrade | Flow test with a store written by the previous build that holds a fixed-cadence loop and a self-paced loop, each targeting a member and a non-interactive Session: after restore, `session.loop.list` returns them; the self-paced loop delivers its armed round and then waits; `session.loop.stop` ends them, and the next timer pass writes nothing |
| Scheduler create method | `session.loop.start` answers `scheduler_unavailable` in a member and a non-interactive Session, and works in an interactive leader, with the `session.loop` namespace registered once |
| Pre-upgrade member goal | Flow test with a store whose member holds an `active` goal: after restore, `session.goal.get` on the member returns `paused` with `interrupted_reload`, the persisted `active` stays in history, no continuation is written, the member declares no `goal_update`, `session.goal.get` stays in its method table, and `session.goal.set` is absent |
| Member subscription removal | Flow test: a member subscription created before the upgrade is listed by `eventhub.subscriptions` and removed by `eventhub.unsubscribe` |
| Interactive leader | Compare the default declarations to the §1.1 baseline, including the original schemas for `agent` and both decision tools |
| Restore and fork | A member created under this rule, restored, and a forked leader declare the same set as before the restore or fork |
| Plugin toggle | Disabling and re-enabling Scheduler while a leader is open removes and restores its tools, as today |
| Member approval | Existing member-approval flow: both named tools and their guide are available to the default interactive leader. During an active delegation, native and wire `collaborationSession.approvalDestination` reads both report `approvalTools: true`. Exclude either tool via the mount list and verify both reads report `approvalTools: false`, forwarding is denied and the guide is absent. In a non-interactive leader whose stored mount list names both decision tools, verify both reads report `approvalTools: false`, both declarations and the guide are absent, and a forwarded ask still gives the member the non-interactive denial |
| Size | Re-run the §1.1 capture and record the per-kind table in the PR |
| Evaluation | Scenario evaluation on delegation tasks: the leader still delegates and approves, members finish without reaching for removed tools. Results go in the issue |

Material uncertainties:

- Whether an external client calls `session.loop.start`, a `session.goal` change method
  or `session.question.*` on a member or non-interactive Session. None in this repository does;
  `session.goal.get` stays available so a goal persisted earlier remains readable.
- Whether a member should keep `events` for a long-running delegated watch. The design removes the
  tool; a client can still subscribe the member through the management methods.

## 5. Rule check

| Rule | Answer |
| --- | --- |
| Principles §1 (bounded parts, Capabilities) | Three new Session parts: `GoalTools`, registering only `goal_update`; `EventHubGuide`, registering only its plugin's guide entry; and `SchedulerTools`, registering only Scheduler's `schedule` and `loop` tools. None is a Capability. GoalBranch stays the only Capability involved and is unchanged |
| §4.1 commands and results | Unchanged: approval still answers through the member branch's Approval |
| §4.2 handover | Unchanged |
| §4.3 before callbacks | None added |
| §4.4 core has no business meaning | Each plugin chooses its own tool parts. Assembly and ToolRegistry continue to use the part registry |
| §4.5 batches | No new facts |
| §4.6 context | Fewer declarations; guide entries stay wherever their markers can arrive; no new context path |
| §4.7 public interaction only | Generators read their own Session's creation configuration, a value Agents hands every part |
| §4.8 infrastructure | R1 requires the Session access and overview owners to permit reading the two creation fields. The existing part registry supports optional generators, and each method namespace keeps one registrar |
| §4.9 Timeline | No new events |
| §7.2 owners | Each plugin decides which Sessions mount its tools. Collaboration owns decision-tool registration and forwarding. Scheduler keeps its list and stop operations on its own `loops` face |
| ADR 002 D1 | Parts stay in their scopes |
| ADR 002 D2 | No wiring module or central exclusion table |
| ADR 002 D3 | Core parts do not depend on the changed plugins; a missing part affects only its feature |
| ADR 002 D4 | No new configuration; `interactive` and `collaborationRole` remain Session creation data |
| ADR 002 D5 | `collaborationSession.approvalDestination` reports whether both named decision tools are mounted. Scheduler uses the existing `loops` face (§3.1) |

## 6. Requirements raised to mechanism owners

Implement each mounting change once the owners named below accept the contracts it requires.

**R1. Session access and overview: generators may read creation-time Session kind.**

| Item | Content |
| --- | --- |
| Blocked by | [Session access §9.4](contracts/session-access.md#94-optional-parts-per-enabled-plugin): no generator chooses its part by `SessionConfig` fields such as `interactive` (#30). Session access A.3 and Appendix C item 2, [overview](overview.md) constraint 15 and the Questions catalog row: `ask_user` stays declared in non-interactive Sessions |
| Existing mechanisms considered | Mount list (`tools`): removes declarations only, leaving methods, and would need a central per-kind list (ADR 002 D2). Handler refusal: today's state, costs the declaration. `excluded_tools`: same as the mount list |
| Generic capability | None new: permission for a generator to read `collaborationRole` and `interactive`, both fixed at creation and copied by a fork. §9.4's sentence becomes "a generator may read the creation-time fields `collaborationRole` and `interactive`; it reads no field a Session can change after creation". A.3, Appendix C item 2, constraint 15 and the Questions row state that a non-interactive Session declares no `ask_user`. Constraint 15's "Exec and automation create non-interactive Sessions" is corrected at the same time: only `session.create {interactive: false}` and `sessions.launch` create non-interactive Sessions, and `dimcode exec` attaches to an interactive Session as its interaction client, as [Questions](plugins/Questions.md) and the [CLI](cli-commands.md#execution-and-jsonl-output) already say. Without that correction the amended constraint would remove `ask_user` from exec, against §3.4 |
| Effect on sequence, batch, interrupt, reload | None: mounting is decided when the Session opens and on plugin enable or disable, as today. A Session created before the change restores with fewer tools once (§2) |
| Owner and issue | Session access and overview owners; #2389 |

**R2. Goal: no Goal tool part in a member Session; the current-state read stays.**

| Item | Content |
| --- | --- |
| Blocked by | Goal's document says `GoalSession` registers `goal_update`, `session.goal` and the guide in every Session and is silent on roles ([Goal](plugins/Goal.md) A.1) |
| Existing mechanisms considered | Keeping `goal_update` in `GoalSession` and refusing in the handler: the declaration remains for no caller. Removing the whole part with the tool also removes `session.goal.get`, and clients then hide a goal whose current state is `paused` after reload ([Goal state](plugins/Goal-state-read.md) §4.2) |
| Generic capability | None: Goal's document gains "`goal_update` registers from `GoalTools`, only in leader Sessions; `GoalSession` keeps the `dim-goal` entry and the `session.goal` namespace in every Session, listing only `session.goal.get` in a member because the change methods register with `GoalTools`; `GoalBranch` mounts everywhere", and states that a goal set on a member before the change restores paused, stays readable through `session.goal.get`, and cannot be resumed (§3.2) |
| Effect on sequence, batch, interrupt, reload | None beyond §3.2 |
| Owner and issue | Goal; #2389 |

**R3. Collaboration and subagent tool approval.**

| Item | Content |
| --- | --- |
| Blocked by | [Collaboration](plugins/Collaboration.md) describes the default member set as the full tool set. [Subagent tool approval §§4–5](subagent-tool-approval.md#5-decision-tools-and-detail-query) uses role alone to register the decision tools and states that interactivity does not alter assembly |
| Existing mechanisms considered | A profile mount list can narrow a single member's tools. It cannot set the default surface of every member or unattended leader |
| Generic capability | None. Collaboration defines the default as the full set eligible for a member. Subagent tool approval limits registration of its two named tools to interactive leaders and keeps the `approvalDestination` projection consistent with that condition (§3.5). The existing rule requiring both tools for the route and guide still applies |
| Effect on sequence, batch, interrupt, reload | None |
| Owner and issue | Collaboration; #2389 |

**R4. Scheduler, EventHub and Questions documents.**

| Item | Content |
| --- | --- |
| Blocked by | Scheduler §5 and §1.3: `schedule` and `loop` stay declared in launched Sessions and refuse. Scheduler §5.2: the `dim-scheduler` entry text. Scheduler §12.6: the `session.loop.*` methods refuse non-interactive and member Sessions, which the code does not do. EventHub: `EventHubSession` registers the tool and the generic entry together. Questions §3.3: `ask_user` stays declared and refuses |
| Existing mechanisms considered | None; these are the plugins' own contracts |
| Generic capability | None. Each document states its mount condition from §3. Scheduler moves `schedule` and `loop` to `SchedulerTools`, keeps the entry and the `session.loop` namespace in `SchedulerSession`, gives `session.loop.start` the `scheduler_unavailable` error outside interactive leaders, corrects §12.6, and adds the entry sentence for a Session without the `loop` tool (§3.1). EventHub adds `EventHubGuide` |
| Effect on sequence, batch, interrupt, reload | None |
| Owner and issue | Scheduler, EventHub, Questions; #2389 |

## Appendix A. Rust binding

A plugin keeps registering its tool part with `PartRegistry::register` (or `Feature::when`) and
returns `Ok(None)` for a Session it does not serve. The part that holds the guide entry and the `session.loop` method namespace is registered unconditionally and reads the same fields to choose the entry text and to refuse `session.loop.start`:

```rust
parts.register(ctx, PartScope::Session, "SchedulerSession", move |mount| {
    Ok(Some(Box::new(SchedulerSession::new(mount.names)?)))
})?;
parts.register(ctx, PartScope::Session, "SchedulerTools", move |mount| {
    let config = mount.session;
    if !config.interactive || config.collaboration_role == CollaborationRole::Member {
        return Ok(None);
    }
    Ok(Some(Box::new(SchedulerTools::new(mount.names, description.clone())?)))
})?;
```

A part required with `require_feature` or `require_part` is required to be **registered**, not
mounted in every Session: the required mounter waits for the registration
([parts.rs](../../crates/dim-agent-runtime/src/parts.rs) `missing`) and treats a `None` build as
nothing to mount. Goal splits the other way: `GoalSession` stays registered and mounted in every
Session because it holds the guide entry and the `session.goal` namespace, and `GoalTools` returns
`Ok(None)` outside leader Sessions. Questions keeps its required status (`require_feature` in
[lib.rs](../../crates/dim-agent-questions/src/lib.rs)); Goal is an ordinary plugin row and is not
required by the product profile.
