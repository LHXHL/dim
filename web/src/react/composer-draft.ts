import { shallowReactive, watch } from "@vue/reactivity"
import { useMemo, useSyncExternalStore } from "react"
import type { RecalledImage } from "../features/chat/recall"
import type { FileMention } from "../mentions"
import type { DraftCitation } from "./citation"

export type Draft = {
  draft: string
  files: File[]
  pastes: string[]
  restored: RecalledImage[]
  mentions: FileMention[]
  quotes?: (DraftCitation | string)[]
  literalSlash: boolean
  busy: boolean
  uploadProgress?: number
  submissionId?: string
}

export const emptyDraft: Draft = { draft: "", files: [], pastes: [], restored: [], mentions: [], quotes: undefined, literalSlash: false, busy: false, submissionId: undefined }
const drafts = shallowReactive(new Map<string, Draft>())

export function forgetSessionDrafts(sessionId: string): void {
  const prefix = `${JSON.stringify([sessionId, ""])}`.slice(0, -3)
  for (const key of drafts.keys()) {
    if (key.startsWith(prefix)) drafts.delete(key)
  }
}

export function useComposerDraft(sessionId: string, branchId: string) {
  const store = useMemo(() => {
    const key = JSON.stringify([sessionId, branchId])
    const read = () => drafts.get(key) ?? emptyDraft
    return {
      read,
      subscribe: (notify: () => void) => watch(read, notify),
      write(change: Partial<Draft>) {
        const contentChanged = "draft" in change || "files" in change || "pastes" in change
          || "restored" in change || "mentions" in change || "quotes" in change
        const next = { ...read(), ...change, ...(contentChanged && !("submissionId" in change) ? { submissionId: undefined } : {}) }
        if (next.busy || next.draft || next.files.length || next.pastes.length || next.restored.length) drafts.set(key, next)
        else drafts.delete(key)
      },
    }
  }, [sessionId, branchId])
  return [useSyncExternalStore(store.subscribe, store.read), store] as const
}
