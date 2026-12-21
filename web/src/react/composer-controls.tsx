import { Button, type ListBox, Popover, SearchField } from "@heroui/react"
import { Boxes, Check, ChevronsUpDown, Shield } from "lucide-react"
import { useCallback, useEffect, useImperativeHandle, useRef, useState, type ComponentProps, type Ref } from "react"
import { translate } from "./i18n"
import type { ModelId, PermissionPolicy, PermissionPreset } from "../rpc/protocol"
import { useModels } from "../stores/models"
import { useStoreValue } from "./stores"

export const candidateListProps = { shouldUseVirtualFocus: true, selectionMode: "single" } as const

export function renderCandidate(id: string): ComponentProps<typeof ListBox.Item>["render"] {
  return props => "href" in props ? <a {...props} id={id} /> : <div {...props} id={id} />
}

const presets: PermissionPreset[] = ["read-only", "workspace-write", "auto-review", "full-access"]

export type PickerHandle = { open: (onApply: () => void, onClose?: () => void) => void }

export function ModelPicker({ model, disabled, choose, efforts, chooseEffort, follow, followLabel = translate("composer.followDefaults"), decisionOnly = false, label = translate("composer.command.models"), placeholder = translate("composer.notConfigured"), ref }: {
  model: ModelId | undefined
  disabled: boolean
  choose: (value: ModelId) => void | Promise<void>
  efforts?: readonly string[]
  chooseEffort?: (value: string) => Promise<void>
  follow?: () => void
  followLabel?: string
  decisionOnly?: boolean
  label?: string
  placeholder?: string
  ref?: Ref<PickerHandle>
}) {
  const [models] = useState(useModels)
  const catalog = useStoreValue(useCallback(() => ({
    providers: models.providers,
    error: models.error,
    loading: models.loading,
    next: models.next,
  }), [models]))
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState("")
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState("")
  const commandApplied = useRef<() => void>(undefined)
  const closed = useRef<() => void>(undefined)
  const results = useRef<HTMLDivElement>(null)
  const search = useRef<HTMLInputElement>(null)
  const [browsing, setBrowsing] = useState<ModelId>()
  const target = browsing ?? model
  const preview = catalog.providers?.find(p => p.providerId === target?.providerId)?.models.find(row => row.id === target?.modelId)
    ?? catalog.providers?.[0]?.models[0]
  const modelEfforts = catalog.providers?.find(p => p.providerId === model?.providerId)?.models.find(row => row.id === model?.modelId)?.reasoningEfforts ?? efforts
  const key = model === undefined ? undefined : `${model.providerId}/${model.modelId}`
  const resolved = model === undefined ? undefined : models.nameOf(model)
  const known = useRef<{ key: string; name: string }>(undefined)
  if (key !== undefined && resolved !== undefined && resolved !== model?.modelId) known.current = { key, name: resolved }
  const cached = known.current !== undefined && known.current.key === key ? known.current.name : undefined
  const modelName = model === undefined ? placeholder : cached ?? resolved ?? model.modelId
  useImperativeHandle(ref, () => ({ open(onApply, onClose) { commandApplied.current = onApply; closed.current = onClose; setOpen(true) } }), [])

  useEffect(() => {
    if (!open) return
    const timer = setTimeout(() => { void models.load({ query: query.trim(), ...(decisionOnly ? { decisionOnly: true } : {}) }) }, query === "" ? 0 : 180)
    return () => {
      clearTimeout(timer)
      models.clear()
    }
  }, [open, query, decisionOnly, models])

  function changeOpen(next: boolean) {
    setOpen(next)
    if (!next) {
      const leaving = closed.current
      commandApplied.current = undefined
      closed.current = undefined
      setQuery("")
      setError("")
      setBrowsing(undefined)
      if (leaving !== undefined) requestAnimationFrame(leaving)
    }
  }

  async function apply(update: () => void | Promise<void>, keepOpen = false) {
    if (saving) return
    setSaving(true)
    setError("")
    try {
      await update()
      const applied = commandApplied.current
      commandApplied.current = undefined
      applied?.()
      if (keepOpen) search.current?.focus({ preventScroll: true })
      else changeOpen(false)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSaving(false)
    }
  }

  return <Popover isOpen={open} onOpenChange={changeOpen}>
    <Button size="sm" variant="tertiary" className="rw-model rw-model-trigger" isDisabled={disabled} aria-label={`${label}: ${modelName}`}>
      <Boxes size={15} aria-hidden="true" /><span>{modelName}</span><ChevronsUpDown size={13} aria-hidden="true" />
    </Button>
    <Popover.Content placement="top start" className="rw-controls-menu rw-model-panel">
      <Popover.Dialog aria-label={label} render={(props) =>
        <section {...props} onKeyDownCapture={(event) => {
          if (event.key !== "Escape" || event.nativeEvent.isComposing || event.keyCode === 229) return
          event.preventDefault()
          event.stopPropagation()
          if (saving) return
          if (query.trim() !== "") {
            setQuery("")
            setBrowsing(undefined)
            search.current?.focus()
            return
          }
          changeOpen(false)
        }} />}>
        <SearchField autoFocus fullWidth aria-label={translate("composer.searchModels")} value={query}
          onChange={(value) => { setQuery(value); setBrowsing(undefined) }}>
          <SearchField.Group>
            <SearchField.SearchIcon />
            <SearchField.Input ref={search} placeholder={translate("composer.searchModels")} onKeyDown={(event) => {
              if (event.key !== "ArrowDown" || event.nativeEvent.isComposing || event.keyCode === 229) return
              const first = results.current?.querySelector<HTMLButtonElement>("button:enabled")
              if (first) { event.preventDefault(); first.focus() }
            }} />
            <SearchField.ClearButton />
          </SearchField.Group>
        </SearchField>
        {chooseEffort && !!modelEfforts?.length && <fieldset className="rw-model-efforts" disabled={saving || disabled}>
          <legend>{modelName} · {translate("composer.supportedEfforts")}</legend>
          {modelEfforts.map(value => <Button key={value} size="sm" variant="tertiary" onPress={() => { void apply(() => chooseEffort(value)) }}>{value}</Button>)}
        </fieldset>}
        {follow && <Button size="sm" variant="tertiary" onPress={() => { follow(); changeOpen(false) }}>{followLabel}</Button>}
        {(catalog.error || error) && <p className="rw-error" role="alert">{error || catalog.error}</p>}
        {catalog.error && <Button size="sm" variant="tertiary" onPress={() => { void models.load({ query: query.trim(), ...(decisionOnly ? { decisionOnly: true } : {}) }) }}>{translate("composer.modelRetry")}</Button>}
        {catalog.loading && <p className="rw-muted" role="status">{translate("composer.modelLoading")}</p>}
        {catalog.providers?.length === 0 && !catalog.loading && <p className="rw-muted">{translate("composer.noMatches")}</p>}
        <div className="rw-control-options" ref={results} onKeyDown={(event) => {
          if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return
          const rows = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button:enabled")]
          const index = rows.indexOf(event.target as HTMLButtonElement)
          if (index < 0) return
          event.preventDefault()
          if (event.key === "ArrowUp" && index === 0) search.current?.focus()
          else rows[index + (event.key === "ArrowDown" ? 1 : -1)]?.focus()
        }}>
          {catalog.providers?.map((provider) => <div key={provider.providerId} className="rw-model-provider">
            <h3>{provider.name}</h3>
            {provider.models.map((row) => {
              const selected = model?.providerId === provider.providerId && model.modelId === row.id
              const id = { providerId: provider.providerId, modelId: row.id }
              return <Button key={row.id} size="sm" variant="tertiary" data-preview={preview === row || undefined}
                aria-pressed={selected} isDisabled={saving} onPointerMove={() => { if (preview !== row) setBrowsing(id) }} onFocus={() => setBrowsing(id)}
                onPress={() => { void apply(() => choose(id), chooseEffort !== undefined && Boolean(row.reasoningEfforts?.length)) }}>
                <Boxes size={15} aria-hidden="true" /><span>{row.name}</span>{selected && <Check size={14} aria-hidden="true" />}
              </Button>
            })}
          </div>)}
        </div>
        {catalog.next && <Button size="sm" variant="tertiary" isDisabled={catalog.loading} onPress={() => { void models.loadMore() }}>{translate("composer.loadMoreModels")}</Button>}
        {preview && <footer className="rw-model-details">
          <div>{preview.name !== preview.id && <>{preview.name} · </>}<code>{preview.id}</code></div>
          {!!preview.reasoningEfforts?.length && <span>{translate("composer.supportedEfforts")}: {preview.reasoningEfforts.join(" · ")}</span>}
        </footer>}
      </Popover.Dialog>
    </Popover.Content>
  </Popover>
}

export function PermissionPicker({ policy, disabled, choose, openSettings, ref }: {
  policy: PermissionPolicy
  disabled: boolean
  choose: (value: PermissionPreset) => Promise<void>
  openSettings?: (path: string) => void
  ref?: Ref<PickerHandle>
}) {
  const [open, setOpen] = useState(false)
  const [confirming, setConfirming] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState("")
  const commandApplied = useRef<() => void>(undefined)
  const closed = useRef<() => void>(undefined)
  const fullAccess = useRef<HTMLButtonElement>(null)
  const cancel = useRef<HTMLButtonElement>(null)
  useImperativeHandle(ref, () => ({ open(onApply, onClose) { commandApplied.current = onApply; closed.current = onClose; setOpen(true) } }), [])
  useEffect(() => { if (confirming) cancel.current?.focus() }, [confirming])

  function changeOpen(next: boolean) {
    setOpen(next)
    if (!next) {
      const leaving = closed.current
      commandApplied.current = undefined
      closed.current = undefined
      setConfirming(false)
      setError("")
      if (leaving !== undefined) requestAnimationFrame(leaving)
    }
  }

  async function select(value: PermissionPreset) {
    if (saving || value === policy.preset) return
    setSaving(true)
    setError("")
    try {
      await choose(value)
      commandApplied.current?.()
      changeOpen(false)
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSaving(false)
    }
  }

  return <Popover isOpen={open} onOpenChange={changeOpen}>
    <Button size="sm" variant="tertiary" isDisabled={disabled}
      aria-label={`${translate("composer.permission.label")}: ${translate(`composer.permission.preset.${policy.preset}`)}`}>
      <Shield size={15} aria-hidden="true" /> {translate(`composer.permission.preset.${policy.preset}`)}
    </Button>
    <Popover.Content placement="top start" className="rw-controls-menu">
      <Popover.Dialog aria-label={translate("composer.permission.label")} render={(props) =>
        <section {...props} onKeyDownCapture={(event) => {
          if (event.key !== "Escape" || event.nativeEvent.isComposing || event.keyCode === 229) return
          event.preventDefault()
          event.stopPropagation()
          if (saving) return
          if (confirming) {
            setConfirming(false)
            requestAnimationFrame(() => fullAccess.current?.focus())
            return
          }
          changeOpen(false)
        }} />}>
        {confirming
          ? <>
            <p>{translate("composer.permission.fullAccessConfirm")}</p>
            <div className="rw-control-actions">
              <Button size="sm" variant="tertiary" ref={cancel} isDisabled={saving} onPress={() => setConfirming(false)}>{translate("common.cancel")}</Button>
              <Button size="sm" isPending={saving} onPress={() => { void select("full-access") }}>{translate("composer.permission.preset.full-access")}</Button>
            </div>
          </>
          : <div className="rw-control-options rw-permission-options">
            {presets.map((preset) => <Button key={preset} size="sm" variant={preset === policy.preset ? "secondary" : "tertiary"}
              ref={preset === "full-access" ? fullAccess : undefined}
              aria-pressed={preset === policy.preset} isDisabled={saving}
              onPress={() => { if (preset !== policy.preset && preset === "full-access") setConfirming(true); else void select(preset) }}>
              <span>{translate(`composer.permission.preset.${preset}`)}<small>{translate(`composer.permission.description.${preset}`)}</small></span>
              {preset === policy.preset && <Check size={14} />}
            </Button>)}
          </div>}
        {policy.allowedTools.length > 0 && <p className="rw-muted">{translate("composer.permission.allowedTools")} · {policy.allowedTools.join(", ")}</p>}
        {policy.disallowedTools.length > 0 && <p className="rw-muted">{translate("composer.permission.disallowedTools")} · {policy.disallowedTools.join(", ")}</p>}
        {error && <p className="rw-error" role="alert">{error}</p>}
        {openSettings !== undefined && <Button size="sm" variant="tertiary"
          onPress={() => { openSettings("/settings/permissions"); changeOpen(false) }}>{translate("composer.permission.processIsolation")}</Button>}
      </Popover.Dialog>
    </Popover.Content>
  </Popover>
}
