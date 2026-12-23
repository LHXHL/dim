import fs from 'node:fs/promises'
import path from 'node:path'
import {
  ClaudeStreamClient,
  readAuthStatus,
  readCliVersion,
  resolveClaudeCommand,
} from './claude-client.mts'
import {
  buildToolStepFacts,
  classifyProbeError,
  describeDriver,
  extractFileWriteTargetPath,
  extractTurnUsage,
  formatDenialMessage,
  hasSecretQuestion,
  isFileWriteTool,
  isRecord,
  mapClaudeErrorToDriverError,
  mapClaudeModels,
  mapPermissionPreset,
  mapPermissionRequest,
  mapQuestionAnswers,
  mapQuestionItems,
  mapUserInput,
  toJsonObject,
  validateTurnRequest,
  type ClaudeSettingsConfig,
} from './protocol.mts'
import {
  ExternalAgentDriverError,
  type ClaudePermissionMode,
  type ClaudeUsageTotals,
  type ConfigListRequest,
  type ConfigPatchRequest,
  type DescribeReply,
  type DescribeRequest,
  type ExternalStepFact,
  type ExternalTurnSink,
  type JsonObject,
  type PermissionPreset,
  type ProbeReply,
  type ProbeRequest,
  type SessionCloseReply,
  type SessionCloseRequest,
  type TurnRunReply,
  type TurnRunRequest,
} from './types.mts'

const INTERRUPT_GRACE_MS = 5_000
const PROTECTED_WORKSPACE_ROOT_SEGMENTS = new Set(['.git', '.claude'])

interface ActiveTurnControl {
  cancel: () => void
  settled: Promise<void>
}

interface ClientProcessState {
  client: ClaudeStreamClient
  claudeSessionId: string | null
  cwd: string
  permissionPreset: PermissionPreset
  model?: string
  effort?: string
  lastCumulativeUsage: ClaudeUsageTotals | null
}

interface SessionRuntime {
  process: ClientProcessState | null
  lastClaudeSessionId: string | null
  activeTurn: ActiveTurnControl | null
  closing: boolean
}

type TurnPhase = 'idle' | 'active'

interface PendingToolUse {
  id: string
  name: string
  input: JsonObject
}

interface StreamBlockState {
  kind: 'thinking' | 'text' | 'tool_use' | 'other'
  partId: string
}

export interface ClaudeCodeDriverOptions {
  command?: string
  env?: NodeJS.ProcessEnv
  interruptGraceMs?: number
}

export interface ClaudeCodeDriverService {
  describe(request?: DescribeRequest): Promise<DescribeReply>
  probe(request?: ProbeRequest): Promise<ProbeReply>
  turnRun(request: TurnRunRequest, onCancel?: () => Promise<void>): Promise<TurnRunReply>
  sessionClose(request: SessionCloseRequest): Promise<SessionCloseReply>
  configList(request: ConfigListRequest): Promise<never>
  configPatch(request: ConfigPatchRequest): Promise<never>
  dispose(): Promise<void>
}

function isTurnInactiveError(error: unknown): boolean {
  return isRecord(error) && error.code === 'turn_inactive'
}

function trimmedOptional(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined
}

async function resolveWorkspacePaths(cwd: string): Promise<string[]> {
  const paths = [cwd]
  try {
    const real = await fs.realpath(cwd)
    if (real && !paths.includes(real)) {
      paths.push(real)
    }
  } catch {
  }
  return paths
}

async function canonicalizePathWithMissingTail(
  cwd: string,
  rawTarget: string,
): Promise<string | null> {
  const resolved = path.resolve(cwd, rawTarget)
  const missingSegments: string[] = []
  let current = resolved
  while (true) {
    try {
      const real = await fs.realpath(current)
      return missingSegments.length === 0
        ? real
        : path.join(real, ...missingSegments.reverse())
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      if (code !== 'ENOENT' && code !== 'ENOTDIR') {
        return null
      }
      try {
        await fs.lstat(current)
        return null
      } catch (lstatError) {
        const lstatCode = (lstatError as NodeJS.ErrnoException).code
        if (lstatCode !== 'ENOENT' && lstatCode !== 'ENOTDIR') {
          return null
        }
      }
      const parent = path.dirname(current)
      if (parent === current) {
        return null
      }
      missingSegments.push(path.basename(current))
      current = parent
    }
  }
}

function isWithinWritableWorkspace(canonicalWorkspace: string, canonicalTarget: string): boolean {
  const rel = path.relative(canonicalWorkspace, canonicalTarget)
  if (!rel || rel === '..' || rel.startsWith(`..${path.sep}`) || path.isAbsolute(rel)) {
    return false
  }
  const firstSegment = rel.split(path.sep)[0].toLowerCase()
  return !PROTECTED_WORKSPACE_ROOT_SEGMENTS.has(firstSegment)
}

async function canAutoAllowWorkspaceWrite(
  cwd: string,
  toolName: string,
  rawInput: Record<string, unknown>,
  blockedPath?: string,
): Promise<boolean> {
  if (!isFileWriteTool(toolName)) {
    return false
  }
  const targetPath = extractFileWriteTargetPath(toolName, rawInput)
  if (!targetPath) {
    return false
  }
  let canonicalWorkspace: string
  try {
    canonicalWorkspace = await fs.realpath(cwd)
  } catch {
    return false
  }
  const canonicalTarget = await canonicalizePathWithMissingTail(cwd, targetPath)
  if (!canonicalTarget || !isWithinWritableWorkspace(canonicalWorkspace, canonicalTarget)) {
    return false
  }
  if (blockedPath) {
    const canonicalBlocked = await canonicalizePathWithMissingTail(cwd, blockedPath)
    if (!canonicalBlocked || !isWithinWritableWorkspace(canonicalWorkspace, canonicalBlocked)) {
      return false
    }
  }
  return true
}

function sanitizeApprovedInput(
  preset: PermissionPreset,
  toolName: string,
  rawInput: Record<string, unknown>,
): Record<string, unknown> {
  const lower = toolName.toLowerCase()
  if (
    preset !== 'full-access' &&
    (lower === 'bash' || lower === 'powershell') &&
    'dangerouslyDisableSandbox' in rawInput
  ) {
    const rest = { ...rawInput }
    delete rest.dangerouslyDisableSandbox
    return rest
  }
  return rawInput
}

function isSessionResetMessage(msg: Record<string, unknown>): boolean {
  if (msg.type === 'conversation_reset') {
    return true
  }
  return (
    msg.type === 'system' &&
    (msg.subtype === 'conversation_reset' || msg.subtype === 'session_reset')
  )
}

function accountIndicatesUnauthenticated(account: unknown): boolean {
  if (!isRecord(account)) {
    return false
  }
  const hasToken = typeof account.tokenSource === 'string' && account.tokenSource !== 'none'
  const hasApiKey = typeof account.apiKeySource === 'string' && account.apiKeySource !== 'none'
  const hasEmail = typeof account.email === 'string' && account.email.trim().length > 0
  const hasOrg =
    (typeof account.organization === 'string' && account.organization.trim().length > 0) ||
    (typeof account.organizationId === 'string' && account.organizationId.trim().length > 0)
  return !hasToken && !hasApiKey && !hasEmail && !hasOrg
}

function extractResultErrorMessage(
  msg: Record<string, unknown>,
  lastApiError: string | null,
): string {
  if (Array.isArray(msg.errors)) {
    const nonEmpty = msg.errors
      .filter((entry): entry is string => typeof entry === 'string' && entry.trim().length > 0)
      .map(entry => entry.trim())
    if (nonEmpty.length > 0) {
      return nonEmpty.join('; ')
    }
  }
  if (typeof msg.result === 'string' && msg.result.trim().length > 0) {
    return msg.result.trim()
  }
  if (typeof msg.api_error_status === 'number') {
    const suffix = lastApiError ? `: ${lastApiError}` : ''
    return `Claude Code API error (${msg.api_error_status})${suffix}`
  }
  if (lastApiError) {
    return lastApiError
  }
  const subtype = typeof msg.subtype === 'string' ? msg.subtype : 'error'
  return `Claude Code turn failed (${subtype})`
}

export function createClaudeCodeDriver(
  sink: ExternalTurnSink,
  options?: ClaudeCodeDriverOptions,
): ClaudeCodeDriverService {
  const sessions = new Map<string, SessionRuntime>()
  const interruptGraceMs = options?.interruptGraceMs ?? INTERRUPT_GRACE_MS

  async function spawnProcess(
    session: SessionRuntime,
    params: {
      cwd: string
      permissionPreset: PermissionPreset
      permissionMode: ClaudePermissionMode
      allowDangerouslySkipPermissions: boolean
      settings?: ClaudeSettingsConfig
      model?: string
      effort?: string
      resumeSessionId?: string
    },
  ): Promise<ClientProcessState> {
    const client = await ClaudeStreamClient.start({
      command: options?.command,
      env: options?.env,
      cwd: params.cwd,
      permissionMode: params.permissionMode,
      allowDangerouslySkipPermissions: params.allowDangerouslySkipPermissions,
      settings: params.settings,
      model: params.model,
      effort: params.effort,
      resumeSessionId: params.resumeSessionId,
    })
    const state: ClientProcessState = {
      client,
      claudeSessionId: params.resumeSessionId ?? null,
      cwd: params.cwd,
      permissionPreset: params.permissionPreset,
      model: params.model,
      effort: params.effort,
      lastCumulativeUsage: null,
    }
    client.onExit(() => {
      if (session.process === state) {
        session.process = null
      }
    })
    session.process = state
    return state
  }

  async function ensureSessionProcess(
    session: SessionRuntime,
    request: TurnRunRequest,
  ): Promise<ClientProcessState> {
    const workspacePaths = await resolveWorkspacePaths(request.execution.cwd)
    const permissions = mapPermissionPreset(request.permissionPreset, workspacePaths)
    const model = trimmedOptional(request.modelId)
    const effort = trimmedOptional(request.reasoningEffort)
    const requestedResume = trimmedOptional(request.resumeToken)
    const existing = session.process

    const canReuseExisting =
      existing !== null &&
      existing.client.isAlive() &&
      existing.cwd === request.execution.cwd &&
      existing.permissionPreset === request.permissionPreset &&
      existing.effort === effort &&
      (!requestedResume || existing.claudeSessionId === requestedResume)

    if (canReuseExisting) {
      let updatedInPlace = true
      if (existing.model !== model && model !== undefined) {
        try {
          await existing.client.sendControlRequest({
            subtype: 'set_model',
            model,
          })
          existing.model = model
        } catch {
          updatedInPlace = false
        }
      } else if (existing.model !== model && model === undefined) {
        updatedInPlace = false
      }
      if (updatedInPlace) {
        return existing
      }
    }

    const resumeSessionId =
      requestedResume ?? existing?.claudeSessionId ?? session.lastClaudeSessionId ?? undefined
    if (existing) {
      if (session.process === existing) {
        session.process = null
      }
      await existing.client.close()
    }

    return await spawnProcess(session, {
      cwd: request.execution.cwd,
      permissionPreset: request.permissionPreset,
      permissionMode: permissions.permissionMode,
      allowDangerouslySkipPermissions: permissions.allowDangerouslySkipPermissions,
      settings: permissions.settings,
      model,
      effort,
      resumeSessionId,
    })
  }

  return {
    async describe(): Promise<DescribeReply> {
      return describeDriver()
    },

    async probe(): Promise<ProbeReply> {
      const command = resolveClaudeCommand(options?.command)
      const versionCheck = await readCliVersion(command, options?.env)
      if (!versionCheck.installed) {
        return {
          availability: 'not_installed',
          detail: versionCheck.detail,
        }
      }
      if ('misconfigured' in versionCheck) {
        return {
          availability: 'misconfigured',
          detail: versionCheck.misconfigured,
        }
      }

      const authCheck = await readAuthStatus(command, options?.env)
      if (authCheck.kind === 'not_installed') {
        return {
          availability: 'not_installed',
          detail: authCheck.detail,
        }
      }
      if (authCheck.kind === 'unauthenticated') {
        return {
          availability: 'auth_required',
          ...(versionCheck.version ? { cliVersion: versionCheck.version } : {}),
          detail: authCheck.detail,
        }
      }
      if (authCheck.kind === 'offline') {
        return {
          availability: 'offline',
          ...(versionCheck.version ? { cliVersion: versionCheck.version } : {}),
          detail: authCheck.detail,
        }
      }

      let client: ClaudeStreamClient | null = null
      try {
        client = await ClaudeStreamClient.start({
          command,
          env: options?.env,
          permissionMode: 'default',
        })
        const initInfo = client.initInfo
        const cliVersion = versionCheck.version ?? trimmedOptional(initInfo.claude_code_version)
        if (authCheck.kind === 'unknown' && accountIndicatesUnauthenticated(initInfo.account)) {
          return {
            availability: 'auth_required',
            ...(cliVersion ? { cliVersion } : {}),
            detail: 'Claude Code CLI is not signed in; run `claude auth login`.',
          }
        }
        const { models, defaultModelId } = mapClaudeModels(initInfo.models)
        return {
          availability: 'ready',
          ...(cliVersion ? { cliVersion } : {}),
          ...(models.length > 0 ? { models } : {}),
          ...(defaultModelId ? { defaultModelId } : {}),
        }
      } catch (error) {
        const classified = classifyProbeError(error)
        return {
          availability: classified.availability,
          ...(versionCheck.version ? { cliVersion: versionCheck.version } : {}),
          detail: classified.detail,
        }
      } finally {
        if (client) {
          await client.close()
        }
      }
    },

    async turnRun(
      request: TurnRunRequest,
      onCancel?: () => Promise<void>,
    ): Promise<TurnRunReply> {
      validateTurnRequest(request)
      const mappedInput = mapUserInput(request.input)

      let session = sessions.get(request.sessionId)
      if (!session) {
        session = {
          process: null,
          lastClaudeSessionId: null,
          activeTurn: null,
          closing: false,
        }
        sessions.set(request.sessionId, session)
      }
      if (session.closing) {
        throw new ExternalAgentDriverError(
          'turn_inactive',
          `session \`${request.sessionId}\` is closing`,
        )
      }
      if (session.activeTurn !== null) {
        throw new ExternalAgentDriverError(
          'already_running',
          `session \`${request.sessionId}\` already has an active turn`,
        )
      }

      const requestedResume = trimmedOptional(request.resumeToken)
      let cancelled = false
      let finished = false
      let phase: TurnPhase = 'idle'
      let activeClaudeSessionId: string | null =
        requestedResume ?? session.process?.claudeSessionId ?? session.lastClaudeSessionId ?? null
      let proc: ClientProcessState | null = null
      let cancelInterruptSent = false
      let cancelForceTimer: NodeJS.Timeout | undefined
      let lastApiError: string | null = null
      let committedAnyText = false

      let resolveSettled!: () => void
      const settled = new Promise<void>(resolve => {
        resolveSettled = resolve
      })

      let resolveTurn!: (reply: TurnRunReply) => void
      let rejectTurn!: (error: Error) => void
      const turnDone = new Promise<TurnRunReply>((resolve, reject) => {
        resolveTurn = resolve
        rejectTurn = reject
      })

      const pendingToolUses = new Map<string, PendingToolUse>()
      const denialReasons = new Map<string, string>()
      const bridgedQuestionToolIds = new Set<string>()
      const committedCallIds = new Set<string>()
      const seenAssistantUuids = new Set<string>()
      const seenToolUseIds = new Set<string>()
      const streamBlocks = new Map<number, StreamBlockState>()
      let streamMessageSeq = 0
      let commitQueue: Promise<void> = Promise.resolve()
      let commitFailure: Error | null = null

      const enqueueCommit = (events: ExternalStepFact[]) => {
        if (events.length === 0 || finished || commitFailure) {
          return
        }
        commitQueue = commitQueue.then(async () => {
          if (finished || commitFailure) {
            return
          }
          try {
            await sink.commitBatch({ turnId: request.turnId, events })
          } catch (error) {
            if (isTurnInactiveError(error) && cancelled) {
              return
            }
            commitFailure = error instanceof Error ? error : new Error(String(error))
          }
        })
      }

      const emitProgressSafe = (
        kind: 'text' | 'thinking' | 'tool_output',
        partId: string,
        delta: string,
        callId?: string,
      ) => {
        if (!delta || finished || cancelled) {
          return
        }
        sink
          .emitProgress({
            turnId: request.turnId,
            kind,
            partId,
            ...(callId ? { callId } : {}),
            delta,
          })
          .catch(() => {})
      }

      const uniqueCallId = (rawId: string): string => {
        const base = rawId.trim() || `call-${committedCallIds.size + 1}`
        if (!committedCallIds.has(base)) {
          committedCallIds.add(base)
          return base
        }
        let suffix = 2
        while (committedCallIds.has(`${base}-${suffix}`)) {
          suffix += 1
        }
        const candidate = `${base}-${suffix}`
        committedCallIds.add(candidate)
        return candidate
      }

      const finishWith = (reply: TurnRunReply) => {
        if (finished) {
          return
        }
        finished = true
        if (cancelForceTimer) {
          clearTimeout(cancelForceTimer)
          cancelForceTimer = undefined
        }
        resolveTurn(reply)
      }

      const failWith = (error: unknown) => {
        if (finished) {
          return
        }
        finished = true
        if (cancelForceTimer) {
          clearTimeout(cancelForceTimer)
          cancelForceTimer = undefined
        }
        rejectTurn(mapClaudeErrorToDriverError(error))
      }

      const triggerInterrupt = () => {
        if (cancelled) {
          return
        }
        cancelled = true
        if (finished) {
          return
        }
        if (proc && proc.client.isAlive() && phase === 'active' && !cancelInterruptSent) {
          cancelInterruptSent = true
          proc.client.sendControlRequest({ subtype: 'interrupt' }).catch(() => {})
        }
        cancelForceTimer = setTimeout(() => {
          if (finished) {
            return
          }
          if (proc) {
            const closingProc = proc
            if (session.process === closingProc) {
              session.process = null
            }
            void closingProc.client.close()
          }
          finishWith({
            outcome: 'cancelled',
            ...(activeClaudeSessionId ? { resumeToken: activeClaudeSessionId } : {}),
          })
        }, interruptGraceMs)
        cancelForceTimer.unref()
      }

      session.activeTurn = {
        cancel: triggerInterrupt,
        settled,
      }

      if (typeof onCancel === 'function') {
        Promise.resolve()
          .then(() => onCancel())
          .then(
            () => {
              if (!finished) {
                triggerInterrupt()
              }
            },
            () => {},
          )
      }

      const unsubscribers: (() => void)[] = []

      try {
        proc = await ensureSessionProcess(session, request)
        if (cancelled) {
          return {
            outcome: 'cancelled',
            ...(activeClaudeSessionId ? { resumeToken: activeClaudeSessionId } : {}),
          }
        }

        const activeProc = proc
        const activeClient = activeProc.client

        const captureSessionId = (rawSessionId: unknown) => {
          const sid = trimmedOptional(rawSessionId)
          if (!sid) {
            return
          }
          if (!activeClaudeSessionId) {
            activeClaudeSessionId = sid
            activeProc.claudeSessionId = sid
            session.lastClaudeSessionId = sid
          } else if (sid === activeClaudeSessionId) {
            if (activeProc.claudeSessionId === null) {
              activeProc.claudeSessionId = sid
            }
            if (session.lastClaudeSessionId === null) {
              session.lastClaudeSessionId = sid
            }
          }
        }

        const isMismatchedSession = (msg: Record<string, unknown>): boolean => {
          const sid = trimmedOptional(msg.session_id)
          return sid !== undefined && activeClaudeSessionId !== null && sid !== activeClaudeSessionId
        }

        const detachTaintedProcess = () => {
          if (session.process === activeProc) {
            session.process = null
          }
          void activeProc.client.close()
        }

        const handleMessage = (msg: Record<string, unknown>) => {
          if (finished) {
            return
          }
          if (isSessionResetMessage(msg)) {
            if (phase === 'active') {
              detachTaintedProcess()
              failWith(
                new ExternalAgentDriverError(
                  'unsupported',
                  'Claude Code CLI attempted to reset the external session, which is managed by Dim',
                ),
              )
            }
            return
          }
          if (isMismatchedSession(msg)) {
            const incomingSessionId = trimmedOptional(msg.session_id)
            if (
              phase === 'active' &&
              (msg.type === 'result' || (msg.type === 'system' && msg.subtype === 'init'))
            ) {
              detachTaintedProcess()
              failWith(
                new ExternalAgentDriverError(
                  'process_failed',
                  `Claude Code CLI switched session identity from \`${activeClaudeSessionId}\` to \`${incomingSessionId}\``,
                ),
              )
            }
            return
          }
          captureSessionId(msg.session_id)

          if (phase !== 'active') {
            return
          }

          const type = msg.type
          if (type === 'system') {
            if (msg.subtype === 'api_retry') {
              const status = typeof msg.error_status === 'number' ? msg.error_status : undefined
              const errLabel = trimmedOptional(msg.error)
              if (status !== undefined || errLabel) {
                lastApiError = [
                  status !== undefined ? `HTTP ${status}` : undefined,
                  errLabel,
                ]
                  .filter(Boolean)
                  .join(' ')
              }
            }
            return
          }

          const parentToolUseId = trimmedOptional(msg.parent_tool_use_id)

          if (type === 'stream_event' && isRecord(msg.event)) {
            const event = msg.event
            if (parentToolUseId) {
              if (event.type === 'content_block_delta' && isRecord(event.delta)) {
                const subDelta =
                  event.delta.type === 'text_delta' && typeof event.delta.text === 'string'
                    ? event.delta.text
                    : ''
                if (subDelta) {
                  emitProgressSafe('tool_output', parentToolUseId, subDelta, parentToolUseId)
                }
              }
              return
            }

            if (event.type === 'message_start') {
              streamMessageSeq += 1
              streamBlocks.clear()
              return
            }
            if (event.type === 'content_block_start' && typeof event.index === 'number') {
              const block = isRecord(event.content_block) ? event.content_block : {}
              const blockType = block.type
              if (blockType === 'thinking') {
                streamBlocks.set(event.index, {
                  kind: 'thinking',
                  partId: `thinking-${streamMessageSeq}-${event.index}`,
                })
              } else if (blockType === 'text') {
                streamBlocks.set(event.index, {
                  kind: 'text',
                  partId: `text-${streamMessageSeq}-${event.index}`,
                })
              } else if (blockType === 'tool_use') {
                streamBlocks.set(event.index, {
                  kind: 'tool_use',
                  partId:
                    trimmedOptional(block.id) ?? `tool-${streamMessageSeq}-${event.index}`,
                })
              } else {
                streamBlocks.set(event.index, {
                  kind: 'other',
                  partId: `block-${streamMessageSeq}-${event.index}`,
                })
              }
              return
            }
            if (
              event.type === 'content_block_delta' &&
              typeof event.index === 'number' &&
              isRecord(event.delta)
            ) {
              const tracked = streamBlocks.get(event.index)
              if (event.delta.type === 'thinking_delta' && typeof event.delta.thinking === 'string') {
                emitProgressSafe(
                  'thinking',
                  tracked?.partId ?? `thinking-${streamMessageSeq}-${event.index}`,
                  event.delta.thinking,
                )
              } else if (event.delta.type === 'text_delta' && typeof event.delta.text === 'string') {
                emitProgressSafe(
                  'text',
                  tracked?.partId ?? `text-${streamMessageSeq}-${event.index}`,
                  event.delta.text,
                )
              }
              return
            }
            return
          }

          if (type === 'assistant') {
            if (parentToolUseId) {
              return
            }
            const uuid = trimmedOptional(msg.uuid)
            if (uuid) {
              if (seenAssistantUuids.has(uuid)) {
                return
              }
              seenAssistantUuids.add(uuid)
            }
            const message = isRecord(msg.message) ? msg.message : null
            const content = message && Array.isArray(message.content) ? message.content : []
            const facts: ExternalStepFact[] = []
            for (const block of content) {
              if (!isRecord(block) || typeof block.type !== 'string') {
                continue
              }
              if (block.type === 'thinking' && typeof block.thinking === 'string' && block.thinking.length > 0) {
                facts.push({ kind: 'thinking', delta: block.thinking })
              } else if (block.type === 'text' && typeof block.text === 'string' && block.text.length > 0) {
                committedAnyText = true
                facts.push({ kind: 'text', delta: block.text })
              } else if (block.type === 'tool_use') {
                const toolId = trimmedOptional(block.id)
                const toolName = trimmedOptional(block.name)
                if (toolId && toolName && !seenToolUseIds.has(toolId)) {
                  seenToolUseIds.add(toolId)
                  pendingToolUses.set(toolId, {
                    id: toolId,
                    name: toolName,
                    input: toJsonObject(block.input ?? {}),
                  })
                }
              }
            }
            if (facts.length > 0) {
              enqueueCommit(facts)
            }
            return
          }

          if (type === 'user') {
            if (parentToolUseId) {
              return
            }
            const message = isRecord(msg.message) ? msg.message : null
            const content = message && Array.isArray(message.content) ? message.content : null
            if (!content) {
              return
            }
            for (const block of content) {
              if (!isRecord(block) || block.type !== 'tool_result') {
                continue
              }
              const toolUseId = trimmedOptional(block.tool_use_id)
              if (!toolUseId) {
                continue
              }
              const trackedTool = pendingToolUses.get(toolUseId)
              pendingToolUses.delete(toolUseId)
              const denialReason = denialReasons.get(toolUseId)
              denialReasons.delete(toolUseId)
              if (bridgedQuestionToolIds.delete(toolUseId)) {
                continue
              }
              const facts = buildToolStepFacts({
                callId: uniqueCallId(toolUseId),
                name: trackedTool?.name ?? 'tool',
                input: trackedTool?.input ?? {},
                rawContent: block.content,
                isError: block.is_error === true,
                denialReason,
              })
              enqueueCommit(facts)
            }
            return
          }

          if (type === 'result') {
            const { usage, nextCumulative } = extractTurnUsage(msg, activeProc.lastCumulativeUsage)
            activeProc.lastCumulativeUsage = nextCumulative
            const terminalFacts: ExternalStepFact[] = []
            if (
              !committedAnyText &&
              msg.is_error !== true &&
              typeof msg.result === 'string' &&
              msg.result.length > 0
            ) {
              committedAnyText = true
              terminalFacts.push({ kind: 'text', delta: msg.result })
            }
            if (usage) {
              terminalFacts.push({ kind: 'model_usage', usage })
            }
            if (terminalFacts.length > 0) {
              enqueueCommit(terminalFacts)
            }

            const isError = msg.is_error === true
            const terminalReason = trimmedOptional(msg.terminal_reason)
            const wasAborted =
              cancelled ||
              terminalReason === 'aborted_streaming' ||
              terminalReason === 'aborted_tools' ||
              terminalReason === 'interrupted'

            void commitQueue.then(() => {
              if (commitFailure) {
                failWith(commitFailure)
                return
              }
              if (wasAborted) {
                finishWith({
                  outcome: 'cancelled',
                  ...(activeClaudeSessionId ? { resumeToken: activeClaudeSessionId } : {}),
                })
                return
              }
              if (isError) {
                failWith(new Error(extractResultErrorMessage(msg, lastApiError)))
                return
              }
              finishWith({
                outcome: 'completed',
                ...(activeClaudeSessionId ? { resumeToken: activeClaudeSessionId } : {}),
              })
            })
          }
        }

        const handleControlRequest = async (
          requestId: string,
          ctrlRequest: Record<string, unknown>,
        ) => {
          if (finished || phase !== 'active') {
            activeClient.sendControlError(requestId, 'Turn is not active')
            return
          }
          if (cancelled) {
            activeClient.sendControlSuccess(requestId, {
              behavior: 'deny',
              message: 'Turn was cancelled.',
              interrupt: true,
            })
            return
          }

          const subtype = trimmedOptional(ctrlRequest.subtype)
          if (subtype !== 'can_use_tool') {
            activeClient.sendControlError(
              requestId,
              `Unsupported control request subtype \`${subtype ?? 'unknown'}\``,
            )
            return
          }

          const mapped = mapPermissionRequest(ctrlRequest)
          if (mapped.kind === 'decline') {
            if (mapped.toolUseId) {
              denialReasons.set(mapped.toolUseId, mapped.reason)
            }
            activeClient.sendControlSuccess(requestId, {
              behavior: 'deny',
              message: mapped.reason,
            })
            return
          }

          if (mapped.kind === 'question') {
            if (hasSecretQuestion(mapped.rawQuestions)) {
              const reason = 'Secret user input questions are not supported by Dim'
              if (mapped.toolUseId) {
                denialReasons.set(mapped.toolUseId, reason)
              }
              activeClient.sendControlSuccess(requestId, {
                behavior: 'deny',
                message: reason,
              })
              return
            }
            const { items, questionTextById } = mapQuestionItems(mapped.rawQuestions)
            if (items.length === 0) {
              const reason = 'AskUserQuestion request contained no valid questions'
              if (mapped.toolUseId) {
                denialReasons.set(mapped.toolUseId, reason)
              }
              activeClient.sendControlSuccess(requestId, {
                behavior: 'deny',
                message: reason,
              })
              return
            }
            try {
              await commitQueue
              const reply = await sink.requestQuestion({
                turnId: request.turnId,
                questions: items,
              })
              if (finished) {
                return
              }
              if (cancelled) {
                activeClient.sendControlSuccess(requestId, {
                  behavior: 'deny',
                  message: 'Turn was cancelled.',
                  interrupt: true,
                })
                return
              }
              if (mapped.toolUseId) {
                bridgedQuestionToolIds.add(mapped.toolUseId)
              }
              const answers = mapQuestionAnswers(reply, questionTextById)
              if (!answers) {
                activeClient.sendControlSuccess(requestId, {
                  behavior: 'deny',
                  message: 'User declined to answer the question.',
                })
                return
              }
              activeClient.sendControlSuccess(requestId, {
                behavior: 'allow',
                updatedInput: {
                  ...mapped.rawInput,
                  answers,
                },
              })
            } catch (error) {
              const message = error instanceof Error ? error.message : String(error)
              activeClient.sendControlSuccess(requestId, {
                behavior: 'deny',
                message,
              })
              if (!isTurnInactiveError(error) && !cancelled) {
                failWith(error)
              }
            }
            return
          }

          if (mapped.toolUseId && !pendingToolUses.has(mapped.toolUseId)) {
            pendingToolUses.set(mapped.toolUseId, {
              id: mapped.toolUseId,
              name: mapped.toolName,
              input: toJsonObject(mapped.rawInput),
            })
          }

          if (request.permissionPreset === 'read-only' && isFileWriteTool(mapped.toolName)) {
            const reason = 'File writes are not allowed in read-only mode'
            if (mapped.toolUseId) {
              denialReasons.set(mapped.toolUseId, reason)
            }
            activeClient.sendControlSuccess(requestId, {
              behavior: 'deny',
              message: reason,
            })
            return
          }

          if (
            (request.permissionPreset === 'workspace-write' ||
              request.permissionPreset === 'auto-review') &&
            isFileWriteTool(mapped.toolName)
          ) {
            const allowedInWorkspace = await canAutoAllowWorkspaceWrite(
              request.execution.cwd,
              mapped.toolName,
              mapped.rawInput,
              mapped.blockedPath,
            )
            if (finished) {
              return
            }
            if (cancelled) {
              activeClient.sendControlSuccess(requestId, {
                behavior: 'deny',
                message: 'Turn was cancelled.',
                interrupt: true,
              })
              return
            }
            if (allowedInWorkspace) {
              activeClient.sendControlSuccess(requestId, {
                behavior: 'allow',
                updatedInput: mapped.rawInput,
              })
              return
            }
          }

          try {
            await commitQueue
            const reply = await sink.requestApproval({
              turnId: request.turnId,
              call: mapped.call,
              reason: mapped.reason,
              env: request.execution.env,
            })
            if (finished) {
              return
            }
            if (cancelled) {
              activeClient.sendControlSuccess(requestId, {
                behavior: 'deny',
                message: 'Turn was cancelled.',
                interrupt: true,
              })
              return
            }
            if (reply.decision === 'allow') {
              activeClient.sendControlSuccess(requestId, {
                behavior: 'allow',
                updatedInput: sanitizeApprovedInput(
                  request.permissionPreset,
                  mapped.toolName,
                  mapped.rawInput,
                ),
              })
              return
            }
            const denyReason = trimmedOptional(reply.reason)
            if (mapped.toolUseId) {
              denialReasons.set(mapped.toolUseId, denyReason ?? 'Denied by user')
            }
            activeClient.sendControlSuccess(requestId, {
              behavior: 'deny',
              message: formatDenialMessage(mapped.toolName, denyReason),
            })
          } catch (error) {
            const message = error instanceof Error ? error.message : String(error)
            activeClient.sendControlSuccess(requestId, {
              behavior: 'deny',
              message,
              ...(cancelled ? { interrupt: true } : {}),
            })
            if (!isTurnInactiveError(error) && !cancelled) {
              failWith(error)
            }
          }
        }

        unsubscribers.push(activeClient.onMessage(handleMessage))
        unsubscribers.push(activeClient.onControlRequest(handleControlRequest))
        unsubscribers.push(
          activeClient.onExit(info => {
            if (finished) {
              return
            }
            if (cancelled) {
              finishWith({
                outcome: 'cancelled',
                ...(activeClaudeSessionId ? { resumeToken: activeClaudeSessionId } : {}),
              })
              return
            }
            const detail = info.stderr || lastApiError || `exit code ${info.code ?? 'unknown'}`
            failWith(
              new ExternalAgentDriverError(
                'process_failed',
                `Claude Code CLI terminated unexpectedly during turn: ${detail}`,
              ),
            )
          }),
        )

        phase = 'active'
        await activeClient.sendUserMessage(mappedInput, activeClaudeSessionId ?? undefined)

        if (!finished && cancelled && !cancelInterruptSent && activeClient.isAlive()) {
          cancelInterruptSent = true
          activeClient.sendControlRequest({ subtype: 'interrupt' }).catch(() => {})
        }

        return await turnDone
      } catch (error) {
        if (cancelled) {
          return {
            outcome: 'cancelled',
            ...(activeClaudeSessionId ? { resumeToken: activeClaudeSessionId } : {}),
          }
        }
        throw mapClaudeErrorToDriverError(error)
      } finally {
        finished = true
        phase = 'idle'
        if (cancelForceTimer) {
          clearTimeout(cancelForceTimer)
        }
        for (const unsubscribe of unsubscribers) {
          unsubscribe()
        }
        await commitQueue.catch(() => {})
        if (session.activeTurn?.settled === settled) {
          session.activeTurn = null
        }
        resolveSettled()
      }
    },

    async sessionClose(request: SessionCloseRequest): Promise<SessionCloseReply> {
      if (!isRecord(request) || typeof request.sessionId !== 'string' || request.sessionId.trim().length === 0) {
        throw new ExternalAgentDriverError('invalid_input', 'sessionId must not be empty')
      }
      const session = sessions.get(request.sessionId)
      if (!session) {
        return {}
      }
      session.closing = true
      if (session.activeTurn) {
        session.activeTurn.cancel()
        await session.activeTurn.settled.catch(() => {})
      }
      const client = session.process?.client ?? null
      session.process = null
      sessions.delete(request.sessionId)
      if (client) {
        await client.close()
      }
      return {}
    },

    async configList(request: ConfigListRequest): Promise<never> {
      const domain = isRecord(request) && typeof request.domain === 'string' ? request.domain : ''
      throw new ExternalAgentDriverError(
        'unsupported',
        `Claude Code CLI driver does not expose config domain \`${domain}\``,
      )
    },

    async configPatch(request: ConfigPatchRequest): Promise<never> {
      const domain = isRecord(request) && typeof request.domain === 'string' ? request.domain : ''
      throw new ExternalAgentDriverError(
        'unsupported',
        `Claude Code CLI driver does not expose config domain \`${domain}\``,
      )
    },

    async dispose(): Promise<void> {
      const entries = [...sessions.entries()]
      sessions.clear()
      await Promise.all(
        entries.map(async ([, session]) => {
          session.closing = true
          if (session.activeTurn) {
            session.activeTurn.cancel()
          }
          if (session.process) {
            const client = session.process.client
            session.process = null
            await client.close()
          }
        }),
      )
    },
  }
}
