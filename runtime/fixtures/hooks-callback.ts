import { definePlugin } from '@arcships/rutis'
import type { HooksService, ManagementMethods } from '../../npm/plugin.js'

export default definePlugin({
  name: 'HooksCallbackFixture',
  provides: {},
  inject: ['managementMethods', 'hooksService'],
  async apply(ctx, config: { version?: string }) {
    const version = config?.version ?? 'v1'
    const hooks = ctx.use<HooksService>('hooksService')
    const seen: string[] = []
    let stopBlocked = false

    await hooks.registerCallback(
      {
        plugin: 'dim-lsp-bridge',
        event: 'SessionStart',
        timeoutMs: 3000,
        onFailure: 'continue',
      },
      async event => {
        seen.push(`SessionStart:${version}:${event.source ?? ''}`)
        return { additionalContext: `startup:${version}` }
      },
    )

    await hooks.registerCallback(
      {
        plugin: 'dim-lsp-bridge',
        event: 'PreToolUse',
        matcher: 'write|edit',
        timeoutMs: 3000,
        onFailure: 'block',
      },
      async event => {
        seen.push(`PreToolUse:${version}:${event.toolName ?? ''}`)
        if (event.toolInput?.deny === true) {
          return { decision: 'deny', reason: `denied:${version}` }
        }
        return { decision: 'allow' }
      },
    )

    await hooks.registerCallback(
      {
        plugin: 'dim-lsp-bridge',
        event: 'PostToolUse',
        matcher: 'write|edit',
        timeoutMs: 3000,
        onFailure: 'continue',
      },
      async (event, _cancelled) => {
        const filePath = typeof event.toolInput?.path === 'string' ? event.toolInput.path : 'unknown'
        seen.push(`PostToolUse:${version}:${filePath}`)
        return { additionalContext: `LSP diagnostics (${version}) for ${filePath}` }
      },
    )

    await hooks.registerCallback(
      {
        plugin: 'dim-lsp-bridge',
        event: 'Stop',
        timeoutMs: 3000,
        onFailure: 'continue',
      },
      async event => {
        seen.push(`Stop:${version}:${String(event.stopHookActive ?? false)}`)
        if (!stopBlocked && event.stopHookActive === false) {
          stopBlocked = true
          return { decision: 'block', reason: `stop-check:${version}` }
        }
        return {}
      },
    )

    await ctx.use<ManagementMethods>('managementMethods').register(
      'hookscb',
      [{ name: 'hookscb.seen', mutating: false, interruption: 'report', progress: false }],
      async () => ({ kind: 'value', value: { version, seen: [...seen] } }),
    )
  },
})
