CREATE TABLE session_files (
    file_id TEXT PRIMARY KEY,
    node TEXT,
    writer TEXT
);
CREATE TABLE session_file_owners (
    session_id TEXT NOT NULL REFERENCES agent_sessions ON DELETE CASCADE,
    file_id TEXT NOT NULL REFERENCES session_files,
    PRIMARY KEY (session_id, file_id)
);
CREATE INDEX session_file_owners_by_file ON session_file_owners (file_id);
CREATE TABLE session_output_owners (
    session_id TEXT NOT NULL REFERENCES agent_sessions ON DELETE CASCADE,
    path TEXT NOT NULL,
    PRIMARY KEY (session_id, path)
);
