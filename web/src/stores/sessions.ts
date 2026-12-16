import { computed, ref } from "@vue/reactivity"
import { defineStore } from "#workspace-store"
import { ConnectionLost } from "../rpc/client"
import {
  E2B_CONNECT_TIMEOUT_MS,
  isDefiniteRpcRejection,
  readE2bConnect,
  readE2bDisconnect,
  readEnvironmentsList,
} from "../rpc/environments"
import { readCreate, readSummaries } from "../rpc/read"
import type { ModelId, SessionSummary, SessionTitle } from "../rpc/protocol"
import { useConnectionStore } from "./connection"

export type CreateSessionEnv = {
  target: string
  cwd?: string
  owner?: boolean
  provisionE2b?: boolean
}

export type CreateSessionOptions = {
  envs?: readonly CreateSessionEnv[]
  defaultEnv?: string
}

/** Sessions that share a working directory: the sidebar's workspace groups. */
export type Workspace = { cwd: string; name: string; sessions: SessionSummary[]; updatedAt: number }

/** The session directory (`session.summaries`) and session creation. */
export const useSessionsStore = defineStore("sessions", () => {
  const summaries = ref<SessionSummary[]>([])
  /** False until the first directory reply. */
  const loaded = ref(false)
  const error = ref("")
  let refreshing: Promise<void> | undefined
  /** A caller asked for a read while one was out. */
  let refreshPending = false
  const pendingTitles = new Map<string, SessionTitle>()

  const byId = computed(() => new Map(summaries.value.map((session) => [session.sessionId, session])))

  /** Workspaces by latest activity; sessions in each by latest activity. */
  const workspaces = computed<Workspace[]>(() => groupWorkspaces(summaries.value))

  /**
   * Reloads the directory; concurrent callers share one request, and a caller
   * that arrives while one is out gets one more read after it, so a Session
   * created in that interval is not missing from the sidebar.
   */
  function refresh(): Promise<void> {
    if (refreshing !== undefined) {
      refreshPending = true
      return refreshing
    }
    refreshing = useConnectionStore().client.call("session.summaries", {}, readSummaries)
      .then((list) => {
        for (const session of list) {
          const current = byId.value.get(session.sessionId) ?? pendingTitles.get(session.sessionId)
          if (current !== undefined && current.titleRevision >= session.titleRevision) {
            session.title = current.title
            session.titleSource = current.titleSource
            session.titleRevision = current.titleRevision
          }
          pendingTitles.delete(session.sessionId)
        }
        summaries.value = list
        loaded.value = true
        error.value = ""
      })
      .catch((cause: unknown) => {
        error.value = cause instanceof Error ? cause.message : String(cause)
      })
      .finally(() => {
        refreshing = undefined
        if (!refreshPending) return
        refreshPending = false
        void refresh()
      })
    return refreshing
  }

  const pendingDraftE2b = new Map<string, { target: string; remoteRoot: string }>()
  const pendingDisconnectE2b = new Set<string>()
  const inFlightProvisionTargets = new Set<string>()
  const inFlightConnectTargets = new Set<string>()
  const inFlightCreateTargets = new Set<string>()
  const abandonedDraftTargets = new Set<string>()

  async function disconnectE2bTargets(targets: readonly string[]): Promise<void> {
    const connection = useConnectionStore()
    if (targets.length === 0) return
    if (connection.hello === undefined) {
      for (const name of targets) {
        pendingDraftE2b.delete(name)
        pendingDisconnectE2b.add(name)
      }
      return
    }
    if (!connection.supports("environments.e2b.disconnect")) {
      for (const name of targets) {
        pendingDraftE2b.delete(name)
        pendingDisconnectE2b.delete(name)
      }
      return
    }
    for (const name of targets) {
      pendingDraftE2b.delete(name)
      try {
        await connection.client.call("environments.e2b.disconnect", { name }, readE2bDisconnect)
        pendingDisconnectE2b.delete(name)
      } catch (cause) {
        if (isDefiniteRpcRejection(cause)) pendingDisconnectE2b.delete(name)
        else pendingDisconnectE2b.add(name)
      }
    }
  }

  async function flushPendingE2bCleanups(): Promise<void> {
    if (pendingDisconnectE2b.size === 0) return
    await disconnectE2bTargets(Array.from(pendingDisconnectE2b))
  }

  async function releaseDraftE2b(targets: readonly string[]): Promise<void> {
    const toRelease: string[] = []
    for (const name of targets) {
      if (inFlightCreateTargets.has(name)) {
        abandonedDraftTargets.add(name)
        continue
      }
      if (inFlightProvisionTargets.has(name)) {
        abandonedDraftTargets.add(name)
        const cached = pendingDraftE2b.get(name)
        if (cached !== undefined) {
          pendingDraftE2b.delete(name)
          toRelease.push(cached.target)
        } else if (inFlightConnectTargets.has(name) || pendingDisconnectE2b.has(name)) {
          toRelease.push(name)
        }
        continue
      }
      const cached = pendingDraftE2b.get(name)
      if (cached !== undefined) {
        pendingDraftE2b.delete(name)
        toRelease.push(cached.target)
      } else if (pendingDisconnectE2b.has(name)) {
        toRelease.push(name)
      }
    }
    if (toRelease.length > 0) await disconnectE2bTargets(toRelease)
  }

  async function create(cwd: string, model: ModelId | undefined, options?: CreateSessionOptions): Promise<string> {
    const connection = useConnectionStore()
    const provisionKeys = options?.envs?.length && connection.supports("session.create.envs")
      ? options.envs.filter((entry) => entry.provisionE2b).map((entry) => entry.target)
      : []
    const isAbandoned = () => provisionKeys.some((key) => abandonedDraftTargets.has(key))
    const launchEntries: Array<{ key: string; target: string; remoteRoot: string }> = []
    const releaseRemainingLaunchTargets = async (extra: readonly string[] = []): Promise<void> => {
      const cleanup: string[] = []
      for (const item of launchEntries) {
        if (pendingDraftE2b.delete(item.key)) cleanup.push(item.target)
      }
      for (const target of extra) {
        if (!cleanup.includes(target)) cleanup.push(target)
      }
      if (cleanup.length > 0) await disconnectE2bTargets(cleanup)
    }

    for (const key of provisionKeys) {
      abandonedDraftTargets.delete(key)
      inFlightProvisionTargets.add(key)
    }

    const params: Record<string, unknown> = { cwd }
    if (model !== undefined) params.model = { provider: model.providerId, modelId: model.modelId }
    const mode = localStorage.getItem("dim.toolMode")
    if ((mode === "normal" || mode === "codemode" || mode === "shell") && connection.supports("session.create.toolMode")) params.toolMode = mode

    try {
      await flushPendingE2bCleanups()
      if (isAbandoned()) {
        await releaseRemainingLaunchTargets()
        throw new Error("Session creation cancelled")
      }
      if (options?.envs?.length && connection.supports("session.create.envs")) {
        const resolvedEnvs: Array<{ target: string; cwd?: string; owner?: boolean }> = []
        let resolvedDefault = options.defaultEnv
        for (const entry of options.envs) {
          if (isAbandoned()) {
            await releaseRemainingLaunchTargets()
            throw new Error("Session creation cancelled")
          }
          if (entry.provisionE2b) {
            const cached = pendingDraftE2b.get(entry.target)
            if (cached !== undefined) {
              let reusable = true
              if (connection.supports("environments.list")) {
                try {
                  const hosts = await connection.client.call("environments.list", {}, readEnvironmentsList)
                  reusable = hosts.some((host) => host.target === cached.target && host.online)
                } catch (cause) {
                  if (isAbandoned()) {
                    await releaseRemainingLaunchTargets()
                    throw new Error("Session creation cancelled")
                  }
                  if (cause instanceof ConnectionLost) throw cause
                  reusable = false
                }
              }
              if (isAbandoned()) {
                await releaseRemainingLaunchTargets()
                throw new Error("Session creation cancelled")
              }
              if (reusable) {
                launchEntries.push({ key: entry.target, target: cached.target, remoteRoot: cached.remoteRoot })
                if (resolvedDefault === entry.target) resolvedDefault = cached.target
                resolvedEnvs.push({
                  target: cached.target,
                  cwd: cached.remoteRoot,
                  owner: true,
                })
                continue
              }
              pendingDraftE2b.delete(entry.target)
            }
            if (!connection.supports("environments.e2b.connect")) {
              await releaseRemainingLaunchTargets()
              throw new Error("This server does not support E2B sandbox environments")
            }
            inFlightConnectTargets.add(entry.target)
            let reply
            try {
              reply = await connection.client.call(
                "environments.e2b.connect",
                { name: entry.target },
                readE2bConnect,
                E2B_CONNECT_TIMEOUT_MS,
              )
            } catch (cause) {
              if (isAbandoned()) {
                const extra =
                  isDefiniteRpcRejection(cause) || (cause instanceof ConnectionLost && cause.notSent)
                    ? []
                    : [entry.target]
                await releaseRemainingLaunchTargets(extra)
                throw cause
              }
              if (cause instanceof ConnectionLost) {
                if (!cause.notSent) pendingDisconnectE2b.add(entry.target)
                throw cause
              }
              const extra = isDefiniteRpcRejection(cause) ? [] : [entry.target]
              await releaseRemainingLaunchTargets(extra)
              throw cause
            } finally {
              inFlightConnectTargets.delete(entry.target)
            }
            const actualTarget = reply.status.target
            if (isAbandoned()) {
              await releaseRemainingLaunchTargets([actualTarget])
              throw new Error("Session creation cancelled")
            }
            pendingDisconnectE2b.delete(actualTarget)
            pendingDraftE2b.set(entry.target, { target: actualTarget, remoteRoot: reply.status.remoteRoot })
            launchEntries.push({ key: entry.target, target: actualTarget, remoteRoot: reply.status.remoteRoot })
            if (resolvedDefault === entry.target) resolvedDefault = actualTarget
            resolvedEnvs.push({
              target: actualTarget,
              cwd: reply.status.remoteRoot,
              owner: true,
            })
          } else {
            resolvedEnvs.push({
              target: entry.target,
              ...(entry.cwd ? { cwd: entry.cwd } : {}),
              ...(entry.owner ? { owner: true } : {}),
            })
          }
        }
        if (isAbandoned()) {
          await releaseRemainingLaunchTargets()
          throw new Error("Session creation cancelled")
        }
        params.envs = resolvedEnvs
        if (resolvedDefault) params.defaultEnv = resolvedDefault
      }
    } catch (cause) {
      for (const key of provisionKeys) {
        inFlightProvisionTargets.delete(key)
        abandonedDraftTargets.delete(key)
      }
      throw cause
    }

    for (const key of provisionKeys) {
      inFlightProvisionTargets.delete(key)
      pendingDraftE2b.delete(key)
      inFlightCreateTargets.add(key)
    }

    try {
      const created = await connection.client.call("session.create", params, readCreate, E2B_CONNECT_TIMEOUT_MS)
      for (const key of provisionKeys) {
        inFlightCreateTargets.delete(key)
        abandonedDraftTargets.delete(key)
      }
      void refresh()
      return created.sessionId
    } catch (cause) {
      for (const key of provisionKeys) inFlightCreateTargets.delete(key)
      if (cause instanceof ConnectionLost && cause.notSent) {
        const abandonedTargets: string[] = []
        for (const item of launchEntries) {
          if (abandonedDraftTargets.delete(item.key)) {
            abandonedTargets.push(item.target)
          } else {
            pendingDraftE2b.set(item.key, { target: item.target, remoteRoot: item.remoteRoot })
          }
        }
        for (const key of provisionKeys) abandonedDraftTargets.delete(key)
        if (abandonedTargets.length > 0) await disconnectE2bTargets(abandonedTargets)
        throw cause
      }
      for (const key of provisionKeys) abandonedDraftTargets.delete(key)
      if (isDefiniteRpcRejection(cause) && launchEntries.length > 0) {
        await disconnectE2bTargets(launchEntries.map((item) => item.target))
      }
      throw cause
    }
  }

  /** Mirrors a live session's running state between directory refreshes. */
  function setRunning(sessionId: string, running: boolean): void {
    const session = byId.value.get(sessionId)
    if (session !== undefined && session.running !== running) session.running = running
  }

  /** Applies owner commits, including notices received before the directory reply. */
  function setTitle(sessionId: string, title: SessionTitle): void {
    const session = byId.value.get(sessionId)
    const current = session ?? pendingTitles.get(sessionId)
    if (current !== undefined && title.titleRevision <= current.titleRevision) return
    if (session === undefined) pendingTitles.set(sessionId, title)
    else Object.assign(session, title)
  }

  function forget(sessionId: string): void {
    pendingTitles.delete(sessionId)
    summaries.value = summaries.value.filter((session) => session.sessionId !== sessionId)
  }

  return { summaries, loaded, error, byId, workspaces, refresh, create, releaseDraftE2b, flushPendingE2bCleanups, setRunning, setTitle, forget }
})

export function workspaceName(cwd: string): string {
  const trimmed = cwd.replace(/[\\/]+$/, "")
  return trimmed.split(/[\\/]/).at(-1) || cwd
}

/** Groups directory rows into workspaces, leaving out the origins the sidebar never lists. */
export function groupWorkspaces(list: SessionSummary[]): Workspace[] {
  const groups = new Map<string, SessionSummary[]>()
  for (const session of list) {
    if (session.origin === "internal" || session.origin === "automation") continue
    const group = groups.get(session.cwd)
    if (group === undefined) groups.set(session.cwd, [session])
    else group.push(session)
  }
  return [...groups].map(([cwd, sessions]) => {
    sessions.sort((left, right) => right.updatedAt - left.updatedAt)
    return { cwd, name: workspaceName(cwd), sessions, updatedAt: sessions[0]!.updatedAt }
  }).sort((left, right) => right.updatedAt - left.updatedAt)
}
