export type * from "../../../npm/client-protocol"

export const PROTOCOL_VERSION = 4
/** The hello feature that opts a connection into structured MCP identities. */
export const MCP_IDENTITY_FEATURE = "session.mcp.identity"
/** The root line's id: the line of a Session that has no parent. */
export const ROOT_BRANCH_ID = "main"
