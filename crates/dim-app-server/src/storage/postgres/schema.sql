CREATE TABLE dim_store_format (
    singleton BOOLEAN PRIMARY KEY CHECK (singleton),
    version INTEGER NOT NULL,
    store_id TEXT NOT NULL
);
CREATE TABLE agent_sessions (
    session_id TEXT PRIMARY KEY,
    config TEXT NOT NULL,
    created_at_ms BIGINT NOT NULL CHECK (created_at_ms >= 0),
    leader_session_id TEXT REFERENCES agent_sessions DEFERRABLE INITIALLY DEFERRED,
    is_member BOOLEAN NOT NULL DEFAULT FALSE,
    origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client','internal','acp','automation','unknown')),
    archived_at_ms BIGINT CHECK (archived_at_ms IS NULL OR archived_at_ms >= 0)
);
CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id) WHERE leader_session_id IS NOT NULL;
CREATE TABLE timeline_branches (
    session_id TEXT NOT NULL REFERENCES agent_sessions ON DELETE CASCADE,
    branch_id TEXT NOT NULL,
    parent TEXT, branch_point BIGINT, create_anchor BIGINT,
    sequence BIGINT NOT NULL DEFAULT 0 CHECK (sequence >= 0),
    PRIMARY KEY (session_id, branch_id),
    FOREIGN KEY (session_id, parent) REFERENCES timeline_branches DEFERRABLE INITIALLY DEFERRED,
    CHECK ((branch_id='main' AND parent IS NULL AND branch_point IS NULL AND create_anchor IS NULL)
        OR (branch_id<>'main' AND parent IS NOT NULL AND branch_point IS NOT NULL AND create_anchor IS NOT NULL
            AND branch_point>=0 AND create_anchor>0 AND branch_point<=create_anchor))
);
CREATE TABLE timeline_events (
    session_id TEXT NOT NULL, branch_id TEXT NOT NULL,
    sequence BIGINT NOT NULL CHECK (sequence>0), batch_end BIGINT NOT NULL CHECK (batch_end>=sequence),
    event_id BYTEA NOT NULL, uuid_id BOOLEAN NOT NULL CHECK (NOT uuid_id OR octet_length(event_id)=16),
    kind TEXT COLLATE "C" NOT NULL, created_at BIGINT NOT NULL CHECK (created_at>=0),
    tags BYTEA, parent_call_id BYTEA, trace BYTEA,
    context_render BOOLEAN NOT NULL, context_state BOOLEAN NOT NULL,
    request_id BYTEA, turn_id BYTEA, call_id BYTEA, nested_call_id BYTEA,
    input_id BYTEA, submission_id BYTEA, task_id BYTEA, op_event_id BYTEA,
    call_event_id BYTEA, approval_id BYTEA, request_event_id BYTEA,
    source_call_id BYTEA, source_operation_id BYTEA, source_request_id BYTEA,
    epoch BYTEA, source_branch NUMERIC, source_sequence NUMERIC,
    is_activity BOOLEAN NOT NULL, preview BYTEA, default_branch TEXT,
    PRIMARY KEY (session_id,branch_id,sequence),
    FOREIGN KEY (session_id,branch_id) REFERENCES timeline_branches ON DELETE CASCADE
);
-- Hash equality avoids the B-tree index tuple size limit on caller-supplied IDs.
CREATE INDEX timeline_event_ids ON timeline_events USING HASH(event_id);
CREATE INDEX timeline_event_kinds ON timeline_events(session_id,branch_id,kind,sequence);
CREATE INDEX timeline_default_moves ON timeline_events(session_id,branch_id,sequence) WHERE default_branch IS NOT NULL;
CREATE INDEX timeline_activity ON timeline_events(session_id,branch_id,sequence) WHERE is_activity;
CREATE INDEX timeline_requests ON timeline_events USING HASH(request_id) WHERE request_id IS NOT NULL;
CREATE INDEX timeline_turns ON timeline_events USING HASH(turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX timeline_calls ON timeline_events USING HASH(call_id) WHERE call_id IS NOT NULL;
CREATE INDEX timeline_inputs_by_id ON timeline_events USING HASH(input_id) WHERE input_id IS NOT NULL;
CREATE INDEX timeline_tasks ON timeline_events USING HASH(task_id) WHERE task_id IS NOT NULL;
CREATE INDEX timeline_operations ON timeline_events USING HASH(op_event_id) WHERE op_event_id IS NOT NULL;
CREATE INDEX timeline_source_positions ON timeline_events(session_id,branch_id,source_branch,source_sequence,sequence)
    WHERE kind='context-usage/recovered';
-- Logical event bodies belong to their producer. Payloads are JSON wire bytes:
-- escaped NULs, original key order and exact numbers survive a round trip.
CREATE TABLE timeline_payloads (
    session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence BIGINT NOT NULL,
    source SMALLINT NOT NULL, body BYTEA NOT NULL,
    PRIMARY KEY (session_id,branch_id,sequence,source),
    FOREIGN KEY (session_id,branch_id,sequence) REFERENCES timeline_events ON DELETE CASCADE
) PARTITION BY LIST (source);
CREATE TABLE timeline_facts PARTITION OF timeline_payloads FOR VALUES IN (0);
CREATE TABLE timeline_inputs PARTITION OF timeline_payloads FOR VALUES IN (1);
CREATE TABLE timeline_outputs PARTITION OF timeline_payloads FOR VALUES IN (2);
CREATE TABLE timeline_tool_results PARTITION OF timeline_payloads FOR VALUES IN (3);
CREATE TABLE timeline_snapshots (
    session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence BIGINT NOT NULL,
    interpreter TEXT NOT NULL, state BYTEA NOT NULL,
    PRIMARY KEY (session_id,branch_id,interpreter,sequence),
    FOREIGN KEY (session_id,branch_id,sequence) REFERENCES timeline_events ON DELETE CASCADE
);
