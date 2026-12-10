import { Button } from "@heroui/react"
import { Check, CircleAlert, Info, X } from "lucide-react"
import { useCallback, useState } from "react"
import { useToastStore } from "../stores/toast"
import { translate } from "./i18n"
import { readLocale, useStoreValue } from "./stores"

/** The tab's transient feedback, drawn above the workspace at its bottom-right corner. */
export function ToastRegion() {
  useStoreValue(readLocale)
  const [toasts] = useState(useToastStore)
  const visible = useStoreValue(useCallback(() => toasts.toasts.slice(), [toasts]))
  if (visible.length === 0) return null
  return <div className="rw-toasts">
    {visible.map((toast) => {
      const Icon = toast.tone === "danger" ? CircleAlert : toast.tone === "success" ? Check : Info
      return <article key={toast.id} className={`rw-toast rw-toast-${toast.tone}`}
        onMouseDownCapture={(event) => {
          if (event.button === 0 && event.target instanceof Element && event.target.closest("button")) event.preventDefault()
        }}
        onPointerEnter={() => toasts.pause(toast.id)}
        onPointerLeave={(event) => { if (!event.currentTarget.contains(document.activeElement)) toasts.resume(toast.id) }}
        onFocus={() => toasts.pause(toast.id)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget) && !event.currentTarget.matches(":hover")) toasts.resume(toast.id)
        }}>
        <Icon size={16} className="rw-toast-icon" aria-hidden="true" />
        <div className="rw-toast-message" role={toast.tone === "danger" ? "alert" : "status"}>
          {toast.title}
          {toast.description && <p>{toast.description}</p>}
        </div>
        <Button className="rw-toast-close" size="sm" variant="tertiary" isIconOnly
          aria-label={translate("common.dismiss")} onPress={() => toasts.dismiss(toast.id)}><X size={14} aria-hidden="true" /></Button>
        {toast.action && <Button className="rw-toast-action" size="sm" variant="tertiary" onPress={() => {
          toasts.dismiss(toast.id)
          void toast.action?.run()
        }}>{toast.action.label}</Button>}
      </article>
    })}
  </div>
}
