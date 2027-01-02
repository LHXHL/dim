use super::*;

pub const FORMAT: u32 = 76;
pub const FORMAT_BEFORE_CONTENT_COMPRESSION: u32 = 62;
pub(in crate::storage) const FORMAT_MEMBER_INDEX: u32 = 64;
pub(in crate::storage) const FORMAT_WORKSPACE_GRANTS: u32 = 67;
pub(in crate::storage) const FORMAT_SESSION_ARCHIVE: u32 = 69;
pub(in crate::storage) const LEGACY_V61_FORMAT: u32 = 61;
pub(in crate::storage) const MIN_FORMAT: u32 = UPGRADES[0].0;
pub(in crate::storage) const CHECKPOINT_BYTES: u64 = 4 * 1024 * 1024;
pub(in crate::storage) const WAL_LIMIT_BYTES: i64 = 64 * 1024 * 1024;
pub(in crate::storage) const WRITER_CACHE_KIB: i64 = 512;
pub(in crate::storage) const READER_CACHE_KIB: i64 = 256;
pub(in crate::storage) const LEGACY_INDEXES: &[(&str, &str, u32, u32)] = &[
    (
        "timeline_events_by_end",
        "CREATE INDEX timeline_events_by_end ON timeline_events(session_id, branch_id, last_sequence, sequence)",
        13,
        24,
    ),
    (
        "timeline_events_render",
        "CREATE INDEX timeline_events_render ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1",
        31,
        31,
    ),
    (
        "timeline_events_state",
        "CREATE INDEX timeline_events_state ON timeline_events(session_id, branch_id, sequence) WHERE context_state = 1",
        31,
        31,
    ),
    (
        "timeline_events_positions",
        "CREATE INDEX timeline_events_positions ON timeline_events(session_id, branch_id, kind, sequence) WHERE kind IN ('turn/start', 'context/compaction-start', 'context/compaction')",
        31,
        60,
    ),
    (
        "timeline_tool_use_starts",
        "CREATE INDEX timeline_tool_use_starts ON timeline_events(session_id, json_extract(body, '$.record.event.data.request_id'), json_extract(body, '$.record.event.data.call_id')) WHERE branch_id = 'main' AND kind = 'step/tool-use-start'",
        13,
        60,
    ),
];
pub(in crate::storage) const PROVIDER_V51: &[(&str, &str)] = &[
    (
        "provider_bundle",
        "CREATE TABLE provider_bundle (provider_id TEXT PRIMARY KEY, fingerprint TEXT, definition_fingerprint TEXT, pending INTEGER NOT NULL CHECK(pending IN (0,1)))",
    ),
    (
        "provider_catalog_revision",
        "CREATE TABLE provider_catalog_revision (id INTEGER PRIMARY KEY CHECK(id=1), revision TEXT NOT NULL)",
    ),
    (
        "provider_query_records",
        "CREATE TABLE provider_query_records (provider_id TEXT PRIMARY KEY REFERENCES providers(provider_id) ON DELETE CASCADE, enabled INTEGER NOT NULL, kind TEXT, credential_configured INTEGER NOT NULL, record TEXT NOT NULL)",
    ),
    (
        "provider_query_records_by_state",
        "CREATE INDEX provider_query_records_by_state ON provider_query_records(enabled,credential_configured,provider_id)",
    ),
    (
        "provider_query_records_by_kind",
        "CREATE INDEX provider_query_records_by_kind ON provider_query_records(kind,provider_id)",
    ),
    (
        "provider_models",
        "CREATE TABLE provider_models (provider_id TEXT NOT NULL REFERENCES providers(provider_id) ON DELETE CASCADE, model_id TEXT NOT NULL, source TEXT NOT NULL, entry TEXT NOT NULL, PRIMARY KEY(provider_id,model_id,source))",
    ),
    (
        "provider_models_by_model",
        "CREATE INDEX provider_models_by_model ON provider_models(model_id,provider_id)",
    ),
    (
        "provider_models_insert",
        "CREATE TRIGGER provider_models_insert AFTER INSERT ON providers BEGIN DELETE FROM provider_query_records WHERE provider_id=NEW.provider_id; INSERT INTO provider_query_records SELECT NEW.provider_id,coalesce(json_extract(record,'$.enabled'),0),json_extract(record,'$.kind'),coalesce(json_extract(record,'$.credential') IS NOT NULL OR json_extract(record,'$.auth.type')='anonymous' OR coalesce(json_extract(record,'$.credentialAuthority'),'static')!='static',0),json_remove(record,'$.models','$.userModels','$.modelConfigOverrides') FROM (SELECT CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END AS record); DELETE FROM provider_models WHERE provider_id=NEW.provider_id; INSERT OR IGNORE INTO provider_models SELECT NEW.provider_id,coalesce(json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.entry.modelId')),'default',value FROM json_each(CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END,'$.models') WHERE coalesce(json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.entry.modelId')) IS NOT NULL; INSERT OR IGNORE INTO provider_models SELECT NEW.provider_id,json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),'user',value FROM json_each(CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END,'$.userModels') WHERE json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId') IS NOT NULL; INSERT OR IGNORE INTO provider_models SELECT NEW.provider_id,json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),'override',value FROM json_each(CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END,'$.modelConfigOverrides') WHERE json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId') IS NOT NULL; END",
    ),
    (
        "provider_models_update",
        "CREATE TRIGGER provider_models_update AFTER UPDATE ON providers BEGIN DELETE FROM provider_query_records WHERE provider_id=NEW.provider_id; INSERT INTO provider_query_records SELECT NEW.provider_id,coalesce(json_extract(record,'$.enabled'),0),json_extract(record,'$.kind'),coalesce(json_extract(record,'$.credential') IS NOT NULL OR json_extract(record,'$.auth.type')='anonymous' OR coalesce(json_extract(record,'$.credentialAuthority'),'static')!='static',0),json_remove(record,'$.models','$.userModels','$.modelConfigOverrides') FROM (SELECT CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END AS record); DELETE FROM provider_models WHERE provider_id=NEW.provider_id; INSERT OR IGNORE INTO provider_models SELECT NEW.provider_id,coalesce(json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.entry.modelId')),'default',value FROM json_each(CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END,'$.models') WHERE coalesce(json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.entry.modelId')) IS NOT NULL; INSERT OR IGNORE INTO provider_models SELECT NEW.provider_id,json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),'user',value FROM json_each(CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END,'$.userModels') WHERE json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId') IS NOT NULL; INSERT OR IGNORE INTO provider_models SELECT NEW.provider_id,json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId'),'override',value FROM json_each(CASE WHEN json_valid(NEW.record) THEN NEW.record ELSE '{}' END,'$.modelConfigOverrides') WHERE json_extract(CASE WHEN type='object' THEN value ELSE '{}' END,'$.modelId') IS NOT NULL; END",
    ),
];
pub(in crate::storage) const SCHEMA: &[(&str, &str)] = &[
    (
        "agent_store_format",
        "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = 76))",
    ),
    (
        "settings_documents",
        "CREATE TABLE settings_documents (source TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL CHECK(version > 0), document TEXT NOT NULL, imported_revision TEXT NOT NULL)",
    ),
    (
        "provider_imports",
        "CREATE TABLE provider_imports (kind TEXT NOT NULL, id TEXT NOT NULL, source_schema TEXT NOT NULL, source_version INTEGER NOT NULL, source_digest TEXT NOT NULL, PRIMARY KEY (kind, id))",
    ),
    (
        "providers",
        "CREATE TABLE providers (provider_id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL CHECK(version > 0), record TEXT NOT NULL)",
    ),
    (
        "provider_bundle",
        "CREATE TABLE provider_bundle (provider_id TEXT PRIMARY KEY, fingerprint TEXT, definition_fingerprint TEXT, pending INTEGER NOT NULL CHECK(pending IN (0,1)), attempted INTEGER NOT NULL, naming_revision TEXT NOT NULL)",
    ),
    (
        "provider_catalog_revision",
        "CREATE TABLE provider_catalog_revision (id INTEGER PRIMARY KEY CHECK(id=1), revision TEXT NOT NULL, activation INTEGER NOT NULL)",
    ),
    (
        "provider_sources",
        "CREATE TABLE provider_sources (revision TEXT NOT NULL UNIQUE, image BLOB NOT NULL)",
    ),
    (
        "provider_bases",
        "CREATE TABLE provider_bases (provider_id TEXT PRIMARY KEY REFERENCES providers(provider_id) ON DELETE CASCADE, revision TEXT NOT NULL REFERENCES provider_sources(revision))",
    ),
    (
        "provider_models",
        "CREATE TABLE provider_models (provider_id TEXT NOT NULL REFERENCES providers(provider_id) ON DELETE CASCADE, model_id TEXT NOT NULL, source TEXT NOT NULL, position INTEGER NOT NULL, entry TEXT NOT NULL, PRIMARY KEY(provider_id,model_id,source))",
    ),
    (
        "provider_models_by_model",
        "CREATE INDEX provider_models_by_model ON provider_models(model_id,provider_id)",
    ),
    (
        "provider_models_by_position",
        "CREATE INDEX provider_models_by_position ON provider_models(provider_id,source,position)",
    ),
    (
        "provider_names",
        "CREATE TABLE provider_names (provider_id TEXT NOT NULL REFERENCES providers(provider_id) ON DELETE CASCADE, model_id TEXT NOT NULL, display_name TEXT NOT NULL, label TEXT, zdr INTEGER NOT NULL, PRIMARY KEY(provider_id,model_id))",
    ),
    (
        "provider_model_state",
        "CREATE TABLE provider_model_state (provider_id TEXT NOT NULL REFERENCES providers(provider_id) ON DELETE CASCADE, model_id TEXT NOT NULL, field TEXT NOT NULL, position INTEGER NOT NULL, value TEXT NOT NULL, PRIMARY KEY(provider_id,model_id,field))",
    ),
    (
        "provider_name_keys",
        "CREATE TABLE provider_name_keys (provider_id TEXT NOT NULL, key TEXT NOT NULL, model_id TEXT NOT NULL, PRIMARY KEY(provider_id,key,model_id), FOREIGN KEY(provider_id,model_id) REFERENCES provider_names(provider_id,model_id) ON DELETE CASCADE)",
    ),
    (
        "provider_selections",
        "CREATE TABLE provider_selections (scope TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL CHECK(version > 0), provider_id TEXT NOT NULL, model_id TEXT NOT NULL)",
    ),
    (
        "agent_sessions",
        "CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')), archived_at_ms INTEGER CHECK (archived_at_ms IS NULL OR archived_at_ms >= 0))",
    ),
    (
        "agent_sessions_by_leader",
        "CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id)",
    ),
    (
        "agents",
        "CREATE TABLE agents(agent_id TEXT PRIMARY KEY, profile TEXT NOT NULL, is_default INTEGER NOT NULL CHECK(is_default IN (0, 1)), owner_session_id TEXT REFERENCES agent_sessions(session_id))",
    ),
    (
        "agents_default_unique",
        "CREATE UNIQUE INDEX agents_default_unique ON agents(is_default) WHERE is_default = 1",
    ),
    (
        "agents_by_owner",
        "CREATE INDEX agents_by_owner ON agents(owner_session_id)",
    ),
    (
        "session_owners",
        "CREATE TABLE session_owners(session_id TEXT PRIMARY KEY REFERENCES agent_sessions(session_id), agent_id TEXT NOT NULL REFERENCES agents(agent_id), protocol_version INTEGER NOT NULL CHECK(protocol_version IN (1, 2, 3, 4)))",
    ),
    (
        "session_launch_keys",
        "CREATE TABLE session_launch_keys (launch_id TEXT NOT NULL PRIMARY KEY, fingerprint TEXT NOT NULL, session_id TEXT, policy TEXT, worktree TEXT, published INTEGER NOT NULL DEFAULT 0 CHECK(published IN (0, 1)), created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0))",
    ),
    (
        "timeline_branches",
        "CREATE TABLE timeline_branches (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, info TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence >= 0), PRIMARY KEY (session_id, branch_id), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id))",
    ),
    (
        "timeline_content",
        "CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash BLOB NOT NULL CHECK (length(hash) = 32), kind TEXT NOT NULL, body TEXT NOT NULL, refs TEXT, encoding INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id))",
    ),
    (
        "timeline_events",
        "CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), batch_end INTEGER NOT NULL CHECK (batch_end >= last_sequence), kind TEXT NOT NULL, body TEXT NOT NULL, uuid_id INTEGER NOT NULL CHECK (uuid_id IN (0, 1)), event_id BLOB, context_render INTEGER NOT NULL DEFAULT 0, context_state INTEGER NOT NULL DEFAULT 0, request_id BLOB, turn_id BLOB, input_id BLOB, submission_id BLOB, scope_kind TEXT, scope_timeline TEXT, scope_id TEXT, scope_status TEXT, epoch TEXT, source_branch INTEGER, source_sequence INTEGER, branch_interrupt INTEGER NOT NULL DEFAULT 0 CHECK (branch_interrupt IN (0, 1)), has_user INTEGER NOT NULL DEFAULT 0 CHECK (has_user IN (0, 1)), CHECK (uuid_id = 0 OR (event_id IS NOT NULL AND length(event_id) = 16)), PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id))",
    ),
    (
        "timeline_snapshots",
        "CREATE TABLE timeline_snapshots (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), interpreter TEXT NOT NULL, uuid_id INTEGER NOT NULL CHECK (uuid_id IN (0, 1)), event_id BLOB NOT NULL CHECK (uuid_id = 0 OR length(event_id) = 16), state TEXT NOT NULL, PRIMARY KEY (session_id, branch_id, interpreter, sequence), FOREIGN KEY (session_id, branch_id, sequence) REFERENCES timeline_events(session_id, branch_id, sequence))",
    ),
    (
        "session_owners_by_agent",
        "CREATE INDEX session_owners_by_agent ON session_owners(agent_id, protocol_version, session_id)",
    ),
    (
        "timeline_events_by_id",
        "CREATE INDEX timeline_events_by_id ON timeline_events(session_id, uuid_id, event_id) WHERE event_id IS NOT NULL",
    ),
    (
        "timeline_events_branch_interrupts",
        "CREATE INDEX timeline_events_branch_interrupts ON timeline_events(session_id, branch_id, sequence) WHERE branch_interrupt = 1",
    ),
    (
        "timeline_events_requests",
        "CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, request_id, sequence) WHERE request_id IS NOT NULL",
    ),
    (
        "timeline_events_inputs",
        "CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, input_id, sequence) WHERE input_id IS NOT NULL",
    ),
    (
        "timeline_events_users",
        "CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, sequence) WHERE has_user = 1",
    ),
    (
        "timeline_input_submissions",
        "CREATE INDEX timeline_input_submissions ON timeline_events(session_id, branch_id, submission_id, sequence) WHERE kind = 'input/message' AND submission_id IS NOT NULL",
    ),
    (
        "timeline_events_turns",
        "CREATE INDEX timeline_events_turns ON timeline_events(session_id, branch_id, kind, turn_id, sequence) WHERE turn_id IS NOT NULL",
    ),
    (
        "timeline_events_scopes",
        "CREATE INDEX timeline_events_scopes ON timeline_events(session_id, branch_id, kind, scope_kind, scope_timeline, scope_id, scope_status, sequence) WHERE kind = 'context/scope'",
    ),
    (
        "timeline_events_source_positions",
        "CREATE INDEX timeline_events_source_positions ON timeline_events(session_id, branch_id, kind, epoch, source_branch, source_sequence, sequence) WHERE kind = 'context-usage/recovered'",
    ),
    (
        "timeline_events_context",
        "CREATE INDEX timeline_events_context ON timeline_events(session_id, branch_id, sequence) WHERE context_render = 1 OR context_state = 1",
    ),
    (
        "session_files",
        "CREATE TABLE session_files (file_id TEXT NOT NULL PRIMARY KEY, node TEXT, writer TEXT)",
    ),
    (
        "session_file_owners",
        "CREATE TABLE session_file_owners (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), file_id TEXT NOT NULL REFERENCES session_files(file_id), PRIMARY KEY (session_id, file_id))",
    ),
    (
        "session_file_owners_by_file",
        "CREATE INDEX session_file_owners_by_file ON session_file_owners(file_id)",
    ),
    (
        "session_grants",
        "CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path, kind))",
    ),
    (
        "session_output_owners",
        "CREATE TABLE session_output_owners (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, PRIMARY KEY (session_id, path))",
    ),
    (
        "session_output_owners_by_path",
        "CREATE INDEX session_output_owners_by_path ON session_output_owners(path)",
    ),
    (
        "worktree_directories",
        "CREATE TABLE worktree_directories (repository TEXT NOT NULL, root TEXT NOT NULL, last_used_at_ms INTEGER, PRIMARY KEY (repository, root))",
    ),
    (
        "session_worktrees",
        "CREATE TABLE session_worktrees (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), repository TEXT NOT NULL, root TEXT NOT NULL, subtree TEXT NOT NULL, source_cwd TEXT, PRIMARY KEY (session_id, repository, root), FOREIGN KEY (repository, root) REFERENCES worktree_directories(repository, root))",
    ),
    (
        "session_worktrees_by_directory",
        "CREATE INDEX session_worktrees_by_directory ON session_worktrees(repository, root, session_id)",
    ),
    (
        "session_worktrees_origins",
        "CREATE INDEX session_worktrees_origins ON session_worktrees(session_id, repository, root) WHERE source_cwd IS NOT NULL",
    ),
    (
        "session_metadata",
        "CREATE TABLE session_metadata (session_id TEXT NOT NULL PRIMARY KEY REFERENCES agent_sessions(session_id), revision INTEGER NOT NULL CHECK (revision > 0), title TEXT, title_source TEXT CHECK (title_source IN ('auto', 'manual')), CHECK ((title IS NULL) = (title_source IS NULL)))",
    ),
    (
        "session_catalog",
        "CREATE TABLE session_catalog (session_id TEXT NOT NULL PRIMARY KEY REFERENCES agent_sessions(session_id), updated_at_ms INTEGER NOT NULL CHECK(updated_at_ms >= 0), preview TEXT, cwd TEXT NOT NULL)",
    ),
    (
        "session_catalog_by_activity",
        "CREATE INDEX session_catalog_by_activity ON session_catalog(updated_at_ms DESC, session_id)",
    ),
    (
        "session_catalog_with_preview",
        "CREATE INDEX session_catalog_with_preview ON session_catalog(updated_at_ms DESC, session_id) WHERE preview IS NOT NULL",
    ),
    (
        "session_catalog_by_workspace",
        "CREATE INDEX session_catalog_by_workspace ON session_catalog(cwd, updated_at_ms DESC, session_id)",
    ),
];

pub(in crate::storage) const LEGACY_V61_OVERRIDES: &[(&str, &str)] = &[
    ("agent_sessions", AGENT_SESSIONS_BEFORE_V69),
    ("session_grants", SESSION_GRANTS_BEFORE_V67),
    (
        "timeline_content",
        "CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id))",
    ),
    (
        "timeline_events",
        "CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, context_render INTEGER NOT NULL DEFAULT 0, context_state INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id))",
    ),
    (
        "timeline_snapshots",
        "CREATE TABLE timeline_snapshots (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), interpreter TEXT NOT NULL, event_id TEXT NOT NULL, state TEXT NOT NULL, PRIMARY KEY (session_id, branch_id, interpreter, sequence), FOREIGN KEY (session_id, branch_id, sequence) REFERENCES timeline_events(session_id, branch_id, sequence))",
    ),
    (
        "timeline_events_by_id",
        "CREATE INDEX timeline_events_by_id ON timeline_events(session_id, event_id) WHERE event_id IS NOT NULL",
    ),
    (
        "timeline_events_branch_interrupts",
        "CREATE INDEX timeline_events_branch_interrupts ON timeline_events(session_id, branch_id, sequence) WHERE kind = 'stop/interrupt' AND json_extract(body, '$.record.event.data.scope') = 'branch'",
    ),
    (
        "timeline_events_requests",
        "CREATE INDEX timeline_events_requests ON timeline_events(session_id, branch_id, kind, coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')), sequence) WHERE coalesce(json_extract(body,'$.record.event.data.request_id'),json_extract(body,'$.request_id')) IS NOT NULL",
    ),
    (
        "timeline_events_inputs",
        "CREATE INDEX timeline_events_inputs ON timeline_events(session_id, branch_id, kind, json_extract(body,'$.record.event.data.input_id'), sequence) WHERE json_extract(body,'$.record.event.data.input_id') IS NOT NULL",
    ),
    (
        "timeline_events_users",
        "CREATE INDEX timeline_events_users ON timeline_events(session_id, branch_id, kind, json_type(body,'$.record.event.data.user'), sequence) WHERE json_type(body,'$.record.event.data.user') IS NOT NULL",
    ),
    (
        "timeline_input_submissions",
        "CREATE INDEX timeline_input_submissions ON timeline_events(session_id, branch_id, json_extract(body, '$.record.event.data.submission_id'), sequence) WHERE kind = 'input/message'",
    ),
    (
        "timeline_events_turns",
        "CREATE INDEX timeline_events_turns ON timeline_events(session_id,branch_id,kind,coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')),sequence) WHERE coalesce(json_extract(body,'$.record.event.data.turn_id'),json_extract(body,'$.turn_id')) IS NOT NULL",
    ),
    (
        "timeline_events_scopes",
        "CREATE INDEX timeline_events_scopes ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.scope.kind'),json_extract(body,'$.record.event.data.scope.timeline'),json_extract(body,'$.record.event.data.scope.id'),json_extract(body,'$.record.event.data.status'),sequence) WHERE kind='context/scope'",
    ),
    (
        "timeline_events_source_positions",
        "CREATE INDEX timeline_events_source_positions ON timeline_events(session_id,branch_id,kind,json_extract(body,'$.record.event.data.epoch'),json_extract(body,'$.record.event.data.current.at.branch'),json_extract(body,'$.record.event.data.current.at.sequence'),sequence) WHERE kind='context-usage/recovered'",
    ),
];
pub(in crate::storage) const AGENT_SESSIONS_BEFORE_V27: &str = "CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0))";
pub(in crate::storage) const AGENTS_BEFORE_V27: &str = "CREATE TABLE agents(agent_id TEXT PRIMARY KEY, profile TEXT NOT NULL, is_default INTEGER NOT NULL CHECK(is_default IN (0, 1)))";
pub(in crate::storage) const SESSION_OWNERS_BEFORE_V38: &str = "CREATE TABLE session_owners(session_id TEXT PRIMARY KEY REFERENCES agent_sessions(session_id), agent_id TEXT NOT NULL REFERENCES agents(agent_id), protocol_version INTEGER NOT NULL CHECK(protocol_version IN (1, 2, 3)))";
pub(in crate::storage) const V38_SESSION_OWNERS: &str = "DROP INDEX session_owners_by_agent;\nALTER TABLE session_owners RENAME TO session_owners_v37;\nCREATE TABLE session_owners(session_id TEXT PRIMARY KEY REFERENCES agent_sessions(session_id), agent_id TEXT NOT NULL REFERENCES agents(agent_id), protocol_version INTEGER NOT NULL CHECK(protocol_version IN (1, 2, 3, 4)));\nINSERT INTO session_owners SELECT session_id, agent_id, protocol_version FROM session_owners_v37;\nDROP TABLE session_owners_v37;\nCREATE INDEX session_owners_by_agent ON session_owners(agent_id, protocol_version, session_id);";
pub(in crate::storage) const AGENT_SESSIONS_BEFORE_V30: &str = "CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id))";
pub(in crate::storage) const AGENT_SESSIONS_BEFORE_V42: &str = "CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown')))";
pub(in crate::storage) const V42_AGENT_SESSIONS: &str = "DROP INDEX agent_sessions_by_leader;
PRAGMA legacy_alter_table=ON;
ALTER TABLE agent_sessions RENAME TO agent_sessions_v41;
CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')));
INSERT INTO agent_sessions SELECT session_id, config, created_at_ms, leader_session_id, origin FROM agent_sessions_v41;
DROP TABLE agent_sessions_v41;
CREATE INDEX agent_sessions_by_leader ON agent_sessions(leader_session_id);
PRAGMA legacy_alter_table=OFF;";
pub(in crate::storage) const TIMELINE_EVENTS_BEFORE_V31: &str = "CREATE TABLE timeline_events (session_id TEXT NOT NULL, branch_id TEXT NOT NULL, sequence INTEGER NOT NULL CHECK (sequence > 0), last_sequence INTEGER NOT NULL CHECK (last_sequence >= sequence), kind TEXT NOT NULL, body TEXT NOT NULL, event_id TEXT, PRIMARY KEY (session_id, branch_id, sequence), FOREIGN KEY (session_id, branch_id) REFERENCES timeline_branches(session_id, branch_id))";
pub(in crate::storage) const V27_COLUMNS: &str = "ALTER TABLE agent_sessions ADD COLUMN leader_session_id TEXT REFERENCES agent_sessions(session_id);
ALTER TABLE agents ADD COLUMN owner_session_id TEXT REFERENCES agent_sessions(session_id);";
pub(in crate::storage) const V30_COLUMNS: &str = "ALTER TABLE agent_sessions ADD COLUMN origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown'));
UPDATE agent_sessions SET origin='internal' WHERE leader_session_id IS NOT NULL;";
pub(in crate::storage) const V31_COLUMNS: &str =
    "ALTER TABLE timeline_events ADD COLUMN context_render INTEGER NOT NULL DEFAULT 0;
ALTER TABLE timeline_events ADD COLUMN context_state INTEGER NOT NULL DEFAULT 0;";
pub(in crate::storage) const WORKTREE_DIRECTORIES_BEFORE_V45: &str = "CREATE TABLE worktree_directories (repository TEXT NOT NULL, root TEXT NOT NULL, PRIMARY KEY (repository, root))";
pub(in crate::storage) const V45_COLUMNS: &str =
    "ALTER TABLE worktree_directories ADD COLUMN last_used_at_ms INTEGER";
pub(in crate::storage) const SESSION_WORKTREES_BEFORE_V55: &str = "CREATE TABLE session_worktrees (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), repository TEXT NOT NULL, root TEXT NOT NULL, subtree TEXT NOT NULL, PRIMARY KEY (session_id, repository, root), FOREIGN KEY (repository, root) REFERENCES worktree_directories(repository, root))";
pub(in crate::storage) const V55_COLUMNS: &str =
    "ALTER TABLE session_worktrees ADD COLUMN source_cwd TEXT";
pub(in crate::storage) const UPGRADES: [(u32, &[&str]); 47] = [
    (
        13,
        &[
            "session_files",
            "session_file_owners",
            "session_file_owners_by_file",
        ],
    ),
    (15, &["session_metadata"]),
    (16, &[]),
    (17, &[]),
    (18, &[]),
    (19, &[]),
    (20, &[]),
    (21, &[]),
    (
        22,
        &[
            "session_catalog",
            "session_catalog_by_activity",
            "session_catalog_with_preview",
        ],
    ),
    (23, &[]),
    (24, &[]),
    (25, &[]),
    (26, &["agents_by_owner", "agent_sessions_by_leader"]),
    (27, &["session_grants"]),
    (
        28,
        &["session_output_owners", "session_output_owners_by_path"],
    ),
    (29, &[]),
    (30, &["timeline_events_positions"]),
    (31, &["timeline_events_context"]),
    (
        32,
        &[
            "worktree_directories",
            "session_worktrees",
            "session_worktrees_by_directory",
        ],
    ),
    (33, &[]),
    (34, &["timeline_input_submissions"]),
    (
        35,
        &[
            "timeline_events_requests",
            "timeline_events_inputs",
            "timeline_events_users",
            "timeline_text",
            "timeline_text_partition",
            "timeline_text_fts",
            "timeline_text_delete",
            "timeline_text_tails",
        ],
    ),
    (
        36,
        &[
            "timeline_member_nodes",
            "timeline_member_roots",
            "timeline_member_origins",
            "timeline_member_terminals",
        ],
    ),
    (37, &[]),
    (38, &["timeline_array_elements"]),
    (
        39,
        &[
            "timeline_output_ids",
            "timeline_output_ids_by_position",
            "timeline_events_turns",
            "timeline_events_scopes",
            "timeline_events_source_positions",
        ],
    ),
    (40, &[]),
    (41, &[]),
    (42, &[]),
    (43, &[]),
    (44, &[]),
    (45, &[]),
    (46, &["timeline_events_branch_interrupts"]),
    (47, &[]),
    (48, &[]),
    (49, &[]),
    (
        50,
        &[
            "provider_query_records",
            "provider_query_records_by_state",
            "provider_query_records_by_kind",
            "provider_bundle",
            "provider_catalog_revision",
            "provider_models",
            "provider_models_by_model",
        ],
    ),
    (
        51,
        &[
            "provider_model_state",
            "provider_sources",
            "provider_bases",
            "provider_names",
            "provider_name_keys",
            "provider_models_by_position",
        ],
    ),
    (52, &[]),
    (53, &[]),
    (54, &["session_worktrees_origins"]),
    (55, &["session_catalog_by_workspace"]),
    (56, &["session_launch_keys"]),
    (57, &[]),
    (58, &[]),
    (59, &[]),
    (60, &[]),
];

pub(in crate::storage) const PLUGIN_RECORDS_SCHEMA: &[(&str, &str)] = &[(
    "plugin_records",
    "CREATE TABLE plugin_records (store TEXT NOT NULL, key TEXT NOT NULL, revision INTEGER NOT NULL CHECK (revision > 0), body TEXT NOT NULL, PRIMARY KEY (store, key))",
)];

pub(in crate::storage) const WORKSPACE_GRANTS_SCHEMA: &[(&str, &str)] = &[
    (
        "workspace_grants",
        "CREATE TABLE workspace_grants (workspace_root TEXT NOT NULL, path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), created_at_ms INTEGER NOT NULL, last_used_ms INTEGER, PRIMARY KEY (workspace_root, path, kind))",
    ),
    (
        "workspace_grants_by_workspace",
        "CREATE INDEX workspace_grants_by_workspace ON workspace_grants (workspace_root)",
    ),
];

pub(in crate::storage) const AGENT_SESSIONS_BEFORE_V69: &str = "CREATE TABLE agent_sessions (session_id TEXT NOT NULL PRIMARY KEY, config TEXT NOT NULL, created_at_ms INTEGER NOT NULL CHECK(created_at_ms >= 0), leader_session_id TEXT REFERENCES agent_sessions(session_id), origin TEXT NOT NULL DEFAULT 'unknown' CHECK (origin IN ('client', 'acp', 'internal', 'unknown', 'automation')))";
pub(in crate::storage) const V69_COLUMNS: &str = "ALTER TABLE agent_sessions ADD COLUMN archived_at_ms INTEGER CHECK (archived_at_ms IS NULL OR archived_at_ms >= 0);";

pub(in crate::storage) const SESSION_GRANTS_BEFORE_V67: &str = "CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path))";
pub(in crate::storage) const V67_SESSION_GRANTS: &str = "PRAGMA legacy_alter_table=ON;
ALTER TABLE session_grants RENAME TO session_grants_v66;
CREATE TABLE session_grants (session_id TEXT NOT NULL REFERENCES agent_sessions(session_id), path TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('file', 'dir')), mode TEXT NOT NULL CHECK (mode IN ('read', 'write')), PRIMARY KEY (session_id, path, kind));
INSERT INTO session_grants (session_id, path, kind, mode) SELECT session_id, path, kind, mode FROM session_grants_v66;
DROP TABLE session_grants_v66;
PRAGMA legacy_alter_table=OFF;";

pub(in crate::storage) fn upgrade_additive_format_in_place(
    connection: &Connection,
    from: u32,
) -> Result<()> {
    debug_assert!((FORMAT_BEFORE_CONTENT_COMPRESSION..FORMAT).contains(&from));
    let actual = schema(connection)?;
    if actual
        .iter()
        .any(|(name, sql)| name == "timeline_content" && sql == TIMELINE_CONTENT_BEFORE_V63)
    {
        connection.execute_batch(V63_COLUMNS).map_err(storage)?;
    }
    if actual
        .iter()
        .any(|(name, sql)| name == "session_grants" && sql == SESSION_GRANTS_BEFORE_V67)
    {
        connection
            .execute_batch(V67_SESSION_GRANTS)
            .map_err(storage)?;
    }
    if actual
        .iter()
        .any(|(name, sql)| name == "agent_sessions" && sql == AGENT_SESSIONS_BEFORE_V69)
    {
        connection.execute_batch(V69_COLUMNS).map_err(storage)?;
    }
    for (name, sql) in super::super::members::INDEXES
        .iter()
        .chain(WORKSPACE_GRANTS_SCHEMA)
        .chain(PLUGIN_RECORDS_SCHEMA)
    {
        if !actual.iter().any(|(existing, _)| existing == name) {
            connection.execute_batch(sql).map_err(storage)?;
        }
    }
    connection
        .execute_batch("DROP TABLE agent_store_format")
        .map_err(storage)?;
    connection
        .execute_batch(&format_table(FORMAT))
        .map_err(storage)?;
    connection
        .execute("INSERT INTO agent_store_format VALUES (?1)", [FORMAT])
        .map_err(storage)?;
    Ok(())
}

pub(in crate::storage) const TIMELINE_CONTENT_BEFORE_V63: &str = "CREATE TABLE timeline_content (session_id TEXT NOT NULL, hash BLOB NOT NULL CHECK (length(hash) = 32), kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (session_id, hash), FOREIGN KEY (session_id) REFERENCES agent_sessions(session_id))";
pub(in crate::storage) const V63_COLUMNS: &str =
    "ALTER TABLE timeline_content ADD COLUMN refs TEXT;
ALTER TABLE timeline_content ADD COLUMN encoding INTEGER NOT NULL DEFAULT 0;";

pub(in crate::storage) fn format_table(version: u32) -> String {
    format!(
        "CREATE TABLE agent_store_format (version INTEGER NOT NULL PRIMARY KEY CHECK (version = {version}))"
    )
}
pub(in crate::storage) fn legacy_v61_sql(name: &str, current: &'static str) -> &'static str {
    LEGACY_V61_OVERRIDES
        .iter()
        .find(|(override_name, _)| *override_name == name)
        .map_or(current, |(_, sql)| *sql)
}
pub(in crate::storage) fn schema_of(version: u32) -> Vec<(&'static str, String)> {
    if (FORMAT_BEFORE_CONTENT_COMPRESSION..=FORMAT).contains(&version) {
        return SCHEMA
            .iter()
            .chain(super::super::text::SCHEMA)
            .chain(super::super::members::SCHEMA)
            .chain(
                super::super::members::INDEXES
                    .iter()
                    .filter(|_| version >= FORMAT_MEMBER_INDEX),
            )
            .chain(
                WORKSPACE_GRANTS_SCHEMA
                    .iter()
                    .filter(|_| version >= FORMAT_WORKSPACE_GRANTS),
            )
            .chain(PLUGIN_RECORDS_SCHEMA.iter().filter(|_| version >= 76))
            .chain(super::super::arrays::SCHEMA)
            .chain(super::super::identities::SCHEMA)
            .map(|(name, sql)| {
                let sql = match *name {
                    "agent_store_format" => format_table(version),
                    "timeline_content" if version == FORMAT_BEFORE_CONTENT_COMPRESSION => {
                        TIMELINE_CONTENT_BEFORE_V63.to_owned()
                    }
                    "session_grants" if version < FORMAT_WORKSPACE_GRANTS => {
                        SESSION_GRANTS_BEFORE_V67.to_owned()
                    }
                    "agent_sessions" if version < FORMAT_SESSION_ARCHIVE => {
                        AGENT_SESSIONS_BEFORE_V69.to_owned()
                    }
                    _ => (*sql).to_owned(),
                };
                (*name, sql)
            })
            .collect();
    }
    SCHEMA
        .iter()
        .map(|&(name, sql)| (name, legacy_v61_sql(name, sql)))
        .chain(PROVIDER_V51.iter().copied().filter(|(name, _)| {
            version == 51 && !SCHEMA.iter().any(|(current, _)| current == name)
        }))
        .chain(super::super::text::LEGACY_SCHEMA_V61.iter().copied())
        .chain(super::super::members::SCHEMA.iter().copied())
        .chain(super::super::arrays::LEGACY_SCHEMA_V61.iter().copied())
        .chain(super::super::identities::LEGACY_SCHEMA_V61.iter().copied())
        .chain(
            LEGACY_INDEXES
                .iter()
                .filter(|(_, _, from, through)| *from <= version && version <= *through)
                .map(|&(name, sql, _, _)| (name, sql)),
        )
        .filter(|(name, _)| {
            !UPGRADES
                .iter()
                .any(|(from, added)| *from >= version && added.contains(name))
        })
        .map(|(name, sql)| {
            let sql = match name {
                "agent_store_format" => format_table(version),
                "agent_sessions" if version < 27 => AGENT_SESSIONS_BEFORE_V27.to_owned(),
                "agent_sessions" if version < 30 => AGENT_SESSIONS_BEFORE_V30.to_owned(),
                "agent_sessions" if version < 42 => AGENT_SESSIONS_BEFORE_V42.to_owned(),
                "worktree_directories" if version < 45 => {
                    WORKTREE_DIRECTORIES_BEFORE_V45.to_owned()
                }
                "session_worktrees" if version < 55 => SESSION_WORKTREES_BEFORE_V55.to_owned(),
                "session_owners" if version < 41 => SESSION_OWNERS_BEFORE_V38.to_owned(),
                "agents" if version < 27 => AGENTS_BEFORE_V27.to_owned(),
                "timeline_events" if version < 31 => TIMELINE_EVENTS_BEFORE_V31.to_owned(),
                "timeline_events_requests" | "timeline_events_inputs" | "timeline_events_users"
                    if version < 38 =>
                {
                    sql.split(" WHERE ")
                        .next()
                        .expect("index definition")
                        .to_owned()
                }
                _ if version == 51 && name.starts_with("provider_") => PROVIDER_V51
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map_or(sql, |(_, sql)| *sql)
                    .to_owned(),
                _ => sql.to_owned(),
            };
            (name, sql)
        })
        .collect()
}

pub(in crate::storage) fn main_schema(version: u32) -> Vec<(&'static str, String)> {
    schema_of(36)
        .into_iter()
        .map(|(name, sql)| {
            let sql = match name {
                "agent_store_format" => format_table(version),
                "session_owners" if version == 38 => SCHEMA
                    .iter()
                    .find(|(name, _)| *name == "session_owners")
                    .expect("owner schema")
                    .1
                    .to_owned(),
                _ => sql,
            };
            (name, sql)
        })
        .collect()
}

pub(in crate::storage) fn resume_schema(version: u32) -> Vec<(&'static str, String)> {
    schema_of(44)
        .into_iter()
        .chain(
            LEGACY_V61_OVERRIDES
                .iter()
                .filter(|(name, _)| *name == "timeline_events_branch_interrupts")
                .map(|(name, sql)| (*name, (*sql).to_owned())),
        )
        .map(|(name, sql)| {
            let sql = match name {
                "agent_store_format" => format_table(version),
                "agent_sessions" if version == 42 => AGENT_SESSIONS_BEFORE_V42.to_owned(),
                _ => sql,
            };
            (name, sql)
        })
        .collect()
}

pub(in crate::storage) fn same_schema(
    actual: &[(String, String)],
    mut expected: Vec<(&str, String)>,
) -> bool {
    debug_assert!(
        actual.is_sorted_by(|a, b| a.0 <= b.0),
        "actual schema must be sorted by name"
    );
    expected.sort_unstable();
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected)
            .all(|((name, sql), (expected_name, expected_sql))| {
                name == expected_name && *sql == expected_sql
            })
}
pub(in crate::storage) const DERIVED_INDEXES: &[(&str, &str)] = &[
    (
        "timeline_events_by_kind",
        "CREATE INDEX IF NOT EXISTS timeline_events_by_kind ON timeline_events(session_id, branch_id, kind, sequence, uuid_id, event_id)",
    ),
    (
        "agent_sessions_session_id_nocase",
        "CREATE INDEX IF NOT EXISTS agent_sessions_session_id_nocase ON agent_sessions(session_id COLLATE NOCASE)",
    ),
    (
        "agent_sessions_session_id_non_ascii_word",
        "CREATE INDEX IF NOT EXISTS agent_sessions_session_id_non_ascii_word ON agent_sessions(session_id) WHERE session_id GLOB '*[^0-9A-Za-z_-]*'",
    ),
];
pub(in crate::storage) const LEGACY_DERIVED_INDEXES: &[(&str, &str)] = &[
    (
        "timeline_events_by_kind",
        "CREATE INDEX IF NOT EXISTS timeline_events_by_kind ON timeline_events(session_id, branch_id, kind, sequence, event_id)",
    ),
    (
        "agent_sessions_session_id_nocase",
        "CREATE INDEX IF NOT EXISTS agent_sessions_session_id_nocase ON agent_sessions(session_id COLLATE NOCASE)",
    ),
    (
        "agent_sessions_session_id_non_ascii_word",
        "CREATE INDEX IF NOT EXISTS agent_sessions_session_id_non_ascii_word ON agent_sessions(session_id) WHERE session_id GLOB '*[^0-9A-Za-z_-]*'",
    ),
];
pub(in crate::storage) const RETIRED_DERIVED_INDEXES: &[&str] =
    &["timeline_history_anchors", "timeline_policy_turns"];
pub(in crate::storage) fn schema(connection: &Connection) -> Result<Vec<(String, String)>> {
    let derived = DERIVED_INDEXES
        .iter()
        .map(|(name, _)| *name)
        .chain(RETIRED_DERIVED_INDEXES.iter().copied())
        .collect::<Vec<_>>();
    let placeholders = vec!["?"; derived.len()].join(",");
    let mut query = connection
        .prepare(&format!(
            "SELECT name, sql FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite_%' AND name NOT IN ({placeholders})
               AND name NOT IN (SELECT name FROM pragma_table_list WHERE type='shadow' AND name LIKE 'timeline_text_fts_%') ORDER BY name"
        ))
        .map_err(storage)?;
    let objects = query
        .query_map(rusqlite::params_from_iter(derived), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage)?;
    Ok(objects)
}
pub(in crate::storage) fn known_format(
    actual: &[(String, String)],
    marker: Option<i64>,
) -> Option<u32> {
    let matches = |version: u32| same_schema(actual, schema_of(version));
    if let Some(marker) = marker
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value <= FORMAT)
        && matches(marker)
    {
        return Some(marker);
    }
    (FORMAT_BEFORE_CONTENT_COMPRESSION..=FORMAT)
        .chain([LEGACY_V61_FORMAT])
        .chain(UPGRADES.iter().map(|(from, _)| *from))
        .find(|version| matches(*version))
        .or_else(|| {
            [42, 43, 44]
                .into_iter()
                .find(|version| same_schema(actual, resume_schema(*version)))
        })
        .or_else(|| {
            [37, 38]
                .into_iter()
                .find(|version| same_schema(actual, main_schema(*version)))
        })
}
pub(in crate::storage) fn markers(connection: &Connection) -> Result<Vec<i64>> {
    connection
        .prepare("SELECT version FROM agent_store_format")
        .map_err(storage)?
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(storage)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage)
}

pub(in crate::storage) fn storage(error: impl std::fmt::Display + 'static) -> AgentError {
    let sqlite = (&error as &dyn std::any::Any).downcast_ref::<rusqlite::Error>();
    match sqlite.and_then(rusqlite::Error::sqlite_error_code) {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            AgentError::StorageBusy(error.to_string())
        }
        _ => AgentError::Storage(error.to_string()),
    }
}

pub(in crate::storage) fn violations(
    connection: &Connection,
) -> Result<BTreeMap<(String, String), i64>> {
    let mut counts = BTreeMap::new();
    let mut check = connection
        .prepare("SELECT * FROM pragma_foreign_key_check")
        .map_err(storage)?;
    let mut rows = check.query([]).map_err(storage)?;
    while let Some(row) = rows.next().map_err(storage)? {
        let table: String = row.get(0).map_err(storage)?;
        let parent: String = row.get(2).map_err(storage)?;
        *counts.entry((table, parent)).or_insert(0) += 1;
    }
    Ok(counts)
}

pub(in crate::storage) fn grew(
    after: BTreeMap<(String, String), i64>,
    before: &BTreeMap<(String, String), i64>,
) -> Option<(String, String, i64, i64)> {
    after.into_iter().find_map(|(pair, count)| {
        let found = before.get(&pair).copied().unwrap_or(0);
        (count > found).then_some((pair.0, pair.1, found, count))
    })
}
