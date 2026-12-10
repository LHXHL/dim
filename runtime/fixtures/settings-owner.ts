import { definePlugin } from '@arcships/rutis'
import provides from './settings-owner.json' with { type: 'json' }
import sources from './settings-owner.settings.json' with { type: 'json' }
import type {
  BridgeJsonValue,
  PartRegistry,
  SessionMethods,
  Settings,
  SettingsScope,
  SourceDeclaration,
  SourceId,
} from '../../npm/plugin.js'

type MethodCall = { callId: string; method: string; params: { sessionId: string; [key: string]: unknown } }

function formatError(error: unknown) {
  if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
  const payload: { code: string; message: string; data?: BridgeJsonValue } = {
    code: error.code,
    message: error.message,
  }
  if ('data' in error && error.data !== undefined) {
    payload.data = error.data as BridgeJsonValue
  }
  return { ok: false, error: payload }
}

function resolveSource(ids: ReadonlyMap<string, SourceId>, raw: unknown): SourceId {
  if (typeof raw === 'string') {
    const id = ids.get(raw)
    if (!id) throw new Error(`unknown fixture source ${raw}`)
    return id
  }
  return raw as SourceId
}

// The owner of source `example` (settings-service §11): it reads and changes
// its document through `settings`, and also forwards the client draft path
// (`readUser` / `replaceUser`) and `declaredSources` for parity tests.
// It also records the Settings events it listens to on the bus (§4.4).
function ownerPart(ids: ReadonlyMap<string, SourceId>) {
  return definePlugin({
    name: 'SettingsOwnerFixture',
    provides,
    inject: ['settings', 'sessionMethods'],
    async apply(ctx) {
      const settings = ctx.use<Settings>('settings')
      const events: { name: string; payload: BridgeJsonValue }[] = []
      for (const name of ['settings/example', 'settings/projects']) {
        ctx.on(name, (payload: unknown) => { events.push({ name, payload: payload as BridgeJsonValue }) })
      }
      const methods = ctx.use<SessionMethods>('sessionMethods')
      await methods.register(
        'session.example',
        ['read', 'change', 'read_user', 'replace_user', 'events', 'declared'].map(name => ({
          name: `session.example.${name}`, mutating: false, interruption: 'report', progress: false,
        })),
        async (call: MethodCall) => {
          const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
          const { sessionId: _, ...request } = call.params
          if (call.method.endsWith('.declared')) {
            const instance = typeof request.instance === 'string' ? request.instance : undefined
            const value = await settings.declaredSources(instance === undefined ? {} : { instance })
            return { kind: 'value', value }
          }
          if (call.method.endsWith('.events')) return { kind: 'value', value: events }
          try {
            if (call.method.endsWith('.read')) {
              const source = resolveSource(ids, request.source)
              const value = await settings.read(
                { source, scope: request.scope as SettingsScope },
                cancelled,
              )
              return { kind: 'value', value: { ok: true, value } }
            }
            if (call.method.endsWith('.change')) {
              const source = resolveSource(ids, request.source)
              const reject = request.reject as { code: string; message: string } | undefined
              const document = request.document as BridgeJsonValue
              const value = await settings.change(
                { source, scope: request.scope as SettingsScope },
                async () => {
                  if (reject) {
                    throw Object.assign(new Error(reject.message), { code: reject.code })
                  }
                  return document
                },
                cancelled,
              )
              return { kind: 'value', value: { ok: true, value } }
            }
            if (call.method.endsWith('.read_user')) {
              const value = await settings.readUser(
                { source: request.source as string, scope: request.scope as SettingsScope },
                cancelled,
              )
              return { kind: 'value', value: { ok: true, value } }
            }
            const value = await settings.replaceUser(
              {
                source: request.source as string,
                scope: request.scope as SettingsScope,
                expectedRevision: request.expectedRevision as string,
                document: request.document as BridgeJsonValue,
              },
              cancelled,
            )
            return { kind: 'value', value: { ok: true, value } }
          } catch (error) {
            return { kind: 'value', value: formatError(error) }
          }
        },
      )
    },
  })
}

export default definePlugin<{ settings?: SourceDeclaration[] }>({
  name: 'SettingsOwner',
  inject: ['settings', 'partRegistry'],
  async apply(ctx, config) {
    const settings = ctx.use<Settings>('settings')
    const ids = new Map<string, SourceId>()
    for (const declaration of config?.settings ?? sources as SourceDeclaration[]) {
      ids.set(declaration.source, await settings.register(declaration))
    }
    await ctx.use<PartRegistry>('partRegistry').registerDefinition('session', 'SettingsOwnerFixture', ownerPart(ids))
  },
})
