use crate::{
    Error, Outcome, Result,
    source::{SessionData, fingerprint},
};
use dim_agent_capabilities::file_storage::{
    Bytes, FileError, FileStorage, PathRequest, Permissions, ReadRequest, RemoveTarget, RootRef,
    UpdateRequest, WriteRequest,
};
use dim_agent_runtime::{BranchRecord, SessionConfig, StoredEvent};
use dim_agent_types::*;
use dim_app_server::storage::{DatabaseLease, SqliteStorage};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

fn legacy_millis(text: &str) -> Result<u64> {
    let instant = dim_agent_capabilities::timestamp::parse(text)
        .map_err(|_| Error::Object("Legacy message timestamp is invalid".into()))?;
    u64::try_from(dim_agent_capabilities::timestamp::millis(instant))
        .map_err(|_| Error::Object("Legacy message timestamp is before the Unix epoch".into()))
}

pub(crate) fn rejected(message: impl Into<String>) -> FileError {
    FileError::rejected("migration", message)
}

pub(crate) fn failure(_: impl std::fmt::Display) -> Error {
    Error::Target(
        "Native migration storage operation failed; source and committed objects are preserved"
            .into(),
    )
}

pub(crate) struct Native {
    pub db: Mutex<Connection>,
    pub files: Arc<FileStorage>,
    home: PathBuf,
    pub directory: PathBuf,
    _lease: DatabaseLease,
}

impl Native {
    pub async fn open(files: Arc<FileStorage>, directory: &Path) -> Result<Self> {
        let home = PathBuf::from(files.root_path(RootRef { root: 0 }).await?.path);
        if !directory.as_os_str().is_empty() {
            files
                .create_directory(PathRequest {
                    path: home.join(directory).to_string_lossy().into_owned(),
                })
                .await?;
        }
        let path = home.join(directory).join("dimcode.sqlite");
        if path.is_file() {
            dim_app_server::storage::migrate_store(path.clone()).map_err(|error| {
                Error::Target(format!(
                    "Cannot migrate native target store: {error}; target preserved"
                ))
            })?;
        }
        let storage = SqliteStorage::open(path.clone()).map_err(|error| {
            Error::Target(format!(
                "Cannot open native target store: {error}; target preserved"
            ))
        })?;
        storage.close().await.map_err(failure)?;
        let (path, lease) = DatabaseLease::try_acquire_existing(&path)
            .map_err(failure)?
            .ok_or_else(|| {
                Error::Target(
                    "Target store is in use; close target clients before importing".into(),
                )
            })?;
        let (checked, version) = SqliteStorage::open_read_only(path.clone()).map_err(failure)?;
        checked.close().await.map_err(failure)?;
        if version != dim_app_server::storage::STORE_FORMAT {
            return Err(Error::Target(format!(
                "Migration requires native storage format {}; target preserved",
                dim_app_server::storage::STORE_FORMAT
            )));
        }
        let db = Connection::open(path).map_err(failure)?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")
            .map_err(failure)?;
        Ok(Self {
            db: Mutex::new(db),
            files,
            home,
            directory: directory.to_owned(),
            _lease: lease,
        })
    }

    pub async fn put_file(
        &self,
        name: &str,
        bytes: Vec<u8>,
        cancel: &CancellationToken,
    ) -> Result<(String, String)> {
        let container = self.directory.join("dimcode.sqlite.session-files");
        self.files
            .create_directory(PathRequest {
                path: self.home.join(&container).to_string_lossy().into_owned(),
            })
            .await?;
        let id = uuid::Uuid::new_v4().to_string();
        let directory = container.join(&id);
        self.files
            .create_directory(PathRequest {
                path: self.home.join(&directory).to_string_lossy().into_owned(),
            })
            .await?;
        let relative = directory.join(name);
        let path = self.home.join(&relative).to_string_lossy().into_owned();
        let bytes = Arc::new(Mutex::new(bytes));
        let offset = Arc::new(Mutex::new(0usize));
        let file_cancel = cancel.clone();
        let written = FileStorage::write_with_cancel(
            &self.files,
            &file_cancel,
            WriteRequest {
                path: path.clone(),
                permissions: Permissions::PrivateReadOnly,
            },
            move || {
                let bytes = bytes.clone();
                let offset = offset.clone();
                let cancel = cancel.clone();
                Box::pin(async move {
                    if cancel.is_cancelled() {
                        return Err(FileError::cancelled());
                    }
                    let bytes = bytes.lock().unwrap();
                    let mut offset = offset.lock().unwrap();
                    if *offset == bytes.len() {
                        return Ok(None);
                    }
                    let end = (*offset + 64 * 1024).min(bytes.len());
                    let chunk = bytes[*offset..end].to_vec();
                    *offset = end;
                    Ok(Some(Bytes::new(chunk)))
                })
            },
        )
        .await;
        if written.is_err() {
            FileStorage::remove_with_cancel(
                &self.files,
                &CancellationToken::new(),
                RemoveTarget::Path {
                    path: self.home.join(&directory).to_string_lossy().into_owned(),
                },
            )
            .await?;
        }
        written?;
        Ok((id, path))
    }

    pub(crate) fn at(&self, relative: impl AsRef<Path>) -> String {
        self.home.join(relative).to_string_lossy().into_owned()
    }

    pub async fn discard_files(&self, ids: &[String]) -> Result<()> {
        for id in ids {
            let owned: bool = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_file_owners WHERE file_id=?1)",
                    [id],
                    |row| row.get(0),
                )
                .map_err(failure)?;
            if !owned {
                FileStorage::remove_with_cancel(
                    &self.files,
                    &CancellationToken::new(),
                    RemoveTarget::Path {
                        path: self
                            .home
                            .join(&self.directory)
                            .join("dimcode.sqlite.session-files")
                            .join(id)
                            .to_string_lossy()
                            .into_owned(),
                    },
                )
                .await?;
            }
        }
        Ok(())
    }

    pub fn document(&self, source: &str) -> Result<Option<Value>> {
        let text: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT document FROM settings_documents WHERE source=?1",
                [source],
                |r| r.get(0),
            )
            .optional()
            .map_err(failure)?;
        text.map(|text| serde_json::from_str(&text).map_err(failure))
            .transpose()
    }

    pub fn save_document(db: &Connection, source: &str, document: &Value) -> Result<()> {
        db.execute("INSERT INTO settings_documents VALUES (?1,1,?2,'migration') ON CONFLICT(source) DO UPDATE SET version=version+1,document=excluded.document WHERE settings_documents.document!=excluded.document",
            params![source, serde_json::to_string(document).map_err(failure)?]).map_err(failure)?;
        Ok(())
    }

    pub async fn fill(
        &self,
        source: &str,
        fields: Value,
        cancel: &CancellationToken,
    ) -> Result<BTreeMap<String, String>> {
        let key = format!("user/{source}");
        let mut document = self.settings(source, cancel).await?;
        let stored: Option<(i64, String)> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT version,imported_revision FROM settings_documents WHERE source=?1",
                [&key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(failure)?;
        let coverage_key = format!("migration/settings/{source}");
        let previous = self.document(&coverage_key)?;
        let mut configured: std::collections::BTreeSet<String> = previous
            .as_ref()
            .and_then(|value| value.get("fields"))
            .map(|value| serde_json::from_value(value.clone()).map_err(failure))
            .transpose()?
            .unwrap_or_default();
        let current = document
            .as_object()
            .ok_or_else(|| Error::Object("Non-object target settings are preserved".into()))?;
        if previous.as_ref().is_none_or(|value| {
            value["version"].as_i64() != stored.as_ref().map(|(version, _)| *version)
        }) {
            match &stored {
                Some((1, origin)) if origin == "missing" => {}
                _ => configured.extend(current.keys().cloned()),
            }
        }
        let fields = fields
            .as_object()
            .ok_or_else(|| Error::Object("Invalid converted settings".into()))?;
        let mut grouped = document.clone();
        for (field, value) in fields {
            if !configured.contains(field) {
                grouped[field] = value.clone();
            }
        }
        let valid_group = validate_settings(source, &grouped).is_ok();
        let mut result = BTreeMap::new();
        for (field, value) in fields {
            let status = if configured.contains(field) {
                if document.get(field) == Some(value) {
                    "unchanged"
                } else {
                    "conflict"
                }
            } else {
                let mut candidate = document.clone();
                candidate[field] = value.clone();
                if valid_group || validate_settings(source, &candidate).is_ok() {
                    document = candidate;
                    configured.insert(field.clone());
                    "imported"
                } else {
                    "rejected"
                }
            };
            result.insert(field.clone(), status.to_owned());
        }
        if valid_group && result.values().any(|status| status == "imported") {
            document = grouped;
        }
        if result.values().any(|s| s == "imported") {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(failure)?;
            Self::save_document(&tx, &key, &document)?;
            let version: i64 = tx
                .query_row(
                    "SELECT version FROM settings_documents WHERE source=?1",
                    [&key],
                    |row| row.get(0),
                )
                .map_err(failure)?;
            Self::save_document(
                &tx,
                &coverage_key,
                &json!({"version":version,"fields":configured}),
            )?;
            tx.commit().map_err(failure)?;
        }
        Ok(result)
    }

    pub async fn settings(&self, source: &str, _cancel: &CancellationToken) -> Result<Value> {
        let key = format!("user/{source}");
        let document = match self.document(&key)? {
            Some(value) => value,
            None => match self
                .files
                .read(ReadRequest {
                    path: self
                        .home
                        .join(format!("{source}.json"))
                        .to_string_lossy()
                        .into_owned(),
                    offset: None,
                    length: None,
                })
                .await?
                .data
            {
                None => json!({}),
                Some(data) => {
                    let bytes = data
                        .decode()
                        .map_err(|error| Error::Object(error.to_string()))?;
                    serde_json::from_slice(&bytes).map_err(|_| {
                        Error::Object("Invalid target settings are preserved".into())
                    })?
                }
            },
        };
        Ok(document)
    }

    pub async fn plugin(
        &self,
        name: &str,
        enabled: bool,
        cancel: &CancellationToken,
    ) -> Result<Outcome> {
        let receipt = format!("migration/plugin/{name}");
        let previous = self.document(&receipt)?;
        if let Some(previous) = &previous {
            if previous["enabled"] != enabled {
                return Ok(Outcome::Conflict);
            }
            if previous["complete"] == true {
                return Ok(Outcome::AlreadyImported);
            }
        }
        let path = self.at("plugins.json");
        let outcome = Arc::new(Mutex::new(None));
        let slot = outcome.clone();
        let receipt_key = receipt.clone();
        let receipt_value = receipt.clone();
        let previous_receipt = previous.clone();
        let plugin = name.to_owned();
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Self::save_document(
            &self.db.lock().unwrap(),
            &receipt_key,
            &json!({"enabled":enabled,"complete":false}),
        )?;
        FileStorage::update_with_cancel(
            &self.files,
            &CancellationToken::new(),
            UpdateRequest { path },
            move |current| {
                let slot = slot.clone();
                let plugin = plugin.clone();
                let previous_receipt = previous_receipt.clone();
                Box::pin(async move {
                    let mut record: Value = match current {
                        None => json!({"version":1,"names":{}}),
                        Some(data) => {
                            let bytes =
                                data.decode().map_err(|error| rejected(error.to_string()))?;
                            serde_json::from_slice(&bytes).map_err(|_| {
                                rejected("Invalid target plugin configuration is preserved")
                            })?
                        }
                    };
                    if record["version"] != 1
                        || !record.is_object()
                        || record
                            .as_object()
                            .unwrap()
                            .keys()
                            .any(|key| !["version", "installed", "names"].contains(&key.as_str()))
                    {
                        return Err(rejected(
                            "Unsupported target plugin configuration is preserved",
                        ));
                    }
                    if record.get("names").is_none() {
                        record["names"] = json!({});
                    }
                    let names = record["names"]
                        .as_object_mut()
                        .ok_or_else(|| rejected("Invalid target plugin choices are preserved"))?;
                    if previous_receipt.is_some() {
                        if names.get(&plugin) == Some(&json!({"off":!enabled})) {
                            *slot.lock().unwrap() = Some(Outcome::AlreadyImported);
                        } else {
                            *slot.lock().unwrap() = Some(Outcome::Conflict);
                        }
                        return Ok(None);
                    }
                    if names.contains_key(&plugin) {
                        *slot.lock().unwrap() = Some(Outcome::Conflict);
                        return Ok(None);
                    }
                    names.insert(plugin, json!({"off":!enabled}));
                    *slot.lock().unwrap() = Some(Outcome::Imported);
                    let bytes = serde_json::to_vec_pretty(&record)
                        .map_err(|error| rejected(error.to_string()))?;
                    Ok(Some(Bytes::new(bytes)))
                })
            },
        )
        .await?;
        let outcome = outcome.lock().unwrap().take().expect("one plugin outcome");
        if outcome == Outcome::Imported {
            Self::save_document(
                &self.db.lock().unwrap(),
                &receipt_value,
                &json!({"enabled":enabled,"complete":true}),
            )?;
        }
        Ok(outcome)
    }

    pub fn session_receipt(
        &self,
        id: &impl serde::Serialize,
        digest: &str,
    ) -> Result<Option<(Outcome, String)>> {
        let key = format!("migration/session/{}", fingerprint(&id)?);
        let Some(receipt) = self.document(&key)? else {
            return Ok(None);
        };
        let session = receipt["session"]
            .as_str()
            .ok_or_else(|| Error::Target("Invalid migration receipt; target preserved".into()))?
            .to_owned();
        let exists: bool = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_sessions WHERE session_id=?1)",
                [&session],
                |r| r.get(0),
            )
            .map_err(failure)?;
        Ok(Some((
            if !exists {
                Outcome::Deleted
            } else if receipt["digest"] == digest {
                Outcome::AlreadyImported
            } else {
                Outcome::Conflict
            },
            session,
        )))
    }

    pub fn link_session_parents<'a>(
        &self,
        links: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Result<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(failure)?;
        {
            let mut update = tx.prepare(
                "WITH RECURSIVE ancestors(id) AS (
                   SELECT ?2 UNION
                   SELECT s.leader_session_id FROM agent_sessions s JOIN ancestors a ON s.session_id=a.id
                   WHERE s.leader_session_id IS NOT NULL
                 )
                 UPDATE agent_sessions SET leader_session_id=?2
                 WHERE session_id=?1 AND origin='internal' AND leader_session_id IS NULL
                   AND NOT EXISTS (SELECT 1 FROM ancestors WHERE id=?1)",
            ).map_err(failure)?;
            for (child, parent) in links {
                update.execute(params![child, parent]).map_err(failure)?;
            }
        }
        tx.commit().map_err(failure)
    }

    pub fn session(&self, data: &SessionData, digest: &str, files: &[String]) -> Result<String> {
        let now = dim_agent_runtime::core::unix_millis();
        let transcript = legacy_transcript(data, now)?;
        self.write_session(&transcript, Some(data), &data.id, digest, files, now)
    }

    pub fn import(&self, transcript: &crate::import::ImportedSession) -> Result<Outcome> {
        let identity = (&transcript.source, &transcript.source_id);
        let digest = fingerprint(transcript)?;
        if let Some((outcome, _)) = self.session_receipt(&identity, &digest)? {
            return Ok(outcome);
        }
        self.write_session(
            transcript,
            None,
            &identity,
            &digest,
            &[],
            dim_agent_runtime::core::unix_millis(),
        )?;
        Ok(Outcome::Imported)
    }

    fn write_session(
        &self,
        transcript: &crate::import::ImportedSession,
        legacy: Option<&SessionData>,
        identity: &impl serde::Serialize,
        digest: &str,
        files: &[String],
        now: u64,
    ) -> Result<String> {
        let session = uuid::Uuid::new_v4().to_string();
        let events = facts_for(transcript, now)?;
        let mut connection = self.db.lock().unwrap();
        let tx = connection.transaction().map_err(failure)?;
        let agent: Option<String> = tx
            .query_row("SELECT agent_id FROM agents WHERE is_default=1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(failure)?;
        let agent = match agent {
            Some(id) => id,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let profile = AgentProfile {
                    name: "default".into(),
                    description: String::new(),
                    system_prompt: String::new(),
                    tools: None,
                    skills: None,
                    model: None,
                };
                tx.execute(
                    "INSERT INTO agents(agent_id, profile, is_default) VALUES (?1,?2,1)",
                    params![id, serde_json::to_string(&profile).map_err(failure)?],
                )
                .map_err(failure)?;
                id
            }
        };
        let mut config = SessionConfig {
            cwd: transcript.cwd.clone(),
            tools: None,
            permission_policy: PermissionPolicy {
                preset: PermissionPreset::WorkspaceWrite,
                ..Default::default()
            },
            ..Default::default()
        };
        let profile: String = tx
            .query_row(
                "SELECT profile FROM agents WHERE agent_id=?1",
                [&agent],
                |row| row.get(0),
            )
            .map_err(failure)?;
        let profile: AgentProfile = serde_json::from_str(&profile).map_err(failure)?;
        config.system_prompt = profile.system_prompt;
        config.tools = profile.tools;
        config.skills = profile.skills;
        if let Some(model) = legacy.and_then(|data| data.model.as_ref()) {
            config.model.provider_id = model.provider_id.clone();
            config.model.model_id = model.model_id.clone();
        } else if let Some(model) = profile.model {
            config.model.provider_id = model.provider_id;
            config.model.model_id = model.model_id;
        } else if let Some((provider, model)) = tx
            .query_row(
                "SELECT provider_id,model_id FROM provider_selections WHERE scope='global'",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(failure)?
        {
            config.model.provider_id = provider;
            config.model.model_id = model;
        }
        let now = dim_agent_runtime::core::unix_millis();
        tx.execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) \
             VALUES (?1,?2,?3,?4)",
            params![
                session,
                serde_json::to_string(&config).map_err(failure)?,
                i64::try_from(now).map_err(failure)?,
                legacy
                    .map_or(dim_app_server::protocol::SessionOrigin::Unknown, |data| {
                        data.origin
                    })
                    .as_str(),
            ],
        )
        .map_err(failure)?;
        tx.execute(
            "INSERT INTO session_owners VALUES (?1,?2,?3)",
            params![
                session,
                agent,
                i64::from(dim_app_server::protocol::PROTOCOL_VERSION)
            ],
        )
        .map_err(failure)?;
        let branch = BranchRecord {
            id: ROOT_BRANCH_ID.into(),
            parent: None,
            branch_point: None,
            create_anchor: None,
            title: None,
        };
        tx.execute(
            "INSERT INTO timeline_branches VALUES (?1,'main',?2,?3)",
            params![
                session,
                serde_json::to_string(&branch).map_err(failure)?,
                i64::try_from(events.len()).map_err(failure)?
            ],
        )
        .map_err(failure)?;
        for record in events {
            dim_app_server::storage::insert_imported_event(&tx, &session, ROOT_BRANCH_ID, &record)
                .map_err(failure)?;
        }
        dim_app_server::storage::initialize_session_catalog(&tx, &session).map_err(failure)?;
        dim_app_server::storage::initialize_session_text_index(&tx, &session).map_err(failure)?;
        dim_app_server::storage::initialize_session_member_index(&tx, &session).map_err(failure)?;
        dim_app_server::storage::initialize_session_output_id_index(&tx, &session)
            .map_err(failure)?;
        if let Some(title) = &transcript.title {
            tx.execute(
                "INSERT INTO session_metadata VALUES (?1,1,?2,'manual')",
                params![session, title],
            )
            .map_err(failure)?;
        }
        for id in files {
            tx.execute("INSERT INTO session_files VALUES (?1,NULL,NULL)", [id])
                .map_err(failure)?;
            tx.execute(
                "INSERT INTO session_file_owners VALUES (?1,?2)",
                params![session, id],
            )
            .map_err(failure)?;
        }
        Self::save_document(
            &tx,
            &format!("migration/session/{}", fingerprint(identity)?),
            &json!({"digest":digest,"session":session}),
        )?;
        tx.commit().map_err(failure)?;
        Ok(session)
    }
}

fn legacy_transcript(data: &SessionData, now: u64) -> Result<crate::import::ImportedSession> {
    let mut records = Vec::with_capacity(data.records.len());
    for record in &data.records {
        let at = match record.created_at.as_deref() {
            Some(text) => legacy_millis(text)?,
            None => now,
        };
        let parts = match &record.message.content {
            MessageContent::Parts(parts) => parts.clone(),
            MessageContent::Text(text) => vec![MessagePart::Text {
                provider_metadata: None,
                text: text.clone(),
                start_time: None,
                end_time: None,
            }],
        };
        records.push(crate::import::Record {
            role: match record.message.role {
                Role::User => crate::import::Role::User,
                Role::Assistant => crate::import::Role::Assistant,
                Role::ToolResult => crate::import::Role::Tool,
            },
            at,
            source_id: record.id.clone(),
            in_context: record.in_context,
            parts,
            content: Some(record.message.content.clone()),
        });
    }
    Ok(crate::import::ImportedSession {
        version: crate::import::TRANSCRIPT_VERSION,
        source: "migration".into(),
        source_id: data.id.clone(),
        cwd: data.cwd.clone(),
        title: data.title.clone(),
        model: None,
        provenance: Some(crate::import::Provenance {
            event: "migration/imported".into(),
            data: serde_json::json!({
                "version": 1,
                "source": "legacy-session",
                "sourceSessionId": data.id,
                "meaning": "Imported history; historical execution is not resumed",
            }),
            tag: "migration:legacy-import".into(),
            record_tag: "legacy-message".into(),
            strategy: "migration".into(),
            context_source: Some("legacy-effective-context".into()),
            label: "legacy".into(),
        }),
        records,
    })
}

fn facts_for(transcript: &crate::import::ImportedSession, now: u64) -> Result<Vec<StoredEvent>> {
    let facts = crate::import::facts_at(transcript, now).map_err(|error| {
        use crate::import::{ImportError, RefusalKind};
        let oversized = || {
            Error::Object(
                "Converted history record exceeds the native 8 MiB migration limit; \
                     Session retained in source"
                    .into(),
            )
        };
        match &error {
            ImportError::OversizedHistory => oversized(),
            ImportError::Refused { refusals }
                if refusals
                    .iter()
                    .any(|refusal| refusal.kind == RefusalKind::OversizedRecord) =>
            {
                oversized()
            }
            ImportError::Refused { .. } => {
                Error::Deferred(format!("{error:?}; Session retained in source"))
            }
            _ => Error::Object(format!("{error:?}")),
        }
    })?;
    Ok(facts
        .into_iter()
        .map(|fact| StoredEvent {
            event: Arc::new(fact.event),
            trace: None,
            batch_end: fact.batch_end,
        })
        .collect())
}

fn validate_settings(source: &str, value: &Value) -> Result<()> {
    let invalid = || {
        Error::Object(
            "Converted settings have no valid native representation; target preserved".into(),
        )
    };
    let fields = value.as_object().ok_or_else(invalid)?;
    match source {
        "mcp" => {
            use dim_app_server::settings::BusinessDocument;
            let document: dim_app_server::mcp::config::McpSettings =
                serde_json::from_value(value.clone()).map_err(|_| invalid())?;
            document.validate().map_err(|_| invalid())?;
        }
        "collaboration" => {
            let valid = match value["mode"].as_str() {
                Some("agent" | "inherit") => fields.len() == 1,
                Some("fixed") => {
                    fields.len() == 2
                        && value["model"].as_object().is_some_and(|model| {
                            model.len() == 2
                                && ["providerId", "modelId"].iter().all(|key| {
                                    model
                                        .get(*key)
                                        .and_then(Value::as_str)
                                        .is_some_and(|value| !value.is_empty())
                                })
                        })
                }
                _ => false,
            };
            if !valid {
                return Err(invalid());
            }
        }
        "permission" => {
            if fields.len() != 1 {
                return Err(invalid());
            }
            let rules: Vec<CommandRule> =
                serde_json::from_value(value["commandRules"].clone()).map_err(|_| invalid())?;
            if rules.iter().any(|rule| {
                rule.command.split_whitespace().next().is_none()
                    || rule.command.contains(COMMAND_SEPARATORS)
            }) {
                return Err(invalid());
            }
        }
        "skills" => {
            if !value["disabledSkillIds"].as_array().is_some_and(|ids| {
                ids.iter()
                    .all(|id| id.as_str().is_some_and(|id| !id.trim().is_empty()))
            }) {
                return Err(invalid());
            }
            if let Some(roots) = value.get("pluginSkills")
                && !roots.as_object().is_some_and(|roots| {
                    roots.iter().all(|(id, root)| {
                        !id.trim().is_empty()
                            && root
                                .as_str()
                                .is_some_and(|path| Path::new(path).is_absolute())
                    })
                })
            {
                return Err(invalid());
            }
        }
        "web" => {
            let service = &value["searchService"];
            let dim_oauth = service
                .as_object()
                .is_some_and(|s| s.len() == 1 && s.get("kind") == Some(&json!("dim-oauth")));
            let brave = service["kind"] == "brave"
                && service["apiKey"]
                    .as_str()
                    .is_some_and(|key| !key.is_empty())
                && service.get("endpoint").is_none_or(|url| {
                    url.as_str().is_some_and(|raw| {
                        reqwest::Url::parse(raw).is_ok_and(|url| {
                            matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                        })
                    })
                });
            if !dim_oauth && !brave {
                return Err(invalid());
            }
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_v13_mcp_group_with_a_broken_entry_validates() {
        validate_settings(
            "mcp",
            &json!({"mcpServers": {
                "good": {"command": "server"},
                "broken": {"command": ""}
            }}),
        )
        .unwrap();
        assert!(
            validate_settings("mcp", &json!({"mcpServers": {"": {"command": "server"}}})).is_err()
        );
    }

    #[test]
    fn a_legacy_leap_second_keeps_its_milliseconds() {
        assert_eq!(
            legacy_millis("2016-12-31T23:59:60Z").unwrap(),
            1_483_228_800_000
        );
    }

    #[test]
    fn a_legacy_pre_epoch_fraction_is_rejected() {
        assert!(legacy_millis("1969-12-31T23:59:59.999999999Z").is_err());
    }
}

#[cfg(test)]
mod native_tests {
    use super::*;
    use dim_agent_capabilities::file_storage::FileStoragePlugin;
    use rutis::Ctx;
    use rutis::host::CtxHost;

    #[cfg(unix)]
    #[tokio::test]
    async fn offline_writer_excludes_daemon_on_the_real_database_until_drop() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().canonicalize().unwrap();
        let database = home.join("history.db");
        let alias = home.join("dimcode.sqlite");
        SqliteStorage::open(database.clone())
            .unwrap()
            .close()
            .await
            .unwrap();
        std::os::unix::fs::symlink(&database, &alias).unwrap();
        let root = Ctx::root().unwrap();
        let plugin = root.plugin(FileStoragePlugin::new(vec![home]));
        (&plugin).await.unwrap();
        let files = root.get::<FileStorage>().unwrap();
        let writer = Native::open(files, Path::new("")).await.unwrap();
        let Err(error) = SqliteStorage::open(database.clone()) else {
            panic!("daemon acquired the database while the offline writer was active");
        };
        assert!(
            error.to_string().contains("another process owns"),
            "{error}"
        );
        drop(writer);
        let daemon = SqliteStorage::open(database).unwrap();
        assert!(
            DatabaseLease::try_acquire_existing(&alias)
                .unwrap()
                .is_none()
        );
        daemon.close().await.unwrap();
        plugin.dispose().await.unwrap();
        root.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn discard_files_uses_the_configured_target_directory() {
        let directory = tempfile::tempdir().unwrap();
        let root = Ctx::root().unwrap();
        let plugin = root.plugin(FileStoragePlugin::new(vec![
            directory.path().canonicalize().unwrap(),
        ]));
        (&plugin).await.unwrap();
        let files = root.get::<FileStorage>().unwrap();
        let native = Native::open(files, Path::new("rust")).await.unwrap();
        let path = directory
            .path()
            .join("rust/dimcode.sqlite.session-files/attachments/data");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"attachment").unwrap();
        native.discard_files(&["attachments".into()]).await.unwrap();
        assert!(!path.exists());
        plugin.dispose().await.unwrap();
        root.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn blocked_plugin_choice_settles_after_interrupt_while_preserving_conflicts() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().canonicalize().unwrap();
        let root = Ctx::root().unwrap();
        let plugin = root.plugin(FileStoragePlugin::new(vec![home.clone()]));
        (&plugin).await.unwrap();
        let files = root.get::<FileStorage>().unwrap();
        let native = Native::open(files.clone(), Path::new("rust"))
            .await
            .unwrap();
        let plugins_path = native.at("plugins.json");

        let pre_cancelled = CancellationToken::new();
        pre_cancelled.cancel();
        assert!(matches!(
            native.plugin("pre-cancelled", true, &pre_cancelled).await,
            Err(Error::Cancelled)
        ));
        assert!(
            native
                .document("migration/plugin/pre-cancelled")
                .unwrap()
                .is_none()
        );
        assert!(!Path::new(&plugins_path).exists());

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let entered = Arc::new(Mutex::new(Some(entered_tx)));
        let release = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
        let holder_files = files.clone();
        let holder_path = plugins_path.clone();
        let holder = tokio::spawn(async move {
            FileStorage::update_with_cancel(
                &holder_files,
                &CancellationToken::new(),
                UpdateRequest { path: holder_path },
                move |_| {
                    let entered = entered.clone();
                    let release = release.clone();
                    Box::pin(async move {
                        if let Some(tx) = entered.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = release.lock().await.take() {
                            let _ = rx.await;
                        }
                        Ok(None)
                    })
                },
            )
            .await
        });
        entered_rx.await.unwrap();

        let cancel = CancellationToken::new();
        let write = native.plugin("web", true, &cancel);
        tokio::pin!(write);
        tokio::select! {
            biased;
            result = &mut write => panic!("plugin write did not wait on plugins.json lock: {result:?}"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }
        assert_eq!(
            native.document("migration/plugin/web").unwrap(),
            Some(json!({"enabled": true, "complete": false}))
        );

        cancel.cancel();
        tokio::select! {
            biased;
            result = &mut write => panic!("admitted plugin write aborted on stop while blocked: {result:?}"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }

        let _ = release_tx.send(());
        holder.await.unwrap().unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), write)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outcome, Outcome::Imported);
        assert_eq!(
            native.document("migration/plugin/web").unwrap(),
            Some(json!({"enabled": true, "complete": true}))
        );
        let choices: Value =
            serde_json::from_slice(&std::fs::read(&plugins_path).unwrap()).unwrap();
        assert_eq!(
            choices,
            json!({"version": 1, "names": {"web": {"off": false}}})
        );
        assert_eq!(
            native
                .plugin("web", true, &CancellationToken::new())
                .await
                .unwrap(),
            Outcome::AlreadyImported
        );

        FileStorage::update_with_cancel(
            &files,
            &CancellationToken::new(),
            UpdateRequest {
                path: plugins_path.clone(),
            },
            |current| {
                Box::pin(async move {
                    let bytes = current.unwrap().decode().unwrap();
                    let mut record: Value = serde_json::from_slice(&bytes).unwrap();
                    record["names"]["custom"] = json!({"off": true});
                    Ok(Some(Bytes::new(
                        serde_json::to_vec_pretty(&record).unwrap(),
                    )))
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(
            native
                .plugin("custom", true, &CancellationToken::new())
                .await
                .unwrap(),
            Outcome::Conflict
        );
        assert_eq!(
            native
                .plugin("custom", true, &CancellationToken::new())
                .await
                .unwrap(),
            Outcome::Conflict
        );
        assert_eq!(
            native
                .plugin("web", false, &CancellationToken::new())
                .await
                .unwrap(),
            Outcome::Conflict
        );
        let after: Value = serde_json::from_slice(&std::fs::read(&plugins_path).unwrap()).unwrap();
        assert_eq!(
            after,
            json!({"version": 1, "names": {"web": {"off": false}, "custom": {"off": true}}})
        );

        plugin.dispose().await.unwrap();
        root.shutdown().await.unwrap();
    }
}
