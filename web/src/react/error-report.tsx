import { Button, Disclosure, Link, Modal } from "@heroui/react"
import { useEffect, useRef, useState } from "react"
import { version as clientVersion } from "../../../npm/package.json"
import type { TimelineFailure } from "../projection"
import { RpcError } from "../rpc/client"
import { readAck, readGeneratedReport, readLocalReportPlan, readPreparedReport } from "../rpc/read"
import type { HistoryReadFailure } from "../stores/chat"
import { translate } from "./i18n"
import { connection, errorMessage } from "./stores"

export type ErrorReportTarget = { failure: TimelineFailure | HistoryReadFailure; description: string }

const preparing = new Map<string, Promise<unknown>>()

export function ErrorReport({ sessionId, branchId, target, connected, close }: {
  sessionId: string; branchId: string; target: ErrorReportTarget; connected: boolean; close: () => void
}) {
  const [plan, setPlan] = useState<ReturnType<typeof readLocalReportPlan>>()
  const [result, setResult] = useState<ReturnType<typeof readGeneratedReport> & { href: string }>()
  const [error, setError] = useState("")
  const [busy, setBusy] = useState(false)
  const draft = useRef<{ id?: string; controller: AbortController }>(undefined)
  const download = useRef<string>(undefined)

  function discard(id: string) {
    return connection.client.call("session.report.cancel", { sessionId, reportId: id, target: "report" }, readAck).catch(() => undefined)
  }

  function failed(cause: unknown) {
    setPlan(undefined)
    if (cause instanceof RpcError && cause.appError === "report_not_found") {
      if (draft.current) draft.current.id = undefined
      setError(translate("report.expired"))
    } else setError(errorMessage(cause))
  }

  async function preview(current = draft.current) {
    if (!current || busy || !connected) return
    const signal = current.controller.signal
    setBusy(true)
    setError("")
    try {
      if (current.id !== undefined) {
        const next = await connection.client.call("session.report.plan", {
          sessionId, reportId: current.id, generation: { kind: "local" }, redact: true,
        }, readLocalReportPlan)
        if (!signal.aborted) setPlan(next)
        return
      }
      const previous = preparing.get(sessionId)
      const task = (async () => {
        await previous
        if (signal.aborted) return
        const { failure } = target
        const observed = {
          operation: "sequence" in failure ? failure.operation : "session_read",
          ...("code" in failure ? { code: failure.code } : {}),
          observedAt: new Date(failure.at).toISOString(), clientVersion,
        }
        const reference = "sequence" in failure
          ? { kind: "timeline", branchId: failure.line ?? branchId, sequence: failure.sequence, observed }
          : { kind: "observed", observed }
        const prepared = await connection.client.call("session.report.prepare", { sessionId, error: reference }, readPreparedReport)
        if (signal.aborted) return discard(prepared.reportId)
        current.id = prepared.reportId
        setPlan(prepared.plan)
      })()
      const settled = task.catch(() => undefined)
      preparing.set(sessionId, settled)
      try { await task }
      finally { if (preparing.get(sessionId) === settled) preparing.delete(sessionId) }
    } catch (cause) {
      if (!signal.aborted) failed(cause)
    } finally {
      if (!signal.aborted) setBusy(false)
    }
  }

  async function generate() {
    const current = draft.current
    if (!plan || busy || !connected || current?.id === undefined) return
    setBusy(true)
    try {
      const output = await connection.client.call("session.report.generate", { sessionId, reportId: current.id, planId: plan.planId }, readGeneratedReport)
      if (current.controller.signal.aborted) return
      current.id = undefined
      download.current = URL.createObjectURL(output.zip)
      setResult({ ...output, href: download.current })
    } catch (cause) {
      if (!current.controller.signal.aborted) failed(cause)
    } finally {
      if (!current.controller.signal.aborted) setBusy(false)
    }
  }

  useEffect(() => {
    const current = { controller: new AbortController(), id: undefined as string | undefined }
    draft.current = current
    void preview(current)
    return () => {
      current.controller.abort()
      if (current.id !== undefined) void discard(current.id)
      if (download.current) URL.revokeObjectURL(download.current)
    }
  }, [sessionId, branchId, target])

  return <Modal isOpen onOpenChange={(open) => { if (!open) close() }}>
    <Modal.Backdrop>
      <Modal.Container>
        <Modal.Dialog className="rw-conversation-action">
          <Modal.Header><Modal.Heading>{translate("report.create")}</Modal.Heading></Modal.Header>
          <Modal.Body>
            <p className="break-words">{target.description}</p>
            {!connected && !result ? <p role="alert">{translate("report.disconnected")}</p>
              : error ? <p className="rw-error" role="alert">{error}</p>
              : busy && <p role="status">{translate("common.loading")}</p>}
            {Object.entries(result?.files ?? plan?.files ?? {}).map(([name, text]) => <Disclosure key={name}>
              <Disclosure.Trigger className="flex items-center gap-1 font-mono"><Disclosure.Indicator />{name}</Disclosure.Trigger>
              <Disclosure.Content><pre className="mt-1 max-h-56 overflow-auto whitespace-pre-wrap break-words">{text}</pre></Disclosure.Content>
            </Disclosure>)}
          </Modal.Body>
          <Modal.Footer>
            <Button variant="tertiary" onPress={close}>{translate("common.close")}</Button>
            {result ? <Link href={result.href} download={result.filename} className="underline">{translate("report.download")}</Link>
              : error ? <Button isDisabled={busy || !connected} onPress={() => void preview()}>{translate("report.refresh")}</Button>
              : <Button isPending={busy} isDisabled={!plan || !connected} onPress={() => void generate()}>{translate("report.generate")}</Button>}
          </Modal.Footer>
        </Modal.Dialog>
      </Modal.Container>
    </Modal.Backdrop>
  </Modal>
}
