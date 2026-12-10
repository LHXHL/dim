// A plugin of any language calls a Session's or a line's data face by id with
// the two data operations (#2127). The request's `service`, `method` and
// `args` are the target's own, so a typo fails to compile.
import type { Sessions } from '../../npm/plugin.js'
import type { RouteError, SessionScope } from '../../npm/branch-services.js'

/** Every routed failure carries the owner's retryability in its data. */
export function retryable(error: import('../../npm/plugin.js').SessionsErrorThrown): boolean {
  return error.data.code === 'routed' && error.data.retryable
}

/** A Session part reads the owner's structured failure from the routed error. */
export function ownerFailure(error: RouteError): string | null {
  return 'owner' in error ? `${error.owner.name}: ${error.owner.message}` : null
}

export async function readByCalls(
  scope: SessionScope,
  sessions: Sessions,
  sessionId: string,
  inputId: string,
): Promise<void> {
  // Each reply is the target method's own type.
  const withdrawn = await scope.lineCall({
    lineId: 'main',
    service: 'inputQueue',
    method: 'withdraw',
    args: [{ input_id: inputId }],
  })
  // The plain reply keeps the base shape: `status` at the top level.
  const status: string = withdrawn.status
  const sequence = await scope.lineCall({
    lineId: 'main',
    service: 'timeline',
    method: 'sequence',
    args: [],
  })
  const committed: number | bigint = sequence
  const instance = await scope.call({
    service: 'sessionLoader',
    method: 'create',
    args: [{ group: 'g', definitionId: 'd', instanceData: {} }],
  })
  const loaderInstance: number | bigint = instance.instanceId
  // A method that replies nothing reaches a routed caller as `null`.
  const removed: null = await scope.call({
    service: 'sessionLoader',
    method: 'remove',
    args: [{ instanceId: 0 }],
  })
  const waited = await scope.lineCall({
    lineId: 'main',
    service: 'wait',
    method: 'wait',
    args: [{ timeoutMs: 1000 }],
  })
  const waitReason: string = waited.reason
  const ran = await scope.lineCall({
    lineId: 'main',
    service: 'codeModeLine',
    method: 'run',
    args: [{
      outerCallId: 'call-1',
      code: 'return 1;',
      context: { turnId: 'turn-1', requestId: 'req-1', branchId: 'main' },
    }],
  })
  const ranContent = ran.content
  const hostDeclarations = await scope.call({
    service: 'toolHost',
    method: 'declarations',
    args: [],
  })
  const hostOrder: 'concurrent' | 'exclusive' = await scope.call({
    service: 'toolHost',
    method: 'ordering',
    args: [{ id: 'c1', name: 'read', input: {} }],
  })
  void [status, committed, loaderInstance, removed, waitReason, ranContent, hostDeclarations, hostOrder]

  // @ts-expect-error a service the route does not resolve is refused.
  void scope.lineCall({ lineId: 'main', service: 'inputQueueX', method: 'withdraw', args: [] })
  // @ts-expect-error a method the service does not have is refused.
  void scope.lineCall({ lineId: 'main', service: 'inputQueue', method: 'submitX', args: [] })
  // @ts-expect-error arguments follow the method's parameters.
  void scope.lineCall({ lineId: 'main', service: 'inputQueue', method: 'withdraw', args: ['wrong'] })
  // @ts-expect-error a Session call reaches a Session face, not a line's.
  void scope.call({ service: 'inputQueue', method: 'withdraw', args: [] })
  // @ts-expect-error a reply keeps the target method's own type.
  void scope.lineCall({ lineId: 'main', service: 'timeline', method: 'sequence', args: [] }).then((reply: string) => reply)
  // @ts-expect-error an operation bound to the calling row is direct-only.
  void scope.call({ service: 'uiResources', method: 'publishFile', args: [{}] })
  // @ts-expect-error a subscription an operation hands the caller is not routed.
  void scope.lineCall({ lineId: 'main', service: 'dispatcher', method: 'listen', args: ['n', [], (_e: unknown) => {}] })
  // @ts-expect-error an operation that needs a caller-side cancellation is not routed.
  void scope.call({ service: 'toolHost', method: 'resolveWrite', args: [{ id: 'c1', name: 'write', input: {} }] })
  // @ts-expect-error an operation that needs a caller-side cancellation is not routed.
  void scope.lineCall({ lineId: 'main', service: 'permission', method: 'check', args: [] })
  // @ts-expect-error a Session service takes no lineId.
  void sessions.call({ sessionId, lineId: 'main', service: 'sessionLoader', method: 'remove', args: [{ instanceId: 0 }] })
  // @ts-expect-error a line call takes no Session id.
  void sessions.call({ lineId: 'main', service: 'timeline', method: 'sequence', args: [] })
  // @ts-expect-error `lineCall` takes no `sessionId`: it reaches its own Session only.
  void scope.lineCall({ sessionId, lineId: 'main', service: 'timeline', method: 'sequence', args: [] })
  // @ts-expect-error codeModeLine.run requires outerCallId, code, and context.
  void scope.lineCall({ lineId: 'main', service: 'codeModeLine', method: 'run', args: [{ code: 'return 1;' }] })
  // @ts-expect-error codeModeLine is a line face, not a Session face.
  void scope.call({ service: 'codeModeLine', method: 'run', args: [] })
  // @ts-expect-error `SessionScope.call` takes neither `lineId` nor `sessionId`.
  void scope.call({ sessionId, lineId: 'main', service: 'sessionLoader', method: 'remove', args: [{ instanceId: 0 }] })

  await sessions.call({
    sessionId,
    lineId: 'main',
    service: 'inputQueue',
    method: 'withdraw',
    args: [{ input_id: inputId }],
  })
  await sessions.call({ sessionId, service: 'sessionLoader', method: 'remove', args: [{ instanceId: 0 }] })
}
