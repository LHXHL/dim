CREATE TABLE sqlite_import (
    singleton BOOLEAN PRIMARY KEY CHECK (singleton),
    source_path BYTEA NOT NULL,
    fingerprint TEXT NOT NULL,
    session_count BIGINT NOT NULL CHECK (session_count >= 0)
);
