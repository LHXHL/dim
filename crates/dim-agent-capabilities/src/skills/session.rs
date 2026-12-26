use super::{
    CatalogChanged, SkillDefinition, SkillSummary, SkillView, SkillsError, SkillsFaceError,
    content::{Missing, MissingReason},
    management_key,
};
use crate::{
    host::{HostError, HostFuture, LoadPrompt, ToolExecutionContext},
    input_queue::{
        CheckCancelled, SubmitCheckReply, SubmitCheckRequest, SubmitChecks, SubmitEntry,
    },
    prompt::{Prompt, PromptConfigure, PromptConfigureError, PromptSourceAdoption},
    prompt_sources::{
        PromptRegistryReady, PromptSetting, PromptSources, registry_ready_key, sha256_version,
        source_callback, targets,
    },
    tool_registry::{ToolConcurrency, ToolContribution, ToolHandler, ToolRegistry},
};
use dim_agent_runtime::{
    AgentError, BRANCH_GROUP, BranchLifecycle, BranchOpening, BranchPhase, ConfigureOutcome, Names,
    PromptSourceTarget, SESSION_GROUP, SessionLifecycle, SessionLoader, SessionScope, line_owner,
};
use dim_agent_types::*;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub const LIST: &str = "dim/skills/list";
pub const INSTRUCTIONS_SOURCE: &str = "dim/skills/instructions";

type View = Result<Arc<SkillView>, SkillsError>;

const RETRY_START: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(60);

fn retry_delays(_missing: &[Missing]) -> (Duration, Duration) {
    #[cfg(feature = "testing")]
    if let Some(delays) = super::testing::retry_delays(_missing) {
        return delays;
    }
    (RETRY_START, RETRY_MAX)
}

fn log_missing(logged: &mut BTreeMap<String, MissingReason>, missing: &[Missing]) {
    logged.retain(|name, _| missing.iter().any(|missing| &missing.name == name));
    for missing in missing {
        if logged.insert(missing.name.clone(), missing.reason) != Some(missing.reason) {
            tracing::error!(
                skill = ?missing.name,
                error = %missing.error,
                "Skill content is unavailable",
            );
        }
    }
}

fn view_version(view: &View) -> String {
    match view {
        Ok(view) => view.version.clone(),
        Err(error) => format!("unavailable:{}", sha256_version(&error.to_string())),
    }
}

fn is_empty_selection(selection: Option<&[String]>) -> bool {
    selection.is_some_and(<[String]>::is_empty)
}

fn offers(selection: Option<&[String]>, name: &str) -> bool {
    selection.is_none_or(|selection| selection.iter().any(|selected| selected == name))
}

pub(crate) enum SkillLookup {
    Found(Arc<SkillDefinition>),
    NotOffered,
    Disabled,
    Unknown,
}

fn project(view: View, selection: Option<&[String]>) -> View {
    let Some(selection) = selection else {
        return view;
    };
    let view = view?;
    let skills = view
        .skills
        .iter()
        .filter(|(name, _)| selection.iter().any(|selected| selected == *name))
        .map(|(name, skill)| (name.clone(), skill.clone()))
        .collect();
    Ok(Arc::new(SkillView::from_contributions(
        skills,
        view.disabled.clone(),
    )))
}

pub(crate) struct SessionSkills {
    current: Mutex<View>,
    pub(crate) instructions: Arc<str>,
    factory_instructions: Option<Arc<str>>,
    registry: Weak<ToolRegistry>,
    changed: watch::Sender<()>,
}
impl SessionSkills {
    fn new(
        view: View,
        instructions: Arc<str>,
        factory_instructions: Option<Arc<str>>,
        registry: Weak<ToolRegistry>,
    ) -> Self {
        Self {
            current: Mutex::new(view),
            instructions,
            factory_instructions,
            registry,
            changed: watch::Sender::new(()),
        }
    }

    pub(crate) fn resolve_instructions_from(&self, text: Option<&String>) -> Option<String> {
        if let Some(factory) = &self.factory_instructions {
            return Some(factory.to_string());
        }
        Some(
            text.cloned()
                .unwrap_or_else(|| super::INSTRUCTIONS.to_owned()),
        )
    }
    fn current(&self) -> View {
        self.current.lock().unwrap().clone()
    }
    pub(crate) fn find(
        &self,
        selection: Option<&[String]>,
        name: &str,
    ) -> std::result::Result<SkillLookup, SkillsError> {
        if is_empty_selection(selection) || !offers(selection, name) {
            return Ok(SkillLookup::NotOffered);
        }
        let view = self.current()?;
        Ok(match view.skills.get(name) {
            Some(skill) => SkillLookup::Found(skill.clone()),
            None if view.disabled.contains(name) => SkillLookup::Disabled,
            None => SkillLookup::Unknown,
        })
    }
    fn list(&self, selection: Option<&[String]>) -> Result<Vec<SkillSummary>, SkillsError> {
        if is_empty_selection(selection) {
            return Ok(Vec::new());
        }
        Ok(self
            .current()?
            .skills
            .values()
            .filter(|skill| offers(selection, &skill.name))
            .map(|skill| SkillSummary {
                id: skill.id.clone(),
                name: skill.name.clone(),
                description: skill.description.clone(),
                user_invocable: skill.user_invocable,
            })
            .collect())
    }
    pub(crate) fn list_entry(
        &self,
        selection: Option<&[String]>,
        scope: PromptScope,
    ) -> Option<PromptEntry> {
        if is_empty_selection(selection) {
            return None;
        }
        let list = match project(self.current(), selection) {
            Ok(view) => view.list.clone(),
            Err(error) => Some(crate::context_block::text(&format!(
                "Skills unavailable: {error}"
            ))),
        };
        list.map(|body| PromptEntry {
            source: LIST.into(),
            version: sha256_version(&body),
            body,
            scope,
            delivery: PromptDelivery::State,
            order: 300,
        })
    }
    pub(crate) fn instructions_entry(
        &self,
        selection: Option<&[String]>,
        scope: PromptScope,
    ) -> Option<PromptEntry> {
        if is_empty_selection(selection) {
            return None;
        }
        Some(PromptEntry {
            source: INSTRUCTIONS_SOURCE.into(),
            version: sha256_version(&self.instructions),
            body: self.instructions.to_string(),
            scope,
            delivery: PromptDelivery::System,
            order: 30,
        })
    }
    fn replace(&self, view: View) {
        let mut current = self.current.lock().unwrap();
        if view_version(&current) != view_version(&view) {
            *current = view;
            drop(current);
            self.changed.send_replace(());
            #[cfg(feature = "testing")]
            super::testing::view_replaced();
        }
    }
}

impl LoadPrompt for SessionSkills {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            let registry = self
                .registry
                .upgrade()
                .ok_or_else(|| HostError::failed("skills unloading"))?;
            let (selection, _) = crate::host_config::committed_skills(&registry)
                .map_err(|error| HostError::failed(error.to_string()))?;
            Ok(if target.source == INSTRUCTIONS_SOURCE {
                self.instructions_entry(selection.as_deref(), target.scope)
            } else {
                self.list_entry(selection.as_deref(), target.scope)
            })
        })
    }
}

pub struct SkillsPlugin {
    session: InstanceId,
    catalog: Key<super::SkillsManagement>,
    config: Key<SessionScope>,
    loader: Key<SessionLoader>,
    lifecycle: Key<SessionLifecycle>,
    prompts: Key<PromptSources>,
    registry: Key<PromptRegistryReady>,
    tools: Key<ToolRegistry>,
    checks: Key<SubmitChecks>,
    skills: Key<SessionSkills>,
    settings: Option<Key<crate::prompt_settings::PromptSettings>>,
}
impl SkillsPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        let session = names.instance(SESSION_GROUP)?;
        Ok(Self {
            session,
            catalog: management_key(),
            config: names.key()?,
            loader: names.key()?,
            lifecycle: names.key()?,
            prompts: names.key()?,
            registry: registry_ready_key(session),
            tools: names.key()?,
            checks: names.key()?,
            skills: Key::of().instance(session),
            settings: names
                .registered::<crate::prompt_settings::PromptSettings>()
                .then(|| names.key::<crate::prompt_settings::PromptSettings>())
                .transpose()?,
        })
    }
}
impl DynPlugin for SkillsPlugin {
    fn name(&self) -> &str {
        "Skills"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.catalog.erase(),
            self.config.erase(),
            self.loader.erase(),
            self.lifecycle.erase(),
            self.prompts.erase(),
            self.registry.erase(),
            self.tools.erase(),
            self.checks.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let catalog = ctx.require_at(&self.catalog)?;
            let scope = ctx.require_at(&self.config)?;
            let config = Arc::new(
                scope
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let loader = ctx.require_at(&self.loader)?;
            let session = ctx.require_at(&self.lifecycle)?;
            let prompts = ctx.require_at(&self.prompts)?;
            let tools = ctx.require_at(&self.tools)?;
            let cwd = PathBuf::from(&config.cwd);
            let lifecycle = ctx.cancellation_token();
            let (wake, mut changes) = watch::channel(());
            ctx.listen::<CatalogChanged>()
                .name(super::catalog_changes())
                .on(move |_, _| {
                    wake.send_replace(());
                    async { Ok(None) }
                })?;
            let contents = Arc::new(tokio::sync::Mutex::new(super::content::Contents::new(
                ctx.clone(),
                self.session,
                loader.clone(),
            )));
            let tasks = TaskTracker::new();
            let cleanup = contents.clone();
            let joined = tasks.clone();
            ctx.effect(move || async move {
                joined.close();
                joined.wait().await;
                Ok(cleanup.lock().await.close().await?)
            })?;
            let initial = tasks
                .spawn({
                    let (contents, catalog, cwd, stopped) = (
                        contents.clone(),
                        catalog.clone(),
                        cwd.clone(),
                        lifecycle.clone(),
                    );
                    async move {
                        #[cfg(feature = "testing")]
                        super::testing::update_started(&cwd);
                        let view = catalog.first_view(Some(&cwd)).await;
                        contents.lock().await.update(view, &stopped).await
                    }
                })
                .await?;
            let factory = ctx
                .get_at(&super::config_key(self.session))
                .and_then(|config| config.instructions.clone());
            let instructions: Arc<str> = match &factory {
                Some(text) => text.clone(),
                None => match PromptSetting::Skills
                    .read(
                        ctx,
                        self.settings.as_ref(),
                        ctx.cancellation_token().child_token(),
                    )
                    .await
                {
                    Ok(Some(text)) => Arc::from(text),
                    Ok(None) => super::INSTRUCTIONS.into(),
                    Err(error) => {
                        tracing::warn!(%error, "skills instructions setting was not read");
                        super::INSTRUCTIONS.into()
                    }
                },
            };
            let mut logged: BTreeMap<String, MissingReason> = BTreeMap::new();
            let (initial_view, initial_missing) = match initial {
                Ok(update) => {
                    log_missing(&mut logged, &update.missing);
                    (Ok(update.view), update.missing)
                }
                Err(error) => (Err(error), Vec::new()),
            };
            let skills = Arc::new(SessionSkills::new(
                initial_view,
                instructions,
                factory,
                Arc::downgrade(&tools),
            ));
            for source in [INSTRUCTIONS_SOURCE, LIST] {
                prompts.register(
                    ctx,
                    source.into(),
                    source_callback(&prompts, skills.clone()),
                )?;
            }
            let owner = skills.clone();
            let stopped = lifecycle.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = stopped.cancelled() => return,
                    published = session.activated() => if !published { return },
                }
                let mut retry = (!initial_missing.is_empty()).then(tokio::time::Instant::now);
                let mut retries = 0u32;
                loop {
                    #[cfg(feature = "testing")]
                    super::testing::loop_waiting(&cwd, retry.is_some());
                    let retry_at = retry;
                    tokio::select! {
                        biased;
                        _ = stopped.cancelled() => return,
                        _ = session.closing() => return,
                        changed = changes.changed() => {
                            if changed.is_err() { return }
                            retries = 0;
                        }
                        _ = async {
                            tokio::time::sleep_until(retry_at.expect("guarded by retry_at.is_some()"))
                                .await;
                        }, if retry_at.is_some() => {}
                    }
                    let query = async {
                        #[cfg(feature = "testing")]
                        super::testing::update_started(&cwd);
                        catalog.query(Some(&cwd)).await
                    };
                    tokio::pin!(query);
                    let view = tokio::select! {
                        biased;
                        _ = stopped.cancelled() => return,
                        _ = session.closing() => return,
                        view = &mut query => view,
                    };
                    let cancel = stopped.child_token();
                    let update = async { contents.lock().await.update(view, &cancel).await };
                    tokio::pin!(update);
                    let update = tokio::select! {
                        biased;
                        _ = session.closing() => {
                            cancel.cancel();
                            let _ = update.await;
                            return;
                        }
                        update = &mut update => update,
                    };
                    let missing = match update {
                        Ok(update) => {
                            owner.replace(Ok(update.view));
                            update.missing
                        }
                        Err(error) => {
                            owner.replace(Err(error));
                            logged.clear();
                            retry = None;
                            retries = 0;
                            continue;
                        }
                    };
                    log_missing(&mut logged, &missing);
                    let (start, max) = retry_delays(&missing);
                    let delay = start.saturating_mul(1u32 << retries.min(10)).min(max);
                    retry = (!missing.is_empty()).then(|| tokio::time::Instant::now() + delay);
                    retries = if missing.is_empty() { 0 } else { retries + 1 };
                }
            });
            ToolRegistry::register_contribution(
                &tools,
                ctx,
                ToolContribution {
                    definition: skill_definition(),
                    handler: Arc::new(SkillTool {
                        skills: skills.clone(),
                        stopped: lifecycle.clone(),
                        scope: scope.clone(),
                        registry: Arc::downgrade(&tools),
                    }),
                },
            )?;
            let checks = ctx.require_at(&self.checks)?;
            let check = Arc::new(SkillSubmitCheck {
                skills: skills.clone(),
                stopped: lifecycle,
                scope,
                registry: Arc::downgrade(&tools),
            });
            checks.register(ctx, "skills".to_owned(), move |request, cancelled| {
                let check = check.clone();
                Box::pin(async move { check.check(request, cancelled).await })
            })?;
            #[cfg(feature = "testing")]
            crate::prompt::testing::read_checked(
                &ctx.require_at(&self.config)?.session_id(),
                "skills-provider",
            )
            .await;
            ctx.provide_at(self.skills.clone(), skills)?;
            Ok(Effect::Done)
        })
    }
}
fn skill_definition() -> ToolDefinition {
    ToolDefinition {
        risk: Some("session".into()),
        ..crate::tool_registry::definition(
            "skill",
            "Load and apply a named skill's full SKILL.md instructions. When the user's request matches an available skill, calling this tool is a BLOCKING REQUIREMENT. A request matches a skill when the user names the skill or the request clearly aligns with the skill name or description. Invoke this tool BEFORE generating any response about the task.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "skill_name": {
                        "type": "string",
                        "description": "Skill name to load from the listed skills catalog"
                    }
                },
                "required": ["skill_name"]
            }),
        )
    }
}

fn skill_text(skill: &SkillDefinition) -> String {
    let mut parts = vec![
        format!("Skill: {}", skill.name),
        format!("Description: {}", skill.description),
        format!("File: {}", skill.file_path.display()),
    ];
    if !skill.allowed_tools.is_empty() {
        parts.push(format!("Allowed tools: {}", skill.allowed_tools.join(", ")));
    }
    parts.extend(["".into(), "Instructions:".into(), skill.body.clone()]);
    parts.join("\n")
}

struct SkillSubmitCheck {
    skills: Arc<SessionSkills>,
    stopped: CancellationToken,
    scope: Arc<SessionScope>,
    registry: Weak<ToolRegistry>,
}
impl SkillSubmitCheck {
    fn selection(
        &self,
        request: &SubmitCheckRequest,
    ) -> std::result::Result<Option<Arc<[String]>>, HostError> {
        if request.mode != InputMode::Queue
            && let Ok(branch) = line_owner::<SkillsBranch>(&self.scope, &request.branch_id)
        {
            return branch
                .active_selection()
                .map(|(skills, _)| skills)
                .map_err(|error| HostError::Cancelled(error.to_string()));
        }
        let registry = self
            .registry
            .upgrade()
            .ok_or_else(|| HostError::Cancelled("skills unloading".into()))?;
        crate::host_config::committed_skills(&registry)
            .map(|(skills, _)| skills)
            .map_err(HostError::from_agent)
    }

    async fn check(
        &self,
        request: SubmitCheckRequest,
        cancelled: CheckCancelled,
    ) -> std::result::Result<SubmitCheckReply, HostError> {
        let cancel = cancelled.token();
        let interrupted = || HostError::Cancelled("the entry's call was interrupted".into());
        if cancel.is_cancelled() {
            return Err(interrupted());
        }
        let nothing = SubmitCheckReply::Proceed {
            blocks: Vec::new(),
            warnings: Vec::new(),
        };
        if request.entry == SubmitEntry::Branch {
            return Ok(nothing);
        }
        let Some(user) = request.user.as_ref() else {
            return Ok(nothing);
        };
        let names = referenced(&user.content);
        if names.is_empty() {
            return Ok(nothing);
        }
        if self.stopped.is_cancelled() {
            return Ok(nothing);
        }
        let selection = self.selection(&request)?;
        let already: std::collections::BTreeSet<String> = user
            .content
            .iter()
            .enumerate()
            .filter_map(|(index, block)| skill_block_name(index, block).map(str::to_owned))
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        let mut blocks = Vec::new();
        for name in names {
            if cancel.is_cancelled() {
                return Err(interrupted());
            }
            if !seen.insert(name.clone()) || already.contains(&crate::context_block::attr(&name)) {
                continue;
            }
            let skill = match self.skills.find(selection.as_deref(), &name) {
                Ok(SkillLookup::Found(skill)) => skill,
                _ => continue,
            };
            if !skill.user_invocable {
                continue;
            }
            blocks.push(crate::context_block::element(
                "dim-skill",
                &[("name", skill.name.as_str())],
                &skill_text(&skill),
            ));
        }
        Ok(SubmitCheckReply::Proceed {
            blocks,
            warnings: Vec::new(),
        })
    }
}

fn runtime_block(index: usize, block: &ContentBlock) -> bool {
    if index == 0 {
        return false;
    }
    let ContentBlock::Text { text } = block else {
        return false;
    };
    text.starts_with("<dim-")
}

fn skill_block_name(index: usize, block: &ContentBlock) -> Option<&str> {
    if index == 0 {
        return None;
    }
    let ContentBlock::Text { text } = block else {
        return None;
    };
    let rest = text.strip_prefix("<dim-skill name=\"")?;
    let name = rest.split('"').next()?;
    (!name.is_empty()).then_some(name)
}

pub(crate) type SelectionStamp = (Option<String>, crate::host_config::HostSkillsStamp);

type ActiveSelection = (Option<Arc<[String]>>, SelectionStamp);

pub(crate) struct PromotedSkillsCheck {
    branch: Arc<SkillsBranch>,
    skills: Option<Arc<[String]>>,
    stamp: SelectionStamp,
}

impl PromotedSkillsCheck {
    pub(crate) fn verify(
        self,
        ctx: &Ctx,
        key: &Key<SkillsBranch>,
    ) -> dim_agent_runtime::Result<()> {
        let branch = ctx
            .get_at(key)
            .ok_or_else(|| AgentError::Reloading("skills".into()))?;
        if !Arc::ptr_eq(&self.branch, &branch) {
            return Err(AgentError::Reloading("skills".into()));
        }
        let (skills, stamp) = branch
            .active_selection()
            .map_err(|_| AgentError::Reloading("skills".into()))?;
        let same_turn = self.stamp.0.is_some() && self.stamp.0 == stamp.0;
        if !((self.skills.is_none() && skills.is_none())
            || (self.skills == skills && (same_turn || self.stamp.1 == stamp.1)))
        {
            return Err(AgentError::InputBlocked(
                "Active skills changed during submit checks; retry".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) fn prepare_promoted_skills(
    ctx: &Ctx,
    key: &Key<SkillsBranch>,
    user: &mut UserInput,
) -> dim_agent_runtime::Result<Option<PromotedSkillsCheck>> {
    let has_blocks = user
        .content
        .iter()
        .enumerate()
        .any(|(index, block)| skill_block_name(index, block).is_some());
    if !has_blocks && referenced(&user.content).is_empty() {
        return Ok(None);
    }
    let branch = ctx
        .get_at(key)
        .ok_or_else(|| AgentError::Reloading("skills".into()))?;
    let (skills, stamp) = branch
        .active_selection()
        .map_err(|_| AgentError::Reloading("skills".into()))?;
    if let Some(selection) = skills.as_deref() {
        let mut index = 0;
        user.content.retain(|block| {
            let keep = skill_block_name(index, block).is_none_or(|name| {
                selection
                    .iter()
                    .any(|selected| crate::context_block::attr(selected) == name)
            });
            index += 1;
            keep
        });
    }
    Ok(Some(PromotedSkillsCheck {
        branch,
        skills,
        stamp,
    }))
}

fn referenced(content: &[ContentBlock]) -> Vec<String> {
    let mut names = Vec::new();
    for (index, block) in content.iter().enumerate() {
        if runtime_block(index, block) {
            continue;
        }
        let ContentBlock::Text { text } = block else {
            continue;
        };
        references(text, &mut names);
    }
    names
}

fn references(text: &str, names: &mut Vec<String>) {
    let mut found: Vec<(usize, &str)> = dim_agent_types::skill_token::tokens(text)
        .map(|token| (token.start, token.name))
        .collect();
    let mut from = 0;
    while let Some(at) = text[from..].find("$skill:") {
        let start = from + at;
        let after = start + "$skill:".len();
        let rest = text[after..].trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if end > 0 {
            found.push((start, &rest[..end]));
        }
        from = after + (text[after..].len() - rest.len()) + end;
    }
    found.sort_by_key(|(start, _)| *start);
    names.extend(found.into_iter().map(|(_, name)| name.to_owned()));
}

struct SkillTool {
    skills: Arc<SessionSkills>,
    stopped: CancellationToken,
    scope: Arc<SessionScope>,
    registry: Weak<ToolRegistry>,
}
impl ToolHandler for SkillTool {
    fn concurrency(&self, _: &ToolCall) -> ToolConcurrency {
        ToolConcurrency::Concurrent
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("skill load cancelled".into()));
            }
            let Some(name) = call.input.get("skill_name").and_then(|name| name.as_str()) else {
                return Ok(ToolResult::error(
                    "Invalid input: skill_name must be a string",
                ));
            };
            if self.stopped.is_cancelled() {
                return Err(HostError::Cancelled("skills reloading".into()));
            }
            let selection = match line_owner::<Prompt>(&self.scope, &context.branch_id) {
                Ok(prompt) => crate::prompt::skill_selection_for_turn(&prompt, &context.turn_id),
                Err(_) => {
                    let registry = self
                        .registry
                        .upgrade()
                        .ok_or_else(|| HostError::Cancelled("skills unloading".into()))?;
                    crate::host_config::committed_skills(&registry)
                        .map_err(HostError::from_agent)?
                        .0
                }
            };
            let skill = match self.skills.find(selection.as_deref(), name) {
                Ok(SkillLookup::Found(skill)) => skill,
                Ok(SkillLookup::NotOffered) => {
                    return Ok(failure(format!(
                        "Skill {name} is not offered by this Session"
                    )));
                }
                Ok(SkillLookup::Disabled) => {
                    return Ok(failure(format!("Skill is disabled: {name}")));
                }
                Ok(SkillLookup::Unknown) => return Ok(failure(unknown_skill(name))),
                Err(error) => return Ok(failure(format!("Skills unavailable: {error}"))),
            };
            if !skill.model_invocable {
                return Ok(failure(format!(
                    "Skill {name} is operator-only: ask the operator to invoke it with /skill:{name}"
                )));
            }
            let content = skill_text(&skill);
            let structured = serde_json::json!({
                "success": true,
                "name": skill.name,
                "description": skill.description,
                "allowedTools": skill.allowed_tools,
                "filePath": skill.file_path.to_string_lossy(),
            });
            Ok(ToolResult {
                structured_content: structured.as_object().cloned(),
                ..ToolResult::text(content)
            })
        })
    }
}

fn failure(message: String) -> ToolResult {
    let structured = serde_json::json!({ "success": false, "error": message });
    ToolResult {
        structured_content: structured.as_object().cloned(),
        ..ToolResult::error(message)
    }
}

fn unknown_skill(name: &str) -> String {
    format!("Unknown skill: {name}. Run /reload-skills and retry.")
}

pub struct SkillsBranch {
    skills: Arc<SessionSkills>,
    prompt: Weak<Prompt>,
    registry: Weak<ToolRegistry>,
}
impl SkillsBranch {
    fn active_selection(&self) -> Result<ActiveSelection, SkillsFaceError> {
        let prompt = self.prompt.upgrade().ok_or(SkillsFaceError::Closed)?;
        let pinned = crate::prompt::pinned_turn_skills(&prompt);
        let registry = self.registry.upgrade().ok_or(SkillsFaceError::Closed)?;
        let (committed, host) =
            crate::host_config::committed_skills(&registry).map_err(|error| match error {
                AgentError::Closed(_) | AgentError::Reloading(_) => SkillsFaceError::Closed,
                error => SkillsFaceError::SkillsUnavailable {
                    message: error.to_string(),
                },
            })?;
        Ok(match pinned {
            Some((turn, skills)) => (skills, (Some(turn), host)),
            None => (committed, (None, host)),
        })
    }
}
#[rutis::service]
impl SkillsBranch {
    pub fn list(&self) -> Result<Vec<SkillSummary>, SkillsFaceError> {
        let (selection, _) = self.active_selection()?;
        Ok(self.skills.list(selection.as_deref())?)
    }
}

async fn clear_stale_instructions(
    prompt: &Prompt,
    cancel: &CancellationToken,
) -> dim_agent_runtime::Result<()> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled("skill instructions opening".into()));
    }
    if !crate::prompt::skill_selection_empty(prompt) {
        return Ok(());
    }
    crate::prompt::initial_completion(prompt).await?;
    let sources: Vec<PromptSourceAdoption> = crate::prompt::snapshot(prompt)
        .entries
        .keys()
        .filter(|(source, _)| source == INSTRUCTIONS_SOURCE)
        .map(|(source, scope)| PromptSourceAdoption {
            target: PromptSourceTarget {
                source: source.clone(),
                scope: scope.clone(),
            },
            entry: None,
            version: None,
        })
        .collect();
    if sources.is_empty() {
        return Ok(());
    }
    let request = PromptConfigure {
        model: None,
        sources,
        reload: Vec::new(),
    };
    tokio::select! {
        _ = cancel.cancelled() => Err(AgentError::Cancelled("skill instructions opening".into())),
        result = crate::prompt::configure_with(prompt, request, false) => match result {
            Ok(ConfigureOutcome::Adopted | ConfigureOutcome::Unchanged) => Ok(()),
            Ok(ConfigureOutcome::Superseded) => {
                Err(AgentError::Cancelled("stale skill instructions superseded".into()))
            }
            Err(PromptConfigureError::Closed { message }) => Err(AgentError::Closed(message)),
            Err(PromptConfigureError::Reloading { message }) => Err(AgentError::Reloading(message)),
            Err(PromptConfigureError::Cancelled { message }) => Err(AgentError::Cancelled(message)),
            Err(PromptConfigureError::InvalidInput { message }) => {
                Err(AgentError::InvalidInput(message))
            }
            Err(error) => Err(AgentError::fault(
                "SkillsBranch",
                format!("stale skill instructions were not cleared: {error}"),
            )),
        },
    }
}

pub struct SkillsBranchPlugin {
    skills: Key<SessionSkills>,
    phase: Key<BranchLifecycle>,
    opening: Key<BranchOpening>,
    configure: Key<Prompt>,
    branch: Key<SkillsBranch>,
    registry: Key<ToolRegistry>,
}
impl SkillsBranchPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            skills: Key::of().instance(names.instance(SESSION_GROUP)?),
            phase: names.key()?,
            opening: Key::of().instance(names.instance(BRANCH_GROUP)?),
            configure: names.key()?,
            branch: names.key()?,
            registry: names.key()?,
        })
    }
}
impl DynPlugin for SkillsBranchPlugin {
    fn name(&self) -> &str {
        "SkillsBranch"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.skills.erase(),
            self.phase.erase(),
            self.opening.erase(),
            self.configure.erase(),
            self.registry.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let skills = ctx.require_at(&self.skills)?;
            let phase = ctx.require_at(&self.phase)?;
            let opening = ctx.require_at(&self.opening)?;
            let configure = ctx.require_at(&self.configure)?;
            let registry = ctx.require_at(&self.registry)?;
            let lifecycle = ctx.cancellation_token();
            if phase.phase() == BranchPhase::Loading {
                let prompt = configure.clone();
                let cancel = lifecycle.clone();
                opening.admit_with(Box::new(move |_| {
                    Box::pin(async move { clear_stale_instructions(&prompt, &cancel).await })
                }))?;
            }
            let mut changed = skills.changed.subscribe();
            changed.mark_unchanged();
            let tasks = TaskTracker::new();
            let configuring = configure.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = lifecycle.cancelled() => return,
                    active = phase.activated() => if !active { return },
                }
                loop {
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        _ = phase.closing() => return,
                        result = changed.changed() => if result.is_err() { return },
                    }
                    let request = PromptConfigure {
                        model: None,
                        sources: Vec::new(),
                        reload: targets([LIST]),
                    };
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        result = configuring.configure(request) => if let Err(error) = result {
                            tracing::warn!(%error, "Skill list was not adopted");
                        },
                    }
                }
            });
            ctx.effect(move || async move {
                tasks.close();
                tasks.wait().await;
                Ok(())
            })?;
            ctx.provide_at(
                self.branch.clone(),
                Arc::new(SkillsBranch {
                    skills,
                    prompt: Arc::downgrade(&configure),
                    registry: Arc::downgrade(&registry),
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
