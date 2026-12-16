import { expect, it } from "vitest"
import { fileGrant, isVerifiedLocalApproval } from "../approvals"
import { RpcError } from "./client"
import { buildSandboxDocument, isDefiniteRpcRejection, isInterruptedRpcError, readSandboxSettings } from "./environments"
import type { ApprovalRequest } from "./protocol"

function makeApproval(overrides: Partial<ApprovalRequest> = {}): ApprovalRequest {
  return {
    requestId: "req-1",
    branchId: "main",
    reason: "write outside workspace",
    call: { name: "write", input: { path: "/tmp/out.txt" } },
    ...overrides,
  }
}

it("decodes writeOnlySet without retaining plaintext apiKey in draft state", () => {
  const view = readSandboxSettings({
    revision: "rev-1",
    document: {
      e2b: {
        apiUrl: "https://api.e2b.dev",
        template: "base",
        apiKey: "should-never-enter-draft",
      },
    },
    writeOnlySet: ["/e2b/apiKey"],
  })
  expect(view.configured).toBe(true)
  expect(view.apiKeyConfigured).toBe(true)
  expect("apiKey" in view.e2b).toBe(false)

  const keepDoc = buildSandboxDocument(view.e2b, { mode: "keep" })
  expect((keepDoc.e2b as Record<string, unknown>).apiKey).toBeUndefined()

  const blankReplaceDoc = buildSandboxDocument(view.e2b, { mode: "replace", value: "   " })
  expect((blankReplaceDoc.e2b as Record<string, unknown>).apiKey).toBeUndefined()

  const replaceDoc = buildSandboxDocument(view.e2b, { mode: "replace", value: "new-secret" })
  expect((replaceDoc.e2b as Record<string, unknown>).apiKey).toBe("new-secret")

  const clearDoc = buildSandboxDocument(view.e2b, { mode: "clear" })
  expect((clearDoc.e2b as Record<string, unknown>).apiKey).toBeNull()
})

it("gates local session file grants on verified local approval provenance", () => {
  expect(isVerifiedLocalApproval("local", true)).toBe(true)
  expect(isVerifiedLocalApproval("e2b-1", true)).toBe(false)
  expect(isVerifiedLocalApproval(undefined, true)).toBe(false)
  expect(isVerifiedLocalApproval(undefined, false)).toBe(true)

  expect(fileGrant(makeApproval({ env: "e2b-1" }), { environmentsSupported: true })).toBeUndefined()
  expect(fileGrant(makeApproval({ env: undefined }), { environmentsSupported: true })).toBeUndefined()
  expect(fileGrant(makeApproval({ env: "local" }), { environmentsSupported: true })).toEqual({
    path: "/tmp/out.txt",
    kind: "file",
    mode: "write",
  })
  expect(fileGrant(makeApproval({ env: undefined }), { environmentsSupported: false })).toEqual({
    path: "/tmp/out.txt",
    kind: "file",
    mode: "write",
  })
})

it("classifies definite RPC rejections separately from interrupted or transport failures", () => {
  expect(isDefiniteRpcRejection(new RpcError(-32602, "bad params", "invalid_params"))).toBe(true)
  expect(isDefiniteRpcRejection(new RpcError(-32000, "attach refused", undefined))).toBe(true)
  expect(isDefiniteRpcRejection(new RpcError(-32000, "interrupted", "operation_interrupted"))).toBe(false)
  expect(isDefiniteRpcRejection(new RpcError(-32000, "reloading", "service_reloading"))).toBe(false)
  expect(isDefiniteRpcRejection(new RpcError(-32000, "draining", "daemon_draining"))).toBe(false)
  expect(isDefiniteRpcRejection(new RpcError(-32603, "Server is shutting down", undefined))).toBe(false)
  expect(isDefiniteRpcRejection(new Error("timed out"))).toBe(false)
  expect(isInterruptedRpcError(new RpcError(-32000, "interrupted", "operation_interrupted"))).toBe(true)
  expect(isInterruptedRpcError(new Error("timed out"))).toBe(false)
})
