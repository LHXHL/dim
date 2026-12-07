import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, ModalityTaskRecord, ModalityTasks } from '../../npm/plugin.js'

type Request = { bytes?: number; invalid?: 'head' | 'middle' }
type Reply = { ok: true; task: ModalityTaskRecord } | { ok: false; code: string }

export default definePlugin({
  name: 'ModalitySubmitFixture',
  inject: ['modalityTasks', 'managementMethods'],
  provides: {},
  async apply(ctx, config: { providerId: string; modelId: string }) {
    const tasks = ctx.use<ModalityTasks>('modalityTasks')
    await ctx.use<ManagementMethods>('managementMethods').register(
      'modalityfixture',
      [{ name: 'modalityfixture.submit', mutating: true, interruption: 'drain', progress: false }],
      async call => {
        const request = call.params as Request
        let data: string
        if (request.invalid === 'head') data = 'AAA!'
        else if (request.invalid === 'middle') data = 'A'.repeat(90_000) + '!' + 'AAA'
        else data = Buffer.alloc(request.bytes ?? 0).toString('base64')
        try {
          const submitted = await tasks.submit({
            category: 'image', operation: 'generate', params: { prompt: 'ts' },
            model: { providerId: config.providerId, modelId: config.modelId },
            files: [{ name: 'in.png', media_type: 'image/png', data_base64: data }],
          }, () => new Promise<void>(() => {}))
          const terminal = await tasks.wait(
            { task_id: submitted.task.task_id },
            () => new Promise<void>(() => {}),
          )
          const reply: Reply = { ok: true, task: terminal.task }
          return { kind: 'value', value: reply }
        } catch (error) {
          const failure = error as { code?: string; data?: { appError?: string } }
          const reply: Reply = { ok: false, code: failure.data?.appError ?? failure.code ?? 'unknown' }
          return { kind: 'value', value: reply }
        }
      },
    )
  },
})
