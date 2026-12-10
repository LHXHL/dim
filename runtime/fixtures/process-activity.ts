import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, ProcessActivity } from '../../npm/plugin.js'

export default definePlugin({
  name: 'ProcessActivityFixture',
  provides: {},
  inject: ['processActivity', 'managementMethods'],
  async apply(ctx) {
    const activity = ctx.use<ProcessActivity>('processActivity')
    const methods = ctx.use<ManagementMethods>('managementMethods')
    let releaseHold: (() => void) | null = null
    let holdEntered = false
    let holdSettled = false
    let waitNotify: (() => void) | null = null
    const notify = () => { waitNotify?.(); waitNotify = null }
    const until = async (ready: () => boolean) => {
      while (!ready()) await new Promise<void>(resolve => { waitNotify = resolve })
    }
    await methods.register(
      'activityprobe',
      ['value', 'void', 'fail', 'hold_start', 'hold_release', 'hold_hang', 'holds', 'introspect'].map(name => ({
        name: `activityprobe.${name}`,
        mutating: false,
        interruption: 'report',
        progress: false,
      })),
      async call => {
        if (call.method === 'activityprobe.value') {
          let during = 0n
          const kept = await activity.keep(async () => {
            during = BigInt(await activity.holds())
            return { kept: 42 }
          })
          return { kind: 'value', value: { kept, during: Number(during), after: Number(await activity.holds()) } }
        }
        if (call.method === 'activityprobe.void') {
          const kept = await activity.keep(async () => {})
          return { kind: 'value', value: { kept, after: Number(await activity.holds()) } }
        }
        if (call.method === 'activityprobe.fail') {
          try {
            await activity.keep(async () => {
              throw Object.assign(new Error('work failed'), { code: 'boom' })
            })
            return { kind: 'value', value: { failed: false } }
          } catch (error) {
            const failure = error as { code?: string; message?: string; data?: { causeCode?: string } }
            return {
              kind: 'value',
              value: {
                failed: true,
                code: failure.code ?? null,
                message: failure.message ?? null,
                causeCode: failure.data?.causeCode ?? null,
                after: Number(await activity.holds()),
              },
            }
          }
        }
        if (call.method === 'activityprobe.hold_start') {
          holdEntered = false
          holdSettled = false
          void activity.keep(async () => {
            holdEntered = true
            notify()
            await new Promise<void>(resolve => { releaseHold = resolve })
            return 'released'
          }).catch(() => {}).finally(() => {
            holdSettled = true
            notify()
          })
          await until(() => holdEntered || holdSettled)
          return { kind: 'value', value: { entered: holdEntered, holds: Number(await activity.holds()) } }
        }
        if (call.method === 'activityprobe.hold_release') {
          releaseHold?.()
          releaseHold = null
          await until(() => holdSettled)
          return { kind: 'value', value: { settled: holdSettled, holds: Number(await activity.holds()) } }
        }
        if (call.method === 'activityprobe.hold_hang') {
          holdEntered = false
          holdSettled = false
          void activity.keep(async () => {
            holdEntered = true
            notify()
            await new Promise<void>(() => {})
          }).catch(() => {}).finally(() => {
            holdSettled = true
            notify()
          })
          await until(() => holdEntered || holdSettled)
          return { kind: 'value', value: { entered: holdEntered, holds: Number(await activity.holds()) } }
        }
        if (call.method === 'activityprobe.holds') {
          return { kind: 'value', value: { holds: Number(await activity.holds()) } }
        }
        return {
          kind: 'value',
          value: {
            activated: await activity.activated(),
            holdsMethod: await methods.holds('activityprobe.value'),
            listed: (await methods.listed()).some(entry => entry.name === 'activityprobe.value'),
          },
        }
      },
    )
  },
})
