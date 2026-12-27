use crate::storage::SessionStore;
use dim_agent_capabilities::{
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params},
    prompt::sources::{self as prompt_sources, SessionLanguage},
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{LineCall, Names, ReplyLanguage, SessionScope};
use dim_agent_types::ROOT_BRANCH_ID;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) const NAMESPACE: &str = "session.language";
const UNAVAILABLE: &str = "language_unavailable";
const FAILED: &str = "language_failed";

pub(crate) struct SessionLanguagePlugin {
    tree: Key<TimelineTree>,
    scope: Key<SessionScope>,
    language: Key<SessionLanguage>,
    methods: Key<SessionMethods>,
    store: Option<Key<SessionStore>>,
}
impl SessionLanguagePlugin {
    pub(crate) fn new(names: &Names<'_>, stored: bool) -> Result<Self, Error> {
        Ok(Self {
            tree: names.key()?,
            scope: names.key()?,
            language: names.key()?,
            methods: names.key()?,
            store: stored.then(|| names.key()).transpose()?,
        })
    }
}
struct LanguageHandler {
    tree: Arc<TimelineTree>,
    scope: Arc<SessionScope>,
    ctx: Ctx,
    key: Key<SessionLanguage>,
    gate: tokio::sync::Mutex<()>,
    store: Option<Arc<SessionStore>>,
}

impl LanguageHandler {
    fn cell(&self) -> Result<Arc<SessionLanguage>, RpcError> {
        if self.ctx.cancellation_token().is_cancelled() {
            return Err(RpcError::closed());
        }
        self.ctx.get_at(&self.key).ok_or_else(|| {
            RpcError::app(
                -32000,
                UNAVAILABLE,
                "This Session's prompt sources are unavailable",
            )
        })
    }

    fn read(&self) -> Result<Value, RpcError> {
        let language = self.cell()?;
        serialize_reply(&LanguageReadReply {
            language: language.get().language,
        })
    }

    async fn change(&self, value: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            session_id: String,
            language: Change,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Clear {
            action: ClearAction,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum ClearAction {
            Clear,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Change {
            Clear(Clear),
            Code(ReplyLanguage),
        }
        let Params {
            session_id,
            language,
        } = params(value)?;
        let requested = match language {
            Change::Clear(Clear {
                action: ClearAction::Clear,
            }) => None,
            Change::Code(code) => Some(code),
        };
        let language_cell = self.cell()?;
        let _guard = tokio::select! {
            guard = self.gate.lock() => guard,
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };
        if let Some(store) = self.store.as_deref() {
            store
                .set_session_language(&session_id, requested)
                .await
                .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
        }
        let change = language_cell.set(requested);
        let adoption = adopt_language(&self.scope, requested, change.version, ROOT_BRANCH_ID);
        let outcome = tokio::select! {
            result = adoption => {
                crate::connection::configuration_outcome(result?)?
            }
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        };
        for info in self.tree.directory().lines {
            if info.info.id == ROOT_BRANCH_ID {
                continue;
            }
            let adoption = adopt_language(&self.scope, requested, change.version, &info.info.id);
            let result = tokio::select! {
                result = adoption => result,
                _ = cancel.cancelled() => return Err(RpcError::interrupted()),
            };
            if let Err(error) = result {
                tracing::warn!(
                    error = ?error,
                    branch = %info.info.id,
                    "the reply language was not adopted on a loaded branch"
                );
            }
        }
        serialize_reply(&LanguageUpdateReply {
            language: requested,
            outcome,
        })
    }
}

impl DynPlugin for SessionLanguagePlugin {
    fn name(&self) -> &str {
        "SessionLanguage"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut injects = vec![self.tree.erase(), self.scope.erase(), self.methods.erase()];
        if let Some(store) = &self.store {
            injects.push(store.erase());
        }
        injects
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let scope = ctx.require_at(&self.scope)?;
            let methods = ctx.require_at(&self.methods)?;
            let store = match &self.store {
                Some(key) => Some(ctx.require_at(key)?),
                None => None,
            };
            let handler = Arc::new(LanguageHandler {
                tree,
                scope,
                ctx: ctx.clone(),
                key: self.language.clone(),
                gate: tokio::sync::Mutex::new(()),
                store,
            });
            SessionMethods::register_handler(
                &methods,
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("session.language.get", false, Interruption::Report),
                    MethodDecl::new("session.language.update", true, Interruption::Report),
                ],
                Arc::new(move |call, cancel, _| {
                    let handler = handler.clone();
                    let MethodCall { method, params, .. } = call;
                    Box::pin(async move {
                        match method.as_str() {
                            "session.language.get" => handler.read(),
                            _ => handler.change(params, cancel).await,
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

async fn adopt_language(
    scope: &SessionScope,
    value: Option<ReplyLanguage>,
    version: u64,
    line: &str,
) -> Result<dim_agent_runtime::ConfigureOutcome, RpcError> {
    let request = prompt_sources::language_update();
    let request = dim_agent_capabilities::prompt::PromptConfigure {
        model: request.model,
        reload: Vec::new(),
        sources: request
            .reload
            .into_iter()
            .map(|target| {
                let entry = prompt_sources::language_entry(value, target.scope.clone());
                dim_agent_capabilities::prompt::PromptSourceAdoption {
                    target,
                    entry,
                    version: Some(version),
                }
            })
            .collect(),
    };
    let reply = scope
        .line_call(LineCall::new(
            line,
            "prompt",
            "configure",
            vec![serde_json::to_value(&request).expect("a configure request is data")],
        ))
        .await?;
    serde_json::from_value(reply.unwrap_or_default())
        .map_err(|error| RpcError::app(-32603, "configure", error.to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LanguageReadReply {
    language: Option<ReplyLanguage>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LanguageUpdateReply {
    language: Option<ReplyLanguage>,
    outcome: &'static str,
}

fn serialize_reply(reply: &impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(reply).map_err(|error| RpcError::app(-32603, FAILED, error.to_string()))
}
