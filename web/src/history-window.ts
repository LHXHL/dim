import { Projection } from "./projection"
import type { HistoryPage, SessionEvent } from "./rpc/protocol"
import { ProtocolError } from "./rpc/read"

const PAGE_BUDGET = 4

function identities(events: readonly SessionEvent[], visibleInputsOnly = false): Set<string> {
  const rows = new Set<string>()
  for (const event of events) {
    const content = event.content
    switch (content.kind) {
      case "input": if (!visibleInputsOnly || content.text !== undefined) rows.add(`input:${event.id}`); break
      case "text": if (content.delta !== "") rows.add(`reply:${content.requestId}`); break
      case "tool-use": rows.add(`tool:${content.requestId}:${content.callId}`); break
      case "tool-completed": rows.add(`tool:${content.requestId}:${content.callId}`); break
      case "tool-result": for (const result of content.results) rows.add(`tool:${content.requestId}:${result.callId}`); break
    }
  }
  return rows
}

function projectedRows(events: readonly SessionEvent[]) {
  const projection = new Projection()
  for (const event of events) projection.apply(event)
  return projection.rows.filter(row => row.kind !== "turn-start" && row.kind !== "turn-end")
}

/** Raw pages belong only to this load and are released after projection. */
export class HistoryWindow {
  private pages: HistoryPage[] = []
  private probeRemaining: number | undefined
  through: number | undefined
  before: number | undefined

  private initial: boolean

  constructor(before?: number, through?: number, private tail = false, private transcript = false) {
    this.initial = before === undefined
    this.before = before
    this.through = through
  }

  params(sessionId: string, branchId: string): Record<string, unknown> {
    return { sessionId, branchId, limit: this.transcript && this.initial ? (this.pages.length === 0 ? 32 : 64) : 256,
      ...(this.through === undefined ? {} : { through: this.through }),
      ...(this.before === undefined ? (this.tail || this.transcript ? {} : { latestTurn: true }) : { before: this.before }),
      ...(this.tail || this.transcript ? { tail: true } : {}),
      ...(this.transcript ? { transcript: true } : {}) }
  }

  push(page: HistoryPage): boolean {
    if ((this.through !== undefined && page.through !== this.through)
      || (page.nextBefore !== undefined && (page.nextBefore < 1 || page.nextBefore > page.through || (this.before !== undefined && page.nextBefore >= this.before)))
      || page.events.some(event => event.sequence > page.through || (this.before !== undefined && event.sequence >= this.before))) {
      throw new ProtocolError("Invalid history window cursor")
    }
    this.through = page.through
    this.before = this.previous(page)
    if (this.probeRemaining !== undefined) {
      const mayHydrateTool = page.events.some(({ content, parentCallId }) => parentCallId === undefined
        && (content.kind === "tool-completed" || (content.kind === "tool-result" && content.results.length > 0)))
      if (mayHydrateTool || projectedRows(page.events).length > 0) return this.abandonProbe()
      if (page.events.some(({ content }) => content.kind === "turn-start" || content.kind === "turn-end")) this.pages.unshift(page)
      if (this.before === undefined) return page.done || page.nextBefore === 1 || this.abandonProbe()
      return --this.probeRemaining === 0 && this.abandonProbe()
    }
    this.pages.unshift(page)
    if (this.before === undefined || this.pages.length >= PAGE_BUDGET) return true

    const events = this.pages.flatMap(page => page.events)
    const initialTranscript = this.transcript && this.initial
    const count = identities(events, initialTranscript).size
    if (count >= 100) return true
    if (!initialTranscript || count === 0) return false

    const rows = projectedRows(events)
    const first = rows[0]
    if (first?.kind === "user" && !rows.slice(1).some(row => row.kind === "user")
      && events.filter(event => event.sequence > first.sequence && event.content.kind === "turn-end").length <= 1) {
      this.probeRemaining = PAGE_BUDGET - this.pages.length
      return false
    }
    return true
  }

  /** Restores the initial cursor if the optional probe cannot rule out earlier rows. */
  abandonProbe(): boolean {
    if (this.probeRemaining === undefined) return false
    this.probeRemaining = undefined
    this.before = this.previous(this.pages[0])
    return true
  }

  private previous(page?: HistoryPage): number | undefined {
    if (this.transcript && page?.done) return undefined
    return page?.nextBefore !== undefined && page.nextBefore > 1 ? page.nextBefore : undefined
  }

  take(): SessionEvent[] {
    const rows = new Set<string>()
    let keep = 0
    for (const page of [...this.pages].reverse()) {
      const before = rows.size
      for (const id of identities(page.events)) rows.add(id)
      if (before > 0 && rows.size > 300) break
      keep++
    }
    if (keep < this.pages.length) {
      this.pages.splice(0, this.pages.length - keep)
      this.before = this.previous(this.pages[0])
    }
    const events = this.pages.flatMap(page => page.events)
    this.pages = []
    return events
  }
}
