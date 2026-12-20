CREATE TABLE session_grants (
    session_id TEXT COLLATE "C" NOT NULL REFERENCES agent_sessions(session_id) ON DELETE CASCADE,
    path TEXT COLLATE "C" NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')),
    mode TEXT NOT NULL CHECK (mode IN ('read', 'write')),
    PRIMARY KEY (session_id, path, kind)
);
CREATE TABLE workspace_grants (
    workspace_root TEXT COLLATE "C" NOT NULL,
    path TEXT COLLATE "C" NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')),
    mode TEXT NOT NULL CHECK (mode IN ('read', 'write')),
    created_at_ms BIGINT NOT NULL,
    last_used_ms BIGINT,
    PRIMARY KEY (workspace_root, path, kind)
);
CREATE INDEX workspace_grants_by_workspace ON workspace_grants (workspace_root);
CREATE TABLE worktree_directories (
    repository TEXT COLLATE "C" NOT NULL,
    root TEXT COLLATE "C" NOT NULL,
    last_used_at_ms BIGINT CHECK (last_used_at_ms >= 0),
    PRIMARY KEY (repository, root)
);
CREATE TABLE session_worktrees (
    session_id TEXT COLLATE "C" NOT NULL REFERENCES agent_sessions(session_id) ON DELETE CASCADE,
    repository TEXT COLLATE "C" NOT NULL,
    root TEXT COLLATE "C" NOT NULL,
    subtree TEXT NOT NULL,
    source_cwd TEXT,
    PRIMARY KEY (session_id, repository, root),
    FOREIGN KEY (repository, root) REFERENCES worktree_directories(repository, root)
);
CREATE INDEX session_worktrees_by_directory ON session_worktrees(repository, root, session_id);
CREATE INDEX session_worktrees_origins ON session_worktrees(session_id, repository, root) WHERE source_cwd IS NOT NULL;
CREATE INDEX agent_sessions_id_case ON agent_sessions(lower(session_id COLLATE "C"));
CREATE INDEX agent_sessions_legacy_ids ON agent_sessions(session_id) WHERE session_id COLLATE "C" ~ '[^A-Za-z0-9_-]';
