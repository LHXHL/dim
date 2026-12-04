import { Button, Drawer, ListBox, Modal, Popover } from "@heroui/react"
import { ArrowLeft, ArrowUp, Check, ChevronDown, ChevronRight, FileText, Folder, GitBranch, Menu, PanelLeftClose, Paperclip, Search, SquarePen, X } from "lucide-react"
import { useCallback, useEffect, useRef, useState, type CSSProperties, type FormEvent, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { appLocale, translate } from "./i18n"
import { dimMarkPath } from "../components/brand-mark"
import { useNewSessionModel } from "../features/chat/new-session-model"
import { ROOT_BRANCH_ID, type SessionSummary } from "../rpc/protocol"
import { useArchiveStore } from "../stores/archive"
import type { SessionView } from "../stores/chat"
import { useModels } from "../stores/models"
import { groupWorkspaces, workspaceName } from "../stores/sessions"
import { useUiStore } from "../stores/ui"
import { AccountSettings } from "./account-settings"
import { AgentSettings } from "./agent-settings"
import { AppearanceSettings } from "./appearance-settings"
import { ArchiveSettings } from "./archive-settings"
import { Composer, DraftImage, type ComposerHandle } from "./composer"
import { ModelPicker } from "./composer-controls"
import { DiagnosticsSettings } from "./diagnostics-settings"
import { readDelegationInventory, useDelegations, type TaskReference } from "./delegations"
import { ExtensionMenu, ExtensionPanel, useExtensionDirectory } from "./extensions"
import { McpSettings } from "./mcp-settings"
import { ModalitySettings } from "./modality-settings"
import { PermissionsSettings } from "./permissions-settings"
import { PluginSettings } from "./plugin-settings"
import { ProviderSettings } from "./provider-settings"
import { chat, connection, sessions, useStoreValue } from "./stores"
import { SessionDirectory, titleFor, type BranchDirectory } from "./sidebar"
import { Lines } from "../lines"
import { readBranchDetail, readBranches } from "../rpc/read"
import { SkillSettings } from "./skill-settings"
import { ScheduledSettings, type SchedulePage } from "./scheduled-settings"
import { Timeline, type TimelineHandle } from "./timeline"

const archive = useArchiveStore()
const ui = useUiStore()
const readSessions = () => sessions.summaries.filter((session) => !archive.hidden.includes(session.sessionId)).map((session) => ({ ...session }))
const readPhase = () => connection.phase
const readAttachedBranches = () => new Map<string, BranchDirectory>(Object.values(chat.views).flatMap((view) =>
  view.status === "ready" ? [[view.sessionId, { lines: view.lines, defaultBranchId: view.defaultBranchId }]] : []))
const readLocale = () => appLocale.value
const readDirectoryError = () => sessions.error
const readDirectorySettled = () => sessions.loaded || sessions.error !== ""
const readSidebarCollapsed = () => ui.sidebarCollapsed
const readExtensionSelection = () => ui.detailOpen ? ui.extension : undefined
const readDetailWidth = () => ui.detailWidth

const settingsPages = [
  { id: "account", en: "Account", zh: "账户" },
  { id: "appearance", en: "Appearance", zh: "外观" },
  { id: "agent", en: "Agent", zh: "代理" },
  { id: "providers", en: "Providers", zh: "供应商" },
  { id: "modality", en: "Modality", zh: "多模态" },
  { id: "mcp", en: "MCP", zh: "MCP" },
  { id: "plugins", en: "Plugins", zh: "插件" },
  { id: "skills", en: "Skills", zh: "技能" },
  { id: "permissions", en: "Permissions", zh: "权限" },
  { id: "scheduled", en: "Scheduled tasks", zh: "定时任务" },
  { id: "archived", en: "Archived sessions", zh: "已归档的会话" },
  { id: "diagnostics", en: "Diagnostics", zh: "诊断" },
] as const
type SettingsPage = (typeof settingsPages)[number]["id"]
type WorkspaceRoute = { kind: "root" | "missing" } | { kind: "settings"; page: SettingsPage | "index"; detail?: string; schedule?: SchedulePage } | { kind: "new"; cwd?: string } | { kind: "session"; id: string; branchId?: string }

function currentRoute(url: Pick<Location, "pathname" | "search"> = location): WorkspaceRoute {
  const pathname = url.pathname.replace(/\/+$/, "")
  if (pathname === "") return { kind: "root" }
  if (pathname === "/chat/new") return { kind: "new", cwd: new URLSearchParams(url.search).get("cwd") ?? undefined }
  const settingsPage = settingsPages.find(({ id }) => pathname === `/settings/${id}`)
  if (pathname === "/settings" || settingsPage) return { kind: "settings", page: settingsPage?.id ?? "index" }
  const settingsDetail = /^\/settings\/(skills|permissions|plugins|mcp|providers)\/([^/]+)$/.exec(pathname)
  const detailedPage = settingsPages.find(({ id }) => id === settingsDetail?.[1])
  if (settingsDetail && detailedPage) {
    try { return { kind: "settings", page: detailedPage.id, detail: decodeURIComponent(settingsDetail[2]!) } }
    catch { return { kind: "missing" } }
  }
  const scheduled = /^\/settings\/scheduled\/([^/]+)(\/edit)?$/.exec(pathname)
  if (scheduled) {
    try {
      const id = decodeURIComponent(scheduled[1]!)
      return { kind: "settings", page: "scheduled", detail: id,
        schedule: id === "new" && !scheduled[2] ? { kind: "new" } : { kind: "job", id, edit: scheduled[2] !== undefined } }
    } catch { return { kind: "missing" } }
  }
  const match = /^\/chat\/([^/]+)$/.exec(pathname)
  if (match === null) return { kind: "missing" }
  try { return { kind: "session", id: decodeURIComponent(match[1]!), branchId: new URLSearchParams(url.search).get("branch") || undefined } }
  catch { return { kind: "missing" } }
}

function workspaceReturnPath(): string {
  const path = history.state?.workspaceReturn
  return typeof path === "string" && /^\/(?:chat\/[^?#]+(?:\?[^#]*)?)?$/.test(path) ? path : "/"
}

export function WorkspaceApp() {
  const directory = useStoreValue(readSessions)
  const directoryError = useStoreValue(readDirectoryError)
  const directorySettled = useStoreValue(readDirectorySettled)
  const phase = useStoreValue(readPhase)
  const locale = useStoreValue(readLocale)
  const text = (en: string, zh: string) => locale === "zh-CN" ? zh : en
  const directoryById = new Map(directory.map((session) => [session.sessionId, session]))
  const workspaces = groupWorkspaces(directory)
  const [route, setRoute] = useState(currentRoute)
  const lastPath = useRef(location.pathname + location.search)
  const settingsReturn = useRef(workspaceReturnPath())
  const settingsHeading = useRef<HTMLElement>(null)
  const [historySlot, setHistorySlot] = useState<HTMLDivElement | null>(null)
  const settingsOpen = route.kind === "settings"
  const [compactSettings, setCompactSettings] = useState(() => matchMedia("(max-width: 719px)").matches)
  const settingsIndex = route.kind === "settings" && route.page === "index"
  const settingsPage = route.kind === "settings" ? (route.page === "index" ? "appearance" : route.page) : undefined
  const settingsDirty = useRef(false)
  const lastPathState = useRef<unknown>(null)
  const markSettingsDirty = useCallback((dirty: boolean) => { settingsDirty.current = dirty }, [])
  const confirmDiscard = useCallback(() => !settingsDirty.current || window.confirm(locale === "zh-CN"
    ? "放弃未保存的设置？" : "Discard unsaved settings?"), [locale])

  function navigate(path: string, replace: boolean) {
    if (path === lastPath.current) return
    const inSettings = path === "/settings" || path.startsWith("/settings/")
    if (inSettings && !settingsOpen) settingsReturn.current = lastPath.current
    const previousDepth = history.state?.settingsDepth
    const settingsDepth = settingsOpen
      ? typeof previousDepth === "number" && previousDepth > 0 ? previousDepth + (replace ? 0 : 1) : 0
      : replace ? 0 : 1
    const indexDistance = history.state?.settingsIndexDistance
    const settingsIndexDistance = path === "/settings" ? 0
      : settingsOpen && Number.isSafeInteger(indexDistance) ? indexDistance + (replace ? 0 : 1) : undefined
    const state = inSettings ? { workspaceReturn: settingsReturn.current, settingsDepth, settingsIndexDistance } : null
    if (replace) history.replaceState(state, "", path)
    else history.pushState(state, "", path)
    lastPath.current = path
    lastPathState.current = state
    settingsDirty.current = false
  }
  const active = route.kind === "session" ? route.id : undefined
  const activeBranch = route.kind === "session" ? route.branchId : undefined
  const conversation = settingsOpen ? currentRoute(new URL(settingsReturn.current, location.origin)) : route
  const [drawer, setDrawer] = useState(false)
  const [collapsedSessions, setCollapsedSessions] = useState<ReadonlySet<string>>(() => new Set())
  const [discoveredBranches, setDiscoveredBranches] = useState<ReadonlyMap<string, BranchDirectory>>(() => new Map())
  const [branchErrors, setBranchErrors] = useState<ReadonlyMap<string, string>>(() => new Map())
  const [branchPurposes, setBranchPurposes] = useState<ReadonlyMap<string, ReadonlyMap<string, string>>>(() => new Map())
  const [newBranch, setNewBranch] = useState<{ sessionId: string; branchId: string; cut: number }>()
  const loadingBranches = useRef(new Set<string>())
  const loadingBranchPurposes = useRef(new Set<string>())
  const attachedBranches = useStoreValue(readAttachedBranches)
  const branchDirectories = new Map([...discoveredBranches, ...attachedBranches])
  const [openedMembers, setOpenedMembers] = useState<ReadonlyMap<string, { title: string; parentId: string }>>(() => new Map())
  const collapsed = useStoreValue(readSidebarCollapsed)
  const [sidebarWidth, setSidebarWidth] = useState(250)
  const sidebarDrag = useRef<{ x: number; width: number } | undefined>(undefined)
  const [query, setQuery] = useState("")
  const [runningOnly, setRunningOnly] = useState(false)
  const [archiveError, setArchiveError] = useState("")

  function resizeSidebar(width: number) {
    setSidebarWidth(Math.min(400, Math.max(200, Math.round(width))))
  }

  useEffect(() => {
    function restore() {
      if (!confirmDiscard()) {
        history.pushState(lastPathState.current, "", lastPath.current)
        return
      }
      settingsDirty.current = false
      lastPath.current = location.pathname + location.search
      const next = currentRoute()
      if (next.kind === "settings") {
        settingsReturn.current = workspaceReturnPath()
        setDrawer(false)
      }
      setRoute(next)
    }
    function beforeUnload(event: BeforeUnloadEvent) {
      if (!settingsDirty.current) return
      event.preventDefault()
      event.returnValue = ""
    }
    window.addEventListener("popstate", restore)
    window.addEventListener("beforeunload", beforeUnload)
    return () => {
      window.removeEventListener("popstate", restore)
      window.removeEventListener("beforeunload", beforeUnload)
    }
  }, [confirmDiscard])

  useEffect(() => {
    if (active === undefined) return
    chat.markActive(active)
    if (phase === "connected") chat.open(active)
  }, [active, phase])

  useEffect(() => {
    if (route.kind !== "root" || !directorySettled) return
    const last = ui.lastSessionId
    const id = last !== undefined && sessions.byId.has(last) && !archive.has(last) ? last : undefined
    select(id, true)
  }, [route.kind, directorySettled])

  useEffect(() => {
    if (active !== undefined) ui.lastSessionId = active
  }, [active])

  useEffect(() => {
    if (active !== undefined && activeBranch !== undefined) {
      setCollapsedSessions((previous) => {
        if (!previous.has(active)) return previous
        const next = new Set(previous)
        next.delete(active)
        return next
      })
    }
  }, [active, activeBranch])

  useEffect(() => {
    if (phase !== "connected") return
    setDiscoveredBranches((previous) => previous.size ? new Map() : previous)
    setBranchErrors((previous) => previous.size ? new Map() : previous)
    setBranchPurposes((previous) => previous.size ? new Map() : previous)
  }, [phase])

  useEffect(() => {
    function refreshDirectory() {
      if (connection.phase === "connected") void sessions.refresh()
    }
    window.addEventListener("focus", refreshDirectory)
    return () => window.removeEventListener("focus", refreshDirectory)
  }, [])

  useEffect(() => {
    const compact = matchMedia("(max-width: 719px)")
    const closeOnDesktop = (event: MediaQueryListEvent) => {
      setCompactSettings(event.matches)
      if (!event.matches) setDrawer(false)
    }
    compact.addEventListener("change", closeOnDesktop)
    return () => compact.removeEventListener("change", closeOnDesktop)
  }, [])

  function select(id: string | undefined, replace = false, cwd?: string, branchId?: string) {
    const path = id === undefined ? `/chat/new${cwd === undefined ? "" : `?${new URLSearchParams({ cwd })}`}` : `/chat/${encodeURIComponent(id)}${branchId === undefined ? "" : `?${new URLSearchParams({ branch: branchId })}`}`
    if (!confirmDiscard()) return
    navigate(path, replace)
    setRoute(id === undefined ? { kind: "new", cwd } : { kind: "session", id, branchId })
    setDrawer(false)
  }

  function openDelegatedMember(id: string, title: string, parentId: string) {
    const summary = directoryById.get(id)
    setOpenedMembers((previous) => new Map(previous).set(id, { title, parentId }))
    if (summary?.origin !== "internal" || summary.parentSessionId === undefined) {
      void sessions.refresh()
    }
    select(id)
  }

  function openBranch(sessionId: string, branchId: string) {
    select(sessionId, false, undefined, branchId)
  }

  async function discoverBranches(id: string) {
    if (loadingBranches.current.has(id) || attachedBranches.has(id)) return
    loadingBranches.current.add(id)
    setBranchErrors((previous) => {
      if (!previous.has(id)) return previous
      const next = new Map(previous)
      next.delete(id)
      return next
    })
    try {
      const { branches, defaultBranchId } = await connection.client.call("session.branches", { sessionId: id }, readBranches)
      const lines = new Lines()
      lines.directory(branches)
      setDiscoveredBranches((previous) => new Map(previous).set(id, { lines: lines.views(), defaultBranchId }))
    } catch (cause) {
      setBranchErrors((previous) => new Map(previous).set(id, cause instanceof Error ? cause.message : String(cause)))
    } finally {
      loadingBranches.current.delete(id)
    }
  }

  async function loadBranchPurpose(sessionId: string, branchId: string) {
    if (!connection.supports("session.branch.get") || branchPurposes.get(sessionId)?.has(branchId)) return
    const key = JSON.stringify([sessionId, branchId])
    if (loadingBranchPurposes.current.has(key)) return
    loadingBranchPurposes.current.add(key)
    try {
      const purpose = await connection.client.call("session.branch.get", { sessionId, branchId }, readBranchDetail)
        .then((detail) => detail.purpose ?? "", () => "")
      setBranchPurposes((previous) => new Map(previous).set(sessionId, new Map(previous.get(sessionId)).set(branchId, purpose)))
    } finally {
      loadingBranchPurposes.current.delete(key)
    }
  }

  function archiveSession(id: string) {
    if (!archive.archive(id)) {
      setArchiveError(translate("sidebar.archiveFailed"))
      return
    }
    setArchiveError("")
    if (active === id) select(undefined, true)
  }

  function openSettings(page: SettingsPage | "index") {
    if (route.kind !== "settings" || route.page !== page || route.detail !== undefined) {
      if (!confirmDiscard()) return
      navigate(page === "index" ? "/settings" : `/settings/${page}`, false)
      setRoute({ kind: "settings", page })
    }
    setDrawer(false)
  }

  function openSettingsPath(path: string, replace = false, saved = false) {
    if (!saved && !confirmDiscard()) return
    navigate(path, replace)
    setRoute(currentRoute())
  }

  function returnToWorkspace() {
    if (!confirmDiscard()) return
    const depth = history.state?.settingsDepth
    if (Number.isSafeInteger(depth) && depth > 0) {
      settingsDirty.current = false
      history.go(-depth)
      return
    }
    navigate(settingsReturn.current, true)
    setRoute(currentRoute())
  }

  function returnToSettingsIndex() {
    if (!confirmDiscard()) return
    const distance = history.state?.settingsIndexDistance
    if (Number.isSafeInteger(distance) && distance > 0) {
      settingsDirty.current = false
      history.go(-distance)
      return
    }
    navigate("/settings", true)
    setRoute({ kind: "settings", page: "index" })
  }

  useEffect(() => {
    if (settingsOpen) settingsHeading.current?.focus()
  }, [settingsOpen, settingsIndex])

  const selected = active === undefined ? undefined : sessions.byId.get(active)
  const taskTitle = active === undefined ? undefined : openedMembers.get(active)?.title
  const selectedParent = selected?.origin === "internal" && selected.title == null && selected.preview == null ? selected.parentSessionId : undefined
  useEffect(() => {
    if (active === undefined || selectedParent === undefined || taskTitle !== undefined || phase !== "connected" || !connection.supports("session.branches")) return
    let cancelled = false
    void readDelegationInventory(selectedParent, () => cancelled).then(({ tasks }) => {
      if (cancelled) return
      const matches = tasks.filter(task => task.memberId === active && task.title !== "").sort((a, b) => b.at - a.at)
      const task = matches.find(task => task.state === "running" || task.state === "starting") ?? matches[0]
      if (task) setOpenedMembers(previous => new Map(previous).set(active, { title: task.title, parentId: selectedParent }))
    }, () => {})
    return () => { cancelled = true }
  }, [active, selectedParent, taskTitle, phase])
  const selectedTitle = active === undefined ? undefined : titleFor(selected, taskTitle)
  const conversationSummary = conversation.kind === "session" ? sessions.byId.get(conversation.id) : undefined
  const memberParentId = (conversationSummary?.origin === "internal" ? conversationSummary.parentSessionId : undefined)
    ?? (conversation.kind === "session" ? openedMembers.get(conversation.id)?.parentId : undefined)
  const sessionReadOnly = conversationSummary === undefined || conversationSummary.origin === "internal" || memberParentId !== undefined
  useEffect(() => {
    document.title = settingsOpen ? `${text("Settings", "设置")} — Dim` : active === undefined ? "Dim" : `${selectedTitle} — Dim`
  }, [active, selectedTitle, settingsOpen, locale])

  if (phase === "unauthenticated" || phase === "version-mismatch") {
    return <main className="rw-entry-error"><h1>Dim</h1><p>{phase === "unauthenticated" ? "Open a fresh dimcode web link to connect." : "The App Server uses an incompatible protocol version."}</p></main>
  }

  const newSession = (cwd: string | undefined = selected?.cwd) => select(undefined, false, cwd)
  const newSessionLabel = text("New session", "新建会话")
  const newSessionButton = <button type="button" className="rw-sidebar-icon rw-new-session"
    aria-label={newSessionLabel} title={newSessionLabel} onClick={() => newSession()}><SquarePen size={15} aria-hidden="true" /></button>
  const directoryProps = {
    workspaces, collapsedSessions, branchDirectories, branchErrors, branchPurposes, loadBranchPurpose, active, activeBranch, phase, loaded: directorySettled, error: directoryError || archiveError,
    query, setQuery, runningOnly, setRunningOnly, select, newSession, archiveSession, openArchive: () => openSettings("archived"),
    openSettings: () => openSettings("index"),
    settingsLabel: text("Settings", "设置"),
    toggleSession: (id: string) => {
      setCollapsedSessions((previous) => {
        const next = new Set(previous)
        if (!next.delete(id)) next.add(id)
        return next
      })
    },
    loadBranches: (id: string) => { if (phase === "connected" && connection.supports("session.branches")) void discoverBranches(id) },
    openBranch,
    createBranch: (sessionId: string, branchId: string) => {
      if (active !== sessionId || sessionReadOnly || phase !== "connected" || !connection.supports("session.branch_create")) return undefined
      const session = chat.views[sessionId]
      const branch = branchId === session?.defaultBranchId ? session : session?.branches[branchId]
      const cut = branch?.lastTurnEnd
      if (cut === undefined || branch?.status !== "ready"
        || (branchId !== ROOT_BRANCH_ID && branchId !== session?.defaultBranchId)) return undefined
      return () => {
        setDrawer(false)
        setNewBranch({ sessionId, branchId, cut })
      }
    },
  }
  return (
    <div className="rw-app" data-settings={settingsOpen} data-sidebar-collapsed={collapsed} style={{ "--rw-sidebar-width": `${sidebarWidth}px` } as CSSProperties}
      onKeyDown={(event) => {
        if (!settingsOpen && (event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "b") {
          event.preventDefault()
          if (matchMedia("(max-width: 719px)").matches) setDrawer((open) => !open)
          else ui.sidebarCollapsed = !collapsed
        }
      }}>
      <aside className="rw-sidebar" aria-label="Workspace sessions" hidden={settingsOpen}>
        <div className="rw-sidebar-header">
          <strong className="rw-sidebar-title">Dim</strong>
          <button type="button" className="rw-sidebar-icon" aria-label="Hide workspace sidebar" onClick={() => { ui.sidebarCollapsed = true }}><PanelLeftClose size={16} aria-hidden="true" /></button>
          {newSessionButton}
        </div>
        <SessionDirectory {...directoryProps} />
        <div className="rw-sidebar-resize" role="separator" tabIndex={0} aria-label="Resize workspace sidebar" aria-orientation="vertical"
          aria-valuemin={200} aria-valuemax={400} aria-valuenow={sidebarWidth}
          onKeyDown={(event) => {
            if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return
            event.preventDefault()
            resizeSidebar(sidebarWidth + (event.key === "ArrowLeft" ? -16 : 16))
          }}
          onPointerDown={(event) => {
            if (event.button !== 0) return
            sidebarDrag.current = { x: event.clientX, width: sidebarWidth }
            event.currentTarget.setPointerCapture(event.pointerId)
          }}
          onPointerMove={(event) => {
            const drag = sidebarDrag.current
            if (drag !== undefined) resizeSidebar(drag.width + event.clientX - drag.x)
          }}
          onLostPointerCapture={() => { sidebarDrag.current = undefined }} />
      </aside>
      <main className="rw-main">
        <header className="rw-workspace-header" hidden={settingsOpen}>
          <Drawer isOpen={drawer} onOpenChange={setDrawer}>
            <Button className="rw-mobile-menu" size="sm" variant="tertiary" isIconOnly aria-label="Show workspace sidebar"><Menu size={18} /></Button>
            <Drawer.Backdrop>
              <Drawer.Content placement="left" className="rw-sidebar-drawer">
                <Drawer.Dialog className="rw-sidebar-drawer-dialog" aria-label="Workspace sessions">
                  <header className="rw-sidebar-header">
                    <Drawer.Heading className="rw-sidebar-title">Dim</Drawer.Heading>
                    <button type="button" className="rw-sidebar-icon" aria-label="Close workspace sidebar" onClick={() => setDrawer(false)}><X size={16} aria-hidden="true" /></button>
                    {newSessionButton}
                  </header>
                  <SessionDirectory {...directoryProps} />
                </Drawer.Dialog>
              </Drawer.Content>
            </Drawer.Backdrop>
          </Drawer>
          <Button className="rw-show-sidebar" size="sm" variant="tertiary" isIconOnly aria-label="Show workspace sidebar" onPress={() => { ui.sidebarCollapsed = false }}><Menu size={18} /></Button>
          {selectedTitle && <h1 className="rw-workspace-title" title={selectedTitle}>{selectedTitle}</h1>}
          {phase !== "connected" && <div className="rw-connection" role="status">
            <span>{phase === "reconnecting"
              ? text("Reconnecting…", "正在重连……")
              : phase === "connecting" ? text("Connecting…", "正在连接……") : text("Disconnected", "已断开")}</span>
            {phase !== "connecting" && <Button size="sm" variant="tertiary"
              onPress={() => connection.client.retryNow()}>{text("Reconnect now", "立即重连")}</Button>}
          </div>}
          <div ref={setHistorySlot} className="rw-workspace-history" />
          {newSessionButton}
        </header>
        <div className="rw-panes">
          {route.kind === "new" && <NewSession key={route.cwd ?? ""} preferredWorkspace={route.cwd} workspaces={workspaces.map(({ cwd }) => cwd)} enabled={phase === "connected"} onCreated={select} />}
          {route.kind === "settings" && <div className="rw-settings-layout" data-index={settingsIndex}>
            <header className="rw-settings-header">
              <button type="button" className="rw-sidebar-action rw-settings-back-workspace" onClick={returnToWorkspace}>
                <ArrowLeft size={16} aria-hidden="true" /> {text("Back to workspace", "返回工作区")}
              </button>
              <button type="button" className="rw-sidebar-action rw-settings-back-index" onClick={returnToSettingsIndex}>
                <ArrowLeft size={16} aria-hidden="true" /> {text("Back to settings", "返回设置目录")}
              </button>
              <strong ref={settingsHeading} tabIndex={-1}>{text("Settings", "设置")}</strong>
            </header>
            <nav className="rw-settings-nav" aria-label={text("Settings", "设置")}>
              {settingsPages.map(({ id, en, zh }) => <a key={id} href={`/settings/${id}`}
                aria-current={settingsPage === id && !(compactSettings && settingsIndex) ? "page" : undefined} onClick={(event) => {
                  if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
                  event.preventDefault()
                  openSettings(id)
                }}>{text(en, zh)}<ChevronRight size={15} aria-hidden="true" /></a>)}
            </nav>
            <div className="rw-settings-content">
              {settingsPage === "account" && <AccountSettings text={text} onDirty={markSettingsDirty} />}
              {settingsPage === "appearance" && <AppearanceSettings />}
              {settingsPage === "agent" && <AgentSettings text={text} onDirty={markSettingsDirty} />}
              {settingsPage === "providers" && <ProviderSettings detail={route.detail} text={text} onDirty={markSettingsDirty} open={openSettingsPath} />}
              {settingsPage === "modality" && <ModalitySettings text={text} onDirty={markSettingsDirty} />}
              {settingsPage === "mcp" && <McpSettings text={text} detail={route.detail} onDirty={markSettingsDirty} />}
              {settingsPage === "plugins" && <PluginSettings text={text} detail={route.detail} onDirty={markSettingsDirty} />}
              {settingsPage === "skills" && <SkillSettings text={text} detail={route.detail} />}
              {settingsPage === "permissions" && <PermissionsSettings text={text} onDirty={markSettingsDirty} />}
              {settingsPage === "scheduled" && <ScheduledSettings page={route.schedule ?? { kind: "list" }} text={text}
                onDirty={markSettingsDirty} openSession={select} open={openSettingsPath} />}
              {settingsPage === "archived" && <ArchiveSettings openSession={select} />}
              {settingsPage === "diagnostics" && <DiagnosticsSettings text={text} onDirty={markSettingsDirty} />}
            </div>
          </div>}
          {route.kind === "root" && <p className="rw-session-status" role="status">Loading conversations…</p>}
          {route.kind === "missing" && <section className="rw-new">
            <h1>Page not found</h1>
            <Button variant="secondary" onPress={() => select(undefined)}>Open a new session</Button>
          </section>}
          {conversation.kind === "session" && <SessionPane key={conversation.id} id={conversation.id} active={!settingsOpen} branch={conversation.branchId}
            readOnly={sessionReadOnly} memberParentId={memberParentId} historySlot={historySlot}
            sessionDirectoryError={conversationSummary === undefined && memberParentId === undefined ? directoryError : ""}
            connected={phase === "connected"} openSession={select}
            openMember={(memberId, title) => openDelegatedMember(memberId, title, conversation.id)}
            openBranch={(branchId) => {
              const current = currentRoute()
              if (current.kind === "session" && current.id === conversation.id) openBranch(conversation.id, branchId)
            }}
            newSession={() => select(undefined, false, sessions.byId.get(conversation.id)?.cwd)}
            openSettings={openSettingsPath}
            scheduled={() => {
              const cwd = sessions.byId.get(conversation.id)?.cwd
              openSettingsPath(`/settings/scheduled${cwd === undefined ? "" : `?${new URLSearchParams({ cwd })}`}`)
            }} />}
        </div>
      </main>
      {newBranch && active === newBranch.sessionId && !sessionReadOnly && <ConversationActionDialog action={{ kind: "branch", cut: newBranch.cut, text: "" }}
        close={() => setNewBranch(undefined)} run={async (action, prompt, form) => {
          const id = await chat.createLine(newBranch.sessionId, newBranch.branchId, action.cut, prompt)
          if (form.isConnected) openBranch(newBranch.sessionId, id)
          setNewBranch(undefined)
        }} />}

    </div>
  )
}

function ParentSessionLink({ id, title, open }: { id: string; title: string; open: (id: string) => void }) {
  const locale = useStoreValue(readLocale)
  const text = (en: string, zh: string) => locale === "zh-CN" ? zh : en
  return <a className="rw-parent-session" href={`/chat/${encodeURIComponent(id)}`} onClick={(event) => {
    if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    open(id)
  }}>{text(`Parent · ${title}`, `父会话 · ${title}`)}</a>
}

function ConversationLoading() {
  const locale = useStoreValue(readLocale)
  return <p className="rw-conversation-loading" role="status">
    <span className="rw-conversation-loader" aria-hidden="true">
      <svg viewBox="0 0 45 32"><path fill="currentColor" d={dimMarkPath} /></svg>
    </span>
    <span>{locale === "zh-CN" ? "正在加载会话……" : "Loading conversation…"}</span>
  </p>
}

function SessionPane({ id, active, branch, readOnly, memberParentId, historySlot, sessionDirectoryError, connected, openSession, openMember, openBranch, newSession, scheduled, openSettings }: {
  id: string
  active: boolean
  branch?: string
  readOnly: boolean
  memberParentId?: string
  historySlot: HTMLDivElement | null
  sessionDirectoryError: string
  connected: boolean
  openSession: (id: string) => void
  openMember: (id: string, title: string) => void
  openBranch: (id: string) => void
  newSession: () => void
  scheduled: () => void
  openSettings: (path: string) => void
}) {
  const view = useStoreValue(useCallback(() => {
    const session = chat.views[id]
    return session === undefined ? undefined : { ...session }
  }, [id]))
  const parent = useStoreValue(useCallback(() => {
    const parentId = memberParentId ?? sessions.byId.get(id)?.parentSessionId
    const parentSession = parentId === undefined ? undefined : sessions.byId.get(parentId)
    return parentId === undefined ? undefined : { id: parentId, title: parentSession ? titleFor(parentSession) : parentId }
  }, [id, memberParentId]))
  const [visited, setVisited] = useState<ReadonlySet<string>>(new Set())
  const { directory, error: directoryError } = useExtensionDirectory()
  const selected = useStoreValue(readExtensionSelection)
  const width = useStoreValue(readDetailWidth)
  const extensionTrigger = useRef<HTMLButtonElement>(null)
  const locale = useStoreValue(readLocale)
  const text = (en: string, zh: string) => locale === "zh-CN" ? zh : en
  const showExtension = active && selected !== undefined && !readOnly
  const extension = directory?.extensions.find(({ pluginName }) => pluginName === selected?.pluginName)
  const panel = extension?.panels.find(({ id }) => id === selected?.panelId)
  const center = branch ?? view?.defaultBranchId ?? ROOT_BRANCH_ID
  const centerExists = center === ROOT_BRANCH_ID || center === view?.defaultBranchId || view?.lines.some(({ id }) => id === center)
  const centerName = center === ROOT_BRANCH_ID
    ? view && view.defaultBranchId !== ROOT_BRANCH_ID ? translate("lines.rootBranch") : undefined
    : view?.lines.find(({ id }) => id === center)?.purpose || center
  const conversations = new Set([ROOT_BRANCH_ID, ...visited])
  if (centerExists) conversations.add(center)
  useEffect(() => {
    if (!active || !centerExists) return
    chat.ensureLine(id, center)
    setVisited((previous) => previous.has(center) ? previous : new Set([...previous, center]))
  }, [id, active, center, centerExists, view?.defaultBranchId])

  const hasExtensions = !readOnly && (directory?.extensions.some(({ panels }) => panels.length > 0) || directory?.errors.length || directoryError || showExtension)
  const delegations = useDelegations({ sessionId: id, session: view, active: active && view?.status !== "closed", connected, openMember, openSettings })
  return <div className="rw-session" data-active={active} data-extension={showExtension} inert={!active}
    style={showExtension ? { "--rw-extension-width": `${width}px` } as CSSProperties : undefined}>
    {view !== undefined && view.status !== "closed"
      ? <>
          {historySlot && delegations.history && createPortal(delegations.history, historySlot)}
          <div className="rw-conversation">
            <header className="rw-session-heading">
              {centerName && <p className="rw-centered-line" title={centerName}><GitBranch size={15} aria-hidden="true" /> <span>{centerName}</span></p>}
              {(parent || readOnly || hasExtensions) && <div className="rw-conversation-header rw-conversation-tools">
                {parent && <ParentSessionLink {...parent} open={openSession} />}
                {readOnly && <span className="rw-muted rw-member-readonly">{text("Read-only", "只读")}</span>}
                {sessionDirectoryError && <span className="rw-extension-error">
                  <small className="rw-error" role="alert">{text("Could not load the session directory", "无法加载会话目录")}: {sessionDirectoryError}</small>
                  <Button size="sm" variant="tertiary" isDisabled={!connected}
                    onPress={() => { void sessions.refresh() }}>{text("Retry session directory", "重试加载会话目录")}</Button>
                </span>}
                {hasExtensions && <ExtensionMenu sessionId={id} directory={directory} directoryError={directoryError} connected={connected} active={active} trigger={extensionTrigger}
                  select={(value) => {
                    ui.extension = value
                    ui.detailSessionId = id
                    ui.detailOpen = true
                    ui.detailFocused = true
                  }} />}
              </div>}
            </header>
            <div className="rw-conversation-slot">
              {!centerExists && (view.status === "loading" && !view.retryingCentre ? <ConversationLoading /> : <p className="rw-branch-unavailable">
                {view.retryingCentre || view.status === "failed" ? <>
                  {view.error && <span className="rw-error" role="alert">{view.error}</span>}
                  <button type="button" disabled={!connected || view.retryingCentre} onClick={() => chat.retryCentre(id)}>
                    {translate(view.retryingCentre ? "lines.retrying" : "lines.retryLoading")}
                  </button>
                </> : <>
                  <span role="status">{text("This branch is unavailable.", "此分支不可用。")}</span>
                  <button type="button" onClick={() => openSession(id)}>{text("Return to conversation", "返回会话")}</button>
                </>}
              </p>)}
              {[...conversations].map((branchId) => <div key={branchId} hidden={branchId !== center}>
                <BranchConversation session={view} branchId={branchId} sessionReadOnly={readOnly} active={active && branchId === center}
                  connected={connected} openLine={openBranch} openSession={openSession} newSession={newSession} scheduled={scheduled}
                  openSettings={openSettings} taskChips={branchId === center ? delegations.chips : undefined}
                  taskReference={branchId === center ? delegations.reference : undefined} />
              </div>)}
            </div>
          </div>
          {showExtension && <aside className="rw-workspace-extension" aria-label="Session extension">
            <ExtensionPanel sessionId={id} branchId={center}
              extension={extension} panel={panel} connected={connected} close={() => {
                ui.closeDetail()
                requestAnimationFrame(() => extensionTrigger.current?.focus())
              }} />
          </aside>}
        </>
      : view?.status === "closed" ? <p className="rw-session-status" role="status">This session is closed.</p> : <ConversationLoading />}
  </div>
}

type ConversationAction =
  | { kind: "branch"; cut: number; text: string }
  | { kind: "fork"; cut: number; scope: "before-message" | "after-turn" | "latest-turn"; onApply?: () => void }

function BranchConversation({ session, branchId, active, sessionReadOnly, connected, openLine, openSession, newSession, scheduled, openSettings, taskChips, taskReference }: {
  session: SessionView
  branchId: string
  active: boolean
  sessionReadOnly: boolean
  connected: boolean
  openLine: (id: string) => void
  openSession: (id: string) => void
  newSession: () => void
  scheduled: () => void
  openSettings: (path: string) => void
  taskChips?: ReactNode
  taskReference?: TaskReference
}) {
  const composer = useRef<ComposerHandle>(null)
  const timeline = useRef<TimelineHandle>(null)
  const [action, setAction] = useState<ConversationAction>()
  const isDefault = branchId === session.defaultBranchId
  const branch = isDefault ? session : session.branches[branchId]
  const loading = branch === undefined || branch.status === "loading"
  const centreFailed = loading && session.status === "failed"
  const failed = centreFailed || branch?.status === "failed"
  const retryCentre = isDefault || centreFailed
  const retrying = (isDefault || loading) && session.retryingCentre
  const state = session.lines.find((line) => line.id === branchId)?.state.kind
  const readOnly = state === "creation-failed" || state === "ending" || state?.startsWith("ended") === true
  const ready = connected && branch?.status === "ready"
  const pending = session.approvals.some((entry) => entry.branchId === branchId) || session.questions.some((entry) => entry.branchId === branchId)
  const canCompose = ready && !readOnly && !sessionReadOnly && !pending
  const canBranch = canCompose && (branchId === ROOT_BRANCH_ID || branchId === session.defaultBranchId) && connection.supports("session.branch_create")
  const canForkMessage = ready && !sessionReadOnly && branchId === ROOT_BRANCH_ID && connection.supports("session.fork")
  const forkCut = branch?.lastTurnEnd

  async function perform(selected: ConversationAction, prompt: string, form: HTMLFormElement) {
    if (selected.kind === "branch") {
      const child = await chat.createLine(session.sessionId, branchId, selected.cut, prompt)
      if (form.isConnected) openLine(child)
    } else {
      const forked = await chat.fork(session.sessionId, selected.cut)
      void sessions.refresh()
      if (form.isConnected) openSession(forked)
    }
    setAction(undefined)
  }

  return <><Timeline ref={timeline} sessionId={session.sessionId} active={active} rows={branch?.rows ?? []} queued={branch?.queued ?? []} earlier={branch?.earlier ?? false}
    working={ready && branch?.running && !branch.stopping && !pending}
    loadingEarlier={branch?.loadingEarlier ?? false} historyError={branch?.historyError ?? ""} connected={connected} readOnly={sessionReadOnly || readOnly} retry={branch?.retry}
    actions={{
      taskReference, openLine,
      quote: canCompose ? (text, origin) => composer.current?.quote(text, origin) : undefined,
      branch: canBranch ? (cut, text) => setAction({ kind: "branch", cut, text }) : undefined,
      fork: canForkMessage ? (cut) => setAction({ kind: "fork", cut, scope: "before-message" }) : undefined,
      forkTurn: canForkMessage ? (cut) => setAction({ kind: "fork", cut, scope: "after-turn" }) : undefined,
    }}
    loadEarlier={() => chat.loadEarlier(session.sessionId, branchId)}>
    {(failed || retrying) && <div className="rw-line-load-error">
      {failed && <p className="rw-error" role="alert">{centreFailed ? session.error : branch?.error}</p>}
      <Button size="sm" variant="tertiary" isDisabled={!connected || retrying}
        onPress={() => retryCentre ? chat.retryCentre(session.sessionId) : chat.retryLine(session.sessionId, branchId)}>
        {translate(retrying ? "lines.retrying" : "lines.retryLoading")}
      </Button>
    </div>}
    {sessionReadOnly ? taskChips && <div className="rw-composer-chips">{taskChips}</div> : <Composer ref={composer} session={session} branchId={branchId} connected={connected} active={active} readOnly={readOnly}
      taskChips={taskChips}
      revealCitation={(origin) => timeline.current?.revealCitation(origin) === true} actions={{
      newSession, scheduled,
      branch: canBranch ? async (words) => {
        if (branch?.lastTurnEnd === undefined) throw new Error(translate("lines.noFinishedTurn"))
        openLine(await chat.createLine(session.sessionId, branchId, branch.lastTurnEnd, words))
      } : undefined,
      fork: forkCut !== undefined && branchId === ROOT_BRANCH_ID && connection.supports("session.fork")
        ? (onApply) => setAction({ kind: "fork", cut: forkCut, scope: "latest-turn", onApply })
        : undefined,
      settings: openSettings,
    }} />}
  </Timeline>
  {loading && !failed && !retrying && <ConversationLoading />}
  {active && !sessionReadOnly && action && <ConversationActionDialog action={action} close={() => setAction(undefined)} run={perform} />}
  </>
}

function ConversationActionDialog({ action, close, run }: {
  action: ConversationAction
  close: () => void
  run: (action: ConversationAction, prompt: string, form: HTMLFormElement) => Promise<void>
}) {
  const [draft, setDraft] = useState(action.kind === "branch" ? action.text : "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const branch = action.kind === "branch"
  const prompt = draft.trim()

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || (branch && !prompt)) return
    setBusy(true)
    setError("")
    try {
      await run(action, prompt, event.currentTarget)
      if (action.kind === "fork") action.onApply?.()
    } catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) }
    finally { setBusy(false) }
  }

  return <Modal isOpen onOpenChange={(open) => { if (!open && !busy) close() }}>
    <Modal.Backdrop isDismissable={!busy}>
      <Modal.Container>
        <Modal.Dialog className="rw-conversation-action">
          <form onSubmit={(event) => { void submit(event) }}>
            <Modal.Header><Modal.Heading>{branch ? "Create branch" : "Fork session"}</Modal.Heading></Modal.Header>
            <Modal.Body>
              {branch ? <>
                <p>{translate("chat.branchDescription")}</p>
                <div className="rw-composer rw-new-composer">
                  <OpeningPrompt value={draft} onChange={setDraft} readOnly={busy} autoFocus />
                </div>
              </>
                : <p>{action.scope === "after-turn" ? translate("chat.forkTurnDescription")
                  : action.scope === "before-message" ? "Copy the root conversation up to the point before this message into a new, independent session."
                    : "Copy the root conversation through its last finished turn into a new, independent session."}</p>}
              {error && <p className="rw-error" role="alert">{error}</p>}
            </Modal.Body>
            <Modal.Footer>
              <Button variant="tertiary" isDisabled={busy} onPress={close}>Cancel</Button>
              <Button type="submit" isPending={busy} isDisabled={branch && !prompt}>{branch ? "Create branch" : "Fork"}</Button>
            </Modal.Footer>
          </form>
        </Modal.Dialog>
      </Modal.Container>
    </Modal.Backdrop>
  </Modal>
}

function OpeningPrompt({ value, onChange, readOnly, autoFocus }: {
  value: string
  onChange: (value: string) => void
  readOnly: boolean
  autoFocus?: boolean
}) {
  return <textarea aria-label={translate("chat.composer")} placeholder={translate("composer.sendMessage")}
    value={value} rows={4} readOnly={readOnly} autoFocus={autoFocus} onChange={(event) => onChange(event.target.value)}
    onKeyDown={(event) => {
      if (event.nativeEvent.isComposing || event.keyCode === 229) return
      if (event.key !== "Enter" || event.shiftKey || event.altKey) return
      event.preventDefault()
      event.currentTarget.form?.requestSubmit()
    }} />
}

const absoluteWorkspacePath = /^(?:\/|[A-Za-z]:[\\/]|\\\\[^\\/]+[\\/][^\\/]+)/

function NewSession({ workspaces, preferredWorkspace, enabled, onCreated }: {
  workspaces: string[]
  preferredWorkspace?: string
  enabled: boolean
  onCreated: (id: string) => void
}) {
  const [cwd, setCwd] = useState(preferredWorkspace ?? workspaces[0])
  const [draft, setDraft] = useState("")
  const [files, setFiles] = useState<File[]>([])
  const [created, setCreated] = useState<{ id: string; text: string; files: File[]; submissionId: string }>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [uploadProgress, setUploadProgress] = useState<number>()
  const [workspaceOpen, setWorkspaceOpen] = useState(false)
  const [workspaceQuery, setWorkspaceQuery] = useState("")
  const workspaceOptions = useRef<HTMLDivElement>(null)
  const picker = useRef<HTMLInputElement>(null)
  const [modelChoice] = useState(() => useNewSessionModel(useModels().preview))
  const model = useStoreValue(useCallback(() => modelChoice.model, [modelChoice]))
  const resolution = useStoreValue(useCallback(() => modelChoice.resolution, [modelChoice]))
  const directory = cwd?.trim() ?? ""
  const absolute = absoluteWorkspacePath.test(directory)
  const queryPath = workspaceQuery.trim()
  const query = queryPath.toLowerCase()
  const paths = (absolute && !workspaces.includes(directory) ? [directory, ...workspaces] : workspaces)
    .filter(path => path.toLowerCase().includes(query))
  const customPath = absoluteWorkspacePath.test(queryPath) && !paths.includes(queryPath) ? queryPath : undefined
  const text = draft.trim()
  const canSend = enabled && absolute && (text !== "" || files.length > 0)
  const setupLocked = busy || created !== undefined
  const firstWorkspace = workspaces[0]
  useEffect(() => {
    if (firstWorkspace !== undefined) setCwd((current) => current ?? firstWorkspace)
  }, [firstWorkspace])

  useEffect(() => {
    if (!enabled || !connection.supports("session.model.preview")) return
    if (!absolute) { void modelChoice.refresh(""); return }
    const timer = setTimeout(() => { void modelChoice.refresh(directory) }, 180)
    return () => clearTimeout(timer)
  }, [directory, absolute, enabled, modelChoice])

  function changeWorkspaceOpen(open: boolean) {
    setWorkspaceOpen(open)
    if (!open) setWorkspaceQuery("")
  }

  function chooseWorkspace(path: string) {
    setCwd(path)
    changeWorkspaceOpen(false)
  }

  function addFiles(added: FileList | null) {
    if (!enabled || busy || !added?.length) return
    setFiles(current => [...current, ...Array.from(added)].slice(0, 20))
    setError(files.length + added.length > 20 ? translate("composer.attachmentLimit") : "")
  }

  async function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || !canSend) return
    const form = event.currentTarget
    setBusy(true)
    setError("")
    try {
      const id = created?.id ?? await sessions.create(directory, modelChoice.override)
      const submissionId = created?.text === text && created.files === files ? created.submissionId : crypto.randomUUID()
      setCreated({ id, text, files, submissionId })
      await chat.submit(id, ROOT_BRANCH_ID, text, files.length ? {
        images: files.filter(file => file.type.startsWith("image/")),
        files: files.filter(file => !file.type.startsWith("image/")),
        pastes: [], onProgress: setUploadProgress,
      } : undefined, "queue", submissionId)
      if (form.isConnected) onCreated(id)
    }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) }
    finally { setBusy(false); setUploadProgress(undefined) }
  }

  return <section className="rw-new">
    <h1 className="rw-new-greeting">
      <svg viewBox="0 0 45 32" aria-hidden="true"><path fill="currentColor" d={dimMarkPath} /></svg>
      <span>{translate("composer.newSessionGreeting")}</span>
    </h1>
    <form className="rw-composer rw-new-composer" onDragOver={(event) => {
      if (!event.dataTransfer.types.includes("Files")) return
      event.preventDefault()
      event.dataTransfer.dropEffect = enabled && !busy ? "copy" : "none"
    }} onDropCapture={(event) => {
      if (!event.dataTransfer.types.includes("Files")) return
      event.preventDefault()
      addFiles(event.dataTransfer.files)
    }} onSubmit={(event) => { void send(event) }}>
      <OpeningPrompt value={draft} onChange={setDraft} readOnly={busy} />
      {files.length > 0 && <ul className="rw-files" aria-label={translate("composer.attachFiles")}>
        {files.map((file, index) => <li key={`${file.name}:${index}`}>
          {file.type.startsWith("image/") ? <DraftImage source={file} label={file.name} />
            : <><FileText size={19} aria-hidden="true" /><span className="rw-draft-file">{file.name}</span></>}
          <Button type="button" size="sm" variant="tertiary" isIconOnly isDisabled={busy}
            aria-label={translate("composer.removeFile", { name: file.name })} onPress={() => setFiles(current => current.filter((_, i) => i !== index))}><X size={13} /></Button>
        </li>)}
      </ul>}
      {uploadProgress !== undefined && <progress className="rw-upload-progress" aria-label={translate("composer.uploadingFiles")} max={100} value={uploadProgress} />}
      {!absolute && <p className="rw-muted">{translate("newThread.workspaceRequired")}</p>}
      {resolution.state === "failed" && <p className="rw-muted">{resolution.message}</p>}
      {error && <p className="rw-error" role="alert">{error}</p>}
      <div className="rw-composer-bar rw-new-toolbar">
        <input ref={picker} type="file" multiple hidden onChange={(event) => {
          addFiles(event.target.files)
          event.target.value = ""
        }} />
        <Button type="button" size="sm" variant="tertiary" isIconOnly aria-label={translate("composer.attachFiles")}
          isDisabled={!enabled || busy} onPress={() => picker.current?.click()}><Paperclip size={17} /></Button>
        <Popover isOpen={workspaceOpen} onOpenChange={changeWorkspaceOpen}>
          <Button type="button" size="sm" variant="tertiary" className="rw-new-workspace" isDisabled={setupLocked}
            aria-label={directory ? `${translate("new.workspace")}: ${directory}` : translate("newThread.selectWorkspace")}>
            <Folder size={15} aria-hidden="true" /><span>{directory ? workspaceName(directory) : translate("newThread.selectWorkspace")}</span>
            <ChevronDown size={13} aria-hidden="true" />
          </Button>
          <Popover.Content placement="bottom start" shouldFlip={false} className="rw-controls-menu rw-workspace-picker">
            <Popover.Dialog aria-label={translate("new.workspace")}>
              <label className="rw-model-search">
                <Search size={16} aria-hidden="true" />
                <input autoFocus autoComplete="off" spellCheck={false} aria-label={translate("new.findWorkspace")}
                  placeholder={translate("new.findWorkspace")} value={workspaceQuery} onChange={(event) => setWorkspaceQuery(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.nativeEvent.isComposing || event.keyCode === 229) return
                    if (event.key === "Enter") {
                      event.preventDefault()
                      const path = query ? (paths.find(path => path === queryPath) ?? paths[0] ?? customPath) : undefined
                      if (path) chooseWorkspace(path)
                    } else if (event.key === "ArrowDown") {
                      const first = workspaceOptions.current?.querySelector<HTMLElement>('[role="option"]')
                      if (first) { event.preventDefault(); first.focus() }
                    }
                  }} />
              </label>
              <ListBox ref={workspaceOptions} className="rw-workspace-options" aria-label={translate("new.workspace")}
                selectionMode="single" selectedKeys={paths.includes(directory) ? [directory] : []}
                onSelectionChange={(keys) => {
                  const path = keys === "all" ? undefined : keys.values().next().value
                  if (typeof path === "string") chooseWorkspace(path)
                }}
                renderEmptyState={() => <span className="rw-muted">{translate("new.noWorkspaces")}</span>}>
                {[...paths, ...(customPath ? [customPath] : [])].map(path => <ListBox.Item key={path} id={path}
                  className="rw-workspace-option" textValue={workspaceName(path)} onAction={() => chooseWorkspace(path)}>
                  <Folder size={16} aria-hidden="true" />
                  <span><strong>{path === customPath ? translate("new.useWorkspacePath") : workspaceName(path)}</strong><small>{path}</small></span>
                  {path === directory && <Check size={16} aria-hidden="true" />}
                </ListBox.Item>)}
              </ListBox>
            </Popover.Dialog>
          </Popover.Content>
        </Popover>
        {connection.supports("provider.models.query") && <ModelPicker model={model} disabled={!enabled || setupLocked}
          choose={modelChoice.choose} follow={modelChoice.follow} />}
        <div className="rw-send-actions">
          <Button type="submit" size="sm" variant="primary" isIconOnly aria-label={translate("composer.send")}
            isDisabled={!canSend} isPending={busy}><ArrowUp size={19} aria-hidden="true" /></Button>
        </div>
      </div>
    </form>
  </section>
}
