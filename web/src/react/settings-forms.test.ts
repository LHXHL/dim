import React, { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { expect, test, vi } from "vitest"
import { blankMcpDraft } from "../features/settings/mcp-form"
import { McpEditor } from "./mcp-editor"
import { PermissionsSettings } from "./permissions-settings"
import { ScheduledSettings } from "./scheduled-settings"
import { connection } from "./stores"

vi.hoisted(() => vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} })))
vi.mock("#workspace-store", () => import("./define-store"))
vi.mock("#workspace-i18n", () => import("./i18n"))

const scrollIntoView = HTMLElement.prototype.scrollIntoView
const text = (en: string) => en

async function mount(element: React.ReactElement) {
  vi.stubGlobal("React", React)
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true)
  HTMLElement.prototype.scrollIntoView = () => {}
  const host = document.body.appendChild(document.createElement("div"))
  const root = createRoot(host)
  await act(async () => root.render(element))
  return {
    host,
    unmount: async () => {
      await act(async () => root.unmount())
      host.remove()
      vi.restoreAllMocks()
      vi.unstubAllGlobals()
      HTMLElement.prototype.scrollIntoView = scrollIntoView
    },
  }
}

const button = (host: HTMLElement, label: string) => [...host.querySelectorAll("button")].find((el) => el.textContent?.includes(label))!

test("a new deny rule saves without asking about widening, and Off leaves nothing to reset", async () => {
  connection.phase = "connected"
  vi.spyOn(connection, "supports").mockImplementation((method) =>
    ["permission.rules", "permission.set_rules", "settings.read", "settings.update", "host.execution.backend"].includes(method))
  const saved: unknown[] = []
  vi.spyOn(connection.client, "call").mockImplementation(async (method, params, read) => {
    if (method === "permission.rules") return read({ revision: "4", commandRules: [{ command: "git status", match: "exact", decision: "allow" }] })
    if (method === "settings.read") return read({ revision: "2", document: { sandbox: false, network: false } })
    if (method === "host.execution.backend") return read({ available: true })
    expect(method).toBe("permission.set_rules")
    saved.push(params)
    return read({ revision: "5" })
  })
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(true)
  const page = await mount(createElement(PermissionsSettings, { text, onDirty: vi.fn() }))
  try {
    expect(button(page.host, "Reset to default").hasAttribute("disabled")).toBe(true)
    await act(async () => button(page.host, "Add rule").click())
    const fields = [...page.host.querySelectorAll<HTMLInputElement>(".rw-permission-rule input")]
    const last = fields.at(-1)!
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(last, "git push")
      last.dispatchEvent(new Event("input", { bubbles: true }))
    })
    await act(async () => button(page.host, "Save rules").click())
    expect(confirm).not.toHaveBeenCalled()
    expect(saved).toHaveLength(1)
  } finally {
    await page.unmount()
  }
})

test("cancelling a stored field's change keeps the field instead of dropping it", async () => {
  const update = vi.fn()
  const page = await mount(createElement(McpEditor, {
    draft: { ...blankMcpDraft(), secrets: [{ name: "TOKEN", action: "set", value: "", stored: true }] },
    editing: true, dirty: true, workspace: "/work", enabled: true,
    canTest: true, canSave: true, text, update, save: vi.fn(), test: vi.fn(), cancel: vi.fn(),
  }))
  try {
    await act(async () => button(page.host, "Cancel field change").click())
    expect(update).toHaveBeenCalledWith({ secrets: [expect.objectContaining({ name: "TOKEN", action: "keep", value: "" })] })
  } finally {
    await page.unmount()
  }
})

test("Run now warns about requested full access before dispatching a scheduled task", async () => {
  connection.phase = "connected"
  vi.spyOn(connection, "supports").mockImplementation((method) => ["schedule.list", "schedule.run_now"].includes(method))
  const jobs = [
    { id: "backup", name: "Backup", cwd: "/archives", policy: "full-access" },
    { id: "report", name: "Report", cwd: "/reports", policy: "workspace-write" },
  ].map(({ id, name, cwd, policy }) => ({
    id, name, prompt: name, schedule: { every_minutes: 5 }, enabled: false, revision: 1, created_by: "user",
    target: { kind: "launch", cwd, policy, max_run_minutes: 60 },
  }))
  const call = vi.spyOn(connection.client, "call").mockImplementation(async (method, _params, read) => {
    if (method === "schedule.list") return read({ jobs })
    expect(method).toBe("schedule.run_now")
    return read({ run_id: "run-1", job_id: "backup", state: "accepted", created_at: "2026-12-02T12:00:00Z" })
  })
  const confirm = vi.spyOn(window, "confirm").mockReturnValue(false)
  const page = await mount(createElement(ScheduledSettings, {
    page: { kind: "list" }, text, open: vi.fn(), openSession: vi.fn(), onDirty: vi.fn(),
  }))
  try {
    const run = (name: string) => act(async () => {
      const card = button(page.host, name).closest("section")!
      button(card, "Run now").click()
    })
    await run("Backup")
    await run("Report")
    expect(confirm.mock.calls.flat()).toEqual([
      expect.stringMatching(/Backup.*\/archives.*current enablement\.\s+This task requests full access on the host\./),
      expect.stringMatching(/^Run “Report” now\?.*\/reports.*current enablement\.$/),
    ])
    expect(call.mock.calls.map(([method]) => method)).toEqual(["schedule.list"])

    confirm.mockReturnValueOnce(true)
    await run("Backup")
    expect(call.mock.calls.filter(([method]) => method === "schedule.run_now").map(([, params]) => params))
      .toEqual([{ job_id: "backup" }])
  } finally {
    await page.unmount()
  }
})
