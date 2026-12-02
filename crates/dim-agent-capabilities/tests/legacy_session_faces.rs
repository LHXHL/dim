use dim_agent_capabilities::file_access::{
    WorktreeAssociation, WorktreeAssociationError, WorktreeAssociations, WorktreeDirectory,
};
use dim_agent_capabilities::prompt_sources::{SessionLanguage, SessionLanguageReply};
use dim_agent_runtime::{AgentConfig, ReplyLanguage, SessionScope};
use rutis::Ctx;
use rutis::host::CtxHost;
use rutis_bridge::session::call_service;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

async fn wire<T: serde::de::DeserializeOwned + serde::Serialize>(
    root: &Ctx,
    name: &str,
    method: &str,
    args: impl serde::Serialize,
) -> T {
    call_service(root, name, method, args)
        .await
        .unwrap_or_else(|error| panic!("{name}.{method}: {error}"))
}

#[tokio::test]
async fn the_sessions_reply_language_answers_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    root.provide(SessionLanguage::new(Some(ReplyLanguage::SimplifiedChinese)))
        .unwrap();
    let binding = root.get::<SessionLanguage>().unwrap();
    let face: SessionLanguageReply = wire(&root, "sessionLanguage", "get", ()).await;
    assert_eq!(binding.get(), face);
    assert_eq!(
        face,
        SessionLanguageReply {
            language: Some(ReplyLanguage::SimplifiedChinese),
        },
        "the wire carries the operator's code, not a name"
    );
}

#[tokio::test]
async fn the_worktree_association_answers_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    root.provide(WorktreeAssociations::new(Arc::new(move |request| {
        let counted = counted.clone();
        Box::pin(async move {
            assert_eq!(request.session_id, "session");
            assert_eq!(
                request.directory(),
                WorktreeDirectory {
                    repository: "/repo".into(),
                    root: "/repo/tree".into(),
                }
            );
            assert_eq!(request.subtree, "/repo/tree/sub");
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    })))
    .unwrap();
    let binding = root.get::<WorktreeAssociations>().unwrap();
    let request = WorktreeAssociation {
        session_id: "session".into(),
        repository: "/repo".into(),
        root: "/repo/tree".into(),
        subtree: "/repo/tree/sub".into(),
    };
    binding.associate(request.clone()).await.unwrap();
    let face: () = wire(&root, "worktreeAssociations", "associate", (request,)).await;
    assert_eq!(face, ());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the binding and the face each ran the owner's write"
    );
}

#[tokio::test]
async fn a_worktree_association_failure_crosses_as_a_code_and_a_message() {
    let root = Ctx::root().unwrap();
    root.provide(WorktreeAssociations::new(Arc::new(|_| {
        Box::pin(async {
            Err(WorktreeAssociationError::Failed {
                message: "session is closed".into(),
            })
        })
    })))
    .unwrap();
    let request = WorktreeAssociation {
        session_id: "session".into(),
        repository: "/repo".into(),
        root: "/repo/tree".into(),
        subtree: "/repo/tree/sub".into(),
    };
    let error = call_service::<()>(&root, "worktreeAssociations", "associate", (request,))
        .await
        .expect_err("the owner refused the write");
    assert_eq!(error.code(), Some("failed"));
    assert!(error.to_string().contains("session is closed"));
}

#[tokio::test]
async fn the_session_scope_describes_what_three_faces_used_to() {
    use dim_agent_runtime::{AgentBuilder, Feature, SessionConfig, testing::MinimalHost};

    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::mock_hosts(&mut builder);
    dim_agent_capabilities::defaults::install(&mut builder);
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = reads.clone();
    builder.require_feature(Feature::new("test.session-description").session(
        "test.session-description",
        move |names| {
            Ok(Box::new(SessionDescriber {
                binding: names.key()?,
                reads: observed.clone(),
            }))
        },
    ));
    let host = MinimalHost::start(&builder).await.unwrap();
    host.create_session(SessionConfig::default(), Default::default())
        .await
        .unwrap();
    host.create_session(SessionConfig::default(), Default::default())
        .await
        .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    host.close().await.unwrap();
}

struct SessionDescriber {
    binding: rutis::host::Key<SessionScope>,
    reads: Arc<AtomicUsize>,
}

impl rutis::host::DynPlugin for SessionDescriber {
    fn name(&self) -> &str {
        "test.session-description"
    }

    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.binding.erase()]
    }

    fn apply<'a>(
        &'a self,
        ctx: &'a Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let scope = ctx.require_at(&self.binding)?;
            let description = scope.describe().map_err(|error| {
                rutis::Error::msg(format!("Session description unavailable: {error}"))
            })?;
            assert_eq!(description.session_id, scope.session_id());
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(rutis::host::Effect::Done)
        })
    }
}
