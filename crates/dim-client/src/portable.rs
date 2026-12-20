use crate::{Client, Result};
pub use dim_agent_types::portable::{
    MAX_PORTABLE_ARCHIVE_BYTES, MAX_PORTABLE_EVENT_BYTES, PORTABLE_ARCHIVE_VERSION,
    PortableArchiveError, PortableExportMetadata, PortableSessionArchive, encoded_archive_len,
};
use dim_agent_types::{ModelId, ModelPreferences, PermissionPolicy, ToolMode};
use serde::{Deserialize, Serialize};

pub const SESSION_EXPORT_METHOD: &str = "session.export";
pub const SESSION_IMPORT_METHOD: &str = "session.import";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionExportRequest {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_seq: Option<u64>,
}

impl SessionExportRequest {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            branch_id: None,
            through_seq: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionExportResult {
    pub archive: PortableSessionArchive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionModelSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOrigin {
    Client,
    Acp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionImportRequest {
    pub cwd: String,
    pub archive: PortableSessionArchive,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SessionModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_policy: Option<PermissionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interactive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_mode: Option<ToolMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_key: Option<String>,
}

impl SessionImportRequest {
    pub fn new(cwd: impl Into<String>, archive: PortableSessionArchive) -> Self {
        Self {
            cwd: cwd.into(),
            archive,
            model: None,
            system_prompt: None,
            tools: None,
            permission_policy: None,
            agent_id: None,
            interactive: None,
            origin: None,
            language: None,
            tool_mode: None,
            title: None,
            import_key: None,
            launch_key: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionImportResult {
    pub session_id: String,
    pub model: ModelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_preferences: Option<ModelPreferences>,
    pub imported_events: u64,
    pub sequence: u64,
}

pub async fn export(
    client: &mut Client,
    request: &SessionExportRequest,
) -> Result<SessionExportResult> {
    let params = serde_json::to_value(request)?;
    client.typed(SESSION_EXPORT_METHOD, params).await
}

pub async fn import(
    client: &mut Client,
    request: &SessionImportRequest,
) -> Result<SessionImportResult> {
    let archive_bytes = encoded_archive_len(&request.archive)?;
    if archive_bytes > MAX_PORTABLE_ARCHIVE_BYTES {
        return Err(Box::new(PortableArchiveError::ArchiveTooLarge {
            bytes: archive_bytes,
            limit: MAX_PORTABLE_ARCHIVE_BYTES,
        }));
    }
    let params = serde_json::to_value(request)?;
    client.typed(SESSION_IMPORT_METHOD, params).await
}

impl Client {
    pub async fn export_session(
        &mut self,
        request: &SessionExportRequest,
    ) -> Result<SessionExportResult> {
        export(self, request).await
    }

    pub async fn import_session(
        &mut self,
        request: &SessionImportRequest,
    ) -> Result<SessionImportResult> {
        import(self, request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn export_and_import_wire_types_round_trip_and_reject_unknown_fields() {
        let export_req = SessionExportRequest {
            session_id: "sess-1".into(),
            branch_id: Some("main".into()),
            through_seq: Some(12),
        };
        let export_json = serde_json::to_value(&export_req).unwrap();
        assert_eq!(
            export_json,
            json!({"sessionId": "sess-1", "branchId": "main", "throughSeq": 12})
        );
        assert_eq!(
            serde_json::from_value::<SessionExportRequest>(export_json).unwrap(),
            export_req
        );
        assert!(
            serde_json::from_value::<SessionExportRequest>(
                json!({"sessionId": "sess-1", "extra": true})
            )
            .is_err()
        );

        let archive = PortableSessionArchive {
            format_version: PORTABLE_ARCHIVE_VERSION,
            title: Some("Imported".into()),
            source_session_id: Some("sess-1".into()),
            source_branch_id: Some("main".into()),
            cut_seq: Some(0),
            exported_at_ms: Some(1_700_000_000_000),
            events: Vec::new(),
        };
        let mut import_req = SessionImportRequest::new("/tmp/workspace", archive.clone());
        import_req.import_key = Some("idem-1".into());
        let import_json = serde_json::to_value(&import_req).unwrap();
        assert_eq!(import_json["cwd"], json!("/tmp/workspace"));
        assert_eq!(import_json["importKey"], json!("idem-1"));
        assert_eq!(import_json["archive"]["formatVersion"], json!(1));
        assert!(import_json.get("launchKey").is_none());
        assert_eq!(
            serde_json::from_value::<SessionImportRequest>(import_json).unwrap(),
            import_req
        );
        assert!(
            serde_json::from_value::<SessionImportRequest>(json!({
                "cwd": "/tmp/workspace",
                "archive": archive,
                "unknownField": 1
            }))
            .is_err()
        );

        let import_reply = SessionImportResult {
            session_id: "sess-2".into(),
            model: ModelId {
                provider_id: "mock".into(),
                model_id: "m1".into(),
            },
            model_preferences: None,
            imported_events: 4,
            sequence: 5,
        };
        let reply_json = serde_json::to_value(&import_reply).unwrap();
        assert_eq!(
            reply_json,
            json!({
                "sessionId": "sess-2",
                "model": {"providerId": "mock", "modelId": "m1"},
                "importedEvents": 4,
                "sequence": 5
            })
        );
        assert_eq!(
            serde_json::from_value::<SessionImportResult>(reply_json).unwrap(),
            import_reply
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn client_wrappers_send_session_export_and_import_rpcs() {
        use std::collections::VecDeque;
        use std::path::PathBuf;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(client_io);
        let mut client = Client {
            config: crate::ConnectionConfig {
                endpoint: PathBuf::from("/tmp/test.sock"),
                server: crate::Server {
                    program: PathBuf::from("dim"),
                    embedded: true,
                },
                profile: None,
                client_kind: "other",
                client_name: "dim-client-test",
                protocol_version: 4,
            },
            read: BufReader::new(Box::new(read)),
            write: Box::new(write),
            next_id: 0,
            frame: Vec::new(),
            notices: VecDeque::new(),
            features: vec!["session.export".into(), "session.import".into()],
            instance_id: "inst-1".into(),
            server_version: "0.1.0".into(),
            build_id: None,
        };

        let server = tokio::spawn(async move {
            let (s_read, mut s_write) = tokio::io::split(server_io);
            let mut lines = BufReader::new(s_read).lines();

            let line1 = lines.next_line().await.unwrap().unwrap();
            let req1: serde_json::Value = serde_json::from_str(&line1).unwrap();
            assert_eq!(req1["method"], json!(SESSION_EXPORT_METHOD));
            assert_eq!(req1["params"]["sessionId"], json!("sess-1"));
            assert_eq!(req1["params"]["throughSeq"], json!(4));
            let resp1 = json!({
                "jsonrpc": "2.0",
                "id": req1["id"],
                "result": {
                    "archive": {
                        "formatVersion": 1,
                        "sourceSessionId": "sess-1",
                        "sourceBranchId": "main",
                        "cutSeq": 4,
                        "events": []
                    }
                }
            });
            s_write
                .write_all(format!("{resp1}\n").as_bytes())
                .await
                .unwrap();

            let line2 = lines.next_line().await.unwrap().unwrap();
            let req2: serde_json::Value = serde_json::from_str(&line2).unwrap();
            assert_eq!(req2["method"], json!(SESSION_IMPORT_METHOD));
            assert_eq!(req2["params"]["cwd"], json!("/tmp/work"));
            assert_eq!(req2["params"]["importKey"], json!("idem-42"));
            let resp2 = json!({
                "jsonrpc": "2.0",
                "id": req2["id"],
                "result": {
                    "sessionId": "sess-imported",
                    "model": { "providerId": "mock", "modelId": "m1" },
                    "importedEvents": 0,
                    "sequence": 1
                }
            });
            s_write
                .write_all(format!("{resp2}\n").as_bytes())
                .await
                .unwrap();
        });

        let exported = client
            .export_session(&SessionExportRequest {
                session_id: "sess-1".into(),
                branch_id: None,
                through_seq: Some(4),
            })
            .await
            .unwrap();
        assert_eq!(exported.archive.format_version, PORTABLE_ARCHIVE_VERSION);
        assert_eq!(exported.archive.cut_seq, Some(4));

        let oversized = PortableSessionArchive {
            format_version: PORTABLE_ARCHIVE_VERSION,
            title: None,
            source_session_id: None,
            source_branch_id: None,
            cut_seq: None,
            exported_at_ms: None,
            events: vec![
                dim_agent_types::AgentEvent {
                    id: "big-a".into(),
                    sequence: 1,
                    create_at: 1_700_000_000_001,
                    tags: None,
                    parent_call_id: None,
                    kind: dim_agent_types::EventKind::InputMessage(
                        dim_agent_types::InputMessageData::text(
                            "a".repeat(7 * 1024 * 1024),
                            Some(dim_agent_types::InputMode::Append),
                        ),
                    ),
                },
                dim_agent_types::AgentEvent {
                    id: "big-b".into(),
                    sequence: 2,
                    create_at: 1_700_000_000_002,
                    tags: None,
                    parent_call_id: None,
                    kind: dim_agent_types::EventKind::InputMessage(
                        dim_agent_types::InputMessageData::text(
                            "b".repeat(7 * 1024 * 1024),
                            Some(dim_agent_types::InputMode::Append),
                        ),
                    ),
                },
            ],
        };
        let oversized_err = client
            .import_session(&SessionImportRequest::new("/tmp/work", oversized))
            .await
            .unwrap_err();
        assert!(matches!(
            oversized_err.downcast_ref::<PortableArchiveError>(),
            Some(PortableArchiveError::ArchiveTooLarge { limit, .. })
                if *limit == MAX_PORTABLE_ARCHIVE_BYTES
        ));

        let mut import_req = SessionImportRequest::new("/tmp/work", exported.archive);
        import_req.import_key = Some("idem-42".into());
        let imported = client.import_session(&import_req).await.unwrap();
        assert_eq!(imported.session_id, "sess-imported");
        assert_eq!(imported.sequence, 1);

        server.await.unwrap();
    }
}
