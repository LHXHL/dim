import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { HookSources, MethodReply, SessionGrants, SessionMethods } from '../../npm/plugin.js'
import type { SessionScope } from '../../npm/branch-services.js'

export const part = definePlugin({
  name: 'SessionPortReadsFixture',
  provides: {},
  inject: ['hookSources', 'sessionGrants', 'sessionMethods', 'sessionScope'],
  async apply(ctx) {
    const hookSources = ctx.use<HookSources>('hookSources')
    const sessionGrants = ctx.use<SessionGrants>('sessionGrants')
    const identity = await ctx.use<SessionScope>('sessionScope').describe()
    const methods = ctx.use<SessionMethods>('sessionMethods')
    await methods.register(
      'session.ports',
      [{ name: 'session.ports.read', mutating: false, interruption: 'report', progress: false }],
      async (call): Promise<MethodReply> => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        return {
          kind: 'value',
          value: {
            sessionId: identity.sessionId,
            hooks: await hookSources.read({}, cancelled),
            grants: await sessionGrants.read({}, cancelled),
          },
        }
      },
    )
  },
})

export default partRow('session', part)
