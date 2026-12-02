import { expect, test, vi } from "vitest"
import { exchangeBootstrapToken } from "./client"

test("a failed sign-in link can be retried without a late reply removing its replacement", async () => {
  const route = "/chat/example?branch=review"
  const state = { retained: true }
  history.replaceState(state, "", `${route}#bootstrap=expired`)
  let finishOld!: (response: Response) => void
  const fetch = vi.fn()
    .mockResolvedValueOnce(new Response(null, { status: 401 }))
    .mockImplementationOnce(() => new Promise(resolve => { finishOld = resolve }))
    .mockResolvedValueOnce(new Response(null, { status: 429 }))
    .mockRejectedValueOnce(new TypeError("Failed to fetch"))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
  vi.stubGlobal("fetch", fetch)
  const failure = vi.fn()
  const recovered = vi.fn()
  function openLink(token: string) {
    history.replaceState(state, "", `${route}#bootstrap=${token}`)
    window.dispatchEvent(new HashChangeEvent("hashchange"))
  }
  try {
    await exchangeBootstrapToken(failure, recovered)
    expect(failure).toHaveBeenLastCalledWith("invalid")
    expect(location.hash).toBe("#bootstrap=expired")

    openLink("slow")
    openLink("throttled")
    finishOld(new Response(null, { status: 204 }))
    await vi.waitFor(() => expect(failure).toHaveBeenLastCalledWith("throttled"))
    expect(location.hash).toBe("#bootstrap=throttled")

    openLink("offline")
    await vi.waitFor(() => expect(failure).toHaveBeenLastCalledWith("unavailable"))
    expect(location.hash).toBe("#bootstrap=offline")

    openLink("fresh")
    await vi.waitFor(() => expect(location.hash).toBe(""))
    expect(location.pathname + location.search).toBe(route)
    expect(history.state).toEqual(state)
    expect(failure.mock.calls).toEqual([["invalid"], ["throttled"], ["unavailable"]])
    expect(recovered).toHaveBeenCalledTimes(1)
  } finally {
    vi.unstubAllGlobals()
    history.replaceState(null, "", "/")
  }
})
