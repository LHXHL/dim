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

const { commandRuleMatchesPending, suggestedCommandRule } = await import("./approvals.ts")

function execApproval(command, suggestedRule) {
  return {
    sessionId: "s1",
    branchId: "main",
    requestId: "r1",
    source: { kind: "tool", callId: "c1" },
    call: { name: "exec", input: { command } },
    reason: "exec asks",
    review: suggestedRule === undefined
      ? undefined
      : { risk: "medium", summary: "Runs command", suggestedRule },
  }
}

test("suggestedCommandRule accepts matching prefix and exact rules and normalizes spaces", () => {
  assert.deepEqual(
    suggestedCommandRule(execApproval("cargo test --locked", {
      kind: "command_rule",
      command: "cargo   test",
      match: "prefix",
    })),
    { command: "cargo test", match: "prefix", decision: "allow" },
  )
  assert.deepEqual(
    suggestedCommandRule(execApproval("cargo test --locked", {
      kind: "command_rule",
      command: "cargo test --locked",
      match: "exact",
    })),
    { command: "cargo test --locked", match: "exact", decision: "allow" },
  )
})

test("suggestedCommandRule and commandRuleMatchesPending reject unrelated, separator, and non-exec rules", () => {
  assert.equal(
    suggestedCommandRule(execApproval("cargo test --locked", {
      kind: "command_rule",
      command: "rm -rf /tmp",
      match: "prefix",
    })),
    undefined,
  )
  assert.equal(
    suggestedCommandRule(execApproval("cargo test --locked", {
      kind: "command_rule",
      command: "cargo test",
      match: "exact",
    })),
    undefined,
  )
  assert.equal(
    suggestedCommandRule(execApproval("cargo test --locked; echo hi", {
      kind: "command_rule",
      command: "cargo test",
      match: "prefix",
    })),
    undefined,
  )
  assert.equal(
    commandRuleMatchesPending(
      {
        sessionId: "s1",
        branchId: "main",
        requestId: "r2",
        source: { kind: "tool", callId: "c2" },
        call: { name: "read", input: { path: "/etc/hosts" } },
        reason: "read asks",
      },
      { command: "cat /etc/hosts", match: "exact", decision: "allow" },
    ),
    undefined,
  )
})
