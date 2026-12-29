import type { ContextUsage, TimelinePage, HistoryQuery, SubmitResult, StopResult, StateNotice, SubmitInput } from "./client-protocol.js"
import type { ResourceRef } from "./branch-services.js"
export type { ResourceRef } from "./branch-services.js"
export type { ContextUsage, TimelinePage, HistoryQuery, SubmitResult, StopResult, StateNotice, SubmitInput, UserInput } from "./client-protocol.js"

export type Dispose = () => void
export type PanelPlacement = "session-panel"
export type PanelCapability =
  | "session.state"
  | "session.history"
  | "session.submit"
  | "session.stop"
  | "session.context.usage"
  | "resources"
export interface PanelError extends Error {
  readonly name: "PanelError"
  readonly code: "binding_closed" | "invalid_binding" | "missing_capability"
}
export type PanelActivity = {
  readonly branch: Readonly<Pick<StateNotice, "running" | "stopping">>
  readonly sessionRunning: boolean
}
export interface PanelEnvironment {
  readonly sessionId: string
  readonly branchId: string
  readonly theme: "light" | "dark"
  readonly locale: string
}
export interface PanelContext<Services = PanelServices, Methods = Record<string, (input: Record<string, unknown>) => Promise<unknown>>> {
  readonly signal: AbortSignal
  readonly environment: PanelEnvironment
  observeEnvironment(listener: (value: PanelEnvironment) => void): Dispose
  readonly services: Services
  readonly methods: Methods
}
export interface PanelModule<Services = PanelServices, Methods = Record<string, (input: Record<string, unknown>) => Promise<unknown>>> {
  mount(root: ShadowRoot, context: PanelContext<Services, Methods>): Dispose
}
export interface PanelServices {
  session?: {
    state?: { observe(listener: (value: PanelActivity) => void): Dispose }
    history?: { read(query: HistoryQuery): Promise<TimelinePage> }
    submit?: (input: SubmitInput) => Promise<SubmitResult>
    stop?: () => Promise<StopResult>
    context?: { usage(): Promise<ContextUsage> }
  }
  resources?: { url(reference: ResourceRef): string }
}
export type PanelDeclaration = {
  id: string
  title: { default: string; translations?: Record<string, string> }
  icon?: string
  entry: string
  placement: PanelPlacement
  requires: PanelCapability[]
  methods: Array<{ name: string; scope: "session" | "branch" }>
}
export type UiExtension = { pluginName: string; generation: string; panels: PanelDeclaration[] }
export type ExtensionDirectory = {
  revision: number
  extensions: UiExtension[]
  errors: Array<{ pluginName: string; message: string }>
}
