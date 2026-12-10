import { watch } from "@vue/reactivity"
import { useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react"
import { useAppearanceStore } from "../stores/appearance"
import { useArchiveStore } from "../stores/archive"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { useSessionsStore } from "../stores/sessions"
import { appLocale } from "./i18n"

export const appearance = useAppearanceStore()
export const archive = useArchiveStore()
export const connection = useConnectionStore()
export const sessions = useSessionsStore()
export const chat = useChatStore()

export const readOnline = () => connection.phase === "connected"
export const readPhase = () => connection.phase
export const readLocale = () => appLocale.value
export const readTheme = () => appearance.resolvedTheme
export const readWorkspaces = () => sessions.workspaces
export const readHiddenBranches = () => archive.hiddenBranches
export const readReminders = () => connection.supports("schedule.list")

export const errorMessage = (cause: unknown) => cause instanceof Error ? cause.message : String(cause)

export function useDirtyGuard(dirty: boolean, onDirty: (dirty: boolean) => void) {
  const notify = useRef(onDirty)
  notify.current = onDirty
  useLayoutEffect(() => {
    notify.current(dirty)
  }, [dirty])
  useLayoutEffect(() => () => notify.current(false), [])
}

export function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() => matchMedia(query).matches)
  useEffect(() => {
    const media = matchMedia(query)
    setMatches(media.matches)
    const change = (event: MediaQueryListEvent) => setMatches(event.matches)
    media.addEventListener("change", change)
    return () => media.removeEventListener("change", change)
  }, [query])
  return matches
}

function sameSnapshot(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true
  if (left === null || right === null || typeof left !== "object" || typeof right !== "object") return false
  if (Array.isArray(left) && Array.isArray(right)) {
    return left.length === right.length && left.every((item, index) => Object.is(item, right[index]))
  }
  if (left instanceof Map && right instanceof Map) {
    if (left.size !== right.size) return false
    for (const [key, value] of left) if (!right.has(key) || !Object.is(value, right.get(key))) return false
    return true
  }
  if (Object.getPrototypeOf(left) !== Object.prototype || Object.getPrototypeOf(right) !== Object.prototype) return false
  const a = left as Record<string, unknown>
  const b = right as Record<string, unknown>
  const keys = Object.keys(a)
  return keys.length === Object.keys(b).length && keys.every((key) => Object.hasOwn(b, key) && Object.is(a[key], b[key]))
}

export function useStoreValue<T>(read: () => T): T {
  const store = useMemo(() => {
    let snapshot = read()
    return {
      read: () => snapshot,
      subscribe: (listener: () => void) => {
        let tracked = false
        return watch(() => {
          const value = read()
          if (!tracked) {
            tracked = true
            if (!sameSnapshot(snapshot, value)) {
              snapshot = value
              queueMicrotask(listener)
            }
          }
          return value
        }, (next) => {
          snapshot = next
          listener()
        }, { scheduler: queueMicrotask })
      },
    }
  }, [read])
  return useSyncExternalStore(store.subscribe, store.read)
}
