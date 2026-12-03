import { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { expect, test, vi } from "vitest"
import { Projection } from "../projection"
import type { SessionEvent } from "../rpc/protocol"
import { Timeline } from "./timeline"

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
  const apply = (content: SessionEvent["content"]) => {
    sequence++
    projection.apply({ id: `e${sequence}`, sequence, createAt: sequence, content })
  }
  const render = () => act(async () => root.render(createElement(Timeline, {
    sessionId: "test", rows: [...projection.rows], queued: [], active: false, connected: true,
    earlier: false, loadingEarlier: false, historyError: "", loadEarlier: async () => {}, children: null,
  })))
  const replies = () => [...host.querySelectorAll('article[aria-label="Assistant"]')]
  const controls = '[aria-label="Message actions"]'
  try {
    apply({ kind: "text", requestId: "r1", delta: "Checking the results." })
    apply({ kind: "tool-use", requestId: "r1", callId: "c1", name: "read", input: {} })
    apply({ kind: "model-end", requestId: "r1" })
    await render()
    expect(replies()[0]?.textContent).toContain("Checking the results.")
    expect(host.querySelector(controls)).toBeNull()

    apply({ kind: "text", requestId: "r2", delta: "All checks passed." })
    apply({ kind: "model-end", requestId: "r2" })
    await render()
    expect(replies()).toHaveLength(2)
    expect(host.querySelector(controls)).toBeNull()

    apply({ kind: "turn-end", outcome: "completed" })
    await render()
    expect(replies()[0]?.querySelector(controls)).toBeNull()
    expect(replies()[1]?.querySelector(`${controls} time`)).not.toBeNull()
    expect(replies()[1]?.querySelector(`${controls} button[aria-label="Copy message"]`)).not.toBeNull()
  } finally {
    await act(async () => root.unmount())
    host.remove()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})
