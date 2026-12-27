import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, MethodReply, Store } from '../../npm/plugin.js'

export default definePlugin({
  name: 'StorageReportFixture',
  provides: {},
  inject: ['managementMethods', 'store'],
  async apply(ctx) {
    const store = ctx.use<Store>('store')
    await ctx.use<ManagementMethods>('managementMethods').register(
      'storagereportprobe',
      [{ name: 'storagereportprobe.report', mutating: false, interruption: 'report', progress: false }],
      async (call: { method: string; params: any }): Promise<MethodReply> => {
        if (call.method !== 'storagereportprobe.report') throw new Error('unknown method')
        return { kind: 'value', value: await store.storageReport({}) }
      },
    )
  },
})
