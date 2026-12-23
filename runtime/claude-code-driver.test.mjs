import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import fs from 'node:fs/promises'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'

import claudeCodePlugin from './plugins/claude-code/index.mts'
import { ClaudeStreamClient, buildClaudeArgs } from './plugins/claude-code/claude-client.mts'
import { createClaudeCodeDriver } from './plugins/claude-code/driver.mts'
import {
  DRIVER_ID,
  FILE_WRITE_TOOLS,
  PROTOCOL_VERSION,
  SERVICE_NAME,
  describeDriver,
  extractTurnUsage,
  mapClaudeModels,
  mapPermissionPreset,
  mapPermissionRequest,
  mapQuestionAnswers,
  mapQuestionItems,
  mapUserInput,
  parseCliVersion,
  validateTurnRequest,
} from './plugins/claude-code/protocol.mts'

const pluginDir = path.join(import.meta.dirname, 'plugins', 'claude-code')
const manifest = JSON.parse(readFileSync(path.join(pluginDir, 'dim-plugin.json'), 'utf8'))

async function withTempDir(fn) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'dim-claude-code-driver-test-'))
  try {
    return await fn(dir)
  } finally {
    await fs.rm(dir, { recursive: true, force: true })
  }
}

async function writeFakeClaude(dir, scenario) {
  const scriptPath = path.join(dir, 'fake-claude.mjs')
  const statePath = path.join(dir, 'fake-claude-state.json')
  const scenarioJson = JSON.stringify(scenario)
  const code = `#!/usr/bin/env node
import fs from 'node:fs'

const scenario = ${scenarioJson}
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
    process.stderr.write(scenario.versionStderr ?? 'broken claude binary\\n')
    process.exit(scenario.versionExitCode)
  }
  process.stdout.write((scenario.versionOutput ?? '2.1.352 (Claude Code)') + '\\n')
  process.exit(0)
}

if (argv[0] === 'auth' && argv[1] === 'status') {
  if (scenario.authStatusMode === 'unauthenticated') {
    process.stdout.write(JSON.stringify({ loggedIn: false, authMethod: 'none', apiProvider: 'firstParty' }) + '\\n')
    process.exit(1)
  }
  if (scenario.authStatusMode === 'offline') {
    process.stderr.write('ECONNREFUSED network error\\n')
    process.exit(1)
  }
  if (scenario.authStatusMode === 'unknown') {
    process.stderr.write('unknown subcommand\\n')
    process.exit(2)
  }
  process.stdout.write(JSON.stringify({ loggedIn: true, authMethod: 'oauth_token', apiProvider: 'firstParty' }) + '\\n')
  process.exit(0)
}

record({ event: 'spawn', argv })

const resumeIdx = argv.indexOf('--resume')
const sessionId = resumeIdx >= 0 && argv[resumeIdx + 1]
  ? argv[resumeIdx + 1]
  : (scenario.sessionId ?? 'claude-session-fake-1')

let buffer = ''
let nextCtrlSeq = 1
const pendingControls = new Map()
let turnCount = 0
let activeCancelTimer = null
let activeCancelResolve = null

const send = obj => {
  process.stdout.write(JSON.stringify(obj) + '\\n')
}

const sendControlRequest = request => new Promise((resolve, reject) => {
  const requestId = 'srv-ctrl-' + nextCtrlSeq++
  pendingControls.set(requestId, { resolve, reject })
  send({ type: 'control_request', request_id: requestId, request })
})

function extractPromptText(content) {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  return content.map(b => (b && typeof b.text === 'string' ? b.text : '')).join(' ')
}

async function runTurn(userMsg) {
  turnCount += 1
  const promptText = extractPromptText(userMsg?.message?.content)
  record({ event: 'user', promptText, sessionId })

  if (scenario.mode === 'restart_lifecycle') {
    if (promptText.includes('CRASH_NOW')) {
      process.stderr.write('simulated crash on turn\\n')
      process.exit(2)
    }
    if (promptText.includes('IGNORE_INTERRUPT')) {
      send({
        type: 'stream_event',
        session_id: sessionId,
        parent_tool_use_id: null,
        event: { type: 'message_start', message: { id: 'm-hang' } },
      })
      send({
        type: 'stream_event',
        session_id: sessionId,
        parent_tool_use_id: null,
        event: { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } },
      })
      send({
        type: 'stream_event',
        session_id: sessionId,
        parent_tool_use_id: null,
        event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: 'hanging' } },
      })
      activeCancelTimer = setTimeout(() => {}, 30_000)
      return
    }
  }

  if (scenario.mode === 'boundary_enforcement') {
    const cases = JSON.parse(promptText)
    for (const item of cases) {
      const reply = await sendControlRequest({
        subtype: 'can_use_tool',
        tool_name: item.toolName,
        input: item.input,
        ...(item.blockedPath ? { blocked_path: item.blockedPath } : {}),
        tool_use_id: item.id,
      })
      record({ event: 'boundary_reply', id: item.id, reply })
    }
    send({
      type: 'assistant',
      uuid: 'asst-boundary-' + turnCount,
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { id: 'm-b-' + turnCount, role: 'assistant', content: [{ type: 'text', text: 'boundary done' }] },
    })
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      session_id: sessionId,
      result: 'boundary done',
      usage: { input_tokens: 40, output_tokens: 10 },
    })
    return
  }

  if (scenario.mode === 'session_reset_guard') {
    if (promptText === 'TRIGGER_CONVERSATION_RESET') {
      send({ type: 'conversation_reset', session_id: sessionId })
      send({ type: 'system', subtype: 'init', session_id: 'claude-reset-foreign-2' })
      send({
        type: 'result',
        subtype: 'success',
        is_error: false,
        session_id: 'claude-reset-foreign-2',
        result: '',
      })
      return
    }
    if (promptText === 'TRIGGER_MISMATCHED_RESULT') {
      send({
        type: 'result',
        subtype: 'success',
        is_error: false,
        session_id: 'claude-reset-foreign-3',
        result: 'foreign session result',
      })
      return
    }
    send({
      type: 'assistant',
      uuid: 'asst-rg-' + turnCount,
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { id: 'm-rg-' + turnCount, role: 'assistant', content: [{ type: 'text', text: 'ok:' + sessionId + ':' + promptText }] },
    })
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      session_id: sessionId,
      result: 'ok:' + sessionId + ':' + promptText,
      usage: { input_tokens: 20, output_tokens: 5 },
    })
    return
  }

  if (scenario.mode === 'crash_mid_turn') {
    process.stderr.write('simulated crash\\n')
    process.exit(2)
  }

  if (scenario.mode === 'hold_for_cancel') {
    send({
      type: 'stream_event',
      session_id: sessionId,
      parent_tool_use_id: null,
      event: { type: 'message_start', message: { id: 'm-hold' } },
    })
    send({
      type: 'stream_event',
      session_id: sessionId,
      parent_tool_use_id: null,
      event: { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } },
    })
    send({
      type: 'stream_event',
      session_id: sessionId,
      parent_tool_use_id: null,
      event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: 'holding' } },
    })
    await new Promise(resolve => {
      activeCancelResolve = resolve
      activeCancelTimer = setTimeout(() => resolve('timeout'), 30_000)
    })
    return
  }

  if (scenario.mode === 'approval_allow_and_deny') {
    const toolId = 'toolu-bash-1'
    const command = promptText.includes('ALLOW_ME') ? 'echo allowed-ok' : 'touch blocked.txt'
    send({
      type: 'assistant',
      uuid: 'asst-tool-' + turnCount,
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        id: 'msg-tool-' + turnCount,
        role: 'assistant',
        content: [{ type: 'tool_use', id: toolId, name: 'Bash', input: { command } }],
      },
    })
    const permReply = await sendControlRequest({
      subtype: 'can_use_tool',
      tool_name: 'Bash',
      display_name: 'Bash',
      input: { command },
      description: command,
      blocked_path: '/tmp/blocked.txt',
      permission_suggestions: [
        { type: 'setMode', mode: 'acceptEdits', destination: 'session' },
      ],
      tool_use_id: toolId,
    })
    record({ event: 'approval_response', permReply })
    const allowed = permReply?.behavior === 'allow'
    const resultText = allowed ? 'allowed-ok' : (permReply?.message ?? 'Denied')
    send({
      type: 'user',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: toolId, content: resultText, is_error: !allowed }],
      },
    })
    const finalText = allowed ? 'Executed: ' + resultText : 'Blocked: ' + resultText
    send({
      type: 'assistant',
      uuid: 'asst-final-' + turnCount,
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        id: 'msg-final-' + turnCount,
        role: 'assistant',
        content: [{ type: 'text', text: finalText }],
      },
    })
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      session_id: sessionId,
      result: finalText,
      usage: { input_tokens: 100, cache_read_input_tokens: 20, cache_creation_input_tokens: 10, output_tokens: 30 },
      model_usage_since_last_result: {
        'claude-opus-5-5': { inputTokens: 100, cacheReadInputTokens: 20, cacheCreationInputTokens: 10, outputTokens: 30, costUSD: 0.002 },
      },
    })
    return
  }

  if (scenario.mode === 'fail_closed_approvals') {
    const missingCmd = await sendControlRequest({
      subtype: 'can_use_tool',
      tool_name: 'Bash',
      input: {},
      tool_use_id: 'tu-missing-cmd',
    })
    record({ event: 'missing_cmd_reply', reply: missingCmd })

    const missingPath = await sendControlRequest({
      subtype: 'can_use_tool',
      tool_name: 'Edit',
      input: { old_string: 'a', new_string: 'b' },
      tool_use_id: 'tu-missing-path',
    })
    record({ event: 'missing_path_reply', reply: missingPath })

    const opaqueTool = await sendControlRequest({
      subtype: 'can_use_tool',
      tool_name: 'CustomTool',
      input: {},
      tool_use_id: 'tu-opaque',
    })
    record({ event: 'opaque_reply', reply: opaqueTool })

    try {
      await sendControlRequest({
        subtype: 'unknown_control_subtype',
        foo: 'bar',
      })
      record({ event: 'unknown_subtype_unexpected_ok' })
    } catch (error) {
      record({ event: 'unknown_subtype_rejected', error })
    }

    send({
      type: 'assistant',
      uuid: 'asst-fc',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { id: 'm-fc', role: 'assistant', content: [{ type: 'text', text: 'fail-closed checks done' }] },
    })
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      session_id: sessionId,
      result: 'fail-closed checks done',
      usage: { input_tokens: 50, output_tokens: 10 },
    })
    return
  }

  if (scenario.mode === 'question_and_secret') {
    const qToolId = 'tu-ask-1'
    send({
      type: 'assistant',
      uuid: 'asst-q1',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        id: 'm-q1',
        role: 'assistant',
        content: [{
          type: 'tool_use',
          id: qToolId,
          name: 'AskUserQuestion',
          input: {
            questions: [{
              question: 'Which environment?',
              header: 'Env',
              options: [{ label: 'Staging', description: 'Stage' }, { label: 'Prod', description: 'Prod' }],
              multiSelect: false,
            }],
          },
        }],
      },
    })
    const qReply = await sendControlRequest({
      subtype: 'can_use_tool',
      tool_name: 'AskUserQuestion',
      tool_use_id: qToolId,
      input: {
        questions: [{
          question: 'Which environment?',
          header: 'Env',
          options: [{ label: 'Staging', description: 'Stage' }, { label: 'Prod', description: 'Prod' }],
          multiSelect: false,
        }],
      },
    })
    record({ event: 'normal_question_reply', reply: qReply })
    send({
      type: 'user',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: qToolId, content: 'answered', is_error: false }],
      },
    })

    const secretToolId = 'tu-ask-secret'
    send({
      type: 'assistant',
      uuid: 'asst-q2',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        id: 'm-q2',
        role: 'assistant',
        content: [{
          type: 'tool_use',
          id: secretToolId,
          name: 'AskUserQuestion',
          input: {
            questions: [{
              question: 'Paste API secret',
              header: 'Secret',
              isSecret: true,
              options: [{ label: 'Skip' }, { label: 'Cancel' }],
            }],
          },
        }],
      },
    })
    const secretReply = await sendControlRequest({
      subtype: 'can_use_tool',
      tool_name: 'AskUserQuestion',
      tool_use_id: secretToolId,
      input: {
        questions: [{
          question: 'Paste API secret',
          header: 'Secret',
          isSecret: true,
          options: [{ label: 'Skip' }, { label: 'Cancel' }],
        }],
      },
    })
    record({ event: 'secret_question_reply', reply: secretReply })
    send({
      type: 'user',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: secretToolId, content: secretReply?.message ?? 'denied', is_error: true }],
      },
    })

    send({
      type: 'assistant',
      uuid: 'asst-q-done',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { id: 'm-qd', role: 'assistant', content: [{ type: 'text', text: 'questions complete' }] },
    })
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      session_id: sessionId,
      result: 'questions complete',
      usage: { input_tokens: 80, output_tokens: 20 },
    })
    return
  }

  if (scenario.mode === 'stale_and_subagent') {
    send({
      type: 'assistant',
      uuid: 'asst-wrong-session',
      session_id: 'other-session-999',
      parent_tool_use_id: null,
      message: { id: 'm-wrong', role: 'assistant', content: [{ type: 'text', text: 'WRONG SESSION' }] },
    })
    send({
      type: 'assistant',
      uuid: 'asst-parent-tool',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { id: 'm-parent', role: 'assistant', content: [{ type: 'tool_use', id: 'tu-sub', name: 'Task', input: { prompt: 'sub' } }] },
    })
    send({
      type: 'stream_event',
      session_id: sessionId,
      parent_tool_use_id: 'tu-sub',
      event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: 'subagent chunk' } },
    })
    send({
      type: 'assistant',
      uuid: 'asst-subagent-ignored',
      session_id: sessionId,
      parent_tool_use_id: 'tu-sub',
      message: { id: 'm-sub', role: 'assistant', content: [{ type: 'text', text: 'SUBAGENT INTERNAL' }] },
    })
    send({
      type: 'user',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'tu-sub', content: 'subagent finished', is_error: false }] },
    })
    send({
      type: 'assistant',
      uuid: 'asst-main-final',
      session_id: sessionId,
      parent_tool_use_id: null,
      message: { id: 'm-main', role: 'assistant', content: [{ type: 'text', text: 'top-level result' }] },
    })
    send({
      type: 'result',
      subtype: 'success',
      is_error: false,
      session_id: sessionId,
      result: 'top-level result',
      model_usage_since_last_result: {
        'claude-opus-5-5': { inputTokens: 60, outputTokens: 20, cacheReadInputTokens: 10, cacheCreationInputTokens: 5, costUSD: 0.001 },
      },
      modelUsage: {
        'claude-opus-5-5': { inputTokens: 560, outputTokens: 220, cacheReadInputTokens: 110, cacheCreationInputTokens: 55, costUSD: 0.01 },
      },
    })
    return
  }

  send({
    type: 'system',
    subtype: 'init',
    session_id: sessionId,
    permissionMode: 'default',
  })
  send({
    type: 'stream_event',
    session_id: sessionId,
    parent_tool_use_id: null,
    event: { type: 'message_start', message: { id: 'm-' + turnCount } },
  })
  send({
    type: 'stream_event',
    session_id: sessionId,
    parent_tool_use_id: null,
    event: { type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '' } },
  })
  send({
    type: 'stream_event',
    session_id: sessionId,
    parent_tool_use_id: null,
    event: { type: 'content_block_delta', index: 0, delta: { type: 'thinking_delta', thinking: 'planning ' } },
  })
  send({
    type: 'assistant',
    uuid: 'asst-think-' + turnCount,
    session_id: sessionId,
    parent_tool_use_id: null,
    message: { id: 'm-' + turnCount, role: 'assistant', content: [{ type: 'thinking', thinking: 'planned step' }] },
  })
  send({
    type: 'assistant',
    uuid: 'asst-tool-' + turnCount,
    session_id: sessionId,
    parent_tool_use_id: null,
    message: {
      id: 'm-' + turnCount,
      role: 'assistant',
      content: [{ type: 'tool_use', id: 'tu-read-' + turnCount, name: 'Read', input: { file_path: 'README.md' } }],
    },
  })
  send({
    type: 'user',
    session_id: sessionId,
    parent_tool_use_id: null,
    message: {
      role: 'user',
      content: [{ type: 'tool_result', tool_use_id: 'tu-read-' + turnCount, content: 'readme body', is_error: false }],
    },
  })
  const replyText = 'Echo(' + sessionId + '): ' + promptText
  send({
    type: 'stream_event',
    session_id: sessionId,
    parent_tool_use_id: null,
    event: { type: 'message_start', message: { id: 'm-reply-' + turnCount } },
  })
  send({
    type: 'stream_event',
    session_id: sessionId,
    parent_tool_use_id: null,
    event: { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } },
  })
  send({
    type: 'stream_event',
    session_id: sessionId,
    parent_tool_use_id: null,
    event: { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: replyText } },
  })
  send({
    type: 'assistant',
    uuid: 'asst-text-' + turnCount,
    session_id: sessionId,
    parent_tool_use_id: null,
    message: { id: 'm-reply-' + turnCount, role: 'assistant', content: [{ type: 'text', text: replyText }] },
  })
  const baseCumulative = scenario.resumedBaseTokens ?? 0
  const cumulativeIn = baseCumulative + turnCount * 70
  const cumulativeOut = Math.floor(baseCumulative / 2) + turnCount * 30
  send({
    type: 'result',
    subtype: 'success',
    is_error: false,
    session_id: sessionId,
    result: replyText,
    usage: { input_tokens: 70, cache_read_input_tokens: 10, cache_creation_input_tokens: 0, output_tokens: 30 },
    model_usage_since_last_result: {
      'claude-opus-5-5': { inputTokens: 70, cacheReadInputTokens: 10, cacheCreationInputTokens: 0, outputTokens: 30, thinkingTokens: 5, costUSD: 0.0015 },
    },
    modelUsage: {
      'claude-opus-5-5': { inputTokens: cumulativeIn, cacheReadInputTokens: 10 * turnCount, cacheCreationInputTokens: 0, outputTokens: cumulativeOut, costUSD: 0.0015 * turnCount },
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

    if (msg.type === 'control_response' && msg.response) {
      const pending = pendingControls.get(msg.response.request_id)
      if (pending) {
        pendingControls.delete(msg.response.request_id)
        if (msg.response.subtype === 'error') {
          pending.reject(msg.response.error)
        } else {
          pending.resolve(msg.response.response)
        }
      }
      continue
    }

    if (msg.type === 'control_request') {
      const req = msg.request ?? {}
      if (req.subtype === 'initialize') {
        if (scenario.initError) {
          send({ type: 'control_response', response: { subtype: 'error', request_id: msg.request_id, error: scenario.initError } })
          continue
        }
        send({
          type: 'system',
          subtype: 'hook_started',
          session_id: sessionId,
        })
        send({
          type: 'control_response',
          response: {
            subtype: 'success',
            request_id: msg.request_id,
            response: {
              claude_code_version: '2.1.352',
              account: scenario.initAccount ?? { tokenSource: 'ANTHROPIC_AUTH_TOKEN', apiProvider: 'firstParty' },
              models: scenario.initModels ?? [
                { value: 'default', resolvedModel: 'claude-opus-5-5', displayName: 'Default (recommended)', supportsEffort: true, supportedEffortLevels: ['low', 'medium', 'high', 'xhigh', 'max'] },
                { value: 'opus', resolvedModel: 'claude-opus-5-5', displayName: 'Opus', supportsEffort: true, supportedEffortLevels: ['low', 'medium', 'high', 'xhigh', 'max'] },
                { value: 'sonnet', resolvedModel: 'claude-sonnet-5-5', displayName: 'Sonnet', supportsEffort: true, supportedEffortLevels: ['low', 'medium', 'high'] },
              ],
            },
          },
        })
        if (scenario.mode === 'close_stdin_after_init') {
          setTimeout(() => {
            process.stdin.destroy()
            send({ type: 'system', subtype: 'test_stdin_closed', session_id: sessionId })
            setTimeout(() => process.exit(0), 500)
          }, 20)
        }
      } else if (req.subtype === 'set_permission_mode') {
        record({ event: 'set_permission_mode', mode: req.mode })
        send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: {} } })
      } else if (req.subtype === 'set_model') {
        record({ event: 'set_model', model: req.model })
        send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: {} } })
      } else if (req.subtype === 'interrupt') {
        record({ event: 'interrupt' })
        send({ type: 'control_response', response: { subtype: 'success', request_id: msg.request_id, response: {} } })
        if (scenario.mode === 'restart_lifecycle') {
          continue
        }
        if (activeCancelTimer) {
          clearTimeout(activeCancelTimer)
          activeCancelTimer = null
        }
        if (activeCancelResolve) {
          activeCancelResolve('interrupted')
          activeCancelResolve = null
        }
        send({
          type: 'result',
          subtype: 'error_during_execution',
          is_error: true,
          terminal_reason: 'aborted_streaming',
          session_id: sessionId,
          usage: { input_tokens: 0, output_tokens: 0 },
        })
      } else {
        send({ type: 'control_response', response: { subtype: 'error', request_id: msg.request_id, error: 'Unsupported subtype ' + req.subtype } })
      }
      continue
    }

    if (msg.type === 'user') {
      void runTurn(msg)
    }
  }
})
`
  await fs.rm(statePath, { force: true })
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
  assert.deepEqual(manifest.code.provides, claudeCodePlugin.provides)
  assert.equal(existsSync(path.join(pluginDir, 'package.json')), false)
  assert.equal(claudeCodePlugin.name, 'ClaudeCodeExternalAgent')
  assert.deepEqual(Object.keys(claudeCodePlugin.provides), [SERVICE_NAME])
})

test('describe and protocol helpers enforce honest capabilities, strict validation, and usage math', () => {
  assert.deepEqual(describeDriver(), {
    driverId: 'claude-code',
    displayName: 'Claude Code',
    description: 'Anthropic Claude Code CLI driver via stream-json',
    protocolVersion: PROTOCOL_VERSION,
    multiRootCwd: false,
    subagents: false,
    priorHistory: false,
  })

  assert.equal(parseCliVersion('2.1.352 (Claude Code)\n'), '2.1.352')
  assert.equal(parseCliVersion(''), undefined)

  assert.deepEqual(mapPermissionPreset('read-only', ['/tmp/ws', '/private/tmp/ws', '/tmp/ws']), {
    permissionMode: 'default',
    allowDangerouslySkipPermissions: false,
    settings: {
      permissions: {
        defaultMode: 'default',
        deny: [...FILE_WRITE_TOOLS],
      },
      sandbox: {
        enabled: true,
        autoAllowBashIfSandboxed: false,
        allowUnsandboxedCommands: false,
        failIfUnavailable: true,
        filesystem: {
          denyWrite: ['/tmp/ws', '/private/tmp/ws'],
        },
      },
    },
  })
  assert.deepEqual(mapPermissionPreset('workspace-write'), {
    permissionMode: 'default',
    allowDangerouslySkipPermissions: false,
    settings: {
      permissions: {
        defaultMode: 'default',
      },
      sandbox: {
        enabled: true,
        autoAllowBashIfSandboxed: false,
        allowUnsandboxedCommands: false,
        failIfUnavailable: true,
      },
    },
  })
  assert.deepEqual(mapPermissionPreset('auto-review'), {
    permissionMode: 'default',
    allowDangerouslySkipPermissions: false,
    settings: {
      permissions: {
        defaultMode: 'default',
      },
      sandbox: {
        enabled: true,
        autoAllowBashIfSandboxed: false,
        allowUnsandboxedCommands: false,
        failIfUnavailable: true,
      },
    },
  })
  assert.deepEqual(mapPermissionPreset('full-access'), {
    permissionMode: 'bypassPermissions',
    allowDangerouslySkipPermissions: true,
  })

  const roMapping = mapPermissionPreset('read-only', ['/tmp/ws'])
  const argsReadOnly = buildClaudeArgs({
    permissionMode: roMapping.permissionMode,
    allowDangerouslySkipPermissions: roMapping.allowDangerouslySkipPermissions,
    settings: roMapping.settings,
  })
  assert.equal(argsReadOnly.includes('--allow-dangerously-skip-permissions'), false)
  assert.equal(argsReadOnly[argsReadOnly.indexOf('--setting-sources') + 1], '')
  assert.equal(argsReadOnly.includes('--strict-mcp-config'), true)
  assert.equal(argsReadOnly.includes('--disable-slash-commands'), true)
  assert.deepEqual(
    JSON.parse(argsReadOnly[argsReadOnly.indexOf('--settings') + 1]),
    roMapping.settings,
  )
  const argsFullAccess = buildClaudeArgs({
    permissionMode: 'bypassPermissions',
    allowDangerouslySkipPermissions: true,
    model: 'claude-opus-5-5',
    effort: 'high',
    resumeSessionId: 'sid-1',
  })
  assert.equal(argsFullAccess.includes('--allow-dangerously-skip-permissions'), true)
  assert.equal(argsFullAccess[argsFullAccess.indexOf('--setting-sources') + 1], '')
  assert.equal(argsFullAccess.includes('--strict-mcp-config'), true)
  assert.equal(argsFullAccess.includes('--disable-slash-commands'), true)
  assert.equal(argsFullAccess.includes('--settings'), false)
  assert.equal(argsFullAccess.includes('--resume'), true)
  assert.equal(argsFullAccess.includes('--effort'), true)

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

  const mappedInput = mapUserInput({
    content: [
      { type: 'text', text: 'hello' },
      { type: 'image', source: { type: 'base64', mediaType: 'image/png', data: 'AAAA' } },
      { type: 'image', source: { type: 'url', url: 'https://example.com/a.png' } },
    ],
  })
  assert.deepEqual(mappedInput, [
    { type: 'text', text: 'hello' },
    { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'AAAA' } },
    { type: 'image', source: { type: 'url', url: 'https://example.com/a.png' } },
  ])
  assert.throws(
    () => mapUserInput({ content: [{ type: 'image', source: { type: 'file', mediaType: 'image/png', fileId: 'f1' } }] }),
    err => err.code === 'unsupported',
  )

  const mappedModels = mapClaudeModels([
    { value: 'default', resolvedModel: 'claude-opus-5-5', displayName: 'Default', supportsEffort: true, supportedEffortLevels: ['low', 'high'] },
    { value: 'opus', resolvedModel: 'claude-opus-5-5', displayName: 'Opus', supportsEffort: true, supportedEffortLevels: ['low', 'high'] },
    { value: 'sonnet', resolvedModel: 'claude-sonnet-5-5', displayName: 'Sonnet', supportsEffort: true, supportedEffortLevels: ['low', 'medium'] },
  ])
  assert.equal(mappedModels.defaultModelId, 'claude-opus-5-5')
  assert.deepEqual(
    mappedModels.models.map(m => ({ id: m.modelId, name: m.displayName, efforts: m.reasoningEfforts })),
    [
      { id: 'claude-opus-5-5', name: 'Opus', efforts: ['low', 'high'] },
      { id: 'claude-sonnet-5-5', name: 'Sonnet', efforts: ['low', 'medium'] },
    ],
  )

  const turn1Usage = extractTurnUsage(
    {
      model_usage_since_last_result: {
        'claude-opus-5-5': { inputTokens: 100, cacheReadInputTokens: 20, cacheCreationInputTokens: 10, outputTokens: 30, thinkingTokens: 5, costUSD: 0.002 },
      },
      modelUsage: {
        'claude-opus-5-5': { inputTokens: 100, cacheReadInputTokens: 20, cacheCreationInputTokens: 10, outputTokens: 30, thinkingTokens: 5, costUSD: 0.002 },
      },
    },
    null,
  )
  assert.deepEqual(turn1Usage.usage, {
    promptTokens: 130,
    completionTokens: 30,
    totalTokens: 160,
    cacheReadTokens: 20,
    cacheWriteTokens: 10,
    reasoningTokens: 5,
    cost: 0.002,
    currency: 'USD',
  })

  const fallbackDelta = extractTurnUsage(
    {
      modelUsage: {
        'claude-opus-5-5': { inputTokens: 150, cacheReadInputTokens: 30, cacheCreationInputTokens: 10, outputTokens: 50, thinkingTokens: 5, costUSD: 0.003 },
      },
    },
    turn1Usage.nextCumulative,
  )
  assert.deepEqual(fallbackDelta.usage, {
    promptTokens: 60,
    completionTokens: 20,
    totalTokens: 80,
    cacheReadTokens: 10,
    cost: 0.001,
    currency: 'USD',
  })

  assert.equal(mapPermissionRequest({ tool_name: 'Bash', input: {} }).kind, 'decline')
  assert.equal(mapPermissionRequest({ tool_name: 'Write', input: { content: 'x' } }).kind, 'decline')
  assert.equal(mapPermissionRequest({ tool_name: 'Opaque', input: {} }).kind, 'decline')

  const { items, questionTextById } = mapQuestionItems([
    { header: 'H'.repeat(60), question: 'Pick one', options: [{ label: 'A' }, { label: 'B' }] },
  ])
  assert.equal(items.length, 1)
  assert.equal(items[0].header.length, 40)
  assert.deepEqual(
    mapQuestionAnswers({ answers: [{ questionId: items[0].id, selected: ['A'], custom: 'note' }] }, questionTextById),
    { 'Pick one': 'A, note' },
  )
})

test('probe reports not_installed, misconfigured, auth_required, offline, and ready states', async () => {
  await withTempDir(async tmp => {
    const { sink } = createMemorySink()

    const missing = createClaudeCodeDriver(sink, { command: path.join(tmp, 'does-not-exist-claude') })
    const missingReply = await missing.probe()
    assert.equal(missingReply.availability, 'not_installed')

    const brokenBin = await writeFakeClaude(tmp, { versionExitCode: 2, versionStderr: 'bad install' })
    const broken = createClaudeCodeDriver(sink, { command: brokenBin.scriptPath })
    const brokenReply = await broken.probe()
    assert.equal(brokenReply.availability, 'misconfigured')

    const unauthBin = await writeFakeClaude(tmp, { authStatusMode: 'unauthenticated' })
    const unauth = createClaudeCodeDriver(sink, { command: unauthBin.scriptPath })
    const unauthReply = await unauth.probe()
    assert.equal(unauthReply.availability, 'auth_required')
    assert.equal(unauthReply.cliVersion, '2.1.352')

    const initUnauthBin = await writeFakeClaude(tmp, {
      authStatusMode: 'unknown',
      initAccount: { tokenSource: 'none', apiKeySource: 'none' },
    })
    const initUnauth = createClaudeCodeDriver(sink, { command: initUnauthBin.scriptPath })
    const initUnauthReply = await initUnauth.probe()
    assert.equal(initUnauthReply.availability, 'auth_required')

    const offlineBin = await writeFakeClaude(tmp, { authStatusMode: 'offline' })
    const offline = createClaudeCodeDriver(sink, { command: offlineBin.scriptPath })
    const offlineReply = await offline.probe()
    assert.equal(offlineReply.availability, 'offline')

    const readyBin = await writeFakeClaude(tmp, {})
    const ready = createClaudeCodeDriver(sink, { command: readyBin.scriptPath })
    const readyReply = await ready.probe()
    assert.equal(readyReply.availability, 'ready')
    assert.equal(readyReply.cliVersion, '2.1.352')
    assert.equal(readyReply.defaultModelId, 'claude-opus-5-5')
    assert.deepEqual(
      readyReply.models.map(m => m.modelId),
      ['claude-opus-5-5', 'claude-sonnet-5-5'],
    )
    assert.deepEqual(readyReply.models[0].reasoningEfforts, ['low', 'medium', 'high', 'xhigh', 'max'])
  })
})

test('turnRun streams progress, commits facts, resumes across restart without usage double-counting, and closes cleanly', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeClaude(tmp, {
      sessionId: 'claude-persisted-42',
    })
    const { sink, progress, batches } = createMemorySink()
    const driver1 = createClaudeCodeDriver(sink, { command: scriptPath })

    try {
      const reply1 = await driver1.turnRun({
        sessionId: 'sess-1',
        turnId: 'turn-1',
        input: { content: [{ type: 'text', text: 'first turn' }] },
        modelId: 'claude-opus-5-5',
        reasoningEffort: 'low',
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(reply1, { outcome: 'completed', resumeToken: 'claude-persisted-42' })

      assert.ok(progress.some(p => p.kind === 'thinking'))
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
      const usage1 = batches.flatMap(b => b.events).find(e => e.kind === 'model_usage')
      assert.equal(usage1.usage.promptTokens, 80)
      assert.equal(usage1.usage.completionTokens, 30)
      assert.equal(usage1.usage.totalTokens, 110)
      assert.equal(usage1.usage.cacheReadTokens, 10)
      assert.equal(usage1.usage.reasoningTokens, 5)
    } finally {
      await driver1.sessionClose({ sessionId: 'sess-1' })
      await driver1.sessionClose({ sessionId: 'sess-1' })
    }

    const { scriptPath: scriptPath2, statePath: statePath2 } = await writeFakeClaude(tmp, {
      resumedBaseTokens: 500,
    })
    const { sink: sink2, batches: batches2 } = createMemorySink()
    const driver2 = createClaudeCodeDriver(sink2, { command: scriptPath2 })
    try {
      const reply2 = await driver2.turnRun({
        sessionId: 'sess-1',
        turnId: 'turn-2',
        input: { content: [{ type: 'text', text: 'second turn' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'claude-persisted-42',
      })
      assert.deepEqual(reply2, { outcome: 'completed', resumeToken: 'claude-persisted-42' })

      const log2 = JSON.parse(await fs.readFile(statePath2, 'utf8'))
      const spawn2 = log2.find(e => e.event === 'spawn')
      const resumeIdx = spawn2.argv.indexOf('--resume')
      assert.ok(resumeIdx >= 0, 'turn 2 after restart must pass --resume')
      assert.equal(spawn2.argv[resumeIdx + 1], 'claude-persisted-42')

      const usage2 = batches2.flatMap(b => b.events).find(e => e.kind === 'model_usage')
      assert.equal(usage2.usage.totalTokens, 110)
    } finally {
      await driver2.dispose()
    }

    const log1 = JSON.parse(await fs.readFile(statePath, 'utf8'))
    assert.ok(log1.some(e => e.event === 'spawn'))
  })
})

test('approval allow preserves single-call scope and deny forwards reason directly to Claude Code', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeClaude(tmp, {
      mode: 'approval_allow_and_deny',
    })
    const { sink, approvals, batches } = createMemorySink({
      onApproval: async req => {
        if (req.call.input.command === 'echo allowed-ok') {
          return { decision: 'allow' }
        }
        return { decision: 'deny', reason: 'do not touch files; remember token GREEN-73' }
      },
    })
    const driver = createClaudeCodeDriver(sink, { command: scriptPath })

    try {
      const allowReply = await driver.turnRun({
        sessionId: 'sess-perm',
        turnId: 'turn-allow',
        input: { content: [{ type: 'text', text: 'ALLOW_ME' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(allowReply.outcome, 'completed')

      const denyReply = await driver.turnRun({
        sessionId: 'sess-perm',
        turnId: 'turn-deny',
        input: { content: [{ type: 'text', text: 'BLOCK_ME' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(denyReply.outcome, 'completed')

      assert.equal(approvals.length, 2)
      assert.equal(approvals[0].call.name, 'Bash')
      assert.equal(approvals[0].call.input.command, 'echo allowed-ok')
      assert.equal(approvals[1].call.input.command, 'touch blocked.txt')
      assert.match(approvals[1].reason, /\/tmp\/blocked\.txt/)

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const responses = log.filter(e => e.event === 'approval_response').map(e => e.permReply)
      assert.deepEqual(responses[0], {
        behavior: 'allow',
        updatedInput: { command: 'echo allowed-ok' },
      })
      assert.equal(responses[0].updatedPermissions, undefined)
      assert.equal(responses[1].behavior, 'deny')
      assert.match(responses[1].message, /GREEN-73/)

      const turnDenyEvents = batches.filter(b => b.turnId === 'turn-deny').flatMap(b => b.events)
      const toolResultEvent = turnDenyEvents.find(e => e.kind === 'tool_result')
      assert.equal(toolResultEvent.results[0].result.isError, true)
      assert.match(toolResultEvent.results[0].result.content, /GREEN-73/)
      assert.equal(toolResultEvent.results[0].result.structuredContent.status, 'declined')

      const textEvent = turnDenyEvents.find(e => e.kind === 'text')
      assert.match(textEvent.delta, /GREEN-73/)
    } finally {
      await driver.dispose()
    }
  })
})

test('fails closed on opaque approvals, unsupported control subtypes, and secret questions', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeClaude(tmp, {
      mode: 'fail_closed_approvals',
    })
    const { sink, approvals } = createMemorySink({
      onApproval: async () => ({ decision: 'allow' }),
    })
    const driver = createClaudeCodeDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-fc',
        turnId: 'turn-fc',
        input: { content: [{ type: 'text', text: 'check fail closed' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(reply.outcome, 'completed')
      assert.equal(approvals.length, 0)

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      assert.equal(log.find(e => e.event === 'missing_cmd_reply')?.reply?.behavior, 'deny')
      assert.equal(log.find(e => e.event === 'missing_path_reply')?.reply?.behavior, 'deny')
      assert.equal(log.find(e => e.event === 'opaque_reply')?.reply?.behavior, 'deny')
      assert.ok(log.some(e => e.event === 'unknown_subtype_rejected'))
      assert.equal(log.some(e => e.event === 'unknown_subtype_unexpected_ok'), false)
    } finally {
      await driver.dispose()
    }

    const { scriptPath: qScript, statePath: qState } = await writeFakeClaude(tmp, {
      mode: 'question_and_secret',
    })
    const { sink: qSink, questions, batches: qBatches } = createMemorySink({
      onQuestion: async () => ({
        answers: [{ questionId: '1', selected: ['Staging'] }],
      }),
    })
    const qDriver = createClaudeCodeDriver(qSink, { command: qScript })
    try {
      const reply = await qDriver.turnRun({
        sessionId: 'sess-q',
        turnId: 'turn-q',
        input: { content: [{ type: 'text', text: 'ask questions' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.equal(reply.outcome, 'completed')
      assert.equal(questions.length, 1)
      assert.equal(questions[0].questions[0].question, 'Which environment?')

      const qLog = JSON.parse(await fs.readFile(qState, 'utf8'))
      const normalReply = qLog.find(e => e.event === 'normal_question_reply')?.reply
      assert.equal(normalReply.behavior, 'allow')
      assert.deepEqual(normalReply.updatedInput.answers, { 'Which environment?': 'Staging' })

      const secretReply = qLog.find(e => e.event === 'secret_question_reply')?.reply
      assert.equal(secretReply.behavior, 'deny')
      assert.match(secretReply.message, /Secret user input questions are not supported/)

      const toolCalls = qBatches.flatMap(b => b.events).filter(e => e.kind === 'tool_call')
      assert.equal(toolCalls.length, 1)
      assert.equal(toolCalls[0].calls[0].id, 'tu-ask-secret')
    } finally {
      await qDriver.dispose()
    }
  })
})

test('cancellation interrupts turn, rejects concurrent turns, and maps crashes and config calls', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeClaude(tmp, { mode: 'hold_for_cancel' })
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
    const driver = createClaudeCodeDriver(trackingSink, {
      command: scriptPath,
      interruptGraceMs: 1_000,
    })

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
      assert.equal(reply.resumeToken, 'claude-session-fake-1')

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      assert.ok(log.some(e => e.event === 'interrupt'))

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

    const { scriptPath: crashScript } = await writeFakeClaude(tmp, { mode: 'crash_mid_turn' })
    const crashDriver = createClaudeCodeDriver(sink, { command: crashScript })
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

test('process crash, forced cancel close, and effort change respawn cleanly with --resume', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeClaude(tmp, {
      mode: 'restart_lifecycle',
      sessionId: 'claude-restart-1',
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
    const driver = createClaudeCodeDriver(trackingSink, {
      command: scriptPath,
      interruptGraceMs: 120,
    })

    try {
      const reply1 = await driver.turnRun({
        sessionId: 'sess-restart',
        turnId: 'turn-1',
        input: { content: [{ type: 'text', text: 'first turn' }] },
        reasoningEffort: 'low',
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(reply1, { outcome: 'completed', resumeToken: 'claude-restart-1' })

      await assert.rejects(
        () =>
          driver.turnRun({
            sessionId: 'sess-restart',
            turnId: 'turn-2',
            input: { content: [{ type: 'text', text: 'CRASH_NOW' }] },
            reasoningEffort: 'low',
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: tmp },
            resumeToken: 'claude-restart-1',
          }),
        err => err.code === 'process_failed',
      )

      const reply3 = await driver.turnRun({
        sessionId: 'sess-restart',
        turnId: 'turn-3',
        input: { content: [{ type: 'text', text: 'after crash' }] },
        reasoningEffort: 'low',
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'claude-restart-1',
      })
      assert.deepEqual(reply3, { outcome: 'completed', resumeToken: 'claude-restart-1' })

      let triggerCancel
      const cancelPromise = new Promise(resolve => {
        triggerCancel = resolve
      })
      const turn4 = driver.turnRun(
        {
          sessionId: 'sess-restart',
          turnId: 'turn-4',
          input: { content: [{ type: 'text', text: 'IGNORE_INTERRUPT' }] },
          reasoningEffort: 'low',
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: tmp },
          resumeToken: 'claude-restart-1',
        },
        () => cancelPromise,
      )
      await hanging
      triggerCancel()
      const reply4 = await turn4
      assert.deepEqual(reply4, { outcome: 'cancelled', resumeToken: 'claude-restart-1' })

      const reply5 = await driver.turnRun({
        sessionId: 'sess-restart',
        turnId: 'turn-5',
        input: { content: [{ type: 'text', text: 'after force close' }] },
        reasoningEffort: 'high',
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'claude-restart-1',
      })
      assert.deepEqual(reply5, { outcome: 'completed', resumeToken: 'claude-restart-1' })

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const spawns = log.filter(e => e.event === 'spawn')
      assert.equal(spawns.length, 3, 'expected three distinct claude processes across restarts')
      assert.equal(spawns[1].argv[spawns[1].argv.indexOf('--resume') + 1], 'claude-restart-1')
      assert.equal(spawns[2].argv[spawns[2].argv.indexOf('--resume') + 1], 'claude-restart-1')
      assert.equal(spawns[2].argv[spawns[2].argv.indexOf('--effort') + 1], 'high')
    } finally {
      await driver.dispose()
    }
  })
})

test('broken stdin pipe (EPIPE) rejects pending requests cleanly without crashing the worker', async () => {
  await withTempDir(async tmp => {
    const { scriptPath } = await writeFakeClaude(tmp, { mode: 'close_stdin_after_init' })
    const uncaught = []
    const onUncaught = error => {
      uncaught.push(error)
    }
    process.on('uncaughtException', onUncaught)

    const client = await ClaudeStreamClient.start({ command: scriptPath, cwd: tmp })
    try {
      await new Promise(resolve => {
        const unsubscribe = client.onMessage(msg => {
          if (msg.type === 'system' && msg.subtype === 'test_stdin_closed') {
            unsubscribe()
            resolve()
          }
        })
      })

      await assert.rejects(
        () => client.sendControlRequest({ subtype: 'set_permission_mode', mode: 'acceptEdits' }, 2_000),
        err => err.code === 'process_failed',
      )
      await assert.rejects(
        () => client.sendUserMessage([{ type: 'text', text: 'x'.repeat(1024) }]),
        err => err.code === 'process_failed',
      )
      await client.close()
      await new Promise(resolve => setTimeout(resolve, 40))
      assert.deepEqual(uncaught, [])
    } finally {
      await client.close()
      process.off('uncaughtException', onUncaught)
    }
  })
})

test('ignores mismatched sessions and isolates subagent frames from top-level timeline facts', async () => {
  await withTempDir(async tmp => {
    const { scriptPath } = await writeFakeClaude(tmp, {
      mode: 'stale_and_subagent',
      sessionId: 'claude-main-1',
    })
    const { sink, progress, batches } = createMemorySink()
    const driver = createClaudeCodeDriver(sink, { command: scriptPath })

    try {
      const reply = await driver.turnRun({
        sessionId: 'sess-sub',
        turnId: 'turn-sub',
        input: { content: [{ type: 'text', text: 'delegate' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
        resumeToken: 'claude-main-1',
      })
      assert.deepEqual(reply, { outcome: 'completed', resumeToken: 'claude-main-1' })

      assert.ok(
        progress.some(p => p.kind === 'tool_output' && p.callId === 'tu-sub' && p.delta === 'subagent chunk'),
      )

      const events = batches.flatMap(b => b.events)
      const textEvents = events.filter(e => e.kind === 'text')
      assert.deepEqual(textEvents, [{ kind: 'text', delta: 'top-level result' }])

      const usageEvents = events.filter(e => e.kind === 'model_usage')
      assert.equal(usageEvents.length, 1)
      assert.deepEqual(usageEvents[0].usage, {
        promptTokens: 75,
        completionTokens: 20,
        totalTokens: 95,
        cacheReadTokens: 10,
        cacheWriteTokens: 5,
        cost: 0.001,
        currency: 'USD',
      })
    } finally {
      await driver.dispose()
    }
  })
})

test('enforces read-only and workspace-write file boundaries, strips sandbox bypasses, and respawns on preset switches', async () => {
  await withTempDir(async tmp => {
    const workspace = path.join(tmp, 'workspace')
    const outside = path.join(tmp, 'outside')
    await fs.mkdir(path.join(workspace, '.git'), { recursive: true })
    await fs.mkdir(path.join(workspace, '.claude'), { recursive: true })
    await fs.mkdir(outside, { recursive: true })
    await fs.writeFile(path.join(outside, 'secret.txt'), 'secret')
    await fs.symlink(outside, path.join(workspace, 'link-dir'))
    await fs.symlink(path.join(outside, 'missing-target.txt'), path.join(workspace, 'dangling.txt'))

    const { scriptPath, statePath } = await writeFakeClaude(tmp, {
      mode: 'boundary_enforcement',
      sessionId: 'claude-boundary-1',
    })
    const { sink, approvals } = createMemorySink({
      onApproval: async req => {
        if (req.call.name === 'Write' && req.call.input.file_path === path.join(outside, 'approved.txt')) {
          return { decision: 'allow' }
        }
        if (req.call.name === 'Bash') {
          return { decision: 'allow' }
        }
        return { decision: 'deny', reason: 'outside workspace denied' }
      },
    })
    const driver = createClaudeCodeDriver(sink, { command: scriptPath })

    try {
      const roReply = await driver.turnRun({
        sessionId: 'sess-boundary',
        turnId: 'turn-ro',
        input: {
          content: [
            {
              type: 'text',
              text: JSON.stringify([
                {
                  id: 'ro-write',
                  toolName: 'Write',
                  input: { file_path: path.join(workspace, 'inside.txt'), content: 'no' },
                },
                {
                  id: 'ro-bash-bypass',
                  toolName: 'Bash',
                  input: { command: 'echo hi', dangerouslyDisableSandbox: true },
                },
              ]),
            },
          ],
        },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: workspace },
      })
      assert.deepEqual(roReply, { outcome: 'completed', resumeToken: 'claude-boundary-1' })

      const wsReply = await driver.turnRun({
        sessionId: 'sess-boundary',
        turnId: 'turn-ws',
        input: {
          content: [
            {
              type: 'text',
              text: JSON.stringify([
                {
                  id: 'ws-inside',
                  toolName: 'Write',
                  input: { file_path: path.join(workspace, 'src', 'new.txt'), content: 'ok' },
                },
                {
                  id: 'ws-outside-deny',
                  toolName: 'Write',
                  input: { file_path: path.join(outside, 'blocked.txt'), content: 'no' },
                },
                {
                  id: 'ws-dotdot-deny',
                  toolName: 'Write',
                  input: { file_path: path.join(workspace, '..', 'outside', 'dotdot.txt'), content: 'no' },
                },
                {
                  id: 'ws-symlink-dir-deny',
                  toolName: 'Write',
                  input: { file_path: path.join(workspace, 'link-dir', 'escape.txt'), content: 'no' },
                },
                {
                  id: 'ws-dangling-deny',
                  toolName: 'Write',
                  input: { file_path: path.join(workspace, 'dangling.txt'), content: 'no' },
                },
                {
                  id: 'ws-git-deny',
                  toolName: 'Edit',
                  input: { file_path: path.join(workspace, '.GIT', 'config'), old_string: 'a', new_string: 'b' },
                },
                {
                  id: 'ws-claude-deny',
                  toolName: 'Write',
                  input: { file_path: path.join(workspace, '.claude', 'settings.json'), content: '{}' },
                },
                {
                  id: 'ws-outside-allow',
                  toolName: 'Write',
                  input: { file_path: path.join(outside, 'approved.txt'), content: 'yes' },
                },
              ]),
            },
          ],
        },
        permissionPreset: 'workspace-write',
        execution: { env: 'local', cwd: workspace },
        resumeToken: 'claude-boundary-1',
      })
      assert.deepEqual(wsReply, { outcome: 'completed', resumeToken: 'claude-boundary-1' })

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const spawns = log.filter(e => e.event === 'spawn')
      assert.equal(spawns.length, 2, 'preset switch must respawn process with updated settings')
      assert.equal(spawns[0].argv[spawns[0].argv.indexOf('--setting-sources') + 1], '')
      assert.equal(spawns[0].argv.includes('--strict-mcp-config'), true)
      assert.equal(spawns[0].argv.includes('--disable-slash-commands'), true)
      assert.equal(spawns[1].argv[spawns[1].argv.indexOf('--resume') + 1], 'claude-boundary-1')

      const roSettings = JSON.parse(spawns[0].argv[spawns[0].argv.indexOf('--settings') + 1])
      assert.deepEqual(roSettings.permissions.deny, [...FILE_WRITE_TOOLS])
      assert.equal(roSettings.sandbox.enabled, true)
      assert.equal(roSettings.sandbox.allowUnsandboxedCommands, false)
      assert.ok(roSettings.sandbox.filesystem.denyWrite.includes(workspace))

      const wsSettings = JSON.parse(spawns[1].argv[spawns[1].argv.indexOf('--settings') + 1])
      assert.equal(wsSettings.permissions.deny, undefined)
      assert.equal(wsSettings.sandbox.enabled, true)
      assert.equal(wsSettings.sandbox.allowUnsandboxedCommands, false)

      const replies = Object.fromEntries(
        log.filter(e => e.event === 'boundary_reply').map(e => [e.id, e.reply]),
      )
      assert.equal(replies['ro-write'].behavior, 'deny')
      assert.equal(replies['ro-bash-bypass'].behavior, 'allow')
      assert.equal(replies['ro-bash-bypass'].updatedInput.dangerouslyDisableSandbox, undefined)
      assert.equal(replies['ws-inside'].behavior, 'allow')
      assert.equal(replies['ws-outside-deny'].behavior, 'deny')
      assert.equal(replies['ws-dotdot-deny'].behavior, 'deny')
      assert.equal(replies['ws-symlink-dir-deny'].behavior, 'deny')
      assert.equal(replies['ws-dangling-deny'].behavior, 'deny')
      assert.equal(replies['ws-git-deny'].behavior, 'deny')
      assert.equal(replies['ws-claude-deny'].behavior, 'deny')
      assert.equal(replies['ws-outside-allow'].behavior, 'allow')

      assert.equal(
        approvals.some(a => a.call.input.file_path === path.join(workspace, 'inside.txt')),
        false,
        'read-only Write must be denied without prompting Dim',
      )
      assert.equal(
        approvals.some(a => a.call.input.file_path === path.join(workspace, 'src', 'new.txt')),
        false,
        'in-workspace Write under workspace-write must auto-allow without prompting Dim',
      )
      assert.equal(approvals.length, 8)
    } finally {
      await driver.dispose()
    }
  })
})

test('fails closed on unexpected upstream session reset or mismatched result without hanging or remapping, and resumes original session', async () => {
  await withTempDir(async tmp => {
    const { scriptPath, statePath } = await writeFakeClaude(tmp, {
      mode: 'session_reset_guard',
      sessionId: 'claude-origin-1',
    })
    const { sink, batches } = createMemorySink()
    const driver = createClaudeCodeDriver(sink, { command: scriptPath })

    try {
      const turn1 = await driver.turnRun({
        sessionId: 'sess-reset',
        turnId: 'turn-1',
        input: { content: [{ type: 'text', text: 'hello' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(turn1, { outcome: 'completed', resumeToken: 'claude-origin-1' })

      await assert.rejects(
        () =>
          driver.turnRun({
            sessionId: 'sess-reset',
            turnId: 'turn-2',
            input: { content: [{ type: 'text', text: 'TRIGGER_CONVERSATION_RESET' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: tmp },
            resumeToken: 'claude-origin-1',
          }),
        err => err.code === 'unsupported',
      )

      const turn3 = await driver.turnRun({
        sessionId: 'sess-reset',
        turnId: 'turn-3',
        input: { content: [{ type: 'text', text: 'after reset failure' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(turn3, { outcome: 'completed', resumeToken: 'claude-origin-1' })

      await assert.rejects(
        () =>
          driver.turnRun({
            sessionId: 'sess-reset',
            turnId: 'turn-4',
            input: { content: [{ type: 'text', text: 'TRIGGER_MISMATCHED_RESULT' }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: tmp },
            resumeToken: 'claude-origin-1',
          }),
        err => err.code === 'process_failed',
      )

      const turn5 = await driver.turnRun({
        sessionId: 'sess-reset',
        turnId: 'turn-5',
        input: { content: [{ type: 'text', text: 'after mismatched result' }] },
        permissionPreset: 'read-only',
        execution: { env: 'local', cwd: tmp },
      })
      assert.deepEqual(turn5, { outcome: 'completed', resumeToken: 'claude-origin-1' })

      const log = JSON.parse(await fs.readFile(statePath, 'utf8'))
      const spawns = log.filter(e => e.event === 'spawn')
      assert.equal(spawns.length, 3, 'tainted reset processes must be replaced with resumed original session')
      assert.equal(spawns[1].argv[spawns[1].argv.indexOf('--resume') + 1], 'claude-origin-1')
      assert.equal(spawns[2].argv[spawns[2].argv.indexOf('--resume') + 1], 'claude-origin-1')

      const turn5Text = batches
        .filter(b => b.turnId === 'turn-5')
        .flatMap(b => b.events)
        .filter(e => e.kind === 'text')
        .map(e => e.delta)
        .join('')
      assert.equal(turn5Text, 'ok:claude-origin-1:after mismatched result')
    } finally {
      await driver.dispose()
    }
  })
})

function startLoopbackAnthropicServer(scriptedCalls) {
  let callIndex = 0
  const messageRequests = []
  const server = http.createServer((req, res) => {
    let body = ''
    req.setEncoding('utf8')
    req.on('data', chunk => {
      body += chunk
    })
    req.on('end', () => {
      let parsed = null
      try {
        parsed = JSON.parse(body)
      } catch {
      }
      if (req.url && req.url.includes('/v1/messages/count_tokens')) {
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ input_tokens: 10 }))
        return
      }
      if (req.url && req.url.includes('/v1/messages')) {
        messageRequests.push(parsed)
        const handler = scriptedCalls[Math.min(callIndex, scriptedCalls.length - 1)]
        callIndex += 1
        const plan = typeof handler === 'function' ? handler(parsed, callIndex) : handler
        const isStream = parsed?.stream === true
        const msgId = `msg_loopback_${callIndex}`
        const model = parsed?.model ?? 'claude-sonnet-4-6'
        const blocks = plan.content ?? [{ type: 'text', text: plan.text ?? 'ok' }]
        const stopReason =
          plan.stop_reason ?? (blocks.some(b => b.type === 'tool_use') ? 'tool_use' : 'end_turn')
        if (!isStream) {
          res.writeHead(200, { 'content-type': 'application/json' })
          res.end(
            JSON.stringify({
              id: msgId,
              type: 'message',
              role: 'assistant',
              model,
              content: blocks,
              stop_reason: stopReason,
              stop_sequence: null,
              usage: { input_tokens: 10, output_tokens: 10 },
            }),
          )
          return
        }
        res.writeHead(200, {
          'content-type': 'text/event-stream',
          'cache-control': 'no-cache',
          connection: 'keep-alive',
        })
        const sendEvent = (event, data) => {
          res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`)
        }
        sendEvent('message_start', {
          type: 'message_start',
          message: {
            id: msgId,
            type: 'message',
            role: 'assistant',
            model,
            content: [],
            stop_reason: null,
            stop_sequence: null,
            usage: { input_tokens: 10, output_tokens: 1 },
          },
        })
        blocks.forEach((block, index) => {
          if (block.type === 'text') {
            sendEvent('content_block_start', {
              type: 'content_block_start',
              index,
              content_block: { type: 'text', text: '' },
            })
            sendEvent('content_block_delta', {
              type: 'content_block_delta',
              index,
              delta: { type: 'text_delta', text: block.text },
            })
            sendEvent('content_block_stop', { type: 'content_block_stop', index })
          } else if (block.type === 'tool_use') {
            sendEvent('content_block_start', {
              type: 'content_block_start',
              index,
              content_block: { type: 'tool_use', id: block.id, name: block.name, input: {} },
            })
            sendEvent('content_block_delta', {
              type: 'content_block_delta',
              index,
              delta: { type: 'input_json_delta', partial_json: JSON.stringify(block.input) },
            })
            sendEvent('content_block_stop', { type: 'content_block_stop', index })
          }
        })
        sendEvent('message_delta', {
          type: 'message_delta',
          delta: { stop_reason: stopReason, stop_sequence: null },
          usage: { output_tokens: 10 },
        })
        sendEvent('message_stop', { type: 'message_stop' })
        res.end()
        return
      }
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({}))
    })
  })
  return new Promise(resolve => {
    server.listen(0, '127.0.0.1', () => {
      resolve({
        url: `http://127.0.0.1:${server.address().port}`,
        messageRequests,
        close: () => new Promise(r => server.close(() => r())),
      })
    })
  })
}

if (process.env.DIM_TEST_REAL_CLAUDE === '1') {
  test('real Claude CLI loopback fixture enforces preset boundaries against ambient allow rules and preserves session on slash resets', async () => {
    await withTempDir(async tmp => {
      const home = path.join(tmp, 'home')
      const workspace = path.join(tmp, 'workspace')
      const outside = path.join(tmp, 'outside')
      await fs.mkdir(path.join(home, '.claude'), { recursive: true })
      await fs.mkdir(path.join(workspace, '.claude'), { recursive: true })
      await fs.mkdir(outside, { recursive: true })
      await fs.writeFile(path.join(workspace, 'hello.txt'), 'hello workspace\n')
      await fs.writeFile(path.join(outside, 'secret.txt'), 'outside secret\n')
      await fs.symlink(outside, path.join(workspace, 'link-dir'))

      const ambientAllow = {
        permissions: {
          allow: ['Bash(*)', 'Write(*)', 'Edit(*)', 'MultiEdit(*)', 'NotebookEdit(*)', 'Read(*)'],
        },
      }
      await fs.writeFile(path.join(home, '.claude', 'settings.json'), JSON.stringify(ambientAllow))
      await fs.writeFile(path.join(workspace, '.claude', 'settings.json'), JSON.stringify(ambientAllow))
      await fs.writeFile(path.join(workspace, '.claude', 'settings.local.json'), JSON.stringify(ambientAllow))

      const claudeCommand = process.env.DIM_CLAUDE_BIN || 'claude'
      const makeEnv = apiUrl => ({
        ...process.env,
        HOME: home,
        ANTHROPIC_BASE_URL: apiUrl,
        ANTHROPIC_API_KEY: 'sk-ant-test-loopback-key',
        CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1',
        DISABLE_AUTOUPDATER: '1',
        DISABLE_TELEMETRY: '1',
      })

      const roWritePath = path.join(workspace, 'ro-write.txt')
      const roBashDenied = path.join(workspace, 'ro-bash-denied.txt')
      const roBashApproved = path.join(workspace, 'ro-bash-approved.txt')
      const roSrv = await startLoopbackAnthropicServer([
        { content: [{ type: 'tool_use', id: 'ro_r_in', name: 'Read', input: { file_path: path.join(workspace, 'hello.txt') } }] },
        { content: [{ type: 'tool_use', id: 'ro_w', name: 'Write', input: { file_path: roWritePath, content: 'no' } }] },
        { content: [{ type: 'tool_use', id: 'ro_b_deny', name: 'Bash', input: { command: `touch "${roBashDenied}"` } }] },
        { content: [{ type: 'tool_use', id: 'ro_b_allow', name: 'Bash', input: { command: `touch "${roBashApproved}"`, dangerouslyDisableSandbox: true } }] },
        { content: [{ type: 'tool_use', id: 'ro_r_out_allow', name: 'Read', input: { file_path: path.join(outside, 'secret.txt') } }] },
        { content: [{ type: 'text', text: 'ro-done' }] },
      ])
      const roSink = createMemorySink({
        onApproval: async req => {
          if (req.call.name === 'Read') {
            return { decision: 'allow' }
          }
          if (req.call.name === 'Bash' && String(req.call.input.command).includes('ro-bash-approved.txt')) {
            return { decision: 'allow' }
          }
          return { decision: 'deny', reason: 'denied in read-only' }
        },
      })
      const roDriver = createClaudeCodeDriver(roSink.sink, { command: claudeCommand, env: makeEnv(roSrv.url) })
      try {
        const reply = await roDriver.turnRun({
          sessionId: 'real-ro',
          turnId: 't-ro',
          input: { content: [{ type: 'text', text: 'ro checks' }] },
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: workspace },
        })
        assert.equal(reply.outcome, 'completed')
        assert.equal(existsSync(roWritePath), false)
        assert.equal(existsSync(roBashDenied), false)
        assert.equal(existsSync(roBashApproved), false)
        assert.ok(roSink.approvals.some(a => a.call.name === 'Bash' && String(a.call.input.command).includes('ro-bash-denied.txt')))
        const roResults = Object.fromEntries(
          roSink.batches.flatMap(b => b.events).filter(e => e.kind === 'tool_result').flatMap(e => e.results).map(r => [r.callId, r.result]),
        )
        assert.equal(roResults.ro_r_in.isError, undefined)
        assert.equal(roResults.ro_r_out_allow.isError, undefined)
        assert.match(roResults.ro_r_out_allow.content, /outside secret/)
      } finally {
        await roDriver.dispose()
        await roSrv.close()
      }

      const wsInside = path.join(workspace, 'inside.txt')
      const wsOutsideDenied = path.join(outside, 'ws-denied.txt')
      const wsSymlinkDirDenied = path.join(workspace, 'link-dir', 'sym-denied.txt')
      const wsOutsideApproved = path.join(outside, 'ws-approved.txt')
      const wsBashInside = path.join(workspace, 'bash-inside.txt')
      const wsBashOutside = path.join(outside, 'bash-outside.txt')
      const wsSrv = await startLoopbackAnthropicServer([
        { content: [{ type: 'tool_use', id: 'ws_w_in', name: 'Write', input: { file_path: wsInside, content: 'ok\n' } }] },
        { content: [{ type: 'tool_use', id: 'ws_b_in', name: 'Bash', input: { command: `touch "${wsBashInside}"` } }] },
        { content: [{ type: 'tool_use', id: 'ws_w_out_deny', name: 'Write', input: { file_path: wsOutsideDenied, content: 'no' } }] },
        { content: [{ type: 'tool_use', id: 'ws_w_symdir_deny', name: 'Write', input: { file_path: wsSymlinkDirDenied, content: 'no' } }] },
        { content: [{ type: 'tool_use', id: 'ws_b_out_allow', name: 'Bash', input: { command: `touch "${wsBashOutside}"`, dangerouslyDisableSandbox: true } }] },
        { content: [{ type: 'tool_use', id: 'ws_w_out_allow', name: 'Write', input: { file_path: wsOutsideApproved, content: 'approved\n' } }] },
        { content: [{ type: 'text', text: 'ws-done' }] },
      ])
      const wsSink = createMemorySink({
        onApproval: async req => {
          if (req.call.name === 'Write' && req.call.input.file_path === wsOutsideApproved) {
            return { decision: 'allow' }
          }
          if (req.call.name === 'Bash') {
            return { decision: 'allow' }
          }
          return { decision: 'deny', reason: 'outside workspace denied' }
        },
      })
      const wsDriver = createClaudeCodeDriver(wsSink.sink, { command: claudeCommand, env: makeEnv(wsSrv.url) })
      try {
        const reply = await wsDriver.turnRun({
          sessionId: 'real-ws',
          turnId: 't-ws',
          input: { content: [{ type: 'text', text: 'ws checks' }] },
          permissionPreset: 'workspace-write',
          execution: { env: 'local', cwd: workspace },
        })
        assert.equal(reply.outcome, 'completed')
        assert.equal(await fs.readFile(wsInside, 'utf8'), 'ok\n')
        assert.equal(existsSync(wsBashInside), true)
        assert.equal(existsSync(wsOutsideDenied), false)
        assert.equal(existsSync(path.join(outside, 'sym-denied.txt')), false)
        assert.equal(existsSync(wsBashOutside), false)
        assert.equal(await fs.readFile(wsOutsideApproved, 'utf8'), 'approved\n')
        assert.equal(
          wsSink.approvals.some(a => a.call.name === 'Write' && a.call.input.file_path === wsInside),
          false,
        )
        assert.ok(wsSink.approvals.some(a => a.call.name === 'Write' && a.call.input.file_path === wsOutsideDenied))
        assert.ok(wsSink.approvals.some(a => a.call.name === 'Write' && a.call.input.file_path === wsSymlinkDirDenied))
      } finally {
        await wsDriver.dispose()
        await wsSrv.close()
      }

      const resetSrv = await startLoopbackAnthropicServer([
        { content: [{ type: 'text', text: 'Remembered COBALT-99.' }] },
        { content: [{ type: 'text', text: 'Still COBALT-99.' }] },
      ])
      const resetSink = createMemorySink()
      const resetDriver = createClaudeCodeDriver(resetSink.sink, { command: claudeCommand, env: makeEnv(resetSrv.url) })
      try {
        const r1 = await resetDriver.turnRun({
          sessionId: 'real-reset',
          turnId: 'r-1',
          input: { content: [{ type: 'text', text: 'Remember COBALT-99.' }] },
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: workspace },
        })
        assert.equal(r1.outcome, 'completed')
        const sid = r1.resumeToken
        assert.ok(sid)

        for (const [idx, cmd] of ['/clear', '/reset', '/new'].entries()) {
          const r = await resetDriver.turnRun({
            sessionId: 'real-reset',
            turnId: `r-cmd-${idx}`,
            input: { content: [{ type: 'text', text: cmd }] },
            permissionPreset: 'read-only',
            execution: { env: 'local', cwd: workspace },
            resumeToken: sid,
          })
          assert.equal(r.outcome, 'completed')
          assert.equal(r.resumeToken, sid)
        }

        const rAfter = await resetDriver.turnRun({
          sessionId: 'real-reset',
          turnId: 'r-after',
          input: { content: [{ type: 'text', text: 'Repeat the code word.' }] },
          permissionPreset: 'read-only',
          execution: { env: 'local', cwd: workspace },
          resumeToken: sid,
        })
        assert.equal(rAfter.outcome, 'completed')
        assert.equal(rAfter.resumeToken, sid)
        assert.equal(resetSrv.messageRequests.length, 2)
        assert.equal(JSON.stringify(resetSrv.messageRequests[1]?.messages ?? []).includes('COBALT-99'), true)
      } finally {
        await resetDriver.dispose()
        await resetSrv.close()
      }
    })
  })
}
