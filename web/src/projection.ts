/**
 * Folds one branch's events into the timeline rows the chat page draws,
 * following the TUI's `crates/dim-cli/src/projection.rs`:
 *
 * - events apply once, in sequence order; a replayed or duplicate one is skipped;
 * - reasoning and answer text stream into one row per model request, and the
 *   unwritten tail from `session.model.progress` shows until committed deltas
 *   overtake it; a stream settles on what the Timeline holds;
 * - a tool row opens on `step/tool-use` and completes on its result.
 *
 * Rows are immutable values: a change replaces the row, so a published copy of
 * `rows` re-renders only the rows that changed.
 */
import { failureLine } from "./failures"
import type { Goal } from "./goal"
import { branchPurposeSummary } from "./lines"
import type { AskQuestion, McpToolIdentity, ModelFailure, ModelId, ModelProgress, ProviderPresentation, QueuedInput, SessionEvent, ToolResult } from "./rpc/protocol"

export type TimelineFailure = { operation: "branch_create" | "model_generation"; sequence: number; at: number; line?: string }

export type TimelineRow =
  /**
   * `inputId` is the `input/message` event's id. `settled` is true once a turn
   * end follows the input's consumption (`input/consumed`, which Loop writes
   * for every applied input when a request takes it); until then the input is
   * held, applied and waiting for a request, or in the running turn. A
   * withdrawn input leaves no row: `input/deleted` removes it, as a steer
   * withdrawal sends the message again as a new input.
   */
  | { kind: "user"; key: string; text: string; images?: import("./rpc/protocol").ImageBlock[]; skills?: string[]; hooks?: number; at: number; sequence: number; cut: number; inputId: string; settled: boolean; pending?: "submitted" | "applied"; line?: string }
  | { kind: "assistant"; key: string; text: string; streaming: boolean; at?: number; turnEnd?: number; sourceId?: string; line?: string }
  | { kind: "thinking"; key: string; text: string; streaming: boolean; elapsedMs?: number }
  | { kind: "tool"; key: string; callId: string; name: string; input: Record<string, unknown>; pending: boolean; result?: ToolResult; mcp?: McpToolIdentity; reviewOutcome?: "allow" | "deny" }
  | { kind: "line"; key: string; branchId: string; title?: string; purpose: string; before?: string; failed?: boolean; failure?: TimelineFailure & { message: string } }
  | { kind: "line-ended"; key: string; issuer: "itself" | "operation" | "ancestor"; ancestor?: string }
  | { kind: "source-message"; key: string; from: string; steer: boolean; final: boolean; body: string }
  | { kind: "source-idle"; key: string; branch: string; status: string }
  | { kind: "source-ended"; key: string; branch: string }
  | { kind: "hook-follow-up"; key: string; body: string; lines: number }
  | { kind: "error"; key: string; text: string; details?: ModelFailure; failure?: TimelineFailure; presentation?: ProviderPresentation }
  | { kind: "compaction"; key: string; missingSections: string[]; fallback?: never }
  | { kind: "compaction"; key: string; fallback: true }
  | { kind: "stopped"; key: string }
  | { kind: "turn-start"; key: string; turnId: string; at: number }
  | { kind: "turn-end"; key: string; turnId: string; at: number; sequence: number; completed: boolean }

type InputProgress = { kind: "held" } | { kind: "applied" } | { kind: "consumed"; at: number } | { kind: "settled" } | { kind: "deleted" }

/** A request's reasoning or answer while it is still arriving. */
type Stream = {
  index: number
  /** The request's committed deltas this stream drew. */
  written: string
  /** The open thinking block's identity, as the progress notice named it. */
  partId?: string
  /** The latest unwritten tail and the offset it follows. */
  progress?: { text: string; offset: number }
}

/**
 * The Unicode scalar values a request committed in its answer and its thought,
 * the unit of progress offsets, and its newest thought block's identity.
 */
type Committed = { text: number; thinking: number; partId?: string }

/** The reason a steer writes on the request it replaces before any output. */
const REPLACED_BY_STEER = "replaced by steer"

export class ThinkingDeltaDecoder {
  private state: {
    requestId: string | undefined
    thinkingPartId: string | undefined
    thinkingOffset: number
    text: string
    chars: number | undefined
  } | undefined

  get empty(): boolean {
    return this.state === undefined
  }

  resolve(progress: ModelProgress): ModelProgress {
    if (progress.thinkingDelta === undefined || progress.thinkingBaseLength === undefined) {
      if (progress.thinking === "" && progress.thinkingOffset === 0) {
        this.state = undefined
      } else {
        this.state = {
          requestId: progress.requestId,
          thinkingPartId: progress.thinkingPartId,
          thinkingOffset: progress.thinkingOffset,
          text: progress.thinking,
          chars: undefined,
        }
      }
      return progress
    }
    const delta = progress.thinkingDelta
    const base = progress.thinkingBaseLength
    const state = this.state
    let text: string
    let offset: number
    let chars: number
    const deltaChars = [...delta].length
    if (
      state !== undefined
      && state.requestId === progress.requestId
      && state.thinkingPartId === progress.thinkingPartId
      && state.thinkingOffset === progress.thinkingOffset
    ) {
      const prevChars = state.chars ?? [...state.text].length
      if (base >= state.thinkingOffset && base <= state.thinkingOffset + prevChars) {
        const keep = base - state.thinkingOffset
        if (keep === prevChars) {
          text = state.text + delta
          chars = prevChars + deltaChars
        } else {
          text = [...state.text].slice(0, keep).join("") + delta
          chars = keep + deltaChars
        }
        offset = state.thinkingOffset
      } else {
        text = delta
        offset = base
        chars = deltaChars
      }
    } else {
      text = delta
      offset = base
      chars = deltaChars
    }
    this.state = {
      requestId: progress.requestId,
      thinkingPartId: progress.thinkingPartId,
      thinkingOffset: offset,
      text,
      chars,
    }
    const { thinkingDelta: _delta, thinkingBaseLength: _base, ...rest } = progress
    return { ...rest, thinking: text, thinkingOffset: offset }
  }
}

export class Projection {
  private replayKeys: boolean

  constructor(replayKeys = false) {
    this.replayKeys = replayKeys
  }

  rows: TimelineRow[] = []
  /** Highest event sequence applied. */
  cursor = 0
  /** The newest turn end on this line, the cut `/branch` and `+` use. */
  lastTurnEnd: number | undefined
  /** The model the branch last adopted (`context/configured`). */
  model: ModelId | undefined
  private answers = new Map<string, Stream>()
  private lastAnswerKey: string | undefined
  private thoughts = new Map<string, Stream>()
  /** The block start of each open thought, its first durable `thinking` event. */
  private thoughtStarts = new Map<string, number>()
  private tools = new Map<string, number>()
  private lines = new Map<string, number>()
  /** `ask_user` calls whose batch has no `step/tool-result` yet, oldest first. */
  private asks: Array<{ requestId: string; callId: string; questions: AskQuestion[] }> = []
  /** Each user input's progress through its turn, by input id; an id may arrive before its message's row, in a later window. */
  private inputs = new Map<string, InputProgress>()
  private appliedSlots = new Map<string, { index: number; sequence: number }>()
  /** Messages the server holds in the queue: written, not yet adopted, not withdrawn. */
  private held = new Map<string, QueuedInput>()
  goal: Goal | undefined
  private controlCursor = 0
  /** The output `session.turn.get` reported running, the request the page must not treat as ended. */
  private output: { requestId: string; textCharacters: number; thinkingCharacters: number } | undefined
  /** What each request committed, which both its rows and its progress frames count in. */
  private committed = new Map<string, Committed>()
  /** Requests whose text, thinking or tool row already showed. */
  private showedOutput = new Set<string>()
  /** Requests whose only visible output so far is progress thinking. */
  private showedThinking = new Set<string>()
  /** Thinking blocks a replaced attempt left, whose late notices must not reopen them. */
  private discardedThoughts = new Map<string, Set<string>>()
  /** Requests whose terminal fact arrived: no later snapshot describes them. */
  private endedRequests = new Set<string>()
  /** The requests the running turn has shown, by its start, output steps, frames and reads. */
  private turnRequests = new Set<string>()
  /**
   * The requests of the turn whose end this line applied: their rows are closed
   * and their counts dropped, so a frame that still names one arrives late and
   * draws nothing. A later turn cannot name one again, since every request gets
   * a fresh id (crates/dim-agent-capabilities/src/agent_loop.rs, `start_request`),
   * and one turn is as late as a client can be: it keeps one frame per line and
   * drops it when the turn end applies (stores/chat.ts).
   */
  private endedTurnRequests = new Set<string>()
  /** Names each thought row; a rebuilt row gets a new one. */
  private rowSeq = 0
  /** The error of the model failure the latest turn end may repeat. */
  private shownFailure: string | undefined
  private thinkingWire = new ThinkingDeltaDecoder()

  /** The messages still queued on this branch, oldest first. */
  queued(): readonly QueuedInput[] {
    return [...this.held.values()]
  }

  /** The waiting `ask_user` calls of this branch: named by batch `requestId` and call id. */
  waiting(): readonly { requestId: string; callId: string; questions: AskQuestion[] }[] {
    return this.asks
  }

  restoreControls(inputs: readonly QueuedInput[], asks: typeof this.asks, through: number, applied: readonly string[] = []): void {
    this.held = new Map(inputs.map(input => [input.id, input]))
    for (const input of inputs) if (!this.inputs.has(input.id)) this.inputs.set(input.id, { kind: "held" })
    for (const id of applied) this.inputs.set(id, { kind: "applied" })
    this.updateUserRows()
    this.asks = asks
    this.controlCursor = through
  }

  applyControl(event: SessionEvent): void {
    if (event.sequence <= this.controlCursor) return
    this.controlCursor = event.sequence
    const content = event.content
    switch (content.kind) {
      case "input":
        if (content.user !== undefined && (content.mode ?? "queue") === "queue" && content.blocks.length === 0) {
          this.held.set(event.id, { id: event.id, sequence: event.sequence, text: content.text ?? "", skills: content.skills, hooks: content.hooks, content: content.content, user: content.user })
        }
        break
      case "input-applied":
      case "input-consumed":
      case "input-deleted": this.held.delete(content.inputId); break
      case "tool-call":
        for (const ask of content.asks) this.asks.push({ requestId: content.requestId, callId: ask.callId, questions: ask.questions })
        break
      case "tool-result":
        this.asks = this.asks.filter(ask => ask.requestId !== content.requestId || !content.results.some(result => result.callId === ask.callId))
        break
    }
  }

  activeOutput(output: { requestId: string; textCharacters: number; thinkingCharacters: number }): void {
    if (this.endedTurnRequests.has(output.requestId)) return
    this.turnRequests.add(output.requestId)
    this.output = output
    const committed = this.requestChars(output.requestId)
    committed.text = output.textCharacters
    committed.thinking = output.thinkingCharacters
  }

  /** The request whose output `session.turn.get` reported as running. */
  activeRequestId(): string | undefined {
    return this.output?.requestId
  }

  /** Applies one event; false when it was already applied. */
  apply(event: SessionEvent): boolean {
    if (event.sequence <= this.cursor) return false
    this.cursor = event.sequence
    this.applyControl(event)
    const content = event.content
    if ("requestId" in content) this.turnRequests.add(content.requestId)
    switch (content.kind) {
      case "input":
        if (content.text !== undefined) {
          const images = content.content.filter((block) => block.type === "image")
          this.push({
            kind: "user",
            key: `user-${event.sequence}`,
            text: content.text,
            ...(images.length === 0 ? {} : { images }),
            skills: content.skills,
            ...(content.hooks === undefined ? {} : { hooks: content.hooks }),
            at: event.createAt,
            sequence: event.sequence,
            cut: Math.max(0, event.sequence - 1),
            inputId: event.id,
            settled: false,
            ...(content.mode === "steer" ? { pending: "submitted" as const } : {}),
          })
          this.inputs.set(event.id, { kind: "held" })
        }
        break
      case "input-applied": {
        if (this.inputs.get(content.inputId)?.kind !== "settled") this.inputs.set(content.inputId, { kind: "applied" })
        const index = this.lastRow(row => row.kind === "user" && row.inputId === content.inputId)
        if (index >= 0) {
          this.appliedSlots.delete(content.inputId)
          if (index < this.rows.length - 1) {
            const row = this.rows[index]!
            this.removeRow(index)
            this.push(row)
          }
        } else {
          this.appliedSlots.set(content.inputId, { index: this.rows.length, sequence: event.sequence })
        }
        this.updateUserRows(content.inputId)
        break
      }
      case "input-deleted": {
        this.inputs.set(content.inputId, { kind: "deleted" })
        this.appliedSlots.delete(content.inputId)
        const index = this.lastRow(row => row.kind === "user" && row.inputId === content.inputId)
        if (index >= 0) this.removeRow(index)
        break
      }
      case "input-consumed":
        if (this.inputs.get(content.inputId)?.kind !== "settled") this.inputs.set(content.inputId, { kind: "consumed", at: event.sequence })
        this.updateUserRows(content.inputId)
        break
      case "source-input": {
        const notice = branchNotice(content.text, content.mode)
        if (notice !== undefined) this.push({ ...notice, key: `notice-${event.sequence}` })
        break
      }
      case "branch-create": {
        const at = content.at ?? event.sequence
        const message = this.rows.find((row) => row.kind === "user" && row.cut === at)
        const before = message?.kind === "user" ? clipFirstLine(message.text) : undefined
        const title = content.title?.trim() || undefined
        this.lines.set(content.branchId, this.push({
          kind: "line",
          key: `line-${event.sequence}`,
          branchId: content.branchId,
          ...(title === undefined ? {} : { title }),
          purpose: branchPurposeSummary(content.prompt),
          ...(before === undefined ? {} : { before }),
        }))
        break
      }
      case "branch-create-failed": {
        const index = this.lines.get(content.branchId)
        if (index !== undefined) this.update(index, {
          failed: true,
          ...(content.status === "failed" ? { failure: { operation: "branch_create", sequence: event.sequence, at: event.createAt, message: content.error } } : {}),
        })
        break
      }
      case "branch-default":
        break
      case "branch-end": {
        const ancestor = content.ancestor
        this.push({
          kind: "line-ended",
          key: `line-ended-${event.sequence}`,
          issuer: ancestor !== undefined ? "ancestor" : content.source.kind === "tool" ? "itself" : "operation",
          ...(ancestor === undefined ? {} : { ancestor }),
        })
        break
      }
      case "model-start":
        break
      case "thinking": {
        if (this.replacedThought(content.requestId, event.id)) this.discardThinking(content.requestId)
        this.showedOutput.add(content.requestId)
        this.showedThinking.delete(content.requestId)
        if (!this.thoughts.has(content.requestId)) this.thoughtStarts.set(content.requestId, event.createAt)
        const thought = this.openThinking(content.requestId, event.sequence)
        const first = thought.written === "" && event.id !== ""
        if (first) thought.partId = event.id
        const committed = this.requestChars(content.requestId)
        committed.thinking += [...content.delta].length
        if (first) committed.partId = event.id
        commit(thought, content.delta)
        const key = this.replayKeys ? `thinking-${content.requestId}-${event.sequence}` : this.rows[thought.index]!.key
        this.update(thought.index, { key, text: shown(thought, committed.thinking) })
        break
      }
      case "text": {
        this.showedOutput.add(content.requestId)
        this.showedThinking.delete(content.requestId)
        const committed = this.requestChars(content.requestId)
        committed.text += [...content.delta].length
        if (this.emptyThought(content.requestId)) this.discardThinking(content.requestId)
        else this.closeThinking(content.requestId, event.createAt)
        const answer = this.openAnswer(content.requestId, event.sequence)
        commit(answer, content.delta)
        const key = this.replayKeys ? `assistant-${content.requestId}-${event.sequence}` : this.rows[answer.index]!.key
        this.update(answer.index, { key, text: shown(answer, committed.text), at: event.createAt, sourceId: event.id })
        this.lastAnswerKey = key
        break
      }
      case "tool-use":
        this.showedOutput.add(content.requestId)
        this.showedThinking.delete(content.requestId)
        if (this.emptyThought(content.requestId)) this.discardThinking(content.requestId)
        else this.closeThinking(content.requestId, event.createAt)
        this.closeAnswer(content.requestId)
        this.tools.set(content.callId, this.push({ kind: "tool", key: `tool-${content.callId}`, callId: content.callId, name: content.name, input: content.input, pending: true, ...(content.mcp === undefined ? {} : { mcp: content.mcp }) }))
        break
      case "tool-use-start":
        if (this.emptyThought(content.requestId)) {
          this.discardThinking(content.requestId)
          if (this.showedThinking.delete(content.requestId)) this.showedOutput.delete(content.requestId)
        } else {
          this.closeThinking(content.requestId, event.createAt)
        }
        break
      case "tool-call":
        break
      case "tool-completed":
        this.completeTool(content.callId, content.result)
        break
      case "tool-result":
        for (const result of content.results) this.completeTool(result.callId, result.result)
        break
      case "approval-review": {
        if ((content.outcome !== "allow" && content.outcome !== "deny") || content.callId === undefined) break
        const index = this.tools.get(content.callId)
        if (index !== undefined) {
          const row = this.rows[index]
          if (row?.kind === "tool") this.update(index, { reviewOutcome: content.outcome })
        }
        break
      }
      case "model-end": {
        const thought = this.thoughts.get(content.requestId)
        const replaced = thought !== undefined && thought.written === ""
          && ((content.failure?.retried === true && thought.partId !== content.failure.thinkingPartId)
            || content.cancelled === REPLACED_BY_STEER)
        if (replaced) {
          this.discardThinking(content.requestId)
          if (this.showedThinking.delete(content.requestId)) this.showedOutput.delete(content.requestId)
        }
        this.endedRequests.add(content.requestId)
        if (this.endedRequests.size > 512) {
          const oldest = this.endedRequests.values().next().value
          if (oldest !== undefined) this.endedRequests.delete(oldest)
        }
        const incomplete = this.showedOutput.delete(content.requestId)
        this.showedThinking.delete(content.requestId)
        this.closeThinking(content.requestId, event.createAt)
        this.closeAnswer(content.requestId)
        this.discardedThoughts.delete(content.requestId)
        if (content.error !== undefined) {
          const failure = content.failure
          const presentation = content.presentation?.source === "dim_oauth_relay" && content.presentation.action === "view_plan"
            ? content.presentation : undefined
          const text = content.presentation !== undefined && presentation === undefined
            ? presentationLine(content.presentation, content.error)
            : failure !== undefined ? failureLine(failure, incomplete) : content.error
          this.push({
            kind: "error", key: `error-${event.sequence}`, text,
            failure: { operation: "model_generation", sequence: event.sequence, at: event.createAt },
            ...(failure === undefined ? {} : { details: failure }),
            ...(presentation === undefined ? {} : { presentation }),
          })
          this.shownFailure = content.error
        }
        break
      }
      case "turn-start":
        this.push({ kind: "turn-start", key: `turn-start-${event.sequence}`, turnId: content.turnId, at: event.createAt })
        break
      case "turn-end": {
        this.lastTurnEnd = event.sequence
        const settled: string[] = []
        for (const [id, progress] of this.inputs) if (progress.kind === "consumed" && progress.at < event.sequence) {
          this.inputs.set(id, { kind: "settled" })
          settled.push(id)
        }
        for (const id of settled) this.updateUserRows(id)
        for (const requestId of [...this.thoughts.keys()]) this.closeThinking(requestId, event.createAt)
        for (const requestId of [...this.answers.keys()]) this.closeAnswer(requestId)
        const lastAnswer = this.lastAnswerKey === undefined ? -1 : this.lastRow(row => row.key === this.lastAnswerKey)
        if (lastAnswer >= 0) this.update(lastAnswer, { turnEnd: event.sequence })
        this.lastAnswerKey = undefined
        if (content.turnId !== undefined) this.push({ kind: "turn-end", key: `turn-end-${event.sequence}`, turnId: content.turnId,
          at: event.createAt, sequence: event.sequence, completed: content.outcome === "completed" })
        // A request whose end this line applied never writes again, so what
        // ended stays ended; the counts only matter while it may still write.
        this.discardedThoughts.clear()
        this.committed.clear()
        this.endedTurnRequests = this.turnRequests
        this.turnRequests = new Set()
        // The marker belongs to this turn only, whatever the outcome.
        const shown = this.shownFailure
        this.shownFailure = undefined
        if (content.outcome === "failed" || content.outcome === "cancelled") {
          for (const index of this.tools.values()) {
            const row = this.rows[index]
            if (row?.kind === "tool" && row.pending) this.update(index, { pending: false })
          }
          this.tools.clear()
        }
        if (content.outcome === "failed") {
          const error = content.error ?? ""
          if (shown !== error) this.push({ kind: "error", key: `error-${event.sequence}`, text: error })
        }
        if (content.outcome === "cancelled") this.push({ kind: "stopped", key: `stopped-${event.sequence}` })
        break
      }
      case "context-compacted":
        if (content.fallback) this.push({ kind: "compaction", key: `compaction-${event.sequence}`, fallback: true })
        else if (content.missingSections?.length) this.push({ kind: "compaction", key: `compaction-${event.sequence}`, missingSections: content.missingSections })
        break
      case "context-configured":
        this.model = content.model
        break
      case "other":
        break
    }
    return true
  }

  /** Shows a request's output that is not written yet. */
  progress(progress: ModelProgress): void {
    progress = this.thinkingWire.resolve(progress)
    const requestId = progress.requestId
    if (requestId === undefined || this.endedRequests.has(requestId) || this.endedTurnRequests.has(requestId)) return
    this.turnRequests.add(requestId)
    const committed = this.requestChars(requestId)
    const text = [...progress.text].length
    const thinking = [...progress.thinking].length
    // A notice whose text trails what the Timeline holds describes a replaced
    // attempt: none of it is current.
    if (progress.thinking !== "" && progress.textOffset + text < committed.text) return
    // Each half answers to its own watermark, so a thought the Timeline already
    // holds does not hold back the text beside it, nor the text the thought.
    const showThinking = progress.thinking !== "" && (committed.thinking === 0
      || (progress.thinkingOffset + thinking > committed.thinking
        && !(progress.thinkingOffset < committed.thinking
          && progress.thinkingPartId !== undefined && progress.thinkingPartId !== ""
          && committed.partId !== undefined && committed.partId !== ""
          && progress.thinkingPartId !== committed.partId)))
    const showText = progress.text !== "" && progress.textOffset + text > committed.text
    const reclaimed = progress.thinkingPartId !== undefined && this.discardedThoughts.get(requestId)?.has(progress.thinkingPartId) === true
    const thought = this.thoughts.get(requestId)
    if (!reclaimed && thought !== undefined && thought.written === "" && this.replacedAttempt(progress, thought)) {
      this.discardThinking(requestId)
      if (this.showedThinking.delete(requestId)) this.showedOutput.delete(requestId)
    }
    if (showThinking && !reclaimed) {
      if (!this.showedOutput.has(requestId)) {
        this.showedOutput.add(requestId)
        this.showedThinking.add(requestId)
      }
      const thought = this.openThinking(requestId)
      if (progress.thinkingPartId !== undefined) thought.partId = progress.thinkingPartId
      if (progress.thinkingStartedAt !== undefined && !this.thoughtStarts.has(requestId)) this.thoughtStarts.set(requestId, progress.thinkingStartedAt)
      thought.progress = { text: progress.thinking, offset: progress.thinkingOffset }
      this.update(thought.index, { text: shown(thought, committed.thinking) })
    }
    if (showText) {
      this.showedOutput.add(requestId)
      this.showedThinking.delete(requestId)
      const answer = this.openAnswer(requestId)
      answer.progress = { text: progress.text, offset: progress.textOffset }
      this.update(answer.index, { text: shown(answer, committed.text) })
    }
  }

  /** Whether a notice opens a new attempt in place of a thought this one replaced. */
  private replacedAttempt(progress: ModelProgress, thought: Stream): boolean {
    if (progress.thinking === "" && progress.thinkingOffset === 0) return true
    return progress.thinking !== "" && progress.thinkingPartId !== undefined && progress.thinkingPartId !== thought.partId
  }

  /** Whether a thought row is still only what progress showed. */
  private emptyThought(requestId: string): boolean {
    return this.thoughts.get(requestId)?.written === ""
  }

  /** Whether a durable thought belongs to an attempt other than the open row's progress. */
  private replacedThought(requestId: string, eventId: string): boolean {
    const thought = this.thoughts.get(requestId)
    return thought !== undefined
      && thought.written === ""
      && thought.partId !== undefined
      && thought.partId !== ""
      && eventId !== ""
      && thought.partId !== eventId
  }

  /** Drops a thought opened only by an uncommitted attempt's progress. */
  private discardThinking(requestId: string): void {
    const thought = this.thoughts.get(requestId)
    if (thought === undefined) return
    if (thought.partId !== undefined && thought.partId !== "") {
      const parts = this.discardedThoughts.get(requestId) ?? new Set<string>()
      parts.add(thought.partId)
      this.discardedThoughts.set(requestId, parts)
    }
    this.thoughts.delete(requestId)
    this.thoughtStarts.delete(requestId)
    this.removeRow(thought.index)
  }

  private shiftIndices(shift: (value: number) => number): void {
    for (const stream of [...this.answers.values(), ...this.thoughts.values()]) stream.index = shift(stream.index)
    for (const [callId, value] of this.tools) this.tools.set(callId, shift(value))
    for (const [branchId, value] of this.lines) this.lines.set(branchId, shift(value))
  }

  private removeRow(index: number): void {
    this.rows.splice(index, 1)
    const shift = (value: number): number => value > index ? value - 1 : value
    this.shiftIndices(shift)
    for (const slot of this.appliedSlots.values()) slot.index = shift(slot.index)
  }

  private insertRow(index: number, row: TimelineRow, sequence: number): void {
    this.rows.splice(index, 0, row)
    this.shiftIndices(value => value >= index ? value + 1 : value)
    for (const slot of this.appliedSlots.values()) {
      if (slot.index > index || (slot.index === index && slot.sequence > sequence)) slot.index++
    }
  }

  prepend(earlier: Projection, prefix: string): void {
    for (const [id, progress] of earlier.inputs) {
      if (this.inputs.has(id)) continue
      const ended = progress.kind === "consumed" && this.lastTurnEnd !== undefined && this.lastTurnEnd > progress.at
      this.inputs.set(id, ended ? { kind: "settled" } : progress)
    }
    if (earlier.lastTurnEnd !== undefined && (this.lastTurnEnd === undefined || earlier.lastTurnEnd > this.lastTurnEnd)) {
      this.lastTurnEnd = earlier.lastTurnEnd
    }
    const hydrated = new Set(this.rows.flatMap(row => row.kind === "tool" ? [row.callId] : []))
    const rows: TimelineRow[] = []
    const relocated: Array<{ inputId: string; row: TimelineRow }> = []
    const keptBefore: number[] = [0]
    for (const row of earlier.rows) {
      const drop = (row.kind === "tool" && hydrated.has(row.callId))
        || (row.kind === "user" && this.inputs.get(row.inputId)?.kind === "deleted")
      if (!drop) {
        if (row.kind === "user" && this.appliedSlots.has(row.inputId)) {
          relocated.push({ inputId: row.inputId, row: { ...row, key: `${prefix}:${row.key}` } })
        } else {
          rows.push(row)
        }
      }
      keptBefore.push(rows.length)
    }
    const boundary = this.rows.findIndex(row => row.kind === "turn-start" || row.kind === "turn-end")
    const end = this.rows[boundary]
    if (end?.kind === "turn-end" && !this.rows.slice(0, boundary).some(row => row.kind === "assistant")) {
      for (let index = rows.length - 1; index >= 0; index--) {
        const row = rows[index]!
        if (row.kind === "turn-end" || row.kind === "turn-start") break
        if (row.kind === "assistant") {
          if (row.turnEnd === undefined) rows[index] = { ...row, turnEnd: end.sequence }
          break
        }
      }
    }
    const count = rows.length
    this.shiftIndices(value => value + count)
    for (const slot of this.appliedSlots.values()) slot.index += count
    for (const [id, slot] of earlier.appliedSlots) {
      if (this.appliedSlots.has(id) || this.inputs.get(id)?.kind === "deleted") continue
      this.appliedSlots.set(id, { index: keptBefore[slot.index]!, sequence: slot.sequence })
    }
    this.rows = rows.map(row => ({ ...row, key: `${prefix}:${row.key}`, ...((row.kind === "assistant" || row.kind === "thinking") ? { streaming: false } : {}) })).concat(this.rows)
    for (const { inputId, row } of relocated) {
      const slot = this.appliedSlots.get(inputId)
      if (slot === undefined) continue
      this.appliedSlots.delete(inputId)
      this.insertRow(slot.index, row, slot.sequence)
    }
    this.updateUserRows()
  }

  private updateUserRows(inputId?: string): void {
    for (let index = this.rows.length - 1; index >= 0; index--) {
      const row = this.rows[index]!
      if (row.kind !== "user" || (inputId !== undefined && row.inputId !== inputId)) continue
      const progress = this.inputs.get(row.inputId)?.kind
      const settled = progress === "settled"
      const pending = progress === "applied" ? "applied" : progress === "held" && row.pending === "submitted" ? "submitted" : undefined
      if (row.settled !== settled || row.pending !== pending) {
        if (pending === undefined) {
          const { pending: _pending, ...rest } = row
          this.rows[index] = { ...rest, settled }
        } else {
          this.update(index, { settled, pending })
        }
      }
      if (inputId !== undefined) break
    }
  }

  private lastRow(match: (row: TimelineRow) => boolean): number {
    for (let index = this.rows.length - 1; index >= 0; index--) if (match(this.rows[index]!)) return index
    return -1
  }

  private push(row: TimelineRow): number {
    this.rows.push(row)
    return this.rows.length - 1
  }

  private update(index: number, patch: Partial<TimelineRow>): void {
    this.rows[index] = { ...this.rows[index]!, ...patch } as TimelineRow
  }

  private openThinking(requestId: string, sequence?: number): Stream {
    let thought = this.thoughts.get(requestId)
    if (thought === undefined) {
      const key = this.replayKeys && sequence !== undefined ? `thinking-${requestId}-${sequence}` : `thinking-${requestId}-${this.rowSeq++}`
      thought = { index: this.push({ kind: "thinking", key, text: "", streaming: true }), written: "" }
      this.thoughts.set(requestId, thought)
    }
    return thought
  }

  private openAnswer(requestId: string, sequence?: number): Stream {
    let answer = this.answers.get(requestId)
    if (answer === undefined) {
      const key = this.replayKeys && sequence !== undefined ? `assistant-${requestId}-${sequence}` : `assistant-${requestId}-${this.rows.length}`
      answer = { index: this.push({ kind: "assistant", key, text: "", streaming: true }), written: "" }
      this.answers.set(requestId, answer)
    }
    return answer
  }

  /** What a request committed, which both its rows and its progress frames count in. */
  private requestChars(requestId: string): Committed {
    let committed = this.committed.get(requestId)
    if (committed === undefined) {
      committed = { text: 0, thinking: 0 }
      this.committed.set(requestId, committed)
    }
    return committed
  }

  /** A thought settles when the request moves on: progress never written (an interrupted thought) goes, and its duration spans its first event to `closedAt`. */
  private closeThinking(requestId: string, closedAt: number): void {
    const thought = this.thoughts.get(requestId)
    if (thought === undefined) return
    this.thoughts.delete(requestId)
    const start = this.thoughtStarts.get(requestId)
    this.thoughtStarts.delete(requestId)
    this.update(thought.index, { text: thought.written, streaming: false, ...(start === undefined ? {} : { elapsedMs: Math.max(0, closedAt - start) }) })
  }

  private closeAnswer(requestId: string): void {
    const answer = this.answers.get(requestId)
    if (answer === undefined) return
    this.answers.delete(requestId)
    this.update(answer.index, { text: answer.written, streaming: false })
  }

  private completeTool(callId: string, result: ToolResult): void {
    const index = this.tools.get(callId)
    if (index === undefined) return
    this.tools.delete(callId)
    this.update(index, { pending: false, result })
  }
}

type BranchNotice =
  | { kind: "source-message"; from: string; steer: boolean; final: boolean; body: string }
  | { kind: "source-idle"; branch: string; status: string }
  | { kind: "source-ended"; branch: string }
  | { kind: "hook-follow-up"; body: string; lines: number }

function branchNotice(text: string, mode: string | undefined): BranchNotice | undefined {
  if (text.startsWith("<dim-branch-message")) {
    const from = attr(text, "from")
    if (from === undefined) return undefined
    return {
      kind: "source-message",
      from,
      steer: mode === "steer",
      final: attr(text, "final") !== undefined,
      body: oneLine(unescape(elementBody(text, "</dim-branch-message>"))),
    }
  }
  if (text.startsWith("<dim-branch-idle")) {
    const branch = attr(text, "branch")
    if (branch === undefined) return undefined
    return { kind: "source-idle", branch, status: attr(text, "status") ?? "idle" }
  }
  if (text.startsWith("<dim-branch-ended")) {
    const branch = attr(text, "branch")
    return branch === undefined ? undefined : { kind: "source-ended", branch }
  }
  // One follow-up input carries one block: Hooks writes it in `Branch::stop`
  // (hooks/runner.rs), one Queue input per round. Taking the first match is
  // safe while that holds, so a second writer has to keep the shape or change
  // this reader.
  if (opensElement(text, "dim-hooks") && hookKind(text) === "follow-up") {
    const body = unescape(elementBody(text, "</dim-hooks>")).trim()
    return { kind: "hook-follow-up", body, lines: Math.max(1, body.split("\n").length) }
  }
  return undefined
}

/** Whether `text` opens the element `name` itself, and not a longer name that starts with it. */
function opensElement(text: string, name: string): boolean {
  if (!text.startsWith(`<${name}`)) return false
  const after = text.charAt(name.length + 1)
  return after === ">" || /\s/u.test(after)
}

/** The `kind` attribute of a `dim-hooks` block, read from its opening tag alone. */
function hookKind(text: string): string | undefined {
  const open = text.slice(0, text.indexOf(">") + 1)
  return attr(open, "kind")
}

/** The provider's own wording, as the CLI words it: message unless absent, then the action. */
function presentationLine(presentation: ProviderPresentation, error: string): string {
  const message = presentation.serverMessage ?? error
  return presentation.action === undefined ? `model failed: ${message}` : `model failed: ${message}. ${presentation.action}`
}

function firstLine(text: string): string {
  return text.split("\n")[0]?.trim() ?? ""
}

function clipFirstLine(text: string): string {
  const line = firstLine(text)
  const characters = [...line]
  return characters.length <= 40 ? line : `${characters.slice(0, 40).join("")}…`
}

function oneLine(text: string): string {
  return text.split(/\s+/u).filter(Boolean).join(" ")
}

function unescape(text: string): string {
  return text.replaceAll("&lt;", "<").replaceAll("&gt;", ">").replaceAll("&amp;", "&")
}

function attr(text: string, name: string): string | undefined {
  const needle = `${name}="`
  const start = text.indexOf(needle)
  if (start < 0) return undefined
  const from = start + needle.length
  const end = text.indexOf("\"", from)
  return end < 0 ? undefined : text.slice(from, end)
}

function elementBody(text: string, close: string): string {
  const newline = text.indexOf("\n")
  const body = newline < 0 ? "" : text.slice(newline + 1)
  const end = body.indexOf(close)
  return end < 0 ? body : body.slice(0, end)
}

function commit(stream: Stream, delta: string): void {
  stream.written += delta
}

/**
 * Committed text plus the part of the latest progress it has not overtaken.
 * Progress that runs ahead of the committed deltas waits for the next notice.
 */
function shown(stream: Stream, committed: number): string {
  const progress = stream.progress
  if (progress === undefined) return stream.written
  const overlap = committed - progress.offset
  if (overlap < 0) return stream.written
  const tail = [...progress.text]
  if (overlap >= tail.length) {
    stream.progress = undefined
    return stream.written
  }
  return stream.written + tail.slice(overlap).join("")
}
