import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { ProviderService, SessionMethods } from '../../npm/plugin.d.ts'
import provides from './provider-service.json' with { type: 'json' }

export const part = definePlugin({
  name: 'ProviderServiceFixture',
  inject: ['providerService', 'sessionMethods'],
  provides,
  async apply(ctx) {
    const provider = ctx.use<ProviderService>('providerService')
    await ctx.use<SessionMethods>('sessionMethods').register(
      'session.provider',
      [{ name: 'session.provider.invoke', mutating: false, interruption: 'report', progress: false }],
      async (call: { params: { request: Parameters<ProviderService['invoke']>[0]; cancellable?: boolean } }, cancelled: Promise<void>) => {
        try {
          const reply = call.params.cancellable
            ? await provider.invoke(call.params.request, () => cancelled)
            : await provider.invoke(call.params.request)
          return { kind: 'value', value: reply }
        } catch (error) {
          if (!(error instanceof Error) || !('code' in error)) throw error
          return { kind: 'value', value: { error: { code: error.code, message: error.message } } }
        }
      },
    )
  },
})

export default partRow('session', part)
