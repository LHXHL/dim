//! Session part: `session.language.get` and `session.language.update`
//! (methods contract A.1). The value lives in the Session's config record and
//! in PromptSources' live cell; this part reads both and changes both, then
//! has Prompt adopt the `dim/language` source.
use crate::storage::Store;
use dim_agent_capabilities::{
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params},
    prompt_sources,
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{LineCall, Names, ReplyLanguage, RouteError, SessionCall, SessionScope};
use dim_agent_types::ROOT_BRANCH_ID;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) const NAMESPACE: &str = "session.language";
const UNAVAILABLE: &str = "language_unavailable";
const FAILED: &str = "language_failed";

/// The Session's two reply-language methods; one per Session instance.
pub(crate) struct SessionLanguagePlugin {
    tree: Key<TimelineTree>,
    scope: Key<SessionScope>,
    methods: Key<SessionMethods>,
    /// Native storage, when the assembly has it: the record carries the value.
    store: Option<Key<Store>>,
}
impl SessionLanguagePlugin {
    pub(crate) fn new(names: &Names<'_>, stored: bool) -> Result<Self, Error> {
        Ok(Self {
            tree: names.key()?,
            scope: names.key()?,
            methods: names.key()?,
            store: stored.then(|| names.key()).transpose()?,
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
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("session.language.get", false, Interruption::Report),
                    MethodDecl::new("session.language.update", true, Interruption::Report),
                ],
                Arc::new(move |call, cancel, _| {
                    let tree = tree.clone();
                    let scope = scope.clone();
                    let store = store.clone();
                    let MethodCall { method, params, .. } = call;
                    Box::pin(async move {
                        match method.as_str() {
                            "session.language.get" => read(&scope).await,
                            _ => change(&tree, &scope, store.as_deref(), params, cancel).await,
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

/// `session.language.get`: the value the Session holds now, `null` when the
/// operator selected none.
async fn read(scope: &SessionScope) -> Result<Value, RpcError> {
    let reply = scope
        .call(SessionCall::new("sessionLanguage", "get", vec![]))
        .await?;
    let reply: prompt_sources::SessionLanguageReply =
        serde_json::from_value(reply.unwrap_or_default())
            .map_err(|error| RpcError::app(-32603, "language_read", error.to_string()))?;
    Ok(language_value(reply.language))
}

/// `session.language.update`: writes the record, replaces the live cell and
/// has Prompt adopt the source, all under the Session's language gate.
async fn change(
    tree: &TimelineTree,
    scope: &SessionScope,
    store: Option<&Store>,
    value: Value,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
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
    let language = match language {
        Change::Clear(Clear {
            action: ClearAction::Clear,
        }) => None,
        Change::Code(code) => Some(code),
    };
    // A failure before this write leaves the value unchanged; once the record
    // is written and the value replaced, a later failure or a cancellation
    // keeps the new value stored and leaves its delivery to each branch's
    // periodic check.
    if let Some(store) = store {
        store
            .set_session_language(&session_id, language)
            .await
            .map_err(|error| RpcError::app(-32000, FAILED, error.to_string()))?;
    }
    let applied = scope
        .call(SessionCall::new(
            "sessionLanguage",
            "update",
            vec![serde_json::to_value(language).expect("a reply language is data")],
        ))
        .await?;
    let applied: prompt_sources::SessionLanguageReply =
        serde_json::from_value(applied.unwrap_or_default())
            .map_err(|error| RpcError::app(-32603, "language_update", error.to_string()))?;
    let applied = applied.language;
    let adoption = adopt_language(scope, ROOT_BRANCH_ID);
    let outcome = tokio::select! {
        result = adoption => {
            crate::connection::configuration_outcome(result?)?
        }
        _ = cancel.cancelled() => return Err(RpcError::interrupted()),
    };
    // Every loaded branch adopts the value before this reply, so a request on
    // a side branch right after the update carries it; an idle branch only
    // gains a state entry and no turn. A cancellation abandons the remaining
    // branches to the periodic check, as on main. Unloaded branches read the
    // value when they load, and the periodic check remains the fallback.
    for info in tree.directory().lines {
        if info.info.id == ROOT_BRANCH_ID {
            continue;
        }
        let adoption = adopt_language(scope, &info.info.id);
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
    let mut answer = language_value(applied);
    answer["outcome"] = json!(outcome);
    Ok(answer)
}

/// Has `line`'s Prompt adopt the Session's language source, through the
/// line's own face.
async fn adopt_language(
    scope: &SessionScope,
    line: &str,
) -> Result<dim_agent_runtime::ConfigureOutcome, RpcError> {
    let value = scope
        .call(SessionCall::new("sessionLanguage", "get", vec![]))
        .await
        .map_err(|error| match error {
            RouteError::SessionClosing(_) => RpcError::closed(),
            other => RpcError::app(-32000, UNAVAILABLE, other.to_string()),
        })
        .and_then(|reply| {
            serde_json::from_value::<prompt_sources::SessionLanguageReply>(
                reply.unwrap_or_default(),
            )
            .map_err(|error| RpcError::app(-32603, "language_read", error.to_string()))
        })?
        .language;
    let language_source = prompt_sources::language_update();
    let request = dim_agent_capabilities::prompt::PromptConfigure {
        model: language_source.model,
        reload: Vec::new(),
        sources: language_source
            .reload
            .into_iter()
            .map(
                |target| dim_agent_capabilities::prompt::PromptSourceAdoption {
                    entry: prompt_sources::language_entry(value, target.scope.clone()),
                    target,
                },
            )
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

fn language_value(language: Option<ReplyLanguage>) -> Value {
    json!({ "language": language.map(ReplyLanguage::code) })
}
