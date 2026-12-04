import { Button, Dropdown } from "@heroui/react"
import { ArrowUp, ChevronDown, FileText, Image as ImageIcon, ListOrdered, Paperclip, Square, X } from "lucide-react"
import { useCallback, useEffect, useEffectEvent, useId, useImperativeHandle, useLayoutEffect, useRef, useState, type FormEvent, type Ref } from "react"
import { alwaysCommand, fileGrant } from "../approvals"
import { RpcError } from "../rpc/client"
import { moveImageOffsets, restoreQueuedContent, type RecalledImage } from "../features/chat/recall"
import { translate } from "./i18n"
import { citationText, restoreCitations, type CitationOrigin, type CitationTarget, type DraftCitation } from "./citation"
import { linkMentions, type FileMention } from "../mentions"
import type { TimelineRow } from "../projection"
import { emptyDraft, useComposerDraft, type Draft } from "./composer-draft"
import { editStash, mergeStashedDraft, stashDraft, type StashedDraft } from "./composer-stash"
import { StashPanel } from "./composer-stash-panel"
import { type ApprovalRequest, type AskQuestion, type CitationRange, type MemberApprovalDescriptor, type PendingQuestion, type QueuedInput, type QuestionAnswer, type SubmitMode } from "../rpc/protocol"
import { SKILL_TOKEN_PREFIX } from "../skill-token"
import type { SessionView } from "../stores/chat"
import { useComposerStore } from "../stores/composer"
import { useModels } from "../stores/models"
import { useToastStore } from "../stores/toast"
import { FileMentions, useFileMentions } from "./file-mentions"
import { CommandPalette, commandChoices, commandOrder, contextCommand, goalCommand, loopCommand, takesWords, type CommandChoice, type CommandName, type SkillChoice } from "./composer-commands"
import { ModelPicker, PermissionPicker, type PickerHandle } from "./composer-controls"
import { PromptEditor, type PromptEditorHandle } from "./prompt-editor"
import { chat, connection, useStoreValue } from "./stores"

const composerSettings = useComposerStore()
const readSendMode = () => composerSettings.sendMode
const inlinePasteBytes = 16 * 1024
const maximumPasteBytes = 10 * 1024 * 1024
const maximumImages = 20

function reportComposerError(cause: unknown) {
  useToastStore().push({ tone: "danger", title: cause instanceof Error ? cause.message : String(cause), persistent: true })
}

export type ComposerHandle = { quote: (text: string, origin?: CitationOrigin) => void }

export function DraftImage({ source, label }: { source: File | string; label: string }) {
  const [url, setUrl] = useState("")
  const [failed, setFailed] = useState("")
  useEffect(() => {
    if (typeof source === "string") return
    const preview = URL.createObjectURL(source)
    setUrl(preview)
    return () => URL.revokeObjectURL(preview)
  }, [source])
  const src = typeof source === "string" ? source : url
  return <span className="rw-draft-image" title={label}>
    {src && src !== failed ? <img src={src} alt={label} onError={() => setFailed(src)} />
      : <span role="img" aria-label={label}><ImageIcon size={20} aria-hidden="true" /></span>}
  </span>
}

export function Composer({ session, connected, branchId, active = true, readOnly = false, actions, revealCitation, taskChips, ref }: {
  session: SessionView
  connected: boolean
  branchId: string
  active?: boolean
  readOnly?: boolean
  taskChips?: React.ReactNode
  revealCitation?: (origin: CitationTarget) => boolean
  actions: {
    newSession: () => void
    scheduled: () => void
    branch?: (words: string) => Promise<void>
    fork?: (onApply: () => void) => void
    settings?: (path: string) => void
  }
  ref?: Ref<ComposerHandle>
}) {
  const [{ draft, files, pastes, restored, mentions: fileMentions, quotes, literalSlash, uploadProgress, busy }, store] = useComposerDraft(session.sessionId, branchId)
  const [stopping, setStopping] = useState(false)
  const [focused, setFocused] = useState(false)
  const [composing, setComposing] = useState(false)
  const [selectedCommand, setSelectedCommand] = useState(0)
  const [skills, setSkills] = useState<readonly SkillChoice[]>([])
  const [stash, setStash] = useState<StashedDraft[]>([])
  const [stashOpen, setStashOpen] = useState(false)
  const commandId = useId()
  const picker = useRef<HTMLInputElement>(null)
  const messageField = useRef<PromptEditorHandle>(null)
  const form = useRef<HTMLFormElement>(null)
  const modelPicker = useRef<PickerHandle>(null)
  const permissionPicker = useRef<PickerHandle>(null)
  const recalled = useRef<{ id: string; draft: Draft } | null>(null)
  const historyLoad = useRef<AbortController | null>(null)
  const branch = branchId === session.defaultBranchId ? session : session.branches[branchId]
  const enabled = connected && session.status === "ready" && branch?.status === "ready"
  const sendMode = useStoreValue(readSendMode)
  const alternate = sendMode === "steer" ? "queue" : "steer"
  const approval = session.approvals.find((request) => request.branchId === branchId)
  const questions = session.questions.filter((ask) => ask.branchId === branchId)
  const hasAttachment = session.methods.includes("attachment.put")
  const prompt = approval !== undefined || questions.length > 0
  const queued = branch?.queued ?? []
  const canWithdraw = enabled && !readOnly && session.methods.includes("session.input.withdraw")
  const hasDraft = draft.trim() !== "" || files.length > 0 || pastes.length > 0 || restored.length > 0
  const canStash = active && !readOnly && !prompt && !composing && !busy
  useEffect(() => {
    if (!active) return
    let current = true
    void editStash(session.sessionId, branchId).then((entries) => { if (current) setStash(entries) }, () => {})
    return () => { current = false }
  }, [active, session.sessionId, branchId])
  const canSendNow = enabled && branch?.running && !branch.stopping && !busy && !prompt && !readOnly
    && (hasDraft || queued.length > 0) && (queued.length === 0 || canWithdraw)
  const canChooseModel = branchId === session.defaultBranchId && connection.supports("provider.models.query") && connection.supports("session.model.update")
  const permission = branchId === session.defaultBranchId && connection.supports("session.permission.get") && connection.supports("session.permission.update")
    ? session.permission : undefined
  const canReadSkills = enabled && connection.supports("session.skills")
  const [models] = useState(useModels)
  const currentModel = branch?.model
  const efforts = useStoreValue(useCallback(() => models.providers?.find(({ providerId }) => providerId === currentModel?.providerId)
    ?.models.find(({ id }) => id === currentModel?.modelId)?.reasoningEfforts, [models, currentModel]))
  useEffect(() => {
    if (!enabled || !canChooseModel || currentModel === undefined) return
    void models.load(currentModel)
    return () => models.clear()
  }, [enabled, canChooseModel, models, currentModel])
  useEffect(() => {
    if (!canReadSkills) return
    let current = true
    void chat.sessionSkills(session.sessionId, branchId).then((items) => {
      if (current) setSkills(items.filter(({ userInvocable }) => userInvocable))
    }, () => { if (current) setSkills([]) })
    return () => { current = false }
  }, [canReadSkills, session.sessionId, branchId])
  const available = new Set<CommandName>(["new"])
  if (canChooseModel) available.add("models")
  if (permission !== undefined) available.add("permissions")
  if (actions.branch) available.add("branch")
  if (actions.fork) available.add("fork")
  if (connection.supports("schedule.list")) available.add("scheduled")
  if (canChooseModel && efforts?.length) available.add("effort")
  if (session.methods.includes("session.context.compact")) available.add("compact")
  if (session.methods.includes("session.context.usage")) available.add("usage")
  if (session.methods.includes("session.goal.set")) available.add("goal")
  if (session.methods.includes("session.loop.start")) available.add("loop")
  const choices = enabled && !composing && !literalSlash && !prompt && !readOnly && !busy
    ? commandChoices(draft, available, canReadSkills ? skills : []) : []
  const menuOpen = focused && choices.length > 0
  const activeCommand = Math.min(selectedCommand, choices.length - 1)

  function updateDraft(text: string, mention?: FileMention, quotes?: DraftCitation[]) {
    const positions = restored.length ? moveImageOffsets(draft, text, restored) : []
    store.write({ draft: text, quotes, restored: restored.map((image, index) => ({ ...image, at: positions[index]! })),
      literalSlash: literalSlash && text.startsWith("/"),
      mentions: mention ? [...fileMentions.filter(({ label }) => label !== mention.label), mention] : fileMentions })
  }
  const mentions = useFileMentions(session.sessionId, enabled && !readOnly && !busy && !prompt && session.methods.includes("session.files.search"),
    (from, to, text, mention) => messageField.current?.insertMention(from, to, text, mention))

  const showStash = stashOpen && active && !readOnly && !prompt && !menuOpen && !mentions.open
  useEffect(() => { setStashOpen(false) }, [draft, active, readOnly, prompt, menuOpen, mentions.open])
  useLayoutEffect(() => {
    if (recalled.current?.draft === store.read()) messageField.current?.focus("end")
  }, [store, draft])
  useEffect(() => () => { historyLoad.current?.abort() }, [store, active, enabled, prompt, readOnly])

  function recallPrompt(event: KeyboardEvent): boolean {
    if ((event.key !== "ArrowUp" && event.key !== "ArrowDown") || event.shiftKey || event.altKey || event.metaKey || event.ctrlKey) return false
    const direction = event.key === "ArrowUp" ? "up" : "down"
    const current = store.read()
    const position = recalled.current?.draft === current ? recalled.current : null
    if ((!position && current.draft !== "") || queued.length || current.files.length || current.pastes.length || current.restored.length ||
      !messageField.current?.atHistoryEdge(direction)) return false
    if (direction === "down") historyLoad.current?.abort()
    else if (historyLoad.current && !historyLoad.current.signal.aborted) return true

    function step(rows: readonly TimelineRow[]): boolean {
      const entries: Extract<TimelineRow, { kind: "user" }>[] = []
      for (const row of rows) {
        if (row.kind !== "user" || row.pending === "submitted" || !row.text.trim()) continue
        if (entries.at(-1)?.text === row.text) entries.pop()
        entries.push(row)
      }
      let index = position ? entries.findIndex((row) => row.inputId === position.id) : -1
      if (position && index < 0) {
        for (let i = entries.length - 1; i >= 0; i--) {
          if (entries[i]!.text === current.draft) { index = i; break }
        }
      }
      if (direction === "down" && index < 0) return false
      const entry = entries[direction === "up" ? (index < 0 ? entries.length : index) - 1 : index + 1]
      if (!entry && direction === "up") return false
      const text = entry?.text ?? ""
      store.write({ draft: text, mentions: [], quotes: entry?.citations && restoreCitations(text, entry.citations), literalSlash: text.startsWith("/") })
      recalled.current = entry ? { id: entry.inputId, draft: store.read() } : null
      mentions.blur()
      return true
    }

    if (step(branch?.rows ?? [])) return true
    if (direction === "down" || !branch?.earlier) return false
    const request = new AbortController()
    historyLoad.current = request
    void (async () => {
      while (await chat.loadEarlier(session.sessionId, branchId)) {
        if (request.signal.aborted || store.read() !== current || !messageField.current?.atHistoryEdge(direction)) break
        const latest = chat.views[session.sessionId]
        const line = latest?.defaultBranchId === branchId ? latest : latest?.branches[branchId]
        if (!line || line.queued.length || step(line.rows) || !line.earlier) break
      }
      if (historyLoad.current === request) historyLoad.current = null
    })()
    return true
  }

  const onStashShortcut = useEffectEvent((event: KeyboardEvent) => {
    if (event.key.toLowerCase() !== "s" || !(event.metaKey || event.ctrlKey) || event.shiftKey || event.altKey) return
    event.preventDefault()
    event.stopPropagation()
    if (!canStash || event.repeat || event.isComposing || event.keyCode === 229 || menuOpen || mentions.open) return
    if (document.querySelector('[role="dialog"], [role="alertdialog"], [role="menu"]')) return
    if (event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]') &&
      !form.current?.contains(event.target)) return
    if (hasDraft) void updateStash("save")
    else if (stash.length === 1) void updateStash("restore", stash[0]!.id)
    else setStashOpen((open) => !open)
  })
  useEffect(() => {
    if (!active || readOnly) return
    const keydown = (event: KeyboardEvent) => onStashShortcut(event)
    window.addEventListener("keydown", keydown, true)
    return () => window.removeEventListener("keydown", keydown, true)
  }, [active, readOnly])

  useImperativeHandle(ref, () => ({
    quote(text, origin) {
      if (!store.read().busy) messageField.current?.quote(text, origin)
    },
  }), [store])

  const focusComposer = useCallback(() => messageField.current?.focus(), [])

  async function operate(action: () => Promise<void>) {
    if (store.read().busy) return
    store.write({ busy: true })
    try {
      await action()
    } catch (cause) {
      reportComposerError(cause)
    } finally {
      store.write({ busy: false, uploadProgress: undefined })
    }
  }

  async function updateStash(action: "save" | "restore" | "remove", id?: string) {
    const current = store.read()
    if (!canStash || current.busy || (action === "save" && !hasDraft)) return
    store.write({ busy: true })
    try {
      const { entries, result: draft } = await editStash<Partial<Draft> | undefined>(session.sessionId, branchId, (saved) => {
        if (action === "save") {
          if (saved.length >= 100) throw "full"
          const entries = [stashDraft(current), ...saved]
          return { entries, result: emptyDraft }
        }
        const entry = saved.find((entry) => entry.id === id)
        const entries = saved.filter((entry) => entry.id !== id)
        if (action !== "restore" || !entry) return { entries, result: undefined }
        const draft = mergeStashedDraft(current, entry)
        if (draft.files.length > maximumImages) throw "images"
        return { entries, result: draft }
      })
      setStash(entries)
      const focusInDrawer = document.activeElement?.closest(".rw-stash")
      if (draft !== undefined) {
        store.write(draft)
        setStashOpen(false)
        mentions.blur()
        if (action === "restore" || focusInDrawer) {
          requestAnimationFrame(() => messageField.current?.focus(draft.draft !== current.draft && action === "restore" ? "end" : undefined))
        }
      } else if (entries.length === 0) {
        setStashOpen(false)
        if (focusInDrawer) requestAnimationFrame(focusComposer)
      }
    } catch (cause) {
      reportComposerError(translate(cause === "full" ? "composer.stashFull" : cause === "images" ? "composer.imageLimit" : "composer.stashFailed"))
    } finally {
      store.write({ busy: false })
    }
  }

  async function setEffort(value: string) {
    const outcome = await chat.setEffort(session.sessionId, value, branchId)
    useToastStore().push({ tone: "success", title: translate("command.effortSet", { outcome, value }) })
  }

  function addImages(added: readonly File[]) {
    const images = added.filter((file) => file.type.startsWith("image/"))
    const room = Math.max(0, maximumImages - files.length)
    if (images.length > room) reportComposerError(translate("composer.imageLimit"))
    else if (images.length !== added.length) reportComposerError(translate("composer.onlyImages"))
    const kept = images.slice(0, room)
    if (kept.length > 0) store.write({ files: [...files, ...kept] })
  }

  function commandApplied() {
    if (store.read().draft === draft) updateDraft("")
  }

  async function runCommand(name: CommandName, words: string): Promise<void> {
    if (!available.has(name)) {
      throw new Error(translate(name === "effort" ? "command.effortUnavailable"
        : name === "branch" ? "composer.branchUnavailable" : "command.failed"))
    }
    switch (name) {
      case "new": actions.newSession(); break
      case "scheduled": actions.scheduled(); break
      case "fork": actions.fork?.(commandApplied); return
      case "models": modelPicker.current?.open(commandApplied, focusComposer); return
      case "permissions": permissionPicker.current?.open(commandApplied, focusComposer); return
      case "branch": await actions.branch?.(words); break
      case "compact":
      case "usage":
      case "goal":
      case "loop": {
        const title = name === "goal" ? await goalCommand(session.sessionId, branchId, words)
          : name === "loop" ? await loopCommand(session.sessionId, branchId, words)
          : await contextCommand(name, session.sessionId, branchId)
        useToastStore().push({ tone: "info", title, persistent: true })
        break
      }
      case "effort": {
        if (!words) useToastStore().push({ tone: "info", title: translate("command.effortChoices", { choices: efforts?.join(", ") ?? "" }), persistent: true })
        else if (efforts?.includes(words)) await setEffort(words)
        else throw new Error(translate(/\s/.test(words) ? "command.effortUsage" : "command.effortUnknown"))
        break
      }
    }
    updateDraft("")
  }

  function selectCommand(choice: CommandChoice, complete: boolean) {
    if (choice.skill || complete || takesWords(choice.name)) {
      const prefix = choice.skill ? SKILL_TOKEN_PREFIX : "/"
      const space = choice.skill || takesWords(choice.name) ? " " : ""
      updateDraft(`${prefix}${choice.name}${space}`)
      setSelectedCommand(0)
      messageField.current?.focus()
    } else void operate(() => runCommand(choice.name, ""))
  }

  function handleCommand(): boolean {
    if (literalSlash || composing) return false
    const match = /^\/([a-z]+)(?:\s+([\s\S]*))?$/i.exec(draft)
    if (!match) return false
    const input = match[1]!.toLowerCase()
    const name = commandOrder.find((command) => command === input || (command === "scheduled" && input === "schedule"))
    if (name === undefined) return false
    const words = match[2]?.trim() ?? ""
    if (name === "branch" && words === "" && available.has(name)) {
      selectCommand({ name }, true)
      return true
    }
    if (words !== "" && !takesWords(name)) {
      reportComposerError(translate("command.failed"))
      return true
    }
    void operate(() => runCommand(name, words))
    return true
  }

  async function submitDraft(text: string, images: RecalledImage[], mode: SubmitMode, draftQuotes: Draft["quotes"]) {
    if (!text.trim() && files.length === 0 && pastes.length === 0 && images.length === 0) return
    let cursor = 0
    let body = ""
    const citations: CitationRange[] = []
    function append(until: number) {
      for (const quote of draftQuotes ?? []) {
        if (typeof quote === "string" || quote.at === undefined || quote.at < cursor) continue
        const payload = citationText(quote)
        if (quote.at + payload.length > until || !text.startsWith(payload, quote.at)) continue
        body += linkMentions(text.slice(cursor, quote.at), fileMentions)
        const start = body.length
        body += payload
        if (quote.origin && citations.length < 100) {
          const { id, sourceOffset } = quote.origin
          citations.push({ sourceId: id, ...(sourceOffset === undefined ? {} : { sourceOffset }), start, quoteEnd: start + quote.block.length, end: body.length })
        }
        cursor = quote.at + payload.length
      }
      body += linkMentions(text.slice(cursor, until), fileMentions)
      cursor = until
    }
    const placements = [...images].sort((a, b) => a.at - b.at || b.batch - a.batch).map((image) => {
      append(Math.max(cursor, Math.min(image.at, text.length)))
      return { ...image, at: body.length }
    })
    append(text.length)
    await chat.submit(session.sessionId, branchId, body, { images: files, pastes, restored: placements,
      ...(citations.length ? { citations } : {}),
      onProgress: (uploadProgress) => store.write({ uploadProgress }) }, mode)
    store.write({ ...emptyDraft, busy: true })
    mentions.blur()
  }

  function submit(mode: SubmitMode) {
    if (enabled && !prompt && !readOnly && hasDraft && !store.read().busy && !composing && !handleCommand()) {
      void operate(() => submitDraft(draft, restored, mode, quotes))
    }
  }

  function withdraw(input: QueuedInput, steer: boolean) {
    if (!canWithdraw) return
    void operate(async () => {
      const original = session.methods.includes("session.sources") ? { steerSequence: input.sequence } : { steer: input.user }
      const result = await chat.withdrawInput(session.sessionId, branchId, input.id, steer ? original : undefined)
      if (result.status === "notHeld") reportComposerError(translate("queue.notHeld"))
    })
  }

  function sendNow() {
    if (!canSendNow) return
    void operate(async () => {
      const batch = restored.reduce((latest, image) => Math.max(latest, image.batch), 0) + 1
      let next = { draft, images: restored, next: 0 }
      let nextQuotes = quotes ?? []
      for (const input of queued) {
        const result = await chat.withdrawInput(session.sessionId, branchId, input.id, undefined)
        if (result.status !== "deleted") continue
        const insertion = next.next
        const recalled = restoreQueuedContent(next.draft, next.images, input.content, insertion, batch)
        const delta = recalled.next - insertion
        nextQuotes = [
          ...nextQuotes.map((quote) => typeof quote !== "string" && quote.at !== undefined && quote.at >= insertion
            ? { ...quote, at: quote.at + delta } : quote),
          ...restoreCitations(recalled.draft, recalled.citations ?? []),
        ].sort((left, right) => (typeof left === "string" ? Infinity : left.at ?? Infinity) -
          (typeof right === "string" ? Infinity : right.at ?? Infinity))
        next = recalled
        store.write({ draft: next.draft, restored: next.images, quotes: nextQuotes })
      }
      if (next.draft.trim() === "" && next.images.length === 0 && files.length === 0 && pastes.length === 0) {
        reportComposerError(translate("queue.notHeld"))
        return
      }
      try { await chat.stop(session.sessionId, branchId) }
      catch (cause) {
        throw new Error(translate("composer.sendNowFailed", { error: cause instanceof Error ? cause.message : String(cause) }))
      }
      await submitDraft(next.draft, next.images, "queue", nextQuotes)
    })
  }

  async function stopRun() {
    if (!enabled || stopping) return
    setStopping(true)
    try { await chat.stop(session.sessionId, branchId) }
    catch (cause) { reportComposerError(cause) }
    finally { setStopping(false) }
  }

  return <>
    {(taskChips || queued.length > 0) && <div className="rw-composer-chips">
      {queued.length > 0 && <details className="rw-queue-drawer">
        <summary className="rw-dock-chip">
          <ListOrdered size={14} aria-hidden="true" />{translate("queue.title")} <span className="rw-queue-count">{queued.length}</span>
          <span className="rw-dock-chip-caret" aria-hidden="true"><ChevronDown size={13} /></span>
        </summary>
        <ul className="rw-queue" aria-label={translate("queue.title")}>
          {queued.map((input, index) => <li key={input.id}>
            <span onMouseEnter={(event) => {
              const preview = event.currentTarget
              preview.title = preview.scrollWidth > preview.clientWidth ? input.text : ""
            }}>{input.text || "Attachment"}</span>
            {index === 0 && branch?.running && <Button size="sm" variant="ghost" className="rw-queue-steer" isDisabled={!canWithdraw || busy}
              onPress={() => withdraw(input, true)}>{translate("queue.steer")}</Button>}
            <Button size="sm" variant="ghost" isDisabled={!canWithdraw || busy}
              aria-label={translate("queue.removeNumber", { number: index + 1 })} onPress={() => withdraw(input, false)}>{translate("queue.remove")}</Button>
          </li>)}
        </ul>
      </details>}
      {taskChips}
    </div>}
    {approval && <Approval key={approval.requestId} request={approval} sessionId={session.sessionId} enabled={enabled && !readOnly}
      methods={session.methods} canEnableFullAccess={permission !== undefined && permission.preset !== "full-access"} />}
    {!approval && questions.map((question) => <Question key={`${question.requestId}:${question.callId}`} question={question} sessionId={session.sessionId} enabled={enabled && !readOnly} />)}
    {prompt && branch?.running && <div className="rw-prompt-stop">
      <Button size="sm" variant="tertiary" isDisabled={!enabled || stopping || branch.stopping} onPress={() => { void stopRun() }}>
        <Square size={13} />{translate(stopping || branch.stopping ? "composer.stoppingResponse" : "composer.stopResponse")}
      </Button>
    </div>}
    {readOnly && !prompt && <p className="rw-notice">This line has ended.</p>}
    <form ref={form} className="rw-composer" hidden={prompt || readOnly} onDragOver={(event) => {
      if (hasAttachment && enabled && !store.read().busy && event.dataTransfer.types.includes("Files")) event.preventDefault()
    }} onDropCapture={(event) => {
      if (!hasAttachment || !event.dataTransfer.types.includes("Files")) return
      if (!enabled || store.read().busy) return
      event.preventDefault()
      addImages(Array.from(event.dataTransfer.files))
    }} onSubmit={(event: FormEvent) => {
      event.preventDefault()
      submit(branch?.running ? sendMode : "queue")
    }}>
      {menuOpen && <CommandPalette id={commandId} choices={choices} selected={activeCommand}
        choose={(index) => selectCommand(choices[index]!, false)} />}
      {showStash && <StashPanel form={form} entries={stash} canEdit={canStash} canSave={hasDraft} composing={composing}
        close={() => setStashOpen(false)} save={() => { void updateStash("save") }}
        restore={(id) => { void updateStash("restore", id) }} remove={(id) => { void updateStash("remove", id) }} />}
      <div className="rw-message-field">
      {draft.trim() && <span className="rw-resting-draft" aria-hidden="true">{draft.trimStart().split(/\r?\n/, 1)[0]}</span>}
      <PromptEditor
        ref={messageField}
        label={translate("chat.composer")}
        placeholder={translate("composer.sendMessage")}
        value={draft}
        mentions={fileMentions}
        quotes={quotes}
        revealCitation={revealCitation}
        sendCitation={() => {
          const target = form.current
          requestAnimationFrame(() => { if (target?.isConnected && !target.closest("[hidden], [inert]")) target.requestSubmit() })
        }}
        enabled={enabled && active && !busy && !prompt && !readOnly}
        controls={menuOpen ? commandId : mentions.open && mentions.options.length > 0 ? mentions.listId : undefined}
        activeOption={menuOpen ? `${commandId}-${activeCommand}` : mentions.open && mentions.options.length > 0 ? mentions.activeId : undefined}
        onFocus={(focus) => {
          if (!focus) historyLoad.current?.abort()
          setFocused(focus)
        }}
        onComposition={setComposing}
        onSelection={mentions.update}
        onChange={(text, mention, quotes) => {
          historyLoad.current?.abort()
          recalled.current = null
          updateDraft(text, mention, quotes)
          setSelectedCommand(0)
        }}
        onPaste={(event) => {
          if (!hasAttachment || store.read().busy || !event.clipboardData) return false
          const images = Array.from(event.clipboardData.files).filter((file) => file.type.startsWith("image/"))
          if (images.length > 0) {
            addImages(images)
            return true
          }
          const text = event.clipboardData.getData("text/plain")
          const bytes = new TextEncoder().encode(text).length
          if (bytes <= inlinePasteBytes) return false
          if (bytes > maximumPasteBytes) reportComposerError(translate("composer.pasteTooLarge"))
          else store.write({ pastes: [...pastes, text] })
          return true
        }}
        onKeyDown={(event) => {
          if (busy || composing) return false
          if (mentions.keyDown(event)) return true
          if (event.key === "Escape" && draft.startsWith("/") && !literalSlash) {
            event.stopPropagation()
            if (menuOpen && draft !== "/") {
              updateDraft("/")
              setSelectedCommand(0)
            } else store.write({ literalSlash: true })
            return true
          }
          if (menuOpen && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
            setSelectedCommand((activeCommand + (event.key === "ArrowDown" ? 1 : -1) + choices.length) % choices.length)
            return true
          }
          if (menuOpen && event.key === "Tab" && !event.shiftKey) {
            selectCommand(choices[activeCommand]!, true)
            return true
          }
          if (!showStash && recallPrompt(event)) return true
          if (event.key !== "Enter" || event.shiftKey || event.altKey) return false
          if (branch?.running && (event.metaKey || event.ctrlKey)) sendNow()
          else if (menuOpen) selectCommand(choices[activeCommand]!, false)
          else form.current?.requestSubmit()
          return true
        }}
      />
      </div>
      <FileMentions state={mentions} />
      {(files.length > 0 || pastes.length > 0 || restored.length > 0) && <ul className="rw-files">{files.map((file, index) => <li key={`${file.name}:${index}`}>
        <DraftImage source={file} label={file.name} />
        <Button size="sm" variant="tertiary" isIconOnly isDisabled={busy}
          aria-label={`Remove ${file.name}`} onPress={() => store.write({ files: files.filter((_, i) => i !== index) })}><X size={13} /></Button>
      </li>)}
        {pastes.map((text, index) => <li key={`paste:${index}`}>
          <FileText size={19} aria-hidden="true" />
          <span className="rw-draft-file">{translate("composer.pastedText", { lines: text.split("\n").length })}<small>TXT</small></span>
          <Button size="sm" variant="tertiary" isIconOnly isDisabled={busy} aria-label={`Remove pasted text ${index + 1}`}
            onPress={() => store.write({ pastes: pastes.filter((_, i) => i !== index) })}><X size={13} /></Button>
        </li>)}
        {restored.map((block, index) => <li key={`${"image" in block ? block.image.source.fileId : block.attachment.fileId}:${index}`}>
          {"image" in block ? <DraftImage source={`/api/sessions/${encodeURIComponent(session.sessionId)}/files/${encodeURIComponent(block.image.source.fileId)}`}
            label={translate("composer.imageAttachment")} /> : <><FileText size={19} aria-hidden="true" />
            <span className="rw-draft-file">{block.attachment.name}</span></>}
          <Button size="sm" variant="tertiary" isIconOnly aria-label={"image" in block ? `Remove restored image ${index + 1}` : `Remove ${block.attachment.name}`} isDisabled={busy}
            onPress={() => store.write({ restored: restored.filter((_, i) => i !== index) })}><X size={13} /></Button>
        </li>)}
      </ul>}
      {uploadProgress !== undefined && <progress className="rw-upload-progress" aria-label="Uploading attachments" max={100} value={uploadProgress} />}
      <div className="rw-composer-bar">
        {hasAttachment && <>
          <input ref={picker} type="file" accept="image/*" multiple hidden onChange={(event) => {
            if (!store.read().busy) addImages(Array.from(event.target.files ?? []))
            event.target.value = ""
          }} />
          <Button size="sm" variant="tertiary" isIconOnly aria-label={translate("composer.attachImages")} isDisabled={!enabled || busy} onPress={() => picker.current?.click()}><Paperclip size={17} /></Button>
        </>}
        {!prompt && !readOnly && permission !== undefined &&
          <PermissionPicker ref={permissionPicker} policy={permission} disabled={!enabled} openSettings={actions.settings} choose={async (preset) => {
            if (await chat.setPermission(session.sessionId, preset) === "conflict") throw new Error(translate("permission.conflict"))
          }} />}
        {canChooseModel
          ? <ModelPicker ref={modelPicker} model={branch?.model} disabled={!enabled} efforts={efforts} chooseEffort={setEffort}
              choose={(model) => chat.setModel(session.sessionId, model, branchId)} />
          : branch?.model && <span className="rw-model">{branch.model.modelId}</span>}
        <div className="rw-send-actions">
          {!branch?.running && focused && hasDraft && !busy && !composing && !menuOpen && !mentions.open &&
            <span className="rw-compose-hint">{translate("composer.newlineHint")}</span>}
          {branch?.running &&
            <Button size="sm" variant="ghost" isDisabled={!enabled || stopping || branch.stopping}
              onPress={() => { void stopRun() }}><Square size={13} />{translate(stopping || branch.stopping ? "composer.stoppingResponse" : "composer.stopResponse")}</Button>}
          <Button type="submit" size="sm" variant="primary" isIconOnly aria-label={translate("composer.send")}
            isDisabled={!enabled || !hasDraft} isPending={busy}><ArrowUp size={19} aria-hidden="true" /></Button>
          {branch?.running && active && !prompt && !readOnly && <Dropdown>
            <Button type="button" size="sm" variant="ghost" isIconOnly isDisabled={!enabled}
              aria-label={translate("composer.moreSendActions")}><ChevronDown size={15} aria-hidden="true" /></Button>
            <Dropdown.Popover placement="top end">
              <Dropdown.Menu aria-label={translate("composer.moreSendActions")}>
                <Dropdown.Item isDisabled={!enabled || busy || !hasDraft} onAction={() => submit(alternate)}>{translate(`composer.${alternate}`)}</Dropdown.Item>
                <Dropdown.Item isDisabled={!canSendNow} onAction={sendNow}>{translate("composer.interruptSend")}</Dropdown.Item>
              </Dropdown.Menu>
            </Dropdown.Popover>
          </Dropdown>}
        </div>
      </div>
    </form>
  </>
}

function Approval({ request, sessionId, enabled, methods, canEnableFullAccess }: {
  request: ApprovalRequest; sessionId: string; enabled: boolean; methods: readonly string[]; canEnableFullAccess: boolean
}) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [confirmFullAccess, setConfirmFullAccess] = useState(false)
  const [member, setMember] = useState<MemberApprovalDescriptor>()
  const [reading, setReading] = useState(false)
  const memberRequest = request.call.name === "member_approval_allow"
  const permanent = !memberRequest && alwaysCommand(request) !== undefined
    && connection.supports("permission.rules") && connection.supports("permission.set_rules")
  const sessionGrant = !memberRequest && fileGrant(request) !== undefined && methods.includes("session.grants.add")

  const [unsupported, setUnsupported] = useState(false)
  /** Each read is asked for once: an earlier reply cannot describe the newest one. */
  const reading_ = useRef(0)
  const loadMember = useCallback(async () => {
    const attempt = ++reading_.current
    setReading(true)
    setError("")
    try {
      const detail = await chat.memberApproval(sessionId, request)
      if (attempt !== reading_.current) return false
      if (detail.state === "ended") {
        await chat.respond(sessionId, request, "deny")
        return false
      }
      setMember(detail.descriptor)
      return true
    } catch (cause) {
      if (attempt !== reading_.current) return false
      setMember(undefined)
      // A server that does not serve the read will not serve a retry either.
      if (cause instanceof RpcError && cause.code === -32601) setUnsupported(true)
      else setError(cause instanceof Error ? cause.message : String(cause))
      return false
    } finally {
      if (attempt === reading_.current) setReading(false)
    }
  }, [request, sessionId])

  useEffect(() => {
    if (memberRequest && enabled) void loadMember()
  }, [memberRequest, enabled, loadMember])

  async function decide(decision: "allow" | "deny" | "always" | "session" | "full-access") {
    if (!enabled || busy || (decision === "allow" && memberRequest && (reading || member === undefined))) return
    setBusy(true)
    setError("")
    try {
      if (decision === "full-access") {
        if (!canEnableFullAccess || memberRequest) return
        if (await chat.setPermission(sessionId, "full-access") === "conflict") throw new Error(translate("permission.conflict"))
        setConfirmFullAccess(false)
        await chat.respond(sessionId, request, "allow")
        return
      }
      if (decision === "allow" && memberRequest && !await loadMember()) return
      if (decision === "always") await chat.allowAlways(sessionId, request)
      else if (decision === "session") await chat.allowForSession(sessionId, request)
      else await chat.respond(sessionId, request, decision)
    }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) }
    finally { setBusy(false) }
  }
  const call = member?.call ?? request.call
  return <section className={memberRequest ? "rw-prompt rw-approval rw-member-approval" : "rw-prompt rw-approval"} aria-label="Approval required">
    <div className="rw-approval-body" tabIndex={0}>
      <h2>Approval required · {call.name}</h2>
      <p>{request.reason}</p>
      {memberRequest && <p>Leader branch: {request.branchId}</p>}
      {member && <>
        <p>Member: {member.member.agentId} · Session: {member.member.sessionId} · Branch: {member.member.branchId}</p>
        <p>Original reason: {member.reason}</p>
      </>}
      {reading && <p role="status">Reading member action…</p>}
      {(!memberRequest || member !== undefined) && <pre>{JSON.stringify(call.input, null, 2)}</pre>}
    </div>
    {error && <p className="rw-error" role="alert">{error}</p>}
    {confirmFullAccess && canEnableFullAccess ? <>
      <p>{translate("prompt.fullAccessConfirm")}</p>
      <div>
        <Button autoFocus size="sm" variant="tertiary" isDisabled={busy}
          onPress={() => { setConfirmFullAccess(false); setError("") }}>{translate("common.cancel")}</Button>
        <Button size="sm" isDisabled={!enabled || busy}
          onPress={() => { void decide("full-access") }}>{translate("prompt.enableFullAccessAndAllow")}</Button>
      </div>
    </> : <div>
      {memberRequest && !member && !reading && !unsupported && <Button size="sm" variant="tertiary" isDisabled={!enabled || busy}
        onPress={() => { void loadMember() }}>Retry reading member action</Button>}
      <Button size="sm" variant="tertiary" isDisabled={!enabled || busy} onPress={() => { void decide("deny") }}>Deny</Button>
      {sessionGrant && <Button size="sm" variant="secondary" isDisabled={!enabled || busy}
        onPress={() => { void decide("session") }}>{translate("prompt.allowSession")}</Button>}
      {permanent && <Button size="sm" variant="secondary" isDisabled={!enabled || busy}
        onPress={() => { void decide("always") }}>{translate("prompt.allowAlways")}</Button>}
      {!memberRequest && canEnableFullAccess && <Button size="sm" variant="secondary" isDisabled={!enabled || busy}
        onPress={() => { setConfirmFullAccess(true); setError("") }}>{translate("prompt.fullAccess")}</Button>}
      <Button size="sm" isDisabled={!enabled || busy || (memberRequest && (reading || !member))}
        onPress={() => { void decide("allow") }}>{translate("prompt.allowOnce")}</Button>
    </div>}
  </section>
}

function Question({ question, sessionId, enabled }: { question: PendingQuestion; sessionId: string; enabled: boolean }) {
  const [answers, setAnswers] = useState<Record<string, QuestionAnswer>>({})
  const [busy, setBusy] = useState(false)
  /** How it was answered: one answer per prompt, whichever control sent it. */
  const [submitted, setSubmitted] = useState<"answered" | "declined">()
  const [error, setError] = useState("")
  const id = useId()
  const complete = question.questions.every(({ id }) => {
    const answer = answers[id]
    return answer !== undefined && (answer.selected.length > 0 || Boolean(answer.custom?.trim()))
  })

  function select(item: AskQuestion, label: string) {
    const answer = answers[item.id]
    const previous = answer?.selected ?? []
    const selected = !item.multiSelect ? [label] : previous.includes(label) ? previous.filter((value) => value !== label) : [...previous, label]
    setAnswers({ ...answers, [item.id]: { questionId: item.id, selected, custom: item.multiSelect ? answer?.custom : undefined } })
  }

  async function send(declined: boolean) {
    if (!enabled || busy || submitted !== undefined) return
    setBusy(true)
    setError("")
    try {
      await chat.answerQuestion(sessionId, question, declined ? undefined : question.questions.map(({ id }) => {
        const answer = answers[id]!
        const custom = answer.custom?.trim()
        return { questionId: id, selected: answer.selected, ...(custom ? { custom } : {}) }
      }))
      setSubmitted(declined ? "declined" : "answered")
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setBusy(false)
    }
  }

  return <section className="rw-prompt" aria-label="Questions" onSubmit={(event) => {
    event.preventDefault()
    if (complete) void send(false)
  }}>
    {question.questions.map((item) => <fieldset key={item.id} disabled={!enabled || busy || submitted !== undefined}>
      <legend>{item.question}</legend>
      {item.options.map((option) => <label key={option.label}>
        <input type={item.multiSelect ? "checkbox" : "radio"} name={`${id}-${item.id}`}
          checked={answers[item.id]?.selected.includes(option.label) ?? false} onChange={() => select(item, option.label)} />
        <span>{option.label}{option.description && <small>{option.description}</small>}</span>
      </label>)}
      {item.allowCustom && <input aria-label="Custom answer" placeholder="Custom answer" value={answers[item.id]?.custom ?? ""}
        onKeyDown={(event) => {
          // Enter in the free-text box answers when the answers are complete.
          if (event.key !== "Enter" || event.nativeEvent.isComposing || event.keyCode === 229) return
          event.preventDefault()
          if (complete) void send(false)
        }}
        onChange={(event) => {
          const custom = event.target.value
          const selected = item.multiSelect || !custom.trim() ? answers[item.id]?.selected ?? [] : []
          setAnswers({ ...answers, [item.id]: { questionId: item.id, selected, custom } })
        }} />}
    </fieldset>)}
    {error && <p className="rw-error" role="alert">{error}</p>}
    <div>
      <Button size="sm" variant="tertiary" isDisabled={!enabled || busy || submitted !== undefined} onPress={() => { void send(true) }}>
        {submitted === "declined" ? "Declined" : "Decline"}
      </Button>
      <Button size="sm" isDisabled={!enabled || !complete || busy || submitted !== undefined} onPress={() => { void send(false) }}>
        {submitted === "answered" ? "Sent" : "Send answers"}
      </Button>
    </div>
  </section>
}
