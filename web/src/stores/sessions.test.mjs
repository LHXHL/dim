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
const { ConnectionLost, RpcError } = await server.ssrLoadModule("/src/rpc/client.ts")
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

test("sessions.create provisions draft E2B sandboxes preserving remoteRoot and cleans up on definite rejection", async () => {
  setActivePinia(createPinia())
  globalThis.localStorage = { getItem: () => null }
  const connection = useConnectionStore()
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: [
      "session.create.envs",
      "environments.e2b.connect",
      "environments.e2b.disconnect",
      "environments.list",
    ],
  }
  const calls = []
  let createError = null
  let connectError = null
  connection.client.call = async (method, params, read, timeoutMs) => {
    calls.push({ method, params, timeoutMs })
    if (method === "environments.e2b.connect") {
      if (connectError) throw connectError
      return read({
        status: { target: params.name, sandboxId: "sbx-1", template: "base", remoteRoot: "/srv/sandbox" },
        environment: { target: params.name, online: true, services: ["fsHost", "hostPlatform"] },
      })
    }
    if (method === "environments.e2b.disconnect") {
      return read({ disconnected: true })
    }
    if (method === "session.create") {
      if (createError) throw createError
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
  const connectCall = calls.find((c) => c.method === "environments.e2b.connect")
  assert.equal(connectCall.timeoutMs, E2B_CONNECT_TIMEOUT_MS)
  const createCall = calls.find((c) => c.method === "session.create")
  assert.equal(createCall.timeoutMs, E2B_CONNECT_TIMEOUT_MS)
  assert.deepEqual(createCall.params.envs, [
    { target: "worker-a" },
    { target: "e2b-draft1", cwd: "/srv/sandbox", owner: true },
  ])
  assert.equal(createCall.params.defaultEnv, "e2b-draft1")

  calls.length = 0
  createError = new RpcError(-32602, "bad params")
  await assert.rejects(
    () => sessions.create("/work", undefined, {
      envs: [{ target: "e2b-draft2", owner: true, provisionE2b: true }],
      defaultEnv: "e2b-draft2",
    }),
    /bad params/,
  )
  assert.ok(
    calls.some((c) => c.method === "environments.e2b.disconnect" && c.params.name === "e2b-draft2"),
    "definite session.create rejection must disconnect newly provisioned E2B",
  )

  calls.length = 0
  createError = new Error("transport dropped")
  await assert.rejects(
    () => sessions.create("/work", undefined, {
      envs: [{ target: "e2b-draft3", owner: true, provisionE2b: true }],
      defaultEnv: "e2b-draft3",
    }),
    /transport dropped/,
  )
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.disconnect"),
    "uncertain transport failure must not blindly delete potentially owned sandbox",
  )

  calls.length = 0
  createError = null
  connectError = new Error("environments.e2b.connect timed out; the outcome is unknown")
  await assert.rejects(
    () => sessions.create("/work", undefined, {
      envs: [{ target: "e2b-draft4", owner: true, provisionE2b: true }],
      defaultEnv: "e2b-draft4",
    }),
    /timed out/,
  )
  assert.ok(
    calls.some((c) => c.method === "environments.e2b.disconnect" && c.params.name === "e2b-draft4"),
    "uncertain connect timeout must cancel/disconnect the pre-mount target",
  )
})

test("sessions.create retains pre-send provisioned E2B across disconnect for retry or abandonment", async () => {
  setActivePinia(createPinia())
  globalThis.localStorage = { getItem: () => null }
  const connection = useConnectionStore()
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: [
      "session.create.envs",
      "environments.e2b.connect",
      "environments.e2b.disconnect",
      "environments.list",
    ],
  }
  const connectedOnServer = new Set()
  const calls = []
  let offline = false
  let dropOnTarget = "e2b-b"
  let createPreSendDrop = false
  let createInFlightDrop = false
  connection.client.call = async (method, params, read, timeoutMs) => {
    calls.push({ method, params, timeoutMs })
    if (offline) throw new ConnectionLost("Not connected", true)
    if (method === "environments.list") {
      return read({
        environments: Array.from(connectedOnServer).map((target) => ({
          target,
          online: true,
          services: ["fsHost", "hostPlatform"],
        })),
      })
    }
    if (method === "environments.e2b.connect") {
      if (params.name === dropOnTarget) {
        offline = true
        throw new ConnectionLost("Connection closed", false)
      }
      if (connectedOnServer.has(params.name)) {
        throw new RpcError(-32000, `AlreadyConnected: ${params.name}`, "already_connected")
      }
      connectedOnServer.add(params.name)
      return read({
        status: { target: params.name, sandboxId: `sbx-${params.name}`, template: "base", remoteRoot: `/srv/${params.name}` },
        environment: { target: params.name, online: true, services: ["fsHost", "hostPlatform"] },
      })
    }
    if (method === "environments.e2b.disconnect") {
      connectedOnServer.delete(params.name)
      return read({ disconnected: true })
    }
    if (method === "session.create") {
      if (createPreSendDrop) throw new ConnectionLost("Not connected", true)
      if (createInFlightDrop) throw new ConnectionLost("Connection closed", false)
      return read({ sessionId: "s-retried", model: { providerId: "test", modelId: "model" }, sequence: 0 })
    }
    if (method === "session.summaries") return read([])
    throw new Error(`unexpected ${method}`)
  }

  const sessions = useSessionsStore()
  const draft = {
    envs: [
      { target: "e2b-a", owner: true, provisionE2b: true },
      { target: "e2b-b", owner: true, provisionE2b: true },
    ],
    defaultEnv: "e2b-b",
  }

  await assert.rejects(() => sessions.create("/work", undefined, draft), /Connection closed/)
  assert.ok(connectedOnServer.has("e2b-a"), "first sandbox remains mounted on server")

  offline = false
  dropOnTarget = null
  calls.length = 0
  const retriedId = await sessions.create("/work", undefined, draft)
  assert.equal(retriedId, "s-retried")
  assert.ok(
    calls.some((c) => c.method === "environments.e2b.disconnect" && c.params.name === "e2b-b"),
    "uncertain interrupted B must be cleaned up before retrying B",
  )
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.connect" && c.params.name === "e2b-a"),
    "already-connected A must be reused instead of hitting AlreadyConnected",
  )
  const retryCreate = calls.find((c) => c.method === "session.create")
  assert.deepEqual(retryCreate.params.envs, [
    { target: "e2b-a", cwd: "/srv/e2b-a", owner: true },
    { target: "e2b-b", cwd: "/srv/e2b-b", owner: true },
  ])

  connectedOnServer.clear()
  calls.length = 0
  dropOnTarget = "e2b-d"
  const abandonedDraft = {
    envs: [
      { target: "e2b-c", owner: true, provisionE2b: true },
      { target: "e2b-d", owner: true, provisionE2b: true },
    ],
    defaultEnv: "e2b-c",
  }
  await assert.rejects(() => sessions.create("/work", undefined, abandonedDraft), /Connection closed/)
  assert.ok(connectedOnServer.has("e2b-c"))
  await sessions.releaseDraftE2b(["e2b-c", "e2b-d"])
  offline = false
  dropOnTarget = null
  await sessions.flushPendingE2bCleanups()
  assert.equal(connectedOnServer.size, 0, "abandonment after disconnect must release all unowned sandboxes on reconnect")

  connectedOnServer.clear()
  calls.length = 0
  createPreSendDrop = true
  const preSendDraft = {
    envs: [{ target: "e2b-e", owner: true, provisionE2b: true }],
    defaultEnv: "e2b-e",
  }
  await assert.rejects(() => sessions.create("/work", undefined, preSendDraft), /Not connected/)
  assert.ok(connectedOnServer.has("e2b-e"))
  createPreSendDrop = false
  calls.length = 0
  await sessions.create("/work", undefined, preSendDraft)
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.connect" && c.params.name === "e2b-e"),
    "pre-send session.create failure must reuse the retained sandbox on retry",
  )

  connectedOnServer.clear()
  calls.length = 0
  createInFlightDrop = true
  const inFlightDraft = {
    envs: [{ target: "e2b-f", owner: true, provisionE2b: true }],
    defaultEnv: "e2b-f",
  }
  await assert.rejects(() => sessions.create("/work", undefined, inFlightDraft), /Connection closed/)
  await sessions.releaseDraftE2b(["e2b-f"])
  await sessions.flushPendingE2bCleanups()
  assert.ok(
    connectedOnServer.has("e2b-f"),
    "in-flight session.create drop must keep possibly committed sandbox intact",
  )
})

test("chat.allowForSession blocks remote approvals and connectAndAttachE2b passes ownerSession and cleans up on attach failure", async () => {
  setActivePinia(createPinia())
  const connection = useConnectionStore()
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: [
      "session.create.envs",
      "environments.e2b.connect",
      "environments.e2b.disconnect",
      "environments.list",
    ],
  }
  const calls = []
  let connectError = null
  let attachError = new RpcError(-32000, "attach refused")
  let attachedTargets = []
  connection.client.call = async (method, params, read, timeoutMs) => {
    calls.push({ method, params, timeoutMs })
    if (method === "environments.e2b.connect") {
      if (connectError) throw connectError
      return read({
        status: {
          target: params.name,
          sandboxId: "sbx-2",
          template: "base",
          remoteRoot: "/srv/e2b",
          ownerSession: params.ownerSession,
        },
        environment: { target: params.name, online: true, services: ["fsHost", "hostPlatform"] },
      })
    }
    if (method === "session.env.attach") {
      throw attachError
    }
    if (method === "session.env.get") {
      return read({
        envs: [
          { target: "local", cwd: "/work", online: true },
          ...attachedTargets.map((target) => ({ target, cwd: "/srv/e2b", online: true })),
        ],
        defaultEnv: attachedTargets[0] ?? "local",
        version: 1,
      })
    }
    if (method === "environments.e2b.disconnect") {
      return read({ disconnected: true })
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

  await assert.rejects(() => chat.connectAndAttachE2b("s1", true), /attach refused/)
  const connectCall = calls.find((c) => c.method === "environments.e2b.connect")
  assert.equal(connectCall.timeoutMs, E2B_CONNECT_TIMEOUT_MS)
  assert.equal(connectCall.params.ownerSession, "s1")
  const attachCall = calls.find((c) => c.method === "session.env.attach")
  assert.equal(attachCall.params.cwd, "/srv/e2b")
  assert.ok(
    calls.some((c) => c.method === "environments.e2b.disconnect" && c.params.name === connectCall.params.name),
    "definite attach rejection must disconnect E2B sandbox",
  )

  calls.length = 0
  attachError = new RpcError(-32000, "interrupted", "operation_interrupted")
  const previousCall = connection.client.call
  connection.client.call = async (method, params, read, timeoutMs) => {
    if (method === "session.env.attach") attachedTargets = [params.target]
    return previousCall(method, params, read, timeoutMs)
  }
  await assert.rejects(() => chat.connectAndAttachE2b("s1", true), /interrupted/)
  assert.ok(
    calls.some((c) => c.method === "session.env.get" && c.params.sessionId === "s1"),
    "operation_interrupted on attach must reconcile membership via session.env.get",
  )
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.disconnect"),
    "committed attach interrupted later must NOT disconnect the attached sandbox",
  )

  calls.length = 0
  attachedTargets = []
  connection.client.call = previousCall
  await assert.rejects(() => chat.connectAndAttachE2b("s1", true), /interrupted/)
  const uncommittedConnect = calls.find((c) => c.method === "environments.e2b.connect")
  assert.ok(
    calls.some((c) => c.method === "environments.e2b.disconnect" && c.params.name === uncommittedConnect.params.name),
    "uncommitted attach after operation_interrupted must disconnect the orphaned sandbox",
  )

  calls.length = 0
  attachedTargets = []
  attachError = new Error("session.env.attach timed out; the outcome is unknown")
  connection.client.call = previousCall
  await assert.rejects(() => chat.connectAndAttachE2b("s1", true), /timed out/)
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.disconnect"),
    "client-side attach timeout must not race server mutation gate with premature disconnect",
  )

  calls.length = 0
  connectError = new Error("environments.e2b.connect timed out; the outcome is unknown")
  await assert.rejects(() => chat.connectAndAttachE2b("s1", true), /timed out/)
  const timedOutConnect = calls.find((c) => c.method === "environments.e2b.connect")
  assert.ok(
    calls.some((c) => c.method === "environments.e2b.disconnect" && c.params.name === timedOutConnect.params.name),
    "uncertain connect timeout in chat must cancel/disconnect the pre-mount target",
  )
})

test("releaseDraftE2b coordinates with in-flight session.create and late connect responses", async () => {
  setActivePinia(createPinia())
  globalThis.localStorage = { getItem: () => null }
  const connection = useConnectionStore()
  connection.hello = {
    serverVersion: "test",
    protocolVersion: 4,
    features: [
      "session.create.envs",
      "environments.e2b.connect",
      "environments.e2b.disconnect",
      "environments.list",
    ],
  }

  const connectedOnServer = new Set()
  const calls = []
  let createGate = null
  let connectGate = null
  let createOutcome = () => ({ sessionId: "s-committed", model: { providerId: "test", modelId: "model" }, sequence: 0 })

  connection.client.call = async (method, params, read, timeoutMs) => {
    calls.push({ method, params, timeoutMs })
    if (method === "environments.e2b.connect") {
      if (connectGate && params.name === connectGate.target) {
        await connectGate.promise
      }
      connectedOnServer.add(params.name)
      return read({
        status: { target: params.name, sandboxId: `sbx-${params.name}`, template: "base", remoteRoot: `/srv/${params.name}` },
        environment: { target: params.name, online: true, services: ["fsHost", "hostPlatform"] },
      })
    }
    if (method === "environments.e2b.disconnect") {
      connectedOnServer.delete(params.name)
      return read({ disconnected: true })
    }
    if (method === "environments.list") {
      return read({
        environments: Array.from(connectedOnServer).map((target) => ({
          target,
          online: true,
          services: ["fsHost", "hostPlatform"],
        })),
      })
    }
    if (method === "session.create") {
      if (createGate) {
        createGate.entered()
        await createGate.promise
      }
      const outcome = createOutcome()
      if (outcome instanceof Error) throw outcome
      return read(outcome)
    }
    if (method === "session.summaries") return read([])
    throw new Error(`unexpected ${method}`)
  }

  const sessions = useSessionsStore()

  let enteredCreate
  let releaseCreate
  const createEntered = new Promise((resolve) => { enteredCreate = resolve })
  createGate = {
    entered: enteredCreate,
    promise: new Promise((resolve) => { releaseCreate = resolve }),
  }
  const commitPromise = sessions.create("/work", undefined, {
    envs: [{ target: "e2b-nav-commit", owner: true, provisionE2b: true }],
    defaultEnv: "e2b-nav-commit",
  })
  await createEntered
  await sessions.releaseDraftE2b(["e2b-nav-commit"])
  releaseCreate()
  assert.equal(await commitPromise, "s-committed")
  await sessions.releaseDraftE2b(["e2b-nav-commit"])
  assert.ok(
    connectedOnServer.has("e2b-nav-commit"),
    "navigating away during or right after session.create must not disconnect committed sandbox",
  )
  assert.ok(
    !calls.some((c) => c.method === "environments.e2b.disconnect"),
    "no disconnect RPC should be sent for an in-flight or committed session.create",
  )

  connectedOnServer.clear()
  calls.length = 0
  const preSendEntered = new Promise((resolve) => { enteredCreate = resolve })
  createGate = {
    entered: enteredCreate,
    promise: new Promise((resolve) => { releaseCreate = resolve }),
  }
  createOutcome = () => new ConnectionLost("Not connected", true)
  const preSendPromise = sessions.create("/work", undefined, {
    envs: [{ target: "e2b-nav-presend", owner: true, provisionE2b: true }],
    defaultEnv: "e2b-nav-presend",
  })
  await preSendEntered
  await sessions.releaseDraftE2b(["e2b-nav-presend"])
  assert.ok(connectedOnServer.has("e2b-nav-presend"), "must wait for session.create outcome before releasing")
  releaseCreate()
  await assert.rejects(() => preSendPromise, /Not connected/)
  assert.equal(
    connectedOnServer.size,
    0,
    "abandoned launch that failed pre-send must disconnect instead of retaining an orphaned draft",
  )

  connectedOnServer.clear()
  calls.length = 0
  createGate = null
  createOutcome = () => ({ sessionId: "s-unexpected", model: { providerId: "test", modelId: "model" }, sequence: 0 })
  let releaseLateConnect
  const connectEntered = new Promise((resolve) => {
    const baseCall = connection.client.call
    connection.client.call = async (method, params, read, timeoutMs) => {
      if (method === "environments.e2b.connect" && params.name === "e2b-late-b") resolve()
      return baseCall(method, params, read, timeoutMs)
    }
  })
  connectGate = {
    target: "e2b-late-b",
    promise: new Promise((resolve) => { releaseLateConnect = resolve }),
  }
  const lateLaunch = sessions.create("/work", undefined, {
    envs: [
      { target: "e2b-late-a", owner: true, provisionE2b: true },
      { target: "e2b-late-b", owner: true, provisionE2b: true },
    ],
    defaultEnv: "e2b-late-b",
  })
  await connectEntered
  assert.ok(connectedOnServer.has("e2b-late-a"))
  await sessions.releaseDraftE2b(["e2b-late-a", "e2b-late-b"])
  assert.ok(!connectedOnServer.has("e2b-late-a"), "already-connected A must be disconnected on navigation")
  releaseLateConnect()
  await assert.rejects(() => lateLaunch, /cancelled/)
  assert.equal(
    connectedOnServer.size,
    0,
    "late connect resolution after abandonment must be immediately disconnected",
  )
  assert.ok(
    !calls.some((c) => c.method === "session.create"),
    "abandoned provisioning must never call session.create",
  )
})
