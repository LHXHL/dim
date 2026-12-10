import { createConnection } from 'node:net'
import { once } from 'node:events'
import { definePlugin, type Plugin } from '@arcships/rutis'
import type { ManagementMethods, MethodDeclaration, Settings, SourceDeclaration, SourceId } from '../../npm/plugin.js'
import provides from './process-part.json' with { type: 'json' }
import sources from './settings-owner.settings.json' with { type: 'json' }

let applied = 0
export default definePlugin({
  name: 'ProcessTypeScriptFixture',
  provides: provides as Plugin['provides'],
  inject: ['settings', 'managementMethods'],
  async apply(ctx, config: {
    failAfter?: number; badMethods?: boolean;
    holdApply?: { host: string; port: number };
  }) {
    const generation = ++applied
    if (config.failAfter && generation >= config.failAfter) throw new Error('fixture apply failure')
    const settings = ctx.use<Settings>('settings')
    const ids = new Map<string, SourceId>()
    for (const declaration of sources as SourceDeclaration[]) {
      ids.set(declaration.source, await settings.register(declaration))
    }
    let stopped = false
    let calls = 0
    const pending = new Set<Promise<void>>()
    ctx.effect(async () => {
      await Promise.all(pending)
      stopped = true
    })
    const alive = () => { if (stopped) throw new Error('original row already disposed') }
    const hold = async (address: { host: string; port: number }) => {
      const socket = createConnection(address)
      ctx.effect(() => { socket.destroy() })
      await once(socket, 'data')
    }
    if (config.holdApply) await hold(config.holdApply)
    const status = () => ({ generation, pid: process.pid, calls, alive: !stopped })
    ctx.provide('exampleProcess', { status() { alive(); return status() } })
    const declarations: MethodDeclaration[] = config.badMethods
      ? [{ name: 'outside.status', mutating: false, interruption: 'report', progress: false }]
      : ['status', 'read', 'error', 'malformed', 'undefined', 'report', 'drain'].map(name => ({
        name: `example.${name}`, mutating: false,
        interruption: name === 'drain' ? 'drain' : 'report', progress: true,
      }))
    const methods = ctx.use<ManagementMethods>('managementMethods')
    await methods.register(
      'example', declarations,
      async (call) => {
        const cancelled = () => methods.cancelled(call.callId).then(c => { if (!c) return new Promise<void>(() => {}) })
        let done!: () => void
        const settled = new Promise<void>(resolve => { done = resolve })
        pending.add(settled)
        try {
          alive()
          calls++
          if (call.method === 'example.error') return { code: 'fixture_error', message: 'fixture error' }
          if (call.method === 'example.malformed') return { extra: true } as never
          if (call.method === 'example.undefined') return { kind: 'value' }
          if (call.method === 'example.read') {
            const source = ids.get('example')
            if (!source) return { code: 'unknown_source', message: 'example source not registered' }
            try {
              const value = await settings.read({ source, scope: 'user' }, cancelled)
              return { kind: 'value', value }
            } catch (error) {
              if (!(error instanceof Error) || !('code' in error) || typeof error.code !== 'string') throw error
              return { code: error.code, message: error.message }
            }
          }
          await methods.progress(call.callId, { phase: 'started', generation })
          const held = call.method === 'example.report' || call.method === 'example.drain'
          if (held) await methods.cancelled(call.callId)
          alive()
          await methods.progress(call.callId, { phase: 'settled', generation })
          return { kind: 'value', value: { ...status(), params: call.params, callId: call.callId, cancelled: held } }
        } finally {
          pending.delete(settled)
          done()
        }
      },
    )
  },
})
