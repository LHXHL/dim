use super::*;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_capabilities::{
    agent_loop::input_queue::{CheckCancelled, SubmitCheckReply, SubmitCheckRequest, SubmitChecks},
    defaults::adapters::EchoModel,
    host::{HostError, HostFuture, ModelConnection, ModelDriver, ModelStream},
};
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::branch_events;
use dim_agent_runtime::{Feature, Names, Timeline};
use dim_agent_types::{ContentBlock, InputMessageData, MessageContent, MessagePart, ModelRequest};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const CONTEXT: &str = "<dim-hooks kind=\"prompt-submit\">check context</dim-hooks>";

#[derive(Clone, Default)]
enum Answer {
    #[default]
    Proceed,
    ProceedWith(Vec<String>),
    ProceedWithWarnings(Vec<String>),
    Block(String),
}

#[derive(Default)]
struct TestCheck {
    answer: Mutex<Answer>,
    requests: Mutex<Vec<SubmitCheckRequest>>,
    entered: Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    together: Mutex<Option<Arc<tokio::sync::Barrier>>>,
}
impl TestCheck {
    fn answer(&self) -> Answer {
        self.answer.lock().unwrap().clone()
    }
    fn set(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }
    fn entries(&self) -> Vec<&'static str> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.entry.name())
            .collect()
    }
}
impl TestCheck {
    async fn check(
        self: Arc<Self>,
        request: SubmitCheckRequest,
        _: CheckCancelled,
    ) -> Result<SubmitCheckReply, HostError> {
        self.requests.lock().unwrap().push(request);
        let gate = self.gate.lock().unwrap().clone();
        let together = self.together.lock().unwrap().clone();
        if let Some(entered) = self.entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        if let Some(together) = together {
            together.wait().await;
        }
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
        Ok(match self.answer() {
            Answer::Proceed => SubmitCheckReply::Proceed {
                blocks: Vec::new(),
                warnings: Vec::new(),
            },
            Answer::ProceedWith(blocks) => SubmitCheckReply::Proceed {
                blocks,
                warnings: Vec::new(),
            },
            Answer::ProceedWithWarnings(warnings) => SubmitCheckReply::Proceed {
                blocks: Vec::new(),
                warnings,
            },
            Answer::Block(message) => SubmitCheckReply::Block { message },
        })
    }
}

struct CheckPart {
    checks: Key<SubmitChecks>,
    check: Arc<TestCheck>,
}
impl DynPlugin for CheckPart {
    fn name(&self) -> &str {
        "SubmitCheckTest"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.checks.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let checks = ctx.require_at(&self.checks)?;
            let check = self.check.clone();
            checks.register(ctx, "test".to_owned(), move |request, cancelled| {
                let check = check.clone();
                Box::pin(async move { check.check(request, cancelled).await })
            })?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Default)]
struct Recording(Mutex<Vec<Arc<ModelRequest>>>);
impl ModelDriver for Recording {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.0.lock().unwrap().push(request.clone());
        dim_agent_capabilities::defaults::adapters::EchoModel.invoke(
            request,
            ModelConnection::Local,
            cancel,
        )
    }
}
impl Recording {
    fn last_user_texts(&self) -> Vec<String> {
        let requests = self.0.lock().unwrap();
        let request = requests.last().expect("a model request");
        let message = EchoModel::last_message(request).expect("an input message");
        match &message.content {
            MessageContent::Text(text) => vec![text.clone()],
            MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect(),
        }
    }
}

#[derive(Default)]
struct OpeningHold {
    armed: AtomicBool,
    entered: Notify,
    release: Notify,
}
struct HoldOpening(Arc<OpeningHold>, Key<Timeline>);
impl HoldOpening {
    fn new(names: &dim_agent_runtime::Names<'_>, hold: Arc<OpeningHold>) -> rutis::Result<Self> {
        Ok(Self(hold, names.key()?))
    }
}
impl DynPlugin for HoldOpening {
    fn name(&self) -> &str {
        "test.hold-opening"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.1.erase()]
    }
    fn apply<'a>(&'a self, _: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            if self.0.armed.load(Ordering::SeqCst) {
                self.0.entered.notify_one();
                self.0.release.notified().await;
            }
            Ok(Effect::Done)
        })
    }
}

async fn launch(
    check: Arc<TestCheck>,
) -> (RunningServer, dim_agent_runtime::Agent, Arc<Recording>) {
    launch_with(check, None).await
}

async fn launch_with(
    check: Arc<TestCheck>,
    hold: Option<Arc<OpeningHold>>,
) -> (RunningServer, dim_agent_runtime::Agent, Arc<Recording>) {
    let model = Arc::new(Recording::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(
        &mut builder,
        dim_agent_capabilities::history::HistoryRenderer::default(),
        model.clone(),
    );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    builder.require_feature(Feature::new("SubmitCheckTest").session(
        "SubmitCheckTest",
        move |names: &Names<'_>| {
            Ok(Box::new(CheckPart {
                checks: names.key()?,
                check: check.clone(),
            }))
        },
    ));
    if let Some(hold) = hold {
        builder.require_feature(
            Feature::new("test.hold-opening").branch("test.hold-opening", move |names| {
                Ok(Box::new(HoldOpening::new(names, hold.clone())?))
            }),
        );
    }
    use std::os::unix::fs::PermissionsExt;
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-server-test-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .expect("a socket directory under /tmp");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tokio::spawn(async move {
        let _socket_dir = socket_dir;
        std::future::pending::<()>().await;
    });
    let agent = server.agent().unwrap();
    (server, agent, model)
}

async fn branch_through(client: &mut Client, session: &str, branch: &str) -> u64 {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId": session, "branchId": branch, "after": 0, "limit": 256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["through"].as_u64().unwrap()
}

async fn inputs(session: &dim_agent_runtime::Session) -> Vec<InputMessageData> {
    branch_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputMessage(data) if data.user.is_some() => Some(data.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_block_fails_the_operator_entries_and_writes_nothing() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::Block("Hook test: no prompts today".into()));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let submission = uuid::Uuid::new_v4().to_string();
    let refused = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "submissionId": submission.clone(),
                "text": "delete everything"}),
        )
        .await;
    assert_eq!(refused["error"]["code"], -32000);
    assert_eq!(refused["error"]["data"]["appError"], "input_blocked");
    assert_eq!(refused["error"]["message"], "Hook test: no prompts today");
    assert!(inputs(&session).await.is_empty(), "a block wrote an input");
    let looked_up = client
        .rpc(
            "session.input_lookup",
            json!({"sessionId": id, "branchId": "main", "submissionId": submission.clone()}),
        )
        .await;
    assert_ok(&looked_up);
    assert_eq!(
        looked_up["result"],
        json!({"status": "unknown"}),
        "a blocked submission stays unknown to session.input_lookup"
    );
    let refused = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "submissionId": submission.clone(),
                "text": "delete everything"}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "input_blocked");
    assert!(inputs(&session).await.is_empty(), "a block wrote an input");

    let branches = session.branches().len();
    let refused = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main",
                "at": session.sequence("main").unwrap(), "prompt": "child work"}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "input_blocked");
    assert_eq!(
        session.branches().len(),
        branches,
        "a block created a branch"
    );

    assert_eq!(check.entries(), ["submit", "submit", "branch"]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_allowed_prompt_carries_the_checks_context_after_the_operator_text() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWith(vec![CONTEXT.into()]));
    let (server, agent, model) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert_ok(&submitted);
    let input = inputs(&session).await.pop().expect("the input was written");
    let user = input.user.expect("the input is operator input");
    assert_eq!(
        user.content,
        vec![
            ContentBlock::Text {
                text: "hello".into()
            },
            ContentBlock::Text {
                text: CONTEXT.into()
            },
        ],
        "the context follows the operator's own content"
    );
    assert!(
        input.blocks.is_empty(),
        "the input carries no raw block, so it stays operator input"
    );

    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);
    assert_eq!(model.last_user_texts(), ["hello", CONTEXT]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_block_that_is_not_a_runtime_marker_is_dropped() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWith(vec![
        "bare text".into(),
        CONTEXT.into(),
    ]));
    let (server, agent, model) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert_ok(&submitted);
    let user = inputs(&session)
        .await
        .pop()
        .expect("the input was written")
        .user
        .expect("the input is operator input");
    assert_eq!(
        user.content,
        vec![
            ContentBlock::Text {
                text: "hello".into()
            },
            ContentBlock::Text {
                text: CONTEXT.into()
            },
        ],
        "the bare block is not appended"
    );

    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);
    assert_eq!(model.last_user_texts(), ["hello", CONTEXT]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proceeding_check_reports_its_warnings_in_the_submit_reply() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWithWarnings(vec![
        "Hook user did not finish: exited with 3".into(),
    ]));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert_ok(&submitted);
    assert_eq!(
        submitted["result"]["warnings"],
        json!([{"check": "test", "message": "Hook user did not finish: exited with 3"}]),
        "the reply names the check that raised the warning"
    );
    let user = inputs(&session)
        .await
        .pop()
        .expect("the input was written")
        .user
        .expect("the input is operator input");
    assert_eq!(
        user.content,
        vec![ContentBlock::Text {
            text: "hello".into()
        }],
        "a warning is not model context"
    );

    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_submit_reply_without_warnings_carries_no_key() {
    let check = Arc::new(TestCheck::default());
    let (server, _agent, _) = launch(check).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert_ok(&submitted);
    assert!(
        submitted["result"].get("warnings").is_none(),
        "an empty warning list is absent from the reply: {submitted}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_block_discards_the_other_checks_warnings() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::Block("Hook test: no prompts today".into()));
    let (server, _agent, _) = launch(check).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let refused = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "input_blocked");
    assert!(
        refused.get("warnings").is_none() && refused["error"].get("warnings").is_none(),
        "a block carries no warnings: {refused}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_create_reply_reports_the_checks_warnings() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWithWarnings(vec![
        "Hook user did not finish: exited with 3".into(),
    ]));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main",
                "at": session.sequence("main").unwrap(), "prompt": "child work"}),
        )
        .await;
    assert_ok(&opened);
    assert_eq!(
        opened["result"]["warnings"],
        json!([{"check": "test", "message": "Hook user did not finish: exited with 3"}]),
        "the branch's reply names the check that raised the warning"
    );
    let child = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = branch_events(&session, &child, ..)
        .await
        .unwrap()
        .into_iter()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => data.user.clone(),
            _ => None,
        })
        .expect("the branch's first input");
    assert_eq!(
        first.content,
        vec![ContentBlock::Text {
            text: "child work".into()
        }],
        "a branch's first input is its prompt alone"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_branch_create_reply_carries_no_warnings() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWithWarnings(vec![
        "Hook user did not finish: exited with 3".into(),
    ]));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 2).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main",
                "at": session.sequence("main").unwrap(), "prompt": "child work"}),
        )
        .await;
    assert_ok(&opened);
    assert!(
        opened["result"].get("warnings").is_none(),
        "a frozen v2 reply carries no warnings: {opened}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proceeding_branch_create_drops_the_checks_context() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWith(vec![CONTEXT.into()]));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main",
                "at": session.sequence("main").unwrap(), "prompt": "child work"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = branch_events(&session, &child, ..)
        .await
        .unwrap()
        .into_iter()
        .find_map(|event| match &event.kind {
            EventKind::InputMessage(data) => data.user.clone(),
            _ => None,
        })
        .expect("the branch's first input");
    assert_eq!(
        first.content,
        vec![ContentBlock::Text {
            text: "child work".into()
        }],
        "a branch's first input is its prompt alone"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_disconnects_during_a_check_still_gets_its_input_written() {
    let check = Arc::new(TestCheck::default());
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (entered, mut entering) = tokio::sync::mpsc::unbounded_channel();
    *check.gate.lock().unwrap() = Some(gate.clone());
    *check.entered.lock().unwrap() = Some(entered);
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    client
        .send(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "still here"}),
        )
        .await;
    entering.recv().await.expect("the check started");
    drop(client);
    gate.add_permits(1);
    for _ in 0..500 {
        if !inputs(&session).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        inputs(&session).await.len(),
        1,
        "a client's disconnect cancels nothing; the input is written"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_duplicate_submission_carries_none_of_its_own_warnings() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWith(vec![CONTEXT.into()]));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();

    let submission = uuid::Uuid::new_v4().to_string();
    let first = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "submissionId": submission,
                "text": "ship it"}),
        )
        .await;
    assert_ok(&first);
    let first_id = first["result"]["event"]["id"].as_str().unwrap().to_owned();

    check.set(Answer::ProceedWithWarnings(vec![
        "Hook user did not finish: exited with 3".into(),
    ]));
    let mut retry = Client::new_version(&server, false, 3).await;
    let repeated = retry
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "submissionId": submission,
                "text": "ship it"}),
        )
        .await;
    assert_ok(&repeated);
    assert_eq!(
        repeated["result"]["event"]["id"], first_id,
        "a duplicate returns the input the branch already holds"
    );
    let written = inputs(&session).await;
    assert_eq!(written.len(), 1, "a duplicate writes no second input");
    let user = written[0]
        .user
        .as_ref()
        .expect("the input is operator input");
    assert_eq!(
        user.content,
        vec![
            ContentBlock::Text {
                text: "ship it".into()
            },
            ContentBlock::Text {
                text: CONTEXT.into()
            },
        ],
        "the receipt keeps the context of the write that committed it"
    );
    assert!(
        repeated["result"].get("warnings").is_none(),
        "a duplicate did not write an input, so it carries no warnings: {repeated}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_duplicates_report_warnings_once_for_the_committed_write() {
    let check = Arc::new(TestCheck::default());
    check.set(Answer::ProceedWithWarnings(vec![
        "Hook user did not finish: exited with 3".into(),
    ]));
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let submission = uuid::Uuid::new_v4().to_string();
    *check.together.lock().unwrap() = Some(Arc::new(tokio::sync::Barrier::new(2)));

    let params = json!({"sessionId": id, "branchId": "main",
        "submissionId": submission, "text": "ship it"});
    let mut other = Client::new_version(&server, false, 3).await;
    let first_id = client.send("session.submit", params.clone()).await;
    let second_id = other.send("session.submit", params.clone()).await;
    let first = client.response(first_id).await;
    let second = other.response(second_id).await;
    for reply in [&first, &second] {
        assert_ok(reply);
    }
    assert_eq!(
        first["result"]["event"]["id"], second["result"]["event"]["id"],
        "both callers answer the one committed input"
    );
    assert_eq!(
        inputs(&session).await.len(),
        1,
        "concurrent duplicates write one input"
    );
    let warned = [&first, &second]
        .iter()
        .filter(|reply| reply["result"].get("warnings").is_some())
        .count();
    assert_eq!(
        warned, 1,
        "exactly the reply whose write committed carries warnings: {first} {second}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocking_prompt_hook_does_not_block_recovery_of_an_accepted_keyed_branch() {
    let check = Arc::new(TestCheck::default());
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let at = branch_through(&mut client, &id, "main").await;
    let parent = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "parent work",
                "creationKey": "77777777-7777-4777-8777-777777777777"
            }),
        )
        .await;
    assert_ok(&parent);
    let parent_id = parent["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&parent_id).await.unwrap();
    let child_at = branch_through(&mut client, &id, &parent_id).await;
    let child_params = json!({
        "sessionId": id,
        "parentBranchId": parent_id,
        "at": child_at,
        "prompt": "child work",
        "creationKey": "88888888-8888-4888-8888-888888888888"
    });
    let child = client
        .rpc("session.branch_create", child_params.clone())
        .await;
    assert_ok(&child);
    let child_id = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child_id).await.unwrap();
    assert_eq!(check.requests.lock().unwrap().len(), 2);
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId": id, "branchId": parent_id}),
            )
            .await,
    );

    check.set(Answer::Block("quota exhausted".into()));
    let recovered = client
        .rpc("session.branch_create", child_params.clone())
        .await;
    assert_ok(&recovered);
    assert_eq!(recovered["result"]["branch"]["branchId"], child_id);
    assert_eq!(
        check.requests.lock().unwrap().len(),
        2,
        "recovering an accepted creation skips prompt hooks"
    );

    let fresh_at = branch_through(&mut client, &id, "main").await;
    let fresh_params = json!({
        "sessionId": id,
        "parentBranchId": "main",
        "at": fresh_at,
        "prompt": "fresh work",
        "creationKey": "99999999-9999-4999-8999-999999999999"
    });
    let blocked = client
        .rpc("session.branch_create", fresh_params.clone())
        .await;
    assert_eq!(
        blocked["error"]["data"]["appError"], "input_blocked",
        "{blocked}"
    );
    assert_eq!(check.requests.lock().unwrap().len(), 3);

    check.set(Answer::Proceed);
    let fresh = client
        .rpc("session.branch_create", fresh_params.clone())
        .await;
    assert_ok(&fresh);
    let fresh_id = fresh["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&fresh_id).await.unwrap();
    assert_eq!(check.requests.lock().unwrap().len(), 4);

    let ended_parent = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": parent_id,
                "at": child_at,
                "prompt": "new under ended",
                "creationKey": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
            }),
        )
        .await;
    assert_eq!(
        ended_parent["error"]["data"]["appError"], "branch_ended",
        "{ended_parent}"
    );
    assert_eq!(check.requests.lock().unwrap().len(), 4);

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_during_opening_skips_prompt_hooks_for_the_committed_key() {
    let check = Arc::new(TestCheck::default());
    let hold = Arc::new(OpeningHold::default());
    let (server, agent, _) = launch_with(check.clone(), Some(hold.clone())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let at = branch_through(&mut client, &id, "main").await;
    let params = json!({
        "sessionId": id,
        "parentBranchId": "main",
        "at": at,
        "prompt": "slow branch",
        "creationKey": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
    });
    hold.armed.store(true, Ordering::SeqCst);
    let first_id = client.send("session.branch_create", params.clone()).await;
    tokio::time::timeout(std::time::Duration::from_secs(10), hold.entered.notified())
        .await
        .expect("the branch opening is held after its creation committed");
    assert_eq!(check.requests.lock().unwrap().len(), 1);

    check.set(Answer::Block("quota exhausted".into()));
    let mut other = Client::new_version(&server, false, 3).await;
    let second_id = other.send("session.branch_create", params.clone()).await;
    hold.release.notify_one();
    let first = client.response(first_id).await;
    let second = other.response(second_id).await;
    assert_ok(&first);
    assert_ok(&second);
    let child = first["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(second["result"]["branch"]["branchId"], child);
    assert_eq!(
        check.requests.lock().unwrap().len(),
        1,
        "the retry of a committed key skips prompt hooks"
    );
    session.idle(&child).await.unwrap();
    drop(other);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_NODE and DIM_TEST_JS_RUNTIME"]
async fn node_submit_check_registers_on_the_native_admission_table() {
    let mut parts = super::session_typescript::fixture();
    parts.rows = vec![json!({
        "id": "submit-check",
        "name": parts.anchor.parent().unwrap().join("fixtures/submit-check.ts"),
        "provides": {},
    })];
    let (server, agent) = super::launch_with(
        Arc::new(MockTools),
        ServerConfig {
            session_typescript: Some(parts),
            ..Default::default()
        },
        |builder| {
            builder.require_part("SubmitCheckFixture");
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let probe = client
        .rpc("session.checkfixture.probe", json!({"sessionId":id}))
        .await;
    assert_ok(&probe);
    assert_eq!(
        probe["result"],
        json!({"user":null,"warnings":[{"check":"fixture","message":"foreign check ran"}]})
    );
    let cancel_probe = client
        .rpc("session.checkfixture.probe_cancel", json!({"sessionId":id}))
        .await;
    assert_ok(&cancel_probe);
    assert_eq!(
        cancel_probe["result"],
        json!({"code":"interrupted","cancelObserved":true})
    );
    let refused = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"refuse this input"}),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "input_blocked",
        "{refused}"
    );
    assert_eq!(refused["error"]["message"], "foreign check refused");
    assert!(inputs(&agent.get_session(id).unwrap()).await.is_empty());
    server.shutdown();
    server.join().await.unwrap();
}

async fn create_session(
    client: &mut Client,
    agent: &dim_agent_runtime::Agent,
) -> (String, dim_agent_runtime::Session) {
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": std::env::temp_dir(), "tools": ["branch"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    (id, session)
}

async fn open_child(client: &mut Client, session: &str, prompt: &str) -> String {
    let at = branch_through(client, session, "main").await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":"main","at":at,"prompt":prompt}),
        )
        .await;
    assert_ok(&created);
    created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn switch_default(client: &mut Client, session: &str, branch: &str) {
    let moved = client
        .rpc(
            "session.branch_set_default",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await;
    assert_ok(&moved);
}

async fn submission_inputs(
    session: &dim_agent_runtime::Session,
    branch: &str,
    submission: &str,
) -> usize {
    branch_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputMessage(data)
                if data.submission_id.as_deref() == Some(submission))
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_default_move_committed_before_admission_refuses_the_input() {
    let check = Arc::new(TestCheck::default());
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut mover = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.submit.requireDefault")),
        "the server advertises the precondition: {}",
        client.features
    );
    let (id, session) = create_session(&mut client, &agent).await;
    let first = open_child(&mut client, &id, "first child").await;
    let second = open_child(&mut client, &id, "second child").await;
    switch_default(&mut mover, &id, &first).await;
    let (entered, mut release) = tokio::sync::mpsc::unbounded_channel();
    *check.entered.lock().unwrap() = Some(entered);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *check.gate.lock().unwrap() = Some(gate.clone());
    let submission = uuid::Uuid::new_v4().to_string();
    let sent = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":first,"submissionId":submission,"text":"late","requireDefault":true}),
        )
        .await;
    settled("the submission is being checked", release.recv())
        .await
        .unwrap();
    switch_default(&mut mover, &id, &second).await;
    gate.add_permits(1);
    let refused = client.response(sent).await;
    assert_eq!(refused["error"]["code"], -32000, "{refused}");
    assert_eq!(
        refused["error"]["data"]["appError"], "branch_not_default",
        "{refused}"
    );
    assert_eq!(submission_inputs(&session, &first, &submission).await, 0);
    assert_eq!(submission_inputs(&session, &second, &submission).await, 0);
    let steer = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":first,"submissionId":uuid::Uuid::new_v4().to_string(),
                "mode":"steer","text":"late steer","requireDefault":true}),
        )
        .await;
    assert_eq!(
        steer["error"]["data"]["appError"], "branch_not_default",
        "{steer}"
    );
    let missing_branch = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"submissionId":uuid::Uuid::new_v4().to_string(),"text":"unscoped","requireDefault":true}),
        )
        .await;
    assert_eq!(missing_branch["error"]["code"], -32602, "{missing_branch}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_submission_accepted_before_the_move_keeps_its_receipt() {
    let check = Arc::new(TestCheck::default());
    let (server, agent, _) = launch(check).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut mover = Client::new_version(&server, false, 3).await;
    let (id, session) = create_session(&mut client, &agent).await;
    let submission = uuid::Uuid::new_v4().to_string();
    let first = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","submissionId":submission,"text":"kept","requireDefault":true}),
        )
        .await;
    assert_ok(&first);
    let event = first["result"]["event"]["id"].as_str().unwrap().to_owned();
    settled("the first turn settles", session.idle("main"))
        .await
        .unwrap();
    let child = open_child(&mut client, &id, "child work").await;
    switch_default(&mut mover, &id, &child).await;
    let retried = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","submissionId":submission,"text":"kept","requireDefault":true}),
        )
        .await;
    assert_ok(&retried);
    assert_eq!(retried["result"]["event"]["id"], event);
    assert_eq!(submission_inputs(&session, "main", &submission).await, 1);
    let side = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","submissionId":uuid::Uuid::new_v4().to_string(),
                "text":"explicit side branch"}),
        )
        .await;
    assert_ok(&side);
    server.shutdown();
    server.join().await.unwrap();
}

fn across_branches(session: &str, branch: &str, text: &str) -> Value {
    json!({
        "sessionId":session,"branchId":branch,"text":text,"mode":"queue",
        "submissionId":uuid::Uuid::new_v4().to_string(),"requireDefault":true,"acrossBranches":true
    })
}

#[test]
fn across_branches_preserves_positional_submit_text() {
    let params: dim_app_server::protocol::Submit = serde_json::from_value(json!([
        {"providerId":"test","claims":{}}, "session", uuid::Uuid::new_v4().to_string(),
        "main", true, "original"
    ]))
    .unwrap();
    assert_eq!(params.text.as_deref(), Some("original"));
    assert!(params.require_default);
    assert!(!params.across_branches);
}

#[tokio::test]
async fn across_branches_retry_releases_publication_wait_on_reload() {
    interrupt_pending_submission(
        "session.submit",
        Interruption::ReloadDuringPublication("submission_unknown"),
    )
    .await;
}

#[tokio::test]
async fn across_branches_retry_releases_search_on_reload() {
    interrupt_pending_submission("session.submit", Interruption::ReloadDuringSearch).await;
}

#[tokio::test]
async fn across_branches_lookup_releases_publication_wait_on_reload() {
    interrupt_pending_submission(
        "session.input_lookup",
        Interruption::ReloadDuringPublication("service_reloading"),
    )
    .await;
}

#[tokio::test]
async fn across_branches_disconnect_releases_publication_wait_before_reload() {
    interrupt_pending_submission("session.submit", Interruption::Disconnect).await;
    interrupt_pending_submission("session.input_lookup", Interruption::Disconnect).await;
}

enum Interruption {
    ReloadDuringSearch,
    ReloadDuringPublication(&'static str),
    Disconnect,
}

async fn interrupt_pending_submission(method: &str, interruption: Interruption) {
    let store = super::deletion::Store::new();
    let probe = Arc::new(dim_app_server::SubmissionProbe::default());
    let mut config = store.config();
    config.submission_probe = Some(probe.clone());
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut writer = Client::new_version(&server, false, 3).await;
    let mut reader = Client::new_version(&server, false, 3).await;
    let (id, session) = create_session(&mut writer, &agent).await;
    session.idle("main").await.unwrap();
    let publication = session.publication("main").unwrap();
    let before = publication.sequence();
    let lock = store.connection();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let request = across_branches(&id, "main", "once");
    let key = request["submissionId"].as_str().unwrap();
    let first = writer.send("session.submit", request.clone()).await;
    let deadline = Duration::from_secs(2);
    tokio::time::timeout(deadline, async {
        while !publication.has_pending() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let uses = server.uses(&id);
    let lookup = |key: &str| json!({"sessionId":id,"submissionId":key,"acrossBranches":true});
    let params = if method == "session.submit" {
        request.clone()
    } else {
        lookup(key)
    };
    probe.hold_search.store(true, Ordering::SeqCst);
    let waiting = reader.send(method, params).await;
    settled("the reader is searching", probe.searching.notified()).await;
    if !matches!(interruption, Interruption::ReloadDuringSearch) {
        probe.resume.notify_one();
        settled(
            "the reader found the unpublished submission",
            probe.matched.notified(),
        )
        .await;
    }
    let miss = reader
        .rpc(
            "session.input_lookup",
            lookup(&uuid::Uuid::new_v4().to_string()),
        )
        .await;
    assert_eq!(miss["result"]["status"], "unknown", "{miss}");
    assert_eq!(server.uses(&id), uses + 1);
    let expected_error = match interruption {
        Interruption::ReloadDuringSearch => Some("operation_interrupted"),
        Interruption::ReloadDuringPublication(error) => Some(error),
        Interruption::Disconnect => None,
    };
    if let Some(error) = expected_error {
        tokio::time::timeout(deadline, server.restart("Rpc"))
            .await
            .unwrap()
            .unwrap();
        let reply = reader.response(waiting).await;
        assert_eq!(reply["error"]["data"]["appError"], error, "{reply}");
    } else {
        drop(reader);
        tokio::time::timeout(deadline, async {
            while server.uses(&id) != uses {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("disconnect must release the pending request before reload");
        tokio::time::timeout(deadline, server.restart("Rpc"))
            .await
            .unwrap()
            .unwrap();
    }
    let interrupted = writer.response(first).await;
    assert_eq!(
        interrupted["error"]["data"]["appError"],
        "submission_unknown"
    );
    lock.execute_batch("COMMIT").unwrap();
    let mut published = publication.watch();
    tokio::time::timeout(
        deadline,
        published.wait_for(|&(sequence, _)| sequence > before),
    )
    .await
    .unwrap()
    .unwrap();
    let receipt = writer.rpc("session.input_lookup", lookup(key)).await;
    assert_eq!(receipt["result"]["status"], "accepted", "{receipt}");
    assert_eq!(submission_inputs(&session, "main", key).await, 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn across_branches_skips_unchanged_lines_under_the_default_lock() {
    let store = Arc::new(super::collaboration::CountingTimelineStore::default());
    let (server, agent) =
        super::launch_with(Arc::new(MockTools), ServerConfig::default(), |builder| {
            builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(store.clone()));
        })
        .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let (id, session) = create_session(&mut client, &agent).await;
    let child = open_child(&mut client, &id, "child").await;
    session.idle(&child).await.unwrap();
    session.idle("main").await.unwrap();
    let reply = client
        .rpc("session.submit", across_branches(&id, "main", "once"))
        .await;
    assert_ok(&reply);
    assert_eq!(reply["result"]["inserted"], true);
    {
        let reads = store.submission_reads.lock().unwrap();
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert_eq!(reads[0].segments.len(), 2);
        assert!(reads[0].segments.iter().any(|line| line.branch_id == child));
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn across_branches_rechecks_a_branch_created_during_admission() {
    let check = Arc::new(TestCheck::default());
    let (server, agent, _) = launch(check.clone()).await;
    let mut first = Client::new_version(&server, false, 3).await;
    let mut second = Client::new_version(&server, false, 3).await;
    let (id, session) = create_session(&mut first, &agent).await;
    let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
    *check.entered.lock().unwrap() = Some(entered);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *check.gate.lock().unwrap() = Some(gate.clone());
    let mut request = across_branches(&id, "main", "once");
    let sent = first.send("session.submit", request.clone()).await;
    settled("the first submission entered admission", started.recv())
        .await
        .unwrap();
    *check.gate.lock().unwrap() = None;
    let child = open_child(&mut second, &id, "new branch").await;
    switch_default(&mut second, &id, &child).await;
    request["branchId"] = json!(child);
    let winner = second.rpc("session.submit", request.clone()).await;
    assert_ok(&winner);
    assert_eq!(winner["result"]["inserted"], true);
    switch_default(&mut second, &id, "main").await;
    gate.add_permits(1);
    let other = first.response(sent).await;
    assert_ok(&other);
    assert_eq!(other["result"]["event"], winner["result"]["event"]);
    assert_eq!(other["result"]["branchId"], child);
    assert_eq!(other["result"]["inserted"], false);
    let key = request["submissionId"].as_str().unwrap();
    assert_eq!(submission_inputs(&session, "main", key).await, 0);
    assert_eq!(submission_inputs(&session, &child, key).await, 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn across_branches_rechecks_after_a_concurrent_submit_and_default_moves() {
    let check = Arc::new(TestCheck::default());
    let (server, agent, _) = launch(check.clone()).await;
    let mut first = Client::new_version(&server, false, 3).await;
    let mut second = Client::new_version(&server, false, 3).await;
    assert!(
        first
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.input.acrossBranches"))
    );
    let (id, session) = create_session(&mut first, &agent).await;
    let child = open_child(&mut first, &id, "child").await;
    for (move_before_write, move_back) in [(false, false), (true, false), (true, true)] {
        if session.default_branch().unwrap() != "main" {
            switch_default(&mut second, &id, "main").await;
        }
        let (entered, mut started) = tokio::sync::mpsc::unbounded_channel();
        *check.entered.lock().unwrap() = Some(entered);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *check.gate.lock().unwrap() = Some(gate.clone());
        let mut request = across_branches(&id, "main", "once");
        let sent = first.send("session.submit", request.clone()).await;
        settled("the first connection finishes its initial lookup", async {
            tokio::select! {
                entered = started.recv() => entered.unwrap(),
                reply = first.response(sent) => panic!("submit skipped the gate: {reply}"),
            }
        })
        .await;
        *check.gate.lock().unwrap() = None;
        if move_before_write {
            switch_default(&mut second, &id, &child).await;
            request["branchId"] = json!(child);
        }
        let winner = second.rpc("session.submit", request.clone()).await;
        assert_ok(&winner);
        assert_eq!(winner["result"]["inserted"], true);
        assert_eq!(winner["result"]["branchId"], request["branchId"]);
        if !move_before_write {
            switch_default(&mut second, &id, &child).await;
        } else if move_back {
            switch_default(&mut second, &id, "main").await;
        }
        gate.add_permits(1);
        let other = first.response(sent).await;
        assert_ok(&other);
        assert_eq!(other["result"]["event"], winner["result"]["event"]);
        assert_eq!(other["result"]["branchId"], request["branchId"]);
        assert_eq!(other["result"]["inserted"], false);
        let key = request["submissionId"].as_str().unwrap();
        assert_eq!(
            submission_inputs(&session, "main", key).await
                + submission_inputs(&session, &child, key).await,
            1
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn across_branches_recovers_before_hooks_and_content_limits() {
    let check = Arc::new(TestCheck::default());
    let (server, agent, _) = launch(check.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let (id, session) = create_session(&mut client, &agent).await;
    let mut request = across_branches(&id, "main", "first");
    let original = client.rpc("session.submit", request.clone()).await;
    assert_ok(&original);
    session.idle("main").await.unwrap();
    let child = open_child(&mut client, &id, "child").await;
    switch_default(&mut client, &id, &child).await;
    request["branchId"] = json!(child);
    check.set(Answer::Block("refused".into()));
    let count = check.entries().len();
    let retry = client.rpc("session.submit", request.clone()).await;
    assert_ok(&retry);
    assert_eq!(retry["result"]["event"], original["result"]["event"]);
    assert_eq!(check.entries().len(), count);
    let blocked = client
        .rpc("session.submit", across_branches(&id, &child, "new"))
        .await;
    assert_eq!(
        blocked["error"]["data"]["appError"], "input_blocked",
        "{blocked}"
    );

    check.set(Answer::Proceed);
    request.as_object_mut().unwrap().remove("text");
    let image = json!({"type":"image","source":{"type":"base64","mediaType":"image/png","data":"aGVsbG8="}});
    request["user"] = json!({"content":vec![image; 21]});
    let retry = client.rpc("session.submit", request.clone()).await;
    assert_ok(&retry);
    assert_eq!(retry["result"]["event"], original["result"]["event"]);
    request["submissionId"] = json!(uuid::Uuid::new_v4().to_string());
    let refused = client.rpc("session.submit", request).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert_eq!(
        refused["error"]["message"],
        "At most 20 images may be submitted"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn across_branches_is_explicit_and_branch_local_results_are_unchanged() {
    let (server, agent, _) = launch(Arc::new(TestCheck::default())).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let (id, session) = create_session(&mut client, &agent).await;
    let mut request = across_branches(&id, "main", "original");
    let key = request["submissionId"].clone();
    for fields in [
        &["requireDefault", "submissionId"][..],
        &["submissionId"],
        &["requireDefault"],
        &["branchId"],
    ] {
        let mut invalid = request.clone();
        for field in fields {
            invalid.as_object_mut().unwrap().remove(*field);
        }
        let reply = client.rpc("session.submit", invalid).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    let query = json!({"sessionId":id,"submissionId":key,"acrossBranches":true});
    assert_eq!(
        client.rpc("session.input_lookup", query.clone()).await["result"],
        json!({"status":"unknown"})
    );
    request.as_object_mut().unwrap().remove("acrossBranches");
    let original = client.rpc("session.submit", request.clone()).await;
    assert_ok(&original);
    let event = &original["result"]["event"];
    assert_eq!(original["result"], json!({"event":event}));
    assert_eq!(
        client.rpc("session.submit", request.clone()).await["result"],
        original["result"]
    );
    let lookup = |branch: &str| json!({"sessionId":id,"branchId":branch,"submissionId":key});
    assert_eq!(
        client.rpc("session.input_lookup", lookup("main")).await["result"],
        json!({"status":"accepted","event":event})
    );
    let positional = client
        .rpc("session.input_lookup", json!([id, "main", key]))
        .await;
    assert_eq!(
        positional["result"],
        json!({"status":"accepted","event":event}),
        "{positional}"
    );
    let mut disabled = lookup("main");
    disabled["acrossBranches"] = json!(false);
    assert_eq!(
        client.rpc("session.input_lookup", disabled).await["result"],
        json!({"status":"accepted","event":event})
    );
    let disabled = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"local","acrossBranches":false}),
        )
        .await;
    assert_ok(&disabled);
    assert_eq!(
        disabled["result"],
        json!({"event":disabled["result"]["event"]})
    );
    session.idle("main").await.unwrap();
    let child = open_child(&mut client, &id, "other").await;
    assert_eq!(
        client.rpc("session.input_lookup", lookup(&child)).await["result"],
        json!({"status":"unknown"})
    );
    let stale = client
        .rpc("session.submit", across_branches(&id, &child, "stale"))
        .await;
    assert_eq!(
        stale["error"]["data"]["appError"], "branch_not_default",
        "{stale}"
    );
    switch_default(&mut client, &id, &child).await;
    request["branchId"] = json!(child);
    let duplicate = client.rpc("session.submit", request.clone()).await;
    assert_ok(&duplicate);
    assert_ne!(duplicate["result"]["event"]["id"], event["id"]);
    request["acrossBranches"] = json!(true);
    for (method, params) in [("session.submit", request), ("session.input_lookup", query)] {
        let reply = client.rpc(method, params).await;
        assert_eq!(
            reply["error"]["data"]["appError"], "submission_ambiguous",
            "{reply}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn check_receipt(client: &mut Client, request: &Value, event: &Value, state: &str) {
    let expected = json!({
        "event":event,"branchId":request["branchId"],"inserted":false,"state":state
    });
    check_answers(client, request, expected).await;
}

async fn check_answers(client: &mut Client, request: &Value, mut expected: Value) {
    let retried = client.rpc("session.submit", request.clone()).await;
    assert_eq!(retried["result"], expected, "{retried}");
    expected["status"] = json!("accepted");
    let answer = client
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId":request["sessionId"], "submissionId":request["submissionId"],
                "acrossBranches":true
            }),
        )
        .await;
    assert_eq!(answer["result"], expected, "{answer}");
}

async fn edited_input(client: &mut Client, request: &Value, edits: &[&str]) -> Value {
    let inserted = client.rpc("session.submit", request.clone()).await;
    assert_ok(&inserted);
    let mut expected = json!({
        "event":inserted["result"]["event"],"branchId":request["branchId"],
        "inserted":false,"state":"queued"
    });
    let mut current = expected["event"]["id"].clone();
    for text in edits {
        let update = client.rpc("session.input.update", json!({
            "sessionId":request["sessionId"],"branchId":request["branchId"],"inputId":current,
            "user":{"content":[{"type":"text","text":text}]}
        })).await;
        assert_eq!(update["result"]["status"], "updated", "{update}");
        current = update["result"]["inputId"].clone();
        expected["replacedBy"] = current.clone();
        check_answers(client, request, expected.clone()).await;
    }
    let mut local = request.clone();
    local.as_object_mut().unwrap().remove("acrossBranches");
    assert_eq!(
        client.rpc("session.submit", local).await["result"],
        json!({"event":expected["event"]})
    );
    let lookup = client
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId":request["sessionId"],"branchId":request["branchId"],
                "submissionId":request["submissionId"]
            }),
        )
        .await;
    assert_eq!(
        lookup["result"],
        json!({"status":"accepted","event":expected["event"]})
    );
    expected
}

async fn across_branch_states(config: ServerConfig) {
    let persistent = config.database_path.is_some();
    let tools = super::collaboration::GateTools::new(Arc::new(tokio::sync::Semaphore::new(0)));
    let (server, agent) = launch_with_agent(Arc::new(tools.clone()), config.clone()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":std::env::temp_dir(),"tools":["branch","hold"],
                "permissionPolicy":{"preset":"full-access"}
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let child = open_child(&mut client, id, "child").await;
    session.idle(&child).await.unwrap();
    switch_default(&mut client, id, &child).await;
    assert_ok(
        &client
            .rpc(
                "session.submit",
                across_branches(id, &child, "tool:hold {}"),
            )
            .await,
    );
    settled("the first tool holds queued edits", tools.started()).await;
    let cancelled = across_branches(id, &child, "cancel after edit");
    let mut deleted = edited_input(&mut client, &cancelled, &["changed"]).await;
    let removed = client
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":id,"branchId":child,"inputId":deleted["replacedBy"]
            }),
        )
        .await;
    assert_eq!(removed["result"]["status"], "deleted", "{removed}");
    deleted["state"] = json!("deleted");
    check_answers(&mut client, &cancelled, deleted.clone()).await;
    let promoted = across_branches(id, &child, "steer after edits");
    let mut steered = edited_input(&mut client, &promoted, &["first edit", "second edit"]).await;
    let steer = client
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":id,"branchId":child,"inputId":steered["replacedBy"],
                "steer":{"content":[{"type":"text","text":"send now"}]}
            }),
        )
        .await;
    assert_eq!(steer["result"]["status"], "deleted", "{steer}");
    tools.add_permits(1);
    session.idle(&child).await.unwrap();
    steered["replacedBy"] = steer["result"]["steer"]["inputId"].clone();
    steered["state"] = json!("released");
    check_answers(&mut client, &promoted, steered.clone()).await;
    let mut messages = Vec::new();
    for text in [
        "tool:hold {}",
        "withdraw",
        "released at close",
        "held until end",
    ] {
        let request = across_branches(id, &child, text);
        let inserted = client.rpc("session.submit", request.clone()).await;
        assert_ok(&inserted);
        let event = inserted["result"]["event"].clone();
        assert_eq!(
            inserted["result"],
            json!({"branchId":child,"inserted":true,"event":event})
        );
        if messages.is_empty() {
            settled("the child is running a held tool", tools.started()).await;
            check_receipt(&mut client, &request, &event, "released").await;
        } else {
            check_receipt(&mut client, &request, &event, "queued").await;
        }
        messages.push((request, event));
    }
    let withdrawn = client
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":id,"branchId":child,"inputId":messages[1].1["id"]
            }),
        )
        .await;
    assert_eq!(withdrawn["result"]["status"], "deleted", "{withdrawn}");
    check_receipt(&mut client, &messages[1].0, &messages[1].1, "deleted").await;
    let closing = across_branches(id, &child, "edit before close");
    let mut discarded = edited_input(&mut client, &closing, &["still held"]).await;
    discarded["state"] = json!("deleted");
    let edits = [
        (cancelled, deleted),
        (promoted, steered),
        (closing, discarded),
    ];
    for (request, _) in &edits {
        let key = request["submissionId"].as_str().unwrap();
        assert_eq!(submission_inputs(&session, &child, key).await, 1);
    }
    switch_default(&mut client, id, "main").await;
    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    settled("the child has ended", async {
        while !session.directory().iter().any(|line| {
            line.info.id == child && line.state == dim_agent_runtime::BranchDirectoryState::Ended
        }) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let (released, original) = messages.remove(2);
    let input_id = original["id"].as_str().unwrap();
    let key = released["submissionId"].as_str().unwrap();
    let events = {
        use dim_agent_capabilities::timeline_tree::{TreeTestExt, session_tree};
        let head = session.sequence(&child).unwrap();
        session_tree(&session)
            .unwrap()
            .line_page(child.clone(), 0, head as usize, head)
            .await
            .unwrap()
    };
    let dispositions: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputApplied(data) if data.input_id == input_id => Some("applied"),
            EventKind::InputConsumed(data) if data.input_id == input_id => Some("consumed"),
            EventKind::InputDeleted(data) if data.input_id == input_id => Some("deleted"),
            _ => None,
        })
        .collect();
    assert_eq!(dispositions, ["applied", "deleted"]);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.kind,
                EventKind::InputMessage(data) if data.submission_id.as_deref() == Some(key)
            ))
            .count(),
        1
    );
    check_receipt(&mut client, &released, &original, "released").await;
    let mut retry = released.clone();
    retry["branchId"] = json!("main");
    let recovered = client.rpc("session.submit", retry.clone()).await;
    assert_eq!(recovered["result"]["event"], original, "{recovered}");
    assert_eq!(submission_inputs(&session, "main", key).await, 0);
    let legacy = client
        .rpc(
            "session.input_lookup",
            json!({
                "sessionId":id,"branchId":child,"submissionId":messages[0].0["submissionId"]
            }),
        )
        .await;
    assert_eq!(
        legacy["error"]["data"]["appError"], "branch_ended",
        "{legacy}"
    );
    for ((request, event), state) in messages.iter().zip(["released", "deleted", "deleted"]) {
        check_receipt(&mut client, request, event, state).await;
    }
    for (request, expected) in &edits {
        check_answers(&mut client, request, expected.clone()).await;
    }
    drop(client);
    drop(session);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    if persistent {
        let (server, agent) = launch_with_agent(Arc::new(tools), config).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let recovered = client.rpc("session.submit", retry).await;
        assert_eq!(recovered["result"]["event"], original, "{recovered}");
        check_receipt(&mut client, &released, &original, "released").await;
        assert_eq!(
            submission_inputs(&agent.get_session(id).unwrap(), "main", key).await,
            0
        );
        for ((request, event), state) in messages.iter().zip(["released", "deleted", "deleted"]) {
            let mut retry = request.clone();
            retry["branchId"] = json!("main");
            let result = client.rpc("session.submit", retry).await;
            assert_eq!(result["result"]["event"], *event, "{result}");
            check_receipt(&mut client, request, event, state).await;
        }
        for (mut request, expected) in edits {
            request["branchId"] = json!("main");
            check_answers(&mut client, &request, expected).await;
            let key = request["submissionId"].as_str().unwrap();
            assert_eq!(
                submission_inputs(&agent.get_session(id).unwrap(), "main", key).await,
                0
            );
        }
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn across_branches_reports_states_on_live_and_ended_lines() {
    across_branch_states(ServerConfig::default()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_across_branches_recovers_ended_inputs_after_restart() {
    let store = super::deletion::Store::new();
    across_branch_states(store.config()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_across_branches_recovers_ended_inputs_after_restart() {
    let store = super::deletion::Store::new();
    across_branch_states(ServerConfig {
        session_postgres_url_file: Some(
            std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
                .unwrap()
                .into(),
        ),
        ..store.config()
    })
    .await;
}
