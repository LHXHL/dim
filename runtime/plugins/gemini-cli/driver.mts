import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import {
  GeminiAcpClient,
  JsonRpcRemoteError,
  assertBoundedPolicyEnforceable,
  readCliVersion,
  resolveGeminiCommand,
} from './gemini-client.mts'
import {
  buildToolInput,
  buildToolStepFacts,
  classifyProbeError,
  describeDriver,
  detectEnvAuthType,
  extractToolContentText,
  extractToolName,
  formatDenialFeedback,
  isBoundedPermissionPreset,
  isFileWriteTool,
  isRecord,
  mapGeminiErrorToDriverError,
  mapGeminiModels,
  mapPermissionPreset,
  mapPermissionRequest,
  mapTurnUsage,
  mapUserInput,
  nonEmptyString,
  validateTurnRequest,
} from './protocol.mts'
import {
  ExternalAgentDriverError,
  type AcpPromptBlock,
  type AcpPromptResponse,
  type AcpSessionLoadResponse,
  type AcpSessionNewResponse,
  type AcpToolCallInfo,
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
const MAX_DENIAL_FEEDBACK_ROUNDS = 3
const PROTECTED_WORKSPACE_ROOT_SEGMENTS = new Set(['.git', '.gemini'])

interface ActiveTurnControl {
  cancel: () => void
  settled: Promise<void>
}

interface ClientProcessState {
  client: GeminiAcpClient
  geminiSessionId: string
  cwd: string
  permissionPreset: PermissionPreset
  model?: string
}

interface SessionRuntime {
  process: ClientProcessState | null
  lastGeminiSessionId: string | null
  activeTurn: ActiveTurnControl | null
  closing: boolean
}

interface TrackedToolCall {
  callId: string
  name: string
  input: JsonObject
}

interface PendingDenialFeedback {
  toolCallId: string
  summary: string
  reason: string
  forwardedNatively: boolean
}

export interface GeminiCliDriverOptions {
  command?: string
  env?: NodeJS.ProcessEnv
  interruptGraceMs?: number
  systemPoliciesDir?: string
}

export interface GeminiCliDriverService {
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

function isAuthRemoteError(error: unknown): boolean {
  if (error instanceof JsonRpcRemoteError && error.rpcCode === -32000) {
    return classifyProbeError(error).availability === 'auth_required'
  }
  return classifyProbeError(error).availability === 'auth_required'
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
  targetPaths: readonly string[],
): Promise<boolean> {
  if (targetPaths.length === 0) {
    return false
  }
  let canonicalWorkspace: string
  try {
    canonicalWorkspace = await fs.realpath(cwd)
  } catch {
    return false
  }
  for (const targetPath of targetPaths) {
    const canonicalTarget = await canonicalizePathWithMissingTail(cwd, targetPath)
    if (!canonicalTarget || !isWithinWritableWorkspace(canonicalWorkspace, canonicalTarget)) {
      return false
    }
  }
  return true
}

function buildRejectOutcome(rejectOnceOptionId?: string): Record<string, unknown> {
  if (rejectOnceOptionId) {
    return { outcome: 'selected', optionId: rejectOnceOptionId }
  }
  return { outcome: 'cancelled' }
}

function extractTextFromUpdate(update: Record<string, unknown>): string {
  if (isRecord(update.content) && typeof update.content.text === 'string') {
    return update.content.text
  }
  if (typeof update.text === 'string') {
    return update.text
  }
  return ''
}

export function createGeminiCliDriver(
  sink: ExternalTurnSink,
  options?: GeminiCliDriverOptions,
): GeminiCliDriverService {
  const sessions = new Map<string, SessionRuntime>()
  const interruptGraceMs = options?.interruptGraceMs ?? INTERRUPT_GRACE_MS

  async function spawnAndAttachSession(
    session: SessionRuntime,
    params: {
      cwd: string
      permissionPreset: PermissionPreset
      model?: string
      resumeSessionId?: string
    },
  ): Promise<ClientProcessState> {
    const permissionMapping = mapPermissionPreset(params.permissionPreset)

    const startAndOpen = async (authOverride?: string): Promise<ClientProcessState> => {
      const client = await GeminiAcpClient.start({
        command: options?.command,
        env: options?.env,
        cwd: params.cwd,
        approvalMode: permissionMapping.approvalMode,
        policyToml: permissionMapping.policyToml,
        model: params.model,
        authOverride,
      })

      try {
        let geminiSessionId: string
        if (params.resumeSessionId) {
          const loadResult = await client.request<AcpSessionLoadResponse>('session/load', {
            sessionId: params.resumeSessionId,
            cwd: params.cwd,
            mcpServers: [],
          })
          const returnedId = isRecord(loadResult) ? nonEmptyString(loadResult.sessionId) : undefined
          if (returnedId && returnedId !== params.resumeSessionId) {
            throw new ExternalAgentDriverError(
              'process_failed',
              `Gemini CLI returned mismatched session ID \`${returnedId}\` while loading \`${params.resumeSessionId}\``,
            )
          }
          geminiSessionId = params.resumeSessionId
        } else {
          const newResult = await client.request<AcpSessionNewResponse>('session/new', {
            cwd: params.cwd,
            mcpServers: [],
          })
          const createdId = isRecord(newResult) ? nonEmptyString(newResult.sessionId) : undefined
          if (!createdId) {
            throw new ExternalAgentDriverError(
              'process_failed',
              'Gemini CLI session/new did not return a sessionId',
            )
          }
          geminiSessionId = createdId
        }

        const state: ClientProcessState = {
          client,
          geminiSessionId,
          cwd: params.cwd,
          permissionPreset: params.permissionPreset,
          model: params.model,
        }
        client.onExit(() => {
          if (session.process === state) {
            session.process = null
          }
        })
        session.process = state
        session.lastGeminiSessionId = geminiSessionId
        return state
      } catch (error) {
        await client.close()
        throw error
      }
    }

    try {
      return await startAndOpen()
    } catch (error) {
      const envAuth = detectEnvAuthType(options?.env)
      if (params.resumeSessionId && envAuth && isAuthRemoteError(error)) {
        return await startAndOpen(envAuth)
      }
      throw error
    }
  }

  async function ensureSessionProcess(
    session: SessionRuntime,
    request: TurnRunRequest,
  ): Promise<ClientProcessState> {
    const model = nonEmptyString(request.modelId)
    const requestedResume = nonEmptyString(request.resumeToken)
    const existing = session.process

    const canReuseExisting =
      existing !== null &&
      existing.client.isAlive() &&
      existing.cwd === request.execution.cwd &&
      existing.permissionPreset === request.permissionPreset &&
      (!requestedResume || existing.geminiSessionId === requestedResume)

    if (canReuseExisting) {
      let updatedInPlace = true
      if (existing.model !== model && model !== undefined) {
        try {
          await existing.client.request('session/set_model', {
            sessionId: existing.geminiSessionId,
            modelId: model,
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
      requestedResume ?? existing?.geminiSessionId ?? session.lastGeminiSessionId ?? undefined

    if (existing) {
      if (session.process === existing) {
        session.process = null
      }
      await existing.client.close()
    }

    return await spawnAndAttachSession(session, {
      cwd: request.execution.cwd,
      permissionPreset: request.permissionPreset,
      model,
      resumeSessionId,
    })
  }

  return {
    async describe(): Promise<DescribeReply> {
      return describeDriver()
    },

    async probe(): Promise<ProbeReply> {
      const command = resolveGeminiCommand(options?.command)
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

      const probeDir = await fs.mkdtemp(path.join(os.tmpdir(), 'dim-gemini-probe-'))
      let client: GeminiAcpClient | null = null
      try {
        const permissionMapping = mapPermissionPreset('read-only')
        client = await GeminiAcpClient.start({
          command,
          env: options?.env,
          cwd: probeDir,
          approvalMode: permissionMapping.approvalMode,
          policyToml: permissionMapping.policyToml,
        })
        const cliVersion = versionCheck.version ?? nonEmptyString(client.initInfo.agentInfo?.version)
        const sessionReply = await client.request<AcpSessionNewResponse>('session/new', {
          cwd: probeDir,
          mcpServers: [],
        })
        const { models, defaultModelId } = mapGeminiModels(
          sessionReply?.models?.availableModels,
          sessionReply?.models?.currentModelId,
        )
        return {
          availability: 'ready',
          ...(cliVersion ? { cliVersion } : {}),
          ...(models.length > 0 ? { models } : {}),
          ...(defaultModelId ? { defaultModelId } : {}),
        }
      } catch (error) {
        const classified = classifyProbeError(error)
        const cliVersion =
          versionCheck.version ?? nonEmptyString(client?.initInfo.agentInfo?.version)
        return {
          availability: classified.availability,
          ...(cliVersion ? { cliVersion } : {}),
          detail: classified.detail,
        }
      } finally {
        if (client) {
          await client.close()
        }
        await fs.rm(probeDir, { recursive: true, force: true }).catch(() => {})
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
          lastGeminiSessionId: null,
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

      const requestedResume = nonEmptyString(request.resumeToken)
      let cancelled = false
      let finished = false
      let phase: 'idle' | 'active' = 'idle'
      let activeGeminiSessionId: string | null =
        requestedResume ?? session.process?.geminiSessionId ?? session.lastGeminiSessionId ?? null
      let proc: ClientProcessState | null = null
      let cancelSent = false
      let cancelForceTimer: NodeJS.Timeout | undefined

      let resolveSettled!: () => void
      const settled = new Promise<void>(resolve => {
        resolveSettled = resolve
      })

      let resolveAbort!: (outcome: { kind: 'cancelled' } | { kind: 'failed'; error: Error }) => void
      const abortSignalPromise = new Promise<
        { kind: 'cancelled' } | { kind: 'failed'; error: Error }
      >(resolve => {
        resolveAbort = resolve
      })

      let pendingThinking = ''
      let pendingText = ''
      let thinkingPartSeq = 1
      let textPartSeq = 1
      const trackedTools = new Map<string, TrackedToolCall>()
      const denialReasons = new Map<string, string>()
      const pendingDenials: PendingDenialFeedback[] = []
      const committedToolIds = new Set<string>()
      const committedCallIds = new Set<string>()
      let commitQueue: Promise<void> = Promise.resolve()
      let commitFailure: Error | null = null
      let fatalError: Error | null = null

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

      const flushBufferedText = () => {
        const facts: ExternalStepFact[] = []
        if (pendingThinking.length > 0) {
          facts.push({ kind: 'thinking', delta: pendingThinking })
          pendingThinking = ''
          thinkingPartSeq += 1
        }
        if (pendingText.length > 0) {
          facts.push({ kind: 'text', delta: pendingText })
          pendingText = ''
          textPartSeq += 1
        }
        if (facts.length > 0) {
          enqueueCommit(facts)
        }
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

      const detachTaintedProcess = () => {
        if (proc) {
          const closingProc = proc
          if (session.process === closingProc) {
            session.process = null
          }
          void closingProc.client.close()
        }
      }

      const triggerFatal = (error: unknown) => {
        if (fatalError || finished) {
          return
        }
        fatalError = mapGeminiErrorToDriverError(error)
        resolveAbort({ kind: 'failed', error: fatalError })
      }

      const triggerCancel = () => {
        if (cancelled) {
          return
        }
        cancelled = true
        if (finished) {
          return
        }
        if (
          proc &&
          proc.client.isAlive() &&
          phase === 'active' &&
          activeGeminiSessionId &&
          !cancelSent
        ) {
          cancelSent = true
          proc.client.notify('session/cancel', { sessionId: activeGeminiSessionId })
        }
        cancelForceTimer = setTimeout(() => {
          if (finished) {
            return
          }
          detachTaintedProcess()
          resolveAbort({ kind: 'cancelled' })
        }, interruptGraceMs)
        cancelForceTimer.unref()
      }

      session.activeTurn = {
        cancel: triggerCancel,
        settled,
      }

      if (typeof onCancel === 'function') {
        Promise.resolve()
          .then(() => onCancel())
          .then(
            () => {
              if (!finished) {
                triggerCancel()
              }
            },
            () => {},
          )
      }

      const unsubscribers: (() => void)[] = []

      try {
        if (isBoundedPermissionPreset(request.permissionPreset)) {
          await assertBoundedPolicyEnforceable(
            request.permissionPreset,
            options?.systemPoliciesDir,
          )
        }
        proc = await ensureSessionProcess(session, request)
        activeGeminiSessionId = proc.geminiSessionId

        if (cancelled) {
          return {
            outcome: 'cancelled',
            resumeToken: activeGeminiSessionId,
          }
        }

        const activeProc = proc
        const activeClient = activeProc.client

        const checkSessionIdentity = (incomingSessionId: unknown): boolean => {
          const sid = nonEmptyString(incomingSessionId)
          if (sid && activeGeminiSessionId && sid !== activeGeminiSessionId) {
            detachTaintedProcess()
            triggerFatal(
              new ExternalAgentDriverError(
                'process_failed',
                `Gemini CLI switched session identity from \`${activeGeminiSessionId}\` to \`${sid}\``,
              ),
            )
            return false
          }
          return true
        }

        const commitTerminalTool = (toolCallId: string, update: AcpToolCallInfo) => {
          if (committedToolIds.has(toolCallId)) {
            return
          }
          committedToolIds.add(toolCallId)
          flushBufferedText()
          const tracked = trackedTools.get(toolCallId)
          trackedTools.delete(toolCallId)
          const name = tracked?.name ?? extractToolName(update)
          const input = tracked?.input ?? buildToolInput(update, name, { includeContent: false })
          const denialReason = denialReasons.get(toolCallId)
          denialReasons.delete(toolCallId)
          const rawText = extractToolContentText(update.content)
          if (denialReason) {
            for (const entry of pendingDenials) {
              if (entry.toolCallId === toolCallId && rawText.includes(entry.reason)) {
                entry.forwardedNatively = true
              }
            }
          }
          const facts = buildToolStepFacts({
            callId: uniqueCallId(toolCallId),
            name,
            input,
            rawContent: update.content,
            isError: update.status === 'failed',
            denialReason,
          })
          enqueueCommit(facts)
        }

        const handleNotification = (method: string, params: unknown) => {
          if (finished || phase !== 'active' || method !== 'session/update' || !isRecord(params)) {
            return
          }
          if (!checkSessionIdentity(params.sessionId)) {
            return
          }
          if (!isRecord(params.update)) {
            return
          }
          const update = params.update
          const kind = nonEmptyString(update.sessionUpdate)
          if (!kind) {
            return
          }

          if (kind === 'session_reset' || kind === 'conversation_reset') {
            detachTaintedProcess()
            triggerFatal(
              new ExternalAgentDriverError(
                'unsupported',
                'Gemini CLI attempted to reset the external session, which is managed by Dim',
              ),
            )
            return
          }

          if (kind === 'agent_thought_chunk') {
            const text = extractTextFromUpdate(update)
            if (text) {
              pendingThinking += text
              emitProgressSafe('thinking', `thinking-${thinkingPartSeq}`, text)
            }
            return
          }

          if (kind === 'agent_message_chunk') {
            const meta = isRecord(update._meta) ? update._meta : null
            if (meta?.reset === true && pendingText.length > 0) {
              pendingText = ''
              textPartSeq += 1
            }
            const text = extractTextFromUpdate(update)
            if (text) {
              pendingText += text
              emitProgressSafe('text', `text-${textPartSeq}`, text)
            }
            return
          }

          if (kind === 'tool_call' || kind === 'tool_call_update') {
            const info = update as AcpToolCallInfo
            const toolCallId = nonEmptyString(info.toolCallId)
            if (!toolCallId) {
              return
            }
            const status = nonEmptyString(info.status)
            const name = extractToolName(info)
            const includeContent = kind === 'tool_call'
            const existingTool = trackedTools.get(toolCallId)
            if (!existingTool) {
              trackedTools.set(toolCallId, {
                callId: toolCallId,
                name,
                input: buildToolInput(info, name, { includeContent }),
              })
            } else {
              const mergedInput = {
                ...existingTool.input,
                ...buildToolInput(info, existingTool.name, { includeContent }),
              }
              existingTool.input = mergedInput
            }

            if (status === 'completed' || status === 'failed') {
              commitTerminalTool(toolCallId, info)
            } else if (kind === 'tool_call_update') {
              const progressText = extractToolContentText(info.content)
              if (progressText) {
                emitProgressSafe('tool_output', toolCallId, progressText, toolCallId)
              }
            }
          }
        }

        const handleServerRequest = async (
          id: string | number,
          method: string,
          rawParams: unknown,
        ) => {
          if (finished || phase !== 'active') {
            if (method === 'session/request_permission') {
              activeClient.respond(id, { outcome: { outcome: 'cancelled' } })
            } else {
              activeClient.respondError(id, -32000, 'Turn is not active')
            }
            return
          }
          if (method !== 'session/request_permission') {
            activeClient.respondError(id, -32601, `Unsupported client request \`${method}\``)
            return
          }
          if (isRecord(rawParams) && !checkSessionIdentity(rawParams.sessionId)) {
            activeClient.respond(id, { outcome: { outcome: 'cancelled' } })
            return
          }
          if (cancelled) {
            activeClient.respond(id, { outcome: { outcome: 'cancelled' } })
            return
          }

          const mapped = mapPermissionRequest(rawParams)
          if (mapped.kind === 'decline') {
            if (mapped.toolCallId) {
              denialReasons.set(mapped.toolCallId, mapped.reason)
            }
            activeClient.respond(id, {
              outcome: buildRejectOutcome(mapped.rejectOnceOptionId),
            })
            return
          }

          if (!trackedTools.has(mapped.toolCallId)) {
            trackedTools.set(mapped.toolCallId, {
              callId: mapped.toolCallId,
              name: mapped.toolName,
              input: mapped.call.input,
            })
          }

          if (
            request.permissionPreset === 'read-only' &&
            isFileWriteTool(mapped.toolName, mapped.toolKind)
          ) {
            const reason = 'File writes are not allowed in read-only mode'
            denialReasons.set(mapped.toolCallId, reason)
            activeClient.respond(id, {
              outcome: buildRejectOutcome(mapped.rejectOnceOptionId),
              _meta: { reason },
            })
            return
          }

          if (
            (request.permissionPreset === 'workspace-write' ||
              request.permissionPreset === 'auto-review') &&
            isFileWriteTool(mapped.toolName, mapped.toolKind)
          ) {
            const allowedInWorkspace = await canAutoAllowWorkspaceWrite(
              request.execution.cwd,
              mapped.targetPaths,
            )
            if (finished) {
              return
            }
            if (cancelled) {
              activeClient.respond(id, { outcome: { outcome: 'cancelled' } })
              return
            }
            if (allowedInWorkspace) {
              activeClient.respond(id, {
                outcome: { outcome: 'selected', optionId: mapped.allowOnceOptionId },
              })
              return
            }
          }

          if (request.permissionPreset === 'full-access') {
            activeClient.respond(id, {
              outcome: { outcome: 'selected', optionId: mapped.allowOnceOptionId },
            })
            return
          }

          try {
            flushBufferedText()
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
              activeClient.respond(id, { outcome: { outcome: 'cancelled' } })
              return
            }
            if (reply.decision === 'allow') {
              activeClient.respond(id, {
                outcome: { outcome: 'selected', optionId: mapped.allowOnceOptionId },
              })
              return
            }
            const denyReason = nonEmptyString(reply.reason)
            denialReasons.set(mapped.toolCallId, denyReason ?? 'Denied by user')
            if (denyReason) {
              pendingDenials.push({
                toolCallId: mapped.toolCallId,
                summary: mapped.summary,
                reason: denyReason,
                forwardedNatively: false,
              })
            }
            activeClient.respond(id, {
              outcome: buildRejectOutcome(mapped.rejectOnceOptionId),
              ...(denyReason ? { _meta: { reason: denyReason } } : {}),
            })
          } catch (error) {
            activeClient.respond(id, { outcome: { outcome: 'cancelled' } })
            if (!isTurnInactiveError(error) && !cancelled) {
              triggerFatal(error)
            }
          }
        }

        unsubscribers.push(activeClient.onNotification(handleNotification))
        unsubscribers.push(activeClient.onServerRequest(handleServerRequest))
        unsubscribers.push(
          activeClient.onExit(info => {
            if (finished) {
              return
            }
            if (cancelled) {
              resolveAbort({ kind: 'cancelled' })
              return
            }
            const detail = info.stderr || `exit code ${info.code ?? 'unknown'}`
            triggerFatal(
              new ExternalAgentDriverError(
                'process_failed',
                `Gemini CLI terminated unexpectedly during turn: ${detail}`,
              ),
            )
          }),
        )

        const runPromptRound = async (promptBlocks: AcpPromptBlock[]): Promise<AcpPromptResponse> => {
          const promptPromise = activeClient.request<AcpPromptResponse>(
            'session/prompt',
            {
              sessionId: activeGeminiSessionId,
              prompt: promptBlocks,
            },
            0,
          )
          const raced = await Promise.race([
            promptPromise.then(
              value => ({ kind: 'prompt' as const, value }),
              error => ({ kind: 'prompt_error' as const, error }),
            ),
            abortSignalPromise,
          ])
          if (raced.kind === 'cancelled') {
            return { stopReason: 'cancelled' }
          }
          if (raced.kind === 'failed') {
            throw raced.error
          }
          if (raced.kind === 'prompt_error') {
            if (cancelled) {
              return { stopReason: 'cancelled' }
            }
            throw raced.error
          }
          return raced.value
        }

        phase = 'active'
        let nextPrompt: AcpPromptBlock[] = mappedInput
        let feedbackRounds = 0

        while (true) {
          const response = await runPromptRound(nextPrompt)
          if (isRecord(response) && !checkSessionIdentity(response.sessionId)) {
            throw fatalError ?? new ExternalAgentDriverError('process_failed', 'Session mismatch')
          }

          flushBufferedText()
          const usage = mapTurnUsage(response?.usage)
          if (usage) {
            enqueueCommit([{ kind: 'model_usage', usage }])
          }

          await commitQueue
          if (commitFailure) {
            throw commitFailure
          }
          if (fatalError) {
            throw fatalError
          }
          if (cancelled || response?.stopReason === 'cancelled') {
            return {
              outcome: 'cancelled',
              resumeToken: activeGeminiSessionId,
            }
          }

          const unforwardedDenials = pendingDenials.filter(entry => !entry.forwardedNatively)
          pendingDenials.length = 0
          if (
            unforwardedDenials.length > 0 &&
            feedbackRounds < MAX_DENIAL_FEEDBACK_ROUNDS &&
            activeClient.isAlive()
          ) {
            feedbackRounds += 1
            nextPrompt = [{ type: 'text', text: formatDenialFeedback(unforwardedDenials) }]
            continue
          }

          return {
            outcome: 'completed',
            resumeToken: activeGeminiSessionId,
          }
        }
      } catch (error) {
        if (cancelled) {
          return {
            outcome: 'cancelled',
            ...(activeGeminiSessionId ? { resumeToken: activeGeminiSessionId } : {}),
          }
        }
        throw mapGeminiErrorToDriverError(error)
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
      if (
        !isRecord(request) ||
        typeof request.sessionId !== 'string' ||
        request.sessionId.trim().length === 0
      ) {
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
        `Gemini CLI driver does not expose config domain \`${domain}\``,
      )
    },

    async configPatch(request: ConfigPatchRequest): Promise<never> {
      const domain = isRecord(request) && typeof request.domain === 'string' ? request.domain : ''
      throw new ExternalAgentDriverError(
        'unsupported',
        `Gemini CLI driver does not expose config domain \`${domain}\``,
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
