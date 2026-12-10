import { definePlugin } from '@arcships/rutis'
import type {
  ExtensionPageRequest,
  ExtensionResourceRequest,
  ManagementMethods,
  RegisterRequest,
  UiExtensions,
  UiExtensionsErrorThrown,
} from '../../npm/plugin.js'

export default definePlugin({
  name: 'UiExtensionsFixture',
  provides: {},
  inject: ['managementMethods', 'uiExtensions'],
  async apply(ctx) {
    const ui = ctx.use<UiExtensions>('uiExtensions')
    const methods = ctx.use<ManagementMethods>('managementMethods')
    const revisions: number[] = []
    ctx.on('uiExtensions/changed', (payload: { revision: number | bigint }) => {
      revisions.push(Number(payload.revision))
    })
    await methods.register(
      'uiprobe',
      ['register', 'plugins', 'directory', 'refusal', 'withdraw', 'stat', 'read', 'revisions'].map(name => ({
        name: `uiprobe.${name}`,
        mutating: name === 'register' || name === 'withdraw',
        interruption: 'report',
        progress: false,
      })),
      async call => {
        if (call.method === 'uiprobe.register') {
          try {
            await ui.register(call.params as unknown as RegisterRequest)
            return { kind: 'value', value: { ok: true } }
          } catch (error) {
            const thrown = error as UiExtensionsErrorThrown
            const data = thrown.data
            return {
              kind: 'value',
              value: {
                ok: false,
                code: thrown.code,
                dataCode: data?.code ?? null,
                version: data && data.code === 'unsupported_version' ? Number(data.version) : null,
                message: thrown.message,
              },
            }
          }
        }
        if (call.method === 'uiprobe.plugins') {
          const plugins = await ui.plugins()
          return { kind: 'value', value: { plugins } }
        }
        if (call.method === 'uiprobe.directory') {
          const dir = await ui.directory()
          return {
            kind: 'value',
            value: {
              revision: Number(dir.revision),
              extensions: dir.extensions,
              errors: dir.errors,
            },
          }
        }
        if (call.method === 'uiprobe.refusal') {
          const message = await ui.refusal({ plugin: (call.params as { plugin: string }).plugin })
          return { kind: 'value', value: { message } }
        }
        if (call.method === 'uiprobe.withdraw') {
          await ui.withdraw({ plugin: (call.params as { plugin: string }).plugin })
          return { kind: 'value', value: {} }
        }
        if (call.method === 'uiprobe.stat') {
          try {
            const stat = await ui.stat(call.params as unknown as ExtensionResourceRequest)
            return {
              kind: 'value',
              value: {
                ok: true,
                total: Number(stat.total),
                mediaType: stat.mediaType,
                attachment: stat.attachment,
              },
            }
          } catch (error) {
            const thrown = error as UiExtensionsErrorThrown
            return {
              kind: 'value',
              value: { ok: false, code: thrown.code, dataCode: thrown.data?.code ?? null },
            }
          }
        }
        if (call.method === 'uiprobe.read') {
          try {
            const page = await ui.read(call.params as unknown as ExtensionPageRequest)
            return {
              kind: 'value',
              value: {
                ok: true,
                offset: Number(page.offset),
                bytes: Number(page.bytes),
                total: Number(page.total),
                mediaType: page.mediaType,
                data: page.data,
              },
            }
          } catch (error) {
            const thrown = error as UiExtensionsErrorThrown
            return {
              kind: 'value',
              value: { ok: false, code: thrown.code, dataCode: thrown.data?.code ?? null },
            }
          }
        }
        return { kind: 'value', value: { revisions: [...revisions] } }
      },
    )
  },
})
