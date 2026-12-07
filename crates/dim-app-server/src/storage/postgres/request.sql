ALTER TABLE timeline_events ADD COLUMN request_refs JSONB;
CREATE TABLE timeline_request_content (
    session_id TEXT NOT NULL REFERENCES agent_sessions ON DELETE CASCADE,
    hash TEXT COLLATE "C" NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('node','tools','system')),
    parent TEXT COLLATE "C",
    body BYTEA NOT NULL,
    PRIMARY KEY (session_id,hash)
);
