import { describe, expect, it } from "vitest"
import {
  buildIsolationDocument,
  isolationModeOptions,
  readApprovalReviewSettings,
  readExecutionSettings,
  readSandboxBackend,
  readWorkspaceGrants,
} from "../rpc/general-settings"

describe("permissions settings isolation", () => {
  it("preserves execution.strict and execution.env across save and reset", () => {
    const execution = readExecutionSettings({
      revision: "r1",
      document: {
        sandbox: false,
        network: false,
        strict: true,
        env: ["DIM_OPTIN_VAR", "SECOND_OPTIN_VAR"],
      },
    })
    expect(execution.strict).toBe(true)
    expect(execution.env).toEqual(["DIM_OPTIN_VAR", "SECOND_OPTIN_VAR"])

    expect(
      buildIsolationDocument(execution, { sandbox: true, network: false }, false),
    ).toEqual({
      sandbox: true,
      network: false,
      strict: true,
      env: ["DIM_OPTIN_VAR", "SECOND_OPTIN_VAR"],
    })

    expect(
      buildIsolationDocument(execution, { sandbox: false, network: false }, true),
    ).toEqual({
      sandbox: true,
      network: true,
      strict: true,
      env: ["DIM_OPTIN_VAR", "SECOND_OPTIN_VAR"],
    })
  })

  it("omits strict and env when unset or default", () => {
    const execution = readExecutionSettings({
      revision: "r1",
      document: { sandbox: false, network: false },
    })
    expect(execution.strict).toBeUndefined()
    expect(execution.env).toBeUndefined()
    expect(
      buildIsolationDocument(execution, { sandbox: true, network: false }, false),
    ).toEqual({ sandbox: true, network: false })
  })

  it("reads workspace grants list replies", () => {
    expect(readWorkspaceGrants({
      grants: [
        { workspaceRoot: "/work/repo", path: "/data/cache", kind: "dir", mode: "write" },
      ],
    })).toEqual([
      { workspaceRoot: "/work/repo", path: "/data/cache", kind: "dir", mode: "write" },
    ])
  })

  it("reads auto-review model and optional fast approval decision model settings", () => {
    expect(readApprovalReviewSettings({
      revision: "rev-0",
      document: {},
    })).toEqual({ revision: "rev-0" })

    expect(readApprovalReviewSettings({
      revision: "rev-1",
      document: {
        model: { providerId: "openai", modelId: "gpt-4o-mini" },
        decisionModel: { providerId: "jev", modelId: "jev-fast" },
      },
    })).toEqual({
      revision: "rev-1",
      model: { providerId: "openai", modelId: "gpt-4o-mini" },
      decisionModel: { providerId: "jev", modelId: "jev-fast" },
    })
  })

  it("preserves writeOnly sandbox backend state and avoids offering offline execution", () => {
    const en = (english: string) => english
    const writeOnly = readSandboxBackend({
      available: true,
      writeOnly: true,
      reason: "write isolation only",
    })
    expect(writeOnly).toEqual({
      available: true,
      writeOnly: true,
      reason: "write isolation only",
    })
    expect(readSandboxBackend({ available: true })).toEqual({
      available: true,
      writeOnly: false,
    })
    expect(readSandboxBackend({ available: false, reason: "no backend" })).toEqual({
      available: false,
      reason: "no backend",
    })

    const normalOptions = isolationModeOptions(
      writeOnly,
      { sandbox: true, network: true },
      { sandbox: true, network: true },
      en,
    )
    expect(normalOptions.map((item) => item.value)).toEqual(["off", "network"])
    expect(normalOptions.find((item) => item.value === "network")?.label).toContain("reads not masked")

    const savedOfflineOptions = isolationModeOptions(
      writeOnly,
      { sandbox: true, network: false },
      { sandbox: true, network: false },
      en,
    )
    expect(savedOfflineOptions.map((item) => item.value)).toEqual(["off", "isolated", "network"])
    expect(savedOfflineOptions.find((item) => item.value === "isolated")?.label).toContain("refuses commands")
  })
})
