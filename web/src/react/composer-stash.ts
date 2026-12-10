import type { Draft } from "./composer-draft"

type SavedDraft = Pick<Draft, "draft" | "files" | "pastes" | "restored" | "mentions" | "quotes" | "literalSlash">
export type StashedDraft = SavedDraft & { id: string }

function isStashedDraft(item: unknown): item is StashedDraft {
  if (item === null || typeof item !== "object") return false
  const value = item as Record<string, unknown>
  return typeof value.id === "string"
    && typeof value.draft === "string"
    && Array.isArray(value.files)
    && Array.isArray(value.pastes)
    && Array.isArray(value.restored)
    && Array.isArray(value.mentions)
    && typeof value.literalSlash === "boolean"
}

export function clearSessionStash(sessionId: string): Promise<void> {
  if (typeof indexedDB === "undefined") return Promise.resolve()
  return new Promise((resolve) => {
    let open: IDBOpenDBRequest
    try { open = indexedDB.open("dim-composer-stash", 1) } catch { resolve(); return }
    open.onupgradeneeded = () => { if (!open.result.objectStoreNames.contains("lines")) open.result.createObjectStore("lines") }
    open.onerror = () => resolve()
    open.onblocked = () => resolve()
    open.onsuccess = () => {
      const db = open.result
      db.onversionchange = () => db.close()
      try {
        const transaction = db.transaction("lines", "readwrite")
        const store = transaction.objectStore("lines")
        const keys = store.getAllKeys()
        const prefix = `${JSON.stringify([sessionId, ""])}`.slice(0, -3)
        keys.onsuccess = () => {
          for (const key of keys.result) {
            if (typeof key === "string" && key.startsWith(prefix)) store.delete(key)
          }
        }
        transaction.oncomplete = () => { db.close(); resolve() }
        transaction.onabort = () => { db.close(); resolve() }
      } catch {
        db.close()
        resolve()
      }
    }
  })
}

export function editStash<T>(sessionId: string, branchId: string, edit: (entries: StashedDraft[]) => { entries: StashedDraft[]; result: T }): Promise<{ entries: StashedDraft[]; result: T }>
export function editStash(sessionId: string, branchId: string): Promise<StashedDraft[]>
export function editStash<T>(sessionId: string, branchId: string, edit?: (entries: StashedDraft[]) => { entries: StashedDraft[]; result: T }): Promise<{ entries: StashedDraft[]; result: T } | StashedDraft[]> {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open("dim-composer-stash", 1)
    open.onupgradeneeded = () => { if (!open.result.objectStoreNames.contains("lines")) open.result.createObjectStore("lines") }
    open.onerror = () => reject(open.error)
    open.onblocked = () => reject(new Error("Stash database is blocked by another tab"))
    open.onsuccess = () => {
      const db = open.result
      db.onversionchange = () => db.close()
      try {
        const transaction = db.transaction("lines", edit ? "readwrite" : "readonly")
        const store = transaction.objectStore("lines")
        const key = JSON.stringify([sessionId, branchId])
        const request = store.get(key)
        let result: { entries: StashedDraft[]; result: T } | StashedDraft[]
        let failure: unknown
        transaction.oncomplete = () => { db.close(); resolve(result) }
        transaction.onabort = () => { db.close(); reject(failure ?? transaction.error) }
        request.onsuccess = () => {
          const entries: StashedDraft[] = Array.isArray(request.result) ? request.result.filter(isStashedDraft) : []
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
      } catch (error) {
        db.close()
        reject(error)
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
