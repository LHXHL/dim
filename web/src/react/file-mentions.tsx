import { File, Folder } from "lucide-react"
import { useEffect, useId, useLayoutEffect, useState, type KeyboardEvent, type RefObject } from "react"
import { mentionTrigger, type FileMention, type MentionTrigger } from "../mentions"
import type { FileCandidate } from "../rpc/protocol"
import { translate } from "./i18n"
import { chat } from "./stores"

export function useFileMentions(sessionId: string, enabled: boolean, replace: (text: string, mention?: FileMention) => void) {
  const [trigger, setTrigger] = useState<MentionTrigger>()
  const [dismissed, setDismissed] = useState<string>()
  const [options, setOptions] = useState<FileCandidate[]>([])
  const [active, setActive] = useState(0)
  const [error, setError] = useState("")
  const [settled, setSettled] = useState<string>()
  const [caret, setCaret] = useState<{ field: HTMLTextAreaElement; position: number }>()
  const listId = useId()
  const key = trigger && `${trigger.start}:${trigger.query}`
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

  useLayoutEffect(() => {
    if (!caret) return
    caret.field.focus()
    caret.field.setSelectionRange(caret.position, caret.position)
    update(caret.field)
    setCaret(undefined)
  }, [caret])

  useEffect(() => {
    if (open && options.length > 0) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" })
  }, [open, activeId, options.length])

  function update(field: HTMLTextAreaElement) {
    const next = enabled && field.selectionStart === field.selectionEnd ? mentionTrigger(field.value, field.selectionStart) : undefined
    if (next?.start !== trigger?.start || next?.query !== trigger?.query) setDismissed(undefined)
    setTrigger(next)
  }

  function choose(field: HTMLTextAreaElement, candidate: FileCandidate) {
    if (!trigger || searching) return
    const label = `@${candidate.relativePath}`
    const inserted = candidate.dir ? `${label}/` : `${label} `
    replace(field.value.slice(0, trigger.start) + inserted + field.value.slice(field.selectionStart),
      candidate.dir ? undefined : { label, path: candidate.absolutePath })
    setCaret({ field, position: trigger.start + inserted.length })
  }

  function keyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (!open || event.nativeEvent.isComposing || event.altKey || event.shiftKey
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
      choose(event.currentTarget, option)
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

export function FileMentions({ state, field }: { state: ReturnType<typeof useFileMentions>; field: RefObject<HTMLTextAreaElement | null> }) {
  if (!state.open) return null
  const choose = (candidate: FileCandidate) => {
    const element = field.current
    if (element !== null) state.choose(element, candidate)
  }
  return <>
    {state.error && <p className="rw-error" role="status">{state.error}</p>}
    {state.searching && <p className="rw-muted" role="status">{translate("composer.searchingFiles")}</p>}
    {!state.searching && state.options.length > 0 && <ul className="rw-file-mentions" id={state.listId} role="listbox" aria-label="Workspace files">
      {state.options.map((candidate, index) => <li key={candidate.absolutePath} id={`${state.listId}-${index}`}
        role="option" aria-selected={state.active === index} onMouseDown={(event) => event.preventDefault()}
        onClick={() => choose(candidate)}>
        {candidate.dir ? <Folder size={15} /> : <File size={15} />}<span>{candidate.relativePath}{candidate.dir ? "/" : ""}</span>
      </li>)}
    </ul>}
  </>
}
