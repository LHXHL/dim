use super::{MetadataError, SessionMetadata, SessionStore, SqliteStorage, StorageReport, Title};
use crate::protocol::{Catalog, CatalogResult, PROTOCOL_VERSION};
use dim_agent_capabilities::host::CancelledFn;
use dim_agent_runtime::{
    AgentError, QueryPage, QuerySpec, SessionConfig, TimelineKey, TimelineQueryReply,
    TimelineReadScope, TimelineReadSegment,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum StoreError {
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    InUse { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    NotFound { message: String },
    #[error("{message}")]
    Conflict { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Storage { message: String },
    #[error("{message}")]
    StorageUnavailable { message: String },
}

impl From<AgentError> for StoreError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::InvalidInput(message) => Self::InvalidInput { message },
            AgentError::InUse(message) => Self::InUse { message },
            AgentError::Closed(message) => Self::Closed { message },
            AgentError::Cancelled(message) => Self::Cancelled { message },
            AgentError::Storage(message) | AgentError::StorageBusy(message) => {
                Self::Storage { message }
            }
            other => Self::Storage {
                message: other.to_string(),
            },
        }
    }
}

impl From<MetadataError> for StoreError {
    fn from(error: MetadataError) -> Self {
        match error {
            MetadataError::Conflict => Self::Conflict {
                message: error.to_string(),
            },
            MetadataError::NotFound => Self::NotFound {
                message: error.to_string(),
            },
            MetadataError::Storage(message) => Self::Storage { message },
        }
    }
}

fn storage_report_error(error: AgentError) -> StoreError {
    match error {
        AgentError::Cancelled(message) | AgentError::Closed(message) => {
            StoreError::Cancelled { message }
        }
        other => StoreError::StorageUnavailable {
            message: other.to_string(),
        },
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyRequest {}

fn default_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogRequest {
    #[serde(default)]
    pub request: Catalog,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default = "default_protocol_version")]
    pub version: u32,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub closed: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionIdRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyedQueryScope {
    pub key: TimelineKey,
    #[serde(default)]
    pub through: Option<u64>,
    #[serde(default)]
    pub segments: Option<Vec<TimelineReadSegment>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BranchQueryScope {
    pub session_id: String,
    pub branch_id: String,
    #[serde(default)]
    pub through: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StoreQueryScope {
    Keyed(KeyedQueryScope),
    Branch(BranchQueryScope),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineQueryRequest {
    pub scope: StoreQueryScope,
    pub query: QuerySpec,
    #[serde(default)]
    pub page: Option<QueryPage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetTitleRequest {
    pub session_id: String,
    pub expected_revision: u64,
    #[serde(default)]
    pub title: Option<Title>,
}

pub struct StoreService {
    store: Arc<SessionStore>,
    db: Arc<SqliteStorage>,
}

impl StoreService {
    pub fn new(store: Arc<SessionStore>, db: Arc<SqliteStorage>) -> Self {
        Self { store, db }
    }
}

#[rutis::service(name = "store")]
impl StoreService {
    pub async fn catalog(
        &self,
        request: CatalogRequest,
        cancelled: CancelledFn,
    ) -> std::result::Result<CatalogResult, StoreError> {
        self.store
            .catalog(
                request.request,
                request.agent,
                request.version,
                request.hosts,
                request.closed,
                cancelled,
            )
            .await
            .map_err(Into::into)
    }

    pub async fn session_config(
        &self,
        request: SessionIdRequest,
    ) -> std::result::Result<Option<SessionConfig>, StoreError> {
        self.store
            .session_config(&request.session_id)
            .await
            .map_err(Into::into)
    }

    pub async fn query(
        &self,
        request: TimelineQueryRequest,
    ) -> std::result::Result<TimelineQueryReply, StoreError> {
        let (key, through, segments) = match request.scope {
            StoreQueryScope::Keyed(scope) => (scope.key, scope.through, scope.segments),
            StoreQueryScope::Branch(scope) => (
                TimelineKey {
                    session_id: scope.session_id,
                    branch_id: scope.branch_id,
                },
                scope.through,
                None,
            ),
        };
        match (through, segments) {
            (Some(through), Some(segments)) => {
                let scope = TimelineReadScope {
                    key,
                    through,
                    segments,
                };
                let reply = self
                    .store
                    .query(&scope, &request.query, request.page)
                    .await?;
                Ok(TimelineQueryReply {
                    through,
                    result: reply.result,
                    next: reply.next,
                })
            }
            (Some(through), None) => {
                let scope = TimelineReadScope {
                    segments: vec![TimelineReadSegment {
                        branch_id: key.branch_id.clone(),
                        from: 1,
                        through,
                        stored_through: through,
                        tail: Vec::new(),
                    }],
                    key,
                    through,
                };
                let reply = self
                    .store
                    .query(&scope, &request.query, request.page)
                    .await?;
                Ok(TimelineQueryReply {
                    through,
                    result: reply.result,
                    next: reply.next,
                })
            }
            (None, Some(segments)) if !segments.is_empty() => Err(StoreError::InvalidInput {
                message: "query with explicit segments requires through".into(),
            }),
            (None, _) => {
                if request
                    .page
                    .as_ref()
                    .is_some_and(|page| page.after.is_some())
                {
                    return Err(StoreError::InvalidInput {
                        message: "continued queries require the original through".into(),
                    });
                }
                self.store
                    .query_at_head(&key, &request.query, request.page)
                    .await
                    .map_err(Into::into)
            }
        }
    }

    pub async fn metadata(
        &self,
        request: SessionIdRequest,
    ) -> std::result::Result<SessionMetadata, StoreError> {
        self.store
            .metadata(&request.session_id)
            .await
            .map_err(Into::into)
    }

    pub async fn set_title(
        &self,
        request: SetTitleRequest,
    ) -> std::result::Result<u64, StoreError> {
        self.store
            .set_title(
                &request.session_id,
                request.expected_revision,
                request.title,
            )
            .await
            .map_err(Into::into)
    }

    pub async fn storage_report(
        &self,
        _request: EmptyRequest,
    ) -> std::result::Result<StorageReport, StoreError> {
        self.db.storage_report().await.map_err(storage_report_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SessionOrigin;
    use crate::storage::timeline::SessionBackend;
    use dim_agent_runtime::{QueryOutput, QuerySelect, StoredEvent, TimelineStore};
    use dim_agent_types::{AgentEvent, EventKind, InputMessageData, InputMode};
    use rutis::Ctx;
    use rutis::host::CtxHost;
    use serde_json::json;
    use std::num::NonZeroU64;
    use tokio::sync::oneshot;

    fn never_cancelled() -> CancelledFn {
        Arc::new(|| Box::pin(std::future::pending()))
    }

    async fn register_host(db: &Arc<SqliteStorage>, host_id: &str) {
        let host_id = host_id.to_owned();
        db.run(move |conn| {
            conn.execute(
                "INSERT INTO agents (agent_id, profile, is_default) VALUES (?1, '{}', 0)",
                [&host_id],
            )
            .map_err(|error| AgentError::Storage(error.to_string()))?;
            Ok(())
        })
        .await
        .unwrap();
    }

    async fn append_text(
        store: &SessionStore,
        session_id: &str,
        branch_id: &str,
        sequence: u64,
        text: &str,
    ) {
        let (done_tx, done_rx) = oneshot::channel();
        let event = StoredEvent {
            event: Arc::new(AgentEvent {
                id: format!("ev-{session_id}-{sequence}"),
                sequence,
                create_at: 1_700_000_000_000 + sequence,
                tags: None,
                parent_call_id: None,
                kind: EventKind::InputMessage(InputMessageData::text(text, Some(InputMode::Queue))),
            }),
            trace: None,
            batch_end: sequence,
        };
        store
            .timeline_store()
            .append(
                TimelineKey {
                    session_id: session_id.into(),
                    branch_id: branch_id.into(),
                },
                vec![event],
                Box::new(move |result| {
                    let _ = done_tx.send(result);
                }),
            )
            .unwrap();
        done_rx.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn catalog_queries_all_hosts_when_hosts_omitted_or_empty_and_filters_when_non_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteStorage::open(dir.path().join("store.sqlite")).unwrap();
        let ctx = Ctx::root().unwrap();
        let store = Arc::new(SessionStore::new(db.clone(), ctx.clone(), 0));
        let face = StoreService::new(store.clone(), db.clone());
        let config = SessionConfig {
            cwd: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };

        register_host(&db, "host-a").await;
        register_host(&db, "host-b").await;

        store
            .create_owned_session(
                "sess-a",
                &config,
                "host-a",
                PROTOCOL_VERSION,
                None,
                SessionOrigin::Client,
                None,
            )
            .await
            .unwrap();
        store
            .create_owned_session(
                "sess-b",
                &config,
                "host-b",
                PROTOCOL_VERSION,
                None,
                SessionOrigin::Client,
                None,
            )
            .await
            .unwrap();

        let empty_req: CatalogRequest = serde_json::from_value(json!({})).unwrap();
        let all_from_default = face.catalog(empty_req, never_cancelled()).await.unwrap();
        let mut ids: Vec<&str> = all_from_default
            .sessions
            .iter()
            .map(|row| row.session.session_id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["sess-a", "sess-b"]);

        let empty_hosts_req: CatalogRequest =
            serde_json::from_value(json!({ "hosts": [] })).unwrap();
        let all_from_empty_hosts = face
            .catalog(empty_hosts_req, never_cancelled())
            .await
            .unwrap();
        let mut ids: Vec<&str> = all_from_empty_hosts
            .sessions
            .iter()
            .map(|row| row.session.session_id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["sess-a", "sess-b"]);

        let filtered_req: CatalogRequest =
            serde_json::from_value(json!({ "hosts": ["host-a"] })).unwrap();
        let filtered = face.catalog(filtered_req, never_cancelled()).await.unwrap();
        let ids: Vec<&str> = filtered
            .sessions
            .iter()
            .map(|row| row.session.session_id.as_str())
            .collect();
        assert_eq!(ids, vec!["sess-a"]);

        if let SessionBackend::Sqlite(timeline) = &store.backend {
            timeline.close().await.unwrap();
        }
        drop(face);
        drop(store);
        ctx.shutdown().await.unwrap();
        db.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cold_query_defaults_omitted_through_to_committed_branch_head() {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteStorage::open(dir.path().join("store.sqlite")).unwrap();
        let ctx = Ctx::root().unwrap();
        let store = Arc::new(SessionStore::new(db.clone(), ctx.clone(), 0));
        let face = StoreService::new(store.clone(), db.clone());
        let config = SessionConfig {
            cwd: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };

        register_host(&db, "host-a").await;

        store
            .create_owned_session(
                "sess-01",
                &config,
                "host-a",
                PROTOCOL_VERSION,
                None,
                SessionOrigin::Client,
                None,
            )
            .await
            .unwrap();

        let empty_head_req: TimelineQueryRequest = serde_json::from_value(json!({
            "scope": { "sessionId": "sess-01", "branchId": "main" },
            "query": { "select": { "kind": "events" }, "order_by": [] },
            "page": { "limit": 50 }
        }))
        .unwrap();
        let empty_reply = face.query(empty_head_req).await.unwrap();
        assert_eq!(empty_reply.through, 0);
        let QueryOutput::Events { events } = empty_reply.result else {
            panic!("expected events output");
        };
        assert!(events.is_empty());

        append_text(&store, "sess-01", "main", 1, "first").await;
        append_text(&store, "sess-01", "main", 2, "second").await;

        let flat_req: TimelineQueryRequest = serde_json::from_value(json!({
            "scope": { "sessionId": "sess-01", "branchId": "main" },
            "query": { "select": { "kind": "events" }, "order_by": [] },
            "page": { "limit": 50 }
        }))
        .unwrap();
        let flat_reply = face.query(flat_req).await.unwrap();
        assert_eq!(flat_reply.through, 2);
        let QueryOutput::Events { events } = flat_reply.result else {
            panic!("expected events output");
        };
        let seqs: Vec<u64> = events.iter().map(|row| row.event.sequence).collect();
        assert_eq!(seqs, vec![1, 2]);

        append_text(&store, "sess-01", "main", 3, "third").await;

        let keyed_req: TimelineQueryRequest = serde_json::from_value(json!({
            "scope": { "key": { "sessionId": "sess-01", "branchId": "main" } },
            "query": { "select": { "kind": "events" }, "order_by": [] },
            "page": { "limit": 50 }
        }))
        .unwrap();
        let keyed_reply = face.query(keyed_req).await.unwrap();
        assert_eq!(keyed_reply.through, 3);
        let QueryOutput::Events { events } = keyed_reply.result else {
            panic!("expected events output");
        };
        let seqs: Vec<u64> = events.iter().map(|row| row.event.sequence).collect();
        assert_eq!(seqs, vec![1, 2, 3]);

        let capped_req: TimelineQueryRequest = serde_json::from_value(json!({
            "scope": { "sessionId": "sess-01", "branchId": "main", "through": 2 },
            "query": { "select": { "kind": "events" }, "order_by": [] },
            "page": { "limit": 50 }
        }))
        .unwrap();
        let capped_reply = face.query(capped_req).await.unwrap();
        assert_eq!(capped_reply.through, 2);
        let QueryOutput::Events { events } = capped_reply.result else {
            panic!("expected events output");
        };
        let seqs: Vec<u64> = events.iter().map(|row| row.event.sequence).collect();
        assert_eq!(seqs, vec![1, 2]);

        let first_page = face
            .query(TimelineQueryRequest {
                scope: StoreQueryScope::Branch(BranchQueryScope {
                    session_id: "sess-01".into(),
                    branch_id: "main".into(),
                    through: None,
                }),
                query: QuerySpec {
                    filter: None,
                    select: QuerySelect::Events,
                    group_by: Vec::new(),
                    pick: None,
                    order_by: Vec::new(),
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::new(1).unwrap(),
                    after: None,
                }),
            })
            .await
            .unwrap();
        assert_eq!(first_page.through, 3);
        let QueryOutput::Events { events: page1 } = first_page.result else {
            panic!("expected events output");
        };
        assert_eq!(
            page1
                .iter()
                .map(|row| row.event.sequence)
                .collect::<Vec<_>>(),
            vec![1]
        );
        let cursor = first_page.next.expect("cursor for remaining events");

        append_text(&store, "sess-01", "main", 4, "fourth").await;

        let continued_err = face
            .query(TimelineQueryRequest {
                scope: StoreQueryScope::Branch(BranchQueryScope {
                    session_id: "sess-01".into(),
                    branch_id: "main".into(),
                    through: None,
                }),
                query: QuerySpec {
                    filter: None,
                    select: QuerySelect::Events,
                    group_by: Vec::new(),
                    pick: None,
                    order_by: Vec::new(),
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::new(1).unwrap(),
                    after: Some(cursor.clone()),
                }),
            })
            .await
            .unwrap_err();
        assert!(matches!(continued_err, StoreError::InvalidInput { .. }));

        let second_page = face
            .query(TimelineQueryRequest {
                scope: StoreQueryScope::Branch(BranchQueryScope {
                    session_id: "sess-01".into(),
                    branch_id: "main".into(),
                    through: Some(first_page.through),
                }),
                query: QuerySpec {
                    filter: None,
                    select: QuerySelect::Events,
                    group_by: Vec::new(),
                    pick: None,
                    order_by: Vec::new(),
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::new(10).unwrap(),
                    after: Some(cursor),
                }),
            })
            .await
            .unwrap();
        assert_eq!(second_page.through, 3);
        assert!(second_page.next.is_none());
        let QueryOutput::Events { events: page2 } = second_page.result else {
            panic!("expected events output");
        };
        assert_eq!(
            page2
                .iter()
                .map(|row| row.event.sequence)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );

        if let SessionBackend::Sqlite(timeline) = &store.backend {
            timeline.close().await.unwrap();
        }
        drop(face);
        drop(store);
        ctx.shutdown().await.unwrap();
        db.close().await.unwrap();
    }
}
