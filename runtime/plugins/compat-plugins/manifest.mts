import fs from 'node:fs/promises'
import path from 'node:path'
import {
  isRecord,
  isStagingName,
  resolveInsideRoot,
  statKind,
  validatePluginName,
} from './fs-utils.mts'
import {
  CompatError,
  type CompatFormat,
  type CompatManifest,
  type CompatOrigin,
  type CompatProvenance,
  type DiscoveredBundle,
} from './types.mts'

const MANIFEST_CANDIDATES: ReadonlyArray<{ format: CompatFormat; relative: string }> = [
  { format: 'codex', relative: path.join('.codex-plugin', 'plugin.json') },
  { format: 'claude', relative: path.join('.claude-plugin', 'plugin.json') },
]

const UNSUPPORTED_COMPONENTS: ReadonlyArray<{ key: string; hint: string }> = [
  { key: 'commands', hint: 'use skills/ in Dim' },
  { key: 'agents', hint: 'use skills/ in Dim' },
  { key: 'statusLine', hint: 'not supported in Dim' },
  { key: 'lspServers', hint: 'not supported in Dim' },
  { key: 'outputStyles', hint: 'use skills/ in Dim' },
]

export const PROVENANCE_FILE = 'dim-install.json'

function optionalString(record: Record<string, unknown>, key: string): string | undefined {
  const value = record[key]
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'string') {
    throw new CompatError('invalid_manifest', `${key} must be a string`)
  }
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

function optionalMcpServers(
  record: Record<string, unknown>,
  key: string,
): string | Record<string, unknown> | undefined {
  const value = record[key]
  if (value === undefined || value === null) return undefined
  if (typeof value === 'string') {
    const trimmed = value.trim()
    return trimmed.length > 0 ? trimmed : undefined
  }
  if (isRecord(value)) {
    return value
  }
  throw new CompatError('invalid_manifest', `${key} must be a string or JSON object`)
}

export async function detectManifest(
  bundleDir: string,
): Promise<{ format: CompatFormat; manifestPath: string } | null> {
  const realRoot = await fs.realpath(bundleDir)
  for (const candidate of MANIFEST_CANDIDATES) {
    const full = path.join(realRoot, candidate.relative)
    if ((await statKind(full)) === 'file') {
      const resolved = await resolveInsideRoot(realRoot, candidate.relative, 'manifest')
      return { format: candidate.format, manifestPath: resolved }
    }
  }
  return null
}

async function readManifestWithWarnings(
  bundleDir: string,
): Promise<{ manifest: CompatManifest; warnings: string[] }> {
  const realRoot = await fs.realpath(bundleDir)
  const detected = await detectManifest(realRoot)
  if (!detected) {
    throw new CompatError(
      'invalid_manifest',
      `no .codex-plugin/plugin.json or .claude-plugin/plugin.json in ${bundleDir}`,
    )
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(await fs.readFile(detected.manifestPath, 'utf8'))
  } catch (error) {
    throw new CompatError(
      'invalid_manifest',
      `${detected.manifestPath}: ${error instanceof Error ? error.message : String(error)}`,
    )
  }
  if (!isRecord(parsed)) {
    throw new CompatError('invalid_manifest', `${detected.manifestPath} must be a JSON object`)
  }
  const name = validatePluginName(parsed.name, 'name')
  const version = optionalString(parsed, 'version')
  const description = optionalString(parsed, 'description')
  let iface: CompatManifest['interface']
  if (parsed.interface !== undefined && parsed.interface !== null) {
    if (!isRecord(parsed.interface)) {
      throw new CompatError('invalid_manifest', 'interface must be a JSON object')
    }
    iface = {
      displayName: optionalString(parsed.interface, 'displayName'),
      shortDescription: optionalString(parsed.interface, 'shortDescription'),
      logo: optionalString(parsed.interface, 'logo'),
    }
  }
  const skills = optionalString(parsed, 'skills')
  const hooks = optionalString(parsed, 'hooks')
  const mcpServers = optionalMcpServers(parsed, 'mcpServers')
  const warnings: string[] = []
  for (const { key, hint } of UNSUPPORTED_COMPONENTS) {
    const hasField = parsed[key] !== undefined && parsed[key] !== null
    const hasDir = (await statKind(path.join(realRoot, key))) === 'dir'
    if (hasField || hasDir) {
      warnings.push(`Unsupported component '${key}' ignored; ${hint}`)
    }
  }
  return {
    manifest: {
      name,
      format: detected.format,
      manifestPath: detected.manifestPath,
      version,
      description: description ?? iface?.shortDescription,
      interface: iface,
      skills,
      hooks,
      mcpServers,
    },
    warnings,
  }
}

export async function readManifest(bundleDir: string): Promise<CompatManifest> {
  return (await readManifestWithWarnings(bundleDir)).manifest
}

export async function readProvenance(bundleDir: string): Promise<CompatProvenance | undefined> {
  const filePath = path.join(bundleDir, PROVENANCE_FILE)
  if ((await statKind(filePath)) !== 'file') return undefined
  try {
    const parsed = JSON.parse(await fs.readFile(filePath, 'utf8'))
    if (!isRecord(parsed) || typeof parsed.source !== 'string' || typeof parsed.installedAt !== 'string') {
      return undefined
    }
    return {
      source: parsed.source,
      installedAt: parsed.installedAt,
      ref: typeof parsed.ref === 'string' ? parsed.ref : undefined,
      sparsePaths: Array.isArray(parsed.sparsePaths)
        ? parsed.sparsePaths.filter((p): p is string => typeof p === 'string')
        : undefined,
      resolvedRevision: typeof parsed.resolvedRevision === 'string' ? parsed.resolvedRevision : undefined,
      marketplace: typeof parsed.marketplace === 'string' ? parsed.marketplace : undefined,
      item: typeof parsed.item === 'string' ? parsed.item : undefined,
      generated: typeof parsed.generated === 'boolean' ? parsed.generated : undefined,
    }
  } catch {
    return undefined
  }
}

export async function writeProvenance(bundleDir: string, provenance: CompatProvenance): Promise<void> {
  const filePath = path.join(bundleDir, PROVENANCE_FILE)
  await fs.writeFile(filePath, `${JSON.stringify(provenance, null, 2)}\n`, 'utf8')
}

export async function inspectBundleDir(
  bundleDir: string,
  origin: CompatOrigin,
  readOnly: boolean,
): Promise<DiscoveredBundle> {
  const realRoot = await fs.realpath(bundleDir)
  const { manifest, warnings } = await readManifestWithWarnings(realRoot)

  let skillsDir: string | undefined
  if (manifest.skills) {
    try {
      const candidate = await resolveInsideRoot(realRoot, manifest.skills, 'skills')
      if ((await statKind(candidate)) === 'dir') {
        skillsDir = candidate
      } else {
        warnings.push(`declared skills path is not a directory: ${manifest.skills}`)
      }
    } catch (error) {
      warnings.push(error instanceof Error ? error.message : String(error))
    }
  } else {
    const defaultSkills = path.join(realRoot, 'skills')
    if ((await statKind(defaultSkills)) === 'dir') {
      try {
        skillsDir = await resolveInsideRoot(realRoot, 'skills', 'skills')
      } catch (error) {
        warnings.push(error instanceof Error ? error.message : String(error))
      }
    }
  }

  let mcpPath: string | undefined
  let inlineMcpServers: Record<string, unknown> | undefined
  if (typeof manifest.mcpServers === 'string') {
    try {
      const candidate = await resolveInsideRoot(realRoot, manifest.mcpServers, 'mcpServers')
      if ((await statKind(candidate)) === 'file') {
        mcpPath = candidate
      } else {
        warnings.push(`declared mcpServers path is not a file: ${manifest.mcpServers}`)
      }
    } catch (error) {
      warnings.push(error instanceof Error ? error.message : String(error))
    }
  } else if (manifest.mcpServers !== undefined) {
    inlineMcpServers = manifest.mcpServers
  } else {
    const defaultMcp = path.join(realRoot, '.mcp.json')
    if ((await statKind(defaultMcp)) === 'file') {
      try {
        mcpPath = await resolveInsideRoot(realRoot, '.mcp.json', 'mcpServers')
      } catch (error) {
        warnings.push(error instanceof Error ? error.message : String(error))
      }
    }
  }

  let hooksPath: string | undefined
  if (manifest.hooks) {
    try {
      const candidate = await resolveInsideRoot(realRoot, manifest.hooks, 'hooks')
      if ((await statKind(candidate)) === 'file') {
        hooksPath = candidate
      } else {
        warnings.push(`declared hooks path is not a file: ${manifest.hooks}`)
      }
    } catch (error) {
      warnings.push(error instanceof Error ? error.message : String(error))
    }
  } else {
    for (const rel of [path.join('hooks', 'hooks.json'), 'hooks.json']) {
      const candidate = path.join(realRoot, rel)
      if ((await statKind(candidate)) === 'file') {
        try {
          hooksPath = await resolveInsideRoot(realRoot, rel, 'hooks')
          break
        } catch (error) {
          warnings.push(error instanceof Error ? error.message : String(error))
        }
      }
    }
  }

  let binDir: string | undefined
  const defaultBin = path.join(realRoot, 'bin')
  if ((await statKind(defaultBin)) === 'dir') {
    try {
      binDir = await resolveInsideRoot(realRoot, 'bin', 'bin')
    } catch (error) {
      warnings.push(error instanceof Error ? error.message : String(error))
    }
  }

  const provenance = await readProvenance(realRoot)

  return {
    name: manifest.name,
    root: bundleDir,
    realRoot,
    origin,
    readOnly,
    manifest,
    skillsDir,
    mcpPath,
    inlineMcpServers,
    hooksPath,
    binDir,
    provenance,
    warnings,
  }
}

export interface DiscoveryRoot {
  dir: string
  origin: CompatOrigin
  readOnly: boolean
}

export interface DiscoveryOutput {
  bundles: DiscoveredBundle[]
  scanWarnings: string[]
}

export async function discoverBundles(roots: DiscoveryRoot[]): Promise<DiscoveryOutput> {
  const seenNames = new Set<string>()
  const seenRoots = new Set<string>()
  const bundles: DiscoveredBundle[] = []
  const scanWarnings: string[] = []

  for (const root of roots) {
    if ((await statKind(root.dir)) !== 'dir') continue
    let realRootDir: string
    try {
      realRootDir = await fs.realpath(root.dir)
    } catch {
      continue
    }
    if (seenRoots.has(realRootDir)) continue
    seenRoots.add(realRootDir)

    let entries: string[]
    try {
      entries = (await fs.readdir(root.dir)).sort()
    } catch (error) {
      scanWarnings.push(
        `cannot read ${root.dir}: ${error instanceof Error ? error.message : String(error)}`,
      )
      continue
    }

    for (const entryName of entries) {
      if (isStagingName(entryName)) continue
      const candidateDir = path.join(root.dir, entryName)
      const kind = await statKind(candidateDir)
      if (kind !== 'dir') continue
      let detected: { format: CompatFormat; manifestPath: string } | null
      try {
        detected = await detectManifest(candidateDir)
      } catch (error) {
        scanWarnings.push(
          `${candidateDir}: ${error instanceof Error ? error.message : String(error)}`,
        )
        continue
      }
      if (!detected) continue
      try {
        const bundle = await inspectBundleDir(candidateDir, root.origin, root.readOnly)
        if (seenNames.has(bundle.name)) continue
        seenNames.add(bundle.name)
        bundles.push(bundle)
      } catch (error) {
        scanWarnings.push(
          `${candidateDir}: ${error instanceof Error ? error.message : String(error)}`,
        )
      }
    }
  }

  return { bundles, scanWarnings }
}
