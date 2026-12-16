import { Button, Drawer, Form, Input, Label, Link, ListBox, Modal, Popover, ProgressBar, SearchField, TextArea, Tooltip } from "@heroui/react"
import { ArrowLeft, ArrowUp, ArrowUpLeft, Check, ChevronDown, ChevronRight, FileText, Folder, GitBranch, Menu, PanelLeftClose, PanelRight, Paperclip, SquarePen, X } from "lucide-react"
import { useCallback, useEffect, useId, useRef, useState, type CSSProperties, type FormEvent, type ReactNode } from "react"
import { translate } from "./i18n"
import { useConfirmation } from "./confirmation"
import { dimMarkPath } from "../components/brand-mark"
import homeIcon from "../components/home-icon.png"
import { useNewSessionModel } from "../features/chat/new-session-model"
import { linkMentions, type FileMention } from "../mentions"
import { readSkills } from "../rpc/general-settings"
import { BRANCH_CREATE_TITLE_FEATURE, ROOT_BRANCH_ID } from "../rpc/protocol"
import { SKILL_TOKEN_PREFIX } from "../skill-token"
import type { SessionView } from "../stores/chat"
import { useModels } from "../stores/models"
import { groupWorkspaces, workspaceName, type CreateSessionEnv } from "../stores/sessions"
import { useUiStore } from "../stores/ui"
import { randomId } from "../uuid"
import { AccountSettings } from "./account-settings"
import { AgentSettings } from "./agent-settings"
import { AppearanceSettings } from "./appearance-settings"
import { ArchiveSettings } from "./archive-settings"
import { Composer, DraftImage, type ComposerHandle } from "./composer"
import { CommandPalette, useCommandPalette, type CommandName, type SkillChoice } from "./composer-commands"
import { ModelPicker, type PickerHandle } from "./composer-controls"
import { DiagnosticsSettings } from "./diagnostics-settings"
import { NewSessionEnvPicker } from "./env-picker"
import { readDelegationInventory, useDelegations, type TaskReference } from "./delegations"
import { ErrorReport, type ErrorReportTarget } from "./error-report"
import { ExtensionMenu, ExtensionPanel, useExtensionDirectory } from "./extensions"
import { FileMentions, projectFileSearch, useFileMentions } from "./file-mentions"
import { McpSettings } from "./mcp-settings"
import { ModalitySettings } from "./modality-settings"
import { PermissionsSettings } from "./permissions-settings"
import { SandboxSettings } from "./sandbox-settings"
import { PluginSettings } from "./plugin-settings"
import { ProviderSettings } from "./provider-settings"
import { archive, chat, connection, errorMessage, readFixedModelConfig, readHiddenBranches, readLocale, readPhase, sessions, useStoreValue } from "./stores"
import { SessionDirectory, titleFor, type BranchDirectory } from "./sidebar"
import { BRANCH_TITLE_LIMIT, lineDisplayName, Lines, prepareBranchTitle } from "../lines"
import { readBranchDetail, readBranches, readDisplayHistory } from "../rpc/read"
import { SkillSettings } from "./skill-settings"
import { ScheduledSettings, type SchedulePage } from "./scheduled-settings"
import { Timeline, type TimelineHandle } from "./timeline"
import { WorkspaceChangesShortcut } from "./workspace-changes"

const ui = useUiStore()
const readSessions = () => sessions.summaries.filter((session) => !archive.hidden.includes(session.sessionId)).map((session) => ({ ...session }))
const readAttachedBranches = () => new Map<string, BranchDirectory>(Object.values(chat.views).flatMap((view) =>
  view.status === "ready" ? [[view.sessionId, { lines: view.lines, defaultBranchId: view.defaultBranchId }]] : []))
const readDirectoryError = () => sessions.error
const readDirectorySettled = () => sessions.loaded || sessions.error !== ""
const readSidebarCollapsed = () => ui.sidebarCollapsed
const readExtensionSelection = () => ui.detailOpen ? ui.extension : undefined
const readDetailWidth = () => ui.detailWidth
const readBranchTitleSupport = () => connection.supports(BRANCH_CREATE_TITLE_FEATURE)
const SIDEBAR_READ_CONCURRENCY = 4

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
  { id: "sandbox", en: "Sandbox", zh: "沙箱" },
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

function sessionPath(id: string, branchId?: string) {
  return `/chat/${encodeURIComponent(id)}${branchId === undefined ? "" : `?${new URLSearchParams({ branch: branchId })}`}`
}

function workspaceReturnPath(): string {
  const path = history.state?.workspaceReturn
  return typeof path === "string" && /^\/(?:chat\/[^?#]+(?:\?[^#]*)?)?$/.test(path) ? path : "/"
}

function historyPosition(): number {
  return history.state?.workspacePosition ?? 0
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
  const settingsOpen = route.kind === "settings"
  const [compactSettings, setCompactSettings] = useState(() => matchMedia("(max-width: 719px)").matches)
  const settingsIndex = route.kind === "settings" && route.page === "index"
  const settingsPage = route.kind === "settings" ? (route.page === "index" ? "appearance" : route.page) : undefined
  const settingsDirty = useRef(false)
  const lastPosition = useRef(historyPosition())
  const markSettingsDirty = useCallback((dirty: boolean) => { settingsDirty.current = dirty }, [])
  const [confirm, dialog] = useConfirmation()
  const confirmDiscard = useCallback(() => confirm(locale === "zh-CN"
    ? "放弃未保存的设置？" : "Discard unsaved settings?"), [confirm, locale])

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
    const workspacePosition = historyPosition() + (replace ? 0 : 1)
    const state = inSettings ? { workspacePosition, workspaceReturn: settingsReturn.current, settingsDepth, settingsIndexDistance } : { workspacePosition }
    if (replace) history.replaceState(state, "", path)
    else history.pushState(state, "", path)
    lastPath.current = path
    lastPosition.current = workspacePosition
    settingsDirty.current = false
  }
  const active = route.kind === "session" ? route.id : undefined
  const activeBranch = route.kind === "session" ? route.branchId : undefined
  const conversation = settingsOpen ? currentRoute(new URL(settingsReturn.current, location.origin)) : route
  const [drawer, setDrawer] = useState(false)
  const [collapsedSessions, setCollapsedSessions] = useState<ReadonlySet<string>>(() => new Set())
  const [discoveredBranches, setDiscoveredBranches] = useState<ReadonlyMap<string, BranchDirectory>>(() => new Map())
  const [branchErrors, setBranchErrors] = useState<ReadonlyMap<string, string>>(() => new Map())
  const [branchNames, setBranchNames] = useState<ReadonlyMap<string, ReadonlyMap<string, string>>>(() => new Map())
  const [forkedSessions, setForkedSessions] = useState<ReadonlySet<string>>(() => new Set())
  const checkedForkMarkers = useRef(new Set<string>())
  const loadingBranches = useRef(new Set<string>())
  const loadingBranchNames = useRef(new Set<string>())
  const sidebarReads = useRef({ active: 0, waiting: [] as (() => void)[] })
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
    async function restore() {
      const destination = location.pathname + location.search
      const position = historyPosition()
      if (position === lastPosition.current && destination === lastPath.current) return
      if (settingsDirty.current) {
        const accepted = await confirmDiscard()
        if (position !== historyPosition() || destination !== location.pathname + location.search) return
        if (!accepted) {
          const distance = lastPosition.current - position
          if (distance) history.go(distance)
          else history.replaceState({ workspaceReturn: settingsReturn.current }, "", lastPath.current)
          return
        }
      }
      settingsDirty.current = false
      lastPath.current = destination
      lastPosition.current = position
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
    checkedForkMarkers.current.clear()
    setDiscoveredBranches((previous) => previous.size ? new Map() : previous)
    setBranchErrors((previous) => previous.size ? new Map() : previous)
    setBranchNames((previous) => previous.size ? new Map() : previous)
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

  async function select(id: string | undefined, replace = false, cwd?: string, branchId?: string) {
    const path = id === undefined ? `/chat/new${cwd === undefined ? "" : `?${new URLSearchParams({ cwd })}`}` : sessionPath(id, branchId)
    if (settingsDirty.current && !await confirmDiscard()) return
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

  const readSidebar = useCallback(async <T,>(read: () => Promise<T>): Promise<T> => {
    const reads = sidebarReads.current
    if (reads.active === SIDEBAR_READ_CONCURRENCY) await new Promise<void>(resolve => reads.waiting.push(resolve))
    else reads.active++
    try {
      return await read()
    } finally {
      const next = reads.waiting.shift()
      if (next === undefined) reads.active--
      else next()
    }
  }, [])

  const attachedBranchesRef = useRef(attachedBranches)
  attachedBranchesRef.current = attachedBranches
  const branchNamesRef = useRef(branchNames)
  branchNamesRef.current = branchNames

  const discoverBranches = useCallback(async (id: string) => {
    if (loadingBranches.current.has(id) || attachedBranchesRef.current.has(id)) return
    loadingBranches.current.add(id)
    setBranchErrors((previous) => {
      if (!previous.has(id)) return previous
      const next = new Map(previous)
      next.delete(id)
      return next
    })
    try {
      const { branches, defaultBranchId } = await readSidebar(() => connection.client.call("session.branches", { sessionId: id }, readBranches))
      const lines = new Lines()
      lines.directory(branches)
      setDiscoveredBranches((previous) => new Map(previous).set(id, { lines: lines.views(), defaultBranchId }))
    } catch (cause) {
      setBranchErrors((previous) => new Map(previous).set(id, errorMessage(cause)))
    } finally {
      loadingBranches.current.delete(id)
    }
  }, [readSidebar])

  const loadBranchName = useCallback(async (sessionId: string, branchId: string) => {
    if (!connection.supports("session.branch.get") || branchNamesRef.current.get(sessionId)?.has(branchId)) return
    const key = JSON.stringify([sessionId, branchId])
    if (loadingBranchNames.current.has(key)) return
    loadingBranchNames.current.add(key)
    try {
      const name = await readSidebar(() => connection.client.call("session.branch.get", { sessionId, branchId }, readBranchDetail))
        .then((detail) => lineDisplayName(detail), () => "")
      setBranchNames((previous) => new Map(previous).set(sessionId, new Map(previous.get(sessionId)).set(branchId, name)))
    } finally {
      loadingBranchNames.current.delete(key)
    }
  }, [readSidebar])

  const loadForkMarker = useCallback(async (sessionId: string) => {
    if (!connection.supports("session.history.display.tail") || checkedForkMarkers.current.has(sessionId)) return
    checkedForkMarkers.current.add(sessionId)
    try {
      const { events } = await readSidebar(() => connection.client.call("session.history.display", {
        sessionId, branchId: ROOT_BRANCH_ID, tail: true, limit: 64,
      }, readDisplayHistory))
      if (events.some(({ content }) => content.kind === "session-forked")) {
        setForkedSessions((previous) => new Set(previous).add(sessionId))
      }
    } catch {
      checkedForkMarkers.current.delete(sessionId)
    }
  }, [readSidebar])

  const loadBranches = useCallback((id: string) => {
    if (connection.phase === "connected" && connection.supports("session.branches")) void discoverBranches(id)
  }, [discoverBranches])

  function archiveSession(id: string) {
    if (!archive.archive(id)) {
      setArchiveError(translate("sidebar.archiveFailed"))
      return
    }
    setArchiveError("")
    if (active === id) select(undefined, true)
  }

  async function openSettings(page: SettingsPage | "index") {
    if (route.kind !== "settings" || route.page !== page || route.detail !== undefined) {
      if (settingsDirty.current && !await confirmDiscard()) return
      navigate(page === "index" ? "/settings" : `/settings/${page}`, false)
      setRoute({ kind: "settings", page })
    }
    setDrawer(false)
  }

  async function openSettingsPath(path: string, replace = false, saved = false) {
    if (!saved && settingsDirty.current && !await confirmDiscard()) return
    navigate(path, replace)
    setRoute(currentRoute())
  }

  async function returnToWorkspace() {
    if (settingsDirty.current && !await confirmDiscard()) return
    const depth = history.state?.settingsDepth
    if (Number.isSafeInteger(depth) && depth > 0) {
      settingsDirty.current = false
      history.go(-depth)
      return
    }
    navigate(settingsReturn.current, true)
    setRoute(currentRoute())
  }

  async function returnToSettingsIndex() {
    if (settingsDirty.current && !await confirmDiscard()) return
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
  const newSessionButton = <Tooltip>
    <Button isIconOnly className="rw-sidebar-icon rw-new-session" aria-label={newSessionLabel} onPress={() => newSession()}>
      <SquarePen size={15} aria-hidden="true" />
    </Button>
    <Tooltip.Content>{newSessionLabel}</Tooltip.Content>
  </Tooltip>
  const directoryProps = {
    workspaces, collapsedSessions, branchDirectories, branchErrors, branchNames, loadBranchName, forkedSessions, loadForkMarker, active, activeBranch, phase, loaded: directorySettled, error: directoryError || archiveError,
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
    loadBranches,
    openBranch,
    archiveBranch: (sessionId: string, branchId: string, title: string) => {
      setArchiveError(archive.archiveBranch({ sessionId, branchId, title }) ? "" : translate("sidebar.branchArchiveFailed"))
    },
  }
  return (
    <div className="rw-app" data-settings={settingsOpen} data-sidebar-collapsed={collapsed} style={{ "--rw-sidebar-width": `${sidebarWidth}px` } as CSSProperties}
      onKeyDown={(event) => {
        if (event.defaultPrevented) return
        if (event.target instanceof Element && event.target.closest('input, textarea, [contenteditable="true"]')) return
        if (!settingsOpen && (event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "b") {
          event.preventDefault()
          if (matchMedia("(max-width: 719px)").matches) setDrawer((open) => !open)
          else ui.sidebarCollapsed = !collapsed
        }
      }}>
      {dialog}
      <aside className="rw-sidebar" aria-label="Workspace sessions" hidden={settingsOpen}>
        <div className="rw-sidebar-header">
          <strong className="rw-sidebar-title">Dim</strong>
          <Button variant="ghost" isIconOnly className="rw-sidebar-icon" aria-label="Hide workspace sidebar" onPress={() => { ui.sidebarCollapsed = true }}><PanelLeftClose size={16} aria-hidden="true" /></Button>
          {newSessionButton}
        </div>
        <SessionDirectory {...directoryProps} activeSurface={!settingsOpen && !collapsed && !compactSettings} />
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
                    <Button variant="ghost" isIconOnly className="rw-sidebar-icon" aria-label="Close workspace sidebar" onPress={() => setDrawer(false)}><X size={16} aria-hidden="true" /></Button>
                    {newSessionButton}
                  </header>
                  <SessionDirectory {...directoryProps} activeSurface={!settingsOpen && drawer} />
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
          {newSessionButton}
        </header>
        <div className="rw-panes">
          {route.kind === "new" && <NewSession key={route.cwd ?? ""} preferredWorkspace={route.cwd} workspaces={workspaces.map(({ cwd }) => cwd)}
            enabled={phase === "connected"} onCreated={select}
            openScheduled={(cwd) => openSettingsPath(`/settings/scheduled?${new URLSearchParams({ cwd })}`)} />}
          {route.kind === "settings" && <div className="rw-settings-layout" data-index={settingsIndex}>
            <header className="rw-settings-header">
              <Button variant="ghost" size="sm" className="rw-sidebar-action rw-settings-back-workspace" onPress={returnToWorkspace}>
                <ArrowLeft size={16} aria-hidden="true" /> {text("Back to workspace", "返回工作区")}
              </Button>
              <Button variant="ghost" size="sm" className="rw-sidebar-action rw-settings-back-index" onPress={returnToSettingsIndex}>
                <ArrowLeft size={16} aria-hidden="true" /> {text("Back to settings", "返回设置目录")}
              </Button>
              <strong ref={settingsHeading} tabIndex={-1}>{text("Settings", "设置")}</strong>
            </header>
            <nav className="rw-settings-nav" aria-label={text("Settings", "设置")}>
              {settingsPages.map(({ id, en, zh }) => <Link key={id} href={`/settings/${id}`}
                aria-current={settingsPage === id && !(compactSettings && settingsIndex) ? "page" : undefined} onClick={(event) => {
                  if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
                  event.preventDefault()
                  openSettings(id)
                }}>{text(en, zh)}<ChevronRight size={15} aria-hidden="true" /></Link>)}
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
              {settingsPage === "sandbox" && <SandboxSettings text={text} onDirty={markSettingsDirty} />}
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
            readOnly={sessionReadOnly} memberParentId={memberParentId}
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
    </div>
  )
}

function ParentSessionLink({ id, title, open }: { id: string; title: string; open: (id: string) => void }) {
  const locale = useStoreValue(readLocale)
  const text = (en: string, zh: string) => locale === "zh-CN" ? zh : en
  return <Link className="rw-parent-session" href={sessionPath(id)} onClick={(event) => {
    if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    open(id)
  }}>{text(`Parent · ${title}`, `父会话 · ${title}`)}</Link>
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

export function SessionPane({ id, active, branch, readOnly, memberParentId, sessionDirectoryError, connected, openSession, openMember, openBranch, newSession, scheduled, openSettings }: {
  id: string
  active: boolean
  branch?: string
  readOnly: boolean
  memberParentId?: string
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
  const overviewTrigger = useRef<HTMLButtonElement>(null)
  const locale = useStoreValue(readLocale)
  const text = (en: string, zh: string) => locale === "zh-CN" ? zh : en
  const showExtension = active && selected !== undefined && !readOnly
  useEffect(() => {
    if (showExtension) ui.detailSessionId = id
  }, [showExtension, id])
  const extension = directory?.extensions.find(({ pluginName }) => pluginName === selected?.pluginName)
  const panel = extension?.panels.find(({ id }) => id === selected?.panelId)
  const center = branch ?? view?.defaultBranchId ?? ROOT_BRANCH_ID
  const centerLine = view?.lines.find(({ id }) => id === center)
  const centerExists = center === ROOT_BRANCH_ID || center === view?.defaultBranchId || centerLine !== undefined
  const parentBranch = centerLine?.parentId
  const centerName = center === ROOT_BRANCH_ID
    ? view && view.defaultBranchId !== ROOT_BRANCH_ID ? translate("lines.rootBranch") : undefined
    : (centerLine && lineDisplayName(centerLine)) || center
  const parentBranchLabel = text("Go to parent branch", "跳转到父分支")
  const conversations = new Set([ROOT_BRANCH_ID, ...visited])
  if (centerExists) conversations.add(center)
  useEffect(() => {
    if (!active || !centerExists) return
    chat.ensureLine(id, center)
    setVisited((previous) => previous.has(center) ? previous : new Set([...previous, center]))
  }, [id, active, center, centerExists, view?.defaultBranchId])

  const hasExtensions = !readOnly && (directory?.extensions.some(({ panels }) => panels.length > 0) || directory?.errors.length || directoryError || showExtension)
  const delegations = useDelegations({ sessionId: id, session: view, active: active && view?.status !== "closed", connected, openMember, openSettings })
  const hiddenBranches = useStoreValue(readHiddenBranches)
  const branchHeading = useId()
  const sessionPane = useRef<HTMLDivElement>(null)
  const [sheet, setSheet] = useState(false)
  const [compactDetails, setCompactDetails] = useState(false)
  useEffect(() => {
    const pane = sessionPane.current!
    if (typeof ResizeObserver === "undefined") return
    const observer = new ResizeObserver(([entry]) => {
      if (!entry) return
      const rem = parseFloat(getComputedStyle(document.documentElement).fontSize)
      setCompactDetails(entry.contentRect.width < 79 * rem)
    })
    observer.observe(pane)
    return () => observer.disconnect()
  }, [])
  useEffect(() => {
    if (!active || !compactDetails) setSheet(false)
  }, [active, compactDetails])

  const visibleLines = view?.lines.filter(({ id: branchId }) => branchId === ROOT_BRANCH_ID || !hiddenBranches.some((entry) =>
    entry.sessionId === id && entry.branchId === branchId)) ?? []
  const hasBranches = visibleLines.some(({ id }) => id !== ROOT_BRANCH_ID)
  const hasChanges = view?.methods.includes("session.files.changes")
  const hasDetails = hasBranches || hasChanges || hasExtensions || delegations.overview !== undefined
  const showDetails = hasDetails && !showExtension
  const detailsLabel = text("Overview", "概览")
  const details = <>
    {hasBranches && <section className="rw-details-section" aria-labelledby={branchHeading}>
      <h2 id={branchHeading}>{text("Branches", "分支")}</h2>
      <ul>{visibleLines.map((line) => {
        const name = line.id === ROOT_BRANCH_ID ? translate("lines.rootBranch") : lineDisplayName(line) || translate("lines.untitledBranch")
        return <li key={line.id}>
          <Button variant="ghost" className="rw-branch-shortcut" aria-current={line.id === center ? "page" : undefined}
            isDisabled={line.state.kind === "creation-failed"} onPress={() => { setSheet(false); openBranch(line.id) }}>
            <GitBranch size={15} aria-hidden="true" />
            <span title={name}>{name}</span>
            {line.id === center ? <Check size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
          </Button>
        </li>
      })}</ul>
    </section>}
    {(hasChanges || hasExtensions) && <div className="rw-overview-links">
      {hasChanges && active && <WorkspaceChangesShortcut sessionId={id} connected={connected} />}
      {hasExtensions && <ExtensionMenu sessionId={id} directory={directory} directoryError={directoryError} connected={connected} active={active} trigger={extensionTrigger}
        select={(value) => {
          setSheet(false)
          ui.extension = value
          ui.detailSessionId = id
          ui.detailOpen = true
          ui.detailFocused = true
        }} />}
    </div>}
    {delegations.overview}
  </>
  return <div ref={sessionPane} className="rw-session" data-active={active} data-extension={showExtension} inert={!active}
    style={showExtension ? { "--rw-extension-width": `${width}px` } as CSSProperties : undefined}>
    {view !== undefined && view.status !== "closed"
      ? <>
          {showDetails && !compactDetails && <aside className="rw-session-details" aria-label={detailsLabel}>
            <h2 className="rw-overview-heading">{detailsLabel}</h2>
            {details}
          </aside>}
          <div className="rw-conversation">
            <header className="rw-session-heading">
              {centerName && (parentBranch != null ? <Link className="rw-centered-line" href={sessionPath(id, parentBranch)}
                aria-label={`${centerName} · ${parentBranchLabel}`} onClick={(event) => {
                  if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
                  event.preventDefault()
                  openBranch(parentBranch)
                }}><GitBranch size={15} aria-hidden="true" /> <span title={parentBranchLabel}>{centerName}</span> <ArrowUpLeft size={13} aria-hidden="true" /></Link>
                : <p className="rw-centered-line" title={centerName}><GitBranch size={15} aria-hidden="true" /> <span>{centerName}</span></p>)}
              {(parent || readOnly || sessionDirectoryError || compactDetails && showDetails) && <div className="rw-conversation-header rw-conversation-tools">
                {parent && <ParentSessionLink {...parent} open={openSession} />}
                {readOnly && <span className="rw-muted rw-member-readonly">{text("Read-only", "只读")}</span>}
                {sessionDirectoryError && <span className="rw-extension-error">
                  <small className="rw-error" role="alert">{text("Could not load the session directory", "无法加载会话目录")}: {sessionDirectoryError}</small>
                  <Button size="sm" variant="tertiary" isDisabled={!connected}
                    onPress={() => { void sessions.refresh() }}>{text("Retry session directory", "重试加载会话目录")}</Button>
                </span>}
                {compactDetails && showDetails && <Modal isOpen={active && sheet} onOpenChange={setSheet}>
                  <Button ref={overviewTrigger} size="sm" variant="tertiary" isIconOnly aria-label={detailsLabel}><PanelRight size={16} aria-hidden="true" /></Button>
                  <Modal.Backdrop>
                    <Modal.Container placement="bottom">
                      <Modal.Dialog className="rw-session-details-sheet" aria-label={detailsLabel}>
                        <Modal.Heading>{detailsLabel}</Modal.Heading>
                        <Modal.CloseTrigger aria-label={text("Close", "关闭")} />
                        {details}
                      </Modal.Dialog>
                    </Modal.Container>
                  </Modal.Backdrop>
                </Modal>}
              </div>}
            </header>
            <div className="rw-conversation-slot">
              {!centerExists && (view.status === "loading" && !view.retryingCentre ? <ConversationLoading /> : <p className="rw-branch-unavailable">
                {view.retryingCentre || view.status === "failed" ? <>
                  {view.error && <span className="rw-error" role="alert">{view.error}</span>}
                  <Button variant="secondary" size="sm" isDisabled={!connected || view.retryingCentre} onPress={() => chat.retryCentre(id)}>
                    {translate(view.retryingCentre ? "lines.retrying" : "lines.retryLoading")}
                  </Button>
                </> : <>
                  <span role="status">{text("This branch is unavailable.", "此分支不可用。")}</span>
                  <Button variant="secondary" size="sm" onPress={() => openSession(id)}>{text("Return to conversation", "返回会话")}</Button>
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
          {delegations.dialog}
          {showExtension && <aside className="rw-workspace-extension" aria-label="Session extension">
            <ExtensionPanel sessionId={id} branchId={center}
              extension={extension} panel={panel} connected={connected} close={() => {
                ui.closeDetail()
                requestAnimationFrame(() => (overviewTrigger.current ?? extensionTrigger.current)?.focus())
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
  const [report, setReport] = useState<ErrorReportTarget>()
  useEffect(() => { if (!active) setReport(undefined) }, [active])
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
  const canReport = active && connected && session.status === "ready" &&
    ["session.report.prepare", "session.report.plan", "session.report.generate", "session.report.cancel"].every((method) => session.methods.includes(method))

  async function perform(selected: ConversationAction, prompt: string, title: string | undefined, form: HTMLFormElement) {
    if (selected.kind === "branch") {
      const child = await chat.createLine(session.sessionId, branchId, selected.cut, prompt, title)
      if (form.isConnected) openLine(child)
    } else {
      const forked = await chat.fork(session.sessionId, selected.cut)
      void sessions.refresh()
      if (form.isConnected) openSession(forked)
    }
    setAction(undefined)
  }

  return <><Timeline ref={timeline} sessionId={session.sessionId} lines={session.lines} active={active} rows={branch?.rows ?? []} queued={branch?.queued ?? []} earlier={branch?.earlier ?? false}
    working={ready && branch?.running && !branch.stopping && !pending}
    loadingEarlier={branch?.loadingEarlier ?? false} historyError={branch?.historyError} connected={connected} readOnly={sessionReadOnly || readOnly} retry={branch?.retry}
    actions={{
      taskReference, openLine,
      report: canReport ? setReport : undefined,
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
  {active && report && <ErrorReport sessionId={session.sessionId} branchId={branchId} target={report} connected={connected} close={() => setReport(undefined)} />}
  </>
}

function ConversationActionDialog({ action, close, run }: {
  action: ConversationAction
  close: () => void
  run: (action: ConversationAction, prompt: string, title: string | undefined, form: HTMLFormElement) => Promise<void>
}) {
  const supportsTitle = useStoreValue(readBranchTitleSupport)
  const [titleDraft, setTitleDraft] = useState("")
  const [draft, setDraft] = useState(action.kind === "branch" ? action.text : "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const titleInputId = useId()
  const titleErrorId = useId()
  const branch = action.kind === "branch"
  const showTitle = branch && supportsTitle
  const hasPrompt = draft.trim() !== ""
  const titleState = showTitle ? prepareBranchTitle(titleDraft) : {}
  const titleProblem = titleState.problem
  const titleError = titleProblem === "line-break"
    ? translate("lines.titleSingleLine")
    : titleProblem === "too-long"
      ? translate("lines.titleTooLong", { max: BRANCH_TITLE_LIMIT })
      : ""

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || (branch && (!hasPrompt || titleProblem !== undefined))) return
    setBusy(true)
    setError("")
    try {
      await run(action, draft, titleState.title, event.currentTarget)
      if (action.kind === "fork") action.onApply?.()
    } catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) }
    finally { setBusy(false) }
  }

  return <Modal isOpen onOpenChange={(open) => { if (!open && !busy) close() }}>
    <Modal.Backdrop isDismissable={!busy}>
      <Modal.Container>
        <Modal.Dialog className="rw-conversation-action">
          <Form onSubmit={(event) => { void submit(event) }}>
            <Modal.Header><Modal.Heading>{branch ? "Create branch" : "Fork session"}</Modal.Heading></Modal.Header>
            <Modal.Body>
              {branch ? <>
                <p>{translate("chat.branchDescription")}</p>
                {showTitle && <div className="rw-branch-title">
                  <Label htmlFor={titleInputId}>{translate("lines.titleLabel")}</Label>
                  <Input id={titleInputId} type="text" placeholder={translate("lines.titlePlaceholder")}
                    value={titleDraft} readOnly={busy}
                    aria-invalid={titleError !== "" || undefined}
                    aria-describedby={titleError ? titleErrorId : undefined}
                    onChange={(event) => setTitleDraft(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key !== "Enter") return
                      event.preventDefault()
                      if (event.nativeEvent.isComposing || event.keyCode === 229 || event.shiftKey || event.altKey) return
                      event.currentTarget.form?.requestSubmit()
                    }} />
                  {titleError && <p id={titleErrorId} className="rw-error" role="alert">{titleError}</p>}
                </div>}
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
              <Button type="submit" isPending={busy} isDisabled={branch && (!hasPrompt || titleProblem !== undefined)}>{branch ? "Create branch" : "Fork"}</Button>
            </Modal.Footer>
          </Form>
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
  return <TextArea aria-label={translate("chat.composer")} placeholder={translate("composer.sendMessage")}
    value={value} rows={4} readOnly={readOnly} autoFocus={autoFocus} onChange={(event) => onChange(event.target.value)}
    onKeyDown={(event) => {
      if (event.nativeEvent.isComposing || event.keyCode === 229) return
      if (event.key !== "Enter" || event.shiftKey || event.altKey) return
      event.preventDefault()
      event.currentTarget.form?.requestSubmit()
    }} />
}

const absoluteWorkspacePath = /^(?:\/|[A-Za-z]:[\\/]|\\\\[^\\/]+[\\/][^\\/]+)/

function NewSession({ workspaces, preferredWorkspace, enabled, onCreated, openScheduled }: {
  workspaces: string[]
  preferredWorkspace?: string
  enabled: boolean
  onCreated: (id: string) => void
  openScheduled: (cwd: string) => void
}) {
  const [cwd, setCwd] = useState(preferredWorkspace ?? workspaces[0])
  const [selectedEnvs, setSelectedEnvs] = useState<CreateSessionEnv[]>([{ target: "local" }])
  const [defaultEnv, setDefaultEnv] = useState("local")
  const [draft, setDraft] = useState("")
  const [files, setFiles] = useState<File[]>([])
  const [created, setCreated] = useState<{ id: string; text: string; files: File[]; submissionId: string }>()
  const selectedEnvsRef = useRef(selectedEnvs)
  selectedEnvsRef.current = selectedEnvs
  const createdRef = useRef(created)
  createdRef.current = created
  useEffect(() => () => {
    if (createdRef.current !== undefined) return
    const pending = selectedEnvsRef.current.filter((entry) => entry.provisionE2b).map((entry) => entry.target)
    if (pending.length > 0) void sessions.releaseDraftE2b(pending)
  }, [])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [uploadProgress, setUploadProgress] = useState<number>()
  const [workspaceOpen, setWorkspaceOpen] = useState(false)
  const [workspaceQuery, setWorkspaceQuery] = useState("")
  const [focused, setFocused] = useState(false)
  const [composing, setComposing] = useState(false)
  const [fileMentions, setFileMentions] = useState<FileMention[]>([])
  const [catalog, setCatalog] = useState<{ cwd: string; skills: SkillChoice[] }>()
  const workspaceOptions = useRef<HTMLDivElement>(null)
  const picker = useRef<HTMLInputElement>(null)
  const messageField = useRef<HTMLTextAreaElement>(null)
  const modelPicker = useRef<PickerHandle>(null)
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
  const text = linkMentions(draft.trim(), fileMentions)
  const includesLocal = selectedEnvs.some((entry) => entry.target === "local")
  const hasCustomEnvs = !(selectedEnvs.length === 1 && selectedEnvs[0]!.target === "local")
  const canSend = enabled && (!includesLocal || absolute) && (text !== "" || files.length > 0)
  const setupLocked = busy || created !== undefined
  const fixedModelConfig = useStoreValue(readFixedModelConfig)
  const canChooseModel = connection.supports("provider.models.query")
  const canChooseEnvs = connection.supports("session.create.envs")
  const canReadSkills = enabled && absolute && connection.supports("skills.catalog")
  const autocomplete = enabled && !busy && !composing
  const available = new Set<CommandName>()
  if (canChooseModel && !setupLocked) available.add("models")
  if (absolute && connection.supports("schedule.list")) available.add("scheduled")
  const mentions = useFileMentions({ cwd: directory }, autocomplete && absolute && connection.supports(projectFileSearch), replace)
  const fileOptionsOpen = mentions.open && !mentions.searching && mentions.options.length > 0
  const palette = useCommandPalette(draft, autocomplete, true, available, catalog?.cwd === directory ? catalog.skills : [], canReadSkills, replace,
    (choice, complete) => {
      if (choice.skill || complete) replace(0, draft.length, choice.skill ? `${SKILL_TOKEN_PREFIX}${choice.name} ` : `/${choice.name}`)
      else if (choice.name === "models") modelPicker.current?.open(() => setDraft(""), () => messageField.current?.focus())
      else if (choice.name === "scheduled") openScheduled(directory)
    })
  const firstWorkspace = workspaces[0]
  useEffect(() => {
    if (firstWorkspace !== undefined) setCwd((current) => current ?? firstWorkspace)
  }, [firstWorkspace])

  useEffect(() => {
    if (!canReadSkills || !focused || catalog?.cwd === directory) return
    let current = true
    void connection.client.call("skills.catalog", { cwd: directory }, readSkills).then(({ entries }) => {
      if (current) setCatalog({ cwd: directory, skills: entries.filter((skill) => skill.enabled && skill.userInvocable && skill.shadowedBy === undefined) })
    }, () => {})
    return () => { current = false }
  }, [catalog, canReadSkills, directory, focused])

  useEffect(() => {
    if (!enabled || !connection.supports("session.model.preview")) return
    if (!absolute) { void modelChoice.refresh(""); return }
    const timer = setTimeout(() => { void modelChoice.refresh(directory) }, 180)
    return () => clearTimeout(timer)
  }, [directory, absolute, enabled, modelChoice])

  function updateSelection(field: HTMLTextAreaElement) {
    const { selectionStart, selectionEnd, value } = field
    const selection = selectionStart === selectionEnd
      ? { before: value.slice(0, selectionStart), at: selectionStart, spaceAfter: value[selectionStart] === " " } : undefined
    palette.update(selection)
    mentions.update(selection)
  }

  function replace(from: number, to: number, value: string, mention?: FileMention) {
    const field = messageField.current
    if (!field) return
    if (mention) {
      setFileMentions((files) => [...files.filter(({ label }) => label !== mention.label), mention])
      if (field.value[to] === " ") to++
    }
    field.setRangeText(value, from, to, "end")
    setDraft(field.value)
    updateSelection(field)
    field.focus()
  }

  function changeWorkspaceOpen(open: boolean) {
    setWorkspaceOpen(open)
    if (!open) setWorkspaceQuery("")
  }

  function chooseWorkspace(path: string) {
    if (path !== directory) setFileMentions([])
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
      const envOptions = hasCustomEnvs
        ? {
          envs: selectedEnvs.map((entry) => entry.target === "local" ? { ...entry, cwd: directory } : entry),
          defaultEnv,
        }
        : undefined
      const id = created?.id ?? await sessions.create(includesLocal ? directory : "", modelChoice.override, envOptions)
      const submissionId = created?.text === text && created.files === files ? created.submissionId : randomId()
      const nextCreated = { id, text, files, submissionId }
      createdRef.current = nextCreated
      setCreated(nextCreated)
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
      <img src={homeIcon} alt="" width={432} height={432} />
      <span>{translate("composer.newSessionGreeting")}</span>
    </h1>
    <form className="rw-composer rw-new-composer rw-home-composer" onDragOver={(event) => {
      if (!event.dataTransfer.types.includes("Files")) return
      event.preventDefault()
      event.dataTransfer.dropEffect = enabled && !busy ? "copy" : "none"
    }} onDropCapture={(event) => {
      if (!event.dataTransfer.types.includes("Files")) return
      event.preventDefault()
      addFiles(event.dataTransfer.files)
    }} onSubmit={(event) => { void send(event) }}>
      {palette.open ? <CommandPalette {...palette} /> : <FileMentions state={mentions} />}
      <TextArea ref={messageField} aria-label={translate("chat.composer")} placeholder={translate("composer.sendMessage")}
        aria-controls={palette.open ? palette.id : fileOptionsOpen ? mentions.listId : undefined}
        aria-activedescendant={palette.open ? palette.activeOption : fileOptionsOpen ? mentions.activeId : undefined}
        value={draft} rows={4} readOnly={busy}
        onFocus={(event) => { setFocused(true); updateSelection(event.currentTarget) }}
        onBlur={() => { setFocused(false); setComposing(false); palette.update(); mentions.blur() }}
        onSelect={(event) => updateSelection(event.currentTarget)}
        onChange={(event) => { setDraft(event.currentTarget.value); updateSelection(event.currentTarget) }}
        onCompositionStart={() => setComposing(true)}
        onCompositionEnd={() => setComposing(false)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing || event.keyCode === 229 || composing || busy) return
          if (mentions.keyDown(event.nativeEvent) || palette.keyDown(event.nativeEvent, true)) { event.preventDefault(); return }
          if (event.key !== "Enter" || event.shiftKey || event.altKey) return
          event.preventDefault()
          if (palette.open) palette.choose(palette.selected)
          else event.currentTarget.form?.requestSubmit()
        }} />
      {files.length > 0 && <ul className="rw-files" aria-label={translate("composer.attachFiles")}>
        {files.map((file, index) => <li key={`${file.name}:${index}`}>
          {file.type.startsWith("image/") ? <DraftImage source={file} label={file.name} />
            : <><FileText size={19} aria-hidden="true" /><span className="rw-draft-file">{file.name}</span></>}
          <Button type="button" size="sm" variant="tertiary" isIconOnly isDisabled={busy}
            aria-label={translate("composer.removeFile", { name: file.name })} onPress={() => setFiles(current => current.filter((_, i) => i !== index))}><X size={13} /></Button>
        </li>)}
      </ul>}
      {uploadProgress !== undefined && <ProgressBar className="rw-upload-progress" aria-label={translate("composer.uploadingFiles")} value={uploadProgress}>
        <ProgressBar.Track><ProgressBar.Fill /></ProgressBar.Track>
      </ProgressBar>}
      {includesLocal && !absolute && <p className="rw-muted">{translate("newThread.workspaceRequired")}</p>}
      {resolution.state === "failed" && <p className="rw-muted">{resolution.message}</p>}
      {error && <p className="rw-error" role="alert">{error}</p>}
      {fixedModelConfig && <p className="rw-muted">{translate("composer.fixedModelConfig")}</p>}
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
              <SearchField autoFocus aria-label={translate("new.findWorkspace")} value={workspaceQuery} onChange={setWorkspaceQuery}>
                <SearchField.Group>
                  <SearchField.SearchIcon />
                  <SearchField.Input autoComplete="off" spellCheck={false} placeholder={translate("new.findWorkspace")} onKeyDown={(event) => {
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
                  <SearchField.ClearButton />
                </SearchField.Group>
              </SearchField>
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
        {canChooseModel && <ModelPicker ref={modelPicker} model={model} disabled={!enabled || setupLocked}
          choose={modelChoice.choose} follow={modelChoice.follow} />}
        {canChooseEnvs && <NewSessionEnvPicker selected={selectedEnvs} defaultEnv={defaultEnv} disabled={!enabled || setupLocked}
          onChange={(envs, nextDefault) => {
            const nextTargets = new Set(envs.map((entry) => entry.target))
            const removed = selectedEnvs
              .filter((entry) => entry.provisionE2b && !nextTargets.has(entry.target))
              .map((entry) => entry.target)
            if (removed.length > 0) void sessions.releaseDraftE2b(removed)
            setSelectedEnvs(envs)
            setDefaultEnv(nextDefault)
          }} />}
        <div className="rw-send-actions">
          <Button type="submit" size="sm" variant="primary" isIconOnly aria-label={translate("composer.send")}
            isDisabled={!canSend} isPending={busy}><ArrowUp size={19} aria-hidden="true" /></Button>
        </div>
      </div>
    </form>
  </section>
}
