import { createClaudeCodeDriver } from './driver.mts'
import { SERVICE_NAME } from './protocol.mts'
import type { ExternalTurnSink } from './types.mts'

const RUTIS_LEAF_PLUGIN = Symbol.for('rutis.leaf-plugin')
const RUTIS_PLUGIN_FILE = Symbol.for('rutis.plugin-file')
const RUTIS_PLUGIN_API = 3

interface LeafContext {
  use<T>(name: string): T
  provide(name: string, value: unknown): () => unknown
  effect(cleanup: () => unknown): void
}

const provides = {
  [SERVICE_NAME]: {
    describe: 'async',
    probe: 'async',
    turnRun: 'async',
    sessionClose: 'async',
    configList: 'async',
    configPatch: 'async',
  },
} as const

export default Object.freeze({
  name: 'ClaudeCodeExternalAgent',
  provides,
  inject: ['externalTurnSink'],
  optional: [],
  announces: true,
  api: RUTIS_PLUGIN_API,
  [RUTIS_LEAF_PLUGIN]: true,
  [RUTIS_PLUGIN_FILE]: import.meta.url,
  apply(ctx: LeafContext) {
    const sink = ctx.use<ExternalTurnSink>('externalTurnSink')
    const driver = createClaudeCodeDriver(sink)
    ctx.effect(() => driver.dispose())
    ctx.provide(SERVICE_NAME, {
      describe: driver.describe,
      probe: driver.probe,
      turnRun: driver.turnRun,
      sessionClose: driver.sessionClose,
      configList: driver.configList,
      configPatch: driver.configPatch,
    })
  },
})
