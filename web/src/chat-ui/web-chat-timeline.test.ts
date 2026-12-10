import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { computed, createApp, defineComponent, h, nextTick, reactive, ref, shallowReactive, type App, type Ref } from "vue"
import { createPinia, setActivePinia, type Pinia } from "pinia"
import { createMemoryHistory, createRouter, type Router } from "vue-router"
import type { ChatUiHost } from "@dimcode/chat-ui"
import type { WebChatActions } from "./web-host"
import ErrorReportHost, { type ErrorReportTarget } from "../features/chat/ErrorReportHost.vue"
import { i18n } from "../i18n"
import { Projection } from "../projection"
import type { ApprovalRequest, ModelRetryProgress, PendingQuestion, SessionEvent } from "../rpc/protocol"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { useSessionsStore } from "../stores/sessions"
import { readHistory, readNotification } from "../rpc/read"
import { RpcError } from "../rpc/client"
import { version as clientVersion } from "../../../npm/package.json"
import { createRowMapper } from "./rows"
import { createWebChatUiHost } from "./web-host"
import WebChatTimeline from "./WebChatTimeline.vue"

function event(sequence: number, content: SessionEvent["content"]): SessionEvent {
  return { id: `e${sequence}`, sequence, createAt: 1_700_000_000_000 + sequence * 1000, content } as SessionEvent
}

/** A completed turn with reasoning, a tool call and an answer; a child line; then a turn that fails. */
const recorded: SessionEvent[] = [
  event(1, { kind: "input", text: "read the entry point", content: [{ type: "text", text: "read the entry point" }], blocks: [] }),
  event(2, { kind: "thinking", requestId: "r1", delta: "open main first" }),
  event(3, { kind: "tool-use", requestId: "r1", callId: "call-1", name: "read", input: { path: "src/main.rs" } }),
  event(4, { kind: "tool-completed", requestId: "r1", callId: "call-1", result: { text: "fn main() {}", isError: false } }),
  event(5, { kind: "text", requestId: "r1", delta: "The entry point only defines main." }),
  event(6, { kind: "model-end", requestId: "r1" }),
  event(7, { kind: "turn-end", outcome: "completed" }),
  event(8, { kind: "branch-create", branchId: "b-7c0ffee1", at: 0, prompt: "parser race", source: { kind: "host", operationId: "op" } }),
  event(9, { kind: "input", text: "now run /skill:commit it", content: [{ type: "text", text: "now run /skill:commit it" }], blocks: [] }),
  event(10, { kind: "model-end", requestId: "r2", error: "boom", failure: { kind: "server_error", status: 503, cause: [], attempts: 1, waitedMs: 0 } }),
  event(11, { kind: "turn-end", outcome: "failed", error: "boom" }),
]

const UIcon = defineComponent({ name: "UIcon", props: { name: String }, setup: props => () => h("i", { "data-icon": props.name }) })
const UButton = defineComponent({ name: "UButton", props: { label: String }, setup: (props, { slots }) => () => h("button", { type: "button" }, slots.default?.() ?? props.label) })
/** Nuxt UI's modal, drawn in place while open. */
const UModal = defineComponent({
  name: "UModal",
  props: { open: Boolean },
  setup: (props, { slots }) => () => props.open ? h("div", { "data-testid": "modal" }, [slots.header?.(), slots.body?.(), slots.footer?.()]) : null,
})

/**
 * What a real App Server announces for the timeline's commands
 * (`crates/dim-app-server/src/transport.rs`): these in hello's features,
 * `session.question.respond` in the Session's method table, and the built-in
 * `approval.respond` in neither.
 */
const HELLO_FEATURES: string[] = ["session.submit", "session.stop", "session.fork", "session.branch_create"]
const SESSION_METHODS: string[] = ["session.input.pending", "session.question.pending", "session.turn.get", "session.question.respond"]

const mounted: App[] = []
// jsdom lays nothing out; the virtualizer needs a viewport size to render a window.
beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(800)
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(600)
})
afterEach(() => {
  while (mounted.length > 0) mounted.pop()!.unmount()
  document.body.replaceChildren()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

async function settle(): Promise<void> {
  for (let i = 0; i < 5; i++) {
    await nextTick()
    await new Promise(resolve => setTimeout(resolve, 0))
  }
}

function testRouter(): Router {
  const page = { render: () => null }
  return createRouter({ history: createMemoryHistory(), routes: [{ path: "/", component: page }, { path: "/chat/:sessionId", name: "chat-session", component: page }] })
}

/** A pinia whose connection serves `features` and whose chat store has a loaded view of `s-1`. */
/** A pinia whose connection serves `features` and whose chat store has a loaded view of `s-1` unless `view` is null. */
function stores(features: readonly string[] | undefined, view: Record<string, unknown> | null = {}): Pinia {
  const pinia = createPinia()
  setActivePinia(pinia)
  if (features !== undefined) useConnectionStore().hello = { instanceId: "i", serverVersion: "0", protocolVersion: 4, features: [...features] }
  const chat = useChatStore()
  if (view !== null) chat.views["s-1"] = { sessionId: "s-1", status: "ready", approvals: [], questions: [], methods: SESSION_METHODS, ...view } as unknown as (typeof chat.views)[string]
  return pinia
}

type Mounted = { root: HTMLElement; pinia: Pinia; router: Router }

function mountWith(rows: Projection["rows"], options: { features?: readonly string[]; view?: Record<string, unknown> | null; props?: Record<string, unknown> } = {}): Mounted {
  const container = document.createElement("div")
  document.body.append(container)
  const pinia = stores(options.features, options.view)
  const router = testRouter()
  const reportHost = ref<InstanceType<typeof ErrorReportHost>>()
  const app = createApp({
    render: () => {
      const sessionId = (options.props?.sessionId as string | undefined) ?? "s-1"
      const branchId = (options.props?.branchId as string | undefined) ?? "main"
      return [
        h(WebChatTimeline, { sessionId, branchId, rows, running: false, quotable: true, ...options.props, onReportError: (target: ErrorReportTarget) => reportHost.value?.open(target) }),
        h(ErrorReportHost, { ref: reportHost, sessionId, branchId }),
      ]
    },
  })
  app.use(pinia).use(router).use(i18n).component("UIcon", UIcon).component("UButton", UButton).component("UModal", UModal)
  app.mount(container)
  mounted.push(app)
  return { root: container, pinia, router }
}

function mount(rows: Projection["rows"], onOpenLine: (branchId: string) => void, extra: Record<string, unknown> = {}): HTMLElement {
  return mountWith(rows, { props: { onOpenLine, ...extra } }).root
}

function project(events: readonly SessionEvent[]): Projection {
  const projection = new Projection()
  for (const item of events) projection.apply(item)
  return projection
}

function userActions(root: HTMLElement, index: number): HTMLElement {
  return root.querySelectorAll<HTMLElement>(".web-user-message")[index]!
}

describe("WebChatTimeline", () => {
  it("renders recorded session events through the Projection and the shared timeline", async () => {
    const projection = new Projection()
    for (const item of recorded) projection.apply(item)
    expect(projection.rows.map(row => row.kind)).toEqual(["user", "thinking", "tool", "assistant", "line", "user", "error"])

    const rows = createRowMapper()(projection.rows, "s-1")
    expect(rows.map(row => row.kind)).toEqual(["turn", "message", "turn"])

    const openLine = vi.fn()
    const root = mount(projection.rows, openLine)
    await settle()

    const bubbles = [...root.querySelectorAll(".timeline-user-bubble")].map(bubble => bubble.textContent?.trim())
    expect(bubbles).toEqual(["read the entry point", "now run /skill:commit it"])
    expect([...root.querySelectorAll(".timeline-user-bubble .skill-chip")].map(chip => chip.textContent)).toEqual(["/skill:commit"])
    expect(root.querySelector("[data-testid='timeline-text-block']")?.textContent).toContain("The entry point only defines main.")

    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")!.click()
    await settle()
    root.querySelector<HTMLButtonElement>("[data-testid='timeline-block-group-toggle']")!.click()
    await settle()
    expect(root.querySelector("[data-testid='timeline-thinking-block']")?.textContent).toContain("open main first")
    const tool = root.querySelector("[data-testid='timeline-tool-block']")
    expect(tool?.textContent).toContain("Read")
    expect(tool?.textContent).toContain("main.rs")

    const failure = root.querySelector("[data-testid='timeline-terminal-line']")
    expect(failure?.textContent).toContain("The provider reported a server error")

    for (const id of ["timeline-user-copy", "timeline-assistant-copy"]) {
      const button = root.querySelector(`[data-testid='${id}']`)
      expect(button?.getAttribute("aria-label"), id).toBeTruthy()
    }

    const line = root.querySelector<HTMLButtonElement>(".timeline-line-marker")
    expect(line?.textContent).toContain("parser race")
    line!.click()
    expect(openLine).toHaveBeenCalledWith("b-7c0ffee1")
  })

  it("leads a titled command card and its hover text with the title", async () => {
    const events = [
      event(1, { kind: "input", text: "run the cli tests", content: [{ type: "text", text: "run the cli tests" }], blocks: [] }),
      event(2, { kind: "tool-use", requestId: "r1", callId: "call-1", name: "exec", input: { command: "cargo test -p dim-cli --lib", title: "Run CLI tests" } }),
      event(3, { kind: "tool-completed", requestId: "r1", callId: "call-1", result: { text: "ok", isError: false } }),
      event(4, { kind: "turn-end", outcome: "completed" }),
    ]
    const root = mount(project(events).rows, vi.fn())
    await settle()

    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")?.click()
    await settle()
    const tool = root.querySelector<HTMLElement>("[data-testid='timeline-tool-block']")!
    const summary = tool.querySelector<HTMLElement>("[data-testid='timeline-tool-summary']")!
    expect(summary.textContent?.trim()).toBe("Run CLI tests")
    expect(summary.getAttribute("title")).toBe("Run CLI tests")

    tool.querySelector<HTMLElement>("[role='button'], button")!.click()
    await settle()
    expect(tool.textContent).toContain("cargo test -p dim-cli --lib")
  })

  it("leads a titled program card with its title instead of the run label", async () => {
    const events = [
      event(1, { kind: "input", text: "read the manifest", content: [{ type: "text", text: "read the manifest" }], blocks: [] }),
      event(2, { kind: "tool-use", requestId: "r1", callId: "call-1", name: "codemode", input: { code: "return 1", title: "Read the manifest" } }),
      event(3, { kind: "tool-completed", requestId: "r1", callId: "call-1", result: { text: "ok", isError: false } }),
      event(4, { kind: "turn-end", outcome: "completed" }),
    ]
    const root = mount(project(events).rows, vi.fn())
    await settle()

    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")?.click()
    await settle()
    const summary = root.querySelector<HTMLElement>("[data-testid='timeline-tool-summary']")!
    expect(summary.textContent?.trim()).toBe("Read the manifest")
    expect(summary.getAttribute("title")).toBe("Read the manifest")
  })

  it("names a delegation after the Agent and then its task title", async () => {
    const events = [
      event(1, { kind: "input", text: "fix the login bug", content: [{ type: "text", text: "fix the login bug" }], blocks: [] }),
      event(2, {
        kind: "tool-use",
        requestId: "r1",
        callId: "call-1",
        name: "agent",
        input: {
          action: "request",
          title: "Fix the login bug",
          profile: { name: "Reviewer", description: "Reviews changes" },
          prompt: "Check the diff",
        },
      }),
      event(3, { kind: "tool-completed", requestId: "r1", callId: "call-1", result: { text: "looks good", isError: false } }),
      event(4, { kind: "turn-end", outcome: "completed" }),
    ]
    const root = mount(project(events).rows, vi.fn())
    await settle()

    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")?.click()
    await settle()
    const summary = root.querySelector<HTMLElement>("[data-testid='timeline-tool-summary']")!
    expect(summary.querySelector("[data-testid='timeline-tool-summary-label']")?.textContent).toBe("Reviewer")
    expect(summary.querySelector("[data-testid='timeline-tool-primary-parameter']")?.textContent).toBe("Fix the login bug")
    expect(summary.getAttribute("title")).toBe("Reviewer Fix the login bug")
  })

  it("renders a saved wakeup call, result and delivered reminder after retirement", async () => {
    const marker = '<dim-scheduler kind="wakeup">w1</dim-scheduler>'
    const page = readHistory({ through: 3, nextAfter: 3, done: true, events: [
      { id: "call", sequence: 1, create_at: 1, type: "step", name: "tool-use", data: {
        turn_id: "t1", request_id: "r1", call: { id: "w1", name: "wakeup", input: { at: "2020-01-01T12:00:00Z", prompt: "check the old build" } },
      } },
      { id: "result", sequence: 2, create_at: 2, type: "step", name: "tool-result", data: {
        turn_id: "t1", request_id: "r1", results: [{ call_id: "w1", result: { content: "saved reminder id" } }],
      } },
      { id: "reminder", sequence: 3, create_at: 3, type: "input", name: "message", data: {
        mode: "queue", blocks: [{ type: "raw", text: marker }], user: { content: [{ type: "text", text: "check the old build" }] },
      } },
    ] })
    expect(page.events[2]?.content).toMatchObject({ kind: "input", blocks: [{ text: marker }] })
    const { root } = mountWith(project(page.events).rows)
    await settle()
    expect(root.querySelector(".timeline-user-bubble")?.textContent?.trim()).toBe("check the old build")
    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")!.click()
    await settle()
    const tool = root.querySelector<HTMLElement>("[data-testid='timeline-tool-block']")!
    expect(tool.textContent).toContain("wakeup")
    tool.querySelector<HTMLElement>("[role='button'], button")!.click()
    await settle()
    expect(tool.textContent).toContain("saved reminder id")
  })

  it("copies the assistant answer through the Web clipboard fallback on an insecure origin", async () => {
    const projection = new Projection()
    for (const item of recorded.slice(0, 7)) projection.apply(item)
    const writeText = vi.fn(async () => undefined)
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } })
    vi.stubGlobal("isSecureContext", false)
    const copied: string[] = []
    const execCommand = vi.fn((command: string) => {
      copied.push(`${command}:${document.querySelector("textarea")?.value}`)
      return true
    })
    Object.defineProperty(document, "execCommand", { configurable: true, value: execCommand })

    const root = mount(projection.rows, vi.fn())
    await settle()
    root.querySelector<HTMLButtonElement>("[data-testid='timeline-assistant-copy']")!.click()
    await settle()

    expect(copied).toEqual(["copy:The entry point only defines main."])
    expect(writeText).not.toHaveBeenCalled()
  })

  it("keeps a provider failure and a different turn failure both visible, each with its details", async () => {
    const projection = new Projection()
    projection.apply(event(1, { kind: "input", text: "call the provider", content: [{ type: "text", text: "call the provider" }], blocks: [] }))
    projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "HTTP 503", failure: { kind: "server_error", status: 503, providerCode: "overloaded", cause: ["upstream unavailable"], attempts: 1, waitedMs: 0 } }))
    projection.apply(event(3, { kind: "turn-end", outcome: "failed", error: "Outer turn failure" }))
    expect(projection.rows.map(row => row.kind)).toEqual(["user", "error", "error"])

    const root = mount(projection.rows, () => {})
    await settle()
    const lines = [...root.querySelectorAll("[data-testid='timeline-terminal-line']")]
    expect(lines.map(line => line.querySelector("[data-testid='timeline-terminal-label']")?.textContent?.trim())).toEqual([
      expect.stringContaining("The provider reported a server error"),
      "Outer turn failure",
    ])

    const toggle = lines[0]!.querySelector<HTMLButtonElement>("[data-testid='timeline-terminal-toggle']")!
    toggle.click()
    await settle()
    expect(toggle.getAttribute("aria-expanded")).toBe("true")
    expect(lines[0]!.textContent).toContain("status: 503")
    expect(lines[0]!.textContent).toContain("provider code: overloaded")
  })

  it("shows a turn failure that repeats the provider failure once", async () => {
    const projection = new Projection()
    projection.apply(event(1, { kind: "input", text: "call the provider", content: [{ type: "text", text: "call the provider" }], blocks: [] }))
    projection.apply(event(2, { kind: "model-end", requestId: "r1", error: "HTTP 503", failure: { kind: "server_error", status: 503, cause: [], attempts: 1, waitedMs: 0 } }))
    projection.apply(event(3, { kind: "turn-end", outcome: "failed", error: "HTTP 503" }))

    const root = mount(projection.rows, () => {})
    await settle()
    const lines = root.querySelectorAll("[data-testid='timeline-terminal-line']")
    expect(lines).toHaveLength(1)
    expect(lines[0]!.textContent).toContain("The provider reported a server error")
  })

  it("announces a retry once per attempt while its visible countdown ticks", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "Date"], now: 1_700_000_000_000 })
    const projection = new Projection()
    projection.apply(recorded[0]!)
    const props = reactive<{ running: boolean; retry: ModelRetryProgress | undefined }>({
      running: true,
      retry: { attempt: 2, maxAttempts: 8, retryAtMs: Date.now() + 5_000, kind: "server_error", reason: "overloaded" },
    })
    const { root } = mountWith(projection.rows, { props })
    await settle()
    const live = (): string[] => [...root.querySelectorAll("[aria-live]")]
      .filter(region => region.closest("[aria-hidden='true']") === null)
      .map(region => region.textContent?.trim() ?? "")
    const countdown = (): string | undefined => root.querySelector("[data-testid='web-chat-retry']")?.textContent ?? undefined

    const before = live()
    const shown = countdown()
    expect(before).toContain("Retrying, attempt 2 of 8: The provider reported a server error")
    expect(shown).toContain("in 5 s")
    vi.advanceTimersByTime(2_000)
    await settle()
    expect(countdown()).toContain("in 3 s")
    expect(live()).toEqual(before)
    expect(root.querySelector("[data-testid='web-chat-retry']")?.closest("[aria-hidden='true']")).not.toBeNull()

    props.retry = { ...props.retry!, retryAtMs: Date.now() + 4_000 }
    await settle()
    expect(countdown()).toContain("in 4 s")
    expect(live()).toEqual(before)

    props.retry = { ...props.retry!, attempt: 3, retryAtMs: Date.now() + 5_000 }
    await settle()
    expect(live()).toContain("Retrying, attempt 3 of 8: The provider reported a server error")
    vi.advanceTimersByTime(1_000)
    await settle()
    expect(countdown()).toContain("in 4 s")

    props.retry = undefined
    await settle()
    expect(root.querySelector("[data-testid='web-chat-retry']")).toBeNull()
    expect(live()).not.toContain("Retrying, attempt 3 of 8: The provider reported a server error")
  })

  it("rebuilds only the turn whose rows changed", () => {
    const projection = new Projection()
    for (const item of recorded.slice(0, 7)) projection.apply(item)
    projection.apply(event(9, { kind: "input", text: "again", content: [{ type: "text", text: "again" }], blocks: [] }))
    projection.apply(event(10, { kind: "text", requestId: "r2", delta: "part" }))
    const map = createRowMapper()
    const before = map(projection.rows.slice(), "s-1")
    projection.apply(event(11, { kind: "text", requestId: "r2", delta: "ial" }))
    const after = map(projection.rows.slice(), "s-1")
    expect(after[0]).toBe(before[0])
    expect(after[1]).not.toBe(before[1])
    expect(after[1]?.kind === "turn" && after[1].turn.blocks[0]?.content).toBe("partial")
  })
})

describe("WebChatTimeline history and following", () => {
  const ROW_PX = 600
  const VIEWPORT_PX = 600
  /** The surface's top padding and the earlier divider, above the first row. */
  const HEAD_PX = 64
  let observers: { callback: IntersectionObserverCallback; targets: Element[] }[]
  const scrolled = new Set<Element>()
  const resized: (() => void)[] = []
  let frame: ReturnType<typeof setTimeout> | undefined
  /** Instant `scrollTop` assignments, collected while set; a smooth scroll's own steps are not among them. */
  let instant: number[] | undefined
  let animating = false
  /** Rows measured at other than 600 px. */
  const grown = new Map<Element, number>()
  const resizeObservers: { observe: (target: Element) => void; targets: Element[] }[] = []
  /** Delivers a resize observation of `target` in the next frame, as a changed size would. */
  function remeasure(target: Element): void {
    for (const observer of resizeObservers) if (observer.targets.includes(target)) observer.observe(target)
  }
  function nextFrame(): void {
    frame ??= setTimeout(async () => {
      frame = undefined
      for (const element of scrolled) {
        scrolled.delete(element)
        element.dispatchEvent(new Event("scroll"))
      }
      await nextTick()
      for (const observe of resized.splice(0)) observe()
    }, 0)
  }

  /**
   * Lays the scroll content out as the browser would: the head, then every row
   * at 600 px (the virtualizer estimates 120), the spacers at their styled
   * height and a clamped scrollTop. A frame delivers
   * scroll events first and resize observations after the updates they cause.
   */
  function layOut(): void {
    const scrollTops = new WeakMap<Element, number>()
    const isViewport = (element: Element): boolean => element.classList.contains("chat-scroll-viewport")
    const height = (element: Element): number => element instanceof HTMLElement && element.dataset.timelineRowSpacer !== undefined
      ? Number.parseFloat(element.style.height)
      : element.hasAttribute("data-timeline-row-index") ? grown.get(element) ?? ROW_PX : 0
    const contentHeight = (viewport: Element): number => {
      const content = viewport.querySelector("[data-testid='timeline-plain-scroller']")
      return content === null ? 0 : [...content.children].reduce((sum, child) => sum + height(child), HEAD_PX)
    }
    vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: Element) { return isViewport(this) ? contentHeight(this) : 0 })
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) { return grown.get(this) ?? 600 })
    vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) { return isViewport(this) ? VIEWPORT_PX : 0 })
    vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: Element) { return scrollTops.get(this) ?? 0 })
    vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: Element, value: number) {
      const max = Math.max(0, this.scrollHeight - this.clientHeight)
      scrollTops.set(this, Math.min(max, Math.max(0, value)))
      if (!animating) instant?.push(value)
      scrolled.add(this)
      nextFrame()
    })
    Element.prototype.scrollTo = vi.fn(function (this: Element, options?: ScrollToOptions | number) {
      if (typeof options === "object" && options.top !== undefined) this.scrollTop = options.top
    }) as Element["scrollTo"]
    Element.prototype.scrollBy = function (this: Element, options?: ScrollToOptions | number) {
      if (typeof options === "object" && options.top !== undefined) this.scrollTop += options.top
    } as Element["scrollBy"]
    vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
      const viewport = this.closest(".chat-scroll-viewport")
      let top = 0
      let size = 0
      if (this === viewport) size = VIEWPORT_PX
      else if (viewport !== null && this.matches("[data-testid='timeline-plain-scroller']")) {
        top = HEAD_PX - viewport.scrollTop
        size = contentHeight(viewport) - HEAD_PX
      } else if (viewport !== null && this.parentElement?.matches("[data-testid='timeline-plain-scroller']")) {
        top = HEAD_PX
        for (let sibling = this.previousElementSibling; sibling !== null; sibling = sibling.previousElementSibling) top += height(sibling)
        top -= viewport.scrollTop
        size = height(this)
      }
      return { top, bottom: top + size, height: size, left: 0, right: 800, width: 800, x: 0, y: top, toJSON: () => ({}) } as DOMRect
    })
  }

  beforeEach(() => {
    observers = []
    clearTimeout(frame)
    instant = undefined
    grown.clear()
    resizeObservers.length = 0
    frame = undefined
    scrolled.clear()
    resized.length = 0
    vi.stubGlobal("IntersectionObserver", class {
      readonly entry: { callback: IntersectionObserverCallback; targets: Element[] }
      constructor(callback: IntersectionObserverCallback) {
        this.entry = { callback, targets: [] }
        observers.push(this.entry)
      }
      observe(target: Element): void {
        if (!(target instanceof Element)) throw new TypeError("IntersectionObserver.observe: target is not an Element")
        this.entry.targets.push(target)
      }
      disconnect(): void { this.entry.targets = [] }
    })
    vi.stubGlobal("ResizeObserver", class {
      readonly entry: { observe: (target: Element) => void; targets: Element[] }
      constructor(private readonly callback: ResizeObserverCallback) {
        this.entry = {
          targets: [],
          observe: (target) => {
            resized.push(() => this.callback([{ target } as ResizeObserverEntry], this as unknown as ResizeObserver))
            nextFrame()
          },
        }
        resizeObservers.push(this.entry)
      }
      observe(target: Element): void {
        this.entry.targets.push(target)
        this.entry.observe(target)
      }
      unobserve(): void {}
      disconnect(): void {}
    })
    layOut()
  })
  afterEach(() => {
    delete (Element.prototype as Partial<Element>).scrollTo
    delete (Element.prototype as Partial<Element>).scrollBy
  })

  /**
   * Runs frames until scrolling and measuring stop scheduling more, past the
   * virtualizer's 150 ms scrolling reset, which measures again.
   */
  async function idle(): Promise<void> {
    for (let round = 0; round < 50; round++) {
      await settle()
      if (frame !== undefined) continue
      await new Promise(resolve => setTimeout(resolve, 200))
      await settle()
      if (frame === undefined) return
    }
    throw new Error("the timeline kept scrolling")
  }

  /** `idle`, then repeated until `read` has not changed across a whole quiet window. */
  async function stable(read: () => number): Promise<number> {
    await idle()
    let value = read()
    for (let round = 0; round < 50; round++) {
      await idle()
      const next = read()
      if (Object.is(next, value)) return next
      value = next
    }
    throw new Error("the timeline kept moving")
  }

  function intersect(target: Element): void {
    for (const observer of observers) {
      if (observer.targets.includes(target)) observer.callback([{ isIntersecting: true, target } as IntersectionObserverEntry], observer as unknown as IntersectionObserver)
    }
  }

  /** `count` completed turns whose sequences start after `from`. */
  function turns(count: number, from: number): SessionEvent[] {
    return Array.from({ length: count }, (_, index) => {
      const sequence = from + index * 4
      const request = `r${sequence}`
      return [
        event(sequence, { kind: "input", text: `question ${sequence}`, content: [{ type: "text", text: `question ${sequence}` }], blocks: [] }),
        event(sequence + 1, { kind: "text", requestId: request, delta: `answer ${sequence}` }),
        event(sequence + 2, { kind: "model-end", requestId: request }),
        event(sequence + 3, { kind: "turn-end", outcome: "completed" }),
      ]
    }).flat()
  }

  function viewportOf(root: HTMLElement): HTMLElement {
    return root.querySelector<HTMLElement>(".chat-scroll-viewport")!
  }

  async function scrollTo(root: HTMLElement, top: number): Promise<void> {
    viewportOf(root).scrollTop = top
    await idle()
  }

  function visibleRow(root: HTMLElement): { key: string; top: number } {
    const row = [...root.querySelectorAll<HTMLElement>("[data-timeline-row-key]")].find(element => element.getBoundingClientRect().bottom > 0)!
    return { key: row.dataset.timelineRowKey!, top: row.getBoundingClientRect().top }
  }

  it("draws Load earlier messages above the oldest row inside the scroll content, with its loading and error states", async () => {
    const state = shallowReactive<Record<string, unknown>>({ rows: project(turns(3, 1)).rows, earlier: true, loadingEarlier: false, historyError: undefined, onEarlier: vi.fn() })
    const { root } = mountWith([], { props: state })
    await idle()

    const earlier = (): HTMLElement | null => root.querySelector<HTMLElement>("[data-testid='web-chat-earlier']")
    expect(root.querySelector(".web-chat-history")).toBeNull()
    expect(viewportOf(root).contains(earlier())).toBe(true)
    expect(earlier()!.compareDocumentPosition(root.querySelector("[data-testid='timeline-plain-scroller']")!) & Node.DOCUMENT_POSITION_FOLLOWING, "the divider comes before the rows").toBeTruthy()
    expect(earlier()!.textContent?.trim()).toBe("Load earlier messages")
    earlier()!.querySelector("button")!.click()
    expect(state.onEarlier).toHaveBeenCalledTimes(1)

    state.loadingEarlier = true
    await settle()
    expect(earlier()!.querySelector("[role='status']")?.textContent?.trim()).toBe("Loading…")
    expect(earlier()!.querySelector("button")).toBeNull()

    state.loadingEarlier = false
    state.historyError = { message: "connection lost", at: Date.now() }
    await settle()
    const alert = earlier()!.querySelector("[role='alert']")!
    expect(alert.textContent).toContain("connection lost")
    expect(alert.querySelector("button")?.textContent).toBe("Retry")
    alert.querySelector("button")!.click()
    expect(state.onEarlier).toHaveBeenCalledTimes(2)

    state.earlier = false
    await settle()
    expect(earlier()).toBeNull()
  })

  it("offers Load earlier when the loaded window has no rows", async () => {
    const onEarlier = vi.fn()
    const { root } = mountWith([], { props: { earlier: true, running: false, onEarlier } })
    await idle()
    const earlier = root.querySelector<HTMLElement>("[data-testid='web-chat-earlier']")
    expect(viewportOf(root).contains(earlier)).toBe(true)
    expect(root.textContent, "the empty state stays below the divider").toContain("Send a message")
    earlier!.querySelector("button")!.click()
    expect(onEarlier).toHaveBeenCalledTimes(1)
  })

  it("does not mark an earlier page loaded into an empty window as new output", async () => {
    const state = shallowReactive<Record<string, unknown>>({ rows: [], earlier: true, running: false })
    const onEarlier = vi.fn(() => { state.loadingEarlier = true })
    state.onEarlier = onEarlier
    const { root } = mountWith([], { props: state })
    await idle()
    root.querySelector<HTMLButtonElement>("[data-testid='web-chat-earlier'] button")!.click()
    expect(onEarlier).toHaveBeenCalledTimes(1)

    state.rows = project(turns(3, 1)).rows
    state.loadingEarlier = false
    await idle()
    const jump = root.querySelector("[data-testid='web-chat-jump-latest']")
    expect(jump?.textContent).toContain("Return to latest")
    expect(jump?.textContent).not.toContain("New messages")
  })

  it("loads earlier once when the reader scrolls up to the row, one request at a time", async () => {
    const state = shallowReactive<Record<string, unknown>>({ rows: project(turns(8, 1)).rows, earlier: true, loadingEarlier: false })
    const onEarlier = vi.fn(() => { state.loadingEarlier = true })
    state.onEarlier = onEarlier
    const { root } = mountWith([], { props: state })
    await idle()
    const row = root.querySelector("[data-testid='web-chat-earlier']")!

    intersect(row)
    expect(onEarlier, "a reader following the end has not scrolled up to it").not.toHaveBeenCalled()

    await scrollTo(root, 0)
    intersect(row)
    intersect(row)
    expect(onEarlier).toHaveBeenCalledTimes(1)
    await settle()
    intersect(row)
    expect(onEarlier).toHaveBeenCalledTimes(1)
  })

  it("keeps the first visible row at its offset when earlier rows are prepended", async () => {
    const projection = project(turns(12, 101))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows], earlier: true })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 3 * ROW_PX + 250)
    const before = visibleRow(root)

    projection.prepend(project(turns(20, 1)), "before-101")
    state.rows = [...projection.rows]
    await idle()

    const row = root.querySelector<HTMLElement>(`[data-timeline-row-key="${before.key}"]`)
    expect(row?.getBoundingClientRect().top).toBe(before.top)
  })

  it("keeps the first row where it was when a page lands while the top of history is in view", async () => {
    const projection = project(turns(12, 101))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows], earlier: true })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 0)
    const first = projection.rows[0]!.key
    const before = visibleRow(root)
    expect(before.key, "the reader sits at the first row of the loaded history").toBe(first)

    projection.prepend(project(turns(20, 1)), "before-101")
    state.rows = [...projection.rows]
    const retained = (): number => root.querySelector<HTMLElement>(`[data-timeline-row-key="${before.key}"]`)?.getBoundingClientRect().top ?? Number.NaN
    const top = await stable(retained)

    expect(top, "the first row stays rendered where it was").toBe(before.top)
  })

  it("stops observing once the last earlier page is loaded", async () => {
    const state = shallowReactive<Record<string, unknown>>({ rows: project(turns(8, 1)).rows, earlier: true })
    const { root } = mountWith([], { props: state })
    await idle()
    const divider = root.querySelector("[data-testid='web-chat-earlier']")!
    expect(observers.some(observer => observer.targets.includes(divider))).toBe(true)

    state.earlier = false
    await idle()
    expect(root.querySelector("[data-testid='web-chat-earlier']")).toBeNull()
    expect(observers.filter(observer => observer.targets.includes(divider))).toEqual([])
  })

  it("loads earlier when following stops while the divider is already in view", async () => {
    const state = shallowReactive<Record<string, unknown>>({ rows: project(turns(3, 1)).rows, earlier: true, loadingEarlier: false })
    const onEarlier = vi.fn(() => { state.loadingEarlier = true })
    state.onEarlier = onEarlier
    const { root } = mountWith([], { props: state })
    await idle()
    const viewport = viewportOf(root)
    const end = viewport.scrollHeight - VIEWPORT_PX
    expect(viewport.scrollTop).toBe(end)

    intersect(root.querySelector("[data-testid='web-chat-earlier']")!)
    await scrollTo(root, end - 50)
    expect(onEarlier, "within the follow threshold the reader still follows").not.toHaveBeenCalled()

    await scrollTo(root, end - 200)
    expect(onEarlier).toHaveBeenCalledTimes(1)
    await scrollTo(root, end - 300)
    expect(onEarlier).toHaveBeenCalledTimes(1)

    state.loadingEarlier = false
    state.historyError = { message: "connection lost", at: Date.now() }
    await idle()
    intersect(root.querySelector("[data-testid='web-chat-earlier']")!)
    await scrollTo(root, end - 350)
    expect(onEarlier, "a failed read waits for Retry").toHaveBeenCalledTimes(1)
  })

  it("offers a jump to the latest message while scrolled up, marks new output and resumes following", async () => {
    const projection = project(turns(6, 1))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows] })
    const { root } = mountWith([], { props: state })
    await idle()
    const jump = (): HTMLButtonElement | null => root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")
    expect(jump()).toBeNull()
    expect(root.querySelector("[data-testid='timeline-scroll-to-bottom']")).toBeNull()

    await scrollTo(root, ROW_PX)
    expect(jump()?.textContent?.trim()).toBe("Return to latest")
    expect(root.querySelector("[data-testid='timeline-scroll-to-bottom']")).toBeNull()

    for (const item of turns(1, 101)) projection.apply(item)
    state.rows = [...projection.rows]
    await idle()
    expect(jump()?.textContent).toContain("New messages")
    expect(viewportOf(root).scrollTop, "new output does not move a reader who scrolled up").toBe(ROW_PX)

    jump()!.click()
    expect(viewportOf(root).scrollTo).toHaveBeenCalledWith({ top: viewportOf(root).scrollHeight, behavior: "smooth" })
    await idle()
    const viewport = viewportOf(root)
    expect(viewport.scrollTop).toBe(viewport.scrollHeight - VIEWPORT_PX)
    await vi.waitFor(() => expect(jump(), "the pill fades out once following resumes").toBeNull())

    await scrollTo(root, ROW_PX)
    expect(jump(), "the jump ends at the bottom; a later scroll away stops following").not.toBeNull()
  })

  it("marks a tool result that updates a row above the tail, but not an earlier page", async () => {
    const projection = project(turns(6, 101))
    for (const item of [
      event(201, { kind: "input", text: "read both files", content: [{ type: "text", text: "read both files" }], blocks: [] }),
      event(202, { kind: "tool-use", requestId: "r201", callId: "call-a", name: "read", input: { path: "a.rs" } }),
      event(203, { kind: "tool-use", requestId: "r201", callId: "call-b", name: "read", input: { path: "b.rs" } }),
    ]) projection.apply(item)
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows], earlier: true, running: true })
    const { root } = mountWith([], { props: state })
    await idle()
    const jump = (): HTMLButtonElement | null => root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")
    await scrollTo(root, ROW_PX)
    expect(jump()?.textContent).not.toContain("New messages")

    projection.prepend(project(turns(3, 1)), "before-101")
    state.rows = [...projection.rows]
    await idle()
    expect(jump()?.textContent, "an earlier page is not new output").not.toContain("New messages")

    const tail = projection.rows.at(-1)
    const top = viewportOf(root).scrollTop
    projection.apply(event(204, { kind: "tool-completed", requestId: "r201", callId: "call-a", result: { text: "fn a() {}", isError: false } }))
    state.rows = [...projection.rows]
    await idle()
    expect(projection.rows.at(-1), "call B is still the same tail row").toBe(tail)
    expect(jump()?.textContent).toContain("New messages")
    expect(viewportOf(root).scrollTop, "the result does not move a reader who scrolled up").toBe(top)
  })

  it("keeps the jump smooth while rows grow under it and lands at the end", async () => {
    const projection = project(turns(6, 1))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows] })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 0)
    const viewport = viewportOf(root)
    let target = 0
    let step: ReturnType<typeof setTimeout> | undefined
    const animate = (): void => {
      step = undefined
      const goal = Math.min(target, viewport.scrollHeight - VIEWPORT_PX)
      const now = viewport.scrollTop
      if (now === goal) return
      animating = true
      viewport.scrollTop = now + Math.sign(goal - now) * Math.min(300, Math.abs(goal - now))
      animating = false
      step = setTimeout(animate, 5)
    }
    viewport.scrollTo = ((options: ScrollToOptions) => {
      if (options.behavior !== "smooth") {
        viewport.scrollTop = options.top!
        return
      }
      target = options.top!
      step ??= setTimeout(animate, 5)
    }) as Element["scrollTo"]

    instant = []
    root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")!.click()
    await new Promise(resolve => setTimeout(resolve, 12))
    const heightBefore = viewport.scrollHeight
    for (const item of turns(2, 101)) projection.apply(item)
    state.rows = [...projection.rows]
    await vi.waitFor(() => expect(step).toBeUndefined(), { timeout: 5_000 })
    await idle()

    expect(viewport.scrollHeight, "the rows grew during the jump").toBeGreaterThan(heightBefore)
    expect(instant, "no instant scroll replaced the animation").toEqual([])
    expect(viewport.scrollTop).toBe(viewport.scrollHeight - VIEWPORT_PX)
    await vi.waitFor(() => expect(root.querySelector("[data-testid='web-chat-jump-latest']")).toBeNull())
  })

  it("keeps the jump smooth when a row above the viewport is measured again", async () => {
    const projection = project(turns(6, 1))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows] })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 0)
    const viewport = viewportOf(root)
    const first = root.querySelector("[data-timeline-row-index='0']")!
    let target = 0
    let step: ReturnType<typeof setTimeout> | undefined
    const animate = (): void => {
      step = undefined
      const goal = Math.min(target, viewport.scrollHeight - VIEWPORT_PX)
      const now = viewport.scrollTop
      if (now === goal) return
      animating = true
      viewport.scrollTop = now + Math.sign(goal - now) * Math.min(300, Math.abs(goal - now))
      animating = false
      if (viewport.scrollTop > 750 && !grown.has(first)) {
        grown.set(first, 700)
        remeasure(first)
      }
      step = setTimeout(animate, 5)
    }
    viewport.scrollTo = ((options: ScrollToOptions) => {
      if (options.behavior !== "smooth") {
        viewport.scrollTop = options.top!
        return
      }
      target = options.top!
      step ??= setTimeout(animate, 5)
    }) as Element["scrollTo"]

    instant = []
    root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")!.click()
    await vi.waitFor(() => expect(step).toBeUndefined(), { timeout: 5_000 })
    await idle()

    expect(grown.get(first), "row 0 was measured again above the viewport").toBe(700)
    expect(instant, "no instant scroll replaced the animation").toEqual([])
    expect(viewport.scrollTop).toBe(viewport.scrollHeight - VIEWPORT_PX)
  })

  it("stops following when a plain scroll cancels the jump short of the end", async () => {
    const projection = project(turns(6, 1))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows] })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 0)
    const viewport = viewportOf(root)
    let step: ReturnType<typeof setTimeout> | undefined
    let target = 0
    const animate = (): void => {
      step = undefined
      const goal = Math.min(target, viewport.scrollHeight - VIEWPORT_PX)
      if (viewport.scrollTop === goal) return
      viewport.scrollTop = Math.min(goal, viewport.scrollTop + 300)
      step = setTimeout(animate, 5)
    }
    viewport.scrollTo = ((options: ScrollToOptions) => {
      target = options.top!
      if (options.behavior === "smooth") step ??= setTimeout(animate, 5)
      else viewport.scrollTop = target
    }) as Element["scrollTo"]

    root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")!.click()
    await vi.waitFor(() => expect(viewport.scrollTop).toBeGreaterThanOrEqual(600))
    clearTimeout(step)
    step = undefined
    viewport.scrollTop -= 600
    await idle()
    viewport.dispatchEvent(new Event("scrollend"))
    await idle()
    const top = viewport.scrollTop
    expect(viewport.scrollHeight - top - VIEWPORT_PX).toBeGreaterThan(96)
    expect(root.querySelector("[data-testid='web-chat-jump-latest']"), "the pill returns").not.toBeNull()

    for (const item of turns(1, 101)) projection.apply(item)
    state.rows = [...projection.rows]
    await idle()
    expect(viewport.scrollTop, "output does not pull the reader back").toBe(top)
  })

  it("stops following when the jump's scroll ends short of the end", async () => {
    const projection = project(turns(6, 1))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows] })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 0)
    const viewport = viewportOf(root)
    let step: ReturnType<typeof setTimeout> | undefined
    let target = 0
    const animate = (): void => {
      step = undefined
      const goal = Math.min(target, viewport.scrollHeight - VIEWPORT_PX)
      if (viewport.scrollTop === goal) return
      viewport.scrollTop = Math.min(goal, viewport.scrollTop + 300)
      step = setTimeout(animate, 5)
    }
    viewport.scrollTo = ((options: ScrollToOptions) => {
      target = options.top!
      if (options.behavior === "smooth") step ??= setTimeout(animate, 5)
      else viewport.scrollTop = target
    }) as Element["scrollTo"]

    root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")!.click()
    await vi.waitFor(() => expect(viewport.scrollTop).toBeGreaterThanOrEqual(600))
    clearTimeout(step)
    step = undefined
    viewport.scrollTop += 300
    await idle()
    const top = viewport.scrollTop
    expect(viewport.scrollHeight - top - VIEWPORT_PX).toBeGreaterThan(96)
    viewport.dispatchEvent(new Event("scrollend"))
    await idle()
    expect(root.querySelector("[data-testid='web-chat-jump-latest']"), "the pill returns").not.toBeNull()

    for (const item of turns(1, 101)) projection.apply(item)
    state.rows = [...projection.rows]
    await idle()
    expect(viewport.scrollTop, "output does not pull the reader back").toBe(top)
  })

  it("stops following when the reader wheels up on the rail during a jump", async () => {
    const projection = project(turns(6, 1))
    const state = shallowReactive<Record<string, unknown>>({ rows: [...projection.rows] })
    const { root } = mountWith([], { props: state })
    await idle()
    await scrollTo(root, 0)
    const viewport = viewportOf(root)
    const smooth = vi.fn()
    viewport.scrollTo = smooth as Element["scrollTo"]
    root.querySelector<HTMLButtonElement>("[data-testid='web-chat-jump-latest']")!.click()
    expect(smooth).toHaveBeenCalledOnce()
    await scrollTo(root, ROW_PX)

    const rail = root.querySelector(".web-chat-rail")!.firstElementChild!
    rail.dispatchEvent(new WheelEvent("wheel", { deltaY: -300, bubbles: true, cancelable: true }))
    await idle()
    const top = viewport.scrollTop
    expect(viewport.scrollHeight - top - VIEWPORT_PX).toBeGreaterThan(96)

    for (const item of turns(1, 101)) projection.apply(item)
    state.rows = [...projection.rows]
    await idle()
    expect(viewport.scrollTop, "a reader who scrolled up from the rail stays where they are").toBe(top)
  })
})

describe("reports from the timeline", () => {
  const files = { "report.md": "<b>redacted report</b>", "diagnostics.json": '{"version":1}' }
  const plan = { planId: "preview-1", generation: { kind: "local" }, files }
  const methods = ["session.report.prepare", "session.report.plan", "session.report.generate", "session.report.cancel"]
  function button(root: HTMLElement, label: string): HTMLButtonElement | undefined {
    return [...root.querySelectorAll("button")].find(item => item.textContent?.trim() === label)
  }

  it("previews a selected model failure, regenerates a stale plan on request and downloads the received bytes", async () => {
    const { root, pinia } = mountWith(project(recorded).rows, { view: { methods } })
    const connection = useConnectionStore(pinia)
    connection.phase = "connected"
    let generated = false
    const rpc = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
      if (method === "session.report.prepare") return read({ reportId: "draft-1", plan })
      if (method === "session.report.plan") return read({ ...plan, planId: "preview-2" })
      if (method === "session.report.generate" && !generated) { generated = true; throw new RpcError(-32001, "Preview is stale", "report_plan_stale") }
      if (method === "session.report.generate") return read({ body: "<i>result</i>", files, archive: { filename: "report.zip", base64: "UEsDBA==" } })
      throw new Error(`Unexpected ${method}`)
    })
    const createObjectURL = vi.fn((_blob: Blob) => "blob:report")
    const revokeObjectURL = vi.fn()
    vi.stubGlobal("URL", class extends URL { static createObjectURL = createObjectURL; static revokeObjectURL = revokeObjectURL })
    await settle()
    button(root, "Create an error report")!.click()
    await settle()
    expect(rpc.mock.calls.map(([method, params]) => [method, params])).toEqual([["session.report.prepare", { sessionId: "s-1", error: {
      kind: "timeline", branchId: "main", sequence: 10,
      observed: { operation: "model_generation", observedAt: new Date(recorded[9]!.createAt).toISOString(), clientVersion },
    } }]])
    expect([...root.querySelectorAll("summary")].map(node => node.textContent)).toEqual(Object.keys(files))
    expect(root.querySelector("pre")?.textContent).toBe(files["report.md"])
    expect(root.querySelector("pre b")).toBeNull()
    button(root, "Generate locally")!.click()
    await settle()
    expect(root.querySelector("[role='alert']")?.textContent).toContain("Preview is stale")
    expect(root.querySelector("pre")).toBeNull()
    button(root, "Refresh preview")!.click()
    await settle()
    button(root, "Generate locally")!.click()
    await settle()
    expect(rpc.mock.calls.at(-1)?.slice(0, 2)).toEqual(["session.report.generate", { sessionId: "s-1", reportId: "draft-1", planId: "preview-2" }])
    const blob = createObjectURL.mock.calls[0]![0]
    const bytes = await new Promise<ArrayBuffer>((resolve, reject) => {
      const reader = new FileReader()
      reader.onload = () => resolve(reader.result as ArrayBuffer)
      reader.onerror = reject
      reader.readAsArrayBuffer(blob)
    })
    expect([...new Uint8Array(bytes)]).toEqual([80, 75, 3, 4])
    connection.phase = "reconnecting"
    await settle()
    expect(root.querySelector("a[download='report.zip']")?.getAttribute("href")).toBe("blob:report")
    button(root, "Close")!.click()
    await settle()
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:report")
    expect(rpc.mock.calls.map(([method]) => method)).toEqual([methods[0], methods[2], methods[1], methods[2]])
  })

  it("binds failed line creation to its parent and cancels a late response after switching transcripts", async () => {
    const events = [
      event(1, { kind: "branch-create", branchId: "child", at: 0, prompt: "check parser", source: { kind: "host", operationId: "op1" } }),
      event(2, { kind: "branch-create-failed", branchId: "child", status: "failed", error: "sensitive text" }),
      event(3, { kind: "branch-create", branchId: "other", at: 0, prompt: "other", source: { kind: "host", operationId: "op2" } }),
      event(4, { kind: "branch-create-failed", branchId: "other", status: "cancelled", error: "stopped" }),
      event(5, { kind: "turn-end", outcome: "failed", error: "unclassified" }),
    ]
    const props = shallowReactive<Record<string, unknown>>({ branchId: "parent", sessionId: "s-1" })
    const { root, pinia } = mountWith(project(events).rows, { props, view: { methods } })
    const connection = useConnectionStore(pinia)
    connection.phase = "connected"
    let finish!: () => void
    const pending = new Promise<void>(resolve => { finish = resolve })
    const rpc = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
      if (method === "session.report.prepare") { await pending; return read({ reportId: "old", plan }) }
      if (method === "session.report.cancel") return read({ cancelled: true })
      throw new Error(`Unexpected ${method}`)
    })
    await settle()
    const buttons = [...root.querySelectorAll("button")].filter(item => item.textContent?.trim() === "Create an error report")
    expect(buttons).toHaveLength(1)
    buttons[0]!.click()
    await settle()
    expect(root.querySelector("[data-testid='modal']")?.textContent).toContain("sensitive text")
    expect(rpc.mock.calls[0]?.[1]).toEqual({ sessionId: "s-1", error: { kind: "timeline", branchId: "parent", sequence: 2, observed: {
      operation: "branch_create", observedAt: new Date(events[1]!.createAt).toISOString(), clientVersion,
    } } })
    props.sessionId = "s-2"
    props.branchId = "other"
    await settle()
    finish()
    await settle()
    expect(rpc.mock.calls.at(-1)?.slice(0, 2)).toEqual(["session.report.cancel", { sessionId: "s-1", reportId: "old", target: "report" }])
    expect(root.querySelector("[data-testid='modal']")).toBeNull()
  })

  it("reports an observed history read without a position and cancels the preview on close", async () => {
    vi.stubGlobal("IntersectionObserver", class {
      observe() {}
      disconnect() {}
    })
    const props = { earlier: true, historyError: { message: "private/path", at: 1720000000000, code: "history_unavailable" } }
    const { root, pinia } = mountWith([], { props, view: { methods } })
    const connection = useConnectionStore(pinia)
    connection.phase = "connected"
    const rpc = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => read(method === "session.report.prepare" ? { reportId: "draft", plan } : { cancelled: true }))
    await settle()
    button(root, "Create an error report")!.click()
    await settle()
    expect(rpc.mock.calls[0]?.[1]).toEqual({ sessionId: "s-1", error: { kind: "observed", observed: {
      operation: "session_read", code: "history_unavailable", observedAt: new Date(props.historyError.at).toISOString(), clientVersion,
    } } })
    button(root, "Close")!.click()
    await settle()
    expect(rpc.mock.calls.at(-1)?.slice(0, 2)).toEqual(["session.report.cancel", { sessionId: "s-1", reportId: "draft", target: "report" }])
  })
})

describe("WebChatTimeline actions", () => {
  it("branches from an older message of the main chat at that message's cut", async () => {
    const onBranch = vi.fn()
    const { root } = mountWith(project(recorded).rows, { features: HELLO_FEATURES, props: { branchable: true, onBranch } })
    await settle()
    const branch = userActions(root, 0).querySelector<HTMLButtonElement>("[data-testid='timeline-user-branch']")!
    expect(branch.disabled).toBe(false)
    expect(branch.getAttribute("aria-label")).toBe("Branch from here")
    branch.click()
    await settle()
    expect(onBranch).toHaveBeenCalledWith("read the entry point", 0)
  })

  it("branches from an older message of a line at that message's cut", async () => {
    const onBranch = vi.fn()
    const line = project([
      event(4, { kind: "input", text: "first on the line", content: [{ type: "text", text: "first on the line" }], blocks: [] }),
      event(5, { kind: "text", requestId: "r1", delta: "ok" }),
      event(6, { kind: "model-end", requestId: "r1" }),
      event(7, { kind: "turn-end", outcome: "completed" }),
      event(8, { kind: "input", text: "second on the line", content: [{ type: "text", text: "second on the line" }], blocks: [] }),
    ])
    const { root } = mountWith(line.rows, { features: HELLO_FEATURES, props: { branchId: "b-7c0ffee1", variant: "panel", branchable: true, onBranch } })
    await settle()
    expect(userActions(root, 0).querySelector("[data-testid='timeline-user-fork']"), "a fork copies the main line only").toBeNull()
    userActions(root, 0).querySelector<HTMLButtonElement>("[data-testid='timeline-user-branch']")!.click()
    await settle()
    expect(onBranch).toHaveBeenCalledWith("first on the line", 3)
  })

  it("keeps branching disabled, with its reason, while the line is not branchable", async () => {
    const onBranch = vi.fn()
    const { root } = mountWith(project(recorded).rows, { features: HELLO_FEATURES, props: { branchable: false, onBranch } })
    await settle()
    const branch = userActions(root, 0).querySelector<HTMLButtonElement>("[data-testid='timeline-user-branch']")!
    expect(branch.disabled).toBe(true)
    expect(branch.getAttribute("aria-label")).toBe("Branching waits until the pending prompt is answered, and an ended line cannot branch.")
    branch.click()
    await settle()
    expect(onBranch).not.toHaveBeenCalled()
  })

  /** A user message written at `sequence`, its `input/message` event id `e<sequence>`. */
  const say = (sequence: number, text: string) => event(sequence, { kind: "input", text, content: [{ type: "text", text }], blocks: [] })
  /** The queue's release of the input written at `input`. */
  const applied = (sequence: number, input: number) => event(sequence, { kind: "input-applied", inputId: `e${input}` })
  /** Loop's take of the input written at `input` into the request it starts. */
  const consumed = (sequence: number, input: number) => event(sequence, { kind: "input-consumed", inputId: `e${input}` })
  /** A finished first turn: its message applied and consumed, an answer, the turn end at 7. */
  const finishedTurn = [
    say(1, "read the entry point"),
    applied(2, 1),
    consumed(3, 1),
    event(4, { kind: "text", requestId: "r1", delta: "done" }),
    event(5, { kind: "model-end", requestId: "r1" }),
    event(7, { kind: "turn-end", outcome: "completed" }),
  ]
  const notice = (sequence: number) => event(sequence, { kind: "branch-create", branchId: "b-1", at: 7, prompt: "side quest", source: { kind: "tool", turnId: "t", requestId: "r", callId: "c" } })

  /** The user messages' branch and fork state, by message text. */
  async function actionsOf(events: readonly SessionEvent[], running = true): Promise<Record<string, { branch: string | null; fork: string | null }>> {
    const projection = project(events)
    const { root } = mountWith(projection.rows, { features: HELLO_FEATURES, props: { running, branchable: true } })
    await settle()
    const state = (button: HTMLButtonElement | null): string | null => button === null ? null : button.disabled ? `disabled: ${button.getAttribute("aria-label")}` : "enabled"
    return Object.fromEntries([...root.querySelectorAll<HTMLElement>(".web-user-message")].map(message => [
      message.querySelector(".timeline-user-bubble")!.textContent!.trim(),
      { branch: state(message.querySelector("[data-testid='timeline-user-branch']")), fork: state(message.querySelector("[data-testid='timeline-user-fork']")) },
    ]))
  }
  const running = { branch: "disabled: You can branch from here once this turn finishes.", fork: "disabled: You can fork from here once this turn finishes." }
  const open = { branch: "enabled", fork: "enabled" }

  it("keeps the running turn's message from branching or forking when a notice splits the turn", async () => {
    const events = [...finishedTurn, say(9, "keep going"), applied(10, 9), consumed(11, 9), notice(12), event(13, { kind: "text", requestId: "r2", delta: "still working" })]
    expect(createRowMapper()(project(events).rows, "s-1").map(row => row.kind)).toEqual(["turn", "turn", "message", "turn"])
    expect(await actionsOf(events)).toEqual({ "read the entry point": open, "keep going": running })
  })

  it("keeps a message steered or queued before the turn's first output from branching or forking", async () => {
    expect(await actionsOf([...finishedTurn, say(8, "start the run"), applied(9, 8), say(10, "and also this")])).toEqual({
      "read the entry point": open,
      "start the run": running,
      "and also this": running,
    })
  })

  it("follows a queued message into its own turn after the turn it waited behind ends", async () => {
    const whileHeld = [
      ...finishedTurn,
      say(8, "first"),
      applied(9, 8),
      consumed(10, 8),
      say(11, "queued next"),
      event(12, { kind: "text", requestId: "r2", delta: "answering first" }),
    ]
    expect(await actionsOf(whileHeld), "the queued message is held during the first one's turn").toEqual({ "read the entry point": open, first: running, "queued next": running })
    const ownTurn = [
      ...whileHeld,
      event(13, { kind: "model-end", requestId: "r2" }),
      event(14, { kind: "turn-end", outcome: "completed" }),
      applied(15, 11),
      consumed(16, 11),
      notice(17),
      event(18, { kind: "text", requestId: "r3", delta: "answering the queued one" }),
    ]
    expect(await actionsOf(ownTurn)).toEqual({ "read the entry point": open, first: open, "queued next": running })
  })

  it("keeps a steer a stop left unconsumed in the turn that consumes it", async () => {
    const stopped = [
      ...finishedTurn,
      say(8, "run a tool"),
      applied(9, 8),
      consumed(10, 8),
      event(11, { kind: "tool-use", requestId: "r2", callId: "call-2", name: "exec", input: { command: "sleep 30" } }),
      say(12, "steer this"),
      applied(13, 12),
      event(14, { kind: "tool-completed", requestId: "r2", callId: "call-2", result: { text: "interrupted", isError: true } }),
      event(15, { kind: "turn-end", outcome: "cancelled" }),
    ]
    const nextTurn = [...stopped, say(16, "next"), applied(17, 16), consumed(18, 12), consumed(19, 16), event(20, { kind: "text", requestId: "r3", delta: "taking both" })]
    expect(await actionsOf(nextTurn)).toEqual({ "read the entry point": open, "run a tool": open, "steer this": running, next: running })
    const ended = [...nextTurn, event(21, { kind: "model-end", requestId: "r3" }), event(22, { kind: "turn-end", outcome: "completed" })]
    expect(await actionsOf(ended, false)).toEqual({ "read the entry point": open, "run a tool": open, "steer this": open, next: open })
  })

  it("settles a withdrawn message", async () => {
    const events = [...finishedTurn, say(8, "first"), applied(9, 8), consumed(10, 8), say(11, "withdrawn"), event(12, { kind: "input-deleted", inputId: "e11" }), event(13, { kind: "turn-end", outcome: "completed" }), say(14, "next"), applied(15, 14)]
    expect(await actionsOf(events)).toEqual({ "read the entry point": open, first: open, withdrawn: open, next: running })
  })

  it("forks the main line before a message after confirmation and opens the new session", async () => {
    const { root, pinia, router } = mountWith(project(recorded).rows, { features: HELLO_FEATURES, props: { branchable: true } })
    const fork = vi.spyOn(useChatStore(pinia), "fork").mockResolvedValue("s-2")
    vi.spyOn(useSessionsStore(pinia), "refresh").mockResolvedValue()
    await settle()
    userActions(root, 1).querySelector<HTMLButtonElement>("[data-testid='timeline-user-fork']")!.click()
    await settle()
    const modal = root.ownerDocument.querySelector("[data-testid='modal']")!
    expect(modal.textContent).toContain("Fork the session before “now run /skill:commit it”?")
    expect(fork).not.toHaveBeenCalled()
    ;[...modal.querySelectorAll("button")].find(button => button.textContent === "Fork")!.click()
    await settle()
    expect(fork).toHaveBeenCalledWith("s-1", 8)
    expect(router.currentRoute.value.fullPath).toBe("/chat/s-2")
  })

  it("quotes a message into the composer from its action row", async () => {
    const onQuote = vi.fn()
    const { root } = mountWith(project(recorded).rows, { features: HELLO_FEATURES, props: { onQuote } })
    await settle()
    userActions(root, 1).querySelector<HTMLButtonElement>("[data-testid='web-user-quote']")!.click()
    expect(onQuote).toHaveBeenCalledWith("now run /skill:commit it")
  })

  it("shows the actions the web cannot run disabled, each with its reason", async () => {
    const { root } = mountWith(project(recorded).rows, { features: HELLO_FEATURES, props: { branchable: true } })
    await settle()
    const edit = userActions(root, 0).querySelector<HTMLButtonElement>("[data-testid='web-user-edit']")!
    expect(edit.disabled).toBe(true)
    expect(edit.getAttribute("aria-label")).toBe("Editing a sent message is not available in the web workspace yet.")
    const retry = root.querySelector<HTMLButtonElement>("[data-testid='timeline-assistant-retry']")!
    expect(retry.disabled).toBe(true)
    expect(retry.getAttribute("aria-label")).toBe("Retrying a turn is not available in the web workspace yet.")
  })

  it("names the missing method when the server does not serve branching", async () => {
    const { root } = mountWith(project(recorded).rows, { features: HELLO_FEATURES.filter(method => method !== "session.branch_create"), props: { branchable: true } })
    await settle()
    const branch = userActions(root, 0).querySelector<HTMLButtonElement>("[data-testid='timeline-user-branch']")!
    expect(branch.disabled).toBe(true)
    expect(branch.getAttribute("aria-label")).toBe("This server does not offer session.branch_create.")
  })

  it("stays read-only while its session is not loaded", async () => {
    const { root } = mountWith(project(recorded).rows, { features: HELLO_FEATURES, view: null, props: { branchable: true } })
    await settle()
    for (const id of ["timeline-user-branch", "timeline-user-fork", "web-user-edit", "timeline-assistant-retry"]) {
      expect(root.querySelector(`[data-testid='${id}']`), id).toBeNull()
    }
    expect(root.querySelector("[data-testid='web-user-quote']")).not.toBeNull()
  })

  it("shows an image-only tool result with the session's file URL", async () => {
    const projection = project([
      recorded[0]!,
      event(2, { kind: "tool-use", requestId: "r1", callId: "call-1", name: "screenshot", input: {} }),
      event(3, { kind: "tool-completed", requestId: "r1", callId: "call-1", result: { text: "", images: [{ type: "image", source: { type: "file", mediaType: "image/png", fileId: "f 1" } }], isError: false } }),
      event(4, { kind: "model-end", requestId: "r1" }),
      event(5, { kind: "turn-end", outcome: "completed" }),
    ])
    const { root } = mountWith(projection.rows, { features: HELLO_FEATURES })
    await settle()
    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")!.click()
    await settle()
    root.querySelector<HTMLElement>("[data-testid='timeline-tool-block'] [role='button'], [data-testid='timeline-tool-block'] button")!.click()
    await settle()
    const images = [...root.querySelectorAll<HTMLImageElement>("[data-testid='web-tool-image']")]
    expect(images.map(image => image.getAttribute("src"))).toEqual(["/api/sessions/s-1/files/f%201"])
    expect(root.querySelector("[data-testid='web-tool-result'] pre")).toBeNull()
  })

  it("unfolds the images of a read result in place of the file preview", async () => {
    const projection = project([
      recorded[0]!,
      event(2, { kind: "tool-use", requestId: "r1", callId: "call-1", name: "read", input: { path: "pic.png" } }),
      event(3, { kind: "tool-completed", requestId: "r1", callId: "call-1", result: { text: "pic.png: 64x40", images: [{ type: "image", source: { type: "file", mediaType: "image/png", fileId: "f-2" } }], isError: false } }),
      event(4, { kind: "model-end", requestId: "r1" }),
      event(5, { kind: "turn-end", outcome: "completed" }),
    ])
    const { root } = mountWith(projection.rows, { features: HELLO_FEATURES })
    await settle()
    root.querySelector<HTMLButtonElement>("[data-testid='timeline-work-summary'] button")!.click()
    await settle()
    root.querySelector<HTMLElement>("[data-testid='timeline-tool-block'] [role='button'], [data-testid='timeline-tool-block'] button")!.click()
    await settle()
    expect(root.querySelector("[data-testid='web-tool-result'] pre")?.textContent).toBe("pic.png: 64x40")
    expect(root.querySelector("[data-testid='web-tool-image']")?.getAttribute("src")).toBe("/api/sessions/s-1/files/f-2")
  })
})

describe("Web ChatUiHost commands", () => {
  const approval: ApprovalRequest = { sessionId: "s-1", branchId: "main", requestId: "req-1", call: { name: "exec", input: {} }, reason: "run" }
  const question: PendingQuestion = {
    branchId: "main",
    requestId: "ask-1",
    callId: "call-9",
    questions: [
      { id: "q-pick", question: "Which?", options: [{ label: "Yes" }, { label: "No" }], multiSelect: false, allowCustom: false },
      { id: "q-free", question: "Why?", options: [], multiSelect: false, allowCustom: true },
    ],
  }
  const rows = project(recorded).rows

  function setup(features: readonly string[] = HELLO_FEATURES, methods: readonly string[] = SESSION_METHODS, view: "loaded" | "missing" = "loaded", branch = "main") {
    const pinia = stores(features, view === "missing" ? null : { approvals: [approval], questions: [question], methods })
    const router = testRouter()
    const openBranch = vi.fn()
    const confirmFork = vi.fn(async () => true)
    let host!: ChatUiHost
    let actions!: Ref<WebChatActions>
    const app = createApp({
      setup() {
        const created = createWebChatUiHost({
          sessionId: ref("s-1"),
          branchId: ref(branch),
          rows: computed(() => createRowMapper()(rows, "s-1")),
          running: ref(false),
          branchable: ref(true),
          rowByKey: key => rows.find(row => row.key === key),
          noticeText: () => "",
          confirmFork,
          openBranch,
        })
        host = created.host
        actions = created.actions
        return () => null
      },
    })
    app.use(pinia).use(router).use(i18n).mount(document.createElement("div"))
    mounted.push(app)
    return { host, actions, chat: useChatStore(pinia), sessions: useSessionsStore(pinia), router, openBranch, confirmFork }
  }

  it("maps each supported command to its chat store action", async () => {
    const { host, chat, sessions, router, openBranch, confirmFork } = setup()
    expect(host.capabilities.value.interactive).toBe(true)
    const submit = vi.spyOn(chat, "submit").mockResolvedValue()
    const stop = vi.spyOn(chat, "stop").mockResolvedValue()
    const fork = vi.spyOn(chat, "fork").mockResolvedValue("s-2")
    const respond = vi.spyOn(chat, "respond").mockResolvedValue()
    const answer = vi.spyOn(chat, "answerQuestion").mockResolvedValue()
    vi.spyOn(sessions, "refresh").mockResolvedValue()

    await host.commands.send({ text: "hello", mode: "steer" })
    expect(submit).toHaveBeenCalledWith("s-1", "main", "hello", undefined, "steer")
    await host.commands.stop()
    expect(stop).toHaveBeenCalledWith("s-1", "main")
    await host.commands.fork("user-9")
    expect(confirmFork).toHaveBeenCalledWith(expect.stringContaining("now run /skill:commit it"))
    expect(fork).toHaveBeenCalledWith("s-1", 8)
    expect(router.currentRoute.value.params.sessionId).toBe("s-2")
    await host.commands.branch("user-1")
    expect(openBranch).toHaveBeenCalledWith("read the entry point", 0)
    await host.commands.approve("req-1", "deny")
    expect(respond).toHaveBeenCalledWith("s-1", approval, "deny")
    await host.commands.answer("ask-1", [{ questionId: "q-pick", answer: "Yes" }, { questionId: "q-free", answer: "because" }])
    expect(answer).toHaveBeenCalledWith("s-1", question, [{ questionId: "q-pick", selected: ["Yes"] }, { questionId: "q-free", selected: [], custom: "because" }])
  })

  it("rejects what it cannot run without calling the store", async () => {
    const { host, chat } = setup(HELLO_FEATURES.filter(method => method !== "session.stop"))
    const stop = vi.spyOn(chat, "stop")
    const answer = vi.spyOn(chat, "answerQuestion")
    await expect(host.commands.stop()).rejects.toThrow("This server does not offer session.stop.")
    expect(stop).not.toHaveBeenCalled()
    await expect(host.commands.retry("user-1")).rejects.toThrow("Retrying a turn is not available in the web workspace yet.")
    await expect(host.commands.edit("user-1", "x")).rejects.toThrow("Editing a sent message is not available in the web workspace yet.")
    await expect(host.commands.send({ text: "x", mode: "append" })).rejects.toThrow("The web workspace sends a message queued or steered, not appended.")
    await expect(host.commands.approve("req-gone", "allow")).rejects.toThrow("That request is no longer waiting.")
    await expect(host.commands.answer("ask-1", [{ questionId: "q-pick", answer: "Maybe" }])).rejects.toThrow("“Maybe” is not an option of this question.")
    expect(answer).not.toHaveBeenCalled()
  })

  it("refuses a fork of a centre that is not the root, so a line's cut stays its own", async () => {
    const { host, actions, chat, confirmFork } = setup(HELLO_FEATURES, SESSION_METHODS, "loaded", "worker")
    const storeFork = vi.spyOn(chat, "fork").mockResolvedValue("s-2")
    const availability = actions.value.fork
    expect(availability.available).toBe(false)
    expect(availability.available ? undefined : availability.reason).toBe("A fork copies the main line; branch opens a line here instead.")
    await expect(host.commands.fork("user-9")).rejects.toThrow("A fork copies the main line")
    expect(confirmFork).not.toHaveBeenCalled()
    expect(storeFork).not.toHaveBeenCalled()
  })

  it("approves through the built-in approval.respond, which hello does not announce", async () => {
    const { host, chat } = setup([])
    expect(host.capabilities.value.interactive).toBe(true)
    const respond = vi.spyOn(chat, "respond").mockResolvedValue()
    await host.commands.approve("req-1", "allow")
    expect(respond).toHaveBeenCalledWith("s-1", approval, "allow")
  })

  it("answers only when the Session serves session.question.respond", async () => {
    const { host, chat } = setup(HELLO_FEATURES, SESSION_METHODS.filter(method => method !== "session.question.respond"))
    const answer = vi.spyOn(chat, "answerQuestion")
    await expect(host.commands.answer("ask-1", [{ questionId: "q-pick", answer: "Yes" }])).rejects.toThrow("This session does not offer session.question.respond.")
    expect(answer).not.toHaveBeenCalled()
  })

  it("is not interactive while its session is not loaded", async () => {
    const { host, chat } = setup(HELLO_FEATURES, SESSION_METHODS, "missing")
    expect(host.capabilities.value.interactive).toBe(false)
    const respond = vi.spyOn(chat, "respond")
    await expect(host.commands.approve("req-1", "allow")).rejects.toThrow("The session is not loaded.")
    expect(respond).not.toHaveBeenCalled()
  })
})

/** The features a Session on a line serves: a bounded transcript, the line's own configuration and its policy. */
const LINE_FEATURES = ["session.branches", "session.methods", "session.history.display", "session.history.detail", "session.history.display.tail", "session.history.display.transcript", "session.history.latestTurn", "session.model.get", "session.permission.get"]

function permission(preset: string, version = 1) {
  return { version, policy: { preset, allowedTools: [], disallowedTools: [] } }
}

/** Answers the reads a Session's attach and a move make, with per-method overrides. */
function serveChat(overrides: Record<string, (params: Record<string, any>) => unknown> = {}) {
  const calls: Array<{ method: string; params: Record<string, any> }> = []
  const client = useConnectionStore().client
  vi.spyOn(client, "call").mockImplementation((async (method: string, params: Record<string, any>, read: (value: unknown) => unknown) => {
    calls.push({ method, params })
    const reply = overrides[method] !== undefined
      ? overrides[method]!(params)
      : (() => {
          switch (method) {
            case "session.attach": return { model: { providerId: "fixture", modelId: "root-model" } }
            case "session.methods": return { methods: ["session.input.pending", "session.question.pending", "session.turn.get"].map(name => ({ name })) }
            case "session.branches": return { defaultBranchId: "main", branches: [{ branchId: "main", state: "open", head: 8 }] }
            case "session.branch_set_default": return { defaultBranchId: params.branchId }
            case "session.history": return { events: [], through: 5, nextAfter: 5, done: true }
            case "session.history.display": return { items: [], through: 5, nextBefore: 1, nextAfter: 5, done: true }
            case "session.branch.get": return { branchId: params.branchId, parentBranchId: "main", branchPoint: 1, state: "open", head: 5 }
            case "session.question.pending": return { branchId: params.branchId, through: 5, batches: [], next: null }
            case "session.input.pending": return { branchId: params.branchId, through: 5, inputs: [], next: null }
            case "session.turn.get": return { branchId: params.branchId, through: 5, turn: null, output: null }
            case "session.model.get": return { branchId: params.branchId, through: 5, configuration: { model: { providerId: "fixture", modelId: `${params.branchId}-model` } } }
            case "session.permission.get": return permission("workspace-write")
            case "session.context.usage": return { contextWindow: 1000, outputTokens: 0, thresholdTokens: 900, estimatedInputTokens: 10, baselineSource: "usage" }
            default: throw new Error(`unexpected ${method}`)
          }
        })()
    return read(await reply)
  }) as any)
  return calls
}

describe("chat store moves", () => {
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

  it("installs an accepted move when its model read fails", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const calls = serveChat({
      "session.model.get": (params) => {
        if (params.branchId === "worker") throw new Error("the model read failed")
        return { branchId: params.branchId, through: 5, configuration: { model: { providerId: "fixture", modelId: `${params.branchId}-model` } } }
      },
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    await expect(chat.setDefaultBranch("s-1", "worker")).resolves.toBeUndefined()
    const view = chat.views["s-1"]!
    expect(view.defaultBranchId).toBe("worker")
    expect(view.model).toBeUndefined()
    expect(view.status).toBe("ready")
    expect(view.error).toBe("")
    expect(view.permission?.preset).toBe("workspace-write")
    await chat.usage("s-1")
    expect(calls[calls.length - 1]?.params.branchId).toBe("worker")
  })

  it("applies a move's policy read only while that move owns the centre", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const policy = new Map<string, (value: unknown) => void>()
    serveChat({
      "session.permission.get": (params) => {
        if (params.branchId === "main") return permission("read-only")
        return new Promise<unknown>(resolve => policy.set(params.branchId, resolve))
      },
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    const first = chat.setDefaultBranch("s-1", "worker")
    await vi.waitFor(() => expect(policy.has("worker")).toBe(true))
    const second = chat.setDefaultBranch("s-1", "other")
    await vi.waitFor(() => expect(policy.has("other")).toBe(true))
    expect(chat.views["s-1"]!.permission).toBeUndefined()

    policy.get("other")!(permission("full-access"))
    await second
    expect(chat.views["s-1"]!.permission?.preset).toBe("full-access")
    policy.get("worker")!(permission("workspace-write"))
    await first
    expect(chat.views["s-1"]!.permission?.preset).toBe("full-access")
    expect(chat.views["s-1"]!.defaultBranchId).toBe("other")
  })

  it("does not let a move's policy read undo a newer edit on the same line", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const held: { resolve?: (value: unknown) => void } = {}
    let reads = 0
    serveChat({
      "session.permission.get": (params) => {
        if (params.branchId === "main") return permission("workspace-write")
        reads += 1
        // The move's own read is held at the old version while the user edits
        // the line it names.
        return reads === 1 ? new Promise<unknown>(resolve => { held.resolve = resolve }) : permission("workspace-write")
      },
      "session.permission.update": () => ({ version: 2 }),
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    const moved = chat.setDefaultBranch("s-1", "worker")
    await vi.waitFor(() => expect(reads).toBe(1))
    await expect(chat.setPermission("s-1", "read-only")).resolves.toBe("updated")
    expect(chat.views["s-1"]!.permission?.preset).toBe("read-only")
    held.resolve!(permission("workspace-write", 1))
    await moved
    expect(chat.views["s-1"]!.permission?.preset).toBe("read-only")
    expect(chat.views["s-1"]!.defaultBranchId).toBe("worker")
  })

  it("does not let a move's policy read undo a newer permission event on the same line", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const held: { resolve?: (value: unknown) => void } = {}
    let reads = 0
    serveChat({
      "session.permission.get": (params) => {
        if (params.branchId === "main") return permission("workspace-write")
        reads += 1
        return reads === 1 ? new Promise<unknown>(resolve => { held.resolve = resolve }) : permission("workspace-write")
      },
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    const moved = chat.setDefaultBranch("s-1", "worker")
    await vi.waitFor(() => expect(reads).toBe(1))
    // Another client changes the policy of the very line the move is reading,
    // after the read left the server.
    chat.receive(readNotification("session.event", {
      sessionId: "s-1",
      branchId: "worker",
      event: { id: "e6", sequence: 6, create_at: 1, type: "permission", name: "changed", data: { policy: { preset: "read-only", allowedTools: [], disallowedTools: [] } } },
    })!)
    await vi.waitFor(() => expect(chat.views["s-1"]!.permission?.preset).toBe("read-only"))
    held.resolve!(permission("workspace-write", 1))
    await moved
    expect(chat.views["s-1"]!.permission?.preset).toBe("read-only")
    expect(chat.views["s-1"]!.defaultBranchId).toBe("worker")
  })

  it("does not let a live permission event undo a newer write on the same line", async () => {
    const pinia = stores(LINE_FEATURES, null)
    serveChat({
      "session.permission.get": () => permission("read-only", 6),
      "session.permission.update": () => ({ version: 8 }),
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))
    expect(chat.views["s-1"]!.permission?.preset).toBe("read-only")
    expect(chat.views["s-1"]!.permissionVersion).toBe(6)

    await expect(chat.setPermission("s-1", "full-access")).resolves.toBe("updated")
    expect(chat.views["s-1"]!.permission?.preset).toBe("full-access")
    expect(chat.views["s-1"]!.permissionVersion).toBe(8)

    // The event was queued before the write and reaches the store after it.
    chat.receive(readNotification("session.event", {
      sessionId: "s-1",
      branchId: "main",
      event: { id: "e6", sequence: 6, create_at: 1, type: "permission", name: "changed", data: { policy: { preset: "read-only", allowedTools: [], disallowedTools: [] } } },
    })!)
    await settle()
    expect(chat.views["s-1"]!.permission?.preset).toBe("full-access")
    expect(chat.views["s-1"]!.permissionVersion).toBe(8)
  })

  it("keeps a failed goal refresh on the line that issued it", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const held: Record<string, { resolve: (value: unknown) => void; reject: (cause: unknown) => void }> = {}
    let mainReads = 0
    serveChat({
      "session.methods": () => ({ methods: [...SESSION_METHODS, "session.goal.get"].map(name => ({ name })) }),
      "session.goal.set": () => ({ reply: {} }),
      "session.goal.get": (params) => {
        if (params.branchId === "worker") return new Promise<unknown>((resolve, reject) => { held.worker = { resolve, reject } })
        mainReads += 1
        // The centre's first read finishes the attach; the write's reread is
        // the one that fails after the centre has moved.
        return mainReads === 1
          ? { branchId: params.branchId, through: 5, goal: null }
          : new Promise<unknown>((resolve, reject) => { held.main = { resolve, reject } })
      },
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    const written = chat.writeGoal("s-1", "set", "root work", "main").catch((cause: unknown) => cause)
    await vi.waitFor(() => expect(held.main !== undefined).toBe(true))
    let finished = false
    const moved = chat.setDefaultBranch("s-1", "worker").then(() => { finished = true })
    // The move continues on the new centre but waits for the goal refresh the
    // outgoing line started, so it cannot finish while that read is held.
    await vi.waitFor(() => expect(chat.views["s-1"]!.defaultBranchId).toBe("worker"))
    await settle()
    expect(finished).toBe(false)

    // The outgoing line's read fails only after the centre has moved on; the
    // refresh the new centre asked for is still pending.
    held.main!.reject(new Error("the goal read failed"))
    await vi.waitFor(() => expect(held.worker !== undefined).toBe(true))
    held.worker!.resolve({ branchId: "worker", through: 5, goal: { objective: "worker work", status: { kind: "active" }, evaluator: false } })
    await moved
    expect(chat.views["s-1"]!.defaultBranchId).toBe("worker")
    expect(await written).toBeUndefined()

    const view = chat.views["s-1"]!
    expect(view.defaultBranchId).toBe("worker")
    expect(view.status).toBe("ready")
    expect(view.error).toBe("")
    await vi.waitFor(() => expect(view.goal?.objective).toBe("worker work"))
  })

  it("does not carry a failure from the outgoing line into the new centre", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const held: Record<string, { resolve: (value: unknown) => void; reject: (cause: unknown) => void }> = {}
    let mainReads = 0
    let releaseMove: ((value: unknown) => void) | undefined
    serveChat({
      "session.methods": () => ({ methods: [...SESSION_METHODS, "session.goal.get"].map(name => ({ name })) }),
      "session.goal.set": () => ({ reply: {} }),
      "session.goal.get": (params) => {
        if (params.branchId === "worker") return new Promise<unknown>((resolve, reject) => { held.worker = { resolve, reject } })
        mainReads += 1
        return mainReads === 1
          ? { branchId: params.branchId, through: 5, goal: null }
          : new Promise<unknown>((resolve, reject) => { held.main = { resolve, reject } })
      },
      "session.branch_set_default": (params) => new Promise<unknown>((resolve) => { releaseMove = () => resolve({ defaultBranchId: params.branchId }) }),
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    const written = chat.writeGoal("s-1", "set", "root work", "main").catch((cause: unknown) => cause)
    await vi.waitFor(() => expect(held.main !== undefined).toBe(true))
    const moved = chat.setDefaultBranch("s-1", "worker")
    await vi.waitFor(() => expect(releaseMove !== undefined).toBe(true))
    // The outgoing line's goal read fails before the move's reply, while that
    // line is still the centre, so the failure is published to the page.
    held.main!.reject(new Error("the goal read failed"))
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("failed"))
    expect(await written).toBeInstanceOf(Error)

    releaseMove!({ defaultBranchId: "worker" })
    await vi.waitFor(() => expect(held.worker !== undefined).toBe(true))
    held.worker!.resolve({ branchId: "worker", through: 5, goal: { objective: "worker work", status: { kind: "active" }, evaluator: false } })
    await moved

    const view = chat.views["s-1"]!
    expect(view.defaultBranchId).toBe("worker")
    expect(view.status).toBe("ready")
    expect(view.error).toBe("")
    expect(view.goal?.objective).toBe("worker work")
  })

  it("publishes a model update only to the line that issued it", async () => {
    const pinia = stores(LINE_FEATURES, null)
    const held: { resolve?: (value: unknown) => void } = {}
    const calls = serveChat({
      "session.model.update": () => new Promise<unknown>(resolve => { held.resolve = resolve }),
    })
    const chat = useChatStore(pinia)
    chat.open("s-1")
    await vi.waitFor(() => expect(chat.views["s-1"]?.status).toBe("ready"))

    const choosing = chat.setModel("s-1", { providerId: "fixture", modelId: "picked" })
    await vi.waitFor(() => expect(held.resolve).toBeDefined())
    expect(calls.find(call => call.method === "session.model.update")?.params.branchId).toBe("main")
    await chat.setDefaultBranch("s-1", "worker")
    expect(chat.views["s-1"]!.model).toEqual({ providerId: "fixture", modelId: "worker-model" })

    // The reply reaches the line that asked for it after the centre moved.
    held.resolve!({ model: { providerId: "fixture", modelId: "picked" }, outcome: "updated" })
    await choosing
    expect(chat.views["s-1"]!.model).toEqual({ providerId: "fixture", modelId: "worker-model" })
    expect(chat.views["s-1"]!.defaultBranchId).toBe("worker")
  })
})
