import { randomUUID } from 'node:crypto'
import { setImmediate as immediate, setTimeout as delay } from 'node:timers/promises'
import type { PermissionPolicy, ProcessActivity, SessionRef, Sessions } from '../../../npm/plugin.js'
import type { InputMessageData } from '../../../npm/branch-services.js'
import { Catalog, select } from './catalog.ts'
import { parameters, payloadBytes, policy, render, stages, WorkflowError, type Source, type StageDefinition } from './definition.ts'
import { StageHistory } from './history.ts'
import { bounded, log, projectedBytes, RunStore, stageTerminal, storedReason, storedResultText, terminal, type Run, type Stage } from './store.ts'

export interface Caller { sessionId: string; branchId: string; callId: string; cwd: string }
export interface StartRequest {
  name: string; source?: Source; cwd: string; params: Record<string, string>
  caller?: Caller; report_to?: { session_id: string; branch_id: string }
}

const need = (runs: Run[], id: string, sessionId?: string): Run => {
  const run = runs.find(run => run.run_id === id)
  if (!run || (sessionId !== undefined && run.report_to?.session_id !== sessionId
    && (run.started_by === 'management' || run.started_by.session_id !== sessionId))) {
    throw new WorkflowError('run_not_found')
  }
  return run
}
const failed = (run: Run) => run.stages.some(stage => ['failed', 'stopped', 'lost'].includes(stage.state))
const escaped = (text: string) => text.replace(/[&<>"']/g, character => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&apos;' })[character]!)

/** What one line operation answered, as the workflow reads it: the value it
 * needs, or the code to record and whether the caller may retry. */
type LineAnswer<T> = { ok: true; value: T } | { ok: false; code: string; retryable: boolean }

/** A refusal in the workflow's own terms: the target owner's code when the
 * owner wrote one, else the route's. */
const refusal = (error: { code: string; retryable?: boolean; owner_code?: string | null }) =>
  ({ code: error.owner_code ?? error.code, retryable: error.retryable === true })

/** The targets a route reports as gone: the Session or the line is not there,
 * or the owner closed it. */
const gone = (code: string) =>
  ['no_session', 'no_line', 'Closed', 'UnknownBranch', 'BranchEnded'].includes(code)

/** One fixed process row owns runs, native operations and store writes. */
export class Workflow {
  readonly catalog: Catalog
  readonly sessions: Sessions
  readonly store: RunStore
  readonly activity: ProcessActivity
  readonly jobs = new Map<string | symbol, Promise<unknown>>()
  readonly abort = new AbortController()
  closing = false
  closingAt: number | undefined
  fault: Error | undefined
  pruning: Promise<void> | undefined
  maintenance: ReturnType<typeof setInterval> | undefined

  /// The report's guidance line, with `{run_id}` substituted.
  private readonly reportGuidance: string

  constructor(catalog: Catalog, sessions: Sessions, store: RunStore, activity: ProcessActivity,
    reportGuidance = 'Use workflow status with run_id {run_id} for stored stage results.') {
    this.catalog = catalog
    this.sessions = sessions
    this.store = store
    this.activity = activity
    this.reportGuidance = reportGuidance
  }

  available() {
    if (this.fault) throw this.fault
    if (this.closing) throw new WorkflowError('service_reloading')
  }

  private fail(error: unknown) {
    this.fault = error instanceof Error ? error : new Error(String(error))
    console.error('Workflow', this.fault.message)
  }

  private async admitted<T>(work: () => Promise<T>): Promise<T> {
    const hold = await this.activity.hold()
    if (hold === null) throw new WorkflowError('service_reloading')
    try { return await work() }
    finally { await this.activity.release(hold) }
  }

  track<T>(work: () => Promise<T>): Promise<T> {
    this.available()
    const id = Symbol('call')
    const task = this.admitted(work).finally(() => this.jobs.delete(id))
    this.jobs.set(id, task)
    return task
  }

  private async own(id: string | symbol, work: () => Promise<void>) {
    const hold = await this.activity.hold()
    if (hold === null) throw new WorkflowError('service_reloading')
    const task = immediate().then(work).finally(() => this.activity.release(hold)).catch(error => this.fail(error)).finally(() => {
      this.jobs.delete(id)
      if (!this.closing) void this.retain().catch(error => console.error('Workflow', 'retention failed', error))
    })
    this.jobs.set(id, task)
  }

  async restore() {
    const pending = await this.store.update(runs => {
      for (const run of runs) {
        if (!terminal(run)) {
          for (const stage of run.stages) {
            if (stage.state === 'launching' || stage.state === 'running') {
              stage.state = 'lost'
              stage.reason = 'owner_interrupted'
            } else if (stage.state === 'waiting') stage.state = 'skipped'
          }
          this.finish(run, 'interrupted')
        }
      }
      return runs.filter(run => run.report.state === 'pending').map(run => run.run_id)
    })
    await this.own(Symbol('startup'), async () => {
      for (const id of pending) await this.own(id, () => this.report(id))
    })
    this.maintenance = setInterval(() => {
      if (!this.closing) void this.retain().catch(error => console.error('Workflow', 'retention failed', error))
    }, 60_000)
  }

  async start(request: StartRequest, cancelled: () => boolean) {
    this.available()
    const configured = await this.catalog.load(request.cwd)
    const definition = select(configured.entries, request.name, request.source)
    const accepted = parameters(definition, request.params)
    const source = configured.entries.find(entry => entry.enabled && entry.definition === definition)!.source
    const run: Run = {
      run_id: randomUUID(), name: definition.name, source, definition, params: accepted, cwd: request.cwd,
      ...(request.caller ? { report_to: { session_id: request.caller.sessionId, branch_id: request.caller.branchId } }
        : request.report_to ? { report_to: request.report_to } : {}),
      started_by: request.caller ? { kind: 'tool', session_id: request.caller.sessionId,
        branch_id: request.caller.branchId, call_id: request.caller.callId } : 'management',
      created_at: new Date().toISOString(), state: 'running', report: { state: 'none' }, log: [],
      stages: definition.steps.flatMap((step, index) => stages(step).map(stage => ({ id: stage.id, step: index, state: 'waiting' as const }))),
    }
    const known = await this.store.read()
    this.available()
    if (cancelled()) throw new WorkflowError('cancelled')
    if (known.filter(run => !terminal(run)).length >= configured.document.max_concurrent_runs) {
      throw new WorkflowError('limit_exceeded')
    }
    await this.retain(projectedBytes([run]))
    await this.store.update(runs => {
      this.available()
      if (cancelled()) throw new WorkflowError('cancelled')
      if (runs.filter(run => !terminal(run)).length >= configured.document.max_concurrent_runs) {
        throw new WorkflowError('limit_exceeded')
      }
      log(run, 'Run accepted')
      runs.push(run)
      if (projectedBytes(runs) > payloadBytes) throw new WorkflowError('limit_exceeded')
    })
    await this.own(run.run_id, () => this.drive(run.run_id, configured.document.max_concurrent_stages))
    return run
  }

  status(id: string, sessionId?: string): Promise<Run>
  status(id?: string, sessionId?: string): Promise<Run | Run[]>
  async status(id?: string, sessionId?: string) {
    this.available()
    const runs = await this.store.read()
    return id === undefined ? runs : need(runs, id, sessionId)
  }

  async stop(id: string, sessionId?: string) {
    this.available()
    const active = await this.store.update(runs => {
      const run = need(runs, id, sessionId)
      if (terminal(run)) return false
      run.state = 'stopping'
      log(run, 'Stop requested')
      for (const stage of run.stages) if (stage.state === 'waiting') stage.state = 'skipped'
      return true
    })
    if (active) await this.jobs.get(id)
    return this.status(id, sessionId)
  }

  private finish(run: Run, state: 'completed' | 'failed' | 'stopped' | 'interrupted') {
    run.state = state
    run.ended_at = new Date().toISOString()
    run.report = run.report_to && state !== 'stopped'
      ? { state: 'pending', submission_id: `workflow:${randomUUID()}`, attempt_open: false } : { state: 'none' }
    log(run, `Run ${state}`)
  }

  private async current(id: string) { return need(await this.store.read(), id) }

  private async drive(id: string, limit: number) {
    for (let step = 0;; step++) {
      const run = await this.current(id)
      if (this.fault) return
      if (this.closing || run.state === 'stopping' || failed(run) || step === run.definition.steps.length) break
      const definitions = stages(run.definition.steps[step])
      const results: Record<string, string> = Object.fromEntries(run.stages
        .filter(stage => stage.state === 'completed').map(stage => [stage.id, stage.result_text!]))
      const prompts = new Map<string, string>()
      const oversized = new Set<string>()
      for (const stage of definitions) {
        try { prompts.set(stage.id, render(stage, run.params, results)) }
        catch (error) {
          if (!(error instanceof WorkflowError) || error.code !== 'prompt_too_large') throw error
          oversized.add(stage.id)
        }
      }
      if (oversized.size) {
        await this.store.update(runs => {
          const run = need(runs, id)
          for (const stage of run.stages.filter(stage => stage.step === step)) {
            stage.state = oversized.has(stage.id) ? 'failed' : 'skipped'
            if (oversized.has(stage.id)) stage.reason = 'prompt_too_large'
          }
        })
        break
      }
      // Capture and persist A17 authority before admitting any sibling.
      await this.admit(id, definitions[0])
      let next = 0
      await Promise.all(Array.from({ length: Math.min(limit, definitions.length) }, async () => {
        try {
          while (next < definitions.length) {
            const index = next++
            const stage = definitions[index]
            if (index !== 0) await this.admit(id, stage)
            await this.executeStage(id, stage.id, prompts.get(stage.id)!)
          }
        } catch (error) {
          this.fail(error)
        }
      }))
    }
    if (this.fault) return
    await this.store.update(runs => {
      const run = need(runs, id)
      for (const stage of run.stages) if (stage.state === 'waiting') stage.state = 'skipped'
      this.finish(run, this.closing ? 'interrupted' : run.state === 'stopping' ? 'stopped' : failed(run) ? 'failed' : 'completed')
    })
    if (!this.closing) await this.report(id)
  }

  private async admit(id: string, definition: StageDefinition) {
    const run = await this.store.update(runs => {
      const run = need(runs, id)
      const stage = run.stages.find(stage => stage.id === definition.id)!
      if (this.closing || this.fault || run.state !== 'running' || failed(run)) {
        if (stage.state === 'waiting') stage.state = 'skipped'
        return undefined
      }
      stage.state = 'launching'
      if (definition.agent !== undefined) stage.agent_id = definition.agent
      return run
    })
    if (!run) return
    const starter: SessionRef | undefined = !run.policy_cap && run.started_by !== 'management'
      ? { sessionId: run.started_by.session_id, branchId: run.started_by.branch_id } : undefined
    const requested: PermissionPolicy | undefined = run.policy_cap ?? policy(run.definition)
    const reply = await this.sessions.launch({ cwd: run.cwd,
      ...(starter ? { starter } : {}), ...(requested ? { policy: requested } : {}),
      ...(definition.agent === undefined ? {} : { agent: definition.agent }),
      ...(definition.model === undefined ? {} : { model: definition.model }),
    })
    await this.store.update(runs => {
      const run = need(runs, id)
      const stage = run.stages.find(stage => stage.id === definition.id)!
      if (reply.ok) {
        stage.session_id = reply.value.sessionId
        if (!run.policy_cap) run.policy_cap = reply.value.policy
      } else { stage.state = 'failed'; stage.reason = reply.error.code }
    })
  }

  private async executeStage(id: string, stageId: string, prompt: string) {
    let run = await this.current(id)
    let stage = run.stages.find(stage => stage.id === stageId)!
    if (stageTerminal(stage)) return
    if (this.closing || run.state === 'stopping' || failed(run)) {
      await this.store.update(runs => { need(runs, id).stages.find(stage => stage.id === stageId)!.state = 'stopped' })
      return
    }
    if (!stage.session_id) throw new WorkflowError('invalid_data', 'Launch reply was not persisted')
    const sessionId = stage.session_id
    const submissionId = `workflow:${randomUUID()}`
    const accepted = await this.store.update(runs => {
      const run = need(runs, id)
      const stage = run.stages.find(stage => stage.id === stageId)!
      if (this.closing || this.fault || run.state !== 'running' || failed(run)) { stage.state = 'stopped'; return false }
      stage.submission_id = submissionId
      return true
    })
    if (!accepted) return
    const input: InputMessageData = { mode: 'queue', submission_id: submissionId,
      blocks: [{ type: 'raw', text: `<dim-workflow kind="stage" run="${escaped(id)}" stage="${escaped(stageId)}"></dim-workflow>` }],
      user: { content: [{ type: 'text', text: prompt }] },
    }
    let receipt = await this.deliver(sessionId, 'main', input)
    let inputId: string | undefined
    while (inputId === undefined) {
      if (receipt.ok) { inputId = receipt.value.inputId; break }
      const code = receipt.code
      if (!receipt.retryable && !gone(code)) {
        await this.store.update(runs => {
          const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
          stage.state = 'failed'; stage.reason = code
        })
        return
      }
      for (;;) {
        if (this.fault) return
        const lookup = await this.lookup(sessionId, 'main', submissionId)
        if (lookup.ok && lookup.value) { inputId = lookup.value.inputId; break }
        if (!lookup.ok && !lookup.retryable) {
          await this.store.update(runs => {
            const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
            stage.state = 'failed'; stage.reason = lookup.code
          })
          return
        }
        if (lookup.ok) {
          const run = await this.current(id)
          if (this.closing || run.state === 'stopping' || failed(run)) {
            await this.store.update(runs => { need(runs, id).stages.find(stage => stage.id === stageId)!.state = 'stopped' })
            return
          }
          await this.pause()
          receipt = await this.deliver(sessionId, 'main', input)
          break
        }
        if (this.closing && Date.now() - this.closingAt! >= 10_000) {
          await this.store.update(runs => {
            const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
            stage.state = 'lost'; stage.reason = 'owner_interrupted'
          })
          return
        }
        await this.pause()
      }
    }
    await this.store.update(runs => {
      const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
      stage.input_event_id = inputId
      stage.state = 'running'
    })
    const history = new StageHistory(this.sessions, sessionId, inputId)
    let stopSent = false
    for (;;) {
      if (this.fault) return
      const complete = await history.read()
      if (complete && history.outcome) {
        await this.store.update(runs => {
          const run = need(runs, id)
          const stage = run.stages.find(stage => stage.id === stageId)!
          Object.assign(stage, history.outcome)
          if (stage.result_text !== undefined) {
            stage.result_text = storedResultText(run, stage, stage.result_text)
          }
          if (stage.reason !== undefined) stage.reason = storedReason(stage.reason)
        })
        return
      }
      run = await this.current(id)
      if (this.closing && Date.now() - this.closingAt! >= 10_000) {
        await this.store.update(runs => {
          const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
          stage.state = 'lost'; stage.reason = 'owner_interrupted'
        })
        return
      }
      if (complete && (this.closing || run.state === 'stopping' || failed(run))) {
        if (!history.consumed) {
          const withdrawn = await this.sessions.call({
            sessionId,
            lineId: 'main',
            service: 'inputQueue',
            method: 'withdraw',
            args: [{ input_id: inputId, reason: 'workflow stopping' }],
          })
          if (withdrawn.ok && withdrawn.value.status === 'deleted') {
            await this.store.update(runs => { need(runs, id).stages.find(stage => stage.id === stageId)!.state = 'stopped' })
            return
          }
          if (!withdrawn.ok && withdrawn.error.code !== 'reloading' && withdrawn.error.code !== 'session_reloading') {
            await this.store.update(runs => {
              const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
              stage.state = 'failed'; stage.reason = withdrawn.error.code
            })
            return
          }
        } else if (!stopSent) {
          const reply = await this.stopLine(sessionId, 'main', 'workflow stopping')
          if (reply.ok) stopSent = true
          else if (!reply.retryable && !gone(reply.code)) {
            await this.store.update(runs => {
              const stage = need(runs, id).stages.find(stage => stage.id === stageId)!
              stage.state = 'failed'; stage.reason = reply.code
            })
            return
          }
        }
      }
      await this.pause()
    }
  }

  /** Commits one input on `branchId` and waits for its publication: a delivery
   * record must not outrun the store. Once the input committed, a publication
   * wait that fails for any reason but a gone line answers the retryable
   * `publication_unknown`: the caller resubmits the same submission id, which
   * the line accepts once and answers with the first input. */
  private async deliver(sessionId: string, branchId: string, message: InputMessageData):
    Promise<LineAnswer<{ inputId: string; sequence: number }>> {
    const written = await this.sessions.call({ sessionId, lineId: branchId, service: 'timelineContext',
      method: 'input', args: [message] })
    if (!written.ok) return { ok: false, ...refusal(written.error) }
    const event = written.value.event
    for (;;) {
      const published = await this.sessions.call({ sessionId, lineId: branchId, service: 'timelineContext',
        method: 'waitPublished', args: [event.sequence] })
      if (published.ok) return { ok: true, value: { inputId: event.id, sequence: Number(event.sequence) } }
      const failed = refusal(published.error)
      if (gone(failed.code)) return { ok: false, ...failed }
      if (!failed.retryable) return { ok: false, code: 'publication_unknown', retryable: true }
      await this.pause()
    }
  }

  /** The line's answer to a submission id: the committed input, nothing, or a
   * failure. */
  private async lookup(sessionId: string, branchId: string, submissionId: string):
    Promise<LineAnswer<{ inputId: string } | null>> {
    const reply = await this.sessions.call({ sessionId, lineId: branchId, service: 'timelineContext',
      method: 'lookup', args: [submissionId] })
    if (!reply.ok) return { ok: false, ...refusal(reply.error) }
    return { ok: true, value: reply.value === null ? null : { inputId: reply.value.id } }
  }

  /** Stops the line's turn and answers its confirmed cutoff. */
  private async stopLine(sessionId: string, branchId: string, reason: string):
    Promise<LineAnswer<{ sequence: number | bigint }>> {
    const reply = await this.sessions.call({ sessionId, lineId: branchId, service: 'timelineContext',
      method: 'stop', args: [reason] })
    return reply.ok ? { ok: true, value: { sequence: reply.value } } : { ok: false, ...refusal(reply.error) }
  }

  private async pause() {
    try { await delay(1000, undefined, this.closing ? undefined : { signal: this.abort.signal }) }
    catch (error) { if (!this.closing) throw error }
  }

  private reportText(run: Run): string {
    const last = run.definition.steps.length - 1
    const preview = bounded(run.stages.filter(stage => stage.step === last)
      .map(stage => `${stage.id}: ${stage.result_text ?? stage.reason ?? stage.state}`).join('\n'), 4 * 1024)
    const guidance = this.reportGuidance.replaceAll('{run_id}', run.run_id)
    const text = `Workflow ${run.run_id}: ${run.state}.\n${run.stages.map(stage => `${stage.id}: ${stage.state}`).join('\n')}\n${preview}\n${guidance}`
    return `<dim-workflow kind="report" run="${escaped(run.run_id)}" status="${run.state}">${escaped(text)}</dim-workflow>`
  }

  /** Sends the pending report. A retry, including one by a replacement
   * generation, resubmits the same submission id: the destination branch
   * accepts it once and replies the first input's receipt. */
  private async report(id: string) {
    while (!this.closing && !this.fault) {
      const run = await this.current(id)
      if (run.report.state !== 'pending') return
      const report = run.report
      const address = { sessionId: run.report_to!.session_id, branchId: run.report_to!.branch_id }
      await this.store.update(runs => {
        const pending = need(runs, id).report
        if (pending.state === 'pending') pending.attempt_open = true
      })
      const text = this.reportText(run)
      const reply = await this.deliver(address.sessionId, address.branchId,
        { submission_id: report.submission_id, mode: 'steer', blocks: [{ type: 'raw', text }] })
      await this.store.update(runs => {
        const run = need(runs, id)
        if (reply.ok) run.report = { state: 'delivered' }
        else if (reply.code === 'AmbiguousSubmission') {
          run.report = { state: 'delivered' }
          log(run, 'Duplicate report violation: input ambiguous')
        } else if (gone(reply.code) || reply.code === 'InvalidInput') {
          run.report = { state: 'undeliverable', reason: reply.code }
          if (reply.code === 'InvalidInput') log(run, 'Invalid report rejected')
        } else {
          const pending = run.report
          if (pending.state === 'pending') pending.attempt_open = false
          log(run, `Report input failed: ${reply.code}`)
        }
      })
      if (reply.ok || !reply.retryable) return
      await this.pause()
    }
  }

  private retain(reserve = 0): Promise<void> {
    if (this.pruning) {
      return reserve ? this.pruning.then(() => this.retain(reserve)) : this.pruning
    }
    const task = this.admitted(() => this.prune(reserve)).finally(() => {
      if (this.pruning === task) this.pruning = undefined
    })
    this.pruning = task
    return task
  }

  private async prune(reserve = 0) {
    if (this.closing) return
    const runs = await this.store.read()
    const terminalRuns = runs.filter(run => terminal(run) && run.report.state !== 'pending')
      .sort((a, b) => b.ended_at!.localeCompare(a.ended_at!) || b.run_id.localeCompare(a.run_id))
    const expired = terminalRuns.slice(100).filter(run => !this.jobs.has(run.run_id))
    const expiring = new Set(expired.map(run => run.run_id))
    for (const run of [...terminalRuns].reverse()) {
      if (!reserve || projectedBytes(runs.filter(candidate => !expiring.has(candidate.run_id))) + reserve <= payloadBytes) break
      if (expiring.has(run.run_id) || this.jobs.has(run.run_id)) continue
      expiring.add(run.run_id)
      expired.push(run)
    }
    const references = new Set(runs.filter(run => !expiring.has(run.run_id))
      .flatMap(run => run.stages.flatMap(stage => stage.session_id ? [stage.session_id] : [])))
    for (const run of expired) {
      if (this.closing) return
      let removed = true
      for (const sessionId of new Set(run.stages.flatMap(stage => stage.session_id ? [stage.session_id] : []))) {
        if (references.has(sessionId)) continue
        const reply = await this.sessions.delete({ sessionId })
        if (!reply.ok && reply.error.code !== 'session_closed') {
          removed = false
          console.error('Workflow', 'retention delete failed', reply.error.code)
          await this.store.update(runs => { log(need(runs, run.run_id), `Retention delete failed: ${reply.error.code}`) })
          break
        }
      }
      if (removed) await this.store.update(runs => {
        const index = runs.findIndex(candidate => candidate.run_id === run.run_id)
        if (index >= 0) runs.splice(index, 1)
      })
    }
  }

  async close() {
    this.closing = true
    this.closingAt = Date.now()
    clearInterval(this.maintenance)
    this.abort.abort()
    try {
      while (this.jobs.size) await Promise.allSettled([...this.jobs.values()])
      await this.pruning
    } finally {
      await this.store.scope.close()
    }
  }
}
