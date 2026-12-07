import { createConnection } from 'node:net'
import { once } from 'node:events'
import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { PluginFiles, SessionMethods } from '../../npm/plugin.js'

export const part = definePlugin({
  name: 'PublicFilesSessionFixture',
  inject: ['pluginFiles', 'sessionMethods'],
  provides: {},
  async apply(ctx, config: { gate: { host: string; port: number } }) {
    const files = ctx.use<PluginFiles>('pluginFiles')
    let pending: Promise<unknown> | undefined
    ctx.effect(() => pending as Promise<void> | undefined)
    await ctx.use<SessionMethods>('sessionMethods').register(
      'session.files',
      ['read', 'write', 'hold', 'too_large'].map(name => ({
        name: `session.files.${name}`, mutating: name !== 'read',
        interruption: 'drain', progress: false,
      })),
      async call => {
        if (call.method === 'session.files.hold') {
          let started!: () => void
          const connected = new Promise<void>(resolve => { started = resolve })
          pending = files.withLock({ name: 'public-files/state.json' }, async () => {
            const socket = createConnection(config.gate)
            try {
              await once(socket, 'connect')
              started()
              await once(socket, 'data')
              return { text: 'settled public Session text', value: null }
            } finally { socket.destroy() }
          })
          await connected
          return { kind: 'value', value: null }
        }
        if (call.method === 'session.files.too_large') {
          try {
            await files.withLock({ name: 'public-files/state.json' }, async () => ({
              text: 'x'.repeat(16 * 1024 * 1024 + 1),
              value: { ok: true },
            }))
            return { kind: 'value', value: { ok: true } }
          } catch (error) {
            const failure = error as { name?: string; code?: string; message?: string }
            const code = ({ InvalidData: 'invalid_data', InvalidPath: 'invalid_path', Io: 'io', Closed: 'closed', Cancelled: 'cancelled' } as Record<string, string>)[failure.code ?? ''] ?? failure.code ?? ''
            return { kind: 'value', value: {
              ok: false, name: failure.name ?? '', code, message: String(failure.message ?? error),
            } }
          }
        }
        const result = await files.withLock({ name: 'public-files/state.json' }, async current => {
          if (call.method === 'session.files.write') {
            return { text: 'public Session text', value: { ok: true, value: { ok: true, value: null } } }
          }
          return { text: null, value: { ok: true, value: { ok: true, value: current } } }
        })
        return { kind: 'value', value: result }
      },
    )
  },
})

export default partRow('session', part)
