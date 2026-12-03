import { File, Folder } from "lucide-react"
import { useEffect, useId, useState } from "react"
import { mentionTrigger, type FileMention, type MentionTrigger } from "../mentions"
import type { FileCandidate } from "../rpc/protocol"
import { translate } from "./i18n"
import type { PromptEditorHandle, PromptSelection } from "./prompt-editor"
import { chat } from "./stores"

export function useFileMentions(sessionId: string, enabled: boolean, replace: PromptEditorHandle["insertMention"]) {
  const [trigger, setTrigger] = useState<(MentionTrigger & { at: number })>()
  const [dismissed, setDismissed] = useState<string>()
  const [options, setOptions] = useState<FileCandidate[]>([])
  const [active, setActive] = useState(0)
  const [error, setError] = useState("")
  const [settled, setSettled] = useState<string>()
  const listId = useId()
  const key = trigger && `${trigger.at - trigger.query.length}:${trigger.query}`
  const open = enabled && trigger !== undefined && key !== dismissed
  const searching = open && settled !== key
  const activeId = `${listId}-${active}`

  useEffect(() => {
    setActive(0)
    setError("")
    if (!open || !trigger) {
      setOptions([])
      setSettled(undefined)
      return
    }
    let current = true
    const timeout = window.setTimeout(() => {
      void chat.searchFiles(sessionId, trigger.query).then((found) => {
        if (!current) return
        setOptions(found)
        setSettled(key)
      }, (cause) => {
        if (!current) return
        setOptions([])
        setError(cause instanceof Error ? cause.message : String(cause))
        setSettled(key)
      })
    }, 80)
    return () => { current = false; clearTimeout(timeout) }
  }, [open, key, sessionId])

  useEffect(() => {
    if (open && options.length > 0) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" })
  }, [open, activeId, options.length])

  function update(selection?: PromptSelection) {
    const next = enabled && selection ? mentionTrigger(selection.before, selection.before.length) : undefined
    const nextTrigger = next && selection ? { ...next, at: selection.at } : undefined
    if (nextTrigger?.at !== trigger?.at || nextTrigger?.query !== trigger?.query) {
      setDismissed(undefined)
      setTrigger(nextTrigger)
    }
  }

  function choose(candidate: FileCandidate) {
    if (!trigger || searching) return
    const label = `@${candidate.relativePath}`
    const inserted = candidate.dir ? `${label}/` : `${label} `
    const mention: FileMention | undefined = candidate.dir ? undefined : { label, path: candidate.absolutePath }
    replace(trigger.at - trigger.query.length - 1, trigger.at, inserted, mention)
  }

  function keyDown(event: KeyboardEvent) {
    if (!open || event.isComposing || event.altKey || event.shiftKey
      || ((event.metaKey || event.ctrlKey) && event.key !== "Enter")) return false
    if (searching && (event.key === "Enter" || event.key === "Tab")) {
      // A search still on its way cannot answer Enter: the draft keeps its
      // half-typed mention instead of sending it as a message.
      event.preventDefault()
      event.stopPropagation()
      return true
    }
    if (event.key === "Escape") {
      setDismissed(key)
    } else if (options.length && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
      setActive((index) => (index + (event.key === "ArrowDown" ? 1 : options.length - 1)) % options.length)
    } else if (options.length && (event.key === "Enter" || event.key === "Tab")) {
      const option = options[active]
      if (!option) return false
      choose(option)
    } else return false
    event.preventDefault()
    event.stopPropagation()
    return true
  }

  return {
    listId, activeId, options, active, open, searching, error, update, choose, keyDown,
    blur: () => { setTrigger(undefined); setDismissed(undefined) },
  }
}

export function FileMentions({ state }: { state: ReturnType<typeof useFileMentions> }) {
  if (!state.open) return null
  return <>
    {state.error && <p className="rw-error" role="status">{state.error}</p>}
    {state.searching && <p className="rw-muted" role="status">{translate("composer.searchingFiles")}</p>}
    {!state.searching && state.options.length > 0 && <ul className="rw-file-mentions" id={state.listId} role="listbox" aria-label="Workspace files">
      {state.options.map((candidate, index) => <li key={candidate.absolutePath} id={`${state.listId}-${index}`}
        role="option" aria-selected={state.active === index} onMouseDown={(event) => event.preventDefault()}
        onClick={() => state.choose(candidate)}>
        {candidate.dir ? <Folder size={15} /> : <File size={15} />}<span>{candidate.relativePath}{candidate.dir ? "/" : ""}</span>
      </li>)}
    </ul>}
  </>
}
