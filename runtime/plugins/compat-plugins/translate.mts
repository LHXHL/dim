import fs from 'node:fs/promises'
import path from 'node:path'
import { isPathInside, isRecord, statKind } from './fs-utils.mts'

const MIN_MCP_TIMEOUT_MS = 1_000
const MAX_MCP_TIMEOUT_MS = 86_400_000

const MCP_ALLOWED_OAUTH_KEYS = new Set([
  'clientId',
  'callbackPort',
  'authServerMetadataUrl',
  'scopes',
])

export interface TranslationResult<T> {
  document: T | null
  warnings: string[]
}

const HOOK_ROOT_VAR_RE =
  /\$\{(?:CLAUDE_PLUGIN_ROOT|CODEX_PLUGIN_ROOT|PLUGIN_ROOT)\}|\$env:(?:CLAUDE_PLUGIN_ROOT|CODEX_PLUGIN_ROOT|PLUGIN_ROOT)|%(?:CLAUDE_PLUGIN_ROOT|CODEX_PLUGIN_ROOT|PLUGIN_ROOT)%|\$(?:CLAUDE_PLUGIN_ROOT|CODEX_PLUGIN_ROOT|PLUGIN_ROOT)(?![A-Za-z0-9_])/g

const HOOK_DATA_VAR_RE =
  /\$\{CLAUDE_PLUGIN_DATA\}|\$env:CLAUDE_PLUGIN_DATA|%CLAUDE_PLUGIN_DATA%|\$CLAUDE_PLUGIN_DATA(?![A-Za-z0-9_])/g

function posixShellQuote(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`
}

function substitutePluginVars(text: string, bundleRoot: string, dataDir?: string): string {
  let out = text
    .replaceAll('${CLAUDE_PLUGIN_ROOT}', bundleRoot)
    .replaceAll('${CODEX_PLUGIN_ROOT}', bundleRoot)
    .replaceAll('${PLUGIN_ROOT}', bundleRoot)
  if (dataDir) {
    out = out.replaceAll('${CLAUDE_PLUGIN_DATA}', dataDir)
  }
  return out
}

function substituteWindowsHookCommand(text: string, bundleRoot: string, dataDir?: string): string {
  let out = text.replace(HOOK_ROOT_VAR_RE, () => bundleRoot)
  if (dataDir) {
    out = out.replace(HOOK_DATA_VAR_RE, () => dataDir)
  }
  return out
}

function wrapPosixPluginEnv(command: string, bundleRoot: string, dataDir?: string): string {
  const quotedRoot = posixShellQuote(bundleRoot)
  const assignments = [
    `CLAUDE_PLUGIN_ROOT=${quotedRoot}`,
    `CODEX_PLUGIN_ROOT=${quotedRoot}`,
    `PLUGIN_ROOT=${quotedRoot}`,
  ]
  if (dataDir) {
    assignments.push(`CLAUDE_PLUGIN_DATA=${posixShellQuote(dataDir)}`)
  }
  return `export ${assignments.join(' ')}; ${command}`
}

function isAbsoluteHttpUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw)
    return parsed.protocol === 'http:' || parsed.protocol === 'https:'
  } catch {
    return false
  }
}

function stringMap(
  value: unknown,
  label: string,
  substitute?: (text: string) => string,
): { map?: Record<string, string>; error?: string } {
  if (value === undefined || value === null) return {}
  if (!isRecord(value)) return { error: `${label} must be an object of strings` }
  const out: Record<string, string> = {}
  for (const [k, v] of Object.entries(value)) {
    if (typeof v !== 'string') return { error: `${label}.${k} must be a string` }
    out[k] = substitute ? substitute(v) : v
  }
  return { map: out }
}

function normalizeTimeoutMs(raw: unknown): { value?: number; error?: string } {
  if (raw === undefined || raw === null) return {}
  if (typeof raw !== 'number' || !Number.isFinite(raw)) {
    return { error: 'timeout must be a finite number' }
  }
  const ms = Math.round(raw)
  if (ms < MIN_MCP_TIMEOUT_MS || ms > MAX_MCP_TIMEOUT_MS) {
    return { error: `timeout must be between ${MIN_MCP_TIMEOUT_MS} and ${MAX_MCP_TIMEOUT_MS} ms` }
  }
  return { value: ms }
}

export async function translateMcpConfig(
  mcpPath: string,
  bundleRealRoot: string,
  pluginDataDir?: string,
): Promise<TranslationResult<{ mcpServers: Record<string, Record<string, unknown>> }>> {
  const warnings: string[] = []
  let raw: unknown
  try {
    raw = JSON.parse(await fs.readFile(mcpPath, 'utf8'))
  } catch (error) {
    warnings.push(
      `invalid MCP config ${mcpPath}: ${error instanceof Error ? error.message : String(error)}`,
    )
    return { document: null, warnings }
  }
  if (!isRecord(raw)) {
    warnings.push(`invalid MCP config ${mcpPath}: root must be a JSON object`)
    return { document: null, warnings }
  }
  let serversRaw: Record<string, unknown> | null = null
  if ('mcpServers' in raw) {
    serversRaw = isRecord(raw.mcpServers) ? raw.mcpServers : null
  } else if (Object.keys(raw).length > 0 && Object.values(raw).every(isRecord)) {
    serversRaw = raw
  }
  if (!serversRaw) {
    warnings.push(`invalid MCP config ${mcpPath}: missing mcpServers object`)
    return { document: null, warnings }
  }

  return await translateMcpServers(serversRaw, bundleRealRoot, pluginDataDir)
}

export async function translateMcpServers(
  serversRaw: Record<string, unknown>,
  bundleRealRoot: string,
  pluginDataDir?: string,
): Promise<TranslationResult<{ mcpServers: Record<string, Record<string, unknown>> }>> {
  const warnings: string[] = []
  const validServers: Record<string, Record<string, unknown>> = {}

  for (const [id, entry] of Object.entries(serversRaw)) {
    if (id.trim().length === 0) {
      warnings.push('skipped MCP server with empty id')
      continue
    }
    if (!isRecord(entry)) {
      warnings.push(`MCP server ${id}: expected JSON object`)
      continue
    }
    if ('$generation' in entry) {
      warnings.push(`MCP server ${id}: reserved field $generation is not allowed`)
      continue
    }

    if (entry.oauth_resource !== undefined && entry.oauth_resource !== null) {
      if (typeof entry.oauth_resource !== 'string' || !isAbsoluteHttpUrl(entry.oauth_resource)) {
        warnings.push(`MCP server ${id}: oauth_resource must be an absolute http(s) URL`)
        continue
      }
    }

    const hasHeaders = entry.headers !== undefined && entry.headers !== null
    const hasHttpHeaders = entry.http_headers !== undefined && entry.http_headers !== null
    if (hasHeaders && hasHttpHeaders) {
      warnings.push(`MCP server ${id}: cannot specify both headers and http_headers`)
      continue
    }

    const rawType = entry.type
    let kind: 'stdio' | 'http' | 'sse'
    if (typeof rawType === 'string') {
      if (rawType === 'stdio') {
        kind = 'stdio'
      } else if (rawType === 'http' || rawType === 'streamable-http') {
        kind = 'http'
      } else if (rawType === 'sse') {
        kind = 'sse'
      } else {
        warnings.push(`MCP server ${id}: unsupported transport type ${JSON.stringify(rawType)}`)
        continue
      }
    } else if (rawType === undefined || rawType === null) {
      if (typeof entry.command === 'string' && entry.command.trim().length > 0) {
        kind = 'stdio'
      } else if (typeof entry.url === 'string' && entry.url.trim().length > 0) {
        kind = 'http'
      } else {
        warnings.push(`MCP server ${id}: missing type, command, or url`)
        continue
      }
    } else {
      warnings.push(`MCP server ${id}: type must be a string`)
      continue
    }

    const out: Record<string, unknown> = { type: kind }

    if (entry.enabled !== undefined && entry.enabled !== null) {
      if (typeof entry.enabled !== 'boolean') {
        warnings.push(`MCP server ${id}: enabled must be a boolean`)
        continue
      }
      out.enabled = entry.enabled
    }

    const timeout = normalizeTimeoutMs(entry.timeout ?? entry.timeoutMs)
    if (timeout.error) {
      warnings.push(`MCP server ${id}: ${timeout.error}`)
      continue
    }
    if (timeout.value !== undefined) {
      out.timeout = timeout.value
    }

    if (kind === 'stdio') {
      if (typeof entry.command !== 'string' || entry.command.trim().length === 0) {
        warnings.push(`MCP server ${id}: stdio server requires a non-empty command`)
        continue
      }
      out.command = substitutePluginVars(entry.command, bundleRealRoot, pluginDataDir)

      if (entry.args !== undefined && entry.args !== null) {
        if (!Array.isArray(entry.args) || !entry.args.every(a => typeof a === 'string')) {
          warnings.push(`MCP server ${id}: args must be an array of strings`)
          continue
        }
        out.args = entry.args.map(a => substitutePluginVars(a, bundleRealRoot, pluginDataDir))
      }

      const env = stringMap(entry.env, 'env', text =>
        substitutePluginVars(text, bundleRealRoot, pluginDataDir),
      )
      if (env.error) {
        warnings.push(`MCP server ${id}: ${env.error}`)
        continue
      }
      if (env.map && Object.keys(env.map).length > 0) {
        out.env = env.map
      }

      if (entry.cwd !== undefined && entry.cwd !== null) {
        if (typeof entry.cwd !== 'string' || entry.cwd.trim().length === 0) {
          warnings.push(`MCP server ${id}: cwd must be a non-empty string`)
          continue
        }
        const substituted = substitutePluginVars(entry.cwd.trim(), bundleRealRoot)
        const candidate = path.isAbsolute(substituted)
          ? path.resolve(substituted)
          : path.resolve(bundleRealRoot, substituted)
        if ((await statKind(candidate)) !== 'dir') {
          warnings.push(`MCP server ${id}: cwd directory does not exist: ${entry.cwd}`)
          continue
        }
        const realCwd = await fs.realpath(candidate)
        if (!isPathInside(bundleRealRoot, realCwd)) {
          warnings.push(`MCP server ${id}: cwd escapes plugin directory: ${entry.cwd}`)
          continue
        }
        const relativeCwd = path.relative(bundleRealRoot, realCwd)
        if (relativeCwd.length > 0) {
          out.cwd = relativeCwd.split(path.sep).join('/')
        }
      }
    } else {
      if (typeof entry.url !== 'string' || entry.url.trim().length === 0) {
        warnings.push(`MCP server ${id}: remote server requires a non-empty url`)
        continue
      }
      out.url = entry.url.trim()
      const headers = stringMap(hasHttpHeaders ? entry.http_headers : entry.headers, 'headers')
      if (headers.error) {
        warnings.push(`MCP server ${id}: ${headers.error}`)
        continue
      }
      if (headers.map && Object.keys(headers.map).length > 0) {
        out.headers = headers.map
      }
      if (entry.auth !== undefined && entry.auth !== null) {
        out.auth = entry.auth
      }
      if (entry.oauth !== undefined && entry.oauth !== null) {
        if (!isRecord(entry.oauth)) {
          warnings.push(`MCP server ${id}: oauth must be an object`)
          continue
        }
        const oauth: Record<string, unknown> = {}
        for (const [k, v] of Object.entries(entry.oauth)) {
          if (MCP_ALLOWED_OAUTH_KEYS.has(k)) {
            oauth[k] = v
          }
        }
        if (Object.keys(oauth).length > 0) {
          out.oauth = oauth
        }
      }
    }

    validServers[id] = out
  }

  if (Object.keys(validServers).length === 0) {
    return { document: null, warnings }
  }
  return { document: { mcpServers: validServers }, warnings }
}

export async function translateHooksConfig(
  hooksPath: string,
  bundleRealRoot: string,
  options?: { platform?: NodeJS.Platform; dataDir?: string },
): Promise<TranslationResult<{ hooks: Record<string, Array<Record<string, unknown>>> }>> {
  const platform = options?.platform ?? process.platform
  const dataDir = options?.dataDir
  const warnings: string[] = []
  let raw: unknown
  try {
    raw = JSON.parse(await fs.readFile(hooksPath, 'utf8'))
  } catch (error) {
    warnings.push(
      `invalid hooks config ${hooksPath}: ${error instanceof Error ? error.message : String(error)}`,
    )
    return { document: null, warnings }
  }
  if (!isRecord(raw) || !isRecord(raw.hooks)) {
    warnings.push(`invalid hooks config ${hooksPath}: expected { hooks: { ... } }`)
    return { document: null, warnings }
  }

  const outHooks: Record<string, Array<Record<string, unknown>>> = {}

  for (const [eventName, rawGroups] of Object.entries(raw.hooks)) {
    if (!Array.isArray(rawGroups)) {
      warnings.push(`hooks.${eventName}: expected an array of hook groups`)
      continue
    }
    const validGroups: Array<Record<string, unknown>> = []
    for (let gi = 0; gi < rawGroups.length; gi += 1) {
      const group = rawGroups[gi]
      if (!isRecord(group)) {
        warnings.push(`hooks.${eventName}[${gi}]: expected an object`)
        continue
      }
      if (!Array.isArray(group.hooks)) {
        warnings.push(`hooks.${eventName}[${gi}]: missing hooks array`)
        continue
      }
      const validHandlers: Array<Record<string, unknown>> = []
      for (let hi = 0; hi < group.hooks.length; hi += 1) {
        const handler = group.hooks[hi]
        if (!isRecord(handler)) {
          warnings.push(`hooks.${eventName}[${gi}].hooks[${hi}]: expected an object`)
          continue
        }
        const kind =
          typeof handler.type === 'string'
            ? handler.type
            : typeof handler.command === 'string'
              ? 'command'
              : undefined
        if (!kind) {
          warnings.push(`hooks.${eventName}[${gi}].hooks[${hi}]: missing type or command`)
          continue
        }
        const translated: Record<string, unknown> = { type: kind }
        if (typeof handler.command === 'string') {
          translated.command =
            platform === 'win32'
              ? substituteWindowsHookCommand(handler.command, bundleRealRoot, dataDir)
              : wrapPosixPluginEnv(handler.command, bundleRealRoot, dataDir)
        }
        if (typeof handler.commandWindows === 'string') {
          translated.commandWindows = substituteWindowsHookCommand(
            handler.commandWindows,
            bundleRealRoot,
            dataDir,
          )
        }
        if (handler.timeout !== undefined && handler.timeout !== null) {
          if (typeof handler.timeout !== 'number' || !Number.isFinite(handler.timeout) || handler.timeout <= 0) {
            warnings.push(`hooks.${eventName}[${gi}].hooks[${hi}]: timeout must be a positive number`)
            continue
          }
          translated.timeout = Math.max(1, Math.ceil(handler.timeout))
        }
        if (handler.onFailure === 'continue' || handler.onFailure === 'block') {
          translated.onFailure = handler.onFailure
        }
        if (typeof handler.async === 'boolean') {
          translated.async = handler.async
        }
        if (handler.args !== undefined) {
          translated.args = handler.args
        }
        if (handler.if !== undefined) {
          translated.if = handler.if
        }
        validHandlers.push(translated)
      }
      if (validHandlers.length === 0) continue
      const outGroup: Record<string, unknown> = { hooks: validHandlers }
      if (typeof group.matcher === 'string' && group.matcher.trim().length > 0) {
        outGroup.matcher = group.matcher
      }
      validGroups.push(outGroup)
    }
    if (validGroups.length > 0) {
      outHooks[eventName] = validGroups
    }
  }

  if (Object.keys(outHooks).length === 0) {
    return { document: null, warnings }
  }
  return { document: { hooks: outHooks }, warnings }
}
