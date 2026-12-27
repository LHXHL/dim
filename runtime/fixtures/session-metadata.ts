import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import provides from './session-metadata.json' with { type: 'json' }
import type { JsonValue, SessionMethods, Store } from '../../npm/plugin.js'

type Envelope = { ok: boolean; value?: JsonValue; error?: { code: string; message: string } }
type MethodCall = { method: string; params: { sessionId: string; [key: string]: unknown } }

// Uses `store` as SessionTitle does (session-title-metadata §12): `metadata`
// reads the title, `setTitle` writes it. The method answers an envelope so
// the client sees the store's failure code (`conflict`, `not_found`).
export const part = definePlugin({
  name: 'SessionTitleFixture',
  provides,
  inject: ['store', 'sessionMethods'],
  async apply(ctx) {
    const store = ctx.use<Store>('store')
    const envelope = async (run: () => Promise<JsonValue>): Promise<Envelope> => {
      try {
        return { ok: true, value: await run() }
      } catch (error) {
        const failure = error as { code?: string; message?: string }
        return { ok: false, error: { code: failure.code ?? 'storage', message: failure.message ?? String(error) } }
      }
    }
    await ctx.use<SessionMethods>('sessionMethods').register(
      'session.titles',
      ['read', 'set'].map(name => ({
        name: `session.titles.${name}`, mutating: false, interruption: 'report', progress: false,
      })),
      async (call: MethodCall) => {
        const { sessionId, expectedRevision, title } = call.params as {
          sessionId: string; expectedRevision?: number; title?: { text: string; source: 'auto' | 'manual' } | null
        }
        const reply = call.method.endsWith('.read')
          ? await envelope(async () => {
            const metadata = await store.metadata({ sessionId })
            return { revision: Number(metadata.revision), title: metadata.title ?? null }
          })
          : await envelope(async () => ({
            revision: Number(await store.setTitle({ sessionId, expectedRevision: expectedRevision ?? 0, title: title ?? null })),
          }))
        return { kind: 'value', value: reply }
      },
    )
  },
})

export default partRow('session', part)
