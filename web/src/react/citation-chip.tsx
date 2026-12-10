import { Button, Popover } from "@heroui/react"
import { Pencil } from "lucide-react"
import { createContext, useContext, useState } from "react"
import { useToastStore } from "../stores/toast"
import { citationExcerpt, type CitationTarget, type DraftCitation } from "./citation"
import { translate } from "./i18n"

export const CitationActions = createContext<{
  enabled: boolean
  reveal?: (origin: CitationTarget) => boolean
  send: () => void
} | null>(null)

export function CitationChip({ citation, label, detail, save }: {
  citation: DraftCitation
  label: string
  detail: string
  save: (value: string | undefined) => void
}) {
  const actions = useContext(CitationActions)
  const [comment, setComment] = useState<string>()
  const editLabel = translate(citation.comment ? "composer.citationEdit" : "composer.citationAdd")
  const origin = citation.origin
  const reveal = actions?.reveal

  function finish(send = false) {
    if (!actions?.enabled || comment === undefined) return
    save(comment.trim() || undefined)
    setComment(undefined)
    if (send) actions.send()
  }

  return <>
    {origin && reveal
      ? <button type="button" className="rw-citation-source" title={detail}
        aria-label={translate("composer.citationSource", { quote: label })}
        onClick={() => {
          if (!reveal({ ...origin, excerpt: citationExcerpt(citation.block) })) useToastStore().push({ tone: "info", title: translate("composer.citationUnavailable") })
        }}>{label}</button>
      : <span className="rw-citation-source" title={detail}>{label}</span>}
    <Popover isOpen={comment !== undefined && actions?.enabled === true} onOpenChange={(next) => {
      if (next) setComment(citation.comment ?? "")
      else finish()
    }}>
      <Button type="button" size="sm" variant="tertiary" isIconOnly isDisabled={!actions?.enabled}
        className="rw-citation-pencil" data-commented={!!citation.comment || undefined} aria-label={editLabel}>
        <Pencil size={12} aria-hidden="true" />
      </Button>
      <Popover.Content placement="top start" className="rw-citation-popover">
        <Popover.Dialog aria-label={editLabel} render={(props) => <section {...props} onKeyDownCapture={(event) => {
          if (event.nativeEvent.isComposing || event.keyCode === 229 || event.key !== "Escape") return
          event.preventDefault()
          event.stopPropagation()
          setComment(undefined)
        }} />}>
          <blockquote dir="auto">{detail}</blockquote>
          <textarea autoFocus aria-label={translate("composer.citationComment")} aria-description={translate("composer.citationKeys")}
            placeholder={translate("composer.citationPlaceholder")} value={comment ?? ""} dir="auto" rows={2}
            onChange={(event) => setComment(event.currentTarget.value)} onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.altKey || event.nativeEvent.isComposing || event.keyCode === 229) return
              event.preventDefault()
              event.stopPropagation()
              if (!event.repeat) finish(event.metaKey || event.ctrlKey)
            }} />
          <div className="rw-citation-buttons">
            <Button type="button" size="sm" variant="secondary" onPress={() => setComment(undefined)}>{translate("common.cancel")}</Button>
            <Button type="button" size="sm" variant="primary" onPress={() => finish()}>{translate("composer.citationSave")}</Button>
          </div>
        </Popover.Dialog>
      </Popover.Content>
    </Popover>
  </>
}
