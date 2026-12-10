import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, PromptSettings } from '../../npm/plugin.js'

export default definePlugin({
  name: 'PromptSettingsFixture',
  provides: {},
  inject: ['managementMethods', 'promptSettings'],
  async apply(ctx) {
    const prompt = ctx.use<PromptSettings>('promptSettings')
    const methods = ctx.use<ManagementMethods>('managementMethods')
    await methods.register(
      'promptsettingsprobe',
      [{ name: 'promptsettingsprobe.read', mutating: false, interruption: 'report', progress: false }],
      async (call) => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        return {
          kind: 'value',
          value: {
            base: await prompt.base(cancelled),
            skills: await prompt.skills(cancelled),
            summary: await prompt.summary(cancelled),
          },
        }
      },
    )
  },
})
