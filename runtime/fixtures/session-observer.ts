import { appendFileSync } from 'node:fs'
import { definePlugin } from '@arcships/rutis'
import { partRow } from './part-row.ts'
import type { Services, SessionMethods } from '../../npm/plugin.js'
import provides from './session-observer.json' with { type: 'json' }

export function observer(namespace: string, declaration: Record<string, Record<string, string>>) {
  return definePlugin({
    name: `SessionObserverFixture(${namespace})`,
    provides: declaration,
    inject: ['sessionScope', 'sessionLifecycle', 'sessionMethods'],
    async apply(ctx, options: { lifecycleFile?: string }) {
      const generation = crypto.randomUUID()
      const records: any[] = []
      const changed = new Set<() => void>()
      const scope = ctx.use<Services['sessionScope']>('sessionScope')
      const description = await scope.describe()
      const lifecycle = ctx.use<Services['sessionLifecycle']>('sessionLifecycle')
      const binding = description
      let closed = false
      let hold = false
      let entered = false
      let throwing = false
      let release: (() => void) | undefined
      let keepEntered = false
      let keepSettled = false
      let releaseKeep: (() => void) | undefined
      let failKeep: ((error: Error) => void) | undefined
      let work: Promise<void> | undefined
      let settled = false
      const notify = () => { for (const wake of changed) wake() }
      const until = async (ready: () => boolean) => {
        while (!ready()) await new Promise<void>(resolve => {
          const wake = () => { changed.delete(wake); resolve() }
          changed.add(wake)
        })
      }
      let end!: () => void
      const ended = new Promise<void>(resolve => { end = resolve })
      const stop = () => { closed = true; release?.(); end(); notify() }
      void lifecycle.closing().then(stop)
      ctx.signal.addEventListener('abort', stop)
      ctx.effect(async () => {
        stop()
        await work
        if (options.lifecycleFile) appendFileSync(options.lifecycleFile, JSON.stringify({
          generation, sessionId: binding.sessionId, closed, settled,
          count: records.length,
        }) + '\n')
      })
      ctx.on(`session/${binding.sessionId}`, async (broadcast: any) => {
        if (broadcast.kind !== 'event' || closed) return
        const record = { sessionId: binding.sessionId, branchId: broadcast.branchId, event: broadcast.event }
        work ??= ended.then(() => { settled = true })
        records.push(record); notify()
        if (hold && record.event.type === 'input' && record.event.name === 'applied') {
          hold = false
          entered = true; notify()
          await new Promise<void>(resolve => { release = resolve })
        }
        if (throwing) { throwing = false; throw new Error('fixture listener failure') }
      })
      await ctx.use<SessionMethods>('sessionMethods').register(
        namespace,
        ['status', 'through', 'arm', 'entered', 'release', 'throw', 'activated', 'keep_session', 'keep_hang', 'keep_entered', 'keep_settled', 'release_keep', 'fail_keep'].map(name => ({
          name: `${namespace}.${name}`, mutating: false, interruption: 'report', progress: false,
        })),
        async (
          call: { method: string; params: { sequence?: number; after?: number; branchId?: string; mode?: string; value?: any } },
        ) => {
          const action = call.method.slice(namespace.length + 1)
          if (action === 'arm') { hold = true; entered = false }
          if (action === 'entered') await until(() => entered || closed)
          if (action === 'release') { hold = false; release?.() }
          if (action === 'throw') throwing = true
          if (action === 'activated') return { kind: 'value', value: await lifecycle.activated() }
          if (action === 'keep_entered') {
            await until(() => keepEntered || closed)
            return { kind: 'value', value: keepEntered }
          }
          if (action === 'keep_settled') {
            await until(() => keepSettled || closed)
            return { kind: 'value', value: keepSettled }
          }
          if (action === 'release_keep') {
            releaseKeep?.()
            return { kind: 'value', value: true }
          }
          if (action === 'fail_keep') {
            failKeep?.(new Error('keep interrupted'))
            return { kind: 'value', value: true }
          }
          if (action === 'keep_hang') {
            keepEntered = false
            keepSettled = false
            void scope.keep(async () => {
              keepEntered = true; notify()
              await new Promise<void>(() => {})
            }).catch(() => {}).finally(() => { keepSettled = true; notify() })
            await until(() => keepEntered || keepSettled || closed)
            return { kind: 'value', value: { entered: keepEntered } }
          }
          if (action === 'keep_session') {
            keepEntered = false
            keepSettled = false
            try {
              const value = await scope.keep(async () => {
                keepEntered = true; notify()
                if (call.params.mode === 'fail') {
                  await new Promise<void>((_, reject) => { failKeep = reject })
                } else {
                  await new Promise<void>(resolve => { releaseKeep = resolve })
                }
                return call.params.value ?? null
              })
              return { kind: 'value', value }
            } finally {
              keepSettled = true; notify()
            }
          }
          if (action === 'through') await until(() => closed || records.some(record =>
            record.branchId === (call.params.branchId ?? 'main') && record.event.sequence === call.params.sequence))
          return { kind: 'value', value: {
            binding, generation, pid: process.pid, closed,
            eligible: binding.config.interactive !== false && binding.config.collaborationRole === 'leader',
            records: records.filter(record => record.event.sequence > (call.params.after ?? 0)
              && (call.params.sequence === undefined
                || (record.branchId === (call.params.branchId ?? 'main')
                  && record.event.sequence <= call.params.sequence))),
          } }
        },
      )
    },
  })
}

export default partRow('session', observer('session.observer', provides))
