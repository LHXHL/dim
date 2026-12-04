CREATE TABLE agents (
    agent_id TEXT PRIMARY KEY,
    profile TEXT NOT NULL,
    is_default BOOLEAN NOT NULL,
    owner_session_id TEXT REFERENCES agent_sessions DEFERRABLE INITIALLY DEFERRED
);
CREATE UNIQUE INDEX agents_default_unique ON agents (is_default) WHERE is_default;
CREATE INDEX agents_by_owner ON agents (owner_session_id);
CREATE TABLE session_owners (
    session_id TEXT PRIMARY KEY REFERENCES agent_sessions ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    agent_id TEXT NOT NULL REFERENCES agents DEFERRABLE INITIALLY DEFERRED,
    protocol_version INTEGER NOT NULL CHECK (protocol_version IN (1, 2, 3, 4))
);
CREATE INDEX session_owners_by_agent ON session_owners (agent_id, protocol_version, session_id);

-- A published launch key outlives deletion of its Session.
CREATE TABLE session_launch_keys (
    launch_id TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    session_id TEXT,
    policy TEXT,
    worktree TEXT,
    published BOOLEAN NOT NULL DEFAULT FALSE,
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0)
);
CREATE INDEX session_launch_keys_by_session ON session_launch_keys (session_id) WHERE session_id IS NOT NULL;
