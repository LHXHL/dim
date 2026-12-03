import { Button } from "@heroui/react"
import { Bookmark, ChevronUp, X } from "lucide-react"
import { useEffect, useEffectEvent, useRef, useState, type RefObject } from "react"
import type { StashedDraft } from "./composer-stash"
import { translate } from "./i18n"

function suppressHeldKey(key: string, form: HTMLFormElement | null) {
  const controller = new AbortController()
  const options = { capture: true, signal: controller.signal }
  const onKey = (event: KeyboardEvent) => {
    if (event.key !== key) return
    if (event.type === "keyup" || !event.repeat) controller.abort()
    else if (event.target instanceof Node && form?.contains(event.target)) {
      event.preventDefault()
      event.stopPropagation()
    }
  }
  window.addEventListener("keydown", onKey, options)
  window.addEventListener("keyup", onKey, options)
  window.addEventListener("blur", () => controller.abort(), { signal: controller.signal })
}

export function StashPanel({ id, form, badge, entries, canEdit, canSave, composing, close, save, restore, remove }: {
  id: string
  form: RefObject<HTMLFormElement | null>
  badge: RefObject<HTMLButtonElement | null>
  entries: StashedDraft[]
  canEdit: boolean
  canSave: boolean
  composing: boolean
  close: () => void
  save: () => void
  restore: (id: string) => void
  remove: (id: string) => void
}) {
  const panel = useRef<HTMLElement>(null)
  const opener = useRef<HTMLElement>(null)
  const [highlight, setHighlight] = useState<string>()
  const index = Math.max(0, entries.findIndex((entry) => entry.id === highlight))
  const selected = entries[index]
  const editor = () => form.current?.querySelector<HTMLElement>(".rw-prompt-editor")

  function dismiss() {
    close()
    if (opener.current?.isConnected) opener.current.focus({ preventScroll: true })
  }

  const onKey = useEffectEvent((event: KeyboardEvent) => {
    const target = event.target
    const drawer = panel.current
    if (!drawer || composing || event.isComposing || event.keyCode === 229 || !(target instanceof Element)) return
    if (target !== document.body && !drawer.contains(target) && !badge.current?.contains(target) && !editor()?.contains(target)) return
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      dismiss()
      return
    }
    const modified = event.shiftKey || event.altKey || event.metaKey || event.ctrlKey
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      if (!selected || modified) return
      event.preventDefault()
      event.stopPropagation()
      const next = (index + (event.key === "ArrowDown" ? 1 : -1) + entries.length) % entries.length
      setHighlight(entries[next]!.id)
      const button = drawer.querySelectorAll<HTMLButtonElement>("[data-stash-restore]")[next]
      button?.scrollIntoView({ block: "nearest" })
      if (drawer.contains(document.activeElement)) button?.focus({ preventScroll: true })
      return
    }

    const button = drawer.contains(target) ? target.closest("button") : null
    const restoreKey = event.key === "Enter"
    if (restoreKey && modified) {
      if (button?.hasAttribute("data-stash-restore")) {
        event.preventDefault()
        event.stopPropagation()
      }
      return
    }
    if (restoreKey && button && !button.hasAttribute("data-stash-restore")) {
      if (!event.repeat) suppressHeldKey("Enter", form.current)
      return
    }
    if (!restoreKey && (event.key !== "Backspace" || !(event.metaKey || event.ctrlKey))) return
    if (!selected) return
    event.preventDefault()
    event.stopPropagation()
    if (!canEdit || event.repeat) return
    suppressHeldKey(event.key, form.current)
    if (restoreKey) restore(selected.id)
    else remove(selected.id)
  })

  const outside = useEffectEvent((event: PointerEvent) => {
    if (event.target instanceof Node && !panel.current?.contains(event.target) && !badge.current?.contains(event.target)) close()
  })

  useEffect(() => {
    const active = document.activeElement
    if (!opener.current && active instanceof HTMLElement && active !== document.body && !panel.current?.contains(active)) {
      opener.current = active
      if (!badge.current?.contains(active) && !active.closest('[role="dialog"], [role="alertdialog"]')) {
        const field = form.current?.querySelector<HTMLElement>('.rw-prompt-editor[contenteditable="true"]')
        if (field) field.focus({ preventScroll: true })
        else panel.current?.focus({ preventScroll: true })
      }
    }
    const keydown = (event: KeyboardEvent) => onKey(event)
    const pointerdown = (event: PointerEvent) => outside(event)
    window.addEventListener("keydown", keydown, true)
    document.addEventListener("pointerdown", pointerdown, true)
    return () => {
      window.removeEventListener("keydown", keydown, true)
      document.removeEventListener("pointerdown", pointerdown, true)
    }
  }, [badge, form])

  return <section id={id} ref={panel} className="rw-stash" aria-label={translate("composer.stash")} tabIndex={-1}>
    <div className="rw-stash-heading">
      <Button type="button" size="sm" variant="tertiary" aria-label={translate("composer.stashClose")} aria-expanded="true"
        onPointerDown={(event) => event.preventDefault()} onPress={dismiss}>
        <Bookmark size={15} />{translate("composer.stash")} <span>{entries.length}</span><ChevronUp size={14} />
      </Button>
      <Button type="button" size="sm" variant="tertiary" isDisabled={!canEdit || !canSave} onPress={save}>{translate("composer.stashSave")}</Button>
    </div>
    <ul className="rw-stash-entries" aria-label={translate("composer.stashEntries")}>
      {entries.length === 0 && <li className="rw-stash-empty">{translate("composer.stashEmpty")}</li>}
      {entries.map((entry, row) => <li key={entry.id} data-highlighted={row === index || undefined}
        onMouseMove={() => setHighlight(entry.id)} onFocus={() => setHighlight(entry.id)}>
        <Button type="button" size="sm" variant="ghost" className="rw-stash-restore" aria-disabled={!canEdit}
          data-stash-restore="" aria-label={translate("composer.stashRestore", { number: row + 1 })}
          onPointerDown={(event) => event.preventDefault()} onPress={() => { if (canEdit) restore(entry.id) }}>
          <span>{entry.draft.trim().replace(/\s+/g, " ").slice(0, 100) || translate("composer.stashAttachments")}</span>
        </Button>
        <Button type="button" size="sm" variant="ghost" isIconOnly aria-disabled={!canEdit}
          aria-label={translate("composer.stashRemove", { number: row + 1 })}
          onPointerDown={(event) => event.preventDefault()} onPress={() => { if (canEdit) remove(entry.id) }}><X size={14} /></Button>
      </li>)}
    </ul>
  </section>
}
