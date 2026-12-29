import { definePlugin } from '@arcships/rutis';
import type {
  BranchEvent,
  CallChannel,
  CustomBranchEvent,
  ManagementMethods,
  PartRegistry,
  PluginFiles,
  Services,
  SessionBroadcast,
  SessionMethods,
  Settings,
  SourceDeclaration,
  ToolRegistry,
  AgentProfile,
} from '../../npm/plugin.js';

const greeter = (greeting: string) => definePlugin({
  name: 'ExampleGreeter',
  inject: ['sessionScope'],
  async apply(ctx) {
    const { sessionId } = await ctx.use<Services['sessionScope']>('sessionScope').describe();
    console.warn(`${greeting} ${sessionId}`);
  },
});

const counterProvides = { exampleCounter: { get: 'sync' } } as const;

export const counter = definePlugin({
  name: 'ExampleCounter',
  provides: counterProvides,
  inject: ['dispatcher', 'timeline'],
  async apply(ctx) {
    const dispatcher = ctx.use<Services['dispatcher']>('dispatcher');
    const timeline = ctx.use<Services['timeline']>('timeline');
    let count = 0n;
    let through = 0n;
    const fold = (event: BranchEvent) => {
      if (event.type === 'input' && event.name === 'message') count++;
    };
    await dispatcher.consume('example-counter', ['input/message'], async () => {
      const page = await timeline.query({
        scope: 'branch',
        include_publishing: true,
        query: {
          filter: { op: 'in', value: { kind: 'field', path: 'kind' }, values: ['input/message'] },
          select: { kind: 'count' },
        },
      });
      if (page.result.kind !== 'count') throw new Error('expected a count');
      count = BigInt(page.result.count);
      through = BigInt(page.through);
      return BigInt(page.through);
    }, event => fold(event));
    ctx.provide('exampleCounter', { get: () => ({ count, through }) });
  },
});

export const checkpoints = definePlugin({
  name: 'ExampleCheckpoints',
  provides: {},
  inject: ['dispatcher', 'timeline'],
  async apply(ctx) {
    const dispatcher = ctx.use<Services['dispatcher']>('dispatcher');
    const timeline = ctx.use<Services['timeline']>('timeline');
    type CheckpointEvent = CustomBranchEvent<'myplugin', 'checkpoint', { step: number | bigint }>;
    let steps = 0n;
    const fold = (event: BranchEvent<CheckpointEvent>) => {
      if (event.type === 'myplugin') steps++;
    };
    const release = async (event: BranchEvent<CheckpointEvent>) => {
      if (event.type === 'myplugin') {
        fold(event);
      } else {
        await timeline.append({ type: 'myplugin', name: 'checkpoint', data: { step: steps + 1n } });
      }
    };
    await dispatcher.consume<CheckpointEvent>('example-checkpoints', ['myplugin/*', 'turn/end'], async () => {
      const page = await timeline.query({
        scope: 'branch',
        include_publishing: true,
        query: {
          filter: { op: 'prefix', value: { kind: 'field', path: 'kind' }, prefix: 'myplugin/' },
          select: { kind: 'count' },
        },
      });
      if (page.result.kind !== 'count') throw new Error('expected a count');
      steps = BigInt(page.result.count);
      return BigInt(page.through);
    }, event => release(event));
  },
});

export const processManagement = definePlugin({
  name: 'ExampleProcess',
  inject: ['managementMethods'],
  provides: {},
  async apply(ctx) {
    await ctx.use<ManagementMethods>('managementMethods').register(
      'example',
      [{ name: 'example.status', mutating: false, interruption: 'report', progress: false }],
      async call => ({ kind: 'value', value: { method: call.method, params: call.params } }),
    );
  },
});

export const notebook = definePlugin({
  name: 'Notebook',
  inject: ['pluginFiles'],
  provides: { notebook: { read: 'async', replace: 'async' } },
  async apply(ctx) {
    const files = ctx.use<PluginFiles>('pluginFiles');
    ctx.provide('notebook', {
      async read() {
        return files.withLock({ name: 'notebook/state.json' }, async text => ({ value: text }));
      },
      async replace(text: string) {
        return files.withLock({ name: 'notebook/state.json' }, async () => ({ text, value: null }));
      },
    });
  },
});

const webSettings: SourceDeclaration = {
  source: 'web',
  userFile: 'web.json',
  schema: {
    type: 'object',
    properties: { maxResults: { type: 'integer', minimum: 1, default: 5 } },
    additionalProperties: false,
  },
};

const neverCancel = () => new Promise<void>(() => {});

const profileOmitted: AgentProfile = { name: 'agent', description: '' };
const profileEmpty: AgentProfile = { name: 'agent', description: '', skills: [] };
const profileSelected: AgentProfile = { name: 'agent', description: '', skills: ['docs-style'] };
// @ts-expect-error Rust optional_non_null rejects an explicit null.
const profileNull: AgentProfile = { name: 'agent', description: '', skills: null };
void [profileOmitted, profileEmpty, profileSelected, profileNull];

export const settingsOwner = definePlugin({
  name: 'Web',
  inject: ['settings', 'partRegistry'],
  async apply(ctx) {
    const settings = ctx.use<Settings>('settings');
    const source = await settings.register(webSettings);
    const current = await settings.read({ source, scope: 'user' }, neverCancel);
    if (typeof current !== 'object' || current === null || Array.isArray(current)) {
      throw new Error('expected settings object');
    }
    await settings.change(
      { source, scope: 'user' },
      async document => (
        typeof document === 'object' && document !== null && !Array.isArray(document)
          ? { ...document, maxResults: 10 }
          : { maxResults: 10 }
      ),
      neverCancel,
    );
    await ctx.use<PartRegistry>('partRegistry').registerDefinition(
      'session',
      'Web',
      definePlugin({ name: 'WebSession', inject: ['settings'], async apply() {} }),
    );
  },
});

export const sessionExample = definePlugin({
  name: 'SessionExample',
  inject: ['toolRegistry', 'sessionMethods'],
  provides: {},
  async apply(ctx) {
    await ctx.use<ToolRegistry>('toolRegistry').register(
      {
        name: 'example_echo',
        description: 'Echo supplied text',
        source: 'extension',
        risk: 'session',
        inputSchema: {
          type: 'object',
          properties: { text: { type: 'string' } },
          required: ['text'],
          additionalProperties: false,
        },
      },
      async call => {
        if (typeof call.arguments.text !== 'string') {
          return { content: 'text must be a string', isError: true };
        }
        return { content: call.arguments.text };
      },
    );

    const methods = ctx.use<SessionMethods>('sessionMethods');
    await methods.register(
      'session.example',
      [{ name: 'session.example.echo', mutating: false, interruption: 'report', progress: true }],
      async call => {
        await methods.progress(call.callId, { phase: 'started' });
        return { kind: 'value', value: call.params };
      },
    );
  },
});

export const streamingExample = definePlugin({
  name: 'StreamingExample',
  inject: ['sessionMethods', 'callChannel'],
  provides: {},
  async apply(ctx) {
    const channel = ctx.use<CallChannel>('callChannel');
    await ctx.use<SessionMethods>('sessionMethods').register(
      'session.example',
      [{
        name: 'session.example.stream',
        mutating: false,
        interruption: 'drain',
        progress: false,
        notifications: ['session.example.changed'],
      }],
      async call => {
        const connectionId = call.origin?.connectionId;
        if (connectionId) {
          await channel.notify({
            connectionId,
            callId: call.callId,
            method: 'session.example.changed',
            params: { step: 'done' },
          });
          void channel.closed({ connectionId }).then(() => {});
        }
        return { kind: 'value', value: null };
      },
    );
  },
});

export const observer = definePlugin({
  name: 'SessionObserver',
  provides: {},
  inject: ['sessionScope', 'sessionLifecycle'],
  async apply(ctx) {
    const description = await ctx.use<Services['sessionScope']>('sessionScope').describe();
    const { sessionId, config } = description;
    const lifecycle = ctx.use<Services['sessionLifecycle']>('sessionLifecycle');
    let closed = false;
    void lifecycle.closing().then(() => { closed = true; });
    ctx.effect(() => { closed = true; });
    if (config.interactive === false) return;
    ctx.on(`session/${sessionId}`, (record: SessionBroadcast) => {
      if (closed || record.kind !== 'event') return;
      console.info(record.branchId, record.event.type, record.event.name);
    });
  },
});

export default definePlugin({
  name: 'Example',
  inject: ['partRegistry'],
  async apply(ctx, config: { greeting: string }) {
    const parts = ctx.use<Services['partRegistry']>('partRegistry');
    await parts.registerDefinition('session', 'ExampleGreeter', greeter(config.greeting));
    await parts.registerDefinition('branch', 'ExampleCounter', counter);
  },
});
