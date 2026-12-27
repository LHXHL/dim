import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, MethodReply, Store } from '../../npm/plugin.js'

type Call = { method: string; params: any }

export default definePlugin({
  name: 'StoreFixture',
  provides: {},
  inject: ['store', 'managementMethods'],
  async apply(ctx) {
    const store = ctx.use<Store>('store')
    await ctx.use<ManagementMethods>('managementMethods').register(
      'storeprobe',
      ['status', 'catalog'].map(name => ({
        name: `storeprobe.${name}`, mutating: true, interruption: 'report', progress: false,
      })),
      async (call: Call): Promise<MethodReply> => {
        const params = call.params
        if (call.method === 'storeprobe.status') return { kind: 'value', value: {} }
        if (call.method === 'storeprobe.catalog') {
          const page = await store.catalog(
            { request: { cwd: params.cwd }, agent: null, version: 3, hosts: params.hosts, closed: [] },
            () => new Promise<void>(() => {}),
          )
          return {
            kind: 'value',
            value: { page, rows: page.sessions.map(row => [row.sessionId, row.cwd]) },
          }
        }
        throw new Error(`unknown method ${call.method}`)
      },
    )
  },
})
