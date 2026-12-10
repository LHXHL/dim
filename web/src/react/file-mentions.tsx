import { File, Folder } from "lucide-react"
import { useEffect, useId, useState } from "react"
import { mentionTrigger, type FileMention, type MentionTrigger } from "../mentions"
import { RpcError } from "../rpc/client"
import type { FileCandidate } from "../rpc/protocol"
import { readFileCandidates } from "../rpc/read"
import { translate } from "./i18n"
import type { PromptEditorHandle, PromptSelection } from "./prompt-editor"
import { chat, connection } from "./stores"

export const projectFileSearch = "workspace.files.search_project"

export function useFileMentions(scope: { sessionId: string } | { cwd: string }, enabled: boolean, replace: PromptEditorHandle["insertMention"]) {
  const sessionId = "sessionId" in scope ? scope.sessionId : undefined
  const cwd = "cwd" in scope ? scope.cwd : undefined
  const [trigger, setTrigger] = useState<(MentionTrigger & { at: number })>()
  const [dismissed, setDismissed] = useState<string>()
  const [options, setOptions] = useState<FileCandidate[]>([])
  const [active, setActive] = useState(0)
  const [error, setError] = useState("")
  const [settled, setSettled] = useState<string>()
  const listId = useId()
  const key = trigger && JSON.stringify([sessionId, cwd, trigger.at - trigger.query.length, trigger.query])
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
      const search = sessionId !== undefined ? chat.searchFiles(sessionId, trigger.query)
        : connection.client.call(projectFileSearch, { cwd, query: trigger.query, limit: 20 }, readFileCandidates)
      void search.then((found) => {
        if (!current) return
        setOptions(found)
        setSettled(key)
      }, (cause) => {
        if (!current) return
        setOptions([])
        setError(cause instanceof RpcError && cause.appError === "project_not_authorized"
          ? translate("composer.filesProjectNotAuthorized") : cause instanceof Error ? cause.message : String(cause))
        setSettled(key)
      })
    }, 80)
    return () => { current = false; clearTimeout(timeout) }
  }, [open, key, sessionId, cwd])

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
    if ((searching && (event.key === "Enter" || event.key === "Tab")) || (cwd !== undefined && options.length === 0 && event.key === "Enter")) {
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
    listId, activeId, options, active, open, searching, error, update, choose, keyDown, project: cwd !== undefined,
    blur: () => { setTrigger(undefined); setDismissed(undefined) },
  }
}

export function FileMentions({ state }: { state: ReturnType<typeof useFileMentions> }) {
  if (!state.open) return null
  if (state.project && (state.searching || state.error || !state.options.length)) return <div className="rw-command-palette">
    <p className="rw-command-empty" role="status">{state.searching ? translate("composer.searchingFiles")
      : state.error || translate("composer.noMatchingFiles")}</p>
  </div>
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
