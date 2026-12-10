import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { BridgeJsonValue, Services, SessionMethods } from '../../npm/plugin.js'

type Params =
  | { operation: 'wait'; timeoutMs: number }
  | { operation: 'declarations' }
  | { operation: 'ordering'; toolName: string }
  | { operation: 'resolveWrite'; toolName: string; input: Record<string, unknown> }
  | { operation: 'execute'; toolName: string; input: Record<string, unknown> }

export const part = definePlugin({
  name: 'WaitToolHostFixture',
  inject: ['sessionScope', 'toolHost', 'sessionMethods'],
  provides: {},
  async apply(ctx) {
    const scope = ctx.use<Services['sessionScope']>('sessionScope')
    const toolHost = ctx.use<Services['toolHost']>('toolHost')
    const methods = ctx.use<SessionMethods>('sessionMethods')
    await methods.register(
      'session.waitface',
      [{ name: 'session.waitface.call', mutating: true, interruption: 'report', progress: false }],
      async (call) => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        const params = call.params as unknown as Params
        try {
          let value: BridgeJsonValue
          switch (params.operation) {
            case 'wait':
              value = await scope.lineCall({
                lineId: 'main',
                service: 'wait',
                method: 'wait',
                args: [{ timeoutMs: params.timeoutMs }],
              })
              break
            case 'declarations':
              value = {
                direct: await toolHost.declarations(),
                routed: await scope.call({
                  service: 'toolHost',
                  method: 'declarations',
                  args: [],
                }),
              }
              break
            case 'ordering': {
              const sample = { id: 'c1', name: params.toolName, input: {} }
              value = {
                direct: await toolHost.ordering(sample),
                routed: await scope.call({
                  service: 'toolHost',
                  method: 'ordering',
                  args: [sample],
                }),
              }
              break
            }
            case 'resolveWrite':
              value = (await toolHost.resolveWrite(
                { id: 'c1', name: params.toolName, input: params.input },
                cancelled,
              )) as unknown as BridgeJsonValue
              break
            case 'execute':
              value = (await toolHost.execute(
                { id: 'c1', name: params.toolName, input: params.input },
                { turnId: 'turn-1', requestId: 'req-1', branchId: 'main' },
                cancelled,
              )) as unknown as BridgeJsonValue
              break
            default:
              throw new Error('unknown fixture operation')
          }
          return { kind: 'value', value }
        } catch (error) {
          if (!(error instanceof Error) || !('code' in error)) throw error
          const data =
            'data' in error ? ((error as { data?: BridgeJsonValue }).data ?? null) : null
          return {
            kind: 'value',
            value: {
              error: {
                code: String((error as { code: unknown }).code),
                message: error.message,
                data,
              },
            },
          }
        }
      },
    )
  },
})

export default partRow('session', part)
