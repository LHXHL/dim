# Release packaging

The main PR checks use self-hosted runners; the separate code-layout workflow uses GitHub-hosted runners. Release jobs use the [runner matrix](#runner-setup). npm trusted publication and dist-tag writes run on GitHub-hosted Ubuntu. The [project release skill](../../.agents/skills/dim-release/SKILL.md) covers version preparation, PRs, tags, draft inspection and recovery. [Rust alpha release](alpha.html) covers the alpha channels and local publication alternative (Chinese).

The source, including the Dim account plugin, uses MIT. An account-enabled distribution differs from the API-key one only by the OAuth client IDs compiled in from repository secrets.

The Linux executable is also planned as an OCI image. [Container image release](docker-image.md) (Draft) designs its content, volumes, client shapes, image workflow and security boundary; it repackages the archives above rather than rebuilding them. No image is published yet.

## Release skills

Both skills live in this repository and travel with its release workflow. Use the requested stage explicitly:

| Request | Skill | Result |
| --- | --- | --- |
| Prepare the release PR for the next alpha | [dim-release](../../.agents/skills/dim-release/SKILL.md) | The version commit on one PR into `main`; no merge/tag/build/publication |
| Dispatch a release from `main`, build its GitHub draft, or publish its npm packages | [dim-release](../../.agents/skills/dim-release/SKILL.md) | The authorized CI stage, using the version the merged PR committed and the original archives |
| Choose the alpha route, or explicitly build/publish on a local Mac | [dim-alpha-release](../../skills/dim-alpha-release/SKILL.md) | CI by default; the local command only when that route is requested |

Example agent requests:

```text
Use $dim-release to prepare the next alpha release PR. Select an unused version,
commit the metadata, and run its consistency checks. Do not sync the provider
catalog, merge, dispatch a build, tag or publish.

Use $dim-release to dispatch and build a GitHub prerelease draft from main at
the version the merged release PR committed. Inspect the artifacts and stop
before publishing it or npm.

Use $dim-release to publish the existing GitHub prerelease vX.Y.Z-alpha.N to npm.
Use its original packages and the configured OIDC workflow; do not rebuild them.

Use $dim-alpha-release for a local Mac dry run only. Build and validate the alpha;
do not publish to npm or create GitHub tags/Releases.
```

If an agent does not list a skill, ask it to read the linked repository `SKILL.md` by path. An explicit end-to-end publication request can authorize the complete workflow; a preparation or review request does not. Existing authorization does not need to be requested again at each stage.

## Nightly curl channel

Install or upgrade the standalone `dim-nightly` on macOS or GNU/Linux (arm64 or x64, with curl, tar and jq):

```sh
curl -fsSL https://raw.githubusercontent.com/arcships/dim/main/scripts/install-nightly.sh | sh
```

Run `dim-nightly` from `~/.local/bin`. Installation and upgrades also offer `dimn` as a shortcut. If the shortcut is unavailable or its name is already taken, the installer leaves it alone and `dim-nightly` remains ready to use. The installer leaves npm installations alone and keeps each payload under `${XDG_DATA_HOME:-~/.local/share}/dim-nightly`. The CLI defaults to `~/.dimcode-nightly`. The release environment needs the same build-time account settings as the alpha native builds. Restrict nightly tag creation and manual publication to trusted maintainers. If deployment filters are enabled, allow both `main` and the nightly tag pattern in `release-build`. Rolling assets require a mutable GitHub prerelease.

Nightly (`X.Y.Z-nightly.N`) and npm alpha (`X.Y.Z-alpha.N`) number releases independently. Start a nightly without a version PR in either of two ways:

- Push a new `vX.Y.Z-nightly.N` tag at the current `main` head.
- In Actions, open **Publish curl nightly → Run workflow**, select `main`, and enter an unused `vX.Y.Z-nightly.N` tag. Leave `source` empty to build the dispatched `main` commit or enter the full SHA of an ancestor to build an older commit. The run reserves the tag at the chosen source before starting any platform builds. Dispatches off `main` and attempts to reuse a tag are rejected. Creating the tag must not start a second run.

Both entry points use the version tag to identify the exact build source. The serialized publish job uses the current `main` publisher and publishes the tagged build's archives and source SHA. Use dispatch for older commits: pushing a tag at a historical commit can start the workflow from that commit, bypassing the current publisher. Let any already-started runs using the legacy publisher finish before the first release under the one-version policy. Check the tag and source, then build and pack macOS and GNU/Linux x64 and arm64 in parallel. On each native runner, run only the packaged CLI's `--version` and compare it with the tag. Publish only when all four archives and their SHA-256 checksums are present; do not publish to npm or GHCR.

Use a separate nightly workflow and concurrency group. Publish to one rolling GitHub prerelease at `releases/tag/Nightly`, not a Release per version. `Nightly` is the channel entry, not a build trigger or a source identifier. Never mark it Latest or modify alpha releases, tags, assets or npm dist-tags.

Run the platform matrix with `fail-fast: true`. On the first platform failure, cancel remaining builds and skip publication and pruning. Do not retry a failed step or run; the tag remains reserved and the next requested release gets a new number. The nightly workflow does not rerun PR/main lint, workspace tests or E2E suites. Test installer upgrades, checksum failures and retention when changing those mechanisms, not before each nightly.

Updates stay within the installation's channel. The npm alpha client keeps checking npm. The nightly client does not check npm; users rerun the same curl installer to upgrade. The installer reads the promoted version from the rolling release and verifies that version's platform archive before switching the nightly installation. If an asset returns HTTP 404 during a promotion, the installer refreshes release metadata and retries the selected set once. A checksum failure is not retried and leaves the installed version in place. If either channel is unavailable, it does not fall back to the other.

Serve `scripts/install-nightly.sh` from `main`. Give archives and checksums version-specific names. Serialize publication: upload the complete set before updating the advertised version, never promote an older build over a newer one, and prune only obsolete nightly assets after promotion. Keep only the latest complete nightly version on the rolling release, and retain source tags for all builds, including pruned builds. The [nightly release skill](../../.agents/skills/publishing-dim-nightlies/SKILL.md) covers preparation and publication.

## Version preparation

The npm alpha release starts from a release PR into `main` that commits the `X.Y.Z-alpha.N` the release will publish. The release PR selects that version and writes it into the product fields below, so `main` carries the released number at the commit the release builds and tags. All eight npm packages and the executable use the same version; the Git tag adds a leading `v`.

For the next alpha, inspect registry versions across `dimcode-alpha`, `dimcode-web`, the six platform packages and legacy `dimcode`, plus reserved remote tags/GitHub Releases and open release PRs. Continue an existing PR for the same preparation task; otherwise increment the highest reserved alpha numerically. A partial publication reserves its version too. Do not infer availability from the checkout's version or a dist-tag alone. Reuse the matching release version and original archives for a CI retry instead of allocating another number. Keep the existing legacy-beta compatibility guard. Two concurrent release PRs can choose the same number: the first tag wins, and the second must be re-prepared to the next alpha.

The release PR carries one commit, which synchronizes:

| File | Fields |
| --- | --- |
| `Cargo.toml` | `[workspace.package].version` |
| `Cargo.lock` | Generated versions of packages inheriting the workspace version; refresh with Cargo metadata |
| `npm/package.json` | `version` and every exact `optionalDependencies` version |
| `runtime/package.json` | `version` |
| `runtime/package-lock.json` | Root `version` and `packages[""].version` |

Explicitly versioned crates such as `dim-agent-types` keep their own version. The npm source template keeps the name `dimcode` and the `dim`/`dimcode` bins: collection selects `dimcode-alpha`/`dima` for an alpha. Do not change Node/Rutis versions or unrelated dependencies as part of the product bump. Refresh `Cargo.lock` with `cargo metadata --format-version 1`, which resolves and rewrites the workspace versions; `--no-deps` skips resolution, leaves the lock stale, and then makes a `--locked` build fail. The skill provides executable consistency checks; metadata-only preparation needs no release build.

```text
release PR (version commit) -> required CI -> merge into main
           -> dispatch release.yml from main -> preflight compares the allocated version
              with the committed one -> build that main commit -> inspect GitHub draft
           -> authorized publication
```

The dispatch from `main` refuses before building unless the version it allocates equals the version committed on that `main` commit. It names two remedies: merge the release PR, or, for recovery, dispatch with `-f tag=vVERSION`. The check is unnecessary for an already-tagged or published version, because the allocator adds one to the highest alpha that is tagged or on npm.

The local Mac route differs: `publish-alpha.mjs` selects a version and temporarily updates these product fields, then restores them without committing. Do not use it to prepare a CI release PR. Source changes after tagging need a new version and tag; existing tags and published package bytes are immutable.

## Upgrade compatibility

The Timeline property-query change in [#1286](https://github.com/arcships/dim/pull/1286) breaks the plugin `timeline.query` request and reply shapes. Plugins using it require a host build containing #1286 and the matching `dimcode/plugin` declarations. Older released hosts do not implement this contract; a build's version label is the `vX.Y.Z-alpha.N` release it follows, and a build the release flow did not produce also names its commit, as `X.Y.Z-alpha.N-source+0123abcd`. Migrate requests to `query`/`page` and replies to `result`/`next` using the [query contract](../design/timeline-property-query.md#2-查询接口). There is no legacy-shape fallback or independently negotiated query version. Upgrade the host and plugins together. The same change upgrades native storage to v36; older binaries refuse the upgraded store.

[#2622](https://github.com/arcships/dim/pull/2622) removes the legacy `timelineStore.readPage` and `timelineStore.readSegments` methods that shipped in `dimcode-alpha@0.1.0-alpha.32`; see [Timeline store read compatibility](#timeline-store-read-compatibility) for affected clients, paired host/SDK upgrade versions and migration steps.

Before replacing an older CLI and daemon, stop that daemon with `dimcode daemon stop` from the new build. A client of another build replaces the daemon on its own only while the daemon is idle; while other clients use it, the client keeps a daemon of its own protocol and says so, while a daemon of an older protocol (v3 and above) is left for that explicit stop: the client starts no Session on it and says so. The replacement `dimcode daemon stop` refuses daemons without `daemon.shutdown.completed` and leaves them running. Forced shutdown does not certify storage or plugin cleanup.

Account-enabled distributions use an executable built with the Dim account provider (`crates/dim-oauth`) through `ManagedProviderRow`. The public executable supports API-key providers and does not load the former TypeScript account package. Existing launchers must remove the old `dimcode --plugin-dir`, `--node` and `--js-runtime` arguments and use the account build when managed login is required; those arguments are rejected rather than falling back to a package. Embedding applications replace `ManagedPluginConfig` with the [typed provider hook](../../crates/dim-app-server/README.md#managed-provider-plugins).

The public host does not migrate or rewrite the account-owned `auth.json` when replacing the executable. Keep the same explicit home for the replacement account build; its provider owns reading the account format. The API-key-only executable leaves that account data in place but cannot supply its managed login or credentials. Existing Session TypeScript rows retain their separate App Server Node/runtime configuration; removing the embedded account runtime does not install a runtime for those rows.

Release cloning supplies its Git authentication header through process-local Git environment configuration, with shell tracing disabled. The credential is absent from Git arguments and is unset before checkout and build commands. The [CI trust model](#ci-trust-model) also applies to release jobs on shared hosts.

## Plugin configuration type compatibility

The `sessionScope.describe()` data face returns the owner's identity and configuration directly.
The exported `AgentConfigReply` type is removed without a compatibility alias.
Rust plugins use `AgentConfig`. TypeScript plugins replace imports of
`AgentConfigReply` with
`Awaited<ReturnType<Services['sessionScope']['describe']>>['agent']`, importing
`Services` from the same generated service declarations. The `agent` member is
the `AgentConfig` shape the retired reply carried.

The JSON fields remain `name`, `systemPrompt` and
`model: {providerId, modelId}`. Deserializing the Rust reply now uses
`AgentConfig`'s existing rules, which accept unknown fields; consumers must not
rely on the removed reply type's rejection of unknown fields. There is no
App Server protocol, event or persistence-format change.

## Method progress type compatibility

The progress callback a `dimcode/plugin` method handler receives returns
`Promise<void>`; its declaration was `() => void`. The host already supplies an
asynchronous callback, so `await progress(...)` and `progress(...).catch(...)`
now type-check, and no host build is required. The change breaks code that calls
an exported `MethodHandler` or `SessionMethodHandler` directly: a synchronous
argument such as `() => {}`, as a unit-test mock uses, fails with TS2345. Pass
`async () => {}` instead. Handlers registered through
`managementMethods.register` or `sessionMethods.register` receive the same
callback at runtime. Awaiting it orders the host's send attempts and does not
acknowledge client delivery; the App Server's progress allowance can drop a
notice while the call still resolves, whereas a frame over the rutis session's
transfer limit fails the call and rejects the promise. The
[authoring guide](../typescript-plugin-authoring.md#session-tools-and-client-methods)
states the callback's delivery and rejection behaviour. There is no App Server
protocol, event or persistence-format change.

## Branch opening hook compatibility

`BranchLifecycle.registerOpening` is removed from the `dimcode/plugin`
declarations and the runtime's dispatch surface, without a cross-language
replacement. A TypeScript plugin that registered an opening receipt fails
with TS2339; remove the call. `activated()` is not a replacement: it resolves
after the branch is published, too late to delay or refuse the opening.
Pre-publication opening receipts are Rust-only: an in-process Rust part
injects the branch-private `BranchOpening` key. The client protocol, events
and persistence format are unchanged.

## Timeline store read compatibility

`timelineStore.readPage` and `timelineStore.readSegments` — along with the
native Rust `TimelineStore::read`, `TimelineStore::read_page` and
`TimelineStore::read_segments` methods — are removed from `dimcode/plugin`
(`npm/plugin.d.ts`) and the `timelineStore` data face without a compatibility
alias ([#2622](https://github.com/arcships/dim/pull/2622),
[#2542](https://github.com/arcships/dim/issues/2542)). Both methods shipped in
`dimcode-alpha@0.1.0-alpha.32`.

**Affected clients and version pairing.** Only plugins built against
`dimcode-alpha@0.1.0-alpha.32` (or earlier `dimcode/plugin` declarations) that
call `timelineStore.readPage` or `timelineStore.readSegments`, and native Rust
callers of the removed trait methods, are affected. All in-repo callers,
fixtures and examples are migrated, `dim-electron` does not use
`timelineStore`, and no external downstream consumer is known. Because plugin
data faces carry no wire-version negotiation and the unified `query` / `trace`
/ `batchEnd` / `batchEndAt` surface already covers every read shape, the alpha
channel removes the superseded methods directly instead of keeping duplicate
read paths and wire handlers. Upgrade the host (`dimcode-alpha` releases after
`0.1.0-alpha.32`, or a source build containing #2622) and any plugin using
`timelineStore` (rebuilt against the matching `dimcode/plugin` declarations)
together. An `0.1.0-alpha.32` plugin calling either removed method on an
upgraded host fails at runtime because the method is absent from
`timelineStore` (and fails TypeScript compilation with TS2339 against the
updated declarations). There is no App Server client protocol, event or
persistence-format change.

**Migrating `readPage({ sessionId, branchId, after, limit, through })`.**
Validate `after` (when `after > 0`) and the frozen cutoff `through` with
`batchEnd`, extend the candidate endpoint `Math.min(after + limit, through)` to
its complete atomic batch with `batchEndAt`, query `[after + 1, end]` with
`select: { kind: 'events' }` (row queries require `page`), and verify
contiguous coverage of `after + 1..=end` before returning `end` as the next
cursor:

```ts
import type { BranchEvent, TimelineStore } from 'dimcode/plugin'

async function readPage(
  store: TimelineStore,
  sessionId: string,
  branchId: string,
  after: number,
  limit: number,
  through: number,
): Promise<{ events: BranchEvent[]; nextAfter: number }> {
  const key = { sessionId, branchId }
  const { sequence: head } = await store.head(key)
  if (after > through || through > head) throw new Error('future Timeline cursor')
  if (after > 0) await store.batchEnd({ ...key, sequence: after })
  await store.batchEnd({ ...key, sequence: through })
  if (through <= after || limit === 0) return { events: [], nextAfter: after }

  const target = Math.min(after + limit, through)
  const { sequence: end } = await store.batchEndAt({ ...key, sequence: target })
  if (end < target || end > through) throw new Error('invalid Timeline batch boundary')

  const reply = await store.query({
    scope: {
      key,
      through: end,
      segments: [{ branchId, from: after + 1, through: end, storedThrough: end, tail: [] }],
    },
    query: { select: { kind: 'events' } },
    page: { limit: end - after, after: null },
  })
  if (reply.result.kind !== 'events') throw new Error('expected events result')
  const rows = reply.result.events
  const expectedCount = end - after
  if (
    rows.length !== expectedCount
    || reply.next != null
    || rows.some((row, index) => {
      const expected = after + 1 + index
      return (
        row.position.branch_id !== branchId
        || Number(row.position.sequence) !== expected
        || Number(row.event.sequence) !== expected
      )
    })
  ) {
    throw new Error('Timeline read contains a sequence gap')
  }
  // Keep the same frozen `through` on subsequent pages, passing `after = nextAfter`.
  return { events: rows.map(row => row.event), nextAfter: end }
}
```

**Migrating `readSegments({ sessionId, segments })`.** To preserve the legacy
contract — branch and head validation (including for empty intervals), batch-end
validation on every nonempty segment endpoint, contiguous sequence coverage as
pages are assembled, and caller request order (including empty intervals or
repeated `branchId` entries) — validate and page each requested segment in
order:

```ts
import type { BranchEvent, TimelineStore } from 'dimcode/plugin'
import type { QueryCursor } from 'dimcode/branch-services.js'

async function readSegments(
  store: TimelineStore,
  sessionId: string,
  segments: { branchId: string; from: number; through: number }[],
  pageLimit = 256,
): Promise<BranchEvent[][]> {
  const out: BranchEvent[][] = []
  for (const seg of segments) {
    const key = { sessionId, branchId: seg.branchId }
    const { sequence: head } = await store.head(key)
    if (seg.through > head) throw new Error('future Timeline sequence')
    const start = Math.max(seg.from, 1)
    if (start > seg.through) {
      out.push([])
      continue
    }
    await store.batchEnd({ ...key, sequence: seg.through })

    const scope = {
      key,
      through: seg.through,
      segments: [{ branchId: seg.branchId, from: start, through: seg.through, storedThrough: seg.through, tail: [] }],
    }
    const events: BranchEvent[] = []
    let expected = start
    let cursor: QueryCursor | null = null
    do {
      const reply = await store.query({
        scope,
        query: { select: { kind: 'events' } },
        page: { limit: pageLimit, after: cursor },
      })
      if (reply.result.kind !== 'events') throw new Error('expected events result')
      for (const row of reply.result.events) {
        if (
          row.position.branch_id !== seg.branchId
          || Number(row.position.sequence) !== expected
          || Number(row.event.sequence) !== expected
        ) {
          throw new Error('Timeline read contains a sequence gap')
        }
        events.push(row.event)
        expected += 1
      }
      cursor = reply.next ?? null
    } while (cursor !== null)
    if (expected !== seg.through + 1) {
      throw new Error('Timeline read contains a sequence gap')
    }
    out.push(events)
  }
  return out
}
```

When reading one ordered chain of distinct ancestor-to-child segments as a
single event stream, callers may instead pass all segments together in
`TimelineReadScope.segments` in chain order and page across them with
`page: { limit, after: cursor }` (applying the same `head`, `batchEnd` and
contiguous-coverage checks when strict legacy parity is required); each
`QueryEvent` identifies its branch and sequence via
`position: { branch_id, sequence }`.

**Stored-record metadata (`trace` and `batchEnd`).** `query` returns
`BranchEvent` rows rather than `StoredTimelineEvent`. Callers that also need
the before-pipeline trace or atomic batch boundary fetch them on demand with
`store.trace({ sessionId, branchId, sequence: Number(event.sequence) })` and
`store.batchEndAt({ sessionId, branchId, sequence: Number(event.sequence) })`
(when scanning contiguous sequences, one `batchEndAt` reply applies to every
sequence up to that `batchEnd`). In-process Rust callers use the same
`TimelineStore` operations: `batch_end`, `batch_end_at`, `query` with
`QuerySelect::Events` and `QueryPage`, and `trace`.

## File access

Under `read-only` and `workspace-write`, a file tool read (`read`, `grep` or `glob`) whose
resolved path is outside the Session workspace, the platform's system roots, the Session's own
artifacts and any Session grant now asks for approval instead of running silently. A
non-interactive run (`exec`) answers that prompt with the ordinary denial and exits 3. The same
facts now deny, instead of ask, a write to a system root or a Session-owned artifact under
`workspace-write`. `full-access` is unchanged.

## Member-approval client compatibility

Upgrade the CLI, bundled Web workspace and ACP gateway together when enabling native member
approval forwarding. Older protocol-v3 clients can display `member_approval_allow` as an
ordinary tool request containing only an opaque route id. They do not retrieve or review the
original member action. Protocol-v3 compatibility alone does not guarantee that review UI;
use a client implementing `session.collaboration.approval.get` before approving member actions.
Updated clients disable Allow when the original action cannot be reviewed and keep Reject available.

## Runner setup

Production and preview use the organization’s existing self-hosted Linux x64, Windows x64 and Apple Silicon runners. GitHub-hosted machines provide the two ARM64 targets listed below and native Intel macOS acceptance.

| Target | Compiler | Package execution | Alpha LTO |
| --- | --- | --- | --- |
| macOS ARM64 | macOS ARM64 | macOS ARM64 | thin |
| macOS x64 | macOS ARM64, Rust target `x86_64-apple-darwin` | packaged CLI on GitHub `macos-15-intel` | fat |
| Linux ARM64 | GitHub `ubuntu-22.04-arm` | digest-pinned manylinux 2.28 arm64 container | thin |
| Linux x64 | Linux X64 | digest-pinned manylinux 2.28 x86-64 container | fat |
| Windows ARM64 | GitHub `windows-11-arm` with native MSVC and clang-cl | Windows ARM64 | fat |
| Windows x64 | Windows X64 with native MSVC and NASM | Windows X64 | fat |

Linux x64 also handles release preflight, Web assembly, GitHub Releases, npm verification and installation checks. Linux x64 jobs that run Docker select the existing `node-1` runner label. Container publication uses Docker Buildx and validates the published digest on both native Linux architectures. Provision Git, Rustup with the repository toolchain, Node/Go setup-action support and at least 15 GiB free per alpha builder. Linux release images need Bash, jq, curl, standard GNU tools and Docker access for container jobs. Jobs that call GitHub CLI provision a checksum-pinned binary in runner temporary storage when `gh` is missing. Windows needs Git Bash, Windows PowerShell, the Windows SDK and system tar. Apple Silicon needs Xcode command-line tools. Its native Node stages plugin dependencies with npm’s target CPU set to x64 for Intel packages. The two-job Cargo limit and per-target LTO settings apply equally to cold and warm builds.

Feature-branch alpha previews use test account settings, read-only repository permissions and run-scoped artifacts. Production builds, GitHub Release jobs and GHCR jobs receive their configured credentials and write permissions only where required.

Apple Silicon builders keep separate Cargo target directories for alpha previews, production alpha builds and nightlies outside the checkout. Keep those directories on the release runner's disk, budget space for both targets and evict them between jobs as needed. Artifacts and final package checks remain scoped to the current run. Rust distribution notices are generated once in Linux preflight. Linux builds keep their pinned manylinux 2.28 images and execute the CLI inside them.

The separate PR workflow uses self-hosted macOS ARM64, Windows x64, and Linux x64 runners. Register self-hosted runners with the [OS and architecture labels](https://docs.github.com/en/actions/how-tos/manage-runners/self-hosted-runners/use-in-a-workflow). A Linux x64 runner that carries workspace verification also has the `dim-verify` label and bubblewrap installed. The [CI trust model](#ci-trust-model) describes how sharing these hosts affects production releases.

The platform-independent `changes`, `scripts`, and `ci-ok` jobs are pinned to self-hosted Linux x64 runners so they do not claim macOS or Windows slots.

## GitHub workflows

`code-layout.yml` runs on changes to the layout tool, its tests/workflow,
`rust-toolchain.toml` or `.node-version`, and on manual dispatch. Hosted Ubuntu
and macOS arm64/x86-64 runners run the native fixture test; Windows uses hosted
`windows-2022` (x64) and `windows-11-arm` (ARM64) runners, with Python 3.13
provisioned explicitly. Both select the MSVC Rust host toolchain matching the
runner architecture and the version in `rust-toolchain.toml`. On manual
dispatch, after the fixture jobs pass, a five-target matrix builds, trains and
validates a real `dimcode` with the release LTO choice (thin for macOS ARM64 and
Linux ARM64, fat otherwise): Cargo capture and replay, native page-residency or
working-set sampling, the real TUI model picker, function ordering and
uninstrumented acceptance. Linux x64 runs that command inside the same
digest-pinned manylinux 2.28 container the release build uses, so this job and
the release job validate the same linker. The dispatch input `measure` adds
alternating measurements from the retained build directory on macOS and Windows;
the Linux command builds and validates once and keeps no reusable directory.
If ordering fails after capture,
the diagnostic artifact includes `capture.tar`. Extract it beside the baseline
executable and map at the original output path on a matching build host.
Use a capture from a trusted build because replay runs its recorded linker.
The checkout, build target directory and SDK/toolchain must also be available
at the absolute paths recorded by the original build. Restore executable
permissions on macOS files downloaded from Actions. It does not build or
publish release packages; the opt-in command is documented in the
[build environment](../architecture/build.md#native-executable-layout).

For Linux x64, release packaging stages the executable validated by the layout
builder inside the pinned manylinux 2.28 container. An ordering or acceptance
failure stops packaging. An explicitly requested historical tag that predates
the builder uses its original Cargo build. Linux arm64, macOS and Windows
release packages use the ordinary Cargo executable.

`ci.yml` runs on pull requests, pushes to `main`, a daily scheduled full sweep (`0 19 * * *` UTC), and manual dispatch. A pull request runs the groups its changed paths need, as decided by `scripts/ci-changes.mjs`. A push to `main` runs only `changes` and `ci-ok` when its entire push range changes only paths that select no check group (documentation and non-code repository metadata); pushes touching any checked path or whose base cannot be compared keep the full `main` run while the daily scheduled sweep is established (ADR 026 D5). Scheduled sweeps and manual dispatch select every group across both Linux and macOS: if a scheduled sweep fails on a cross-group regression, the maintainers triage it and bisect the `main` commit range since the previous passing sweep back to the regressing merge. Every push to `main` runs its selected jobs to completion: a later push does not cancel them, so each merge has its own result and the `main CI` badge in the [README](../../README.md) reports the latest finished one.

CI builds the workspace, checks formatting and Clippy, runs workspace tests and boundary checks, runs the packaging/development script tests in a dedicated Linux x64 `scripts` job, and exercises the ignored actual CLI profile and public Node-backed flows. `ci-ok` passes when every selected gating job passes, so it is the check to require. CI builds without debug info (`CARGO_PROFILE_DEV_DEBUG=0`). The [build environment](../architecture/build.md) describes test artifact reuse, concurrency limits, and target deadlines. Cargo runs documentation tests with the same features, and ignored CLI and Node flows reuse the recorded binaries without package-scoped recompilation. Web source changes run the lightweight `static-checks` job (`xtask-check`) on Linux x64 without compiling business runtime crates. Plugin pages select the runtime-assembled `xtask` check. From `scripts/`, `scripts/stage-web.mjs` and `scripts/run-rust-test.mjs` select the `web` job (the latter deliberately selects every group), while Rust files read directly by packaging scripts (`crates/dim-app-server/src/protocol.rs`, `crates/dim-app-server/src/storage/sqlite.rs`, and `crates/dim-app-server/resources/`) retain their owning packaging checks. Node-backed checks run for runtime, binding and service-contract paths, and CLI-only changes retain their ordinary and actual-profile flows. Windows client transport and CLI terminal crates (`crates/dim-cli/`, `crates/dim-client/`, `crates/dim-agent-types/`, `vendor/grok-build/`) trigger `windows-cli`. Windows storage, host-platform, named-pipe and worktree-removal paths (`crates/dim-agent-capabilities/src/file_storage*`, `crates/dim-agent-capabilities/src/host_platform*`, `crates/dim-app-server/src/lib.rs`, `transport.rs`, `pipe_client.rs`, `cli.rs`, `worktrees.rs`, `storage/timeline.rs` and the test files that hold those flows, including `windows_output_isolation_flow.rs` and `worktree_removal_flow.rs`) also run its Windows-native boundary step, which `main` pushes that select the job, scheduled sweeps and manual dispatch execute as well. Evaluation tests use `xtask/eval-tests` for `xtask/` changes, debug-build CLI acceptances use `dimcode`'s `dev-tests` feature for their owning test files, and the wall-clock handoff runs for execution-related changes. PRs run `verify (linux)` for the selected Rust/`xtask` groups. Rust PRs also run `macos-native` on Apple Silicon, and changes affecting native packaging or code layout select its macOS script checks on PRs, `main` pushes, scheduled sweeps and manual runs. All selected jobs feed `ci-ok`. Full `main` pushes run `verify (macos)`, and scheduled sweeps and manual dispatch run full verification on both Linux and macOS. The `web` job runs on self-hosted Windows x64. It stages the frontend package, verifies generated declarations and bundled dependency notices, and runs the Web tests.

The `Verify Python plugins` step is off by default. When a Python plugin ships, set the repository Actions variable `DIM_CI_PYTHON_PLUGINS` to `true` to run it whenever the Node check group is selected. It prepares CPython for the `python_plugin_` flows and reuses the App Server test binary from the workspace build. See the [App Server verification commands](../../crates/dim-app-server/README.md#verification) to run the suites locally.

The `Verify downloaded Node runtime` step runs on full `main` push checks, scheduled full sweeps, and manual dispatch. It switches a running system Node to the official downloaded archive and reuses the same App Server test binary. The public Node bindings check uses the installed interpreter.

### Action pins and updates

External Actions in every workflow and local composite action (`.github/actions/*/action.yml`) use full commit SHAs, including `code-layout.yml`. This policy covers both persistent self-hosted runners and GitHub-hosted runners. Pinning does not change the [CI trust boundary](#ci-trust-model).

Update an Action in a normal pull request:

1. Select a release in the Action's original upstream repository. Review its release notes and the changes since the pinned commit, including runner requirements and input changes.
2. Resolve the release tag to its commit. For example, `git ls-remote https://github.com/actions/checkout.git 'refs/tags/v6.1.0' 'refs/tags/v6.1.0^{}'` shows the commit; for an annotated tag use the peeled `^{}` entry, not the tag object's SHA. Verify the commit in the upstream repository, then update every use of that Action and its version comment together. Keep `NPM_ALPHA_PUBLISH_ENABLED` unset or `false` while validating publication changes.
3. Run `node --test scripts/*.test.mjs`, review the workflow diff and require PR CI to pass before merging. A change to release-only behavior also needs the affected platform's release-build validation before shipping.

The release script suite rejects external Action references that are not full commit SHAs, including those in disabled workflows. Upstream tag movement never updates a pin automatically.

### ACP Registry checks

The `acp-registry` job runs on the trusted Linux x64 runner for `main` pushes that select `rust` or `scripts`, scheduled sweeps, and manual CI runs. It installs the toolchain from `rust-toolchain.toml`, compiles `dimcode` with both OAuth client ID secrets and executes the unmodified upstream Registry authentication checker and unauthenticated protocol matrix, pinned to the revision in `ci.yml`. Missing secrets, authentication failures, skipped authentication checks or failed advertised protocol methods fail `ci-ok`. Pull requests use the ordinary Gateway/helper flow tests without client IDs.

`scripts/check-acp-registry.mjs EXECUTABLE REGISTRY_CHECKOUT REPORT_DIRECTORY` also runs locally with uv and tar available. It uses Python 3.14.2 with no added Python packages, makes a temporary binary manifest with the executable's actual version, disables browser launch to exercise terminal capability negotiation, and stops its isolated daemon on exit. Reports retain upstream/source provenance and the auth/matrix results for one day; the executable and account home are never uploaded. Update the pinned upstream revision only after running the same check against the candidate revision.

The protocol matrix reports unsupported optional methods separately; its process exit status alone is not a gate. The adapter checks initialize, authentication discovery, Session listing and every advertised probed method. Empty model configuration and unauthenticated requests are not successful login or chat. Formal Registry metadata, release version/channel and published-package acceptance remain release checks; this job does not relabel alpha versions or publish anything.

### Rust dependency checks

The `dependencies` job uses the `cargo-deny` version pinned in
[`ci.yml`](../../.github/workflows/ci.yml) on a self-hosted Windows x64 runner.

```sh
cargo deny --locked check advisories licenses
```

Install that same tool version to run the check locally. The job runs when
Cargo manifests, `Cargo.lock`, `deny.toml` or root `LICENSE` change;
`deny.toml` or root `LICENSE` edits alone do not trigger workspace compilation.
Full `main` pushes, daily scheduled sweeps and manual CI runs also scan. Its
failure or cancellation fails the existing `ci-ok` check.

[`deny.toml`](../../deny.toml) owns the policy. It enables all workspace features
and includes development dependencies, unpublished workspace members and all
target-specific dependencies. Known vulnerability advisories fail. Unsoundness
advisories also fail, except for the two reviewed, unreachable APIs below.
Maintenance-notice exceptions identify specific advisory IDs, with their
existing dependency owners and reasons beside each entry. An unused advisory
exception fails so it must be removed when the dependency disappears. License
expressions must satisfy the explicit allow list or a crate-specific exception. The
certificate datasets have their own narrowly scoped data-license exceptions.
Crates whose licenses cannot be identified or do not satisfy that policy fail;
manual clarifications require evidence from the actual license files.
[cargo-deny policy reference](https://embarkstudios.github.io/cargo-deny/checks/index.html).

The aimux crates are registry dependencies, checked with their transitive
dependencies; there is no vendor exclusion or blanket advisory exception. They
publish no license file of their own, so `licenses/aimux/LICENSE` in this
repository keeps the upstream text with its own copyright line, and staging
copies it into the archives; the generated notices would otherwise fall back to
the canonical MIT text and lose that line. The file is the one that shipped
with the vendored copy and is not generated, so an aimux upgrade should confirm
it against the new tag. Vendored terminal packages keep their own license files
under `licenses/grok-build/` and are included by the same rule.

The terminal stack's Ratatui 0.29 is the sole parent of `lru` 0.12.5. Its private
layout cache only calls `new`, `resize` and `get_or_insert`; those paths do not
use `IterMut` ([RUSTSEC-2026-0002](https://rustsec.org/advisories/RUSTSEC-2026-0002/))
or `pop` ([RUSTSEC-2026-0253](https://rustsec.org/advisories/RUSTSEC-2026-0253/)).
The `(Rect, Layout)` keys also have no potentially panicking destructor required
by the latter advisory. These two specific exceptions depend on that call-path
review; recheck them whenever the terminal dependencies change. They do not
certify `lru` 0.12.5 for arbitrary use or suppress other advisories for it.

Duplicate major versions are accepted for now (#296). Aimux and the App Server/MCP
stack use different upstream dependency APIs, including the parallel `reqwest`,
`sha2` and `base64` chains. Unification belongs with compatible upstream upgrades,
not a forced major-version substitution in the scan gate.
`cargo tree --locked --duplicates` remains the diagnostic command; duplicate versions do not bypass
advisory or license checks. The job intentionally runs only `advisories` and
`licenses`, without a second `cargo-audit` run or a duplicate-version ban.

This gate checks the public Rust dependency graph. Node/Python dependencies,
separately supplied private plugins, non-Cargo assets and distribution notices
retain their own checks and ownership.

### CI trust model

The public repository shares persistent self-hosted machines between PR checks and production releases. Code executed on a shared host can modify tools and caches used by later jobs or observe a later privileged process. Job-scoped tokens and separate cache directories do not isolate those processes. Repository and organization runner access, workflow approvals and the code allowed to run on these machines are part of the release trust boundary.

The PR verification workflow checks for a same-repository head branch. PR checks receive read-only repository access. The trusted ACP registry build can receive the paired OAuth client IDs. Release build credentials belong to the build step, GitHub Release and GHCR write tokens to their publication jobs, and npm OIDC to the GitHub-hosted publisher.

To release a merged release PR, dispatch the build from `main`:

```sh
gh workflow run release.yml --ref main
```

The preflight records the selected main SHA and both `dimcode-alpha` tags. It reads the Web and six native tarball manifests, verifies their registry integrity, source SHA and account-enabled native builds, and checks the wrapper's seven exact dependencies. Only a complete nightly for that SHA can be reused; an existing Git tag alone does not skip a build. A registry authentication, network or service error stops preflight rather than implying an absent version. Otherwise it increments the highest alpha across the registry packages and Git tags, including versions reserved for GitHub Releases awaiting npm publication. That number must equal the version committed on the dispatching `main` commit in `Cargo.toml`, `npm/package.json` and its exact optional dependencies, and both runtime files; a dispatch that disagrees stops with `Merge the release PR into main, then dispatch again` or, for recovery, `dispatch with -f tag=vVERSION`, and no checkout is stamped. All six targets and the Web assembly then use that source SHA unchanged. After assembly, CI reserves an annotated `vX.Y.Z-alpha.N` tag on that commit and creates the GitHub prerelease draft.

If a complete nightly already exists, a build-only invocation stops with instructions instead of claiming a verified skip. An explicitly authorized dispatch with `-f repair_nightly=true` calls the npm workflow to repair its wrapper tags, sync the mirror and run full acceptance without rebuilding. It reports that no new build is needed only after acceptance succeeds. This recovery uses registry packages and does not require a corresponding GitHub Release. Build-only requests do not authorize tag writes or mirror sync. The local Mac worktree, `mbx` and cleanup instructions do not apply to CI release runners; their native builds retain the 15 GiB initial disk guard.

To verify a release workflow change before merging, dispatch it from the feature branch with an existing alpha tag. This builds the tag with test OAuth client IDs, runs native version checks and collects all 17 attachments as run artifacts. Only a tag push or a dispatch from main can create the GitHub draft.

An existing tag can also start its build on push or via `gh workflow run release.yml --ref main -f tag=vVERSION`. Its commit must be reachable from main. A `v*.*.*-alpha.*` tag push builds the tagged commit; when the tag's tree already carries that version, as it does after the release PR merged, nothing rewrites the checkout. Only a CI-created `Dim CI alpha` tag, which records a build-time stamp, repeats the stamp on recovery, and the two recovery dispatch routes keep that behaviour. Every build checks out the resolved commit SHA. Six target jobs stage and pack their payloads. Assembly requires every target, matching toolchain/plugin provenance and valid artifact digests before creating a draft GitHub Release. Prerelease tags mark the draft as a prerelease. Release notes are generated from GitHub history and should be reviewed before publishing.

The draft receives seven native archives (six platforms and the Web workspace), eight original npm tarballs (six platform packages, `dimcode-web` and the wrapper), `release-manifest.json` and `SHA256SUMS`: seventeen attachments in total. `SHA256SUMS` covers the native archives; the manifest records digests for both native and npm archives. npm tarballs are not published to a registry by this workflow. Existing releases, including drafts, are rejected to avoid replacing attachments. If an upload leaves an incomplete draft, inspect it and remove that draft only when authorized before retrying; keep its tag.

All Actions artifacts, including the npm publication receipt, use `retention-days: 1`. GitHub Release attachments persist independently of Actions retention. A retry after build artifacts expire must rebuild all targets; npm publication can download the original Release attachments again.

## Local packaging

One product version is shared by `Cargo.toml`, workspace versions in `Cargo.lock`, `npm/package.json`, its exact optional dependencies, runtime package/lock metadata, native version output and the release tag. Keep them synchronized before building. `0.1.0` is a development baseline; check existing npm versions before enabling registry publication. Every build command here sets `DIM_RELEASE_BUILD=1`, which makes the executable report exactly the version above. A build without that mark is a source build: it reports the committed version, which the last merged release PR wrote, followed by `-source` and the short commit it was built from, as `X.Y.Z-alpha.N-source+0123abcd`. The commit comes from a build script at the final binary that reads `HEAD`; where git is unavailable the label stays `X.Y.Z-alpha.N-source`. The suffix is display only, so the channel, the default home and the installed package version never see it. One installed identity carries it everywhere a build names itself: `--version`, the TUI banner, the ACP `initialize` reply, the `Dim` line and diagnostics of a report, and the MCP client's `clientInfo.version`.

Every packaging build also sets `DIM_BUILD_ID`, a fresh value per artifact build. The build script embeds it in the final binary as the artifact stamp, which the daemon reports in `hello` as `buildId` and a client compares with its own: two builds of one version, or a rebuilt local package, are distinguishable even though `--version` and the protocol version match. The release workflow, `publish-alpha.mjs` and `build-all.mjs` set it; a source build that sets nothing carries no stamp and stays out of the comparison, and a released build must set it. Reinstalling an artifact preserves its stamp, so it is the only identity a running daemon and its client can compare.

```sh
DIM_RELEASE_BUILD=1 DIM_BUILD_ID="$(node -p 'require("node:crypto").randomUUID()')" cargo build --release --locked -p dimcode
node scripts/stage-plugins.mjs staging/local-plugins
node scripts/rust-notices.mjs staging/rust-notices.txt
node scripts/stage-release.mjs target/release staging/local 0.1.0 FULL_SOURCE_COMMIT --plugins staging/local-plugins --rust-notices staging/rust-notices.txt
node scripts/pack-release.mjs staging/local release/local
node scripts/stage-web.mjs release/web 0.1.0 FULL_SOURCE_COMMIT
```

The executable carries no frontend. `stage-web.mjs` builds `web/` once (`npm ci`, `npm run build`), records `web/dimcode-web.json` (`version`, `protocolVersion`, `sourceCommit`) beside it and packs the tree as `dimcode-web-VERSION.tar.gz` and the npm package `dimcode-web`, which the wrapper lists as an optional dependency and names to the executable through `DIMCODE_WEB_ASSETS`. A native-archive user unpacks `dimcode-web-VERSION.tar.gz` so that `web/index.html` sits beside the executable's `bin/` or in `<product home>/web`. A build that must carry the frontend uses `DIM_RELEASE_BUILD=1 DIM_BUILD_ID=… cargo build --features embedded-web`, which needs npm on the build host.

For a cross build, set `DIM_BUILD_PLATFORM` to the intended platform, build with the matching Rust `--target`, and stage from `target/TARGET/release`. The runner must use the same OS as the target. The six platform names are listed in the workflow matrix.

These commands stage an API-key-only distribution. An account build is the same `dimcode` compiled with the Dim account's OAuth client IDs, which never enter the repository:

```sh
DIM_RELEASE_BUILD=1 DIM_BUILD_ID="$(node -p 'require("node:crypto").randomUUID()')" DIM_OAUTH_CLIENT_ID_CN=… DIM_OAUTH_CLIENT_ID_GLOBAL=… cargo build --release --locked -p dimcode
node scripts/stage-plugins.mjs staging/local-plugins
node scripts/rust-notices.mjs staging/rust-notices.txt
node scripts/stage-release.mjs target/release staging/local 0.1.0 FULL_SOURCE_COMMIT --account --plugins staging/local-plugins --rust-notices staging/rust-notices.txt
```

In CI, set the `DIM_OAUTH_CLIENT_ID_CN` and `DIM_OAUTH_CLIENT_ID_GLOBAL` repository secrets. Every CI alpha requires both IDs and packages the account-enabled executable. A missing ID fails the build. The IDs are compiled into the executable and never enter manifests. The account build adds no runtime, package or Node. Each platform package and native archive holds the executable, the default configuration file, the default plugins and the optional plugins' directories, without their dependencies (`scripts/stage-plugins.mjs`, then `stage-release.mjs --plugins DIR`); the Node and Python runtimes are not bundled: RuntimeManager acquires them on request (`runtime.install`), verified against pins compiled into Dim, into the home. The shipped configuration disables both `auto` flags, so a first start downloads nothing, and a Node plugin needs `dimcode runtime install node` before it runs ([RuntimeManager](../design/plugins/RuntimeManager.md)):

```text
bin/dimcode[.exe]              # the CLI; runs its daemon as `dimcode app-server`
default-plugins.json          # the default configuration file, passed as `--defaults`
plugins/<name>/               # the default plugins; plugin-authoring has no production node_modules
LICENSE
NOTICE
licenses/                     # Rust dependency texts and vendored notices
release-manifest.json         # `account` records whether this is the account build
```

Each platform's `release-manifest.json` declares `storeFormats` as the native
store format numbers the packaged daemon opens or upgrades. Release staging
derives the list from the storage owner's current format and migration starts,
including for cross-built payloads. The staged startup updater reads the host
platform's declaration before switching the installation.

The alpha publisher stages the plugin tree once on the build host and gives every platform the same copy, as `publish-alpha.mjs` does, so it runs `stage-plugins.mjs --portable`. That refuses, before installing anything, a default plugin whose `package-lock.json` names a package with `os`, `cpu` or `libc`: one shared tree cannot carry another platform's package. An optional plugin's lock is not checked, because the tree carries none of its packages: they are installed on the user's machine when the plugin is installed. `release.yml` stages on each platform's own runner and does not pass the flag.

`pack-release.mjs` rejects changed staged files, then creates a native tar.gz (Windows zip) and a platform npm tgz from the same payload. It records SHA-256 for both. `collect-release.mjs` requires `release-<platform>` directories for all six targets and `release-web` from `stage-web.mjs`, checks identical source/version/toolchain/account provenance and artifact digests, creates the thin npm wrapper, then validates all eight npm archives without publishing.

```sh
node scripts/collect-release.mjs staging/platforms staging/complete
node scripts/publish-npm.mjs staging/complete/npm VERSION FULL_SOURCE_COMMIT
node scripts/check-native.mjs staging/complete/native VERSION FULL_SOURCE_COMMIT
```

The wrapper resolves the installed platform optional dependency and forwards arguments, terminal streams and exit status. Installation runs no lifecycle scripts or executable downloads. Package checks include a real offline npm install of local tarballs.

## Alpha npm publication

The registered `.github/workflows/npm-publish.yml` runs only from `main`. New package publication requires a published alpha GitHub Release. Alternatively, `source_commit` selects tag-only recovery of a complete nightly for the dispatch's main SHA; it is mutually exclusive with `release_tag`. Its default is read-only verification on self-hosted Linux x64. The GitHub-hosted `ubuntu-latest` publication or repair job is scheduled only when both the `publish` input and repository variable `NPM_ALPHA_PUBLISH_ENABLED` are `true`. Leave the variable unset or `false` during setup. Only the npm publication job receives OIDC write permission.

```text
alpha tag -> platform builds and Intel acceptance -> draft GitHub Release -> maintainer publishes prerelease
          -> self-hosted read-only package verification
          -> publish=true + NPM_ALPHA_PUBLISH_ENABLED=true
          -> GitHub-hosted npm OIDC publication (no build or tests)
```

Configure each of these eight existing npm packages: `dimcode-alpha`, `dimcode-web`, `dimcode-darwin-arm64`, `dimcode-darwin-x64`, `dimcode-linux-arm64`, `dimcode-linux-x64`, `dimcode-windows-arm64` and `dimcode-windows-x64`. The `dimcode` package is not part of this workflow.

In each package's npm Settings → Trusted publishing, add GitHub Actions with:

| Field | Value |
| --- | --- |
| Organization or user | `arcships` |
| Repository | `dim` |
| Workflow filename | `npm-publish.yml` |
| Environment name | `npm-release` |
| Allowed action | Allow direct `npm publish`; also allow `npm dist-tag` for `dimcode-alpha` |

Use only the filename, without `.github/workflows/`. npm requires Node >=22.14.0; the workflow uses `.node-version` and installs npm 11.21.0, which supports OIDC dist-tag operations. Dist-tag permission is independent of publish permission and defaults to off. For recovery called by `release.yml`, add a second trusted publisher on `dimcode-alpha` for the calling workflow `release.yml`, environment `npm-release`, with `Allow npm dist-tag`; direct package publication need not be enabled for that publisher. npm validates the calling workflow's identity for reusable workflows. A new trusted publisher must complete its first publication within two days, so configure it close to the intended release. No `NPM_TOKEN` or `NODE_AUTH_TOKEN` secret is required. The repository must be public for npm's automatic provenance generation. [npm trusted publishing documentation](https://docs.npmjs.com/trusted-publishers/).

Create the GitHub `npm-release` environment and restrict it to the `main` branch. This configuration has no required environment reviewer: repository write access and an explicit workflow dispatch with `publish=true` authorize publication. After all eight publishers are configured and a release is ready, set the repository Actions variable `NPM_ALPHA_PUBLISH_ENABLED=true`. Setting it alone does not schedule a runner or publish a package.

Release construction and new npm package publication are separate operations. Review and publish the GitHub draft first. Dispatch the npm workflow with the tag of an existing **non-draft** GitHub Release from `main` regardless of that release's age:

```sh
gh workflow run npm-publish.yml --ref main -f release_tag=vX.Y.Z-alpha.N
```

The command above performs read-only verification on a self-hosted Linux x64 runner. It downloads the original eight `.tgz` attachments and manifest, then checks published status, exact package names, versions, source commit and digests with `publish-npm.mjs --check-release`. It also reads npm registry metadata to reject conflicting published bytes and an alpha that would overtake the existing `dimcode` beta. It neither rebuilds nor publishes. [Release attachment download](https://cli.github.com/manual/gh_release_download).

For an explicitly authorized publication, with the repository variable enabled:

```sh
gh workflow run npm-publish.yml --ref main -f release_tag=vX.Y.Z-alpha.N -f publish=true
```

The read-only Ubuntu job verifies the originals first. The GitHub-hosted job independently downloads the original archives and manifest directly from the GitHub Release, rechecks the alpha tag and Release identity, validates the packages and registry state again, and publishes with npm OIDC. Before publishing it snapshots protected tags for the manifest's package set, not the dispatch checkout's template. Only an HTTP 404 represents a never-published package with no tags; a 429 or a 5xx, a deadline and a transport failure are not an answer, so the dist-tag snapshot and the `npm view` reads that decide what to publish repeat them within `DIM_REGISTRY_SETTLE_MS` at `DIM_REGISTRY_POLL_MS` and fail when that window runs out; an `npm view` attempt still running at its deadline is killed, so what it prints later is not read as an answer. Authentication and other rejected requests remain final and stop the snapshot. The publisher consumes only Release attachments. Retrying the workflow downloads the originals from the Release again, independently of any previous run's artifact retention. The publication receipt retains that exact package set through promotion and acceptance; source-only repair records the checkout's package set in its receipt once.

Publication validates every package before the first registry write. A retry compares an already published version's SHA-512 integrity with the original local archive and skips an exact match. A different archive or an authentication error fails; only an explicit registry E404 permits publication, and an unanswered registry is waited out inside the same window before the run gives up. The six platform packages and `dimcode-web` precede `dimcode-alpha`; all eight use the `alpha` dist-tag. After all exact versions and source manifests are verified, the wrapper's `latest` and `alpha` tags converge on that same `X.Y.Z-alpha.N` nightly. `dima` remains the only command; existing binaries continue checking the `alpha` update channel. The wrapper's `latest` is an installation default, not a stable release. All `dimcode` tags, platform/Web non-alpha tags, and wrapper tags other than `latest`/`alpha` are recorded before publication and must remain unchanged. An alpha must stay below the newest `dimcode` beta on the registry, because installed TypeScript betas upgrade to the highest prerelease of any identifier; publication checks this before any write.

Tag promotion rechecks both wrapper tags immediately before and after each write, stops on observed concurrent publication, and refuses to move either tag backward. npm does not expose an atomic compare-and-set operation for the pair, so the workflow serializes its publication and recovery runs; outside writers must not publish concurrently. Failed acceptance is not reported as a completed release.

After promotion a separate acceptance job checks all eight exact versions, upstream alpha tags, wrapper latest, metadata and protected tags. It installs both `dimcode-alpha` without a suffix and `dimcode-alpha@alpha`, each with a fresh temporary prefix/cache, and checks the installed package version and `dima --version`. It then requests sync for all eight packages on the Alibaba npm mirror, waits for both wrapper tags and all seven pinned versions, and repeats both installations. Each registry has a ten-minute visibility window with 15-second polling. Installation uses an isolated home and cleanup runs even on failure. Mirror lag or installation/version mismatch fails acceptance; it cannot be reported as a fully updated install/upgrade channel. Retry a failed acceptance job independently of publication.

For authorized tag-only recovery of the exact main SHA selected by the dispatch, use `gh workflow run release.yml --ref main -f repair_nightly=true`, or `gh workflow run npm-publish.yml --ref main -f source_commit=FULL_MAIN_SHA -f publish=true`. The latter does not build or publish packages if no complete nightly exists; it fails. The former builds a new draft when no complete nightly exists. Neither source-only route accepts an older ancestor SHA. An older nightly without a published GitHub Release cannot be repaired through these CI inputs; a new main build is needed. An older published Release can still be retried via `release_tag`, subject to no-rollback checks. The dual-tag nightly contract belongs to the CI route; the explicit local `publish-alpha.mjs` alternative publishes only `alpha`, does not align `latest`, and is not equivalent acceptance.

For a local, non-publishing dry run, create a temporary JSON receipt containing `sourceCommit`, run `node scripts/check-alpha-registry.mjs RECEIPT source --dry-run`, and inspect its selected reusable `version` (null means a build is required). For an existing complete version, `promote --dry-run` verifies provenance and prints required tag changes without writing them. `npm --dry-run` and `mirror --dry-run` check visibility once and exercise both fresh installations if the tags agree. Only `promote --apply` writes wrapper tags, and only `mirror --apply` requests mirror synchronization. These registry checks do not invoke a build, publish packages or create Git tags. Mock-registry flow tests cover promotion, protected tags, incomplete/mixed-source builds, concurrency, stale installs and the no-write path; a local dry run cannot verify GitHub OIDC permissions or a future package's native binaries.

`npm-packages` contains eight tgz files and a release manifest; `native-packages` contains seven native archives, the matching manifest and `SHA256SUMS`. The GitHub Release retains all fifteen original archives and the shared metadata independently of Actions retention. npm publication uploads an Actions receipt containing the Release ID, tag and package digests; that receipt also expires after one day.

## Public source export

`scripts/export-public-source.sh OUTPUT.tar.gz` exports a whitelist of tracked public source, project skills and documentation from HEAD, without `.git`, repository history, private plugins, caches or staging directories. This creates a local archive only and does not push to any remote.

## Distribution notices

The wrapper, native packages and Web package include the root `NOTICE`. Native archives and platform npm packages retain Rust dependency notices under `licenses/RUST-THIRD-PARTY-NOTICES.txt`, aimux's own MIT license under `licenses/aimux/LICENSE`, and the vendored terminal libraries' Apache-2.0 license and notices under `licenses/grok-build/`. The extra Swift syntax asset is excluded pending license verification. Default TypeScript plugins keep the license files supplied by their npm packages.

Run `node scripts/rust-notices.mjs staging/rust-notices.txt` before staging native payloads and pass `--rust-notices staging/rust-notices.txt` to `stage-release.mjs`. CI and the local alpha publisher do this automatically. The generator uses pinned `cargo-about`, the locked workspace's full feature and target graph, and `scripts/release-licenses.toml`; it excludes dev-only dependencies. It preserves the generated license texts and supplements them with the crates' original license, copyright and notice files, including nested native dependencies. Generation errors stop packaging; staging refuses missing or empty Rust notices. This is distribution output, while `deny.toml` remains the license-policy gate.

Every Web production build emits `THIRD-PARTY-NOTICES.txt` from the installed production package licenses. The conservative inventory includes every non-dev lock entry, including type packages, and skips optional packages absent on the build host. It includes Geist and Geist Mono's SIL Open Font License and any upstream notices. Packages that omit license files use the exact-version source notices recorded under `web/licenses/`; a missing notice fails the build. The file is shipped in both Web archives, in the npm package and in embedded Web builds. Staging refuses a frontend build without it, and the release manifest covers its digest.
