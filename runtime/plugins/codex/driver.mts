import {
  CodexAppServerClient,
  readCliVersion,
  resolveCodexCommand,
} from './codex-client.mts'
import {
  classifyProbeError,
  describeDriver,
  extractAgentMessageText,
  extractReasoningText,
  formatDenialSteerText,
  isRecord,
  mapApprovalRequest,
  mapCodexErrorToDriverError,
  mapCodexModels,
  mapGrantedPermissions,
  mapPermissionPreset,
  mapQuestionItems,
  mapQuestionReply,
  mapTokenUsageDelta,
  mapToolItemFacts,
  mapUserInput,
  validateTurnRequest,
} from './protocol.mts'
import {
  ExternalAgentDriverError,
  type CodexModel,
  type CodexThreadItemBase,
  type CodexTokenUsageBreakdown,
  type CodexUserInputQuestion,
  type ConfigListRequest,
  type ConfigPatchRequest,
  type DescribeReply,
  type DescribeRequest,
  type ExternalStepFact,
  type ExternalTurnSink,
  type ProbeReply,
  type ProbeRequest,
  type SessionCloseReply,
  type SessionCloseRequest,
  type TurnRunReply,
  type TurnRunRequest,
} from './types.mts'

const INTERRUPT_GRACE_MS = 5_000
const MAX_MODEL_LIST_PAGES = 20

interface ActiveTurnControl {
  cancel: () => void
  settled: Promise<void>
}

interface SessionRuntime {
  client: CodexAppServerClient | null
  threadId: string | null
  activeTurn: ActiveTurnControl | null
  lastTokenUsageTotal: CodexTokenUsageBreakdown | null
  closing: boolean
}

export interface CodexDriverOptions {
  command?: string
  env?: NodeJS.ProcessEnv
  interruptGraceMs?: number
}

export interface CodexDriverService {
  describe(request?: DescribeRequest): Promise<DescribeReply>
  probe(request?: ProbeRequest): Promise<ProbeReply>
  turnRun(request: TurnRunRequest, onCancel?: () => Promise<void>): Promise<TurnRunReply>
  sessionClose(request: SessionCloseRequest): Promise<SessionCloseReply>
  configList(request: ConfigListRequest): Promise<never>
  configPatch(request: ConfigPatchRequest): Promise<never>
  dispose(): Promise<void>
}

function isTurnInactiveError(error: unknown): boolean {
  if (!isRecord(error)) {
    return false
  }
  return error.code === 'turn_inactive'
}

export function createCodexDriver(
  sink: ExternalTurnSink,
  options?: CodexDriverOptions,
): CodexDriverService {
  const sessions = new Map<string, SessionRuntime>()
  const interruptGraceMs = options?.interruptGraceMs ?? INTERRUPT_GRACE_MS

  async function listModels(client: CodexAppServerClient): Promise<CodexModel[]> {
    const models: CodexModel[] = []
    let cursor: string | null = null
    for (let page = 0; page < MAX_MODEL_LIST_PAGES; page += 1) {
      const response = await client.request<{
        data?: CodexModel[]
        nextCursor?: string | null
      }>('model/list', {
        includeHidden: false,
        ...(cursor ? { cursor } : {}),
      })
      if (Array.isArray(response?.data)) {
        models.push(...response.data)
      }
      cursor = typeof response?.nextCursor === 'string' && response.nextCursor.length > 0
        ? response.nextCursor
        : null
      if (!cursor) {
        break
      }
    }
    return models
  }

  async function ensureSessionClient(
    session: SessionRuntime,
    cwd: string,
  ): Promise<CodexAppServerClient> {
    if (session.client && session.client.isAlive()) {
      return session.client
    }
    const client = await CodexAppServerClient.start({
      command: options?.command,
      env: options?.env,
      cwd,
    })
    session.client = client
    return client
  }

  async function ensureThread(
    session: SessionRuntime,
    client: CodexAppServerClient,
    request: TurnRunRequest,
    permissions: ReturnType<typeof mapPermissionPreset>,
  ): Promise<string> {
    const requestedResume =
      typeof request.resumeToken === 'string' && request.resumeToken.trim().length > 0
        ? request.resumeToken.trim()
        : undefined
    const model =
      typeof request.modelId === 'string' && request.modelId.trim().length > 0
        ? request.modelId.trim()
        : undefined

    if (requestedResume) {
      if (session.threadId === requestedResume && client.isAlive()) {
        return requestedResume
      }
      const resumed = await client.request<{ thread?: { id?: string } }>('thread/resume', {
        threadId: requestedResume,
        cwd: request.execution.cwd,
        approvalPolicy: permissions.approvalPolicy,
        approvalsReviewer: permissions.approvalsReviewer,
        sandbox: permissions.sandbox,
        excludeTurns: true,
        ...(model ? { model } : {}),
      })
      const threadId = resumed?.thread?.id ?? requestedResume
      session.threadId = threadId
      session.lastTokenUsageTotal = null
      return threadId
    }

    if (session.threadId && client.isAlive()) {
      return session.threadId
    }

    const started = await client.request<{ thread?: { id?: string } }>('thread/start', {
      cwd: request.execution.cwd,
      approvalPolicy: permissions.approvalPolicy,
      approvalsReviewer: permissions.approvalsReviewer,
      sandbox: permissions.sandbox,
      ...(model ? { model } : {}),
    })
    const threadId = started?.thread?.id
    if (typeof threadId !== 'string' || threadId.length === 0) {
      throw new ExternalAgentDriverError(
        'process_failed',
        'Codex app-server thread/start did not return a thread id',
      )
    }
    session.threadId = threadId
    session.lastTokenUsageTotal = null
    return threadId
  }

  return {
    async describe(): Promise<DescribeReply> {
      return describeDriver()
    },

    async probe(): Promise<ProbeReply> {
      const command = resolveCodexCommand(options?.command)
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

      let client: CodexAppServerClient | null = null
      try {
        client = await CodexAppServerClient.start({
          command,
          env: options?.env,
        })
        const accountResponse = await client.request<{
          account?: unknown
          requiresOpenaiAuth?: boolean
        }>('account/read', { refreshToken: false })

        if (accountResponse?.requiresOpenaiAuth === true && accountResponse.account === null) {
          return {
            availability: 'auth_required',
            ...(versionCheck.version ? { cliVersion: versionCheck.version } : {}),
            detail: 'Codex CLI is not signed in; run `codex login`.',
          }
        }

        const rawModels = await listModels(client)
        const { models, defaultModelId } = mapCodexModels(rawModels)
        return {
          availability: 'ready',
          ...(versionCheck.version ? { cliVersion: versionCheck.version } : {}),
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
      const permissions = mapPermissionPreset(request.permissionPreset, request.execution.cwd)

      let session = sessions.get(request.sessionId)
      if (!session) {
        session = {
          client: null,
          threadId: null,
          activeTurn: null,
          lastTokenUsageTotal: null,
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

      let cancelled = false
      let finished = false
      let codexTurnId: string | null = null
      let activeThreadId: string | null = session.threadId ?? request.resumeToken ?? null
      let client: CodexAppServerClient | null = null
      let cancelInterruptSent = false
      let cancelForceTimer: NodeJS.Timeout | undefined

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

      const startedItems = new Map<string, CodexThreadItemBase>()
      const denialReasons = new Map<string, string>()
      const reasoningDeltas = new Map<string, string>()
      const textDeltas = new Map<string, string>()
      const toolOutputDeltas = new Map<string, string>()
      const committedCallIds = new Set<string>()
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
            commitFailure =
              error instanceof Error ? error : new Error(String(error))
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

      const triggerInterrupt = () => {
        if (cancelled) {
          return
        }
        cancelled = true
        if (finished) {
          return
        }
        if (client && client.isAlive() && activeThreadId && codexTurnId && !cancelInterruptSent) {
          cancelInterruptSent = true
          client
            .request('turn/interrupt', {
              threadId: activeThreadId,
              turnId: codexTurnId,
            })
            .catch(() => {})
        }
        cancelForceTimer = setTimeout(() => {
          if (finished) {
            return
          }
          if (client) {
            void client.close()
          }
          finishWith({
            outcome: 'cancelled',
            ...(activeThreadId ? { resumeToken: activeThreadId } : {}),
          })
        }, interruptGraceMs)
        cancelForceTimer.unref()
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
        rejectTurn(mapCodexErrorToDriverError(error))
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
        client = await ensureSessionClient(session, request.execution.cwd)
        if (cancelled) {
          return {
            outcome: 'cancelled',
            ...(activeThreadId ? { resumeToken: activeThreadId } : {}),
          }
        }

        activeThreadId = await ensureThread(session, client, request, permissions)
        if (cancelled) {
          return {
            outcome: 'cancelled',
            resumeToken: activeThreadId,
          }
        }

        const activeClient = client

        unsubscribers.push(
          activeClient.onExit(info => {
            if (finished) {
              return
            }
            if (cancelled) {
              finishWith({
                outcome: 'cancelled',
                ...(activeThreadId ? { resumeToken: activeThreadId } : {}),
              })
              return
            }
            const detail = info.stderr || `exit code ${info.code ?? 'unknown'}`
            failWith(
              new ExternalAgentDriverError(
                'process_failed',
                `Codex app-server terminated unexpectedly during turn: ${detail}`,
              ),
            )
          }),
        )

        unsubscribers.push(
          activeClient.onNotification((method, rawParams) => {
            if (finished || !isRecord(rawParams)) {
              return
            }
            if (
              typeof rawParams.threadId === 'string' &&
              activeThreadId &&
              rawParams.threadId !== activeThreadId
            ) {
              return
            }
            if (
              typeof rawParams.turnId === 'string' &&
              codexTurnId &&
              rawParams.turnId !== codexTurnId
            ) {
              return
            }

            switch (method) {
              case 'turn/started': {
                if (isRecord(rawParams.turn) && typeof rawParams.turn.id === 'string') {
                  codexTurnId = rawParams.turn.id
                }
                break
              }
              case 'item/started': {
                if (isRecord(rawParams.item) && typeof rawParams.item.id === 'string') {
                  startedItems.set(rawParams.item.id, rawParams.item as CodexThreadItemBase)
                }
                break
              }
              case 'item/reasoning/summaryTextDelta':
              case 'item/reasoning/textDelta': {
                const itemId = typeof rawParams.itemId === 'string' ? rawParams.itemId : 'reasoning'
                const delta = typeof rawParams.delta === 'string' ? rawParams.delta : ''
                if (delta) {
                  reasoningDeltas.set(itemId, (reasoningDeltas.get(itemId) ?? '') + delta)
                  emitProgressSafe('thinking', itemId, delta)
                }
                break
              }
              case 'item/agentMessage/delta': {
                const itemId = typeof rawParams.itemId === 'string' ? rawParams.itemId : 'message'
                const delta = typeof rawParams.delta === 'string' ? rawParams.delta : ''
                if (delta) {
                  textDeltas.set(itemId, (textDeltas.get(itemId) ?? '') + delta)
                  emitProgressSafe('text', itemId, delta)
                }
                break
              }
              case 'item/commandExecution/outputDelta':
              case 'item/fileChange/outputDelta': {
                const itemId = typeof rawParams.itemId === 'string' ? rawParams.itemId : 'tool'
                const delta = typeof rawParams.delta === 'string' ? rawParams.delta : ''
                if (delta) {
                  toolOutputDeltas.set(itemId, (toolOutputDeltas.get(itemId) ?? '') + delta)
                  emitProgressSafe('tool_output', itemId, delta, itemId)
                }
                break
              }
              case 'item/completed': {
                if (!isRecord(rawParams.item) || typeof rawParams.item.type !== 'string') {
                  break
                }
                const item = rawParams.item as CodexThreadItemBase
                const itemId = typeof item.id === 'string' ? item.id : ''
                if (item.type === 'reasoning') {
                  const text = extractReasoningText(item, reasoningDeltas.get(itemId))
                  if (text.length > 0) {
                    enqueueCommit([{ kind: 'thinking', delta: text }])
                  }
                } else if (item.type === 'agentMessage') {
                  const text = extractAgentMessageText(item, textDeltas.get(itemId))
                  if (text.length > 0) {
                    enqueueCommit([{ kind: 'text', delta: text }])
                  }
                } else if (item.type === 'plan') {
                  if (typeof item.text === 'string' && item.text.length > 0) {
                    enqueueCommit([{ kind: 'thinking', delta: item.text }])
                  }
                } else {
                  const facts = mapToolItemFacts(
                    item,
                    uniqueCallId(itemId || item.type),
                    denialReasons.get(itemId),
                    toolOutputDeltas.get(itemId),
                  )
                  if (facts) {
                    enqueueCommit(facts)
                  }
                }
                if (itemId) {
                  startedItems.delete(itemId)
                  reasoningDeltas.delete(itemId)
                  textDeltas.delete(itemId)
                  toolOutputDeltas.delete(itemId)
                }
                break
              }
              case 'thread/tokenUsage/updated': {
                const tokenUsage = rawParams.tokenUsage
                if (!isRecord(tokenUsage) || !isRecord(tokenUsage.total)) {
                  break
                }
                const { usage, nextTotal } = mapTokenUsageDelta(
                  tokenUsage.total as unknown as CodexTokenUsageBreakdown,
                  isRecord(tokenUsage.last)
                    ? (tokenUsage.last as unknown as CodexTokenUsageBreakdown)
                    : undefined,
                  session.lastTokenUsageTotal,
                )
                session.lastTokenUsageTotal = nextTotal
                if (usage) {
                  enqueueCommit([{ kind: 'model_usage', usage }])
                }
                break
              }
              case 'turn/completed': {
                const turn = isRecord(rawParams.turn) ? rawParams.turn : {}
                const status = typeof turn.status === 'string' ? turn.status : 'completed'
                void commitQueue.then(() => {
                  if (commitFailure) {
                    failWith(commitFailure)
                    return
                  }
                  if (status === 'interrupted' || cancelled) {
                    finishWith({
                      outcome: 'cancelled',
                      ...(activeThreadId ? { resumeToken: activeThreadId } : {}),
                    })
                    return
                  }
                  if (status === 'failed') {
                    const turnError = isRecord(turn.error) ? turn.error : null
                    const message =
                      turnError && typeof turnError.message === 'string'
                        ? turnError.message
                        : 'Codex turn failed'
                    failWith(new Error(message))
                    return
                  }
                  finishWith({
                    outcome: 'completed',
                    ...(activeThreadId ? { resumeToken: activeThreadId } : {}),
                  })
                })
                break
              }
              default:
                break
            }
          }),
        )

        unsubscribers.push(
          activeClient.onServerRequest(async (id, method, rawParams) => {
            if (finished) {
              activeClient.respondError(id, -32000, 'Turn is no longer active')
              return
            }
            const params = isRecord(rawParams) ? rawParams : {}
            if (
              typeof params.threadId === 'string' &&
              activeThreadId &&
              params.threadId !== activeThreadId
            ) {
              return
            }

            if (
              method === 'item/commandExecution/requestApproval' ||
              method === 'item/fileChange/requestApproval' ||
              method === 'item/permissions/requestApproval' ||
              method === 'execCommandApproval' ||
              method === 'applyPatchApproval'
            ) {
              const itemId = typeof params.itemId === 'string' ? params.itemId : undefined
              const mapped = mapApprovalRequest(
                method,
                params,
                itemId ? startedItems.get(itemId) : undefined,
              )
              try {
                await commitQueue
                const reply = await sink.requestApproval({
                  turnId: request.turnId,
                  call: mapped.call,
                  reason: mapped.reason,
                  env: request.execution.env,
                })
                const allow = reply.decision === 'allow'
                const denyReason =
                  !allow && typeof reply.reason === 'string' && reply.reason.trim().length > 0
                    ? reply.reason.trim()
                    : undefined

                if (denyReason && mapped.itemId) {
                  denialReasons.set(mapped.itemId, denyReason)
                }

                if (method === 'item/permissions/requestApproval') {
                  activeClient.respond(id, {
                    permissions: allow ? mapGrantedPermissions(params.permissions) : {},
                    scope: 'turn',
                  })
                } else if (method === 'execCommandApproval' || method === 'applyPatchApproval') {
                  activeClient.respond(id, {
                    decision: allow
                      ? 'approved'
                      : { denied: { rejection: denyReason ?? 'Denied by user' } },
                  })
                } else {
                  activeClient.respond(id, { decision: allow ? 'accept' : 'decline' })
                }

                if (
                  denyReason &&
                  activeThreadId &&
                  codexTurnId &&
                  method !== 'execCommandApproval' &&
                  method !== 'applyPatchApproval' &&
                  !finished &&
                  !cancelled
                ) {
                  await activeClient
                    .request('turn/steer', {
                      threadId: activeThreadId,
                      expectedTurnId: codexTurnId,
                      input: [
                        {
                          type: 'text',
                          text: formatDenialSteerText(mapped.summary, denyReason),
                          text_elements: [],
                        },
                      ],
                    })
                    .catch(() => {})
                }
              } catch (error) {
                if (method === 'item/permissions/requestApproval') {
                  activeClient.respond(id, { permissions: {}, scope: 'turn' })
                } else if (method === 'execCommandApproval' || method === 'applyPatchApproval') {
                  activeClient.respond(id, { decision: 'abort' })
                } else {
                  activeClient.respond(id, { decision: 'cancel' })
                }
                if (!isTurnInactiveError(error) && !cancelled) {
                  failWith(error)
                }
              }
              return
            }

            if (method === 'item/tool/requestUserInput') {
              const rawQuestions = Array.isArray(params.questions)
                ? (params.questions as CodexUserInputQuestion[])
                : []
              const questions = mapQuestionItems(rawQuestions)
              if (questions.length === 0) {
                activeClient.respond(id, { answers: {} })
                return
              }
              try {
                await commitQueue
                const reply = await sink.requestQuestion({
                  turnId: request.turnId,
                  questions,
                })
                activeClient.respond(id, mapQuestionReply(reply))
              } catch (error) {
                activeClient.respond(id, { answers: {} })
                if (!isTurnInactiveError(error) && !cancelled) {
                  failWith(error)
                }
              }
              return
            }

            if (method === 'mcpServer/elicitation/request') {
              activeClient.respond(id, {
                action: 'decline',
                content: null,
                _meta: null,
              })
              return
            }

            activeClient.respondError(id, -32601, `Unsupported server request \`${method}\``)
          }),
        )

        const model =
          typeof request.modelId === 'string' && request.modelId.trim().length > 0
            ? request.modelId.trim()
            : undefined
        const effort =
          typeof request.reasoningEffort === 'string' && request.reasoningEffort.trim().length > 0
            ? request.reasoningEffort.trim()
            : undefined

        const startedTurn = await activeClient.request<{ turn?: { id?: string } }>('turn/start', {
          threadId: activeThreadId,
          cwd: request.execution.cwd,
          approvalPolicy: permissions.approvalPolicy,
          approvalsReviewer: permissions.approvalsReviewer,
          sandboxPolicy: permissions.sandboxPolicy,
          input: mappedInput,
          ...(model ? { model } : {}),
          ...(effort ? { effort } : {}),
        })

        if (typeof startedTurn?.turn?.id === 'string') {
          codexTurnId = startedTurn.turn.id
        }

        if (cancelled && codexTurnId && !cancelInterruptSent && activeClient.isAlive()) {
          cancelInterruptSent = true
          activeClient
            .request('turn/interrupt', {
              threadId: activeThreadId,
              turnId: codexTurnId,
            })
            .catch(() => {})
        }

        return await turnDone
      } catch (error) {
        if (cancelled) {
          return {
            outcome: 'cancelled',
            ...(activeThreadId ? { resumeToken: activeThreadId } : {}),
          }
        }
        throw mapCodexErrorToDriverError(error)
      } finally {
        finished = true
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
      const client = session.client
      session.client = null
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
        `Codex CLI driver does not expose config domain \`${domain}\``,
      )
    },

    async configPatch(request: ConfigPatchRequest): Promise<never> {
      const domain = isRecord(request) && typeof request.domain === 'string' ? request.domain : ''
      throw new ExternalAgentDriverError(
        'unsupported',
        `Codex CLI driver does not expose config domain \`${domain}\``,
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
          if (session.client) {
            const client = session.client
            session.client = null
            await client.close()
          }
        }),
      )
    },
  }
}
