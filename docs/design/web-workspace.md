# Web workspace

Status: Accepted. Related: [RemoteGateway](plugins/RemoteGateway.md) (the target design), [overview §6.3 multiple nodes](overview.md#63-multiple-nodes), [App Server README](../../crates/dim-app-server/README.md).

The Web workspace is a browser frontend for the App Server, started by `dimcode web` or toggled from `/web` in the TUI. It replaces the TypeScript `dim web` host (Bun server, RCP v2) with the existing App Server protocol v4. Phase 1 ships a **local web entry**: a loopback-only subset of RemoteGateway that does not wait for its prerequisites (PluginManager #3, rutis call-scoped requests #5, extended `pluginFiles`, Settings business sources). When RemoteGateway lands it absorbs this entry; the browser side does not change because it speaks the same Session methods either way.

## 1. Structure

```mermaid
flowchart LR
  CLI["dimcode web, /web"] -->|"local socket: web.open/toggle"| WE
  subgraph P["App Server process"]
    WE["WebEntry<br/>loopback listener, bootstrap token,<br/>cookies, static assets"]:::new
    CONN["Connection<br/>entry: web"]
    RPC["Rpc<br/>Session methods + local settings allowlist"]
  end
  B["Browser<br/>web/ (Vue)"] -->|"HTTP, GET /ws"| WE
  WE --> CONN --> RPC
  classDef new fill:#d3f9d8,stroke:#2b8a3e,color:#000
```

| Part | Where | Purpose |
| --- | --- | --- |
| `WebEntry` | `crates/dim-app-server/src/web_entry.rs`, process scope | Owns the loopback listener, the bootstrap and access tokens (memory only), static assets and the `web.*` management methods |
| `Connection` change | `connection.rs` | A connection accepted by WebEntry carries `entry: Web`; Rpc serves it Session methods (including the execution Session methods, decision E3 of RemoteGateway) and the explicit local settings allowlist (§4.3), never daemon or Web-entry controls |
| `dimcode web` | `crates/dim-cli` | Holder client: calls `web.open` over the local socket and keeps the connection; no HTTP stack in the CLI |
| TUI `/web` | `crates/dim-cli` | Calls `web.toggle`; the daemon owns the on/off state, so the TUI stays open |
| Frontend | `web/` at the repository root | Vue 3 + Vite app ported from the TypeScript `packages/cli-web`, with its transport rewritten for protocol v4 |
| Shared chat UI | `web/packages/chat-ui` | Presentational `@dimcode/chat-ui` workspace package imported from `dim-electron` after its extraction completed; hosts supply session/commands/i18n/capabilities through `ChatUiHost` (see #1836/#1839) |
| Shared timeline host | `web/src/chat-ui` | The Web's `ChatUiHost`: maps Projection rows to the package's rows and renders the chat and line timelines with `PlainTimelineSurface` in a lazily loaded chunk; its commands call the chat store's actions when the connection serves their methods, and the actions the Web cannot run are shown disabled with their reason (#1837, #1838, plan #1888) |

## 2. Local web entry

### 2.1 Lifecycle

The daemon is shared and normally spawned with `--no-ws`, so the entry is opened at runtime by a management method on the local socket rather than by a daemon flag.

The entry has two independent reasons to stay open:

- the daemon-owned `enabled` switch, toggled by the TUI;
- connected holders, such as a foreground `dimcode web`.

It is open while either reason exists and closes only when both are gone. The switch is memory-only and starts off after a daemon restart. `dimcode web` remains a holder: its exit releases that holder, while the TUI switch survives.

| Method | Params | Result |
| --- | --- | --- |
| `web.open` | `{port?}` | `{url, address}`; adds the calling connection as a holder and is idempotent. `url` is `http://127.0.0.1:<port>/#bootstrap=<token>` |
| `web.toggle` | `{port?}` | `{enabled, open, url?, address?}`; flips the daemon switch. Enabling starts the entry; disabling leaves it open if a holder remains. `url` is present while open |
| `web.disable` | `{}` | `{enabled, open, address?, connections}`; used by `dimcode web --off`; it clears the switch but does not disconnect holders |
| `web.status` | `{}` | `{enabled, open, address?, connections}` |

All are management methods (local transport only, protocol v4). Without `port` the entry binds the first free port from 43201 upward; an explicit `port` that is taken fails with `address_in_use`. A local connection that calls `web.open` holds the entry; the TUI switch does not need a holder. When the last reason disappears the listener stops, every token is dropped and web connections detach. Each authenticated Web connection belongs to the entry generation that accepted its upgrade, including upgrades whose callbacks finish after closing starts. Such connections follow normal detachment cleanup and cannot remain usable under a later generation; closing Web does not close the daemon’s Local or Bare transports. Nothing is persisted, so after a daemon restart the entry is off; `dimcode web` opens it again or `/web` enables it. `web.open`/`web.toggle` fail with `web_assets_missing` when the binary was built without the frontend or the override directory has no build (§2.4).

### 2.2 Authentication

| Item | Rule |
| --- | --- |
| Bootstrap token | 32 random bytes, base64url, generated when the entry opens, valid until it closes; delivered only in the URL fragment, so it never reaches server logs or `Referer` |
| Exchange | `POST /api/auth/exchange {token}` → 204 and `Set-Cookie: dim_web=<access>; HttpOnly; SameSite=Strict; Path=/`. The bootstrap token can be exchanged more than once (several tabs) |
| Access token | 32 random bytes per exchange, held as SHA-256 hashes in memory, compared in constant time; dropped when the entry closes |
| Throttle | 5 failed exchanges free, then exponential backoff up to 60 s per entry → 429 with `Retry-After` |
| Origin and Host | Every `POST` and the `/ws` upgrade require `Origin` equal to `http://<Host>`, and `Host` must be the bound address (`127.0.0.1:<port>` or `localhost:<port>`), which blocks DNS rebinding |
| Bind | Loopback only in phase 1. No `Secure` cookie flag because the entry is plaintext loopback |

Tokens never appear in logs, diagnostics, the Timeline or protocol replies other than the `url` returned while opening or toggling the entry.

### 2.3 HTTP surface

| Path | Auth | Behavior |
| --- | --- | --- |
| `GET /api/health` | None | `{ok, serverVersion}` |
| `POST /api/auth/exchange` | Bootstrap token, Origin | §2.2 |
| `GET /api/auth/session` | Cookie | 204 while the cookie is valid, else 401; lets the page tell a revoked sign-in from an entry that is down |
| `POST /api/auth/logout` | Cookie, Origin | 204, clears the cookie and drops that access token |
| `GET /ws` | Cookie, Origin | WebSocket upgrade into an ordinary App Server connection (`entry: Web`), same framing and admission limits as the existing `/ws`; 401 without a valid cookie |
| other `/api/*` | — | 404 `{error:{code,message}}` |
| `GET /assets/*` | None | The frontend directory's files (confined to it; or, with `embedded-web`, the embedded build, gzip when the browser accepts it); `Cache-Control: max-age=31536000, immutable` |
| other `GET` | None | `index.html` (SPA fallback), `Cache-Control: no-store` |

Every response carries `Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; frame-ancestors 'none'`, plus `X-Content-Type-Options: nosniff` and `Referrer-Policy: no-referrer`. Only the workspace's `index.html` document, including SPA routes that serve it, adds `script-src 'self' 'wasm-unsafe-eval'` for the bundled Markdown parser. JavaScript evaluation and inline scripts remain disabled.

### 2.4 Assets

The frontend ships as the separate `dimcode-web` artifact. `scripts/stage-web.mjs` builds `web/` once per release with `npm ci` and `npm run build`. The build type-checks the React entry and runs Vite. The script writes `web/dimcode-web.json` beside the build with `version`, `protocolVersion` and `sourceCommit`, and packs the same tree as `dimcode-web-VERSION.tar.gz` and the platform-independent optional npm dependency `dimcode-web`. The entry canonicalizes request paths before opening files under the configured directory and serves those files as built.

The App Server takes the directory with `--web-assets DIR`. The CLI finds it, in this order, and passes it when it starts the daemon:

| Source | Set by |
| --- | --- |
| `DIMCODE_WEB_ASSETS` | the npm wrapper (the installed `dimcode-web` package's `web/`), or a developer's `vite build --watch` output (`./dev` passes the variable through) |
| `<executable directory>/../web` | a native archive unpacked beside `bin/` |
| `<product home>/web` | `dimcode web install`, or a user who unpacked the archive into the product home |

A directory counts when it holds `index.html`. One carrying `dimcode-web.json` with another `protocolVersion` is refused when the entry opens (`web_assets_incompatible`); without any directory, or without `index.html`, `web.open` fails with `web_assets_missing`. A daemon started without `--web-assets` but with `--product-home` looks at `<product home>/web` each time the entry opens, so a frontend installed there while it runs is used without a restart.

`dimcode web install` installs the frontend of the CLI's own version into `<product home>/web`, without a daemon: the Web workspace and the App Server protocol move together for now, so it never installs another version. A build the release flow did not produce has no published frontend to install and refuses before reading the registry; `DIMCODE_WEB_ASSETS` or the embedded-web build provide one built from the same source. It reads `dimcode-web@VERSION` from the npm registry (`https://registry.npmjs.org`, or `DIMCODE_NPM_REGISTRY` for a mirror), downloads `dist.tarball`, verifies it against `dist.integrity` (`sha512-…`), unpacks the package's `web/` beside the target and replaces the previous directory only once `index.html` is there. Running it again repairs or, after the CLI was upgraded, upgrades the frontend in the product home; in a build the release flow produced, when `DIMCODE_WEB_ASSETS` or `web/` beside `bin/` holds a frontend, that one comes first, and the command names it. It is the one place the CLI downloads the frontend; nothing installs it implicitly.

When the entry fails, the CLI says what to do instead of reporting an error. For `web_assets_missing` and `web_assets_incompatible` it is `dimcode web install` in a build the release flow produced, and `DIMCODE_WEB_ASSETS` or the embedded-web build in a build from source, which has nothing published to install; when the CLI itself finds a directory that the daemon lacks, the daemon was started with another source before the frontend was installed, and the CLI says to restart it with `dimcode daemon stop`. The incompatible-version hint names the build with the same label as `--version`. `dimcode web` exits 1 after the hint; TUI `/web` shows it as a notice.

For development against the repository checkout, and for a build that must carry the frontend (a single file to copy around), the Cargo feature `embedded-web` of `dim-app-server` (forwarded by `dimcode`) compiles the build in: `build.rs` then runs `npm ci` in `web/` when `package-lock.json` changed and `npm run build` when the frontend sources changed, gzip-compresses the output (fonts and images stay as built) and embeds it, and the entry answers with `Content-Encoding: gzip` or expands the file for a browser that does not accept it. With the feature, a build host without npm fails the build; without it, the build never touches `web/` or npm. A directory, when found, replaces the embedded build either way.

### 2.5 Protocol on the entry

| Item | Rule |
| --- | --- |
| Version | `hello` v3 with `clientKind: "web"`; v1/v2 → `protocol_version` |
| Methods | Rpc Session built-ins and execution Session methods on every Session of the host, plus the explicit settings methods in §4.3 and the management methods below. Other management methods, including `daemon.shutdown` and Web-entry controls, return `-32601 unknown_method` |
| Model list | The read-only management methods `provider.list`, `provider.catalog`, `provider.selection` and `account.providers` are also served (decision Q1); their replies carry no credentials (`provider.list` reports only `credentialConfigured` and header names). Managed Provider discovery follows §4.2. Switching uses the Session method `session.model.update` |
| New Session model | `session.model.preview` is served and advertised with the authority the entry's own `session.create` already implies ([model preview](model-configuration.md#model-preview-before-creation)): `{cwd, agentId?, model?, modelPreferences?}` resolves the model a new Session would adopt, creates no Session, saves no selection and returns no credential. `startup` is refused `local_transport_required`, because [model startup](model-startup.md) is a protected-local launch channel. The bare `/ws` serves neither |
| UI directory | UiExtensions contributes `ui.extensions.list`, which is explicitly allowlisted and advertised in `hello.features` while available. Connection forwards `ui.extensions.changed` over the reliable control channel; clients refetch the directory on this notice |
| Error-only reports | Report contributes `report.prepare`, `report.plan`, `report.generate` and `report.cancel`. The authenticated local Web entry explicitly admits these four methods and advertises them in `hello.features` while available. They take no Session or branch ID and use no Session data. [Report contract](plugins/Report.md#4-report-methods) |

Compatibility: the bare `/ws` keeps today's rules (`hello` and `daemon.ping` only in protected profiles). Execution Session methods become reachable from the web entry; this is the same widening RemoteGateway records as E3, limited here to loopback connections authenticated by the local user's token.

### 2.6 Differences from RemoteGateway

| RemoteGateway | Phase 1 web entry |
| --- | --- |
| `entryHost` on Transport, call-scoped `authenticate`/`handle` | WebEntry owns its own listener and authenticates in process |
| Pairing codes, per-device tokens in `remote-devices.json`, rotation, revocation | One bootstrap token per open entry, access tokens in memory; closing the entry revokes everything |
| The user-only field `open` and the listener settings of the Settings source `remote` | `web.open`, held by the calling connection; no persisted state |
| Loopback by default, TLS or explicit plaintext for other addresses | Loopback only |
| `ConnectionEntry {name, deviceId}` | `entry: Web` on the connection |

## 3. CLI

`dimcode web [--port N] [--no-open]` connects to (or spawns) the daemon, calls `web.open`, prints where the workspace is in the welcome panel's box and opens the sign-in URL with `browser::open`. With `--no-open`, `DIMCODE_OAUTH_MANUAL=1` or no browser, it prints the full sign-in URL under the box instead; it is the local user's own terminal. It then stays in the foreground holding the entry until Ctrl+C or SIGTERM; its exit removes that holder and closes the entry only when the daemon switch is also off (§2.1). If the daemon stops first, it reports that and exits. Piped output is plain lines. `dimcode web --off` clears the daemon switch and exits; it does not disconnect a foreground holder.

`/web` in the TUI toggles the daemon switch and stays in the terminal. The command menu describes this as turning the Web interface on or off. Enabling the entry opens the browser and reports its URL without the sign-in fragment; when no browser took the sign-in link, it prints that full link instead. The Session keeps running. `/web` again turns the switch off, leaving the entry open if `dimcode web` is still holding it. This works in the daemon-owned leaf because the TUI is not the holder and does not hand the terminal to another process.

```
╭──────────────────────────────────────────────────────────────╮
│ ██████╗ ██╗███╗   ███╗                                       │
│ ██╔══██╗██║████╗ ████║  DIM Web is ready                     │
│ ██║  ██║██║██╔████╔██║  Opened in your browser               │
│ ██████╔╝██║██║╚██╔╝██║                                       │
│ ╚═════╝ ╚═╝╚═╝ ╚═╝ ╚═╝                                       │
│                                                              │
│ Web     http://127.0.0.1:43201/chat/<sessionId>              │
│ Resume  dimcode --resume <sessionId>                         │
│                                                              │
│ Press Ctrl+C to stop the Web workspace.                      │
╰──────────────────────────────────────────────────────────────╯
^C
Web workspace stopped.
```

The frontend directory is fixed when the daemon starts (§2.4); a daemon started without `--web-assets` reads `<product home>/web` on each open, so a frontend installed or replaced there is used without a restart, and an embedded build serves only while that directory has no `index.html`.

## 4. Frontend

`web/` uses React 19, HeroUI and Vite with Tailwind CSS v4 and bundled Lucide icons. The Web entry uses App Server protocol v4. The React entry initializes browser appearance preferences before mounting the shell.

| Layer | Phase 1 |
| --- | --- |
| `rpc/client.ts` | JSON-RPC over `/ws` with protocol v4 (`clientKind: "web"`), request timeout, heartbeat with `daemon.ping`, reconnect with backoff and re-attach. Strict readers at this boundary; the rest of the app uses typed data |
| `rpc/protocol.ts` | Types for the Web methods and notifications the UI uses (`session.*`, `approval.*`, `session.event`, `session.state`, `session.model.progress`) |
| `projection.ts` | Folds `session.history` pages, `session.event` and `session.model.progress` into timeline rows (user, assistant text, thinking, tool call and result, approval), following `crates/dim-cli/src/projection.rs`; also tracks the waiting `ask_user` calls of each branch (`step/tool-call` until its batch's `step/tool-result`) and applies owner reads for pending inputs/questions and current Goal state |
| Sidebar | Workspaces group Session summaries by `cwd` after excluding rows with the [internal origin](appserver/session-classification.md#31-the-origin) and the [automation origin](appserver/session-classification.md#31-the-origin); new Session by `session.create {cwd}` with a typed path or a known workspace; a row can be hidden by the browser-local archive (§4.4) |
| Chat | Virtualized React timeline with Markdown, code diff highlighting and a conversation outline that scrolls to loaded user messages and message actions: copy; quote into the composer; branch from a user message (the new-line dialog at the message's cut, `session.branch_create`; disabled with its reason while an approval or question waits, after the line has ended, while that message is queued or its turn runs (the Projection marks a user row settled once a turn end follows its `input/consumed`, and drops the row of an input that is withdrawn, whose only place is the queue strip), or when the connection does not serve the method); on `main` only, fork before a user message (`session.fork {at}` at its cut after a confirmation, then the new Session opens; disabled with its reason while that message is queued or its turn runs); retry and edit shown disabled with their reason; a tool result's images from `/api/sessions/{sessionId}/files/{fileId}`, also when the result has no text, composer (submit, steer or hold, interrupt and send now, stop, model menu and permission preset picker, below), approval prompt (`approval.request` → `approval.respond`; "Allow for this session" → `session.grants.add` and "Always allow" for a simple `exec` command → `permission.set_rules`, both before the allow), question prompt for `ask_user` (`step/tool-call` → `session.question.respond`, closed by `step/tool-result`); the approval and question prompts take the composer's place, and the composer they displace keeps its draft, its images and an in-flight send-now until it returns, because a failed stop writes its recalled message back into that draft after the prompt has already arrived; a run they hold still stops from beside the prompt, and each prompt control takes one answer, the one that sent it saying so; queued messages of the shown line above the composer (`input/message` until `input/consumed` or `input/deleted`; Steer and Remove → `session.input.withdraw`, Steer resends the message's content with the withdrawal); composer attachments: pasted or dropped images are sent as image content blocks (`session.submit` with `user.content`), up to 20 per message, and a file that is not an image is refused rather than attached; a paste longer than 16 KiB is stored with `attachment.put` when the Session serves it and its path is named in the message, as the TUI does (`crates/dim-cli/src/attachments.rs`); a message recalls into the draft with its own content in the order it was written, so an image recalled with it keeps its stored file reference and the place between the words it held; `@` file mentions: the composer offers the files of the Session's workspace from `session.files.search` (WorkspaceTools; the TUI picker's index and ranking), inserts a file as `@path` and sends it as a Markdown link to its absolute path (`[@path](/abs)`, as the TUI sends it); a search still on its way takes no Enter, so a half-typed mention stays in the draft, and only a whole word that follows a boundary is linked, so `foo@a.ts` stays text; a directory steps into `@dir/` |
| Session permissions | The composer and `/permissions` select the `main` preset under [ADR 018](../adr/018-permission-is-the-preset.md) and the [Permission policy contract](../architecture/rust-agent/plugins/Permission.md#policy-contract). The client reads `session.permission.get` and `permission/changed`, displays the preset and tool lists, and preserves both lists in a versioned `session.permission.update`. Conflicts refresh without retrying. Choosing Full access requires confirmation. For the same line's ordinary approval, the card can also confirm Full access and then allow that request once the preset is saved. A policy conflict leaves the approval unanswered. Process isolation links to its Settings control. |
| Branches | Session List nests branches under their owning Session. Selecting a branch shows its own history and controls in the main conversation (§4.1) |
| i18n | `en` and `zh-CN` |

For a Scheduler tool call, the transcript summary identifies the recorded action and schedule form. A `loop start` shows one-shot or recurring timing and whether the task is persistent. Preserve the recorded `schedule`, `wakeup` and `loop next` names and results in historical rows. The Scheduled tasks page uses the operator methods. [Scheduler tool contract](plugins/Scheduler.md#a2-tool-loop)

### Session chat

PinaCode's Web chat is the presentation reference for the main conversation and each Line. Dim's Session and Line projection and commands remain the source of truth. The React timeline does not depend on the separate desktop chat package.

```text
                                          [find loaded messages  ↑ ↓ ×]
                                          [user message + attachments]
                                                   [message actions]
   [work group ▸ thinking, tool calls, output and diffs]
   [turn map]  Assistant Markdown, with code controls and contained tables
   [Mermaid fence · diagram/source]  (click diagram to enlarge)
   [message actions]
                 [return to latest]   (only while away from the end)
   [queue / approval / question, when present]
   [stash drawer: Up/Down · Enter · Ctrl/Cmd+Backspace · Esc]
   [composer: [❞ source | pencil] [@ file] [/ skill]  attachments / stash / send]
              [quoted excerpt · comment field · Cancel / Save]
```

| Surface | Behavior |
| --- | --- |
| Message bodies | Adopt PinaCode's Words-based rendering for sent text, live and settled assistant text, and reasoning. Render Markdown with document context: references or footnotes must not disappear because the definition arrives in a later block. Keep code, tables, and other wide content within the message column. Text is untrusted: sanitize parsed markup before rendering it, scope fragment IDs to the message, and keep Dim's workspace paths as copy actions rather than browser navigation. |
| Mermaid | Use Pele, as PinaCode does. Show source while a fence is incomplete; a closed fence can display the diagram before the rest of the message finishes. Offer a source toggle and click-to-enlarge preview. Failure leaves the source readable and offers a retry. Preserve the author’s direction, fit the inline width, disable diagram links and external resources, keep output SVG in an image context, and support zoom, pan, and Escape in the preview. |
| Rows and actions | Match PinaCode's message, attachment and expandable work-group layout, including actions at the message rather than in a global toolbar. Keep Dim's available actions and their eligibility, including copy, quote, Branch and Fork. Starting a Line from a user message branches from before that message and pre-fills its text in the confirmation. It leaves the original conversation intact and does not restore workspace files. |
| Scrolling | Match PinaCode's reading experience with a virtualized transcript: follow live output only at the end, keep the reader's anchor during history prepend and disclosure changes, and offer a jump back to live output. The wide conversation gutter shows a turn minimap with previews and keyboard navigation; narrow conversations retain the Outline. Find can jump to and unfold matching messages in the loaded window even when they are not mounted. Preserve Dim's bounded history window and per-Line draft and reading position. |
| Composer | Use Tiptap for the Session and Line prompt editor, with rich text serialized to Markdown for Dim's existing commands. Slash commands, file mentions, IME, and pasted attachments keep their existing behavior. The mobile editor rests at one line and expands when its controls are in use. Pending questions retain their separate answer controls. |
| Draft stash | Save prompts and attachments locally in the browser for the active Session and Line. Ctrl/Cmd+S saves a nonempty draft; from an empty editor it restores a single saved draft directly, or toggles the drawer when there are zero or multiple drafts. It does not act in another editable control, an open modal or menu, an approval or question, or during composition. The nonmodal drawer keeps the editor usable: Up/Down cycle the highlight, Enter restores, Ctrl/Cmd+Backspace deletes, and Escape closes and returns focus to the opener. Holding Enter or Backspace after an action must not send or edit the active draft. Clear after a successful save; restore appends and consumes the entry, and delete does not change the active draft. The stash does not upload, send, or synchronize drafts, and failures leave both the draft and the saved entry intact. |

Words uses the workspace document's [WebAssembly policy](#23-http-surface). A browser that cannot compile WebAssembly still shows readable message source. The renderer consumes the existing projection, adding no service face or protocol operation.

Only the last assistant reply of an ended turn shows a timestamp and message actions. Intermediate text remains readable and selectable without an action row between it and the following work group.

The last assistant response of a finished turn offers separate Branch and Fork buttons when each action is available. Both use the turn end's sequence, not a text delta's sequence. Fork is only available on `main`, follows the [`session.fork` cut contract](appserver/session-deletion-and-fork.md#62-the-cut), and confirms the copy range without showing the message body.

The Branch dialog shares New Session's multiline text field and keyboard behavior: Enter submits, Shift+Enter or Alt+Enter adds a line, and composing text with an IME does not submit. It sends the required opening text through [`session.branch_create`](timeline-branches.md#7-identity-and-context) and opens the resulting child Line in the same Session. Attachments are available in the Line's normal composer after creation. The dialog uses the same `session.branch_create` feature as `/branch <prompt>`.

Verify the packaged Web entry in desktop and narrow layouts and in both themes. Replay the same transcript live and from history; include cross-block references, Chinese emphasis, a long code line, a wide table, Mermaid source/diagram/preview and parse failure, tool calls across a page boundary, attachment-only messages, message actions, and a switched Line that has received new output. Check that rendered content cannot execute script or load a diagram resource and that active prompts retain their draft and send/stop behavior.

### Workspace controls

The new Session composer lists known workspaces in one picker, with their names and absolute paths. Its search also accepts a new absolute path as a choice. Confirming a directory changes the draft's workspace without sending the draft; dismissing the picker leaves the workspace unchanged.

Command rows prefer the task title when supplied and otherwise show the command.
Expanded rows separate command and output, each with its own copy action. Output
longer than four lines initially shows the last four; copying always includes
the full output. Raw arguments are collapsed by default.

Session labels in the sidebar, chat header, browser title and archived-session
list prefer the owner's title, then `preview`, then the surface's untitled
fallback. Title metadata from `session.summaries` and SessionStore title notices
is reconciled by `titleRevision`, including explicit clears; an older directory
reply cannot replace a newer title. After reconnect, re-attach before reading
the directory, following the [Session notice window](appserver/session-notices.md#5-rpc-forwarding).
A Session's lines report the state they are read with, so a line that finished
while the tab was away does not stay Running, and closing a Session leaves a
panel opened on another Session alone. The Session in view reattaches first and
the rest follow a few at a time: one
connection serves every Session this tab has opened, and a tab that visited many
of them must not meet its concurrency limit. A connection that is not up says so
in the workspace header, with its own `Reconnect now`, so a collapsed sidebar or
a phone never hides it, and a protocol error the connection rejects arrives as a
toast rather than the console alone.

Opening a Session by ID can still show its history. A Session with a known parent
links to that parent.

#### Delegation menu and sidebar relationships

Keep the sidebar tree for branches only. Split live work from history in the
conversation:

```text
Session title bar                                     [Delegation history]
Transcript: Started [Review cache] and [Run checks]
                   click either → its task details

[Subagents 2 ▾] [Background tasks 1 ▾] [Scheduled reminders 1 ▾]
[ Composer                                                               ]
```

- Place one count chip per nonempty category above the composer, beside the
  queue. Count starting/running requests and background commands, and enabled
  reminders scoped to the current Session across its lines. Identify a non-root
  line in the list. Do not show empty chips or duplicate live items in history.
- Clicking a chip opens its list and details (popover on desktop, sheet on narrow
  screens). Show the task title, state and available result, with the existing
  read-only member action for native subagents. Reminders show the next delivery
  when known and open the existing Scheduled settings page. Paused reminders
  remain available in Settings. The header history keeps recently settled requests
  and commands after they leave the chips.
- In the transcript, agent and background-command tool rows show the supplied
  task title when present, with an independent disclosure for arguments and output.
  An exact task or request ID in inline code in an assistant reply can open details only if it
  matches an item in the current Session's loaded inventory. A native member
  Session ID can open that member's read-only conversation when the directory
  confirms the relationship. Unmatched or ambiguous references stay plain text;
  file-path links keep their existing behavior.
- Reuse the owner reads and actions below; do not add a second task registry or
  a protocol operation. Refresh active tasks from the existing Timeline changes.
  Operational errors retain their toast behavior, not a chip.

The existing Session title bar has a transparent **Delegation history** entry
when at least one task inventory is supported. It does not reserve a separate
transcript row, uses an icon on narrow screens, and opens an empty state when
there are no recent results.

The workspace sidebar tree contains only branches of each Session. Native
member Sessions are not branches: they are opened from task details and do not
appear in the sidebar tree or its search results.

If a native member has neither a Session title nor a preview, its conversation
header uses the delegation label. Entering from a task supplies that task's
label. On a direct link, read the known leader's inventory and prefer the latest
active request for the member, then the latest recently settled request. If
there is no matching request, keep the ordinary untitled label. This is a
display fallback, not a Session rename.

Use one row per request, even when Collaboration reuses a member. While loading,
show a loading state in history. Changes to another Session dismiss the panels.

Selecting a task opens its details. An available native member conversation
replaces the current conversation when selected from the task details.
It shows a read-only label, a link to the leader, and no composer.
The origin that decides this comes from the whole directory, not the sidebar's
filtered view, which leaves members out; a Session addressed by URL alone is
read-only from the moment that directory reports it a member.
Before delivery and for provider members, show the available task
details from the leader. In the task details, Back returns to the task list.
User-created forks remain independent sidebar Sessions.

The lists read the leader's existing branch directory and the per-branch
[Collaboration inventory](collaboration-timeline.md#unfinished-delegation-read)
and [WorkspaceTools command inventory](background-task-list.md) when the conversation
opens. Use request identity and delivery/result facts for live updates, and
use the owners' bounded recent results. Reminder chips read Scheduler jobs whose
[delivery target](plugins/Scheduler.md) is a branch of this Session. Direct member navigation uses recorded
native member relationships from the directory, following the
[Session classification contract](appserver/session-classification.md#31-the-origin).
Member detail uses the existing [read-only member interfaces](member-conversation.md#1-existing-mechanisms).
To verify, open a leader with a branch and two requests to the same member. The
sidebar tree shows the branch, and the chips and history show both requests in
their respective states. Open the member from a task, then return and check
that the leader draft is intact.

Discover each group's supported reads independently. An unavailable group
does not hide groups the current server supports. Keep each owner's state and
detail actions; do not add a shared task registry or persist a Web copy.

Features outside the settings scope with no v3 backend are left out rather than stubbed: follow-up queue, attachments and file previews, file-history rewind, rename, workflows, subagent panes, directory picker and git branch menu. Settings and saved-session management follow §4.3.

### 4.1 Lines and branch

A line is a Timeline of the same Session ([Timeline branches](timeline-branches.md) §1). The Web workspace follows [Clients’ bounded-window contract](clients.md#opening-a-conversation-with-a-bounded-window). Reconnect replaces opened transcripts with fresh windows. Raw pages are released after projection.

An indexed transcript cursor can point to older control facts without earlier
chat rows. Use the bounded-window contract's initial probe to decide whether
the load-earlier action is needed; do not add earlier rows to the initial
transcript as a side effect of that check.

On the React timeline, a completed turn's intermediate output and execution
steps start collapsed behind “Worked for …”. The duration comes from the
matching turn start and end, including when history pages are joined. The final
answer and its actions stay outside. A steer or persistent notice stays in
place and separates independently collapsible sections. Incomplete windows and
failed or cancelled turns remain itemized. Find and citation jumps open the
section containing the target before scrolling to it.

The main chat and every line share one timeline with two history controls:

- While an earlier page exists, the first item of the scroll content, above the oldest row and in the message column, is a divider row: “Load earlier messages”, “Loading…” with a spinner, or the error with an inline Retry. It loads while it is in view and the reader has scrolled away from the end, whichever happens last, or on click; a history that fits the viewport and is still following waits for the click, and a failed read waits for Retry. One read runs at a time. When the page lands, the first visible row keeps its offset from the viewport top. The row disappears when nothing earlier is left.
- While the timeline is not following the end, a “Return to latest” pill with a down arrow floats centered over the bottom of the timeline, above the composer dock. The Outline control floats at the trailing edge. The space between the controls passes pointer input to the transcript. Output that arrives meanwhile adds “New messages” to the return pill. Following stops when the reader scrolls more than 96 px from the end, expands or collapses an item, jumps to a message from the rail, or clicks Load earlier. Manually scrolling all the way to the end hides the pill and resumes following. The pill scrolls smoothly to the end, following output that arrives on the way, and resumes following. The shared surface's own icon button is not shown.

```
│ ──────── ↑ Load earlier messages ──────── │  first item of the scroll content
│ you: …                                    │
│ dim: …                                    │
│ ( ↓ New messages · Return to latest )     │  while scrolled up, centered
├───────────────────────────────────────────┤
│ [composer]                                │
```

The Session List shows branches directly beneath their owning Session by
default, with an indent and a connector. A Session with
visible children can be collapsed using the control between its title and
row menu. Search and running filters keep matching children visible.
The list reads branch directories for the Session rows it shows, not for
collapsed workspace groups or rows beyond Show more. An unread or empty
directory adds no child row; a failed read offers Retry. Attached Sessions
reflect branch lifecycle notices in the list. For a visible branch without a
known title, the sidebar reads its purpose with `session.branch.get` without
opening its transcript. Until a title is available, it shows Untitled branch
instead of the branch ID. Search matches titles already read and reveals their
ancestor rows.
Selecting a branch opens its transcript in the main conversation area.
A Session title opens its current default conversation. If a child is the
default, the Session also shows a Root branch row that opens the
root without changing that default.
The Session row menu offers Archive when idle; a child branch menu offers only
Archive (§4.4). The root branch has no menu. Message actions still create branches.
A fork stays at Session level. Its title has a Fork icon when the existing
`session.history.display` tail returns the persisted `session/forked` marker.
The sidebar checks one bounded root page after loading a visible row's branch
directory. A marker absent from that page or never written is not inferred from the title.

```text
Session List                        Conversation
  Update cache        [v] [...]       Check parser
    L Root branch
    L Check parser        [...]       [branch transcript]
    L Review docs         [...]       [branch composer]
```

| Item | Contract |
| --- | --- |
| Input | `session.branches` supplies the directory. Lifecycle facts and `session.state` update it. `session.branch.get` supplies the selected line’s purpose, end details and inherited message count. Only opened lines read their own transcript windows. |
| Derived data | `lines.ts` keeps directory metadata, not historical input identities. Unknown message counts remain absent. `projection.ts` owns visible rows and live controls. `stores/chat.ts` keeps each opened window’s fixed head, backward cursor and in-flight live queue. |
| Actions | `session.branch_create {parentBranchId, at, prompt}`, `session.branch_end {branchId}`, `session.branch_set_default {branchId}` (continue from here), `session.submit`/`session.stop` with the line's `branchId`; approvals use the request's `branchId` |
| Points | A user message's cut is its sequence minus one; a line's end is its newest `turn-end`. `session.branch_create` remains the validator; its refusal is shown in the dialog or line view |
| Switching | The Session URL accepts a `branch` query for an explicit selection without changing the default. Without that query, it opens the default reported by `session.branches`. Continue from here calls `session.branch_set_default` and opens the default conversation. The client reads the new default's window before switching the transcript and its actions together; a failed read reports the failure instead of showing the outgoing transcript. Only the root and default can open a line. A Session this tab has not opened still takes both Continue from here and End branch: the call reaches the server, and the sidebar row reads the Session's lines again so it stops showing what it was. |
| Errors | `branch_missing`, `branch_ended`, `input_blocked`, an invalid cut and a disabled Branch tool are shown at the action that raised them. An ended branch is read-only. |
| State | Each Session and branch keeps its unsent draft, including attachments and file mentions, in this browser tab's memory across navigation. Reloading the page discards drafts. Previously viewed branches retain scroll positions and disclosures within the current Session view. The directory is read on reload and reconnect; branch history is read when opened. |


#### State outside the window

Before enabling the conversation, read pending inputs with `session.input.pending`, pending questions
with `session.question.pending` and current execution/output offsets with `session.turn.get` at the
window's cutoff. Lists use their own keyset continuation and retain that cutoff. Read current Goal
state through `session.goal.get`; refresh it after Goal commands or relevant live input/deletion facts.
The browser no longer parses Goal blocks or keeps historical Goal inputs. The attach reply supplies
the root's model; a centre on a line reads the model that line adopted at the window's cutoff through
`session.model.get`, because the display transcript omits the fact and the reply's record belongs
to the root ([timeline branches §14](timeline-branches.md#14-clients)).

Questions on unopened branches are restored at their directory heads without reading transcripts.
Live question terminals update those control states. Directory discovery and background branch notices
do not open transcripts. Results whose call is outside the window use `session.tool.get` with request
and call ids; no history search is performed. Live events wait in order while that call is resolved.
A failed owner read reports failure and leaves the affected conversation unavailable for retry.
The window capability and pending-input/question/turn methods are required; unsupported servers fail
explicitly without falling back to full history.

#### Questions

A waiting `ask_user` call shows one question at a time, with question steps,
Previous/Next controls and a final review for multi-question calls. Changing steps
preserves selections and custom text. Single and multiple choices both require an
explicit Next action; Enter in the answer field advances rather than submitting
an incomplete call. Only the final Send answers action submits the entire call
through `session.question.respond`. Decline still declines the whole call. Rejected
answers preserve the draft; successful answers stay disabled until their result
settles. Long content scrolls inside the current question, keeping navigation
visible. The same prompt serves main and child lines.

```text
 Dim has a question              Awaiting answer
 [1. Database] [2. Features] [Review]
 Which database?
 ( ) SQLite   ( ) PostgreSQL
 [Type your own answer]
 [Decline]                  [Previous] [Next]
```

### 4.2 Model discovery and slash commands

Model discovery uses `account.providers`. Its
descriptors identify managed Providers without account identity or
credentials. The client combines these descriptors with enabled entries from
`provider.list`, merging by Provider ID with the managed descriptor taking
precedence, then reads each Provider through `provider.catalog`. The catalog
owner determines account availability; a missing catalog contributes no models.
Account status, login and settings methods are admitted separately under §4.3.
Static Providers are not excluded merely because
`credentialConfigured` is false: anonymous Providers require no credential, and
the catalog already marks unavailable models. Disabled and unavailable models
remain unselectable. Discovery and catalog reads settle independently: a failed
read must offer retry without discarding successfully loaded Providers or being
presented as a successful empty list.

Each editable composer opens a command menu for a leading `/` followed by an optional
command-name prefix, not for a slash inside ordinary prose. Search filters the
available commands; categories and canonical English command names follow the
repository menu ordering convention. Arrow keys move selection, Enter executes,
and Tab fills the selected command or Skill. Escape steps back one level, as in
the [CLI command menu](cli-commands.md#command-menu). A model search clears and
a permission confirmation returns to its choices before the picker closes.
Escape from a picker or panel opened by a command returns focus to the composer
with its command query and selected row intact. In the command list, Escape
clears a matching filter to `/`, then dismisses the unfiltered list without
sending the draft. Mouse selection opens the same command path.
Command handling does not run during IME composition. The Enter that confirms a
composition never sends, even if the browser reports that composition has already
ended. The first ordinary Enter after confirmation works normally. Known commands
are handled locally rather than submitted as model input.

The menu lists Skills after the commands, by the same rule as the TUI: only an enabled,
unshadowed, user-invocable Skill whose name the `/skill:` token can carry. A Skill row reads
`/skill:<name>` with its description; choosing it fills `/skill:<name> ` and sends nothing, and
typing `/skill:` narrows the menu to Skills. A draft that begins with `/skill:` is sent as a
message and never run as a command, the draft draws the token as one chip, and the transcript
shows it as one unit ([Skills §9](plugins/Skills.md#9-references-load-with-the-operators-input)).
The React Session editor represents completed Skills and selected files as atomic chips. A directory
remains an editable search prefix. Selecting text in one settled assistant reply offers a floating
Cite action (Tab focuses it; Escape dismisses it). The message action quotes selected text within
that message, or the whole message when nothing is selected. The quote chip opens the source in the
loaded history of the same line, or reports when the source is not loaded. A recorded selection
scrolls to and highlights that exact occurrence when the excerpt still matches at its recorded
position; a whole-message quote or an unusable position falls back to the source message. The pencil
opens the excerpt and an optional comment. Enter saves, Shift+Enter adds a line, Ctrl/Cmd+Enter saves
and submits, Escape or Cancel discards the change, and clicking outside saves it without submitting. Draft stash keeps the
source and saved comment; submission and plain-text copy use the existing Markdown quote followed by
`Comment: …` if present, without internal message identifiers. No new service face or protocol
operation is used.

The Session timeline opens Find with Ctrl/Cmd+F. The composer uses the draft
stash with Ctrl/Cmd+S. Neither adds a persistent button by the editor.
When a selected model offers reasoning levels, the Session model picker stays
open and shows that model's levels. Applying a level closes the picker, as
does selecting a model that offers no levels. Dismissing the picker leaves
the applied model in effect.

Composer feedback uses the Web workspace's bottom-right toast stack, outside
the transcript and above the composer controls. Every toast can be dismissed.
A reasoning-level confirmation expires after four seconds, with the timer
paused during hover or keyboard focus. Command output and operation errors
have no countdown. Approvals, questions and upload progress remain inline.

```text
  [sent prompts on this Line]  ←  ↑ at the first line  [empty editor / recalled prompt]
                              →  ↓ at the last line   [newer prompt / empty editor]
  ```lang + Enter  →  [language ▾ | editable code]  →  closing fence + Enter  →  [prose]
```

An opening backtick or tilde fence followed by Enter starts an editable code block. Enter
continues the line's indentation; Tab and Shift+Tab indent and outdent with two spaces. Enter
after a matching closing fence or two trailing blank lines returns to prose without sending.
The language picker uses the transcript highlighter's languages and changes the outgoing fence's
language, not its code. The input still goes through the existing Session submission contract.

On an empty composer, ArrowUp recalls the latest sent prompt on the current Line. At the first
or last visual line of an unchanged recall, ArrowUp or ArrowDown walks older or newer prompts;
ArrowDown past the newest clears the composer. Duplicate adjacent prompts count once. Recall
uses the transcript's existing history pages and restores citation chips, not attachments.
It does not replace an unsent draft or run while inputs are held, a menu handles the key, or the
editor is composing text. Editing the recalled prompt exits history browsing.

A daemon that does not serve `session.skills` shows the commands alone.

**Sent citation cards.** A sent quote appears in the operator's message as a compact card at the
quote's position, with the comment beneath it. Clicking a card whose source is loaded reveals the
original selection or message in the current line, as the draft chip does. If the source is not
loaded or is absent from a copied history, the card still shows the excerpt and comment without
pointing to another message. Quotes without recorded provenance remain ordinary Markdown. The
text around citation cards shares one Markdown document, including reference links, footnotes,
and heading anchors. Card comments remain plain text.

The [input owner's citation presentation data](contracts/session-access.md#citation-presentation)
survives reload, another browser opening the same Session, and a queued input converted to Steer.
The copy action still copies Markdown with the optional comment, not a citation ID. On a daemon
that does not advertise citation submission, the editor sends the Markdown without metadata.

| Category | Command | Action and availability |
| --- | --- | --- |
| `model` | `/models` | Open the existing model picker when model selection is available |
| `session` | `/branch <prompt>` | Create a line from the shown line's newest finished turn and use the inline prompt as its opening input |
| `session` | `/compact` | Compact the shown line's context (`session.context.compact` on the line currently centred, which is the default branch); listed when the Session's method table (`session.methods`) lists it. Reports the result as a notice |
| `session` | `/usage` | Show the shown line's context window usage (`session.context.usage`, the same line); listed under the same condition as `/compact` |
| `session` | `/fork` | Fork the Session at its last finished turn (`session.fork {at}`) after a confirmation, then open the new Session; listed when the connection serves `session.fork` and the root has a finished turn |
| `session` | `/goal [words]` | Show the shown line's current goal through `session.goal.get`, or write it: `/goal OBJECTIVE`, `set`, `edit`, `pause`, `resume` and `clear` call `session.goal.<call>` with the shown line's `branchId` (it is the default branch), so two lines keep two goals; listed when the Session's method table lists `session.goal.set`. The menu fills `/goal ` for its words |
| `session` | `/loop [words]` | List, start or stop the shown line's loops under the [CLI command contract](cli-commands.md#loop). Listed when the Session serves `session.loop.start` |
| `model` | `/effort [value]` | List the shown line's model reasoning effort choices (from `provider.catalog`, when the model advertises reasoning preferences), or set one with `session.model.update {modelPreferences: {reasoningEffort}}`, as `/effort` does in the TUI (`configure.rs`). Listed only when the model has choices. `/fast` is not offered: no model advertises service tiers yet |
| `model` | `/permissions` | Open the composer's permission selector (below). Listed where the Session serves `session.permission.get` and `session.permission.update` |
| `session` | `/new` | Navigate to the existing new-Session page, seeded with the current Session's working directory |
| `session` | `/scheduled` | Open Scheduled tasks when the connection admits `schedule.list`; `/schedule` is an alternate. The current Session's `cwd` seeds creation, not the list's workspace filter |

`/compact`, `/usage`, `/goal` and `/effort` act on the line the composer is showing, which in the centre is the default branch: they name that line instead of hard-coding the root, so a Session whose conversation is on another line compacts and configures that line. `/fork` is the exception in kind, not in placement: it still copies only the root to a rest point, and the UI says so. `/rename` is not listed: the App Server does not serve `session.rename` yet (the SessionTitle design).

Commands whose action is unavailable are omitted. Native-only commands are not
advertised. Shared actions follow the TUI's canonical names and argument flow,
not terminal-specific shortcuts. `/keys` and a separate `/help` are unnecessary;
the menu footer displays its keyboard controls.

Choosing `/branch` fills `/branch ` and focuses the composer without opening a
dialog. Submitting a nonempty prompt creates the line and opens it in the side
panel. In a line-panel composer its parent is that line, not the root. With no
finished turn or after a creation error, show the reason and preserve the draft;
never submit a recognized branch command as model input unless explicitly escaped.
Only successful creation clears the submitted draft. The existing transcript
actions and new-child buttons retain their point-based dialogs. `/btw` is not an
alternate command name.
Unknown slash-prefixed text remains ordinary input. When the menu has no
command to filter, Escape marks the current slash-prefixed draft as literal and
preserves its text, including after the menu closes while typing
`/branch <prompt>`; Enter then sends it as a message.

```text
┌──────────────────────────────────────────────────┐
│ model     /models             Choose a model      │
│ session   /branch <prompt>    Open a line here    │
│           /new               New Session         │
│ ↑ ↓ · Enter · Tab · Esc                          │
├──────────────────────────────────────────────────┤
│ /branch review the patch                         │
│                                 [model] [send]   │
└──────────────────────────────────────────────────┘
```

```text
Model search --Esc--> Model picker --Esc--> /mo (same row) --Esc--> / --Esc--> Literal /
Permission confirmation --Esc--> Permission picker --Esc--> /per (same row)
Fork confirmation --Esc--> /fo (same row)
```

This reuses existing catalog reads, the model picker, routing, branch and fork methods and the Session context methods (`session.context.compact`, `session.context.usage`); it adds no new RPC, catalog cache or general management access.

### 4.3 Settings and account management on the local Web entry

This section defines the explicitly allowed settings methods for the
bootstrap-authenticated, loopback Web entry only; it does not change the
paired-device boundary of [RemoteGateway](plugins/RemoteGateway.md).

The reference is the TypeScript repository's `packages/cli-web`, especially its
`features/settings` components and `docs/packages/cli-web/settings-layout.md`.
Reuse its layout, labels and interaction patterns with the current Web tokens;
replace its `web.*` management bridge with the existing protocol v4 owners, not
a second settings store or a compatibility implementation of the old protocol.

#### Navigation and layout

Settings occupies the full shell instead of retaining the chat sidebar. On wide
screens, a 256 px category navigation sits beside independently scrolling page
content. On compact screens, `/settings` lists categories and each page has one
sticky parent/back bar. Back returns to chat without losing the selected Session.
Provider creation and detail use route-addressable dialogs over the provider list,
matching the reference implementation. Unsaved changes require confirmation when
leaving. English and Chinese labels follow the existing locale choice.

Forms use the shared page-content width and control size ladder. Action buttons
fit their labels with horizontal padding rather than stretching with a grid;
action groups wrap on narrow screens. Checkbox labels stay beside their controls.
Inputs, selects, and adjacent actions in the same row share a control height.
Wrapped rows keep labels attached to their fields.
Select fields use the workspace theme for their trigger, list, and selected
indicator, with keyboard navigation and unavailable choices shown in place.
Save actions follow all fields they submit, including model preferences. Provider
list and add-dialog searches are independent; the custom-provider form can return
to the picker, confirming before discarding a changed draft. Dialog close buttons
remain square at the top right.

The add dialog puts custom creation next to the Provider search. The connection
form keeps connection fields and the enable toggle together. Test connection
reports the number of models found. Only the probe result for the current draft
seeds a new Provider; manually adding a model belongs to the Models tab. After
the owner accepts a connection save, the dialog closes and the provider list
shows the saved Provider and a confirmation. A rejected write keeps the draft
and shows the owner's error in the form.

Loading and failure states, including retry actions, remain inside the active
dialog rather than behind it. Error banners wrap long server messages without
widening the page. Account refresh retains the last successful usage and referral
display while loading or on failure; changing identity or signing out clears it.

During a connection loss, host-backed forms are disabled while navigation and
browser-owned appearance settings remain available. Provider dialogs show the
reconnection status inside the dialog and keep their close control available.
Reconnection reloads the current page unless it would replace an unsaved draft or
active MCP editor/authorization. Interrupted writes retain their error and draft;
they are not replayed automatically. Login status polling resumes with the same
authorization attempt rather than starting another login.

```text
┌──────────────────────┬────────────────────────────────────────────┐
│ ← Back               │ Providers                    [+ Add]       │
│ Account              │ ┌────────────────────────────────────────┐ │
│ Appearance           │ │ Dim account        OAuth     Connected │ │
│ Agent defaults       │ │ Custom provider    API key   3 models  │ │
│ Providers          ● │ └────────────────────────────────────────┘ │
│ Modality             │                                            │
│ MCP                  │ Provider detail opens in a dialog:         │
│ Plugins              │ connection / login / models / preferences  │
│ Skills               │                                            │
│ Permissions          │                                            │
│ Scheduled tasks      │                                            │
│ Archived sessions    │                                            │
│ Diagnostics          │                                            │
└──────────────────────┴────────────────────────────────────────────┘
```

Keep the reference category order and align the functional scope with the legacy
CLI Web. Missing host capabilities require owner implementations, not permanent
placeholder pages. Actual runtime unavailability is shown as an actionable error,
never as a successful empty list or save.
Session-specific model, effort and approval decisions stay in chat. Browser theme
and text size remain browser-owned; persistent host defaults use their existing
Settings owner. Do not expose a generic configuration-file or JSON editor.

#### Account, Provider and model priorities

| Surface | Existing owner and required behavior |
| --- | --- |
| Dim account | `account.providers`, `account.status` and `account.usage`: signed-out, signing-in, signed-in and failure states; identity, available plan, credit, rolling-window and feature usage; refresh and confirmed sign-out |
| Dim login | Existing `account.login.*` browser and device attempts, including enterprise email; explicit open/copy, pending status, expiry, cancellation and manual browser callback completion |
| Provider management | `provider.management` is the edit snapshot, including drivers, actions and record version; list configured providers, offer known providers and custom creation, edit connection fields, enable/disable, refresh and confirmed deletion |
| Models | Existing `provider.models.*` and `provider.preferences.update`: search, enable/disable, create, edit, reset and delete where declared; expose supported limits, endpoint, reasoning and service-tier preferences without inventing defaults |
| Other OAuth providers | Follow the returned account namespace and declared login methods; reuse the existing Codex/Grok account owners rather than treating their credentials as static API keys |
| Chat integration | After a successful account, Provider or model mutation, reload authoritative discovery and reconcile the picker; preserve existing Session model-selection semantics |

Both Dim sign-in surfaces fetch the signed-in Provider's model list with
`provider.refresh` after browser or device authorization completes. Once the
refresh succeeds, the chat picker reads the updated catalog. A refresh error
leaves the user signed in and shows the reason in Settings. The account card
offers `Refresh model list` for the signed-in Dim account. Provider details
offer the same action next to the tabs when the owner advertises `refresh`.
This includes disabled Providers with a saved connection that supports listing.
The refresh error's Retry button in Provider details fetches the models again.

```text
+-- Account ---------------------------------------+
| Dim account        [Refresh model list] [Sign out] |
| Model list refresh failed                          |
+----------------------------------------------------+

+-- Provider --------------------------------------+
| [Connection] [Models]         [Refresh model list] |
| Model list refresh failed                   [Retry] |
+----------------------------------------------------+

+-- Custom provider -------------------------------+
| Provider name                                     |
| API URL                                           |
| API protocol               Authentication         |
| Credential                                        |
| [ ] Enable provider                               |
|          [Cancel] [Test connection] [Save provider]|
+---------------------------------------------------+
```

Provider writes use the snapshot's expected version and the owner's field-operation
contract ([Provider management](appserver/provider-management.md)); a conflict
preserves the form and offers reload. Partial list failures retain healthy entries.
Render unavailable actions and reasons from owner data rather than guessing from
Provider names. A missing account build is an explicit unavailable state, not an
empty account or a request for users to enter private OAuth client IDs.

Account parity includes referral links and reward information, usage-reset credit
batches and confirmed application of those credits, and issuer-owned subscription
and pricing links. The account owner must supply typed projections and operations
for these features; the browser never calls the issuer directly. An unavailable
optional account feature must not prevent identity or usage from loading.
The signed-in page groups identity, plan and usage, and eligible referral benefits.
Monthly credits and rolling windows share a group, separate from feature usage.
Each reset opens the matching credit batches for confirmation before any write.
An exhausted, unexpired plan offers a top-up on the subscription page before the
secondary renewal or upgrade action on the pricing page.

The chat uses the retained [model failure presentation](model-failures.md) from
the branch Timeline, for both live events and history. Dim relay failures show a
short summary and expandable details. Where the presentation offers `view_plan`,
quota exhaustion, expiry and no subscription show distinct recovery cards; other
reasons offer a pricing link. These actions use issuer URLs from `account.usage`
and are not offered in read-only conversations. Plan recovery does not retry a
model request or make an account write.

| Other settings category | Required legacy functionality |
| --- | --- |
| Appearance | Language, system/light/dark theme and text size, applied immediately |
| Agent defaults | Persisted model and supported execution defaults; no accidental mutation of an active Session |
| Modality | Operation defaults for image generation, editing, enhancement and understanding from `modality.capabilities`, written with `modality.configure` and its snapshot revision; understanding's Session consumer is a requirement on Agent/Prompt |
| MCP | List, add/edit transports, enable/disable, test, authentication/sign-out, confirmed removal, user↔project scope migration and import of a standard `mcpServers` file through the owner's confirmed preview; secret fields stay omitted from edits, a move never writes them into `.mcp.json`, and no import value is rendered |
| Plugins | List, enable/disable, installation/update/removal and the owner's typed settings surfaces |
| Skills | Manage already installed skills: search, inspect details, enable/disable and reload discovery; choose user scope or an existing workspace without entering filesystem paths. Source installation and plugin-package controls are not part of this page |
| Permissions | Process isolation and user-scope command-rule management (exact/prefix allow/deny; project scope, patterns and per-rule ask are rejected, [§10.1](appserver/permission-command-rules.md#101-legacy-rule-kinds)), with confirmation for privilege increases. The isolation card follows [the CLI isolation choices](cli-commands.md#process-isolation-settings), reads `host.execution.backend` and shows the owner's reason when the host has none; the browser never infers the platform |
| Scheduled tasks | List, create/edit, pause/resume, run now, recent runs and confirmed deletion through the [Scheduler management contract](plugins/Scheduler.md#a3-management-methods); no raw Settings document access |
| Archived sessions | The browser-local hidden list only: search and workspace filter over it, restore/open, and confirmed deletion of one row or all of them (§4.4) |
| Diagnostics | Safe version, protocol, connection and metadata with refresh, the model-request recording switch, and the start-up rule for process logs instead of a log-mode control ([logging controls](#diagnostics-the-legacy-logging-controls)) |

Use the current owner's semantics when old terminology no longer describes the
system, and document the mapping. Reuse existing Settings, MCP, PluginManager,
Skills and Session owners rather than adding parallel browser-only state.

#### Settings scope

Scope selectors offer the user configuration and known Session workspaces, with
the host path identifying each workspace. They do not ask for browser-local paths.
Agent's scope applies only to the default model for new Sessions; collaboration
policy and the command shell remain user-wide. MCP's workspace adds that project's
servers to the catalog, not a working-directory override for any server. Skills'
workspace includes project discovery. Archived sessions instead has an all-workspace
filter; it never changes configuration. Switching configuration scope confirms
discarding unsaved edits, and a cancelled or failed load keeps the previous scope.

Process isolation is one choice: Off, Sandboxed without network, or Sandboxed
with network. Off preserves the stored, inactive network flag; confirmed reset
writes the owner's defaults (both flags off). Writes use the revision actually
displayed; a conflict preserves the draft and requires an explicit reload rather
than automatically retrying. Unsupported server methods are errors, not inferred
defaults. The setting affects new host commands, not existing processes or
persistent shells, and does not change a Session's permission preset.

#### Skills interaction

The Skills page reads `skills.catalog`, changes individual skills through
`skills.set_enabled`, and rescans through `skills.refresh` before reading the
catalog again. Scope selection uses the existing Session workspace directory;
without a workspace it shows user skills. A row shows its name, description and
enabled or shadowed state. Paths and declared tools are collapsed details, not
editable directory settings. Search and scope survive a reload; discovery issues,
failed writes and empty or unmatched lists remain distinguishable. Installation
APIs stay with the Skills owner; package installation and activation stay on Plugins.

```text
 Skills                         [Reload skills]
 [User skills / workspace]      [Search skills]
 name                 Enabled       [Disable]
 description
 > Details
```

#### Scheduled tasks interaction

The list starts across all workspaces, with search, status and workspace filters.
The `cwd` route parameter supplies only the new-task workspace default;
`workspace` is the explicit list filter. Creation preselects the current workspace
and offers paths from known Sessions and scheduled tasks, plus a typed host path.
All Schedule selectors use the same custom keyboard-operated dropdown rather
than system select styling; workspace and model choices also support search.

The basic plan is Once or Repeat, with daily/weekly repetition and time to the
minute. Advanced options distinguish enable-anchored intervals from wall-clock
Cron; they are not duplicate frequency choices. A nonexistent browser-local
minute is rejected; a repeated minute requires an explicit UTC offset. That
disambiguation field belongs only to Once, never Repeat or an advanced plan.
Run now confirms the task and its destination without changing enablement. For
a launch task requesting full access, the same confirmation names that request;
the [Scheduler launch contract](plugins/Scheduler.md#33-permission-of-a-run) still governs
the effective policy.
An unknown write outcome blocks resubmission; the operator checks the task list
and run history before leaving or discarding the draft. Reloading a new-task
form is not evidence that an interrupted create failed.

#### Permissions: legacy rule kinds

The legacy CLI Web's Permissions page also offered project/workspace scope,
wildcard or regular expression matching and an `ask` decision. The
[command-rule design](appserver/permission-command-rules.md#101-legacy-rule-kinds)
rejects all three; this page shows the owner's one list and no placeholder for
them.

| Legacy surface | Current contract | On this page |
| --- | --- | --- |
| Project or workspace scope | One user-scope `permission` source; a project file is not read | No scope selector; the page says the rules are user-level and apply to every Session |
| Wildcard, glob or regular expression | Word-wise `exact`/`prefix`; `*` is a literal word; deny wins regardless of specificity | No pattern field, preview or parser; the form says matching is by words |
| `ask` decision, including `defaultAction` | `allow` or `deny`; an unmatched command follows the Session preset, and asking is the preset's decision alone ([ADR 018](../adr/018-permission-is-the-preset.md)) | No Ask choice in the rule row; the preset is the only tool-approval control |

**Known losses and replacements.** Per-workspace lists and pattern shortcuts are
gone with replacements: one user list and exact or prefix rules. Asking for one
command under a preset that otherwise runs is also gone, and after
[ADR 018](../adr/018-permission-is-the-preset.md) it has no replacement: asking is
the preset's decision alone. Nothing is browser-only: the page reads and writes
`permission.rules`/`permission.set_rules` at the Settings revision, reports a
conflict without retrying, and keeps no rule it has not saved.

#### MCP scope migration

The MCP detail offers “Move to project” and “Move to user” with a confirmation
that names the source and destination. The action sends `mcp.move` with the id,
both scopes, `cwd` for the project side and both source revisions from
`mcp.catalog`; it is not offered for a plugin entry or when `mcp.move` is not
advertised. Into project, the confirmation says that withheld values stay in the
user's local Dim configuration, the workspace file receives only the public
configuration, and the entry starts disabled. Into user, it says the entry keeps
its current enabled state. If a higher-precedence source holds the same id, the
confirmation states that the moved entry will be shadowed until that entry is
removed.

After a move the page reloads the catalog and opens the destination entry. When
`mcp.configuration` reports `secretsInUserScope`, the withheld editors (`args`,
environment, headers, bearer, URL and the metadata URL) are disabled with the
reason that they are edited in user scope; `mcp.save` is not offered, and
non-secret fields save through `mcp.update`. The page offers “Move to user to
edit” as the one-step action for a withheld field: it calls `mcp.move` from
project to user with the current revisions, then the entry is fully editable; the
same action is offered when `mcp_credentials_are_user_scoped` answers. On
`mcp_move_conflict` or `mcp_settings_conflict` the page keeps the form and
rereads. On `mcp_move_partial` it follows the direction's recovery: into project
remove the destination and retry, into user remove the project source; it never
removes the source while the destination may be incomplete, and it never resends
the move blindly because the destination id would answer `mcp_move_conflict`.

```text
┌ MCP · github ────────────────────────────────────────────┐
│ Source: user                                             │
│ [Move to project…]  [Remove]                             │
│ Withheld values stay in your local Dim configuration;    │
│ the workspace file gets only the public configuration.   │
│ The entry starts disabled.                               │
└──────────────────────────────────────────────────────────┘
```

Beyond the catalog and entry methods, `mcp.move`, `mcp.import.sources`,
`mcp.import.preview` and `mcp.import.apply` are the MCP page's added methods; no
secret value is read from the owner or stored in the browser, and no document
from another client's store reaches it.

#### MCP import

The MCP page imports a standard `mcpServers` document, the shape other MCP
clients write, from a local file, or from one known store of another local
client (Discover, below). For a file the browser reads its text and sends it
with `mcp.import.preview` for the selected scope — the user source, or the
workspace's project source when the scope selector names one (`cwd` included);
a discovered store sends `from` in place of that text.
The page decodes nothing itself: the owner's preview supplies each entry's id,
status (`identical`, `changed`, `conflict` or `invalid`), transport, changed
field names with their JSON kinds, members the decoder keeps unused or drops,
and the entry's error. The owner caps each entry's field-name lists, so the page
states how many names the cap left out rather than showing a partial list as
complete. The page shows the unknown top-level members and never renders a
value, because the reply carries none. For a project preview it states that the
workspace file receives each entry's public skeleton, while arguments,
environment and header values, the bearer token, a URL with userinfo, path,
query or fragment, hidden OAuth fields and unknown members go to the user-scope
`mcp-secrets` record, as a move into project does.

Each previewed entry that decodes has an action: Import, Skip, Replace the
existing entry, or Import under a new id with a new-id field. The defaults match
the CLI: `changed` and `identical` import, `conflict` and `invalid` skip.
`--only` restricts the default selection, and `--replace` or `--rename` — or
this page's explicit action — selects the id it names whether or not `--only`
lists it; a `conflict` or `invalid` entry only comes in through such an action.
An `invalid` entry shows no action control, because the owner refuses every
resolution but Skip for it, and says in its row that it cannot decode and can
only be skipped. Rename needs a nonempty new id before Apply is enabled.

Apply sends `mcp.import.apply` with the previewed input — the file text as
`document`, or the store id as `from` together with the preview's
`sourceRevision` as `expectedSourceRevision` — its `revision` as
`expectedVersion`, and one resolution per entry. On success the page drops the
preview, rereads `mcp.catalog` and states that imported and replaced entries
start disabled: a user entry is written with `enabled: false`, and a project
entry's enablement record is withdrawn before the write. On
`mcp_settings_conflict` the page says the source changed, that no entry was imported and that an
entry the import would have replaced may now be disabled; it keeps the preview and offers Preview
again, which re-previews the same document; it never retries the apply. The owner codes
(`mcp_import_conflict`, `mcp_import_partial`, `mcp_invalid_config`) are shown as the owner's
message, and the preview stays open for a different selection; after a partial import a new
preview reports the written ids as conflicts, which a Replace rewrites together with their
records.

#### MCP discovery

Discover sits beside Import from file…. It calls `mcp.import.sources` with the
selected scope (`cwd` for a project scope) and lists each known store of another
local client: its id, client, scope, display path, state and entry count, or the
owner's message for a store that is `unreadable` or `malformed`. No value, entry
id or document from a store reaches the page. A `ready` row offers Preview,
which opens the same import preview with `from` in place of `document`; the
apply sends that `from` and the preview's `sourceRevision` as
`expectedSourceRevision`. A row that is not `ready` offers no Preview. The page
never asks for or holds a store's text, never polls and never watches a store;
opening Discover again is the refresh, and changing the scope closes it.

#### Diagnostics: the legacy logging controls

The legacy CLI Web's Diagnostics page carried a daemon log mode
(`web.debug_logging`, `off`/`on`/`auto`), a trace archive location and the
diagnostics metadata cards. This repository has no equivalent for the mode, the
trace location or trace-archive creation and keeps the metadata cards, so this
section fixes what replaces each legacy surface. The metadata cards stay a
read-only projection: server version, protocol version, instance, connection
phase, `daemon.ping` Session and connection counts, round-trip latency and the
advertised methods. No read returns a credential, token, header, request body or
host file path.

| Legacy surface | Current contract | On this page |
| --- | --- | --- |
| Diagnostics metadata | `hello` and `daemon.ping` fields listed above | Kept |
| `off` | No `RUST_LOG`: the daemon keeps errors only ([ADR 005](../adr/005-observability.md) D1) | The default; nothing to set |
| `on` | A `RUST_LOG` directive string read when the daemon starts; not run-time state (D1) | The start-up rule and its steps; no control |
| `auto` | None: no daemon-side rule raises its own logging | Deliberately absent, below |
| Trace archive location | Removed with the diagnostics channel ([ADR 005](../adr/005-observability.md) D2, D5) | `dimcode export` and `daemon.log` named as the read paths |
| Component and subscription records | Not restored (D2, D4); a failed assembly is `session_build_failed` | Not shown |
| Effective log filter | The daemon does not report it | Not shown |

**User-visible change.** Compared with the legacy page, the Diagnostics page
keeps the metadata cards and the recording switch, has no log-mode control and
no trace location, and its process-log card states the rule and the two
commands. Nothing outside this page changes.

**No process-log mode control.** Process logging is the host's output layer
(ADR 005 D1): the App Server installs one `tracing` subscriber from `RUST_LOG`
when it starts, and D4 keeps one subscriber for the process rather than one per
Session. A mode control would add a process owner that reconfigures that
subscriber, a stored document, a management namespace, an admission row in the
settings allowlist, and a precedence rule against `RUST_LOG`, to produce output
that stays process-wide and describes work after it happened. The Web entry also
cannot stop or restart the daemon
([admission](#admission-and-sensitive-data)), so a stored mode could not take
effect from this page.

| Alternative | Why it is not chosen |
| --- | --- |
| Run-time mode: management method, reloadable filter, stored setting | A new observation control outside ADR 005 D1/D4; needs its own authority, admission, failure and persistence rules, and still cannot attribute process-wide output to the Session being diagnosed |
| Stored preference applied at the next start | Under native storage the document lives in the store, so the mode would have to be read before a subscriber exists, and store startup could not be logged at the mode's level; `RUST_LOG` would also need a precedence rule, and the effect still waits for a restart |
| `--log LEVEL` forwarded to the spawned daemon | Duplicates `RUST_LOG`, which the spawned daemon already inherits from the CLI's environment, and needs its own grammar and precedence |
| Restore the trace archive or show a trace location | ADR 005 removed the channel and the archive; a direction change is a new ADR, and the Timeline export already reads complete runs |

**What a user loses.** No process-log switch in any client, no `auto` rule (the
legacy rule is not in this repository, so it is dropped rather than
reconstructed), and no archive to point at. Raising process logging takes
`dimcode daemon stop` and a new start from a terminal with the filter set
(`RUST_LOG=debug dimcode`); `daemon.log` appends across starts, so a diagnosis
keeps the earlier evidence in one file. The complete record of what a run
committed is `dimcode export SESSION_ID`
([Timeline export](appserver/timeline-export.md)), and the model-request
recording switch on the same page is the record of model wire exchanges
([ADR 016](../adr/016-model-request-log.md)); that switch stays user scope,
so project content cannot enable it. The page keeps the three as separate cards:
the recording switch is not a process-log mode, and no card presents one as the
other.

**Compatibility.** Existing configuration needs no migration: this server serves
no `web` namespace, so any caller of `web.debug_logging.set` gets
`unknown_method` and changes nothing, and a legacy CLI `config.json` key
without a target field is reported as unsupported by the migration with its
source kept ([Migration](../../crates/dim-migration/src/settings.rs)).
`RUST_LOG` and `daemon.log` keep their behavior, and this decision stores
nothing: no format, revision or protocol change and no new error. The page adds
no read or write beyond the ones above, so its only write remains the recording
switch's `settings.update` with the read revision and its existing conflict
error.

**Verification.** No automated test: the decision changes no method, stored
document or emitted behavior. The page verifies by rendering with a disposable
home that the metadata, the recording switch and the start-up note appear and
that no mode control or trace location is offered. A later proposal that does
add a run-time control must first name its owner, levels, persistence,
authority and failure behavior, and then add disposable-home flows for the
emitted log lines, the off/on boundary, restart persistence, rejection of
project-origin input and safe reads, plus rendered Web verification. This adds
no part, event, service, configuration or stored document; §7 applies unchanged
and no requirement is raised to a mechanism owner.

#### Modality defaults

The current page writes Provider model capability declarations through
`provider.models.edit`; that is not a runtime default. The page is replaced by
the owner contract; Provider records, model descriptors, Agent defaults, chat
model selection and Session behavior are unchanged.

The page renders one row per operation the owner reports for the `image`
category — `generate`, `edit`, `enhance` and `understand`. It offers the owner's
`options`, an Automatic choice when no default is pinned, and shows `effective`
so automatic resolution is visible. Options carry ids only; the page joins
display names from its existing Provider list or catalog reads by
`{providerId, modelId}` and shows an id when no name is available. An unavailable
default stays selected with its reason; the page never replaces it with another
model. Save sends one `modality.configure` per changed key, using the revision
from the previous reply; a conflict stops the loop and keeps the draft, and keys
already accepted stay saved. A `modality_conflict` keeps the typed draft,
disables Save until reload and offers the owner's new snapshot; a stale page
reloads after any Provider or model mutation made in the Web session. A missing
owner method or an unavailable category is an actionable error, not an empty
success. In the product build no adapter exists, so `generate`, `edit` and
`enhance` show the owner's `adapter` reason and their defaults cannot be set;
`understand` resolves and displays its default. The page does not edit Provider
model capability declarations; those are Provider metadata, not a routing
default.

That page is currently the only Web editor of Provider's `modalityCapabilities`,
and it declares `image.generate` only. The replacement needs no new declaration
surface: an image operation's options are the models an available adapter
serves, an adapter's `operations` decides that, and understanding needs
Provider's `vision` capability, which the Provider model editor already edits.
After the replacement no Web surface declares `image.generate` or `image.edit`;
Provider's catalog, probe results and `provider.catalog` output are unchanged.

Image understanding is a Modality row, but its default has no runtime consumer
yet: the Session image-understanding path must read it through the Agent/Prompt
requirement in [Modality §9.4](plugins/Modality.md#94-session-image-understanding-consumer).
Until that lands the page resolves and displays the default and labels it as not
yet applied; it must not claim that the Session's image understanding already
uses it. Agent defaults remains the Session model selector, not the
understanding default.

```text
┌ Modality ────────────────────────────────────────────────┐
│ Image generation   [Automatic — currently P / M      ▾]  │
│ Image editing      [P / M                             ▾] │
│ Image enhancement  [P / M — no adapter in this build  ▾] │
│ Image understanding[P / M — not yet applied           ▾] │
│ reasons: no adapter in this build                        │
└──────────────────────────────────────────────────────────┘
```

#### Admission and sensitive data

Replace the read-only exception with an explicit, reviewed method allowlist for
the settings surfaces above and each supported additional category. Do not expose
whole management namespaces. Daemon shutdown, Web-entry management, UI-host
control and arbitrary file access remain unavailable. Unauthenticated and bare
WebSocket clients gain no management access. Advertised methods must use the same
filter as dispatch so the UI cannot mistake a blocked method for an available one.
Only `modality.capabilities` and `modality.configure` are admitted from the
`modality` namespace; task and realtime methods remain unavailable.
Only `schedule.list`, `schedule.save`, `schedule.delete`, `schedule.set_enabled`,
`schedule.run_now` and `schedule.history` are admitted from `schedule`, and only
when its owner registers them. Additional methods require a separate admission
review; the `schedule` Settings source is not exposed through `settings.*`.

The Scheduler read audit covers the complete owner replies, not just fields
rendered by the page:

| Reply | Data exposed and admission basis |
| --- | --- |
| `schedule.list` | Jobs: name, prompt, host cwd, schedule/time zone, enablement and anchor, mode, model/profile/Session ids, requested policy, captured cap, origin, revision, next window, schedule error and latest run. These are the authenticated operator's task definitions and owner-computed state, not Provider connection records or credentials |
| `schedule.history` and `schedule.run_now` | Run/job ids, window, deadline and timestamps, state/detail, Session id and origin, effective policy, input-event/submission ids and report destination. These identify execution and authority, not authentication tokens; the run-now reply is acceptance, not completion |
| `schedule.save` and `schedule.set_enabled` | The saved job above; save additionally returns old/new origin, cap, effective policy and report destination. These disclose the authority transition so the operator can judge future execution; they contain no credential-store fields |
| `schedule.delete` | Deleted job id only |

Names, prompts, paths and run details can contain sensitive user content; this
admission does not declare arbitrary text public or automatically redact it.
They remain within the authenticated Web entry and transient page state, not
browser persistence or diagnostics. Model/profile ids are references, not reads
of Provider secrets or profile contents. No reply exposes API keys, OAuth
tokens, secret headers or a generic Settings document.

Audit every added read for secret-bearing fields before enabling it. Return only
owner-provided safe projections; any missing safe projection is a requirement for
that owner. API keys and secret headers are write-only password inputs, never
prefilled from storage. Tokens, PKCE verifiers and OAuth state stay on the host;
callback input and submitted keys stay in transient form memory and are cleared
after completion or cancellation. Never store them in browser persistence, route
URLs, logs, diagnostics or toast messages. Reconnect never resubmits a mutation.

Browser OAuth must also work when the browser is on a different machine from the
CLI: opening authorization happens in that browser, and manual completion reaches
the existing host attempt that validates the callback. Do not depend exclusively
on a callback listener on the CLI machine. Leaving a login flow explicitly cancels
its pending attempt; a terminal attempt cannot reopen after a late status reply.

#### Verification and ablation

Exercise authenticated Web dispatch and its negative controls through the real
App Server with a disposable home. Verify browser and device login against local
account fixtures, cancellation/expiry, safe account replies, Provider lifecycle,
version conflicts, model edits and chat-picker refresh. Render wide and compact
settings, Provider dialogs and login/error states, and inspect screenshots. Check
that reads and browser persistence contain no supplied fixture credentials.

Keep business validation, persistence and credential handling in their existing
owners. No new plugin, catalog, event format or generic form framework is needed;
shared login presentation serves account and Provider pages. Additional helpers
must justify a responsibility beyond translating an already typed owner reply.

### 4.4 Session archive

[#279](https://github.com/arcships/dim/issues/279) decided that archive is a client-local hidden list over the existing
Session methods. A Session's close, its saved history and its archive are three different things: closing is a daemon
fact, saved history is the daemon's rows, and the archive is one client's decision not to show a row. The Web workspace
therefore keeps its own list of hidden Session ids in the browser and adds no App Server method, field, catalog filter,
storage format or Timeline event. Archiving changes nothing the daemon owns.

| Item | Contract |
| --- | --- |
| State | `localStorage["dim-web.archive.v1"]`: a JSON array of the Session ids this browser hides. It holds no preview, workspace, title, model, running or closed state |
| Owner | `web/src/stores/archive.ts`, beside `stores/ui.ts` and `stores/appearance.ts`, which own the other browser-local values. Rows always come from the daemon's reply; the store decides which of them are hidden |
| Read | Once at start and again before each change: a value that is not an array contributes nothing, and a non-string item is dropped, as `ui.ts` reads its own key. A `storage` event for this key refreshes the in-memory list |
| Write | Best effort. Each change re-reads the key, applies the change and writes the result, so sequential changes from two open tabs are preserved; simultaneous writes remain last-writer-wins because `localStorage` has no cross-tab compare-and-set. A read or write that storage refuses (disabled or full) is reported at the action and the row stays visible, so a reload cannot bring back a row the user saw disappear |
| Identity | `localStorage` is per browser origin, and the entry serves at `http://127.0.0.1:<port>` (§2.1). One daemon keeps its list across browser reloads and every restart that reaches the same address; two daemons, or a restart that takes another port because the old address is busy, are separate origins with separate lists. Two product homes served one after another on the same address cannot be told apart by the browser and share the key, so a marker is an id and nothing more: a foreign id hides nothing and is reported as unavailable (below) instead of hiding another home's Session |
| Lifecycle | A marker leaves the list on Restore, on a confirmed delete of that Session from this page, or on Remove unavailable. Nothing else removes it: a Session closed elsewhere is not listed by a read without `includeClosed`, which is why the archived page asks for those rows (below) instead of treating them as gone |

**Ordinary list.** The sidebar lists `session.summaries`; a hidden id is dropped before grouping and search, so a
workspace group disappears with its last visible Session. The sidebar keeps its own rule of excluding the internal and
automation origins (§4), so a Session of those origins is never listed and cannot be archived from here. The session row's
actions menu offers Archive while the Session is not `running`: the row is the only place its run state and a pending approval are visible
for a Session the user is not looking at, so hiding a working Session would hide work in flight. Under that condition
Archive needs no confirmation and makes no server call. Archiving the Session the page shows navigates to the
new-Session page, because a Session the workspace does not list should not stay on screen as if it were still there;
history, branches and queued input are untouched. The root route treats a hidden last Session as absent and opens a new
one.

**Branch archive.** A separate browser-local list stores the Session ID, child
branch ID and display title for restoration. Archive hides only that branch row;
it neither ends the branch nor changes the open conversation, the Session's
default or any other row. Settings → Archived sessions → Archived branches
offers Restore; it does not offer server deletion.

**Archived list.** Settings → Archived sessions shows the hidden ids the current daemon stores and nothing else, so the
ordinary list is the only place a Session that is not hidden appears. The page that today lists every saved Session
becomes this subset. It reads one `session.summaries {includeClosed: true}` reply — the catalog projection, not history
— and intersects it with the markers on the client, because the archive is browser state and the server cannot filter
or page by it. The consequences are deliberate:

- No paging: the archived set is bounded by what this browser hid, not by the store's size.
- Search and the workspace filter run on the client over the resolved rows. Search matches the Session ID, title,
  preview and workspace path; the filter lists the archived workspaces, so a workspace whose
  Sessions are all archived still appears here.
- [`session.summaries`](appserver/session-catalog.md#33-sessionsummaries) applies no classification filter —
  `withInternal`, `withAcpSessions` and `withAutomationSessions` belong to `session.catalog` — so the page lists the
  row of any origin this browser hid. [#557's](https://github.com/arcships/dim/issues/557) filters do not apply: archive
  is not a classification, and it writes no `origin` and selects none.
- A row keeps the sidebar's fields — title, preview, workspace, last activity, model, running state — adds the `closed`
  fact this read returns, and offers Restore, Open and Delete. With neither a title nor a preview, its heading is
  localized as “Untitled session” (“未命名会话”), with the Session id below it as secondary text.

**Closed Sessions.** A Session this daemon closed keeps its stored rows but is absent from a read without
`includeClosed` ([session catalog §3.3](appserver/session-catalog.md#33-sessionsummaries)), and the closed fact lasts
only as long as the daemon does. Such a Session stays a row on this page: it is stored, a restart lists it again, and
dropping its marker as unavailable would discard the user's decision about a Session that still exists. A closed row
therefore shows that state, offers Restore and Delete, and does not offer Open, because the daemon refuses to attach
it. A daemon that refuses the member (`invalid_params`, an App Server older than it) is read once without it; its
closed Sessions then appear as unavailable, which is the same read a client on that daemon has today.

**Restore.** Restore removes the id from the browser list, the row leaves this page and the Session returns to the
sidebar; no server call and no re-read, since the row already comes from the current listing. A closed Session leaves
this page but stays out of the sidebar until the daemon lists it again, which is the same state the ordinary list shows
for every closed Session. Open does the same and then navigates to the Session, so a Session opened from here is never
left hidden.

**Deletion.** Single Delete and Delete all archived are the only destructive actions, both through
`session.delete {sessionId, requireInactive: true}`, so a Session in use is refused `session_active` rather than
closed under its turn. Delete is offered only while the connection serves `session.delete`, as today, and is disabled
while the row reports `running`; `requireInactive` covers the gap between that read and the call. The confirmation
names the target set: one row's preview for a single delete; the count and up to three previews for the bulk action.
Targets are the visible, non-running rows matching the search and workspace filters, never the stored marker list.
The bulk control shows the eligible count; a single eligible row has its own Delete button.

The bulk action deletes its targets one call at a time and continues after a failure, because each delete settles its
own Session:

| Outcome | Effect on the list and the page |
| --- | --- |
| `{deleted: true}` or `{deleted: false}` | The Session is gone: its marker leaves the list, its row leaves the page, and the sidebar forgets it |
| `session_active` | The row stays and is marked as in use; nothing was closed or removed |
| Any other error (I/O, SQLite, `product_integration_pending`) | The row stays with the server's message, in the state [Session deletion and fork §3.5](appserver/session-deletion-and-fork.md#35-idempotence-and-errors) describes |
| No reply | The rows stay; the action is offered again once the connection returns |

After the loop the page reports how many of how many were deleted and lists each failure beside its row, so a partial
result is never presented as success and a retry targets only what is left. A Session that is not hidden is never in
the target set: the markers and the current listing decide it together.

**Unavailable entries.** A marker whose id the current listing does not hold is not a row. The page reports their count
and offers one Remove unavailable action that drops those ids from the browser list only and deletes no Session.
Without it the key could only grow, and the count is also how a user sees that the archive list partly belongs to
another home or daemon. No marker is removed implicitly, because a missing id can mean deleted, or another home served
at this address. A closed Session is not unavailable — the page asks for closed rows, so it stays a row until the
daemon no longer stores it.

**Daemon without a store.** A daemon without a native store answers `session.summaries` from its loaded Sessions
([session catalog §3.3](appserver/session-catalog.md#33-sessionsummaries)). There an archived Session that is not
loaded cannot be told apart from a deleted one, so the page reports it as unavailable; the ordinary Web entry runs on a
daemon with a store, where this does not arise.

**Connection loss.** Archive, Restore and Remove unavailable are browser-owned and stay available, as appearance
settings do (§4.3). Delete is a host action and is disabled while disconnected; the page keeps the rows it read.

```text
┌─ Workspaces ──────────────────────┐   ┌─ Settings · Archived sessions ──────────────┐
│ ▾ dim                  [search]   │   │ [search…………] [all workspaces ▾]             │
│   ● Fix the parser     2h ago ⊘   │   │ ┌─────────────────────────────────────────┐ │
│   ○ Old experiment     3d ago     │   │ │ Old experiment  /home/u/dim     3d ago  │ │
│                                   │   │ │ [Restore] [Open] [Delete]               │ │
│                                   │   │ └─────────────────────────────────────────┘ │
└───────────────────────────────────┘   │ ┌─────────────────────────────────────────┐ │
                                        │ │ Closed probe   /home/u/dim     1w ago   │ │
                                        │ │ closed in this daemon                   │ │
                                        │ │ [Restore] [Delete]                      │ │
                                        │ └─────────────────────────────────────────┘ │
                                        │ 2 archived entries are not available here   │
                                        │ [Remove unavailable]  [Delete all archived] │
                                        └─────────────────────────────────────────────┘

        ⊘ Archive (row hover or focus)   Restore unhides · Open unhides and navigates
```

**What does not change.** Session history, `session.summaries`, `session.catalog`, `session.close`, `session.delete`'s
own contract, titles and previews, and the store's format. Archiving keeps the Session open with its branches, queued
input and leases, and writes no Timeline fact, so nothing in model context changes. Deleting a hidden leader Session
still ends its Team, because that is the delete contract and not a client decision; the confirmation names the
archived targets only.

**Out of scope.** An archive in the TUI or CLI; a daemon-side archive or catalog filter (#279); migrating the legacy
TypeScript Web's archive list, which is separate browser storage this client never reads; hiding by creation origin;
bulk archive by workspace.

**Verification.** Archive one Session, reload the page, restart the daemon on the same address: the row is still
hidden and its history is intact after Restore. Serve two entries (two ports) and check that each keeps its own list.
Hide every Session of one workspace: the workspace leaves the sidebar and stays in the archived page's workspace
filter, where search and that filter still find its rows. Cancel and confirm both delete actions. Refuse a running
Session. Close a hidden Session from another client and check that it stays a row with the closed state rather than
becoming unavailable; a still-hidden Session stays hidden after a daemon restart, and after Restore it returns to the
sidebar. Let the listing stay pending or fail, including on refresh, and check that the page claims no unavailable
entries and cannot remove markers. Delete a hidden Session from another
client so its marker becomes unavailable, then check that Delete all archived skips it and that a failure (an in-use
target, or a lost reply) is reported while the remaining targets are deleted and the rows that are not hidden are
untouched. Render the sidebar row action and the page in desktop and compact layouts; the page's states get a
`web/tests/settings-archive.mjs` render test beside the existing settings pages, and the flows above are browser checks
against a running entry.

### 4.5 Sending during a run

A draft typed while the shown line runs goes into that run or waits for the next
one. This is the TUI's choice ([CLI commands](cli-commands.md#queued-messages)),
made for the Web instead of the CLI: the Web workspace is its own client, and
whoever signs in from this browser gets this browser's default rather than the
one in the CLI home. As in the TUI the default is `steer`; only a saved `queue`
switches it, so a missing or unknown stored value means `steer`.

| Item | Contract |
| --- | --- |
| Default | `steer`: Enter submits the draft into the running turn at its next boundary. The alternate action holds it for the next turn. With `queue` the two swap |
| Running toolbar | Stop and the default send action stay directly accessible on one row. The main Send button uses the same up-arrow as when idle, regardless of the send mode. A separate menu trigger beside it opens the other actions without sending or stopping. Escape dismisses it without changing the draft |
| Stop | Sent as its own request, not through the composer's busy state: the draft stays editable while the stop is out, and an upload in flight does not take the button away. It reads `Stopping…` from the moment it is pressed and while the line reports that it is stopping |
| Alternate action | The first menu item is labelled with the other mode. Choosing it submits the same text and attachments once through `session.submit {mode}` without changing the default |
| Interrupt and send now | `Ctrl+Enter` (`⌘+Enter` on macOS), or the second menu item. It withdraws every held message of the shown line oldest first (`session.input.withdraw`), waits for each reply, stops the run (`session.stop`), and submits the combined draft once that reply arrives. The withdrawals reach the session before the stop, and the submit only after it, because a submit written before the last interrupt cannot start a run after it |
| Combined draft | The recalled messages in queue order, then the draft that was typed, each message keeping its own content in the order it was written: a text run stays where it stood and an image keeps the place it held between text runs, as the TUI's inline token does. Recalled text goes ahead of the typed text through the same separator rule the TUI uses: a newline before a recalled message when the draft there does not end a line, one between two adjacent text blocks, and one after the message when typed text follows |
| Recalled images | A recalled message's stored images keep the draft offset they stood at and are sent with it as their existing file references, the text around them split at that offset; the draft's own pasted or dropped files are uploaded as usual and follow. Editing the draft moves an image with the text it stood between, and an inserted `@` file is linked within the run of text it belongs to, so a link never straddles an image. A recalled message goes in as one insertion, so an image already in the draft moves with the words it stood between, and an edit during a submit only moves offsets: the accepted message still recognizes the images it took, so text typed while it is out goes out without them. Images at one offset are ordered by the gesture that recalled them: a later gesture's images come first in queue order, so an image-only message takes its place ahead of an image-only draft, while an image ending an earlier message of the same gesture keeps its place ahead of the next one |
| Failed stop | Nothing is submitted: the whole combined draft stays in the composer with the reason, and the withdrawals that already went are not repeated |
| Failed withdrawal | The gesture stops where it is: no later message is withdrawn and the run is not stopped, and the messages recalled so far stay in the composer with the reason |
| Moved centre | The gesture belongs to the line it started on, and it finishes there: the recalled draft is that line's, so a centre that moved mid-gesture neither abandons the submit nor loses the stop. Nothing is written to the line the centre moved to |
| Guards | An empty draft with nothing held is a no-op. A run that already took every held message, with no draft behind them, stops nothing: the composer says the message was adopted, as Remove does. While that stop is out, no other action sends anything and the ordinary Stop is unavailable, because the gesture owns that stop; a second trigger sends no second stop: one reply decides one submit. A command or `@` menu open takes `Ctrl+Enter` as Enter itself, and text composition (IME) never reaches the gesture |
| Destination | In React, a Steer appears in the transcript on `input/applied`, with a pending label on that row until `input/consumed`. A held Queue input appears in the queue strip. Neither destination needs a separate toast |
| Preference | `Appearance` → `Send during a run`, saved in this browser beside the theme and font size, applying immediately. Browser storage that refuses the write keeps the choice for this page and says it will not survive a reload |

An idle line always submits as `queue`, whatever the default: the mode decides
which of a run's two destinations a draft takes, and an idle line has only one.

The React queue strip above the composer lists only held operator Queue inputs,
not Steer inputs or inputs that have already been applied. A held message is not
duplicated in the transcript. A Steer awaiting consumption has no withdrawal
or conversion action, as in the [TUI](cli-commands.md#queue-strip). The strip
starts collapsed behind a count chip and disappears when the queue is empty.
Expanding it shows each message preview and its available actions. These actions
need a live line: a line that has ended offers none, as it offers no composer.
Outline, Return to latest and live retry use the same chip styling; approvals
and questions keep their own prompts.

```text
┌──────────────────────────────────────────────────────────┐
│ Timeline: the run in flight                              │
│                                                          │
│ [≡ Queued messages 2 ▾]  ←  click or press Enter          │
│   When expanded:                                         │
│   1  run the linter                     [Steer] [Remove] │
│   2  then fix the warnings              [Remove]         │
├──────────────────────────────────────────────────────────┤
│ and then commit                                          │
│ [Attach] [Permission] [Model]             [Stop] [↑] [▾] │
└──────────────────────────────────────────────────────────┘
```

Verification is the existing Web tests: `web/tests/chat-input.mjs` drives the
default and alternate modes, the preference's effect on both, the recall order
and the single submit of `Ctrl+Enter`, the reply order and single stop of a
delayed withdrawal with an empty draft, a failed stop that keeps the draft, a
message the run already adopted, recalled images in their own order, and an idle
submit. The preference's own storage is `web/src/stores/composer.test.mjs`. The
React composer is checked by `web/src/react/composer-send-now.test.ts`: a
withdrawal that fails from the send menu, a queue the run already took, a slash
draft the gesture sends as a message, the stopping state, Escape leaving the
draft intact, and the alternate send leaving the default unchanged. The held
notice leaves with the message. `web/src/projection.test.ts` holds the withdrawn
message leaving no row and a consumed one settling at its turn end. The flows
against a running entry are browser checks with an offline model that takes a
while to answer.

### 4.6 New Session model

The new-Session page starts with a message composer. Its toolbar holds the
workspace, model and Send controls. Send creates a Session in the selected
workspace, submits the first message to its root branch, then opens it. A send
failure keeps the draft; retrying the same message after creation reuses both
the Session and the submission ID.

The new-Session page shows the model the Session would adopt, read from
`session.model.preview` for the chosen directory (§2.5). It replaces the earlier
saved-scope `provider.selection` read: that read returns only the saved default
for one scope, so a user default, automatic fallback or Agent profile reached
creation without being shown. The preview resolves through creation's own model
owner, so the composer and `session.create` agree for unchanged configuration.
The concrete model is named through the existing exact-model discovery
(`provider.models.query` for that `{providerId, modelId}`); when that lookup
finds no name, the model ID itself is shown.

Following defaults and choosing are separate. Following sends no `model` in
`session.create`; a model chosen here is that new Session's `model` only and
never writes `provider.select`. The menu offers the way back, and that row names
the model following restores, not the choice it clears. The composer
distinguishes a pending resolution, a retryable failure and no usable model
instead of naming all of them the default model, and a failure keeps its own
label and a Retry. The
preview is re-read when the directory changes and when the connection reattaches
after a reconnect. A reply for an earlier directory is discarded, and a re-read
never replaces a chosen model. After creation the attached Session's adopted
configuration is authoritative: a preview is not a reservation against
concurrent configuration changes.

```text
+---------------------------------------------+
| Send a message...                           |
| [Workspace v] [Model name v]          [Send] |
+---------------------------------------------+
Model menu:
  (*) Follow defaults - Model name
  ( ) Another model
```

The new-session composer accepts local files by drop or the attachment picker.
Files stay in the draft until Send creates the Session and uploads them through
the [Session file HTTP API](#session-file-http-api). The first message may contain
only attachments. A failed upload or submission keeps the draft available for retry.

`web/tests/new-session-model.mjs` drives these composer and menu states, and
`crates/dim-app-server/tests/transport_flow/web_entry.rs` holds the entry's
authority over the read.

## 5. Build and release

`cargo build`, `./dev` and the CI workspace build need neither Node nor npm: the frontend is not part of the App Server crate unless `--features embedded-web` is given. The PR check builds the frontend once with `scripts/stage-web.mjs` (which type-checks `web/` through `vue-tsc`), and the release workflow runs the same script in its assembly job, so the frontend is built once per release, not once per platform. `collect-release.mjs` takes its `release-web` directory beside the six platform directories, adds `dimcode-web` to the wrapper's optional dependencies, and `publish-npm.mjs` and `check-native.mjs` expect its npm package and native archive ([release packaging](../release/README.md)).

## 6. Open questions

| # | Question | Proposal |
| --- | --- | --- |
| Q1 | Model selection needs the model list, which only management methods return | Decided: serve `provider.list`, `provider.catalog`, `provider.selection` and `account.providers` read-only on the web entry (§2.5) |
| Q2 | Settings pages (providers, MCP, skills) are management | Decided: serve an explicit settings allowlist on the authenticated local Web entry (§4.3); paired RemoteGateway devices remain Session-only |
| Q3 | A browser-local archive list is scoped by storage origin, so a daemon that comes back on another port starts with an empty list, and two homes served one after another on the same address share the key | Decided for now: no daemon identity is added for a browser-owned list (#279). Markers the current daemon does not store are reported as unavailable with a browser-only cleanup, so a foreign or unreachable list is visible instead of hiding Sessions. A stable per-home identity would be a protocol addition owned by the App Server and must be raised there, not decided in the browser |

### React workspace

The browser workspace uses React 19 and HeroUI v3 with
Vite, TypeScript, Tailwind CSS v4, and the static `dimcode-web` distribution
in §2.4 and §5. HeroUI would supply controls and overlays such as menus,
dialogs, and the compact sidebar drawer. Dim's existing surface colors,
typography and theme controls carry over to HeroUI. The theme control offers
Light and Dark. Light mode uses white and
neutral grays, dark mode uses near black and neutral grays, and Dim's accent
marks actions, focus and selection.
The [Web entry protocol](#25-protocol-on-the-entry) remains the client boundary.
The browser continues to use the same routes, App Server operations, and
browser-local preferences described in §4.

```text
Workspace     [+] | Current Session title             | Lines / extensions
                  | User message                      |
                  | --- Reasoning · Duration > ---   |
                  | Execution summary >              |
                  | Assistant reply                   |
                  |            Outline  Jump to latest|
                  | Queue / approval / question       |
                  | Composer                          |
Compact: sidebar drawer and on-demand detail panel
```

```text
Dim                     [×] [+]
[Search sessions]     [Filters]
v workspace                 [+]
  Current session
  Another session
  Show older sessions
...
Archived sessions
```

In the compact drawer, the workspace list scrolls between the search controls
and the archive entry.

The Web workspace uses one React timeline for the main chat and Lines.
It uses the existing event projection and history model, with
pure formatting and grouping logic reused where it can be imported without
Vue. This replaces the Web host's dependency on the Vue timeline components.
The Vue `@dimcode/chat-ui` package keeps its desktop contract and publication
scope (#1839). The browser build starts directly from the React entry.
The shared stores use standalone reactivity primitives. The React build
checks its emitted chunks for Vue components, the Vue renderer, Vue I18n
and Pinia.

The sidebar groups Sessions by workspace. Each row shows its title, a distinct
preview when available, and whether it is running. Search matches a workspace
name, path, title, or preview and reveals groups with matching Sessions.
Clearing search restores the saved group expansion. Collapsing a group hides
all its session rows, including the open one, and leaves the session count and
any running indicator in the header. Reopening restores the rows already
revealed with Show older sessions. Expand and collapse slide the child rows
under the fixed heading and honor reduced motion. The filter can show running
Sessions only. The list uses the browser's saved sort by activity or creation.
The desktop sidebar can be resized by dragging its edge or using arrow keys
on the separator. The workspace shows one Session at a time. Selecting a
Session in the sidebar, following a Session link, or using browser history
replaces the current conversation without stopping any running Session.
Drafts and scroll positions belong to the current Session view, not the sidebar.
Settings and Archived sessions are in the sidebar footer, below the scrollable
Session List. In the narrow layout, selecting either closes the sidebar drawer.

The desktop directory and conversation have aligned title bars. The directory
header holds New session; when the sidebar is collapsed or becomes a drawer,
the conversation header also makes that action available. The active row uses
a tinted background distinct from hover. The transcript and composer share a
centered column, with user messages aligned to its trailing edge.

```text
Dim       [Hide] [New]  |  Session title
-----------------------+---------------------------------------
[Search]      [Filter] |           [User message]
Workspace              |     Assistant reply
  Selected Session     |
                       |     [ Composer                 Send ]
Archived / Settings    |
```

Reasoning and consecutive tool calls have separate disclosures. The reasoning
row shows an excerpt and elapsed time when available. The tool group shows
counts by operation. Expanding it pushes subsequent messages down and reveals compact rows in timeline order
with the operation and its target. A leading icon distinguishes reasoning,
tool categories and mixed groups without hovering; the trailing chevron is the
disclosure indicator. Open an individual row to see its input, output, images or diff.

```text
[brain] Inspect the workspace · 4 seconds >
[hammer] Ran 1 search, ran 1 command, read 1 file v
  | [search]   Search source
  | [terminal] Run git status --short
  | [eye]      Read src/workspace.ts    L12-27
```

The queue chip sits above the composer with a gap between them. When expanded,
three complete rows fit in the queue viewport, or two on short displays. Additional rows
scroll within the queue. Pending approvals and questions remain actionable
beside the composer. An approval's details scroll independently of its
decision buttons, which stay visible below them.
Wide output such as images and diffs can use the wider content area.

Initial conversation loading shows a centered indicator in the transcript area,
not above the composer. It respects reduced-motion preferences. Loading earlier
messages and retrying a failed read keep their existing controls.

```text
             ( Dim )
       Loading conversation…

       [ Composer           ]
```

The composer stays outside the scroll viewport. An outline next to it lists
loaded user messages and jumps to their location in the current line. The Web
uses TanStack Virtual with stable row keys to keep the visible row in place
when older history arrives. Incoming output follows the end while the reader
is there. When the reader scrolls away, a jump-to-latest action becomes
available. It returns to the end and resumes following. Expansion and switches
between branches of the current Session preserve the reader's position. The outline, execution summary,
and jump action are all keyboard accessible. A model retry in flight shows the
attempt it waits for and its countdown, and the words behind a failure are one
control away instead of lost. The extension menu opens a panel
beside the conversation and follows the [extension binding contract](client-ui-extensions.md).
Its panel is dismissed by Escape, and a directory that failed to read offers
Retry where it says so; a panel that declares methods is only offered where the
connection serves `session.methods`, which is read once and never guessed.

The workspace header opens Settings. The active section has its own URL and
stays highlighted in the Settings navigation. A section with an unsaved draft
asks for confirmation before leaving.

```text
[Account]  [Appearance]  [Agent]  [Providers]  [Modality]  [MCP]  [Plugins]  [Skills]  [Permissions]
[Scheduled tasks]  [Archived sessions]  [Diagnostics*]
Diagnostics
  Server version       ...
  Protocol             ...
  [Refresh diagnostics]
  Model request recording
  [ ] Record model requests and responses
  [Save recording settings]
```

Exercise the
supported Web flows in §4 against a disposable App Server home, including
streaming, history paging and reading-position retention, draft retention
through approval and question prompts, queued inputs, keyboard navigation,
reconnection, and light and dark appearance at desktop and compact widths.
Verify that both the packaged static build and `embedded-web` serve the
frontend under the existing [Web entry CSP](#23-http-surface).

## 7. Rule check

| Rule | How this document complies |
| --- | --- |
| §1 Capability and App Server boundary | WebEntry is App Server process code, not a Capability; Transport, Connection and Rpc gain only the `entry: Web` record and its method filter |
| §4.1, §4.9 Timeline writes | WebEntry writes no Timeline event; web calls reach Session owners exactly like local calls |
| §4.3 Before callbacks | No check at a Session entry; only the HTTP upgrade is authenticated |
| §4.7 Public events and services | The browser uses protocol v4 Session methods and notifications, and the explicit typed settings methods of existing owners |
| §4.9 Timeline and browser-owned state | The archive list is browser display state, beside the layout and appearance keys: it stores Session ids only, writes no event and is never read by the daemon |
| ADR 002 D1 Scope | Process-scoped: one entry per daemon |
| ADR 002 D4 Configuration | No configuration is persisted in phase 1; the port is a `web.open` parameter |
| ADR 002 D5 Language-neutral contracts | The HTTP surface and `web.*` methods are given in neutral form above |

## 8. Requirements raised to mechanism owners

Settings parity raises these requirements to the existing owners. Browser-only
defaults or copied credentials cannot substitute for owner behavior.

| Owner | Problem and why existing mechanisms do not suffice | Required capability and ordering |
| --- | --- | --- |
| [Modality](plugins/Modality.md) | Model capability declarations do not select or execute image generation, editing, enhancement or understanding tasks | Typed per-operation defaults with owner-computed options, effective automatic resolution and actionable reasons; `modality.capabilities`/`modality.configure` consumed by task dispatch; save persists before success; exactly those two methods admitted on the Web entry. Understanding's Session consumer is the Agent/Prompt requirement in Modality §9.4. |
| MCP | User and project sources have independent revisions, and safe projections deliberately hide credentials | `mcp.move` reads the complete entry internally, checks both source revisions, keeps withheld values in the user-scope `mcp-secrets` overlay instead of `.mcp.json`, starts a project destination disabled, and reports a partial move as an error recovered by direction (remove destination and retry, or remove source); exactly `mcp.move` is admitted for the control. |

Archive raises no requirement (§4.4): [#279](https://github.com/arcships/dim/issues/279) decided it is a client-local
hidden list over `session.summaries`, `session.close` and `session.delete`, so the catalog, the stored Session record
and the storage format stay as they are and no owner adds an archive field or method. The earlier requirement that the
Session catalog carry a durable archive classification is withdrawn.

Legacy permission patterns and tracing behavior do not override the current
[command-rule design](appserver/permission-command-rules.md) or accepted ADR 016;
the Permissions page follows
[§10.1](appserver/permission-command-rules.md#101-legacy-rule-kinds). A change to
either contract requires separate design alignment.

## Client UI extensions

The [client UI contract](client-ui-extensions.md) owns the manifest, mount
boundary, bound capabilities and resource semantics. The Web adapter adds the
exact read method `ui.extensions.list` to its management allowlist and subscribes
to `ui.extensions.changed` on the reliable control channel before hello completes.
It reads the directory after hello and refreshes on each invalidation; reconnect
clears stale directory and panel state before binding again.

Authenticated resource routes share this listener:

| Route | Owner |
| --- | --- |
| `/api/ui/extensions/{generation}/{path}` | UiExtensions snapshot |
| `/api/ui/sessions/{sessionId}/resources/{id}` | Session UiResources |

These routes stay the Web host's byte-stream entry; `ui.extensions.read` is not
on the Web entry's management allowlist, so a browser reads both kinds of
resources through these routes, while a client without a byte-stream entry uses
the protocol page reads ([client UI extensions §6](client-ui-extensions.md#6-静态与动态资源)).
`session.ui.resources.read` is an ordinary Session method and is therefore
served to the entry as well, but the Web host keeps the HTTP route for its byte
stream.

Both routes preserve Host checking and cookies, reject an explicit foreign
Origin or cross-site fetch, and allow same-origin GET without an Origin header.
There is no resource SPA fallback. MIME and `nosniff` remain explicit; CSP and
CORS are unchanged. Snapshot replies use private revalidation and ETags; Session
files use private no-store. GET supports a single byte range, including suffix
and open-ended ranges. HEAD ignores Range. Unsatisfiable ranges return 416 and
the total length; multiple ranges and unknown units return the full file.
Bounded producers apply backpressure and release file reads on disconnect or
owner withdrawal. Active content from Session files is downloaded as octet-stream.

The workspace places the selected extension beside the transcript and binds it
to the branch shown in the conversation.
The UI store persists only its stable selection and existing size. Each panel
component owns its ShadowRoot and mount lifetime; the connection store owns
catalog synchronization and the chat store owns Session activity. Compact mode
uses a native modal dialog with a host-owned close button, Escape handling and
focus restoration. Panel keyboard events stay within the panel.

The extension menu checks placement, declared capabilities and discovered
Session methods before selection. Unavailable entries stay visible with their
reason and cannot be selected. Session methods are refreshed when the binding
or directory changes and when the menu gains focus; mounting rechecks them.

```text
Extensions:
  Activity
  Preview — Unavailable method: session.preview.open [disabled]
Wide:    [Conversation] | [Extension title] [Close]
                       | [Plugin ShadowRoot]
Compact: [Modal title] [Close]
         [Plugin ShadowRoot]
```

## Session file HTTP API

`POST /api/sessions/{sessionId}/files` accepts one `multipart/form-data` field
named `file`; `?image=true` requests image recognition. It requires the Web cookie
and an admitted same-origin header. The entry streams into a private temporary
directory, then invokes [Attachments import](plugins/Attachments.md#file-import-and-read)
with the received path. The reply is the attachment import reply.

The raw file limit is 16 MiB, the multipart body limit 17 MiB, and a site admits
four concurrent uploads. Each body chunk has a 30-second timeout; the complete
operation has a 120-second deadline. Completion, failure and request cancellation
drop the temporary directory. Native-store uploads use the owner-only directory
`<database>.web-uploads`; WebEntry holds its exclusive lock and removes abandoned
`upload-*` entries before admitting requests. The server selects staging names. Client-provided
paths never enter this API. Direct Web RPC path import is rejected.

`GET /api/sessions/{sessionId}/files/{fileId}` requires the Web cookie and checks
an Origin header when supplied. Session files checks ownership before a bounded
stream is returned. Missing or foreign files return 404; responses are private
and not cached. The image content type is sniffed from the stored bytes.

The composer retains browser `File` objects and object-URL previews until the
submission is accepted. It displays upload progress, then submits returned image references.
Failures retain the draft; removing an image, accepting a submission and unmounting
release its preview URL. User and tool images in live or restored history use the
authenticated file endpoint.

### Reply image gallery

The final answer shows a lazy-loaded thumbnail strip for local image links and
image embeds in the answer. If there are none, it tries inline code paths, then
file-backed tool images from the turn. Workspace `read` results stay in tool
details rather than becoming fallback reply thumbnails. Each source deduplicates
by URL; inline code also omits bare filenames already represented by a path.
Clicking any thumbnail opens the shared image
preview at that image, without opening the work disclosure. The answer's
copy-path controls remain unchanged. The shared preview fits the full image
within the available space on open, on image switch and on reset. The image
viewport can be panned only after zooming in; the toolbar stays fixed.

`GET /api/sessions/{sessionId}/workspace-image?path=…` is a separate Web-only
read. It requires the Web cookie and checks Origin as the Session file reader
does. It resolves relative paths against the Session's workspace and accepts
absolute paths only beneath that same workspace. It refuses parent traversal,
symlinks below the workspace root, non-regular files, files above 16 MiB and
anything not identified by its bytes as PNG, JPEG, GIF or WebP. It fails closed
on platforms without the descriptor-relative workspace reader. Responses are
private and not cached. This read neither imports a path into Session storage
nor grants access to other local files.

### Modality file HTTP API

`POST /api/modality/tasks` accepts multipart with a first `request` JSON field
(up to 64 KiB), followed by up to 20 `file` fields with names and media types.
The JSON uses [Modality task submit](plugins/Modality.md) parameters and cannot
supply `files`. File data totals at most 100 MiB; the HTTP body limit is 101 MiB.
Cookie/origin checks, four shared upload slots, staging cleanup and deadlines
follow the Session upload contract. WebEntry supplies its staged paths to
`modality.task.submit`; success means Modality has imported them into task storage.

`POST /api/sessions/{sessionId}/modality-results` takes `{task_id, name}`. WebEntry
asks `modality.task.export` for that task-owned source and passes it to Attachments
import. Its reply is the Session attachment reply; task retention can subsequently
remove the task without invalidating the Session file. Session size and image
admission limits apply to this transfer.

Authenticated Web RPC additionally serves `modality.task.status/list/wait/cancel/result`.
Task submission and source-path export are reached through the HTTP operations.
