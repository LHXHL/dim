import { Button, Modal, Popover } from "@heroui/react"
import { ArrowLeft, ChevronRight, GitFork } from "lucide-react"
import { useEffect, useState } from "react"
import { ROOT_BRANCH_ID, type Delegation } from "../rpc/protocol"
import { readBranches, readFinishedBackgroundTasks, readFinishedDelegations, readPendingBackgroundTasks, readPendingDelegations, type BackgroundTask } from "../rpc/read"
import { readScheduledJobs, type ScheduledJob } from "../rpc/scheduler"
import { appLocale } from "./i18n"
import { connection, useStoreValue } from "./stores"

const readLocale = () => appLocale.value
const labels = {
  en: {
    menu: "Delegations", active: "Active", recent: "Recently settled", empty: "No delegations yet.",
    loading: "Loading delegations…", retry: "Retry", back: "Back", close: "Close",
    task: "Delegated task", member: "Open member conversation", subagents: "Subagents", background: "Background tasks",
    reminders: "Scheduled reminders", enabled: "Enabled", paused: "Paused", invalid: "Invalid schedule",
    starting: "Starting", running: "Running", completed: "Completed", failed: "Failed", cancelled: "Cancelled",
  },
  zh: {
    menu: "委派", active: "进行中", recent: "近期结束", empty: "暂无委派任务。",
    loading: "正在加载委派任务…", retry: "重试", back: "返回", close: "关闭",
    task: "委派任务", member: "打开成员会话", subagents: "子代理", background: "后台任务",
    reminders: "定时提醒", enabled: "已启用", paused: "已暂停", invalid: "计划无效",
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

type MenuProps = {
  sessionId: string
  revision: number
  subagents: boolean
  background: boolean
  reminders: boolean
  openMember: (id: string, title: string) => void
  openSettings: (path: string) => void
}

export function DelegationsMenu({ openMember, openSettings, ...props }: MenuProps) {
  const locale = useStoreValue(readLocale)
  const text = locale === "zh-CN" ? labels.zh : labels.en
  const [open, setOpen] = useState(false)
  const body = open && <DelegationList {...props} text={text} locale={locale}
    openMember={(id, title) => { setOpen(false); openMember(id, title) }}
    openSettings={(path) => { setOpen(false); openSettings(path) }} />
  const narrow = matchMedia("(max-width: 719px)").matches
  const trigger = <Button size="sm" variant="tertiary"><GitFork size={15} aria-hidden="true" /> {text.menu}</Button>
  if (narrow) return <Modal isOpen={open} onOpenChange={setOpen}>
    {trigger}
    <Modal.Backdrop>
      <Modal.Container placement="bottom">
        <Modal.Dialog className="rw-delegation-dialog" aria-label={text.menu}>
          <Modal.CloseTrigger aria-label={text.close} />
          {body}
        </Modal.Dialog>
      </Modal.Container>
    </Modal.Backdrop>
  </Modal>

  return <Popover isOpen={open} onOpenChange={setOpen}>
    {trigger}
    <Popover.Content placement="bottom end" className="rw-delegation-dialog">
      <Popover.Dialog aria-label={text.menu}>
        {body}
      </Popover.Dialog>
    </Popover.Content>
  </Popover>
}

function DelegationList({ sessionId, revision, subagents, background, reminders, text, locale, openMember, openSettings }:
  MenuProps & { text: typeof labels.en; locale: string }) {
  const [agents, setAgents] = useState<Inventory<Delegation>>()
  const [commands, setCommands] = useState<Inventory<BackgroundTask>>()
  const [jobs, setJobs] = useState<{ reminders: ScheduledJob[]; errors: string[] }>()
  const [retry, setRetry] = useState(0)
  const [selected, setSelected] = useState<Task>()
  useEffect(() => {
    if (!subagents && !background) return
    let cancelled = false
    const timer = window.setTimeout(() => {
      const directory = connection.client.call("session.branches", { sessionId }, readBranches)
      const isCancelled = () => cancelled
      const load = <T,>(inventory: Promise<Inventory<T>>, set: (value: Inventory<T>) => void) => {
        void inventory.then((value) => {
          if (!cancelled) set(value)
        }, (cause: unknown) => {
          if (!cancelled) set({ tasks: [], errors: [cause instanceof Error ? cause.message : String(cause)] })
        })
      }
      if (subagents) load(readBranchInventory(sessionId, directory, isCancelled, "session.collaboration", readPendingDelegations, readFinishedDelegations), setAgents)
      if (background) load(readBranchInventory(sessionId, directory, isCancelled, "session.exec", readPendingBackgroundTasks, readFinishedBackgroundTasks), setCommands)
    }, 100)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [sessionId, revision, retry, subagents, background])
  useEffect(() => {
    if (!reminders) return
    let cancelled = false
    void connection.client.call("schedule.list", {}, readScheduledJobs).then((value) => {
      if (!cancelled) setJobs({ reminders: value.filter(({ target }) => target.kind === "session" && target.session_id === sessionId), errors: [] })
    }, (cause: unknown) => {
      if (!cancelled) setJobs({ reminders: [], errors: [cause instanceof Error ? cause.message : String(cause)] })
    })
    return () => { cancelled = true }
  }, [sessionId, reminders, retry])

  const current = selected && (("prompt" in selected ? agents : commands)?.tasks.find(({ id, branchId }) => id === selected.id && branchId === selected.branchId) ?? selected)
  const agent = current && "prompt" in current ? current : undefined
  const memberId = agent?.memberId
  if (current) return <section className="rw-delegation-list">
    <Button autoFocus size="sm" variant="tertiary" onPress={() => setSelected(undefined)}><ArrowLeft size={14} aria-hidden="true" /> {text.back}</Button>
    <h2>{current.title || text.task}</h2>
    <p className="rw-muted">{[current.line, agent?.agentId, text[current.state]].filter(Boolean).join(" · ")}</p>
    {agent?.prompt && <p className="rw-delegation-text">{agent.prompt}</p>}
    {agent?.reason && <p className="rw-error">{agent.reason}</p>}
    {"description" in current && current.description !== current.title && <p className="rw-delegation-text">{current.description}</p>}
    {current.result && <p className="rw-delegation-text">{current.result}</p>}
    {memberId && <Button size="sm" variant="secondary" onPress={() => openMember(memberId, current.title || text.task)}>
      {text.member}
    </Button>}
  </section>

  function inventoryStatus(inventory: { errors: string[] } | undefined, count: number) {
    if (inventory === undefined) return <p role="status">{text.loading}</p>
    if (inventory.errors.length) return <>
      {inventory.errors.map((error, index) => <p key={index} className="rw-error" role="alert">{error}</p>)}
      <Button size="sm" variant="tertiary" onPress={() => setRetry((value) => value + 1)}>{text.retry}</Button>
    </>
    if (count === 0) return <p className="rw-muted">{text.empty}</p>
  }

  function taskGroup(heading: string, inventory: Inventory<Delegation | BackgroundTask> | undefined) {
    const tasks = inventory?.tasks ?? []
    const active = tasks.filter(({ state }) => state === "running" || state === "starting").sort((a, b) => a.at - b.at)
    const recent = tasks.filter(({ state }) => state !== "running" && state !== "starting").sort((a, b) => b.at - a.at)
    return <section className="rw-delegation-group">
      <h3>{heading}</h3>
      {inventoryStatus(inventory, tasks.length)}
      {[{ title: text.active, group: active }, { title: text.recent, group: recent }].map(({ title, group }) => group.length > 0 && <section key={title}>
        <h4>{title}</h4>
        <ul>{group.map((task) => <li key={`${task.branchId}:${task.id}`}>
          <button className="rw-delegation-row" type="button" onClick={() => setSelected(task)}>
            <span>{task.title || text.task}{task.line && <small>{task.line}</small>}</span>
            <small>{text[task.state]}</small><ChevronRight size={14} aria-hidden="true" />
          </button>
        </li>)}</ul>
      </section>)}
    </section>
  }

  return <section className="rw-delegation-list">
    <h2>{text.menu}</h2>
    {subagents && taskGroup(text.subagents, agents)}
    {background && taskGroup(text.background, commands)}
    {reminders && <section className="rw-delegation-group">
      <h3>{text.reminders}</h3>
      {inventoryStatus(jobs, jobs?.reminders.length ?? 0)}
      <ul>{jobs?.reminders.map((job) => <li key={job.id}>
        <button className="rw-delegation-row" type="button" onClick={() => openSettings(`/settings/scheduled/${encodeURIComponent(job.id)}`)}>
          <span>{job.name}{job.next_window && <small><time dateTime={job.next_window}>{new Date(job.next_window).toLocaleString(locale)}</time></small>}</span>
          <small>{job.schedule_error ? text.invalid : job.enabled ? text.enabled : text.paused}</small><ChevronRight size={14} aria-hidden="true" />
        </button>
      </li>)}</ul>
    </section>}
  </section>
}
