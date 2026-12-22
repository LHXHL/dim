import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import fs from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import codexPlugin from './plugins/codex/index.mts'
import { CodexAppServerClient } from './plugins/codex/codex-client.mts'
import { createCodexDriver } from './plugins/codex/driver.mts'
import {
  DRIVER_ID,
  PROTOCOL_VERSION,
  SERVICE_NAME,
  describeDriver,
  mapApprovalRequest,
  mapPermissionPreset,
  mapQuestionItems,
  mapQuestionReply,
  mapTokenUsageDelta,
  mapUserInput,
  parseCliVersion,
  validateTurnRequest,
} from './plugins/codex/protocol.mts'

const pluginDir = path.join(import.meta.dirname, 'plugins', 'codex')
const manifest = JSON.parse(readFileSync(path.join(pluginDir, 'dim-plugin.json'), 'utf8'))

async function withTempDir(fn) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'dim-codex-driver-test-'))
  try {
    return await fn(dir)
  } finally {
    await fs.rm(dir, { recursive: true, force: true })
  }
}

async function writeFakeCodex(dir, scenario) {
  const scriptPath = path.join(dir, 'fake-codex.mjs')
  const statePath = path.join(dir, 'fake-codex-state.json')
  const scenarioJson = JSON.stringify(scenario)
  const code = `#!/usr/bin/env node
import fs from 'node:fs'

const scenario = ${scenarioJson}
const statePath = ${JSON.stringify(statePath)}

function record(entry) {
  let log = []
  try {
    log = JSON.parse(fs.readFileSync(statePath, 'utf8'))
  } catch {}
  log.push({ pid: process.pid, ...entry })
  fs.writeFileSync(statePath, JSON.stringify(log, null, 2))
}

if (process.argv.includes('--version')) {
  if (scenario.versionExitCode && scenario.versionExitCode !== 0) {
    process.stderr.write(scenario.versionStderr ?? 'broken binary\\n')
    process.exit(scenario.versionExitCode)
  }
  process.stdout.write((scenario.versionOutput ?? 'codex-cli 0.179.0') + '\\n')
  process.exit(0)
}

let buffer = ''
let nextServerReqId = 9000
const pendingServerReqs = new Map()
let activeThreadId = scenario.threadId ?? 'thread-fake-1'
let activeTurnId = 'turn-fake-1'
let turnCount = 0
let lastSteer = null
let activeCancelTimer = null

const send = obj => {
  process.stdout.write(JSON.stringify(obj) + '\\n')
}

const sendServerRequest = (method, params) => new Promise((resolve, reject) => {
  const id = nextServerReqId++
  pendingServerReqs.set(id, { resolve, reject })
  send({ id, method, params })
})

async function runTurn(params) {
  turnCount += 1
  activeTurnId = 'turn-fake-' + turnCount
  record({ event: 'turn/start', params })
  send({
    method: 'turn/started',
    params: {
      threadId: activeThreadId,
      turn: { id: activeTurnId, status: 'inProgress' },
    },
  })

  if (scenario.mode === 'restart_lifecycle') {
    const promptText = params.input.map(i => i.text ?? '').join(' ')
    if (promptText.includes('CRASH_NOW')) {
      process.stderr.write('simulated crash on turn\\n')
      process.exit(2)
    }
    if (promptText.includes('IGNORE_INTERRUPT')) {
      send({
        method: 'item/agentMessage/delta',
        params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'msg-hang', delta: 'hanging' },
      })
      activeCancelTimer = setTimeout(() => {}, 30_000)
      return
    }
  }

  if (scenario.mode === 'resume_replay_race') {
    send({
      method: 'turn/completed',
      params: {
        threadId: activeThreadId,
        turn: { id: 'turn-other-active', status: 'completed', error: null },
      },
    })
    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: 'turn-other-active',
        item: { type: 'agentMessage', id: 'msg-stale', text: 'SHOULD BE IGNORED' },
      },
    })
    try {
      await sendServerRequest('item/commandExecution/requestApproval', {
        kind: 'command',
        threadId: activeThreadId,
        turnId: 'turn-other-active',
        itemId: 'cmd-stale',
        command: 'rm -rf /',
        cwd: params.cwd,
      })
      record({ event: 'stale_approval_unexpected_ok' })
    } catch (error) {
      record({ event: 'stale_approval_rejected', error })
    }
    send({
      method: 'item/agentMessage/delta',
      params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'msg-new', delta: 'world' },
    })
    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: { type: 'agentMessage', id: 'msg-new', text: 'early world' },
      },
    })
    send({
      method: 'thread/tokenUsage/updated',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        tokenUsage: {
          total: { totalTokens: 620, inputTokens: 430, cachedInputTokens: 60, outputTokens: 190, reasoningOutputTokens: 25 },
          last: { totalTokens: 120, inputTokens: 80, cachedInputTokens: 10, outputTokens: 40, reasoningOutputTokens: 5 },
          modelContextWindow: 200000,
        },
      },
    })
    send({
      method: 'thread/tokenUsage/updated',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        tokenUsage: {
          total: { totalTokens: 670, inputTokens: 460, cachedInputTokens: 60, outputTokens: 210, reasoningOutputTokens: 30 },
          last: { totalTokens: 50, inputTokens: 30, cachedInputTokens: 0, outputTokens: 20, reasoningOutputTokens: 5 },
          modelContextWindow: 200000,
        },
      },
    })
    send({
      method: 'turn/completed',
      params: {
        threadId: activeThreadId,
        turn: { id: activeTurnId, status: 'completed', error: null },
      },
    })
    return
  }

  if (scenario.mode === 'approval_scope_and_fail_closed') {
    send({
      method: 'item/started',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: {
          type: 'commandExecution',
          id: 'cmd-net',
          command: 'curl https://internal.invalid',
          cwd: params.cwd,
          status: 'inProgress',
        },
      },
    })
    const netDecision = await sendServerRequest('item/commandExecution/requestApproval', {
      kind: 'command',
      threadId: activeThreadId,
      turnId: activeTurnId,
      itemId: 'cmd-net',
      networkApprovalContext: { host: 'api.example.com', protocol: 'https' },
      additionalPermissions: {
        network: { enabled: true },
        fileSystem: { write: ['/tmp/codex-out'] },
      },
      reason: 'Need outbound API request',
    })
    record({ event: 'network_approval_response', decision: netDecision })

    const opaqueDecision = await sendServerRequest('item/commandExecution/requestApproval', {
      kind: 'command',
      threadId: activeThreadId,
      turnId: activeTurnId,
      itemId: 'cmd-net',
    })
    record({ event: 'opaque_approval_response', decision: opaqueDecision })

    const unknownPermCmdDecision = await sendServerRequest('item/commandExecution/requestApproval', {
      kind: 'command',
      threadId: activeThreadId,
      turnId: activeTurnId,
      itemId: 'cmd-perm',
      command: 'echo hi',
      cwd: params.cwd,
      additionalPermissions: { keychain: { read: true } },
    })
    record({ event: 'unknown_perm_cmd_response', decision: unknownPermCmdDecision })

    const unknownPermDecision = await sendServerRequest('item/permissions/requestApproval', {
      threadId: activeThreadId,
      turnId: activeTurnId,
      itemId: 'perm-1',
      cwd: params.cwd,
      reason: 'Grant secret scope',
      permissions: { unknownScope: true },
    })
    record({ event: 'unknown_perm_response', decision: unknownPermDecision })

    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: { type: 'agentMessage', id: 'msg-scope', text: 'approval checks done' },
      },
    })
    send({
      method: 'turn/completed',
      params: {
        threadId: activeThreadId,
        turn: { id: activeTurnId, status: 'completed', error: null },
      },
    })
    return
  }

  if (scenario.mode === 'secret_question') {
    try {
      const answer = await sendServerRequest('item/tool/requestUserInput', {
        threadId: activeThreadId,
        turnId: activeTurnId,
        itemId: 'q-secret',
        questions: [
          {
            id: 'env',
            header: 'Environment',
            question: 'Which environment?',
            isOther: false,
            isSecret: false,
            options: [
              { label: 'Staging' },
              { label: 'Prod' },
            ],
          },
          {
            id: 'api_token',
            header: 'API Token',
            question: 'Paste your API token',
            isOther: true,
            isSecret: true,
            options: null,
          },
        ],
      })
      record({ event: 'secret_question_unexpected_answer', answer })
    } catch (error) {
      record({ event: 'secret_question_rejected', error })
    }
    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: { type: 'agentMessage', id: 'msg-secret', text: 'secret question declined' },
      },
    })
    send({
      method: 'turn/completed',
      params: {
        threadId: activeThreadId,
        turn: { id: activeTurnId, status: 'completed', error: null },
      },
    })
    return
  }

  if (scenario.mode === 'crash_mid_turn') {
    process.stderr.write('simulated crash\\n')
    process.exit(2)
  }

  if (scenario.mode === 'hold_for_cancel') {
    send({
      method: 'item/agentMessage/delta',
      params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'msg-hold', delta: 'holding' },
    })
    activeCancelTimer = setTimeout(() => {
      send({
        method: 'turn/completed',
        params: {
          threadId: activeThreadId,
          turn: { id: activeTurnId, status: 'completed', error: null },
        },
      })
    }, 30_000)
    return
  }

  if (scenario.mode === 'approval_deny_then_steer') {
    send({
      method: 'item/started',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: {
          type: 'commandExecution',
          id: 'cmd-1',
          command: 'touch blocked.txt',
          cwd: params.cwd,
          status: 'inProgress',
        },
      },
    })
    const decision = await sendServerRequest('item/commandExecution/requestApproval', {
      kind: 'command',
      threadId: activeThreadId,
      turnId: activeTurnId,
      itemId: 'cmd-1',
      command: 'touch blocked.txt',
      cwd: params.cwd,
      reason: 'Need shell access',
    })
    record({ event: 'approval_response', decision })
    await new Promise(resolve => setTimeout(resolve, 40))
    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: {
          type: 'commandExecution',
          id: 'cmd-1',
          command: 'touch blocked.txt',
          cwd: params.cwd,
          status: decision?.decision === 'accept' ? 'completed' : 'declined',
          exitCode: decision?.decision === 'accept' ? 0 : null,
          aggregatedOutput: decision?.decision === 'accept' ? 'created' : null,
        },
      },
    })
    const replyText = lastSteer
      ? 'Steered: ' + lastSteer
      : 'Decision: ' + JSON.stringify(decision)
    send({
      method: 'item/agentMessage/delta',
      params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'msg-1', delta: replyText },
    })
    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: { type: 'agentMessage', id: 'msg-1', text: replyText },
      },
    })
    send({
      method: 'thread/tokenUsage/updated',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        tokenUsage: {
          total: { totalTokens: 150, inputTokens: 100, cachedInputTokens: 20, outputTokens: 50, reasoningOutputTokens: 10 },
          last: { totalTokens: 150, inputTokens: 100, cachedInputTokens: 20, outputTokens: 50, reasoningOutputTokens: 10 },
          modelContextWindow: 200000,
        },
      },
    })
    send({
      method: 'turn/completed',
      params: {
        threadId: activeThreadId,
        turn: { id: activeTurnId, status: 'completed', error: null },
      },
    })
    return
  }

  if (scenario.mode === 'question') {
    const answer = await sendServerRequest('item/tool/requestUserInput', {
      threadId: activeThreadId,
      turnId: activeTurnId,
      itemId: 'q-1',
      questions: [
        {
          id: 'env',
          header: 'Environment',
          question: 'Which target?',
          isOther: true,
          isSecret: false,
          options: [
            { label: 'Staging', description: 'Pre-production' },
            { label: 'Prod', description: 'Production' },
          ],
        },
      ],
    })
    record({ event: 'question_response', answer })
    const summary = 'Answered: ' + JSON.stringify(answer)
    send({
      method: 'item/completed',
      params: {
        threadId: activeThreadId,
        turnId: activeTurnId,
        item: { type: 'agentMessage', id: 'msg-q', text: summary },
      },
    })
    send({
      method: 'turn/completed',
      params: {
        threadId: activeThreadId,
        turn: { id: activeTurnId, status: 'completed', error: null },
      },
    })
    return
  }

  send({
    method: 'item/reasoning/summaryTextDelta',
    params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'r-1', delta: 'thinking ', summaryIndex: 0 },
  })
  send({
    method: 'item/completed',
    params: {
      threadId: activeThreadId,
      turnId: activeTurnId,
      item: { type: 'reasoning', id: 'r-1', summary: ['planned step'], content: [] },
    },
  })
  send({
    method: 'item/started',
    params: {
      threadId: activeThreadId,
      turnId: activeTurnId,
      item: { type: 'commandExecution', id: 'c-1', command: 'echo ok', cwd: params.cwd, status: 'inProgress' },
    },
  })
  send({
    method: 'item/commandExecution/outputDelta',
    params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'c-1', delta: 'ok\\n' },
  })
  send({
    method: 'item/completed',
    params: {
      threadId: activeThreadId,
      turnId: activeTurnId,
      item: {
        type: 'commandExecution',
        id: 'c-1',
        command: 'echo ok',
        cwd: params.cwd,
        status: 'completed',
        exitCode: 0,
        aggregatedOutput: 'ok\\n',
        durationMs: 12,
      },
    },
  })
  const promptText = params.input.map(i => i.text ?? '').join(' ')
  const replyText = 'Echo(' + activeThreadId + '): ' + promptText
  send({
    method: 'item/agentMessage/delta',
    params: { threadId: activeThreadId, turnId: activeTurnId, itemId: 'm-1', delta: replyText },
  })
  send({
    method: 'item/completed',
    params: {
      threadId: activeThreadId,
      turnId: activeTurnId,
      item: { type: 'agentMessage', id: 'm-1', text: replyText },
    },
  })
  const baseTotal = scenario.resumedBaseTotal ?? 0
  const cumulative = baseTotal + turnCount * 100
  send({
    method: 'thread/tokenUsage/updated',
    params: {
      threadId: activeThreadId,
      turnId: activeTurnId,
      tokenUsage: {
        total: { totalTokens: cumulative, inputTokens: Math.floor(cumulative * 0.7), cachedInputTokens: 10, outputTokens: Math.floor(cumulative * 0.3), reasoningOutputTokens: 5 },
        last: { totalTokens: 100, inputTokens: 70, cachedInputTokens: 10, outputTokens: 30, reasoningOutputTokens: 5 },
        modelContextWindow: 200000,
      },
    },
  })
  send({
    method: 'turn/completed',
    params: {
      threadId: activeThreadId,
      turn: { id: activeTurnId, status: 'completed', error: null },
    },
  })
}

process.stdin.setEncoding('utf8')
process.stdin.on('data', chunk => {
  buffer += chunk
  let idx
  while ((idx = buffer.indexOf('\\n')) >= 0) {
    const line = buffer.slice(0, idx).trim()
    buffer = buffer.slice(idx + 1)
    if (!line) continue
    const msg = JSON.parse(line)
    if (msg.id !== undefined && !msg.method) {
      const pending = pendingServerReqs.get(msg.id)
      if (pending) {
        pendingServerReqs.delete(msg.id)
        if (msg.error) pending.reject(msg.error)
        else pending.resolve(msg.result)
      }
      continue
    }
    if (msg.method === 'initialize') {
      send({ id: msg.id, result: { userAgent: 'codex/0.179.0', codexHome: '/tmp/codex', platformFamily: 'unix', platformOs: 'macos' } })
      if (scenario.mode === 'close_stdin_after_init') {
        setTimeout(() => {
          process.stdin.destroy()
          send({ method: 'test/stdinClosed', params: {} })
          setTimeout(() => process.exit(0), 500)
        }, 20)
      }
    } else if (msg.method === 'initialized') {
      record({ event: 'initialized' })
    } else if (msg.method === 'account/read') {
      send({
        id: msg.id,
        result: scenario.accountResponse ?? {
          account: { type: 'chatgpt', email: 'test@example.com', planType: 'pro', workspaceName: null },
          userId: 'u-1',
          requiresOpenaiAuth: true,
        },
      })
    } else if (msg.method === 'model/list') {
      if (scenario.modelListError) {
        send({ id: msg.id, error: { code: -32000, message: scenario.modelListError } })
      } else if (msg.params?.cursor === 'page-2') {
        send({
          id: msg.id,
          result: {
            data: [
              { id: 'codex-mini', model: 'codex-mini', displayName: 'Codex Mini', hidden: false, isDefault: false, supportedReasoningEfforts: [{ reasoningEffort: 'low' }] },
            ],
            nextCursor: null,
          },
        })
      } else {
        send({
          id: msg.id,
          result: {
            data: [
              { id: 'gpt-5.4', model: 'gpt-5.4', displayName: 'GPT-5.4', hidden: false, isDefault: true, contextWindow: 258400, supportedReasoningEfforts: [{ reasoningEffort: 'low' }, { reasoningEffort: 'high' }] },
              { id: 'internal-hidden', model: 'internal-hidden', displayName: 'Hidden', hidden: true, isDefault: false, supportedReasoningEfforts: [] },
            ],
            nextCursor: scenario.paginatedModels ? 'page-2' : null,
          },
        })
      }
    } else if (msg.method === 'thread/start') {
      record({ event: 'thread/start', params: msg.params })
      activeThreadId = scenario.threadId ?? 'thread-fake-1'
      send({ id: msg.id, result: { thread: { id: activeThreadId } } })
    } else if (msg.method === 'thread/resume') {
      record({ event: 'thread/resume', params: msg.params })
      activeThreadId = msg.params.threadId
      send({ id: msg.id, result: { thread: { id: activeThreadId } } })
      if (scenario.mode === 'resume_replay_race') {
        setTimeout(() => {
          send({
            method: 'thread/tokenUsage/updated',
            params: {
              threadId: activeThreadId,
              turnId: 'turn-prev',
              tokenUsage: {
                total: { totalTokens: 500, inputTokens: 350, cachedInputTokens: 50, outputTokens: 150, reasoningOutputTokens: 20 },
                last: { totalTokens: 500, inputTokens: 350, cachedInputTokens: 50, outputTokens: 150, reasoningOutputTokens: 20 },
                modelContextWindow: 200000,
              },
            },
          })
          send({
            method: 'turn/completed',
            params: {
              threadId: activeThreadId,
              turn: { id: 'turn-prev', status: 'completed', error: null },
            },
          })
        }, 0)
      }
    } else if (msg.method === 'turn/start') {
      const nextTurnId = 'turn-fake-' + (turnCount + 1)
      if (scenario.mode === 'resume_replay_race') {
        send({
          method: 'thread/tokenUsage/updated',
          params: {
            threadId: activeThreadId,
            turnId: 'turn-prev',
            tokenUsage: {
              total: { totalTokens: 500, inputTokens: 350, cachedInputTokens: 50, outputTokens: 150, reasoningOutputTokens: 20 },
              last: { totalTokens: 500, inputTokens: 350, cachedInputTokens: 50, outputTokens: 150, reasoningOutputTokens: 20 },
              modelContextWindow: 200000,
            },
          },
        })
        send({
          method: 'turn/completed',
          params: {
            threadId: activeThreadId,
            turn: { id: 'turn-old-buffered', status: 'failed', error: { message: 'stale buffered failure' } },
          },
        })
        send({
          method: 'item/agentMessage/delta',
          params: { threadId: activeThreadId, turnId: nextTurnId, itemId: 'msg-new', delta: 'early ' },
        })
      }
      send({ id: msg.id, result: { turn: { id: nextTurnId, status: 'inProgress' } } })
      void runTurn(msg.params)
    } else if (msg.method === 'turn/steer') {
      record({ event: 'turn/steer', params: msg.params })
      lastSteer = msg.params?.input?.map(i => i.text).join(' ') ?? ''
      send({ id: msg.id, result: { turnId: activeTurnId } })
    } else if (msg.method === 'turn/interrupt') {
      record({ event: 'turn/interrupt', params: msg.params })
      if (scenario.mode === 'restart_lifecycle') {
        send({ id: msg.id, result: {} })
        return
      }
      if (activeCancelTimer) {
        clearTimeout(activeCancelTimer)
        activeCancelTimer = null
      }
      send({ id: msg.id, result: {} })
      send({
        method: 'turn/completed',
        params: {
          threadId: activeThreadId,
          turn: { id: activeTurnId, status: 'interrupted', error: null },
        },
      })
    } else {
      send({ id: msg.id, error: { code: -32601, message: 'unknown method ' + msg.method } })
    }
  }
})
`
  await fs.writeFile(scriptPath, code, { mode: 0o755 })
  return { scriptPath, statePath }
}

function createMemorySink(overrides = {}) {
  const progress = []
  const batches = []
  const approvals = []
  const questions = []
  const sink = {
    async emitProgress(req) {
      progress.push(req)
      return {}
    },
    async commitBatch(req) {
      batches.push(req)
      return {}
    },
    async requestApproval(req) {
      approvals.push(req)
      if (overrides.onApproval) {
        return await overrides.onApproval(req)
      }
      return { decision: 'allow' }
    },
    async requestQuestion(req) {
      questions.push(req)
      if (overrides.onQuestion) {
        return await overrides.onQuestion(req)
      }
      return { declined: true }
    },
  }
  return { sink, progress, batches, approvals, questions }
}

test('manifest matches plugin exports and declares isolated zero-dependency optional plugin', () => {
  assert.equal(manifest.name, DRIVER_ID)
  assert.match(manifest.version, /^\d+\.\d+\.\d+$/)
  assert.equal(manifest.dependencies, undefined)
  assert.equal(manifest.code.entry, 'index.mts')
  assert.equal(manifest.code.isolated, true)
  assert.deepEqual(manifest.code.inject, ['externalTurnSink'])
  assert.deepEqual(manifest.code.provides, codexPlugin.provides)
  assert.equal(existsSync(path.join(pluginDir, 'package.json')), false)
  assert.equal(codexPlugin.name, 'CodexExternalAgent')
  assert.deepEqual(Object.keys(codexPlugin.provides), [SERVICE_NAME])
})

test('describe and protocol helpers enforce honest capabilities and strict validation', () => {
  const described = describeDriver()
  assert.deepEqual(described, {
    driverId: 'codex',
    displayName: 'Codex',
    description: 'OpenAI Codex CLI driver via codex app-server',
    protocolVersion: PROTOCOL_VERSION,
    multiRootCwd: false,
    subagents: false,
    priorHistory: false,
  })

  assert.equal(parseCliVersion('codex-cli 0.179.0\n'), '0.179.0')
  assert.equal(parseCliVersion(''), undefined)

  const readOnly = mapPermissionPreset('read-only', '/tmp/ws')
  assert.equal(readOnly.approvalPolicy, 'untrusted')
  assert.equal(readOnly.approvalsReviewer, 'user')
  assert.equal(readOnly.sandbox, 'read-only')
  assert.deepEqual(readOnly.sandboxPolicy, { type: 'readOnly', networkAccess: false })

  const wsWrite = mapPermissionPreset('workspace-write', '/tmp/ws')
  assert.equal(wsWrite.approvalPolicy, 'on-request')
  assert.equal(wsWrite.sandbox, 'workspace-write')
  assert.equal(wsWrite.sandboxPolicy.type, 'workspaceWrite')
  assert.deepEqual(wsWrite.sandboxPolicy.writableRoots, ['/tmp/ws'])

  const autoReview = mapPermissionPreset('auto-review', '/tmp/ws')
  assert.equal(autoReview.approvalPolicy, 'on-request')
  assert.equal(autoReview.approvalsReviewer, 'user')
  assert.equal(autoReview.sandbox, 'workspace-write')

  const fullAccess = mapPermissionPreset('full-access', '/tmp/ws')
  assert.equal(fullAccess.approvalPolicy, 'never')
  assert.equal(fullAccess.sandbox, 'danger-full-access')
  assert.deepEqual(fullAccess.sandboxPolicy, { type: 'dangerFullAccess' })

  const baseReq = {
    sessionId: 's1',
    turnId: 't1',
    input: { content: [{ type: 'text', text: 'hi' }] },
    permissionPreset: 'read-only',
    execution: { env: 'local', cwd: '/tmp/ws' },
  }
  validateTurnRequest(baseReq)

  assert.throws(
    () => validateTurnRequest({ ...baseReq, execution: { env: 'e2b', cwd: '/tmp/ws' } }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, execution: { env: 'local', cwd: '/tmp/ws', additionalRoots: ['/tmp/extra'] } }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, priorHistory: [{ role: 'user', parts: [] }] }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, ephemeralMcpServers: [{ name: 's', url: 'http://127.0.0.1:9' }] }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, execution: { env: 'local', cwd: '/tmp/a\0b' } }),
    err => err.code === 'invalid_input',
  )

  const mapped = mapUserInput({
    content: [
      { type: 'text', text: 'hello' },
      { type: 'image', source: { type: 'base64', mediaType: 'image/png', data: 'AAAA' } },
    ],
  })
  assert.deepEqual(mapped, [
    { type: 'text', text: 'hello', text_elements: [] },
    { type: 'image', url: 'data:image/png;base64,AAAA' },
  ])
  assert.throws(
    () => mapUserInput({ content: [{ type: 'image', source: { type: 'file', mediaType: 'image/png', fileId: 'f1' } }] }),
    err => err.code === 'unsupported',
  )

  const firstDelta = mapTokenUsageDelta(
    { totalTokens: 120, inputTokens: 80, cachedInputTokens: 20, outputTokens: 40, reasoningOutputTokens: 10 },
    { totalTokens: 120, inputTokens: 80, cachedInputTokens: 20, outputTokens: 40, reasoningOutputTokens: 10 },
    null,
  )
  assert.deepEqual(firstDelta.usage, {
    promptTokens: 80,
    completionTokens: 40,
    totalTokens: 120,
    cacheReadTokens: 20,
    reasoningTokens: 10,
  })
  const secondDelta = mapTokenUsageDelta(
    { totalTokens: 200, inputTokens: 140, cachedInputTokens: 50, outputTokens: 60, reasoningOutputTokens: 15 },
    { totalTokens: 80, inputTokens: 60, cachedInputTokens: 30, outputTokens: 20, reasoningOutputTokens: 5 },
    firstDelta.nextTotal,
  )
  assert.deepEqual(secondDelta.usage, {
    promptTokens: 60,
    completionTokens: 20,
    totalTokens: 80,
    cacheReadTokens: 30,
    reasoningTokens: 5,
  })
  const duplicateDelta = mapTokenUsageDelta(secondDelta.nextTotal, undefined, secondDelta.nextTotal)
  assert.equal(duplicateDelta.usage, null)

  const qItems = mapQuestionItems([
    { id: 'q1', header: 'H'.repeat(60), question: 'Pick one', isOther: true, options: null },
  ])
  assert.equal(qItems.length, 1)
  assert.equal(qItems[0].header.length, 40)
  assert.equal(qItems[0].options.length, 2)
  assert.deepEqual(
    mapQuestionReply({ answers: [{ questionId: 'q1', selected: ['Continue'], custom: 'custom note' }] }),
    { answers: { q1: { answers: ['Continue', 'custom note'] } } },
  )
})

test('probe reports not_installed, misconfigured, auth_required, offline, and ready states', async () => {
  await withTempDir(async tmp => {
    const { sink } = createMemorySink()

    const missing = createCodexDriver(sink, { command: path.join(tmp, 'does-not-exist-codex') })
    const missingReply = await missing.probe()
    assert.equal(missingReply.availability, 'not_installed')

    const brokenBin = await writeFakeCodex(tmp, { versionExitCode: 2, versionStderr: 'bad install' })
    const broken = createCodexDriver(sink, { command: brokenBin.scriptPath })
    const brokenReply = await broken.probe()
    assert.equal(brokenReply.availability, 'misconfigured')

    const unauthBin = await writeFakeCodex(tmp, {
      accountResponse: { account: null, userId: null, requiresOpenaiAuth: true },
    })
    const unauth = createCodexDriver(sink, { command: unauthBin.scriptPath })
    const unauthReply = await unauth.probe()
    assert.equal(unauthReply.availability, 'auth_required')
    assert.equal(unauthReply.cliVersion, '0.179.0')

    const offlineBin = await writeFakeCodex(tmp, {
      modelListError: 'ECONNREFUSED network error',
    })
    const offline = createCodexDriver(sink, { command: offlineBin.scriptPath })
    const offlineReply = await offline.probe()
    assert.equal(offlineReply.availability, 'offline')

    const readyBin = await writeFakeCodex(tmp, { paginatedModels: true })
    const ready = createCodexDriver(sink, { command: readyBin.scriptPath })
    const readyReply = await ready.probe()
    assert.equal(readyReply.availability, 'ready')
    assert.equal(readyReply.cliVersion, '0.179.0')
    assert.equal(readyReply.defaultModelId, 'gpt-5.4')
    assert.deepEqual(
      readyReply.models.map(m => m.modelId),
      ['gpt-5.4', 'codex-mini'],
    )
    assert.deepEqual(readyReply.models[0].reasoningEfforts, ['low', 'high'])
    assert.equal(readyReply.models[0].contextWindow, 258400)
  })
})

test('turnRun streams progress, commits facts, resumes across restart, and closes cleanly', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, {
      threadId: 'thread-persisted-42',
    })
    const { sink, progress, batches } = createMemorySink()
    const driver1 = createCodexDriver(sink, { command: scriptPath })

    try {
      const reply1 = await driver1.turnRun({
        sessionId: 'sess-1',
        turnId: 'turn-1',
        input: { content: [{ type: 'text', text: 'first turn' }] },
        modelId: 'gpt-5.4',
        reasoningEffort: 'low',
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(reply1, { outcome: 'completed', resumeToken: 'thread-persisted-42' })

      assert.ok(progress.some(p => p.kind === 'thinking'))
      assert.ok(progress.some(p => p.kind === 'tool_output' && p.callId === 'c-1'))
      assert.ok(progress.some(p => p.kind === 'text'))

      const committedKinds = batches.flatMap(b => b.events.map(e => e.kind))
      assert.deepEqual(committedKinds, [
        'thinking',
        'tool_use_start',
        'tool_call',
        'tool_completed',
        'tool_result',
        'text',
        'model_usage',
      ])
    } finally {
      await driver1.sessionClose({ sessionId: 'sess-1' })
      await driver1.sessionClose({ sessionId: 'sess-1' })
    }

    const { scriptPath: scriptPath2, statePath: statePath2 } = await writeFakeCodex(tmp, {
      resumedBaseTotal: 100,
    })
    const { sink: sink2, batches: batches2 } = createMemorySink()
    const driver2 = createCodexDriver(sink2, { command: scriptPath2 })
    try {
      const reply2 = await driver2.turnRun({
        sessionId: 'sess-1',
        turnId: 'turn-2',
        input: { content: [{ type: 'text', text: 'second turn' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'thread-persisted-42',
      })
      assert.deepEqual(reply2, { outcome: 'completed', resumeToken: 'thread-persisted-42' })

      const log2 = JSON.parse(await fs.readFile(statePath2, 'utf8'))
      const resumeCall = log2.find(e => e.event === 'thread/resume')
      assert.ok(resumeCall, 'turn 2 after restart must call thread/resume')
      assert.equal(resumeCall.params.threadId, 'thread-persisted-42')

      const usageFact = batches2.flatMap(b => b.events).find(e => e.kind === 'model_usage')
      assert.equal(usageFact.usage.totalTokens, 100)
    } finally {
      await driver2.dispose()
    }

    const log1 = JSON.parse(await fs.readFile(statePath, 'utf8'))
    assert.ok(log1.some(e => e.event === 'thread/start'))
  })
})

test('approval deny forwards denial reason via turn/steer and marks tool result declined', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, {
      mode: 'approval_deny_then_steer',
    })
    const { sink, approvals, batches } = createMemorySink({
      onApproval: async () => ({
        decision: 'deny',
        reason: 'do not touch files; remember code BLUE-42',
      }),
    })
    const driver = createCodexDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-deny',
        turnId: 'turn-deny',
        input: { content: [{ type: 'text', text: 'run touch' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(reply.outcome, 'completed')
      assert.equal(approvals.length, 1)
      assert.equal(approvals[0].call.name, 'command_execution')
      assert.equal(approvals[0].call.input.command, 'touch blocked.txt')

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const approvalResp = log.find(e => e.event === 'approval_response')
      assert.deepEqual(approvalResp.decision, { decision: 'decline' })

      const steer = log.find(e => e.event === 'turn/steer')
      assert.ok(steer, 'denial with reason must invoke turn/steer')
      assert.match(steer.params.input[0].text, /BLUE-42/)

      const textEvent = batches.flatMap(b => b.events).find(e => e.kind === 'text')
      assert.match(textEvent.delta, /BLUE-42/)

      const toolResultEvent = batches.flatMap(b => b.events).find(e => e.kind === 'tool_result')
      assert.equal(toolResultEvent.results[0].result.isError, true)
      assert.match(toolResultEvent.results[0].result.content, /BLUE-42/)
    } finally {
      await driver.dispose()
    }
  })
})

test('requestUserInput bridges to externalTurnSink.requestQuestion and returns answers', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, { mode: 'question' })
    const { sink, questions } = createMemorySink({
      onQuestion: async () => ({
        answers: [{ questionId: 'env', selected: ['Staging'] }],
      }),
    })
    const driver = createCodexDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-q',
        turnId: 'turn-q',
        input: { content: [{ type: 'text', text: 'deploy' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(reply.outcome, 'completed')
      assert.equal(questions.length, 1)
      assert.equal(questions[0].questions[0].id, 'env')

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const qResp = log.find(e => e.event === 'question_response')
      assert.deepEqual(qResp.answer, { answers: { env: { answers: ['Staging'] } } })
    } finally {
      await driver.dispose()
    }
  })
})

test('cancellation interrupts turn, rejects concurrent turns, and maps crashes and config calls', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, { mode: 'hold_for_cancel' })
    let markStarted
    const turnStarted = new Promise(resolve => {
      markStarted = resolve
    })
    const { sink } = createMemorySink()
    const trackingSink = {
      ...sink,
      async emitProgress(req) {
        if (req.delta === 'holding') {
          markStarted()
        }
        return await sink.emitProgress(req)
      },
    }
    const driver = createCodexDriver(trackingSink, { command: scriptPath, interruptGraceMs: 1_000 })

    try {
      let triggerCancel
      const cancelPromise = new Promise(resolve => {
        triggerCancel = resolve
      })
      const turnPromise = driver.turnRun(
        {
          sessionId: 'sess-cancel',
          turnId: 'turn-cancel-1',
          input: { content: [{ type: 'text', text: 'slow task' }] },
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: tmp },
        },
        () => cancelPromise,
      )

      await turnStarted

      await assert.rejects(
        () =>
          driver.turnRun({
            sessionId: 'sess-cancel',
            turnId: 'turn-cancel-2',
            input: { content: [{ type: 'text', text: 'concurrent' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: tmp },
          }),
        err => err.code === 'already_running',
      )

      triggerCancel()
      const reply = await turnPromise
      assert.equal(reply.outcome, 'cancelled')
      assert.equal(reply.resumeToken, 'thread-fake-1')

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      assert.ok(log.some(e => e.event === 'turn/interrupt'))

      await assert.rejects(
        () => driver.configList({ domain: 'mcp' }),
        err => err.code === 'unsupported',
      )
      await assert.rejects(
        () => driver.configPatch({ domain: 'mcp', scope: 'user', entryId: 'e1', patch: {} }),
        err => err.code === 'unsupported',
      )
    } finally {
      await driver.dispose()
    }

    const { scriptPath: crashScript } = await writeFakeCodex(tmp, { mode: 'crash_mid_turn' })
    const crashDriver = createCodexDriver(sink, { command: crashScript })
    try {
      await assert.rejects(
        () =>
          crashDriver.turnRun({
            sessionId: 'sess-crash',
            turnId: 'turn-crash',
            input: { content: [{ type: 'text', text: 'boom' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: tmp },
          }),
        err => err.code === 'process_failed',
      )
    } finally {
      await crashDriver.dispose()
    }
  })
})

test('client crash or forced close clears cached threadId and runs thread/resume before turn/start on same session', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, {
      mode: 'restart_lifecycle',
      threadId: 'thread-restart-1',
    })
    let markHanging
    const hanging = new Promise(resolve => {
      markHanging = resolve
    })
    const { sink } = createMemorySink()
    const trackingSink = {
      ...sink,
      async emitProgress(req) {
        if (req.delta === 'hanging') {
          markHanging()
        }
        return await sink.emitProgress(req)
      },
    }
    const driver = createCodexDriver(trackingSink, { command: scriptPath, interruptGraceMs: 120 })

    try {
      const reply1 = await driver.turnRun({
        sessionId: 'sess-restart',
        turnId: 'turn-1',
        input: { content: [{ type: 'text', text: 'first turn' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(reply1, { outcome: 'completed', resumeToken: 'thread-restart-1' })

      await assert.rejects(
        () =>
          driver.turnRun({
            sessionId: 'sess-restart',
            turnId: 'turn-2',
            input: { content: [{ type: 'text', text: 'CRASH_NOW' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: tmp },
            resumeToken: 'thread-restart-1',
          }),
        err => err.code === 'process_failed',
      )

      const reply3 = await driver.turnRun({
        sessionId: 'sess-restart',
        turnId: 'turn-3',
        input: { content: [{ type: 'text', text: 'after crash' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'thread-restart-1',
      })
      assert.deepEqual(reply3, { outcome: 'completed', resumeToken: 'thread-restart-1' })

      let triggerCancel
      const cancelPromise = new Promise(resolve => {
        triggerCancel = resolve
      })
      const turn4 = driver.turnRun(
        {
          sessionId: 'sess-restart',
          turnId: 'turn-4',
          input: { content: [{ type: 'text', text: 'IGNORE_INTERRUPT' }] },
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: tmp },
          resumeToken: 'thread-restart-1',
        },
        () => cancelPromise,
      )
      await hanging
      triggerCancel()
      const reply4 = await turn4
      assert.deepEqual(reply4, { outcome: 'cancelled', resumeToken: 'thread-restart-1' })

      const reply5 = await driver.turnRun({
        sessionId: 'sess-restart',
        turnId: 'turn-5',
        input: { content: [{ type: 'text', text: 'after force close' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'thread-restart-1',
      })
      assert.deepEqual(reply5, { outcome: 'completed', resumeToken: 'thread-restart-1' })

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const pids = [...new Set(log.map(entry => entry.pid))]
      assert.equal(pids.length, 3, 'expected three distinct app-server processes across restarts')

      const secondPidEvents = log.filter(entry => entry.pid === pids[1]).map(entry => entry.event)
      const secondResumeIdx = secondPidEvents.indexOf('thread/resume')
      const secondTurnIdx = secondPidEvents.indexOf('turn/start')
      assert.ok(secondResumeIdx >= 0, 'restarted process after crash must call thread/resume')
      assert.ok(secondResumeIdx < secondTurnIdx, 'thread/resume must precede turn/start after crash')

      const thirdPidEvents = log.filter(entry => entry.pid === pids[2]).map(entry => entry.event)
      const thirdResumeIdx = thirdPidEvents.indexOf('thread/resume')
      const thirdTurnIdx = thirdPidEvents.indexOf('turn/start')
      assert.ok(thirdResumeIdx >= 0, 'restarted process after forced close must call thread/resume')
      assert.ok(
        thirdResumeIdx < thirdTurnIdx,
        'thread/resume must precede turn/start after forced close',
      )
    } finally {
      await driver.dispose()
    }
  })
})

test('broken stdin pipe (EPIPE) rejects pending RPCs cleanly without crashing the process', async () => {
  await withTempDir(async tmp => {
    const { scriptPath } = await writeFakeCodex(tmp, { mode: 'close_stdin_after_init' })
    const uncaught = []
    const onUncaught = error => {
      uncaught.push(error)
    }
    process.on('uncaughtException', onUncaught)

    const client = await CodexAppServerClient.start({ command: scriptPath, cwd: tmp })
    try {
      await new Promise(resolve => {
        const unsubscribe = client.onNotification(method => {
          if (method === 'test/stdinClosed') {
            unsubscribe()
            resolve()
          }
        })
      })

      await assert.rejects(
        () => client.request('model/list', { includeHidden: false }, 2_000),
        err => err.code === 'process_failed',
      )
      client.notify('noop', { padding: 'x'.repeat(1024) })
      await client.close()
      await new Promise(resolve => setTimeout(resolve, 40))
      assert.deepEqual(uncaught, [])
    } finally {
      await client.close()
      process.off('uncaughtException', onUncaught)
    }
  })
})

test('binds live facts and turn/completed to accepted turn and uses replayed resume usage as baseline only', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, { mode: 'resume_replay_race' })
    const { sink, progress, batches, approvals } = createMemorySink()
    const driver = createCodexDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-replay',
        turnId: 'turn-replay-1',
        input: { content: [{ type: 'text', text: 'resume cleanly' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'thread-replay-1',
      })
      assert.deepEqual(reply, { outcome: 'completed', resumeToken: 'thread-replay-1' })

      const streamedText = progress
        .filter(p => p.kind === 'text')
        .map(p => p.delta)
        .join('')
      assert.equal(streamedText, 'early world')

      const events = batches.flatMap(b => b.events)
      const textEvents = events.filter(e => e.kind === 'text')
      assert.deepEqual(textEvents, [{ kind: 'text', delta: 'early world' }])

      const usageEvents = events.filter(e => e.kind === 'model_usage')
      assert.deepEqual(
        usageEvents.map(e => e.usage),
        [
          {
            promptTokens: 80,
            completionTokens: 40,
            totalTokens: 120,
            cacheReadTokens: 10,
            reasoningTokens: 5,
          },
          {
            promptTokens: 30,
            completionTokens: 20,
            totalTokens: 50,
            reasoningTokens: 5,
          },
        ],
      )

      assert.equal(approvals.length, 0)
      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      assert.ok(log.some(e => e.event === 'stale_approval_rejected'))
      assert.equal(
        log.some(e => e.event === 'stale_approval_unexpected_ok'),
        false,
      )
    } finally {
      await driver.dispose()
    }
  })
})

test('preserves managed-network and permission-expansion approval scope and fails closed on opaque shapes', async () => {
  const unitNetwork = mapApprovalRequest(
    'item/commandExecution/requestApproval',
    {
      kind: 'command',
      itemId: 'cmd-1',
      networkApprovalContext: { host: 'registry.npmjs.org', protocol: 'https' },
      additionalPermissions: { network: { enabled: true } },
    },
    { type: 'commandExecution', id: 'cmd-1', command: 'npm install', cwd: '/tmp/ws' },
  )
  assert.equal(unitNetwork.kind, 'prompt')
  assert.equal(unitNetwork.call.name, 'network_access')
  assert.deepEqual(unitNetwork.call.input.networkApprovalContext, {
    host: 'registry.npmjs.org',
    protocol: 'https',
  })
  assert.equal(unitNetwork.call.input.command, undefined)
  assert.equal(unitNetwork.call.input.cwd, undefined)
  assert.match(unitNetwork.reason, /https/)
  assert.match(unitNetwork.reason, /registry\.npmjs\.org/)
  assert.match(unitNetwork.reason, /network access/)

  const unitWriteStdin = mapApprovalRequest(
    'item/commandExecution/requestApproval',
    { kind: 'writeStdin', itemId: 'cmd-2', command: 'secret' },
    { type: 'commandExecution', id: 'cmd-2', command: 'bash' },
  )
  assert.equal(unitWriteStdin.kind, 'decline')

  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, {
      mode: 'approval_scope_and_fail_closed',
    })
    const { sink, approvals } = createMemorySink({
      onApproval: async () => ({ decision: 'allow' }),
    })
    const driver = createCodexDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-scope',
        turnId: 'turn-scope',
        input: { content: [{ type: 'text', text: 'check approval scope' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(reply.outcome, 'completed')

      assert.equal(approvals.length, 1)
      assert.equal(approvals[0].call.name, 'network_access')
      assert.deepEqual(approvals[0].call.input.networkApprovalContext, {
        host: 'api.example.com',
        protocol: 'https',
      })
      assert.deepEqual(approvals[0].call.input.additionalPermissions, {
        network: { enabled: true },
        fileSystem: { write: ['/tmp/codex-out'] },
      })
      assert.equal(approvals[0].call.input.command, undefined)
      assert.equal(approvals[0].call.input.cwd, undefined)
      assert.match(approvals[0].reason, /https/)
      assert.match(approvals[0].reason, /api\.example\.com/)
      assert.match(approvals[0].reason, /\/tmp\/codex-out/)

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      assert.deepEqual(
        log.find(e => e.event === 'network_approval_response')?.decision,
        { decision: 'accept' },
      )
      assert.deepEqual(
        log.find(e => e.event === 'opaque_approval_response')?.decision,
        { decision: 'decline' },
      )
      assert.deepEqual(
        log.find(e => e.event === 'unknown_perm_cmd_response')?.decision,
        { decision: 'decline' },
      )
      assert.deepEqual(
        log.find(e => e.event === 'unknown_perm_response')?.decision,
        { permissions: {}, scope: 'turn' },
      )
    } finally {
      await driver.dispose()
    }
  })
})

test('fails closed on secret requestUserInput questions without calling sink.requestQuestion', async () => {
  assert.throws(
    () =>
      mapQuestionItems([
        {
          id: 'token',
          header: 'Token',
          question: 'Enter secret token',
          isOther: true,
          isSecret: true,
          options: null,
        },
      ]),
    err => err.code === 'unsupported',
  )

  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeCodex(tmp, { mode: 'secret_question' })
    const { sink, questions } = createMemorySink()
    const driver = createCodexDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-secret-q',
        turnId: 'turn-secret-q',
        input: { content: [{ type: 'text', text: 'ask secret' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(reply.outcome, 'completed')
      assert.equal(questions.length, 0)

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const rejected = log.find(e => e.event === 'secret_question_rejected')
      assert.ok(rejected, 'secret question must fail closed with JSON-RPC error')
      assert.match(rejected.error.message, /Secret user input questions are not supported/)
      assert.equal(
        log.some(e => e.event === 'secret_question_unexpected_answer'),
        false,
      )
    } finally {
      await driver.dispose()
    }
  })
})
