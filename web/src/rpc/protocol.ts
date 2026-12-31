export type * from "../../../npm/client-protocol"

export const PROTOCOL_VERSION = 4
/** The hello feature that opts a connection into structured MCP identities. */
export const MCP_IDENTITY_FEATURE = "session.mcp.identity"
export const APPROVAL_TURN_FEATURE = "session.approval.turn"
export const APPROVAL_GRANT_FEATURE = "session.approval.grant"
export const BRANCH_CREATE_TITLE_FEATURE = "session.branch_create.title"
export const BRANCH_CREATE_KEY_FEATURE = "session.branch_create.creation"
/** The root line's id: the line of a Session that has no parent. */
export const ROOT_BRANCH_ID = "main"

export type Delegation = {
  id: string
  title: string
  prompt: string
  at: number
  state: "starting" | "running" | "completed" | "failed" | "cancelled"
  memberId?: string
  agentId?: string
  result?: string
  reason?: string
}
