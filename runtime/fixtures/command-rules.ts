import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { MethodReply, SessionMethods } from '../../npm/plugin.js'
import type { SessionScope } from '../../npm/branch-services.js'

export const part = definePlugin({
  name: 'CommandRulesFixture',
  provides: {},
  inject: ['sessionMethods', 'sessionScope'],
  async apply(ctx) {
    const identity = await ctx.use<SessionScope>('sessionScope').describe()
    await ctx.use<SessionMethods>('sessionMethods').register(
      'session.commandrules',
      [{ name: 'session.commandrules.read', mutating: false, interruption: 'report', progress: false }],
      async (): Promise<MethodReply> => {
        try {
          return { kind: 'value', value: { sessionId: identity.sessionId, reply: await ctx.use<SessionScope>('sessionScope').call({ service: 'permissionRules', method: 'rules', args: [] }) } }
        } catch (error) {
          if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
          return { kind: 'value', value: { sessionId: identity.sessionId, error: { code: error.code, message: error.message } } }
        }
      },
    )
  },
})

export default partRow('session', part)
