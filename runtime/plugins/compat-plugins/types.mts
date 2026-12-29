export type CompatFormat = 'codex' | 'claude'

export type CompatOrigin = 'installed' | 'shared' | 'extra'

export interface CompatManifestInterface {
  displayName?: string
  shortDescription?: string
  logo?: string
}

export interface CompatManifest {
  name: string
  format: CompatFormat
  manifestPath: string
  version?: string
  description?: string
  interface?: CompatManifestInterface
  skills?: string
  hooks?: string
  mcpServers?: string | Record<string, unknown>
}

export interface CompatProvenance {
  source: string
  installedAt: string
  ref?: string
  sparsePaths?: string[]
  resolvedRevision?: string
  marketplace?: string
  item?: string
  generated?: boolean
}

export interface DiscoveredBundle {
  name: string
  root: string
  realRoot: string
  origin: CompatOrigin
  readOnly: boolean
  manifest: CompatManifest
  skillsDir?: string
  mcpPath?: string
  inlineMcpServers?: Record<string, unknown>
  hooksPath?: string
  binDir?: string
  provenance?: CompatProvenance
  warnings: string[]
}

export interface CompatConfig {
  scanSharedAgentsRoot: boolean
  extraRoots: string[]
}

export interface BundleRuntimeStatus {
  name: string
  format: CompatFormat
  origin: CompatOrigin
  readOnly: boolean
  enabled: boolean
  root: string
  version?: string
  displayName?: string
  description?: string
  components: {
    skills: boolean
    mcp: boolean
    hooks: boolean
    bin: boolean
  }
  provenance?: CompatProvenance
  warnings: string[]
  errors: string[]
}

export interface UpdateCheckResult {
  name: string
  status: 'current' | 'outdated' | 'unknown'
  currentRevision?: string
  latestRevision?: string
  source?: string
  ref?: string
  reason?: string
}

export type MarketplaceFormat = 'codex' | 'claude'

export type MarketplaceItemSource =
  | { kind: 'local'; path: string }
  | { kind: 'url'; url: string; ref?: string; sha?: string }
  | { kind: 'github'; repo: string; ref?: string; sha?: string }
  | { kind: 'git-subdir'; url: string; path: string; ref?: string; sha?: string }
  | { kind: 'npm'; package: string; version?: string; registry?: string }

export interface MarketplaceItem {
  marketplace: string
  name: string
  description?: string
  version?: string
  category?: string
  strict: boolean
  skills: string[]
  source?: MarketplaceItemSource
  installable: boolean
  uninstallableReason?: string
}

export interface MarketplaceRecord {
  name: string
  source: string
  kind: 'local' | 'git'
  ref?: string
  dir: string
  addedAt: string
  updatedAt: string
  format?: MarketplaceFormat
  description?: string
}

export interface MarketplaceRegistryState {
  version: 1
  marketplaces: Record<string, MarketplaceRecord>
}

export interface ActivationState {
  version: 1
  disabled: string[]
  enabledDiscovered: string[]
}

export class CompatError extends Error {
  readonly code: string

  constructor(code: string, message: string) {
    super(message)
    this.name = 'CompatError'
    this.code = code
  }
}
