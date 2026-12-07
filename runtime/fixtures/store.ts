import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, MethodReply, Store } from '../../npm/plugin.js'
import { rm } from 'node:fs/promises'

type Call = { method: string; params: any }

/** Calls the generated `store` service with its positional arguments: a
 * catalog read, a removal the store refuses and one it runs with a plugin
 * callback (#2564, #2606). */
export default definePlugin({
  name: 'StoreFixture',
  provides: {},
  inject: ['store', 'managementMethods'],
  async apply(ctx) {
    const store = ctx.use<Store>('store')
    await ctx.use<ManagementMethods>('managementMethods').register(
      'storeprobe',
      ['status', 'catalog', 'refuse', 'remove'].map(name => ({
        name: `storeprobe.${name}`, mutating: true, interruption: 'report', progress: false,
      })),
      async (call: Call): Promise<MethodReply> => {
        const params = call.params
        if (call.method === 'storeprobe.status') return { kind: 'value', value: {} }
        if (call.method === 'storeprobe.catalog') {
          const page = await store.catalog({ cwd: params.cwd }, null, 3, params.hosts, [], () => new Promise<void>(() => {}))
          return {
            kind: 'value',
            value: { page, rows: page.sessions.map(row => [row.sessionId, row.cwd]) },
          }
        }
        if (call.method === 'storeprobe.refuse') {
          let called = false
          try {
            await store.removeWorktree(params.directory, async () => { called = true })
          } catch (error) {
            const code = error instanceof Error && 'code' in error ? error.code : null
            return { kind: 'value', value: { code, called } }
          }
          throw new Error('removal unexpectedly succeeded')
        }
        if (call.method === 'storeprobe.remove') {
          let received: string | null = null
          const removed = await store.removeWorktree(params.directory, async path => {
            received = path
            await rm(path, { recursive: true })
          })
          return { kind: 'value', value: { removed, received } }
        }
        throw new Error(`unknown method ${call.method}`)
      },
    )
  },
})
