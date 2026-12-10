import { definePlugin } from '@arcships/rutis'
import type { DimAccount, ManagementMethods } from '../../npm/plugin.js'

export default definePlugin({
  name: 'DimAccountFixture',
  provides: {},
  inject: ['managementMethods', 'dimAccount'],
  async apply(ctx) {
    const account = ctx.use<DimAccount>('dimAccount')
    const methods = ctx.use<ManagementMethods>('managementMethods')
    await methods.register(
      'searchprobe',
      [{ name: 'searchprobe.search', mutating: false, interruption: 'report', progress: false }],
      async (call) => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        const params = call.params as { query: string; count: number }
        try {
          return { kind: 'value', value: { reply: await account.search(params, cancelled) } }
        } catch (error) {
          if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
          return { kind: 'value', value: { error: { code: error.code, message: error.message } } }
        }
      },
    )
  },
})
