import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { MethodReply, PermissionRules, SessionMethods } from '../../npm/plugin.js'
import type { SessionScope } from '../../npm/branch-services.js'

export const part = definePlugin({
  name: 'CommandRulesFixture',
  provides: {},
  inject: ['permissionRules', 'sessionMethods', 'sessionScope'],
  async apply(ctx) {
    const rules = ctx.use<PermissionRules>('permissionRules')
    const identity = await ctx.use<SessionScope>('sessionScope').describe()
    const methods = ctx.use<SessionMethods>('sessionMethods')
    await methods.register(
      'session.commandrules',
      [{ name: 'session.commandrules.read', mutating: false, interruption: 'report', progress: false }],
      async (call): Promise<MethodReply> => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        try {
          return { kind: 'value', value: { sessionId: identity.sessionId, reply: await rules.rules(cancelled) } }
        } catch (error) {
          if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
          return { kind: 'value', value: { sessionId: identity.sessionId, error: { code: error.code, message: error.message } } }
        }
      },
    )
  },
})

export default partRow('session', part)
