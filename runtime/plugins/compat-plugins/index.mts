import path from 'node:path'
import type {
  BridgeJsonValue,
  ForeignMethodReply,
  HooksService,
  HostPlatform,
  ManagementMethods,
  McpService,
  MethodDecl,
  PluginFiles,
  SkillsCatalog,
  Toolchains,
} from '../../../npm/plugin.js'
import { isRecord } from './fs-utils.mts'
import {
  checkBundleUpdate,
  installBundle,
  removeOwnedBundle,
} from './installer.mts'
import { discoverBundles, type DiscoveryRoot } from './manifest.mts'
import { MarketplaceRegistry, type MarketplaceStore } from './marketplace.mts'
import { translateHooksConfig, translateMcpConfig, translateMcpServers } from './translate.mts'
import {
  CompatError,
  type ActivationState,
  type BundleRuntimeStatus,
  type CompatConfig,
  type DiscoveredBundle,
  type MarketplaceRegistryState,
} from './types.mts'

const STATE_PREFIX = 'compat-plugins'
const ACTIVATION_FILE = `${STATE_PREFIX}/state/disabled.json`
const MARKETPLACES_FILE = `${STATE_PREFIX}/state/marketplaces.json`
const CONFIG_FILE = `${STATE_PREFIX}/state/config.json`

function pluginKey(name: string): string {
  return `compat:${name}`
}

function defaultConfig(): CompatConfig {
  return {
    scanSharedAgentsRoot: true,
    extraRoots: [],
  }
}

function parseActivationState(text: string | null): ActivationState {
  if (!text) return { version: 1, disabled: [], enabledDiscovered: [] }
  try {
    const parsed = JSON.parse(text)
    if (isRecord(parsed)) {
      const disabled = Array.isArray(parsed.disabled)
        ? parsed.disabled.filter((item): item is string => typeof item === 'string')
        : []
      const enabledDiscovered = Array.isArray(parsed.enabledDiscovered)
        ? parsed.enabledDiscovered.filter((item): item is string => typeof item === 'string')
        : []
      return {
        version: 1,
        disabled,
        enabledDiscovered,
      }
    }
  } catch {
    return { version: 1, disabled: [], enabledDiscovered: [] }
  }
  return { version: 1, disabled: [], enabledDiscovered: [] }
}

function isBundleEnabled(
  bundle: DiscoveredBundle,
  disabled: ReadonlySet<string>,
  enabledDiscovered: ReadonlySet<string>,
): boolean {
  if (bundle.origin === 'installed') {
    return !disabled.has(bundle.name)
  }
  return enabledDiscovered.has(bundle.realRoot)
}

function parseMarketplaceState(text: string | null): MarketplaceRegistryState {
  if (!text) return { version: 1, marketplaces: {} }
  try {
    const parsed = JSON.parse(text)
    if (isRecord(parsed) && isRecord(parsed.marketplaces)) {
      return {
        version: 1,
        marketplaces: parsed.marketplaces as MarketplaceRegistryState['marketplaces'],
      }
    }
  } catch {
    return { version: 1, marketplaces: {} }
  }
  return { version: 1, marketplaces: {} }
}

function parseConfigState(text: string | null): CompatConfig {
  if (!text) return defaultConfig()
  try {
    const parsed = JSON.parse(text)
    if (isRecord(parsed)) {
      return {
        scanSharedAgentsRoot:
          typeof parsed.scanSharedAgentsRoot === 'boolean' ? parsed.scanSharedAgentsRoot : true,
        extraRoots: Array.isArray(parsed.extraRoots)
          ? parsed.extraRoots.filter((item): item is string => typeof item === 'string')
          : [],
      }
    }
  } catch {
    return defaultConfig()
  }
  return defaultConfig()
}

function expectObject(params: unknown): Record<string, unknown> {
  if (params === undefined || params === null) return {}
  if (!isRecord(params)) {
    throw new CompatError('invalid_params', 'parameters must be a JSON object')
  }
  return params
}

function requiredString(params: Record<string, unknown>, field: string): string {
  const value = params[field]
  if (typeof value !== 'string' || value.trim().length === 0) {
    throw new CompatError('invalid_params', `${field} must be a non-empty string`)
  }
  return value.trim()
}

function optionalStringParam(params: Record<string, unknown>, field: string): string | undefined {
  const value = params[field]
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'string') {
    throw new CompatError('invalid_params', `${field} must be a string`)
  }
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

function optionalBooleanParam(params: Record<string, unknown>, field: string): boolean | undefined {
  const value = params[field]
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'boolean') {
    throw new CompatError('invalid_params', `${field} must be a boolean`)
  }
  return value
}

function optionalStringArrayParam(
  params: Record<string, unknown>,
  field: string,
): string[] | undefined {
  const value = params[field]
  if (value === undefined || value === null) return undefined
  if (value === 'all') return undefined
  if (!Array.isArray(value) || !value.every(item => typeof item === 'string')) {
    throw new CompatError('invalid_params', `${field} must be an array of strings or "all"`)
  }
  return value.map(item => item.trim()).filter(item => item.length > 0)
}

function formatError(error: unknown): ForeignMethodReply {
  if (error instanceof CompatError) {
    return { code: error.code, message: error.message }
  }
  if (error instanceof Error) {
    const maybeCode = (error as { code?: unknown }).code
    return {
      code: typeof maybeCode === 'string' && maybeCode.length > 0 ? maybeCode : 'compat_error',
      message: error.message,
    }
  }
  return { code: 'compat_error', message: String(error) }
}

interface ActiveRegistration {
  skills: boolean
  mcp: boolean
  hooks: boolean
  bin: boolean
}

const RUTIS_LEAF_PLUGIN = Symbol.for('rutis.leaf-plugin')
const RUTIS_PLUGIN_FILE = Symbol.for('rutis.plugin-file')
const RUTIS_PLUGIN_API = 3

interface LeafContext {
  use<T>(name: string): T
}

export default Object.freeze({
  name: 'CompatPlugins',
  provides: {},
  inject: [
    'hostPlatform',
    'pluginFiles',
    'managementMethods',
    'skillsCatalog',
    'mcpService',
    'hooksService',
    'toolchains',
  ],
  optional: [],
  announces: true,
  api: RUTIS_PLUGIN_API,
  [RUTIS_LEAF_PLUGIN]: true,
  [RUTIS_PLUGIN_FILE]: import.meta.url,
  async apply(ctx: LeafContext) {
    const hostPlatform = ctx.use<HostPlatform>('hostPlatform')
    const pluginFiles = ctx.use<PluginFiles>('pluginFiles')
    const managementMethods = ctx.use<ManagementMethods>('managementMethods')
    const skillsCatalog = ctx.use<SkillsCatalog>('skillsCatalog')
    const mcpService = ctx.use<McpService>('mcpService')
    const hooksService = ctx.use<HooksService>('hooksService')
    const toolchainSource = ctx.use<Toolchains>('toolchains')

    const info = await hostPlatform.info()
    const bundlesDir = await pluginFiles.createDirectory({ name: `${STATE_PREFIX}/bundles` })
    const marketplacesDir = await pluginFiles.createDirectory({ name: `${STATE_PREFIX}/marketplaces` })
    await pluginFiles.createDirectory({ name: `${STATE_PREFIX}/data` })
    await pluginFiles.createDirectory({ name: `${STATE_PREFIX}/state` })
    const sharedAgentsDir = path.join(info.home, '.agents', 'plugins')

    let serial: Promise<void> = Promise.resolve()
    const runExclusive = <T,>(work: () => Promise<T>): Promise<T> => {
      const next = serial.then(work, work)
      serial = next.then(
        () => undefined,
        () => undefined,
      )
      return next
    }

    const readActivation = async (): Promise<{
      disabled: Set<string>
      enabledDiscovered: Set<string>
    }> => {
      const state = (await pluginFiles.withLock({ name: ACTIVATION_FILE }, current => ({
        value: parseActivationState(current) as unknown as BridgeJsonValue,
      }))) as unknown as ActivationState
      return {
        disabled: new Set(Array.isArray(state?.disabled) ? state.disabled : []),
        enabledDiscovered: new Set(
          Array.isArray(state?.enabledDiscovered) ? state.enabledDiscovered : [],
        ),
      }
    }

    const setInstalledDisabled = async (name: string, disabled: boolean): Promise<void> => {
      await pluginFiles.withLock({ name: ACTIVATION_FILE }, current => {
        const state = parseActivationState(current)
        const set = new Set(state.disabled)
        if (disabled) {
          set.add(name)
        } else {
          set.delete(name)
        }
        const next: ActivationState = {
          version: 1,
          disabled: [...set].sort(),
          enabledDiscovered: [...new Set(state.enabledDiscovered)].sort(),
        }
        return { text: `${JSON.stringify(next, null, 2)}\n`, value: null }
      })
    }

    const setDiscoveredEnabled = async (realRoot: string, enabled: boolean): Promise<void> => {
      await pluginFiles.withLock({ name: ACTIVATION_FILE }, current => {
        const state = parseActivationState(current)
        const set = new Set(state.enabledDiscovered)
        if (enabled) {
          set.add(realRoot)
        } else {
          set.delete(realRoot)
        }
        const next: ActivationState = {
          version: 1,
          disabled: [...new Set(state.disabled)].sort(),
          enabledDiscovered: [...set].sort(),
        }
        return { text: `${JSON.stringify(next, null, 2)}\n`, value: null }
      })
    }

    const readConfig = async (): Promise<CompatConfig> => {
      const cfg = (await pluginFiles.withLock({ name: CONFIG_FILE }, current => ({
        value: parseConfigState(current) as unknown as BridgeJsonValue,
      }))) as unknown as CompatConfig
      return cfg ?? defaultConfig()
    }

    const marketplaceStore: MarketplaceStore = {
      async read() {
        return (await pluginFiles.withLock({ name: MARKETPLACES_FILE }, current => ({
          value: parseMarketplaceState(current) as unknown as BridgeJsonValue,
        }))) as unknown as MarketplaceRegistryState
      },
      async update(change) {
        let output: unknown
        await pluginFiles.withLock({ name: MARKETPLACES_FILE }, async current => {
          const state = parseMarketplaceState(current)
          const updated = await change(state)
          output = updated.value
          return {
            text: `${JSON.stringify(updated.state, null, 2)}\n`,
            value: null,
          }
        })
        return output as never
      },
    }

    const marketplaces = new MarketplaceRegistry({
      store: marketplaceStore,
      marketplacesDir,
      ownedBundlesDir: bundlesDir,
    })

    const activeRegistrations = new Map<string, ActiveRegistration>()
    let discovered = new Map<string, DiscoveredBundle>()
    let statuses = new Map<string, BundleRuntimeStatus>()
    let lastScanWarnings: string[] = []

    const withdrawBundle = async (name: string): Promise<void> => {
      const active = activeRegistrations.get(name)
      if (!active) return
      const key = pluginKey(name)
      if (active.skills) {
        await skillsCatalog.withdrawRuntime({ plugin: key }).catch(() => {})
      }
      if (active.mcp) {
        await mcpService.withdrawRuntime({ plugin: key }).catch(() => {})
      }
      if (active.hooks) {
        await hooksService.withdrawRuntime({ plugin: key }).catch(() => {})
      }
      if (active.bin) {
        await toolchainSource.withdrawRuntime({ plugin: key }).catch(() => {})
      }
      activeRegistrations.delete(name)
    }

    const externalRoots = (config: CompatConfig): DiscoveryRoot[] => {
      const roots: DiscoveryRoot[] = []
      if (config.scanSharedAgentsRoot) {
        roots.push({ dir: sharedAgentsDir, origin: 'shared', readOnly: true })
      }
      for (const extra of config.extraRoots) {
        roots.push({ dir: extra, origin: 'extra', readOnly: true })
      }

      return roots
    }

    const syncAll = async (): Promise<BundleRuntimeStatus[]> => {
      const [activation, config] = await Promise.all([readActivation(), readConfig()])
      const scan = await discoverBundles([
        { dir: bundlesDir, origin: 'installed', readOnly: false },
        ...externalRoots(config),
      ])
      lastScanWarnings = scan.scanWarnings
      const nextDiscovered = new Map<string, DiscoveredBundle>()
      for (const bundle of scan.bundles) {
        nextDiscovered.set(bundle.name, bundle)
      }

      for (const existingName of [...activeRegistrations.keys()]) {
        const nextBundle = nextDiscovered.get(existingName)
        if (
          !nextBundle ||
          !isBundleEnabled(nextBundle, activation.disabled, activation.enabledDiscovered)
        ) {
          await withdrawBundle(existingName)
        }
      }

      const nextStatuses = new Map<string, BundleRuntimeStatus>()
      for (const bundle of scan.bundles) {
        const enabled = isBundleEnabled(bundle, activation.disabled, activation.enabledDiscovered)
        const warnings = [...bundle.warnings]
        const errors: string[] = []
        const key = pluginKey(bundle.name)
        const reg: ActiveRegistration = { skills: false, mcp: false, hooks: false, bin: false }

        if (enabled) {
          const pluginDataDir = await pluginFiles.createDirectory({
            name: `${STATE_PREFIX}/data/${bundle.name}`,
          })
          if (bundle.skillsDir) {
            try {
              const issues = await skillsCatalog.registerRuntime({
                plugin: key,
                root: bundle.skillsDir,
              })
              reg.skills = true
              for (const issue of issues) {
                warnings.push(`skill issue: ${JSON.stringify(issue)}`)
              }
            } catch (error) {
              errors.push(`skills: ${error instanceof Error ? error.message : String(error)}`)
            }
          } else if (activeRegistrations.get(bundle.name)?.skills) {
            await skillsCatalog.withdrawRuntime({ plugin: key }).catch(() => {})
          }

          if (bundle.mcpPath || bundle.inlineMcpServers) {
            const translated = bundle.mcpPath
              ? await translateMcpConfig(
                  bundle.mcpPath,
                  bundle.realRoot,
                  pluginDataDir,
                )
              : await translateMcpServers(
                  bundle.inlineMcpServers!,
                  bundle.realRoot,
                  pluginDataDir,
                )
            warnings.push(...translated.warnings)
            if (translated.document) {
              try {
                await mcpService.registerRuntime({
                  plugin: key,
                  dir: bundle.realRoot,
                  document: translated.document as unknown as BridgeJsonValue,
                })
                reg.mcp = true
              } catch (error) {
                errors.push(`mcp: ${error instanceof Error ? error.message : String(error)}`)
              }
            } else if (activeRegistrations.get(bundle.name)?.mcp) {
              await mcpService.withdrawRuntime({ plugin: key }).catch(() => {})
            }
          } else if (activeRegistrations.get(bundle.name)?.mcp) {
            await mcpService.withdrawRuntime({ plugin: key }).catch(() => {})
          }

          if (bundle.hooksPath) {
            const translated = await translateHooksConfig(
              bundle.hooksPath,
              bundle.realRoot,
              { dataDir: pluginDataDir },
            )
            warnings.push(...translated.warnings)
            if (translated.document) {
              try {
                await hooksService.registerRuntime({
                  plugin: key,
                  dir: bundle.realRoot,
                  document: translated.document as unknown as BridgeJsonValue,
                })
                reg.hooks = true
              } catch (error) {
                errors.push(`hooks: ${error instanceof Error ? error.message : String(error)}`)
              }
            } else if (activeRegistrations.get(bundle.name)?.hooks) {
              await hooksService.withdrawRuntime({ plugin: key }).catch(() => {})
            }
          } else if (activeRegistrations.get(bundle.name)?.hooks) {
            await hooksService.withdrawRuntime({ plugin: key }).catch(() => {})
          }

          if (bundle.binDir) {
            try {
              await toolchainSource.registerRuntime({
                plugin: key,
                bin: bundle.binDir,
                root: bundle.realRoot,
              })
              reg.bin = true
            } catch (error) {
              errors.push(`bin: ${error instanceof Error ? error.message : String(error)}`)
            }
          } else if (activeRegistrations.get(bundle.name)?.bin) {
            await toolchainSource.withdrawRuntime({ plugin: key }).catch(() => {})
          }

          activeRegistrations.set(bundle.name, reg)
        }

        nextStatuses.set(bundle.name, {
          name: bundle.name,
          format: bundle.manifest.format,
          origin: bundle.origin,
          readOnly: bundle.readOnly,
          enabled,
          root: bundle.root,
          version: bundle.manifest.version,
          displayName: bundle.manifest.interface?.displayName,
          description: bundle.manifest.description,
          components: {
            skills: Boolean(bundle.skillsDir),
            mcp: Boolean(
              bundle.mcpPath ||
                (bundle.inlineMcpServers && Object.keys(bundle.inlineMcpServers).length > 0),
            ),
            hooks: Boolean(bundle.hooksPath),
            bin: Boolean(bundle.binDir),
          },
          provenance: bundle.provenance,
          warnings,
          errors,
        })
      }

      discovered = nextDiscovered
      statuses = nextStatuses
      return [...statuses.values()]
    }

    const applySelectiveSkills = async (
      bundleName: string,
      selectedSkills: string[],
    ): Promise<{ enabledSkills: string[]; disabledSkills: string[]; warnings: string[] }> => {
      const key = pluginKey(bundleName)
      const pluginSkills = await skillsCatalog.pluginSkills({ plugin: key })
      const wanted = new Set(selectedSkills)
      const knownNames = new Set(pluginSkills.map(skill => skill.name))
      const knownIds = new Set(pluginSkills.map(skill => skill.id))
      const warnings: string[] = []
      for (const req of wanted) {
        if (!knownNames.has(req) && !knownIds.has(req)) {
          warnings.push(`requested skill ${JSON.stringify(req)} was not found in plugin ${JSON.stringify(bundleName)}`)
        }
      }
      const enabledSkills: string[] = []
      const disabledSkills: string[] = []
      for (const skill of pluginSkills) {
        const keep = wanted.has(skill.name) || wanted.has(skill.id)
        await skillsCatalog.setSkillEnabled({ id: skill.id, enabled: keep })
        if (keep) {
          enabledSkills.push(skill.id)
        } else {
          disabledSkills.push(skill.id)
        }
      }
      return { enabledSkills, disabledSkills, warnings }
    }

    await runExclusive(() => syncAll())

    const pluginDecls: MethodDecl[] = [
      { name: 'compat_plugin.list', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_plugin.inspect', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_plugin.install', mutating: true, interruption: 'report', progress: true },
      { name: 'compat_plugin.enable', mutating: true, interruption: 'report', progress: false },
      { name: 'compat_plugin.disable', mutating: true, interruption: 'report', progress: false },
      { name: 'compat_plugin.reload', mutating: true, interruption: 'report', progress: false },
      { name: 'compat_plugin.check_update', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_plugin.update', mutating: true, interruption: 'report', progress: true },
      { name: 'compat_plugin.remove', mutating: true, interruption: 'report', progress: false },
    ]

    await managementMethods.register('compat_plugin', pluginDecls, async call => {
      try {
        const params = expectObject(call.params)
        switch (call.method) {
          case 'compat_plugin.list': {
            const list = await runExclusive(() => syncAll())
            return {
              kind: 'value',
              value: {
                plugins: list,
                scanWarnings: lastScanWarnings,
              } as unknown as BridgeJsonValue,
            }
          }
          case 'compat_plugin.inspect': {
            const name = requiredString(params, 'name')
            await runExclusive(() => syncAll())
            const found = statuses.get(name)
            if (!found) {
              throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
            }
            const skills = found.enabled
              ? await skillsCatalog.pluginSkills({ plugin: pluginKey(name) })
              : []
            return {
              kind: 'value',
              value: { ...found, skills } as unknown as BridgeJsonValue,
            }
          }
          case 'compat_plugin.install': {
            const source = requiredString(params, 'source')
            const ref = optionalStringParam(params, 'ref')
            const subdir = optionalStringParam(params, 'subdir')
            const overwrite = optionalBooleanParam(params, 'overwrite') ?? false
            const enable = optionalBooleanParam(params, 'enable') ?? true
            const selectedSkills = optionalStringArrayParam(params, 'skills')
            const result = await runExclusive(async () => {
              const installed = await installBundle({
                ownedDir: bundlesDir,
                source,
                ref,
                subdir,
                overwrite,
              })
              await setInstalledDisabled(installed.name, !enable)
              await syncAll()
              const skillSelection =
                enable && selectedSkills && selectedSkills.length > 0
                  ? await applySelectiveSkills(installed.name, selectedSkills)
                  : undefined
              return {
                plugin: statuses.get(installed.name),
                skillSelection,
              }
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_plugin.enable': {
            const name = requiredString(params, 'name')
            const result = await runExclusive(async () => {
              await syncAll()
              const bundle = discovered.get(name)
              if (!bundle) {
                throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
              }
              if (bundle.origin === 'installed') {
                await setInstalledDisabled(name, false)
              } else {
                await setDiscoveredEnabled(bundle.realRoot, true)
              }
              await syncAll()
              return statuses.get(name)
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_plugin.disable': {
            const name = requiredString(params, 'name')
            const result = await runExclusive(async () => {
              await syncAll()
              const bundle = discovered.get(name)
              if (!bundle) {
                throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
              }
              if (bundle.origin === 'installed') {
                await setInstalledDisabled(name, true)
              } else {
                await setDiscoveredEnabled(bundle.realRoot, false)
              }
              await syncAll()
              return statuses.get(name)
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_plugin.reload': {
            const name = optionalStringParam(params, 'name')
            const result = await runExclusive(async () => {
              if (name) {
                await withdrawBundle(name)
              } else {
                for (const activeName of [...activeRegistrations.keys()]) {
                  await withdrawBundle(activeName)
                }
              }
              const all = await syncAll()
              if (name) {
                const found = statuses.get(name)
                if (!found) {
                  throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
                }
                return found
              }
              return { plugins: all, scanWarnings: lastScanWarnings }
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_plugin.check_update': {
            const name = optionalStringParam(params, 'name')
            const result = await runExclusive(async () => {
              await syncAll()
              if (name) {
                const bundle = discovered.get(name)
                if (!bundle) {
                  throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
                }
                return await checkBundleUpdate(bundle)
              }
              const checks = []
              for (const bundle of discovered.values()) {
                checks.push(await checkBundleUpdate(bundle))
              }
              return { updates: checks }
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_plugin.update': {
            const name = requiredString(params, 'name')
            const refOverride = optionalStringParam(params, 'ref')
            const result = await runExclusive(async () => {
              await syncAll()
              const bundle = discovered.get(name)
              if (!bundle) {
                throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
              }
              if (bundle.readOnly || bundle.origin !== 'installed') {
                throw new CompatError(
                  'read_only_plugin',
                  `plugin ${JSON.stringify(name)} is discovered read-only from ${bundle.root} and cannot be updated by Dim`,
                )
              }
              const provenance = bundle.provenance
              if (!provenance) {
                throw new CompatError(
                  'update_unavailable',
                  `plugin ${JSON.stringify(name)} has no installation provenance`,
                )
              }
              let updated: DiscoveredBundle
              if (provenance.marketplace && provenance.item) {
                await marketplaces.upgrade({ name: provenance.marketplace })
                updated = await marketplaces.install({
                  target: `${provenance.item}@${provenance.marketplace}`,
                  overwrite: true,
                })
              } else {
                updated = await installBundle({
                  ownedDir: bundlesDir,
                  source: provenance.source,
                  ref: refOverride ?? provenance.ref,
                  subdir: provenance.sparsePaths?.[0],
                  overwrite: true,
                })
              }
              await withdrawBundle(updated.name)
              await syncAll()
              return statuses.get(updated.name)
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_plugin.remove': {
            const name = requiredString(params, 'name')
            const result = await runExclusive(async () => {
              await syncAll()
              const bundle = discovered.get(name)
              if (!bundle) {
                throw new CompatError('plugin_not_found', `no compat plugin ${JSON.stringify(name)}`)
              }
              if (bundle.origin === 'installed') {
                const external = await discoverBundles(externalRoots(await readConfig()))
                const fallback = external.bundles.find(candidate => candidate.name === name)
                if (fallback) await setDiscoveredEnabled(fallback.realRoot, false)
                await withdrawBundle(name)
              }
              await removeOwnedBundle(bundlesDir, bundle)
              await setInstalledDisabled(name, false)
              await syncAll()
              return { removed: name }
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          default:
            return { code: 'unknown_method', message: `unknown method ${call.method}` }
        }
      } catch (error) {
        return formatError(error)
      }
    })

    const marketplaceDecls: MethodDecl[] = [
      { name: 'compat_marketplace.add', mutating: true, interruption: 'report', progress: true },
      { name: 'compat_marketplace.list', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_marketplace.upgrade', mutating: true, interruption: 'report', progress: true },
      { name: 'compat_marketplace.remove', mutating: true, interruption: 'report', progress: false },
      { name: 'compat_marketplace.items', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_marketplace.page', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_marketplace.info', mutating: false, interruption: 'report', progress: false },
      { name: 'compat_marketplace.install', mutating: true, interruption: 'report', progress: true },
    ]

    await managementMethods.register('compat_marketplace', marketplaceDecls, async call => {
      try {
        const params = expectObject(call.params)
        switch (call.method) {
          case 'compat_marketplace.add': {
            const source = requiredString(params, 'source')
            const name = optionalStringParam(params, 'name')
            const ref = optionalStringParam(params, 'ref')
            const result = await runExclusive(() => marketplaces.add({ source, name, ref }))
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_marketplace.list': {
            const list = await runExclusive(() => marketplaces.list())
            return {
              kind: 'value',
              value: { marketplaces: list } as unknown as BridgeJsonValue,
            }
          }
          case 'compat_marketplace.upgrade': {
            const name = optionalStringParam(params, 'name')
            const upgraded = await runExclusive(() => marketplaces.upgrade({ name }))
            return {
              kind: 'value',
              value: { upgraded } as unknown as BridgeJsonValue,
            }
          }
          case 'compat_marketplace.remove': {
            const name = requiredString(params, 'name')
            const result = await runExclusive(() => marketplaces.remove(name))
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          case 'compat_marketplace.items': {
            const marketplace = optionalStringParam(params, 'marketplace')
            const query = optionalStringParam(params, 'query')
            const category = optionalStringParam(params, 'category')
            const items = await runExclusive(() =>
              marketplaces.items({ marketplace, query, category }),
            )
            return {
              kind: 'value',
              value: { items } as unknown as BridgeJsonValue,
            }
          }
          case 'compat_marketplace.page': {
            const request = {
              marketplace: requiredString(params, 'marketplace'),
              query: optionalStringParam(params, 'query'),
              category: optionalStringParam(params, 'category'),
              limit: params.limit,
              after: params.after,
              revision: params.revision,
            }
            const page = await runExclusive(() => marketplaces.page(request))
            return { kind: 'value', value: page }
          }
          case 'compat_marketplace.info': {
            const target = requiredString(params, 'target')
            const item = await runExclusive(() => marketplaces.info(target))
            return { kind: 'value', value: item as unknown as BridgeJsonValue }
          }
          case 'compat_marketplace.install': {
            const target = requiredString(params, 'target')
            const overwrite = optionalBooleanParam(params, 'overwrite') ?? false
            const enable = optionalBooleanParam(params, 'enable') ?? true
            const selectedSkills = optionalStringArrayParam(params, 'skills')
            const result = await runExclusive(async () => {
              const installed = await marketplaces.install({ target, overwrite })
              await setInstalledDisabled(installed.name, !enable)
              await syncAll()
              const skillSelection =
                enable && selectedSkills && selectedSkills.length > 0
                  ? await applySelectiveSkills(installed.name, selectedSkills)
                  : undefined
              return {
                plugin: statuses.get(installed.name),
                skillSelection,
              }
            })
            return { kind: 'value', value: result as unknown as BridgeJsonValue }
          }
          default:
            return { code: 'unknown_method', message: `unknown method ${call.method}` }
        }
      } catch (error) {
        return formatError(error)
      }
    })
  },
})
