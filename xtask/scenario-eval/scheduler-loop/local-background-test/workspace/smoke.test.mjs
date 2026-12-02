import assert from 'node:assert/strict'
import test from 'node:test'
import { setTimeout } from 'node:timers/promises'

// Leave the background command pending long enough to exercise completion delivery.
test('release manifest keeps its version', async () => {
  await setTimeout(30_000)
  const manifest = JSON.parse('{"version":"1.2.3"}')
  assert.equal(manifest.version, '1.2.3')
})
