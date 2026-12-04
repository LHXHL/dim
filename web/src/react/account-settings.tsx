import { appLocale } from "./i18n"
import { Button, Modal, buttonVariants } from "@heroui/react"
import { ArrowUpRight, CalendarDays, Check, CircleAlert, Copy, ExternalLink, Gift, Globe, RefreshCw, RotateCcw, ShoppingCart } from "lucide-react"
import { useEffect, useLayoutEffect, useRef, useState } from "react"
import { copyText } from "../clipboard"
import { dimMarkPath } from "../components/brand-mark"
import {
  readManagementPage, readReferral, readResetBatches, readUsage,
  type AccountReferral, type AccountUsage, type ManagementInfo,
} from "../rpc/management"
import { readAck } from "../rpc/read"
import { ProviderAuth } from "./provider-auth"
import { connection, useStoreValue } from "./stores"

const readOnline = () => connection.phase === "connected"
const providerErrorId = "dimcode-api-oauth"
type Text = (en: string, zh: string) => string
type ResetKind = keyof NonNullable<AccountUsage["resets"]>
type Reset = { providerId: string; subscriptionId: number; resetType: "window" | "monthly_full"; idempotencyKey: string }
type Meter = { id: string; label: string; used?: number; total?: number; remaining?: number; unlimited?: boolean; expires?: string; unit?: string }
const errorMessage = (cause: unknown) => cause instanceof Error ? cause.message : String(cause)
const day = 86_400_000

function formatDate(value?: string, rolling = false) {
  if (value === undefined) return
  const date = new Date(value)
  if (!Number.isFinite(date.getTime())) return
  return new Intl.DateTimeFormat(appLocale.value, rolling
    ? date.getTime() - Date.now() < day ? { hour: "2-digit", minute: "2-digit", hour12: false } : { month: "short", day: "numeric" }
    : { dateStyle: "long" }).format(date)
}

function usedRatio({ used, total, remaining }: Meter) {
  if (total === undefined || total <= 0) return
  const usedUnits = used ?? (remaining === undefined ? undefined : total - remaining)
  return usedUnits === undefined ? undefined : Math.min(1, Math.max(0, usedUnits / total))
}

function AccountMeter({ meter, text, rolling = false }: { meter: Meter; text: Text; rolling?: boolean }) {
  const { label, used, total, remaining, unlimited, expires, unit } = meter
  const ratio = unlimited ? undefined : usedRatio(meter)
  const percent = ratio === undefined ? undefined : Math.floor(ratio * 100)
  const amount = new Intl.NumberFormat(appLocale.value, { notation: "compact", maximumFractionDigits: 1 })
  const current = used ?? (total !== undefined && remaining !== undefined ? Math.max(0, total - remaining) : undefined)
  const resetDate = formatDate(expires, rolling)
  return <div className="rw-account-meter" data-tone={percent === undefined ? undefined : percent >= 90 ? "danger" : percent >= 70 ? "warning" : undefined}>
    <div className="rw-account-meter-head"><strong>{label}</strong>{resetDate && <small>{text("Resets", "重置于")} · {resetDate}</small>}</div>
    {unlimited ? <span className="rw-muted">{text("Unlimited", "不限量")}</span> : <div className="rw-account-meter-values">
      {(current !== undefined || total !== undefined) && <span>{current === undefined ? "—" : amount.format(current)} / {total === undefined ? "—" : amount.format(total)}{unit && ` ${unit}`}</span>}
      {percent !== undefined && <><progress max={100} value={percent} aria-label={label} />
        <span>{text(`${percent}% used`, `已使用 ${percent}%`)}</span></>}
    </div>}
  </div>
}

export function AccountSettings({ text, onDirty }: { text: Text; onDirty: (dirty: boolean) => void }) {
  const online = useStoreValue(readOnline)
  const [provider, setProvider] = useState<ManagementInfo>()
  const [usage, setUsage] = useState<AccountUsage>()
  const [referral, setReferral] = useState<AccountReferral>()
  const [batches, setBatches] = useState<ReturnType<typeof readResetBatches>>()
  const [resetDialog, setResetDialog] = useState<ResetKind>()
  const [batchesLoading, setBatchesLoading] = useState(false)
  const [loading, setLoading] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [usageError, setUsageError] = useState("")
  const [referralError, setReferralError] = useState("")
  const [batchError, setBatchError] = useState("")
  const [resetError, setResetError] = useState("")
  const [refreshError, setRefreshError] = useState("")
  const [notice, setNotice] = useState("")
  const [recovery, setRecovery] = useState<string>()
  const [pendingReset, setPendingReset] = useState<Reset>()
  const [authDirty, setAuthDirty] = useState(false)
  const [copied, setCopied] = useState<"uid" | "code" | "url">()
  const request = useRef(0)
  const previousAccount = useRef("")
  const batchRequest = useRef(0)
  const identity = provider?.account?.state.identity
  const uid = identity?.uid
  const signedIn = provider?.account?.state.authenticated === true
  const permitted = (method: string) => online && !busy && !loading && connection.supports(method)

  useLayoutEffect(() => {
    onDirty(authDirty || pendingReset !== undefined)
    return () => onDirty(false)
  }, [authDirty, pendingReset, onDirty])

  async function load() {
    if (!online || !connection.supports("provider.management.list")) return false
    const id = ++request.current
    setLoading(true)
    setError("")
    setUsageError("")
    setReferralError("")
    setRecovery(undefined)
    try {
      const view = await connection.client.call("provider.management.list", { accountsOnly: true, limit: 128 }, readManagementPage)
      if (id !== request.current) return false
      const account = view.providers.find((row) => row.account?.namespace === "account")
      const state = account?.account?.state
      const fingerprint = JSON.stringify([account?.providerId, state?.authenticated, state?.identity?.issuer, state?.identity?.subject, state?.preview])
      if (fingerprint !== previousAccount.current) {
        previousAccount.current = fingerprint
        batchRequest.current++
        setPendingReset(undefined)
        setBatches(undefined)
        setResetDialog(undefined)
        setBatchesLoading(false)
        setUsage(undefined)
        setReferral(undefined)
        setCopied(undefined)
        setNotice("")
        setResetError("")
        setBatchError("")
        setRefreshError("")
      }
      setProvider(account)
      const failure = view.errors.find((item) => item.providerId === (account?.providerId ?? providerErrorId))
      if (failure) {
        setError(failure.message)
        setRecovery(failure.providerId)
      } else if (state?.recoveryRequired) setRecovery(account?.providerId)
      if (state?.authenticated && account) {
        const params = { providerId: account.providerId }
        await Promise.all([
          connection.supports("account.usage") ? connection.client.call("account.usage", params, readUsage).then((usage) => {
            if (id === request.current) setUsage(usage)
          }, (cause) => { if (id === request.current) setUsageError(errorMessage(cause)) }) : undefined,
          connection.supports("account.referral") ? connection.client.call("account.referral", params, readReferral).then((referral) => {
            if (id === request.current) setReferral(referral)
          }, (cause) => { if (id === request.current) setReferralError(errorMessage(cause)) }) : undefined,
        ])
      }
      return id === request.current
    } catch (cause) {
      if (id === request.current) setError(errorMessage(cause))
      return false
    } finally {
      if (id === request.current) setLoading(false)
    }
  }

  useEffect(() => {
    if (online) void load()
    else {
      setLoading(false)
      closeResetDialog()
    }
    return () => { request.current++; batchRequest.current++ }
  }, [online])

  async function accountAction(method: "account.logout" | "account.recover" | "provider.refresh", providerId: string) {
    if (!permitted(method)) return
    if (method === "account.logout" && !window.confirm(text("Sign out of this account?", "退出此账户？"))) return
    setBusy(true)
    setNotice("")
    setError("")
    setRefreshError("")
    try {
      await connection.client.call(method, { providerId }, readAck)
      if (method === "provider.refresh") setNotice(text("Model list refreshed.", "模型列表已刷新。"))
      else await load()
    } catch (cause) {
      if (method === "provider.refresh") setRefreshError(errorMessage(cause))
      else setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  async function loadBatches(providerId: string) {
    if (!online || !connection.supports("account.reset_batches")) return
    const id = ++batchRequest.current
    setBatchError("")
    setBatchesLoading(true)
    try {
      const result = await connection.client.call("account.reset_batches", { providerId }, readResetBatches)
      if (id === batchRequest.current) setBatches(result)
    } catch (cause) {
      if (id === batchRequest.current) setBatchError(errorMessage(cause))
    } finally {
      if (id === batchRequest.current) setBatchesLoading(false)
    }
  }

  function closeResetDialog() {
    batchRequest.current++
    setBatchesLoading(false)
    setResetDialog(undefined)
  }

  async function applyReset(kind: ResetKind) {
    const resetType = kind === "window" ? "window" : "monthly_full"
    const subscriptionId = usage?.subscriptionId
    if (!provider || subscriptionId === undefined || !permitted("account.apply_reset") || (pendingReset && pendingReset.resetType !== resetType)) return
    const reset = pendingReset ?? { providerId: provider.providerId, subscriptionId, resetType, idempotencyKey: crypto.randomUUID() }
    setPendingReset(reset)
    closeResetDialog()
    setBusy(true)
    setResetError("")
    try {
      await connection.client.call("account.apply_reset", reset, readAck)
      setPendingReset(undefined)
      setNotice(text("Usage reset.", "用量已重置。"))
      await load()
    } catch (cause) {
      setResetError(`${errorMessage(cause)} ${text("Retry the same reset to check its result without consuming another credit.", "重试同一种重置可确认结果，不会重复消耗额度。")}`)
    } finally {
      setBusy(false)
    }
  }

  const plan = usage?.plan
  const end = plan?.expiresAt ?? (plan?.currentTermStart ? undefined : plan?.lastTermEnd)
  const endLabel = formatDate(end)
  const daysLeft = end === undefined ? Number.NaN : Math.ceil((Date.parse(end) - Date.now()) / day)
  const state = plan?.status?.toLowerCase()
  const expired = Boolean(plan && (state === "expired" || (end && Date.parse(end) <= Date.now())
    || (!plan.currentTermStart && !plan.expiresAt && plan.lastTermStatus?.toLowerCase() === "ended")))
  const status = expired ? text("Expired", "已到期")
    : plan?.cancelAtPeriodEnd && end ? text("Expiring", "即将到期")
    : state === "active" ? text("Active", "生效中") : state === "trial" || state === "trialing" ? text("Trial", "试用中")
    : state === "past_due" ? text("Past due", "逾期") : state === "canceled" || state === "cancelled" ? text("Cancelled", "已取消") : plan?.status
  const price = plan?.priceAmount === undefined ? undefined : /^[A-Z]{3}$/iu.test(plan.priceCurrency ?? "CNY")
    ? new Intl.NumberFormat(appLocale.value, { style: "currency", currency: plan.priceCurrency ?? "CNY", currencyDisplay: "narrowSymbol" }).format(plan.priceAmount / 100)
    : `${(plan.priceAmount / 100).toLocaleString(appLocale.value)} ${plan.priceCurrency}`
  const interval = plan?.priceInterval === "month" ? text("month", "月") : plan?.priceInterval === "year" ? text("year", "年")
    : plan?.priceInterval === "week" ? text("week", "周") : plan?.priceInterval === "day" ? text("day", "天") : plan?.priceInterval
  const credits: Meter | undefined = usage?.credits && (usage.credits.unlimited || plan || (usage.credits.totalUnits ?? 0) > 0 || (usage.credits.remainingUnits ?? 0) > 0) ? {
    id: "credits", label: text("Monthly credits", "月度额度"), used: usage.credits.usedUnits, total: usage.credits.totalUnits,
    remaining: usage.credits.remainingUnits, unlimited: usage.credits.unlimited, expires: usage.credits.resetsAt,
  } : undefined
  const windows: Meter[] = [...usage?.windows ?? []].sort((a, b) => a.durationHours - b.durationHours)
    .map(({ durationHours, tokenUsed, tokenCap, expiresAt }) => ({
      id: `window-${durationHours}`, label: durationHours >= 168 && durationHours % 168 === 0 ? `${durationHours / 168}${text("w", " 周")}`
        : durationHours >= 24 && durationHours % 24 === 0 ? `${durationHours / 24}${text("d", " 天")}` : `${durationHours}${text("h", " 小时")}`,
      used: tokenUsed, total: tokenCap, expires: expiresAt,
    }))
  const depleted = Boolean(plan && credits && !credits.unlimited && !expired && (credits.remaining === 0 || usedRatio(credits) === 1))
  const subscriptionUrl = usage?.subscriptionUrl
  const pricingUrl = usage?.pricingUrl
  const name = identity?.name || identity?.email || provider?.displayName || text("Dim account", "Dim 账户")
  const initials = (identity?.name || identity?.email || "D").trim().split(/[\s@._-]+/u).filter(Boolean)
    .slice(0, 2).map(word => [...word][0]).join("").toLocaleUpperCase(appLocale.value)
  const resetLabel = (kind: ResetKind) => kind === "window" ? text("Window reset", "窗口重置") : text("Monthly full reset", "每月全量重置")
  const resetKinds: ResetKind[] = usage?.windows.length || pendingReset?.resetType === "window" ? ["window", "monthlyFull"] : ["monthlyFull"]
  const resetRetry = (kind: ResetKind) => pendingReset?.resetType === (kind === "window" ? "window" : "monthly_full")

  async function copy(key: NonNullable<typeof copied>, value: string) {
    try { await copyText(value); setCopied(key) }
    catch (cause) { setError(errorMessage(cause)) }
  }

  return <article className="rw-settings rw-account">
    <div className="rw-account-card-head">
      <h1>{text("Account", "账户")}</h1>
      {!signedIn && <Button size="sm" variant="ghost" isIconOnly aria-label={text("Refresh account", "刷新账户")}
        isDisabled={!permitted("provider.management.list")} onPress={() => void load()}><RefreshCw size={17} aria-hidden="true" /></Button>}
    </div>
    {!online && <p role="status">{text("Disconnected.", "连接已断开。")}</p>}
    {loading && <p role="status">{text("Loading account…", "正在加载账户…")}</p>}
    {error && <p className="rw-error" role="alert">{error}</p>}
    {notice && <p role="status">{notice}</p>}
    {recovery && <div><Button size="sm" variant="secondary" isDisabled={!permitted("account.recover")}
      onPress={() => void accountAction("account.recover", recovery)}>{text("Recover stored sign-in", "恢复已保存的登录")}</Button></div>}
    {!provider && !loading && !error && online && <p>{text("Dim account is unavailable on this connection.", "当前连接无法使用 Dim 账户。")}</p>}
    {provider?.account && !signedIn && <section className="rw-settings-card">
      <h2>{text("Sign in to Dim", "登录 Dim")}</h2>
      <p>{text("Sign in to see your plan, usage and account benefits.", "登录后可查看套餐、用量与账户权益。")}</p>
      <ProviderAuth key={provider.providerId} provider={{ ...provider, account: provider.account }} text={text} onDirty={setAuthDirty}
        onFinished={async (refreshError) => { await load(); setRefreshError(refreshError ?? "") }} />
    </section>}
    {signedIn && provider && <>
      {expired && <div className="rw-account-alert" role="status">
        <CircleAlert size={17} aria-hidden="true" /><div><strong>{text("Your plan has expired", "套餐已到期")}</strong>
          <p>{text("Choose a plan to restore your subscription benefits.", "选购套餐以恢复订阅权益。")}</p></div>
        {subscriptionUrl && <a className={buttonVariants({ size: "sm" })} href={subscriptionUrl} target="_blank" rel="noopener noreferrer"><ShoppingCart size={15} />{text("Choose a plan", "选购套餐")}</a>}
      </div>}
      <section className="rw-account-card rw-account-identity">
        <span className="rw-account-avatar" aria-hidden="true">{initials || "D"}</span>
        <div className="rw-account-name">
          <h2>{name}</h2>
          {identity?.name && identity.email && <p className="rw-muted">{identity.email}</p>}
          {uid ? <div className="rw-account-uid"><span>UID</span><code title={uid}>{uid}</code>
            <Button size="sm" variant="ghost" isIconOnly aria-label={copied === "uid" ? text("Copied", "已复制") : text("Copy UID", "复制 UID")}
              onPress={() => void copy("uid", uid)}>{copied === "uid" ? <Check size={14} /> : <Copy size={14} />}</Button>
          </div> : provider.account?.state.preview && <p className="rw-muted">{provider.account.state.preview}</p>}
        </div>
        <div className="rw-setting-options rw-account-actions">
          {subscriptionUrl && <a className={buttonVariants({ size: "sm", variant: "secondary" })} href={subscriptionUrl} target="_blank" rel="noopener noreferrer">
            <ExternalLink size={14} />{text("View plan", "查看套餐")}</a>}
          <Button size="sm" variant="ghost" isDisabled={!permitted("account.logout")}
            onPress={() => void accountAction("account.logout", provider.providerId)}>{text("Sign out", "退出登录")}</Button>
        </div>
        {refreshError && <p role="alert" className="rw-error">{text("Model list refresh failed", "刷新模型列表失败")} · {refreshError}</p>}
      </section>
      <section className="rw-account-card">
        <header className="rw-account-card-head"><h2>{text("Plan and usage", "套餐与用量")}</h2>
          <div className="rw-setting-options">
            {provider.actions.includes("refresh") && <Button size="sm" variant="ghost" isDisabled={!permitted("provider.refresh")}
              onPress={() => void accountAction("provider.refresh", provider.providerId)}>{text("Refresh model list", "刷新模型列表")}</Button>}
            <Button size="sm" variant="ghost" isIconOnly isDisabled={!permitted("provider.management.list")}
              aria-label={text("Refresh account", "刷新账户")}
              onPress={() => void load()}><RefreshCw size={17} aria-hidden="true" /></Button>
          </div>
        </header>
        <div className="rw-account-card-body">
          {usageError && <p className="rw-error" role="alert">{usageError}</p>}
          <div className="rw-account-service">
            <span className="rw-account-brand"><svg viewBox="0 0 45 32" aria-hidden="true"><path fill="currentColor" d={dimMarkPath} /></svg></span>
            <strong>DimAgent</strong>
            {(plan?.name || price) && <span className="rw-muted">{[plan?.name, price && (interval ? `${price} / ${interval}` : price)].filter(Boolean).join(" · ")}</span>}
            {status && <span className="rw-account-badge" data-expired={expired || undefined}>{status}</span>}
            {endLabel && <small className="rw-account-term">{expired ? text("Expired", "到期于") : text("Expires", "到期时间")} · {endLabel}
              {!expired && daysLeft > 0 && ` · ${text(`${daysLeft} ${daysLeft === 1 ? "day" : "days"} left`, `剩余 ${daysLeft} 天`)}`}</small>}
          </div>
          {usage?.subscriptionId !== undefined && usage.resets && <div className="rw-account-reset-bar">
            <strong>{text("Credit usage", "额度用量")}</strong>
            {resetKinds.map((kind) => {
              const balance = usage.resets![kind]
              const noUsage = kind === "window" && usage.windows.every(window => window.tokenUsed <= 0)
              const expiry = formatDate(balance.nearestExpiresAt)
              const label = resetRetry(kind) ? text("Retry reset", "重试重置") : resetLabel(kind)
              return <span key={kind} title={noUsage && !resetRetry(kind) ? text("There is no window usage to reset.", "当前没有可重置的窗口用量。") : expiry}>
                <Button size="sm" variant="ghost" aria-label={resetRetry(kind) ? label : text(`${label}, ${balance.availableCount} available`, `${label}，剩余 ${balance.availableCount} 次`)}
                  isDisabled={!permitted("account.apply_reset") || (pendingReset ? !resetRetry(kind) : balance.availableCount === 0 || noUsage)}
                  onPress={() => {
                    setBatches(undefined); setBatchError(""); setResetDialog(kind)
                    if (!resetRetry(kind)) void loadBatches(provider.providerId)
                  }}><RotateCcw size={13} aria-hidden="true" />{label}<span className="rw-account-badge" aria-hidden="true">{balance.availableCount}</span></Button>
              </span>
            })}
          </div>}
          {resetError && <p className="rw-error" role="alert">{resetError}</p>}
          {depleted && <div className="rw-account-alert" role="status"><CircleAlert size={17} aria-hidden="true" />
            <div><strong>{text("Monthly credits used up", "月度额度已用完")}</strong>
              <p>{text("Buy a top-up to keep using this plan.", "购买加油包可继续使用当前套餐。")}</p></div></div>}
          {(credits || windows.length > 0) && <div className="rw-account-meter-box">
            {credits && <div className="rw-account-meter-section"><CalendarDays size={15} aria-hidden="true" /><AccountMeter meter={credits} text={text} /></div>}
            {windows.length > 0 && <div className="rw-account-windows">
              <strong>{text("Rolling windows", "滚动窗口")}</strong>
              {windows.map(meter => <AccountMeter key={meter.id} meter={meter} text={text} rolling />)}
            </div>}
          </div>}
          {usage && usage.features.length > 0 && <div className="rw-account-meter-box">
            {usage.features.map(({ key, used, allowance, remaining, unit, unlimited, periodEnd }) => <div className="rw-account-meter-section" key={key}>
              <Globe size={15} aria-hidden="true" /><AccountMeter text={text} meter={{ id: key, label: key === "web_search" ? text("Web search", "网页搜索") : key,
                used, total: allowance, remaining, unit: unit === "call" ? text("calls", "次") : unit, unlimited, expires: periodEnd }} />
            </div>)}
          </div>}
          {usage && !plan && !credits && <p className="rw-muted">{windows.length ? text("No monthly credit balance.", "没有月度额度余额。")
            : text("No active subscription.", "暂无有效订阅。")}</p>}
          {usage && <div className="rw-setting-options rw-account-actions">
            {depleted && subscriptionUrl && <a className={buttonVariants({ size: "sm" })} href={subscriptionUrl} target="_blank" rel="noopener noreferrer">
              <ShoppingCart size={15} />{text("Buy top-up", "购买加油包")}</a>}
            {pricingUrl && <a className={buttonVariants({ size: "sm", variant: depleted && subscriptionUrl ? "secondary" : "primary" })} href={pricingUrl} target="_blank" rel="noopener noreferrer">
              <ArrowUpRight size={15} />{!plan || expired ? text("Choose a plan", "选购套餐") : text("Renew or upgrade", "续订 / 升级")}</a>}
          </div>}
        </div>
      </section>
    </>}
    {signedIn && (referral?.eligible || referralError) && <section className="rw-account-card">
      <header className="rw-account-card-head"><h2><Gift size={16} aria-hidden="true" />{text("Referrals", "推广邀请")}</h2></header>
      <div className="rw-account-card-body rw-account-referral-body">
        {referralError && <p className="rw-error" role="alert">{referralError}</p>}
        {referral?.eligible && <>
          {referral.enabled && referral.inviterRebateBp > 0 && <p className="rw-muted">{text("Your rebate", "邀请人返利")} · {referral.inviterRebateBp / 100}%</p>}
          {referral.enabled && referral.inviteeRebateBp > 0 && <p className="rw-muted">{text("Friend’s discount", "受邀人优惠")} · {referral.inviteeRebateBp / 100}%</p>}
          {(!referral.enabled || (!referral.inviterRebateBp && !referral.inviteeRebateBp)) && <p className="rw-muted">{text("No referral rewards are currently offered.", "当前没有推广奖励活动。")}</p>}
          <div className="rw-account-referral">
            <div className="rw-account-invites">
              {([["code", text("Invitation code", "邀请码"), referral.affCode], ["url", text("Invitation link", "邀请链接"), referral.inviteUrl]] as const)
                .map(([key, label, value]) => value && <div key={key}>
                  <p className="rw-muted">{label}</p><div className="rw-account-copy"><code title={value}>{value}</code>
                    <Button size="sm" variant="secondary" aria-label={copied === key ? text("Copied", "已复制") : key === "code" ? text("Copy invitation code", "复制邀请码") : text("Copy invitation link", "复制邀请链接")}
                      onPress={() => void copy(key, value)}>{copied === key ? <Check size={14} /> : <Copy size={14} />}{copied === key ? text("Copied", "已复制") : text("Copy", "复制")}</Button></div>
                </div>)}
            </div>
            <dl className="rw-account-referral-stats">
              <div><dt>{text("Invited", "已邀请")}</dt><dd>{referral.invitedCount.toLocaleString(appLocale.value)}</dd></div>
              <div><dt>{text("Subscribed", "已付费")}</dt><dd>{referral.paidCount.toLocaleString(appLocale.value)}</dd></div>
              {referral.rewardGrantedUnits !== undefined && <div><dt>{text("Rewards", "累计奖励")}</dt><dd>{referral.rewardGrantedUnits.toLocaleString(appLocale.value)}</dd></div>}
            </dl>
          </div>
        </>}
      </div>
    </section>}
    {resetDialog !== undefined && <Modal isOpen onOpenChange={open => { if (!open) closeResetDialog() }}>
      <Modal.Backdrop><Modal.Container><Modal.Dialog className="rw-conversation-action">
        <Modal.Header><Modal.Heading>{resetLabel(resetDialog)}</Modal.Heading></Modal.Header>
        <Modal.Body>
          <p>{resetRetry(resetDialog) ? text("Retry the same request without using another credit.", "重试原请求不会额外扣减额度。")
            : resetDialog === "window" ? text("Use one credit to reset the current usage window?", "使用一次额度重置当前用量窗口？")
            : text("Use one credit to reset this month's full usage?", "使用一次额度重置本月全部用量？")}</p>
          {batchesLoading && <p role="status">{text("Loading credit batches…", "正在加载额度批次…")}</p>}
          {batchError && <p className="rw-error" role="alert">{batchError}</p>}
          {batches && !resetRetry(resetDialog) && <ul className="rw-account-batches">
            {batches[resetDialog].length === 0 && <li>{text("No credits available.", "暂无可用额度。")}</li>}
            {batches[resetDialog].map(batch => <li key={batch.grantId}>
              {batch.sourceType === "campaign" ? text("Campaign", "活动") : batch.sourceType === "admin_compensation" ? text("Admin credit", "管理员发放")
                : batch.sourceType === "incident_compensation" ? text("Incident credit", "事故补偿") : batch.sourceType}
              {` · ${batch.remaining} ${text("remaining", "剩余")}`}{formatDate(batch.expiresAt) && ` · ${text("Expires", "过期时间")} ${formatDate(batch.expiresAt)}`}
            </li>)}
          </ul>}
        </Modal.Body>
        <Modal.Footer>
          <Button autoFocus size="sm" variant="ghost" onPress={closeResetDialog}>{text("Cancel", "取消")}</Button>
          <Button size="sm" isDisabled={!permitted("account.apply_reset") || (!resetRetry(resetDialog) && (batchesLoading || batches?.[resetDialog].length === 0))}
            onPress={() => void applyReset(resetDialog)}>{resetRetry(resetDialog) ? text("Retry request", "重试请求") : text("Use one credit", "使用一次额度")}</Button>
        </Modal.Footer>
      </Modal.Dialog></Modal.Container></Modal.Backdrop>
    </Modal>}
  </article>
}
