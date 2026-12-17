import { Button, Checkbox, Label, Popover } from "@heroui/react"
import { ChevronsUpDown, Container, Plus, RefreshCw, Star, X } from "lucide-react"
import { useEffect, useState } from "react"
import { translate } from "./i18n"
import {
  newE2bTargetName,
  readEnvironmentsList,
  type EnvironmentHost,
} from "../rpc/environments"
import type { SessionEnvironmentsReply } from "../rpc/protocol"
import type { CreateSessionEnv } from "../stores/sessions"
import { chat, connection, errorMessage } from "./stores"

function hostDetail(host: EnvironmentHost): string {
  const parts: string[] = []
  if (host.manifest) parts.push(`${host.manifest.os}/${host.manifest.arch}`)
  if (!host.online) parts.push(translate("env.offline"))
  const root = host.manifest?.roots[0] ?? host.manifest?.home
  if (root) parts.push(root)
  return parts.join(" · ")
}

type DisplayHost = {
  target: string
  online: boolean | undefined
  detail: string
  pendingE2b?: boolean
}

export function NewSessionEnvPicker({ selected, defaultEnv, disabled, onChange }: {
  selected: readonly CreateSessionEnv[]
  defaultEnv: string
  disabled: boolean
  onChange: (envs: CreateSessionEnv[], defaultEnv: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [hosts, setHosts] = useState<EnvironmentHost[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState("")
  const canList = connection.supports("environments.list")
  const canConnectE2b = connection.supports("session.env.provision.e2b")

  async function refresh() {
    if (!canList) return
    setLoading(true)
    setError("")
    try {
      setHosts(await connection.client.call("environments.list", {}, readEnvironmentsList))
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    if (open) void refresh()
  }, [open])

  const selectedTargets = new Set(selected.map((entry) => entry.target))
  const localHost = hosts.find((host) => host.target === "local")
  const displayHosts: DisplayHost[] = [
    localHost
      ? { target: "local", online: localHost.online, detail: hostDetail(localHost) }
      : { target: "local", online: true, detail: "" },
    ...hosts
      .filter((host) => host.target !== "local")
      .map((host): DisplayHost => ({
        target: host.target,
        online: host.online,
        detail: hostDetail(host),
      })),
    ...selected
      .filter((entry) => entry.target !== "local" && !hosts.some((host) => host.target === entry.target))
      .map((entry): DisplayHost => ({
        target: entry.target,
        online: undefined,
        detail: entry.provisionE2b ? translate("env.pendingE2b") : translate("env.unknown"),
        ...(entry.provisionE2b ? { pendingE2b: true } : {}),
      })),
  ]

  function toggleTarget(host: DisplayHost, checked: boolean) {
    if (checked) {
      if (selectedTargets.has(host.target)) return
      const next: CreateSessionEnv[] = [
        ...selected,
        { target: host.target },
      ]
      onChange(next, defaultEnv || host.target)
    } else {
      if (selected.length <= 1) return
      const next = selected.filter((entry) => entry.target !== host.target)
      const nextDefault = defaultEnv === host.target ? next[0]!.target : defaultEnv
      onChange(next, nextDefault)
    }
  }

  function addPendingE2b() {
    if (!canConnectE2b || disabled) return
    const target = newE2bTargetName()
    const entry: CreateSessionEnv = {
      target,
      owner: true,
      provisionE2b: true,
    }
    const next = [...selected.filter((item) => item.target !== target), entry]
    onChange(next, target)
  }

  const extra = selected.length > 1 ? ` +${selected.length - 1}` : ""
  const label = `${defaultEnv || "local"}${extra}`

  return <Popover isOpen={open} onOpenChange={setOpen}>
    <Button type="button" size="sm" variant="tertiary" className="rw-env-trigger" isDisabled={disabled}
      aria-label={`${translate("env.label")}: ${label}`}>
      <Container size={15} aria-hidden="true" />
      <span>{label}</span>
      <ChevronsUpDown size={13} aria-hidden="true" />
    </Button>
    <Popover.Content placement="top start" className="rw-controls-menu rw-env-menu">
      <Popover.Dialog aria-label={translate("env.label")}>
        <div className="rw-env-menu-head">
          <strong>{translate("env.newSessionTitle")}</strong>
          {canList && <Button type="button" size="sm" variant="ghost" isIconOnly isDisabled={loading}
            aria-label={translate("env.refresh")} onPress={() => void refresh()}>
            <RefreshCw size={14} aria-hidden="true" />
          </Button>}
        </div>
        {error && <p className="rw-error" role="alert">{error}</p>}
        {loading && hosts.length === 0 && <p className="rw-muted" role="status">{translate("common.loading")}</p>}
        <div className="rw-env-list">
          {displayHosts.map((host) => {
            const isChecked = selectedTargets.has(host.target)
            const isDefault = defaultEnv === host.target
            const glyph = host.online === true ? "●" : host.pendingE2b ? "◌" : "○"
            return <div key={host.target} className="rw-env-row">
              <Checkbox isSelected={isChecked} isDisabled={isChecked && selected.length <= 1}
                onChange={(checked) => toggleTarget(host, checked)}>
                <Checkbox.Content>
                  <Checkbox.Control><Checkbox.Indicator /></Checkbox.Control>
                  <Label className="rw-env-row-label">
                    <span className="rw-env-dot" data-online={host.online} aria-hidden="true">{glyph}</span>
                    <span>
                      <strong>{host.target}</strong>
                      {host.detail && <small>{host.detail}</small>}
                    </span>
                  </Label>
                </Checkbox.Content>
              </Checkbox>
              {isChecked && selected.length > 1 && <Button type="button" size="sm"
                variant={isDefault ? "secondary" : "ghost"} isIconOnly
                aria-label={translate("env.setDefault", { target: host.target })}
                aria-pressed={isDefault}
                onPress={() => onChange([...selected], host.target)}>
                <Star size={13} aria-hidden="true" />
              </Button>}
            </div>
          })}
        </div>
        {canConnectE2b && <Button type="button" size="sm" variant="secondary"
          isDisabled={disabled} onPress={addPendingE2b}>
          <Plus size={14} aria-hidden="true" /> {translate("env.newE2b")}
        </Button>}
      </Popover.Dialog>
    </Popover.Content>
  </Popover>
}

export function SessionEnvPicker({ sessionId, environments, disabled }: {
  sessionId: string
  environments: SessionEnvironmentsReply | undefined
  disabled: boolean
}) {
  const [open, setOpen] = useState(false)
  const [hosts, setHosts] = useState<EnvironmentHost[]>([])
  const [loading, setLoading] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const canList = connection.supports("environments.list")
  const canConnectE2b = connection.supports("session.env.provision.e2b")

  async function refresh() {
    setLoading(true)
    setError("")
    try {
      const tasks: Promise<unknown>[] = [chat.refreshEnvironments(sessionId)]
      if (canList) {
        tasks.push(connection.client.call("environments.list", {}, readEnvironmentsList).then(setHosts))
      }
      await Promise.all(tasks)
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    if (open) void refresh()
  }, [open, sessionId])

  const active = environments?.envs.find((entry) => entry.target === environments.defaultEnv) ?? environments?.envs[0]
  const extra = environments && environments.envs.length > 1 ? ` +${environments.envs.length - 1}` : ""
  const online = active?.online ?? true
  const pillText = active
    ? `${active.target}${online ? "" : ` (${translate("env.offline")})`}${extra}`
    : "local"

  const attachedTargets = new Set(environments?.envs.map((entry) => entry.target) ?? [])
  const unattached = hosts.filter((host) => !attachedTargets.has(host.target))

  async function run(action: () => Promise<unknown>) {
    if (busy) return
    setBusy(true)
    setError("")
    try {
      await action()
      if (canList) {
        setHosts(await connection.client.call("environments.list", {}, readEnvironmentsList))
      }
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  return <Popover isOpen={open} onOpenChange={setOpen}>
    <Button type="button" size="sm" variant="tertiary" className="rw-env-trigger"
      data-offline={!online || undefined} isDisabled={disabled}
      aria-label={`${translate("env.label")}: ${pillText}`}>
      <span className="rw-env-dot" data-online={online} aria-hidden="true">{online ? "●" : "○"}</span>
      <span>{pillText}</span>
      <ChevronsUpDown size={13} aria-hidden="true" />
    </Button>
    <Popover.Content placement="top start" className="rw-controls-menu rw-env-menu">
      <Popover.Dialog aria-label={translate("env.label")}>
        <div className="rw-env-menu-head">
          <strong>{translate("env.sessionTitle")}</strong>
          <Button type="button" size="sm" variant="ghost" isIconOnly isDisabled={loading || busy}
            aria-label={translate("env.refresh")} onPress={() => void refresh()}>
            <RefreshCw size={14} aria-hidden="true" />
          </Button>
        </div>
        {error && <p className="rw-error" role="alert">{error}</p>}
        <div className="rw-env-list">
          {environments?.envs.map((entry) => {
            const isDefault = entry.target === environments.defaultEnv
            const detail = [
              entry.manifest ? `${entry.manifest.os}/${entry.manifest.arch}` : undefined,
              !entry.online ? translate("env.offline") : undefined,
              entry.cwd,
            ].filter(Boolean).join(" · ")
            return <div key={entry.target} className="rw-env-row">
              <Button type="button" size="sm" variant={isDefault ? "secondary" : "tertiary"}
                className="rw-env-select" isDisabled={busy || disabled || isDefault}
                aria-pressed={isDefault}
                onPress={() => void run(() => chat.setDefaultEnvironment(sessionId, entry.target))}>
                <span className="rw-env-dot" data-online={entry.online} aria-hidden="true">{entry.online ? "●" : "○"}</span>
                <span className="rw-env-text">
                  <strong>{isDefault ? `★ ${entry.target}` : entry.target}</strong>
                  <small>{detail}</small>
                </span>
              </Button>
              {environments.envs.length > 1 && <Button type="button" size="sm" variant="ghost" isIconOnly
                isDisabled={busy || disabled}
                aria-label={translate("env.detach", { target: entry.target })}
                onPress={() => void run(() => chat.detachEnvironment(sessionId, entry.target))}>
                <X size={13} aria-hidden="true" />
              </Button>}
            </div>
          })}
        </div>
        {(unattached.length > 0 || canConnectE2b) && <>
          <div className="rw-env-section-label">{translate("env.availableTitle")}</div>
          <div className="rw-env-list">
            {unattached.map((host) => <Button key={host.target} type="button" size="sm" variant="tertiary"
              className="rw-env-select" isDisabled={busy || disabled}
              onPress={() => void run(() => chat.attachEnvironment(sessionId, host.target, { makeDefault: true }))}>
              <Plus size={13} aria-hidden="true" />
              <span className="rw-env-dot" data-online={host.online} aria-hidden="true">{host.online ? "●" : "○"}</span>
              <span className="rw-env-text">
                <strong>{host.target}</strong>
                {hostDetail(host) && <small>{hostDetail(host)}</small>}
              </span>
            </Button>)}
            {canConnectE2b && <Button type="button" size="sm" variant="secondary" isPending={busy}
              isDisabled={busy || disabled}
              onPress={() => void run(() => chat.connectAndAttachE2b(sessionId, true))}>
              <Plus size={14} aria-hidden="true" /> {translate("env.newE2b")}
            </Button>}
          </div>
        </>}
      </Popover.Dialog>
    </Popover.Content>
  </Popover>
}
