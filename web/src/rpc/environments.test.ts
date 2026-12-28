import { expect, it } from "vitest"
import { fileGrant, isVerifiedLocalApproval, resolvedGrantPath } from "../approvals"
import {
  buildLinkSetRequest,
  buildSandboxDocument,
  defaultRemoteLinkDraft,
  readExposureStatus,
  readLinkInstall,
  readLinksList,
  readMountedSharedEnv,
  readSandboxSettings,
  readSharedDisconnect,
  readSharedPeers,
} from "./environments"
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

  expect(resolvedGrantPath(makeApproval({
    call: { name: "write", input: { path: "./data" } },
    grant: { path: "/outside/real-secret.txt", kind: "file", mode: "write" },
  }))).toBe("/outside/real-secret.txt")
  expect(resolvedGrantPath(makeApproval({
    call: { name: "write", input: { path: "/outside/same.txt" } },
    grant: { path: "/outside/same.txt", kind: "file", mode: "write" },
  }))).toBeUndefined()
  expect(resolvedGrantPath(makeApproval({
    call: { name: "request_resource_access", input: { path: "/outside/dir/", kind: "dir", mode: "read", reason: "inspect" } },
    grant: { path: "/outside/dir", kind: "dir", mode: "read" },
  }))).toBeUndefined()
  expect(resolvedGrantPath(makeApproval({
    call: { name: "write", input: { path: "./data" } },
    grant: undefined,
  }))).toBeUndefined()
})

it.each([
  ["C:\\work\\note.txt", "\\\\?\\C:\\work\\note.txt", undefined],
  ["c:/Work/Dir///", "\\\\?\\C:\\work\\dir", undefined],
  ["\\\\?\\C:\\work\\note.txt", "C:\\work\\note.txt", undefined],
  ["c:/", "\\\\?\\C:\\", undefined],
  ["C:", "\\\\?\\C:\\", "C:\\"],
  ["\\\\SERVER\\Share/dir/", "\\\\?\\UNC\\server\\share\\dir", undefined],
  ["//server/share/dir", "\\\\?\\UNC\\server\\share\\dir", undefined],
  ["./link", "\\\\?\\UNC\\server\\share\\Real.txt", "\\\\server\\share\\Real.txt"],
  ["./link", "\\\\?\\Volume{abc}\\real.txt", "\\\\?\\Volume{abc}\\real.txt"],
  ["/outside/Same.txt", "/outside/same.txt", "/outside/same.txt"],
  ["/outside/a\\b", "/outside/a/b", "/outside/a/b"],
  ["/outside/dir\\", "/outside/dir", "/outside/dir"],
  ["./link", "/outside/\u0007bad\r\n\t\u001b\u007f\u009b\u202etxt\u2066.rs\u2069", "/outside/bad   txt.rs"],
])("displays the distinct grant target for %s resolving to %s", (requested, path, expected) => {
  expect(resolvedGrantPath(makeApproval({
    call: { name: "write", input: { path: requested } },
    grant: { path, kind: "file", mode: "write" },
  }))).toBe(expected)
})

it("decodes remote links list/install replies and builds link set requests", () => {
  const list = readLinksList({
    links: [
      {
        id: "vps-1",
        name: "go:link-websocket-dial",
        config: { address: "wss://vps.example:7443/rutis" },
        enabled: true,
        state: "active",
      },
    ],
    goRuntimes: [{ name: "go-link-websocket", state: "running" }],
    availablePlugins: [
      {
        kind: "websocket",
        binary: "link-websocket",
        version: "v0.3.0",
        plugins: ["go:link-websocket-dial", "go:link-websocket-listen"],
        installed: true,
        binaryPath: "/home/user/.dimcode/link-plugins/link-websocket",
      },
    ],
  })
  expect(list.links).toHaveLength(1)
  expect(list.links[0]?.state).toBe("active")
  expect(list.goRuntimes[0]?.name).toBe("go-link-websocket")
  expect(list.availablePlugins[0]?.installed).toBe(true)

  const installed = readLinkInstall({
    kind: "websocket",
    binary: "link-websocket",
    version: "v0.3.0",
    binaryPath: "/home/user/.dimcode/link-plugins/link-websocket",
    alreadyInstalled: false,
    reloadErrors: ["vps-1: binary incompatible"],
  })
  expect(installed.alreadyInstalled).toBe(false)
  expect(installed.reloadErrors).toEqual(["vps-1: binary incompatible"])

  const wsDial = buildLinkSetRequest({
    ...defaultRemoteLinkDraft(),
    id: "vps-1",
    preset: "go:link-websocket-dial",
    address: "wss://vps.example:7443/rutis",
    tokenFile: "/etc/dim/link.token",
    ca: "/etc/dim/ca.pem",
  })
  expect(wsDial).toEqual({
    id: "vps-1",
    name: "go:link-websocket-dial",
    config: {
      address: "wss://vps.example:7443/rutis",
      tokenFile: "/etc/dim/link.token",
      ca: "/etc/dim/ca.pem",
    },
    enabled: true,
    autoInstall: true,
  })

  const custom = buildLinkSetRequest({
    ...defaultRemoteLinkDraft(),
    id: "ts-1",
    preset: "go:link-tailscale",
    configJson: '{"hostname":"dim-vps"}',
  })
  expect(custom.name).toBe("go:link-tailscale")
  expect(custom.config).toEqual({ hostname: "dim-vps" })
  expect(custom.autoInstall).toBe(true)

  expect(() => buildLinkSetRequest({
    ...defaultRemoteLinkDraft(),
    id: "bad-json",
    preset: "go:link-ssh-dial",
    configJson: "[]",
  })).toThrow(/JSON object/)
})

it("decodes paired-computer exposure and shared environment replies", () => {
  const exposure = readExposureStatus({
    available: true,
    enabled: true,
    target: "mac-studio",
    activeConnections: 1,
    roots: ["/Users/alice/workspace"],
    cliOverride: false,
  })
  expect(exposure.enabled).toBe(true)
  expect(exposure.target).toBe("mac-studio")
  expect(exposure.activeConnections).toBe(1)

  const shared = readSharedPeers({
    available: true,
    peers: [
      {
        name: "Mac Studio",
        label: "Mac Studio",
        identity: "pin-123",
        verified: true,
        routes: [{ type: "rcp", endpoint: "comp-1", address: "rcp://comp-1" }],
      },
    ],
    mounted: [
      {
        target: "mac-studio",
        address: "rcp://comp-1",
        identity: "pin-123",
        name: "Mac Studio",
        remoteTarget: "mac-studio",
        linkType: "rcp",
      },
    ],
  })
  expect(shared.peers).toHaveLength(1)
  expect(shared.peers[0]?.routes[0]?.address).toBe("rcp://comp-1")
  expect(shared.mounted[0]?.target).toBe("mac-studio")

  const mounted = readMountedSharedEnv(shared.mounted[0])
  expect(mounted.linkType).toBe("rcp")
  expect(readSharedDisconnect({ disconnected: true, target: "mac-studio" })).toBe(true)
})
