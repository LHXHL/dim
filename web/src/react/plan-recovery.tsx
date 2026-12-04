import { buttonVariants } from "@heroui/react"
import { useEffect, useState } from "react"
import { failureDetails } from "../failures"
import type { TimelineRow } from "../projection"
import { readManagementPage, readUsage, type AccountUsage } from "../rpc/management"
import type { ProviderPresentation } from "../rpc/protocol"
import { appLocale, translate } from "./i18n"
import { connection, useStoreValue } from "./stores"

const copy = {
  quota_exhausted: ["Plan credits used up", "额度已用完", "Buy a top-up or upgrade your plan to continue.", "购买加油包或升级套餐后重试。"],
  subscription_expired: ["Plan expired", "套餐已到期", "Renew your plan to continue.", "续订套餐后重试。"],
  no_subscription: ["No active subscription", "尚未订阅套餐", "Choose a plan to continue.", "选购套餐后重试。"],
  insufficient_balance: ["Not enough credits", "额度不足", "Top up or renew your plan and try again.", "补充额度或续订后重试。"],
  insufficient_subscription_credit: ["Not enough plan credits", "套餐额度不足", "Renew or upgrade your plan and try again.", "续订或升级套餐后重试。"],
  feature_not_entitled: ["Feature not included", "套餐不包含此功能", "Upgrade to a plan that includes this feature.", "升级到支持此功能的套餐后重试。"],
  feature_exhausted: ["Feature quota used up", "功能额度已用完", "Wait for the next reset or buy more quota.", "等待下次重置或购买增量包后重试。"],
  feature_quota_exhausted: ["Feature quota used up", "功能额度已用完", "Wait for the next reset or buy more quota.", "等待下次重置或购买增量包后重试。"],
} as const

const readLanguage = () => appLocale.value

export function usePlanRecoveryUsage(rows: readonly TimelineRow[], enabled: boolean) {
  const [usage, setUsage] = useState<AccountUsage>()
  let latest: string | undefined
  for (let index = enabled ? rows.length - 1 : -1; index >= 0; index--) {
    const row = rows[index]
    if (row?.kind === "error" && row.presentation?.action === "view_plan") {
      latest = row.key
      break
    }
  }
  useEffect(() => {
    setUsage(undefined)
    if (!latest || !connection.supports("provider.management.list") || !connection.supports("account.usage")) return
    let current = true
    const client = connection.client
    void (async () => {
      const view = await client.call("provider.management.list", { accountsOnly: true, limit: 128 }, readManagementPage)
      const owner = view.providers.find(row => row.account?.namespace === "account" && row.account.state.authenticated)
      if (!current || !owner) return
      const reply = await client.call("account.usage", { providerId: owner.providerId }, readUsage)
      if (current) setUsage(reply)
    })().catch(() => {})
    return () => { current = false }
  }, [latest])
  return enabled ? usage : undefined
}

export function PlanFailure({ row, presentation, usage, readOnly }: {
  row: Extract<TimelineRow, { kind: "error" }>; presentation: ProviderPresentation; usage?: AccountUsage; readOnly: boolean
}) {
  const locale = useStoreValue(readLanguage)
  const text = (en: string, zh: string) => locale === "zh-CN" ? zh : en
  const reason = presentation.reason
  const wording = Object.hasOwn(copy, reason) ? copy[reason as keyof typeof copy] : undefined
  const detail = wording ? text(wording[2], wording[3]) : row.text
  const summary = wording ? text(wording[0], wording[1]) : undefined
  const actionable = !readOnly && presentation.action === "view_plan"
  const exhausted = actionable && reason === "quota_exhausted"
  const expired = actionable && reason === "subscription_expired"
  const unsubscribed = actionable && reason === "no_subscription"
  const card = exhausted || expired || unsubscribed
  const { subscriptionUrl, pricingUrl, credits, plan } = usage ?? {}
  const total = credits?.totalUnits
  const used = credits?.usedUnits ?? (total !== undefined && credits?.remainingUnits !== undefined ? Math.max(0, total - credits.remainingUnits) : undefined)
  const meter = exhausted && !credits?.unlimited && used !== undefined && total !== undefined && total > 0
    ? { amount: `${used.toLocaleString(locale)} / ${total.toLocaleString(locale)}`, percent: Math.min(100, Math.floor(100 * used / total)) } : undefined
  const reset = credits?.resetsAt === undefined ? undefined : new Date(credits.resetsAt)
  const details = [detail, presentation.serverMessage !== undefined && presentation.serverMessage !== detail ? presentation.serverMessage : undefined,
    presentation.requestId && text(`Request ID: ${presentation.requestId}`, `请求 ID：${presentation.requestId}`), ...(row.details ? failureDetails(row.details) : [])].filter(Boolean)
  const entries = [
    ...(exhausted ? [{ label: text("Top-up pack", "加油包"), action: text("Buy", "购买"), href: subscriptionUrl }]
      : expired ? [{ label: text("Renew current plan", "续费当前套餐"), action: text("Renew", "续费"), href: subscriptionUrl }] : []),
    { label: exhausted ? text("Upgrade plan", "升级套餐") : expired ? text("Choose another plan", "选择其他套餐") : text("Subscribe to a plan", "订阅套餐"),
      action: text("View plans", "查看套餐"), href: pricingUrl },
  ]
  return <div className="rw-plan-failure">
    <div className="rw-plan-terminal" role="status">
      <details><summary>{text("Run failed", "运行失败")}{summary && ` · ${summary}`}</summary>
        <ul aria-label={translate("failure.seeDetails")}>{details.map((line, index) => <li key={index}>{line}</li>)}</ul>
      </details>
      {actionable && !card && pricingUrl && <a className={buttonVariants({ size: "sm", variant: "secondary" })} href={pricingUrl}
        target="_blank" rel="noopener noreferrer">{text("Renew or upgrade", "续订 / 升级")}</a>}
    </div>
    {card && <section className="rw-plan-recovery" aria-label={summary}>
      <div className="rw-plan-recovery-head">
        <h3>{summary}</h3>
        {(plan?.name || meter) && <div className="rw-plan-recovery-meta">
          <span>{plan?.name}</span>
          {meter && <span>{meter.amount}</span>}
        </div>}
        {meter && <progress max={100} value={meter.percent} aria-label={summary} />}
        {exhausted && reset && Number.isFinite(reset.getTime()) && <small>{text("Resets", "重置于")} · {reset.toLocaleString(locale, { dateStyle: "medium", timeStyle: "short" })}</small>}
      </div>
      {entries.map(({ label, action, href }, index) => <div className="rw-plan-recovery-entry" key={label}>
        <span>{label}</span>
        {href ? <a className={buttonVariants({ size: "sm", variant: index === 0 ? "primary" : "secondary" })} href={href} target="_blank" rel="noopener noreferrer">{action}</a>
          : <span className={buttonVariants({ size: "sm", variant: index === 0 ? "primary" : "secondary" })} aria-disabled="true">{action}</span>}
      </div>)}
    </section>}
  </div>
}
