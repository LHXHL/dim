import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { createApp, defineComponent, h, nextTick, reactive, type App } from "vue"
import { createMemoryHistory, createRouter } from "vue-router"
import { createPinia, setActivePinia } from "pinia"
import { i18n } from "../../i18n"
import { useChatStore } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useUiStore } from "../../stores/ui"
import LinesPanel from "../lines/LinesPanel.vue"
import ChatPage from "./ChatPage.vue"

const mocks = vi.hoisted(() => {
  const branchIds: string[] = []
  const plain = (name: string) => async () => {
    const { defineComponent, h } = await import("vue")
    return { default: defineComponent({ name, setup: () => () => h("div") }) }
  }
  return { branchIds, plain }
})

vi.mock("../../chat-ui/timeline", async () => {
  const { defineComponent, h } = await import("vue")
  return {
    WebChatTimeline: defineComponent({
      name: "WebChatTimeline",
      props: { branchId: { type: String, required: true } },
      emits: ["reportError"],
      setup(props, { emit }) {
        mocks.branchIds.push(props.branchId!)
        return () => h("button", {
          "data-timeline-branch": props.branchId,
          onClick: () => emit("reportError", { failure: { operation: "model_generation", sequence: 1, at: 1_700_000_000_000 }, description: "Synthetic model failure" }),
        }, "Create an error report")
      },
    }),
  }
})
vi.mock("./ComposerPanel.vue", mocks.plain("ComposerPanel"))
vi.mock("./ApprovalPrompt.vue", mocks.plain("ApprovalPrompt"))
vi.mock("./QueuedInputs.vue", mocks.plain("QueuedInputs"))
vi.mock("./QuestionPrompt.vue", mocks.plain("QuestionPrompt"))
vi.mock("../extensions/ExtensionMenu.vue", mocks.plain("ExtensionMenu"))
vi.mock("../../components/BrandMark.vue", mocks.plain("BrandMark"))
vi.mock("../../components/ConfirmDialog.vue", mocks.plain("ConfirmDialog"))

const mounted: App[] = []

function simple(name: string) {
  return defineComponent({ name, setup: () => () => h("div") })
}

beforeEach(() => {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  }))
})

afterEach(() => {
  while (mounted.length > 0) mounted.pop()!.unmount()
  document.body.replaceChildren()
  mocks.branchIds.length = 0
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

async function mountPage(defaultBranchId: string, status: "ready" | "failed" = "ready", error = "", surface: "chat" | "lines" = "chat"): Promise<HTMLElement> {
  const container = document.createElement("div")
  document.body.append(container)
  const pinia = createPinia()
  setActivePinia(pinia)
  const chat = useChatStore()
  vi.spyOn(chat, "open").mockImplementation(() => {})
  const view = reactive<(typeof chat.views)[string]>({
    sessionId: "s-1",
    defaultBranchId,
    status,
    error,
    rows: [],
    running: false,
    stopping: false,
    toolMode: undefined,
    retry: undefined,
    sessionRunning: false,
    approvals: [],
    questions: [],
    methods: [],
    permission: undefined,
    permissionVersion: undefined,
    goal: undefined,
    queued: [],
    model: undefined,
    lines: [],
    branches: {},
    lastTurnEnd: undefined,
    earlier: false,
    loadingEarlier: false,
    historyError: undefined,
  })
  chat.views["s-1"] = view
  if (surface === "lines") {
    vi.spyOn(chat, "ensureLine").mockImplementation(() => {})
    view.branches[defaultBranchId] = {
      rows: [], queued: [], running: false, stopping: false, status: "ready", error: "",
      lastTurnEnd: undefined, earlier: false, loadingEarlier: false, historyError: undefined,
    }
    useUiStore().openLine("s-1", defaultBranchId)
  }
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: "/chat/new", name: "chat-new", component: { render: () => null } },
      { path: "/chat/:sessionId", name: "chat-session", component: { render: () => null } },
    ],
  })
  await router.push("/chat/s-1")
  const app = createApp({ render: () => h(surface === "chat" ? ChatPage : LinesPanel, { sessionId: "s-1" }) })
  app.use(pinia).use(i18n).use(router)
  app.component("UButton", defineComponent({
    name: "UButton",
    setup: (_, { attrs, slots }) => () => h("button", attrs, slots.default?.()),
  }))
  app.component("UBadge", simple("UBadge"))
  app.component("UIcon", simple("UIcon"))
  app.component("UTooltip", defineComponent({ inheritAttrs: false, setup: (_, { slots }) => () => slots.default?.() }))
  app.component("UModal", defineComponent({
    props: { open: Boolean },
    setup: (props, { slots }) => () => props.open ? h("div", [slots.body?.(), slots.footer?.()]) : null,
  }))
  app.component("UCollapsible", defineComponent({
    name: "UCollapsible",
    setup: (_, { slots }) => () => h("div", slots.default?.()),
  }))
  app.mount(container)
  mounted.push(app)
  await nextTick()
  return container
}

describe("ChatPage", () => {
  it("tells the timeline which line the centre is", async () => {
    await mountPage("worker")
    expect(mocks.branchIds).toContain("worker")
    expect(mocks.branchIds).not.toContain("main")
  })

  it.each(["chat", "lines"] as const)("keeps a received ZIP through reconnect in the %s transcript until leaving its line", async surface => {
    const root = await mountPage("worker", "ready", "", surface)
    const connection = useConnectionStore()
    const view = useChatStore().views["s-1"]!
    connection.phase = "connected"
    const files = { "report.md": "Synthetic report", "diagnostics.json": "{}" }
    vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
      if (method === "session.report.prepare") return read({ reportId: "draft", plan: { planId: "plan", generation: { kind: "local" }, files } })
      if (method === "session.report.generate") return read({ body: "Synthetic report", files, archive: { filename: "report.zip", base64: "UEsDBA==" } })
      throw new Error(`Unexpected ${method}`)
    })
    const revokeObjectURL = vi.fn()
    vi.stubGlobal("URL", class extends URL { static createObjectURL = () => "blob:report"; static revokeObjectURL = revokeObjectURL })
    const download = () => root.querySelector("a[download='report.zip']")
    const button = (text: string) => [...root.querySelectorAll("button")].find(item => item.textContent?.trim() === text)
    button("Create an error report")!.click()
    await vi.waitFor(() => expect(button("Generate locally")?.disabled).toBe(false))
    button("Generate locally")!.click()
    await vi.waitFor(() => expect(download()?.getAttribute("href")).toBe("blob:report"))

    connection.phase = "reconnecting"
    await nextTick()
    expect(download()).not.toBeNull()
    connection.phase = "connected"
    view.status = "loading"
    await nextTick()
    expect(root.querySelector("[data-timeline-branch]")).toBeNull()
    expect(download()?.getAttribute("href")).toBe("blob:report")
    view.status = "ready"
    await nextTick()
    expect(root.querySelector("[data-timeline-branch='worker']")).not.toBeNull()
    expect(download()?.getAttribute("href")).toBe("blob:report")

    if (surface === "chat") view.defaultBranchId = "other"
    else useUiStore().openLine("s-1", "other")
    await nextTick()
    expect(download()).toBeNull()
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:report")
  })

  it("retries the accepted line's reads from the failed page", async () => {
    const container = await mountPage("worker", "failed", "the line could not be read")
    const chat = useChatStore()
    const retry = vi.spyOn(chat, "retryCentre").mockImplementation(() => {})
    expect(container.textContent).toContain("the line could not be read")
    const button = container.querySelector("button")
    expect(button?.textContent?.trim()).toBe("Retry")
    button!.click()
    await nextTick()
    expect(retry).toHaveBeenCalledWith("s-1")
  })
})
