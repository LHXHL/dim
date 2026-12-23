import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { isRecord, parseCliVersion } from './protocol.mts'
import {
  ExternalAgentDriverError,
  type AcpInitializeResponse,
  type GeminiApprovalMode,
  type PermissionPreset,
} from './types.mts'

const DEFAULT_REQUEST_TIMEOUT_MS = 30_000
const DEFAULT_VERSION_TIMEOUT_MS = 8_000
const DEFAULT_CLOSE_GRACE_MS = 3_000
const MAX_STDERR_BYTES = 8 * 1024
const DISABLED_SENTINEL = '__dim_disabled__'

export function resolveGeminiCommand(override?: string): string {
  const explicit = override?.trim()
  if (explicit) {
    return explicit
  }
  const fromEnv = process.env.DIM_GEMINI_BIN?.trim()
  if (fromEnv) {
    return fromEnv
  }
  return 'gemini'
}

export function resolveSystemPoliciesDir(
  platform: NodeJS.Platform = process.platform,
  override?: string,
): string {
  const explicit = override?.trim()
  if (explicit) {
    return explicit
  }
  if (platform === 'darwin') {
    return '/Library/Application Support/GeminiCli/policies'
  }
  if (platform === 'win32') {
    return 'C:\\ProgramData\\gemini-cli\\policies'
  }
  return '/etc/gemini-cli/policies'
}

export type SystemPolicyInspection =
  | { status: 'absent'; dir: string }
  | { status: 'present'; dir: string; tomlFiles: string[] }
  | { status: 'unreadable'; dir: string; detail: string }

export async function inspectSystemPoliciesDir(
  dir = resolveSystemPoliciesDir(),
): Promise<SystemPolicyInspection> {
  let entries: string[]
  try {
    entries = await fs.readdir(dir)
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code
    if (code === 'ENOENT') {
      return { status: 'absent', dir }
    }
    const detail = error instanceof Error ? error.message : String(error)
    return { status: 'unreadable', dir, detail }
  }
  const tomlFiles = entries.filter(name => name.toLowerCase().endsWith('.toml')).sort()
  if (tomlFiles.length > 0) {
    return { status: 'present', dir, tomlFiles }
  }
  return { status: 'absent', dir }
}

export async function assertBoundedPolicyEnforceable(
  preset: PermissionPreset,
  systemPoliciesDir?: string,
): Promise<void> {
  const inspection = await inspectSystemPoliciesDir(
    resolveSystemPoliciesDir(process.platform, systemPoliciesDir),
  )
  if (inspection.status === 'present') {
    throw new ExternalAgentDriverError(
      'unsupported',
      `Gemini CLI host system policies in \`${inspection.dir}\` (${inspection.tomlFiles.join(', ')}) take admin-tier precedence and cause Gemini CLI to ignore Dim's supplemental --admin-policy; refusing restricted permission preset \`${preset}\``,
    )
  }
  if (inspection.status === 'unreadable') {
    throw new ExternalAgentDriverError(
      'unsupported',
      `Could not inspect Gemini CLI host system policies directory \`${inspection.dir}\` (${inspection.detail}); refusing restricted permission preset \`${preset}\` because Dim cannot verify effective policy enforcement`,
    )
  }
}

export type CliVersionCheck =
  | { installed: true; version?: string }
  | { installed: false; detail: string }
  | { installed: true; misconfigured: string }

export async function readCliVersion(
  command: string,
  env?: NodeJS.ProcessEnv,
  timeoutMs = DEFAULT_VERSION_TIMEOUT_MS,
): Promise<CliVersionCheck> {
  return await new Promise<CliVersionCheck>(resolve => {
    let stdout = ''
    let stderr = ''
    let settled = false
    const child = spawn(command, ['--version'], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        ...(env ?? process.env),
        GEMINI_CLI_NO_RELAUNCH: '1',
      },
    })

    const finish = (result: CliVersionCheck) => {
      if (settled) {
        return
      }
      settled = true
      clearTimeout(timer)
      resolve(result)
    }

    const timer = setTimeout(() => {
      try {
        child.kill('SIGKILL')
      } catch {
      }
      finish({
        installed: true,
        misconfigured: `\`${command} --version\` timed out after ${timeoutMs}ms`,
      })
    }, timeoutMs)
    timer.unref()

    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', chunk => {
      stdout += chunk
    })
    child.stderr.on('data', chunk => {
      stderr += chunk
    })
    child.on('error', error => {
      const code = (error as NodeJS.ErrnoException).code
      if (code === 'ENOENT') {
        finish({
          installed: false,
          detail: `Gemini CLI (\`${command}\`) was not found on PATH`,
        })
        return
      }
      finish({
        installed: true,
        misconfigured: `Failed to execute \`${command} --version\`: ${error.message}`,
      })
    })
    child.on('close', exitCode => {
      if (exitCode !== 0) {
        const detail = stderr.trim() || stdout.trim() || `exited with status ${exitCode}`
        finish({
          installed: true,
          misconfigured: `\`${command} --version\` failed: ${detail}`,
        })
        return
      }
      finish({
        installed: true,
        version: parseCliVersion(stdout),
      })
    })
  })
}

export class JsonRpcRemoteError extends Error {
  readonly rpcCode: number
  readonly data?: unknown

  constructor(rpcCode: number, message: string, data?: unknown) {
    super(message)
    this.name = 'JsonRpcRemoteError'
    this.rpcCode = rpcCode
    this.data = data
  }
}

interface PendingRpcRequest {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
  timer?: NodeJS.Timeout
}

export interface ProcessExitInfo {
  code: number | null
  signal: NodeJS.Signals | null
  stderr: string
}

export type NotificationHandler = (method: string, params: unknown) => void
export type ServerRequestHandler = (
  id: string | number,
  method: string,
  params: unknown,
) => void | Promise<void>
export type ExitHandler = (info: ProcessExitInfo) => void

export interface GeminiStartOptions {
  command?: string
  env?: NodeJS.ProcessEnv
  cwd?: string
  approvalMode?: GeminiApprovalMode
  policyToml?: string
  model?: string
  authOverride?: string
  requestTimeoutMs?: number
}

export interface GeminiArgsOptions {
  approvalMode?: GeminiApprovalMode
  userPolicyDir?: string
  adminPolicyDir?: string
  model?: string
}

export function buildGeminiArgs(options: GeminiArgsOptions): string[] {
  const args = [
    '--acp',
    '--approval-mode',
    options.approvalMode ?? 'default',
    '--allowed-mcp-server-names',
    DISABLED_SENTINEL,
    '--extensions',
    DISABLED_SENTINEL,
  ]
  if (options.userPolicyDir) {
    args.push('--policy', options.userPolicyDir)
  }
  if (options.adminPolicyDir) {
    args.push('--admin-policy', options.adminPolicyDir)
  }
  if (options.model) {
    args.push('--model', options.model)
  }
  return args
}

interface PreparedPolicyDirs {
  rootDir: string
  userPolicyDir: string
  adminPolicyDir: string
}

async function createPolicyDirs(policyToml: string): Promise<PreparedPolicyDirs> {
  const rootDir = await fs.mkdtemp(path.join(os.tmpdir(), 'dim-gemini-policy-'))
  await fs.chmod(rootDir, 0o700).catch(() => {})
  const userPolicyDir = path.join(rootDir, 'user')
  const adminPolicyDir = path.join(rootDir, 'admin')
  await fs.mkdir(userPolicyDir, { recursive: true, mode: 0o700 })
  await fs.mkdir(adminPolicyDir, { recursive: true, mode: 0o700 })
  await fs.writeFile(path.join(userPolicyDir, 'dim-policy.toml'), policyToml, {
    encoding: 'utf8',
    mode: 0o600,
  })
  await fs.writeFile(path.join(adminPolicyDir, 'dim-policy.toml'), policyToml, {
    encoding: 'utf8',
    mode: 0o600,
  })
  return { rootDir, userPolicyDir, adminPolicyDir }
}

export class GeminiAcpClient {
  readonly command: string
  readonly initInfo: AcpInitializeResponse
  private readonly child: ChildProcessWithoutNullStreams
  private readonly policyRootDir: string | null
  private readonly pending = new Map<number, PendingRpcRequest>()
  private readonly notificationHandlers = new Set<NotificationHandler>()
  private readonly serverRequestHandlers = new Set<ServerRequestHandler>()
  private readonly exitHandlers = new Set<ExitHandler>()
  private nextRequestId = 1
  private stdoutBuffer = ''
  private stderrTail = ''
  private closed = false
  private exited = false
  private stdinBroken = false
  private policyCleanupPromise: Promise<void> | null = null
  private readonly exitPromise: Promise<ProcessExitInfo>

  private constructor(
    command: string,
    child: ChildProcessWithoutNullStreams,
    policyRootDir: string | null,
  ) {
    this.command = command
    this.child = child
    this.policyRootDir = policyRootDir
    this.initInfo = {}

    this.exitPromise = new Promise<ProcessExitInfo>(resolve => {
      let resolved = false
      const settleExit = (info: ProcessExitInfo) => {
        if (resolved) {
          return
        }
        resolved = true
        this.exited = true
        this.rejectAllPending(
          new ExternalAgentDriverError('process_failed', this.formatExitMessage(info)),
        )
        for (const handler of [...this.exitHandlers]) {
          handler(info)
        }
        void this.cleanupPolicyDir()
        resolve(info)
      }

      child.on('error', error => {
        const errCode = (error as NodeJS.ErrnoException).code
        const mapped =
          errCode === 'ENOENT'
            ? new ExternalAgentDriverError(
                'not_installed',
                `Gemini CLI (\`${command}\`) was not found on PATH`,
              )
            : new ExternalAgentDriverError(
                'process_failed',
                `Failed to spawn Gemini CLI: ${error.message}`,
              )
        this.exited = true
        this.rejectAllPending(mapped)
        settleExit({ code: null, signal: null, stderr: error.message })
      })

      child.on('close', (code, signal) => {
        settleExit({ code, signal, stderr: this.stderrTail.trim() })
      })
    })

    child.stdin.on('error', error => {
      this.stdinBroken = true
      this.rejectAllPending(
        new ExternalAgentDriverError(
          'process_failed',
          `Gemini CLI stdin error: ${error.message}`,
        ),
      )
    })

    child.stderr.setEncoding('utf8')
    child.stderr.on('data', chunk => {
      this.stderrTail += chunk
      if (this.stderrTail.length > MAX_STDERR_BYTES) {
        this.stderrTail = this.stderrTail.slice(this.stderrTail.length - MAX_STDERR_BYTES)
      }
    })

    child.stdout.setEncoding('utf8')
    child.stdout.on('data', chunk => {
      this.stdoutBuffer += chunk
      let newlineIndex = this.stdoutBuffer.indexOf('\n')
      while (newlineIndex >= 0) {
        const line = this.stdoutBuffer.slice(0, newlineIndex).trim()
        this.stdoutBuffer = this.stdoutBuffer.slice(newlineIndex + 1)
        if (line.length > 0) {
          this.handleLine(line)
        }
        newlineIndex = this.stdoutBuffer.indexOf('\n')
      }
    })
  }

  static async start(options?: GeminiStartOptions): Promise<GeminiAcpClient> {
    const opts = options ?? {}
    const command = resolveGeminiCommand(opts.command)
    let policyDirs: PreparedPolicyDirs | null = null
    if (opts.policyToml !== undefined) {
      policyDirs = await createPolicyDirs(opts.policyToml)
    }

    const args = buildGeminiArgs({
      approvalMode: opts.approvalMode,
      userPolicyDir: policyDirs?.userPolicyDir,
      adminPolicyDir: policyDirs?.adminPolicyDir,
      model: opts.model,
    })

    const env: NodeJS.ProcessEnv = {
      ...(opts.env ?? process.env),
      GEMINI_CLI_NO_RELAUNCH: '1',
    }
    if (opts.authOverride) {
      env.GEMINI_CLI_AUTH_OVERRIDE = opts.authOverride
    }

    let child: ChildProcessWithoutNullStreams
    try {
      child = spawn(command, args, {
        stdio: ['pipe', 'pipe', 'pipe'],
        env,
        ...(opts.cwd ? { cwd: opts.cwd } : {}),
      })
    } catch (error) {
      if (policyDirs) {
        await fs.rm(policyDirs.rootDir, { recursive: true, force: true }).catch(() => {})
      }
      throw error
    }

    const client = new GeminiAcpClient(command, child, policyDirs?.rootDir ?? null)
    try {
      const response = await client.request<AcpInitializeResponse>(
        'initialize',
        {
          protocolVersion: 1,
          clientCapabilities: {},
          clientInfo: {
            name: 'dim',
            version: '0.1.0',
          },
        },
        opts.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS,
      )
      if (isRecord(response)) {
        Object.assign(client.initInfo, response)
      }
      return client
    } catch (error) {
      await client.close()
      throw error
    }
  }

  isAlive(): boolean {
    return !this.closed && !this.exited && !this.stdinBroken
  }

  onNotification(handler: NotificationHandler): () => void {
    this.notificationHandlers.add(handler)
    return () => {
      this.notificationHandlers.delete(handler)
    }
  }

  onServerRequest(handler: ServerRequestHandler): () => void {
    this.serverRequestHandlers.add(handler)
    return () => {
      this.serverRequestHandlers.delete(handler)
    }
  }

  onExit(handler: ExitHandler): () => void {
    this.exitHandlers.add(handler)
    return () => {
      this.exitHandlers.delete(handler)
    }
  }

  request<T>(
    method: string,
    params?: unknown,
    timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  ): Promise<T> {
    if (!this.isAlive()) {
      return Promise.reject(
        new ExternalAgentDriverError('process_failed', 'Gemini CLI process is not running'),
      )
    }
    const id = this.nextRequestId++
    return new Promise<T>((resolve, reject) => {
      const entry: PendingRpcRequest = {
        resolve: value => resolve(value as T),
        reject,
      }
      if (timeoutMs > 0) {
        entry.timer = setTimeout(() => {
          if (this.pending.delete(id)) {
            reject(
              new ExternalAgentDriverError(
                'process_failed',
                `Gemini CLI request \`${method}\` timed out after ${timeoutMs}ms`,
              ),
            )
          }
        }, timeoutMs)
        entry.timer.unref()
      }
      this.pending.set(id, entry)
      const payload =
        params === undefined
          ? { jsonrpc: '2.0', id, method }
          : { jsonrpc: '2.0', id, method, params }
      this.writeLine(payload, error => {
        if (error && this.pending.delete(id)) {
          if (entry.timer) {
            clearTimeout(entry.timer)
          }
          reject(
            new ExternalAgentDriverError(
              'process_failed',
              `Failed to send \`${method}\` to Gemini CLI: ${error.message}`,
            ),
          )
        }
      })
    })
  }

  notify(method: string, params?: unknown): void {
    if (!this.isAlive()) {
      return
    }
    const payload =
      params === undefined
        ? { jsonrpc: '2.0', method }
        : { jsonrpc: '2.0', method, params }
    this.writeLine(payload)
  }

  respond(id: string | number, result: unknown): void {
    if (!this.isAlive()) {
      return
    }
    this.writeLine({ jsonrpc: '2.0', id, result })
  }

  respondError(id: string | number, code: number, message: string): void {
    if (!this.isAlive()) {
      return
    }
    this.writeLine({ jsonrpc: '2.0', id, error: { code, message } })
  }

  async close(graceTimeoutMs = DEFAULT_CLOSE_GRACE_MS): Promise<void> {
    this.closed = true
    if (!this.exited) {
      if (!this.child.stdin.destroyed && !this.child.stdin.writableEnded) {
        try {
          this.child.stdin.end()
        } catch {
        }
      }
      try {
        this.child.kill('SIGTERM')
      } catch {
      }
      let timer: NodeJS.Timeout | undefined
      const timedOut = await Promise.race([
        this.exitPromise.then(() => false),
        new Promise<boolean>(resolve => {
          timer = setTimeout(() => resolve(true), graceTimeoutMs)
          timer.unref()
        }),
      ])
      if (timer) {
        clearTimeout(timer)
      }
      if (timedOut && !this.exited) {
        try {
          this.child.kill('SIGKILL')
        } catch {
        }
        let killTimer: NodeJS.Timeout | undefined
        await Promise.race([
          this.exitPromise,
          new Promise<void>(resolve => {
            killTimer = setTimeout(() => resolve(), 1_000)
            killTimer.unref()
          }),
        ])
        if (killTimer) {
          clearTimeout(killTimer)
        }
      }
    }
    await this.cleanupPolicyDir()
  }

  private cleanupPolicyDir(): Promise<void> {
    if (!this.policyRootDir) {
      return Promise.resolve()
    }
    if (!this.policyCleanupPromise) {
      const rootDir = this.policyRootDir
      this.policyCleanupPromise = fs
        .rm(rootDir, { recursive: true, force: true })
        .catch(() => {})
    }
    return this.policyCleanupPromise
  }

  private writeLine(payload: unknown, onComplete?: (error?: Error) => void): void {
    if (this.stdinBroken || this.child.stdin.destroyed || this.child.stdin.writableEnded) {
      onComplete?.(new Error('Gemini CLI stdin is closed'))
      return
    }
    try {
      const serialized = `${JSON.stringify(payload)}\n`
      this.child.stdin.write(serialized, error => {
        if (error) {
          this.stdinBroken = true
          onComplete?.(error)
          return
        }
        onComplete?.()
      })
    } catch (error) {
      this.stdinBroken = true
      onComplete?.(error instanceof Error ? error : new Error(String(error)))
    }
  }

  private handleLine(line: string): void {
    let parsed: unknown
    try {
      parsed = JSON.parse(line)
    } catch {
      return
    }
    if (!isRecord(parsed)) {
      return
    }

    const hasId = typeof parsed.id === 'number' || typeof parsed.id === 'string'
    const hasMethod = typeof parsed.method === 'string'

    if (hasId && !hasMethod) {
      const numericId = typeof parsed.id === 'number' ? parsed.id : Number(parsed.id)
      const pending = this.pending.get(numericId)
      if (!pending) {
        return
      }
      this.pending.delete(numericId)
      if (pending.timer) {
        clearTimeout(pending.timer)
      }
      if (isRecord(parsed.error)) {
        const rpcCode = typeof parsed.error.code === 'number' ? parsed.error.code : -32000
        const message =
          typeof parsed.error.message === 'string' && parsed.error.message.length > 0
            ? parsed.error.message
            : 'Gemini CLI RPC request failed'
        pending.reject(new JsonRpcRemoteError(rpcCode, message, parsed.error.data))
      } else {
        pending.resolve(parsed.result)
      }
      return
    }

    if (hasMethod && hasId) {
      const requestId = parsed.id as string | number
      const method = parsed.method as string
      if (this.serverRequestHandlers.size === 0) {
        this.respondError(requestId, -32601, `No handler for server request \`${method}\``)
        return
      }
      for (const handler of [...this.serverRequestHandlers]) {
        Promise.resolve(handler(requestId, method, parsed.params)).catch(error => {
          const message = error instanceof Error ? error.message : String(error)
          this.respondError(requestId, -32000, message)
        })
      }
      return
    }

    if (hasMethod) {
      const method = parsed.method as string
      for (const handler of [...this.notificationHandlers]) {
        handler(method, parsed.params)
      }
    }
  }

  private rejectAllPending(error: Error): void {
    for (const [id, entry] of this.pending.entries()) {
      this.pending.delete(id)
      if (entry.timer) {
        clearTimeout(entry.timer)
      }
      entry.reject(error)
    }
  }

  private formatExitMessage(info: ProcessExitInfo): string {
    const status =
      info.signal !== null
        ? `signal ${info.signal}`
        : info.code !== null
          ? `exit code ${info.code}`
          : 'unexpected termination'
    return info.stderr
      ? `Gemini CLI exited (${status}): ${info.stderr}`
      : `Gemini CLI exited (${status})`
  }
}
