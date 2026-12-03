import { Button, Popover } from "@heroui/react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ArrowDown, Bot, Brain, Check, ChevronDown, ChevronRight, ChevronUp, Copy, Eye, GitBranch, GitFork, Globe, Hammer, List, Quote, RefreshCw, Search, SquarePen, Terminal, Wrench, X } from "lucide-react"
import { lazy, Suspense, type ReactNode, type Ref, useCallback, useEffect, useId, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from "react"
import { copyText } from "../clipboard"
import { resolveToolDisplay } from "../features/chat/tool-display"
import type { TranslationKey } from "../i18n/en"
import type { TimelineRow } from "../projection"
import { failureDetails, retryAnnouncement, retrySeconds, retryStatus } from "../failures"
import type { ImageBlock, ModelRetryProgress, QueuedInput } from "../rpc/protocol"
import { citationCommentPrefix, citationExcerpt, type CitationOrigin, type CitationTarget } from "./citation"
import { captureCitation, CitationSelection, citationRange } from "./citation-selection"
import { Markdown, MarkdownPreview } from "./chat-markdown"
import type { TaskReference } from "./delegations"
import { ImagePreview } from "./image-preview"
import { appLocale, translate } from "./i18n"
import { useStoreValue } from "./stores"

const ToolDiff = lazy(() => import("./tool-diff"))

type ToolRow = Extract<TimelineRow, { kind: "tool" }>
type ReasoningRow = Extract<TimelineRow, { kind: "thinking" }>
type TranscriptItem = Exclude<TimelineRow, ToolRow | ReasoningRow>
export type UserMessage = Extract<TimelineRow, { kind: "user" }>
type WorkStep = ToolRow | ReasoningRow
type TimelineItem = TranscriptItem | { kind: "execution"; key: string; steps: WorkStep[] }
type MessageActions = {
  taskReference?: TaskReference
  quote?: (text: string, origin?: CitationOrigin) => void
  branch?: (row: UserMessage) => void
  fork?: (row: UserMessage) => void
  forkTurn?: (cut: number, text: string) => void
}

/** Fractional zoom and device pixel ratios leave the scroll position up to two pixels short of the end. */
const endTolerance = 2

function atEnd(element: HTMLElement | null): boolean {
  return element !== null && element.scrollHeight - element.clientHeight - element.scrollTop <= endTolerance
}

function groupExecution(rows: readonly TimelineRow[], queued: readonly QueuedInput[], previousKeys: ReadonlyMap<string, string>): TimelineItem[] {
  const held = new Set(queued.map(({ id }) => id))
  const items: TimelineItem[] = []
  for (const row of rows) {
    if (row.kind === "user" && (row.pending === "submitted" || held.has(row.inputId))) continue
    if (row.kind !== "tool" && row.kind !== "thinking") {
      items.push(row)
      continue
    }
    const previous = items.at(-1)
    if (previous?.kind === "execution") previous.steps.push(row)
    else items.push({ kind: "execution", key: `execution:${row.key}`, steps: [row] })
  }
  for (const item of items) {
    if (item.kind !== "execution") continue
    const key = item.steps.find((step) => previousKeys.has(step.key))?.key
    if (key !== undefined) item.key = previousKeys.get(key)!
  }
  return items
}

type TimelineProps = {
  ref?: Ref<TimelineHandle>
  sessionId: string
  rows: readonly TimelineRow[]
  queued: readonly QueuedInput[]
  active: boolean
  earlier: boolean
  loadingEarlier: boolean
  historyError: string
  connected: boolean
  loadEarlier: () => Promise<unknown>
  actions?: MessageActions
  /** The model retry this line is waiting for, when one is due. */
  retry?: ModelRetryProgress
  children: ReactNode
}

export type TimelineHandle = { revealCitation: (target: CitationTarget) => boolean }

export function Timeline({ ref, sessionId, rows, queued, active, earlier, loadingEarlier, historyError, connected, loadEarlier, actions, retry, children }: TimelineProps) {
  const viewport = useRef<HTMLDivElement>(null)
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
  const previousWorkKeys = useRef(new Map<string, string>())
  const items = useMemo(() => groupExecution(rows, queued, previousWorkKeys.current), [rows, queued])
  useLayoutEffect(() => {
    previousWorkKeys.current = new Map(items.flatMap((item) => item.kind === "execution" ? item.steps.map((step) => [step.key, item.key] as const) : []))
  }, [items])
  const markers = useMemo(() => items.flatMap((row, index) => row.kind === "user" ? [{ row, index }] : []), [items])
  const matches = useMemo(() => {
    const term = findOpen ? query.trim().toLowerCase() : ""
    if (!term) return []
    return items.flatMap((row, index) =>
      (row.kind === "user" || row.kind === "assistant") && row.text.toLowerCase().includes(term) ? [{ index, key: row.key }] : [])
  }, [findOpen, query, items])
  const matchIndex = Math.max(0, matches.findIndex(({ key }) => key === selectedMatch))
  const match = matches[matchIndex]
  const revealMatch = match !== undefined && items[match.index]?.kind === "user"
  const showHistoryBar = earlier || historyError !== ""
  const jumping = useRef(false)
  const readInFlight = useRef(false)
  const pagedAutomatically = useRef(false)
  const lastRow = useRef(rows.at(-1))
  const readingOffset = useRef(0)
  const loadHistory = useRef(loadEarlier)
  loadHistory.current = loadEarlier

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
    const result = new Map<string, number>()
    items.forEach((row, index) => {
      if (row.kind === "user") result.set(row.inputId, index)
      if (row.kind === "assistant" && row.sourceId) result.set(row.sourceId, index)
    })
    return result
  }, [items])
  const revealCitation = useCallback((target: CitationTarget) => {
    const index = sources.get(target.id)
    if (!active || index === undefined) return false
    const row = items[index]!
    if (row.kind === "user") setExpanded((previous) => previous.has(row.key) ? previous : new Set([...previous, row.key]))
    setFindOpen(false)
    setFollowing(false)
    jumping.current = false
    setCitation(target)
    virtualizer.scrollToIndex(index, { align: "center" })
    return true
  }, [active, items, sources, virtualizer])
  useImperativeHandle(ref, () => ({ revealCitation }), [revealCitation])
  const citationIndex = citation && sources.get(citation.id)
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
  const matchRow = match?.index
  const matchKey = match?.key
  useLayoutEffect(() => {
    if (!active || matchRow === undefined || matchKey === undefined) return
    if (revealMatch) setExpanded((previous) => previous.has(matchKey) ? previous : new Set([...previous, matchKey]))
    setFollowing(false)
    jumping.current = false
    virtualizer.scrollToIndex(matchRow, { align: "center" })
  }, [active, matchRow, matchKey, query, revealMatch, virtualizer])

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
    const last = rows.at(-1)
    lastRow.current = last
    if (!following && last && (last.key !== previous?.key ||
      (last.kind === "assistant" || last.kind === "thinking") && previous?.kind === last.kind && last.text !== previous.text)) setNewOutput(true)
  }, [rows, following])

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
      {findOpen && <div className="rw-find" role="search" aria-label={translate("chat.findMessages")} onKeyDown={(event) => {
        if (event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); event.stopPropagation(); closeFind() }
      }}>
        <input ref={findInput} type="search" value={query} aria-label={translate("chat.findMessages")} placeholder={translate("chat.findMessages")}
          maxLength={200} autoComplete="off" onChange={(event) => { setQuery(event.target.value); setSelectedMatch(undefined) }}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing) { event.preventDefault(); stepMatch(event.shiftKey ? -1 : 1) }
          }} />
        <span role="status">{query.trim() ? matches.length ? `${matchIndex + 1} / ${matches.length}` : translate("chat.noMatches") : ""}</span>
        <Button size="sm" variant="ghost" isIconOnly isDisabled={!matches.length} aria-label={translate("chat.previousMatch")} onPress={() => stepMatch(-1)}><ChevronUp size={15} /></Button>
        <Button size="sm" variant="ghost" isIconOnly isDisabled={!matches.length} aria-label={translate("chat.nextMatch")} onPress={() => stepMatch(1)}><ChevronDown size={15} /></Button>
        <Button size="sm" variant="ghost" isIconOnly aria-label={translate("chat.closeFind")} onPress={closeFind}><X size={15} /></Button>
      </div>}
      <div className="rw-viewport" ref={viewport} tabIndex={0} aria-label="Conversation"
        onScroll={(event) => {
          if (!active) return
          const element = event.currentTarget
          readingOffset.current = element.scrollTop
          const remaining = element.scrollHeight - element.clientHeight - element.scrollTop
          if (remaining <= endTolerance) {
            jumping.current = false
            setFollowing(true)
            setNewOutput(false)
          } else if (remaining > 96 && !jumping.current) {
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
            {historyError && <p role="alert">{historyError}</p>}
            <Button size="sm" variant="tertiary" isPending={loadingEarlier} isDisabled={!connected} onPress={() => void readHistory()}>
              {historyError ? "Retry loading history" : "Load earlier messages"}
            </Button>
          </div>
        )}
        <ol className="rw-timeline" style={{
          minHeight: virtualizer.getTotalSize(),
          paddingBlockStart: Math.max(0, (visibleItems[0]?.start ?? historyHeight) - historyHeight),
        }}>
          {visibleItems.map((entry) => {
            const item = items[entry.index]!
            return (
              <li className="rw-timeline-row" key={entry.key} data-index={entry.index} data-find-match={item.key === matchKey || undefined}
                data-citation-source={entry.index === citationIndex || undefined} ref={virtualizer.measureElement}>
                {item.kind === "execution"
                  ? <Execution item={item} sessionId={sessionId} expanded={expanded} toggle={toggle} />
                  : <TranscriptRow row={item} sessionId={sessionId} actions={actions} sources={sources} revealCitation={revealCitation}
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
                    <button type="button" onClick={() => jumpToTurn(index)}>{row.text.trim() || "Attachment"}</button>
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
  function pointerTurn(rail: HTMLElement, y: number) {
    const { top, height } = rail.getBoundingClientRect()
    return Math.max(0, Math.min(markers.length - 1, Math.floor((y - top) / height * markers.length)))
  }

  return <nav className="rw-minimap" aria-label={translate("chat.turnNavigation")}
    ref={(node) => {
      if (!node) return
      function wheel(event: WheelEvent) {
        if (event.ctrlKey || event.deltaY === 0 || !viewport.current) return
        event.preventDefault()
        const pixels = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? viewport.current.clientHeight : 1
        viewport.current.scrollTop += event.deltaY * pixels
      }
      node.addEventListener("wheel", wheel, { passive: false })
      return () => node.removeEventListener("wheel", wheel)
    }}>
    <Button size="sm" variant="ghost" isIconOnly aria-label={translate("chat.previousTurn")} isDisabled={currentTurn === 0}
      onPress={() => jumpTo(currentTurn - 1)}><ChevronUp size={15} /></Button>
    <button type="button" className="rw-minimap-rail" aria-label={target ? label.slice(0, 160) : translate("chat.turnNavigation")}
      style={{ blockSize: Math.min(markers.length * 9, 310) }} ref={observeRail}
      onFocus={() => select(currentTurn)} onBlur={() => select(-1)} onPointerLeave={() => select(-1)}
      onPointerMove={(event) => { if (!event.buttons) select(pointerTurn(event.currentTarget, event.clientY)) }}
      onClick={(event) => jumpTo(event.detail ? pointerTurn(event.currentTarget, event.clientY) : preview < 0 ? currentTurn : preview)}
      onKeyDown={(event) => {
        const index = preview < 0 ? currentTurn : preview
        if (event.key === "ArrowUp") select(Math.max(0, index - 1))
        else if (event.key === "ArrowDown") select(Math.min(markers.length - 1, index + 1))
        else if (event.key === "Home") select(0)
        else if (event.key === "End") select(markers.length - 1)
        else if (event.key === "Escape" && target) select(-1)
        else return
        event.preventDefault()
        event.stopPropagation()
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
    </button>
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
  return <details className="rw-reasoning" open={open} onToggle={(event) => onToggle(event.currentTarget.open)}>
    <summary>
      <Brain size={16} aria-hidden="true" />
      <span className="rw-activity-label" title={excerpt}>{excerpt || "Reasoning"}</span>
      {(row.streaming || time) && <small>· {row.streaming ? "Thinking" : time}</small>}
      <ChevronRight className="rw-disclosure-chevron" size={14} aria-hidden="true" />
    </summary>
    {open && <div className="rw-reasoning-body"><Markdown text={row.text} streaming={row.streaming} /></div>}
  </details>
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
  const title = (command || delegation) && typeof step.input.title === "string" ? step.input.title.trim() : ""
  const { path, pattern } = step.input
  const field = delegation ? title : renderer === "command" ? title || command
    : renderer === "search" ? labelKey === "tool.listFiles" ? path : [pattern, path].filter((part) => typeof part === "string" && part !== "").join(" · ")
      : renderer === "file" ? step.input.path
        : renderer === "web" ? step.input.query || step.input.url : undefined
  const target = typeof field === "string" ? field : ""
  const offset = typeof step.input.offset === "number" && step.input.offset > 0 ? step.input.offset : undefined
  const limit = typeof step.input.limit === "number" && step.input.limit > 0 ? step.input.limit : undefined
  const start = offset ?? 1
  const range = read && target
    ? limit !== undefined ? limit === 1 ? `L${start}` : `L${start}–${start + limit - 1}`
      : offset !== undefined ? `L${offset}+` : null
    : null
  const verb = labelKey === "tool.run" && !step.pending ? "Ran" : activityVerbs[labelKey] ?? step.name
  return { category, icon: delegation ? Bot : read ? Eye : toolIcons[renderer], verb, target, range, command, title }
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
    <details className="rw-command-args">
      <summary><ChevronRight size={13} aria-hidden="true" />{translate("tool.rawArguments")}</summary>
      <pre tabIndex={0}>{JSON.stringify(step.input, null, 2)}</pre>
    </details>
  </div>
}

function Execution({ item, sessionId, expanded, toggle }: {
  item: Extract<TimelineItem, { kind: "execution" }>
  sessionId: string
  expanded: ReadonlySet<string>
  toggle: (key: string, open: boolean) => void
}) {
  const open = expanded.has(item.key)
  const descriptions = item.steps.flatMap((step) => step.kind === "tool" ? [describeTool(step)] : [])
  const thoughts = item.steps.filter((step) => step.kind === "thinking").length
  const summary = Object.entries(activityCounts).flatMap(([category, format]) => {
    const count = descriptions.filter((description) => description.category === category).length
    return count ? [format(count)] : []
  }).join(", ").replace(/^./, (letter) => letter.toUpperCase())
  const running = item.steps.some((step) => step.kind === "tool" ? step.pending : step.streaming)
  const failed = item.steps.some((step) => step.kind === "tool" && step.result?.isError === true)
  if (item.steps.length === 1 && item.steps[0]?.kind === "thinking") {
    const step = item.steps[0]
    return <Reasoning row={step} open={expanded.has(step.key)} onToggle={(open) => toggle(step.key, open)} />
  }
  const firstToolIcon = descriptions[0]?.icon
  const GroupIcon = !firstToolIcon ? Brain : thoughts === 0 && descriptions.every(({ icon }) => icon === firstToolIcon) ? firstToolIcon : Hammer
  return <details className="rw-execution" open={open} onToggle={(event) => {
    if (event.target === event.currentTarget) toggle(item.key, event.currentTarget.open)
  }}>
    <summary>
      <GroupIcon size={16} aria-hidden="true" />
      <span className="rw-activity-label">{[thoughts > 0 && "Reasoning", summary].filter(Boolean).join(" · ")}</span>
      <ChevronRight className="rw-disclosure-chevron" size={15} aria-hidden="true" />
      {running ? <small>Running</small> : failed && <small className="rw-error">Failed</small>}
    </summary>
    {open && <ol className="rw-execution-body">
      {item.steps.map((step) => {
        if (step.kind === "thinking") return <li key={step.key}><Reasoning row={step} open={expanded.has(step.key)} onToggle={(open) => toggle(step.key, open)} /></li>
        const { icon: ToolIcon, verb, target, range, command, title } = describeTool(step)
        return <li key={step.key}>
        <details className="rw-tool" open={expanded.has(step.key)} onToggle={(event) => toggle(step.key, event.currentTarget.open)}>
          <summary>
            <ToolIcon size={16} aria-hidden="true" />
            {(!title || step.input.runInBackground === true) && <span>{verb}</span>}
            {target && (command && !title
              ? <code className="rw-activity-label rw-tool-target" title={target}>{target}</code>
              : <span className="rw-activity-label rw-tool-target" title={target}>{target}</span>)}
            {range && <small>{range}</small>}
            {step.pending ? <small>Running</small> : step.result?.isError && <small className="rw-error">Failed</small>}
            <ChevronRight className="rw-disclosure-chevron" size={13} aria-hidden="true" />
          </summary>
          {expanded.has(step.key) && <div className="rw-tool-output">
            {command ? <CommandDetails step={step} command={command} /> : <>
              {Object.keys(step.input).length > 0 && <pre>{JSON.stringify(step.input, null, 2)}</pre>}
              {step.result?.text && <pre>{step.result.text}</pre>}
            </>}
            {step.result?.diff && <Suspense fallback={<pre>{step.result.diff}</pre>}><ToolDiff patch={step.result.diff} /></Suspense>}
            {step.result?.images?.length ? <Attachments images={step.result.images} sessionId={sessionId} /> : null}
          </div>}
        </details>
      </li>})}
    </ol>}
  </details>
}

function Attachments({ sessionId, images }: { sessionId: string; images: readonly ImageBlock[] }) {
  const gallery = images.map(({ source }, index) => ({
    src: `/api/sessions/${encodeURIComponent(sessionId)}/files/${encodeURIComponent(source.fileId)}`,
    label: translate("chat.imageNumber", { number: index + 1, total: images.length }),
  }))
  return <div className="rw-attachments">
    {gallery.map(({ src, label }, index) => <ImagePreview key={`${src}:${index}`} className="rw-attachment" src={src}
      label={label} gallery={gallery} start={index} lazy />)}
  </div>
}

function MessageTime({ at }: { at: number }) {
  const locale = useStoreValue(() => appLocale.value)
  const date = new Date(at)
  const time: Intl.DateTimeFormatOptions = { hour: "numeric", minute: "2-digit" }
  const day: Intl.DateTimeFormatOptions = date.toDateString() === new Date().toDateString() ? {} : { month: "short", day: "numeric" }
  return <time dateTime={date.toISOString()} title={date.toLocaleString(locale, { dateStyle: "full", timeStyle: "medium" })}>
    {date.toLocaleString(locale, { ...day, ...time })}
  </time>
}

function UserMessageBody({ row, expanded, toggle, sources, revealCitation }: {
  row: UserMessage; expanded: boolean; toggle: (open: boolean) => void
  sources: ReadonlyMap<string, number>; revealCitation: TimelineHandle["revealCitation"]
}) {
  const { text, citations } = row
  const cards = citations?.map(({ sourceId, sourceOffset, start, quoteEnd, end }) => {
    const selected = citationExcerpt(text.slice(start, quoteEnd))
    const excerpt = selected.trim().replace(/\s+/g, " ")
    const comment = text.slice(quoteEnd + citationCommentPrefix.length, end)
    const card = <div className="rw-sent-citation">
      {sources.has(sourceId)
        ? <button type="button" className="rw-sent-citation-card" title={excerpt} dir="auto"
          aria-label={translate("composer.citationSource", { quote: excerpt })}
          onClick={() => revealCitation({ id: sourceId, sourceOffset, excerpt: selected })}><span>{excerpt}</span></button>
        : <div className="rw-sent-citation-card" dir="auto" title={translate("composer.citationUnavailable")}><span>{excerpt}</span></div>}
      {comment && <div className="rw-sent-citation-comment" dir="auto">{comment}</div>}
    </div>
    return { start, end, content: card }
  })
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
      <div ref={content}><Markdown text={text} user embeds={cards} /></div>
    </div>
    {foldable && <button className="rw-user-fold" type="button" aria-controls={id} aria-expanded={expanded}
      onClick={() => toggle(!expanded)}>{translate(expanded ? "chat.showLess" : "chat.showFullMessage")}</button>}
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
    {turnEnd !== undefined && actions?.forkTurn && <Button size="sm" variant="tertiary" isIconOnly
      aria-label={translate("chat.forkTurn")} onPress={() => actions.forkTurn?.(turnEnd, text)}><GitFork size={15} /></Button>}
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
      isDisabled={!user.settled} onPress={() => actions.branch?.(user)}><GitBranch size={15} /></Button>}
    {user && actions?.fork && <Button size="sm" variant="tertiary" isIconOnly aria-label="Fork before this message"
      isDisabled={!user.settled} onPress={() => actions.fork?.(user)}><GitFork size={15} /></Button>}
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

function TranscriptRow({ row, sessionId, actions, expanded, toggle, sources, revealCitation }: {
  row: TranscriptItem; sessionId: string; actions?: MessageActions; expanded: boolean; toggle: (open: boolean) => void
  sources: ReadonlyMap<string, number>; revealCitation: TimelineHandle["revealCitation"]
}) {
  switch (row.kind) {
    case "user":
      return <article className="rw-user" aria-label="Your message">
        {row.images && <Attachments sessionId={sessionId} images={row.images} />}
        {row.text && <UserMessageBody row={row} expanded={expanded} toggle={toggle} sources={sources} revealCitation={revealCitation} />}
        {row.pending === "applied" && <small className="rw-muted">{translate("chat.inputPending")}</small>}
        <MessageControls text={row.text} actions={actions} user={row} origin={{ id: row.inputId }} />
      </article>
    case "assistant": return <article className="rw-assistant" aria-label="Assistant" data-quote-origin={row.streaming ? undefined : row.sourceId}>
      <Markdown text={row.text} streaming={row.streaming} taskReference={row.streaming ? undefined : actions?.taskReference} />
      {row.turnEnd !== undefined && <MessageControls text={row.text} at={row.at} turnEnd={row.turnEnd} actions={actions}
        origin={row.sourceId ? { id: row.sourceId } : undefined} />}
    </article>
    case "error": return <div className="rw-error" role="alert">
      <p>{row.text}</p>
      {row.details && <details className="rw-failure-details">
        <summary>{translate("failure.seeDetails")}</summary>
        <ul>{failureDetails(row.details).map((line, index) => <li key={index}>{line}</li>)}</ul>
      </details>}
    </div>
    case "stopped": return <p className="rw-notice">Stopped</p>
    case "line": return <p className="rw-notice">{row.failed ? "Line failed" : "Line opened"} · {row.purpose}</p>
    case "line-ended": return <p className="rw-notice">Line ended</p>
    case "source-message": return <article><small>{row.from}</small><Markdown text={row.body} /></article>
    case "source-idle": return <p className="rw-notice">{row.branch} · {row.status}</p>
    case "source-ended": return <p className="rw-notice">{row.branch} ended</p>
    case "hook-follow-up": return <Markdown text={row.body} />
  }
}
