import { RpcError } from "./client"
import type { EnvironmentManifest } from "./protocol"
import { ProtocolError } from "./read"

export const E2B_CONNECT_TIMEOUT_MS = 180_000

export function isInterruptedRpcError(cause: unknown): boolean {
  return cause instanceof RpcError && cause.appError === "operation_interrupted"
}

export function isDefiniteRpcRejection(cause: unknown): boolean {
  return cause instanceof RpcError
    && cause.appError !== "operation_interrupted"
    && cause.appError !== "service_reloading"
    && cause.appError !== "daemon_draining"
    && !(cause.code === -32603 && cause.message === "Server is shutting down")
}

type ObjectValue = Record<string, unknown>

function object(value: unknown, at: string): ObjectValue {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new ProtocolError(`${at}: expected object`)
  }
  return value as ObjectValue
}

function string(value: unknown, at: string): string {
  if (typeof value !== "string") throw new ProtocolError(`${at}: expected string`)
  return value
}

function optionalString(value: unknown, at: string): string | undefined {
  return value === undefined || value === null ? undefined : string(value, at)
}

function boolean(value: unknown, at: string): boolean {
  if (typeof value !== "boolean") throw new ProtocolError(`${at}: expected boolean`)
  return value
}

function integer(value: unknown, at: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new ProtocolError(`${at}: expected nonnegative integer`)
  }
  return value
}

function array<T>(value: unknown, at: string, read: (item: unknown, at: string) => T): T[] {
  if (!Array.isArray(value)) throw new ProtocolError(`${at}: expected array`)
  return value.map((item, index) => read(item, `${at}[${index}]`))
}

function readManifest(value: unknown, at: string): EnvironmentManifest | undefined {
  if (value === undefined || value === null) return undefined
  const source = object(value, at)
  return {
    os: string(source.os, `${at}.os`),
    arch: string(source.arch, `${at}.arch`),
    home: string(source.home, `${at}.home`),
    roots: array(source.roots, `${at}.roots`, string),
  }
}

export type EnvironmentHost = {
  target: string
  online: boolean
  services: string[]
  manifest?: EnvironmentManifest
}

export function readEnvironmentHost(value: unknown, at = "environment"): EnvironmentHost {
  const source = object(value, at)
  const manifest = readManifest(source.manifest, `${at}.manifest`)
  return {
    target: string(source.target, `${at}.target`),
    online: boolean(source.online, `${at}.online`),
    services: array(source.services, `${at}.services`, string),
    ...(manifest === undefined ? {} : { manifest }),
  }
}

export function readEnvironmentsList(value: unknown): EnvironmentHost[] {
  const source = object(value, "environments.list")
  return array(source.environments, "environments.list.environments", readEnvironmentHost)
}

export type E2bEnvironmentStatus = {
  target: string
  sandboxId: string
  pid?: number
  template: string
  remoteRoot: string
  ownerSession?: string
}

export type E2bConnectReply = {
  status: E2bEnvironmentStatus
  environment: EnvironmentHost
}

export function readE2bConnect(value: unknown): E2bConnectReply {
  const source = object(value, "environments.e2b.connect")
  const status = object(source.status, "environments.e2b.connect.status")
  const pid = status.pid === undefined || status.pid === null ? undefined : integer(status.pid, "environments.e2b.connect.status.pid")
  const ownerSession = optionalString(status.ownerSession, "environments.e2b.connect.status.ownerSession")
  return {
    status: {
      target: string(status.target, "environments.e2b.connect.status.target"),
      sandboxId: string(status.sandboxId, "environments.e2b.connect.status.sandboxId"),
      ...(pid === undefined ? {} : { pid }),
      template: string(status.template, "environments.e2b.connect.status.template"),
      remoteRoot: string(status.remoteRoot, "environments.e2b.connect.status.remoteRoot"),
      ...(ownerSession === undefined ? {} : { ownerSession }),
    },
    environment: readEnvironmentHost(source.environment, "environments.e2b.connect.environment"),
  }
}

export function readE2bDisconnect(value: unknown): boolean {
  const source = object(value, "environments.e2b.disconnect")
  return boolean(source.disconnected, "environments.e2b.disconnect.disconnected")
}

export type EndpointPlatform = "linux-x64" | "linux-arm64"

export type SandboxE2bDraft = {
  apiUrl: string
  sandboxUrl: string
  domain: string
  apiKeyEnv: string
  template: string
  timeoutSeconds: number
  renewIntervalSeconds: number
  renewTimeoutSeconds: number
  endpointBinary: string
  endpointPlatform: EndpointPlatform
  endpointReleaseUrl: string
  remoteBinaryPath: string
  remoteRoot: string
}

export type ApiKeyChange =
  | { mode: "keep" }
  | { mode: "replace"; value: string }
  | { mode: "clear" }

export type SandboxSettingsView = {
  revision: string
  configured: boolean
  apiKeyConfigured: boolean
  e2b: SandboxE2bDraft
}

export function defaultSandboxE2bDraft(): SandboxE2bDraft {
  return {
    apiUrl: "",
    sandboxUrl: "",
    domain: "",
    apiKeyEnv: "E2B_API_KEY",
    template: "base",
    timeoutSeconds: 600,
    renewIntervalSeconds: 180,
    renewTimeoutSeconds: 600,
    endpointBinary: "",
    endpointPlatform: "linux-x64",
    endpointReleaseUrl: "",
    remoteBinaryPath: "/tmp/dim-endpoint",
    remoteRoot: "/home/user",
  }
}

export function readSandboxSettings(value: unknown): SandboxSettingsView {
  const source = object(value, "settings.sandbox")
  const revision = string(source.revision, "settings.sandbox.revision")
  const doc = object(source.document, "settings.sandbox.document")
  const writeOnlySet = source.writeOnlySet === undefined
    ? []
    : array(source.writeOnlySet, "settings.sandbox.writeOnlySet", string)
  const defaults = defaultSandboxE2bDraft()
  if (doc.e2b === undefined || doc.e2b === null) {
    return {
      revision,
      configured: false,
      apiKeyConfigured: writeOnlySet.includes("/e2b/apiKey"),
      e2b: defaults,
    }
  }
  const e2b = object(doc.e2b, "settings.sandbox.document.e2b")
  const platformRaw = optionalString(e2b.endpointPlatform, "settings.sandbox.document.e2b.endpointPlatform")
  const endpointPlatform: EndpointPlatform = platformRaw === "linux-arm64" ? "linux-arm64" : "linux-x64"
  const legacyKeyPresent = typeof e2b.apiKey === "string" && e2b.apiKey.trim() !== ""
  return {
    revision,
    configured: true,
    apiKeyConfigured: writeOnlySet.includes("/e2b/apiKey") || legacyKeyPresent,
    e2b: {
      apiUrl: optionalString(e2b.apiUrl, "e2b.apiUrl") ?? "",
      sandboxUrl: optionalString(e2b.sandboxUrl, "e2b.sandboxUrl") ?? "",
      domain: optionalString(e2b.domain, "e2b.domain") ?? "",
      apiKeyEnv: optionalString(e2b.apiKeyEnv, "e2b.apiKeyEnv") ?? defaults.apiKeyEnv,
      template: optionalString(e2b.template, "e2b.template") ?? defaults.template,
      timeoutSeconds: e2b.timeoutSeconds === undefined ? defaults.timeoutSeconds : integer(e2b.timeoutSeconds, "e2b.timeoutSeconds"),
      renewIntervalSeconds: e2b.renewIntervalSeconds === undefined ? defaults.renewIntervalSeconds : integer(e2b.renewIntervalSeconds, "e2b.renewIntervalSeconds"),
      renewTimeoutSeconds: e2b.renewTimeoutSeconds === undefined ? defaults.renewTimeoutSeconds : integer(e2b.renewTimeoutSeconds, "e2b.renewTimeoutSeconds"),
      endpointBinary: optionalString(e2b.endpointBinary, "e2b.endpointBinary") ?? "",
      endpointPlatform,
      endpointReleaseUrl: optionalString(e2b.endpointReleaseUrl, "e2b.endpointReleaseUrl") ?? "",
      remoteBinaryPath: optionalString(e2b.remoteBinaryPath, "e2b.remoteBinaryPath") ?? defaults.remoteBinaryPath,
      remoteRoot: optionalString(e2b.remoteRoot, "e2b.remoteRoot") ?? defaults.remoteRoot,
    },
  }
}

export function buildSandboxDocument(
  draft: SandboxE2bDraft,
  apiKey: ApiKeyChange = { mode: "keep" },
): Record<string, unknown> {
  const e2b: Record<string, unknown> = {
    apiKeyEnv: draft.apiKeyEnv.trim() || "E2B_API_KEY",
    template: draft.template.trim() || "base",
    timeoutSeconds: draft.timeoutSeconds,
    renewIntervalSeconds: draft.renewIntervalSeconds,
    renewTimeoutSeconds: draft.renewTimeoutSeconds,
    endpointPlatform: draft.endpointPlatform,
    remoteBinaryPath: draft.remoteBinaryPath.trim() || "/tmp/dim-endpoint",
    remoteRoot: draft.remoteRoot.trim() || "/home/user",
  }
  if (draft.apiUrl.trim() !== "") e2b.apiUrl = draft.apiUrl.trim()
  if (draft.sandboxUrl.trim() !== "") e2b.sandboxUrl = draft.sandboxUrl.trim()
  if (draft.domain.trim() !== "") e2b.domain = draft.domain.trim()
  if (apiKey.mode === "clear") e2b.apiKey = null
  else if (apiKey.mode === "replace" && apiKey.value.trim() !== "") e2b.apiKey = apiKey.value.trim()
  if (draft.endpointBinary.trim() !== "") e2b.endpointBinary = draft.endpointBinary.trim()
  if (draft.endpointReleaseUrl.trim() !== "") e2b.endpointReleaseUrl = draft.endpointReleaseUrl.trim()
  return { e2b }
}

export function newE2bTargetName(): string {
  const bytes = new Uint8Array(4)
  crypto.getRandomValues(bytes)
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")
  return `e2b-${hex}`
}
