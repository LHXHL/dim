//! An operator's `/skill:<name>` token loads that Skill with the same input,
//! before the model is asked; `$skill: <name>` still loads for input written
//! before the token (`docs/design/plugins/Skills.md` §9).
use super::*;
use dim_agent_capabilities::adapters::EchoModel;
use dim_agent_capabilities::{
    history::HistoryRenderer,
    host::{HostFuture, ModelConnection, ModelDriver, ModelStream},
    skill_settings::{SkillSettings, SkillSettingsHost},
    skills::{self, MemorySkillSettings, SkillsCatalog, SkillsCatalogBinding},
};
use dim_agent_runtime::PartRegistry;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::branch_events;
use dim_agent_types::{
    ContentBlock, InputMessageData, InputMode, MessageContent, MessagePart, ModelRequest,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, DynPlugin, Effect, Key, TypeKey};
use std::sync::Mutex;

/// Mounts the Skills catalog in the test host, which has no home plugins,
/// and keeps it so a test can change enablement.
struct CatalogHost {
    platform: Arc<dim_agent_capabilities::host_platform::HostPlatform>,
    settings: Arc<dyn SkillSettings>,
    parts: Key<PartRegistry>,
    catalog: Arc<Mutex<Option<Arc<SkillsCatalog>>>>,
}
impl DynPlugin for CatalogHost {
    fn name(&self) -> &str {
        "SkillReferencesCatalog"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.parts.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let parts = ctx.require_at(&self.parts)?;
            ctx.provide_as::<dim_agent_capabilities::host_platform::HostPlatform>(
                self.platform.clone(),
            )?;
            let catalog = skills::SkillsCatalogPlugin::mount(
                ctx,
                (
                    self.platform.clone(),
                    Arc::new(SkillSettingsHost(self.settings.clone())),
                ),
            )
            .await?;
            ctx.provide_at(dim_agent_capabilities::skills::owner_key(), catalog.clone())?;
            let binding = Arc::new(SkillsCatalogBinding::new(catalog.clone()));
            ctx.provide_as::<SkillsCatalogBinding>(binding.clone())?;
            ctx.provide_at::<dyn rutis_bridge::session::HostDispatch>(
                rutis_bridge::session::host_key("skillsCatalog"),
                binding,
            )?;
            skills::register_parts(ctx, &parts)?;
            *self.catalog.lock().unwrap() = Some(catalog);
            Ok(Effect::Done)
        })
    }
}

/// Answers like the mock model and keeps each request for inspection.
#[derive(Default)]
struct Recording(
    Mutex<Vec<Arc<ModelRequest>>>,
    Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
);
impl ModelDriver for Recording {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.0.lock().unwrap().push(request.clone());
        let hold = self.1.lock().unwrap().take();
        Box::pin(async move {
            if let Some(hold) = hold {
                tokio::select! {
                    _ = hold => {}
                    _ = cancel.cancelled() => {}
                }
            }
            EchoModel
                .invoke(request, ModelConnection::Local, cancel)
                .await
        })
    }
}
impl Recording {
    /// The texts of the last user message of the last request, skipping
    /// runtime state and rules appended after it.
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
    fn requests(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// A home the product server can own: a canonical native home and its rust
/// root, so a Skill's file path is the one the test wrote.
fn home(name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::PathBuf::from("/tmp")
        .join(format!("dim-skill-refs-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(home.join("rust")).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    home.canonicalize().unwrap()
}

/// Writes the project Skill `name` and returns the project directory.
fn project_skill(
    home: &std::path::Path,
    name: &str,
    description: &str,
    body: &str,
) -> std::path::PathBuf {
    let project = home.join("project");
    let dir = project.join(".agents/skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}\n"),
    )
    .unwrap();
    project.canonicalize().unwrap()
}

fn build(
    home: &std::path::Path,
    model: Arc<Recording>,
    catalog: Arc<Mutex<Option<Arc<SkillsCatalog>>>>,
) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
    );
    builder.session_data_value(Arc::new(dim_agent_capabilities::permission::CommandRules(
        Arc::new(dim_agent_capabilities::permission::NoCommandRules),
    )));
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    dim_agent_capabilities::prompt_sources::install(&mut builder);
    skills::install(&mut builder);
    let platform = Arc::new(
        dim_agent_capabilities::host_platform::testing::platform_with(
            dim_agent_capabilities::host_platform::HostFacts::from_process(
                dim_agent_capabilities::host_platform::ShellStatus::Unavailable {
                    code: "SKILL_REFERENCES",
                    reason: "The flow runs no command".into(),
                },
            )
            .unwrap()
            .with_home(home.to_owned()),
        ),
    );
    let settings: Arc<dyn SkillSettings> = Arc::new(MemorySkillSettings::default());
    builder.plugin({
        let catalog = catalog.clone();
        move |names| {
            Ok(Box::new(CatalogHost {
                platform: platform.clone(),
                settings: settings.clone(),
                parts: names.key::<PartRegistry>()?,
                catalog: catalog.clone(),
            }))
        }
    });
    builder
}

async fn serve_with(builder: AgentBuilder, database: Option<std::path::PathBuf>) -> RunningServer {
    serve(
        builder,
        ServerConfig {
            unix_path: Some(std::path::PathBuf::from("/tmp").join(format!(
                "dim-skill-refs-{}/server.sock",
                uuid::Uuid::new_v4()
            ))),
            database_path: database,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn launch(
    home: &std::path::Path,
    model: Arc<Recording>,
) -> (RunningServer, Arc<Mutex<Option<Arc<SkillsCatalog>>>>) {
    let catalog: Arc<Mutex<Option<Arc<SkillsCatalog>>>> = Default::default();
    let server = serve_with(build(home, model, catalog.clone()), None).await;
    (server, catalog)
}

/// A server that keeps its Sessions in `database`, for a restart.
async fn launch_in_database(
    home: &std::path::Path,
    model: Arc<Recording>,
    database: &std::path::Path,
) -> (RunningServer, Arc<Mutex<Option<Arc<SkillsCatalog>>>>) {
    let catalog: Arc<Mutex<Option<Arc<SkillsCatalog>>>> = Default::default();
    let server = serve_with(
        build(home, model, catalog.clone()),
        Some(database.to_owned()),
    )
    .await;
    (server, catalog)
}

/// Creates a Session in `cwd`, returning the client, its id and the runtime
/// Session.
async fn session(
    server: &RunningServer,
    cwd: &std::path::Path,
    tools: Value,
) -> (Client, String, dim_agent_runtime::Session) {
    let mut client = Client::new_version(server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": cwd.to_string_lossy(), "tools": tools}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server
        .agent()
        .unwrap()
        .get_session(&id)
        .expect("the created Session");
    (client, id, session)
}

/// The operator inputs of `main`, oldest first.
async fn operator_inputs(session: &dim_agent_runtime::Session) -> Vec<InputMessageData> {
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

fn texts(input: &InputMessageData) -> Vec<String> {
    input
        .user
        .as_ref()
        .expect("operator input")
        .content
        .iter()
        .map(|block| block.text().unwrap_or("<image>").to_owned())
        .collect()
}

/// The text of a Skill block the test wrote.
fn block(name: &str, description: &str, body: &str, file: &std::path::Path) -> String {
    format!(
        "<dim-skill name=\"{name}\">\nSkill: {name}\nDescription: {description}\nFile: {}\n\nInstructions:\n{body}\n</dim-skill>",
        file.display()
    )
}

fn listed_skills(session: &dim_agent_runtime::Session) -> Vec<skills::SkillSummary> {
    session
        .service::<skills::SkillsBranch>("main")
        .unwrap()
        .list()
        .unwrap()
}

/// The names of the Skills the input's blocks loaded, in order: the operator's
/// text comes first and every block after it names its Skill.
fn loaded(input: &InputMessageData) -> Vec<String> {
    texts(input)
        .into_iter()
        .skip(1)
        .filter_map(|text| {
            let rest = text.strip_prefix("<dim-skill name=\"")?;
            Some(rest.split('"').next()?.to_owned())
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sent_citation_replays_after_restart_without_entering_model_context() {
    let home = home("citation");
    let database = home.join("native.sqlite");
    let model = Arc::new(Recording::default());
    let (server, _) = launch_in_database(&home, model.clone(), &database).await;
    let (mut writer, id, session) = session(&server, &home, json!([])).await;
    assert!(
        writer
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.submit.citations"))
    );
    submitted(&mut writer, &id, &session, "The source message").await;
    session.idle("main").await.unwrap();
    let source_id = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .into_iter()
        .find(|event| matches!(event.kind, EventKind::InputMessage(ref input) if input.user.is_some()))
        .unwrap()
        .id
        .clone();

    let text = "🧪\n\n> 🔧\n\nComment: 保留";
    let user = json!({"content":[{"type":"text","text":text}],
        "citations":[{"sourceId":source_id,"sourceOffset":19,"block":0,"start":4,"quoteEnd":8,"end":text.encode_utf16().count()}]});
    let mut invalid = user.clone();
    invalid["citations"][0]["quoteEnd"] = json!(7);
    let rejected = writer
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","user":invalid}),
        )
        .await;
    assert_eq!(
        rejected["error"]["data"]["appError"], "session_invalid_input",
        "{rejected}"
    );
    let accepted = writer
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","user":user}),
        )
        .await;
    assert_ok(&accepted);
    session.idle("main").await.unwrap();
    assert_eq!(model.last_user_texts(), vec![text]);
    let request = serde_json::to_string(model.0.lock().unwrap().last().unwrap().as_ref()).unwrap();
    assert!(!request.contains(&source_id));
    assert!(!request.contains("sourceOffset"));
    drop(writer);
    server.shutdown();
    server.join().await.unwrap();

    let (server, _) = launch_in_database(&home, model, &database).await;
    let mut reader = Client::new_version(&server, false, 4).await;
    assert_ok(
        &reader
            .rpc("session.attach", json!({"sessionId":id,"display":true}))
            .await,
    );
    let history = reader
        .rpc(
            "session.history.display",
            json!({"sessionId":id,"branchId":"main","tail":true,"transcript":true}),
        )
        .await;
    assert_ok(&history);
    let items = history["result"]["items"].as_array().unwrap();
    assert!(items.iter().any(|event| event["id"] == source_id));
    assert!(
        items.iter().any(|event| event["data"]["user"] == user),
        "{history}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

/// Submits `text` and returns the input the server wrote for it.
async fn submitted(
    client: &mut Client,
    id: &str,
    session: &dim_agent_runtime::Session,
    text: &str,
) -> InputMessageData {
    let reply = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": text}),
        )
        .await;
    assert_ok(&reply);
    operator_inputs(session).await.pop().expect("the input")
}

async fn wait_skill_disabled(session: &dim_agent_runtime::Session, name: &str) {
    for _ in 0..500 {
        if listed_skills(session)
            .iter()
            .all(|skill| skill.name != name)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the disabled Skill remained in the public Session list");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reference_loads_the_skill_with_the_submitted_input() {
    let home = home("submit");
    let project = project_skill(
        &home,
        "checkin",
        "Answers check-in questions",
        "End every reply with the line SKILL-OK-7Q.",
    );
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model.clone()).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "$skill: checkin what is new?"}),
        )
        .await;
    assert_ok(&submitted);

    let input = operator_inputs(&session).await.pop().expect("the input");
    let sent = texts(&input);
    assert_eq!(
        sent[0], "$skill: checkin what is new?",
        "the operator's own text stays first"
    );
    assert_eq!(sent.len(), 2, "one Skill block follows it: {sent:?}");
    assert_eq!(
        sent[1],
        block(
            "checkin",
            "Answers check-in questions",
            "End every reply with the line SKILL-OK-7Q.",
            &project.join(".agents/skills/checkin/SKILL.md"),
        ),
        "the block carries the skill tool's own text"
    );
    assert!(
        input.blocks.is_empty(),
        "the input carries no raw block, so it stays operator input"
    );

    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);
    assert_eq!(model.requests(), 1, "one model request for the input");
    assert_eq!(
        model.last_user_texts(),
        sent,
        "the first request carries the operator's text and the block"
    );
    let results = branch_events(&session, "main", ..)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| matches!(event.kind, EventKind::ToolResult(_)))
        .count();
    assert_eq!(results, 0, "no skill tool call happened before the request");
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steer_reference_gets_the_block() {
    let home = home("steer");
    let project = project_skill(&home, "checkin", "Answers check-in questions", "STEER-BODY");
    let model = Arc::new(Recording::default());
    let (release, hold) = tokio::sync::oneshot::channel();
    *model.1.lock().unwrap() = Some(hold);
    let (server, _) = launch(&home, model.clone()).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "hello"}),
        )
        .await;
    assert_ok(&submitted);
    let queued = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "queued"}),
        )
        .await;
    assert_ok(&queued);

    let withdrawn = client
        .rpc(
            "session.input.withdraw",
            json!({"sessionId": id, "branchId": "main", "inputId": queued["result"]["event"]["id"],
                "steer": {"content": [{"type": "text", "text": "$skill: checkin more"}]}}),
        )
        .await;
    assert_ok(&withdrawn);
    assert_eq!(withdrawn["result"]["status"], "deleted", "{withdrawn}");
    let _ = release.send(());
    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);

    let inputs = operator_inputs(&session).await;
    let steer = inputs.last().expect("the steer input");
    assert_eq!(steer.mode, Some(InputMode::Steer));
    let sent = texts(steer);
    assert_eq!(sent[0], "$skill: checkin more");
    assert_eq!(sent.len(), 2, "the steer carries the block: {sent:?}");
    assert!(sent[1].starts_with("<dim-skill name=\"checkin\">"));
    assert!(sent[1].contains("STEER-BODY"));
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_prompt_gets_no_block() {
    let home = home("branch");
    let project = project_skill(
        &home,
        "checkin",
        "Answers check-in questions",
        "BRANCH-BODY",
    );
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model.clone()).await;
    let (mut client, id, session) = session(&server, &project, json!(["branch"])).await;

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "$skill: checkin on main"}),
        )
        .await;
    assert_ok(&submitted);
    // The branch position is read from the settled branch, so the turn's
    // model output cannot still be streaming over it.
    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);
    let main_input = operator_inputs(&session).await.pop().expect("the input");
    assert_eq!(
        texts(&main_input).len(),
        2,
        "a submit still carries the block"
    );

    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main",
                "at": session.sequence("main").unwrap(), "prompt": "$skill: checkin child"}),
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
            text: "$skill: checkin child".into()
        }],
        "a branch's first input is its prompt alone"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disabled_or_unknown_name_adds_nothing() {
    let home = home("absent");
    let project = project_skill(&home, "checkin", "Answers check-in questions", "BODY");
    let alpha = project.join(".agents/skills/alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::write(
        alpha.join("SKILL.md"),
        "---\nname: alpha\ndescription: Alpha\n---\n\nALPHA-BODY\n",
    )
    .unwrap();
    let model = Arc::new(Recording::default());
    let (server, catalog) = launch(&home, model.clone()).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    let catalog = catalog.lock().unwrap().clone().expect("the catalog");
    let view = catalog.query(Some(&project)).await.unwrap();
    let entry = view
        .entries
        .iter()
        .find(|entry| entry.definition.name == "checkin")
        .expect("the project Skill is listed");
    let skill_id = entry.definition.id.clone();
    assert!(
        listed_skills(&session)
            .iter()
            .any(|skill| skill.name == "checkin")
    );
    catalog
        .set_enabled(&skill_id, false, Some(&project))
        .await
        .unwrap();
    wait_skill_disabled(&session, "checkin").await;

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main",
                "text": "$skill: checkin disabled $skill: alpha enabled $skill: missing unknown"}),
        )
        .await;
    assert_ok(&submitted);
    let input = operator_inputs(&session).await.pop().expect("the input");
    let sent = texts(&input);
    assert_eq!(sent.len(), 2, "only the enabled Skill loads: {sent:?}");
    assert!(sent[1].starts_with("<dim-skill name=\"alpha\">"));
    assert!(sent[1].contains("ALPHA-BODY"));
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_references_load_one_block_each_in_first_reference_order() {
    let home = home("order");
    let project = project_skill(&home, "beta", "Beta", "BETA-BODY");
    let alpha = project.join(".agents/skills/alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::write(
        alpha.join("SKILL.md"),
        "---\nname: alpha\ndescription: Alpha\n---\n\nALPHA-BODY\n",
    )
    .unwrap();
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model.clone()).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main",
                "text": "$skill: beta one $skill: alpha two $skill: beta three"}),
        )
        .await;
    assert_ok(&submitted);
    let input = operator_inputs(&session).await.pop().expect("the input");
    let sent = texts(&input);
    assert_eq!(sent.len(), 3, "two Skills, each once: {sent:?}");
    assert!(sent[1].starts_with("<dim-skill name=\"beta\">"));
    assert!(sent[1].contains("BETA-BODY"));
    assert!(sent[2].starts_with("<dim-skill name=\"alpha\">"));
    assert!(sent[2].contains("ALPHA-BODY"));
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_session_keeps_the_block_in_its_recorded_input() {
    let home = home("resume");
    let project = project_skill(
        &home,
        "checkin",
        "Answers check-in questions",
        "RESUME-BODY",
    );
    let database = home.join("dimcode.sqlite");
    let model = Arc::new(Recording::default());
    let (server, _) = launch_in_database(&home, model.clone(), &database).await;
    let mut client = Client::new_version(&server, true, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": project.to_string_lossy(), "tools": []}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server
        .agent()
        .unwrap()
        .get_session(&id)
        .expect("the created Session");
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "$skill: checkin resume"}),
        )
        .await;
    assert_ok(&submitted);
    let idle = client
        .rpc("session.idle", json!({"sessionId": id, "branchId": "main"}))
        .await;
    assert_ok(&idle);
    let recorded = operator_inputs(&session).await.pop().expect("the input");
    assert_eq!(texts(&recorded).len(), 2, "the submit carries the block");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    drop(session);

    let (server, _) = launch_in_database(&home, model, &database).await;
    let mut client = Client::new_version(&server, true, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let restored = server
        .agent()
        .unwrap()
        .get_session(&id)
        .expect("the restored Session");
    let inputs = operator_inputs(&restored).await;
    let input = inputs
        .iter()
        .find(|input| texts(input)[0] == "$skill: checkin resume")
        .expect("the recorded input is restored");
    let sent = texts(input);
    assert_eq!(sent.len(), 2, "the block survives the restart");
    assert!(sent[1].starts_with("<dim-skill name=\"checkin\">"));
    assert!(sent[1].contains("RESUME-BODY"));
    assert_eq!(
        sent,
        texts(&recorded),
        "the restored record is the recorded one"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_a_queued_reference_keeps_one_block() {
    let home = home("steer-again");
    let project = project_skill(
        &home,
        "checkin",
        "Answers check-in questions",
        "AGAIN-BODY $skill: second",
    );
    project_skill(&home, "second", "Answers follow-ups", "SECOND-BODY");
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model.clone()).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "$skill: checkin again"}),
        )
        .await;
    assert_ok(&submitted);
    let recorded = operator_inputs(&session).await.pop().expect("the input");
    let user = recorded.user.clone().expect("operator input");
    assert_eq!(texts(&recorded).len(), 2, "the submit carries the block");
    assert!(
        !texts(&recorded)
            .iter()
            .any(|text| text.contains("SECOND-BODY")),
        "the submit loads only the operator's reference: {:?}",
        texts(&recorded)
    );

    // A queued input is steered with the content it was submitted with.
    let withdrawn = client
        .rpc(
            "session.input.withdraw",
            json!({"sessionId": id, "branchId": "main", "inputId": "unknown",
                "steer": serde_json::to_value(&user).unwrap()}),
        )
        .await;
    assert_ok(&withdrawn);
    let steer = operator_inputs(&session)
        .await
        .pop()
        .expect("the steer input");
    let sent = texts(&steer);
    assert_eq!(
        sent.len(),
        2,
        "only the operator's own reference loads a Skill: {sent:?}"
    );
    assert_eq!(sent, texts(&recorded));
    assert!(
        !sent.iter().any(|text| text.contains("SECOND-BODY")),
        "a steer follows no reference in a loaded block: {sent:?}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_at_the_start_and_mid_sentence_loads_the_skill() {
    let home = home("token-grammar");
    let project = project_skill(&home, "checkin", "Answers check-ins", "CHECKIN-BODY");
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    for text in [
        "/skill:checkin what is new?",
        "please /skill:checkin what is new?",
    ] {
        let input = submitted(&mut client, &id, &session, text).await;
        let sent = texts(&input);
        assert_eq!(sent[0], text, "the operator's words stay as typed");
        assert_eq!(loaded(&input), ["checkin"], "{text}: {sent:?}");
        assert!(sent[1].contains("CHECKIN-BODY"), "{text}: {sent:?}");
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slash_inside_a_word_loads_nothing() {
    let home = home("token-word");
    let project = project_skill(&home, "checkin", "Answers check-ins", "CHECKIN-BODY");
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    for text in [
        "a/skill:checkin",
        "https://host/skill:checkin",
        "/skill:",
        "/skill: checkin",
    ] {
        let input = submitted(&mut client, &id, &session, text).await;
        assert_eq!(
            loaded(&input),
            [] as [String; 0],
            "{text}: {:?}",
            texts(&input)
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_marker_still_loads_the_skill() {
    let home = home("token-compat");
    let project = project_skill(&home, "checkin", "Answers check-ins", "CHECKIN-BODY");
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    for text in ["$skill: checkin", "$skill:  checkin what is new?"] {
        let input = submitted(&mut client, &id, &session, text).await;
        assert_eq!(loaded(&input), ["checkin"], "{text}: {:?}", texts(&input));
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_known_unknown_and_disabled_name_load_what_they_should() {
    let home = home("token-names");
    let project = project_skill(&home, "alpha", "Alpha", "ALPHA-BODY");
    project_skill(&home, "beta", "Beta", "BETA-BODY");
    let model = Arc::new(Recording::default());
    let (server, catalog) = launch(&home, model).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;
    let catalog = catalog.lock().unwrap().clone().expect("the catalog");
    let view = catalog.query(Some(&project)).await.unwrap();
    let beta = view
        .entries
        .iter()
        .find(|entry| entry.definition.name == "beta")
        .expect("beta")
        .definition
        .id
        .clone();
    assert!(
        listed_skills(&session)
            .iter()
            .any(|skill| skill.name == "beta")
    );
    catalog
        .set_enabled(&beta, false, Some(&project))
        .await
        .unwrap();
    wait_skill_disabled(&session, "beta").await;

    let input = submitted(
        &mut client,
        &id,
        &session,
        "/skill:beta disabled then /skill:alpha enabled /skill:missing unknown",
    )
    .await;
    assert_eq!(loaded(&input), ["alpha"], "{:?}", texts(&input));
    assert!(
        !texts(&input).iter().any(|text| text.contains("BETA-BODY")),
        "a disabled Skill loads nothing: {:?}",
        texts(&input)
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokens_load_each_skill_once_in_first_reference_order() {
    let home = home("token-order");
    let project = project_skill(&home, "beta", "Beta", "BETA-BODY");
    let alpha = project.join(".agents/skills/alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::write(
        alpha.join("SKILL.md"),
        "---\nname: alpha\ndescription: Alpha\n---\n\nALPHA-BODY\n",
    )
    .unwrap();
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    let input = submitted(
        &mut client,
        &id,
        &session,
        "/skill:beta one /skill:alpha two /skill:beta three",
    )
    .await;
    assert_eq!(
        loaded(&input),
        ["beta", "alpha"],
        "each Skill once, in first-reference order: {:?}",
        texts(&input)
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_token_in_a_runtime_block_loads_nothing() {
    let home = home("token-runtime");
    let project = project_skill(&home, "checkin", "Answers check-ins", "CHECKIN-BODY");
    project_skill(&home, "second", "Answers follow-ups", "SECOND-BODY");
    let model = Arc::new(Recording::default());
    let (server, _) = launch(&home, model).await;
    let (mut client, id, session) = session(&server, &project, json!([])).await;

    let reply = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main",
                "user": {"content": [
                    {"type": "text", "text": "/skill:checkin keep my words"},
                    {"type": "text", "text": "<dim-hooks kind=\"prompt-submit\">/skill:second</dim-hooks>"},
                ]}}),
        )
        .await;
    assert_ok(&reply);
    let input = operator_inputs(&session).await.pop().expect("the input");
    assert_eq!(loaded(&input), ["checkin"], "{:?}", texts(&input));
    assert!(
        !texts(&input)
            .iter()
            .any(|text| text.contains("SECOND-BODY")),
        "a token in a runtime block loads nothing: {:?}",
        texts(&input)
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}
