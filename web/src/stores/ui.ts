import { ref, watch } from "@vue/reactivity"
import { defineStore } from "#workspace-store"
import { useAppearanceStore } from "./appearance"

export type SidebarSortBy = "recentActive" | "recentCreated"

const STORAGE_KEY = "dim-web.ui.v1"
const DETAIL_MIN = 320
const DETAIL_MAX = 720

type ExtensionSelection = { pluginName: string; panelId: string }

type Persisted = {
  extension?: ExtensionSelection
  sidebarCollapsed: boolean
  collapsedWorkspaces: string[]
  lastSessionId: string | undefined
  detailOpen: boolean
  detailWidth: number
  sidebarSortBy: SidebarSortBy
}

function readPersisted(): Persisted {
  const fallback: Persisted = { sidebarCollapsed: false, collapsedWorkspaces: [], lastSessionId: undefined, detailOpen: false, detailWidth: 420, sidebarSortBy: "recentActive" }
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null")
    if (value === null || typeof value !== "object") return fallback
    const stored = value as Record<string, unknown>
    const width = typeof stored.detailWidth === "number" && Number.isFinite(stored.detailWidth)
      ? Math.min(DETAIL_MAX, Math.max(DETAIL_MIN, stored.detailWidth))
      : fallback.detailWidth
    return {
      sidebarCollapsed: stored.sidebarCollapsed === true,
      collapsedWorkspaces: Array.isArray(stored.collapsedWorkspaces) ? stored.collapsedWorkspaces.filter((item): item is string => typeof item === "string") : [],
      lastSessionId: typeof stored.lastSessionId === "string" ? stored.lastSessionId : undefined,
      detailOpen: stored.detailOpen === true,
      extension: stored.extension !== null && typeof stored.extension === "object" && "pluginName" in stored.extension && "panelId" in stored.extension && typeof stored.extension.pluginName === "string" && typeof stored.extension.panelId === "string" ? { pluginName: stored.extension.pluginName, panelId: stored.extension.panelId } : undefined,
      detailWidth: width,
      sidebarSortBy: stored.sidebarSortBy === "recentCreated" ? "recentCreated" : "recentActive",
    }
  } catch {
    return fallback
  }
}

export const useUiStore = defineStore("ui", () => {
  const persisted = readPersisted()
  const sidebarCollapsed = ref(persisted.sidebarCollapsed)
  const collapsedWorkspaces = ref(persisted.collapsedWorkspaces)
  const lastSessionId = ref(persisted.lastSessionId)
  const extension = ref(persisted.extension)
  const detailOpen = ref(persisted.detailOpen)
  const detailSessionId = ref<string | undefined>(undefined)
  const detailWidth = ref(persisted.detailWidth)
  const sidebarSortBy = ref<SidebarSortBy>(persisted.sidebarSortBy)
  const detailFocused = ref(false)

  watch([sidebarCollapsed, collapsedWorkspaces, lastSessionId, detailOpen, detailWidth, extension, sidebarSortBy], () => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify({
        sidebarCollapsed: sidebarCollapsed.value,
        collapsedWorkspaces: collapsedWorkspaces.value,
        lastSessionId: lastSessionId.value,
        detailOpen: detailOpen.value,
        extension: extension.value,
        detailWidth: detailWidth.value,
        sidebarSortBy: sidebarSortBy.value,
      }))
    } catch {
    }
  }, { deep: true })

  useAppearanceStore()

  function isWorkspaceExpanded(cwd: string): boolean {
    return !collapsedWorkspaces.value.includes(cwd)
  }

  function toggleWorkspace(cwd: string): void {
    collapsedWorkspaces.value = isWorkspaceExpanded(cwd)
      ? [...collapsedWorkspaces.value, cwd]
      : collapsedWorkspaces.value.filter((item) => item !== cwd)
  }

  function followDefault(_sessionId: string, _branchId: string): void {}

  function closeDetail(): void {
    detailOpen.value = false
    detailFocused.value = false
  }

  function resetSessionTabs(sessionId: string): void {
    if (detailSessionId.value !== sessionId) return
    detailSessionId.value = undefined
    if (detailOpen.value) detailOpen.value = false
    detailFocused.value = false
  }

  return {
    sidebarCollapsed, lastSessionId, detailSessionId,
    isWorkspaceExpanded, toggleWorkspace, sidebarSortBy,
    extension, detailOpen, detailWidth, detailFocused,
    followDefault, closeDetail, resetSessionTabs,
  }
})
