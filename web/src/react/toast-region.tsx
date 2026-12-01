import { Button } from "@heroui/react"
import { X } from "lucide-react"
import { useCallback, useState } from "react"
import { useToastStore } from "../stores/toast"
import { translate } from "./i18n"
import { useStoreValue } from "./stores"

/** The tab's transient feedback, drawn above the workspace at its bottom-right corner. */
export function ToastRegion() {
  const [toasts] = useState(useToastStore)
  const visible = useStoreValue(useCallback(() => toasts.toasts.slice(), [toasts]))
  if (visible.length === 0) return null
  return <div className="rw-toasts">
    {visible.map((toast) => <article key={toast.id} className={`rw-toast rw-toast-${toast.tone}`}
      role={toast.tone === "danger" ? "alert" : "status"}>
      <strong>{toast.title}</strong>
      {toast.description && <p>{toast.description}</p>}
      {toast.action && <Button size="sm" variant="tertiary" onPress={() => {
        toasts.dismiss(toast.id)
        void toast.action?.run()
      }}>{toast.action.label}</Button>}
      <Button className="rw-toast-close" size="sm" variant="tertiary" isIconOnly
        aria-label={translate("common.dismiss")} onPress={() => toasts.dismiss(toast.id)}><X size={14} aria-hidden="true" /></Button>
    </article>)}
  </div>
}
