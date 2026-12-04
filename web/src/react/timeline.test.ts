import { act, createElement, createRef } from "react"
import { createRoot } from "react-dom/client"
import { expect, test, vi } from "vitest"
import { Projection } from "../projection"
import type { SessionEvent } from "../rpc/protocol"
import { connection } from "./stores"
import { Timeline, type TimelineHandle } from "./timeline"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

test("only the final assistant reply of an ended turn has message actions", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(600)
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800)
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const projection = new Projection()
  let sequence = 0
  const apply = (content: SessionEvent["content"], createAt = 10000 + sequence) => {
    sequence++
    projection.apply({ id: `e${sequence}`, sequence, createAt, content })
  }
  const handle = createRef<TimelineHandle>()
  const render = (rows = projection.rows) => act(async () => root.render(createElement(Timeline, {
    ref: handle, sessionId: "test", rows: [...rows], queued: [], active: true, connected: true,
    earlier: false, loadingEarlier: false, historyError: "", loadEarlier: async () => {}, children: null,
  })))
  const replies = () => [...host.querySelectorAll('article[aria-label="Assistant"]')]
  const controls = '[aria-label="Message actions"]'
  const work = () => [...host.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
    .find(button => button.textContent === "Worked for 1m 42s")
  try {
    apply({ kind: "turn-start", turnId: "one" }, 10000)
    apply({ kind: "text", requestId: "r1", delta: "Checking the results." })
    apply({ kind: "thinking", requestId: "r1", delta: "Need to confirm." })
    apply({ kind: "tool-use", requestId: "r1", callId: "read", name: "read", input: { path: "generated/test.png" } })
    apply({ kind: "tool-completed", requestId: "r1", callId: "read", result: {
      text: "Read existing image", isError: false, images: [{ type: "image", source: { type: "file", fileId: "old-image", mediaType: "image/png" } }],
    } })
    apply({ kind: "tool-use", requestId: "r1", callId: "create", name: "create_image", input: {} })
    apply({ kind: "tool-completed", requestId: "r1", callId: "create", result: {
      text: "Created", isError: false, images: [{ type: "image", source: { type: "file", fileId: "new-image", mediaType: "image/png" } }],
    } })
    apply({ kind: "model-end", requestId: "r1" })
    await render()
    expect(replies()[0]?.textContent).toContain("Checking the results.")
    expect(host.querySelector(controls)).toBeNull()

    apply({ kind: "text", requestId: "r2", delta: "All checks passed. [Generated image](generated/pineapple/test.png). The old image remains at `./generated/test.png`." })
    apply({ kind: "model-end", requestId: "r2" })
    await render()
    expect(replies()).toHaveLength(2)
    expect(host.querySelector(controls)).toBeNull()
    expect(host.querySelector('[role="group"][aria-label^="Preview images"]')).toBeNull()

    const end: SessionEvent = { id: "end", sequence: sequence + 1, createAt: 112779, content: { kind: "turn-end", turnId: "one", outcome: "completed" } }
    const later = new Projection()
    later.apply(end)
    await render(later.rows)
    expect(work()).toBeUndefined()
    later.prepend(projection, "earlier")
    await render(later.rows)
    expect(work()?.getAttribute("aria-expanded")).toBe("false")
    expect(replies()).toHaveLength(1)
    expect(replies()[0]?.textContent).toContain("All checks passed.")
    await vi.waitFor(() => {
      const gallery = replies()[0]?.querySelector('[role="group"][aria-label="Preview images (1)"]')
      expect([...gallery?.querySelectorAll("img") ?? []].map(img => img.getAttribute("src"))).toEqual([
        "/api/sessions/test/workspace-image?path=generated%2Fpineapple%2Ftest.png",
      ])
    })
    expect(replies()[0]?.querySelector(`${controls} time`)).not.toBeNull()
    expect(replies()[0]?.querySelector(`${controls} button[aria-label="Copy message"]`)).not.toBeNull()
    await act(async () => work()!.click())
    expect(work()?.getAttribute("aria-expanded")).toBe("true")
    expect(replies()[0]?.textContent).toContain("Checking the results.")
    expect(replies()[0]?.querySelector(controls)).toBeNull()
    await act(async () => work()!.click())
    await act(async () => { expect(handle.current!.revealCitation({ id: "e2", excerpt: "Checking the results." })).toBe(true) })
    expect(work()?.getAttribute("aria-expanded")).toBe("true")
    expect(host.querySelector("[data-citation-source]")?.textContent).toContain("Checking the results.")
  } finally {
    await act(async () => root.unmount())
    host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})

test("live and replayed Dim billing failures use issuer recovery links only in writable chat", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(900)
  vi.spyOn(Element.prototype, "clientWidth", "get").mockReturnValue(800)
  vi.spyOn(connection, "supports").mockImplementation(method => ["provider.management.list", "account.usage"].includes(method))
  const subscriptionUrl = "https://issuer.example/console/subscription"
  const pricingUrl = "https://issuer.example/console/pricing"
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    if (method === "provider.management.list") return read({ drivers: [], errors: [], next: null, providers: [{
      providerId: "dim-fixture", displayName: "Dim", source: "builtin", credentialAuthority: "account", version: null, enabled: null, actions: [], connection: null,
      account: { namespace: "account", loginMethods: [], state: { authenticated: true, recoveryRequired: false } },
    }] })
    expect(method).toBe("account.usage")
    expect(params).toEqual({ providerId: "dim-fixture" })
    return read({ subscriptionUrl, pricingUrl, credits: { totalUnits: 100, remainingUnits: 17 }, windows: [], features: [] })
  })
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  const projection = new Projection()
  const failure = (reason: string, sequence: number): SessionEvent => ({
    id: `event-${sequence}`, sequence, createAt: sequence,
    content: { kind: "model-end", requestId: `r${sequence}`, error: "Provider error",
      presentation: { source: "dim_oauth_relay", reason, action: "view_plan", requestId: "server-123" } },
  })
  const exhausted = failure("quota_exhausted", 1)
  const terminal: SessionEvent = { id: "turn", sequence: 2, createAt: 2, content: { kind: "turn-end", outcome: "failed", error: "Provider error" } }
  const render = (rows = projection.rows, readOnly = false) => act(async () => root.render(createElement(Timeline, {
    sessionId: "test", rows: [...rows], queued: [], active: true, connected: true, readOnly,
    earlier: false, loadingEarlier: false, historyError: "", loadEarlier: async () => {}, children: null,
  })))
  const links = () => [...host.querySelectorAll<HTMLAnchorElement>(".rw-plan-failure a")].map(link => [link.textContent, link.href])
  try {
    projection.apply(exhausted)
    await render()
    expect(links()).toEqual([["Buy", subscriptionUrl], ["View plans", pricingUrl]])
    expect(host.querySelector("progress")?.value).toBe(83)

    const replay = new Projection()
    replay.apply(exhausted)
    replay.apply(terminal)
    await render(replay.rows)
    expect(links()).toEqual([["Buy", subscriptionUrl], ["View plans", pricingUrl]])
    expect(host.textContent).not.toContain("Provider error")
    await render(replay.rows, true)
    expect(links()).toEqual([])
    expect(host.querySelector("details")?.textContent).toContain("server-123")
    expect(host.querySelector("progress")).toBeNull()
    expect(call.mock.calls.filter(([method]) => method === "account.usage")).toHaveLength(1)

    for (const [index, [reason, expected]] of [
      ["subscription_expired", [["Renew", subscriptionUrl], ["View plans", pricingUrl]]],
      ["no_subscription", [["View plans", pricingUrl]]],
      ["insufficient_balance", [["Renew or upgrade", pricingUrl]]],
    ].entries()) {
      const next = new Projection()
      next.apply(failure(String(reason), index + 3))
      await render(next.rows)
      expect(links()).toEqual(expected)
      expect(host.querySelector("progress")).toBeNull()
    }
  } finally {
    await act(async () => root.unmount())
    host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})
