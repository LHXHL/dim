use crate::{AgentError, QueryPage, QuerySpec, TimelineKey, TimelineReadScope, TimelineStore};
use crate::{BoxFuture, PublishCallback, SessionConfig, StoredBranch, StoredEvent, TimelineTrace};
use dim_agent_types::RecoverySnapshot;
use rutis::Disposer;
use rutis::{Ctx, Event};
use rutis_bridge::session::Error;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, OnceLock};

/// Shared native and data binding for one Timeline backend.
/// Clone this binding across Agents using the same provider runtime.
/// Other runtimes may use read operations. Completion listeners must belong to
/// the installed provider runtime; sharing this binding does not bridge runtime buses.
#[derive(Clone)]
pub struct TimelineStoreBinding(Arc<Binding>);
struct Binding {
    backend: Arc<dyn TimelineStore>,
    ctx: OnceLock<Ctx>,
    channel: String,
    subscriptions: Arc<Mutex<HashMap<String, Disposer>>>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Completion {
    channel: String,
    key: TimelineKey,
    batch_id: String,
    through: u64,
    result: Result<(), CommitFailure>,
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct CommitFailure {
    code: String,
    message: String,
}
impl From<AgentError> for CommitFailure {
    fn from(error: AgentError) -> Self {
        Self {
            code: error_code(&error).into(),
            message: error.to_string(),
        }
    }
}
impl Event for Completion {
    const NAME: &'static str = "";
    type Value = ();
    fn name(&self) -> &str {
        &self.channel
    }
}
impl TimelineStoreBinding {
    /// Creates the one binding shared by all consumers of this backend.
    /// Providers must call [`Self::install`] before exposing or invoking its
    /// face; `AgentBuilder` installs it before providing Session services.
    pub fn new(backend: Arc<dyn TimelineStore>) -> Arc<Self> {
        Arc::new(Self(Arc::new(Binding {
            backend,
            ctx: OnceLock::new(),
            channel: format!("timelineStore/commits/{}", uuid::Uuid::new_v4()),
            subscriptions: Arc::default(),
        })))
    }
    /// Installs the storage owner context once; Agent assembly only supplies a root
    /// context when the owner has not already installed one.
    pub fn install(&self, ctx: &Ctx) {
        self.0.ctx.get_or_init(|| ctx.clone());
    }
    fn append_with_id(
        &self,
        key: TimelineKey,
        batch_id: String,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> crate::Result<()> {
        let Some(through) = events.last().map(|record| record.event.sequence) else {
            return self.0.backend.append(key, events, publish);
        };
        let owner = self.clone();
        self.0.backend.append(
            key.clone(),
            events,
            Box::new(move |result| {
                struct Emit<'a>(&'a Ctx, Option<Completion>);
                impl Drop for Emit<'_> {
                    fn drop(&mut self) {
                        if let Some(completion) = self.1.take()
                            && let Err(error) = self.0.emit(completion)
                        {
                            tracing::warn!(%error, "failed to emit Timeline storage completion");
                        }
                    }
                }
                let _emit = Emit(
                    owner
                        .0
                        .ctx
                        .get()
                        .expect("Timeline binding is installed before subscription"),
                    Some(Completion {
                        channel: owner.0.channel.clone(),
                        key,
                        batch_id,
                        through,
                        result: result.clone().map_err(CommitFailure::from),
                    }),
                );
                publish(result);
            }),
        )
    }
}

impl TimelineStore for TimelineStoreBinding {
    fn query<'a>(
        &'a self,
        scope: &'a TimelineReadScope,
        query: &'a QuerySpec,
        page: Option<&'a QueryPage>,
    ) -> BoxFuture<'a, crate::Result<crate::QueryResult>> {
        self.0.backend.query(scope, query, page)
    }
    fn create_session<'a>(
        &'a self,
        session_id: &'a str,
        config: &'a SessionConfig,
    ) -> BoxFuture<'a, crate::Result<()>> {
        self.0.backend.create_session(session_id, config)
    }
    fn rollback_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, crate::Result<()>> {
        self.0.backend.rollback_session(session_id)
    }
    fn release_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, crate::Result<()>> {
        self.0.backend.release_session(session_id)
    }
    fn session_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, crate::Result<Option<SessionConfig>>> {
        self.0.backend.session_config(session_id)
    }
    fn branches<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, crate::Result<Vec<StoredBranch>>> {
        self.0.backend.branches(session_id)
    }
    fn head<'a>(&'a self, key: &'a TimelineKey) -> BoxFuture<'a, crate::Result<u64>> {
        self.0.backend.head(key)
    }
    fn append(
        &self,
        key: TimelineKey,
        events: Vec<StoredEvent>,
        publish: PublishCallback,
    ) -> crate::Result<()> {
        if self.0.subscriptions.lock().unwrap().is_empty() {
            return self.0.backend.append(key, events, publish);
        }
        let Some(through) = events.last().map(|record| record.event.sequence) else {
            return self.0.backend.append(key, events, publish);
        };
        let batch_id = json!([key.branch_id, through]).to_string();
        self.append_with_id(key, batch_id, events, publish)
    }
    fn batch_end<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, crate::Result<()>> {
        self.0.backend.batch_end(key, sequence)
    }
    fn batch_end_at<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, crate::Result<u64>> {
        self.0.backend.batch_end_at(key, sequence)
    }
    fn read<'a>(
        &'a self,
        key: &'a TimelineKey,
        range: RangeInclusive<u64>,
    ) -> BoxFuture<'a, crate::Result<Vec<StoredEvent>>> {
        self.0.backend.read(key, range)
    }
    fn read_page<'a>(
        &'a self,
        key: &'a TimelineKey,
        after: u64,
        limit: usize,
        through: u64,
    ) -> BoxFuture<'a, crate::Result<Vec<StoredEvent>>> {
        self.0.backend.read_page(key, after, limit, through)
    }
    fn read_segments<'a>(
        &'a self,
        session_id: &'a str,
        segments: Vec<(String, RangeInclusive<u64>)>,
    ) -> BoxFuture<'a, crate::Result<Vec<Vec<StoredEvent>>>> {
        self.0.backend.read_segments(session_id, segments)
    }
    fn trace<'a>(
        &'a self,
        key: &'a TimelineKey,
        sequence: u64,
    ) -> BoxFuture<'a, crate::Result<Option<TimelineTrace>>> {
        self.0.backend.trace(key, sequence)
    }
    fn save_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        snapshot: RecoverySnapshot,
    ) -> BoxFuture<'a, crate::Result<()>> {
        self.0.backend.save_snapshot(key, snapshot)
    }
    fn latest_snapshot<'a>(
        &'a self,
        key: &'a TimelineKey,
        through: u64,
        interpreter: &'a str,
    ) -> BoxFuture<'a, crate::Result<Option<RecoverySnapshot>>> {
        self.0.backend.latest_snapshot(key, through, interpreter)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineSessionRequest {
    pub session_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineCreateRequest {
    pub session_id: String,
    pub config: SessionConfig,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveSnapshot {
    session_id: String,
    branch_id: String,
    snapshot: RecoverySnapshot,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineAppend {
    pub session_id: String,
    pub branch_id: String,
    pub batch_id: String,
    pub events: Vec<StoredEvent>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloseCommits {
    subscription_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page {
    session_id: String,
    branch_id: String,
    after: u64,
    limit: usize,
    through: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Segments {
    session_id: String,
    segments: Vec<Segment>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Segment {
    branch_id: String,
    from: u64,
    through: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Query {
    scope: TimelineReadScope,
    query: QuerySpec,
    page: Option<QueryPage>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelinePositionRequest {
    pub session_id: String,
    pub branch_id: String,
    pub sequence: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    session_id: String,
    branch_id: String,
    through: u64,
    interpreter: String,
}

/// One commit outcome as the face reports it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitNotice {
    pub subscription_id: String,
    pub batch_id: String,
    pub branch_id: String,
    pub through: u64,
    pub failure: Option<StoreFault>,
}

/// A store failure as data: the variant a caller matches and the message the
/// owner wrote.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StoreFault {
    Invalid(String),
    Closed(String),
    Cancelled(String),
    Storage(String),
}

impl StoreFault {
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(message)
            | Self::Closed(message)
            | Self::Cancelled(message)
            | Self::Storage(message) => message,
        }
    }
}

impl std::fmt::Display for StoreFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl From<CommitFailure> for StoreFault {
    fn from(failure: CommitFailure) -> Self {
        Self::Storage(failure.message)
    }
}

impl From<rutis_bridge::session::Error> for StoreFault {
    fn from(error: rutis_bridge::session::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<rutis::Error> for StoreFault {
    fn from(error: rutis::Error) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<Arc<rutis::host::ErrorKind>> for StoreFault {
    fn from(error: Arc<rutis::host::ErrorKind>) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<AgentError> for StoreFault {
    fn from(error: AgentError) -> Self {
        let message = error.to_string();
        match error {
            AgentError::InvalidInput(_) => Self::Invalid(message),
            AgentError::Closed(_) => Self::Closed(message),
            AgentError::Cancelled(_) => Self::Cancelled(message),
            _ => Self::Storage(message),
        }
    }
}

/// A commit listener another language hands over: it receives every completion
/// of the subscription it registered.
pub type CommitListener = Arc<
    dyn Fn(CommitNotice) -> rutis::host::BoxFuture<'static, std::result::Result<(), rutis::Error>>
        + Send
        + Sync,
>;

/// One `timelineStore` subscription.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitSubscription {
    pub subscription_id: String,
}

/// The `timelineStore` data face: every store operation as typed data, served
/// by the binding that owns the backend.
#[derive(Clone)]
pub struct TimelineStoreFace {
    binding: TimelineStoreBinding,
}

impl TimelineStoreFace {
    pub fn new(binding: TimelineStoreBinding) -> Self {
        Self { binding }
    }
}

#[rutis::service(name = "timelineStore")]
impl TimelineStoreFace {
    /// Commits a batch that another language already validated.
    pub fn append(&self, request: TimelineAppend) -> std::result::Result<(), StoreFault> {
        if rutis_bridge::session::caller().is_some() {
            return Err(StoreFault::from(AgentError::InvalidInput(
                "Timeline append must run beside its state owner".into(),
            )));
        }
        if request.events.is_empty() {
            return Err(StoreFault::from(AgentError::InvalidInput(
                "timeline batch must not be empty".into(),
            )));
        }
        self.binding
            .append_with_id(
                TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.batch_id,
                request.events,
                Box::new(|_| {}),
            )
            .map_err(StoreFault::from)
    }

    /// Subscribes the calling row to the commit completions of one Session: the
    /// subscription ends when the row unloads or the caller closes it.
    pub fn commits(
        &self,
        ctx: &Ctx,
        request: TimelineSessionRequest,
        listener: CommitListener,
    ) -> std::result::Result<CommitSubscription, StoreFault> {
        let id = uuid::Uuid::new_v4().to_string();
        let subscription_id = id.clone();
        let channel = self.binding.0.channel.clone();
        let disposer = ctx
            .listen::<Completion>()
            .name(channel)
            .on(move |completion, _| {
                let listener = listener.clone();
                let subscription_id = subscription_id.clone();
                let matches = completion.key.session_id == request.session_id;
                async move {
                    if matches {
                        let notice = CommitNotice {
                            subscription_id,
                            batch_id: completion.batch_id.clone(),
                            branch_id: completion.key.branch_id.clone(),
                            through: completion.through,
                            failure: completion.result.clone().err().map(StoreFault::from),
                        };
                        let _ = listener(notice).await;
                    }
                    Ok(None)
                }
            })
            .map_err(StoreFault::from)?;
        self.binding
            .0
            .subscriptions
            .lock()
            .unwrap()
            .insert(id.clone(), disposer);
        let subscriptions = Arc::downgrade(&self.binding.0.subscriptions);
        let registered = id.clone();
        ctx.effect(move || async move {
            if let Some(subscriptions) = subscriptions.upgrade() {
                subscriptions.lock().unwrap().remove(&registered);
            }
            Ok(())
        })
        .map_err(StoreFault::from)?;
        Ok(CommitSubscription {
            subscription_id: id,
        })
    }

    /// Ends one commit subscription early.
    pub async fn close_commits(
        &self,
        request: CloseCommits,
    ) -> std::result::Result<(), StoreFault> {
        let disposer = self
            .binding
            .0
            .subscriptions
            .lock()
            .unwrap()
            .remove(&request.subscription_id);
        if let Some(disposer) = disposer {
            disposer.dispose().await.map_err(StoreFault::from)?;
        }
        Ok(())
    }

    pub async fn create_session(
        &self,
        request: TimelineCreateRequest,
    ) -> std::result::Result<(), StoreFault> {
        self.binding
            .create_session(&request.session_id, &request.config)
            .await
            .map_err(StoreFault::from)
    }

    pub async fn release_session(
        &self,
        request: TimelineSessionRequest,
    ) -> std::result::Result<(), StoreFault> {
        self.binding
            .release_session(&request.session_id)
            .await
            .map_err(StoreFault::from)
    }

    pub async fn rollback_session(
        &self,
        request: TimelineSessionRequest,
    ) -> std::result::Result<(), StoreFault> {
        self.binding
            .rollback_session(&request.session_id)
            .await
            .map_err(StoreFault::from)
    }

    pub async fn save_snapshot(
        &self,
        request: SaveSnapshot,
    ) -> std::result::Result<(), StoreFault> {
        self.binding
            .save_snapshot(
                &TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.snapshot,
            )
            .await
            .map_err(StoreFault::from)
    }

    pub async fn session_config(
        &self,
        request: TimelineSessionRequest,
    ) -> std::result::Result<Option<SessionConfig>, StoreFault> {
        self.binding
            .session_config(&request.session_id)
            .await
            .map_err(StoreFault::from)
    }

    pub async fn branches(
        &self,
        request: TimelineSessionRequest,
    ) -> std::result::Result<Vec<StoredBranch>, StoreFault> {
        self.binding
            .branches(&request.session_id)
            .await
            .map_err(StoreFault::from)
    }

    pub async fn head(&self, request: TimelineKey) -> std::result::Result<u64, StoreFault> {
        self.binding.head(&request).await.map_err(StoreFault::from)
    }

    pub async fn read_page(
        &self,
        request: Page,
    ) -> std::result::Result<Vec<StoredEvent>, StoreFault> {
        self.binding
            .read_page(
                &TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.after,
                request.limit,
                request.through,
            )
            .await
            .map_err(StoreFault::from)
    }

    pub async fn read_segments(
        &self,
        request: Segments,
    ) -> std::result::Result<Vec<Vec<StoredEvent>>, StoreFault> {
        self.binding
            .read_segments(
                &request.session_id,
                request
                    .segments
                    .into_iter()
                    .map(|segment| (segment.branch_id, segment.from..=segment.through))
                    .collect(),
            )
            .await
            .map_err(StoreFault::from)
    }

    pub async fn query(
        &self,
        request: Query,
    ) -> std::result::Result<crate::QueryResult, StoreFault> {
        self.binding
            .query(&request.scope, &request.query, request.page.as_ref())
            .await
            .map_err(StoreFault::from)
    }

    pub async fn trace(
        &self,
        request: TimelinePositionRequest,
    ) -> std::result::Result<Option<TimelineTrace>, StoreFault> {
        self.binding
            .trace(
                &TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.sequence,
            )
            .await
            .map_err(StoreFault::from)
    }

    pub async fn batch_end(
        &self,
        request: TimelinePositionRequest,
    ) -> std::result::Result<(), StoreFault> {
        self.binding
            .batch_end(
                &TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.sequence,
            )
            .await
            .map_err(StoreFault::from)
    }

    pub async fn batch_end_at(
        &self,
        request: TimelinePositionRequest,
    ) -> std::result::Result<u64, StoreFault> {
        self.binding
            .batch_end_at(
                &TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.sequence,
            )
            .await
            .map_err(StoreFault::from)
    }

    pub async fn latest_snapshot(
        &self,
        request: Snapshot,
    ) -> std::result::Result<Option<RecoverySnapshot>, StoreFault> {
        self.binding
            .latest_snapshot(
                &TimelineKey {
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                },
                request.through,
                &request.interpreter,
            )
            .await
            .map_err(StoreFault::from)
    }
}
fn error_code(error: &AgentError) -> &'static str {
    match error {
        AgentError::InvalidInput(_) => "invalid",
        AgentError::Closed(_) => "closed",
        AgentError::Cancelled(_) => "cancelled",
        _ => "storage",
    }
}
pub fn failure(error: AgentError) -> Error {
    rutis_bridge::exports::failure("StoreError", error_code(&error), error.to_string(), None)
}
