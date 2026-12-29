import { createConnection } from 'node:net'
import { once } from 'node:events'
import { definePlugin } from '@arcships/rutis'
import type { ManagementMethods, PluginFiles } from '../../npm/plugin.js'

const base64 = (bytes: Uint8Array): string => Buffer.from(bytes).toString('base64')

function errorCode(error: unknown): string {
  const failure = error as { code?: string; data?: { appError?: string } }
  const code = failure.data?.appError ?? failure.code ?? 'io'
  return ({ Io: 'io', InvalidPath: 'invalid_path', InvalidData: 'invalid_data', RawFileNotVersionedText: 'raw_file_not_versioned_text', VersionedTextNotRaw: 'versioned_text_not_raw', Closed: 'closed', Cancelled: 'cancelled', Unsynced: 'unsynced', Rejected: 'rejected' } as Record<string, string>)[code] ?? code.toLowerCase()
}

async function outcome<T>(run: () => Promise<T>, value: (result: T) => unknown = result => result) {
  try {
    return { ok: true, value: value(await run()) }
  } catch (error) {
    return { ok: false, error: errorCode(error) }
  }
}

export default definePlugin({
  name: 'PublicFilesProcessFixture',
  inject: ['pluginFiles', 'managementMethods'],
  provides: {},
  async apply(ctx, config: { gate?: { host: string; port: number } }) {
    const files = ctx.use<PluginFiles>('pluginFiles')
    const methods = ctx.use<ManagementMethods>('managementMethods')
    await methods.register(
      'files',
      ['read', 'write', 'hold', 'missing', 'invalid', 'bytes', 'envelope', 'large_text', 'list', 'remove', 'invalid_names', 'directory', 'pinned', 'absent', 'stream', 'failed_stream', 'cancel_stream'].map(name => ({
        name: `files.${name}`,
        mutating: ['write', 'hold', 'bytes', 'large_text', 'remove', 'directory', 'stream', 'failed_stream', 'cancel_stream'].includes(name),
        interruption: 'drain', progress: ['hold', 'cancel_stream'].includes(name),
      })),
      async (call) => {
        if (call.method === 'files.cancel_stream') {
          await methods.progress(call.callId, { phase: 'started' })
          const stop = Promise.withResolvers<Uint8Array | null>()
          const abort = () => stop.reject(new Error('cancelled'))
          void methods.cancelled(call.callId).then(c => { if (c) abort() }, abort)
          return { kind: 'value', value: await files.write({ name: 'media/work/input.bin' }, async () => stop.promise) }
        }
        if (call.method === 'files.stream' || call.method === 'files.failed_stream') {
          let chunk = 0
          return { kind: 'value', value: await outcome(() => files.write({ name: 'media/work/input.bin' }, async () => {
            if (call.method === 'files.failed_stream' && chunk === 1) throw new Error('source unavailable')
            if (chunk === 17) return null
            return base64(new Uint8Array(1024 * 1024).fill(++chunk))
          })) }
        }
        if (call.method === 'files.directory') {
          return { kind: 'value', value: await outcome(() => files.createDirectory({ name: 'media/work' })) }
        }
        if (call.method === 'files.absent') {
          const reply = await files.read({ name: 'public-files/missing.bin', offset: 0, length: 1 })
          return { kind: 'value', value: { ok: true, value: reply.data } }
        }
        if (call.method === 'files.pinned') {
          const reply = await files.read({ name: 'public-files/blob.bin', offset: 1, length: 3 })
          return { kind: 'value', value: { bytes: reply.data, size: reply.size } }
        }
        if (call.method === 'files.bytes') {
          return { kind: 'value', value: await outcome(async () => {
            await files.replaceBytes({ name: 'public-files/blob.bin', bytes: base64(new Uint8Array([0, 1, 2, 250, 255, 128])) })
            const bytes = await files.readBytes({ name: 'public-files/blob.bin' })
            return { ok: true, value: bytes === null ? null : Array.from(Buffer.from(bytes, 'base64')) }
          }) }
        }
        if (call.method === 'files.envelope') {
          return { kind: 'value', value: await outcome(async () => {
            const bytes = await files.readBytes({ name: 'public-files/state.json' })
            return { ok: true, value: bytes === null ? null : new TextDecoder().decode(Buffer.from(bytes, 'base64')) }
          }) }
        }
        if (call.method === 'files.large_text') {
          const text = 'x'.repeat(16 * 1024 * 1024)
          return { kind: 'value', value: await outcome(() => files.withLock({ name: 'public-files/large.json' }, async () => ({ text, value: { length: text.length } }))) }
        }
        if (call.method === 'files.list') {
          return { kind: 'value', value: await outcome(() => files.list({ prefix: 'public-files' })) }
        }
        if (call.method === 'files.remove') {
          return { kind: 'value', value: await outcome(() => files.remove({ name: 'public-files/blob.bin' })) }
        }
        if (call.method === 'files.invalid_names') {
          return {
            kind: 'value',
            value: [
              await outcome(() => files.list({ prefix: '../escape' })),
              await outcome(() => files.remove({ name: '/absolute' })),
              await outcome(() => files.list({ prefix: '' })),
            ],
          }
        }
        if (call.method === 'files.missing') {
          return { kind: 'value', value: await outcome(() => files.withLock({ name: 'unprovisioned/runs.json' }, async () => {
            throw new Error('missing parent entered callback')
          })) }
        }
        if (call.method === 'files.invalid') {
          try {
            const value = await files.withLock({ name: 'public-files/invalid.json' }, async current => ({ text: null, value: current }))
            return { kind: 'value', value: { ok: true, value } }
          } catch (error) {
            return { kind: 'value', value: { ok: true, value: { ok: false, error: errorCode(error) } } }
          }
        }
        if (call.method === 'files.hold') {
          if (!config.gate) throw new Error('fixture requires a gate')
          const gate = config.gate
          const result = await outcome(() => files.withLock({ name: 'public-files/state.json' }, async () => {
            const socket = createConnection(gate)
            try {
              await once(socket, 'connect')
              await methods.progress(call.callId, { phase: 'started' })
              await once(socket, 'data')
              return { text: 'settled public process text', value: { ok: true, value: null } }
            } finally { socket.destroy() }
          }))
          return { kind: 'value', value: result }
        }
        const result = await files.withLock({ name: 'public-files/state.json' }, async current =>
          call.method === 'files.write'
            ? { text: 'public process text', value: { ok: true, value: { ok: true, value: null } } }
            : { text: null, value: { ok: true, value: { ok: true, value: current } } })
        return { kind: 'value', value: result }
      },
    )
  },
})
