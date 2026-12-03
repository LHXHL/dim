import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, PromptSettings } from '../../npm/plugin.js'

export default definePlugin({
  name: 'PromptSettingsFixture',
  provides: {},
  inject: ['managementMethods', 'promptSettings'],
  async apply(ctx) {
    const prompt = ctx.use<PromptSettings>('promptSettings')
    await ctx.use<ManagementMethods>('managementMethods').register(
      'promptsettingsprobe',
      [{ name: 'promptsettingsprobe.read', mutating: false, interruption: 'report', progress: false }],
      async () => ({
        kind: 'value',
        value: {
          base: await prompt.base({}),
          skills: await prompt.skills({}),
          summary: await prompt.summary({}),
        },
      }),
    )
  },
})
