import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

const root = path.resolve(import.meta.dirname, '..');
test('packed plugin service types compile the author guide and enforce the public call shapes', (t) => {
  const directory = mkdtempSync(path.join(os.tmpdir(), 'dim plugin sdk '));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const npmCli = path.join(path.dirname(process.execPath), process.platform === 'win32'
    ? 'node_modules/npm/bin/npm-cli.js' : '../lib/node_modules/npm/bin/npm-cli.js');
  const packed = spawnSync(process.execPath, [npmCli, 'pack', path.join(root, 'npm'),
    '--pack-destination', directory, '--offline', '--ignore-scripts', '--json'], { encoding: 'utf8' });
  assert.equal(packed.status, 0, packed.stderr);
  const archive = path.join(directory, JSON.parse(packed.stdout)[0].filename);
  const packageRoot = path.join(directory, 'node_modules/dimcode');
  mkdirSync(packageRoot, { recursive: true });
  const extracted = spawnSync('tar', ['-xzf', archive, '--strip-components=1', '-C', packageRoot], { encoding: 'utf8' });
  assert.equal(extracted.status, 0, extracted.stderr);
  cpSync(path.join(root, 'runtime/node_modules/@arcships/rutis'),
    path.join(directory, 'node_modules/@arcships/rutis'), { recursive: true });
  const guide = readFileSync(path.join(root, 'docs/typescript-plugin-authoring.md'), 'utf8');
  const examples = [...guide.matchAll(/```ts\n([\s\S]*?)```/g)];
  assert(examples.length > 0);
  const files = examples.map(([, source], index) => {
    const file = path.join(directory, `guide-${index}.mts`);
    writeFileSync(file, source);
    return file;
  });
  const branchFixture = path.join(directory, 'branch-part.mts');
  writeFileSync(branchFixture, readFileSync(path.join(root, 'runtime/fixtures/branch-part.ts'), 'utf8')
    .replace("'../../npm/plugin.js'", "'dimcode/plugin'").replace("'./part-row.ts'", "'./part-row.mjs'"));
  const partRow = path.join(directory, 'part-row.mts');
  writeFileSync(partRow, readFileSync(path.join(root, 'runtime/fixtures/part-row.ts'), 'utf8')
    .replace("'../../npm/plugin.js'", "'dimcode/plugin'"));
  const permissionsFixture = path.join(directory, 'session-permissions.mts');
  writeFileSync(permissionsFixture, readFileSync(path.join(root, 'runtime/fixtures/session-permissions.ts'), 'utf8')
    .replace("'../../npm/plugin.js'", "'dimcode/plugin'"));
  const eventHubFixture = path.join(directory, 'event-hub-producer.mts');
  writeFileSync(eventHubFixture, readFileSync(path.join(root, 'runtime/fixtures/event-hub-producer.ts'), 'utf8')
    .replace("'../../npm/plugin.js'", "'dimcode/plugin'"));
  const promptFixtures = ['prompt-consumer', 'prompt-source'].map(name => {
    const file = path.join(directory, `${name}.mts`);
    writeFileSync(file, readFileSync(path.join(root, `runtime/fixtures/${name}.ts`), 'utf8')
      .replaceAll("'../../npm/plugin.js'", "'dimcode/plugin'")
      .replaceAll("'../../npm/branch-services.js'", "'dimcode/branch-services.js'")
      .replace("'./part-row.ts'", "'./part-row.mjs'"));
    return file;
  });
  const routed = path.join(directory, 'branch-calls.mts');
  writeFileSync(routed, readFileSync(path.join(root, 'runtime/fixtures/branch-calls.ts'), 'utf8')
    .replaceAll("'../../npm/branch-services.js'", "'dimcode/branch-services.js'")
    .replaceAll("'../../npm/plugin.js'", "'dimcode/plugin'"));
  const calls = path.join(directory, 'calls.mts');
  writeFileSync(calls, `
import type { Settings, SettingsResult, Sessions, SessionPermissions, PermissionState, PermissionPolicy, SessionsErrorThrown, Store, ManagedWorktrees, WorktreeReply, AuxiliaryModel, AuxiliaryReply, PluginFiles, ToolRegistry, ToolExecute, ToolResult, SessionMethods, SessionMethodHandler, ManagementMethods, MethodHandler, MethodDeclaration, SessionConfig, SessionBroadcast, BranchEvent, Services, AgentErrorThrown, MethodReply, CallChannel, CallChannelError, EventHub, EventHubDeclaration, EventHubDelivery, EventHubErrorThrown, EventHubPublishReply } from 'dimcode/plugin';
import type { ModalityTasks } from 'dimcode/plugin';
import type { BridgeJsonValue, JsonValue, PromptEntry } from 'dimcode/plugin';
import type { ConfigureUpdate, InitialPromptConfiguration } from 'dimcode/branch-services.js';
declare const initial: InitialPromptConfiguration;
declare const entry: PromptEntry;
const initialReply: MethodReply<ConfigureUpdate | null> = { kind: 'value', value: await initial.get() };
const entryReply: MethodReply<PromptEntry> = { kind: 'value', value: entry };
const bridgeInteger: BridgeJsonValue = { nested: [18446744073709551615n] };
const configured: ConfigureUpdate = { sources: [], model: { providerId: 'p', modelId: 'm', metadata: { nested: [18446744073709551615n] }, config: { providerOptions: { xai: { reasoningEffort: 'high' } } } } };
const configuredReply: MethodReply<ConfigureUpdate> = { kind: 'value', value: configured };
// @ts-expect-error method replies carry data, not callbacks.
const invalidReply: MethodReply = { kind: 'value', value: { callback: () => null } };
// @ts-expect-error external client JSON does not carry bigint.
const clientInteger: JsonValue = 18446744073709551615n;
// @ts-expect-error generated JSON metadata cannot contain functions.
const invalidConfig: ConfigureUpdate = { sources: [], model: { providerId: 'p', modelId: 'm', metadata: { callback: () => null } } };
void [initialReply, entryReply, bridgeInteger, configuredReply, invalidReply, clientInteger, invalidConfig];
declare const settings: Settings;
declare const sessions: Sessions;
declare const permissions: SessionPermissions;
declare const store: Store;
declare const managed: ManagedWorktrees;
declare const auxiliary: AuxiliaryModel;
declare const files: PluginFiles;
declare const tools: ToolRegistry;
declare const execute: ToolExecute;
declare const methods: SessionMethods;
declare const management: ManagementMethods;
declare const handler: MethodHandler;
declare const sessionHandler: SessionMethodHandler;
declare const hub: EventHub;
declare const typedSessionHandler: SessionMethodHandler<ConfigureUpdate>;
declare const typedHandler: MethodHandler<ConfigureUpdate>;
void methods.register('fixture', [], typedSessionHandler);
void management.register('fixture', [], typedHandler);
void methods.register('fixture', [], async () => initialReply);
void management.register('fixture', [], async () => configuredReply);
void methods.register('fixture', [], async (call, cancelled, progress) => {
  const sent: Promise<void> = progress(configured);
  await sent;
  progress(entry);
  progress({});
  // @ts-expect-error progress carries data, not callbacks.
  progress({ callback: () => null });
  // @ts-expect-error Date is not bridge JSON data.
  progress(new Date());
  return { kind: 'value', value: configured };
});
// @ts-expect-error nested callbacks cannot be returned through a contributed method.
void methods.register('fixture', [], async () => ({ kind: 'value', value: { callback: () => null } }));
// @ts-expect-error Date is not bridge JSON data.
void management.register('fixture', [], async () => ({ kind: 'value', value: new Date() }));
class Empty {}
// @ts-expect-error constructors are functions, not reply data.
void methods.register('fixture', [], async () => ({ kind: 'value', value: Empty }));
declare const opaque: object;
// @ts-expect-error broad object does not establish that its fields are data.
void management.register('fixture', [], async () => ({ kind: 'value', value: opaque }));
declare const arbitrary: unknown;
// @ts-expect-error unknown input must be validated before replying.
void methods.register('fixture', [], async () => ({ kind: 'value', value: { nested: arbitrary } }));
// @ts-expect-error invalid reply discriminators are not accepted.
void management.register('fixture', [], async () => ({ kind: 'other', value: configured }));

const declarations: MethodDeclaration[] = [{ name: 'example.status', mutating: false, interruption: 'report', progress: false }];
void management.register('example', declarations, handler);
void handler({ callId: 'call', method: 'example.status', params: [1, true] }, Promise.resolve(), async () => {});
// @ts-expect-error a declaration states its interruption and progress.
void management.register('example', [{ name: 'example.status', mutating: false }], handler);
const at = { sessionId: 'session', branchId: 'main' };
const permission: PermissionState = await permissions.permission(at);
const permissionVersion: number | bigint = permission.version;
const livePolicy: PermissionPolicy = permission.policy;
const defaults: PermissionPolicy = await permissions.permissionDefaults({});
const preset: 'read-only' | 'workspace-write' | 'full-access' = defaults.preset;
const allowed: string[] = livePolicy.allowedTools;
const disallowed: string[] = defaults.disallowedTools;
declare const permissionError: SessionsErrorThrown;
const permissionCode: 'rejected' | 'routed' | 'no_session' | 'session_closing' | 'session_reloading' | 'session_unavailable' | 'no_line' | 'no_service' | 'not_data_face' | 'method_not_routable' | 'wrong_scope' | 'agent_unknown' | 'session_closed' | 'branch_missing' | 'branch_ended' | 'reloading' | 'future_sequence' | 'ambiguous' | 'publication_unknown' | 'failed' = permissionError.code;
void permissionVersion; void preset; void allowed; void disallowed; void permissionCode;
// @ts-expect-error permission reads require a branch identity.
void permissions.permission({ sessionId: 'session' });
// @ts-expect-error generated permission reads return a value without a sessions envelope.
const permissionEnvelope: { ok: boolean } = await permissions.permission(at);
// @ts-expect-error generated permission versions preserve number | bigint.
const lossyPermissionVersion: number = permission.version;
void settings.read({ source: 'web', scope: 'user' });
void settings.update({ source: 'web', scope: { project: 1 }, expectedRevision: 'opaque', document: { maxResults: 10 } });
const projects: SettingsResult<{ projects: { root: number; cwd: string }[] }> = settings.projects({});
void projects;
// @ts-expect-error the project scope contains the process-local root number.
void settings.read({ source: 'web', scope: { project: '/workspace' } });
// @ts-expect-error CAS requires the revision the owner read.
void settings.update({ source: 'web', scope: 'user', document: {} });
// @ts-expect-error Settings documents are JSON objects.
void settings.update({ source: 'web', scope: 'user', expectedRevision: 'opaque', document: [] });
void sessions.launch({ cwd: '/workspace', policy: { preset: 'read-only' } });
const selection: import('dimcode/plugin').LaunchModelRequest = {
  cwd: '/workspace', model: { providerId: 'fixture', modelId: 'pinned' }, reasoningEffort: 'high',
};
const validated: Promise<import('dimcode/plugin').SessionsResult<null>> = sessions.validateLaunchModel(selection);
void validated;
void sessions.launch(selection);
void sessions.validateLaunchModel({ cwd: '/workspace' });
// @ts-expect-error native launch accepts an omitted effort or a string.
void sessions.launch({ cwd: '/workspace', reasoningEffort: null });
// @ts-expect-error native validation also rejects an explicit null effort.
void sessions.validateLaunchModel({ cwd: '/workspace', reasoningEffort: null });
void sessions.call({ sessionId: at.sessionId, lineId: at.branchId, service: 'timelineContext', method: 'input',
  args: [{ submission_id: 'notebook:unique', mode: 'queue', blocks: [{ type: 'raw', text: 'notebook' }] }] });
void sessions.call({ sessionId: at.sessionId, lineId: at.branchId, service: 'timelineContext', method: 'lookup',
  args: ['notebook:unique'] });
void sessions.history({ ...at, atLeast: 1, limit: 10 });
void sessions.call({ sessionId: at.sessionId, lineId: at.branchId, service: 'inputQueue', method: 'withdraw',
  args: [{ input_id: 'input' }] });
void sessions.call({ sessionId: at.sessionId, lineId: at.branchId, service: 'timelineContext', method: 'stop',
  args: ['Stopped by automation'] });
void sessions.call({ sessionId: at.sessionId, lineId: at.branchId, service: 'timelineContext', method: 'idle', args: [] });
void sessions.delete({ sessionId: at.sessionId });
const exists: Promise<{ ok: true; value: { exists: boolean } } | { ok: false; error: { code: string } }> = sessions.exists({ sessionId: at.sessionId });
void exists;
// @ts-expect-error exists reads one Session id and no other field.
void sessions.exists({ sessionId: at.sessionId, branchId: at.branchId });
const declaration: EventHubDeclaration = { source: 'example', guide: 'Events.', types: [{ type: 'example.ping', description: 'A ping', mode: 'queue' }] };
const declared: Promise<void> = hub.declare(declaration);
void declared;
const pingReply: Promise<EventHubPublishReply> = hub.publish({ source: 'example', type: 'example.ping', id: 'ping-1', body: 'hello', to: [{ sessionId: at.sessionId, branchId: 'main', mode: 'steer' }] });
void pingReply;
const delivery: EventHubDelivery = { status: 'failed', sessionId: at.sessionId, branchId: 'main', subscriptionIds: [], code: 'transport', message: 'unknown' };
void delivery;
declare const gone: Extract<EventHubDelivery, { status: 'gone' }>;
// @ts-expect-error a gone receipt carries no inputId.
void gone.inputId;
// @ts-expect-error the mode is one of the three input modes.
void hub.publish({ source: 'example', type: 'example.ping', id: 'ping-2', body: 'hello', to: [{ sessionId: at.sessionId, mode: 'replace' }] });
// @ts-expect-error a publish carries a body; only id is optional (design A.2).
void hub.publish({ source: 'example', type: 'example.ping', id: 'ping-3' });
declare const hubError: EventHubErrorThrown;
const hubCode: 'invalid_params' | 'invalid_event' | 'invalid_declaration' | 'duplicate_source' | 'no_caller_row' | 'unknown_source' | 'unknown_type' | 'too_large' | 'storage' | 'transport' | 'failed' | 'session_closed' | 'branch_missing' | 'branch_ended' | 'reloading' | 'rejected' | 'ambiguous' | 'publication_unknown' = hubError.code;
void hubCode;
const stored: Promise<{ revision: number | bigint; title?: { text: string; source: 'auto' | 'manual' } | null }> = store.metadata(at.sessionId);
void stored;
const created: Promise<{ worktree: WorktreeReply; result: unknown }> =
  managed.create({ source: '/tmp/source' }, async worktree => ({ result: { worktree } }));
void created;
void managed.list({});
void managed.remove({ taskId: 'abc123', force: false });
void store.associateWorktree(at.sessionId, { repository: '/repo/.git', root: '/worktrees/abc123/repo' }, '/worktrees/abc123/repo');
const titled: Promise<number | bigint> = store.setTitle(at.sessionId, 0, { text: 'Notebook', source: 'manual' });
void titled;
void store.setTitle(at.sessionId, 1, null);
const listed = await store.catalog({ cwd: '/work' }, null, 3, [], [], () => new Promise<void>(() => {}));
const rows: [string, string][] = listed.sessions.map(row => [row.sessionId, row.cwd]);
void rows;
void store.catalog({ cwd: ['/work', '/other'], limit: 10 }, 'agent', 3, [], [], () => new Promise<void>(() => {}));
// @ts-expect-error catalog's optional fields are omitted, not null.
void store.catalog({ limit: null }, null, 3, [], [], () => new Promise<void>(() => {}));
declare const modality: ModalityTasks;
void modality.list();
void modality.list({ state: 'running', limit: 5 });
void modality.status({ task_id: 'mt_1' });
const capabilitySnapshot: Promise<unknown> = modality.capabilities(() => Promise.resolve());
void capabilitySnapshot;
// @ts-expect-error a call that can wait takes the caller's cancellation function.
void modality.wait({ task_id: 'mt_1' });
const titleReply: Promise<AuxiliaryReply> = auxiliary.complete({
  model: { providerId: 'provider', modelId: 'title' },
  request: { messages: [{ role: 'user', content: 'hello' }], maxOutputTokens: 32 },
});
void titleReply;
void titleReply.then(({ usage }) => {
  const extra: [number | undefined, number | undefined, number | undefined, string | undefined] = [
    usage?.cacheReadTokens, usage?.cacheWriteTokens, usage?.cost, usage?.currency,
  ];
  void extra;
});
void auxiliary.complete({ model: { providerId: 'provider', modelId: 'title' },
  request: { messages: [] } }, () => Promise.resolve());
// @ts-expect-error cancellation uses a function reference, as C5 does.
void auxiliary.complete({ model: { providerId: 'provider', modelId: 'title' }, request: { messages: [] } }, new AbortController().signal);
// @ts-expect-error the caller selects the model explicitly.
void auxiliary.complete({ request: { messages: [] } });
// @ts-expect-error the binding accepts one call object, not positional arguments.
void auxiliary.complete({ providerId: 'provider', modelId: 'title' }, { messages: [] });
// @ts-expect-error a title's source is auto or manual.
void store.setTitle(at.sessionId, 1, { text: 'x', source: 'user' });
const page: { data?: string | null; size: number | bigint; eof: boolean } =
  await files.read({ name: 'notebook/state.json', offset: 0, length: 64 });
const transaction: Promise<unknown> = files.withLock(
  { name: 'notebook/state.json' },
  async text => ({ text: 'next', value: { previous: text } }),
);
const streamed: Promise<void> = files.write({ name: 'notebook/blob.bin' }, async () => null);
const replaced: Promise<void> = files.replaceBytes({ name: 'notebook/blob.bin', bytes: 'AA==' });
const whole: string | null = await files.readBytes({ name: 'notebook/blob.bin' });
void [page, transaction, streamed, replaced, whole];
// @ts-expect-error withLock names its file in a request object.
void files.withLock('notebook/state.json', async text => ({ text, value: text }));
// @ts-expect-error withLock's work answers {text, value}.
void files.withLock({ name: 'notebook/state.json' }, async text => text);
// @ts-expect-error read takes one request object with offset and length.
void files.read({ name: 'notebook/state.json' });
// @ts-expect-error replaceBytes takes base64 text, not a binary array.
void files.replaceBytes({ name: 'notebook/blob.bin', bytes: new Uint8Array() });
// @ts-expect-error a line call names the line it reaches.
void sessions.call({ sessionId: at.sessionId, service: 'timelineContext', method: 'idle', args: [] });
// @ts-expect-error policy field spelling follows PermissionPolicy.
void sessions.launch({ cwd: '/workspace', policy: { allowed_tools: [] } });
// @ts-expect-error withLock takes the file request before its work.
void files.withLock({ name: 'state' }, file => file.replace({ version: 1, text: 'state' }));
void execute({
  ...at, turnId: 'turn', callId: 'call', arguments: { text: 'hello' },
  config: { permissionPolicy: { preset: 'read-only', allowedTools: [], disallowedTools: [] },
    cwd: '/workspace', model: { providerId: 'test', modelId: 'model' },
    systemPrompt: '', tools: ['example_echo'], collaborationRole: 'leader' },
}, Promise.resolve());
void methods.register('session.example', [{ name: 'session.example.echo', mutating: false, interruption: 'drain', progress: true }], sessionHandler);
void sessionHandler({ callId: 'call', method: 'session.example.echo', params: { sessionId: 'session' } },
  Promise.resolve(), async () => {});
// @ts-expect-error a Session method call names its Session.
void sessionHandler({ callId: 'call', method: 'session.example.echo', params: {} }, Promise.resolve(), async () => {});
void handler({ callId: 'call', method: 'example.status', params: [1, true],
  origin: { connectionId: 'connection' } }, Promise.resolve(), async () => {});
const notificationOrigin: MethodDeclaration = { name: 'example.status', mutating: false,
  interruption: 'report', progress: false, notifications: ['example.changed'] };
void notificationOrigin;
declare const channel: CallChannel;
const notification = await channel.notify({
  connectionId: 'connection', callId: 'call', method: 'example.changed', params: { step: 'done' } });
const closedConnection: void = await channel.closed({ connectionId: 'connection' });
void notification; void closedConnection;
// @ts-expect-error a notification names its call, the declared method and JSON params.
void channel.notify({ connectionId: 'connection', method: 'example.changed' });
const channelCode: 'undeclared' | 'gone' | 'too_large' = (undefined as unknown as CallChannelError).code;
void channelCode;
const result: ToolResult = { content: [{ type: 'text', text: 'handle: owned-id' }],
  structuredContent: { handle: 'owned-id' }, backgroundTask: { taskId: 'task', wakePolicy: 'manual' },
  blobRefs: [{ blobId: 'blob', sessionId: 'session', kind: 'text', path: '/files/result' }],
  contextMessages: [{ role: 'tool_result', content: [{ type: 'tool_result', tool_use_id: 'call', content: 'done', is_error: false }] }] };
void result;
// @ts-expect-error the foreign call uses neutral identities and arguments, not the native shape.
void execute({ id: 'call', name: 'example_echo', input: {} }, Promise.resolve());
// @ts-expect-error result content is text or typed blocks, not an arbitrary object.
const invalidResult: ToolResult = { content: { handle: 'owned-id' } };
void tools.register({ name: 'example_echo', description: '', source: 'extension', inputSchema: { type: 'object' }, risk: 'session' }, execute);
// @ts-expect-error registered tools declare a Permission risk.
void tools.register({ name: 'example_echo', description: '', source: 'extension', inputSchema: { type: 'object' } }, execute);
// @ts-expect-error C4 does not implement a handoff reply.
const handoff: Awaited<ReturnType<SessionMethodHandler>> = { kind: 'handedOff' };
const record: SessionBroadcast = { kind: 'event', branchId: at.branchId, event: {
  id: 'event', sequence: 1, create_at: 1, type: 'input', name: 'applied', data: {} } };
void record;
const failure: MethodReply = { code: 'invalid_params', message: 'Invalid' };
void failure;
// @ts-expect-error Rpc chooses the wire code; a method returns its application code.
const wireFailure: MethodReply = { code: -32602, appError: 'invalid_params', message: 'Invalid' };
// @ts-expect-error an event record names its branch.
const unscopedRecord: SessionBroadcast = { kind: 'event', event: record.event };
declare const branch: Services;
const session = await branch.sessionScope.describe();
const sessionId: string = session.sessionId;
const restored: boolean = session.restored;
const config: SessionConfig = session.config;
const published: boolean = await branch.sessionLifecycle.activated();
const held = await branch.sessionLifecycle.hold();
const released: boolean = held === null ? false : await branch.sessionLifecycle.release(held);
void sessionId; void restored; void config; void published; void released;
// @ts-expect-error a hold is the id the row releases, not an object.
const handle: { release(): void } = await branch.sessionLifecycle.hold();
const cancelled = () => new Promise<void>(() => {});
void branch.dispatcher.listen('counter', ['input/message'], async event => {
  const sequence: number | bigint = event.sequence;
  const data: Record<string, unknown> = event.data;
  void sequence; void data;
});
void branch.dispatcher.consume('counter', ['input/message'],
  async () => 1n,
  async event => { void (event.sequence as number | bigint) });
const cutoff: number | bigint = await branch.dispatcher.committed();
const own: Awaited<ReturnType<Services['timeline']['query']>> = await branch.timeline.query({
  scope: 'branch', include_publishing: true, through: cutoff,
  query: { select: { kind: 'fields', fields: ['id', 'kind'] } },
  page: { limit: 1n },
});
const referencedEntry = await branch.timeline.query({
  scope: 'branch', through: cutoff,
  query: {
    filter: { op: 'compare', left: { kind: 'field', path: 'id' },
      comparison: 'eq', right: { kind: 'value', value: 'prompt-event' } },
    select: { kind: 'fields', fields: ['id', 'data.changes[2].entry'] },
  },
  page: { limit: 1 },
});
void referencedEntry;
void branch.timelineContext.input({ blocks: [{ type: 'raw', text: 'source marker' }], mode: 'queue' });
void branch.timelineTree.create({ parent: 'main', at: cutoff, options: { prompt: 'child', source: { kind: 'host', operation_id: 'create-id' } }, open: null }, cancelled);
void branch.timelineTree.create({ parent: 'main', at: cutoff, options: { prompt: 'child', title: 'ci watch', source: { kind: 'host', operation_id: 'create-id' } }, open: null }, cancelled);
// @ts-expect-error a title is a string; the daemon refuses an explicit null.
void branch.timelineTree.create({ parent: 'main', at: cutoff, options: { prompt: 'child', title: null, source: { kind: 'host', operation_id: 'create-id' } }, open: null }, cancelled);
const directoryRecord = await branch.timelineTree.line('main');
const parentCut: number | bigint | null | undefined = directoryRecord.info.branch_point;
const lineTitle: string | undefined = directoryRecord.info.title;
void lineTitle;
const active: boolean = await branch.branchLifecycle.activated();
const closing: Promise<void> = branch.branchLifecycle.closing();
const identity: { sessionId: string; branchId: string } = await branch.timelineContext.identity();
declare const failed: AgentErrorThrown;
const code: string = failed.code;
void own; void parentCut; void active; void closing; void identity; void code;
// @ts-expect-error caller Ctx is supplied by the host, not by TypeScript.
void branch.dispatcher.listen({}, 'counter', ['input/message'], () => {});
// @ts-expect-error a handler returns void or a Promise of void.
void branch.dispatcher.listen('counter', ['input/message'], () => 'ack');
// @ts-expect-error native input uses blocks, not the sessions service's rawBlocks.
void branch.timelineContext.input({ rawBlocks: [{ text: 'source marker' }] });
// @ts-expect-error native source field spelling comes from Rust serde.
void branch.timelineTree.create({ parent: 'main', at: 0, options: { prompt: 'child', source: { kind: 'host', operationId: 'id' } }, open: null }, cancelled);
// @ts-expect-error sequence values must retain their number | bigint type.
const lossyCut: number = cutoff;
`);
  const uiFixture = path.join(directory, 'ui.mts');
  writeFileSync(uiFixture, `
import type { PanelError, PanelModule, PanelServices, TimelinePage } from 'dimcode/ui';
const isClosedBinding = (error: PanelError): boolean => error.name === 'PanelError' && error.code === 'binding_closed';
void isClosedBinding;
import type { UiResources, PublishFile, ResourceRef } from 'dimcode/plugin';
declare const resources: UiResources;
const input: PublishFile = { path: '/workspace/report.txt', mediaType: 'text/plain' };
const reference: ResourceRef = await resources.publishFile(input);
await resources.withdraw(reference);
const panel: PanelModule<Required<PanelServices>> = {
  mount(root, context) {
    const link = document.createElement('a');
    link.href = context.services.resources.url(reference);
    root.append(link);
    void context.services.session.history?.read({ limit: 10 }).then((page: TimelinePage) => page.events[0]?.data);
    // @ts-expect-error panels cannot access a transport or arbitrary RPC.
    context.call('session.close', {});
    // @ts-expect-error panels cannot publish server files.
    context.services.resources.publishFile(input);
    return () => link.remove();
  },
};
void panel;
`);
  const compiler = path.join(root, 'runtime/node_modules/typescript/bin/tsc');
  const declarations = spawnSync(process.execPath, [compiler,
    '--strict', '--noEmit', '--target', 'ES2022', '--module', 'NodeNext', '--moduleResolution', 'NodeNext',
    path.join(packageRoot, 'plugin.d.ts')], { encoding: 'utf8' });
  assert.equal(declarations.status, 0, declarations.stdout + declarations.stderr);
  const checked = spawnSync(process.execPath, [compiler,
    '--strict', '--noEmit', '--target', 'ES2022', '--module', 'NodeNext', '--moduleResolution', 'NodeNext',
    ...files, ...promptFixtures, routed, calls, branchFixture, partRow, permissionsFixture, eventHubFixture, uiFixture], { encoding: 'utf8' });
  assert.equal(checked.status, 0, checked.stdout + checked.stderr);
});

test('packed web-search switches reject null while omission and booleans compile', (t) => {
  const directory = mkdtempSync(path.join(os.tmpdir(), 'dim web search sdk '));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const npmCli = path.join(path.dirname(process.execPath), process.platform === 'win32'
    ? 'node_modules/npm/bin/npm-cli.js' : '../lib/node_modules/npm/bin/npm-cli.js');
  const packed = spawnSync(process.execPath, [npmCli, 'pack', path.join(root, 'npm'),
    '--pack-destination', directory, '--offline', '--ignore-scripts', '--json'], { encoding: 'utf8' });
  assert.equal(packed.status, 0, packed.stderr);
  const archive = path.join(directory, JSON.parse(packed.stdout)[0].filename);
  const packageRoot = path.join(directory, 'node_modules/dimcode');
  mkdirSync(packageRoot, { recursive: true });
  const extracted = spawnSync('tar', ['-xzf', archive, '--strip-components=1', '-C', packageRoot], { encoding: 'utf8' });
  assert.equal(extracted.status, 0, extracted.stderr);
  cpSync(path.join(root, 'runtime/node_modules/@arcships/rutis'),
    path.join(directory, 'node_modules/@arcships/rutis'), { recursive: true });
  const fixture = path.join(directory, 'web-search.mts');
  writeFileSync(fixture, `
import type { InputMessageData, RequestMetadata } from 'dimcode/branch-services.js';
const inputOmitted: InputMessageData = {};
const inputTrue: InputMessageData = { web_search: true };
const inputFalse: InputMessageData = { web_search: false };
// @ts-expect-error Rust rejects an explicit null.
const inputNull: InputMessageData = { web_search: null };
const metadataOmitted: RequestMetadata = {};
const metadataTrue: RequestMetadata = { webSearch: true };
const metadataFalse: RequestMetadata = { webSearch: false };
// @ts-expect-error Rust rejects an explicit null.
const metadataNull: RequestMetadata = { webSearch: null };
void [inputOmitted, inputTrue, inputFalse, inputNull, metadataOmitted, metadataTrue, metadataFalse, metadataNull];
`);
  const compiler = path.join(root, 'runtime/node_modules/typescript/bin/tsc');
  const checked = spawnSync(process.execPath, [compiler,
    '--strict', '--noEmit', '--target', 'ES2022', '--module', 'NodeNext', '--moduleResolution', 'NodeNext',
    fixture], { encoding: 'utf8' });
  assert.equal(checked.status, 0, checked.stdout + checked.stderr);
});
