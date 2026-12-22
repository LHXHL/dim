import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { CLIENT_INFO, isRecord, parseCliVersion } from './protocol.mts'
import { ExternalAgentDriverError } from './types.mts'

const DEFAULT_REQUEST_TIMEOUT_MS = 30_000
const DEFAULT_VERSION_TIMEOUT_MS = 5_000
const DEFAULT_CLOSE_GRACE_MS = 3_000
const MAX_STDERR_BYTES = 8 * 1024

export function resolveCodexCommand(override?: string): string {
  const explicit = override?.trim()
  if (explicit) {
    return explicit
  }
  const fromEnv = process.env.DIM_CODEX_BIN?.trim()
  if (fromEnv) {
    return fromEnv
  }
  return 'codex'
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
      env: env ?? process.env,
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
          detail: `Codex CLI (\`${command}\`) was not found on PATH`,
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

interface PendingRpc {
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

export class CodexAppServerClient {
  readonly command: string
  private readonly child: ChildProcessWithoutNullStreams
  private readonly pending = new Map<number, PendingRpc>()
  private readonly notificationHandlers = new Set<NotificationHandler>()
  private readonly serverRequestHandlers = new Set<ServerRequestHandler>()
  private readonly exitHandlers = new Set<ExitHandler>()
  private nextId = 1
  private stdoutBuffer = ''
  private stderrTail = ''
  private closed = false
  private exited = false
  private readonly exitPromise: Promise<ProcessExitInfo>

  private constructor(command: string, child: ChildProcessWithoutNullStreams) {
    this.command = command
    this.child = child

    this.exitPromise = new Promise<ProcessExitInfo>(resolve => {
      let resolved = false
      const settleExit = (info: ProcessExitInfo) => {
        if (resolved) {
          return
        }
        resolved = true
        this.exited = true
        this.rejectAllPending(
          new ExternalAgentDriverError(
            'process_failed',
            this.formatExitMessage(info),
          ),
        )
        for (const handler of [...this.exitHandlers]) {
          handler(info)
        }
        resolve(info)
      }

      child.on('error', error => {
        const errCode = (error as NodeJS.ErrnoException).code
        const mapped =
          errCode === 'ENOENT'
            ? new ExternalAgentDriverError(
                'not_installed',
                `Codex CLI (\`${command}\`) was not found on PATH`,
              )
            : new ExternalAgentDriverError(
                'process_failed',
                `Failed to spawn Codex app-server: ${error.message}`,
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
      this.rejectAllPending(
        new ExternalAgentDriverError(
          'process_failed',
          `Codex app-server stdin error: ${error.message}`,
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

  static async start(options?: {
    command?: string
    env?: NodeJS.ProcessEnv
    cwd?: string
    requestTimeoutMs?: number
  }): Promise<CodexAppServerClient> {
    const command = resolveCodexCommand(options?.command)
    const child = spawn(command, ['app-server', '--stdio'], {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: options?.env ?? process.env,
      ...(options?.cwd ? { cwd: options.cwd } : {}),
    })
    const client = new CodexAppServerClient(command, child)
    try {
      await client.request(
        'initialize',
        {
          clientInfo: CLIENT_INFO,
          capabilities: {
            experimentalApi: true,
            requestAttestation: false,
          },
        },
        options?.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS,
      )
      client.notify('initialized')
      return client
    } catch (error) {
      await client.close()
      throw error
    }
  }

  isAlive(): boolean {
    return !this.closed && !this.exited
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
        new ExternalAgentDriverError('process_failed', 'Codex app-server process is not running'),
      )
    }
    const id = this.nextId++
    return new Promise<T>((resolve, reject) => {
      const entry: PendingRpc = {
        resolve: value => resolve(value as T),
        reject,
      }
      if (timeoutMs > 0) {
        entry.timer = setTimeout(() => {
          if (this.pending.delete(id)) {
            reject(
              new ExternalAgentDriverError(
                'process_failed',
                `Codex app-server request \`${method}\` timed out after ${timeoutMs}ms`,
              ),
            )
          }
        }, timeoutMs)
        entry.timer.unref()
      }
      this.pending.set(id, entry)
      const payload =
        params === undefined ? { id, method } : { id, method, params }
      this.writeLine(payload, error => {
        if (error && this.pending.delete(id)) {
          if (entry.timer) {
            clearTimeout(entry.timer)
          }
          reject(
            new ExternalAgentDriverError(
              'process_failed',
              `Failed to send \`${method}\` to Codex app-server: ${error.message}`,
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
    const payload = params === undefined ? { method } : { method, params }
    this.writeLine(payload)
  }

  respond(id: string | number, result: unknown): void {
    if (!this.isAlive()) {
      return
    }
    this.writeLine({ id, result })
  }

  respondError(id: string | number, code: number, message: string): void {
    if (!this.isAlive()) {
      return
    }
    this.writeLine({ id, error: { code, message } })
  }

  async close(graceTimeoutMs = DEFAULT_CLOSE_GRACE_MS): Promise<void> {
    this.closed = true
    if (this.exited) {
      return
    }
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

  private writeLine(payload: unknown, onError?: (error: Error) => void): void {
    if (this.child.stdin.destroyed || this.child.stdin.writableEnded) {
      onError?.(new Error('Codex app-server stdin is closed'))
      return
    }
    try {
      const serialized = `${JSON.stringify(payload)}\n`
      this.child.stdin.write(serialized, error => {
        if (error && onError) {
          onError(error)
        }
      })
    } catch (error) {
      if (onError) {
        onError(error instanceof Error ? error : new Error(String(error)))
      }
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
        const message =
          typeof parsed.error.message === 'string'
            ? parsed.error.message
            : JSON.stringify(parsed.error)
        pending.reject(new Error(message))
      } else {
        pending.resolve(parsed.result)
      }
      return
    }

    if (hasId && hasMethod) {
      const id = parsed.id as string | number
      const method = parsed.method as string
      if (this.serverRequestHandlers.size === 0) {
        this.respondError(id, -32601, `No handler for server request \`${method}\``)
        return
      }
      for (const handler of [...this.serverRequestHandlers]) {
        Promise.resolve(handler(id, method, parsed.params)).catch(error => {
          const message = error instanceof Error ? error.message : String(error)
          this.respondError(id, -32000, message)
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
      ? `Codex app-server exited (${status}): ${info.stderr}`
      : `Codex app-server exited (${status})`
  }
}
