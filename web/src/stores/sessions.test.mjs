import assert from "node:assert/strict"
import { fileURLToPath } from "node:url"
import { after, test } from "node:test"
import { createPinia, setActivePinia } from "pinia"
import { createServer } from "vite"

const server = await createServer({
  root: fileURLToPath(new URL("../../", import.meta.url)),
  configFile: false,
  server: { middlewareMode: true, ws: false },
  appType: "custom",
})
after(() => server.close())
const { useSessionsStore } = await server.ssrLoadModule("/src/stores/sessions.ts")
const { useConnectionStore } = await server.ssrLoadModule("/src/stores/connection.ts")
const { useChatStore } = await server.ssrLoadModule("/src/stores/chat.ts")
const { E2B_CONNECT_TIMEOUT_MS } = await server.ssrLoadModule("/src/rpc/environments.ts")

test("the sidebar omits internal sessions while known children retain their identity and parent", async () => {
  setActivePinia(createPinia())
  const base = {
    cwd: "/work",
    title: null,
    titleSource: null,
    titleRevision: 0,
    model: { providerId: "test", modelId: "model" },
    createdAt: 1,
    updatedAt: 1,
    running: false,
    sequence: 0,
  }
  useConnectionStore().client.call = async (method, params, read) => {
    assert.equal(method, "session.summaries")
    assert.deepEqual(params, {})
    return read([
      { ...base, sessionId: "parent", origin: "unknown" },
      { ...base, sessionId: "child", origin: "internal", parentSessionId: "parent" },
      { ...base, sessionId: "orphan", cwd: "/other", origin: "internal" },
      { ...base, sessionId: "acp", origin: "acp" },
      { ...base, sessionId: "older-daemon" },
    ])
  }
  const sessions = useSessionsStore()
  await sessions.refresh()
  assert.deepEqual(sessions.workspaces.map((workspace) => [workspace.cwd, workspace.sessions.map((session) => session.sessionId)]), [
    ["/work", ["parent", "acp", "older-daemon"]],
  ])
  assert.equal(sessions.byId.get("child").parentSessionId, "parent")
  assert.ok(sessions.byId.has("orphan"))
})

test("sessions.create delegates E2B provisioning to server-side session.create in a single RPC", async () => {
  setActivePinia(createPinia())
  globalThis.localStorage = { getItem: () => null }
  const connection = useConnectionStore()
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: [
      "session.create.envs",
      "session.env.provision.e2b",
    ],
  }
  const calls = []
  connection.client.call = async (method, params, read, timeoutMs) => {
    calls.push({ method, params, timeoutMs })
    if (method === "session.create") {
      return read({ sessionId: "s-new", model: { providerId: "test", modelId: "model" }, sequence: 0 })
    }
    if (method === "session.summaries") return read([])
    throw new Error(`unexpected ${method}`)
  }

  const sessions = useSessionsStore()
  const id = await sessions.create("/work", undefined, {
    envs: [
      { target: "worker-a" },
      { target: "e2b-draft1", owner: true, provisionE2b: true },
    ],
    defaultEnv: "e2b-draft1",
  })
  assert.equal(id, "s-new")
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.connect" || c.method === "environments.e2b.disconnect"),
    "client must not run two-phase E2B connect/disconnect during session.create",
  )
  const createCall = calls.find((c) => c.method === "session.create")
  assert.equal(createCall.timeoutMs, E2B_CONNECT_TIMEOUT_MS)
  assert.deepEqual(createCall.params.envs, [
    { target: "worker-a" },
    { target: "e2b-draft1", owner: true, provision: "e2b" },
  ])
  assert.equal(createCall.params.defaultEnv, "e2b-draft1")

  calls.length = 0
  await sessions.create("/work", undefined, {
    envs: [{ target: "local", cwd: "/work" }],
    defaultEnv: "local",
  })
  const localCreate = calls.find((c) => c.method === "session.create")
  assert.equal(localCreate.timeoutMs, undefined)

  calls.length = 0
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: ["session.create.envs"],
  }
  await assert.rejects(
    () => sessions.create("/work", undefined, {
      envs: [{ target: "e2b-old-daemon", owner: true, provisionE2b: true }],
      defaultEnv: "e2b-old-daemon",
    }),
    /upgrade the daemon/,
  )
  assert.equal(calls.length, 0)
})

test("chat.allowForSession blocks remote approvals and connectAndAttachE2b delegates provisioning to session.env.attach", async () => {
  setActivePinia(createPinia())
  const connection = useConnectionStore()
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: [
      "session.create.envs",
      "session.env.provision.e2b",
    ],
  }
  const calls = []
  connection.client.call = async (method, params, read, timeoutMs) => {
    calls.push({ method, params, timeoutMs })
    if (method === "approval.respond") {
      return read({ ok: true })
    }
    if (method === "session.env.attach") {
      return read({
        envs: [
          { target: "local", cwd: "/work", online: true },
          { target: "e2b-server1", cwd: "/srv/e2b", online: true },
        ],
        defaultEnv: "e2b-server1",
        version: 2,
      })
    }
    throw new Error(`unexpected ${method}`)
  }

  const chat = useChatStore()
  await assert.rejects(
    () => chat.allowForSession("s1", {
      requestId: "r1",
      branchId: "main",
      reason: "outside",
      env: "e2b-1",
      call: { name: "write", input: { path: "/tmp/x" } },
    }),
    /verified local/,
  )
  assert.equal(calls.length, 0)

  await chat.allowForSession("s1", {
    requestId: "r2",
    branchId: "main",
    reason: "outside",
    env: "local",
    call: { name: "write", input: { path: "/tmp/x" } },
  })
  assert.equal(calls.length, 1)
  assert.equal(calls[0].method, "approval.respond")
  assert.deepEqual(calls[0].params, {
    sessionId: "s1",
    branchId: "main",
    requestId: "r2",
    decision: "allow",
    grantScope: "session",
  })
  calls.length = 0

  const attached = await chat.connectAndAttachE2b("s1", true)
  assert.equal(attached.defaultEnv, "e2b-server1")
  assert.equal(calls.length, 1)
  assert.equal(calls[0].method, "session.env.attach")
  assert.equal(calls[0].timeoutMs, E2B_CONNECT_TIMEOUT_MS)
  assert.deepEqual(calls[0].params, {
    sessionId: "s1",
    provision: "e2b",
    makeDefault: true,
    owner: true,
  })

  calls.length = 0
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: ["session.create.envs"],
  }
  await assert.rejects(() => chat.connectAndAttachE2b("s1", true), /upgrade the daemon/)
  assert.equal(calls.length, 0)
})
