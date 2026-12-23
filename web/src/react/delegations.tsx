import { Button, Modal, Popover } from "@heroui/react"
import { ArrowLeft, Bot, CalendarClock, ChevronDown, ChevronRight, Terminal } from "lucide-react"
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { lineDisplayName } from "../lines"
import { RpcError } from "../rpc/client"
import { ROOT_BRANCH_ID, type ContextUsage, type Delegation } from "../rpc/protocol"
import { readBranches, readFinishedBackgroundTasks, readFinishedDelegations, readPendingBackgroundTasks, readPendingDelegations, type BackgroundTask } from "../rpc/read"
import { readScheduledJobs, type ScheduledJob } from "../rpc/scheduler"
import type { SessionView } from "../stores/chat"
import { useToastStore } from "../stores/toast"
import { chat, connection, errorMessage, readLocale, readReminders, sessions, useMediaQuery, useStoreValue } from "./stores"

const readSummaries = () => sessions.summaries
const labels = {
  en: {
    empty: "No tasks yet.",
    context: "Context", near: "near the compaction threshold", unavailable: "unavailable",
    unanswered: "the model has not answered yet", waiting: "waiting for the next model request",
    loading: "Loading delegations…", retry: "Retry", back: "Back", close: "Close",
    task: "Delegated task", member: "Open member conversation", subagents: "Subagents", background: "Background Tasks",
    reminders: "Scheduled reminders", enabled: "Enabled", invalid: "Invalid schedule",
    starting: "Starting", running: "Running", completed: "Completed", failed: "Failed", cancelled: "Cancelled",
  },
  zh: {
    empty: "暂无任务。",
    context: "上下文", near: "接近压缩阈值", unavailable: "暂不可用",
    unanswered: "模型尚未应答", waiting: "等待下一次模型请求",
    loading: "正在加载委派任务…", retry: "重试", back: "返回", close: "关闭",
    task: "委派任务", member: "打开成员会话", subagents: "子代理", background: "后台任务",
    reminders: "定时提醒", enabled: "已启用", invalid: "计划无效",
    starting: "正在启动", running: "进行中", completed: "已完成", failed: "失败", cancelled: "已取消",
  },
}

export function MemberUsage({ sessionId, branchId }: { sessionId: string; branchId?: string }) {
  const target = useStoreValue(useCallback(() => {
    const view = chat.views[sessionId]
    const summary = sessions.byId.get(sessionId)
    if (summary?.closed || view?.status === "closed") return
    return branchId ?? view?.defaultBranchId ?? summary?.branches?.defaultBranchId ?? ROOT_BRANCH_ID
  }, [sessionId, branchId]))
  return target === undefined ? null : <UsageReading key={JSON.stringify([sessionId, target])} sessionId={sessionId} branchId={target} />
}

function UsageReading({ sessionId, branchId }: { sessionId: string; branchId: string }) {
  const text = useStoreValue(readLocale) === "zh-CN" ? labels.zh : labels.en
  const [reading, setReading] = useState<ContextUsage | "unanswered" | "waiting" | "unavailable">()
  useEffect(() => {
    let cancelled = false
    const refresh = async () => {
      try {
        const result = await chat.usage(sessionId, branchId)
        if (!cancelled) setReading(Math.round(result.contextWindow) > 0 ? result : "unavailable")
      } catch (cause) {
        const code = cause instanceof RpcError ? cause.appError : undefined
        if (cancelled) return
        setReading(code === "context_not_configured" ? "unanswered" : code === "context_usage_unavailable" ? "waiting" : "unavailable")
        if (code === "session_closed" || code === "unknown_method" || code === "branch_ended") return
      }
      if (!cancelled) timer = window.setTimeout(refresh, 30_000)
    }
    let timer = window.setTimeout(refresh, 0)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [sessionId, branchId])
  if (!reading) return null
  if (typeof reading === "string") return <small className="rw-member-usage">{text.context} · {text[reading]}</small>
  const input = Math.round(reading.estimatedInputTokens)
  const limit = Math.round(reading.contextWindow)
  const threshold = Math.round(reading.thresholdTokens)
  const near = threshold > 0 && input * 100 >= threshold * 90
  return <small className="rw-member-usage" data-warning={near}>
    {text.context} {input.toLocaleString()} / {limit.toLocaleString()} ({Math.floor(input * 100 / limit)}%){near && ` · ${text.near}`}
  </small>
}

type LocatedTask<T> = T & { branchId: string; line?: string }
type Task = LocatedTask<Delegation | BackgroundTask>
type Inventory<T> = { tasks: LocatedTask<T>[]; errors: string[] }

async function readBranchInventory<T>(sessionId: string, directory: Promise<ReturnType<typeof readBranches>>,
  cancelled: () => boolean, method: "session.collaboration" | "session.exec",
  pending: (value: unknown) => { through: number; next: unknown; tasks: T[] }, finished: (value: unknown) => T[]): Promise<Inventory<T>> {
  const { branches } = await directory
  const inventory: Inventory<T> = { tasks: [], errors: [] }
  for (const branch of branches) {
    if (cancelled()) break
    const { branchId } = branch
    const params = { sessionId, branchId }
    const knownLine = branchId === ROOT_BRANCH_ID ? undefined : chat.views[sessionId]?.lines.find(({ id }) => id === branchId)
    const line = branchId === ROOT_BRANCH_ID
      ? undefined
      : branch.title !== undefined
        ? lineDisplayName(branch) || branchId
        : knownLine !== undefined
          ? lineDisplayName(knownLine) || (knownLine.rawPurpose ? branchId : lineDisplayName(branch) || branchId)
          : lineDisplayName(branch) || branchId
    try {
      const first = await connection.client.call(`${method}.pending`, params, pending)
      if (cancelled()) break
      const window = { ...params, through: first.through }
      inventory.tasks.push(...first.tasks.map((task) => ({ ...task, branchId, line })))
      let after = first.next
      while (after != null && !cancelled()) {
        const page = await connection.client.call(`${method}.pending`, { ...window, after }, pending)
        inventory.tasks.push(...page.tasks.map((task) => ({ ...task, branchId, line })))
        after = page.next
      }
      if (cancelled()) break
      const settled = await connection.client.call(`${method}.finished`, window, finished)
      inventory.tasks.push(...settled.map((task) => ({ ...task, branchId, line })))
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      inventory.errors.push(line === undefined ? message : `${line} · ${message}`)
    }
  }
  return inventory
}

export function readDelegationInventory(sessionId: string, cancelled: () => boolean) {
  return readBranchInventory(sessionId, connection.client.call("session.branches", { sessionId }, readBranches),
    cancelled, "session.collaboration", readPendingDelegations, readFinishedDelegations)
}

type TaskGroup = "subagents" | "background"
type Area = TaskGroup | "history" | "reminders"
const icons = { subagents: Bot, background: Terminal, reminders: CalendarClock }
const isLive = ({ state }: Task) => state === "running" || state === "starting"
const taskArea = (task: Task): Area => !isLive(task) ? "history" : "prompt" in task ? "subagents" : "background"

export type TaskReference = (id: string) => { title: string; open: () => void } | undefined

type DelegationProps = {
  sessionId: string
  session?: SessionView
  active: boolean
  connected: boolean
  openMember: (id: string, title: string) => void
  openSettings: (path: string) => void
}

function DelegationPanel({ label, closeLabel, open, change, trigger, children }: {
  label: string; closeLabel: string; open: boolean; change: (open: boolean) => void
  trigger: ReactNode; children: ReactNode
}) {
  const compact = useMediaQuery("(max-width: 719px)")
  if (compact) return <Modal isOpen={open} onOpenChange={change}>
    {trigger}
    <Modal.Backdrop>
      <Modal.Container placement="bottom">
        <Modal.Dialog className="rw-delegation-dialog" aria-label={label}>
          <Modal.CloseTrigger aria-label={closeLabel} />
          {children}
        </Modal.Dialog>
      </Modal.Container>
    </Modal.Backdrop>
  </Modal>

  return <Popover isOpen={open} onOpenChange={change}>
    {trigger}
    <Popover.Content placement="top start" className="rw-delegation-dialog">
      <Popover.Dialog aria-label={label}>{children}</Popover.Dialog>
    </Popover.Content>
  </Popover>
}

export function useDelegations({ sessionId, session, active, connected, openMember, openSettings }: DelegationProps) {
  const locale = useStoreValue(readLocale)
  const text = locale === "zh-CN" ? labels.zh : labels.en
  const subagents = session?.methods.includes("session.collaboration.pending") && session.methods.includes("session.collaboration.finished")
  const background = session?.methods.includes("session.exec.pending") && session.methods.includes("session.exec.finished")
  const reminders = useStoreValue(readReminders)
  const [agents, setAgents] = useState<Task[]>()
  const [commands, setCommands] = useState<Task[]>()
  const [jobs, setJobs] = useState<ScheduledJob[]>([])
  const [retry, setRetry] = useState(0)
  const [panel, setPanel] = useState<{ area: Area; task?: Task; overview?: boolean }>()
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])
  const retryLabel = useRef(text.retry)
  retryLabel.current = text.retry
  const scheduleResults = [session, ...Object.values(session?.branches ?? {})].map((branch) => {
    const rows = branch?.rows ?? []
    for (let i = rows.length - 1; i >= 0; i--) {
      const row = rows[i]
      if (row?.kind === "tool" && row.name === "schedule" && row.result !== undefined) return row.key
    }
    return ""
  }).join("|")

  useEffect(() => { if (!active) setPanel(undefined) }, [active])
  useEffect(() => {
    if (!active || !connected || (!subagents && !background)) return
    let cancelled = false
    const timer = window.setTimeout(() => {
      const directory = connection.client.call("session.branches", { sessionId }, readBranches)
      const isCancelled = () => cancelled
      let reportedDirectoryError = false
      const load = (inventory: Promise<Inventory<Delegation | BackgroundTask>>, set: (value: Task[]) => void) => {
        void inventory.then(({ tasks, errors }) => {
          if (cancelled) return
          set(tasks)
          if (errors.length) report(errors.join("\n"))
        }, (cause: unknown) => {
          if (!cancelled) {
            set([])
            if (!reportedDirectoryError) {
              reportedDirectoryError = true
              report(cause)
            }
          }
        })
      }
      if (subagents) load(readBranchInventory(sessionId, directory, isCancelled, "session.collaboration", readPendingDelegations, readFinishedDelegations), setAgents)
      if (background) load(readBranchInventory(sessionId, directory, isCancelled, "session.exec", readPendingBackgroundTasks, readFinishedBackgroundTasks), setCommands)
    }, 100)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [sessionId, active, connected, session?.delegationRevision, retry, subagents, background])
  useEffect(() => {
    if (!active || !connected || !reminders || session?.status !== "ready") return
    let version = 0
    const refresh = () => {
      const read = ++version
      void connection.client.call("schedule.list", {}, readScheduledJobs).then((jobs) => {
        if (read === version) setJobs(jobs.filter(({ enabled, target }) => enabled && target.kind === "session" && target.session_id === sessionId))
      }, (cause: unknown) => { if (read === version) report(cause) })
    }
    refresh()
    window.addEventListener("focus", refresh)
    return () => { version++; window.removeEventListener("focus", refresh) }
  }, [sessionId, active, connected, reminders, session?.status, scheduleResults, retry])

  function report(cause: unknown) {
    useToastStore().push({ tone: "danger", title: errorMessage(cause), persistent: true,
      action: { label: retryLabel.current, run: () => { if (mounted.current) setRetry((value) => value + 1) } } })
  }

  const tasks = useMemo(() => [...(subagents ? agents ?? [] : []), ...(background ? commands ?? [] : [])], [subagents, agents, background, commands])
  const summaries = useStoreValue(readSummaries)
  const members = useMemo(() => new Map(summaries.filter(({ origin, parentSessionId }) => origin === "internal" && parentSessionId === sessionId)
    .map((member) => [member.sessionId, member])), [summaries, sessionId])
  const references = useMemo(() => {
    const ids = new Map<string, Task | null>()
    for (const task of tasks) ids.set(task.id, ids.has(task.id) ? null : task)
    return ids
  }, [tasks])
  const reference: TaskReference = useCallback((id) => {
    const task = references.get(id)
    if (task === null) return
    const member = members.get(id)
    if (task && !member) return { title: task.title || text.task, open: () => setPanel({ area: taskArea(task), task }) }
    if (member && !task) {
      const title = member.title || member.preview || tasks.find((task) => "memberId" in task && task.memberId === id)?.title || text.task
      return { title, open: () => openMember(id, title) }
    }
  }, [references, members, tasks, openMember, text.task])

  const selected = panel?.task
  const current = selected && tasks.find((task) => task.id === selected.id && task.branchId === selected.branchId &&
    ("prompt" in task) === ("prompt" in selected))
  const activeArea = panel?.overview ? undefined : current ? taskArea(current) : panel?.area
  const liveAgents = subagents ? (agents ?? []).filter(isLive).sort((a, b) => a.at - b.at) : []
  const liveCommands = background ? (commands ?? []).filter(isLive).sort((a, b) => a.at - b.at) : []
  function taskLine(task: Task): string | undefined {
    if (task.branchId === ROOT_BRANCH_ID) return undefined
    const entry = session?.lines.find(({ id }) => id === task.branchId)
    return entry !== undefined
      ? lineDisplayName(entry) || (entry.rawPurpose ? task.branchId : task.line)
      : task.line
  }

  function taskList(group: Task[], area: Area, overview?: boolean) {
    return <ul>{group.map((task) => {
      const Icon = "prompt" in task ? Bot : Terminal
      const line = taskLine(task)
      return <li key={`${"prompt" in task}:${task.branchId}:${task.id}`}>
        <Button className="rw-delegation-row h-auto whitespace-normal" variant="ghost" onPress={() => setPanel({ area, task, overview })}>
          <Icon size={15} aria-hidden="true" /><span>{task.title || text.task}{line && <small>{line}</small>}</span>
          <small data-live={isLive(task) || undefined}>{text[task.state]}</small><ChevronRight size={14} aria-hidden="true" />
        </Button>
      </li>
    })}</ul>
  }

  function taskDetails(current: Task) {
    const line = taskLine(current)
    return <>
      <p className="rw-muted">{[line, "agentId" in current ? current.agentId : undefined, text[current.state]].filter(Boolean).join(" · ")}</p>
      {connected && "memberId" in current && current.memberId && current.state === "running" &&
        <MemberUsage key={JSON.stringify([current.branchId, current.id])} sessionId={current.memberId} />}
      {"prompt" in current && current.prompt && <p className="rw-delegation-text">{current.prompt}</p>}
      {"reason" in current && current.reason && <p className="rw-error">{current.reason}</p>}
      {"description" in current && current.description !== current.title && <p className="rw-delegation-text">{current.description}</p>}
      {current.result && <p className="rw-delegation-text">{current.result}</p>}
      {"memberId" in current && current.memberId && <Button size="sm" variant="secondary" onPress={() => {
        if (current.memberId) { setPanel(undefined); openMember(current.memberId, current.title || text.task) }
      }}>{text.member}</Button>}
    </>
  }

  function render(area: Exclude<Area, "history">, body: ReactNode, count: number) {
    const Icon = icons[area]
    const open = activeArea === area
    return <DelegationPanel key={area} label={text[area]} closeLabel={text.close} open={open}
      change={(next) => setPanel((previous) => next ? { area } : (open ? undefined : previous))}
      trigger={<Button className="rw-dock-chip" size="sm" variant="tertiary">
        <Icon size={15} aria-hidden="true" />{text[area]}
        <span className="rw-queue-count">{count}</span><span className="rw-dock-chip-caret" aria-hidden="true"><ChevronDown size={13} /></span>
      </Button>}>
      {open && <section className="rw-delegation-list">
        {current ? <>
          <Button autoFocus size="sm" variant="tertiary" onPress={() => setPanel({ area })}><ArrowLeft size={14} aria-hidden="true" /> {text.back}</Button>
          <h3>{current.title || text.task}</h3>
          {taskDetails(current)}
        </> : <><h2>{text[area]}</h2>{body}</>}
      </section>}
    </DelegationPanel>
  }

  const overviewGroups = [
    { area: "subagents" as const, supported: subagents, tasks: agents },
    { area: "background" as const, supported: background, tasks: commands },
  ].filter(({ supported }) => supported)
  const overview = panel?.overview ? overviewGroups.find(({ area }) => area === panel.area) : undefined
  const dialogTask = overview || activeArea === "history" ? current : undefined
  const dialogTitle = dialogTask ? dialogTask.title || text.task : overview && text[overview.area]
  return {
    overview: active && overviewGroups.length > 0 ? overviewGroups.map(({ area, tasks }) =>
      <Button key={area} variant="ghost" className="rw-overview-task h-auto justify-start rounded-none whitespace-normal" aria-haspopup="dialog"
        onPress={() => setPanel({ area, overview: true })}>
        {text[area]} {tasks && <span className="rw-queue-count">{tasks.length}</span>}
        <ChevronRight size={14} aria-hidden="true" />
      </Button>) : undefined,
    dialog: active && dialogTitle && <Modal isOpen onOpenChange={(open) => { if (!open) setPanel(undefined) }}>
      <Modal.Backdrop>
        <Modal.Container placement="center" scroll="inside" size="lg">
          <Modal.Dialog className="rw-history-task-dialog">
            <Modal.CloseTrigger aria-label={text.close} />
            <Modal.Header><Modal.Heading>{dialogTitle}</Modal.Heading></Modal.Header>
            <Modal.Body>{dialogTask ? <>
              {overview && <Button size="sm" variant="tertiary" onPress={() => setPanel({ area: overview.area, overview: true })}>
                <ArrowLeft size={14} aria-hidden="true" /> {text.back}
              </Button>}
              {taskDetails(dialogTask)}
            </> : overview?.tasks?.length ? taskList([...overview.tasks].sort((a, b) => Number(isLive(b)) - Number(isLive(a)) || b.at - a.at), overview.area, true)
              : !overview?.tasks && connected ? <p role="status">{text.loading}</p> : <p className="rw-muted">{text.empty}</p>}</Modal.Body>
          </Modal.Dialog>
        </Modal.Container>
      </Modal.Backdrop>
    </Modal>,
    chips: active && (liveAgents.length > 0 || liveCommands.length > 0 || reminders && jobs.length > 0) ? <>
      {liveAgents.length > 0 && render("subagents", taskList(liveAgents, "subagents"), liveAgents.length)}
      {liveCommands.length > 0 && render("background", taskList(liveCommands, "background"), liveCommands.length)}
      {reminders && jobs.length > 0 && render("reminders", <ul>{jobs.map((job) => {
        const branchId = job.target.kind === "session" ? job.target.branch_id : undefined
        const targetLine = branchId && branchId !== ROOT_BRANCH_ID ? session?.lines.find(({ id }) => id === branchId) : undefined
        const line = branchId && branchId !== ROOT_BRANCH_ID ? (targetLine && lineDisplayName(targetLine)) || branchId : undefined
        return <li key={job.id}><Button className="rw-delegation-row h-auto whitespace-normal" variant="ghost" onPress={() => {
          setPanel(undefined); openSettings(`/settings/scheduled/${encodeURIComponent(job.id)}`)
        }}>
          <CalendarClock size={15} aria-hidden="true" /><span>{job.name}{line && <small>{line}</small>}
            {job.next_window && <small><time dateTime={job.next_window}>{new Date(job.next_window).toLocaleString(locale)}</time></small>}</span>
          <small>{job.schedule_error ? text.invalid : text.enabled}</small><ChevronRight size={14} aria-hidden="true" />
        </Button></li>
      })}</ul>, jobs.length)}
    </> : undefined,
    reference: active && (references.size > 0 || members.size > 0) ? reference : undefined,
  }
}
