import { Button, Dropdown } from "@heroui/react"
import { ArrowUp, ChevronDown, FileText, Image as ImageIcon, Paperclip, Square, X } from "lucide-react"
import { useCallback, useEffect, useId, useImperativeHandle, useLayoutEffect, useRef, useState, type FormEvent, type Ref } from "react"
import { alwaysCommand, fileGrant } from "../approvals"
import { RpcError } from "../rpc/client"
import { quoteInto } from "../features/chat/quote"
import { moveImageOffsets, restoreQueuedContent, type RecalledImage } from "../features/chat/recall"
import { translate } from "./i18n"
import { linkMentions, type FileMention } from "../mentions"
import { emptyDraft, useComposerDraft } from "./composer-draft"
import { type ApprovalRequest, type AskQuestion, type MemberApprovalDescriptor, type PendingQuestion, type QueuedInput, type QuestionAnswer, type SubmitMode } from "../rpc/protocol"
import { SKILL_TOKEN_PREFIX, skillSegments } from "../skill-token"
import type { SessionView } from "../stores/chat"
import { useComposerStore } from "../stores/composer"
import { useModels } from "../stores/models"
import { FileMentions, useFileMentions } from "./file-mentions"
import { CommandPalette, commandChoices, commandOrder, contextCommand, goalCommand, loopCommand, takesWords, type CommandChoice, type CommandName, type SkillChoice } from "./composer-commands"
import { ModelPicker, PermissionPicker, type PickerHandle } from "./composer-controls"
import { chat, connection, useStoreValue } from "./stores"

const composerSettings = useComposerStore()
const readSendMode = () => composerSettings.sendMode
const inlinePasteBytes = 16 * 1024
const maximumPasteBytes = 10 * 1024 * 1024
const maximumImages = 20

export type ComposerHandle = { quote: (text: string) => void }

function DraftImage({ source, label }: { source: File | string; label: string }) {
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

export function Composer({ session, connected, branchId, active = true, readOnly = false, actions, ref }: {
  session: SessionView
  connected: boolean
  branchId: string
  active?: boolean
  readOnly?: boolean
  actions: {
    newSession: () => void
    scheduled: () => void
    branch?: (words: string) => Promise<void>
    fork?: (onApply: () => void) => void
    settings?: (path: string) => void
  }
  ref?: Ref<ComposerHandle>
}) {
  const [{ draft, files, pastes, restored, mentions: fileMentions, literalSlash, uploadProgress, busy, failure }, store] = useComposerDraft(session.sessionId, branchId)
  const [error, setError] = useState("")
  const [notice, setNotice] = useState("")
  const [stopping, setStopping] = useState(false)
  const [destination, setDestination] = useState<{ mode: SubmitMode; id: string }>()
  const heldDestination = useRef("")
  const run = useRef(0)
  const [focused, setFocused] = useState(false)
  const [composing, setComposing] = useState(false)
  /** Whether the Enter that confirms an IME composition is still the next key. */
  const imeEnter = useRef(false)
  const [selectedCommand, setSelectedCommand] = useState(0)
  const [skills, setSkills] = useState<readonly SkillChoice[]>([])
  const commandId = useId()
  const picker = useRef<HTMLInputElement>(null)
  const messageField = useRef<HTMLTextAreaElement>(null)
  const highlights = useRef<HTMLDivElement>(null)
  const modelPicker = useRef<PickerHandle>(null)
  const permissionPicker = useRef<PickerHandle>(null)
  const branch = branchId === session.defaultBranchId ? session : session.branches[branchId]
  useEffect(() => {
    if (!branch?.running) {
      run.current++
      setDestination(undefined)
    }
  }, [branch?.running])
  const enabled = connected && session.status === "ready" && branch?.status === "ready"
  const sendMode = useStoreValue(readSendMode)
  const alternate = sendMode === "steer" ? "queue" : "steer"
  const approval = session.approvals.find((request) => request.branchId === branchId)
  const questions = session.questions.filter((ask) => ask.branchId === branchId)
  const hasAttachment = session.methods.includes("attachment.put")
  const prompt = approval !== undefined || questions.length > 0
  const queued = branch?.queued ?? []
  // A held message says where it went until the queue shows it took the submit,
  // and stays quiet once it leaves the queue: the running turn has it.
  useEffect(() => {
    if (destination === undefined) return
    if (queued.some(({ id }) => id === destination.id)) {
      if (destination.mode === "queue") heldDestination.current = destination.id
    } else if (heldDestination.current === destination.id) setDestination(undefined)
  }, [destination, queued])
  const canWithdraw = enabled && !readOnly && session.methods.includes("session.input.withdraw")
  const hasDraft = draft.trim() !== "" || files.length > 0 || pastes.length > 0 || restored.length > 0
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
  const skillHighlight = skillSegments(draft)

  function updateDraft(text: string, mention?: FileMention) {
    const positions = restored.length ? moveImageOffsets(draft, text, restored) : []
    store.write({ draft: text, restored: restored.map((image, index) => ({ ...image, at: positions[index]! })),
      literalSlash: literalSlash && text.startsWith("/"),
      mentions: mention ? [...fileMentions.filter(({ label }) => label !== mention.label), mention] : fileMentions })
  }
  const mentions = useFileMentions(session.sessionId, enabled && !readOnly && !busy && !prompt && session.methods.includes("session.files.search"), updateDraft)

  useLayoutEffect(() => {
    if (highlights.current !== null && messageField.current !== null) highlights.current.scrollTop = messageField.current.scrollTop
  }, [draft])

  useImperativeHandle(ref, () => ({
    quote(text) {
      const current = store.read()
      if (current.busy) return
      store.write({ draft: quoteInto(current.draft, text) })
      messageField.current?.focus()
    },
  }), [store])

  const focusComposer = useCallback(() => messageField.current?.focus(), [])

  async function operate(action: () => Promise<void>) {
    if (store.read().busy) return
    store.write({ busy: true, failure: "" })
    setError("")
    setNotice("")
    setDestination(undefined)
    try {
      await action()
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      store.write({ failure: message })
      setError(message)
    } finally {
      store.write({ busy: false, uploadProgress: undefined })
    }
  }

  async function setEffort(value: string) {
    const outcome = await chat.setEffort(session.sessionId, value, branchId)
    setNotice(translate("command.effortSet", { outcome, value }))
  }

  function addImages(added: readonly File[]) {
    const images = added.filter((file) => file.type.startsWith("image/"))
    if (images.length !== added.length) setError(translate("composer.onlyImages"))
    const room = Math.max(0, maximumImages - files.length)
    if (images.length > room) setError(translate("composer.imageLimit"))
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
      case "usage": setNotice(await contextCommand(name, session.sessionId, branchId)); break
      case "goal": setNotice(await goalCommand(session.sessionId, branchId, words)); break
      case "loop": setNotice(await loopCommand(session.sessionId, branchId, words)); break
      case "effort": {
        if (!words) setNotice(translate("command.effortChoices", { choices: efforts?.join(", ") ?? "" }))
        else if (efforts?.includes(words)) await setEffort(words)
        else throw new Error(translate(/\s/.test(words) ? "command.effortUsage" : "command.effortUnknown"))
        break
      }
    }
    updateDraft("")
  }

  function selectCommand(choice: CommandChoice, complete: boolean) {
    setError("")
    setNotice("")
    store.write({ failure: "" })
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
      setError(translate("command.failed"))
      return true
    }
    void operate(() => runCommand(name, words))
    return true
  }

  async function submitDraft(text: string, images: RecalledImage[], mode: SubmitMode) {
    if (!text.trim() && files.length === 0 && pastes.length === 0 && images.length === 0) return
    let cursor = 0
    let body = ""
    const placements = [...images].sort((a, b) => a.at - b.at || b.batch - a.batch).map((image) => {
      const offset = Math.max(cursor, Math.min(image.at, text.length))
      body += linkMentions(text.slice(cursor, offset), fileMentions)
      cursor = offset
      return { ...image, at: body.length }
    })
    body += linkMentions(text.slice(cursor), fileMentions)
    const id = await chat.submit(session.sessionId, branchId, body, { images: files, pastes, restored: placements,
      onProgress: (uploadProgress) => store.write({ uploadProgress }) }, mode)
    store.write({ ...emptyDraft, busy: true })
    mentions.blur()
    return id
  }

  function submit(mode: SubmitMode) {
    if (enabled && !prompt && !readOnly && hasDraft && !store.read().busy && !composing && !handleCommand()) {
      const origin = branch?.running ? run.current : undefined
      void operate(async () => {
        const id = await submitDraft(draft, restored, mode)
        if (id !== undefined && origin === run.current) setDestination({ id, mode })
      })
    }
  }

  function withdraw(input: QueuedInput, steer: boolean) {
    if (!canWithdraw) return
    void operate(async () => {
      const result = await chat.withdrawInput(session.sessionId, branchId, input.id, steer ? input.user : undefined)
      if (result.status === "notHeld") setError(translate("queue.notHeld"))
    })
  }

  function sendNow() {
    if (!canSendNow) return
    void operate(async () => {
      const batch = restored.reduce((latest, image) => Math.max(latest, image.batch), 0) + 1
      let next = { draft, images: restored, next: 0 }
      for (const input of queued) {
        const result = await chat.withdrawInput(session.sessionId, branchId, input.id, undefined)
        if (result.status !== "deleted") continue
        next = restoreQueuedContent(next.draft, next.images, input.content, next.next, batch)
        store.write({ draft: next.draft, restored: next.images })
      }
      if (next.draft.trim() === "" && next.images.length === 0 && files.length === 0 && pastes.length === 0) {
        setError(translate("queue.notHeld"))
        return
      }
      try { await chat.stop(session.sessionId, branchId) }
      catch (cause) {
        throw new Error(translate("composer.sendNowFailed", { error: cause instanceof Error ? cause.message : String(cause) }))
      }
      await submitDraft(next.draft, next.images, "queue")
    })
  }

  async function stopRun() {
    if (!enabled || stopping) return
    setStopping(true)
    setError("")
    try { await chat.stop(session.sessionId, branchId) }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) }
    finally { setStopping(false) }
  }

  return <>
    {queued.length > 0 && <ul className="rw-queue" aria-label={translate("queue.title")}>
      {queued.map((input, index) => <li key={input.id}>
        <span onMouseEnter={(event) => {
          const preview = event.currentTarget
          preview.title = preview.scrollWidth > preview.clientWidth ? input.text : ""
        }}>{input.text || "Attachment"}</span>
        {index === 0 && branch?.running && <Button size="sm" variant="secondary" isDisabled={!canWithdraw || busy}
          onPress={() => withdraw(input, true)}>{translate("queue.steer")}</Button>}
        <Button size="sm" variant="tertiary" isDisabled={!canWithdraw || busy}
          aria-label={translate("queue.removeNumber", { number: index + 1 })} onPress={() => withdraw(input, false)}>{translate("queue.remove")}</Button>
      </li>)}
    </ul>}
    {(error || failure) && <p className="rw-error" role="alert">{error || failure}</p>}
    {notice && <p className="rw-command-result" role="status">{notice}</p>}
    {branch?.running && destination && <p className="rw-muted" role="status">{translate(destination.mode === "steer" ? "composer.sentIntoRun" : "composer.heldForNextTurn")}</p>}
    {approval && <Approval key={approval.requestId} request={approval} sessionId={session.sessionId} enabled={enabled && !readOnly} methods={session.methods} />}
    {!approval && questions.map((question) => <Question key={`${question.requestId}:${question.callId}`} question={question} sessionId={session.sessionId} enabled={enabled && !readOnly} />)}
    {prompt && branch?.running && <div className="rw-prompt-stop">
      <Button size="sm" variant="tertiary" isDisabled={!enabled || stopping || branch.stopping} onPress={() => { void stopRun() }}>
        <Square size={13} />{translate(stopping || branch.stopping ? "composer.stoppingResponse" : "composer.stopResponse")}
      </Button>
    </div>}
    {readOnly && !prompt && <p className="rw-notice">This line has ended.</p>}
    <form className="rw-composer" hidden={prompt || readOnly} onDragOver={(event) => {
      if (hasAttachment && enabled && !store.read().busy && event.dataTransfer.types.includes("Files")) event.preventDefault()
    }} onDrop={(event) => {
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
      <div className="rw-message-field">
      <div className="rw-skill-highlight" ref={highlights} aria-hidden="true">
        {skillHighlight.map(({ text, skill }, index) => <span key={index} className={skill ? "rw-skill-mark" : undefined}>{text}</span>)}
        {"\u200b"}
      </div>
      <textarea
        ref={messageField}
        aria-label={translate("chat.composer")}
        placeholder={translate("composer.sendMessage")}
        value={draft}
        rows={2}
        disabled={!enabled}
        readOnly={busy}
        aria-controls={menuOpen ? commandId : mentions.open && mentions.options.length > 0 ? mentions.listId : undefined}
        aria-activedescendant={menuOpen ? `${commandId}-${activeCommand}` : mentions.open && mentions.options.length > 0 ? mentions.activeId : undefined}
        onFocus={(event) => { setFocused(true); mentions.update(event.currentTarget) }}
        onBlur={() => { setFocused(false); mentions.blur() }}
        onScroll={(event) => {
          if (highlights.current) highlights.current.scrollTop = event.currentTarget.scrollTop
        }}
        onCompositionStart={() => setComposing(true)}
        onCompositionEnd={(event) => {
          setComposing(false)
          // WebKit ends a composition before the Enter that confirmed it, so the
          // next Enter is that confirmation and not a send.
          imeEnter.current = true
          mentions.update(event.currentTarget)
        }}
        onSelect={(event) => mentions.update(event.currentTarget)}
        onChange={(event) => {
          updateDraft(event.currentTarget.value)
          setSelectedCommand(0)
          if (!composing) mentions.update(event.currentTarget)
        }}
        onPaste={(event) => {
          if (!hasAttachment || store.read().busy) return
          const images = Array.from(event.clipboardData.files).filter((file) => file.type.startsWith("image/"))
          if (images.length > 0) {
            event.preventDefault()
            addImages(images)
            return
          }
          const text = event.clipboardData.getData("text/plain")
          const bytes = new TextEncoder().encode(text).length
          if (bytes <= inlinePasteBytes) return
          event.preventDefault()
          if (bytes > maximumPasteBytes) setError(translate("composer.pasteTooLarge"))
          else store.write({ pastes: [...pastes, text] })
        }}
        onKeyDown={(event) => {
          if (busy || composing || event.nativeEvent.isComposing || event.keyCode === 229) return
          if (imeEnter.current) {
            imeEnter.current = false
            if (event.key === "Enter") {
              event.preventDefault()
              return
            }
          }
          if (mentions.keyDown(event)) return
          if (event.key === "Escape" && draft.startsWith("/") && !literalSlash) {
            event.preventDefault()
            event.stopPropagation()
            if (menuOpen && draft !== "/") {
              updateDraft("/")
              setSelectedCommand(0)
            } else store.write({ literalSlash: true })
            return
          }
          if (menuOpen && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
            event.preventDefault()
            setSelectedCommand((activeCommand + (event.key === "ArrowDown" ? 1 : -1) + choices.length) % choices.length)
            return
          }
          if (menuOpen && event.key === "Tab" && !event.shiftKey) {
            event.preventDefault()
            selectCommand(choices[activeCommand]!, true)
            return
          }
          if (event.key !== "Enter" || event.shiftKey || event.altKey) return
          event.preventDefault()
          if (menuOpen) {
            selectCommand(choices[activeCommand]!, false)
            return
          }
          if (branch?.running && (event.metaKey || event.ctrlKey)) sendNow()
          else event.currentTarget.form?.requestSubmit()
        }}
      />
      </div>
      <FileMentions state={mentions} field={messageField} />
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
        {restored.map((image, index) => <li key={`${image.image.source.fileId}:${index}`}>
          <DraftImage source={`/api/sessions/${encodeURIComponent(session.sessionId)}/files/${encodeURIComponent(image.image.source.fileId)}`}
            label={translate("composer.imageAttachment")} />
          <Button size="sm" variant="tertiary" isIconOnly aria-label={`Remove restored image ${index + 1}`} isDisabled={busy}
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
        {permission !== undefined &&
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
            <Button size="sm" variant="tertiary" isDisabled={!enabled || stopping || branch.stopping}
              onPress={() => { void stopRun() }}><Square size={13} />{translate(stopping || branch.stopping ? "composer.stoppingResponse" : "composer.stopResponse")}</Button>}
          <Button type="submit" size="sm" variant="primary" isIconOnly={!branch?.running} aria-label={branch?.running ? undefined : translate("composer.send")}
            isDisabled={!enabled || !hasDraft} isPending={busy}>{branch?.running ? translate(`composer.${sendMode}`) : <ArrowUp size={19} />}</Button>
          {branch?.running && active && !prompt && !readOnly && <Dropdown>
            <Button type="button" size="sm" variant="tertiary" isIconOnly isDisabled={!enabled}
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

function Approval({ request, sessionId, enabled, methods }: { request: ApprovalRequest; sessionId: string; enabled: boolean; methods: readonly string[] }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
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

  async function decide(decision: "allow" | "deny" | "always" | "session") {
    if (!enabled || busy || (decision === "allow" && memberRequest && (reading || member === undefined))) return
    setBusy(true)
    setError("")
    try {
      if (decision === "allow" && memberRequest && !await loadMember()) return
      if (decision === "always") await chat.allowAlways(sessionId, request)
      else if (decision === "session") await chat.allowForSession(sessionId, request)
      else await chat.respond(sessionId, request, decision)
    }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)) }
    finally { setBusy(false) }
  }
  const call = member?.call ?? request.call
  return <section className={memberRequest ? "rw-prompt rw-member-approval" : "rw-prompt"} aria-label="Approval required">
    <h2>Approval required · {call.name}</h2>
    <p>{request.reason}</p>
    {memberRequest && <p>Leader branch: {request.branchId}</p>}
    {member && <>
      <p>Member: {member.member.agentId} · Session: {member.member.sessionId} · Branch: {member.member.branchId}</p>
      <p>Original reason: {member.reason}</p>
    </>}
    {reading && <p role="status">Reading member action…</p>}
    {(!memberRequest || member !== undefined) && <pre>{JSON.stringify(call.input, null, 2)}</pre>}
    {error && <p className="rw-error" role="alert">{error}</p>}
    <div>
      {memberRequest && !member && !reading && !unsupported && <Button size="sm" variant="tertiary" isDisabled={!enabled || busy}
        onPress={() => { void loadMember() }}>Retry reading member action</Button>}
      <Button size="sm" variant="tertiary" isDisabled={!enabled || busy} onPress={() => { void decide("deny") }}>Deny</Button>
      {sessionGrant && <Button size="sm" variant="secondary" isDisabled={!enabled || busy}
        onPress={() => { void decide("session") }}>{translate("prompt.allowSession")}</Button>}
      {permanent && <Button size="sm" variant="secondary" isDisabled={!enabled || busy}
        onPress={() => { void decide("always") }}>{translate("prompt.allowAlways")}</Button>}
      <Button size="sm" isDisabled={!enabled || busy || (memberRequest && (reading || !member))}
        onPress={() => { void decide("allow") }}>{translate("prompt.allowOnce")}</Button>
    </div>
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
