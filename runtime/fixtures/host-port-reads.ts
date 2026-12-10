import { definePlugin } from '@arcships/rutis'
import type {
  BridgeJsonValue,
  ExecutionSettings,
  ManagementMethods,
  PromptSuggestionSettings,
  ProviderService,
} from '../../npm/plugin.js'

type Model = { providerId: string; modelId: string }

export default definePlugin({
  name: 'HostPortReadsFixture',
  provides: {},
  inject: ['managementMethods', 'executionSettings', 'toolchainSourceHost',
    'promptSuggestionSettings', 'providerService'],
  async apply(ctx) {
    const execution = ctx.use<ExecutionSettings>('executionSettings')
    const toolchains = ctx.use<{ list(request: {}): Promise<BridgeJsonValue> }>('toolchainSourceHost')
    const suggestions = ctx.use<PromptSuggestionSettings>('promptSuggestionSettings')
    const provider = ctx.use<ProviderService>('providerService')
    const methods = ctx.use<ManagementMethods>('managementMethods')
    await methods.register(
      'hostports',
      [{ name: 'hostports.read', mutating: false, interruption: 'report', progress: false }],
      async (call) => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        const { model } = call.params as { model: Model }
        const selectable = await provider.selectable({}) as {
          models: BridgeJsonValue
          modality?: BridgeJsonValue
        }
        return {
          kind: 'value',
          value: {
            execution: await execution.read(cancelled),
            toolchains: await toolchains.list({}),
            suggestions: await suggestions.read(cancelled),
            models: selectable.models,
            modalities: selectable.modality ?? [],
            selection: await provider.resolve({ explicit: model }),
          },
        }
      },
    )
  },
})
