import { Button, Input, Label, TextArea } from "@heroui/react"
import { Download, Plus, Power, RefreshCw, Trash2 } from "lucide-react"
import { useEffect, useState, type FormEvent } from "react"
import { FieldSelect } from "./field-select"
import { useConfirmation } from "./confirmation"
import {
  LINK_INSTALL_TIMEOUT_MS,
  buildLinkSetRequest,
  buildSandboxDocument,
  defaultRemoteLinkDraft,
  defaultSandboxE2bDraft,
  readE2bDisconnect,
  readEnvironmentsList,
  readLinkInstall,
  readLinkRemove,
  readLinkStatusEntry,
  readLinksList,
  readSandboxSettings,
  type ApiKeyChange,
  type EndpointPlatform,
  type EnvironmentHost,
  type LinkStatusEntry,
  type LinksListReply,
  type RemoteLinkDraft,
  type RemoteLinkPreset,
  type SandboxE2bDraft,
  type SandboxSettingsView,
} from "../rpc/environments"
import { RpcError } from "../rpc/client"
import { connection, errorMessage, readPhase, useDirtyGuard, useStoreValue } from "./stores"

const platformOptions: readonly { value: EndpointPlatform; label: string }[] = [
  { value: "linux-x64", label: "linux-x64" },
  { value: "linux-arm64", label: "linux-arm64" },
]

const linkPresetOptions: readonly { value: RemoteLinkPreset; label: string }[] = [
  { value: "go:link-websocket-dial", label: "WebSocket Dial (go:link-websocket-dial)" },
  { value: "go:link-websocket-listen", label: "WebSocket Listen (go:link-websocket-listen)" },
  { value: "go:link-ssh-dial", label: "SSH Dial (go:link-ssh-dial)" },
  { value: "go:link-tailscale", label: "Tailscale (go:link-tailscale)" },
  { value: "go:link-tcp-dial", label: "TCP Dial (go:link-tcp-dial)" },
  { value: "custom", label: "Custom Go plugin (JSON)" },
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
  const [linksView, setLinksView] = useState<LinksListReply>()
  const [linkDraft, setLinkDraft] = useState<RemoteLinkDraft>(defaultRemoteLinkDraft)
  const [linkBusy, setLinkBusy] = useState(false)
  const [installingPlugin, setInstallingPlugin] = useState<string>()
  const [togglingLink, setTogglingLink] = useState<string>()
  const [removingLink, setRemovingLink] = useState<string>()
  const [linkError, setLinkError] = useState("")
  const [linkStatus, setLinkStatus] = useState("")
  const [busy, setBusy] = useState(false)
  const [disconnecting, setDisconnecting] = useState<string>()
  const [error, setError] = useState("")
  const [envError, setEnvError] = useState("")
  const [status, setStatus] = useState("")
  const [conflict, setConflict] = useState(false)
  const canSave = connected && connection.supports("settings.update")
  const canListEnvs = connected && connection.supports("environments.list")
  const canDisconnectE2b = connected && connection.supports("environments.e2b.disconnect")
  const canListLinks = connected && connection.supports("environments.links.list")
  const canSetLinks = connected && connection.supports("environments.links.set")
  const canRemoveLinks = connected && connection.supports("environments.links.remove")
  const canInstallLinks = connected && connection.supports("environments.links.install")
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

  async function loadLinks(clearError = true) {
    if (!canListLinks) {
      setLinksView(undefined)
      return
    }
    if (clearError) setLinkError("")
    try {
      setLinksView(await connection.client.call("environments.links.list", {}, readLinksList))
    } catch (cause) {
      if (clearError) setLinkError(errorMessage(cause))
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
      await Promise.all([loadEnvironments(), loadLinks()])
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

  async function installLinkPlugin(kind: string, force = false) {
    if (!canInstallLinks || installingPlugin !== undefined) return
    setInstallingPlugin(kind)
    setLinkError("")
    setLinkStatus("")
    try {
      const reply = await connection.client.call(
        "environments.links.install",
        force ? { plugin: kind, force: true } : { plugin: kind },
        readLinkInstall,
        LINK_INSTALL_TIMEOUT_MS,
      )
      setLinkStatus(reply.alreadyInstalled
        ? text(`${reply.binary} ${reply.version} is already installed.`, `${reply.binary} ${reply.version} 已安装。`)
        : text(`Installed ${reply.binary} ${reply.version}.`, `已安装 ${reply.binary} ${reply.version}。`))
      if (reply.reloadErrors.length > 0) {
        setLinkError(reply.reloadErrors.join("; "))
      }
      await Promise.all([loadLinks(false), loadEnvironments()])
    } catch (cause) {
      setLinkError(errorMessage(cause))
      await Promise.all([loadLinks(false), loadEnvironments()])
    } finally {
      setInstallingPlugin(undefined)
    }
  }

  async function addLink(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!canSetLinks || linkBusy) return
    let request: ReturnType<typeof buildLinkSetRequest>
    try {
      request = buildLinkSetRequest(linkDraft)
    } catch (cause) {
      setLinkError(errorMessage(cause))
      return
    }
    setLinkBusy(true)
    setLinkError("")
    setLinkStatus("")
    try {
      const entry = await connection.client.call(
        "environments.links.set",
        request,
        readLinkStatusEntry,
        LINK_INSTALL_TIMEOUT_MS,
      )
      setLinkDraft(defaultRemoteLinkDraft())
      setLinkStatus(text(
        `Configured link "${entry.id}" (${entry.state}).`,
        `已配置远程连接 "${entry.id}"（${entry.state}）。`,
      ))
      await Promise.all([loadLinks(false), loadEnvironments()])
    } catch (cause) {
      setLinkError(errorMessage(cause))
      await Promise.all([loadLinks(false), loadEnvironments()])
    } finally {
      setLinkBusy(false)
    }
  }

  async function toggleLink(link: LinkStatusEntry) {
    if (!canSetLinks || togglingLink !== undefined) return
    setTogglingLink(link.id)
    setLinkError("")
    setLinkStatus("")
    try {
      await connection.client.call(
        "environments.links.set",
        {
          id: link.id,
          name: link.name,
          config: link.config,
          enabled: !link.enabled,
          autoInstall: !link.enabled,
        },
        readLinkStatusEntry,
        LINK_INSTALL_TIMEOUT_MS,
      )
      await Promise.all([loadLinks(false), loadEnvironments()])
    } catch (cause) {
      setLinkError(errorMessage(cause))
      await Promise.all([loadLinks(false), loadEnvironments()])
    } finally {
      setTogglingLink(undefined)
    }
  }

  async function removeLink(id: string) {
    if (!canRemoveLinks || removingLink !== undefined) return
    if (!await confirm(text(`Remove remote link "${id}"?`, `删除远程连接 "${id}"？`))) return
    setRemovingLink(id)
    setLinkError("")
    setLinkStatus("")
    try {
      await connection.client.call("environments.links.remove", { id }, readLinkRemove)
      await Promise.all([loadLinks(), loadEnvironments()])
    } catch (cause) {
      setLinkError(errorMessage(cause))
    } finally {
      setRemovingLink(undefined)
    }
  }

  function updateLinkDraft<K extends keyof RemoteLinkDraft>(key: K, value: RemoteLinkDraft[K]) {
    setLinkDraft((current) => ({ ...current, [key]: value }))
    setLinkError("")
    setLinkStatus("")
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
    {canListLinks && <section className="rw-settings-card">
      <h2>{text("Custom remote links (rutis-network)", "自定义远程连接（rutis-network）")}</h2>
      <p>{text(
        "Connect headless machines (dim-endpoint) or another dim-app-server (--expose-env) over rutis-network Go link plugins. Missing official plugins are downloaded and verified against pinned SHA-256 digests.",
        "通过 rutis-network Go 连接插件接入无界面远端机器（dim-endpoint）或开启 --expose-env 的另一台 dim-app-server。缺少的官方插件会自动下载并按内置 SHA-256 摘要校验。",
      )}</p>
      {linkError && <p className="rw-error" role="alert">{linkError}</p>}
      {linkStatus && <p role="status">{linkStatus}</p>}
      {linksView && linksView.links.length > 0
        ? <ul className="rw-sandbox-env-list">
          {linksView.links.map((link) => {
            const active = link.state === "active"
            return <li key={link.id} className="rw-sandbox-env-row">
              <span className="rw-env-dot" data-online={active} aria-hidden="true">{active ? "●" : "○"}</span>
              <span className="rw-sandbox-env-meta">
                <strong>{link.id}</strong>
                <small>
                  {[link.name, link.state, link.error].filter(Boolean).join(" · ")}
                </small>
              </span>
              {canSetLinks && <Button size="sm" variant="secondary"
                isPending={togglingLink === link.id} isDisabled={togglingLink !== undefined || removingLink !== undefined}
                onPress={() => void toggleLink(link)}>
                <Power size={14} aria-hidden="true" /> {link.enabled ? text("Disable", "停用") : text("Enable", "启用")}
              </Button>}
              {canRemoveLinks && <Button size="sm" variant="tertiary"
                isPending={removingLink === link.id} isDisabled={removingLink !== undefined || togglingLink !== undefined}
                onPress={() => void removeLink(link.id)}>
                <Trash2 size={14} aria-hidden="true" /> {text("Remove", "删除")}
              </Button>}
            </li>
          })}
        </ul>
        : <p className="rw-muted">{text("No remote links configured.", "尚未配置远程连接。")}</p>}
      {canSetLinks && <form className="rw-settings-form" onSubmit={addLink}>
        <h3>{text("Add remote link", "添加远程连接")}</h3>
        <div className="rw-sandbox-grid">
          <div className="rw-sandbox-field">
            <Label htmlFor="link-id">{text("Link ID", "连接 ID")}</Label>
            <Input id="link-id" type="text" value={linkDraft.id} disabled={linkBusy}
              placeholder="vps-1"
              onChange={(event) => updateLinkDraft("id", event.target.value)} />
          </div>
          <div className="rw-select-field">
            <Label>{text("Transport plugin", "传输插件")}</Label>
            <FieldSelect label={text("Transport plugin", "传输插件")} value={linkDraft.preset}
              options={linkPresetOptions} disabled={linkBusy}
              onChange={(value) => updateLinkDraft("preset", value)} />
          </div>
          {linkDraft.preset === "custom" && <div className="rw-sandbox-field">
            <Label htmlFor="link-custom-name">{text("Plugin name", "插件名称")}</Label>
            <Input id="link-custom-name" type="text" value={linkDraft.customName} disabled={linkBusy}
              placeholder="go:link-grpc-dial"
              onChange={(event) => updateLinkDraft("customName", event.target.value)} />
          </div>}
          {(linkDraft.preset === "go:link-websocket-dial" || linkDraft.preset === "go:link-websocket-listen") ? <>
            <div className="rw-sandbox-field">
              <Label htmlFor="link-address">{text("WebSocket Address", "WebSocket 地址")}</Label>
              <Input id="link-address" type="url" value={linkDraft.address} disabled={linkBusy}
                placeholder={linkDraft.preset === "go:link-websocket-dial"
                  ? "wss://remote.example:7443/rutis"
                  : "wss://0.0.0.0:7443/rutis"}
                onChange={(event) => updateLinkDraft("address", event.target.value)} />
            </div>
            <div className="rw-sandbox-field">
              <Label htmlFor="link-token-file">{text("Bearer Token File", "Bearer Token 文件路径")}</Label>
              <Input id="link-token-file" type="text" value={linkDraft.tokenFile} disabled={linkBusy}
                placeholder="/path/to/link.token"
                onChange={(event) => updateLinkDraft("tokenFile", event.target.value)} />
            </div>
            {linkDraft.preset === "go:link-websocket-dial" ? (
              <div className="rw-sandbox-field">
                <Label htmlFor="link-ca">{text("CA Certificate File (optional)", "CA 证书路径（可选）")}</Label>
                <Input id="link-ca" type="text" value={linkDraft.ca} disabled={linkBusy}
                  placeholder="/path/to/ca.pem"
                  onChange={(event) => updateLinkDraft("ca", event.target.value)} />
              </div>
            ) : <>
              <div className="rw-sandbox-field">
                <Label htmlFor="link-cert">{text("Server Certificate File", "服务端证书路径")}</Label>
                <Input id="link-cert" type="text" value={linkDraft.cert} disabled={linkBusy}
                  placeholder="/path/to/server.pem"
                  onChange={(event) => updateLinkDraft("cert", event.target.value)} />
              </div>
              <div className="rw-sandbox-field">
                <Label htmlFor="link-key">{text("Server Key File", "服务端私钥路径")}</Label>
                <Input id="link-key" type="text" value={linkDraft.key} disabled={linkBusy}
                  placeholder="/path/to/server-key.pem"
                  onChange={(event) => updateLinkDraft("key", event.target.value)} />
              </div>
            </>}
          </> : <div className="rw-sandbox-field">
            <Label htmlFor="link-config-json">{text("Plugin Config (JSON object)", "插件配置（JSON 对象）")}</Label>
            <TextArea id="link-config-json" fullWidth rows={4} value={linkDraft.configJson} disabled={linkBusy}
              placeholder='{"address": "..."}'
              onChange={(event) => updateLinkDraft("configJson", event.target.value)} />
          </div>}
        </div>
        <div className="rw-sandbox-actions">
          <Button type="submit" variant="primary" isPending={linkBusy} isDisabled={linkBusy || !connected}>
            <Plus size={15} aria-hidden="true" /> {text("Add & connect link", "添加并连接")}
          </Button>
          <Button type="button" size="sm" variant="secondary" isDisabled={linkBusy || !connected} onPress={() => void loadLinks()}>
            <RefreshCw size={15} /> {text("Refresh links", "刷新连接")}
          </Button>
        </div>
      </form>}
      {linksView && linksView.availablePlugins.length > 0 && <>
        <h3>{text("Official rutis-network Go plugins", "官方 rutis-network Go 插件")}</h3>
        <ul className="rw-sandbox-env-list">
          {linksView.availablePlugins.map((plugin) => <li key={plugin.kind} className="rw-sandbox-env-row">
            <span className="rw-env-dot" data-online={plugin.installed} aria-hidden="true">{plugin.installed ? "●" : "○"}</span>
            <span className="rw-sandbox-env-meta">
              <strong>{plugin.binary} ({plugin.version})</strong>
              <small>{plugin.plugins.join(", ")}</small>
            </span>
            {plugin.installed
              ? <div className="rw-sandbox-actions">
                <span className="rw-muted">{text("Installed", "已安装")}</span>
                {canInstallLinks && <Button size="sm" variant="tertiary"
                  isPending={installingPlugin === plugin.kind} isDisabled={installingPlugin !== undefined}
                  onPress={() => void installLinkPlugin(plugin.kind, true)}>
                  <RefreshCw size={14} aria-hidden="true" /> {text("Reinstall", "重装")}
                </Button>}
              </div>
              : canInstallLinks && <Button size="sm" variant="secondary"
                isPending={installingPlugin === plugin.kind} isDisabled={installingPlugin !== undefined}
                onPress={() => void installLinkPlugin(plugin.kind)}>
                <Download size={14} aria-hidden="true" /> {text("Install", "安装")}
              </Button>}
          </li>)}
        </ul>
      </>}
    </section>}
  </article>
}
