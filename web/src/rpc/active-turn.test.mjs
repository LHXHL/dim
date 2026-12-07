import assert from "node:assert/strict"
import { registerHooks } from "node:module"
import test from "node:test"

registerHooks({
  resolve(specifier, context, next) {
    try {
      return next(specifier, context)
    } catch (error) {
      if ((specifier.startsWith("./") || specifier.startsWith("../")) && !specifier.endsWith(".ts")) {
        return next(`${specifier}.ts`, context)
      }
      throw error
    }
  },
})

const { ProtocolError, readAttached, readNotification } = await import("./read.ts")

test("state and attach readers carry the optional active turn identity", () => {
  const running = readNotification("session.state", { sessionId: "s", branchId: "b", running: true, stopping: false, turnId: "t-1" })
  assert.equal(running.turnId, "t-1")
  const idle = readNotification("session.state", { sessionId: "s", branchId: "b", running: false, stopping: false })
  assert.equal(idle.turnId, undefined)
  assert.throws(() => readNotification("session.state", { sessionId: "s", branchId: "b", running: true, stopping: false, turnId: 7 }), ProtocolError)
  assert.deepEqual(readAttached({ model: { providerId: "p", modelId: "alpha" }, turnId: "t-1" }), { providerId: "p", modelId: "alpha" })
  assert.deepEqual(readAttached({ model: { providerId: "p", modelId: "alpha" } }), { providerId: "p", modelId: "alpha" })
  assert.throws(() => readAttached({ model: { providerId: "p", modelId: "alpha" }, turnId: 7 }), ProtocolError)
})
