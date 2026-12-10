import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { PromptSources, PromptEntry } from '../../npm/plugin.js'
import type { SessionScope } from '../../npm/branch-services.js'

const part = definePlugin<{ gate: string }>({
  name: 'PromptSourceFixture',
  provides: {},
  inject: ['promptSources', 'sessionScope'],
  async apply(ctx, config) {
    const identity = await ctx.use<SessionScope>('sessionScope').describe()
    const prompts = ctx.use<PromptSources>('promptSources')
    await prompts.register('fixture', async (target, loadId) => {
      if (target.scope.kind === 'turn') {
        const id = target.scope.id
        let finished = false
        void prompts.cancelled(loadId).then(async cancelled => {
          if (cancelled && !finished) await fetch(`${config.gate}/cancel/${id}`)
        })
        await fetch(`${config.gate}/load/${id}`)
        finished = true
        if (id === 'abandoned') await fetch(`${config.gate}/settled/${id}`)
        if (id === 'cancel-error') throw Object.assign(new Error('source cancelled'), { code: 'cancelled' })
        if (id === 'fail-error') throw Object.assign(new Error('source failed'), { code: 'rate_limit', data: { retryAfter: 5 } })
      }
      const entry: PromptEntry = {
        source: target.source, scope: target.scope, version: '1',
        body: identity.sessionId, delivery: 'context', order: 0,
      }
      return entry
    })
  },
})

export default partRow('session', part)
