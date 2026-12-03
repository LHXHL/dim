//! Calls by id to a live owner's data face
//! ([ADR 027](../../../docs/adr/027-cross-scope-access-by-id.md) D1–D4, [#2127](https://github.com/arcships/dim/issues/2127)).
//!
//! A caller outside a scope holds no instance key, so it names what it wants,
//! and the owner of the target holds the index and does the lookup:
//!
//! - a Session's [`SessionScope`] resolves one of its own lines and its own
//!   Session faces, for the Session's parts and their runtimes; it holds no
//!   Session id, so a caller cannot name another Session, and the scope itself
//!   is not one of the faces it resolves;
//! - Agents' `sessions` resolves a Session, and a line of it, for the process
//!   (`dim-app-server`): it finds the Session — loading it for the call when it
//!   is not loaded (D5) — and then calls [`SessionScope::line_call`] or
//!   [`SessionScope::call`] in that instance.
//!
//! Three data operations carry every routed call, with the same arguments in
//! every language:
//!
//! - [`SessionScope::line_call`] — `{lineId, service, method, args}`;
//! - [`SessionScope::call`] — `{service, method, args}`, for the Session's own
//!   faces;
//! - `sessions.call` — `{sessionId, lineId?, service, method, args}`, which
//!   takes the same two forms for a process caller.
//!
//! Each call looks the target up again, so a caller never keeps a live target
//! (D4). Rust calls the same two `SessionScope` operations: it builds `args` from the target
//! operation's request type and reads the reply as its reply type.
//!
//! What a call resolves is the target scope's data face in the catalog. A name
//! the assembly marks `internal(reason)`, a mechanism registration point
//! (whose entries belong to the registering generation) and a scope lifecycle
//! service are refused as [`RouteError::NotDataFace`]; a data face of the
//! other scope is [`RouteError::WrongScope`]. Everything else about the call
//! belongs to the owner: the route passes the method and its arguments through
//! and returns the owner's reply, or the owner's own failure as it wrote it.
//!
//! Only the process path can find a Session that has no live instance: Agents
//! loads it for the call (D5), so [`RouteError::NoSession`] means the Session
//! does not exist, or is closed and cannot load again. A Session that is
//! closing answers [`RouteError::SessionClosing`], and a line target answers it
//! too, because closing the Session closes its lines. A line that is closing or
//! closed, or that belongs to another Session, answers [`RouteError::NoLine`];
//! that is final for the line: routing never retries it. A selected scope
//! that has no provider of the service answers [`RouteError::NoService`], for
//! example when its profile does not install that service.

use crate::*;
use rutis::Ctx;
use rutis::host::CtxHost;
use rutis_bridge::session::{
    Error as BridgeError, HostDispatch, Value as BridgeValue, decode_value, host_key_in, settle,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Weak};

/// What a route answers: the target's reply, or why it did not reach one.
pub type Routed<T> = std::result::Result<T, RouteError>;

/// Why a routed call did not reach a reply.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
pub enum RouteError {
    /// The Session is not there, has no owner, or is closed and cannot load
    /// again. Only a process caller receives it; Agents loads and holds a
    /// Session that is merely not loaded (ADR 027 D5), so this is final.
    #[error("no live Session {0}")]
    NoSession(String),
    /// The Session instance is closing, and so is a call to one of its lines.
    /// A Session-scoped caller ends its work, and a process caller reads the
    /// same answer as `session_closing` and ends the work it was doing.
    #[error("Session {0} is closing")]
    SessionClosing(String),
    /// Agents is reloading and cannot take calls yet. A process caller retries
    /// later.
    #[error("Agents is reloading: {0}")]
    SessionReloading(String),
    /// The Session exists but cannot be loaded now: its restore failed, or the
    /// Agent that owns it is unavailable. The caller reports the reason and
    /// does not retry.
    #[error("Session {session} is unavailable: {reason}")]
    SessionUnavailable { session: String, reason: String },
    /// The Session is live but the line is closing, closed, or not one of its
    /// lines. Final for that line: no hold and no retry.
    #[error("no line {line} in Session {session}")]
    NoLine { session: String, line: String },
    /// The Session holds the line, and the line ended: its operations answer
    /// `branch_ended`, which is what its callers handle.
    #[error("line {line} of Session {session} has ended")]
    LineEnded { session: String, line: String },
    /// The Session or line was selected, but no provider of `service` is
    /// installed there, for example when its profile leaves the service out.
    /// The holder answers it, not an owner; final, no retry.
    #[error("{service} is not provided there")]
    NoService { service: String },
    /// The name is not a data face a route resolves there: the assembly marks
    /// it internal, it is a mechanism registration point, or it is a scope
    /// lifecycle service. A permanent answer: the request is wrong.
    #[error("{service} is not a routable data face")]
    NotDataFace { service: String },
    /// The service is a data face a route resolves, but this operation of it
    /// is not: its call needs a cancellation or a cleanup the routed call
    /// cannot carry, so only a direct call keeps its lifetime behaviour.
    #[error("{service}.{method} is not a routable operation")]
    MethodNotRoutable { service: String, method: String },
    /// The name is a data face, but not of the scope the route reaches.
    #[error("{service} is not a {group} service")]
    WrongScope { service: String, group: String },
    /// The owner's own failure, with the name, the code it reported and the
    /// message it wrote; routing does not restate them. `reloading` is that
    /// code's "try again later", so a caller retries exactly what the owner
    /// says it may retry.
    #[error("{message}")]
    Owner {
        name: String,
        code: Option<String>,
        message: String,
        /// The owner's failure as data, when its error type carries a serde
        /// value: a caller can act on the same structure a direct call would
        /// read, instead of parsing the message.
        data: Option<Box<serde_json::Value>>,
        reloading: bool,
    },
}

impl RouteError {
    /// The code a caller matches on, as the `sessions` envelope carries it.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoSession(_) => "no_session",
            Self::SessionClosing(_) => "session_closing",
            Self::SessionReloading(_) => "session_reloading",
            Self::SessionUnavailable { .. } => "session_unavailable",
            Self::NoLine { .. } => "no_line",
            Self::LineEnded { .. } => "line_ended",
            Self::NoService { .. } => "no_service",
            Self::NotDataFace { .. } => "not_data_face",
            Self::MethodNotRoutable { .. } => "method_not_routable",
            Self::WrongScope { .. } => "wrong_scope",
            Self::Owner { .. } => "owner",
        }
    }
}

/// One of this Session's lines' owner `T`, selected by id for a part of the
/// same Session (ADR 027 D1, D2).
///
/// Temporary: the only callers are the file tools' bound reads, the exec
/// tool's background tasks and the reply language's cell. Each of those owners
/// takes over its own reach — a data face, or a part in the branch scope — when
/// its board lands ([#2026-B], [#2025], [#2027-B]), and this function goes with
/// them. Do not add callers. A line that is not live answers
/// [`RouteError::NoLine`].
///
/// [#2026-B]: https://github.com/arcships/dim/issues/2026
/// [#2025]: https://github.com/arcships/dim/issues/2025
/// [#2027-B]: https://github.com/arcships/dim/issues/2027
pub fn line_owner<T: ?Sized + Send + Sync + 'static>(
    scope: &SessionScope,
    line_id: &str,
) -> Routed<Arc<T>> {
    let line = scope.line_context(line_id)?;
    line.public::<T>().map_err(owner)
}

/// What a caller acts on when a routed call or selection fails: a line that is
/// gone refuses the work as ended, a Session that is closing closes it, and an
/// owner's failure keeps the owner's message under its own name.
impl From<RouteError> for crate::AgentError {
    fn from(error: RouteError) -> Self {
        match error {
            RouteError::LineEnded { line, .. } => crate::AgentError::BranchEnded(line),
            // A line the Session does not hold is not a line that ended.
            RouteError::NoLine { line, .. } => crate::AgentError::UnknownBranch(line),
            RouteError::NoSession(session) | RouteError::SessionClosing(session) => {
                crate::AgentError::Closed(session)
            }
            RouteError::SessionReloading(reason) => crate::AgentError::Reloading(reason),
            RouteError::SessionUnavailable { session, reason } => {
                crate::AgentError::Closed(format!("{session} is unavailable: {reason}"))
            }
            // An owner's refusal keeps its kind: the RPC layer answers the code
            // the owner chose instead of a generic failure.
            RouteError::Owner {
                name,
                code: Some(code),
                message,
                ..
            } => match code.as_str() {
                "InvalidInput" => crate::AgentError::InvalidInput(message),
                "Closed" => crate::AgentError::Closed(message),
                "UnknownBranch" => crate::AgentError::UnknownBranch(message),
                "BranchEnded" => crate::AgentError::BranchEnded(message),
                "InputBlocked" => crate::AgentError::InputBlocked(message),
                "PublicationUnknown" => crate::AgentError::PublicationUnknown(message),
                "Cancelled" => crate::AgentError::Cancelled(message),
                "Reloading" => crate::AgentError::Reloading(message),
                "AmbiguousSubmission" => crate::AgentError::AmbiguousSubmission(message),
                _ => crate::AgentError::fault(name, message),
            },
            RouteError::Owner { name, message, .. } => crate::AgentError::fault(name, message),
            error @ (RouteError::NoService { .. }
            | RouteError::NotDataFace { .. }
            | RouteError::MethodNotRoutable { .. }
            | RouteError::WrongScope { .. }) => {
                crate::AgentError::fault("route", error.to_string())
            }
        }
    }
}

/// A call to one of the caller's own Session's lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LineCall {
    pub line_id: String,
    pub service: String,
    pub method: String,
    /// The method's arguments, in order.
    #[serde(default)]
    pub args: Vec<serde_json::Value>,
}

impl LineCall {
    /// The call to `service.method(args...)` in the line `line_id`.
    pub fn new(
        line_id: impl Into<String>,
        service: impl Into<String>,
        method: impl Into<String>,
        args: Vec<serde_json::Value>,
    ) -> Self {
        Self {
            line_id: line_id.into(),
            service: service.into(),
            method: method.into(),
            args,
        }
    }
}

/// A call to one of the caller's own Session's data faces.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCall {
    pub service: String,
    pub method: String,
    /// The method's arguments, in order.
    #[serde(default)]
    pub args: Vec<serde_json::Value>,
}

impl SessionCall {
    /// The call to `service.method(args...)` in this Session.
    pub fn new(
        service: impl Into<String>,
        method: impl Into<String>,
        args: Vec<serde_json::Value>,
    ) -> Self {
        Self {
            service: service.into(),
            method: method.into(),
            args,
        }
    }
}

/// Names routing does not resolve: the mechanism's registration points, whose
/// entries belong to the part that registered them and are reachable only
/// inside that generation
/// ([ADR 027](../../../docs/adr/027-cross-scope-access-by-id.md) D3), and the
/// scope lifecycle services the runtime provides.
/// The code a marked Rust service reports for `AgentError::Reloading`: the
/// owner's own word for "try again later".
const RELOADING: &str = "Reloading";

/// Operations a route does not resolve even though their service is a data
/// face: each takes a function, or hands the caller a subscription or a
/// cancellation to settle, and a routed call carries data only. The list is
/// maintained by hand; the generated authoring requests read this same
/// constant, so the runtime and the declarations cannot disagree.
pub const LIFECYCLE_METHODS: [(&str, &str); 18] = [
    ("dispatcher", "consume"),
    ("dispatcher", "listen"),
    ("guideEntries", "observe"),
    ("guideEntries", "register"),
    ("permission", "check"),
    ("submitChecks", "register"),
    ("toolHost", "execute"),
    ("toolRegistry", "adopt"),
    ("toolRegistry", "claim"),
    ("toolRegistry", "register"),
    ("toolRegistry", "observeSources"),
    ("toolRegistry", "resolveWrite"),
    ("toolRegistry", "run"),
    ("toolSourcesView", "observe"),
    ("timelineTree", "create"),
    ("uiResources", "publishFile"),
    ("uiResources", "withdraw"),
    ("wait", "wait"),
];

/// The Session's own scope resolves a line and the Session's faces; it is not
/// one of the faces a routed call resolves, so `sessionScope.call` cannot reach
/// `sessionScope.lineCall`. Session parts inject this Session's services
/// directly instead.
const NOT_CALLABLE: [&str; 1] = ["sessionScope"];

/// The scope lifecycle services: the runtime provides them, and a route does
/// not hand them to a caller.
const LIFECYCLE_SERVICES: [&str; 2] = ["sessionLifecycle", "branchLifecycle"];

const REGISTRATION_POINTS: [&str; 2] = ["sessionMethods", "promptRegistry"];

/// One Session's own lines and data faces, provided to the Session's parts and
/// their runtimes as the Session name `sessionScope`.
///
/// It holds its Session and no other: a part of a Session reaches its own
/// Session's lines only. `describe` joins it with base-3.
pub struct SessionScope {
    session: Weak<crate::assembly::SessionAssembly>,
    session_id: String,
    instance: rutis::host::InstanceId,
}

impl Drop for SessionScope {
    fn drop(&mut self) {
        crate::scope::unregister_session_scope(self.instance);
    }
}

/// How `line_id` resolves for `scope`'s Session, for a caller that names it:
/// the one classification every caller reads.
pub fn line_selection(scope: &SessionScope, line_id: &str) -> LineSelection {
    let Some(session) = scope.session.upgrade() else {
        return LineSelection::Closing;
    };
    if session.loaded().is_err() {
        return LineSelection::Closing;
    }
    // A Session that started closing filters its lines out of `line` while the
    // tree still publishes them, so its lines read as closing, not as ended.
    if session.closing.is_cancelled() {
        return LineSelection::Closing;
    }
    match session.line(line_id) {
        Some(_) => LineSelection::Live,
        None => match session.published_result(line_id) {
            Ok(_) | Err(crate::AgentError::BranchEnded(_)) => LineSelection::Ended,
            Err(_) => LineSelection::Absent,
        },
    }
}

impl SessionScope {
    /// The scope of the Session `session` is publishing.
    pub(crate) fn new(
        session: &Arc<crate::assembly::SessionAssembly>,
        instance: rutis::host::InstanceId,
    ) -> Self {
        Self {
            session: Arc::downgrade(session),
            session_id: session.id.clone(),
            instance,
        }
    }

    fn live(&self) -> Routed<Arc<crate::assembly::SessionAssembly>> {
        let closing = || RouteError::SessionClosing(self.session_id.clone());
        let session = self.session.upgrade().ok_or_else(closing)?;
        if session.closing.is_cancelled() {
            return Err(closing());
        }
        Ok(session)
    }

    /// The line `line_id` as its holder selects it: closing or not, while the
    /// Session's loaded scope is there ([`RoutedSession::line`]).
    fn held_line(&self, line_id: &str) -> Routed<Arc<BranchRuntime>> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| RouteError::SessionClosing(self.session_id.clone()))?;
        if session.loaded().is_err() {
            return Err(RouteError::SessionClosing(self.session_id.clone()));
        }
        session
            .published_result(line_id)
            .map_err(|error| unselectable(&self.session_id, line_id, error))
    }

    /// The live line `line_id` of this Session. A Session that started closing
    /// while the line was being resolved answers `SessionClosing`, not
    /// `NoLine`: closing the Session closes its lines.
    fn line_context(&self, line_id: &str) -> Routed<Arc<BranchRuntime>> {
        let session = self.live()?;
        let line = session.line(line_id);
        // A Session that started closing while the line was being selected —
        // or whose loaded scope went with that close — answers `SessionClosing`:
        // its lines close with it.
        match self.live() {
            Ok(_) => {}
            Err(closing) => return Err(closing),
        }
        line.map(Ok).unwrap_or_else(|| {
            Err(match session.published_result(line_id) {
                // Published but closing, or recorded as ended: the line ended.
                Ok(_) => RouteError::LineEnded {
                    session: self.session_id.clone(),
                    line: line_id.to_owned(),
                },
                Err(error) => unselectable(&self.session_id, line_id, error),
            })
        })
    }
}

/// The one answer for a line id a caller named that this Session cannot
/// select: a line that ended (and one still closing) answers
/// [`RouteError::LineEnded`], an id the Session does not hold answers
/// [`RouteError::NoLine`]. Every caller that names a line classifies it here.
fn unselectable(session_id: &str, line: &str, error: crate::AgentError) -> RouteError {
    match error {
        crate::AgentError::BranchEnded(_) => RouteError::LineEnded {
            session: session_id.to_owned(),
            line: line.to_owned(),
        },
        _ => RouteError::NoLine {
            session: session_id.to_owned(),
            line: line.to_owned(),
        },
    }
}

/// How a line id a caller named resolves for one Session, as every caller that
/// names a line reads it: a live line, one that ended, none this Session
/// holds, or a line whose Session is closing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineSelection {
    Live,
    Ended,
    Absent,
    /// The Session itself is closing or no longer loaded: its lines close with
    /// it, and a caller answers `Closed` rather than an ended or unknown line.
    Closing,
}

/// A Session with the router its owning instance provides: what Agents routes
/// through. Only the runtime builds one, when a Session is loaded, so a crate
/// that merely holds a [`Session`] has no path to the router (ADR 027 appendix
/// F). A part of another language reaches the same router as the
/// `sessionScope` data face.
///
/// A bare [`Session`] cannot reach the router in any of these ways:
///
/// ```compile_fail
/// use dim_agent_runtime::Session;
/// fn read(session: &Session) {
///     let _ = session.routed();
/// }
/// ```
///
/// ```compile_fail
/// use dim_agent_runtime::{routed_scope, Session};
/// fn read(session: &Session) {
///     let _ = routed_scope(session);
/// }
/// ```
///
/// ```compile_fail
/// use dim_agent_runtime::RoutedSession;
/// fn build() {
///     let _ = RoutedSession::new(todo!(), todo!());
/// }
/// ```
#[derive(Clone)]
pub struct RoutedSession {
    session: Session,
    scope: Arc<SessionScope>,
}

impl RoutedSession {
    pub(crate) fn new(session: Session, scope: Arc<SessionScope>) -> Self {
        Self { session, scope }
    }
    /// How `line_id` resolves for this Session; see [`LineSelection`].
    pub fn selection(&self, line_id: &str) -> LineSelection {
        line_selection(&self.scope, line_id)
    }
    pub fn session(&self) -> &Session {
        &self.session
    }
    pub fn scope(&self) -> &Arc<SessionScope> {
        &self.scope
    }
    /// One of this Session's lines, for the mechanism caller that holds the
    /// Session.
    ///
    /// Unlike `sessionScope.lineCall`, the holder still selects a line that
    /// is closing, and a line of a Session that is closing: it reads and
    /// observes the line until its close settles, so a client watching or
    /// reading it gets the line's last state and its fixed head instead of an
    /// error ([#2227]). The face's own operations answer for a closing line
    /// (a write is refused there). The selection answers
    /// [`RouteError::NoLine`] once the line has left the tree, when the
    /// caller reads its ended head instead, and [`RouteError::SessionClosing`]
    /// once the Session's loaded scope is gone.
    ///
    /// The handle carries the line's data face ([`Line::context`]) and the
    /// reads and observations only the holder has. It is built from a
    /// `RoutedSession`, which only the runtime constructs, so a crate holding a
    /// bare [`Session`] has no path to it (ADR 027 appendix F).
    ///
    /// [#2227]: https://github.com/arcships/dim/pull/2227
    pub fn line(&self, line_id: &str) -> Routed<Line> {
        self.scope.held_line(line_id).map(Line)
    }
}

/// One line of a Session, for the mechanism caller that holds the Session
/// (ADR 027 D2): the line's data face, and the reads and observations a caller
/// inside the owning instance makes.
///
/// The face is what every other scope reaches by `(session, line)`; the reads
/// and observations here are the holder's own, and another language's observer
/// gets an operation instead ([#2027](https://github.com/arcships/dim/issues/2027)).
#[derive(Clone)]
pub struct Line(Arc<crate::BranchRuntime>);

impl Line {
    pub(crate) fn of(branch: crate::Branch) -> Self {
        Self(branch.0)
    }
    /// The value this line's state cell `S` published, for the caller that
    /// holds the line.
    pub fn get<S: Clone + Send + Sync + 'static>(&self) -> Option<S> {
        self.0.state_cell::<S>().map(|cell| cell.get())
    }
    /// Observes this line's state cell `S`.
    pub fn on<S: Clone + Send + Sync + 'static>(&self) -> Option<tokio::sync::watch::Receiver<S>> {
        self.0.state_cell::<S>().map(|cell| cell.subscribe())
    }
    /// This line's capability service `T`, including after a reload.
    pub fn service<T: ?Sized + crate::PublicService>(&self) -> crate::Result<Arc<T>> {
        self.0.public::<T>()
    }
    /// A face object for this line: the same operations the branch scope
    /// serves by name, as the branch scope's own copy. Built per call so the
    /// handle keeps no cycle with it.
    pub fn context(&self) -> crate::TimelineContext {
        self.0.face()
    }
    pub fn id(&self) -> &str {
        self.0.id()
    }
    /// Closes this line's scope without ending it: the holder's own operation,
    /// which settles the line's work and releases its subtree. The line leaves
    /// the Session's tree once its close settles. The flow tests drive a close
    /// through this, so it is a fixture binding rather than an owner
    /// operation.
    #[cfg(feature = "testing")]
    pub fn close(&self) -> BoxFuture<'static, crate::Result<()>> {
        self.0.close()
    }
    /// The published head of this line.
    pub fn sequence(&self) -> u64 {
        self.0.timeline().sequence()
    }
    /// Reads this line's own facts, as `timeline.query` does.
    pub async fn query(
        &self,
        query: crate::TimelineQuery,
    ) -> crate::Result<crate::TimelineQueryReply> {
        self.0.timeline().query(query).await
    }
    /// Confirms that `sequence` ends an atomic batch.
    pub async fn batch_end(&self, sequence: u64) -> crate::Result<()> {
        self.0.timeline().batch_end(sequence).await
    }
    /// The flow-test fixture's observation of this line's dispatch.
    #[cfg(feature = "testing")]
    pub(crate) fn dispatch_watch(
        &self,
    ) -> tokio::sync::watch::Receiver<crate::core::DispatchState> {
        self.0.dispatch_watch()
    }
    /// The line's Timeline, for the capability reads that are defined on it
    /// (`validate_context_boundary_at`). The handle itself offers no write;
    /// this is the one escape, kept for those reads' own contract.
    pub fn timeline(&self) -> &Timeline {
        self.0.timeline()
    }
    pub fn is_closing(&self) -> bool {
        self.0.is_closing()
    }
    /// Whether this line's own `branch/end` has committed.
    pub fn ended(&self) -> bool {
        self.0.ended()
    }
    /// Changes when the line's status may read differently.
    pub fn watch(&self) -> tokio::sync::watch::Receiver<()> {
        self.0.watch()
    }
    /// Dispatch progress: its dispatched sequence and failure.
    pub fn dispatch(&self) -> crate::core::DispatchSnapshot {
        self.0.dispatch()
    }
    /// Waits until this line's dispatch reached `sequence`.
    pub async fn reached(&self, sequence: u64) -> std::result::Result<(), crate::SessionFault> {
        self.0.reached(sequence).await
    }
    /// Publication progress of the line's Timeline.
    pub fn publication(&self) -> Publication {
        Publication(self.0.timeline().clone())
    }
    /// The line scope and the capabilities it installed.
    pub fn diagnostics(&self) -> rutis::host::diagnostics::RuntimeDiagnostics {
        self.0.diagnostics()
    }
}

#[rutis::service]
impl SessionScope {
    /// This Session's id.
    pub fn session_id(&self) -> String {
        self.session_id.clone()
    }
    /// This Session's phase: `Loading` until its Agent publishes it, `Active`
    /// while it runs, `Closing` from the moment its close starts, and `Closed`
    /// once the runtime settled it. A Session whose instance is gone reads
    /// `Closed`.
    pub fn phase(&self) -> crate::SessionPhase {
        self.session
            .upgrade()
            .map_or(crate::SessionPhase::Closed, |session| {
                session.activity.phase()
            })
    }

    /// Reports a failure of this Session's own work. The Session's supervisor
    /// closes it afterwards; a report that arrives once it closed changes
    /// nothing.
    pub fn report_fault(&self, fault: crate::SessionFault) {
        if let Some(session) = self.session.upgrade() {
            session.activity.faults().report(fault.into());
        }
    }

    /// An activity hold for accepted detached work: while any hold exists, an
    /// idle release refuses. `hold` belongs to the calling row, so it lasts
    /// until [`Self::release`] releases it or the row unloads; `None` once the
    /// Session is closing or its idle release is decided. A hold reports and
    /// cancels nothing, and never delays or refuses a close.
    pub fn hold(&self, caller: &Ctx) -> Option<u64> {
        self.session.upgrade()?.activity.hold(caller)
    }

    /// Releases a hold [`Self::hold`] returned to this row. A hold another row
    /// took answers `invalid`, an id already gone answers `false`.
    pub async fn release(
        &self,
        caller: &Ctx,
        id: u64,
    ) -> std::result::Result<bool, crate::AgentError> {
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| crate::AgentError::Closed(self.session_id.clone()))?;
        session.activity.release(caller, id).await
    }
    /// This Session as its own scope describes it: identity, whether it was
    /// restored, the configuration it was created with, and the Agent that owns
    /// it. The values are the ones the Session was assembled from, so a part
    /// reads them without a second lookup.
    pub fn describe(&self) -> Routed<crate::config::SessionDescription> {
        // The description stays readable while the Session closes: its values
        // are the ones the assembly was built from, and teardown code (mounted
        // cleanup, idle release) asks for them after the close starts.
        let session = self
            .session
            .upgrade()
            .ok_or_else(|| RouteError::SessionClosing(self.session_id.clone()))?;
        Ok(crate::config::SessionDescription {
            session_id: session.id.clone(),
            restored: session.restored,
            config: session.config.clone(),
            agent: session.assembly.config.clone(),
        })
    }

    /// Calls one of this Session's own data faces.
    pub async fn call(&self, call: SessionCall) -> Routed<Option<serde_json::Value>> {
        let session = self.live()?;
        let (catalog, faces) = session.reach();
        face(catalog, faces, &call.service, &call.method, SESSION_GROUP)?;
        let loaded = session.loaded().map_err(|error| {
            // The loaded scope goes away when the Session closes, so that
            // answer wins over the owner's wrapper.
            if session.closing.is_cancelled() {
                RouteError::SessionClosing(self.session_id.clone())
            } else {
                owner(error)
            }
        })?;
        call_face(
            &loaded.ctx,
            loaded.scope.instance,
            &call.service,
            &call.method,
            &call.args,
        )
        .await
    }

    /// Calls one of this Session's lines' data faces.
    pub async fn line_call(&self, call: LineCall) -> Routed<Option<serde_json::Value>> {
        let line = self.line_context(&call.line_id)?;
        face(
            line.catalog(),
            line.faces(),
            &call.service,
            &call.method,
            BRANCH_GROUP,
        )?;
        call_face(
            line.ctx(),
            line.scope_instance(),
            &call.service,
            &call.method,
            &call.args,
        )
        .await
    }
}

/// Whether a route resolves `service` as a data face of `group` (module docs).
/// The generated authoring types and the runtime's own answer must agree, and
/// this is the predicate a check compares them with.
pub fn resolves(
    catalog: &names::ServiceCatalog,
    faces: &Faces,
    service: &str,
    group: &str,
) -> bool {
    face(catalog, faces, service, "", group).is_ok()
}

/// Fails unless a route may resolve `service` as a data face of `group`
/// (module docs).
pub(crate) fn face(
    catalog: &names::ServiceCatalog,
    faces: &Faces,
    service: &str,
    method: &str,
    group: &str,
) -> Routed<()> {
    if LIFECYCLE_METHODS
        .iter()
        .any(|(refused_service, refused_method)| {
            *refused_service == service && *refused_method == method
        })
    {
        return Err(RouteError::MethodNotRoutable {
            service: service.into(),
            method: method.into(),
        });
    }
    // Only a name shared across languages is a data face; a native-only
    // registration stays inside its scope.
    if !catalog.is_shared(service) {
        return Err(RouteError::NotDataFace {
            service: service.into(),
        });
    }
    if REGISTRATION_POINTS.contains(&service)
        || LIFECYCLE_SERVICES.contains(&service)
        || (group == SESSION_GROUP && NOT_CALLABLE.contains(&service))
        || faces.reason(service).is_some()
    {
        return Err(RouteError::NotDataFace {
            service: service.into(),
        });
    }
    names::named_in_group(catalog, service, group).map_err(|_| RouteError::WrongScope {
        service: service.into(),
        group: group.into(),
    })
}

/// Calls `method` of the data face `service` in `instance`, as another
/// language would: the arguments travel as data and the reply comes back as
/// data.
pub(crate) async fn call_face(
    ctx: &Ctx,
    instance: rutis::host::InstanceId,
    service: &str,
    method: &str,
    args: &[serde_json::Value],
) -> Routed<Option<serde_json::Value>> {
    let dispatch = ctx
        .get_at::<dyn HostDispatch>(&host_key_in(service, instance))
        .ok_or_else(|| RouteError::NoService {
            service: service.into(),
        })?;
    let args = BridgeValue::List(
        args.iter()
            .map(|arg| BridgeValue::Data(arg.clone()))
            .collect(),
    );
    let reply = dispatch.invoke(method, args).map_err(owner)?;
    let value = settle(reply).await.map_err(owner)?;
    reply_value(value)
}

/// A method that answers nothing crosses as `undefined`; `null` is a value the
/// owner chose to reply with, and a caller reads the two differently.
fn reply_value(value: BridgeValue) -> Routed<Option<serde_json::Value>> {
    if matches!(value, BridgeValue::Undefined) {
        return Ok(None);
    }
    decode_value::<serde_json::Value>(value)
        .map(Some)
        .map_err(owner)
}

/// The owner's failure as the target wrote it, under the name it carries.
pub(crate) fn owner(error: impl Into<Failure>) -> RouteError {
    let failure = error.into();
    RouteError::Owner {
        name: failure.name,
        code: failure.code,
        message: failure.message,
        data: failure.data,
        reloading: failure.reloading,
    }
}

/// A failure's name and message, from either error surface a read answers
/// with.
pub(crate) struct Failure {
    name: String,
    code: Option<String>,
    message: String,
    data: Option<Box<serde_json::Value>>,
    reloading: bool,
}

impl From<AgentError> for Failure {
    fn from(error: AgentError) -> Self {
        Self {
            name: "AgentError".into(),
            code: Some(agent_code(&error).to_owned()),
            reloading: matches!(error, AgentError::Reloading(_)),
            message: error.to_string(),
            data: None,
        }
    }
}

/// The code a marked Rust service reports for an `AgentError`: its variant name,
/// spelled the way the generated declarations spell it.
fn agent_code(error: &AgentError) -> &'static str {
    match error {
        AgentError::InvalidInput(_) => "InvalidInput",
        AgentError::Closed(_) => "Closed",
        AgentError::UnknownBranch(_) => "UnknownBranch",
        AgentError::BranchEnded(_) => "BranchEnded",
        AgentError::InputBlocked(_) => "InputBlocked",
        AgentError::BranchRefused { .. } => "BranchRefused",
        AgentError::Storage(_) => "Storage",
        AgentError::PublicationUnknown(_) => "PublicationUnknown",
        AgentError::Build(_) => "Build",
        AgentError::Cancelled(_) => "Cancelled",
        AgentError::Reloading(_) => "Reloading",
        AgentError::AmbiguousSubmission(_) => "AmbiguousSubmission",
        AgentError::PartialSubmission(_) => "PartialSubmission",
        AgentError::Fault { .. } => "Fault",
        AgentError::Framework { .. } => "Framework",
        AgentError::Multiple(_) => "Multiple",
    }
}

impl From<BridgeError> for Failure {
    fn from(error: BridgeError) -> Self {
        match error {
            error @ (BridgeError::Remote { .. } | BridgeError::Binding { .. }) => {
                // The owner's own code says whether it may be retried; a Rust
                // service reports a reload as `Reloading` (`AgentError`'s variant
                // code), and the wire keeps it in the error graph.
                let reloading = error.code() == Some(RELOADING);
                let code = error.code().map(str::to_owned);
                let data = error.data().map(Box::new);
                let name = match &error {
                    BridgeError::Remote { name, .. } => name.clone(),
                    BridgeError::Binding { code, .. } => code.unwrap_or("BindingError").into(),
                    other => other.to_string(),
                };
                match error {
                    BridgeError::Remote { message, .. } | BridgeError::Binding { message, .. } => {
                        Self {
                            code,
                            reloading,
                            data,
                            name,
                            message,
                        }
                    }
                    other => Self {
                        code,
                        reloading,
                        data,
                        name,
                        message: other.to_string(),
                    },
                }
            }
            other => Self {
                name: "BridgeError".into(),
                code: None,
                message: other.to_string(),
                data: None,
                reloading: false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_void_reply_is_undefined_and_a_null_reply_is_a_value() {
        assert_eq!(reply_value(BridgeValue::Undefined).unwrap(), None);
        assert_eq!(
            reply_value(serde_json::Value::Null.into()).unwrap(),
            Some(serde_json::Value::Null)
        );
    }

    #[test]
    fn an_owner_failure_keeps_its_code() {
        let remote = |code: &str| BridgeError::Remote {
            name: "AgentError".into(),
            message: format!("{code}: absent"),
            graph: Some(serde_json::json!({
                "root": {"type": "reference", "value": 0},
                "nodes": [{"type": "error", "name": "AgentError", "code": code, "message": "absent"}],
            })),
        };
        let routed = owner(remote("UnknownBranch"));
        let RouteError::Owner {
            code, reloading, ..
        } = &routed
        else {
            panic!("the owner's failure crosses as Owner: {routed:?}");
        };
        assert_eq!(code.as_deref(), Some("UnknownBranch"), "{routed:?}");
        assert!(!reloading, "{routed:?}");
        assert_eq!(
            agent_code(&AgentError::UnknownBranch("absent".into())),
            "UnknownBranch"
        );
    }

    #[test]
    fn an_owner_failure_is_retryable_only_when_its_code_says_reloading() {
        let reloading = owner(AgentError::Reloading("timeline".into()));
        assert!(
            matches!(
                reloading,
                RouteError::Owner {
                    reloading: true,
                    ..
                }
            ),
            "{reloading:?}"
        );
        let permanent = owner(BridgeError::Binding {
            code: Some("not_reloadable"),
            message: "a permanent failure whose name mentions reload".into(),
            data: None,
        });
        assert!(
            matches!(
                permanent,
                RouteError::Owner {
                    reloading: false,
                    ..
                }
            ),
            "{permanent:?}"
        );
        // The production path of a Rust service's `Err`: a `Remote` error
        // whose graph carries the owner's own code.
        let remote = |code: &str, message: &str| BridgeError::Remote {
            name: "AgentError".into(),
            message: message.into(),
            graph: Some(serde_json::json!({
                "root": {"type": "reference", "value": 0},
                "nodes": [{"type": "error", "name": "AgentError", "code": code, "message": message}],
            })),
        };
        let reloading = owner(remote(RELOADING, "timeline is reloading"));
        assert!(
            matches!(
                reloading,
                RouteError::Owner {
                    reloading: true,
                    ..
                }
            ),
            "{reloading:?}"
        );
        let permanent = owner(remote(
            "not_reloadable",
            "a permanent failure whose name mentions reload",
        ));
        assert!(
            matches!(
                permanent,
                RouteError::Owner {
                    reloading: false,
                    ..
                }
            ),
            "{permanent:?}"
        );
    }
}
