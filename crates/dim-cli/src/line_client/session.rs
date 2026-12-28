use crate::model::session::submission;
use crate::ui::i18n::{t, tf};
use crate::wire::{Attached, Created, DisplayNotice, EventNotice, Progress, resume_cursor};
use crate::{
    Result,
    args::permission,
    args::{Action, Options},
    client::configure,
    client::mcp,
    client::{Client, Message, RequestTooLarge},
    commands::export,
    line_client::composer::{self, Draft},
    line_client::display::Display,
    line_client::input::Input,
    line_client::question::Questions,
    model::session::RenameReply,
};
use dim_agent_types::{
    ApprovalCallView, ContentBlock, PermissionPolicy, ROOT_BRANCH_ID, UserInput,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::{Future, pending},
    io::Write,
};

enum Submission {
    Message(UserInput),
    Shell(String),
}

pub use dim_client::wire::History;

mod goal;
mod loops;
mod permissions;
mod window;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    session_id: String,
    branch_id: String,
    request_id: String,
    call: ApprovalCallView,
    reason: String,
    #[serde(default)]
    env: Option<String>,
    #[serde(default)]
    grant: Option<dim_agent_types::grant::SessionGrant>,
    #[serde(skip)]
    once: bool,
    #[serde(skip)]
    member: Option<
        std::result::Result<
            dim_agent_types::MemberApprovalDescriptorView,
            crate::model::member_approval::DetailError,
        >,
    >,
}

struct RuleWrite {
    request_id: String,
    add: permission::AddRule,
    call: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalCancelled {
    session_id: String,
    branch_id: String,
    request_id: String,
}

struct ShellRun {
    request: Option<u64>,
    run_id: String,
    stop: Option<u64>,
    stopping: bool,
    progress_started: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellResult {
    run_id: String,
    status: String,
    exit_code: Option<i32>,
    signal: Option<String>,
    reason: Option<String>,
    output: String,
    truncated: bool,
    recorded: Option<Recorded>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Recorded {
    Written { sequence: u64 },
    Failed { error: RecordingError },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordingError {
    app_error: Option<String>,
    message: String,
}

async fn start_shell(
    client: &mut Client,
    session_id: &str,
    conversation: &str,
    text: &str,
    display: &mut Display,
) -> Result<Option<ShellRun>> {
    let (mode, command) = match text.strip_prefix("!!") {
        Some(command) => ("private", command),
        None => ("record", text.strip_prefix('!').expect("shell prefix")),
    };
    if command.trim().is_empty() {
        display.record("Usage: !command (record output) or !!command (private output)")?;
        return Ok(None);
    }
    let run_id = uuid::Uuid::new_v4().to_string();
    let request = client.send("shell.run", json!({"sessionId":session_id,"branchId":conversation,"runId":run_id,"command":command,"mode":mode})).await?;
    display.record(&format!("[shell started] {mode}"))?;
    Ok(Some(ShellRun {
        request: Some(request),
        run_id,
        stop: None,
        stopping: false,
        progress_started: false,
    }))
}

fn shell_result(value: Value, run_id: &str, display: &mut Display) -> Result<()> {
    let result: ShellResult =
        serde_json::from_value(value).map_err(|_| "Invalid shell.run response")?;
    if result.run_id != run_id {
        return Err("Unexpected shell.run identity".into());
    }
    display.record(&format!("[shell output] (final)\n{}", result.output))?;
    let mut status = format!("[shell {}]", result.status);
    if let Some(code) = result.exit_code {
        status.push_str(&format!(" exit: {code}"));
    }
    if let Some(signal) = result.signal {
        status.push_str(&format!(" signal: {signal}"));
    }
    if let Some(reason) = result.reason {
        status.push_str(&format!(" {reason}"));
    }
    if result.truncated {
        status.push_str(" (output truncated)");
    }
    display.record(&status)?;
    match result.recorded {
        Some(Recorded::Written { sequence }) => {
            display.record(&format!("[shell recorded] sequence: {sequence}"))?;
        }
        Some(Recorded::Failed { error }) => {
            display.record(&format!(
                "[shell recording failed] {}{}",
                error.message,
                error
                    .app_error
                    .map(|code| format!(" ({code})"))
                    .unwrap_or_default()
            ))?;
        }
        None => {}
    }
    Ok(())
}

enum LineReconnect {
    Restored { same_instance: bool },
    Interrupted,
}

async fn reconnect_line(
    client: &mut Client,
    session_id: &str,
    conversation: &str,
    display: &mut Display,
    questions: &mut Questions,
    interrupts: &mut Interrupts,
    cause: crate::Error,
) -> Result<LineReconnect> {
    display.close_reply()?;
    display.finish_text()?;
    display.failed = false;
    let old_instance = client.instance_id().to_owned();
    let config = client.connection_config().clone();
    display.record("[reconnecting] App Server connection lost; reconnecting...")?;
    let budget = crate::client::reconnect_budget();
    let deadline = tokio::time::Instant::now() + budget;
    let mut delay = crate::client::RECONNECT_INITIAL_DELAY.min(budget);
    let mut next_attempt = tokio::time::Instant::now() + delay;
    let mut last_error = cause;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(last_error);
        }
        let wake = next_attempt.min(deadline);
        tokio::select! {
            biased;
            _ = interrupts.recv() => return Ok(LineReconnect::Interrupted),
            () = tokio::time::sleep_until(wake) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(last_error);
                }
                match crate::client::reconnect_client(&config, &[]).await {
                    Ok(mut fresh) => {
                        let same_instance = fresh.instance_id() == old_instance;
                        let restored: Result<()> = async {
                            attach(&mut fresh, session_id, display.json).await?;
                            let summaries = !display.json
                                && fresh.offers("session.history.display")
                                && fresh.offers("session.history.detail");
                            display.cursor = read_history_mode(
                                &mut fresh,
                                session_id,
                                conversation,
                                display.cursor,
                                &mut |value| display.event(serde_json::from_value(value)?, true),
                                summaries,
                            )
                            .await?;
                            if same_instance {
                                questions.reconnect(&mut fresh, session_id, conversation).await?;
                            } else {
                                *questions = Questions::default();
                            }
                            Ok(())
                        }
                        .await;
                        match restored {
                            Ok(()) => {
                                *client = fresh;
                                display.record(if same_instance {
                                    "[reconnected] App Server connection restored."
                                } else {
                                    "[reconnected] App Server restarted; previous turn interrupted. Continue below."
                                })?;
                                return Ok(LineReconnect::Restored { same_instance });
                            }
                            Err(error) if crate::client::is_reconnectable_error(&error) => {
                                last_error = error;
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    Err(error) if crate::client::is_reconnectable_error(&error) => {
                        if !crate::client::is_endpoint_unavailable(&error) {
                            last_error = error;
                        }
                    }
                    Err(error) => return Err(error),
                }
                delay = (delay * 2).min(crate::client::RECONNECT_MAX_DELAY);
                next_attempt = tokio::time::Instant::now() + delay;
            }
        }
    }
}

async fn attach(client: &mut Client, session_id: &str, json: bool) -> Result<Attached> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Attach<'a> {
        session_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<bool>,
    }
    let display = !json
        && client.offers("session.history.display")
        && client.offers("session.history.detail");
    let request = Attach {
        session_id,
        display: display.then_some(true),
    };
    client
        .typed("session.attach", serde_json::to_value(request)?)
        .await
}

fn decode<T: serde::de::DeserializeOwned>(value: Value, method: &str) -> Result<T> {
    serde_json::from_value(value).map_err(|_| format!("Invalid {method} notification").into())
}

#[cfg(unix)]
pub(crate) type Interrupts = tokio::signal::unix::Signal;
#[cfg(windows)]
pub(crate) type Interrupts = tokio::signal::windows::CtrlC;

pub(crate) async fn settle<T>(
    interrupts: &mut Interrupts,
    notice: &str,
    operation: impl Future<Output = T>,
) -> T {
    tokio::pin!(operation);
    loop {
        tokio::select! {
            biased;
            _ = interrupts.recv() => println!("\n{notice}"),
            result = &mut operation => break result,
        }
    }
}

async fn conversation(client: &mut Client, session_id: &str) -> Result<String> {
    if !client.supports(&["session.branches"]) {
        return Ok(ROOT_BRANCH_ID.to_owned());
    }
    let directory: dim_client::wire::BranchDirectory = client
        .typed("session.branches", json!({"sessionId": session_id}))
        .await?;
    Ok(directory
        .default_branch_id
        .unwrap_or_else(|| ROOT_BRANCH_ID.to_owned()))
}

pub async fn chat(
    client: &mut Client,
    options: &Options,
    images: Vec<ContentBlock>,
    notes: Vec<String>,
) -> Result<i32> {
    #[cfg(unix)]
    let mut interrupts = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    #[cfg(windows)]
    let mut interrupts = tokio::signal::windows::ctrl_c()?;
    let interactive = options.prompt.is_none() && !matches!(options.action, Action::Exec);
    let mut input = if interactive {
        Some(Input::new()?)
    } else {
        None
    };
    let mut display = Display::new(interactive, options.json);
    display.retries = !matches!(options.action, Action::Exec);
    display.final_reply_only = matches!(options.action, Action::Exec) && !options.json;
    for note in &notes {
        display.record(note)?;
    }
    let session_id = if let Some(id) = &options.resume {
        id.clone()
    } else {
        let mut params = crate::session_create_from_options(client, options)?;
        crate::add_creation_envs(client, options, &mut params)?;
        let created: Created = match client.typed("session.create", params).await {
            Ok(created) => created,
            Err(error) => {
                let error = crate::model_adoption_error(
                    client,
                    options.provider.as_deref().zip(options.model.as_deref()),
                    error,
                )
                .await;
                return Err(format!("Cannot create session: {error}. Configure a provider or use --model-config PATH with an API-key environment reference").into());
            }
        };
        if interactive {
            println!(
                "dimcode · model: {}/{}",
                crate::sanitize::safe(&created.model.provider_id),
                crate::sanitize::safe(&created.model.model_id)
            );
        }
        if let Some(worktree) = &created.worktree
            && !display.json
        {
            display.record(&format!(
                "worktree: {}\t{}",
                crate::sanitize::safe(&worktree.task_id),
                crate::sanitize::safe(&worktree.root)
            ))?;
        }
        if let Some(elevation) = &created.auto_compact_window_elevation
            && !display.json
        {
            display.record(&elevation.notice())?;
        }
        created.session_id
    };
    let listed = conversation(client, &session_id).await?;
    if options.permission.is_some()
        && options.resume.is_some()
        && !client.supports(&permission::PRESET_METHODS)
    {
        return Err(
            "This daemon cannot change a Session's permission preset; omit --permission".into(),
        );
    }
    display.record(&format!(
        "{}: {}\nsession: {}",
        if interactive {
            "local files"
        } else {
            "workspace"
        },
        options.launch_dir().display(),
        session_id
    ))?;
    let attached = attach(client, &session_id, display.json).await?;
    let session_cwd = attached.cwd.clone();
    let conversation = attached
        .default_branch
        .as_ref()
        .map_or(listed, |cursor| cursor.branch_id.clone());
    let selected = match (options.permission, &options.resume) {
        (Some(preset), Some(_)) => Some(
            permission::select(client, &session_id, &conversation, preset)
                .await
                .map_err(|error| {
                    crate::client::resume_failure("Cannot set the permission preset", error)
                })?,
        ),
        _ => None,
    };
    let policy = match (selected, options.permission) {
        (Some(policy), _) => Some(Ok(policy)),
        (None, Some(preset)) => Some(Ok(PermissionPolicy {
            preset,
            ..Default::default()
        })),
        (None, None) if interactive && client.supports(&["session.permission.get"]) => Some(
            permission::read(client, &session_id, &conversation)
                .await
                .map(|state| state.policy),
        ),
        (None, None) => None,
    };
    match policy {
        Some(Ok(policy)) => {
            display.record(&format!("permission: {}", permission::name(policy.preset)))?;
        }
        Some(Err(error)) => display.record(&format!("permission: unavailable ({error})"))?,
        None => {}
    }
    if options.resume.is_some()
        && let Some(elevation) =
            crate::session_host::adopt_startup(client, options, &session_id, &conversation).await?
        && !display.json
    {
        display.record(&elevation.notice())?;
    }
    let mut questions = Questions::default();
    let result = async {
        display.muted = !interactive;
        let seeded = attached.default_branch.is_none() || conversation == ROOT_BRANCH_ID;
        display.model = if seeded {
            attached.configuration()
        } else {
            None
        };
        display.model_through = if seeded {
            resume_cursor(attached.default_branch.as_ref(), attached.sequence, &conversation)
                .unwrap_or(0)
        } else {
            0
        };
        display.cursor = window::read(client, &session_id, &conversation, &mut display).await?;
        if !display.json && !seeded && display.model.is_none() {
            if client.offers("session.model.get") {
                let (through, configuration) = dim_client::configuration::adopted(
                    client,
                    &session_id,
                    &conversation,
                    Some(display.history_through),
                )
                .await?;
                display.model = configuration;
                display.model_through = through;
            } else {
                display.record(&format!(
                    "configuration: unavailable (this server cannot read line {conversation})"
                ))?;
            }
        }
        questions.start(client, &session_id, &conversation).await?;
        display.failed = false;
        display.muted = false;
        let mut code = loop {
            match wait_turn(
                client,
                &session_id,
                &conversation,
                None,
                &mut display,
                &mut input,
                &mut interrupts,
                &mut questions,
                None,
            )
            .await
            {
                Ok(code) => break code,
                Err(error) if interactive && crate::client::is_reconnectable_error(&error) => {
                    match reconnect_line(
                        client,
                        &session_id,
                        &conversation,
                        &mut display,
                        &mut questions,
                        &mut interrupts,
                        error,
                    )
                    .await?
                    {
                        LineReconnect::Restored {
                            same_instance: true,
                        } => continue,
                        LineReconnect::Restored {
                            same_instance: false,
                        } => break 0,
                        LineReconnect::Interrupted => return Ok(130),
                    }
                }
                Err(error) => return Err(error),
            }
        };
        if code != 0 || interactive && input.is_none() {
            return Ok(code);
        }
        if options.prompt.is_some() || !images.is_empty() {
            let content = options
                .prompt
                .iter()
                .filter(|text| !text.trim().is_empty())
                .map(|text| ContentBlock::Text { text: text.clone() })
                .chain(images)
                .collect();
            return wait_turn(
                client,
                &session_id,
                &conversation,
                Some(Submission::Message(UserInput { content })),
                &mut display,
                &mut input,
                &mut interrupts,
                &mut questions,
                None,
            )
            .await;
        }
        let mut draft = Draft::default();
        let mut notice = None;
        let mut listing = None;
        loop {
            let reader = input.as_mut().expect("interactive input");
            if !composer::edit(
                reader,
                &mut draft,
                notice.take(),
                if options.endpoint.is_some() {
                    options.launch_dir()
                } else {
                    options.workspace().path()
                },
                options.endpoint.as_ref().map(|_| (
                    client.connection_config(),
                    client.instance_id(),
                    session_cwd.as_deref().unwrap_or_else(|| options.workspace().as_str()),
                )),
                &mut interrupts,
            )
            .await?
            {
                break;
            }
            if let Some((key, _)) = &draft.pending {
                let reconciliation: Result<bool> = async {
                    let mut fresh = Client::connect(client.connection_config()).await?;
                    if fresh.instance_id() != client.instance_id() {
                        return Err(t("The selected device restarted").into());
                    }
                    attach(&mut fresh, &key.session_id, display.json).await?;
                    let accepted = key.accepted(&mut fresh).await?;
                    *client = fresh;
                    Ok(accepted)
                }.await;
                match reconciliation {
                    Ok(true) => {
                        draft.clear();
                        notice = Some(t("The original submission was accepted").to_owned());
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        notice = Some(tf("Delivery unconfirmed: {reason}. Enter to check and retry, Ctrl+C to exit",
                            &[("reason", &error.to_string())]));
                        continue;
                    }
                }
            }
            let text = draft.plain().map(str::to_owned);
            if text.is_none() && draft.command().is_some() {
                notice = Some("Commands require plain single-line input; draft retained".into());
                continue;
            }
            match text.as_deref().and_then(|text| text.split_whitespace().next()) {
                Some("/mcp") => {
                    let text = text.as_deref().expect("plain MCP command");
                    drop(interrupts);
                    let cwd = session_cwd
                        .as_deref()
                        .unwrap_or_else(|| options.workspace().as_str());
                    let result =
                        crate::commands::mcp::command(client, cwd, reader, &session_id, text).await;
                    #[cfg(unix)]
                    {
                        interrupts = tokio::signal::unix::signal(
                            tokio::signal::unix::SignalKind::interrupt(),
                        )?;
                    }
                    #[cfg(windows)]
                    { interrupts = tokio::signal::windows::ctrl_c()?; }
                    if let Err(error) = result {
                        display.record(&format!("Error: {}", mcp::error(error)))?;
                    }
                    draft.clear();
                    continue;
                }
                Some("/effort" | "/reasoning" | "/fast" | "/agent") => {
                    let text = text.as_deref().expect("plain configuration command");
                    let result = settle(
                        &mut interrupts,
                        "Waiting for configuration result before accepting more input.",
                        configure(client, &session_id, &conversation, text, &mut display),
                    )
                    .await;
                    if let Err(error) = result {
                        display.record(&format!("Error: {error}"))?;
                    }
                    draft.clear();
                    continue;
                }
                Some("/approvals" | "/permissions" | "/approval") => {
                    let text = text.as_deref().expect("plain approvals command");
                    if let Err(error) = permissions::command(
                        client,
                        reader,
                        &mut interrupts,
                        &session_id,
                        &conversation,
                        text,
                        &mut display,
                        &mut listing,
                    )
                    .await
                    {
                        display.record(&format!("Error: {error}"))?;
                    }
                    draft.clear();
                    continue;
                }
                Some("/goal") => {
                    let text = text.as_deref().expect("plain goal command");
                    if let Err(error) = goal::command(
                        client,
                        &session_id,
                        &conversation,
                        text,
                        &mut display,
                        &mut interrupts,
                    )
                    .await
                    {
                        display.record(&format!("Error: {error}"))?;
                    }
                    draft.clear();
                    continue;
                }
                Some("/loop") => {
                    let text = text.as_deref().expect("plain loop command");
                    if let Err(error) = loops::command(
                        client,
                        &session_id,
                        &conversation,
                        text,
                        &mut display,
                        &mut interrupts,
                    )
                    .await
                    {
                        display.record(&format!("Error: {error}"))?;
                    }
                    draft.clear();
                    continue;
                }
                Some("/exit") => {
                    if text.as_deref().is_some_and(|text| text.trim() == "/exit") {
                        break;
                    }
                    display.record("Usage: /exit")?;
                    draft.clear();
                    continue;
                }
                Some("/earlier") => {
                    if let Err(error) = window::earlier(client, &session_id, &conversation, &mut display).await { display.record(&format!("Error: {error}"))?; }
                    draft.clear();
                    continue;
                }
                Some("/export") => {
                    let operation = async {
                        let text = text.as_deref().expect("plain export command");
                        let rest = text.trim_start().strip_prefix("/export").expect("export command").trim_start();
                        let (format, path) = rest.split_once(char::is_whitespace)
                            .filter(|(_, path)| !path.trim_start().is_empty())
                            .ok_or("Usage: /export <markdown|json> PATH\nPATH is relative to the CLI current directory; ~ is literal.")?;
                        let path = path.trim_start();
                        let format: export::Format = format.parse()?;
                        export::write(
                            client,
                            &session_id,
                            format,
                            Some(std::path::Path::new(path)),
                        )
                        .await?;
                        eprintln!("Exported {}: {}", format.label(), crate::sanitize::safe(path));
                        Ok::<(), crate::Error>(())
                    };
                    let result = settle(
                        &mut interrupts,
                        "Waiting for export result before accepting more input.",
                        operation,
                    )
                    .await;
                    if let Err(error) = result {
                        display.record(&format!("Error: {error}"))?;
                    }
                    draft.clear();
                    continue;
                }
                Some("/rename") => {
                    let text = text.as_deref().expect("plain rename command");
                    let rest = text
                        .trim_start()
                        .strip_prefix("/rename")
                        .expect("rename command");
                    let title = rest.trim();
                    if title.is_empty() {
                        display.record("Use /rename TITLE or /rename --clear")?;
                        draft.clear();
                        continue;
                    }
                    let reply = crate::commands::session::set_title(
                        client,
                        &session_id,
                        (title != "--clear").then_some(title),
                    )
                    .await;
                    let line = match reply {
                        RenameReply::Titled(title) => format!(
                            "Renamed to {}",
                            crate::sanitize::safe(&title).replace(['\n', '\t'], " ")
                        ),
                        RenameReply::Untitled => "The Session is now untitled.".to_owned(),
                        RenameReply::Unsupported => {
                            "This daemon does not support renaming Sessions".to_owned()
                        }
                        RenameReply::Failed(error) => format!("Renaming failed: {error}"),
                    };
                    display.record(&line)?;
                    draft.clear();
                    continue;
                }
                _ => {}
            }
            let submission = if let Some((_, user)) = &draft.pending {
                Submission::Message(user.clone())
            } else if let Some(text) = text.filter(|text| text.starts_with('!')) {
                Submission::Shell(text)
            } else {
                match draft
                    .prepare(client, &session_id, &conversation, &mut interrupts, &mut notice)
                    .await?
                {
                    Some(user) => Submission::Message(user),
                    None => continue,
                }
            };
            display.failed = false;
            let mut result = wait_turn(
                client,
                &session_id,
                &conversation,
                Some(submission),
                &mut display,
                &mut input,
                &mut interrupts,
                &mut questions,
                Some(&mut draft),
            )
            .await;
            let outcome = loop {
                match result {
                    Ok(code) => break Ok(Some(code)),
                    Err(error) if draft.pending.is_some() => {
                        notice = Some(if submission::refused(error.as_ref()) {
                            draft.pending = None;
                            tf("{reason}; draft retained", &[("reason", &error.to_string())])
                        } else {
                            tf("Delivery unconfirmed: {reason}. Enter to check and retry, Ctrl+C to exit", &[("reason", &error.to_string())])
                        });
                        break Ok(None);
                    }
                    Err(error) if error.is::<RequestTooLarge>() => {
                        notice = Some(format!("{error}. Draft retained"));
                        break Ok(None);
                    }
                    Err(error) if crate::client::is_reconnectable_error(&error) => {
                        match reconnect_line(
                            client,
                            &session_id,
                            &conversation,
                            &mut display,
                            &mut questions,
                            &mut interrupts,
                            error,
                        )
                        .await?
                        {
                            LineReconnect::Restored {
                                same_instance: true,
                            } => {
                                result = wait_turn(
                                    client,
                                    &session_id,
                                    &conversation,
                                    None,
                                    &mut display,
                                    &mut input,
                                    &mut interrupts,
                                    &mut questions,
                                    None,
                                )
                                .await;
                            }
                            LineReconnect::Restored {
                                same_instance: false,
                            } => {
                                notice = Some("Reconnected to App Server.".to_owned());
                                break Ok(None);
                            }
                            LineReconnect::Interrupted => return Ok(130),
                        }
                    }
                    Err(error) => break Err(error),
                }
            }?;
            let Some(returned_code) = outcome else {
                continue;
            };
            code = returned_code;
            if input.is_none() {
                break;
            }
            if code != 0 && code != 130 && code != 2 {
                return Ok(code);
            }
        }
        Ok(0)
    }
    .await;
    display.close_reply()?;
    display.finish_text()?;
    let detached = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.rpc("session.detach", json!({"sessionId":session_id})),
    )
    .await;
    match (result, detached) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(_)) => Err("Session detach timed out".into()),
        (Ok(_), Ok(Err(error))) => Err(error),
        (Ok(code), Ok(Ok(_))) => Ok(code),
    }
}

pub trait HistorySink {
    fn watermark(&mut self, _through: u64) -> Result<()> {
        Ok(())
    }
    fn event(&mut self, event: Value) -> Result<()>;
}

impl<F: FnMut(Value) -> Result<()>> HistorySink for F {
    fn event(&mut self, event: Value) -> Result<()> {
        self(event)
    }
}

pub async fn read_history(
    client: &mut Client,
    session_id: &str,
    after: u64,
    sink: &mut impl HistorySink,
) -> Result<u64> {
    read_history_mode(client, session_id, ROOT_BRANCH_ID, after, sink, false).await
}

async fn read_history_mode(
    client: &mut Client,
    session_id: &str,
    branch_id: &str,
    mut after: u64,
    sink: &mut impl HistorySink,
    summaries: bool,
) -> Result<u64> {
    let mut through = None;
    loop {
        let mut params =
            json!({"sessionId":session_id,"branchId":branch_id,"after":after,"limit":256});
        if let Some(through) = through {
            params["through"] = json!(through);
        }
        let page: History = if summaries {
            client
                .typed::<crate::wire::DisplayPage>("session.history.display", params)
                .await?
                .into()
        } else {
            client.typed("session.history", params).await?
        };
        let next = page.next(after, through)?;
        if through.is_none() {
            sink.watermark(page.through)?;
            through = Some(page.through);
        }
        for event in page.events {
            sink.event(event)?;
        }
        match next {
            Some(next) => after = next,
            None => return Ok(page.through),
        }
    }
}

async fn configure(
    client: &mut Client,
    session_id: &str,
    conversation: &str,
    text: &str,
    display: &mut Display,
) -> Result<()> {
    let summaries = !display.json
        && client.offers("session.history.display")
        && client.offers("session.history.detail");
    if !text.starts_with("/agent") {
        display.cursor = read_history_mode(
            client,
            session_id,
            conversation,
            display.cursor,
            &mut |value| display.event(serde_json::from_value(value)?, true),
            summaries,
        )
        .await?;
        display.failed = false;
    }
    let report = configure::run(
        client,
        session_id,
        conversation,
        display.model.as_ref(),
        text,
    )
    .await?;
    for line in &report.lines {
        display.record(line)?;
    }
    if report.changed {
        display.cursor = read_history_mode(
            client,
            session_id,
            conversation,
            display.cursor,
            &mut |value| display.event(serde_json::from_value(value)?, true),
            summaries,
        )
        .await?;
        display.failed = false;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per piece of the turn the interactive loop drives"
)]
async fn wait_turn(
    client: &mut Client,
    session_id: &str,
    conversation: &str,
    submission: Option<Submission>,
    display: &mut Display,
    input: &mut Option<Input>,
    #[cfg(unix)] interrupts: &mut tokio::signal::unix::Signal,
    #[cfg(windows)] interrupts: &mut tokio::signal::windows::CtrlC,
    questions: &mut Questions,
    mut draft: Option<&mut Draft>,
) -> Result<i32> {
    let mut shell = None;
    let mut submit = match submission {
        Some(Submission::Shell(text)) => {
            shell = start_shell(client, session_id, conversation, &text, display).await?;
            if let Some(draft) = draft.take() {
                draft.clear();
            }
            None
        }
        Some(Submission::Message(mut user)) => {
            crate::media::images::import(
                client,
                session_id,
                &mut user.content,
                crate::commands::sharing::proxy().is_some(),
            )
            .await?;
            let key = match draft.as_deref_mut() {
                Some(draft)
                    if crate::commands::sharing::proxy().is_some() && draft.has_attachments() =>
                {
                    &draft
                        .pending
                        .get_or_insert_with(|| {
                            (
                                submission::SubmissionKey::new(session_id, conversation),
                                user.clone(),
                            )
                        })
                        .0
                }
                _ => &submission::SubmissionKey::new(session_id, conversation),
            };
            let params = key.params(&user, "queue")?;
            display.submitting(key.submission_id.clone());
            Some(client.send("session.submit", params).await?)
        }
        None => None,
    };
    let mut idle = if submit.is_none() {
        Some(
            client
                .send(
                    "session.idle",
                    json!({"sessionId":session_id,"branchId":conversation}),
                )
                .await?,
        )
    } else {
        None
    };
    let mut stop = None;
    let mut approval_replies = HashSet::new();
    let mut member_reads: HashMap<u64, (String, String, bool)> = HashMap::new();
    let mut approvals: VecDeque<Approval> = VecDeque::new();
    let mut deferred = VecDeque::new();
    let mut prompted = false;
    let mut rule_stage = false;
    let mut rule_write: Option<RuleWrite> = None;
    let rules_available = client.supports(&permission::RULE_METHODS);
    let mut code = 0;
    let mut settled = None;
    loop {
        if let Some(sequence) = settled
            && submit.is_none()
            && idle.is_none()
            && stop.is_none()
            && approval_replies.is_empty()
            && member_reads.is_empty()
            && shell.is_none()
            && deferred.is_empty()
            && rule_write.is_none()
            && questions.idle(input.is_none() || code == 0)
        {
            display.close_reply()?;
            display.cursor = display.cursor.max(sequence);
            display.finish_text()?;
            return Ok(if code != 0 {
                code
            } else if display.failed {
                2
            } else if display.reply_input_deleted() {
                1
            } else {
                0
            });
        }
        if let Some(approval) = approvals.front_mut()
            && let Some(reader) = input.as_mut()
            && !prompted
            && rule_write.is_none()
            && !questions.asking()
        {
            if approval.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW {
                if approval.member.is_none() {
                    if !member_reads.values().any(|(branch, request, _)| {
                        branch == &approval.branch_id && request == &approval.request_id
                    }) {
                        let id = client.send(dim_agent_types::MEMBER_APPROVAL_GET, json!({"sessionId":session_id,"branchId":approval.branch_id,"requestId":approval.request_id})).await?;
                        member_reads.insert(
                            id,
                            (
                                approval.branch_id.clone(),
                                approval.request_id.clone(),
                                false,
                            ),
                        );
                    }
                    reader.prompt("Loading member action... [n deny] ")?;
                    prompted = true;
                    continue;
                }
                let env_tag = approval
                    .env
                    .as_deref()
                    .map(|env| format!(" [{}]", crate::sanitize::safe(env)))
                    .unwrap_or_default();
                display.record(&format!(
                    "[subagent approval]{env_tag} Leader branch: {}",
                    crate::sanitize::safe(&approval.branch_id)
                ))?;
                display.record(&crate::sanitize::safe(&format!(
                    "Leader reason: {}",
                    approval.reason
                )))?;
                match approval.member.as_ref().expect("member detail queried") {
                    Ok(descriptor) => {
                        for line in crate::model::member_approval::lines(
                            descriptor,
                            approval.env.as_deref(),
                        ) {
                            display.record(&line)?;
                        }
                    }
                    Err(error) => {
                        display.record(&format!("Cannot review member action: {error}"))?
                    }
                }
                reader.prompt(if matches!(approval.member, Some(Ok(_))) {
                    "Allow this member action once? [y/N] "
                } else if matches!(&approval.member, Some(Err(error)) if error.retryable()) {
                    "Retry details or deny? [r/N] "
                } else {
                    "Deny this member action? [N] "
                })?;
                prompted = true;
                continue;
            }
            let env_tag = approval
                .env
                .as_deref()
                .map(|env| format!(" [{env}]"))
                .unwrap_or_default();
            display.record(&format!(
                "[approval]{env_tag} {}: {}",
                approval.call.name, approval.reason
            ))?;
            let keys: &[&str] = match approval.call.name.as_str() {
                "exec" | "execute" => &["command", "cwd", "description"],
                _ => &["path", "filePath", "description"],
            };
            for &key in keys {
                if let Some(Value::String(value)) = approval.call.input.get(key) {
                    display.record(&format!("  {key}: {value}"))?;
                }
            }
            let input_path = approval
                .call
                .input
                .get("path")
                .or_else(|| approval.call.input.get("filePath"))
                .and_then(Value::as_str);
            if let Some(resolved) =
                crate::model::view::resolved_grant_path(input_path, approval.grant.as_ref())
            {
                display.record(&format!(
                    "  resolves to: {}",
                    crate::sanitize::safe_line(&resolved)
                ))?;
            }
            let always = rules_available
                && !approval.once
                && permission::always_command(&approval.call).is_some();
            reader.prompt(if always {
                "Allow once, always, or deny? [y/a/N] "
            } else {
                "Allow once? [y/N] "
            })?;
            prompted = true;
            rule_stage = false;
        }
        if let Some(reader) = input.as_mut() {
            if !prompted && rule_write.is_none() && code == 0 {
                questions.open(display, reader)?;
            }
        } else {
            let branches = questions.unanswerable();
            if !branches.is_empty() {
                let reason = "Interactive answer required";
                if code == 0 {
                    display.record(
                        "Interactive answer required; stopping. Rerun in a terminal to answer it",
                    )?;
                    code = 3;
                    display.close_reply()?;
                }
                for branch_id in &branches {
                    questions
                        .stop(client, session_id, branch_id, reason)
                        .await?;
                }
                if stop.is_none() && settled.is_none() {
                    stop = Some(
                        client
                            .send(
                                "session.stop",
                                json!({"sessionId":session_id,"branchId":conversation,"reason":reason}),
                            )
                            .await?,
                    );
                }
            }
        }
        let event = if !prompted
            && !questions.asking()
            && let Some(event) = deferred.pop_front()
        {
            event
        } else {
            tokio::select! {
                _ = interrupts.recv() => {
                    display.close_reply()?;
                    if settled.is_some() && stop.is_none() && questions.asking() {
                        display.finish_interrupt()?;
                        questions.interrupt(client, session_id).await?;
                        code = 130;
                        continue;
                    }
                    if (stop.is_some() || settled.is_some()) && shell.is_none() {
                        display.record("[stopping] Still waiting for resource settlement")?;
                        continue;
                    }
                    display.finish_interrupt()?;
                    if let Some(run) = shell
                        .as_mut()
                        .filter(|run| !prompted && !questions.asking() && !run.stopping)
                    {
                        run.stop = Some(client.send("shell.stop", json!({"sessionId":session_id,"runId":run.run_id})).await?);
                        run.stopping = true;
                        display.record("[shell stopping] Waiting for command settlement")?;
                        continue;
                    }
                    if settled.is_some() || stop.is_some() {
                        display.record("[shell stopping] Still waiting for command settlement")?;
                        continue;
                    }
                    display.record("[stopping] Waiting for resource settlement")?;
                    code = 130;
                    approvals.clear(); prompted = false;
                    questions.interrupt(client, session_id).await?;
                    stop = Some(client.send("session.stop", json!({"sessionId":session_id,"branchId":conversation,"reason":"CLI interrupted"})).await?);
                    continue;
                }
                line = async {
                    let ready = stop.is_none() && rule_write.is_none();
                    match input.as_mut() {
                        Some(reader) if ready => reader.line().await,
                        _ => pending().await,
                    }
                } => {
                    let line = line?;
                    if let (Some(text), Some(reader)) = (&line, input.as_mut())
                        && questions.asking()
                    {
                        questions.line(client, session_id, text, display, reader).await?;
                        continue;
                    }
                    let always = approvals
                        .front()
                        .filter(|approval| prompted && rules_available && !approval.once)
                        .and_then(|approval| permission::always_command(&approval.call))
                        .map(str::to_owned);
                    let answer = line.as_ref().map(|line| line.trim().to_ascii_lowercase());
                    if let (true, Some(command), Some(text)) = (rule_stage, &always, &line) {
                        if let Some(rule) = permission::proposed(command, text) {
                            let request_id = approvals.front().expect("prompted approval").request_id.clone();
                            let (add, request) = permission::AddRule::start(rule);
                            let call = client.send(request.method, request.params).await?;
                            rule_write = Some(RuleWrite { request_id, add, call });
                        } else {
                            input.as_mut().expect("approval input").prompt("Type the command's leading words, or press Enter for the exact rule: ")?;
                        }
                    } else if let (false, Some(command), Some("a" | "always")) = (rule_stage, &always, answer.as_deref()) {
                        input.as_mut().expect("approval input").prompt(&format!("Always allow `{}` (exact). Press Enter, or type its leading words for a prefix rule: ", crate::sanitize::safe(command)))?;
                        rule_stage = true;
                    } else if prompted {
                        let mut approval = approvals.pop_front().ok_or("No approval awaits this answer")?;
                        let allow = !rule_stage && matches!(answer.as_deref(), Some("y" | "yes"));
                        if approval.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW {
                            if answer.as_deref() == Some("r") && matches!(&approval.member, Some(Err(error)) if error.retryable()) {
                                approval.member = None;
                                approvals.push_front(approval);
                                prompted = false;
                                continue;
                            }
                            if allow {
                                if !matches!(approval.member, Some(Ok(_))) {
                                    approvals.push_front(approval); prompted = false; continue;
                                }
                                let id = client.send(dim_agent_types::MEMBER_APPROVAL_GET, json!({"sessionId":session_id,"branchId":approval.branch_id,"requestId":approval.request_id})).await?;
                                member_reads.insert(
                                    id,
                                    (
                                        approval.branch_id.clone(),
                                        approval.request_id.clone(),
                                        true,
                                    ),
                                );
                                approval.member = None;
                                approvals.push_front(approval);
                                input.as_mut().expect("approval input").prompt("Checking member action... [n deny] ")?;
                                continue;
                            }
                        }
                        approval_replies.insert(client.send("approval.respond", json!({"sessionId":session_id,"branchId":approval.branch_id,"requestId":approval.request_id,"decision":if allow {"allow"} else {"deny"}})).await?);
                        prompted = false;
                    } else if let Some(text) = &line {
                        if text.starts_with('!') {
                            if shell.is_some() {
                                display.record("[shell busy] This caller already has a pending command")?;
                            } else {
                                shell =
                                    start_shell(client, session_id, conversation, text, display)
                                        .await?;
                            }
                        } else if !text.trim().is_empty() {
                            display.record("[busy] Wait for the prompt to send a message; !command and !!command remain available")?;
                        }
                    }
                    if line.is_none() {
                        *input = None;
                        if questions.interrupt(client, session_id).await? {
                            code = 130;
                        }
                        if let Some(run) = shell.as_mut().filter(|run| !run.stopping) {
                            run.stop = Some(client.send("shell.stop", json!({"sessionId":session_id,"runId":run.run_id})).await?);
                            run.stopping = true;
                        }
                    }
                    if line.is_none() && stop.is_none() && settled.is_none() {
                        code = 130;
                        stop = Some(client.send("session.stop", json!({"sessionId":session_id,"branchId":conversation,"reason":"CLI input closed"})).await?);
                    }
                    continue;
                }
                message = client.next() => message?,
            }
        };
        if display.json
            && let Message::Notice { method, params } = &event
            && params["sessionId"].as_str() == Some(session_id)
        {
            let mut output = std::io::stdout().lock();
            serde_json::to_writer(
                &mut output,
                &json!({"jsonrpc":"2.0","method":method,"params":params}),
            )?;
            writeln!(output)?;
            output.flush()?;
        }
        if let Message::Notice { method, params } = &event
            && params["sessionId"].as_str() == Some(session_id)
        {
            questions
                .notice(client, session_id, method, params, display)
                .await?;
        }
        match event {
            event @ Message::Response { id, .. }
                if (prompted || questions.asking())
                    && shell
                        .as_ref()
                        .is_some_and(|run| run.request == Some(id) || run.stop == Some(id)) =>
            {
                deferred.push_back(event)
            }
            Message::Response { id, result }
                if shell.as_ref().is_some_and(|run| run.request == Some(id)) =>
            {
                let run = shell.as_mut().expect("shell reply");
                let mut retained = false;
                match result {
                    Ok(value) => {
                        if let Err(error) = shell_result(value, &run.run_id, display) {
                            display.record(&format!("[shell error] {error}"))?;
                            retained = true;
                        }
                    }
                    Err(error) => {
                        retained = error
                            .data
                            .as_ref()
                            .and_then(|data| data.get("appError"))
                            .and_then(Value::as_str)
                            == Some("operation_interrupted");
                        display.record(&format!("[shell error] {error}"))?;
                    }
                }
                run.request = None;
                if retained {
                    display.record(&format!("[shell interrupted] Run {} may still be running. Record-mode output may still be recorded. Ctrl+C stops it.", run.run_id))?;
                } else if run.stop.is_none() {
                    shell = None;
                }
            }
            Message::Response { id, result }
                if shell.as_ref().is_some_and(|run| run.stop == Some(id)) =>
            {
                let interrupted = result.as_ref().err().is_some_and(|error| {
                    error
                        .data
                        .as_ref()
                        .and_then(|data| data.get("appError"))
                        .and_then(Value::as_str)
                        == Some("operation_interrupted")
                });
                if let Err(error) = result {
                    display.record(&format!("[shell stop error] {error}"))?;
                }
                let run = shell.as_mut().expect("shell stop reply");
                run.stop = None;
                if interrupted {
                    run.stopping = false;
                    display.record(
                        "[shell interrupted] Stop was not confirmed; Ctrl+C can request it again",
                    )?;
                } else if run.request.is_none() {
                    shell = None;
                }
            }
            Message::Response { id, result } if Some(id) == submit => {
                let written: crate::wire::SubmissionReceipt = match result {
                    Ok(written) => serde_json::from_value(written)
                        .map_err(|error| format!("Invalid submission receipt: {error}"))?,
                    Err(error)
                        if submission::refused(&error)
                            || crate::client::is_shutdown_rpc_error(&error)
                            || draft.as_ref().is_some_and(|draft| draft.pending.is_some()) =>
                    {
                        return Err(error.into());
                    }
                    Err(error) => return Err(format!("Submission outcome could not be confirmed: {error}. The input may already be queued; resume the session instead of sending it again").into()),
                };
                if !written.event.id.is_empty() {
                    display.accepted(written.event.id)?;
                }
                for warning in written.warnings {
                    display.record(&warning.message)?;
                }
                if let Some(draft) = draft.take() {
                    draft.clear();
                }
                submit = None;
                if stop.is_none() && settled.is_none() {
                    idle = Some(
                        client
                            .send(
                                "session.idle",
                                json!({"sessionId":session_id,"branchId":conversation}),
                            )
                            .await?,
                    );
                }
            }
            Message::Response { id, result } if Some(id) == idle || Some(id) == stop => {
                let result = result?;
                #[derive(Deserialize)]
                struct Barrier {
                    sequence: u64,
                }
                let barrier: Barrier =
                    serde_json::from_value(result).map_err(|_| "Invalid output barrier")?;
                if Some(id) == idle {
                    idle = None;
                    if stop.is_some() {
                        continue;
                    }
                } else {
                    stop = None;
                }
                settled = Some(barrier.sequence);
                approvals.clear();
                prompted = false;
            }
            Message::Response { id, result }
                if rule_write.as_ref().is_some_and(|write| write.call == id) =>
            {
                let mut write = rule_write.take().expect("rule write reply");
                let outcome = match write.add.reply(result.map_err(Into::into)) {
                    permission::Step::Send(_) if code == 130 => {
                        Err("the turn was stopped before the rule was written".into())
                    }
                    permission::Step::Send(request) => {
                        write.call = client.send(request.method, request.params).await?;
                        rule_write = Some(write);
                        continue;
                    }
                    permission::Step::Done(outcome) => outcome,
                };
                let current = approvals
                    .front()
                    .is_some_and(|approval| approval.request_id == write.request_id);
                let rule = permission::describe(write.add.rule());
                match outcome {
                    Ok(added) => {
                        display.record(&format!(
                            "{} {rule}",
                            match added {
                                permission::Added::Added { .. } => "[rule saved]",
                                permission::Added::Present => "[rule present]",
                            }
                        ))?;
                        if current {
                            let approval = approvals.pop_front().expect("answered approval");
                            let answer = permission::allow(
                                session_id,
                                &approval.branch_id,
                                &approval.request_id,
                            );
                            approval_replies
                                .insert(client.send(answer.method, answer.params).await?);
                            prompted = false;
                        }
                    }
                    Err(error) => {
                        display.record(&format!("[rule not saved] {error}"))?;
                        if current {
                            approvals.front_mut().expect("unanswered approval").once = true;
                            prompted = false;
                        }
                    }
                }
            }
            Message::Response { id, result } if member_reads.contains_key(&id) => {
                let (branch, request, allow) =
                    member_reads.remove(&id).expect("matched member detail");
                let Some(index) = approvals.iter().position(|approval| {
                    approval.branch_id == branch && approval.request_id == request
                }) else {
                    continue;
                };
                let detail = result
                    .map_err(crate::model::member_approval::DetailError::from)
                    .and_then(|value| {
                        serde_json::from_value::<dim_agent_types::MemberApprovalDetail>(value)
                            .map_err(|error| {
                                crate::model::member_approval::DetailError::Failed(format!(
                                    "Invalid member approval detail: {error}"
                                ))
                            })
                    });
                let mut decision = None;
                match detail {
                    Ok(dim_agent_types::MemberApprovalDetail::Pending { descriptor, .. }) => {
                        approvals[index].member = Some(Ok(*descriptor));
                        if allow {
                            decision = Some("allow");
                        }
                    }
                    Ok(dim_agent_types::MemberApprovalDetail::Ended) => {
                        decision = Some("deny");
                        display.record("Member request ended")?;
                    }
                    Err(error) => approvals[index].member = Some(Err(error)),
                }
                if let Some(decision) = decision {
                    approvals.remove(index);
                    approval_replies.insert(client.send("approval.respond", json!({"sessionId":session_id,"branchId":branch,"requestId":request,"decision":decision})).await?);
                }
                if index == 0 {
                    prompted = false;
                    println!();
                }
            }
            Message::Response { id, result } if approval_replies.remove(&id) => {
                if code == 0 {
                    result?;
                }
            }
            Message::Response { id, result } if questions.owns(id) => {
                questions
                    .response(client, session_id, id, result, display, input)
                    .await?;
            }
            Message::Response { .. } => return Err("Unexpected session response identity".into()),
            Message::Notice { method, params } if method == "approval.request" => {
                let approval: Approval = decode(params, &method)?;
                if approval.session_id != session_id {
                    continue;
                }
                if stop.is_some() || settled.is_some() {
                    continue;
                }
                if input.is_none() {
                    display.record("Interactive approval required; the operation was denied. Rerun in a terminal to review it")?;
                    approval_replies.insert(client.send("approval.respond", json!({"sessionId":session_id,"branchId":approval.branch_id,"requestId":approval.request_id,"decision":"deny"})).await?);
                    code = 3;
                    display.close_reply()?;
                    stop = Some(client.send("session.stop", json!({"sessionId":session_id,"branchId":conversation,"reason":"Interactive approval required"})).await?);
                } else {
                    approvals.push_back(approval);
                }
            }
            Message::Notice { method, params }
                if matches!(method.as_str(), "approval.cancelled" | "approval.resolved") =>
            {
                let cancelled: ApprovalCancelled = decode(params, &method)?;
                if cancelled.session_id == session_id {
                    let current = approvals.front().is_some_and(|approval| {
                        approval.request_id == cancelled.request_id
                            && approval.branch_id == cancelled.branch_id
                    });
                    approvals.retain(|approval| {
                        approval.request_id != cancelled.request_id
                            || approval.branch_id != cancelled.branch_id
                    });
                    if current {
                        prompted = false;
                        println!();
                        display.record("[approval cancelled]")?;
                    }
                }
            }
            Message::Notice { method, params }
                if method == "session.notice"
                    && params["sessionId"] == session_id
                    && params["source"] == "Collaboration"
                    && params["kind"] == "memberApprovalEnded" =>
            {
                let ended: dim_agent_types::MemberApprovalEnded =
                    decode(params["data"].clone(), "memberApprovalEnded")?;
                let mut retained = VecDeque::new();
                while let Some(approval) = approvals.pop_front() {
                    if approval.branch_id == ended.branch_id
                        && approval.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW
                        && approval
                            .call
                            .input
                            .get("approvalId")
                            .is_some_and(|id| id == &ended.approval_id)
                    {
                        prompted = false;
                        approval_replies.insert(client.send("approval.respond", json!({"sessionId":session_id,"branchId":approval.branch_id,"requestId":approval.request_id,"decision":"deny"})).await?);
                        display.record("Member request ended")?;
                    } else {
                        retained.push_back(approval);
                    }
                }
                approvals = retained;
            }
            notice @ Message::Notice { .. } if prompted || questions.asking() => {
                deferred.push_back(notice)
            }
            Message::Notice { method, params }
                if method == "management.progress"
                    && params["id"].as_u64().is_some_and(|id| {
                        shell.as_ref().is_some_and(|run| run.request == Some(id))
                    })
                    && params["method"] == "shell.run" =>
            {
                #[derive(Deserialize)]
                struct ShellProgress {
                    text: String,
                    skipped: Option<u64>,
                }
                let Ok(progress) = serde_json::from_value::<ShellProgress>(params["data"].clone())
                else {
                    display.record("[shell progress error] Invalid shell.run progress")?;
                    continue;
                };
                if let Some(skipped) = progress.skipped {
                    display.record(&format!(
                        "[shell progress] skipped {skipped} bytes; final output follows"
                    ))?;
                }
                let run = shell.as_mut().expect("shell progress");
                if !run.progress_started {
                    display.record("[shell progress] (incomplete)")?;
                    run.progress_started = true;
                }
                display.shell_progress(&progress.text)?;
            }
            notice @ Message::Notice { .. } => {
                render(notice, session_id, conversation, display)?;
            }
        }
    }
}

fn render(
    notice: Message,
    session_id: &str,
    conversation: &str,
    display: &mut Display,
) -> Result<()> {
    let Message::Notice { method, params } = notice else {
        unreachable!()
    };
    if display.json {
        if params["sessionId"].as_str() == Some(session_id) {
            if method == "session.closed" {
                display.close_reply()?;
                return Err("Session closed while attached".into());
            }
            let event = &params["event"];
            if method == "session.event"
                && params["branchId"] == conversation
                && event["type"] == "turn"
                && event["name"] == "end"
                && event["data"]["status"] == "failed"
            {
                display.failed = true;
            }
        }
        return Ok(());
    }
    match method.as_str() {
        "session.event" | "session.display" => {
            let changed = (method == "session.event")
                .then(|| permission::changed(&params["event"]))
                .flatten();
            let notice: EventNotice = if method == "session.display" {
                decode::<DisplayNotice>(params, &method)?.into()
            } else {
                decode(params, &method)?
            };
            if notice.session_id == session_id && notice.branch_id == conversation {
                if let Some((sequence, policy)) = changed
                    && sequence > display.cursor.max(display.permission_seen)
                {
                    display.record(&format!(
                        "[permission] preset: {}",
                        permission::name(policy.preset)
                    ))?;
                    display.permission_seen = sequence;
                }
                display.event(notice.event, false)?;
            }
        }
        "session.model.progress" => {
            let notice: Progress = decode(params, &method)?;
            if notice.session_id == session_id && notice.branch_id == conversation {
                display.progress(notice)?;
            }
        }
        "session.mcp.state" => {
            let state: mcp::State = decode(params, &method)?;
            if state.session_id == session_id {
                let required: std::collections::HashSet<_> = state
                    .servers
                    .into_iter()
                    .filter(|server| server.state == "auth_required")
                    .map(|server| server.id)
                    .collect();
                for id in &required {
                    if display.mcp_auth_required.contains(id) {
                        continue;
                    }
                    display.record(&format!(
                        "MCP {id:?}: sign-in required. Run mcp login {id:?} or /mcp login {id:?}."
                    ))?;
                }
                display.mcp_auth_required = required;
            }
        }
        "session.closed" if params["sessionId"].as_str() == Some(session_id) => {
            display.close_reply()?;
            return Err("Session closed while attached".into());
        }
        _ => {}
    }
    std::io::stdout().flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_call_with_mcp_identity_decodes() {
        let approval: Approval = serde_json::from_value(json!({
            "sessionId": "s",
            "branchId": "main",
            "requestId": "r",
            "call": {
                "name": "mcp_docs_lookup",
                "input": {"q": "x"},
                "mcp": {"serverId": "docs", "toolName": "lookup/item"}
            },
            "reason": "needs approval"
        }))
        .expect("an approval with call.mcp decodes");
        assert_eq!(approval.call.name, "mcp_docs_lookup");
        assert_eq!(approval.call.input["q"], "x");
        let call = serde_json::to_value(&approval.call).expect("the decoded call serializes");
        assert_eq!(call["mcp"]["serverId"], "docs");
        assert_eq!(call["mcp"]["toolName"], "lookup/item");
    }

    #[test]
    fn an_approval_call_without_mcp_identity_still_decodes() {
        let approval: Approval = serde_json::from_value(json!({
            "sessionId": "s",
            "branchId": "main",
            "requestId": "r",
            "call": {"name": "exec", "input": {"command": "printf hi"}},
            "reason": "needs approval"
        }))
        .expect("an approval without call.mcp decodes");
        assert_eq!(approval.call.name, "exec");
        assert_eq!(approval.call.input["command"], "printf hi");
        let call = serde_json::to_value(&approval.call).expect("the decoded call serializes");
        assert!(call.get("mcp").is_none(), "no mcp was invented: {call}");
    }
}
