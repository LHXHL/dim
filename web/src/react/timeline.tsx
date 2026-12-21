import { Button, Disclosure, Popover, SearchField } from "@heroui/react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ArrowDown, Bot, Brain, Check, ChevronDown, ChevronRight, ChevronUp, Copy, Eye, GitBranch, GitFork, Globe, Hammer, List, Quote, RefreshCw, Search, SquarePen, Terminal, Wrench, X } from "lucide-react"
import { lazy, Suspense, type ReactNode, type Ref, useCallback, useEffect, useId, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from "react"
import { copyText } from "../clipboard"
import { resolveToolDisplay } from "../features/chat/tool-display"
import type { TranslationKey } from "../i18n/en"
import { lineDisplayName, type LineView } from "../lines"
import type { TimelineRow } from "../projection"
import { failureDetails, retryAnnouncement, retrySeconds, retryStatus } from "../failures"
import type { AccountUsage } from "../rpc/management"
import type { ActiveReview, ImageBlock, ModelRetryProgress, QueuedInput } from "../rpc/protocol"
import type { HistoryReadFailure } from "../stores/chat"
import type { CitationOrigin, CitationTarget } from "./citation"
import { captureCitation, CitationSelection, citationRange } from "./citation-selection"
import { Markdown, MarkdownPreview } from "./chat-markdown"
import type { TaskReference } from "./delegations"
import type { ErrorReportTarget } from "./error-report"
import { ImagePreview } from "./image-preview"
import { translate } from "./i18n"
import { PlanFailure, usePlanRecoveryUsage } from "./plan-recovery"
import { readLocale, useStoreValue } from "./stores"

const ToolDiff = lazy(() => import("./tool-diff"))

type ToolRow = Extract<TimelineRow, { kind: "tool" }>
type ReasoningRow = Extract<TimelineRow, { kind: "thinking" }>
type TurnBoundary = Extract<TimelineRow, { kind: "turn-start" | "turn-end" }>
type TranscriptItem = Exclude<TimelineRow, ToolRow | ReasoningRow | TurnBoundary>
export type UserMessage = Extract<TimelineRow, { kind: "user" }>
type WorkStep = ToolRow | ReasoningRow
type Worked = { kind: "worked"; key: string; at?: number; elapsed?: number }
type TimelineItem = TranscriptItem | Worked | { kind: "execution"; key: string; steps: WorkStep[] }
type MessageActions = {
  taskReference?: TaskReference
  openLine?: (branchId: string) => void
  quote?: (text: string, origin?: CitationOrigin) => void
  branch?: (cut: number, text: string) => void
  fork?: (cut: number) => void
  forkTurn?: (cut: number) => void
  report?: (target: ErrorReportTarget) => void
}

/** Fractional zoom and device pixel ratios leave the scroll position up to two pixels short of the end. */
const endTolerance = 2

function atEnd(element: HTMLElement | null): boolean {
  return element !== null && element.scrollHeight - element.clientHeight - element.scrollTop <= endTolerance
}

function groupExecution(rows: readonly TimelineRow[], queued: readonly QueuedInput[], previousKeys: ReadonlyMap<string, string>) {
  const held = new Set(queued.map(({ id }) => id))
  const items: TimelineItem[] = []
  const folds = new Map<TimelineItem, string>()
  const replyImages = new Map<string, ImageBlock[]>()
  let start: Extract<TurnBoundary, { kind: "turn-start" }> | undefined
  let first = 0
  let joinExecution = false
  for (const row of rows) {
    if (row.kind === "turn-start") {
      start = row
      first = items.length
      joinExecution = false
      continue
    }
    if (row.kind === "turn-end") {
      if (row.completed && start?.turnId === row.turnId && row.at >= start.at) {
        const turn = items.splice(first)
        const answer = turn.find(item => item.kind === "assistant" && item.turnEnd === row.sequence)
        if (answer) {
          const images = turn.flatMap(item => item.kind === "execution"
            ? item.steps.flatMap(step => step.kind === "tool" && step.name !== "read" ? step.result?.images ?? [] : []) : [])
          if (images.length) replyImages.set(answer.key, images)
        }
        let fold: Worked | undefined
        let hadWork = false
        for (const item of turn) {
          const foldable = (item.kind === "assistant" && item.turnEnd === undefined) ||
            (item.kind === "execution" && item.steps.every(step => step.kind !== "tool" || (!step.pending && step.name !== "ask_user")))
          if (foldable) {
            if (!fold) {
              fold = hadWork
                ? { kind: "worked", key: `worked:${row.key}:${item.key}` }
                : { kind: "worked", key: `worked:${row.key}`, at: start.at, elapsed: row.at - start.at }
              hadWork = true
              items.push(fold)
            }
            folds.set(item, fold.key)
          } else fold = undefined
          items.push(item)
        }
      }
      start = undefined
      joinExecution = false
      continue
    }
    if (row.kind === "user" && (row.pending === "submitted" || held.has(row.inputId))) continue
    if (row.kind !== "tool" && row.kind !== "thinking") {
      items.push(row)
      joinExecution = false
      continue
    }
    const previous = items.at(-1)
    if (joinExecution && previous?.kind === "execution") previous.steps.push(row)
    else items.push({ kind: "execution", key: `execution:${row.key}`, steps: [row] })
    joinExecution = true
  }
  for (const item of items) {
    if (item.kind !== "execution") continue
    const key = item.steps.find(step => previousKeys.has(step.key))?.key
    if (key !== undefined) item.key = previousKeys.get(key)!
  }
  return { allItems: items, replyImages, folds: new Map(Array.from(folds, ([item, key]) => [item.key, key])) }
}

type TimelineProps = {
  ref?: Ref<TimelineHandle>
  sessionId: string
  lines?: readonly LineView[]
  rows: readonly TimelineRow[]
  queued: readonly QueuedInput[]
  active: boolean
  working?: boolean
  earlier: boolean
  loadingEarlier: boolean
  historyError?: HistoryReadFailure
  connected: boolean
  readOnly?: boolean
  loadEarlier: () => Promise<unknown>
  actions?: MessageActions
  /** The model retry this line is waiting for, when one is due. */
  retry?: ModelRetryProgress
  activeReviews?: readonly ActiveReview[]
  children: ReactNode
}

export type TimelineHandle = { revealCitation: (target: CitationTarget) => boolean }

export function Timeline({ ref, sessionId, lines, rows, queued, active, working, earlier, loadingEarlier, historyError, connected, readOnly = false, loadEarlier, actions, retry, activeReviews, children }: TimelineProps) {
  const planUsage = usePlanRecoveryUsage(rows, active && connected && !readOnly)
  const linesById = useMemo(() => new Map((lines ?? []).map((line) => [line.id, line] as const)), [lines])
  const viewport = useRef<HTMLDivElement>(null)
  const transcript = useRef<HTMLOListElement>(null)
  const historyBar = useRef<HTMLDivElement>(null)
  const [historyHeight, setHistoryHeight] = useState(0)
  const [following, setFollowing] = useState(true)
  const [newOutput, setNewOutput] = useState(false)
  const [historyVisible, setHistoryVisible] = useState(false)
  const [outlineOpen, setOutlineOpen] = useState(false)
  const [findOpen, setFindOpen] = useState(false)
  const [query, setQuery] = useState("")
  const [selectedMatch, setSelectedMatch] = useState<string>()
  const findInput = useRef<HTMLInputElement>(null)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set())
  const [citation, setCitation] = useState<CitationTarget>()
  const citationJump = useRef<CitationTarget>(undefined)
  const previousWorkKeys = useRef(new Map<string, string>())
  const { allItems, folds, replyImages } = useMemo(() => groupExecution(rows, queued, previousWorkKeys.current), [rows, queued])
  useLayoutEffect(() => {
    previousWorkKeys.current = new Map(allItems.flatMap((item) => item.kind === "execution" ? item.steps.map((step) => [step.key, item.key] as const) : []))
  }, [allItems])
  const items = useMemo(() => allItems.filter(item => {
    const fold = folds.get(item.key)
    return fold === undefined || expanded.has(fold)
  }), [allItems, folds, expanded])
  const itemIndices = useMemo(() => new Map(items.map((item, index) => [item.key, index])), [items])
  const markers = useMemo(() => items.flatMap((row, index) => row.kind === "user" ? [{ row, index }] : []), [items])
  const matches = useMemo(() => {
    const term = findOpen ? query.trim().toLowerCase() : ""
    if (!term) return []
    return allItems.filter((row): row is UserMessage | Extract<TimelineRow, { kind: "assistant" }> =>
      (row.kind === "user" || row.kind === "assistant") && row.text.toLowerCase().includes(term))
  }, [findOpen, query, allItems])
  const matchIndex = Math.max(0, matches.findIndex(({ key }) => key === selectedMatch))
  const match = matches[matchIndex]
  const matchDisclosure = match?.kind === "user" ? match.key : match && folds.get(match.key)
  const showHistoryBar = earlier || historyError !== undefined
  const jumping = useRef(false)
  const readInFlight = useRef(false)
  const pagedAutomatically = useRef(false)
  let lastContent: TimelineRow | undefined
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!
    if (row.kind === "turn-start" || row.kind === "turn-end") continue
    lastContent = row
    break
  }
  const lastRow = useRef(lastContent)
  const readingOffset = useRef(0)
  const loadHistory = useRef(loadEarlier)
  loadHistory.current = loadEarlier

  const resumeFollowing = useCallback(() => {
    jumping.current = false
    setFollowing(true)
    setNewOutput(false)
  }, [])

  useEffect(() => {
    const element = viewport.current
    const content = transcript.current
    if (!active || findOpen || !element || !content || typeof ResizeObserver === "undefined") return
    const observer = new ResizeObserver(() => {
      if (atEnd(element)) resumeFollowing()
    })
    observer.observe(element)
    observer.observe(content)
    return () => observer.disconnect()
  }, [active, findOpen, resumeFollowing])

  useLayoutEffect(() => {
    const element = historyBar.current
    if (element === null) {
      setHistoryHeight(0)
      return
    }
    const measure = () => setHistoryHeight(element.offsetHeight)
    const observer = new ResizeObserver(measure)
    measure()
    observer.observe(element)
    return () => observer.disconnect()
  }, [showHistoryBar])
  useEffect(() => {
    const root = viewport.current
    const sentinel = historyBar.current
    if (!active || !root || !sentinel) {
      setHistoryVisible(false)
      return
    }
    const observer = new IntersectionObserver(([entry]) => setHistoryVisible(entry?.isIntersecting === true), { root })
    observer.observe(sentinel)
    return () => observer.disconnect()
  }, [active, showHistoryBar])

  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => viewport.current,
    getItemKey: (index) => items[index]!.key,
    estimateSize: () => 76,
    anchorTo: "end",
    followOnAppend: following && !findOpen,
    scrollEndThreshold: following && !findOpen ? 96 : -1,
    scrollMargin: historyHeight,
    paddingStart: 12,
    paddingEnd: items.length > 0 ? 44 : 12,
    overscan: 5,
  })
  const visibleItems = virtualizer.getVirtualItems()
  const sources = useMemo(() => {
    const result = new Map<string, string>()
    for (const row of allItems) {
      if (row.kind === "user") result.set(row.inputId, row.key)
      if (row.kind === "assistant" && row.sourceId) result.set(row.sourceId, row.key)
    }
    return result
  }, [allItems])
  const revealCitation = useCallback((target: CitationTarget) => {
    const key = sources.get(target.id)
    if (!active || key === undefined) return false
    const disclosure = folds.get(key) ?? key
    setExpanded((previous) => previous.has(disclosure) ? previous : new Set([...previous, disclosure]))
    setFindOpen(false)
    setFollowing(false)
    jumping.current = false
    citationJump.current = { ...target }
    setCitation(citationJump.current)
    return true
  }, [active, folds, sources])
  useImperativeHandle(ref, () => ({ revealCitation }), [revealCitation])

  const citationKey = citation && sources.get(citation.id)
  const citationIndex = citationKey === undefined ? undefined : itemIndices.get(citationKey)
  useLayoutEffect(() => {
    if (!active || citationIndex === undefined || !citation || citationJump.current !== citation) return
    citationJump.current = undefined
    virtualizer.scrollToIndex(citationIndex, { align: "center" })
  }, [active, citation, citationIndex, virtualizer])
  const citationMounted = visibleItems.some((entry) => entry.index === citationIndex)
  useLayoutEffect(() => {
    const element = viewport.current
    if (!active || !element || !citation || citation.sourceOffset === undefined || !citationMounted ||
      typeof Highlight === "undefined" || !CSS.highlights) return
    const row = element.querySelector<HTMLElement>(`[data-index="${citationIndex}"]`)
    if (!row) return
    let highlight: Highlight | undefined
    let frame = 0
    const show = () => {
      const range = citationRange(row, citation)
      if (!range) return
      highlight = new Highlight(range)
      CSS.highlights.set("rw-citation", highlight)
      row.dataset.citationExact = "true"
      frame = requestAnimationFrame(() => {
        const scrollable = range.startContainer.parentElement?.closest<HTMLElement>(".rw-code-source, .rw-markdown-table")
        const rect = range.getClientRects()[0]
        if (!rect) return
        if (scrollable && scrollable.clientWidth < scrollable.scrollWidth) {
          const bounds = scrollable.getBoundingClientRect()
          if (rect.left < bounds.left || rect.right > bounds.right) scrollable.scrollLeft += rect.left - bounds.left
        }
        virtualizer.scrollToOffset(element.scrollTop + rect.top - element.getBoundingClientRect().top - element.clientHeight / 2)
      })
    }
    show()
    const observer = !highlight ? new MutationObserver(() => {
      show()
      if (highlight) observer?.disconnect()
    }) : undefined
    observer?.observe(row, { childList: true, subtree: true })
    return () => {
      observer?.disconnect()
      cancelAnimationFrame(frame)
      if (highlight && CSS.highlights.get("rw-citation") === highlight) CSS.highlights.delete("rw-citation")
      delete row.dataset.citationExact
    }
  }, [active, citation, citationIndex, citationMounted, virtualizer])
  useEffect(() => {
    if (!active || !citation) return
    const clear = () => setCitation(undefined)
    const escape = (event: KeyboardEvent) => { if (event.key === "Escape" && !event.defaultPrevented && !event.isComposing) clear() }
    document.addEventListener("pointerdown", clear)
    document.addEventListener("keydown", escape)
    return () => {
      document.removeEventListener("pointerdown", clear)
      document.removeEventListener("keydown", escape)
    }
  }, [active, citation])
  const scrollTop = virtualizer.scrollOffset ?? 0
  const scrollBottom = scrollTop + (virtualizer.scrollRect?.height ?? 0)
  const firstVisible = visibleItems.find((item) => item.end > scrollTop)?.index ?? 0
  const lastVisible = visibleItems.find((item) => item.end >= scrollBottom)?.index ?? items.length - 1
  const matchRow = match && itemIndices.get(match.key)
  const matchKey = match?.key
  useLayoutEffect(() => {
    if (!active || matchKey === undefined) return
    if (matchDisclosure !== undefined) setExpanded((previous) => previous.has(matchDisclosure) ? previous : new Set([...previous, matchDisclosure]))
    setFollowing(false)
    jumping.current = false
  }, [active, matchDisclosure, matchKey, query])
  useLayoutEffect(() => {
    if (!active || matchRow === undefined) return
    virtualizer.scrollToIndex(matchRow, { align: "center" })
  }, [active, matchRow, matchKey, query, virtualizer])

  useEffect(() => {
    if (!active) return
    function shortcut(event: KeyboardEvent) {
      if (event.defaultPrevented || event.altKey || event.shiftKey || event.key.toLowerCase() !== "f" || !(event.metaKey || event.ctrlKey)) return
      if (event.target instanceof Element && event.target.closest('dialog, [role="dialog"]')) return
      event.preventDefault()
      setFindOpen(true)
      findInput.current?.focus({ preventScroll: true })
      findInput.current?.select()
    }
    window.addEventListener("keydown", shortcut)
    return () => window.removeEventListener("keydown", shortcut)
  }, [active])
  useLayoutEffect(() => {
    if (!active || !findOpen) return
    findInput.current?.focus({ preventScroll: true })
    findInput.current?.select()
  }, [active, findOpen])
  const followsEnd = useRef(following)
  followsEnd.current = following && !findOpen
  const hasRows = items.length !== 0
  useLayoutEffect(() => {
    if (!active || !hasRows || !viewport.current) return
    const element = viewport.current
    if (followsEnd.current) {
      jumping.current = !virtualizer.isAtEnd(endTolerance)
      virtualizer.scrollToEnd()
    } else element.scrollTop = readingOffset.current
  }, [active, hasRows, virtualizer])

  useLayoutEffect(() => {
    const previous = lastRow.current
    const last = lastContent
    lastRow.current = last
    if (!following && last && (last.key !== previous?.key ||
      (last.kind === "assistant" || last.kind === "thinking") && previous?.kind === last.kind && last.text !== previous.text)) setNewOutput(true)
  }, [lastContent, following])

  useEffect(() => {
    if (active && connected && historyVisible && !following && earlier && !loadingEarlier && !historyError && !pagedAutomatically.current) void readHistory()
  }, [active, connected, historyVisible, following, earlier, loadingEarlier, historyError])

  async function readHistory() {
    if (!connected || loadingEarlier || readInFlight.current) return
    setFollowing(false)
    jumping.current = false
    readInFlight.current = true
    pagedAutomatically.current = true
    try {
      await loadHistory.current()
    } finally {
      readInFlight.current = false
    }
  }

  function takeControl() {
    jumping.current = false
    pagedAutomatically.current = false
  }

  function jumpToEnd() {
    setFindOpen(false)
    setNewOutput(false)
    setFollowing(true)
    jumping.current = !virtualizer.isAtEnd(1)
    virtualizer.scrollToEnd({ behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" })
  }

  function closeFind() {
    setFindOpen(false)
    setFollowing(atEnd(viewport.current))
    viewport.current?.focus({ preventScroll: true })
  }

  function stepMatch(step: number) {
    if (matches.length) setSelectedMatch(matches[(matchIndex + step + matches.length) % matches.length]?.key)
  }

  function jumpToTurn(index: number) {
    setOutlineOpen(false)
    jumping.current = false
    virtualizer.scrollToIndex(index, { align: "start" })
    setFollowing(atEnd(viewport.current))
  }

  function toggle(key: string, open: boolean) {
    if (expanded.has(key) === open) return
    if (!atEnd(viewport.current)) {
      setFollowing(false)
      jumping.current = false
    }
    setExpanded((previous) => {
      if (previous.has(key) === open) return previous
      const next = new Set(previous)
      if (open) next.add(key)
      else next.delete(key)
      return next
    })
  }

  return (
    <>
      {findOpen && <div className="rw-find" role="search" aria-label={translate("chat.findMessages")} onKeyDownCapture={(event) => {
        if (event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); event.stopPropagation(); closeFind() }
        if (event.target === findInput.current && event.key === "Enter" && !event.nativeEvent.isComposing) {
          event.preventDefault(); stepMatch(event.shiftKey ? -1 : 1)
        }
      }}>
        <SearchField className="min-w-0 flex-1" value={query} aria-label={translate("chat.findMessages")} maxLength={200}
          autoComplete="off" onChange={(value) => { setQuery(value); setSelectedMatch(undefined) }}>
          <SearchField.Group>
            <SearchField.Input ref={findInput} placeholder={translate("chat.findMessages")} />
            <SearchField.ClearButton />
          </SearchField.Group>
        </SearchField>
        <span role="status">{query.trim() ? matches.length ? `${matchIndex + 1} / ${matches.length}` : translate("chat.noMatches") : ""}</span>
        <Button size="sm" variant="ghost" isIconOnly isDisabled={!matches.length} aria-label={translate("chat.previousMatch")} onPress={() => stepMatch(-1)}><ChevronUp size={15} /></Button>
        <Button size="sm" variant="ghost" isIconOnly isDisabled={!matches.length} aria-label={translate("chat.nextMatch")} onPress={() => stepMatch(1)}><ChevronDown size={15} /></Button>
        <Button size="sm" variant="ghost" isIconOnly aria-label={translate("chat.closeFind")} onPress={closeFind}><X size={15} /></Button>
      </div>}
      <div className="rw-viewport" ref={viewport} tabIndex={0} aria-label="Conversation"
        data-live-work={active && connected && !readOnly && working && !retry || undefined}
        onScroll={(event) => {
          if (!active) return
          const element = event.currentTarget
          readingOffset.current = element.scrollTop
          const remaining = element.scrollHeight - element.clientHeight - element.scrollTop
          if (remaining <= endTolerance) resumeFollowing()
          else if (remaining > 96 && !jumping.current) {
            setFollowing(false)
          }
        }}
        onWheel={() => takeControl()}
        onPointerDown={() => takeControl()}
        onTouchStart={() => takeControl()}
        onKeyDown={(event) => {
          if (event.target === event.currentTarget && ["PageUp", "ArrowUp", "Home", "PageDown", "ArrowDown", "End"].includes(event.key)) takeControl()
        }}>
        {showHistoryBar && (
          <div className="rw-history" ref={historyBar}>
            {historyError && <p role="alert">{historyError.message}</p>}
            <Button size="sm" variant="tertiary" isPending={loadingEarlier} isDisabled={!connected} onPress={() => void readHistory()}>
              {historyError ? "Retry loading history" : "Load earlier messages"}
            </Button>
            {historyError && actions?.report && <Button size="sm" variant="tertiary"
              onPress={() => actions.report?.({ failure: historyError, description: historyError.message })}>{translate("report.create")}</Button>}
          </div>
        )}
        <ol className="rw-timeline" ref={transcript} style={{
          minHeight: virtualizer.getTotalSize(),
          paddingBlockStart: Math.max(0, (visibleItems[0]?.start ?? historyHeight) - historyHeight),
        }}>
          {visibleItems.map((entry) => {
            const item = items[entry.index]!
            return (
              <li className="rw-timeline-row" key={entry.key} data-index={entry.index} data-find-match={item.key === matchKey || undefined}
                data-citation-source={entry.index === citationIndex || undefined} ref={virtualizer.measureElement}>
                {item.kind === "worked"
                  ? <WorkedDisclosure item={item} open={expanded.has(item.key)} toggle={() => {
                    setFollowing(false)
                    jumping.current = false
                    toggle(item.key, !expanded.has(item.key))
                  }} />
                  : item.kind === "execution"
                  ? <Execution item={item} sessionId={sessionId} expanded={expanded} toggle={toggle} activeReviews={activeReviews} />
                  : <TranscriptRow row={item} sessionId={sessionId} linesById={linesById} actions={actions}
                    replyImages={replyImages.get(item.key)} planUsage={planUsage} readOnly={readOnly}
                    expanded={expanded.has(item.key)} toggle={(open) => toggle(item.key, open)} />}
              </li>
            )
          })}
        </ol>
      </div>
      {active && actions?.quote && <CitationSelection viewportRef={viewport} quote={actions.quote} />}
      {markers.length >= 2 && <TurnMinimap markers={markers} items={items} firstVisible={firstVisible}
        lastVisible={lastVisible} following={following} jump={jumpToTurn} viewport={viewport} />}
      <div className="rw-dock">
        {(!following || markers.length > 0) && <nav className="rw-timeline-controls" data-minimap={markers.length >= 2 || undefined} aria-label="Conversation navigation">
          {markers.length > 0 && <Popover isOpen={outlineOpen} onOpenChange={setOutlineOpen}>
            <Button className="rw-dock-chip rw-outline-trigger" size="sm" variant="tertiary" aria-label="Conversation outline">
              <List size={14} aria-hidden="true" /><span>Outline</span>
            </Button>
            <Popover.Content placement="top end" className="rw-outline">
              <Popover.Dialog aria-label="Conversation outline">
                <ol>
                  {markers.map(({ row, index }) => <li key={row.key}>
                    <Button size="sm" variant="ghost" onPress={() => jumpToTurn(index)}>{row.text.trim() || "Attachment"}</Button>
                  </li>)}
                </ol>
              </Popover.Dialog>
            </Popover.Content>
          </Popover>}
          {!following && <Button className="rw-dock-chip rw-latest-pill" size="sm" variant="secondary" onPress={jumpToEnd}>
            <ArrowDown size={14} aria-hidden="true" /><span>{newOutput ? "New messages · Return to latest" : "Return to latest"}</span>
          </Button>}
        </nav>}
        {retry && <RetryBar retry={retry} />}
        {children}
      </div>
    </>
  )
}

function WorkedDisclosure({ item, open, toggle }: { item: Worked; open: boolean; toggle: () => void }) {
  const seconds = Math.floor((item.elapsed ?? 0) / 1000)
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor(seconds / 60) % 60
  const duration = [hours ? `${hours}h` : "", minutes ? `${minutes}m` : "", `${seconds % 60}s`].filter(Boolean).join(" ")
  return <div className="rw-worked">
    <Button variant="ghost" className="h-auto p-0 [font:inherit] text-inherit" aria-expanded={open} onPress={toggle}>
      {item.elapsed === undefined ? translate("chat.workContinued") : translate("chat.workedFor", { duration })}
      <ChevronRight className="rw-disclosure-chevron" size={13} aria-hidden="true" />
    </Button>
    {item.at !== undefined && <MessageTime at={item.at} />}
  </div>
}

function TurnMinimap({ markers, items, firstVisible, lastVisible, following, jump, viewport }: {
  markers: readonly { row: UserMessage; index: number }[]
  items: readonly TimelineItem[]
  firstVisible: number
  lastVisible: number
  following: boolean
  jump: (index: number) => void
  viewport: React.RefObject<HTMLDivElement | null>
}) {
  const [previewKey, setPreviewKey] = useState<string>()
  const [height, setHeight] = useState(0)
  const observeRail = useCallback((node: HTMLButtonElement | null) => {
    if (!node) return
    const observer = new ResizeObserver(([entry]) => setHeight(Math.round(entry?.contentRect.height ?? 0)))
    observer.observe(node)
    return () => observer.disconnect()
  }, [])
  const next = markers.findIndex(({ index }) => index > firstVisible)
  const currentTurn = following || next === -1 ? markers.length - 1 : Math.max(0, next - 1)
  const preview = markers.findIndex(({ row }) => row.key === previewKey)
  const target = markers[preview]
  let response: string | undefined
  if (target) {
    for (let index = (markers[preview + 1]?.index ?? items.length) - 1; index > target.index; index--) {
      const item = items[index]!
      if (item.kind === "assistant" && item.text.trim()) { response = item.text; break }
    }
  }
  const markCount = Math.min(markers.length, Math.max(1, Math.floor(height / 5)))
  const marks = Array.from({ length: markCount }, (_, index) => {
    const from = Math.ceil(index * markers.length / markCount)
    const to = Math.ceil((index + 1) * markers.length / markCount)
    return { from, to }
  })
  const label = target?.row.text.trim() || translate("chat.you")
  function select(index: number) { setPreviewKey(markers[index]?.row.key) }
  function jumpTo(index: number) { const marker = markers[index]; if (marker) jump(marker.index) }
  function pointerTurn(rail: Element, offset: number) {
    return Math.max(0, Math.min(markers.length - 1, Math.floor(offset / rail.getBoundingClientRect().height * markers.length)))
  }

  const nav = useRef<HTMLElement>(null)
  useEffect(() => {
    const node = nav.current
    if (!node) return
    function wheel(event: WheelEvent) {
      if (event.ctrlKey || event.deltaY === 0 || !viewport.current) return
      event.preventDefault()
      const pixels = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.current.clientHeight : 1
      viewport.current.scrollTop += event.deltaY * pixels
    }
    node.addEventListener("wheel", wheel, { passive: false })
    return () => node.removeEventListener("wheel", wheel)
  }, [viewport])

  return <nav className="rw-minimap" aria-label={translate("chat.turnNavigation")} ref={nav}
    onPointerMove={(event) => {
      const rail = event.target
      if (!event.buttons && rail instanceof Element && rail.matches(".rw-minimap-rail")) select(pointerTurn(rail, event.nativeEvent.offsetY))
    }}>
    <Button size="sm" variant="ghost" isIconOnly aria-label={translate("chat.previousTurn")} isDisabled={currentTurn === 0}
      onPress={() => jumpTo(currentTurn - 1)}><ChevronUp size={15} /></Button>
    <Button variant="ghost" className="rw-minimap-rail p-0 whitespace-normal" aria-label={target ? label.slice(0, 160) : translate("chat.turnNavigation")}
      style={{ blockSize: Math.min(markers.length * 9, 310) }} ref={observeRail}
      onFocus={() => select(currentTurn)} onBlur={() => select(-1)} onHoverEnd={() => select(-1)}
      onPress={(event) => jumpTo(event.pointerType === "keyboard" || event.pointerType === "virtual"
        ? preview < 0 ? currentTurn : preview : pointerTurn(event.target, event.y))}
      onKeyDown={(event) => {
        const index = preview < 0 ? currentTurn : preview
        if (event.key === "ArrowUp") select(Math.max(0, index - 1))
        else if (event.key === "ArrowDown") select(Math.min(markers.length - 1, index + 1))
        else if (event.key === "Home") select(0)
        else if (event.key === "End") select(markers.length - 1)
        else if (event.key === "Escape" && target) select(-1)
        else return event.continuePropagation()
        event.preventDefault()
      }}>
      {marks.map(({ from, to }, index) => <span key={index} className="rw-minimap-tick" aria-hidden="true"
        data-current={from <= currentTurn && currentTurn < to || markers[from]!.index <= lastVisible && markers[to - 1]!.index >= firstVisible || undefined}
        data-preview={from <= preview && preview < to || undefined} style={{ insetBlockStart: `${(index + .5) / markCount * 100}%` }} />)}
      {target && <span className="rw-minimap-preview" aria-hidden="true" style={{ insetBlockStart: `${(preview + .5) / markers.length * 100}%` }}>
        <Suspense fallback={<strong>{label}</strong>}>
          <strong><MarkdownPreview text={label} user /></strong>
          {response && <span><MarkdownPreview text={response} /></span>}
        </Suspense>
      </span>}
    </Button>
    <Button size="sm" variant="ghost" isIconOnly aria-label={translate("chat.nextTurn")} isDisabled={currentTurn >= markers.length - 1}
      onPress={() => jumpTo(currentTurn + 1)}><ChevronDown size={15} /></Button>
  </nav>
}

function Reasoning({ row, open, onToggle }: {
  row: ReasoningRow
  open: boolean
  onToggle: (open: boolean) => void
}) {
  const excerpt = row.text.trim().split(/\n/, 1)[0]?.replace(/^#+\s+|\*\*|__/g, "").trim()
  const seconds = row.elapsedMs === undefined ? undefined : Math.floor(row.elapsedMs / 1000)
  const time = seconds === undefined ? null : seconds === 0 ? "<1 second" : `${seconds} ${seconds === 1 ? "second" : "seconds"}`
  return <Disclosure className="rw-reasoning" isExpanded={open} onExpandedChange={onToggle}>
    <Disclosure.Trigger>
      <Brain size={16} aria-hidden="true" />
      <span className="rw-activity-label" data-shimmer={row.streaming || undefined} title={excerpt}>{excerpt || "Reasoning"}</span>
      {(row.streaming || time) && <small>· {row.streaming ? "Thinking" : time}</small>}
      <ChevronRight className="rw-disclosure-chevron" size={14} aria-hidden="true" />
    </Disclosure.Trigger>
    <Disclosure.Content>{open && <div className="rw-reasoning-body"><Markdown text={row.text} streaming={row.streaming} /></div>}</Disclosure.Content>
  </Disclosure>
}

const activityCounts = {
  search: (count: number) => `ran ${count} ${count === 1 ? "search" : "searches"}`,
  command: (count: number) => `ran ${count} ${count === 1 ? "command" : "commands"}`,
  read: (count: number) => `read ${count} ${count === 1 ? "file" : "files"}`,
  file: (count: number) => `made ${count} ${count === 1 ? "file change" : "file changes"}`,
  generic: (count: number) => `called ${count} ${count === 1 ? "tool" : "tools"}`,
}

const activityVerbs: Partial<Record<TranslationKey, string>> = {
  "tool.run": "Run",
  "tool.runBackground": "Run in background",
  "tool.read": "Read",
  "tool.edit": "Edit",
  "tool.write": "Write",
  "tool.listFiles": "List",
  "tool.glob": "Find",
  "tool.grep": "Grep",
  "tool.webSearch": "Search web",
  "tool.webFetch": "Fetch",
}

const toolIcons = { command: Terminal, search: Search, file: SquarePen, web: Globe, generic: Wrench }

function describeTool(step: ToolRow) {
  const { renderer, labelKey } = resolveToolDisplay(step.name, step.input)
  const read = labelKey === "tool.read"
  const category = read ? "read" : renderer === "web" ? labelKey === "tool.webSearch" ? "search" : "generic" : renderer
  const command = renderer === "command" && typeof step.input.command === "string" ? step.input.command : undefined
  const delegation = step.name === "agent" && step.input.action === "request"
  const { path, pattern, profile, title: inputTitle } = step.input
  const title = (renderer === "command" || renderer === "generic") && typeof inputTitle === "string"
    ? inputTitle.split(/\r?\n/).map((line) => line.trim()).find(Boolean) : undefined
  const agentName = delegation && profile && typeof profile === "object" && "name" in profile && typeof profile.name === "string"
    ? profile.name.trim() : ""
  const field = title || (renderer === "command" ? command
    : renderer === "search" ? labelKey === "tool.listFiles" ? path : [pattern, path].filter((part) => typeof part === "string" && part !== "").join(" · ")
      : renderer === "file" ? step.input.path
        : renderer === "web" ? step.input.query || step.input.url : undefined)
  const target = typeof field === "string" ? field : ""
  const offset = typeof step.input.offset === "number" && step.input.offset > 0 ? step.input.offset : undefined
  const limit = typeof step.input.limit === "number" && step.input.limit > 0 ? step.input.limit : undefined
  const start = offset ?? 1
  const range = read && target
    ? limit !== undefined ? limit === 1 ? `L${start}` : `L${start}–${start + limit - 1}`
      : offset !== undefined ? `L${offset}+` : null
    : null
  const verb = agentName || (labelKey === "tool.run" && !step.pending ? "Ran" : activityVerbs[labelKey] ?? step.name)
  return { category, icon: delegation ? Bot : read ? Eye : toolIcons[renderer], verb, target, range, command, title, delegation }
}

function CommandText({ label, copyLabel, text, preview, children }: {
  label: TranslationKey; copyLabel: TranslationKey; text: string; preview?: string; children?: ReactNode
}) {
  const [copyState, setCopyState] = useState<"copied" | "failed">()
  useEffect(() => {
    if (copyState === undefined) return
    const timer = setTimeout(() => setCopyState(undefined), 2000)
    return () => clearTimeout(timer)
  }, [copyState])
  return <div className="rw-command-section">
    <div className="rw-command-bar">
      <span>{translate(label)}</span>
      <Button size="sm" variant="ghost" onPress={() => {
        void copyText(text).then(() => setCopyState("copied"), () => setCopyState("failed"))
      }}>
        {copyState === "copied" ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
        <span aria-live="polite">{translate(copyState === "copied" ? "tool.copied" : copyLabel)}</span>
      </Button>
    </div>
    <pre tabIndex={0}>{preview ?? text}</pre>
    {children}
    {copyState === "failed" && <p className="rw-error" role="status">{translate("chat.copyFailed")}</p>}
  </div>
}

function CommandDetails({ step, command }: { step: ToolRow; command: string }) {
  const [full, setFull] = useState(false)
  const output = step.result?.text
  const lines = (output ?? "").replace(/\r?\n$/, "").split(/\r?\n/)
  const long = lines.length > 4
  return <div className="rw-command-detail">
    <CommandText label="tool.command" copyLabel="tool.copyCommand" text={command} />
    {output && <CommandText label="tool.output" copyLabel="tool.copyOutput" text={output}
      preview={!full && long ? `⋯\n${lines.slice(-4).join("\n")}` : undefined}>
      {long && <Button size="sm" variant="ghost" aria-expanded={full} onPress={() => setFull(!full)}>
        {translate(full ? "tool.collapseOutput" : "tool.expandOutput", { count: lines.length })}
      </Button>}
    </CommandText>}
    <Disclosure className="rw-command-args">
      <Disclosure.Trigger><ChevronRight className="rw-disclosure-chevron" size={13} aria-hidden="true" />{translate("tool.rawArguments")}</Disclosure.Trigger>
      <Disclosure.Content><pre tabIndex={0}>{JSON.stringify(step.input, null, 2)}</pre></Disclosure.Content>
    </Disclosure>
  </div>
}

function Execution({ item, sessionId, expanded, toggle, activeReviews }: {
  item: Extract<TimelineItem, { kind: "execution" }>
  sessionId: string
  expanded: ReadonlySet<string>
  toggle: (key: string, open: boolean) => void
  activeReviews?: readonly ActiveReview[]
}) {
  const [now, setNow] = useState(() => Date.now())
  const reviewMap = useMemo(() => {
    const map = new Map<string, number>()
    for (const review of activeReviews ?? []) map.set(review.callId, review.startedAt)
    return map
  }, [activeReviews])
  useEffect(() => {
    if (reviewMap.size === 0) return
    let earliestRemaining = Number.POSITIVE_INFINITY
    const current = Date.now()
    for (const startedAt of reviewMap.values()) {
      const remaining = startedAt + 200 - current
      if (remaining > 0 && remaining < earliestRemaining) earliestRemaining = remaining
    }
    if (!Number.isFinite(earliestRemaining)) {
      setNow(current)
      return
    }
    const timer = setTimeout(() => setNow(Date.now()), earliestRemaining)
    return () => clearTimeout(timer)
  }, [reviewMap])
  const open = expanded.has(item.key)
  const descriptions = item.steps.flatMap((step) => step.kind === "tool" ? [describeTool(step)] : [])
  const thoughts = item.steps.filter((step) => step.kind === "thinking").length
  const summary = Object.entries(activityCounts).flatMap(([category, format]) => {
    const count = descriptions.filter((description) => description.category === category).length
    return count ? [format(count)] : []
  }).join(", ").replace(/^./, (letter) => letter.toUpperCase())
  const running = item.steps.some((step) => step.kind === "tool" ? step.pending : step.streaming)
  const reviewingAny = item.steps.some((step) => {
    if (step.kind !== "tool" || !step.pending) return false
    const startedAt = reviewMap.get(step.callId)
    return startedAt !== undefined && now - startedAt >= 200
  })
  const failed = item.steps.some((step) => step.kind === "tool" && step.result?.isError === true)
  if (item.steps.length === 1 && item.steps[0]?.kind === "thinking") {
    const step = item.steps[0]
    return <Reasoning row={step} open={expanded.has(step.key)} onToggle={(open) => toggle(step.key, open)} />
  }
  const firstToolIcon = descriptions[0]?.icon
  const GroupIcon = !firstToolIcon ? Brain : thoughts === 0 && descriptions.every(({ icon }) => icon === firstToolIcon) ? firstToolIcon : Hammer
  return <Disclosure className="rw-execution" isExpanded={open} onExpandedChange={(value) => toggle(item.key, value)}>
    <Disclosure.Trigger>
      <GroupIcon size={16} aria-hidden="true" />
      <span className="rw-activity-label" data-shimmer={running && !open || undefined}>{[thoughts > 0 && "Reasoning", summary].filter(Boolean).join(" · ")}</span>
      <ChevronRight className="rw-disclosure-chevron" size={15} aria-hidden="true" />
      {reviewingAny ? <small>{translate("approval.reviewing")}</small> : running ? <small>Running</small> : failed && <small className="rw-error">Failed</small>}
    </Disclosure.Trigger>
    <Disclosure.Content>{open && <ol className="rw-execution-body">
      {item.steps.map((step) => {
        if (step.kind === "thinking") return <li key={step.key}><Reasoning row={step} open={expanded.has(step.key)} onToggle={(open) => toggle(step.key, open)} /></li>
        const { icon: ToolIcon, verb, target, range, command, title, delegation } = describeTool(step)
        const startedAt = step.pending ? reviewMap.get(step.callId) : undefined
        const reviewing = startedAt !== undefined && now - startedAt >= 200
        return <li key={step.key}>
        <Disclosure className="rw-tool" isExpanded={expanded.has(step.key)} onExpandedChange={(value) => toggle(step.key, value)}>
          <Disclosure.Trigger>
            <ToolIcon size={16} aria-hidden="true" />
            {(delegation || !title || step.input.runInBackground === true) && <span data-shimmer={step.pending && !target || undefined}>{verb}</span>}
            {target && (command && !title
              ? <code className="rw-activity-label rw-tool-target" data-shimmer={step.pending || undefined} title={target}>{target}</code>
              : <span className="rw-activity-label rw-tool-target" data-shimmer={step.pending || undefined} title={delegation ? `${verb} ${target}` : target}>{target}</span>)}
            {range && <small>{range}</small>}
            {reviewing
              ? <small>{translate("approval.reviewing")}</small>
              : step.pending
              ? <small>Running</small>
              : <>
                {step.reviewOutcome === "allow" && <small className="rw-muted">{translate("approval.autoApproved")}</small>}
                {step.reviewOutcome === "deny" && <small className="rw-muted">{translate("approval.autoDenied")}</small>}
                {step.result?.isError && <small className="rw-error">Failed</small>}
              </>}
            <ChevronRight className="rw-disclosure-chevron" size={13} aria-hidden="true" />
          </Disclosure.Trigger>
          <Disclosure.Content>{expanded.has(step.key) && <div className="rw-tool-output">
            {command ? <CommandDetails step={step} command={command} /> : <>
              {Object.keys(step.input).length > 0 && <pre>{JSON.stringify(step.input, null, 2)}</pre>}
              {step.result?.text && <pre>{step.result.text}</pre>}
            </>}
            {step.result?.diff && <Suspense fallback={<pre>{step.result.diff}</pre>}><ToolDiff patch={step.result.diff} /></Suspense>}
            {step.result?.images?.length ? <Attachments images={step.result.images} sessionId={sessionId} /> : null}
          </div>}</Disclosure.Content>
        </Disclosure>
      </li>})}
    </ol>}</Disclosure.Content>
  </Disclosure>
}

function sessionImages(sessionId: string, images: readonly ImageBlock[]) {
  return images.map(({ source }, index) => ({
    src: `/api/sessions/${encodeURIComponent(sessionId)}/files/${encodeURIComponent(source.fileId)}`,
    label: translate("chat.imageNumber", { number: index + 1, total: images.length }),
  }))
}

function Attachments({ sessionId, images }: { sessionId: string; images: readonly ImageBlock[] }) {
  const gallery = sessionImages(sessionId, images)
  return <div className="rw-attachments">
    {gallery.map(({ src, label }, index) => <ImagePreview key={`${src}:${index}`} className="rw-attachment" src={src}
      label={label} gallery={gallery} start={index} lazy />)}
  </div>
}

function MessageTime({ at }: { at: number }) {
  const locale = useStoreValue(readLocale)
  const date = new Date(at)
  const time: Intl.DateTimeFormatOptions = { hour: "numeric", minute: "2-digit" }
  const day: Intl.DateTimeFormatOptions = date.toDateString() === new Date().toDateString() ? {} : { month: "short", day: "numeric" }
  return <time dateTime={date.toISOString()} title={date.toLocaleString(locale, { dateStyle: "full", timeStyle: "medium" })}>
    {date.toLocaleString(locale, { ...day, ...time })}
  </time>
}

function UserMessageBody({ row, sessionId, expanded, toggle }: {
  row: UserMessage; sessionId: string; expanded: boolean; toggle: (open: boolean) => void
}) {
  const { text } = row
  const content = useRef<HTMLDivElement>(null)
  const id = useId()
  const [foldable, setFoldable] = useState(false)
  const collapsedHeight = 11
  useLayoutEffect(() => {
    if (!content.current) return
    const inner = content.current
    const measure = () => setFoldable(inner.offsetHeight > collapsedHeight * Number.parseFloat(getComputedStyle(document.documentElement).fontSize) + 1)
    const observer = new ResizeObserver(measure)
    observer.observe(inner)
    measure()
    return () => observer.disconnect()
  }, [])
  return <div className="rw-user-bubble">
    <div id={id} className="rw-user-body" data-folded={foldable && !expanded || undefined}
      style={expanded ? undefined : { maxHeight: `${collapsedHeight}rem` }}
      onFocusCapture={() => { if (foldable && !expanded) toggle(true) }}>
      <div ref={content}><Markdown text={text} sessionId={sessionId} user /></div>
    </div>
    {foldable && <Button className="rw-user-fold h-auto" variant="ghost" aria-controls={id} aria-expanded={expanded}
      onPress={() => toggle(!expanded)}>{translate(expanded ? "chat.showLess" : "chat.showFullMessage")}</Button>}
  </div>
}

function MessageControls({ text, at, turnEnd, actions, user, origin }: {
  text: string; at?: number; turnEnd?: number; actions?: MessageActions; user?: UserMessage; origin?: CitationOrigin
}) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">("idle")
  const hasText = text.trim() !== ""
  useEffect(() => {
    if (copyState === "idle") return
    const timer = setTimeout(() => setCopyState("idle"), 2000)
    return () => clearTimeout(timer)
  }, [copyState])
  return <div className="rw-message-controls" role="group" aria-label="Message actions">
    {!user && at !== undefined && <MessageTime at={at} />}
    {hasText && <Button size="sm" variant="tertiary" isIconOnly aria-label={copyState === "copied" ? "Message copied" : "Copy message"}
      onPress={() => { void copyText(text).then(() => setCopyState("copied"), () => setCopyState("failed")) }}>
      {copyState === "copied" ? <Check size={15} /> : <Copy size={15} />}
    </Button>}
    {turnEnd !== undefined && actions?.branch && <Button size="sm" variant="tertiary" isIconOnly
      aria-label={translate("chat.branchTurn")} onPress={() => actions.branch?.(turnEnd, "")}><GitBranch size={15} /></Button>}
    {turnEnd !== undefined && actions?.forkTurn && <Button size="sm" variant="tertiary" isIconOnly
      aria-label={translate("chat.forkTurn")} onPress={() => actions.forkTurn?.(turnEnd)}><GitFork size={15} /></Button>}
    {hasText && actions?.quote && <Button size="sm" variant="tertiary" isIconOnly aria-label={translate("chat.quoteMessage")}
      onPointerDown={(event) => event.preventDefault()} onPress={(event) => {
        const article = event.target.closest("article")
        const body = article?.querySelector(".rw-user-body, .rw-markdown")
        const selection = window.getSelection()
        const captured = article && selection?.rangeCount ? captureCitation(article, selection.getRangeAt(0)) : undefined
        if (captured) {
          const { excerpt, ...anchor } = captured
          selection?.removeAllRanges()
          actions.quote?.(excerpt, anchor)
          return
        }
        const selected = body?.contains(selection?.anchorNode ?? null) && body.contains(selection?.focusNode ?? null)
          ? selection?.toString() : undefined
        if (selected?.trim()) selection?.removeAllRanges()
        actions.quote?.(selected?.trim() ? selected : text, origin)
      }}><Quote size={15} /></Button>}
    {user && actions?.branch && <Button size="sm" variant="tertiary" isIconOnly aria-label="Start a line from this message"
      isDisabled={!user.settled} onPress={() => actions.branch?.(user.cut, user.text)}><GitBranch size={15} /></Button>}
    {user && actions?.fork && <Button size="sm" variant="tertiary" isIconOnly aria-label="Fork before this message"
      isDisabled={!user.settled} onPress={() => actions.fork?.(user.cut)}><GitFork size={15} /></Button>}
    {copyState === "failed" && <small className="rw-error" role="alert">Clipboard access failed.</small>}
    {user && <MessageTime at={user.at} />}
  </div>
}

/** `Retrying 3/8 in 4 s · reason` while a model retry waits; a screen reader hears the attempt alone. */
function RetryBar({ retry }: { retry: ModelRetryProgress }) {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [])
  return <p className="rw-dock-chip rw-retry" role="status">
    <RefreshCw size={14} aria-hidden="true" /><span>{retryStatus(retry, retrySeconds(retry.retryAtMs, now))}</span>
    <span className="rw-visually-hidden" aria-live="polite">{retryAnnouncement(retry)}</span>
  </p>
}

function TranscriptRow({ row, sessionId, linesById, actions, expanded, toggle, planUsage, readOnly, replyImages }: {
  row: TranscriptItem; sessionId: string; linesById?: ReadonlyMap<string, LineView>; actions?: MessageActions; expanded: boolean; toggle: (open: boolean) => void
  planUsage?: AccountUsage; readOnly: boolean; replyImages?: readonly ImageBlock[]
}) {
  const sourceName = (branchId: string) => {
    const line = linesById?.get(branchId)
    return (line && lineDisplayName(line)) || branchId
  }
  const assistantImages = useMemo(() => row.kind === "assistant" && row.turnEnd !== undefined
    ? { sessionId, images: replyImages && sessionImages(sessionId, replyImages) }
    : undefined, [row, sessionId, replyImages])
  switch (row.kind) {
    case "user":
      return <article className="rw-user" aria-label="Your message">
        {row.images && <Attachments sessionId={sessionId} images={row.images} />}
        {row.text && <UserMessageBody row={row} sessionId={sessionId} expanded={expanded} toggle={toggle} />}
        {row.pending === "applied" && <small className="rw-muted">{translate("chat.inputPending")}</small>}
        <MessageControls text={row.text} actions={actions} user={row} origin={{ id: row.inputId }} />
      </article>
    case "assistant": return <article className="rw-assistant" aria-label="Assistant" data-quote-origin={row.streaming ? undefined : row.sourceId}>
      <Markdown text={row.text} sessionId={sessionId} streaming={row.streaming} taskReference={row.streaming ? undefined : actions?.taskReference}
        replyImages={assistantImages} />
      {row.turnEnd !== undefined && <MessageControls text={row.text} at={row.at} turnEnd={row.turnEnd} actions={actions}
        origin={row.sourceId ? { id: row.sourceId } : undefined} />}
    </article>
    case "error": return <>{row.presentation ? <PlanFailure row={row} presentation={row.presentation} usage={planUsage} readOnly={readOnly} /> : <div className="rw-error" role="alert">
      <p>{row.text}</p>
      {row.details && <Disclosure className="rw-failure-details">
        <Disclosure.Trigger className="flex items-center gap-1"><Disclosure.Indicator />{translate("failure.seeDetails")}</Disclosure.Trigger>
        <Disclosure.Content><ul>{failureDetails(row.details).map((line, index) => <li key={index}>{line}</li>)}</ul></Disclosure.Content>
      </Disclosure>}
    </div>}
      {row.failure && actions?.report && <Button size="sm" variant="tertiary" onPress={() => {
        if (row.failure) actions.report?.({ failure: row.failure, description: row.text })
      }}>{translate("report.create")}</Button>}
    </>
    case "stopped": return <p className="rw-notice">Stopped</p>
    case "line": {
      const title = lineDisplayName({ title: row.title }) || lineDisplayName({ title: linesById?.get(row.branchId)?.title })
      const name = title || lineDisplayName(row) || translate("lines.untitledBranch")
      const openLine = row.failed ? undefined : actions?.openLine
      return <><p className="rw-notice">{row.failed ? "Line failed" : "Line opened"} · {openLine
        ? <Button className="rw-line-link inline-block h-auto max-w-full p-0 whitespace-normal [font:inherit]" variant="ghost" onPress={() => openLine(row.branchId)}>{name}</Button>
        : name}</p>
        {row.failure && actions?.report && <Button size="sm" variant="tertiary" onPress={() => {
          if (row.failure) actions.report?.({ failure: row.failure, description: row.failure.message })
        }}>{translate("report.create")}</Button>}
      </>
    }
    case "line-ended": return <p className="rw-notice">Line ended</p>
    case "source-message": return <article><small>{sourceName(row.from)}</small><Markdown text={row.body} sessionId={sessionId} /></article>
    case "source-idle": return <p className="rw-notice">{sourceName(row.branch)} · {row.status}</p>
    case "source-ended": return <p className="rw-notice">{sourceName(row.branch)} ended</p>
    case "hook-follow-up": return <Markdown text={row.body} sessionId={sessionId} />
  }
}
