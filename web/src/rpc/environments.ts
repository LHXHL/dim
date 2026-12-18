import type { EnvironmentManifest } from "./protocol"
import { ProtocolError } from "./read"

export const E2B_CONNECT_TIMEOUT_MS = 180_000
export const LINK_INSTALL_TIMEOUT_MS = 240_000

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

export type LinkStatusEntry = {
  id: string
  name: string
  config: Record<string, unknown>
  enabled: boolean
  state: string
  error?: string
}

export type GoRuntimeStatusEntry = {
  name: string
  state: string
  error?: string
}

export type AvailableLinkPluginEntry = {
  kind: string
  binary: string
  version: string
  plugins: string[]
  installed: boolean
  binaryPath?: string
}

export type LinksListReply = {
  links: LinkStatusEntry[]
  goRuntimes: GoRuntimeStatusEntry[]
  availablePlugins: AvailableLinkPluginEntry[]
}

export type LinkInstallReply = {
  kind: string
  binary: string
  version: string
  binaryPath: string
  alreadyInstalled: boolean
  reloadErrors: string[]
}

export function readLinkStatusEntry(value: unknown, at = "link"): LinkStatusEntry {
  const source = object(value, at)
  const error = optionalString(source.error, `${at}.error`)
  return {
    id: string(source.id, `${at}.id`),
    name: string(source.name, `${at}.name`),
    config: object(source.config, `${at}.config`),
    enabled: boolean(source.enabled, `${at}.enabled`),
    state: string(source.state, `${at}.state`),
    ...(error === undefined ? {} : { error }),
  }
}

function readGoRuntimeStatusEntry(value: unknown, at: string): GoRuntimeStatusEntry {
  const source = object(value, at)
  const error = optionalString(source.error, `${at}.error`)
  return {
    name: string(source.name, `${at}.name`),
    state: string(source.state, `${at}.state`),
    ...(error === undefined ? {} : { error }),
  }
}

function readAvailableLinkPluginEntry(value: unknown, at: string): AvailableLinkPluginEntry {
  const source = object(value, at)
  const binaryPath = optionalString(source.binaryPath, `${at}.binaryPath`)
  return {
    kind: string(source.kind, `${at}.kind`),
    binary: string(source.binary, `${at}.binary`),
    version: string(source.version, `${at}.version`),
    plugins: array(source.plugins, `${at}.plugins`, string),
    installed: boolean(source.installed, `${at}.installed`),
    ...(binaryPath === undefined ? {} : { binaryPath }),
  }
}

export function readLinksList(value: unknown): LinksListReply {
  const source = object(value, "environments.links.list")
  return {
    links: array(source.links, "environments.links.list.links", readLinkStatusEntry),
    goRuntimes: source.goRuntimes === undefined
      ? []
      : array(source.goRuntimes, "environments.links.list.goRuntimes", readGoRuntimeStatusEntry),
    availablePlugins: source.availablePlugins === undefined
      ? []
      : array(source.availablePlugins, "environments.links.list.availablePlugins", readAvailableLinkPluginEntry),
  }
}

export function readLinkInstall(value: unknown): LinkInstallReply {
  const source = object(value, "environments.links.install")
  return {
    kind: string(source.kind, "environments.links.install.kind"),
    binary: string(source.binary, "environments.links.install.binary"),
    version: string(source.version, "environments.links.install.version"),
    binaryPath: string(source.binaryPath, "environments.links.install.binaryPath"),
    alreadyInstalled: boolean(source.alreadyInstalled, "environments.links.install.alreadyInstalled"),
    reloadErrors: source.reloadErrors === undefined
      ? []
      : array(source.reloadErrors, "environments.links.install.reloadErrors", string),
  }
}

export function readLinkRemove(value: unknown): boolean {
  const source = object(value, "environments.links.remove")
  return boolean(source.removed, "environments.links.remove.removed")
}

export type RemoteLinkPreset =
  | "go:link-websocket-dial"
  | "go:link-websocket-listen"
  | "go:link-ssh-dial"
  | "go:link-tailscale"
  | "go:link-tcp-dial"
  | "custom"

export type RemoteLinkDraft = {
  id: string
  preset: RemoteLinkPreset
  customName: string
  address: string
  tokenFile: string
  ca: string
  cert: string
  key: string
  configJson: string
}

export function defaultRemoteLinkDraft(): RemoteLinkDraft {
  return {
    id: "",
    preset: "go:link-websocket-dial",
    customName: "",
    address: "",
    tokenFile: "",
    ca: "",
    cert: "",
    key: "",
    configJson: "{}",
  }
}

export function buildLinkSetRequest(draft: RemoteLinkDraft): {
  id: string
  name: string
  config: Record<string, unknown>
  enabled: boolean
  autoInstall: boolean
} {
  const id = draft.id.trim()
  if (!id) throw new Error("Link ID is required")
  const name = draft.preset === "custom" ? draft.customName.trim() : draft.preset
  if (!name) throw new Error("Link plugin name is required")
  let config: Record<string, unknown>
  if (draft.preset === "go:link-websocket-dial" || draft.preset === "go:link-websocket-listen") {
    const address = draft.address.trim()
    if (!address) throw new Error("WebSocket address is required")
    config = { address }
    if (draft.tokenFile.trim() !== "") config.tokenFile = draft.tokenFile.trim()
    if (draft.preset === "go:link-websocket-dial") {
      if (draft.ca.trim() !== "") config.ca = draft.ca.trim()
    } else {
      if (draft.cert.trim() !== "") config.cert = draft.cert.trim()
      if (draft.key.trim() !== "") config.key = draft.key.trim()
    }
  } else {
    const raw = draft.configJson.trim() || "{}"
    const parsed: unknown = JSON.parse(raw)
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw new Error("Link config must be a JSON object")
    }
    config = parsed as Record<string, unknown>
  }
  return {
    id,
    name,
    config,
    enabled: true,
    autoInstall: true,
  }
}

export const SHARED_ENV_CONNECT_TIMEOUT_MS = 45_000

export type ExposureStatus = {
  available: boolean
  enabled: boolean
  target: string
  activeConnections: number
  roots: string[]
  cliOverride: boolean
}

export type SharedPeerRoute = {
  type: string
  endpoint: string
  address: string
}

export type SharedPeerEntry = {
  name: string
  label: string
  identity: string
  verified: boolean
  routes: SharedPeerRoute[]
}

export type MountedSharedEnvEntry = {
  target: string
  address: string
  identity: string
  name: string
  remoteTarget: string
  linkType: string
}

export type SharedPeersReply = {
  available: boolean
  peers: SharedPeerEntry[]
  mounted: MountedSharedEnvEntry[]
}

export function readExposureStatus(value: unknown): ExposureStatus {
  const source = object(value, "environments.exposure")
  return {
    available: boolean(source.available, "environments.exposure.available"),
    enabled: boolean(source.enabled, "environments.exposure.enabled"),
    target: string(source.target, "environments.exposure.target"),
    activeConnections: integer(source.activeConnections, "environments.exposure.activeConnections"),
    roots: array(source.roots, "environments.exposure.roots", string),
    cliOverride: boolean(source.cliOverride, "environments.exposure.cliOverride"),
  }
}

function readSharedPeerRoute(value: unknown, at: string): SharedPeerRoute {
  const source = object(value, at)
  return {
    type: string(source.type, `${at}.type`),
    endpoint: string(source.endpoint, `${at}.endpoint`),
    address: string(source.address, `${at}.address`),
  }
}

function readSharedPeerEntry(value: unknown, at: string): SharedPeerEntry {
  const source = object(value, at)
  return {
    name: string(source.name, `${at}.name`),
    label: string(source.label, `${at}.label`),
    identity: string(source.identity, `${at}.identity`),
    verified: boolean(source.verified, `${at}.verified`),
    routes: array(source.routes, `${at}.routes`, readSharedPeerRoute),
  }
}

export function readMountedSharedEnv(value: unknown, at = "environments.shared.connect"): MountedSharedEnvEntry {
  const source = object(value, at)
  return {
    target: string(source.target, `${at}.target`),
    address: string(source.address, `${at}.address`),
    identity: string(source.identity, `${at}.identity`),
    name: string(source.name, `${at}.name`),
    remoteTarget: string(source.remoteTarget, `${at}.remoteTarget`),
    linkType: string(source.linkType, `${at}.linkType`),
  }
}

export function readSharedPeers(value: unknown): SharedPeersReply {
  const source = object(value, "environments.shared.peers")
  return {
    available: boolean(source.available, "environments.shared.peers.available"),
    peers: array(source.peers, "environments.shared.peers.peers", readSharedPeerEntry),
    mounted: array(source.mounted, "environments.shared.peers.mounted", readMountedSharedEnv),
  }
}

export function readSharedDisconnect(value: unknown): boolean {
  const source = object(value, "environments.shared.disconnect")
  return boolean(source.disconnected, "environments.shared.disconnect.disconnected")
}
