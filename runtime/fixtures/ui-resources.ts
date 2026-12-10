import { definePlugin } from '@arcships/rutis'
import type { SessionScope } from '../../npm/branch-services.js'
import type {
  SessionMethods,
  UiResources,
  ResourceRef,
  ResourceErrorThrown,
} from '../../npm/plugin.js'
import { partRow } from './part-row.ts'

const part = definePlugin({
  name: 'UiResourceFixture',
  inject: ['sessionMethods', 'sessionScope', 'uiResources'],
  async apply(ctx, config: { path: string }) {
    const resources = ctx.use<UiResources>('uiResources')
    const scope = ctx.use<SessionScope>('sessionScope')
    await ctx.use<SessionMethods>('sessionMethods').register('session.preview', [
      { name: 'session.preview.publish', mutating: true, interruption: 'report', progress: false },
      { name: 'session.preview.stat', mutating: false, interruption: 'report', progress: false },
      { name: 'session.preview.read', mutating: false, interruption: 'report', progress: false },
      { name: 'session.preview.routed', mutating: false, interruption: 'report', progress: false },
      { name: 'session.preview.errors', mutating: false, interruption: 'report', progress: false },
      { name: 'session.preview.withdraw', mutating: true, interruption: 'report', progress: false },
    ], async call => {
      if (call.method === 'session.preview.publish') {
        const reference = await resources.publishFile({ path: config.path, mediaType: 'text/plain' })
        return { kind: 'value', value: { sessionId: reference.sessionId, id: reference.id } }
      }
      if (call.method === 'session.preview.stat') {
        const stat = await resources.stat({ id: call.params.id as string })
        return {
          kind: 'value',
          value: {
            total: Number(stat.total),
            mediaType: stat.mediaType,
            attachment: stat.attachment,
          },
        }
      }
      if (call.method === 'session.preview.read') {
        const page = await resources.read({
          id: call.params.id as string,
          offset: call.params.offset as number | undefined,
          limit: call.params.limit as number | undefined,
        })
        return {
          kind: 'value',
          value: {
            offset: Number(page.offset),
            bytes: Number(page.bytes),
            total: Number(page.total),
            mediaType: page.mediaType,
            data: page.data,
          },
        }
      }
      if (call.method === 'session.preview.routed') {
        const id = call.params.id as string
        const stat = await scope.call({ service: 'uiResources', method: 'stat', args: [{ id }] })
        const page = await scope.call({
          service: 'uiResources',
          method: 'read',
          args: [{ id, offset: 0, limit: 6 }],
        })
        return {
          kind: 'value',
          value: {
            total: Number(stat.total),
            mediaType: stat.mediaType,
            attachment: stat.attachment,
            bytes: Number(page.bytes),
            data: page.data,
          },
        }
      }
      if (call.method === 'session.preview.errors') {
        const id = call.params.id as string
        const capture = async (action: () => Promise<unknown>) => {
          try {
            await action()
            return null
          } catch (error) {
            const thrown = error as ResourceErrorThrown
            return { code: thrown.code, dataCode: thrown.data?.code ?? null }
          }
        }
        return {
          kind: 'value',
          value: {
            missing: await capture(() => resources.stat({ id: 'missing-resource' })),
            zeroLimit: await capture(() => resources.read({ id, limit: 0 })),
            pastEnd: await capture(() => resources.read({ id, offset: 999999 })),
            relativePath: await capture(() => resources.publishFile({ path: 'relative.txt', mediaType: 'text/plain' })),
          },
        }
      }
      await resources.withdraw(call.params.reference as ResourceRef)
      return { kind: 'value', value: {} }
    })
  },
})
export default partRow('session', part)
