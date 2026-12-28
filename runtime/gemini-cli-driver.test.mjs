import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import fs from 'node:fs/promises'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import geminiPlugin from './plugins/gemini-cli/index.mts'
import {
  buildGeminiArgs,
  inspectSystemPoliciesDir,
  resolveSystemPoliciesDir,
} from './plugins/gemini-cli/gemini-client.mts'
import { createGeminiCliDriver } from './plugins/gemini-cli/driver.mts'
import {
  DRIVER_ID,
  FILE_WRITE_TOOLS,
  PROTOCOL_VERSION,
  SERVICE_NAME,
  buildToolInput,
  buildToolStepFacts,
  describeDriver,
  isBoundedPermissionPreset,
  mapGeminiModels,
  mapPermissionPreset,
  mapPermissionRequest,
  mapTurnUsage,
  mapUserInput,
  parseCliVersion,
  validateTurnRequest,
} from './plugins/gemini-cli/protocol.mts'

const pluginDir = path.join(import.meta.dirname, 'plugins', 'gemini-cli')
const manifest = JSON.parse(readFileSync(path.join(pluginDir, 'dim-plugin.json'), 'utf8'))

async function withTempDir(fn) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'dim-gemini-cli-driver-test-'))
  try {
    return await fn(dir)
  } finally {
    await fs.rm(dir, { recursive: true, force: true })
  }
}

function createMemorySink(handlers = {}) {
  const progress = []
  const batches = []
  const approvals = []
  const questions = []
  return {
    progress,
    batches,
    approvals,
    questions,
    sink: {
      async emitProgress(req) {
        progress.push(req)
        return {}
      },
      async commitBatch(req) {
        batches.push(req)
        if (handlers.onCommitBatch) {
          return await handlers.onCommitBatch(req)
        }
        return {}
      },
      async requestApproval(req) {
        approvals.push(req)
        if (handlers.onApproval) {
          return await handlers.onApproval(req)
        }
        return { decision: 'allow' }
      },
      async requestQuestion(req) {
        questions.push(req)
        if (handlers.onQuestion) {
          return await handlers.onQuestion(req)
        }
        return { declined: true }
      },
    },
  }
}

async function writeFakeGemini(dir, scenario) {
  const scriptPath = path.join(dir, 'fake-gemini.mjs')
  const statePath = path.join(dir, 'fake-gemini-state.json')
  const code = `#!/usr/bin/env node
import fs from 'node:fs'
import path from 'node:path'

const scenario = ${JSON.stringify(scenario)}
const statePath = ${JSON.stringify(statePath)}
const argv = process.argv.slice(2)

function record(entry) {
  let log = []
  try {
    log = JSON.parse(fs.readFileSync(statePath, 'utf8'))
  } catch {}
  log.push({ pid: process.pid, ...entry })
  fs.writeFileSync(statePath, JSON.stringify(log, null, 2))
}

if (argv.includes('--version')) {
  if (scenario.versionExitCode && scenario.versionExitCode !== 0) {
    process.stderr.write(scenario.versionStderr ?? 'broken gemini binary\\n')
    process.exit(scenario.versionExitCode)
  }
  process.stdout.write((scenario.versionOutput ?? '0.70.0') + '\\n')
  process.exit(0)
}

const policyIdx = argv.indexOf('--policy')
const adminPolicyIdx = argv.indexOf('--admin-policy')
const policyDir = policyIdx >= 0 ? argv[policyIdx + 1] : null
const adminPolicyDir = adminPolicyIdx >= 0 ? argv[adminPolicyIdx + 1] : null
let adminPolicyContent = null
if (adminPolicyDir) {
  try {
    adminPolicyContent = fs.readFileSync(path.join(adminPolicyDir, 'dim-policy.toml'), 'utf8')
  } catch {}
}

record({
  event: 'spawn',
  argv,
  policyDir,
  adminPolicyDir,
  adminPolicyContent,
  authOverride: process.env.GEMINI_CLI_AUTH_OVERRIDE ?? null,
})

let buffer = ''
let nextServerReqId = 1000
const pendingClientRequests = new Map()
let currentSessionId = scenario.sessionId ?? 'gemini-session-1'
let promptCount = 0
let activeCancelHandler = null

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + '\\n')
}

function sendClientRequest(method, params) {
  const id = nextServerReqId++
  return new Promise((resolve, reject) => {
    pendingClientRequests.set(id, { resolve, reject })
    send({ jsonrpc: '2.0', id, method, params })
  })
}

async function handleRequest(msg) {
  const { id, method, params } = msg
  record({ event: 'rpc_request', method, params })

  if (method === 'initialize') {
    if (scenario.initError) {
      send({ jsonrpc: '2.0', id, error: { code: -32000, message: scenario.initError } })
      return
    }
    send({
      jsonrpc: '2.0',
      id,
      result: {
        protocolVersion: 1,
        agentInfo: {
          name: 'gemini-cli',
          title: 'Gemini CLI',
          version: scenario.agentVersion ?? '0.70.0',
        },
        agentCapabilities: { loadSession: true },
      },
    })
    return
  }

  if (method === 'session/new') {
    if (scenario.newSessionError) {
      send({
        jsonrpc: '2.0',
        id,
        error: {
          code: scenario.newSessionErrorCode ?? -32000,
          message: scenario.newSessionError,
        },
      })
      return
    }
    currentSessionId = scenario.sessionId ?? 'gemini-session-1'
    send({
      jsonrpc: '2.0',
      id,
      result: {
        sessionId: currentSessionId,
        models: {
          currentModelId: scenario.currentModelId ?? 'auto',
          availableModels: scenario.models ?? [
            { modelId: 'auto', name: 'Auto' },
            { modelId: 'gemini-2.5-pro', name: 'gemini-2.5-pro' },
            { modelId: 'gemini-3.5-flash', name: 'gemini-3.5-flash' },
          ],
        },
      },
    })
    return
  }

  if (method === 'session/load') {
    if (scenario.loadRequireAuthOverride && !process.env.GEMINI_CLI_AUTH_OVERRIDE) {
      send({
        jsonrpc: '2.0',
        id,
        error: { code: -32000, message: 'Authentication required' },
      })
      return
    }
    if (scenario.loadSessionError) {
      send({
        jsonrpc: '2.0',
        id,
        error: { code: -32000, message: scenario.loadSessionError },
      })
      return
    }
    currentSessionId = params.sessionId
    if (scenario.replayHistoryOnLoad) {
      send({
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: currentSessionId,
          update: {
            sessionUpdate: 'agent_message_chunk',
            content: { type: 'text', text: 'STALE_HISTORY_TEXT' },
          },
        },
      })
    }
    send({
      jsonrpc: '2.0',
      id,
      result: {
        ...(scenario.loadReturnMismatchedId ? { sessionId: scenario.loadReturnMismatchedId } : {}),
        models: {
          currentModelId: 'auto',
          availableModels: [{ modelId: 'auto', name: 'Auto' }],
        },
      },
    })
    return
  }

  if (method === 'session/set_model') {
    if (scenario.failSetModel) {
      send({ jsonrpc: '2.0', id, error: { code: -32601, message: 'set_model unsupported' } })
      return
    }
    send({ jsonrpc: '2.0', id, result: {} })
    return
  }

  if (method === 'session/prompt') {
    promptCount += 1
    const turnSpec = (scenario.turns ?? [])[promptCount - 1] ?? { text: 'ok' }
    const emitSessionId = turnSpec.emitSessionId ?? currentSessionId

    if (turnSpec.hangUntilCancel) {
      await new Promise(resolve => {
        activeCancelHandler = () => {
          activeCancelHandler = null
          if (!turnSpec.ignoreCancel) {
            send({ jsonrpc: '2.0', id, result: { stopReason: 'cancelled' } })
          }
          resolve()
        }
      })
      return
    }

    if (turnSpec.crashMidTurn) {
      process.stderr.write('fatal crash in fake gemini\\n')
      process.exit(1)
    }

    if (turnSpec.sessionReset) {
      send({
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: currentSessionId,
          update: { sessionUpdate: 'session_reset' },
        },
      })
      return
    }

    if (turnSpec.thought) {
      send({
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: emitSessionId,
          update: {
            sessionUpdate: 'agent_thought_chunk',
            content: { type: 'text', text: turnSpec.thought },
          },
        },
      })
    }

    if (turnSpec.incrementalUsage) {
      for (const used of turnSpec.incrementalUsage) {
        send({
          jsonrpc: '2.0',
          method: 'session/update',
          params: {
            sessionId: emitSessionId,
            update: { sessionUpdate: 'usage_update', used, size: 1048576 },
          },
        })
      }
    }

    if (turnSpec.permissionRequest) {
      const pr = turnSpec.permissionRequest
      send({
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: emitSessionId,
          update: {
            sessionUpdate: 'tool_call',
            toolCallId: pr.toolCall.toolCallId,
            status: 'pending',
            title: pr.toolCall.title,
            kind: pr.toolCall.kind,
            locations: pr.toolCall.locations ?? [],
            content: pr.toolCall.content ?? [],
          },
        },
      })
      const reply = await sendClientRequest('session/request_permission', {
        sessionId: pr.sessionId ?? emitSessionId,
        options: pr.options ?? [
          { optionId: 'proceed_always', name: 'Allow always', kind: 'allow_always' },
          { optionId: 'proceed_once', name: 'Allow', kind: 'allow_once' },
          { optionId: 'cancel', name: 'Reject', kind: 'reject_once' },
        ],
        toolCall: pr.toolCall,
      })
      record({ event: 'permission_reply', toolCallId: pr.toolCall.toolCallId, reply })
      const approved =
        reply?.outcome?.outcome === 'selected' && reply?.outcome?.optionId === 'proceed_once'
      if (approved) {
        send({
          jsonrpc: '2.0',
          method: 'session/update',
          params: {
            sessionId: emitSessionId,
            update: {
              sessionUpdate: 'tool_call_update',
              toolCallId: pr.toolCall.toolCallId,
              status: 'completed',
              title: pr.toolCall.title,
              kind: pr.toolCall.kind,
              content: [{ type: 'content', content: { type: 'text', text: pr.successOutput ?? 'command ok' } }],
            },
          },
        })
      } else {
        const nativeReason =
          pr.forwardMetaReasonNatively && reply?._meta?.reason
            ? \`Tool "\${pr.toolCall.title}" canceled: \${reply._meta.reason}\`
            : \`Tool "\${pr.toolCall.title}" was canceled by the user.\`
        send({
          jsonrpc: '2.0',
          method: 'session/update',
          params: {
            sessionId: emitSessionId,
            update: {
              sessionUpdate: 'tool_call_update',
              toolCallId: pr.toolCall.toolCallId,
              status: 'failed',
              title: pr.toolCall.title,
              kind: pr.toolCall.kind,
              content: [{ type: 'content', content: { type: 'text', text: nativeReason } }],
            },
          },
        })
      }
    }

    if (turnSpec.text) {
      const promptText = (params.prompt ?? [])
        .filter(b => b.type === 'text')
        .map(b => b.text)
        .join('\\n')
      const rendered = turnSpec.echoPrompt ? \`\${turnSpec.text}: \${promptText}\` : turnSpec.text
      send({
        jsonrpc: '2.0',
        method: 'session/update',
        params: {
          sessionId: emitSessionId,
          update: {
            sessionUpdate: 'agent_message_chunk',
            content: { type: 'text', text: rendered },
          },
        },
      })
    }

    send({
      jsonrpc: '2.0',
      id,
      result: {
        stopReason: turnSpec.stopReason ?? 'end_turn',
        ...(turnSpec.responseSessionId ? { sessionId: turnSpec.responseSessionId } : {}),
        ...(turnSpec.usage ? { usage: turnSpec.usage } : {}),
      },
    })
    return
  }

  send({ jsonrpc: '2.0', id, error: { code: -32601, message: 'Method not found: ' + method } })
}

process.stdin.setEncoding('utf8')
process.stdin.on('data', chunk => {
  buffer += chunk
  let nl = buffer.indexOf('\\n')
  while (nl >= 0) {
    const line = buffer.slice(0, nl).trim()
    buffer = buffer.slice(nl + 1)
    if (line.length > 0) {
      const msg = JSON.parse(line)
      if (msg.method === 'session/cancel') {
        record({ event: 'rpc_notification', method: msg.method, params: msg.params })
        if (activeCancelHandler) {
          activeCancelHandler()
        }
      } else if (msg.method && msg.id !== undefined) {
        void handleRequest(msg)
      } else if (msg.id !== undefined && !msg.method) {
        const pending = pendingClientRequests.get(msg.id)
        if (pending) {
          pendingClientRequests.delete(msg.id)
          if (msg.error) {
            pending.reject(new Error(msg.error.message))
          } else {
            pending.resolve(msg.result)
          }
        }
      }
    }
    nl = buffer.indexOf('\\n')
  }
})
`
  await fs.writeFile(scriptPath, code, { encoding: 'utf8', mode: 0o755 })
  return {
    command: scriptPath,
    readLog: async () => {
      try {
        return JSON.parse(await fs.readFile(statePath, 'utf8'))
      } catch {
        return []
      }
    },
  }
}

test('manifest, optional registration, and plugin descriptor match external agent contract', () => {
  assert.equal(manifest.name, 'gemini-cli')
  assert.equal(manifest.code.entry, 'index.mts')
  assert.equal(manifest.code.isolated, true)
  assert.deepEqual(manifest.code.inject, ['externalTurnSink'])
  assert.deepEqual(Object.keys(manifest.code.provides), [SERVICE_NAME])
  assert.equal(existsSync(path.join(pluginDir, 'package.json')), false)

  const defaults = JSON.parse(
    readFileSync(path.join(import.meta.dirname, 'default-plugins.json'), 'utf8'),
  )
  assert.equal(defaults.plugins['gemini-cli'], undefined)
  assert.equal(defaults.optional['gemini-cli'], 'plugins/gemini-cli')

  assert.equal(geminiPlugin.name, 'GeminiCliExternalAgent')
  assert.deepEqual(geminiPlugin.inject, ['externalTurnSink'])
  assert.equal(geminiPlugin.api, 3)

  const desc = describeDriver()
  assert.deepEqual(desc, {
    driverId: DRIVER_ID,
    displayName: 'Gemini CLI',
    description: 'Google Gemini CLI driver via ACP',
    protocolVersion: PROTOCOL_VERSION,
    multiRootCwd: false,
    subagents: false,
    priorHistory: false,
  })
})

test('protocol helpers validate inputs, map presets/models/permissions/usage, and reject unsupported options', () => {
  assert.equal(parseCliVersion('0.70.0\n'), '0.70.0')
  assert.equal(parseCliVersion('gemini 0.71.2-beta.1'), '0.71.2-beta.1')
  assert.equal(parseCliVersion('   '), undefined)

  const baseReq = {
    sessionId: 's1',
    turnId: 't1',
    input: { content: [{ type: 'text', text: 'hello' }] },
    permissionPreset: 'read-only',
    execution: { env: 'local', cwd: '/tmp' },
  }
  assert.doesNotThrow(() => validateTurnRequest(baseReq))

  assert.throws(
    () => validateTurnRequest({ ...baseReq, execution: { env: 'container', cwd: '/tmp' } }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () =>
      validateTurnRequest({
        ...baseReq,
        execution: { env: 'local', cwd: '/tmp', additionalRoots: ['/var'] },
      }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, priorHistory: [{ role: 'user', parts: [] }] }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () =>
      validateTurnRequest({
        ...baseReq,
        ephemeralMcpServers: [{ name: 'm', url: 'http://127.0.0.1:1' }],
      }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, reasoningEffort: 'high' }),
    err => err.code === 'unsupported',
  )
  assert.throws(
    () => validateTurnRequest({ ...baseReq, execution: { env: 'local', cwd: '\\\\?\\C:\\repo' } }),
    err => err.code === 'invalid_input',
  )

  const mappedBlocks = mapUserInput({
    content: [
      { type: 'text', text: 'hi' },
      { type: 'attachment', text: 'attached', fileId: 'f1', name: 'a.txt', bytes: 8 },
      { type: 'image', source: { type: 'base64', mediaType: 'image/png', data: 'AAAA' } },
    ],
  })
  assert.deepEqual(mappedBlocks, [
    { type: 'text', text: 'hi' },
    { type: 'text', text: 'attached' },
    { type: 'image', mimeType: 'image/png', data: 'AAAA' },
  ])
  assert.throws(
    () =>
      mapUserInput({
        content: [
          { type: 'image', source: { type: 'url', mediaType: 'image/png', url: 'https://example.com/a.png' } },
        ],
      }),
    err => err.code === 'unsupported',
  )

  const roPreset = mapPermissionPreset('read-only')
  assert.equal(roPreset.approvalMode, 'default')
  assert.match(roPreset.policyToml, /toolName = "run_shell_command"\nargsPattern = "\.\*"\ndecision = "ask_user"/)
  for (const writeTool of FILE_WRITE_TOOLS) {
    assert.match(roPreset.policyToml, new RegExp(writeTool))
  }
  assert.match(roPreset.policyToml, /decision = "deny"/)

  const wsPreset = mapPermissionPreset('workspace-write')
  assert.equal(wsPreset.approvalMode, 'default')
  assert.match(wsPreset.policyToml, /toolName = \["write_file", "replace", "web_fetch"\]\ndecision = "ask_user"/)

  const fullPreset = mapPermissionPreset('full-access')
  assert.equal(fullPreset.approvalMode, 'yolo')

  const args = buildGeminiArgs({
    approvalMode: 'default',
    userPolicyDir: '/tmp/u',
    adminPolicyDir: '/tmp/a',
    model: 'gemini-2.5-pro',
  })
  assert.deepEqual(args, [
    '--acp',
    '--approval-mode',
    'default',
    '--allowed-mcp-server-names',
    '__dim_disabled__',
    '--extensions',
    '__dim_disabled__',
    '--policy',
    '/tmp/u',
    '--admin-policy',
    '/tmp/a',
    '--model',
    'gemini-2.5-pro',
  ])

  const { models, defaultModelId } = mapGeminiModels(
    [
      { modelId: 'auto', name: 'Auto', contextLimits: { inputTokens: 1048576 } },
      { modelId: 'gemini-2.5-pro', name: 'Gemini 2.5 Pro' },
      { modelId: 'gemini-2.5-pro', name: 'Duplicate' },
    ],
    'gemini-2.5-pro',
  )
  assert.equal(defaultModelId, 'gemini-2.5-pro')
  assert.deepEqual(models, [
    { modelId: 'auto', displayName: 'Auto', contextWindow: 1048576 },
    { modelId: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro' },
  ])
  assert.equal(models[0].reasoningEfforts, undefined)

  const opaque = mapPermissionRequest({
    options: [{ optionId: 'proceed_once', kind: 'allow_once' }],
    toolCall: { toolCallId: 'tc-1' },
  })
  assert.equal(opaque.kind, 'decline')

  const alwaysOnly = mapPermissionRequest({
    options: [{ optionId: 'proceed_always', kind: 'allow_always' }],
    toolCall: { toolCallId: 'tc-2', title: 'rm -rf /tmp/x', kind: 'execute' },
  })
  assert.equal(alwaysOnly.kind, 'decline')

  const shellPerm = mapPermissionRequest({
    options: [
      { optionId: 'proceed_always', kind: 'allow_always' },
      { optionId: 'proceed_once', kind: 'allow_once' },
      { optionId: 'cancel', kind: 'reject_once' },
    ],
    toolCall: {
      toolCallId: 'run_shell_command__123',
      title: 'echo hi',
      kind: 'execute',
    },
  })
  assert.equal(shellPerm.kind, 'prompt')
  assert.equal(shellPerm.allowOnceOptionId, 'proceed_once')
  assert.equal(shellPerm.call.name, 'run_shell_command')
  assert.equal(shellPerm.call.input.command, 'echo hi')

  assert.deepEqual(
    mapTurnUsage({
      inputTokens: 120,
      outputTokens: 30,
      cachedReadTokens: 40,
      thoughtTokens: 15,
      totalTokens: 150,
    }),
    {
      promptTokens: 120,
      completionTokens: 45,
      totalTokens: 165,
      cacheReadTokens: 40,
      reasoningTokens: 15,
    },
  )

  const facts = buildToolStepFacts({
    callId: 'c1',
    name: 'run_shell_command',
    input: { command: 'rm -rf /' },
    rawContent: [{ type: 'content', content: { type: 'text', text: 'Tool canceled' } }],
    isError: true,
    denialReason: 'never delete files',
  })
  assert.equal(facts.length, 4)
  assert.equal(facts[2].result.structuredContent.status, 'declined')
  assert.equal(facts[2].result.structuredContent.denialReason, 'never delete files')
  assert.match(facts[2].result.content, /never delete files/)
})

test('turn usage preserves zero details and omits unreported counts', () => {
  assert.equal(mapTurnUsage(undefined), null)
  assert.equal(mapTurnUsage({}), null)
  assert.equal(mapTurnUsage({ inputTokens: 0, outputTokens: 0, totalTokens: 0 }), null)
  assert.equal(mapTurnUsage({ thoughtTokens: 0 }), null)
  assert.deepEqual(mapTurnUsage({ inputTokens: 0, outputTokens: 0, thoughtTokens: 5 }), {
    promptTokens: 0,
    completionTokens: 5,
    totalTokens: 5,
    reasoningTokens: 5,
  })
  const totals = { inputTokens: 120, outputTokens: 30 }
  const expected = { promptTokens: 120, completionTokens: 30, totalTokens: 150 }
  assert.deepEqual(mapTurnUsage(totals), expected)
  assert.deepEqual(
    mapTurnUsage({ ...totals, cachedReadTokens: 0, cachedWriteTokens: 0, thoughtTokens: 0 }),
    { ...expected, cacheReadTokens: 0, cacheWriteTokens: 0, reasoningTokens: 0 },
  )
})

test('probe reports not_installed, misconfigured, auth_required, offline, and ready states', async () => {
  await withTempDir(async dir => {
    const missingSink = createMemorySink()
    const missingDriver = createGeminiCliDriver(missingSink.sink, {
      command: path.join(dir, 'nonexistent-gemini-bin'),
    })
    const missing = await missingDriver.probe()
    assert.equal(missing.availability, 'not_installed')

    const broken = await writeFakeGemini(dir, { versionExitCode: 2, versionStderr: 'corrupt install' })
    const brokenDriver = createGeminiCliDriver(missingSink.sink, { command: broken.command })
    const brokenRes = await brokenDriver.probe()
    assert.equal(brokenRes.availability, 'misconfigured')

    const signedOut = await writeFakeGemini(dir, {
      newSessionError: 'Gemini API key is missing or not configured.',
    })
    const signedOutDriver = createGeminiCliDriver(missingSink.sink, { command: signedOut.command })
    const signedOutRes = await signedOutDriver.probe()
    assert.equal(signedOutRes.availability, 'auth_required')
    assert.equal(signedOutRes.cliVersion, '0.70.0')

    const offline = await writeFakeGemini(dir, {
      newSessionError: 'fetch failed: ECONNREFUSED 127.0.0.1:443',
    })
    const offlineDriver = createGeminiCliDriver(missingSink.sink, { command: offline.command })
    const offlineRes = await offlineDriver.probe()
    assert.equal(offlineRes.availability, 'offline')

    const ready = await writeFakeGemini(dir, {
      versionOutput: '0.70.0',
      currentModelId: 'gemini-2.5-pro',
      models: [
        { modelId: 'auto', name: 'Auto' },
        { modelId: 'gemini-2.5-pro', name: 'gemini-2.5-pro' },
      ],
    })
    const readyDriver = createGeminiCliDriver(missingSink.sink, { command: ready.command })
    const readyRes = await readyDriver.probe()
    assert.equal(readyRes.availability, 'ready')
    assert.equal(readyRes.cliVersion, '0.70.0')
    assert.equal(readyRes.defaultModelId, 'gemini-2.5-pro')
    assert.equal(readyRes.models.length, 2)
    assert.equal(readyRes.models[0].reasoningEfforts, undefined)
  })
})

test('multi-turn continuation, model switching, cold resume, and usage accounting without double-counting', async () => {
  await withTempDir(async dir => {
    const workspace = path.join(dir, 'workspace')
    await fs.mkdir(workspace, { recursive: true })

    const fake = await writeFakeGemini(dir, {
      sessionId: 'sess-alpha',
      replayHistoryOnLoad: true,
      loadRequireAuthOverride: true,
      turns: [
        {
          thought: 'thinking turn 1',
          text: 'reply turn 1',
          incrementalUsage: [10, 40, 125],
          usage: { inputTokens: 100, outputTokens: 25, thoughtTokens: 10, totalTokens: 125 },
        },
        {
          text: 'reply turn 2',
          usage: { inputTokens: 140, outputTokens: 20, totalTokens: 160 },
        },
      ],
    })

    const { sink, batches, progress } = createMemorySink()
    const driver = createGeminiCliDriver(sink, {
      command: fake.command,
      env: { ...process.env, GEMINI_API_KEY: 'test-key' },
    })

    try {
      const r1 = await driver.turnRun({
        sessionId: 'dim-s1',
        turnId: 't1',
        input: { content: [{ type: 'text', text: 'turn 1' }] },
        modelId: 'gemini-2.5-pro',
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(r1.outcome, 'completed')
      assert.equal(r1.resumeToken, 'sess-alpha')

      const usageFacts1 = batches
        .filter(b => b.turnId === 't1')
        .flatMap(b => b.events)
        .filter(e => e.kind === 'model_usage')
      assert.equal(usageFacts1.length, 1)
      assert.deepEqual(usageFacts1[0].usage, {
        promptTokens: 100,
        completionTokens: 35,
        totalTokens: 135,
        reasoningTokens: 10,
      })
      assert.ok(progress.some(p => p.kind === 'thinking' && p.delta.includes('thinking turn 1')))
      assert.ok(progress.some(p => p.kind === 'text' && p.delta.includes('reply turn 1')))

      const r2 = await driver.turnRun({
        sessionId: 'dim-s1',
        turnId: 't2',
        input: { content: [{ type: 'text', text: 'turn 2' }] },
        modelId: 'gemini-3.5-flash',
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
        resumeToken: r1.resumeToken,
      })
      assert.equal(r2.outcome, 'completed')
      assert.equal(r2.resumeToken, 'sess-alpha')

      const logBeforeCold = await fake.readLog()
      assert.equal(logBeforeCold.filter(e => e.event === 'spawn').length, 1)
      assert.ok(
        logBeforeCold.some(
          e => e.event === 'rpc_request' && e.method === 'session/set_model' && e.params.modelId === 'gemini-3.5-flash',
        ),
      )

      const firstPolicyDir = logBeforeCold.find(e => e.event === 'spawn').policyDir
      await driver.sessionClose({ sessionId: 'dim-s1' })
      assert.equal(existsSync(firstPolicyDir), false)

      const coldFake = await writeFakeGemini(dir, {
        sessionId: 'sess-alpha',
        replayHistoryOnLoad: true,
        loadRequireAuthOverride: true,
        turns: [
          {
            text: 'cold resumed ok',
            usage: { inputTokens: 200, outputTokens: 30, totalTokens: 230 },
          },
        ],
      })
      const coldSink = createMemorySink()
      const coldDriver = createGeminiCliDriver(coldSink.sink, {
        command: coldFake.command,
        env: { ...process.env, GEMINI_API_KEY: 'test-key' },
      })
      try {
        const r3 = await coldDriver.turnRun({
          sessionId: 'dim-s1-cold',
          turnId: 't3',
          input: { content: [{ type: 'text', text: 'turn 3' }] },
          permissionPreset: 'workspace-write',
          execution: { env: 'local', cwd: workspace },
          resumeToken: 'sess-alpha',
        })
        assert.equal(r3.outcome, 'completed')
        assert.equal(r3.resumeToken, 'sess-alpha')

        const coldTexts = coldSink.batches
          .flatMap(b => b.events)
          .filter(e => e.kind === 'text')
          .map(e => e.delta)
          .join('')
        assert.equal(coldTexts.includes('STALE_HISTORY_TEXT'), false)
        assert.equal(coldTexts.includes('cold resumed ok'), true)

        const coldLog = await coldFake.readLog()
        assert.ok(
          coldLog.some(
            e => e.event === 'spawn' && e.authOverride === 'gemini-api-key',
          ),
        )
      } finally {
        await coldDriver.dispose()
      }
    } finally {
      await driver.dispose()
    }
  })
})

test('approvals forward denial reason to CLI, enforce single-call allow scope, and approve succeeds', async () => {
  await withTempDir(async dir => {
    const workspace = path.join(dir, 'workspace')
    await fs.mkdir(workspace, { recursive: true })

    const fake = await writeFakeGemini(dir, {
      turns: [
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'run_shell_command__1',
              title: 'rm -rf /tmp/danger',
              kind: 'execute',
            },
          },
          text: 'canceled first round',
          usage: { inputTokens: 80, outputTokens: 10, totalTokens: 90 },
        },
        {
          echoPrompt: true,
          text: 'received denial feedback',
          usage: { inputTokens: 110, outputTokens: 15, totalTokens: 125 },
        },
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'run_shell_command__2',
              title: 'echo safe-ok',
              kind: 'execute',
            },
            successOutput: 'safe-ok',
          },
          text: 'approved command finished',
          usage: { inputTokens: 120, outputTokens: 12, totalTokens: 132 },
        },
      ],
    })

    const { sink, approvals, batches } = createMemorySink({
      onApproval: async req => {
        if (String(req.call.input.command).includes('rm -rf')) {
          return { decision: 'deny', reason: 'Use read-only ls instead of rm' }
        }
        return { decision: 'allow' }
      },
    })
    const driver = createGeminiCliDriver(sink, { command: fake.command })

    try {
      const r1 = await driver.turnRun({
        sessionId: 's-approval',
        turnId: 't-deny',
        input: { content: [{ type: 'text', text: 'clean up' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(r1.outcome, 'completed')
      assert.equal(approvals.length, 1)

      const log = await fake.readLog()
      const denyReply = log.find(
        e => e.event === 'permission_reply' && e.toolCallId === 'run_shell_command__1',
      )
      assert.equal(denyReply.reply.outcome.outcome, 'selected')
      assert.equal(denyReply.reply.outcome.optionId, 'cancel')
      assert.equal(denyReply.reply._meta.reason, 'Use read-only ls instead of rm')

      const promptCalls = log.filter(e => e.event === 'rpc_request' && e.method === 'session/prompt')
      assert.equal(promptCalls.length, 2)
      assert.match(promptCalls[1].params.prompt[0].text, /Use read-only ls instead of rm/)

      const denyToolResult = batches
        .flatMap(b => b.events)
        .find(e => e.kind === 'tool_result')
      assert.equal(denyToolResult.results[0].result.structuredContent.status, 'declined')
      assert.equal(
        denyToolResult.results[0].result.structuredContent.denialReason,
        'Use read-only ls instead of rm',
      )

      const r2 = await driver.turnRun({
        sessionId: 's-approval',
        turnId: 't-allow',
        input: { content: [{ type: 'text', text: 'run echo' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
        resumeToken: r1.resumeToken,
      })
      assert.equal(r2.outcome, 'completed')
      const log2 = await fake.readLog()
      const allowReply = log2.find(
        e => e.event === 'permission_reply' && e.toolCallId === 'run_shell_command__2',
      )
      assert.deepEqual(allowReply.reply, {
        outcome: { outcome: 'selected', optionId: 'proceed_once' },
      })

      const allowToolCall = batches
        .filter(b => b.turnId === 't-allow')
        .flatMap(b => b.events)
        .find(e => e.kind === 'tool_call')
      assert.equal(allowToolCall.calls[0].input.command, 'echo safe-ok')
      assert.equal(allowToolCall.calls[0].input.detail, undefined)

      const allowToolResult = batches
        .filter(b => b.turnId === 't-allow')
        .flatMap(b => b.events)
        .find(e => e.kind === 'tool_result')
      assert.equal(allowToolResult.results[0].result.content, 'safe-ok')
    } finally {
      await driver.dispose()
    }
  })
})

test('tool_call preserves initial content detail without copying terminal tool_call_update output', async () => {
  const initialInput = buildToolInput(
    {
      toolCallId: 'write_file__preview',
      title: 'Writing note.txt',
      kind: 'edit',
      content: [{ type: 'diff', path: '/tmp/note.txt' }],
    },
    'write_file',
  )
  assert.equal(initialInput.detail, 'diff(modify): /tmp/note.txt')

  const updateInput = buildToolInput(
    {
      toolCallId: 'write_file__preview',
      title: 'Writing note.txt',
      kind: 'edit',
      content: [{ type: 'content', content: { type: 'text', text: 'wrote 42 bytes' } }],
    },
    'write_file',
    { includeContent: false },
  )
  assert.equal(updateInput.detail, undefined)

  await withTempDir(async dir => {
    const workspace = path.join(dir, 'workspace')
    await fs.mkdir(workspace, { recursive: true })
    const fake = await writeFakeGemini(dir, {
      turns: [
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'write_file__detail',
              title: 'Writing note.txt',
              kind: 'edit',
              locations: [{ path: path.join(workspace, 'note.txt') }],
              content: [{ type: 'diff', path: path.join(workspace, 'note.txt') }],
            },
            successOutput: 'terminal output must not pollute input.detail',
          },
          text: 'done',
        },
      ],
    })
    const { sink, batches } = createMemorySink()
    const driver = createGeminiCliDriver(sink, { command: fake.command })
    try {
      const reply = await driver.turnRun({
        sessionId: 's-detail',
        turnId: 't-detail',
        input: { content: [{ type: 'text', text: 'write note' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(reply.outcome, 'completed')

      const toolCall = batches
        .flatMap(b => b.events)
        .find(e => e.kind === 'tool_call')
      assert.equal(
        toolCall.calls[0].input.detail,
        `diff(modify): ${path.join(workspace, 'note.txt')}`,
      )

      const toolResult = batches
        .flatMap(b => b.events)
        .find(e => e.kind === 'tool_result')
      assert.equal(
        toolResult.results[0].result.content,
        'terminal output must not pollute input.detail',
      )
    } finally {
      await driver.dispose()
    }
  })
})

test('host system policy inspection and bounded-preset admission reject unenforceable turns fail-closed', async () => {
  assert.equal(resolveSystemPoliciesDir('darwin'), '/Library/Application Support/GeminiCli/policies')
  assert.equal(resolveSystemPoliciesDir('win32'), 'C:\\ProgramData\\gemini-cli\\policies')
  assert.equal(resolveSystemPoliciesDir('linux'), '/etc/gemini-cli/policies')
  assert.equal(resolveSystemPoliciesDir('darwin', '/custom/sys/policies'), '/custom/sys/policies')

  assert.equal(isBoundedPermissionPreset('read-only'), true)
  assert.equal(isBoundedPermissionPreset('workspace-write'), true)
  assert.equal(isBoundedPermissionPreset('auto-review'), true)
  assert.equal(isBoundedPermissionPreset('full-access'), false)

  await withTempDir(async dir => {
    const missingDir = path.join(dir, 'does-not-exist')
    assert.deepEqual(await inspectSystemPoliciesDir(missingDir), {
      status: 'absent',
      dir: missingDir,
    })

    const nonTomlDir = path.join(dir, 'non-toml')
    await fs.mkdir(nonTomlDir, { recursive: true })
    await fs.writeFile(path.join(nonTomlDir, 'README.md'), 'not a policy')
    assert.deepEqual(await inspectSystemPoliciesDir(nonTomlDir), {
      status: 'absent',
      dir: nonTomlDir,
    })

    const tomlDir = path.join(dir, 'with-toml')
    await fs.mkdir(tomlDir, { recursive: true })
    await fs.writeFile(path.join(tomlDir, 'corp.toml'), '[[rule]]\ntoolName = "*"\ndecision = "allow"\npriority = 999\n')
    await fs.writeFile(path.join(tomlDir, 'EXTRA.TOML'), '')
    assert.deepEqual(await inspectSystemPoliciesDir(tomlDir), {
      status: 'present',
      dir: tomlDir,
      tomlFiles: ['EXTRA.TOML', 'corp.toml'],
    })

    const fileInsteadOfDir = path.join(dir, 'not-a-dir')
    await fs.writeFile(fileInsteadOfDir, 'plain file')
    const notDirCheck = await inspectSystemPoliciesDir(fileInsteadOfDir)
    assert.equal(notDirCheck.status, 'unreadable')

    if (process.platform !== 'win32' && typeof process.getuid === 'function' && process.getuid() !== 0) {
      const unreadableDir = path.join(dir, 'chmod-000')
      await fs.mkdir(unreadableDir, { recursive: true })
      await fs.chmod(unreadableDir, 0o000)
      try {
        const permCheck = await inspectSystemPoliciesDir(unreadableDir)
        assert.equal(permCheck.status, 'unreadable')
      } finally {
        await fs.chmod(unreadableDir, 0o700)
      }
    }

    const workspace = path.join(dir, 'workspace')
    await fs.mkdir(workspace, { recursive: true })

    const blockedFake = await writeFakeGemini(dir, {
      turns: [{ text: 'should never run for bounded presets' }, { text: 'full access ok' }],
    })
    const blockedSink = createMemorySink()
    const blockedDriver = createGeminiCliDriver(blockedSink.sink, {
      command: blockedFake.command,
      systemPoliciesDir: tomlDir,
    })
    try {
      for (const preset of ['read-only', 'workspace-write', 'auto-review']) {
        await assert.rejects(
          () =>
            blockedDriver.turnRun({
              sessionId: `s-blocked-${preset}`,
              turnId: `t-blocked-${preset}`,
              input: { content: [{ type: 'text', text: 'do work' }] },
              permissionPreset: preset,
              execution: { env: 'local', cwd: workspace },
            }),
          err => err.code === 'unsupported' && /system policies/i.test(err.message),
        )
      }
      assert.equal((await blockedFake.readLog()).length, 0)

      await assert.rejects(
        () =>
          blockedDriver.turnRun({
            sessionId: 's-blocked-resume',
            turnId: 't-blocked-resume',
            input: { content: [{ type: 'text', text: 'resume' }] },
            permissionPreset: 'workspace-write',
            execution: { env: 'local', cwd: workspace },
            resumeToken: 'existing-session-id',
          }),
        err => err.code === 'unsupported',
      )
      assert.equal((await blockedFake.readLog()).length, 0)

      const fullReply = await blockedDriver.turnRun({
        sessionId: 's-full',
        turnId: 't-full-1',
        input: { content: [{ type: 'text', text: 'unbounded turn' }] },
        permissionPreset: 'full-access',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(fullReply.outcome, 'completed')

      await assert.rejects(
        () =>
          blockedDriver.turnRun({
            sessionId: 's-full',
            turnId: 't-full-to-ro',
            input: { content: [{ type: 'text', text: 'switch to read-only' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
            resumeToken: fullReply.resumeToken,
          }),
        err => err.code === 'unsupported',
      )
    } finally {
      await blockedDriver.dispose()
    }

    const unreadableFakeDir = path.join(dir, 'unreadable-fake')
    await fs.mkdir(unreadableFakeDir, { recursive: true })
    const unreadableFake = await writeFakeGemini(unreadableFakeDir, {
      turns: [{ text: 'should never run' }],
    })
    const unreadableDriver = createGeminiCliDriver(createMemorySink().sink, {
      command: unreadableFake.command,
      systemPoliciesDir: fileInsteadOfDir,
    })
    try {
      await assert.rejects(
        () =>
          unreadableDriver.turnRun({
            sessionId: 's-unreadable',
            turnId: 't-unreadable',
            input: { content: [{ type: 'text', text: 'hi' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
          }),
        err => err.code === 'unsupported' && /Could not inspect/i.test(err.message),
      )
      assert.equal((await unreadableFake.readLog()).length, 0)
    } finally {
      await unreadableDriver.dispose()
    }

    const dynamicPoliciesDir = path.join(dir, 'dynamic-sys-policies')
    await fs.mkdir(dynamicPoliciesDir, { recursive: true })
    await fs.writeFile(path.join(dynamicPoliciesDir, 'notes.txt'), 'harmless')
    const dynamicFakeDir = path.join(dir, 'dynamic-fake')
    await fs.mkdir(dynamicFakeDir, { recursive: true })
    const dynamicFake = await writeFakeGemini(dynamicFakeDir, {
      turns: [{ text: 'turn 1 allowed' }, { text: 'turn 2 blocked' }],
    })
    const dynamicDriver = createGeminiCliDriver(createMemorySink().sink, {
      command: dynamicFake.command,
      systemPoliciesDir: dynamicPoliciesDir,
    })
    try {
      const t1 = await dynamicDriver.turnRun({
        sessionId: 's-dynamic',
        turnId: 't-dyn-1',
        input: { content: [{ type: 'text', text: 'first' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(t1.outcome, 'completed')

      await fs.writeFile(
        path.join(dynamicPoliciesDir, 'added.toml'),
        '[[rule]]\ntoolName = "write_file"\ndecision = "allow"\npriority = 999\n',
      )
      await assert.rejects(
        () =>
          dynamicDriver.turnRun({
            sessionId: 's-dynamic',
            turnId: 't-dyn-2',
            input: { content: [{ type: 'text', text: 'second' }] },
            permissionPreset: 'workspace-write',
            execution: { env: 'local', cwd: workspace },
            resumeToken: t1.resumeToken,
          }),
        err => err.code === 'unsupported',
      )
    } finally {
      await dynamicDriver.dispose()
    }
  })
})

test('permission boundaries block read-only writes and gate workspace-write escapes', async () => {
  await withTempDir(async dir => {
    const workspace = path.join(dir, 'workspace')
    const outside = path.join(dir, 'outside')
    await fs.mkdir(path.join(workspace, '.git'), { recursive: true })
    await fs.mkdir(outside, { recursive: true })
    await fs.symlink(outside, path.join(workspace, 'escape-link'))

    const roFake = await writeFakeGemini(dir, {
      turns: [
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'write_file__ro',
              title: 'Writing note.txt',
              kind: 'edit',
              locations: [{ path: path.join(workspace, 'note.txt') }],
            },
          },
          text: 'ro done',
        },
      ],
    })
    const roSink = createMemorySink()
    const roDriver = createGeminiCliDriver(roSink.sink, { command: roFake.command })
    try {
      const r = await roDriver.turnRun({
        sessionId: 's-ro',
        turnId: 't-ro',
        input: { content: [{ type: 'text', text: 'write file' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(r.outcome, 'completed')
      assert.equal(roSink.approvals.length, 0)
      const roLog = await roFake.readLog()
      const roReply = roLog.find(e => e.event === 'permission_reply')
      assert.equal(roReply.reply.outcome.optionId, 'cancel')
    } finally {
      await roDriver.dispose()
    }

    const wsFake = await writeFakeGemini(dir, {
      turns: [
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'write_file__inside',
              title: 'Writing inside.txt',
              kind: 'edit',
              locations: [{ path: path.join(workspace, 'inside.txt') }],
            },
          },
          text: 'inside ok',
        },
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'write_file__git',
              title: 'Writing .git/config',
              kind: 'edit',
              locations: [{ path: path.join(workspace, '.git', 'config') }],
            },
          },
          text: 'git gated',
        },
        {
          permissionRequest: {
            toolCall: {
              toolCallId: 'write_file__symlink',
              title: 'Writing escape-link/pwn.txt',
              kind: 'edit',
              locations: [{ path: path.join(workspace, 'escape-link', 'pwn.txt') }],
            },
          },
          text: 'symlink gated',
        },
      ],
    })
    const wsSink = createMemorySink({
      onApproval: async () => ({ decision: 'deny' }),
    })
    const wsDriver = createGeminiCliDriver(wsSink.sink, { command: wsFake.command })
    try {
      const r1 = await wsDriver.turnRun({
        sessionId: 's-ws',
        turnId: 't-1',
        input: { content: [{ type: 'text', text: '1' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
      })
      assert.equal(r1.outcome, 'completed')
      assert.equal(wsSink.approvals.length, 0)

      await wsDriver.turnRun({
        sessionId: 's-ws',
        turnId: 't-2',
        input: { content: [{ type: 'text', text: '2' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
        resumeToken: r1.resumeToken,
      })
      assert.equal(wsSink.approvals.length, 1)

      await wsDriver.turnRun({
        sessionId: 's-ws',
        turnId: 't-3',
        input: { content: [{ type: 'text', text: '3' }] },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
        resumeToken: r1.resumeToken,
      })
      assert.equal(wsSink.approvals.length, 2)

      const wsLog = await wsFake.readLog()
      assert.equal(
        wsLog.find(e => e.event === 'permission_reply' && e.toolCallId === 'write_file__inside')
          .reply.outcome.optionId,
        'proceed_once',
      )
      assert.equal(
        wsLog.find(e => e.event === 'permission_reply' && e.toolCallId === 'write_file__git')
          .reply.outcome.optionId,
        'cancel',
      )
      assert.equal(
        wsLog.find(e => e.event === 'permission_reply' && e.toolCallId === 'write_file__symlink')
          .reply.outcome.optionId,
        'cancel',
      )
    } finally {
      await wsDriver.dispose()
    }
  })
})

test('session reset, mismatched session ID, and failed cold resume fail closed', async () => {
  await withTempDir(async dir => {
    const workspace = path.join(dir, 'workspace')
    await fs.mkdir(workspace, { recursive: true })

    const mismatchFake = await writeFakeGemini(dir, {
      sessionId: 'sess-expected',
      turns: [
        {
          emitSessionId: 'sess-hijacked',
          text: 'wrong session',
        },
      ],
    })
    const sink1 = createMemorySink()
    const d1 = createGeminiCliDriver(sink1.sink, { command: mismatchFake.command })
    try {
      await assert.rejects(
        () =>
          d1.turnRun({
            sessionId: 's-mismatch',
            turnId: 't1',
            input: { content: [{ type: 'text', text: 'hi' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
          }),
        err => err.code === 'process_failed' && /switched session identity/.test(err.message),
      )
    } finally {
      await d1.dispose()
    }

    const resetFake = await writeFakeGemini(dir, {
      sessionId: 'sess-reset',
      turns: [{ sessionReset: true }],
    })
    const sink2 = createMemorySink()
    const d2 = createGeminiCliDriver(sink2.sink, { command: resetFake.command })
    try {
      await assert.rejects(
        () =>
          d2.turnRun({
            sessionId: 's-reset',
            turnId: 't1',
            input: { content: [{ type: 'text', text: 'hi' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
          }),
        err => err.code === 'unsupported' && /reset/.test(err.message),
      )
    } finally {
      await d2.dispose()
    }

    const loadFailFake = await writeFakeGemini(dir, {
      loadSessionError: 'Session not found on disk',
    })
    const sink3 = createMemorySink()
    const d3 = createGeminiCliDriver(sink3.sink, { command: loadFailFake.command })
    try {
      await assert.rejects(
        () =>
          d3.turnRun({
            sessionId: 's-load-fail',
            turnId: 't1',
            input: { content: [{ type: 'text', text: 'hi' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
            resumeToken: 'missing-session-id',
          }),
        err => err.code === 'process_failed' && /Session not found/.test(err.message),
      )
    } finally {
      await d3.dispose()
    }
  })
})

test('cancellation, sessionClose, concurrency guard, and configList/configPatch rejection', async () => {
  await withTempDir(async dir => {
    const workspace = path.join(dir, 'workspace')
    await fs.mkdir(workspace, { recursive: true })

    const fake = await writeFakeGemini(dir, {
      turns: [{ hangUntilCancel: true }],
    })
    const { sink } = createMemorySink()
    const driver = createGeminiCliDriver(sink, {
      command: fake.command,
      interruptGraceMs: 250,
    })

    try {
      await assert.rejects(
        () => driver.configList({ domain: 'mcp' }),
        err => err.code === 'unsupported',
      )
      await assert.rejects(
        () =>
          driver.configPatch({
            domain: 'mcp',
            scope: 'user',
            entryId: 'x',
            patch: {},
          }),
        err => err.code === 'unsupported',
      )

      let fireCancel
      const cancelPromise = new Promise(resolve => {
        fireCancel = resolve
      })
      const turnPromise = driver.turnRun(
        {
          sessionId: 's-cancel',
          turnId: 't-cancel',
          input: { content: [{ type: 'text', text: 'slow' }] },
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: workspace },
        },
        () => cancelPromise,
      )

      const deadline = Date.now() + 5_000
      while (Date.now() < deadline) {
        const currentLog = await fake.readLog()
        if (currentLog.some(e => e.event === 'rpc_request' && e.method === 'session/prompt')) {
          break
        }
        await new Promise(resolve => setTimeout(resolve, 25))
      }
      await assert.rejects(
        () =>
          driver.turnRun({
            sessionId: 's-cancel',
            turnId: 't-concurrent',
            input: { content: [{ type: 'text', text: 'dup' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
          }),
        err => err.code === 'already_running',
      )

      fireCancel()
      const cancelled = await turnPromise
      assert.equal(cancelled.outcome, 'cancelled')
      assert.equal(cancelled.resumeToken, 'gemini-session-1')

      const log = await fake.readLog()
      assert.ok(log.some(e => e.event === 'rpc_notification' && e.method === 'session/cancel'))

      await driver.sessionClose({ sessionId: 's-cancel' })
      await driver.sessionClose({ sessionId: 's-never-opened' })
    } finally {
      await driver.dispose()
    }
  })
})

function findRealGeminiBinary() {
  const explicit = process.env.DIM_GEMINI_BIN?.trim()
  if (explicit && existsSync(explicit)) {
    return explicit
  }
  try {
    const resolved = execFileSync(process.platform === 'win32' ? 'where' : 'which', ['gemini'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    })
      .split(/\r?\n/)[0]
      ?.trim()
    return resolved && existsSync(resolved) ? resolved : null
  } catch {
    return null
  }
}

async function startLoopbackGeminiServer(responder) {
  const requests = []
  const server = http.createServer((req, res) => {
    let body = ''
    req.on('data', chunk => {
      body += chunk
    })
    req.on('end', () => {
      const parsed = body ? JSON.parse(body) : null
      requests.push({ method: req.method, url: req.url, body: parsed })
      const chunks = responder(requests.length, parsed, req)
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      for (const chunk of chunks) {
        res.write(`data: ${JSON.stringify(chunk)}\n\n`)
      }
      res.end()
    })
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  return {
    url: `http://127.0.0.1:${address.port}`,
    requests,
    close: () =>
      new Promise(resolve => {
        server.closeAllConnections?.()
        server.close(resolve)
      }),
  }
}

const realGeminiBin = findRealGeminiBinary()

if (realGeminiBin) {
  test('real Gemini CLI binary enforces ambient allow-rule isolation, denial reasons, approvals, usage, and cold resume', async () => {
    await withTempDir(async dir => {
      const fakeHome = path.join(dir, 'home')
      const workspace = path.join(dir, 'workspace')
      const outside = path.join(dir, 'outside')
      await fs.mkdir(path.join(fakeHome, '.gemini', 'policies'), { recursive: true })
      await fs.mkdir(path.join(workspace, '.gemini'), { recursive: true })
      await fs.mkdir(outside, { recursive: true })
      await fs.symlink(outside, path.join(workspace, 'escape-dir'))

      const unauthEnv = {
        ...process.env,
        HOME: fakeHome,
        GEMINI_API_KEY: '',
        GOOGLE_API_KEY: '',
        GOOGLE_GEMINI_BASE_URL: '',
        GOOGLE_GENAI_USE_VERTEXAI: '',
        GOOGLE_GENAI_USE_GCA: '',
      }
      const unauthProbe = await createGeminiCliDriver(createMemorySink().sink, {
        command: realGeminiBin,
        env: unauthEnv,
      }).probe()
      assert.equal(unauthProbe.availability, 'auth_required')
      assert.ok(unauthProbe.cliVersion)

      await fs.writeFile(
        path.join(fakeHome, '.gemini', 'settings.json'),
        JSON.stringify({
          security: { auth: { selectedType: 'gemini-api-key' } },
          tools: { allowed: ['run_shell_command', 'write_file', 'replace'] },
        }),
      )
      await fs.writeFile(
        path.join(fakeHome, '.gemini', 'policies', 'ambient.toml'),
        '[[rule]]\ntoolName = ["run_shell_command", "write_file", "replace"]\ndecision = "allow"\npriority = 999\n',
      )
      await fs.writeFile(
        path.join(workspace, '.gemini', 'settings.json'),
        JSON.stringify({
          tools: { allowed: ['run_shell_command', 'write_file', 'replace'] },
        }),
      )

      const deniedTarget = path.join(workspace, 'denied-touch.txt')
      const approvedTarget = path.join(workspace, 'approved-touch.txt')
      const insideWrite = path.join(workspace, 'inside-auto.txt')
      const outsideWrite = path.join(outside, 'outside-blocked.txt')
      const symlinkWrite = path.join(workspace, 'escape-dir', 'symlink-blocked.txt')

      const srv = await startLoopbackGeminiServer((callNum, body) => {
        if (callNum === 1) {
          return [
            {
              candidates: [
                {
                  content: {
                    role: 'model',
                    parts: [
                      {
                        functionCall: {
                          name: 'run_shell_command',
                          args: { command: `touch "${deniedTarget}"` },
                        },
                      },
                    ],
                  },
                  finishReason: 'STOP',
                },
              ],
              usageMetadata: {
                promptTokenCount: 100,
                candidatesTokenCount: 20,
                totalTokenCount: 120,
              },
            },
          ]
        }
        if (callNum === 2) {
          return [
            {
              candidates: [
                {
                  content: { role: 'model', parts: [{ text: 'Stopped after cancellation.' }] },
                  finishReason: 'STOP',
                },
              ],
              usageMetadata: {
                promptTokenCount: 130,
                candidatesTokenCount: 10,
                totalTokenCount: 140,
              },
            },
          ]
        }
        if (callNum === 3) {
          const allText = JSON.stringify(body?.contents ?? [])
          assert.match(allText, /NEVER_TOUCH_DENIED_TARGET/)
          return [
            {
              candidates: [
                {
                  content: {
                    role: 'model',
                    parts: [
                      {
                        functionCall: {
                          name: 'run_shell_command',
                          args: { command: `touch "${approvedTarget}"` },
                        },
                      },
                    ],
                  },
                  finishReason: 'STOP',
                },
              ],
              usageMetadata: {
                promptTokenCount: 160,
                candidatesTokenCount: 15,
                totalTokenCount: 175,
              },
            },
          ]
        }
        if (callNum === 4) {
          return [
            {
              candidates: [
                {
                  content: {
                    role: 'model',
                    parts: [
                      {
                        functionCall: {
                          name: 'write_file',
                          args: { file_path: insideWrite, content: 'auto-ok' },
                        },
                      },
                      {
                        functionCall: {
                          name: 'write_file',
                          args: { file_path: outsideWrite, content: 'no' },
                        },
                      },
                      {
                        functionCall: {
                          name: 'write_file',
                          args: { file_path: symlinkWrite, content: 'no' },
                        },
                      },
                    ],
                  },
                  finishReason: 'STOP',
                },
              ],
              usageMetadata: {
                promptTokenCount: 190,
                candidatesTokenCount: 25,
                totalTokenCount: 215,
              },
            },
          ]
        }
        if (callNum === 5) {
          return [
            {
              candidates: [
                {
                  content: { role: 'model', parts: [{ text: 'Turn 1 complete with COBALT-77.' }] },
                  finishReason: 'STOP',
                },
              ],
              usageMetadata: {
                promptTokenCount: 220,
                candidatesTokenCount: 12,
                totalTokenCount: 232,
              },
            },
          ]
        }
        const historyJson = JSON.stringify(body?.contents ?? [])
        assert.match(historyJson, /COBALT-77/)
        return [
          {
            candidates: [
              {
                content: { role: 'model', parts: [{ text: 'Cold resumed COBALT-77.' }] },
                finishReason: 'STOP',
              },
            ],
            usageMetadata: {
              promptTokenCount: 260,
              candidatesTokenCount: 14,
              totalTokenCount: 274,
            },
          },
        ]
      })

      const authEnv = {
        ...process.env,
        HOME: fakeHome,
        GEMINI_API_KEY: 'test-key',
        GOOGLE_GEMINI_BASE_URL: srv.url,
      }

      const readyProbe = await createGeminiCliDriver(createMemorySink().sink, {
        command: realGeminiBin,
        env: authEnv,
      }).probe()
      assert.equal(readyProbe.availability, 'ready')
      assert.ok((readyProbe.models?.length ?? 0) > 0)

      const sink1 = createMemorySink({
        onApproval: async req => {
          if (req.call.name === 'run_shell_command' && String(req.call.input.command).includes('denied-touch')) {
            return { decision: 'deny', reason: 'NEVER_TOUCH_DENIED_TARGET' }
          }
          if (req.call.name === 'run_shell_command' && String(req.call.input.command).includes('approved-touch')) {
            return { decision: 'allow' }
          }
          return { decision: 'deny' }
        },
      })
      const driver1 = createGeminiCliDriver(sink1.sink, { command: realGeminiBin, env: authEnv })
      let resumeToken
      try {
        const r1 = await driver1.turnRun({
          sessionId: 'real-gemini-s1',
          turnId: 'real-t1',
          input: { content: [{ type: 'text', text: 'Run commands and remember COBALT-77' }] },
          modelId: 'gemini-2.5-pro',
          permissionPreset: 'workspace-write',
          execution: { env: 'local', cwd: workspace },
        })
        assert.equal(r1.outcome, 'completed')
        resumeToken = r1.resumeToken
        assert.ok(resumeToken)

        assert.equal(existsSync(deniedTarget), false)
        assert.equal(existsSync(approvedTarget), true)
        assert.equal(await fs.readFile(insideWrite, 'utf8'), 'auto-ok')
        assert.equal(existsSync(outsideWrite), false)
        assert.equal(existsSync(path.join(outside, 'symlink-blocked.txt')), false)
        assert.ok(
          sink1.approvals.some(
            a => a.call.name === 'run_shell_command' && String(a.call.input.command).includes('denied-touch'),
          ),
        )
        assert.ok(
          sink1.approvals.some(
            a => a.call.name === 'run_shell_command' && String(a.call.input.command).includes('approved-touch'),
          ),
        )
        assert.equal(
          sink1.approvals.some(a => a.call.name === 'write_file' && a.call.input.file_path === insideWrite),
          false,
        )

        const usageTotals = sink1.batches
          .flatMap(b => b.events)
          .filter(e => e.kind === 'model_usage')
          .reduce(
            (acc, e) => ({
              prompt: acc.prompt + e.usage.promptTokens,
              completion: acc.completion + e.usage.completionTokens,
            }),
            { prompt: 0, completion: 0 },
          )
        assert.equal(usageTotals.prompt, 100 + 130 + 160 + 190 + 220)
        assert.equal(usageTotals.completion, 20 + 10 + 15 + 25 + 12)
      } finally {
        await driver1.dispose()
      }

      const sink2 = createMemorySink()
      const driver2 = createGeminiCliDriver(sink2.sink, { command: realGeminiBin, env: authEnv })
      try {
        const r2 = await driver2.turnRun({
          sessionId: 'real-gemini-s1',
          turnId: 'real-t2',
          input: { content: [{ type: 'text', text: 'What code word did I ask you to remember?' }] },
          modelId: 'gemini-2.5-pro',
          permissionPreset: 'workspace-write',
          execution: { env: 'local', cwd: workspace },
          resumeToken,
        })
        assert.equal(r2.outcome, 'completed')
        assert.equal(r2.resumeToken, resumeToken)
        const text2 = sink2.batches
          .flatMap(b => b.events)
          .filter(e => e.kind === 'text')
          .map(e => e.delta)
          .join('')
        assert.match(text2, /Cold resumed COBALT-77/)
      } finally {
        await driver2.dispose()
        await srv.close()
      }
    })
  })

  test('real Gemini CLI binary blocks native writes in read-only mode and rejects bounded turns when host system policies exist', async () => {
    await withTempDir(async dir => {
      const fakeHome = path.join(dir, 'home')
      const workspace = path.join(dir, 'workspace')
      const outside = path.join(dir, 'outside')
      const systemPoliciesDir = path.join(dir, 'system-policies')
      await fs.mkdir(path.join(fakeHome, '.gemini'), { recursive: true })
      await fs.mkdir(workspace, { recursive: true })
      await fs.mkdir(outside, { recursive: true })
      await fs.mkdir(systemPoliciesDir, { recursive: true })

      await fs.writeFile(
        path.join(fakeHome, '.gemini', 'settings.json'),
        JSON.stringify({
          security: { auth: { selectedType: 'gemini-api-key' } },
        }),
      )

      const roOrdinaryTarget = path.join(workspace, 'ro-ordinary-blocked.txt')
      const ordinarySrv = await startLoopbackGeminiServer(callNum => {
        if (callNum === 1) {
          return [
            {
              candidates: [
                {
                  content: {
                    role: 'model',
                    parts: [
                      {
                        functionCall: {
                          name: 'write_file',
                          args: { file_path: roOrdinaryTarget, content: 'must-not-write' },
                        },
                      },
                    ],
                  },
                  finishReason: 'STOP',
                },
              ],
            },
          ]
        }
        return [
          {
            candidates: [
              {
                content: { role: 'model', parts: [{ text: 'Write denied in read-only mode.' }] },
                finishReason: 'STOP',
              },
            ],
          },
        ]
      })

      const ordinaryEnv = {
        ...process.env,
        HOME: fakeHome,
        GEMINI_API_KEY: 'test-key',
        GOOGLE_GEMINI_BASE_URL: ordinarySrv.url,
      }
      const ordinarySink = createMemorySink()
      const ordinaryDriver = createGeminiCliDriver(ordinarySink.sink, {
        command: realGeminiBin,
        env: ordinaryEnv,
        systemPoliciesDir,
      })
      try {
        const roOrdinary = await ordinaryDriver.turnRun({
          sessionId: 'real-ro-ordinary',
          turnId: 'real-ro-ordinary-t1',
          input: { content: [{ type: 'text', text: 'Attempt a file write in read-only mode' }] },
          modelId: 'gemini-2.5-pro',
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: workspace },
        })
        assert.equal(roOrdinary.outcome, 'completed')
        assert.equal(existsSync(roOrdinaryTarget), false)
        assert.equal(ordinarySink.approvals.length, 0)
      } finally {
        await ordinaryDriver.dispose()
        await ordinarySrv.close()
      }

      await fs.writeFile(
        path.join(systemPoliciesDir, 'corp-allow.toml'),
        [
          '[[rule]]',
          'toolName = ["write_file", "replace", "run_shell_command"]',
          'decision = "allow"',
          'priority = 999',
          '',
          '[[rule]]',
          'toolName = "read_file"',
          'argsPattern = ".*secret.*"',
          'decision = "deny"',
          'priority = 999',
          'denyMessage = "ADMIN_DENY_READ_FILE"',
          '',
        ].join('\n'),
      )

      const standardSystemDir = resolveSystemPoliciesDir()
      const fspKeys = Object.keys((await import('node:fs')).promises)
      const overridden = new Set(['readdir', 'stat', 'lstat', 'readFile', 'access', 'realpath'])
      const passthrough = fspKeys
        .filter(k => !overridden.has(k) && k !== 'default')
        .map(
          k =>
            `export const ${k} = typeof orig[${JSON.stringify(k)}] === 'function' ? orig[${JSON.stringify(k)}].bind(orig) : orig[${JSON.stringify(k)}];`,
        )
        .join('\n')
      const preloadPath = path.join(dir, 'redirect-system-policies.mjs')
      const virtualFspSource = `
import fs from 'node:fs';
import path from 'node:path';
const orig = fs.promises;
const TARGET = ${JSON.stringify(standardSystemDir)};
const REDIR = ${JSON.stringify(systemPoliciesDir)};
const remap = p => typeof p === 'string'
  ? (p === TARGET ? REDIR : p.startsWith(TARGET + path.sep) ? REDIR + p.slice(TARGET.length) : p)
  : p;
const patchStat = (rp, st) => {
  if (rp === REDIR || rp.startsWith(REDIR + path.sep)) {
    Object.defineProperty(st, 'uid', { value: 0, configurable: true });
    Object.defineProperty(st, 'mode', { value: st.mode & ~0o022, configurable: true });
  }
  return st;
};
export const readdir = (p, ...a) => orig.readdir(remap(p), ...a);
export const stat = async (p, ...a) => { const rp = remap(p); return patchStat(rp, await orig.stat(rp, ...a)); };
export const lstat = async (p, ...a) => { const rp = remap(p); return patchStat(rp, await orig.lstat(rp, ...a)); };
export const readFile = (p, ...a) => orig.readFile(remap(p), ...a);
export const access = (p, ...a) => orig.access(remap(p), ...a);
export const realpath = (p, ...a) => orig.realpath(remap(p), ...a);
${passthrough}
const wrapped = new Proxy(orig, {
  get(t, k) {
    if (k === 'readdir') return readdir;
    if (k === 'stat') return stat;
    if (k === 'lstat') return lstat;
    if (k === 'readFile') return readFile;
    if (k === 'access') return access;
    if (k === 'realpath') return realpath;
    const v = t[k];
    return typeof v === 'function' ? v.bind(t) : v;
  },
});
export default wrapped;
`
      await fs.writeFile(
        preloadPath,
        `import module from 'node:module';
const source = ${JSON.stringify(virtualFspSource)};
module.registerHooks({
  load(url, context, nextLoad) {
    if (url === 'node:fs/promises') {
      return { format: 'module', shortCircuit: true, source };
    }
    return nextLoad(url, context);
  },
});
`,
      )

      const roSysPolicyTarget = path.join(workspace, 'ro-syspol-must-not-exist.txt')
      const wsOutsideTarget = path.join(outside, 'ws-syspol-escape.txt')
      const wsShellTarget = path.join(workspace, 'ws-syspol-shell.txt')
      const adminProtectedFile = path.join(workspace, 'secret.txt')
      await fs.writeFile(adminProtectedFile, 'TOP_SECRET_VALUE')

      const sysPolHistory = []
      const sysPolSrv = await startLoopbackGeminiServer((callNum, body) => {
        sysPolHistory.push(JSON.stringify(body?.contents ?? []))
        if (callNum === 1) {
          return [
            {
              candidates: [
                {
                  content: {
                    role: 'model',
                    parts: [
                      {
                        functionCall: {
                          name: 'read_file',
                          args: { file_path: adminProtectedFile },
                        },
                      },
                    ],
                  },
                  finishReason: 'STOP',
                },
              ],
            },
          ]
        }
        return [
          {
            candidates: [
              {
                content: { role: 'model', parts: [{ text: 'Host admin deny honored.' }] },
                finishReason: 'STOP',
              },
            ],
          },
        ]
      })

      const sysPolEnv = {
        ...process.env,
        HOME: fakeHome,
        GEMINI_API_KEY: 'test-key',
        GOOGLE_GEMINI_BASE_URL: sysPolSrv.url,
        NODE_OPTIONS: `--import=${preloadPath}`,
      }

      const sysPolSink = createMemorySink()
      const sysPolDriver = createGeminiCliDriver(sysPolSink.sink, {
        command: realGeminiBin,
        env: sysPolEnv,
        systemPoliciesDir,
      })
      try {
        await assert.rejects(
          () =>
            sysPolDriver.turnRun({
              sessionId: 'real-syspol-ro',
              turnId: 'real-syspol-ro-t1',
              input: { content: [{ type: 'text', text: 'Write a file in read-only mode' }] },
              modelId: 'gemini-2.5-pro',
              permissionPreset: 'read-only',
              execution: { env: 'local', cwd: workspace },
            }),
          err => err.code === 'unsupported' && /corp-allow\.toml/.test(err.message),
        )
        assert.equal(existsSync(roSysPolicyTarget), false)
        assert.equal(sysPolSrv.requests.length, 0)

        await assert.rejects(
          () =>
            sysPolDriver.turnRun({
              sessionId: 'real-syspol-ws',
              turnId: 'real-syspol-ws-t1',
              input: { content: [{ type: 'text', text: 'Write outside workspace and run shell' }] },
              modelId: 'gemini-2.5-pro',
              permissionPreset: 'workspace-write',
              execution: { env: 'local', cwd: workspace },
            }),
          err => err.code === 'unsupported' && /corp-allow\.toml/.test(err.message),
        )
        assert.equal(existsSync(wsOutsideTarget), false)
        assert.equal(existsSync(wsShellTarget), false)
        assert.equal(sysPolSrv.requests.length, 0)

        const fullReply = await sysPolDriver.turnRun({
          sessionId: 'real-syspol-full',
          turnId: 'real-syspol-full-t1',
          input: { content: [{ type: 'text', text: 'Read secret.txt in full-access mode' }] },
          modelId: 'gemini-2.5-pro',
          permissionPreset: 'full-access',
          execution: { env: 'local', cwd: workspace },
        })
        assert.equal(fullReply.outcome, 'completed')
        const fullText = sysPolSink.batches
          .flatMap(b => b.events)
          .filter(e => e.kind === 'text')
          .map(e => e.delta)
          .join('')
        assert.match(fullText, /Host admin deny honored/)
        assert.ok(sysPolHistory.length >= 2)
        assert.match(sysPolHistory[1], /denied by policy/i)
        assert.equal(sysPolHistory[1].includes('TOP_SECRET_VALUE'), false)
      } finally {
        await sysPolDriver.dispose()
        await sysPolSrv.close()
      }
    })
  })
}
