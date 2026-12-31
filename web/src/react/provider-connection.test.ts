import { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { afterAll, expect, it, onTestFinished, vi } from "vitest"
import { ProviderConnection } from "./provider-connection"

vi.hoisted(() => {
  vi.stubGlobal("matchMedia", () => Object.assign(new EventTarget(), { matches: false }))
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
})
afterAll(() => vi.unstubAllGlobals())

it("explains how the new provider ID is generated before saving", async () => {
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  onTestFinished(async () => {
    await act(() => root.unmount())
    host.remove()
  })
  await act(async () => {
    root.render(createElement(ProviderConnection, {
      drivers: [], online: true, text: en => en,
      onDirty() {}, onSaved() {}, onReload() {}, onCancel() {},
    }))
  })
  expect(host.textContent).toContain("canonical lowercase UUID")
})
