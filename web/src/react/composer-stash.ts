import type { Draft } from "./composer-draft"

type SavedDraft = Pick<Draft, "draft" | "files" | "pastes" | "restored" | "mentions" | "quotes" | "literalSlash">
export type StashedDraft = SavedDraft & { id: string }

export function editStash<T>(sessionId: string, branchId: string, edit: (entries: StashedDraft[]) => { entries: StashedDraft[]; result: T }): Promise<{ entries: StashedDraft[]; result: T }>
export function editStash(sessionId: string, branchId: string): Promise<StashedDraft[]>
export function editStash<T>(sessionId: string, branchId: string, edit?: (entries: StashedDraft[]) => { entries: StashedDraft[]; result: T }): Promise<{ entries: StashedDraft[]; result: T } | StashedDraft[]> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open("dim-composer-stash", 1)
    open.onupgradeneeded = () => { open.result.createObjectStore("lines") }
    open.onerror = () => reject(open.error)
    open.onsuccess = () => {
      const db = open.result
      const transaction = db.transaction("lines", edit ? "readwrite" : "readonly")
      const store = transaction.objectStore("lines")
      const key = JSON.stringify([sessionId, branchId])
      const request = store.get(key)
      let result: { entries: StashedDraft[]; result: T } | StashedDraft[]
      let failure: unknown
      transaction.oncomplete = () => { db.close(); resolve(result) }
      transaction.onabort = () => { db.close(); reject(failure ?? transaction.error) }
      request.onsuccess = () => {
        const entries: StashedDraft[] = request.result ?? []
        if (!edit) { result = entries; return }
        try {
          const next = edit(entries)
          result = next
          if (next.entries.length) store.put(next.entries, key)
          else store.delete(key)
        } catch (error) {
          failure = error
          transaction.abort()
        }
      }
    }
  })
}

export function stashDraft({ draft, files, pastes, restored, mentions, quotes, literalSlash }: Draft): StashedDraft {
  const id = Array.from(crypto.getRandomValues(new Uint32Array(4)), (part) => part.toString(16).padStart(8, "0")).join("")
  return { id, draft, files, pastes, restored, mentions, quotes, literalSlash }
}

export function mergeStashedDraft(current: Draft, saved: StashedDraft): SavedDraft {
  const prefix = current.draft && saved.draft ? `${current.draft}\n\n` : current.draft
  const batch = current.restored.reduce((latest, image) => Math.max(latest, image.batch), 0)
  return {
    draft: prefix + saved.draft,
    files: [...current.files, ...saved.files],
    pastes: [...current.pastes, ...saved.pastes],
    restored: [...current.restored, ...saved.restored.map((image) => ({ ...image, at: prefix.length + image.at, batch: batch + image.batch }))],
    mentions: [...new Map([...saved.mentions, ...current.mentions].map((mention) => [mention.label, mention])).values()],
    quotes: [...(current.quotes ?? []), ...(saved.quotes ?? []).map((quote) => typeof quote === "string" || quote.at === undefined
      ? quote : { ...quote, at: quote.at + prefix.length })],
    literalSlash: current.draft ? current.literalSlash || (saved.draft !== "" && current.draft.startsWith("/")) : saved.literalSlash,
  }
}
