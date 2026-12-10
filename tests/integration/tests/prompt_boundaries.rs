use dim_agent_capabilities::{defaults, host::*};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{testing::MinimalHost, *};
use dim_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::sync::Arc;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct GatedPrompts {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl LoadPrompt for GatedPrompts {
    fn load(
        &self,
        target: PromptSourceTarget,
        _: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if target.source == "blocked" {
                self.started.notify_one();
                self.release.notified().await;
            }
            Ok(Some(prompt(
                &target.source,
                "1",
                &target.source,
                target.scope,
            )))
        })
    }
}

fn prompt(source: &str, version: &str, body: &str, scope: PromptScope) -> PromptEntry {
    PromptEntry {
        source: source.into(),
        version: version.into(),
        body: body.into(),
        scope,
        delivery: PromptDelivery::Context,
        order: 0,
    }
}

fn assert_healthy(session: &Session) {
    let state = session.state("main").unwrap();
    assert!(!state.closed, "branch unexpectedly closed: {state:?}");
    assert!(
        state.failure.is_none(),
        "branch unexpectedly failed: {state:?}"
    );
}

struct EndScopeBeforeAdoption(PromptScope, Key<Timeline>, Key<Dispatcher>);

impl EndScopeBeforeAdoption {
    fn new(names: &Names<'_>, scope: PromptScope) -> rutis::Result<Self> {
        Ok(Self(scope, names.key()?, names.key()?))
    }
}

impl DynPlugin for EndScopeBeforeAdoption {
    fn name(&self) -> &str {
        "EndScopeBeforeAdoption"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.1.erase(), self.2.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.1)?;
            let dispatcher = ctx.require_at(&self.2)?;
            timeline.append(
                EventKind::ContextScope(ContextScopeData {
                    scope: self.0.clone(),
                    status: ContextScopeStatus::Started,
                })
                .into(),
            )?;
            let scope = self.0.clone();
            dispatcher.listen(
                ctx,
                "EndScopeBeforeAdoption".to_owned(),
                vec!["prompt/configure-result".to_owned()],
                Arc::new(move |_| {
                    let timeline = timeline.clone();
                    let scope = scope.clone();
                    Box::pin(async move {
                        let result: std::result::Result<(), AgentError> = async move {
                            timeline.append(
                                EventKind::ContextScope(ContextScopeData {
                                    scope,
                                    status: ContextScopeStatus::Ended,
                                })
                                .into(),
                            )?;
                            Ok(())
                        }
                        .await;
                        result.map_err(Into::into)
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[tokio::test]
async fn scope_ended_in_committed_tail_supersedes_loading_result() {
    let scope = PromptScope::Task {
        timeline: "main".into(),
        id: "task".into(),
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::mock_hosts(&mut builder);
    let task_scope = scope.clone();
    builder.require_feature(Feature::new("EndScopeBeforeAdoption").branch(
        "EndScopeBeforeAdoption",
        move |names| {
            Ok(Box::new(EndScopeBeforeAdoption::new(
                names,
                task_scope.clone(),
            )?))
        },
    ));
    defaults::install_with_prompt(
        &mut builder,
        Arc::new(GatedPrompts {
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }),
        None,
    );
    let agent = MinimalHost::start(&builder).await.unwrap();
    let session = agent
        .create_session(SessionConfig::default(), Default::default())
        .await
        .unwrap();
    let result = session
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            reload: vec![PromptSourceTarget {
                source: "task rules".into(),
                scope,
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(result, ConfigureOutcome::Superseded);
    session.idle("main").await.unwrap();
    assert!(
        !chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|event| matches!(event.kind, EventKind::PromptChanged(_)))
    );
    assert_healthy(&session);
    agent.close().await.unwrap();
}
