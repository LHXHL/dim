import { shallowRef } from "@vue/reactivity"
import { defineStore } from "#workspace-store"

const STORAGE_KEY = "dim-web.archive.v1"
const BRANCH_KEY = "dim-web.branch-archive.v1"

type ArchivedBranch = { sessionId: string; branchId: string; title: string }

function isArchivedBranch(item: unknown): item is ArchivedBranch {
  return item !== null && typeof item === "object"
    && "sessionId" in item && typeof item.sessionId === "string"
    && "branchId" in item && typeof item.branchId === "string"
    && "title" in item && typeof item.title === "string"
}

function localArchive<T>(key: string, isEntry: (item: unknown) => item is T) {
  function read(): T[] | undefined {
    let raw: string | null
    try {
      raw = localStorage.getItem(key)
    } catch {
      return undefined
    }
    try {
      const value: unknown = JSON.parse(raw ?? "null")
      return Array.isArray(value) ? value.filter(isEntry) : []
    } catch {
      return []
    }
  }
  const hidden = shallowRef<T[]>(read() ?? [])

  /**
   * Applies a change to the key's current value rather than the in-memory copy.
   * Sequential changes from two open tabs are preserved; simultaneous writes
   * remain last-writer-wins because localStorage has no cross-tab compare-and-set.
   */
  function change(update: (current: T[]) => T[] | undefined): boolean {
    const current = read()
    if (current === undefined) return false
    const next = update(current)
    try {
      if (next !== undefined) localStorage.setItem(key, JSON.stringify(next))
      hidden.value = next ?? current
      return true
    } catch {
      return false
    }
  }

  function refresh(changedKey: string | null) {
    if (changedKey !== key && changedKey !== null) return
    const next = read()
    if (next !== undefined) hidden.value = next
  }
  return { hidden, change, refresh }
}

/** The Session and branch rows this browser hides (web-workspace §4.4). */
export const useArchiveStore = defineStore("archive", () => {
  const { hidden, change, refresh } = localArchive(STORAGE_KEY, (item): item is string => typeof item === "string")
  const { hidden: hiddenBranches, change: changeBranches, refresh: refreshBranches } = localArchive(BRANCH_KEY, isArchivedBranch)

  if (typeof window !== "undefined") {
    window.addEventListener("storage", ({ key }) => {
      refresh(key)
      refreshBranches(key)
    })
  }

  function has(sessionId: string): boolean {
    return hidden.value.includes(sessionId)
  }

  /** Hides the Session's row; the Session itself is untouched. */
  function archive(sessionId: string): boolean {
    return change((current) => current.includes(sessionId) ? undefined : [...current, sessionId])
  }

  /** Shows a hidden Session again. */
  function restore(sessionId: string): boolean {
    return change((current) => current.includes(sessionId) ? current.filter((id) => id !== sessionId) : undefined)
  }

  /** Drops markers the daemon does not list; no Session is deleted. */
  function drop(sessionIds: string[]): boolean {
    const stale = new Set(sessionIds)
    return change((current) => {
      const next = current.filter((id) => !stale.has(id))
      return next.length === current.length ? undefined : next
    })
  }

  function archiveBranch(entry: ArchivedBranch): boolean {
    return changeBranches((current) => current.some(({ sessionId, branchId }) => sessionId === entry.sessionId && branchId === entry.branchId)
      ? undefined : [...current, entry])
  }

  function restoreBranch(sessionId: string, branchId: string): boolean {
    return changeBranches((current) => current.filter((entry) => entry.sessionId !== sessionId || entry.branchId !== branchId))
  }

  function dropBranches(sessionId: string): boolean {
    return changeBranches((current) => {
      const next = current.filter((entry) => entry.sessionId !== sessionId)
      return next.length === current.length ? undefined : next
    })
  }

  return { hidden, hiddenBranches, has, archive, restore, drop, archiveBranch, restoreBranch, dropBranches }
})
