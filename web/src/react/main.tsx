import "@fontsource-variable/geist"
import "@fontsource-variable/geist-mono"
import "./workspace.css"
import { createRoot } from "react-dom/client"
import { exchangeBootstrapToken } from "../rpc/client"
import { useToastStore } from "../stores/toast"
import { setAppLocale, translate } from "./i18n"
import { ToastRegion } from "./toast-region"
import { WorkspaceApp } from "./workspace"
import { appearance, connection } from "./stores"

const root = document.getElementById("app")
if (root === null) throw new Error("Missing workspace root")

let started = false
const localeReady = setAppLocale(appearance.language || navigator.language).catch(() => setAppLocale("en"))
const exchange = exchangeBootstrapToken(failure => {
  void localeReady.then(() => useToastStore().push({
    tone: "danger",
    title: translate("connection.bootstrap.failed"),
    description: translate(`connection.bootstrap.${failure}`),
  }))
}, () => {
  if (!started) return
  if (connection.phase === "unauthenticated") connection.client.start()
  else connection.client.retryNow()
})
void Promise.all([exchange, localeReady]).then(() => {
  started = true
  connection.client.start()
  createRoot(root).render(<><WorkspaceApp /><ToastRegion /></>)
})
