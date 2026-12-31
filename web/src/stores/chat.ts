import { shallowReactive } from "@vue/reactivity"
import { defineStore } from "#workspace-store"
import { alwaysCommand, alwaysRule, fileGrant, isResourceAccessRequest, sameRule } from "../approvals"
import { Projection, ThinkingDeltaDecoder, type TimelineRow } from "../projection"
import { HistoryWindow } from "../history-window"
import { BRANCH_TITLE_LIMIT, Lines, prepareBranchTitle, type LineView } from "../lines"
import { ConnectionLost, RpcError } from "../rpc/client"
import type { Goal, GoalCall } from "../goal"
import { readLoops as readLoopsReply, readStartedLoop, type Loop } from "../loop"
import { readSubmit, readUploadedImage } from "../rpc/read"
import { BRANCH_CREATE_KEY_FEATURE, BRANCH_CREATE_TITLE_FEATURE, ROOT_BRANCH_ID, type ApprovalDecision, type ApprovalRequest, type AttachmentBlock, type ContextUsage, type DraftAttachments, type OperatorBlock, type FileCandidate, type ModelId, type ModelProgress, type Notification, type PendingQuestion, type PermissionPreset, type ModelRetryProgress, type PermissionPolicy, type PermissionState, type QueuedInput, type QuestionAnswer, type SessionEnvironmentsReply, type SessionEvent, type SessionUsageSummary, type SubmitMode, type ToolMode, type ToolModeState, type UserInput, type WithdrawResult, type WithdrawSteer } from "../rpc/protocol"
import { E2B_CONNECT_TIMEOUT_MS } from "../rpc/environments"
import { readRevision, readRules } from "../rpc/general-settings"
import { ProtocolError, readAdoptedConfiguration, type AdoptedConfiguration, readAttached, readBranches, readBranchDetail, readDefaultBranch, readPendingInputs, readPendingQuestions, readTurn, readGoal, readTool, readAck, readUploadedFile, readBranchCreate, readCompactResult, readConfigurationOutcome, readContextUsage, readFileCandidates, readForkedSessionId, readHistory, readDisplayHistory, readModelUpdate, readMemberApproval, readPermissionState, readPermissionVersion, readSessionEnvironments, readSessionMethods, readSessionUsageTotals, readToolModeState, readSessionSkills, readWithdrawResult } from "../rpc/read"
import { useConnectionStore } from "./connection"
import { useSessionsStore } from "./sessions"
import { useUiStore } from "./ui"
import { randomId } from "../uuid"

/** What a permission change did: written, already in place, or refused because the line changed first. */
export type PermissionOutcome = "updated" | "unchanged" | "conflict"

export type HistoryReadFailure = { message: string; at: number; code?: string }

/** One line's transcript and history state. */
export type BranchView = {
  rows: readonly TimelineRow[]
  model: ModelId | undefined
  running: boolean
  stopping: boolean
  /** The model retry this line is waiting for, when one is due. */
  retry: ModelRetryProgress | undefined
  /** The messages the server still holds on this line, oldest first. */
  queued: readonly QueuedInput[]
  status: "loading" | "ready" | "failed"
  error: string
  lastTurnEnd: number | undefined
  contextUsage?: ContextUsage
  earlier: boolean
  loadingEarlier: boolean
  historyError: HistoryReadFailure | undefined
}

/** What the chat page shows of one attached session. */
export type SessionView = {
  sessionId: string
  /** The line the Session's conversation is on (design §4): the centre, and the target a request that names no line reaches. */
  defaultBranchId: string
  /** `loading` until the first centre-history load finishes; `closed` once the session is gone. */
  status: "loading" | "ready" | "closed" | "failed"
  /** A retry of the failed centre is in flight. */
  retryingCentre?: true
  error: string
  /** The centre's transcript: the default branch's. */
  rows: readonly TimelineRow[]
  /** Whether main runs, and whether it is stopping. */
  running: boolean
  stopping: boolean
  /** The retry main's current model request is waiting to make, while it sleeps. */
  retry: ModelRetryProgress | undefined
  /** Whether any line of this session runs: the header and sidebar badge. */
  sessionRunning: boolean
  /** Pending approvals of every branch, oldest first. */
  approvals: ApprovalRequest[]
  /** Waiting `ask_user` questions of every branch, oldest first. */
  questions: PendingQuestion[]
  /** The method names this Session serves (`session.methods`); empty when the daemon offers no table. */
  methods: readonly string[]
  delegationRevision: number
  /** The default branch's policy: read after history loads, then kept current by `permission/changed`. */
  permission: PermissionPolicy | undefined
  /** The version `permission` was published at: the line's last `permission/changed`, so a read that left earlier is stale. */
  permissionVersion: number | undefined
  /** This Session's tool mode: the chosen one and the one in force. */
  toolMode: ToolModeState | undefined
  environments: SessionEnvironmentsReply | undefined
  /** The default branch's current goal from its owner. */
  goal: Goal | undefined
  /** Messages queued on the default branch while it runs, oldest first. */
  queued: readonly QueuedInput[]
  model: ModelId | undefined
  /** Every line of the session, main first, in tree order. */
  lines: LineView[]
  /** Opened line transcripts, by branch id. */
  branches: Record<string, BranchView>
  lastTurnEnd: number | undefined
  contextUsage?: ContextUsage
  earlier: boolean
  loadingEarlier: boolean
  historyError: HistoryReadFailure | undefined
}

/** A live update held in arrival order until the projection can apply it. */
type QueuedLive =
  | { kind: "event"; event: SessionEvent }
  | { kind: "progress"; progress: ModelProgress }

/** A queued item's part in the reconciliation: a snapshot, or a fact about the Timeline. */
type QueuedFact = { event: SessionEvent } | { progress: ModelProgress }

/** What a window's facts say about which requests were still producing at its cutoff. */
type WindowFacts = { turnEnded: boolean; active: string | undefined; seen: ReadonlySet<string> }

type BranchStream = {
  projection: Projection
  context: { watched: boolean; stale: boolean; pending: boolean; reading?: ContextUsage }
  liveTask: Promise<void> | undefined
  progress: ModelProgress | undefined
  syncing: boolean
  done: boolean
  error: string
  opened: boolean
  before: number | undefined
  through: number
  loadingEarlier: boolean
  historyError: HistoryReadFailure | undefined
  reads: number
  readTask: Promise<LoadResult> | undefined
  consumed: Set<string>
  /** Live events and progress notices held while the projection cannot apply them yet, in arrival order. */
  queued: QueuedLive[]
}

type EarlierSegment = {
  branchId: string
  cut: number
  events: SessionEvent[]
  tools: ToolRow[]
  consumed: Set<string>
  before: number | undefined
  started: boolean
  rows: readonly TimelineRow[]
}

type Inherited = {
  centre: BranchStream
  segments: EarlierSegment[]
  task: Promise<boolean> | undefined
  loading: boolean
  error: HistoryReadFailure | undefined
}

type ToolRow = Extract<TimelineRow, { kind: "tool" }>

type LoadResult = "ok" | "lost" | "failed" | "stale"

type Channel = {
  view: SessionView
  defaultBranchThrough: number
  moving: { branchId: string; task: Promise<void> } | undefined
  main: BranchStream
  inherited: Inherited | undefined
  branches: Map<string, BranchStream>
  lines: Lines
  states: Map<string, { running: boolean; stopping: boolean }>
  thinkingWires: Map<string, ThinkingDeltaDecoder>
  /** The newest move the server accepted; a completion older than it is stale. */
  moves: number
  /** Advances on every status write: a read accepts its result only while this is unchanged. */
  statusSeq: number
  /** The session's directory has been read once: the centre and every line it names are known. */
  directoryRead: boolean
  /** The retry reading the centre, so a second click and a resync never read beside it. */
  retrying: Promise<void> | undefined
  /** While `syncing`, every notification waits here so history applies first. */
  syncing: boolean
  queued: Notification[]
  historyQueue: string[]
  historyTask: Promise<void> | undefined
  /** The goal refresh running now; a caller that arrives meanwhile waits for its result. */
  goalTask: Promise<boolean> | undefined
  /** The lines a pending or running refresh still has to read, with the centre projection each read belongs to (none for a side line), oldest first. */
  goalLines: { line: string; projection: Projection | undefined }[]
  publishTimer: ReturnType<typeof setTimeout> | undefined
}

const HISTORY_TIMEOUT_MS = 60_000
const COMPACT_TIMEOUT_MS = 300_000
const FIRST_SCREEN_ROWS = 8
const EARLIER_CONTINUATION_LIMIT = 4
/** Snapshots go out one frame after the first change, however fast events arrive. */
const PUBLISH_INTERVAL_MS = 16

function stream(): BranchStream {
  return { projection: new Projection(), context: { watched: false, stale: false, pending: false }, opened: false, before: undefined, through: 0, loadingEarlier: false, historyError: undefined, reads: 0, readTask: undefined, consumed: new Set(), liveTask: undefined, progress: undefined, syncing: false, done: false, error: "", queued: [] }
}

function idleState(): { running: boolean; stopping: boolean } {
  return { running: false, stopping: false }
}

/** Whether the page is closed. Reads that await can be overtaken by `session.closed`, so a check after one calls this: a direct comparison would narrow the status and leave the next one no overlap to test. */
function closed(view: SessionView): boolean {
  return view.status === "closed"
}

function setStatus(channel: Channel, status: SessionView["status"]): void {
  channel.view.status = status
  channel.statusSeq++
}

/**
 * Attached sessions: each line's projection, running state and approvals. A
 * session stays attached for the life of the tab once opened, and every
 * attached session re-attaches and replaces its opened windows after reconnect.
 */
export const useChatStore = defineStore("chat", () => {
  const views = shallowReactive<Record<string, SessionView>>({})
  const channels = new Map<string, Channel>()
  let activeSession = ""
  let refreshTimer: ReturnType<typeof setTimeout> | undefined

  function client() {
    return useConnectionStore().client
  }

  /** Attaches the session (once) and loads the centre's history. */
  function open(sessionId: string): void {
    if (channels.has(sessionId)) return
    const stored = useSessionsStore().byId.get(sessionId)
    const view = shallowReactive<SessionView>({
      sessionId,
      defaultBranchId: ROOT_BRANCH_ID,
      status: "loading",
      error: "",
      rows: [],
      running: stored?.running ?? false,
      stopping: false,
      retry: undefined,
      sessionRunning: stored?.running ?? false,
      approvals: [],
      questions: [],
      methods: [],
      delegationRevision: 0,
      permission: undefined,
      permissionVersion: undefined,
      toolMode: undefined,
      environments: undefined,
      goal: undefined,
      queued: [],
      model: stored?.model,
      lines: [],
      branches: {},
      lastTurnEnd: undefined,
      earlier: false, loadingEarlier: false, historyError: undefined,
    })
    const channel: Channel = {
      view,
      defaultBranchThrough: 0,
      moving: undefined,
      main: stream(),
      inherited: undefined,
      branches: new Map(),
      lines: new Lines(),
      states: new Map(),
      thinkingWires: new Map(),
      moves: 0,
      statusSeq: 0,
      directoryRead: false,
      retrying: undefined,
      syncing: false,
      queued: [],
      historyQueue: [],
      historyTask: undefined,
      goalTask: undefined, goalLines: [],
      publishTimer: undefined,
    }
    channels.set(sessionId, channel)
    views[sessionId] = view
    void sync(channel)
  }

  /**
   * Reattach and replace opened transcripts with bounded windows. The Session in
   * view reads first, and the rest three at a time: one connection serves them
   * all, and a tab that has opened many Sessions must not meet its limit.
   */
  async function resync(): Promise<void> {
    const open = [...channels.values()].filter(channel => channel.view.status !== "closed")
    const viewing = open.findIndex(channel => channel.view.sessionId === activeSession)
    if (viewing > 0) open.unshift(...open.splice(viewing, 1))
    const first = open[0]
    const rest = open.slice(1)
    const worker = async () => {
      for (let next = rest.shift(); next !== undefined; next = rest.shift()) await sync(next)
    }
    await Promise.all([...(first === undefined ? [] : [sync(first)]),
      ...Array.from({ length: Math.min(3, rest.length) }, worker)])
  }

  /** Names the Session the page shows, which a reconnect reads first. */
  function markActive(sessionId: string): void {
    activeSession = sessionId
  }

  async function sync(channel: Channel): Promise<void> {
    if (channel.syncing) return
    const { view } = channel
    // A retry already reads the centre: this fuller read waits for it and then
    // supersedes it, so the two never read the same line beside each other.
    // Waiting before the reset leaves what arrives meanwhile to `receive`, so a
    // `session.closed` that ends the Session is not reset away here.
    if (channel.retrying !== undefined) await channel.retrying
    if (channel.syncing || closed(view)) return
    const move = ++channel.moves
    channel.syncing = true
    setStatus(channel, "loading")
    if (channel.historyTask !== undefined) await channel.historyTask
    channel.states.clear()
    channel.thinkingWires.clear()
    view.approvals = []
    channel.directoryRead = false
    channel.main.syncing = true
    channel.main.done = false
    channel.main.error = ""
    // The stream's queued events are kept: `loadHistory` drops the ones the
    // window it installs already covers, so the events a retry buffered while it
    // held the stream replay after this read instead of being dropped here.
    channel.main.progress = undefined
    for (const [id, branch] of channel.branches) {
      branch.syncing = branch.opened
      branch.done = false
      branch.error = ""
      branch.queued = []
      branch.progress = undefined
      if (branch.opened && !channel.historyQueue.includes(id)) channel.historyQueue.push(id)
    }
    try {
      const model = await client().call("session.attach", { sessionId: view.sessionId, ...((useConnectionStore().supports("session.history.display") && useConnectionStore().supports("session.history.detail")) ? { display: true } : {}) }, readAttached)
      if (!useConnectionStore().supports("session.history.latestTurn")) throw new ProtocolError("This server does not support bounded conversation history")
      view.methods = await sessionMethods(view.sessionId)
      for (const required of ["session.input.pending", "session.question.pending", "session.turn.get"]) {
        if (!view.methods.includes(required)) throw new ProtocolError(`This Session does not provide ${required}`)
      }
      const directory = await client().call("session.branches", { sessionId: view.sessionId }, readBranches)
      channel.lines.directory(directory.branches)
      // The centre is the default branch the directory reports: a resync that
      // discovers a move hands the stream over once, as a local move does. An
      // answer read before a move was accepted describes the centre that move
      // replaced, so that move's own handover stands.
      if (channel.moves === move) {
        const root = directory.branches.find(({ branchId }) => branchId === ROOT_BRANCH_ID)
        if (root !== undefined) channel.defaultBranchThrough = Math.max(channel.defaultBranchThrough, root.head)
        if (directory.defaultBranchId !== view.defaultBranchId) centre(channel, directory.defaultBranchId)
      }
      for (const entry of directory.branches) {
        if (entry.branchId === view.defaultBranchId) continue
        const branch = ensureBranch(channel, entry.branchId)
        if (!branch.opened) {
          const asks = await pendingQuestions(channel, entry.branchId, entry.head)
          branch.projection = new Projection()
          branch.projection.restoreControls([], asks, entry.head)
        }
      }
      // The directory counts as read once its lines' pending questions are in: a
      // retry that finds it unread repeats the attach, which is how a reconnect
      // that failed before this point gets its attachment back.
      channel.directoryRead = true
      const centreId = view.defaultBranchId
      const target = channel.main
      const main = await ownHistory(channel, centreId, () => channel.moves === move && !closed(view))
      if (channel.main !== target || main === "stale") return
      if (main !== "ok") {
        if (main === "failed" && view.status !== "closed") {
          setStatus(channel, "failed")
          view.error = channel.main.error
        }
        return
      }
      // The reply's model is the root's (design §14): a centre on a line keeps
      // the model its own line adopted.
      const shown = ensureBranch(channel, centreId)
      if (centreId === ROOT_BRANCH_ID) shown.projection.model = model
      try {
        await adoptModel(channel, centreId, shown)
      } catch {
        // The model is the centre line's own read: a failure leaves it unset, not the page failed.
      }
      if (!(await refreshGoal(channel))) return
      if (view.status === "failed") return
      channel.syncing = false
      drainQueued(channel)
      // The policy read is out while the page is the loading one this sync
      // installed. A goal event that arrives meanwhile and fails owns the page:
      // neither this read's result nor a ready page may take it back.
      if (view.status === "loading" && channel.main === target) {
        const [policy, envs] = await Promise.all([
          sessionPermission(view.sessionId, centreId),
          sessionEnvironments(view.sessionId, view.methods),
        ])
        if (view.status === "loading" && channel.main === target) {
          showPermission(view, centreId, policy)
          if (envs !== undefined) view.environments = envs
          setStatus(channel, "ready")
          view.error = ""
        }
      }
    } catch (error) {
      if (error instanceof RpcError && error.appError === "session_closed") setStatus(channel, "closed")
      else if (channel.moves === move && !closed(view) && !(error instanceof ConnectionLost)) {
        setStatus(channel, "failed")
        view.error = error instanceof Error ? error.message : String(error)
      }
    } finally {
      channel.syncing = false
      channel.main.syncing = !channel.main.done || channel.main.error !== ""
      drainQueued(channel)
      publish(channel)
      if (view.status === "ready") pumpHistory(channel)
    }
  }

  /**
   * Reads the accepted centre again after a failure, from the page that shows
   * it: the line is read as `sync` reads it, never moved again, and the live
   * events buffered on its stream stay buffered for that read. A Session whose
   * directory read did not finish has no centre to read: the retry repeats the
   * whole attach instead, which is what an unread directory of a reconnect
   * needs. A Session that closes while a read is out stays closed, as it does
   * in `sync` and `setDefaultBranch`, and a failure that a read of this line
   * publishes while the retry is out stands: the policy read and the ready page
   * are written only while no status landed since the retry started.
   */
  async function readCentre(channel: Channel): Promise<void> {
    const { view } = channel
    if (!channel.directoryRead) {
      await sync(channel)
      return
    }
    const move = channel.moves
    const centre = view.defaultBranchId
    const statusAt = channel.statusSeq
    try {
      const loaded = await ownHistory(channel, centre, () => channel.moves === move && !closed(view))
      // A later move owns the centre, and its own reads decide what it shows.
      if (channel.moves !== move || channel.statusSeq !== statusAt || closed(view) || loaded === "stale") return
      if (loaded !== "ok") {
        if (loaded === "failed" && view.status !== "closed") {
          setStatus(channel, "failed")
          view.error = channel.main.error
        }
        return
      }
      await adoptModel(channel, centre, channel.main).catch(() => undefined)
      if (channel.moves !== move || view.defaultBranchId !== centre || channel.statusSeq !== statusAt || closed(view)) return
      publish(channel)
      const refreshed = await refreshGoal(channel, centre)
      if (channel.moves !== move || view.defaultBranchId !== centre || channel.statusSeq !== statusAt || closed(view) || !refreshed) return
      const policy = await sessionPermission(view.sessionId, centre)
      if (channel.moves !== move || view.defaultBranchId !== centre || channel.statusSeq !== statusAt || closed(view)) return
      showPermission(view, centre, policy)
      setStatus(channel, "ready")
      view.error = ""
      // The centre's events that arrived while these reads were out waited on
      // the failed page's stream, which applies nothing: the guarded success
      // resumes its consumer, so a reply that landed in that interval shows in
      // order without another event or a resync. A failure belongs to the
      // stream this consumer started on: a move, a reload or a close since then
      // leaves the replacement to the reads of its own line.
      const stream = channel.main
      const projection = stream.projection
      void consumeLive(channel, centre).catch(error => {
        if (channel.main !== stream || stream.projection !== projection || !stream.done) return
        failLive(channel, centre, stream, error)
      })
      publish(channel)
      pumpHistory(channel)
    } catch (error) {
      if (error instanceof RpcError && error.appError === "session_closed") setStatus(channel, "closed")
      else if (!(error instanceof ConnectionLost)) {
        setStatus(channel, "failed")
        view.error = error instanceof Error ? error.message : String(error)
      }
    }
  }

  /** Retries the centre's reads from the failed page; one retry runs at a time. */
  function retryCentre(sessionId: string): void {
    const channel = channels.get(sessionId)
    if (channel === undefined || channel.view.status !== "failed" || channel.retrying !== undefined) return
    channel.view.retryingCentre = true
    channel.retrying = readCentre(channel).catch(() => undefined).finally(() => {
      channel.retrying = undefined
      delete channel.view.retryingCentre
    })
  }

  function receive(notification: Notification): void {
    if (notification.method === "ui.extensions.changed"
      || notification.method === "session.attention.changed"
      || notification.method === "session.attention.reset") return
    const sessionId = notification.method === "session.model.progress"
      ? notification.progress.sessionId
      : notification.method === "approval.request" ? notification.request.sessionId : notification.sessionId
    const channel = channels.get(sessionId)
    if (channel === undefined) return
    if (notification.method === "session.model.progress") {
      const branchId = notification.progress.branchId
      let decoder = channel.thinkingWires.get(branchId)
      if (decoder === undefined) {
        decoder = new ThinkingDeltaDecoder()
        channel.thinkingWires.set(branchId, decoder)
      }
      const progress = decoder.resolve(notification.progress)
      if (decoder.empty) channel.thinkingWires.delete(branchId)
      notification = { method: "session.model.progress", progress }
    }
    if (channel.syncing) {
      channel.queued.push(notification)
      return
    }
    applyNotification(channel, notification)
  }

  function drainQueued(channel: Channel): void {
    const queued = channel.queued
    channel.queued = []
    for (const notification of queued) applyNotification(channel, notification)
  }

  function applyNotification(channel: Channel, notification: Notification): void {
    const view = channel.view
    switch (notification.method) {
      case "session.event":
      case "session.display": {
        const branchId = notification.branchId
        const { content, sequence } = notification.event
        if (content.kind === "delegation-changed") {
          view.delegationRevision++
          if (content.delivered) refreshDirectorySoon()
        }
        if (branchId === ROOT_BRANCH_ID && content.kind === "branch-default" && sequence > channel.defaultBranchThrough) {
          channel.defaultBranchThrough = sequence
          refreshDirectorySoon()
          if (!closed(view)) void followDefault(channel, content.branchId)
        }
        const stream = ensureBranch(channel, branchId)
        if (stream.syncing) {
          channel.lines.apply(branchId, notification.event)
          stream.queued.push({ kind: "event", event: notification.event })
        } else if (!stream.opened) {
          applyEvent(channel, branchId, notification.event)
        } else {
          stream.queued.push({ kind: "event", event: notification.event })
          // A failed centre is replaced by the retry's window: its events wait
          // there instead of being applied to a transcript that read replaces.
          // A side line's tab is not part of that read, so it keeps applying.
          if (!(branchId === view.defaultBranchId && view.status === "failed")) void consumeLive(channel, branchId).catch(error => failLive(channel, branchId, stream, error))
        }
        break
      }
      case "session.model.progress": {
        const branchId = notification.progress.branchId
        const stream = ensureBranch(channel, branchId)
        // An unopened line's tab is not reading it: its transient progress is
        // not cached for a later open.
        if (!stream.opened) break
        if (stream.syncing || stream.liveTask !== undefined || stream.queued.length > 0 || (branchId === view.defaultBranchId && view.status === "failed")) {
          queueProgress(stream, notification.progress)
          break
        }
        stream.progress = notification.progress
        stream.projection.progress(notification.progress)
        changed(channel)
        break
      }
      case "session.state": {
        if (notification.branchId === view.defaultBranchId) {
          if (view.running && !notification.running) refreshDirectorySoon()
        }
        const branch = ensureBranch(channel, notification.branchId)
        if (!notification.running && stateOf(channel, notification.branchId).running) branch.context.stale = true
        channel.states.set(notification.branchId, { running: notification.running, stopping: notification.stopping })
        channel.lines.setRunning(notification.branchId, notification.running)
        const running = anyRunning(channel)
        view.running = stateOf(channel, view.defaultBranchId).running
        view.stopping = stateOf(channel, view.defaultBranchId).stopping
        view.sessionRunning = running
        useSessionsStore().setRunning(view.sessionId, running)
        changed(channel)
        break
      }
      case "approval.request":
        if (!view.approvals.some((approval) => approval.requestId === notification.request.requestId && approval.branchId === notification.request.branchId)) {
          view.approvals = [...view.approvals, notification.request]
        }
        break
      case "approval.resolved":
      case "approval.cancelled":
        if (view.approvals.some((approval) => approval.branchId === notification.branchId && approval.requestId === notification.requestId)) removeApproval(view, notification.branchId, notification.requestId)
        break
      case "memberApprovalEnded": {
        const ended = view.approvals.filter((approval) => approval.branchId === notification.branchId && approval.call.name === "member_approval_allow" && approval.call.input.approvalId === notification.approvalId)
        for (const approval of ended) {
          removeApproval(view, approval.branchId, approval.requestId)
          void respond(view.sessionId, approval, "deny").catch(() => {})
        }
        break
      }
      case "session.environments":
        view.environments = notification.data
        break
      case "session.closed":
        clearTimeout(channel.publishTimer)
        channel.publishTimer = undefined
        channel.states.clear()
        channel.queued = []
        dropUploadedPastes(notification.sessionId)
        setStatus(channel, "closed")
        view.running = false
        view.stopping = false
        view.sessionRunning = false
        view.approvals = []
        view.questions = []
        useSessionsStore().forget(view.sessionId)
        useUiStore().resetSessionTabs(view.sessionId)
        break
    }
  }

  function applyEvent(channel: Channel, branchId: string, event: SessionEvent): void {
    channel.lines.apply(branchId, event)
    const stream = ensureBranch(channel, branchId)
    if (!stream.opened) {
      stream.projection.applyControl(event)
      changed(channel)
      return
    }
    if (!stream.projection.apply(event)) return
    const applied = event.content
    if (applied.kind === "input-consumed") stream.consumed.add(applied.inputId)
    if (applied.kind === "turn-end" || applied.kind === "model-end") stream.context.stale = true
    if (applied.kind === "context-configured" || applied.kind === "context-compacted") {
      stream.context.stale = true
      stream.context.reading = undefined
    }
    if (applied.kind === "turn-end" || ((applied.kind === "model-end" || applied.kind === "tool-use-start" || applied.kind === "tool-use") && applied.requestId === stream.progress?.requestId)) stream.progress = undefined
    if (event.content.kind === "branch-create") ensureBranch(channel, event.content.branchId)
    if (branchId === channel.view.defaultBranchId && event.content.kind === "permission-changed") {
      showPermission(channel.view, branchId, { policy: event.content.policy, version: event.sequence })
    }
    if (branchId === channel.view.defaultBranchId && (applied.kind === "input-deleted" || ((applied.kind === "input" || applied.kind === "source-input") && applied.blocks.some(block => block.key?.startsWith("goal:"))))) void refreshGoal(channel)
    changed(channel)
  }

  async function hydrateTools(channel: Channel, branchId: string, projection: Projection, event: SessionEvent, stream?: BranchStream, hydrated: ToolRow[] = []): Promise<void> {
    if (event.parentCallId !== undefined) return
    const content = event.content
    if (content.kind !== "tool-completed" && content.kind !== "tool-result") return
    const results = content.kind === "tool-result" ? content.results : [{ callId: content.callId, result: content.result }]
    for (const result of results) {
      if (projection.rows.some(row => row.kind === "tool" && row.callId === result.callId)) continue
      const call = await client().call("session.tool.get", { sessionId: channel.view.sessionId, branchId, requestId: content.requestId, callId: result.callId, through: event.sequence }, readTool)
      if (stream !== undefined && (stream.syncing || stream.projection !== projection)) return
      if (call === undefined) continue
      const row: ToolRow = { kind: "tool", key: `tool-${call.callId}`, callId: call.callId, name: call.name, input: call.input, pending: false, result: result.result, ...(call.mcp === undefined ? {} : { mcp: call.mcp }) }
      projection.rows.push(row)
      hydrated.push(row)
    }
  }

  /** Holds a progress notice after an earlier one for the same request, keeping arrival order. */
  function queueProgress(stream: BranchStream, progress: ModelProgress): void {
    const last = stream.queued[stream.queued.length - 1]
    if (last?.kind === "progress" && last.progress.requestId === progress.requestId) last.progress = progress
    else stream.queued.push({ kind: "progress", progress })
  }

  /**
   * A stream that failed stops the line it reads. The centre says so and offers
   * `retryCentre`; a side line says so on its own tab. A closed Session or a
   * lost connection is not a failed read: both replace the stream themselves.
   */
  function failLive(channel: Channel, branchId: string, branch: BranchStream, error: unknown): void {
    if (error instanceof ConnectionLost || (error instanceof RpcError && error.appError === "session_closed")) return
    const view = channel.view
    const centred = branchId === view.defaultBranchId
    if ((centred ? channel.main : channel.branches.get(branchId)) !== branch) return
    const message = error instanceof Error ? error.message : String(error)
    branch.error = message
    branch.syncing = true
    if (centred && !closed(view)) {
      setStatus(channel, "failed")
      view.error = message
    }
    changed(channel)
  }

  function consumeLive(channel: Channel, branchId: string): Promise<void> {
    const branch = ensureBranch(channel, branchId)
    if (branch.liveTask !== undefined) return branch.liveTask
    const projection = branch.projection
    branch.liveTask = (async () => {
      while (!branch.syncing && branch.queued.length > 0) {
        const item = branch.queued[0]!
        if (item.kind === "progress") {
          branch.queued.shift()
          branch.progress = item.progress
          projection.progress(item.progress)
          continue
        }
        const event = item.event
        if (event.sequence > projection.cursor) await hydrateTools(channel, branchId, projection, event, branch)
        if (branch.projection !== projection || branch.syncing) return
        branch.queued.shift()
        applyEvent(channel, branchId, event)
      }
    })().then(() => {
      branch.liveTask = undefined
      if (!branch.syncing && branch.queued.length > 0) return consumeLive(channel, branchId)
    }, error => {
      branch.liveTask = undefined
      branch.syncing = true
      throw error
    }).finally(() => changed(channel))
    return branch.liveTask
  }

  /**
   * Hands the centre to `branchId`: the line that left the role falls back to
   * an ordinary branch, and the line that took it is the centre itself, not a
   * tab beside it (design §14). A local move and a resync that discovers one
   * both hand the stream over once; a local move hands over the window it read
   * before the call, so the centre and its transcript change in one step.
   */
  function centre(channel: Channel, branchId: string, branch: BranchStream = stream()): void {
    const outgoingId = channel.view.defaultBranchId
    const outgoing = channel.main
    // The policy shown belonged to the line that is no longer the centre; the
    // new line's own read publishes its own (design §14).
    channel.view.permission = undefined
    channel.view.permissionVersion = undefined
    // A failure published for the outgoing line belongs to it: the centre that
    // took its place starts clean, and its own reads report their own (design
    // §14).
    if (channel.view.status === "failed") {
      setStatus(channel, "ready")
      channel.view.error = ""
    }
    channel.view.defaultBranchId = branchId
    useUiStore().followDefault(channel.view.sessionId, branchId)
    channel.branches.delete(branchId)
    branch.opened = true
    channel.main = branch
    channel.inherited = { centre: branch, segments: [], task: undefined, loading: false, error: undefined }
    if (outgoingId !== branchId && outgoing.opened) {
      const suspended = outgoing.liveTask !== undefined
      if (suspended) outgoing.syncing = true
      channel.branches.set(outgoingId, suspended
        ? { ...outgoing, liveTask: undefined, done: false, queued: [] }
        : outgoing)
      if ((suspended || channel.syncing) && !channel.historyQueue.includes(outgoingId)) channel.historyQueue.push(outgoingId)
    }
    publish(channel)
    pumpHistory(channel)
  }

  function ensureBranch(channel: Channel, branchId: string): BranchStream {
    if (branchId === channel.view.defaultBranchId) return channel.main
    let branch = channel.branches.get(branchId)
    if (branch === undefined) {
      branch = stream()
      channel.branches.set(branchId, branch)
      changed(channel)
    }
    return branch
  }

  async function pendingQuestions(channel: Channel, branchId: string, through: number) {
    const asks: ReturnType<Projection["waiting"]>[number][] = []
    let after: unknown
    do {
      const page = await client().call("session.question.pending", { sessionId: channel.view.sessionId, branchId, through, ...(after == null ? {} : { after }) }, readPendingQuestions)
      if (page.branchId !== branchId || page.through !== through) throw new ProtocolError("Question snapshot changed")
      asks.push(...page.asks)
      after = page.next
    } while (after != null)
    return asks
  }

  async function restoreControls(channel: Channel, branchId: string, projection: Projection, through: number, live: () => boolean): Promise<boolean | undefined> {
    if (!live()) return undefined
    const asks = await pendingQuestions(channel, branchId, through)
    if (!live()) return undefined
    const inputs: QueuedInput[] = []
    const applied: string[] = []
    const includeBlockPresence = useConnectionStore().supports("session.input.pending.blockPresence")
    let after: unknown
    do {
      const page = await client().call("session.input.pending", { sessionId: channel.view.sessionId, branchId, through, ...(includeBlockPresence ? { includeBlockPresence } : {}), ...(after == null ? {} : { after }) }, readPendingInputs)
      if (!live()) return undefined
      if (page.branchId !== branchId || page.through !== through) throw new ProtocolError("Input snapshot changed")
      inputs.push(...page.inputs)
      applied.push(...page.applied)
      after = page.next
    } while (after != null)
    projection.restoreControls(inputs, asks, through, applied)
    const turn = await client().call("session.turn.get", { sessionId: channel.view.sessionId, branchId, through }, readTurn)
    if (!live()) return undefined
    if (turn.branchId !== branchId || turn.through !== through) throw new ProtocolError("Turn snapshot changed")
    if (turn.output !== undefined) projection.activeOutput(turn.output)
    if (turn.turn?.ended) projection.lastTurnEnd = Math.max(projection.lastTurnEnd ?? 0, turn.turn.sequence)
    return turn.turn !== undefined && !turn.turn.ended
  }

  /**
   * Reads `branchId`'s goal, which defaults to the centre at the call. The read
   * belongs to the line it names, and a failure belongs to it too: a line that
   * left the centre publishes nothing, and the centre that replaced it keeps
   * the refresh it already asked for. A caller that arrives while a refresh
   * runs queues its own line in that refresh and waits for its result. A failed
   * read answers every caller waiting on that refresh with `false` and leaves
   * the lines still queued behind it for the next call.
   */
  async function refreshGoal(channel: Channel, branchId = channel.view.defaultBranchId): Promise<boolean> {
    if (!channel.view.methods.includes("session.goal.get")) return true
    // A read asked for while `branchId` is the centre belongs to the projection
    // it showed then: a move away and back, or a reload, replaces that
    // projection, and the line's own read decides what the new centre shows.
    const projection = branchId === channel.view.defaultBranchId ? channel.main.projection : undefined
    if (!channel.goalLines.some(entry => entry.line === branchId && entry.projection === projection)) channel.goalLines.push({ line: branchId, projection })
    if (channel.goalTask !== undefined) return channel.goalTask
    channel.goalTask = (async () => {
      try {
        while (channel.goalLines.length > 0) {
          const entry = channel.goalLines.shift()!
          try {
            const goal = await readLineGoal(channel.view.sessionId, entry.line)
            if (channel.view.defaultBranchId !== entry.line || (entry.projection !== undefined && channel.main.projection !== entry.projection)) continue
            channel.main.projection.goal = goal
            changed(channel)
          } catch (error) {
            if (channel.view.defaultBranchId !== entry.line || (entry.projection !== undefined && channel.main.projection !== entry.projection)) continue
            // The Session ending and the connection going away are not failures of
            // this read: a closed page stays closed and a lost connection is the
            // reconnect's to report.
            if (error instanceof RpcError && error.appError === "session_closed") setStatus(channel, "closed")
            else if (channel.view.status !== "closed" && !(error instanceof ConnectionLost)) {
              setStatus(channel, "failed")
              channel.view.error = error instanceof Error ? error.message : String(error)
            }
            return false
          }
        }
        return true
      } finally {
        channel.goalTask = undefined
      }
    })()
    return channel.goalTask
  }

  async function window(channel: Channel, branchId: string, before?: number, through?: number) {
    const connection = useConnectionStore()
    const display = connection.supports("session.history.display") && connection.supports("session.history.detail")
    const tail = display && connection.supports("session.history.display.tail")
    const transcript = display && connection.supports("session.history.display.transcript")
    const entries = tail && transcript && connection.supports("session.history.display.entries")
    const window = new HistoryWindow(before, through, tail, transcript, entries)
    for (;;) {
      const page = await client().call(display ? "session.history.display" : "session.history", window.params(channel.view.sessionId, branchId), display ? readDisplayHistory : readHistory, HISTORY_TIMEOUT_MS)
        .catch((error: unknown) => {
          if (error instanceof ConnectionLost || error instanceof ProtocolError
            || (error instanceof RpcError && error.appError === "session_closed") || !window.abandonProbe()) throw error
        })
      if (page === undefined || window.push(page)) break
    }
    const events = window.take()
    const projection = new Projection()
    const tools: ToolRow[] = []
    for (const event of events) {
      await hydrateTools(channel, branchId, projection, event, undefined, tools)
      projection.apply(event)
    }
    return { window, events, projection, tools }
  }

  /**
   * One line's adopted configuration and its own cutoff, read through
   * `session.model.get`. A server without that read cannot name this line's
   * configuration, and the attach reply's is the root's, so none stands in
   * for it (design §14).
   */
  async function lineConfiguration(channel: Channel, branchId: string, through: number): Promise<AdoptedConfiguration | undefined> {
    if (!useConnectionStore().supports("session.model.get")) return undefined
    const adopted = await client().call("session.model.get", { sessionId: channel.view.sessionId, branchId, through }, readAdoptedConfiguration)
    if (adopted.branchId !== branchId) throw new ProtocolError("Configuration snapshot changed")
    return adopted
  }

  /** Gives a centre the model its own line adopted when its window carried none. */
  async function adoptModel(channel: Channel, branchId: string, branch: BranchStream): Promise<void> {
    if (branch.projection.model !== undefined) return
    const adopted = await lineConfiguration(channel, branchId, branch.through)
    // A live configuration that arrived while the read was in flight is newer.
    if (adopted?.configuration !== undefined && branch.projection.model === undefined) branch.projection.model = adopted.configuration.model
  }

  /**
   * Whether a snapshot taken before the window still describes output: only the
   * request the turn read reports running at the cutoff, or one whose start
   * arrived after it, does. A model or tool step is not an end (`output.rs`).
   */
  function staleProgress(progress: ModelProgress, facts: WindowFacts, started: ReadonlySet<string>): boolean {
    if (progress.requestId === undefined) return facts.turnEnded
    if (started.has(progress.requestId) || progress.requestId === facts.active) return false
    return facts.turnEnded || facts.active !== undefined || facts.seen.has(progress.requestId)
  }

  /** The requests the window holds an event of: each started at or before its cutoff. */
  function seenRequests(events: readonly SessionEvent[]): Set<string> {
    const seen = new Set<string>()
    for (const event of events) if ("requestId" in event.content) seen.add(event.content.requestId)
    return seen
  }

  /**
   * The queued positions whose snapshot a later queued fact already answered.
   * One connection delivered them in this order, so the snapshot was produced
   * before that fact, and only two ends settle it: a turn end, or the request's
   * own model end. A tool step leaves nothing a snapshot before it lacks, since
   * the step commits the text there and the projection drops the thought it
   * never committed.
   */
  function settledSnapshots<T>(items: readonly T[], fact: (item: T) => QueuedFact | undefined): Set<number> {
    const settled = new Set<number>()
    const ended = new Set<string>()
    let turnEnded = false
    for (let index = items.length - 1; index >= 0; index--) {
      const queued = fact(items[index]!)
      if (queued === undefined) continue
      if ("event" in queued) {
        const content = queued.event.content
        if (content.kind === "turn-end") turnEnded = true
        else if (content.kind === "model-end") ended.add(content.requestId)
        continue
      }
      const requestId = queued.progress.requestId
      if (requestId !== undefined && (turnEnded || ended.has(requestId))) settled.add(index)
    }
    return settled
  }

  /**
   * The requests whose queued start is newer than the window's cutoff: the read
   * that returned `through` cannot hold their progress.
   */
  function startedRequests(branch: BranchStream, channel: Channel, branchId: string, through: number): Set<string> {
    const started = new Set<string>()
    const record = (event: SessionEvent) => {
      if (event.sequence > through && event.content.kind === "model-start") started.add(event.content.requestId)
    }
    for (const item of branch.queued) if (item.kind === "event") record(item.event)
    for (const notification of channel.queued) {
      if ((notification.method === "session.event" || notification.method === "session.display") && notification.branchId === branchId) record(notification.event)
    }
    return started
  }

  function consumedIds(events: readonly SessionEvent[]): Set<string> {
    const consumed = new Set<string>()
    for (const event of events) if (event.content.kind === "input-consumed") consumed.add(event.content.inputId)
    return consumed
  }

  function ancestorOf(channel: Channel, branchId: string): { branchId: string; cut: number } | undefined {
    if (branchId === ROOT_BRANCH_ID) return undefined
    const line = channel.lines.views().find(entry => entry.id === branchId)
    if (line?.parentId == null || line.cut === null) return undefined
    return { branchId: line.parentId, cut: line.cut.sequence }
  }

  function inheritedOf(channel: Channel): Inherited | undefined {
    const inherited = channel.inherited
    return inherited !== undefined && inherited.centre === channel.main ? inherited : undefined
  }

  function earlierSource(channel: Channel, inherited: Inherited): { segment?: EarlierSegment; branchId: string; cut: number } | undefined {
    const last = inherited.segments[inherited.segments.length - 1]
    if (last !== undefined && (!last.started || last.before !== undefined)) return { segment: last, branchId: last.branchId, cut: last.cut }
    const seen = new Set<string>()
    let parent = ancestorOf(channel, last?.branchId ?? channel.view.defaultBranchId)
    while (parent !== undefined && parent.cut === 0 && !seen.has(parent.branchId)) {
      seen.add(parent.branchId)
      parent = ancestorOf(channel, parent.branchId)
    }
    return parent
  }

  function inheritedRow(segment: EarlierSegment, row: TimelineRow): TimelineRow {
    const key = `${segment.branchId}:${row.key}`
    if (row.kind === "user") return { ...row, key, line: segment.branchId, settled: true, pending: undefined }
    if (row.kind === "assistant") return { ...row, key, line: segment.branchId, streaming: false }
    if (row.kind === "thinking") return { ...row, key, streaming: false }
    if (row.kind === "error" && row.failure !== undefined) return { ...row, key, failure: { ...row.failure, line: segment.branchId } }
    if (row.kind === "line") return row.failure === undefined ? { ...row, key } : { ...row, key, failure: { ...row.failure, line: segment.branchId } }
    return { ...row, key }
  }

  function consumedInChain(inherited: Inherited): Set<string> {
    const consumed = new Set(inherited.centre.consumed)
    for (const segment of inherited.segments) for (const id of segment.consumed) consumed.add(id)
    return consumed
  }

  function segmentEvent(event: SessionEvent, consumed: ReadonlySet<string>): boolean {
    const content = event.content
    if ((content.kind === "input" || content.kind === "source-input") && !consumed.has(event.id)) return false
    if (content.kind === "input-applied" && !consumed.has(content.inputId)) return false
    return true
  }

  function hydratedAt(segment: EarlierSegment, projection: Projection, event: SessionEvent): ToolRow[] {
    if (event.parentCallId !== undefined) return []
    const content = event.content
    if (content.kind !== "tool-completed" && content.kind !== "tool-result") return []
    const callIds = content.kind === "tool-result" ? content.results.map(result => result.callId) : [content.callId]
    return callIds.flatMap(callId => {
      if (projection.rows.some(row => row.kind === "tool" && row.callId === callId)) return []
      const tool = segment.tools.find(row => row.callId === callId)
      return tool === undefined ? [] : [tool]
    })
  }

  function projectSegment(inherited: Inherited, segment: EarlierSegment): readonly TimelineRow[] {
    const consumed = consumedInChain(inherited)
    const projection = new Projection(true)
    const results = new Map<string, NonNullable<ToolRow["result"]>>()
    for (const event of segment.events) {
      if (!segmentEvent(event, consumed)) continue
      const content = event.content
      if (content.kind === "tool-completed") {
        if (!results.has(content.callId)) results.set(content.callId, content.result)
      } else if (content.kind === "tool-result") {
        for (const result of content.results) if (!results.has(result.callId)) results.set(result.callId, result.result)
      }
      for (const tool of hydratedAt(segment, projection, event)) {
        const result = results.get(tool.callId)
        projection.rows.push({ ...tool, pending: result === undefined, ...(result === undefined ? {} : { result }) })
      }
      projection.apply(event)
    }
    return projection.rows.map(row => inheritedRow(segment, row))
  }

  async function readInherited(channel: Channel, inherited: Inherited): Promise<boolean> {
    const source = earlierSource(channel, inherited)
    if (source === undefined) return false
    let segment = source.segment
    const continued = segment !== undefined
    if (segment === undefined) {
      segment = { branchId: source.branchId, cut: source.cut, events: [], tools: [], consumed: new Set(), before: undefined, started: false, rows: [] }
      inherited.segments = [...inherited.segments, segment]
    }
    const current = segment
    const before = current.started ? current.before : undefined
    const loaded = await window(channel, current.branchId, before, current.cut)
    if (channel.inherited !== inherited || inherited.centre !== channel.main || channels.get(channel.view.sessionId) !== channel || !inherited.segments.includes(current) || closed(channel.view)) return false
    if (current.started ? current.before !== before : current.started) return false
    if (loaded.events.length > 0) current.events = [...loaded.events, ...current.events]
    for (const tool of loaded.tools) if (!current.tools.some(entry => entry.callId === tool.callId)) current.tools = [...current.tools, tool]
    for (const id of consumedIds(loaded.events)) current.consumed.add(id)
    current.started = true
    current.before = loaded.window.before
    current.rows = projectSegment(inherited, current)
    return !continued || before !== current.before || loaded.events.length > 0
  }

  function advanceInherited(channel: Channel, inherited: Inherited): Promise<boolean> {
    if (channel.inherited !== inherited || inherited.centre !== channel.main || closed(channel.view)) return Promise.resolve(false)
    if (inherited.task !== undefined) return inherited.task
    inherited.task = (async () => {
      inherited.loading = true
      inherited.error = undefined
      publish(channel)
      try {
        return await readInherited(channel, inherited)
      } catch (error) {
        if (channel.inherited === inherited && inherited.centre === channel.main && !closed(channel.view)) {
          inherited.error = {
            message: error instanceof Error ? error.message : String(error), at: Date.now(),
            code: error instanceof RpcError ? error.appError : undefined,
          }
        }
        return false
      } finally {
        inherited.task = undefined
        if (channel.inherited === inherited && inherited.centre === channel.main && !closed(channel.view)) {
          inherited.loading = false
          publish(channel)
        }
      }
    })()
    return inherited.task
  }

  function visibleRows(inherited: Inherited): number {
    let count = 0
    const visible = (row: TimelineRow) => row.kind !== "turn-start" && row.kind !== "turn-end"
    for (const segment of inherited.segments) count += segment.rows.filter(visible).length
    for (const row of inherited.centre.projection.rows) if (visible(row)) count++
    return count
  }

  async function fillInherited(channel: Channel, inherited: Inherited): Promise<void> {
    for (let attempt = 0; attempt < EARLIER_CONTINUATION_LIMIT; attempt++) {
      if (channel.inherited !== inherited || inherited.centre !== channel.main || channel.main.before !== undefined || closed(channel.view)) return
      if (visibleRows(inherited) >= FIRST_SCREEN_ROWS) return
      if (!(await advanceInherited(channel, inherited))) return
    }
  }

  function ownHistory(channel: Channel, branchId: string, active: () => boolean): Promise<LoadResult> {
    const branch = ensureBranch(channel, branchId)
    return (async (): Promise<LoadResult> => {
      let loaded = await loadHistory(channel, branchId)
      while (loaded === "stale" && branch.readTask !== undefined) {
        loaded = await branch.readTask
        if (!active()) return "stale"
      }
      return loaded
    })()
  }

  function loadHistory(channel: Channel, branchId: string): Promise<LoadResult> {
    const branch = ensureBranch(channel, branchId)
    const read = ++branch.reads
    branch.opened = true
    branch.syncing = true
    branch.error = ""
    branch.done = false
    if (branch === channel.main) channel.inherited = undefined
    const task = (async (): Promise<LoadResult> => {
      for (let attempt = 0; ; attempt++) {
        try {
          const loaded = await window(channel, branchId)
          if (branch.reads !== read) return "stale"
          // A progress notice from that interval has no sequence of its own: the
          // window's facts, and the queue's own order, decide whether it still
          // describes anything.
          const through = loaded.window.through!
          const running = await restoreControls(channel, branchId, loaded.projection, through, () => branch.reads === read)
          if (running === undefined || branch.reads !== read) return "stale"
          if (branchId !== ROOT_BRANCH_ID) {
            const detail = await client().call("session.branch.get", { sessionId: channel.view.sessionId, branchId }, readBranchDetail)
            if (branch.reads !== read) return "stale"
            channel.lines.detail(detail)
          }
          await branch.liveTask?.catch(() => {})
          if (branch.reads !== read) return "stale"
          applyLineEvents(channel, branchId, loaded.events)
          loaded.projection.cursor = through
          branch.projection = loaded.projection
          branch.consumed = consumedIds(loaded.events)
          branch.context.stale = true
          branch.context.reading = undefined
          branch.before = loaded.window.before
          branch.through = through
          branch.loadingEarlier = false
          branch.historyError = undefined
          if (!channel.states.has(branchId)) channel.states.set(branchId, { running, stopping: false })
          channel.lines.setRunning(branchId, channel.states.get(branchId)!.running)
          const facts: WindowFacts = { turnEnded: loaded.projection.lastTurnEnd !== undefined, active: loaded.projection.activeRequestId(), seen: seenRequests(loaded.events) }
          const started = startedRequests(branch, channel, branchId, through)
          if (branch.progress !== undefined && staleProgress(branch.progress, facts, started)) branch.progress = undefined
          const queuedSettled = settledSnapshots(branch.queued, item => item.kind === "event" ? { event: item.event } : { progress: item.progress })
          branch.queued = branch.queued.filter((item, index) => !queuedSettled.has(index)
            && (item.kind === "event" ? item.event.sequence > through : !staleProgress(item.progress, facts, started)))
          const notifiedSettled = settledSnapshots(channel.queued, notification =>
            notification.method === "session.model.progress" && notification.progress.branchId === branchId ? { progress: notification.progress }
              : (notification.method === "session.event" || notification.method === "session.display") && notification.branchId === branchId ? { event: notification.event }
                : undefined)
          channel.queued = channel.queued.filter((notification, index) => !notifiedSettled.has(index)
            && (notification.method !== "session.model.progress" || notification.progress.branchId !== branchId || !staleProgress(notification.progress, facts, started)))
          branch.syncing = false
          await consumeLive(channel, branchId)
          if (branch.reads !== read) return "stale"
          branch.done = true
          if (branch === channel.main) {
            const inherited: Inherited = { centre: branch, segments: [], task: undefined, loading: false, error: undefined }
            channel.inherited = inherited
            void fillInherited(channel, inherited)
          }
          changed(channel)
          return "ok"
        } catch (error) {
          if (branch.reads !== read) return "stale"
          if (branchId !== ROOT_BRANCH_ID && attempt < 10 && transientBranch(error)) {
            await new Promise(resolve => setTimeout(resolve, 100))
            if (branch.reads !== read) return "stale"
            continue
          }
          if (error instanceof ConnectionLost) return "lost"
          branch.done = true
          branch.syncing = true
          branch.error = error instanceof Error ? error.message : String(error)
          if (error instanceof RpcError && error.appError === "session_closed") setStatus(channel, "closed")
          changed(channel)
          return "failed"
        }
      }
    })()
    branch.readTask = task
    return task
  }

  /** True when the history boundary advanced (even if the page had no visible rows). */
  async function loadEarlier(sessionId: string, branchId: string): Promise<boolean> {
    const channel = channels.get(sessionId)
    if (channel === undefined) return false
    const branch = ensureBranch(channel, branchId)
    if (branch.loadingEarlier || branch.syncing) return false
    if (branch.before === undefined) {
      const inherited = branch === channel.main ? inheritedOf(channel) : undefined
      if (inherited === undefined || earlierSource(channel, inherited) === undefined) return false
      const advanced = await advanceInherited(channel, inherited)
      return advanced && channel.inherited === inherited && channel.main === branch
    }
    branch.loadingEarlier = true
    branch.historyError = undefined
    const before = branch.before
    const projection = branch.projection
    publish(channel)
    try {
      const loaded = await window(channel, branchId, before, branch.through)
      if (branch.projection !== projection) return false
      applyLineEvents(channel, branchId, loaded.events)
      for (const id of consumedIds(loaded.events)) branch.consumed.add(id)
      projection.prepend(loaded.projection, `before-${before}`)
      branch.before = loaded.window.before
      return branch.before !== before
    } catch (error) {
      if (branch.projection === projection) branch.historyError = {
        message: error instanceof Error ? error.message : String(error), at: Date.now(),
        code: error instanceof RpcError ? error.appError : undefined,
      }
      return false
    } finally {
      if (branch.projection === projection) branch.loadingEarlier = false
      publish(channel)
    }
  }

  /** A line is published just after `branch/create`; its first history read can lose the race. */
  function transientBranch(error: unknown): boolean {
    return error instanceof RpcError
      && (error.appError === "branch_missing" || error.appError === "unknown_branch" || error.message.startsWith("unknown branch"))
  }

  function applyLineEvents(channel: Channel, branchId: string, events: readonly SessionEvent[]): void {
    for (const event of events) {
      if (event.content.kind === "branch-create" || event.content.kind === "branch-create-failed") {
        channel.lines.apply(branchId, event)
      }
    }
  }

  function pumpHistory(channel: Channel): void {
    if (channel.historyTask !== undefined || channel.syncing || channel.historyQueue.length === 0) return
    channel.historyTask = (async () => {
      while (!channel.syncing && channel.historyQueue.length > 0) {
        const branchId = channel.historyQueue.shift()!
        const branch = channel.branches.get(branchId)
        if (branch === undefined) continue
        if (await loadHistory(channel, branchId) === "ok") {
          await adoptModel(channel, branchId, branch).catch(() => undefined)
        }
      }
    })().finally(() => {
      channel.historyTask = undefined
      publish(channel)
    })
  }

  function retryLine(sessionId: string, branchId: string): void {
    const channel = channels.get(sessionId)
    if (channel === undefined) return
    const branch = channel.branches.get(branchId)
    if (branch === undefined || branch.error === "") return
    branch.error = ""
    branch.done = false
    branch.syncing = true
    if (!channel.historyQueue.includes(branchId)) channel.historyQueue.push(branchId)
    publish(channel)
    pumpHistory(channel)
  }

  function stateOf(channel: Channel, branchId: string): { running: boolean; stopping: boolean } {
    return channel.states.get(branchId) ?? idleState()
  }

  function anyRunning(channel: Channel): boolean {
    const ended = new Set(channel.lines.views().filter(line => line.state.kind.startsWith("ended") || line.state.kind === "creation-failed").map(line => line.id))
    return [...channel.states].some(([id, state]) => !ended.has(id) && (state.running || state.stopping))
  }

  function changed(channel: Channel): void {
    channel.publishTimer ??= setTimeout(() => publish(channel), PUBLISH_INTERVAL_MS)
  }

  function publish(channel: Channel): void {
    clearTimeout(channel.publishTimer)
    channel.publishTimer = undefined
    const view = channel.view
    const centre = stateOf(channel, view.defaultBranchId)
    const inherited = inheritedOf(channel)
    view.rows = inherited === undefined || inherited.segments.length === 0
      ? channel.main.projection.rows.slice()
      : [...inherited.segments].reverse().flatMap(segment => segment.rows).concat(channel.main.projection.rows)
    view.lastTurnEnd = channel.main.projection.lastTurnEnd
    view.contextUsage = contextReading(channel, view.defaultBranchId, channel.main)
    view.earlier = channel.main.error === "" && (channel.main.before !== undefined || (inherited !== undefined && earlierSource(channel, inherited) !== undefined))
    view.loadingEarlier = channel.main.before !== undefined ? channel.main.loadingEarlier : inherited?.loading ?? false
    view.historyError = channel.main.historyError ?? inherited?.error
    view.running = centre.running
    view.stopping = centre.stopping
    view.retry = channel.main.progress?.retry
    view.sessionRunning = anyRunning(channel)
    view.model = channel.main.projection.model ?? (view.defaultBranchId === ROOT_BRANCH_ID ? useSessionsStore().byId.get(view.sessionId)?.model : undefined)
    view.lines = channel.lines.views()
    view.goal = channel.main.projection.goal
    view.queued = channel.main.projection.queued()
    view.questions = [
      ...channel.main.projection.waiting().map((ask) => ({ branchId: view.defaultBranchId, ...ask })),
      ...[...channel.branches].flatMap(([id, branch]) => branch.projection.waiting().map((ask) => ({ branchId: id, ...ask }))),
    ]
    const branches: Record<string, BranchView> = {}
    for (const [id, branch] of channel.branches) {
      const state = stateOf(channel, id)
      branches[id] = {
        rows: branch.projection.rows.slice(),
        model: branch.projection.model,
        queued: branch.projection.queued(),
        running: state.running,
        stopping: state.stopping,
        status: branch.error !== "" ? "failed" : branch.done ? "ready" : "loading",
        error: branch.error,
        retry: branch.progress?.retry,
        lastTurnEnd: branch.projection.lastTurnEnd,
        contextUsage: contextReading(channel, id, branch),
        earlier: branch.before !== undefined, loadingEarlier: branch.loadingEarlier, historyError: branch.historyError,
      }
    }
    view.branches = branches
  }

  /** A finished turn changes the directory's preview and activity time. */
  function refreshDirectorySoon(): void {
    clearTimeout(refreshTimer)
    refreshTimer = setTimeout(() => void useSessionsStore().refresh(), 500)
  }

  function removeApproval(view: SessionView, branchId: string, requestId: string): void {
    view.approvals = view.approvals.filter((approval) => approval.branchId !== branchId || approval.requestId !== requestId)
  }

  function ensureLine(sessionId: string, branchId: string): void {
    const channel = channels.get(sessionId)
    if (channel === undefined || branchId === channel.view.defaultBranchId) return
    if (branchId !== ROOT_BRANCH_ID && !channel.lines.has(branchId)) return
    const branch = ensureBranch(channel, branchId)
    if (!branch.opened) {
      branch.opened = true
      branch.syncing = true
      if (!channel.historyQueue.includes(branchId)) channel.historyQueue.push(branchId)
      pumpHistory(channel)
    }
    publish(channel)
  }

  const uploadedImages = new WeakMap<File, Map<string, ReturnType<typeof readUploadedImage>>>()
  const uploadedFiles = new WeakMap<File, { sessionId: string; file: ReturnType<typeof readUploadedFile> }>()
  const uploadedPastes = new Map<string, { submissionId: string; files: Map<number, ReturnType<typeof readUploadedFile>> }>()
  const pendingCreationKeys = new Map<string, string>()

  function dropUploadedPastes(sessionId: string): void {
    const prefix = `${sessionId}\0`
    for (const key of uploadedPastes.keys()) {
      if (key.startsWith(prefix)) uploadedPastes.delete(key)
    }
  }

  function forget(sessionId: string): void {
    const channel = channels.get(sessionId)
    if (channel !== undefined) {
      clearTimeout(channel.publishTimer)
      channel.publishTimer = undefined
      channels.delete(sessionId)
    }
    delete views[sessionId]
    dropUploadedPastes(sessionId)
    const prefix = `${sessionId}\0`
    for (const key of pendingCreationKeys.keys()) {
      if (key.startsWith(prefix)) pendingCreationKeys.delete(key)
    }
  }


/** The server's own reason for a refused upload, when the reply carries one. */
function uploadReason(body: string): string {
  try {
    const value: unknown = JSON.parse(body)
    if (typeof value !== "object" || value === null) return ""
    const record = value as Record<string, unknown>
    const error = typeof record.error === "object" && record.error !== null ? record.error as Record<string, unknown> : undefined
    const message = typeof error?.message === "string" ? error.message : typeof record.error === "string" ? record.error : typeof record.message === "string" ? record.message : ""
    return message.trim() === "" ? "" : `: ${message.trim()}`
  } catch {
    return ""
  }
}
  async function upload(sessionId: string, file: Blob, name: string, image: boolean, progress?: (percent: number) => void): Promise<unknown> {
    const form = new FormData()
    form.append("file", file, name)
    return new Promise((resolve, reject) => {
      const request = new XMLHttpRequest()
      request.open("POST", `/api/sessions/${encodeURIComponent(sessionId)}/files${image ? "?image=true" : ""}`)
      request.timeout = 125_000
      request.upload.onprogress = (event) => {
        if (event.lengthComputable) progress?.(Math.floor(event.loaded * 100 / event.total))
      }
      request.onerror = () => reject(new Error("Attachment upload failed"))
      request.ontimeout = () => reject(new Error("Attachment upload timed out"))
      request.onabort = () => reject(new Error("Attachment upload cancelled"))
      request.onload = () => {
        if (request.status < 200 || request.status >= 300) {
          reject(new Error(`Attachment upload failed (${request.status})${uploadReason(request.responseText)}`))
          return
        }
        try { resolve(JSON.parse(request.responseText)) }
        catch (error) { reject(error) }
      }
      request.send(form)
    })
  }

  async function submit(sessionId: string, branchId: string, text: string, attachments: DraftAttachments = { images: [], pastes: [] }, mode: SubmitMode = "queue", submissionId: string = randomId()): Promise<string> {
    let body = text
    const total = attachments.pastes.length + attachments.images.length + (attachments.files?.length ?? 0)
    let completed = 0
    const progress = (percent: number) => attachments.onProgress?.(Math.floor((completed * 100 + percent) / total))
    const supportsSources = views[sessionId]?.methods.includes("session.sources") === true
    const pasteScope = `${sessionId}\0${branchId}`
    let pasteRetry: { submissionId: string; files: Map<number, ReturnType<typeof readUploadedFile>> } | undefined
    if (attachments.pastes.length === 0) {
      uploadedPastes.delete(pasteScope)
    } else {
      pasteRetry = uploadedPastes.get(pasteScope)
      if (pasteRetry?.submissionId !== submissionId) {
        pasteRetry = { submissionId, files: new Map() }
        uploadedPastes.set(pasteScope, pasteRetry)
      }
    }
    const pastes: AttachmentBlock[] = []
    for (const [index, paste] of attachments.pastes.entries()) {
      let file = pasteRetry?.files.get(index)
      if (file === undefined) {
        file = readUploadedFile(await upload(sessionId, new Blob([paste], { type: "text/plain" }), "paste.txt", false, progress))
        pasteRetry?.files.set(index, file)
      }
      progress(100)
      completed++
      const label = `[Pasted text: ${file.path} (${paste.split("\n").length} lines)]`
      if (supportsSources) {
        pastes.push({ type: "attachment", text: label, fileId: file.fileId, bytes: file.bytes, name: "paste.txt", mediaType: "text/plain" })
      } else {
        body = body === "" ? label : `${body}\n${label}`
      }
    }
    // Each recalled file keeps the draft offset it stood at; the text around
    // them is sent as the runs those offsets split it into.
    const content: OperatorBlock[] = []
    let cursor = 0
    function appendText(end: number) {
      if (end <= cursor) return
      content.push({ type: "text", text: body.slice(cursor, end) })
      cursor = end
    }
    for (const block of [...(attachments.restored ?? [])].sort((left, right) => left.at - right.at)) {
      const offset = Math.max(cursor, Math.min(block.at, text.length))
      appendText(offset)
      if ("image" in block) content.push(block.image)
      else content.push(supportsSources ? block.attachment : { type: "text", text: block.attachment.text })
    }
    appendText(body.length)
    content.push(...pastes)
    for (const source of attachments.files ?? []) {
      const cached = uploadedFiles.get(source)
      const file = cached?.sessionId === sessionId ? cached.file
        : readUploadedFile(await upload(sessionId, source, source.name, false, progress))
      uploadedFiles.set(source, { sessionId, file })
      progress(100)
      completed++
      content.push({ type: "attachment", text: `[Attached file: ${file.path}]`, fileId: file.fileId,
        bytes: file.bytes, name: source.name, mediaType: source.type || undefined })
    }
    for (const file of attachments.images) {
      let source = uploadedImages.get(file)?.get(sessionId)
      if (source === undefined) {
        const uploaded = await upload(sessionId, file, file.name, true, progress)
        source = readUploadedImage(uploaded)
        let sessions = uploadedImages.get(file)
        if (sessions === undefined) {
          sessions = new Map()
          uploadedImages.set(file, sessions)
        }
        sessions.set(sessionId, source)
      }
      progress(100)
      completed++
      content.push({ type: "image", source })
    }
    const params: Record<string, unknown> = { sessionId, branchId, submissionId, mode }
    if (content.every((block) => block.type === "text")) params.text = content.map((block) => block.text).join("\n")
    else params.user = { content } satisfies UserInput
    const { event } = await client().call("session.submit", params, readSubmit)
    if (uploadedPastes.get(pasteScope)?.submissionId === submissionId) uploadedPastes.delete(pasteScope)
    return event.id
  }

  async function stop(sessionId: string, branchId: string): Promise<void> {
    await client().call("session.stop", { sessionId, branchId }, readAck)
  }

  async function createLine(sessionId: string, parentBranchId: string, at: number, prompt: string, title?: string): Promise<string> {
    const supportsTitle = useConnectionStore().supports(BRANCH_CREATE_TITLE_FEATURE)
    const supportsKey = useConnectionStore().supports(BRANCH_CREATE_KEY_FEATURE)
    const prepared = supportsTitle ? prepareBranchTitle(title) : {}
    if (prepared.problem !== undefined) {
      throw new Error(`Branch title must be a single non-empty line of at most ${BRANCH_TITLE_LIMIT} characters`)
    }
    const scope = `${sessionId}\0${parentBranchId}\0${at}\0${JSON.stringify([prompt, prepared.title ?? null])}`
    let creationKey: string | undefined
    if (supportsKey) {
      creationKey = pendingCreationKeys.get(scope)
      if (creationKey === undefined) {
        creationKey = randomId()
        pendingCreationKeys.set(scope, creationKey)
      }
    }
    const opened = await client().call("session.branch_create", {
      sessionId,
      parentBranchId,
      at,
      prompt,
      ...(prepared.title === undefined ? {} : { title: prepared.title }),
      ...(creationKey === undefined ? {} : { creationKey }),
    }, readBranchCreate)
    if (creationKey !== undefined) pendingCreationKeys.delete(scope)
    return opened.branchId
  }

  async function endLine(sessionId: string, branchId: string): Promise<void> {
    await client().call("session.branch_end", { sessionId, branchId }, readAck)
  }

  async function memberApproval(sessionId: string, approval: ApprovalRequest) {
    return client().call("session.collaboration.approval.get", { sessionId, branchId: approval.branchId, requestId: approval.requestId }, readMemberApproval)
  }

  async function respond(
    sessionId: string,
    approval: ApprovalRequest,
    decision: ApprovalDecision,
    options?: { grantScope?: "session" | "workspace" },
  ): Promise<void> {
    await client().call("approval.respond", {
      sessionId,
      branchId: approval.branchId,
      requestId: approval.requestId,
      decision,
      ...(options?.grantScope !== undefined ? { grantScope: options.grantScope } : {}),
    }, readAck)
    const view = views[sessionId]
    if (view !== undefined) removeApproval(view, approval.branchId, approval.requestId)
  }

  /** Allows the approval and, for a simple command, saves an exact allow rule first. */
  async function allowAlways(sessionId: string, approval: ApprovalRequest): Promise<void> {
    const command = alwaysCommand(approval)
    if (command === undefined) throw new Error("This approval has no simple command to allow")
    const rule = alwaysRule(command)
    const rules = await client().call("permission.rules", {}, readRules)
    if (!rules.commandRules.some((existing) => sameRule(existing, rule))) {
      await client().call("permission.set_rules", { expectedRevision: rules.revision, commandRules: [...rules.commandRules, rule] }, readRevision)
        .catch((cause: unknown) => {
          if (cause instanceof RpcError && cause.appError === "permission_rules_conflict") {
            throw new Error("Command rules changed elsewhere. The rule was not saved; retry or allow once.")
          }
          throw cause
        })
    }
    await respond(sessionId, approval, "allow")
  }

  async function allowWithGrantScope(
    sessionId: string,
    approval: ApprovalRequest,
    grantScope: "session" | "workspace",
  ): Promise<void> {
    if (!isResourceAccessRequest(approval)) {
      const view = views[sessionId]
      const environmentsSupported = useConnectionStore().supports("session.create.envs")
        || (view !== undefined && (view.methods.includes("session.env.get") || view.environments !== undefined))
      if (fileGrant(approval, { environmentsSupported }) === undefined) {
        const label = grantScope === "session" ? "Session" : "Workspace"
        throw new Error(`${label} file grants apply only to verified local file approvals`)
      }
    }
    await respond(sessionId, approval, "allow", { grantScope })
  }

  /** Allows the approval with a bound session grant. */
  async function allowForSession(sessionId: string, approval: ApprovalRequest): Promise<void> {
    await allowWithGrantScope(sessionId, approval, "session")
  }

  /** Allows the approval with a bound workspace grant. */
  async function allowForWorkspace(sessionId: string, approval: ApprovalRequest): Promise<void> {
    await allowWithGrantScope(sessionId, approval, "workspace")
  }

  /** Answers a waiting question; `undefined` declines it. The prompt closes when the batch's result arrives. */
  async function answerQuestion(sessionId: string, question: PendingQuestion, answers: QuestionAnswer[] | undefined): Promise<void> {
    await client().call("session.question.respond", {
      sessionId,
      branchId: question.branchId,
      requestId: question.requestId,
      callId: question.callId,
      ...(answers === undefined ? { declined: true } : { answers }),
    }, readAck)
  }

  /** The Session's method table; a daemon without it offers no session commands, and an unreadable table offers none either. */
  async function sessionMethods(sessionId: string): Promise<string[]> {
    if (!useConnectionStore().supports("session.methods")) return []
    return client().call("session.methods", { sessionId }, readSessionMethods).catch(() => [])
  }

  /** The line the Session's conversation is on (design §4). */
  function defaultBranch(sessionId: string): string {
    return views[sessionId]?.defaultBranchId ?? ROOT_BRANCH_ID
  }

  /** Compacts `branchId`'s context, or the centre's when no line is named. */
  async function compact(sessionId: string, branchId = defaultBranch(sessionId), focus?: string) {
    return client().call("session.context.compact", { sessionId, branchId, ...(focus ? { focus } : {}) }, readCompactResult, COMPACT_TIMEOUT_MS)
  }

  function readLineGoal(sessionId: string, branchId: string): Promise<Goal | undefined> {
    return client().call("session.goal.get", { sessionId, branchId }, readGoal)
  }

  /** Writes `branchId`'s goal through `session.goal.<call>`; the goal changes when its events arrive. */
  async function writeGoal(sessionId: string, call: GoalCall, objective: string | undefined, branchId = defaultBranch(sessionId)): Promise<void> {
    await client().call(`session.goal.${call}`, { sessionId, branchId, ...(objective === undefined ? {} : { objective }) }, readAck)
    const channel = channels.get(sessionId)
    if (channel !== undefined) {
      await refreshGoal(channel, branchId)
      if (channel.view.defaultBranchId === branchId && channel.view.status === "failed") throw new Error(channel.view.error)
    }
  }

  /** Starts a loop on `branchId` and returns its id. */
  async function startLoop(sessionId: string, prompt: string, everySeconds: number | undefined, branchId = defaultBranch(sessionId)): Promise<string> {
    return await client().call("session.loop.start", {
      sessionId,
      branchId,
      prompt,
      ...(everySeconds === undefined ? {} : { everySeconds }),
    }, readStartedLoop)
  }

  /** `branchId`'s loops, newest first. */
  async function readLoops(sessionId: string, branchId = defaultBranch(sessionId)): Promise<Loop[]> {
    return [...await client().call("session.loop.list", { sessionId, branchId }, readLoopsReply)]
  }

  /** Stops a loop by its scheduler id. */
  async function stopLoop(sessionId: string, loopId: string): Promise<void> {
    await client().call("session.loop.stop", { sessionId, loopId }, readAck)
  }

  /** Reads `branchId`'s context window usage, or the centre's when no line is named. */
  async function usage(sessionId: string, branchId = defaultBranch(sessionId)) {
    return client().call("session.context.usage", { sessionId, branchId }, readContextUsage)
  }

  function watchUsage(sessionId: string, branchId: string) {
    const channel = channels.get(sessionId)
    if (channel === undefined) return
    const { context } = ensureBranch(channel, branchId)
    context.watched = true
    context.stale = true
    changed(channel)
    return () => {
      context.watched = false
      context.reading = undefined
      if (channels.get(sessionId) === channel) changed(channel)
    }
  }

  function contextReading(channel: Channel, branchId: string, branch: BranchStream): ContextUsage | undefined {
    const { context, projection } = branch
    if (!context.watched || channel.view.status !== "ready" || !branch.done) return
    if (context.stale && !context.pending) {
      context.stale = false
      if (projection.lastTurnEnd === undefined && branch.before === undefined && !projection.rows.some(row => row.kind === "assistant" || row.kind === "tool")) return
      context.pending = true
      void usage(channel.view.sessionId, branchId).catch(() => undefined).then(reading => {
        context.pending = false
        if (!context.watched || channels.get(channel.view.sessionId) !== channel) return
        if (!context.stale) context.reading = reading
        changed(channel)
      })
    }
    return context.reading
  }

  /** Reads cumulative session token usage across conversation, compaction, and auto-review. */
  async function usageTotals(sessionId: string): Promise<SessionUsageSummary | undefined> {
    const view = views[sessionId]
    if (view !== undefined && !view.methods.includes("session.context.totals")) return undefined
    return client().call("session.context.totals", { sessionId }, readSessionUsageTotals).catch(() => undefined)
  }

  /**
   * Continues on a line: makes it the Session's default branch and shows it.
   * The new centre's transcript, its state and its goal and permission are the
   * one round trip's result (design §14, §20.27). The model is that line's own
   * read: when it fails the move stands, the menu offers no model, and a later
   * pick writes one.
   */
  async function setDefaultBranch(sessionId: string, branchId: string): Promise<void> {
    const moved = await client().call("session.branch_set_default", { sessionId, branchId }, readDefaultBranch)
    // The Session is not opened in this tab yet, so there is no page to move;
    // the move stands on the server either way.
    const channel = channels.get(sessionId)
    if (channel !== undefined) await followDefault(channel, moved)
  }

  function followDefault(channel: Channel, branchId: string): Promise<void> {
    if (branchId !== channel.view.defaultBranchId && channel.moving?.branchId === branchId) return channel.moving.task
    const task = moveCentre(channel, branchId).finally(() => {
      if (channel.moving?.task === task) channel.moving = undefined
    })
    channel.moving = { branchId, task }
    return task
  }

  async function moveCentre(channel: Channel, moved: string): Promise<void> {
    const view = channel.view
    const sessionId = view.sessionId
    // A move the server accepted takes the next generation; one it refused takes
    // none, so an earlier accepted move still finishes rather than being
    // discarded as stale (design §14). Repeating the line already shown is
    // complete unless a read still has the page loading: that read left the
    // page to the line's own reads, which this move now is.
    const move = ++channel.moves
    if (moved === view.defaultBranchId && view.status !== "loading") return
    // The new centre's window is read before the stream changes hands: the
    // transcript on screen, its running state and every action that names
    // the centre keep naming the outgoing line until its replacement is
    // ready, then both change together.
    const branch = ensureBranch(channel, moved)
    branch.opened = true
    const loaded = await ownHistory(channel, moved, () => channel.moves === move && !closed(view))
    if (channel.moves !== move) return
    // The server's default has already moved: install the accepted centre even
    // when a read that describes it fails.
    centre(channel, moved, branch)
    if (loaded === "stale") return
    if (loaded !== "ok") {
      // The move stands, but the centre has no transcript to show: report a
      // failure as `sync` does, and leave a lost connection in the pending
      // state its reconnect reads again rather than a ready page with no
      // messages.
      if (view.status !== "closed") {
        setStatus(channel, loaded === "lost" ? "loading" : "failed")
        view.error = view.status === "failed" ? channel.main.error : ""
      }
      publish(channel)
      return
    }
    await adoptModel(channel, moved, branch).catch(() => undefined)
    if (channel.moves !== move) return
    if (channel.inherited !== undefined) void fillInherited(channel, channel.inherited)
    if (channel.moves !== move) return
    publish(channel)
    const refreshed = await refreshGoal(channel, moved)
    if (channel.moves !== move) return
    if (!refreshed) {
      // A failed read owns the page already. A read that lost the connection
      // leaves the centre's goal unread: the page goes back to the pending
      // state its reconnect reads again instead of a ready page with a stale
      // goal and the policy the move cleared.
      if (view.status === "ready") setStatus(channel, "loading")
      return
    }
    if (view.status === "failed") return
    if (view.status === "closed") return
    const policy = await sessionPermission(sessionId, moved)
    // Only the move that still owns the centre applies its policy, and only
    // when no later edit or `permission/changed` on that line has overtaken
    // the version it read: a later move's read and a newer policy both win.
    if (channel.moves !== move || view.defaultBranchId !== moved) return
    showPermission(view, moved, policy)
    // This line's history, goal and policy are in: a page a resync put in its
    // loading state leaves it here, through the reads of the centre it shows.
    if (view.status === "loading") {
      setStatus(channel, "ready")
      view.error = ""
    }
    publish(channel)
    if (view.status === "ready") pumpHistory(channel)
  }

  /**
   * Forks the Session's root at `at`, a point on its own timeline, or after its
   * newest finished turn when no point is named; the copy is the root's, never
   * the centred line's (timeline UI §4.3), and returns the new Session's id.
   */
  async function fork(sessionId: string, at?: number): Promise<string> {
    let point = at
    if (point === undefined) {
      const turn = await client().call("session.turn.get", { sessionId, branchId: ROOT_BRANCH_ID }, readTurn)
      if (turn.turn === undefined || !turn.turn.ended) throw new Error("No finished turn on the root to fork at")
      point = turn.turn.sequence
    }
    return client().call("session.fork", { sessionId, at: point }, readForkedSessionId)
  }

  /** The files an `@` mention offers under the Session's workspace. */
  async function searchFiles(sessionId: string, query: string): Promise<FileCandidate[]> {
    return client().call("session.files.search", { sessionId, query, limit: 20 }, readFileCandidates)
  }

  /** The Skills the composer offers by `/skill:<name>`: enabled, unshadowed and user-invocable, from `session.skills`. */
  async function sessionSkills(sessionId: string, branchId = defaultBranch(sessionId)) {
    return client().call("session.skills", { sessionId, branchId }, readSessionSkills)
  }

  /** Withdraws a queued message of `branchId` and optionally steers its replacement into the running turn. */
  async function withdrawInput(sessionId: string, branchId: string, inputId: string, replacement?: WithdrawSteer): Promise<WithdrawResult> {
    return client().call("session.input.withdraw", { sessionId, branchId, inputId, ...replacement }, readWithdrawResult)
  }

  /** Reads the Session's tool mode, or leaves it unset when the daemon serves no mode methods. */
  async function loadToolMode(sessionId: string): Promise<void> {
    if (!useConnectionStore().supports("session.tool_mode")) return
    const state = await client().call("session.tool_mode.get", { sessionId }, readToolModeState).catch(() => undefined)
    const view = views[sessionId]
    if (state !== undefined && view !== undefined) view.toolMode = state
  }

  /** Changes the Session's tool mode and shows the mode that comes into force. */
  async function setToolMode(sessionId: string, mode: ToolMode): Promise<ToolModeState | undefined> {
    const state = await client().call("session.tool_mode.update", { sessionId, mode }, readToolModeState)
    const view = views[sessionId]
    if (view !== undefined) view.toolMode = state
    return state
  }

  /** The named line's policy and version, or undefined when the Session serves no permission method or the read fails. */
  async function sessionPermission(sessionId: string, branchId = defaultBranch(sessionId)): Promise<PermissionState | undefined> {
    if (!useConnectionStore().supports("session.permission.get")) return undefined
    return client().call("session.permission.get", { sessionId, branchId }, readPermissionState)
      .then((state) => state, () => undefined)
  }

  /**
   * Shows `state` for the centre when it is that line's and not older than the
   * policy already shown: a read that left before a later edit or a newer
   * `permission/changed` must not undo it (design §14).
   */
  function showPermission(view: SessionView, line: string, state: PermissionState | undefined): void {
    if (state === undefined || view.defaultBranchId !== line) return
    if (view.permissionVersion !== undefined && state.version < view.permissionVersion) return
    view.permission = state.policy
    view.permissionVersion = state.version
  }

  /**
   * Changes the preset, preserving tool exceptions; a conflict refreshes without
   * retrying. The policy and the write are one line's: a move while the read is
   * in flight must not send its version and exceptions to the new centre, and
   * its late reply must not become another centre's policy.
   */
  async function setPermission(sessionId: string, preset: PermissionPreset): Promise<PermissionOutcome> {
    const branchId = defaultBranch(sessionId)
    const state = await client().call("session.permission.get", { sessionId, branchId }, readPermissionState)
    const view = views[sessionId]
    const publish = (state: PermissionState | undefined) => {
      if (view !== undefined) showPermission(view, branchId, state)
    }
    publish(state)
    if (state.policy.preset === preset) return "unchanged"
    const policy = { ...state.policy, preset }
    let version: number
    try {
      version = await client().call("session.permission.update", {
        sessionId,
        branchId,
        expectedVersion: state.version,
        policy,
      }, readPermissionVersion)
    } catch (cause) {
      if (cause instanceof RpcError && cause.appError === "permission_conflict") {
        publish(await sessionPermission(sessionId, branchId))
        return "conflict"
      }
      throw cause
    }
    publish({ version, policy })
    return "updated"
  }

  async function setEffort(sessionId: string, effort: string, branchId = defaultBranch(sessionId)): Promise<string> {
    return client().call("session.model.update", { sessionId, branchId, modelPreferences: { reasoningEffort: effort } }, readConfigurationOutcome)
  }

  async function setModel(sessionId: string, model: ModelId, branchId = defaultBranch(sessionId)): Promise<void> {
    const channel = channels.get(sessionId)
    if (channel === undefined) return
    const branch = ensureBranch(channel, branchId)
    const before = branch.projection.model
    const result = await client().call("session.model.update", {
      sessionId,
      branchId,
      providerId: model.providerId,
      modelId: model.modelId,
    }, readModelUpdate)
    // The reply belongs to the line the request named: a move while it was out
    // does not install it into the new centre, and a configuration fact that
    // arrived meanwhile is newer (design §14).
    if (channels.get(sessionId) !== channel || branch.projection.model !== before) return
    branch.projection.model = result.model
    branch.context.stale = true
    branch.context.reading = undefined
    publish(channel)
  }

  async function sessionEnvironments(sessionId: string, methods: readonly string[]): Promise<SessionEnvironmentsReply | undefined> {
    if (!methods.includes("session.env.get")) return undefined
    return client().call("session.env.get", { sessionId }, readSessionEnvironments)
      .then((state) => state, () => undefined)
  }

  async function refreshEnvironments(sessionId: string): Promise<SessionEnvironmentsReply | undefined> {
    const view = views[sessionId]
    if (view === undefined || !view.methods.includes("session.env.get")) return undefined
    const state = await client().call("session.env.get", { sessionId }, readSessionEnvironments)
    view.environments = state
    return state
  }

  async function setDefaultEnvironment(sessionId: string, target: string): Promise<SessionEnvironmentsReply> {
    const state = await client().call("session.env.set_default", { sessionId, target }, readSessionEnvironments)
    const view = views[sessionId]
    if (view !== undefined) view.environments = state
    return state
  }

  async function attachEnvironment(
    sessionId: string,
    target: string,
    options?: { cwd?: string; makeDefault?: boolean; owner?: boolean; timeoutMs?: number },
  ): Promise<SessionEnvironmentsReply> {
    const state = await client().call("session.env.attach", {
      sessionId,
      target,
      ...(options?.cwd ? { cwd: options.cwd } : {}),
      makeDefault: options?.makeDefault ?? true,
      owner: options?.owner ?? false,
    }, readSessionEnvironments, options?.timeoutMs)
    const view = views[sessionId]
    if (view !== undefined) view.environments = state
    return state
  }

  async function connectAndAttachE2b(sessionId: string, makeDefault = true): Promise<SessionEnvironmentsReply> {
    if (!useConnectionStore().supports("session.env.provision.e2b")) {
      throw new Error("This server does not support server-side E2B session provisioning; upgrade the daemon")
    }
    const state = await client().call("session.env.attach", {
      sessionId,
      provision: "e2b",
      makeDefault,
      owner: true,
    }, readSessionEnvironments, E2B_CONNECT_TIMEOUT_MS)
    const view = views[sessionId]
    if (view !== undefined) view.environments = state
    return state
  }

  async function detachEnvironment(sessionId: string, target: string): Promise<SessionEnvironmentsReply> {
    const state = await client().call("session.env.detach", { sessionId, target }, readSessionEnvironments)
    const view = views[sessionId]
    if (view !== undefined) view.environments = state
    return state
  }

  return { views, open, forget, resync, markActive, receive, ensureLine, loadEarlier, retryLine, retryCentre, submit, stop, createLine, endLine, setDefaultBranch, respond, allowAlways, allowForSession, allowForWorkspace, answerQuestion, compact, usage, watchUsage, usageTotals, fork, readLineGoal, writeGoal, startLoop, readLoops, stopLoop, setEffort, setPermission, loadToolMode, setToolMode, withdrawInput, searchFiles, sessionSkills, memberApproval, setModel, refreshEnvironments, setDefaultEnvironment, attachEnvironment, connectAndAttachE2b, detachEnvironment }
})
