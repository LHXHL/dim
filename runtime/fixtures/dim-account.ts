import { definePlugin } from '@arcships/rutis'
import type { DimAccount, ManagementMethods } from '../../npm/plugin.js'

export default definePlugin({
  name: 'DimAccountFixture',
  provides: {},
  inject: ['managementMethods', 'dimAccount'],
  async apply(ctx) {
    const account = ctx.use<DimAccount>('dimAccount')
    await ctx.use<ManagementMethods>('managementMethods').register(
      'searchprobe',
      [{ name: 'searchprobe.search', mutating: false, interruption: 'report', progress: false }],
      async (call: { params: { query: string; count: number } }) => {
        try {
          return { kind: 'value', value: { reply: await account.search(call.params) } }
        } catch (error) {
          if (!(error instanceof Error) || !('code' in error)) throw error
          return { kind: 'value', value: { error: { code: error.code, message: error.message } } }
        }
      },
    )
  },
})
