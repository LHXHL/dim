import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { BridgeJsonValue, PromptSources, PromptEntry, SessionMethods } from '../../npm/plugin.js'
import type { PromptSourceTarget } from '../../npm/branch-services.js'

function isBridgeJson(value: unknown): value is BridgeJsonValue {
  if (value === null || typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean' || typeof value === 'bigint') return true
  if (Array.isArray(value)) return value.every(isBridgeJson)
  if (typeof value === 'object') return Object.values(value).every(v => v === undefined || isBridgeJson(v))
  return false
}

function isPromptSourceTarget(value: unknown): value is PromptSourceTarget {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false
  if (!('source' in value) || typeof value.source !== 'string' || !('scope' in value)) return false
  const scope = value.scope
  return scope !== null && typeof scope === 'object' && !Array.isArray(scope)
    && 'timeline' in scope && typeof scope.timeline === 'string' && 'kind' in scope
    && (scope.kind === 'branch' || ((scope.kind === 'turn' || scope.kind === 'task') && 'id' in scope && typeof scope.id === 'string'))
}

const part = definePlugin({
  name: 'PromptConsumerFixture',
  provides: {},
  inject: ['promptSources', 'sessionMethods'],
  async apply(ctx) {
    const sources = ctx.use<PromptSources>('promptSources')
    let cancel: () => void = () => {}
    let finished = false
    let pending: Promise<PromptEntry | null> | undefined
    await ctx.use<SessionMethods>('sessionMethods').register(
      'session.promptfixture',
      ['snapshot', 'load', 'start', 'cancel', 'state', 'result', 'duplicate', 'missing', 'abandon'].map(name => ({
        name: `session.promptfixture.${name}`, mutating: false, interruption: 'report', progress: false,
      })),
      async call => {
        const action = call.method.slice('session.promptfixture.'.length)
        if (action === 'snapshot') return { kind: 'value', value: { initial: await sources.initial() } }
        if (action === 'cancel') { cancel(); return { kind: 'value', value: null } }
        if (action === 'state') return { kind: 'value', value: { finished } }
        if (action === 'result') {
          try { return { kind: 'value', value: await pending } }
          catch (error) {
            if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
            const detail: Record<string, BridgeJsonValue> = { code: error.code, message: error.message }
            if ('data' in error && error.data !== null && typeof error.data === 'object' && !Array.isArray(error.data)) {
              const data = error.data as Record<string, unknown>
              if (typeof data.causeCode === 'string') detail.causeCode = data.causeCode
              if ('causeData' in data && data.causeData !== undefined && isBridgeJson(data.causeData)) detail.causeData = data.causeData
            }
            return { kind: 'value', value: { error: detail } }
          }
        }
        if (action === 'duplicate' || action === 'missing') {
          try {
            if (action === 'duplicate') await sources.register('fixture', async () => null)
            else await sources.load({ source: 'missing', scope: { kind: 'branch', timeline: 'main' } }, () => new Promise(() => {}))
            throw new Error('the operation unexpectedly succeeded')
          } catch (error) {
            if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
            return { kind: 'value', value: { code: error.code, message: error.message } }
          }
        }
        const target = call.params.target
        if (!isPromptSourceTarget(target)) throw new Error('invalid prompt target')
        if (action === 'abandon') {
          void sources.load(target, () => new Promise(() => {}))
          return { kind: 'value', value: null }
        }
        if (action === 'load') return { kind: 'value', value: await sources.load(target, () => new Promise(() => {})) }
        if (action === 'start') {
          finished = false
          const cancelled = new Promise<void>(resolve => { cancel = resolve })
          pending = sources.load(target, () => cancelled).finally(() => { finished = true })
          void pending.catch(() => {})
          return { kind: 'value', value: null }
        }
        throw new Error(`unknown operation ${action}`)
      },
    )
  },
})

export default partRow('session', part)
