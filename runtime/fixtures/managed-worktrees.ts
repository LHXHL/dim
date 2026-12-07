import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, ManagedWorktrees, MethodReply } from '../../npm/plugin.js'

type Call = { method: string; params: any }

export default definePlugin<{ source?: string }>({
  name: 'ManagedWorktreesFixture',
  provides: {},
  inject: ['managedWorktrees', 'managementMethods'],
  async apply(ctx, config) {
    const managed = ctx.use<ManagedWorktrees>('managedWorktrees')
    let discards = 0
    await ctx.use<ManagementMethods>('managementMethods').register(
      'managedprobe',
      ['create', 'discards'].map(name => ({
        name: `managedprobe.${name}`, mutating: true, interruption: 'report', progress: false,
      })),
      async (call: Call): Promise<MethodReply> => {
        if (call.method === 'managedprobe.discards') {
          return { kind: 'value', value: discards }
        }
        const source = call.params?.source ?? config?.source
        if (typeof source !== 'string') throw new Error('missing source')
        let created
        try {
          created = await managed.create({ source }, async worktree => ({
            result: 'fixture-ok',
            discard: async () => { discards += 1 },
          }))
        } catch (error) {
          // The owner discarded the result: the caller left after the callback returned.
          const code = error instanceof Error && 'code' in error ? error.code : null
          return { kind: 'value', value: { left: true, code } }
        }
        return {
          kind: 'value',
          value: {
            result: created.result,
            branch: created.worktree.branch,
            discards,
          },
        }
      },
    )
  },
})
