import { Button, Modal, Popover } from "@heroui/react"
import { ArrowLeft, Bot, CalendarClock, ChevronDown, ChevronRight, History, Terminal } from "lucide-react"
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react"
import { ROOT_BRANCH_ID, type Delegation } from "../rpc/protocol"
import { readBranches, readFinishedBackgroundTasks, readFinishedDelegations, readPendingBackgroundTasks, readPendingDelegations, type BackgroundTask } from "../rpc/read"
import { readScheduledJobs, type ScheduledJob } from "../rpc/scheduler"
import type { SessionView } from "../stores/chat"
import { useToastStore } from "../stores/toast"
import { appLocale } from "./i18n"
import { connection, sessions, useStoreValue } from "./stores"

const readLocale = () => appLocale.value
const readSummaries = () => sessions.summaries
const labels = {
  en: {
    history: "Delegation history", empty: "No recent delegations.",
    loading: "Loading delegations…", retry: "Retry", back: "Back", close: "Close",
    task: "Delegated task", member: "Open member conversation", subagents: "Subagents", background: "Background tasks",
    reminders: "Scheduled reminders", enabled: "Enabled", invalid: "Invalid schedule",
    starting: "Starting", running: "Running", completed: "Completed", failed: "Failed", cancelled: "Cancelled",
  },
  zh: {
    history: "委派历史", empty: "暂无近期结束的委派。",
    loading: "正在加载委派任务…", retry: "重试", back: "返回", close: "关闭",
    task: "委派任务", member: "打开成员会话", subagents: "子代理", background: "后台任务",
    reminders: "定时提醒", enabled: "已启用", invalid: "计划无效",
    starting: "正在启动", running: "进行中", completed: "已完成", failed: "失败", cancelled: "已取消",
  },
}

type LocatedTask<T> = T & { branchId: string; line?: string }
type Task = LocatedTask<Delegation | BackgroundTask>
type Inventory<T> = { tasks: LocatedTask<T>[]; errors: string[] }

async function readBranchInventory<T>(sessionId: string, directory: Promise<ReturnType<typeof readBranches>>,
  cancelled: () => boolean, method: "session.collaboration" | "session.exec",
  pending: (value: unknown) => { through: number; next: unknown; tasks: T[] }, finished: (value: unknown) => T[]): Promise<Inventory<T>> {
  const { branches } = await directory
  const inventory: Inventory<T> = { tasks: [], errors: [] }
  for (const { branchId, purpose } of branches) {
    if (cancelled()) break
    const params = { sessionId, branchId }
    const line = branchId === ROOT_BRANCH_ID ? undefined : purpose || branchId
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

type Area = "history" | "subagents" | "background" | "reminders"
const icons = { history: History, subagents: Bot, background: Terminal, reminders: CalendarClock }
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

function DelegationPanel({ label, closeLabel, open, change, trigger, placement, children }: {
  label: string; closeLabel: string; open: boolean; change: (open: boolean) => void
  trigger: ReactNode; placement: "top start" | "bottom end"; children: ReactNode
}) {
  if (matchMedia("(max-width: 719px)").matches) return <Modal isOpen={open} onOpenChange={change}>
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
    <Popover.Content placement={placement} className="rw-delegation-dialog">
      <Popover.Dialog aria-label={label}>{children}</Popover.Dialog>
    </Popover.Content>
  </Popover>
}

export function useDelegations({ sessionId, session, active, connected, openMember, openSettings }: DelegationProps) {
  const locale = useStoreValue(readLocale)
  const text = locale === "zh-CN" ? labels.zh : labels.en
  const subagents = session?.methods.includes("session.collaboration.pending") && session.methods.includes("session.collaboration.finished")
  const background = session?.methods.includes("session.exec.pending") && session.methods.includes("session.exec.finished")
  const reminders = useStoreValue(() => connection.supports("schedule.list"))
  const [agents, setAgents] = useState<Task[]>()
  const [commands, setCommands] = useState<Task[]>()
  const [jobs, setJobs] = useState<ScheduledJob[]>([])
  const [retry, setRetry] = useState(0)
  const [panel, setPanel] = useState<{ area: Area; task?: Task }>()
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
      const load = (inventory: Promise<Inventory<Delegation | BackgroundTask>>, set: (value: Task[]) => void) => {
        void inventory.then(({ tasks, errors }) => {
          if (cancelled) return
          set(tasks)
          if (errors.length) report(errors.join("\n"))
        }, (cause: unknown) => {
          if (!cancelled) {
            set([])
            report(cause)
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
    useToastStore().push({ tone: "danger", title: cause instanceof Error ? cause.message : String(cause), persistent: true,
      action: { label: text.retry, run: () => setRetry((value) => value + 1) } })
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
  const activeArea = current ? taskArea(current) : panel?.area
  const liveAgents = subagents ? (agents ?? []).filter(isLive).sort((a, b) => a.at - b.at) : []
  const liveCommands = background ? (commands ?? []).filter(isLive).sort((a, b) => a.at - b.at) : []
  const recent = tasks.filter((task) => !isLive(task)).sort((a, b) => b.at - a.at)
  const loading = (subagents && agents === undefined || background && commands === undefined) && connected

  function taskList(group: Task[], area: Area) {
    return <ul>{group.map((task) => {
      const Icon = "prompt" in task ? Bot : Terminal
      return <li key={`${"prompt" in task}:${task.branchId}:${task.id}`}>
        <button className="rw-delegation-row" type="button" onClick={() => setPanel({ area, task })}>
          <Icon size={15} aria-hidden="true" /><span>{task.title || text.task}{task.line && <small>{task.line}</small>}</span>
          <small data-live={isLive(task) || undefined}>{text[task.state]}</small><ChevronRight size={14} aria-hidden="true" />
        </button>
      </li>
    })}</ul>
  }

  function render(area: Area, body: ReactNode, count?: number) {
    const Icon = icons[area]
    const open = activeArea === area
    return <DelegationPanel key={area} label={text[area]} closeLabel={text.close} open={open}
      change={(next) => setPanel((previous) => next ? { area } : (open ? undefined : previous))}
      placement={area === "history" ? "bottom end" : "top start"}
      trigger={<Button className={count === undefined ? undefined : "rw-dock-chip"} size="sm" variant={area === "history" ? "ghost" : "tertiary"}
        aria-label={area === "history" ? text.history : undefined}>
        <Icon size={15} aria-hidden="true" />{area === "history" ? <span>{text.history}</span> : text[area]}{count !== undefined && <>
          <span className="rw-queue-count">{count}</span><span className="rw-dock-chip-caret" aria-hidden="true"><ChevronDown size={13} /></span>
        </>}
      </Button>}>
      {open && <section className="rw-delegation-list">
        {current ? <>
          <Button autoFocus size="sm" variant="tertiary" onPress={() => setPanel({ area })}><ArrowLeft size={14} aria-hidden="true" /> {text.back}</Button>
          <h2>{current.title || text.task}</h2>
          <p className="rw-muted">{[current.line, "agentId" in current ? current.agentId : undefined, text[current.state]].filter(Boolean).join(" · ")}</p>
          {"prompt" in current && current.prompt && <p className="rw-delegation-text">{current.prompt}</p>}
          {"reason" in current && current.reason && <p className="rw-error">{current.reason}</p>}
          {"description" in current && current.description !== current.title && <p className="rw-delegation-text">{current.description}</p>}
          {current.result && <p className="rw-delegation-text">{current.result}</p>}
          {"memberId" in current && current.memberId && <Button size="sm" variant="secondary" onPress={() => {
            if (current.memberId) { setPanel(undefined); openMember(current.memberId, current.title || text.task) }
          }}>{text.member}</Button>}
        </> : <><h2>{text[area]}</h2>{body}</>}
      </section>}
    </DelegationPanel>
  }

  return {
    history: active && (subagents || background) ? render("history", recent.length ? taskList(recent, "history")
      : loading ? <p role="status">{text.loading}</p> : <p className="rw-muted">{text.empty}</p>) : undefined,
    chips: active && (liveAgents.length > 0 || liveCommands.length > 0 || reminders && jobs.length > 0) ? <>
      {liveAgents.length > 0 && render("subagents", taskList(liveAgents, "subagents"), liveAgents.length)}
      {liveCommands.length > 0 && render("background", taskList(liveCommands, "background"), liveCommands.length)}
      {reminders && jobs.length > 0 && render("reminders", <ul>{jobs.map((job) => {
        const branchId = job.target.kind === "session" ? job.target.branch_id : undefined
        const line = branchId && branchId !== ROOT_BRANCH_ID ? session?.lines.find(({ id }) => id === branchId)?.purpose || branchId : undefined
        return <li key={job.id}><button className="rw-delegation-row" type="button" onClick={() => {
          setPanel(undefined); openSettings(`/settings/scheduled/${encodeURIComponent(job.id)}`)
        }}>
          <CalendarClock size={15} aria-hidden="true" /><span>{job.name}{line && <small>{line}</small>}
            {job.next_window && <small><time dateTime={job.next_window}>{new Date(job.next_window).toLocaleString(locale)}</time></small>}</span>
          <small>{job.schedule_error ? text.invalid : text.enabled}</small><ChevronRight size={14} aria-hidden="true" />
        </button></li>
      })}</ul>, jobs.length)}
    </> : undefined,
    reference: active && (references.size > 0 || members.size > 0) ? reference : undefined,
  }
}
