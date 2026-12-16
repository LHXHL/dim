import { Button, Input, Label } from "@heroui/react"
import { RefreshCw, Trash2 } from "lucide-react"
import { useEffect, useState, type FormEvent } from "react"
import { FieldSelect } from "./field-select"
import { useConfirmation } from "./confirmation"
import {
  buildSandboxDocument,
  defaultSandboxE2bDraft,
  readE2bDisconnect,
  readEnvironmentsList,
  readSandboxSettings,
  type ApiKeyChange,
  type EndpointPlatform,
  type EnvironmentHost,
  type SandboxE2bDraft,
  type SandboxSettingsView,
} from "../rpc/environments"
import { RpcError } from "../rpc/client"
import { connection, errorMessage, readPhase, useDirtyGuard, useStoreValue } from "./stores"

const platformOptions: readonly { value: EndpointPlatform; label: string }[] = [
  { value: "linux-x64", label: "linux-x64" },
  { value: "linux-arm64", label: "linux-arm64" },
]

function sameDraft(a: SandboxE2bDraft, b: SandboxE2bDraft): boolean {
  return a.apiUrl === b.apiUrl
    && a.sandboxUrl === b.sandboxUrl
    && a.domain === b.domain
    && a.apiKeyEnv === b.apiKeyEnv
    && a.template === b.template
    && a.timeoutSeconds === b.timeoutSeconds
    && a.renewIntervalSeconds === b.renewIntervalSeconds
    && a.renewTimeoutSeconds === b.renewTimeoutSeconds
    && a.endpointBinary === b.endpointBinary
    && a.endpointPlatform === b.endpointPlatform
    && a.endpointReleaseUrl === b.endpointReleaseUrl
    && a.remoteBinaryPath === b.remoteBinaryPath
    && a.remoteRoot === b.remoteRoot
}

function parseNonNegativeInt(raw: string, fallback: number): number {
  const trimmed = raw.trim()
  if (!/^\d+$/.test(trimmed)) return fallback
  const parsed = Number.parseInt(trimmed, 10)
  return Number.isSafeInteger(parsed) ? parsed : fallback
}

export function SandboxSettings({ text, onDirty }: {
  text: (en: string, zh: string) => string
  onDirty: (dirty: boolean) => void
}) {
  const phase = useStoreValue(readPhase)
  const connected = phase === "connected"
  const [view, setView] = useState<SandboxSettingsView>()
  const [draft, setDraft] = useState<SandboxE2bDraft>(defaultSandboxE2bDraft)
  const [apiKeyAction, setApiKeyAction] = useState<ApiKeyChange>({ mode: "keep" })
  const [environments, setEnvironments] = useState<EnvironmentHost[]>([])
  const [busy, setBusy] = useState(false)
  const [disconnecting, setDisconnecting] = useState<string>()
  const [error, setError] = useState("")
  const [envError, setEnvError] = useState("")
  const [status, setStatus] = useState("")
  const [conflict, setConflict] = useState(false)
  const canSave = connected && connection.supports("settings.update")
  const canListEnvs = connected && connection.supports("environments.list")
  const canDisconnectE2b = connected && connection.supports("environments.e2b.disconnect")
  const apiKeyDirty = apiKeyAction.mode === "clear"
    || (apiKeyAction.mode === "replace" && apiKeyAction.value.trim() !== "")
  const dirty = view !== undefined && (!sameDraft(draft, view.e2b) || apiKeyDirty)

  useDirtyGuard(dirty, onDirty)
  const [confirm, dialog] = useConfirmation()

  async function loadEnvironments() {
    if (!canListEnvs) {
      setEnvironments([])
      return
    }
    setEnvError("")
    try {
      setEnvironments(await connection.client.call("environments.list", {}, readEnvironmentsList))
    } catch (cause) {
      setEnvError(errorMessage(cause))
    }
  }

  async function refresh() {
    if (busy || !connected) return
    if (dirty && !await confirm(text("Discard unsaved sandbox settings?", "放弃未保存的沙箱设置？"))) return
    setBusy(true)
    setError("")
    setStatus("")
    try {
      if (connection.supports("settings.read")) {
        const next = await connection.client.call(
          "settings.read",
          { source: "sandbox", scope: "user" },
          readSandboxSettings,
        )
        setView(next)
        setDraft(next.e2b)
        setApiKeyAction({ mode: "keep" })
        setConflict(false)
      } else {
        setView(undefined)
        setError(text("Sandbox settings are unavailable on this server.", "当前服务器不支持沙箱设置。"))
      }
      await loadEnvironments()
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  useEffect(() => {
    if (connected && !dirty) void refresh()
  }, [connected])

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!view || !dirty || busy || conflict || !canSave) return
    setBusy(true)
    setError("")
    setStatus("")
    try {
      const next = await connection.client.call("settings.update", {
        source: "sandbox",
        scope: "user",
        expectedRevision: view.revision,
        document: buildSandboxDocument(draft, apiKeyAction),
      }, readSandboxSettings)
      setView(next)
      setDraft(next.e2b)
      setApiKeyAction({ mode: "keep" })
      setConflict(false)
      setStatus(text("Sandbox settings saved.", "沙箱设置已保存。"))
    } catch (cause) {
      const isConflict = cause instanceof RpcError && cause.appError === "settings_conflict"
      setConflict(isConflict)
      setError(isConflict
        ? text("Sandbox settings changed on disk. Reload before saving again.", "沙箱设置已在磁盘上更改，请重新加载后再保存。")
        : errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  async function disconnect(target: string) {
    if (!canDisconnectE2b || disconnecting !== undefined) return
    if (!await confirm(text(`Disconnect environment "${target}"?`, `断开环境 "${target}"？`))) return
    setDisconnecting(target)
    setEnvError("")
    try {
      await connection.client.call("environments.e2b.disconnect", { name: target }, readE2bDisconnect)
      await loadEnvironments()
    } catch (cause) {
      setEnvError(errorMessage(cause))
    } finally {
      setDisconnecting(undefined)
    }
  }

  function update<K extends keyof SandboxE2bDraft>(key: K, value: SandboxE2bDraft[K]) {
    setDraft((current) => ({ ...current, [key]: value }))
    setStatus("")
  }

  return <article className="rw-settings">
    {dialog}
    <h1>{text("Sandbox", "沙箱")}</h1>
    {error && <p className="rw-error" role="alert">{error}</p>}
    {status && !dirty && <p role="status">{status}</p>}
    {view && <form className="rw-settings-card rw-settings-form" onSubmit={save}>
      <h2>{text("E2B Sandbox", "E2B 沙箱")}</h2>
      <p>{text(
        "Configure the E2B API endpoint and defaults used when creating remote sandboxes. Leave API key empty to read from the environment variable.",
        "配置创建远程 E2B 沙箱时使用的接口地址与默认参数。API 密钥留空时会从下方环境变量读取。",
      )}</p>
      <div className="rw-sandbox-grid">
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-api-url">{text("API URL", "API 地址")}</Label>
          <Input id="sandbox-api-url" type="url" value={draft.apiUrl} disabled={busy || !canSave}
            placeholder="https://api.e2b.dev"
            onChange={(event) => update("apiUrl", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-envd-url">{text("Sandbox URL (optional)", "Sandbox 地址（可选）")}</Label>
          <Input id="sandbox-envd-url" type="url" value={draft.sandboxUrl} disabled={busy || !canSave}
            placeholder="https://..."
            onChange={(event) => update("sandboxUrl", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-domain">{text("Domain (optional)", "域名（可选）")}</Label>
          <Input id="sandbox-domain" type="text" value={draft.domain} disabled={busy || !canSave}
            placeholder="e2b.dev"
            onChange={(event) => update("domain", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-api-key">{text("API Key", "API 密钥")}</Label>
          {view.apiKeyConfigured && apiKeyAction.mode === "keep" ? (
            <div className="rw-sandbox-actions">
              <span className="rw-muted">{text("Configured (write-only)", "已配置（只写）")}</span>
              <Button type="button" size="sm" variant="secondary" isDisabled={busy || !canSave}
                onPress={() => { setApiKeyAction({ mode: "replace", value: "" }); setStatus("") }}>
                {text("Replace key", "替换密钥")}
              </Button>
              <Button type="button" size="sm" variant="tertiary" isDisabled={busy || !canSave}
                onPress={() => { setApiKeyAction({ mode: "clear" }); setStatus("") }}>
                {text("Clear key", "清除密钥")}
              </Button>
            </div>
          ) : apiKeyAction.mode === "clear" ? (
            <div className="rw-sandbox-actions">
              <span className="rw-muted">{text("Will be cleared on save", "保存后将清除")}</span>
              <Button type="button" size="sm" variant="secondary" isDisabled={busy || !canSave}
                onPress={() => { setApiKeyAction({ mode: "keep" }); setStatus("") }}>
                {text("Undo", "撤销")}
              </Button>
            </div>
          ) : (
            <div className="rw-sandbox-actions">
              <Input id="sandbox-api-key" type="password" autoComplete="new-password"
                value={apiKeyAction.mode === "replace" ? apiKeyAction.value : ""}
                disabled={busy || !canSave}
                placeholder={view.apiKeyConfigured
                  ? text("Enter replacement API key", "输入新的 API 密钥")
                  : text("Optional (or set env var)", "可选（或通过环境变量提供）")}
                onChange={(event) => { setApiKeyAction({ mode: "replace", value: event.target.value }); setStatus("") }} />
              {view.apiKeyConfigured && <Button type="button" size="sm" variant="tertiary" isDisabled={busy || !canSave}
                onPress={() => { setApiKeyAction({ mode: "keep" }); setStatus("") }}>
                {text("Cancel", "取消")}
              </Button>}
            </div>
          )}
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-api-key-env">{text("API Key Env Var", "API 密钥环境变量")}</Label>
          <Input id="sandbox-api-key-env" type="text" value={draft.apiKeyEnv} disabled={busy || !canSave}
            onChange={(event) => update("apiKeyEnv", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-template">{text("Template", "模板")}</Label>
          <Input id="sandbox-template" type="text" value={draft.template} disabled={busy || !canSave}
            onChange={(event) => update("template", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-remote-root">{text("Remote Root", "远程工作目录")}</Label>
          <Input id="sandbox-remote-root" type="text" value={draft.remoteRoot} disabled={busy || !canSave}
            onChange={(event) => update("remoteRoot", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-timeout">{text("Timeout (seconds)", "超时时间（秒）")}</Label>
          <Input id="sandbox-timeout" type="number" min={10} max={86400} value={String(draft.timeoutSeconds)} disabled={busy || !canSave}
            onChange={(event) => update("timeoutSeconds", parseNonNegativeInt(event.target.value, draft.timeoutSeconds))} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-renew-interval">{text("Renew Interval (seconds)", "续期间隔（秒）")}</Label>
          <Input id="sandbox-renew-interval" type="number" min={0} max={43200} value={String(draft.renewIntervalSeconds)} disabled={busy || !canSave}
            onChange={(event) => update("renewIntervalSeconds", parseNonNegativeInt(event.target.value, draft.renewIntervalSeconds))} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-renew-timeout">{text("Renew Timeout (seconds)", "续期时长（秒）")}</Label>
          <Input id="sandbox-renew-timeout" type="number" min={30} max={86400} value={String(draft.renewTimeoutSeconds)} disabled={busy || !canSave}
            onChange={(event) => update("renewTimeoutSeconds", parseNonNegativeInt(event.target.value, draft.renewTimeoutSeconds))} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-endpoint-binary">{text("Endpoint Binary (auto / preinstalled / path)", "Endpoint 二进制（auto / preinstalled / 本地路径）")}</Label>
          <Input id="sandbox-endpoint-binary" type="text" value={draft.endpointBinary} disabled={busy || !canSave}
            placeholder="auto"
            onChange={(event) => update("endpointBinary", event.target.value)} />
        </div>
        <div className="rw-select-field">
          <Label>{text("Endpoint Platform", "Endpoint 平台")}</Label>
          <FieldSelect label={text("Endpoint Platform", "Endpoint 平台")} value={draft.endpointPlatform}
            options={platformOptions} disabled={busy || !canSave}
            onChange={(value) => update("endpointPlatform", value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-release-url">{text("Endpoint Release URL (optional)", "Endpoint 下载地址（可选）")}</Label>
          <Input id="sandbox-release-url" type="url" value={draft.endpointReleaseUrl} disabled={busy || !canSave}
            placeholder="https://github.com/arcships/dim/releases/download/..."
            onChange={(event) => update("endpointReleaseUrl", event.target.value)} />
        </div>
        <div className="rw-sandbox-field">
          <Label htmlFor="sandbox-remote-binary">{text("Remote Binary Path", "远程二进制路径")}</Label>
          <Input id="sandbox-remote-binary" type="text" value={draft.remoteBinaryPath} disabled={busy || !canSave}
            onChange={(event) => update("remoteBinaryPath", event.target.value)} />
        </div>
      </div>
      <div className="rw-sandbox-actions">
        <Button type="submit" variant="primary" isPending={busy} isDisabled={busy || !dirty || conflict || !canSave}>
          {text("Save sandbox settings", "保存沙箱设置")}
        </Button>
        <Button type="button" size="sm" variant="secondary" isDisabled={busy || !connected} onPress={() => void refresh()}>
          <RefreshCw size={15} /> {text("Reload", "重新加载")}
        </Button>
      </div>
    </form>}
    {canListEnvs && <section className="rw-settings-card">
      <h2>{text("Connected environments", "已连接的执行环境")}</h2>
      {envError && <p className="rw-error" role="alert">{envError}</p>}
      {environments.length === 0
        ? <p>{text("No execution environments reported.", "暂无执行环境。")}</p>
        : <ul className="rw-sandbox-env-list">
          {environments.map((env) => <li key={env.target} className="rw-sandbox-env-row">
            <span className="rw-env-dot" data-online={env.online} aria-hidden="true">{env.online ? "●" : "○"}</span>
            <span className="rw-sandbox-env-meta">
              <strong>{env.target}</strong>
              <small>
                {[
                  env.online ? text("online", "在线") : text("offline", "离线"),
                  env.manifest ? `${env.manifest.os}/${env.manifest.arch}` : undefined,
                  env.manifest?.home,
                ].filter(Boolean).join(" · ")}
              </small>
            </span>
            {env.target !== "local" && canDisconnectE2b && <Button size="sm" variant="tertiary"
              isPending={disconnecting === env.target} isDisabled={disconnecting !== undefined}
              onPress={() => void disconnect(env.target)}>
              <Trash2 size={14} aria-hidden="true" /> {text("Disconnect", "断开")}
            </Button>}
          </li>)}
        </ul>}
      <Button size="sm" variant="secondary" isDisabled={busy || !connected} onPress={() => void loadEnvironments()}>
        <RefreshCw size={15} /> {text("Refresh environments", "刷新环境列表")}
      </Button>
    </section>}
  </article>
}
