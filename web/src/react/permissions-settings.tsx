import { FieldSelect } from "./field-select"
import { ModelPicker } from "./composer-controls"
import { useConfirmation } from "./confirmation"
import { Button, Input, Label } from "@heroui/react"
import { Plus, Trash2 } from "lucide-react"
import { useEffect, useState, type FormEvent } from "react"
import { RpcError } from "../rpc/client"
import {
  buildIsolationDocument, isolationModeOptions, readApprovalReviewSettings, readExecutionSettings, readRevision, readRules, readSandboxBackend, readWorkspaceGrants,
  type ApprovalReviewSettings, type CommandRule, type ExecutionSettings, type RulesView, type SandboxBackend, type WorkspaceGrant,
} from "../rpc/general-settings"
import type { ModelId } from "../rpc/protocol"
import { readAck, readModelPage } from "../rpc/read"
import { connection, errorMessage, readPhase, useDirtyGuard, useStoreValue } from "./stores"

type Isolation = Pick<ExecutionSettings, "sandbox" | "network">

function sameModel(a: ModelId | undefined, b: ModelId | undefined) {
  return a?.providerId === b?.providerId && a?.modelId === b?.modelId
}

function sameRule(a: CommandRule, b: CommandRule) {
  return a.command === b.command && a.match === b.match && a.decision === b.decision
}

export function PermissionsSettings({ text, onDirty }: {
  text: (en: string, zh: string) => string
  onDirty: (dirty: boolean) => void
}) {
  const phase = useStoreValue(readPhase)
  const [rulesView, setRulesView] = useState<RulesView>()
  const [rules, setRules] = useState<CommandRule[]>([])
  const [execution, setExecution] = useState<ExecutionSettings>()
  const [isolation, setIsolation] = useState<Isolation>({ sandbox: true, network: true })
  const [backend, setBackend] = useState<SandboxBackend>()
  const [workspaceGrants, setWorkspaceGrants] = useState<WorkspaceGrant[]>()
  const [grantsError, setGrantsError] = useState("")
  const [reviewSettings, setReviewSettings] = useState<ApprovalReviewSettings>()
  const [reviewModel, setReviewModel] = useState<ModelId | undefined>()
  const [decisionModel, setDecisionModel] = useState<ModelId | undefined>()
  const [hasDecisionModels, setHasDecisionModels] = useState(false)
  const [reviewError, setReviewError] = useState("")
  const [reviewConflict, setReviewConflict] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [isolationError, setIsolationError] = useState("")
  const [rulesConflict, setRulesConflict] = useState(false)
  const [isolationConflict, setIsolationConflict] = useState(false)
  const [status, setStatus] = useState("")
  const connected = phase === "connected"
  const disabled = busy || !connected
  const canSetRules = connection.supports("permission.set_rules")
  const canSetIsolation = connection.supports("settings.update")
  const canRemoveGrants = connection.supports("workspace.grants.remove")
  const rulesDirty = rulesView !== undefined && (rules.length !== rulesView.commandRules.length
    || rules.some((rule, index) => !sameRule(rule, rulesView.commandRules[index]!)))
  const isolationDirty = execution !== undefined && (isolation.sandbox !== execution.sandbox || isolation.network !== execution.network)
  const reviewDirty = reviewSettings !== undefined && (!sameModel(reviewModel, reviewSettings.model) || !sameModel(decisionModel, reviewSettings.decisionModel))
  const dirty = rulesDirty || isolationDirty || reviewDirty

  useDirtyGuard(dirty, onDirty)
  const [confirm, dialog] = useConfirmation()

  async function load() {
    if (disabled) return
    if (dirty && !await confirm(text("Discard unsaved permission settings?", "放弃未保存的权限设置？"))) return
    setBusy(true)
    setError("")
    setIsolationError("")
    setGrantsError("")
    setReviewError("")
    setStatus("")
    const [rulesResult, executionResult, backendResult, grantsResult, reviewResult, decisionModelsResult] = await Promise.allSettled([
      connection.supports("permission.rules") ? connection.client.call("permission.rules", {}, readRules)
        : Promise.reject(new Error(text("Command rules are unavailable on this server.", "当前服务器不支持命令规则。"))),
      connection.supports("settings.read") ? connection.client.call("settings.read", { source: "execution", scope: "user" }, readExecutionSettings)
        : Promise.reject(new Error(text("Process isolation settings are unavailable on this server.", "当前服务器不支持进程隔离设置。"))),
      connection.supports("host.execution.backend") ? connection.client.call("host.execution.backend", {}, readSandboxBackend)
        : Promise.reject(new Error(text("Sandbox status is unavailable on this server.", "当前服务器不支持查询沙盒状态。"))),
      connection.supports("workspace.grants.list") ? connection.client.call("workspace.grants.list", {}, readWorkspaceGrants)
        : Promise.resolve(undefined),
      connection.supports("settings.read") ? connection.client.call("settings.read", { source: "approval-review", scope: "user" }, readApprovalReviewSettings)
        : Promise.resolve(undefined),
      connection.supports("provider.models.query") ? connection.client.call("provider.models.query", { decisionOnly: true, limit: 1 }, readModelPage)
        : Promise.resolve(undefined),
    ])
    if (rulesResult.status === "fulfilled") {
      setRulesView(rulesResult.value)
      setRules(rulesResult.value.commandRules)
      setRulesConflict(false)
    } else {
      setError(errorMessage(rulesResult.reason))
    }
    if (executionResult.status === "fulfilled") {
      setExecution(executionResult.value)
      setIsolation(executionResult.value)
      setIsolationConflict(false)
    }
    if (backendResult.status === "fulfilled") setBackend(backendResult.value)
    else setBackend(undefined)
    if (grantsResult.status === "fulfilled") {
      setWorkspaceGrants(grantsResult.value)
    } else {
      setGrantsError(errorMessage(grantsResult.reason))
    }
    if (reviewResult.status === "fulfilled" && reviewResult.value !== undefined) {
      setReviewSettings(reviewResult.value)
      setReviewModel(reviewResult.value.model)
      setDecisionModel(reviewResult.value.decisionModel)
      setReviewConflict(false)
    } else if (reviewResult.status === "rejected") {
      setReviewError(errorMessage(reviewResult.reason))
    }
    if (decisionModelsResult.status === "fulfilled" && decisionModelsResult.value !== undefined) {
      setHasDecisionModels(decisionModelsResult.value.models.some((row) => !row.disabled))
    } else {
      setHasDecisionModels(false)
    }
    const isolationFailure = executionResult.status === "rejected" ? executionResult : backendResult
    if (isolationFailure.status === "rejected") {
      setIsolationError(errorMessage(isolationFailure.reason))
    }
    setBusy(false)
  }

  useEffect(() => {
    if (connected && !dirty) void load()
  }, [connected])

  async function saveRules(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!rulesView || !rulesDirty || disabled || rulesConflict || !canSetRules) return
    setError("")
    setStatus("")
    if (rules.some(({ command }) => !command.trim() || /[;&|`()<>$\n\r]/.test(command))) {
      setError(text(
        "Enter a simple command without shell separators, substitutions or redirection.",
        "请输入不含 Shell 分隔符、替换或重定向的简单命令。",
      ))
      return
    }
    const removesDeny = rulesView.commandRules.some((previous) => previous.decision === "deny" && !rules.some((rule) => sameRule(previous, rule)))
    const key = (rule: CommandRule) => `${rule.match}:${rule.command}`
    const allowed = new Set(rulesView.commandRules.filter(({ decision }) => decision === "allow").map(key))
    const addsAllow = rules.some((rule) => rule.decision === "allow" && !allowed.has(key(rule)))
    if ((removesDeny || addsAllow) && !await confirm(text(
      "Save command rules that may allow additional commands? Denied permission presets still take precedence.",
      "保存可能放行更多命令的规则？权限预设中的拒绝仍然优先。",
    ))) return
    setBusy(true)
    try {
      const revision = await connection.client.call("permission.set_rules", { expectedRevision: rulesView.revision, commandRules: rules }, readRevision)
      setRulesView({ revision, commandRules: rules })
      setStatus(text("Command rules saved.", "命令规则已保存。"))
    } catch (cause) {
      const conflict = cause instanceof RpcError && cause.appError === "permission_rules_conflict"
      setRulesConflict(conflict)
      setError(conflict ? text("Command rules changed. Reload before saving again. Your draft is still here.", "命令规则已变更。请重新加载后再保存，当前草稿已保留。")
        : errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  async function saveIsolation(reset = false) {
    if (!execution || disabled || isolationConflict || !canSetIsolation || (!reset && !isolationDirty)) return
    const document = buildIsolationDocument(execution, isolation, reset)
    const widens = execution.sandbox && (!document.sandbox || (!execution.network && document.network))
    if ((reset || widens) && !await confirm(reset
      ? text("Reset process isolation to default (Sandboxed · Network allowed)?", "将进程隔离恢复为默认（沙盒隔离 · 允许网络）？")
      : text("Run new commands with less isolation? Running processes keep their current boundary.", "降低新命令的隔离级别？正在运行的进程保留当前边界。"))) return
    setBusy(true)
    setIsolationError("")
    setStatus("")
    try {
      const next = await connection.client.call("settings.update", {
        source: "execution", scope: "user", expectedRevision: execution.revision, document,
      }, readExecutionSettings)
      setExecution(next)
      setIsolation(next)
      setStatus(text("Isolation settings saved.", "隔离设置已保存。"))
    } catch (cause) {
      const conflict = cause instanceof RpcError && cause.appError === "settings_conflict"
      setIsolationConflict(conflict)
      setIsolationError(conflict ? text("Process isolation settings changed. Reload before saving again. Your draft is still here.", "进程隔离设置已变更。请重新加载后再保存，当前草稿已保留。")
        : errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  async function saveReviewSettings(reset = false) {
    if (!reviewSettings || disabled || reviewConflict || !canSetIsolation || (!reset && !reviewDirty)) return
    setBusy(true)
    setReviewError("")
    setStatus("")
    const nextModel = reset ? undefined : reviewModel
    const nextDecision = reset ? undefined : decisionModel
    const document: Record<string, unknown> = {}
    if (nextModel !== undefined) document.model = nextModel
    if (nextDecision !== undefined) document.decisionModel = nextDecision
    try {
      const next = await connection.client.call("settings.update", {
        source: "approval-review", scope: "user", expectedRevision: reviewSettings.revision, document,
      }, readApprovalReviewSettings)
      setReviewSettings(next)
      setReviewModel(next.model)
      setDecisionModel(next.decisionModel)
      setStatus(text("Auto-review settings saved.", "自动审批设置已保存。"))
    } catch (cause) {
      const conflict = cause instanceof RpcError && cause.appError === "settings_conflict"
      setReviewConflict(conflict)
      setReviewError(conflict ? text("Auto-review settings changed. Reload before saving again. Your draft is still here.", "自动审批设置已变更。请重新加载后再保存，当前草稿已保留。")
        : errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  async function removeGrant(grant: WorkspaceGrant) {
    if (disabled || !canRemoveGrants) return
    setBusy(true)
    setGrantsError("")
    setStatus("")
    try {
      await connection.client.call("workspace.grants.remove", {
        workspaceRoot: grant.workspaceRoot,
        path: grant.path,
      }, readAck)
      setWorkspaceGrants((current) => current?.filter((item) => !(item.workspaceRoot === grant.workspaceRoot && item.path === grant.path)))
      setStatus(text("Workspace grant removed.", "工作区路径授权已移除。"))
    } catch (cause) {
      setGrantsError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  function editRule(index: number, change: Partial<CommandRule>) {
    setRules((current) => current.map((rule, position) => position === index ? { ...rule, ...change } : rule))
    setStatus("")
  }

  const mode = !isolation.sandbox ? "off" : isolation.network ? "network" : "isolated"
  return <article className="rw-settings">
    {dialog}
    <h1>{text("Permissions", "权限")}</h1>
    <Button className="rw-settings-reload" size="sm" variant="secondary" isPending={busy} isDisabled={!connected}
      onPress={() => void load()}>{text("Reload permissions", "重新加载权限")}</Button>
    {status && <p role="status">{status}</p>}
    {isolationError && <p className="rw-error" role="alert">{isolationError}</p>}
    {execution && <form className="rw-settings-card" onSubmit={(event) => { event.preventDefault(); void saveIsolation() }}>
      <h2>{text("Process isolation", "进程隔离")}</h2>
      <p>{text(
        "Host-level local sandbox options for bounded permission modes (Workspace write and Auto review). Full access runs local commands directly on the host without the local sandbox. Running processes keep their boundary; idle local shells refresh when permission mode or grants change. Default is workspace-write sandbox with network allowed; on hosts without a sandbox backend, default mode degrades visibly unless strict mode is enabled.",
        "用于受限权限模式（工作区读写与智能审批）的主机级本地沙盒选项。完全访问模式下本地命令不经沙盒直接本机运行。已运行的进程保留原边界；空闲本地 Shell 会在权限模式或授权变化时自动重建。默认为工作区可写沙盒并允许网络；在无沙盒后端的主机上，默认模式会明确降级，除非开启严格模式。",
      )}</p>
      {backend?.available === false && <p className="rw-error">
        {text("Sandbox unavailable on this host", "此主机上沙盒不可用")} · {backend.reason}
      </p>}
      {backend?.available === true && backend.writeOnly && <p className={mode === "isolated" ? "rw-error" : "rw-muted"} role={mode === "isolated" ? "alert" : undefined}>
        {mode === "isolated"
          ? text(
              `New commands are refused while network access is off on this write-only sandbox. Enable network access or turn process isolation off to run commands. (${backend.reason})`,
              `当前仅写沙盒在关闭网络时会拒绝启动新命令。请允许网络或关闭进程隔离后再运行命令。（${backend.reason}）`,
            )
          : text(
              `Write-only sandbox on this host: writes stay confined, but credential reads are not blocked and network-off is unsupported (refuses commands). (${backend.reason})`,
              `此主机使用仅写沙盒：写入受限于工作区与授权路径，但无法屏蔽凭据读取，也不支持关闭网络（关闭网络将拒绝命令）。（${backend.reason}）`,
            )}
      </p>}
      <div className="rw-select-field">
        {text("Isolation mode", "隔离模式")}
        <FieldSelect label={text("Isolation mode", "隔离模式")} value={mode} disabled={disabled || !canSetIsolation}
          onChange={(selectedValue) => {
            const value = selectedValue
            setIsolation({ sandbox: value !== "off", network: value === "network" })
            setStatus("")
          }} options={isolationModeOptions(backend, execution, isolation, text)} />
      </div>
      <div className="rw-setting-options">
        <Button type="button" size="sm" variant="secondary"
          isDisabled={disabled || isolationConflict || !canSetIsolation || (execution.sandbox && execution.network)}
          onPress={() => void saveIsolation(true)}>{text("Reset to default", "恢复默认")}</Button>
        <Button type="submit" size="sm" isDisabled={disabled || isolationConflict || !isolationDirty || !canSetIsolation}>
          {text("Save isolation settings", "保存隔离设置")}
        </Button>
      </div>
    </form>}
    {reviewError && <p className="rw-error" role="alert">{reviewError}</p>}
    {reviewSettings && <form className="rw-settings-card" onSubmit={(event) => { event.preventDefault(); void saveReviewSettings() }}>
      <h2>{text("Auto review", "智能审批")}</h2>
      <p>{text(
        "Choose the model used when permission mode is set to Auto review. Falls back to manual approval on error or timeout.",
        "选择智能审批模式下使用的模型。模型出错或超时时会直接回退为人工审批。",
      )}</p>
      <div className="rw-select-field">
        <span>{text("Auto-review model", "自动审批模型")}</span>
        <ModelPicker
          model={reviewModel}
          disabled={disabled || !canSetIsolation}
          label={text("Auto-review model", "自动审批模型")}
          placeholder={text("Follow session model", "跟随当前会话模型")}
          follow={() => { setReviewModel(undefined); setStatus("") }}
          followLabel={text("Follow session model", "跟随当前会话模型")}
          choose={(model) => { setReviewModel(model); setStatus("") }}
        />
      </div>
      {(hasDecisionModels || decisionModel !== undefined) && <div className="rw-select-field">
        <span>{text("Fast approval", "加速审批")}</span>
        <small className="rw-muted">{text(
          "Optional decision model to speed up approval checks before invoking the review model.",
          "可选的决策模型，用于在调用审批模型前加速判断。",
        )}</small>
        <ModelPicker
          model={decisionModel}
          disabled={disabled || !canSetIsolation}
          decisionOnly
          label={text("Fast approval", "加速审批")}
          placeholder={text("Off", "关闭")}
          follow={() => { setDecisionModel(undefined); setStatus("") }}
          followLabel={text("Off", "关闭")}
          choose={(model) => { setDecisionModel(model); setStatus("") }}
        />
      </div>}
      <div className="rw-setting-options">
        <Button type="button" size="sm" variant="secondary"
          isDisabled={disabled || reviewConflict || !canSetIsolation || (reviewSettings.model === undefined && reviewSettings.decisionModel === undefined)}
          onPress={() => void saveReviewSettings(true)}>{text("Reset to default", "恢复默认")}</Button>
        <Button type="submit" size="sm" isDisabled={disabled || reviewConflict || !reviewDirty || !canSetIsolation}>
          {text("Save auto-review settings", "保存自动审批设置")}
        </Button>
      </div>
    </form>}
    {error && <p className="rw-error" role="alert">{error}</p>}
    {rulesView && <form className="rw-settings-card" onSubmit={saveRules}>
      <h2>{text("Command rules", "命令规则")}</h2>
      <p>{text(
        "These user rules apply to process-starting tools in every session. Deny takes precedence over Allow. Rules match command words.",
        "这些用户规则适用于所有会话中启动进程的工具。拒绝优先于允许。规则按命令词匹配。",
      )}</p>
      <div className="rw-permission-rules">
        {rules.map((rule, index) => <div className="rw-field-row rw-permission-rule" key={index}>
          <Label className="grid w-full gap-1">
            {text("Command", "命令")}
            <Input fullWidth required value={rule.command} disabled={disabled || !canSetRules} onChange={(event) => editRule(index, { command: event.target.value })} />
          </Label>
          <div className="rw-select-field">
            {text("Match", "匹配方式")}
            <FieldSelect label={text("Match", "匹配方式")} value={rule.match} disabled={disabled || !canSetRules}
              onChange={(selectedValue) => {
                const match = selectedValue
                if (match === "exact" || match === "prefix") editRule(index, { match })
              }} options={[
                { value: "exact", label: text("Exact", "精确") },
                { value: "prefix", label: text("Prefix", "前缀") },
              ]} />
          </div>
          <div className="rw-select-field">
            {text("Decision", "决策")}
            <FieldSelect label={text("Decision", "决策")} value={rule.decision} disabled={disabled || !canSetRules}
              onChange={(selectedValue) => {
                const decision = selectedValue
                if (decision === "allow" || decision === "deny") editRule(index, { decision })
              }} options={[
                { value: "deny", label: text("Deny", "拒绝") },
                { value: "allow", label: text("Allow", "允许") },
              ]} />
          </div>
          <Button type="button" size="sm" variant="tertiary" isIconOnly aria-label={`${text("Remove rule", "移除规则")} ${index + 1}`}
            isDisabled={disabled || !canSetRules} onPress={() => {
              setRules((current) => current.filter((_, position) => position !== index))
              setStatus("")
            }}><Trash2 size={15} /></Button>
        </div>)}
      </div>
      {rules.length === 0 && <p>{text("No command rules.", "尚无命令规则。")}</p>}
      <div className="rw-setting-options">
        <Button type="button" size="sm" variant="secondary" isDisabled={disabled || !canSetRules} onPress={() => {
          setRules((current) => [...current, { command: "", match: "prefix", decision: "deny" }])
          setStatus("")
        }}><Plus size={15} /> {text("Add rule", "添加规则")}</Button>
        <Button type="submit" size="sm" isDisabled={disabled || rulesConflict || !rulesDirty || !canSetRules}>{text("Save rules", "保存规则")}</Button>
      </div>
    </form>}
    {grantsError && <p className="rw-error" role="alert">{grantsError}</p>}
    {workspaceGrants !== undefined && <section className="rw-settings-card">
      <h2>{text("Workspace grants", "工作区路径授权")}</h2>
      <p>{text(
        "Saved path grants apply to all sessions in the matching workspace across file tools and local sandboxed commands.",
        "已保存的路径授权适用于对应工作区中的所有会话，覆盖文件工具与本地沙盒命令。",
      )}</p>
      {workspaceGrants.length === 0 ? <p>{text("No workspace grants.", "尚无工作区路径授权。")}</p> : <div className="rw-permission-rules">
        {workspaceGrants.map((grant) => <div className="rw-field-row rw-permission-rule" key={`${grant.workspaceRoot}\0${grant.path}`}>
          <div className="grid w-full gap-1">
            <code>[{grant.mode} {grant.kind}] {grant.path}</code>
            <small>{grant.workspaceRoot}</small>
          </div>
          <Button type="button" size="sm" variant="tertiary" isIconOnly aria-label={`${text("Remove workspace grant", "移除工作区路径授权")} ${grant.path}`}
            isDisabled={disabled || !canRemoveGrants} onPress={() => void removeGrant(grant)}><Trash2 size={15} /></Button>
        </div>)}
      </div>}
    </section>}
  </article>
}
