//! Declared sources (settings-service §3–§4): JSON documents checked against
//! the owner's JSON Schema, the `settings` face owners register and use, and
//! the client's `settings.*` management methods.
use super::*;
use rutis::host::CtxHost;
use serde_json::{Value, json};

/// A JSON Schema source an owner registers (§3.1).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceDeclaration {
    pub source: String,
    pub user_file: String,
    /// Present when the source also has project scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_file: Option<String>,
    /// JSON Schema (draft 2020-12) whose root is `type: object`.
    pub schema: Value,
    /// JSON Pointers to members reachable through `properties`.
    #[serde(default)]
    pub user_only: Vec<String>,
}

/// An owner rule JSON Schema cannot express (settings-service §3.2), as a
/// check of the document after its defaults are filled and the schema
/// passes. The document is the owner's own data, so the reason is static
/// text the client may read.
pub type DocumentCheck = fn(&Value) -> std::result::Result<(), &'static str>;

pub(super) struct Declared {
    declaration: SourceDeclaration,
    validator: jsonschema::Validator,
    check: Option<DocumentCheck>,
}
impl Declared {
    /// Checks a declaration once, where it enters the host. `check` is the
    /// owner's rule beyond the schema; in-process Rust owners register one
    /// when their document has a typed reader, so an accepted write is
    /// always one the reader decodes (#2235 PR 1b).
    pub(super) fn compile(
        declaration: SourceDeclaration,
        check: Option<DocumentCheck>,
    ) -> std::result::Result<Self, String> {
        let error = |error: SettingsError| error.to_string();
        validate_namespace(&declaration.source).map_err(error)?;
        validate_file(&declaration.user_file).map_err(error)?;
        if let Some(file) = &declaration.project_file {
            validate_file(file).map_err(error)?;
        }
        if declaration.schema.get("type") != Some(&json!("object")) {
            return Err("schema root must be `type: object`".into());
        }
        let validator = jsonschema::draft202012::new(&declaration.schema)
            .map_err(|error| format!("schema does not compile: {}", error.masked()))?;
        for pointer in &declaration.user_only {
            if !reachable(&declaration.schema, pointer) {
                return Err(format!(
                    "user-only pointer {pointer} does not name a declared member"
                ));
            }
        }
        let declared = Self {
            declaration,
            validator,
            check,
        };
        declared
            .prepare(json!({}))
            .map_err(|error| format!("default document is invalid: {error}"))?;
        Ok(declared)
    }
    pub(super) fn declaration(&self) -> &SourceDeclaration {
        &self.declaration
    }
    pub(super) fn files(&self) -> (String, Option<String>) {
        (
            self.declaration.user_file.clone(),
            self.declaration.project_file.clone(),
        )
    }
    /// Defaults, then the schema, then the owner's own rule (§3.2).
    fn prepare(&self, mut document: Value) -> std::result::Result<Value, String> {
        if !document.is_object() {
            return Err("document must be an object".into());
        }
        fill(&self.declaration.schema, &mut document);
        if let Some(error) = self.validator.iter_errors(&document).next() {
            return Err(format!("{}: {}", error.instance_path(), error.masked()));
        }
        if let Some(check) = self.check {
            check(&document).map_err(str::to_owned)?;
        }
        Ok(document)
    }
    /// An owner write fails at the first user-only member it changes.
    fn user_only(&self, current: &Value, next: &Value) -> Result<()> {
        match self
            .declaration
            .user_only
            .iter()
            .find(|pointer| current.pointer(pointer) != next.pointer(pointer))
        {
            Some(pointer) => Err(SettingsError::UserOnlyField(pointer.clone())),
            None => Ok(()),
        }
    }
}
impl Format for Declared {
    type Document = Value;
    fn source(&self) -> &str {
        &self.declaration.source
    }
    fn decode(&self, bytes: Option<&[u8]>) -> Result<Value> {
        let document = match bytes {
            Some(bytes) => serde_json::from_slice(bytes)
                .map_err(|_| SettingsError::Invalid("invalid settings document"))?,
            None => json!({}),
        };
        self.prepare(document).map_err(|_| {
            SettingsError::Invalid("persisted settings document does not match its schema")
        })
    }
}

/// The document an agent may read (§1.2): every member reachable through
/// `properties` whose schema has `writeOnly: true` is removed, and the JSON
/// Pointers of those that held a value are returned in schema order.
fn without_write_only(schema: &Value, mut document: Value) -> (Value, Vec<String>) {
    fn hide(schema: &Value, value: &mut Value, at: &str, set: &mut Vec<String>) {
        let (Some(properties), Value::Object(members)) =
            (schema.get("properties").and_then(Value::as_object), value)
        else {
            return;
        };
        for (name, property) in properties {
            let path = format!("{at}/{}", name.replace('~', "~0").replace('/', "~1"));
            if property.get("writeOnly") == Some(&Value::Bool(true)) {
                if members.remove(name).is_some() {
                    set.push(path);
                }
            } else if let Some(member) = members.get_mut(name) {
                hide(property, member, &path, set);
            }
        }
    }
    let mut set = Vec::new();
    hide(schema, &mut document, "", &mut set);
    (document, set)
}

/// Whether `schema`, or a member reachable from it through `properties`, has
/// `writeOnly: true`: an agent may not write a value there (§1.2).
fn holds_write_only(schema: &Value) -> bool {
    schema.get("writeOnly") == Some(&Value::Bool(true))
        || schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|properties| properties.values().any(holds_write_only))
}

/// Fills missing members that have a `default`, through `properties` only.
fn fill(schema: &Value, value: &mut Value) {
    let (Some(properties), Value::Object(members)) =
        (schema.get("properties").and_then(Value::as_object), value)
    else {
        return;
    };
    for (name, property) in properties {
        if let Some(default) = property.get("default")
            && !members.contains_key(name)
        {
            members.insert(name.clone(), default.clone());
        }
        if let Some(member) = members.get_mut(name) {
            fill(property, member);
        }
    }
}
/// The subschema a JSON Pointer names through `properties`.
fn schema_at<'a>(schema: &'a Value, pointer: &str) -> Option<&'a Value> {
    let tokens = pointer.strip_prefix('/')?;
    tokens.split('/').try_fold(schema, |schema, token| {
        schema
            .get("properties")?
            .get(token.replace("~1", "/").replace("~0", "~"))
    })
}
/// Whether an RFC 6901 pointer names an object member through `properties`.
fn reachable(schema: &Value, pointer: &str) -> bool {
    schema_at(schema, pointer).is_some()
}

/// A registered source as its owner names it: the row that registered it and
/// the source name. An id of another row is `invalid` to `read` and `change`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceId {
    pub instance: String,
    pub source: String,
}

/// `read` request: the owner's binding and the scope it reads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Read {
    pub source: SourceId,
    pub scope: SettingsScope,
}
/// `change` request: the owner's binding and the scope it changes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    pub source: SourceId,
    pub scope: SettingsScope,
}
/// `read_user`, `replace_user` and `agent_read` requests: a source name, as a
/// client names it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadUser {
    pub source: String,
    pub scope: SettingsScope,
}
/// `replace_user` request: the whole document under the revision the client
/// held when it edited it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaceUser {
    pub source: String,
    pub scope: SettingsScope,
    pub expected_revision: String,
    pub document: Value,
}
/// `agent_set` request: one member to set, by JSON Pointer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentSet {
    pub source: String,
    pub scope: SettingsScope,
    pub pointer: String,
    pub value: Value,
}
/// `declared_sources` request: one row, or every row when absent.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredSources {
    #[serde(default)]
    pub instance: Option<String>,
}
/// `authorize_project` request: the working directory to admit.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizeProject {
    pub cwd: PathBuf,
}

/// What one owner states as its change: the stored document in, the next
/// document out. Settings calls it outside the commit order and runs it again
/// when the stored document moved, so the callback sees the document it
/// changes.
pub trait DocumentChange: Send + Sync + 'static {
    fn apply<'a>(
        &'a self,
        current: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, ChangeRejection>>;
}

/// A change the calling row states across the wire: the callback receives the
/// current document and answers `{document}` or a refusal.
struct RemoteChange(rutis_bridge::session::RemoteFunction);
impl DocumentChange for RemoteChange {
    fn apply<'a>(
        &'a self,
        current: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, ChangeRejection>> {
        Box::pin(async move {
            let reply = self
                .0
                .call_async(vec![current.clone().into()])
                .await
                .map_err(|error| ChangeRejection::new("failed", error.to_string()))?;
            match serde_json::from_value::<ChangeReply>(
                reply
                    .json()
                    .map_err(|error| ChangeRejection::new("failed", error.to_string()))?,
            ) {
                Ok(ChangeReply::Document { document }) => Ok(document),
                Ok(ChangeReply::Rejected { code, message }) => {
                    Err(ChangeRejection::new(code, message))
                }
                Err(error) => Err(ChangeRejection::new("failed", error.to_string())),
            }
        })
    }
}

/// What a wire change callback answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum ChangeReply {
    Document { document: Value },
    Rejected { code: String, message: String },
}

/// The Rust spelling of a wire change callback: a closure over the current
/// document.
pub struct LocalChange<F>(pub F);
impl<F> DocumentChange for LocalChange<F>
where
    F: Fn(&Value) -> std::result::Result<Value, ChangeRejection> + Send + Sync + 'static,
{
    fn apply<'a>(
        &'a self,
        current: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, ChangeRejection>> {
        Box::pin(async move { (self.0)(current) })
    }
}

/// A change its owner refuses. `code` is the owner's own machine-readable
/// reason, which crosses as the refused change's `reason`.
#[derive(Clone, Debug)]
pub struct ChangeRejection {
    pub code: String,
    pub message: String,
}
impl ChangeRejection {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// The document an agent may read (§1.2): `write_only` names the pointers
/// whose member held a value and was hidden.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDocument {
    pub document: Value,
    pub write_only: Vec<String>,
}
impl AgentDocument {
    fn redact(declaration: &SourceDeclaration, document: Value) -> Self {
        let (document, write_only) = without_write_only(&declaration.schema, document);
        Self {
            document,
            write_only,
        }
    }
}

/// One declared source as its registration row sees it: the id it reads and
/// changes by, the schema, the user-only pointers and whether any member is
/// hidden from agents.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredSource {
    pub id: SourceId,
    pub schema: Value,
    /// Whether the source also has project scope; never its file name.
    pub project: bool,
    pub user_only: Vec<String>,
    pub write_only_hint: bool,
}

/// What `settings` fails with: `{code, message}` (§6). A refused change keeps
/// the fixed code `rejected` and carries the owner's own code in `reason`.
#[derive(Debug, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SettingsFaceError {
    #[error("no settings source is registered under this id")]
    Unregistered,
    #[error("invalid settings source id")]
    Invalid,
    #[error("unknown settings source")]
    UnknownSource,
    #[error("invalid settings scope: {message}")]
    InvalidScope { message: String },
    #[error("invalid settings document: {message}")]
    InvalidDocument { message: String },
    #[error("settings field {pointer} is changed only by the user")]
    UserOnly { pointer: String },
    #[error("settings changed; read the document before changing it again")]
    Conflict,
    #[error("settings change was refused: {reason}")]
    Rejected { reason: String, message: String },
    #[error("settings write is not synced: {message}")]
    Unsynced { message: String },
    #[error("settings storage failed: {message}")]
    Storage { message: String },
    #[error("settings is closed")]
    Closed,
    #[error("settings operation was cancelled")]
    Cancelled,
}
impl From<SettingsError> for SettingsFaceError {
    fn from(error: SettingsError) -> Self {
        let message = error.to_string();
        match error {
            SettingsError::UnknownSource => Self::UnknownSource,
            SettingsError::InvalidSource => Self::Invalid,
            SettingsError::InvalidScope(_) => Self::InvalidScope { message },
            SettingsError::Document(_)
            | SettingsError::DocumentShape { .. }
            | SettingsError::Invalid(_)
            | SettingsError::Registration { .. } => Self::InvalidDocument { message },
            SettingsError::UserOnlyField(pointer) => Self::UserOnly { pointer },
            SettingsError::Conflict => Self::Conflict,
            SettingsError::Rejected { reason, message } => Self::Rejected { reason, message },
            SettingsError::Storage(FileError::Unsynced { .. }) => Self::Unsynced { message },
            SettingsError::Closed => Self::Closed,
            SettingsError::Cancelled => Self::Cancelled,
            SettingsError::Storage(_) | SettingsError::Persistence | SettingsError::Worker(_) => {
                Self::Storage { message }
            }
        }
    }
}

/// The `settings` face over the owner's documents (§4.2). `SettingsEngine`
/// holds them; this type is the only way in, for this process and for every
/// other language. Only `register` uses the caller's identity, to withdraw
/// its sources when the calling row unloads; each source has one owner
/// (AGENTS.md rule 11).
pub struct Settings(pub(super) Arc<SettingsEngine>);

/// The one member an agent sets: the current document with `pointer` replaced.
struct SetMember {
    pointer: String,
    value: Value,
}
impl DocumentChange for SetMember {
    fn apply<'a>(
        &'a self,
        current: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<Value, ChangeRejection>> {
        Box::pin(async move {
            let mut next = current.clone();
            let Some(member) = next.pointer_mut(&self.pointer) else {
                return Err(ChangeRejection::new(
                    "unknown_member",
                    format!("no member at {}", self.pointer),
                ));
            };
            *member = self.value.clone();
            Ok(next)
        })
    }
}

#[rutis::service(name = "settings")]
impl Settings {
    /// Registers a declared source until the calling row unloads, and answers
    /// the id its owner reads and changes it by. A gone caller row is
    /// refused; the row's `apply` fails.
    pub async fn register(
        &self,
        caller: &Ctx,
        declaration: SourceDeclaration,
    ) -> std::result::Result<SourceId, SettingsFaceError> {
        Ok(self
            .0
            .register_declared_checked(caller, declaration, None)?)
    }

    /// The owner's document as it stands: no revision, because an owner
    /// states changes, not versions.
    pub async fn read(
        &self,
        caller: &Ctx,
        request: Read,
    ) -> std::result::Result<Value, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        self.0.check_open(&cancel)?;
        let (declared, path) = self.0.declared_of(&request.source, request.scope)?;
        let snapshot = self
            .0
            .read_source(declared, path, request.scope, &cancel)
            .await?;
        Ok(snapshot.document)
    }

    /// Applies one change to the owner's document. Settings serializes the
    /// writes, fills defaults, checks the schema and runs `change` again when
    /// the stored document moved; user-only members stay the user's.
    pub async fn change(
        &self,
        caller: &Ctx,
        request: Change,
        change: rutis_bridge::session::RemoteFunction,
    ) -> std::result::Result<Value, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        let (declared, path) = self.0.declared_of(&request.source, request.scope)?;
        let snapshot = self
            .0
            .change_declared_at(
                declared,
                path,
                request.scope,
                Arc::new(RemoteChange(change)),
                &cancel,
            )
            .await?;
        Ok(snapshot.document)
    }

    /// A client's draft read: the stored document and the revision it was
    /// read at. A write is accepted only at the revision the client held.
    pub async fn read_user(
        &self,
        caller: &Ctx,
        request: ReadUser,
    ) -> std::result::Result<SettingsSnapshot<Value>, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        Ok(self
            .0
            .read_user(&request.source, request.scope, &cancel)
            .await?)
    }

    /// A client's whole-document write at the revision it read; a stale
    /// revision is `conflict`, and a client may change user-only members.
    pub async fn replace_user(
        &self,
        caller: &Ctx,
        request: ReplaceUser,
    ) -> std::result::Result<SettingsSnapshot<Value>, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        Ok(self
            .0
            .replace_user(
                &request.source,
                request.scope,
                &request.expected_revision,
                request.document,
                &cancel,
            )
            .await?)
    }

    /// The document an agent may read: every `writeOnly` member is hidden and
    /// its pointer listed.
    pub async fn agent_read(
        &self,
        caller: &Ctx,
        request: ReadUser,
    ) -> std::result::Result<AgentDocument, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        Ok(self
            .0
            .agent_read(&request.source, request.scope, &cancel)
            .await?)
    }

    /// Sets one member as an agent: user-only and `writeOnly` members are
    /// refused, and the answer is the document as `agent_read` returns it.
    pub async fn agent_set(
        &self,
        caller: &Ctx,
        request: AgentSet,
    ) -> std::result::Result<AgentDocument, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        Ok(self
            .0
            .agent_set(
                &request.source,
                request.scope,
                request.pointer,
                request.value,
                &cancel,
            )
            .await?)
    }

    /// The declared sources the row `instance` registered and still holds,
    /// each with the id it reads and changes by. Without `instance`, every
    /// declared source of this process.
    pub fn declared_sources(&self, request: DeclaredSources) -> Vec<DeclaredSource> {
        self.0.declared_sources(request.instance.as_deref())
    }

    /// Admits `cwd` as a project root: opens the directory, records the root
    /// number and announces the authorization once. The same `cwd` answers the
    /// same number.
    pub async fn authorize_project(
        &self,
        caller: &Ctx,
        request: AuthorizeProject,
    ) -> std::result::Result<usize, SettingsFaceError> {
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        Ok(self.0.authorize_project(request.cwd, &cancel).await?)
    }

    /// The authorized projects of this process generation, each with the number
    /// its scopes carry. The table only grows; a reload rebuilds it from the
    /// admissions.
    pub fn authorized_projects(&self) -> Vec<ProjectAuthorized> {
        authorized_projects(self)
    }
}

impl SettingsEngine {
    pub(super) fn declared(
        &self,
        source: &str,
        scope: SettingsScope,
    ) -> Result<(Arc<Declared>, String)> {
        let declared = self
            .sources
            .get(source)
            .and_then(|registered| match &registered.value.kind {
                Kind::Declared(declared) => Some(declared.clone()),
                Kind::Rust(_) => None,
            })
            .ok_or(SettingsError::UnknownSource)?;
        if let SettingsScope::Project(root) = scope {
            if declared.declaration.project_file.is_none() {
                return Err(SettingsError::InvalidScope("source has no project scope"));
            }
            if self.project_path(root).is_err() {
                return Err(SettingsError::InvalidScope("unauthorized project"));
            }
        }
        let path = self.locate(
            &declared.declaration.user_file,
            declared.declaration.project_file.as_deref(),
            scope,
        )?;
        Ok((declared, path))
    }
    /// The same lookup for a source id: an id that names another row's
    /// registration is invalid, so an owner cannot reach a document it did not
    /// register.
    pub(super) fn declared_of(
        &self,
        id: &SourceId,
        scope: SettingsScope,
    ) -> Result<(Arc<Declared>, String)> {
        let registered = self
            .sources
            .get(&id.source)
            .ok_or(SettingsError::UnknownSource)?;
        if registered.value.owner != id.instance {
            return Err(SettingsError::InvalidSource);
        }
        self.declared(&id.source, scope)
    }
    /// A client's draft read of a declared source; a missing file is the
    /// default document.
    pub(super) async fn read_user(
        &self,
        source: &str,
        scope: SettingsScope,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<Value>> {
        self.check_open(cancel)?;
        let (declared, path) = self.declared(source, scope)?;
        self.read_source(declared, path, scope, cancel).await
    }
    /// A client's draft replace of a declared source if `expected` is its
    /// current revision, returning the stored document (with defaults).
    pub(super) async fn replace_user(
        self: &Arc<Self>,
        source: &str,
        scope: SettingsScope,
        expected: &str,
        document: Value,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<Value>> {
        self.check_open(cancel)?;
        let (declared, path) = self.declared(source, scope)?;
        let document = declared
            .prepare(document)
            .map_err(SettingsError::Document)?;
        self.replace(
            declared,
            path,
            scope,
            expected,
            document,
            |_, _| Ok(()),
            cancel,
        )
        .await
    }
    /// An owner's change of a declared source: the callback states
    /// `current → next`, Settings fills defaults and checks the schema on each
    /// attempt, and a write that lost the document's revision re-reads and runs
    /// the callback again. User-only members stay the user's on this path.
    pub(super) async fn change_declared(
        self: &Arc<Self>,
        source: &str,
        scope: SettingsScope,
        change: Arc<dyn DocumentChange>,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<Value>> {
        self.check_open(cancel)?;
        let (declared, path) = self.declared(source, scope)?;
        self.change_declared_at(declared, path, scope, change, cancel)
            .await
    }
    pub(super) async fn change_declared_at(
        self: &Arc<Self>,
        declared: Arc<Declared>,
        path: String,
        scope: SettingsScope,
        change: Arc<dyn DocumentChange>,
        cancel: &CancellationToken,
    ) -> Result<SettingsSnapshot<Value>> {
        let mut attempts = 0;
        loop {
            let current = self
                .read_source(declared.clone(), path.clone(), scope, cancel)
                .await?;
            let next = change.apply(&current.document).await.map_err(|rejection| {
                SettingsError::Rejected {
                    reason: rejection.code,
                    message: rejection.message,
                }
            })?;
            let next = declared.prepare(next).map_err(SettingsError::Document)?;
            let rules = declared.clone();
            let written = self
                .replace(
                    declared.clone(),
                    path.clone(),
                    scope,
                    &current.revision,
                    next,
                    move |current, next| rules.user_only(current, next),
                    cancel,
                )
                .await;
            match written {
                Err(SettingsError::Conflict) if attempts < CHANGE_ATTEMPTS => attempts += 1,
                written => return written,
            }
        }
    }
    /// The document an agent may read: every `writeOnly` member is hidden and
    /// its pointer listed.
    pub(super) async fn agent_read(
        &self,
        source: &str,
        scope: SettingsScope,
        cancel: &CancellationToken,
    ) -> Result<AgentDocument> {
        self.check_open(cancel)?;
        let (declared, path) = self.declared(source, scope)?;
        let snapshot = self
            .read_source(declared.clone(), path, scope, cancel)
            .await?;
        Ok(AgentDocument::redact(
            declared.declaration(),
            snapshot.document,
        ))
    }
    /// Sets one member as an agent: user-only and `writeOnly` members are
    /// refused, and the answer is the document as `agent_read` returns it.
    pub(super) async fn agent_set(
        self: &Arc<Self>,
        source: &str,
        scope: SettingsScope,
        pointer: String,
        value: Value,
        cancel: &CancellationToken,
    ) -> Result<AgentDocument> {
        self.check_open(cancel)?;
        let (declared, path) = self.declared(source, scope)?;
        let declaration = declared.declaration().clone();
        if declaration.user_only.iter().any(|name| name == &pointer) {
            return Err(SettingsError::UserOnlyField(pointer));
        }
        let member = schema_at(&declaration.schema, &pointer)
            .ok_or_else(|| SettingsError::Document(format!("no declared member at {pointer}")))?;
        if holds_write_only(member) {
            return Err(SettingsError::Rejected {
                reason: "write_only".into(),
                message: format!("{pointer} is hidden from agents"),
            });
        }
        let change = Arc::new(SetMember { pointer, value });
        let snapshot = self
            .change_declared_at(declared, path, scope, change, cancel)
            .await?;
        Ok(AgentDocument::redact(&declaration, snapshot.document))
    }
    /// One row's declared sources, or every row's when `instance` is none.
    pub(super) fn declared_sources(&self, instance: Option<&str>) -> Vec<DeclaredSource> {
        self.sources
            .all()
            .iter()
            .filter(|registered| instance.is_none_or(|instance| registered.value.owner == instance))
            .filter_map(|registered| match &registered.value.kind {
                Kind::Declared(declared) => {
                    let declaration = declared.declaration();
                    Some(DeclaredSource {
                        id: SourceId {
                            instance: registered.value.owner.clone(),
                            source: declaration.source.clone(),
                        },
                        schema: declaration.schema.clone(),
                        project: declaration.project_file.is_some(),
                        user_only: declaration.user_only.clone(),
                        write_only_hint: holds_write_only(&declaration.schema),
                    })
                }
                Kind::Rust(_) => None,
            })
            .collect()
    }
}
