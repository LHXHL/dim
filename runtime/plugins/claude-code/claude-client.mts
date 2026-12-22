import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import {
  classifyProbeError,
  isRecord,
  parseCliVersion,
  type ClaudeSettingsConfig,
} from './protocol.mts'
import {
  ExternalAgentDriverError,
  type ClaudeInitializeResponse,
  type ClaudePermissionMode,
  type ClaudeUserContentBlock,
} from './types.mts'

const DEFAULT_REQUEST_TIMEOUT_MS = 30_000
const DEFAULT_VERSION_TIMEOUT_MS = 5_000
const DEFAULT_AUTH_STATUS_TIMEOUT_MS = 8_000
const DEFAULT_CLOSE_GRACE_MS = 3_000
const MAX_STDERR_BYTES = 8 * 1024

export function resolveClaudeCommand(override?: string): string {
  const explicit = override?.trim()
  if (explicit) {
    return explicit
  }
  const fromEnv = process.env.DIM_CLAUDE_BIN?.trim()
  if (fromEnv) {
    return fromEnv
  }
  return 'claude'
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
          detail: `Claude Code CLI (\`${command}\`) was not found on PATH`,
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

export type AuthStatusCheck =
  | { kind: 'authenticated'; authMethod?: string; apiProvider?: string }
  | { kind: 'unauthenticated'; detail: string }
  | { kind: 'not_installed'; detail: string }
  | { kind: 'offline'; detail: string }
  | { kind: 'unknown'; detail?: string }

export async function readAuthStatus(
  command: string,
  env?: NodeJS.ProcessEnv,
  timeoutMs = DEFAULT_AUTH_STATUS_TIMEOUT_MS,
): Promise<AuthStatusCheck> {
  return await new Promise<AuthStatusCheck>(resolve => {
    let stdout = ''
    let stderr = ''
    let settled = false
    const child = spawn(command, ['auth', 'status', '--json'], {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: env ?? process.env,
    })

    const finish = (result: AuthStatusCheck) => {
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
        kind: 'unknown',
        detail: `\`${command} auth status --json\` timed out after ${timeoutMs}ms`,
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
          kind: 'not_installed',
          detail: `Claude Code CLI (\`${command}\`) was not found on PATH`,
        })
        return
      }
      finish({
        kind: 'unknown',
        detail: error.message,
      })
    })
    child.on('close', exitCode => {
      const trimmedOut = stdout.trim()
      if (trimmedOut) {
        try {
          const parsed = JSON.parse(trimmedOut) as unknown
          if (isRecord(parsed) && typeof parsed.loggedIn === 'boolean') {
            if (parsed.loggedIn) {
              finish({
                kind: 'authenticated',
                ...(typeof parsed.authMethod === 'string' ? { authMethod: parsed.authMethod } : {}),
                ...(typeof parsed.apiProvider === 'string' ? { apiProvider: parsed.apiProvider } : {}),
              })
              return
            }
            finish({
              kind: 'unauthenticated',
              detail: 'Claude Code CLI is not signed in; run `claude auth login`.',
            })
            return
          }
        } catch {
        }
      }
      const detail = stderr.trim() || trimmedOut
      if (exitCode !== 0 && detail) {
        const classified = classifyProbeError(new Error(detail))
        if (classified.availability === 'auth_required') {
          finish({ kind: 'unauthenticated', detail: classified.detail })
          return
        }
        if (classified.availability === 'offline') {
          finish({ kind: 'offline', detail: classified.detail })
          return
        }
      }
      finish({ kind: 'unknown', ...(detail ? { detail } : {}) })
    })
  })
}

interface PendingControlRequest {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
  timer?: NodeJS.Timeout
}

export interface ProcessExitInfo {
  code: number | null
  signal: NodeJS.Signals | null
  stderr: string
}

export type StreamMessageHandler = (message: Record<string, unknown>) => void
export type ControlRequestHandler = (
  requestId: string,
  request: Record<string, unknown>,
) => void | Promise<void>
export type ExitHandler = (info: ProcessExitInfo) => void

export interface ClaudeStartOptions {
  command?: string
  env?: NodeJS.ProcessEnv
  cwd?: string
  permissionMode?: ClaudePermissionMode
  allowDangerouslySkipPermissions?: boolean
  settings?: ClaudeSettingsConfig
  model?: string
  effort?: string
  resumeSessionId?: string
  requestTimeoutMs?: number
}

export function buildClaudeArgs(options: ClaudeStartOptions): string[] {
  const args = [
    '-p',
    '--verbose',
    '--input-format',
    'stream-json',
    '--output-format',
    'stream-json',
    '--include-partial-messages',
    '--permission-prompt-tool',
    'stdio',
    '--permission-mode',
    options.permissionMode ?? 'default',
    '--setting-sources',
    '',
    '--strict-mcp-config',
    '--disable-slash-commands',
  ]
  if (options.settings) {
    args.push('--settings', JSON.stringify(options.settings))
  }
  if (options.allowDangerouslySkipPermissions) {
    args.push('--allow-dangerously-skip-permissions')
  }
  if (options.model) {
    args.push('--model', options.model)
  }
  if (options.effort) {
    args.push('--effort', options.effort)
  }
  if (options.resumeSessionId) {
    args.push('--resume', options.resumeSessionId)
  }
  return args
}

export class ClaudeStreamClient {
  readonly command: string
  readonly initInfo: ClaudeInitializeResponse
  private readonly child: ChildProcessWithoutNullStreams
  private readonly pendingControl = new Map<string, PendingControlRequest>()
  private readonly messageHandlers = new Set<StreamMessageHandler>()
  private readonly controlRequestHandlers = new Set<ControlRequestHandler>()
  private readonly exitHandlers = new Set<ExitHandler>()
  private nextRequestSeq = 1
  private stdoutBuffer = ''
  private stderrTail = ''
  private closed = false
  private exited = false
  private stdinBroken = false
  private readonly exitPromise: Promise<ProcessExitInfo>

  private constructor(command: string, child: ChildProcessWithoutNullStreams) {
    this.command = command
    this.child = child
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
        resolve(info)
      }

      child.on('error', error => {
        const errCode = (error as NodeJS.ErrnoException).code
        const mapped =
          errCode === 'ENOENT'
            ? new ExternalAgentDriverError(
                'not_installed',
                `Claude Code CLI (\`${command}\`) was not found on PATH`,
              )
            : new ExternalAgentDriverError(
                'process_failed',
                `Failed to spawn Claude Code CLI: ${error.message}`,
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
          `Claude Code CLI stdin error: ${error.message}`,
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

  static async start(options?: ClaudeStartOptions): Promise<ClaudeStreamClient> {
    const opts = options ?? {}
    const command = resolveClaudeCommand(opts.command)
    const args = buildClaudeArgs(opts)
    const child = spawn(command, args, {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: opts.env ?? process.env,
      ...(opts.cwd ? { cwd: opts.cwd } : {}),
    })
    const client = new ClaudeStreamClient(command, child)
    try {
      const response = await client.sendControlRequest<ClaudeInitializeResponse>(
        { subtype: 'initialize' },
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

  onMessage(handler: StreamMessageHandler): () => void {
    this.messageHandlers.add(handler)
    return () => {
      this.messageHandlers.delete(handler)
    }
  }

  onControlRequest(handler: ControlRequestHandler): () => void {
    this.controlRequestHandlers.add(handler)
    return () => {
      this.controlRequestHandlers.delete(handler)
    }
  }

  onExit(handler: ExitHandler): () => void {
    this.exitHandlers.add(handler)
    return () => {
      this.exitHandlers.delete(handler)
    }
  }

  sendControlRequest<T>(
    request: Record<string, unknown>,
    timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  ): Promise<T> {
    if (!this.isAlive()) {
      return Promise.reject(
        new ExternalAgentDriverError('process_failed', 'Claude Code CLI process is not running'),
      )
    }
    const requestId = `dim-ctrl-${this.nextRequestSeq++}`
    const subtype = typeof request.subtype === 'string' ? request.subtype : 'control'
    return new Promise<T>((resolve, reject) => {
      const entry: PendingControlRequest = {
        resolve: value => resolve(value as T),
        reject,
      }
      if (timeoutMs > 0) {
        entry.timer = setTimeout(() => {
          if (this.pendingControl.delete(requestId)) {
            reject(
              new ExternalAgentDriverError(
                'process_failed',
                `Claude Code control request \`${subtype}\` timed out after ${timeoutMs}ms`,
              ),
            )
          }
        }, timeoutMs)
        entry.timer.unref()
      }
      this.pendingControl.set(requestId, entry)
      this.writeLine(
        {
          type: 'control_request',
          request_id: requestId,
          request,
        },
        error => {
          if (error && this.pendingControl.delete(requestId)) {
            if (entry.timer) {
              clearTimeout(entry.timer)
            }
            reject(
              new ExternalAgentDriverError(
                'process_failed',
                `Failed to send \`${subtype}\` to Claude Code CLI: ${error.message}`,
              ),
            )
          }
        },
      )
    })
  }

  sendUserMessage(
    content: ClaudeUserContentBlock[],
    sessionId?: string,
  ): Promise<void> {
    if (!this.isAlive()) {
      return Promise.reject(
        new ExternalAgentDriverError('process_failed', 'Claude Code CLI process is not running'),
      )
    }
    return new Promise<void>((resolve, reject) => {
      const payload = {
        type: 'user',
        message: {
          role: 'user',
          content,
        },
        ...(sessionId ? { session_id: sessionId } : {}),
      }
      this.writeLine(payload, error => {
        if (error) {
          reject(
            new ExternalAgentDriverError(
              'process_failed',
              `Failed to send user message to Claude Code CLI: ${error.message}`,
            ),
          )
          return
        }
        resolve()
      })
    })
  }

  sendControlSuccess(requestId: string, response: Record<string, unknown>): void {
    if (!this.isAlive()) {
      return
    }
    this.writeLine({
      type: 'control_response',
      response: {
        subtype: 'success',
        request_id: requestId,
        response,
      },
    })
  }

  sendControlError(requestId: string, error: string): void {
    if (!this.isAlive()) {
      return
    }
    this.writeLine({
      type: 'control_response',
      response: {
        subtype: 'error',
        request_id: requestId,
        error,
      },
    })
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

  private writeLine(payload: unknown, onComplete?: (error?: Error) => void): void {
    if (this.stdinBroken || this.child.stdin.destroyed || this.child.stdin.writableEnded) {
      onComplete?.(new Error('Claude Code CLI stdin is closed'))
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

    if (parsed.type === 'control_response' && isRecord(parsed.response)) {
      const resp = parsed.response
      const requestId = typeof resp.request_id === 'string' ? resp.request_id : ''
      const pending = this.pendingControl.get(requestId)
      if (!pending) {
        return
      }
      this.pendingControl.delete(requestId)
      if (pending.timer) {
        clearTimeout(pending.timer)
      }
      if (resp.subtype === 'error') {
        const message =
          typeof resp.error === 'string' && resp.error.length > 0
            ? resp.error
            : 'Claude Code control request failed'
        pending.reject(new Error(message))
      } else {
        pending.resolve(resp.response)
      }
      return
    }

    if (
      parsed.type === 'control_request' &&
      typeof parsed.request_id === 'string' &&
      isRecord(parsed.request)
    ) {
      const requestId = parsed.request_id
      const request = parsed.request
      if (this.controlRequestHandlers.size === 0) {
        this.sendControlError(requestId, 'No handler for control request')
        return
      }
      for (const handler of [...this.controlRequestHandlers]) {
        Promise.resolve(handler(requestId, request)).catch(error => {
          const message = error instanceof Error ? error.message : String(error)
          this.sendControlError(requestId, message)
        })
      }
      return
    }

    for (const handler of [...this.messageHandlers]) {
      handler(parsed)
    }
  }

  private rejectAllPending(error: Error): void {
    for (const [id, entry] of this.pendingControl.entries()) {
      this.pendingControl.delete(id)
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
      ? `Claude Code CLI exited (${status}): ${info.stderr}`
      : `Claude Code CLI exited (${status})`
  }
}
