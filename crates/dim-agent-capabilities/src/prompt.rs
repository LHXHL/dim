mod recovery;
#[cfg(feature = "testing")]
pub mod testing;

use crate::{
    context_block,
    context_preparation::{ConfigurationPublisher, ToolSetAdoption},
    host_config::{HostAdoption, InstructionGate, InstructionSource, TurnPin},
    prompt_guide::{GuideComposeRequest, GuideEntries},
    prompt_sources::{InstructionLoad, InstructionStamp, PromptLoadError, PromptSources},
    prompt_state::PromptSnapshot,
};
use dim_agent_runtime::*;
use dim_agent_types::*;
use futures_util::FutureExt;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

type Key = (String, PromptScope);

pub(crate) fn branch_entry<'a>(
    prompts: &'a PromptSnapshot,
    source: &str,
) -> Option<&'a PromptEntry> {
    prompts.entries.get(&(
        source.to_owned(),
        PromptScope::Branch {
            timeline: ROOT_BRANCH_ID.into(),
        },
    ))
}

#[derive(Clone)]
pub(crate) struct TurnDelivery {
    pub turn_id: String,
    pub request_id: String,
}

#[derive(Clone, Debug)]
pub(crate) enum LoadedValue {
    Plain(Option<PromptEntry>),
    Instruction(Option<InstructionLoad>),
}

type LoadedPrompts = Vec<(PromptSourceTarget, LoadedValue)>;

#[derive(Default, Clone, Copy)]
struct SourceMeta {
    next_seq: u64,
    settled_seq: u64,
}

fn is_root_branch_scope(scope: &PromptScope) -> bool {
    matches!(scope, PromptScope::Branch { timeline } if timeline == ROOT_BRANCH_ID)
}

fn push_entry_change(
    entries: &BTreeMap<Key, PromptEntry>,
    changes: &mut Vec<PromptChange>,
    source: String,
    scope: PromptScope,
    value: Option<PromptEntry>,
) {
    let key = (source.clone(), scope.clone());
    match value {
        Some(entry) if entries.get(&key) != Some(&entry) => {
            changes.push(PromptChange::Set { entry });
        }
        None if entries.contains_key(&key) => {
            changes.push(PromptChange::Revoke { source, scope });
        }
        _ => {}
    }
}

fn push_revoke_all(
    entries: &BTreeMap<Key, PromptEntry>,
    changes: &mut Vec<PromptChange>,
    source_name: &str,
) {
    for (source, scope) in entries.keys() {
        if source == source_name {
            changes.push(PromptChange::Revoke {
                source: source.clone(),
                scope: scope.clone(),
            });
        }
    }
}

fn map_load_error(
    target: &PromptSourceTarget,
    cancel: &CancellationToken,
    error: PromptLoadError,
) -> Option<PromptConfigureError> {
    match error {
        PromptLoadError::Cancelled { .. } | PromptLoadError::Closed { .. }
            if cancel.is_cancelled() =>
        {
            None
        }
        PromptLoadError::Closed { message } => Some(PromptConfigureError::Closed { message }),
        other => Some(PromptConfigureError::SourceFailed {
            message: format!("prompt source {} failed: {other}", target.source),
        }),
    }
}

fn validate_entry(target: &PromptSourceTarget, entry: &PromptEntry) -> Result<()> {
    if entry.source != target.source || entry.scope != target.scope {
        return Err(AgentError::InvalidInput(format!(
            "prompt source {} returned a different identity",
            target.source
        )));
    }
    if entry.delivery == PromptDelivery::System
        && !matches!(entry.scope, PromptScope::Branch { .. })
    {
        return Err(AgentError::InvalidInput(
            "system prompts require branch scope".into(),
        ));
    }
    Ok(())
}

fn context_rules(before: &PromptSnapshot, changes: &[PromptChange]) -> Vec<InputBlock> {
    context_changes(before, changes, false)
}

pub async fn migrate_prompt_references(timeline: Arc<Timeline>) -> Result<bool> {
    recovery::migrate(&timeline).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolAdoptOutcome {
    Adopted { sequence: u64 },
    Unchanged,
    Superseded,
}

enum Adoption {
    Event(Arc<AgentEvent>),
    Open {
        event: Arc<AgentEvent>,
        snapshot: Box<PromptSnapshot>,
        reply: oneshot::Sender<Result<()>>,
    },
    Guide,
    Tools {
        tools: ToolSetAdoption,
        host: Option<HostAdoption>,
        delivery: Option<TurnDelivery>,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<ToolAdoptOutcome>>,
    },
    Instructions {
        host: HostAdoption,
        delivery: Option<TurnDelivery>,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<ToolAdoptOutcome>>,
    },
}

struct Pending {
    update: ConfigureUpdate,
    given: BTreeMap<Key, LoadedValue>,
    versions: BTreeMap<Key, u64>,
    cancel: CancellationToken,
    started: bool,
    loaded: Option<std::result::Result<LoadedPrompts, PromptConfigureError>>,
    waiting_through: Option<u64>,
    reply: Vec<oneshot::Sender<std::result::Result<ConfigureOutcome, PromptConfigureError>>>,
}

#[derive(Default)]
struct PromptState {
    closed: bool,
    owners: BTreeMap<Key, String>,
    configuration_owner: Option<String>,
    adopted_versions: BTreeMap<Key, u64>,
    pending: BTreeMap<String, Pending>,
    instructions: [SourceMeta; 2],
    turn_pin: Option<(String, TurnPin)>,
}

pub struct Prompt {
    sources: Arc<PromptSources>,
    publisher: Arc<ConfigurationPublisher>,
    timeline: Arc<Timeline>,
    dispatcher: Arc<Dispatcher>,
    scope: Arc<dim_agent_runtime::SessionScope>,
    lifecycle: CancellationToken,
    branch_phase: Arc<BranchLifecycle>,
    opening: Arc<BranchOpening>,
    opened: tokio::sync::watch::Sender<Option<Result<()>>>,
    guide: Arc<GuideEntries>,
    ctx: Ctx,
    tasks: TaskTracker,
    state: Mutex<PromptState>,
    snapshot: Arc<StateCell<PromptSnapshot>>,
    projection: Mutex<recovery::Projection>,
    pending_settled: tokio::sync::watch::Sender<u64>,
    adoption: tokio::sync::mpsc::UnboundedSender<Adoption>,
    this: std::sync::OnceLock<std::sync::Weak<Self>>,
}

impl Prompt {
    fn validate_update(update: &ConfigureUpdate) -> Result<()> {
        let mut seen = BTreeSet::new();
        for target in &update.sources {
            if !seen.insert((target.source.clone(), target.scope.clone())) {
                return Err(AgentError::InvalidInput(format!(
                    "duplicate prompt target: {}",
                    target.source
                )));
            }
        }
        Ok(())
    }

    fn supersede(state: &mut PromptState, id: &str) {
        if state
            .pending
            .get(id)
            .is_some_and(|pending| pending.waiting_through.is_some())
        {
            return;
        }
        if let Some(pending) = state.pending.get(id) {
            pending.cancel.cancel();
            state.owners.retain(|_, owner| owner != id);
            if state.configuration_owner.as_deref() == Some(id) {
                state.configuration_owner = None;
            }
        }
    }

    fn ensure_open(&self) -> std::result::Result<(), PromptConfigureError> {
        let state = self.state.lock().unwrap();
        self.ensure_open_locked(&state)
    }

    fn check_open_locked(&self, state: &PromptState) -> Result<()> {
        if let Some(fault) = self.scope.failure() {
            return Err(AgentError::from(fault));
        }
        if self.branch_phase.phase() >= BranchPhase::Closing {
            return Err(AgentError::Closed("Prompt".into()));
        }
        if self.lifecycle.is_cancelled() {
            return Err(AgentError::Reloading(CAPABILITY_RELOADING.into()));
        }
        if state.closed {
            return Err(AgentError::Closed("Prompt".into()));
        }
        Ok(())
    }

    fn ensure_open_locked(
        &self,
        state: &PromptState,
    ) -> std::result::Result<(), PromptConfigureError> {
        self.check_open_locked(state)
            .map_err(PromptConfigureError::from)
    }

    fn instruction_admitted_locked(
        state: &PromptState,
        source: InstructionSource,
        gate_mode: InstructionMode,
    ) -> bool {
        let Some((_, pin)) = state.turn_pin else {
            return true;
        };
        pin.mode(source) == InstructionMode::Auto && gate_mode == InstructionMode::Auto
    }

    fn admit_instruction_read(
        &self,
        source: InstructionSource,
        root_branch_scope: bool,
        skip_off: bool,
    ) -> Result<Option<(InstructionGate, u64, bool)>> {
        let gate = crate::prompt_sources::instruction_gate(&self.sources, source)?;
        if skip_off && gate.mode == InstructionMode::Off {
            return Ok(None);
        }
        let mut state = self.state.lock().unwrap();
        if state.closed || !Self::instruction_admitted_locked(&state, source, gate.mode) {
            return Ok(None);
        }
        let dedupe_with_project = state
            .turn_pin
            .as_ref()
            .map_or(!gate.project_off, |(_, pin)| {
                pin.mode(InstructionSource::Project) == InstructionMode::Auto
            });
        let start_seq = if root_branch_scope {
            let meta = &mut state.instructions[source.index()];
            meta.next_seq += 1;
            meta.next_seq
        } else {
            0
        };
        Ok(Some((gate, start_seq, dedupe_with_project)))
    }

    fn validate_instruction_stamp_locked(
        state: &PromptState,
        stamp: &InstructionStamp,
        root_branch_scope: bool,
    ) -> bool {
        if stamp.gate.mode == InstructionMode::Auto && stamp.gate.off_token.is_cancelled() {
            return false;
        }
        if !Self::instruction_admitted_locked(state, stamp.source, stamp.gate.mode) {
            return false;
        }
        !root_branch_scope
            || stamp.start_seq >= state.instructions[stamp.source.index()].settled_seq
    }

    fn write_checked_instructions(
        &self,
        drafts: Vec<EventDraft>,
        accepted_stamps: &[(InstructionStamp, bool)],
        retry_stale: &mut bool,
        before: impl FnOnce(&PromptState) -> Result<()>,
        after: impl FnOnce(&mut PromptState, &[Arc<AgentEvent>]),
    ) -> Result<Vec<Arc<AgentEvent>>> {
        let mut state = self.state.lock().unwrap();
        before(&state)?;
        let _order = accepted_stamps
            .first()
            .map(|(stamp, _)| stamp.gate.order.read().unwrap());
        if !accepted_stamps.iter().all(|(stamp, root_scope)| {
            Self::validate_instruction_stamp_locked(&state, stamp, *root_scope)
        }) {
            *retry_stale = true;
            return Err(AgentError::Cancelled("instruction stamp expired".into()));
        }
        let events = self.write(drafts)?;
        drop(_order);
        after(&mut state, &events);
        Ok(events)
    }

    fn collect_loaded_changes(
        current: &PromptSnapshot,
        state: &PromptState,
        loaded: &[(PromptSourceTarget, LoadedValue)],
        skip_system: bool,
    ) -> (Vec<PromptChange>, Vec<(InstructionStamp, bool)>) {
        let system = |entry: Option<&PromptEntry>| {
            entry.is_some_and(|entry| entry.delivery == PromptDelivery::System)
        };
        let mut changes = Vec::new();
        let mut accepted = Vec::new();
        for (target, value) in loaded {
            match value {
                LoadedValue::Plain(value) => {
                    let old = current
                        .entries
                        .get(&(target.source.clone(), target.scope.clone()));
                    if skip_system && (system(old) || system(value.as_ref())) {
                        continue;
                    }
                    push_entry_change(
                        &current.entries,
                        &mut changes,
                        target.source.clone(),
                        target.scope.clone(),
                        value.clone(),
                    );
                }
                LoadedValue::Instruction(None) => {}
                LoadedValue::Instruction(Some(InstructionLoad { entry, stamp })) => {
                    let root_scope = is_root_branch_scope(&target.scope);
                    if !Self::validate_instruction_stamp_locked(state, stamp, root_scope) {
                        continue;
                    }
                    if stamp.gate.mode == InstructionMode::Off && root_scope {
                        push_revoke_all(&current.entries, &mut changes, stamp.source.name());
                    } else {
                        push_entry_change(
                            &current.entries,
                            &mut changes,
                            target.source.clone(),
                            target.scope.clone(),
                            entry.clone(),
                        );
                    }
                    accepted.push((stamp.clone(), root_scope));
                }
            }
        }
        (changes, accepted)
    }

    fn record_instruction_stamps(&self, accepted: &[(InstructionStamp, bool)]) {
        if accepted.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        for (stamp, root_scope) in accepted {
            if *root_scope && Self::validate_instruction_stamp_locked(&state, stamp, true) {
                state.instructions[stamp.source.index()].settled_seq = stamp.start_seq;
            }
        }
    }

    fn register(
        &self,
        id: String,
        update: ConfigureUpdate,
        given: BTreeMap<Key, LoadedValue>,
        versions: BTreeMap<Key, u64>,
        reply: Option<oneshot::Sender<std::result::Result<ConfigureOutcome, PromptConfigureError>>>,
    ) -> Result<()> {
        Self::validate_update(&update)?;
        let mut state = self.state.lock().unwrap();
        self.check_open_locked(&state)?;
        if state.pending.contains_key(&id) {
            return Err(AgentError::InvalidInput(
                "prompt operation is already registered".into(),
            ));
        }
        state.pending.insert(
            id,
            Pending {
                update,
                given,
                versions,
                cancel: self.lifecycle.child_token(),
                started: false,
                loaded: None,
                waiting_through: None,
                reply: reply.into_iter().collect(),
            },
        );
        Ok(())
    }

    fn finish(
        &self,
        id: &str,
        result: std::result::Result<ConfigureOutcome, PromptConfigureError>,
    ) {
        let mut state = self.state.lock().unwrap();
        if let Some(pending) = state.pending.remove(id) {
            if matches!(
                result,
                Ok(ConfigureOutcome::Adopted | ConfigureOutcome::Unchanged)
            ) {
                for (key, version) in &pending.versions {
                    let slot = state
                        .adopted_versions
                        .entry(key.clone())
                        .or_insert(*version);
                    if *version > *slot {
                        *slot = *version;
                    }
                }
            }
            state.owners.retain(|_, owner| owner != id);
            if state.configuration_owner.as_deref() == Some(id) {
                state.configuration_owner = None;
            }
            self.pending_settled.send_modify(|version| *version += 1);
            for reply in pending.reply {
                let _ = reply.send(result.clone());
            }
        }
    }

    async fn load(
        &self,
        update: &ConfigureUpdate,
        mut given: BTreeMap<Key, LoadedValue>,
        cancel: CancellationToken,
    ) -> std::result::Result<LoadedPrompts, PromptConfigureError> {
        let mut loaded = Vec::with_capacity(update.sources.len());
        for target in &update.sources {
            if cancel.is_cancelled() {
                return Ok(loaded);
            }
            if let Some(value) = given.remove(&(target.source.clone(), target.scope.clone())) {
                loaded.push((target.clone(), value));
                continue;
            }
            #[cfg(feature = "testing")]
            if target.source == crate::prompt_sources::USER_INSTRUCTIONS {
                test_pause(self, "load-user").await;
            }
            let span = tracing::info_span!(
                "prompt.load",
                session_id = %self.branch_phase.identity().session_id,
                branch_id = %self.branch_phase.identity().branch_id,
                prompt_source = %target.source,
                prompt_scope = match target.scope {
                    PromptScope::Branch { .. } => "branch",
                    PromptScope::Turn { .. } => "turn",
                    PromptScope::Task { .. } => "task",
                },
                prompt_version = tracing::field::Empty,
                outcome = tracing::field::Empty,
            );
            let defect = |panic| {
                span.record("outcome", "defect");
                PromptConfigureError::from(self.report_panic(panic))
            };
            let result: std::result::Result<LoadedValue, PromptLoadError> =
                if crate::prompt_sources::has_builtin_instructions(&self.sources)
                    && let Some(source) = InstructionSource::from_name(&target.source)
                {
                    let Some((gate, start_seq, dedupe_with_project)) = self
                        .admit_instruction_read(source, is_root_branch_scope(&target.scope), false)
                        .map_err(|error| {
                            span.record("outcome", "interrupted");
                            PromptConfigureError::from(error)
                        })?
                    else {
                        span.record("outcome", "returned");
                        loaded.push((target.clone(), LoadedValue::Instruction(None)));
                        continue;
                    };
                    AssertUnwindSafe(crate::prompt_sources::load_instruction(
                        &self.sources,
                        target.clone(),
                        source,
                        gate,
                        start_seq,
                        dedupe_with_project,
                        cancel.clone(),
                    ))
                    .catch_unwind()
                    .await
                    .map_err(defect)?
                    .map(LoadedValue::Instruction)
                } else {
                    let future = catch_unwind(AssertUnwindSafe(|| {
                        self.sources
                            .load(target.clone(), crate::host::cancelled_on(&cancel))
                    }))
                    .map_err(defect)?;
                    AssertUnwindSafe(future)
                        .catch_unwind()
                        .await
                        .map_err(defect)?
                        .map(LoadedValue::Plain)
                };
            span.record(
                "outcome",
                match &result {
                    Ok(_) if !cancel.is_cancelled() => "returned",
                    Ok(_)
                    | Err(PromptLoadError::Cancelled { .. } | PromptLoadError::Closed { .. }) => {
                        "interrupted"
                    }
                    Err(_) => "failure",
                },
            );
            let value = match result {
                Ok(value) => value,
                Err(error) => match map_load_error(target, &cancel, error) {
                    Some(error) => return Err(error),
                    None => return Ok(loaded),
                },
            };
            let entry = match &value {
                LoadedValue::Plain(entry) => entry.as_ref(),
                LoadedValue::Instruction(loaded) => loaded.as_ref().and_then(|v| v.entry.as_ref()),
            };
            if let Some(entry) = entry {
                span.record("prompt_version", entry.version.as_str());
                validate_entry(target, entry).map_err(PromptConfigureError::from)?;
            }
            loaded.push((target.clone(), value));
        }
        Ok(loaded)
    }

    fn report_panic(&self, panic: Box<dyn std::any::Any + Send>) -> AgentError {
        let error = AgentError::fault("Prompt", panic_message(panic));
        self.scope.report_fault(error.clone().into());
        error
    }

    fn start(self: &Arc<Self>, id: &str) -> Result<()> {
        let (update, cancel, given) = {
            let mut state = self.state.lock().unwrap();
            let Some(pending) = state.pending.get(id) else {
                return Ok(());
            };
            let update = pending.update.clone();
            let versions = pending.versions.clone();
            let cancel = pending.cancel.clone();
            let stale = versions.iter().any(|(key, version)| {
                state
                    .adopted_versions
                    .get(key)
                    .is_some_and(|&adopted| adopted > *version)
                    || state.owners.get(key).is_some_and(|owner| {
                        owner != id
                            && state.pending.get(owner).is_some_and(|current| {
                                !current.cancel.is_cancelled()
                                    && current
                                        .versions
                                        .get(key)
                                        .is_some_and(|&current_version| current_version > *version)
                            })
                    })
            });
            if stale {
                cancel.cancel();
            } else {
                let coalesced = (update.model.is_none()
                    && !versions.is_empty()
                    && update.sources.len() == versions.len())
                .then(|| {
                    state.owners.values().find_map(|owner| {
                        (owner != id
                            && state.pending.get(owner).is_some_and(|current| {
                                !current.cancel.is_cancelled()
                                    && current.update.model.is_none()
                                    && current.update.sources.len() == current.versions.len()
                                    && current.versions == versions
                            }))
                        .then(|| owner.clone())
                    })
                });
                if let Some(Some(owner_id)) = coalesced {
                    if let Some(mut duplicate) = state.pending.remove(id)
                        && let Some(current) = state.pending.get_mut(&owner_id)
                    {
                        current.reply.append(&mut duplicate.reply);
                    }
                    return Ok(());
                }
                let mut replaced = BTreeSet::new();
                for target in &update.sources {
                    if let Some(previous) = state
                        .owners
                        .get(&(target.source.clone(), target.scope.clone()))
                    {
                        replaced.insert(previous.clone());
                    }
                }
                if update.model.is_some()
                    && let Some(previous) = &state.configuration_owner
                {
                    replaced.insert(previous.clone());
                }
                for previous in replaced {
                    Self::supersede(&mut state, &previous);
                }
                for target in &update.sources {
                    state
                        .owners
                        .insert((target.source.clone(), target.scope.clone()), id.to_owned());
                }
                if update.model.is_some() {
                    state.configuration_owner = Some(id.to_owned());
                }
            }
            let pending = state.pending.get_mut(id).unwrap();
            if std::mem::replace(&mut pending.started, true) {
                return Err(AgentError::fault(
                    "Prompt",
                    "configure request consumed twice",
                ));
            }
            (update, cancel, std::mem::take(&mut pending.given))
        };
        let owner = self.clone();
        let id = id.to_owned();
        self.tasks.spawn(async move {
            let result = if cancel.is_cancelled() {
                Err(PromptConfigureError::Cancelled {
                    message: "prompt load".into(),
                })
            } else {
                owner.load(&update, given, cancel.clone()).await
            };
            {
                let mut state = owner.state.lock().unwrap();
                let Some(pending) = state.pending.get_mut(&id) else {
                    return;
                };
                pending.loaded = Some(result);
            }
            if let Err(error) = owner.timeline.append(
                EventKind::PromptConfigureResult(PromptConfigureControlData {
                    operation_id: id.clone(),
                })
                .into(),
            ) {
                owner.finish(&id, Err(PromptConfigureError::from(error)));
            }
        });
        Ok(())
    }

    async fn publish_tools(
        &self,
        tools: ToolSetAdoption,
        host: Option<HostAdoption>,
        delivery: Option<TurnDelivery>,
        cancel: &CancellationToken,
    ) -> Result<ToolAdoptOutcome> {
        if cancel.is_cancelled() {
            return Ok(ToolAdoptOutcome::Superseded);
        }
        let through = self.timeline.sequence();
        self.advance(through).await?;
        let (changes, model) = if let Some(host) = &host {
            let config = &host.config;
            let split_root = host.split_creation
                && recovery::root_uses_creation_profile(&self.timeline, through, config).await?;
            let current = self.projection.lock().unwrap();
            let mut changes = host
                .snapshot
                .changes(config, &current.snapshot, split_root)?;
            let model = current
                .configuration
                .is_none()
                .then(|| config.model.clone());
            if crate::prompt_sources::has_builtin_instructions(&self.sources) {
                for source in InstructionSource::ALL {
                    if host.pin.mode(source) == InstructionMode::Off {
                        push_revoke_all(&current.snapshot.entries, &mut changes, source.name());
                    }
                }
            }
            (changes, model)
        } else {
            (Vec::new(), None)
        };
        let published = self
            .adopt(
                changes,
                model,
                Some(tools),
                delivery.as_ref(),
                context_rules,
                |mut drafts| {
                    if let Some(host) = &host {
                        drafts.push(host.mount.draft());
                    }
                    if cancel.is_cancelled() {
                        Err(AgentError::Cancelled("tool adoption superseded".into()))
                    } else {
                        self.write(drafts)
                    }
                },
            )
            .await;
        match published {
            Ok(Some(sequence)) => Ok(ToolAdoptOutcome::Adopted { sequence }),
            Ok(None) => Ok(ToolAdoptOutcome::Unchanged),
            Err(AgentError::Cancelled(_)) => Ok(ToolAdoptOutcome::Superseded),
            Err(error) => Err(error),
        }
    }

    async fn publish_instructions(
        &self,
        host: HostAdoption,
        delivery: Option<TurnDelivery>,
        cancel: &CancellationToken,
    ) -> Result<ToolAdoptOutcome> {
        if cancel.is_cancelled() {
            return Ok(ToolAdoptOutcome::Superseded);
        }
        let through = self.timeline.sequence();
        self.advance(through).await?;
        let changes = {
            let current = self.projection.lock().unwrap();
            let mut changes = Vec::new();
            if crate::prompt_sources::has_builtin_instructions(&self.sources) {
                for source in InstructionSource::ALL {
                    if host.pin.mode(source) == InstructionMode::Off {
                        push_revoke_all(&current.snapshot.entries, &mut changes, source.name());
                    }
                }
            }
            changes
        };
        let published = self
            .adopt(
                changes,
                None,
                None,
                delivery.as_ref(),
                context_rules,
                |drafts| {
                    if cancel.is_cancelled() {
                        Err(AgentError::Cancelled(
                            "instruction adoption superseded".into(),
                        ))
                    } else {
                        self.write(drafts)
                    }
                },
            )
            .await;
        match published {
            Ok(Some(sequence)) => Ok(ToolAdoptOutcome::Adopted { sequence }),
            Ok(None) => Ok(ToolAdoptOutcome::Unchanged),
            Err(AgentError::Cancelled(_)) => Ok(ToolAdoptOutcome::Superseded),
            Err(error) => Err(error),
        }
    }

    fn guide_baseline(&self) -> SystemPrompt {
        self.guide.compose(GuideComposeRequest {
            branch: self.branch_phase.identity().branch_id,
            base: None,
        })
    }

    fn listen_guide(self: &Arc<Self>, composed: SystemPrompt) {
        let branch_id = self.branch_phase.identity().branch_id;
        let branch_phase = self.branch_phase.clone();
        let owner = self.clone();
        self.tasks.spawn(async move {
            let seen = Arc::new(Mutex::new(composed));
            let moving = owner.clone();
            let delivery = move |system: SystemPrompt| -> BoxFuture<
                'static,
                std::result::Result<(), crate::prompt_guide::GuideObserveError>,
            > {
                let owner = moving.clone();
                let seen = seen.clone();
                Box::pin(async move {
                    if owner.branch_phase.phase() >= BranchPhase::Closing {
                        return Ok(());
                    }
                    {
                        let mut seen = seen.lock().unwrap();
                        if *seen == system {
                            return Ok(());
                        }
                        *seen = system;
                    }
                    let _ = owner.adoption.send(Adoption::Guide);
                    Ok(())
                })
            };
            let listening = owner.guide.observe(
                &owner.ctx,
                GuideComposeRequest {
                    branch: branch_id,
                    base: None,
                },
                delivery,
            );
            tokio::select! {
                biased;
                _ = branch_phase.closing() => {}
                _ = owner.lifecycle.cancelled() => {}
                result = listening => {
                    if let Err(error) = result {
                        tracing::debug!(%error, "the guide listener ended");
                    }
                }
            }
        });
    }

    async fn adopt_guide(&self) -> Result<()> {
        if self.projection.lock().unwrap().configuration.is_none() {
            return Ok(());
        }
        AssertUnwindSafe(async {
            self.advance(self.timeline.sequence()).await?;
            let (snapshot, configuration) = {
                let projection = self.projection.lock().unwrap();
                (
                    projection.snapshot.clone(),
                    projection.configuration.clone(),
                )
            };
            self.publisher
                .adopt_guide(&snapshot, configuration.as_ref())
                .await?;
            self.advance(self.timeline.sequence()).await.map(|_| ())
        })
        .catch_unwind()
        .await
        .unwrap_or_else(|panic| Err(AgentError::fault("Prompt", panic_message(panic))))
    }

    fn schedule_adoption(self: &Arc<Self>, event: Arc<AgentEvent>) -> Result<()> {
        match self.adoption.send(Adoption::Event(event)) {
            Ok(()) => Ok(()),
            Err(_) if self.lifecycle.is_cancelled() => Ok(()),
            Err(_) => Err(AgentError::Closed("Prompt".into())),
        }
    }

    async fn consume_result(&self, id: &str) -> Result<()> {
        let (update, loaded, valid) = {
            let mut state = self.state.lock().unwrap();
            let Some(pending) = state.pending.get_mut(id) else {
                return Ok(());
            };
            let (update, cancelled, loaded) = {
                let update = pending.update.clone();
                let cancelled = pending.cancel.is_cancelled();
                let loaded = pending.loaded.take().ok_or_else(|| {
                    AgentError::fault(
                        "Prompt",
                        "configure result consumed before loading completed",
                    )
                })?;
                (update, cancelled, loaded)
            };
            let valid = !state.closed
                && !cancelled
                && update.sources.iter().all(|target| {
                    state
                        .owners
                        .get(&(target.source.clone(), target.scope.clone()))
                        .is_some_and(|owner| owner == id)
                })
                && (update.model.is_none() || state.configuration_owner.as_deref() == Some(id));
            (update, loaded, valid)
        };
        if !valid {
            self.finish(id, Ok(ConfigureOutcome::Superseded));
            return Ok(());
        }
        let loaded = match loaded {
            Ok(value) => value,
            Err(error) => {
                self.finish(id, Err(error));
                return Ok(());
            }
        };
        if loaded.len() != update.sources.len() {
            self.finish(id, Ok(ConfigureOutcome::Superseded));
            return Ok(());
        }
        if let Err(error) = self.advance(self.timeline.sequence()).await {
            self.finish(id, Err(PromptConfigureError::from(error.clone())));
            return Err(error);
        }
        let scopes: Vec<_> = update
            .sources
            .iter()
            .map(|target| target.scope.clone())
            .collect();
        self.ensure_scopes(&scopes, self.timeline.sequence())
            .await?;
        #[cfg(feature = "testing")]
        let mut retried = false;
        loop {
            let (changes, accepted_stamps) = {
                let projection = self.projection.lock().unwrap();
                let state = self.state.lock().unwrap();
                if update
                    .sources
                    .iter()
                    .any(|target| !projection.snapshot.active(&target.scope))
                {
                    drop(state);
                    drop(projection);
                    self.finish(id, Ok(ConfigureOutcome::Superseded));
                    return Ok(());
                }
                Self::collect_loaded_changes(&projection.snapshot, &state, &loaded, false)
            };
            #[cfg(feature = "testing")]
            if !retried {
                testing::read_checked(&self.branch_phase.identity().session_id, "r6-refresh").await;
            }
            let mut retry_stale = false;
            match self
                .adopt(
                    changes,
                    update.model.clone(),
                    None,
                    None,
                    context_rules,
                    |drafts| {
                        self.write_checked_instructions(
                            drafts,
                            &accepted_stamps,
                            &mut retry_stale,
                            |state| {
                                let pending_valid = !state.closed
                                    && state.pending.get(id).is_some_and(|pending| {
                                        !pending.cancel.is_cancelled()
                                            && pending.versions.iter().all(|(key, version)| {
                                                state
                                                    .adopted_versions
                                                    .get(key)
                                                    .is_none_or(|&adopted| *version >= adopted)
                                            })
                                    });
                                if pending_valid {
                                    Ok(())
                                } else {
                                    Err(AgentError::Cancelled("prompt adoption superseded".into()))
                                }
                            },
                            |state, events| {
                                state
                                    .pending
                                    .get_mut(id)
                                    .expect("valid pending adoption")
                                    .waiting_through = events
                                    .iter()
                                    .rev()
                                    .find(|event| !matches!(event.kind, EventKind::InputMessage(_)))
                                    .map(|event| event.sequence);
                            },
                        )
                    },
                )
                .await
            {
                Ok(sequence) => {
                    self.record_instruction_stamps(&accepted_stamps);
                    let outcome = match sequence {
                        Some(_) => ConfigureOutcome::Adopted,
                        None => ConfigureOutcome::Unchanged,
                    };
                    self.finish(id, Ok(outcome));
                    break;
                }
                Err(AgentError::Cancelled(_)) if retry_stale => {
                    #[cfg(feature = "testing")]
                    {
                        retried = true;
                    }
                    continue;
                }
                Err(AgentError::Cancelled(_)) => {
                    self.finish(id, Ok(ConfigureOutcome::Superseded));
                    break;
                }
                Err(error) => {
                    self.finish(id, Err(PromptConfigureError::from(error.clone())));
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn write(&self, drafts: Vec<EventDraft>) -> Result<Vec<Arc<AgentEvent>>> {
        if drafts.is_empty() {
            return Ok(Vec::new());
        }
        self.timeline.append_batch(drafts)
    }

    async fn adopt(
        &self,
        changes: Vec<PromptChange>,
        model: Option<ModelSelection>,
        tools: Option<ToolSetAdoption>,
        delivery: Option<&TurnDelivery>,
        inputs: impl FnOnce(&PromptSnapshot, &[PromptChange]) -> Vec<InputBlock> + Send,
        write: impl FnOnce(Vec<EventDraft>) -> Result<Vec<Arc<AgentEvent>>> + Send,
    ) -> Result<Option<u64>> {
        let sequence = {
            let projection = self.projection.lock().unwrap();
            self.publisher.publish(
                (&projection.snapshot, projection.configuration.as_ref()),
                changes,
                model,
                tools,
                delivery,
                inputs,
                write,
            )?
        };
        if let Some(sequence) = sequence {
            self.publisher.await_published(sequence).await?;
            self.advance(sequence).await?;
        }
        Ok(sequence)
    }

    async fn configure_inner(
        self: Arc<Self>,
        request: PromptConfigure,
    ) -> std::result::Result<ConfigureOutcome, PromptConfigureError> {
        self.ensure_open()?;
        let mut targets = Vec::with_capacity(request.sources.len() + request.reload.len());
        for source in &request.sources {
            if let Some(entry) = &source.entry {
                validate_entry(&source.target, entry).map_err(PromptConfigureError::from)?;
            }
            targets.push(source.target.clone());
        }
        targets.extend(request.reload);
        let update = ConfigureUpdate {
            sources: targets,
            model: request.model,
        };
        Self::validate_update(&update).map_err(PromptConfigureError::from)?;
        let mut given = BTreeMap::new();
        let mut versions = BTreeMap::new();
        for source in request.sources {
            let key = (source.target.source, source.target.scope);
            if let Some(version) = source.version {
                versions.insert(key.clone(), version);
            }
            given.insert(key, LoadedValue::Plain(source.entry));
        }
        if !versions.is_empty() {
            let coalesced = {
                let mut state = self.state.lock().unwrap();
                self.ensure_open_locked(&state)?;
                let stale = versions.iter().any(|(key, version)| {
                    state
                        .adopted_versions
                        .get(key)
                        .is_some_and(|&adopted| adopted > *version)
                        || state.pending.values().any(|pending| {
                            !pending.cancel.is_cancelled()
                                && pending
                                    .versions
                                    .get(key)
                                    .is_some_and(|&pending_version| pending_version > *version)
                        })
                });
                if stale {
                    return Ok(ConfigureOutcome::Superseded);
                }
                if update.model.is_none() && update.sources.len() == versions.len() {
                    state
                        .pending
                        .values_mut()
                        .find(|pending| {
                            !pending.cancel.is_cancelled()
                                && pending.update.model.is_none()
                                && pending.update.sources.len() == pending.versions.len()
                                && pending.versions == versions
                        })
                        .map(|pending| {
                            let (send, receive) = oneshot::channel();
                            pending.reply.push(send);
                            receive
                        })
                } else {
                    None
                }
            };
            if let Some(receive) = coalesced {
                return receive.await.map_err(|_| PromptConfigureError::Commit {
                    message: "configure operation ended without result".into(),
                })?;
            }
        }
        self.submit(update, given, versions).await
    }

    async fn submit(
        &self,
        update: ConfigureUpdate,
        given: BTreeMap<Key, LoadedValue>,
        versions: BTreeMap<Key, u64>,
    ) -> std::result::Result<ConfigureOutcome, PromptConfigureError> {
        let id = Uuid::new_v4().to_string();
        let (send, receive) = oneshot::channel();
        // The request is handled only after it is published, so registering
        // it first is enough; a failed write takes the registration back.
        self.register(id.clone(), update, given, versions, Some(send))
            .map_err(PromptConfigureError::from)?;
        if let Err(error) = self.timeline.append(
            EventKind::PromptConfigureRequest(PromptConfigureControlData {
                operation_id: id.clone(),
            })
            .into(),
        ) {
            self.state.lock().unwrap().pending.remove(&id);
            return Err(PromptConfigureError::from(error));
        }
        receive.await.map_err(|_| PromptConfigureError::Commit {
            message: "configure operation ended without result".into(),
        })?
    }
}

pub struct PromptPlugin {
    timeline: rutis::host::Key<Timeline>,
    dispatcher: rutis::host::Key<Dispatcher>,
    sources: rutis::host::Key<PromptSources>,
    publisher: rutis::host::Key<ConfigurationPublisher>,
    lifecycle: rutis::host::Key<BranchLifecycle>,
    scope: rutis::host::Key<dim_agent_runtime::SessionScope>,
    branch_phase: rutis::host::Key<BranchLifecycle>,
    opening: rutis::host::Key<BranchOpening>,
    guide: rutis::host::Key<GuideEntries>,
    state: rutis::host::Key<StateCell<PromptSnapshot>>,
    prompt: rutis::host::Key<Prompt>,
}
impl PromptPlugin {
    pub fn new(names: &Names<'_>) -> std::result::Result<Self, Error> {
        Ok(Self {
            timeline: names.key()?,
            dispatcher: names.key()?,
            sources: names.key()?,
            publisher: names.key()?,
            lifecycle: names.key()?,
            scope: names.key()?,
            branch_phase: names.key()?,
            opening: rutis::host::Key::of().instance(names.instance(BRANCH_GROUP)?),
            guide: names.key()?,
            state: names.state_cell()?,
            prompt: names.key()?,
        })
    }
}
impl DynPlugin for PromptPlugin {
    fn name(&self) -> &str {
        "Prompt"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.lifecycle.erase(),
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.sources.erase(),
            self.publisher.erase(),
            self.scope.erase(),
            self.branch_phase.erase(),
            self.opening.erase(),
            self.guide.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let sources = ctx.require_at(&self.sources)?;
            let publisher = ctx.require_at(&self.publisher)?;
            let _lifecycle = ctx.require_at(&self.lifecycle)?;
            let scope = ctx.require_at(&self.scope)?;
            let branch_phase = ctx.require_at(&self.branch_phase)?;
            let opening = ctx.require_at(&self.opening)?;
            let guide = ctx.require_at(&self.guide)?;
            if ctx.cancellation_token().is_cancelled() {
                return Ok(Effect::Done);
            }
            let (adoption, mut adoptions) = tokio::sync::mpsc::unbounded_channel();
            let state = Arc::new(StateCell::new(PromptSnapshot::default()));
            let service = Arc::new(Prompt {
                this: std::sync::OnceLock::new(),
                sources,
                publisher,
                timeline: timeline.clone(),
                dispatcher: dispatcher.clone(),
                scope,
                lifecycle: ctx.cancellation_token(),
                branch_phase,
                opening,
                opened: tokio::sync::watch::channel(None).0,
                guide,
                ctx: ctx.clone(),
                tasks: TaskTracker::new(),
                state: Mutex::new(PromptState::default()),
                snapshot: state.clone(),
                projection: Mutex::new(recovery::Projection::default()),
                pending_settled: tokio::sync::watch::channel(0).0,
                adoption,
            });

            let _ = service.this.set(std::sync::Arc::downgrade(&service));
            let owner = service.clone();
            ctx.effect(move || async move {
                owner.lifecycle.cancel();
                {
                    let mut state = owner.state.lock().unwrap();
                    state.closed = true;
                    for pending in state.pending.values() {
                        pending.cancel.cancel();
                    }
                }
                owner.tasks.close();
                owner.tasks.wait().await;
                let ids = owner
                    .state
                    .lock()
                    .unwrap()
                    .pending
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                let error = if owner.branch_phase.phase() >= BranchPhase::Closing {
                    PromptConfigureError::Closed {
                        message: "Prompt is closed".into(),
                    }
                } else {
                    PromptConfigureError::Reloading {
                        message: CAPABILITY_RELOADING.into(),
                    }
                };
                for id in ids {
                    owner.finish(&id, Err(error.clone()));
                }
                Ok(())
            })?;

            let gate = Arc::new(tokio::sync::Mutex::new(0u64));
            let mut projecting = gate.lock().await;
            let handler_gate = gate.clone();
            let prompt = service.clone();
            dispatcher.listen(
                ctx,
                "Prompt".to_owned(),
                vec![
                    "prompt/configure-request".to_owned(),
                    "prompt/configure-result".to_owned(),
                    "prompt/changed".to_owned(),
                    "context/configured".to_owned(),
                    "turn/start".to_owned(),
                    "turn/end".to_owned(),
                    "branch/start".to_owned(),
                    "branch/resume".to_owned(),
                    "context/scope".to_owned(),
                    "stop/interrupt".to_owned(),
                    recovery::KEY.to_owned(),
                ],
                Arc::new(move |event| {
                    let prompt = prompt.clone();
                    let gate = handler_gate.clone();
                    Box::pin(async move {
                        let result: std::result::Result<(), AgentError> = async move {
                            let projected_through = *gate.lock().await;
                            if event.sequence <= projected_through {
                                return Ok(());
                            }
                            {
                                let mut state = prompt.state.lock().unwrap();
                                match &event.kind {
                                    EventKind::TurnEnd(data)
                                        if state
                                            .turn_pin
                                            .as_ref()
                                            .is_some_and(|(id, _)| id == &data.turn_id) =>
                                    {
                                        state.turn_pin = None;
                                    }
                                    EventKind::BranchStart(_) => state.turn_pin = None,
                                    _ => {}
                                }
                                for pending in state.pending.values() {
                                    let sources = &pending.update.sources;
                                    let expired = sources.iter().any(|target| match &event.kind {
                                        EventKind::TurnEnd(data) => matches!(
                                            &target.scope,
                                            PromptScope::Turn { id, .. } if id == &data.turn_id
                                        ),
                                        EventKind::BranchStart(_) => {
                                            matches!(target.scope, PromptScope::Turn { .. })
                                        }
                                        EventKind::ContextScope(data)
                                            if data.status == ContextScopeStatus::Ended =>
                                        {
                                            target.scope == data.scope
                                        }
                                        _ => false,
                                    });
                                    let interrupted = matches!(
                                        &event.kind,
                                        EventKind::StopInterrupt(data)
                                            if data.scope == InterruptScope::Branch
                                    );
                                    if expired || interrupted {
                                        pending.cancel.cancel();
                                    }
                                }
                            }
                            let delivered = match &event.kind {
                                EventKind::PromptChanged(data) => {
                                    recovery::delivered(
                                        &prompt.timeline,
                                        &prompt.branch_phase.identity().branch_id,
                                        data,
                                        event.sequence,
                                    )
                                    .await?
                                }
                                _ => true,
                            };
                            let opening = {
                                let mut projection = prompt.projection.lock().unwrap();
                                if event.kind.key() == recovery::KEY {
                                    let EventKind::Extension(data) = &event.kind else {
                                        unreachable!("private recovery event")
                                    };
                                    if data
                                        .data()
                                        .get("schema")
                                        .and_then(serde_json::Value::as_str)
                                        != Some(recovery::SCHEMA)
                                    {
                                        return Err(AgentError::fault(
                                            "Prompt",
                                            "unsupported recovery schema",
                                        ));
                                    }
                                    projection.publish(&prompt, event.sequence);
                                } else {
                                    projection.step(
                                        &prompt,
                                        &event.id,
                                        event.sequence,
                                        &event.kind,
                                        delivered,
                                    )?;
                                }
                                if matches!(
                                    event.kind,
                                    EventKind::BranchStart(_) | EventKind::BranchResume(_)
                                ) {
                                    let (sequence, snapshot) =
                                        projection.opening.take().ok_or_else(|| {
                                            AgentError::fault("Prompt", "missing opening snapshot")
                                        })?;
                                    if sequence != event.sequence {
                                        return Err(AgentError::fault(
                                            "Prompt",
                                            "opening snapshot has advanced",
                                        ));
                                    }
                                    Some(snapshot)
                                } else {
                                    None
                                }
                            };
                            if let Some(snapshot) = opening {
                                let (reply, opened) = oneshot::channel();
                                prompt.opening.admit(Box::pin(async move {
                                    opened
                                        .await
                                        .map_err(|_| AgentError::Closed("Prompt".into()))?
                                }))?;
                                prompt
                                    .adoption
                                    .send(Adoption::Open {
                                        event: event.clone(),
                                        snapshot: Box::new(snapshot),
                                        reply,
                                    })
                                    .map_err(|_| AgentError::Closed("Prompt".into()))?;
                            } else if matches!(
                                event.kind,
                                EventKind::PromptConfigureRequest(_)
                                    | EventKind::PromptConfigureResult(_)
                            ) {
                                prompt.schedule_adoption(event)?;
                            }
                            Ok(())
                        }
                        .await;
                        result.map_err(Into::into)
                    })
                }),
            )?;
            let projected_through = timeline.sequence();
            #[cfg(feature = "testing")]
            testing::rebuild_stopped(
                &service.branch_phase.identity().session_id,
                &service.branch_phase.identity().branch_id,
            )
            .await;
            let projection = recovery::Projection::restore(&service, projected_through).await?;
            state.set(projection.snapshot.clone());
            *service.projection.lock().unwrap() = projection;
            *projecting = projected_through;
            drop(projecting);
            let owner = service.clone();
            service.tasks.spawn(async move {
                loop {
                    let item = tokio::select! {
                        biased;
                        _ = owner.lifecycle.cancelled() => break,
                        item = adoptions.recv() => item,
                    };
                    let result = match item {
                        None => break,
                        Some(Adoption::Event(event)) => AssertUnwindSafe(async {
                            match &event.kind {
                                EventKind::PromptConfigureRequest(data) => {
                                    owner.start(&data.operation_id)
                                }
                                EventKind::PromptConfigureResult(data) => {
                                    owner.consume_result(&data.operation_id).await
                                }
                                _ => unreachable!("only configure controls retain an event"),
                            }
                        })
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|panic| {
                            Err(AgentError::fault("Prompt", panic_message(panic)))
                        }),
                        Some(Adoption::Open {
                            event,
                            snapshot,
                            reply,
                        }) => {
                            let composed = owner.guide_baseline();
                            let mut result =
                                AssertUnwindSafe(async { owner.open(&event, *snapshot).await })
                                    .catch_unwind()
                                    .await
                                    .unwrap_or_else(|panic| {
                                        Err(AgentError::fault("Prompt", panic_message(panic)))
                                    });
                            if result.is_ok() {
                                owner.listen_guide(composed);
                                result = owner.adopt_guide().await;
                            }
                            owner.opened.send_replace(Some(result.clone()));
                            let _ = reply.send(result.clone());
                            result
                        }
                        Some(Adoption::Guide) => owner.adopt_guide().await,
                        Some(Adoption::Tools {
                            tools,
                            host,
                            delivery,
                            cancel,
                            reply,
                        }) => {
                            let result = AssertUnwindSafe(
                                owner.publish_tools(tools, host, delivery, &cancel),
                            )
                            .catch_unwind()
                            .await
                            .unwrap_or_else(|panic| {
                                Err(AgentError::fault("Prompt", panic_message(panic)))
                            });
                            let _ = reply.send(result.clone());
                            result.map(|_| ())
                        }
                        Some(Adoption::Instructions {
                            host,
                            delivery,
                            cancel,
                            reply,
                        }) => {
                            let result = AssertUnwindSafe(
                                owner.publish_instructions(host, delivery, &cancel),
                            )
                            .catch_unwind()
                            .await
                            .unwrap_or_else(|panic| {
                                Err(AgentError::fault("Prompt", panic_message(panic)))
                            });
                            let _ = reply.send(result.clone());
                            result.map(|_| ())
                        }
                    };
                    if let Err(error) = result
                        && !matches!(
                            error,
                            AgentError::Cancelled(_)
                                | AgentError::Closed(_)
                                | AgentError::InvalidInput(_)
                        )
                    {
                        owner.scope.report_fault(error.into());
                        break;
                    }
                }
            });

            ctx.provide_at(self.state.clone(), state)?;
            ctx.provide_at(
                rutis::host::Key::<Prompt>::of().instance(rutis::host::CtxHost::instance(ctx)),
                service.clone(),
            )?;
            ctx.provide_at::<Prompt>(self.prompt.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptConfigure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSelection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<PromptSourceAdoption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload: Vec<PromptSourceTarget>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptSourceAdoption {
    pub target: PromptSourceTarget,
    #[serde(default)]
    pub entry: Option<PromptEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PromptConfigureError {
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    SourceFailed { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    Reloading { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Commit { message: String },
}

impl From<AgentError> for PromptConfigureError {
    fn from(error: AgentError) -> Self {
        let message = error.to_string();
        match error {
            AgentError::InvalidInput(_) => Self::InvalidInput { message },
            AgentError::Closed(_) | AgentError::BranchEnded(_) => Self::Closed { message },
            AgentError::Reloading(_) => Self::Reloading { message },
            AgentError::Cancelled(_) => Self::Cancelled { message },
            _ => Self::Commit { message },
        }
    }
}

#[rutis::service]
impl Prompt {
    pub fn adopted_version(&self, target: PromptSourceTarget) -> Option<u64> {
        self.state
            .lock()
            .unwrap()
            .adopted_versions
            .get(&(target.source, target.scope))
            .copied()
    }

    pub async fn configure(
        &self,
        request: PromptConfigure,
    ) -> std::result::Result<ConfigureOutcome, PromptConfigureError> {
        let this = self
            .this
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| PromptConfigureError::Closed {
                message: "Prompt is closed".into(),
            })?;
        this.configure_inner(request).await
    }
}

impl Prompt {
    fn snapshot_inner(&self) -> crate::prompt_state::PromptSnapshot {
        self.snapshot.get()
    }

    async fn adopted_configuration_inner(&self) -> Result<(Option<ModelConfiguration>, u64)> {
        let captured = self.timeline.committed();
        #[cfg(feature = "testing")]
        testing::read_captured(
            &self.branch_phase.identity().session_id,
            &self.branch_phase.identity().branch_id,
        )
        .await;
        if self.branch_phase.phase() >= BranchPhase::Closing {
            return Err(AgentError::Cancelled("prompt adoption".into()));
        }
        #[cfg(feature = "testing")]
        testing::read_checked(
            &self.branch_phase.identity().session_id,
            &self.branch_phase.identity().branch_id,
        )
        .await;
        let through = self.advance_active(captured).await?;
        let projection = self.projection.lock().unwrap();
        let configuration = projection
            .configuration
            .as_ref()
            .map(|data| (*data.settings).clone());
        Ok((configuration, projection.source_through.max(through)))
    }

    async fn initial_completion_inner(&self) -> Result<()> {
        let mut opened = self.opened.subscribe();
        loop {
            if let Some(result) = opened.borrow_and_update().clone() {
                return result;
            }
            tokio::select! {
                _ = self.branch_phase.closing() => return Err(AgentError::Cancelled("initial prompt".into())),
                _ = self.lifecycle.cancelled() => return Err(AgentError::Closed("Prompt".into())),
                changed = opened.changed() => changed.map_err(|_| AgentError::Closed("Prompt".into()))?,
            }
        }
    }

    async fn open(&self, event: &AgentEvent, mut current: PromptSnapshot) -> Result<()> {
        let Some(initial) = self.sources.initial() else {
            return Ok(());
        };
        let new_session = matches!(
            &event.kind,
            EventKind::BranchStart(BranchStartData { parent: None, .. })
        );
        let adopt_initial =
            new_session || (current.configuration.is_none() && initial.model.is_some());
        let update = if adopt_initial {
            initial
        } else {
            ConfigureUpdate {
                sources: initial.sources.clone(),
                model: None,
            }
        };
        Self::validate_update(&update)?;
        let scopes: Vec<_> = update
            .sources
            .iter()
            .map(|target| target.scope.clone())
            .collect();
        self.opening_scopes(&mut current, &scopes, event.sequence)
            .await?;
        let cancel = self.lifecycle.child_token();
        let load = self.load(&update, BTreeMap::new(), cancel.clone());
        tokio::pin!(load);
        let loaded = tokio::select! {
            result = &mut load => result.map_err(|error| match error {
                PromptConfigureError::InvalidInput { message }
                | PromptConfigureError::SourceFailed { message } => {
                    AgentError::InvalidInput(message)
                }
                PromptConfigureError::Closed { message } => AgentError::Closed(message),
                PromptConfigureError::Reloading { message } => AgentError::Reloading(message),
                PromptConfigureError::Cancelled { message } => AgentError::Cancelled(message),
                PromptConfigureError::Commit { message } => AgentError::fault("Prompt", message),
            })?,
            _ = self.branch_phase.closing() => {
                cancel.cancel();
                let _ = load.await;
                return Err(AgentError::Cancelled("initial prompt".into()));
            }
        };
        if cancel.is_cancelled()
            || matches!(
                self.branch_phase.phase(),
                BranchPhase::Closing | BranchPhase::Closed
            )
        {
            return Err(AgentError::Cancelled("initial prompt".into()));
        }
        if update
            .sources
            .iter()
            .any(|target| !current.active(&target.scope))
        {
            return Err(AgentError::InvalidInput(
                "initial prompt contains an inactive scope".into(),
            ));
        }
        self.advance(self.timeline.sequence()).await?;
        self.ensure_scopes(&scopes, self.timeline.sequence())
            .await?;
        #[cfg(feature = "testing")]
        let mut retried = false;
        loop {
            let (changes, accepted_stamps) = {
                let projection = self.projection.lock().unwrap();
                let state = self.state.lock().unwrap();
                Self::collect_loaded_changes(&projection.snapshot, &state, &loaded, !adopt_initial)
            };
            #[cfg(feature = "testing")]
            if !retried {
                testing::read_checked(&self.branch_phase.identity().session_id, "open-publish")
                    .await;
            }
            let mut retry_stale = false;
            match self
                .adopt(
                    changes,
                    update.model.clone(),
                    None,
                    None,
                    context_rules,
                    |drafts| {
                        self.write_checked_instructions(
                            drafts,
                            &accepted_stamps,
                            &mut retry_stale,
                            |_| {
                                if cancel.is_cancelled()
                                    || matches!(
                                        self.branch_phase.phase(),
                                        BranchPhase::Closing | BranchPhase::Closed
                                    )
                                {
                                    Err(AgentError::Cancelled("initial prompt".into()))
                                } else {
                                    Ok(())
                                }
                            },
                            |_, _| {},
                        )
                    },
                )
                .await
            {
                Ok(_) => {
                    self.record_instruction_stamps(&accepted_stamps);
                    break;
                }
                Err(AgentError::Cancelled(_)) if retry_stale => {
                    #[cfg(feature = "testing")]
                    {
                        retried = true;
                    }
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

fn context_changes(
    before: &PromptSnapshot,
    adopted: &[PromptChange],
    ended: bool,
) -> Vec<InputBlock> {
    let mut targets = BTreeMap::new();
    for change in adopted {
        match change {
            PromptChange::Set { entry } => {
                targets.insert((&entry.source, &entry.scope), Some(entry));
            }
            PromptChange::Revoke { source, scope } => {
                targets.insert((source, scope), None);
            }
        }
    }
    let mut changes = Vec::new();
    for ((source, scope), new) in targets {
        let key = (source.clone(), scope.clone());
        let old = before
            .entries
            .get(&key)
            .filter(|entry| entry.delivery != PromptDelivery::System);
        let new = new.filter(|entry| entry.delivery != PromptDelivery::System);
        if old != new
            && let Some(entry) = new.or(old)
        {
            changes.push((entry, old.is_some(), new));
        }
    }
    changes.sort_by_key(|(entry, _, _)| (entry.order, &entry.source, &entry.scope));
    changes
        .into_iter()
        .map(|(entry, old, new)| context_input(entry, old, new, ended))
        .collect()
}

fn context_input(
    entry: &PromptEntry,
    old: bool,
    new: Option<&PromptEntry>,
    ended: bool,
) -> InputBlock {
    let (source, scope) = (&entry.source, &entry.scope);
    let key = format!(
        "{}:{source}:{}",
        if entry.delivery == PromptDelivery::State {
            "state"
        } else {
            "rule"
        },
        serde_json::to_string(scope).expect("prompt scope serializes")
    );
    match (entry.delivery, new) {
        (PromptDelivery::State, Some(new)) => context_block::raw(
            format!(
                "<dim-state source=\"{}\">{}</dim-state>",
                context_block::attr(source),
                new.body
            ),
            Some(key),
        ),
        (PromptDelivery::State, None) => context_block::retire(
            format!(
                "<dim-state source=\"{}\" cleared=\"true\"></dim-state>",
                context_block::attr(source)
            ),
            key,
        ),
        (_, Some(new)) => context_block::raw(
            rule_text(
                source,
                scope,
                if old { "replace" } else { "set" },
                &new.body,
            ),
            Some(key),
        ),
        (_, None) => {
            let scope_text = context_block::text(&scope_text(scope));
            let (op, body) = if ended {
                (
                    "expired",
                    format!(
                        "{scope_text} has ended, so this rule no longer applies there. Other scopes are unaffected."
                    ),
                )
            } else {
                (
                    "revoke",
                    format!(
                        "This rule no longer applies to {scope_text}. Other scopes are unaffected."
                    ),
                )
            };
            context_block::retire(rule_text(source, scope, op, &body), key)
        }
    }
}

fn rule_text(source: &str, scope: &PromptScope, op: &str, body: &str) -> String {
    context_block::element(
        "dim-rule",
        &[
            ("source", source),
            ("scope", &scope_text(scope)),
            ("op", op),
        ],
        body,
    )
}

fn scope_text(scope: &PromptScope) -> String {
    match scope {
        PromptScope::Branch { .. } => "branch".into(),
        PromptScope::Turn { id, .. } => format!("turn {id}"),
        PromptScope::Task { id, .. } => format!("task {id}"),
    }
}

pub(crate) fn pin_turn(prompt: &Prompt, turn_id: String, pin: TurnPin) {
    prompt.state.lock().unwrap().turn_pin = Some((turn_id, pin));
}

pub(crate) fn clear_turn_pin(prompt: &Prompt, turn_id: &str) {
    let mut state = prompt.state.lock().unwrap();
    if state.turn_pin.as_ref().is_some_and(|(id, _)| id == turn_id) {
        state.turn_pin = None;
    }
}

pub(crate) fn prepare_instruction_read(
    prompt: &Prompt,
    source: InstructionSource,
) -> Option<(InstructionGate, u64, bool)> {
    prompt
        .admit_instruction_read(source, true, true)
        .ok()
        .flatten()
}

pub(crate) fn settle_instruction_unchanged(prompt: &Prompt, loaded: InstructionLoad) {
    prompt.record_instruction_stamps(&[(loaded.stamp, true)]);
}

#[cfg(feature = "testing")]
pub(crate) async fn test_pause(prompt: &Prompt, name: &str) {
    let tag = format!("{name}:{}", prompt.timeline.branch_id());
    testing::read_checked(&prompt.branch_phase.identity().session_id, &tag).await;
}

pub(crate) async fn configure_periodic(
    prompt: &Prompt,
    changed: LoadedPrompts,
) -> std::result::Result<ConfigureOutcome, PromptConfigureError> {
    #[cfg(feature = "testing")]
    test_pause(prompt, "periodic-ready").await;
    let mut targets = Vec::with_capacity(changed.len());
    let mut given = BTreeMap::new();
    {
        let state = prompt.state.lock().unwrap();
        prompt.ensure_open_locked(&state)?;
        for (target, value) in changed {
            let key = (target.source.clone(), target.scope.clone());
            let entry = match &value {
                LoadedValue::Plain(entry) => entry.as_ref(),
                LoadedValue::Instruction(Some(loaded)) => {
                    if !Prompt::validate_instruction_stamp_locked(&state, &loaded.stamp, true) {
                        continue;
                    }
                    loaded.entry.as_ref()
                }
                LoadedValue::Instruction(None) => continue,
            };
            if let Some(entry) = entry {
                validate_entry(&target, entry).map_err(PromptConfigureError::from)?;
            }
            given.insert(key, value);
            targets.push(target);
        }
    }
    let outcome = if targets.is_empty() {
        Ok(ConfigureOutcome::Unchanged)
    } else {
        prompt
            .submit(
                ConfigureUpdate {
                    sources: targets,
                    model: None,
                },
                given,
                BTreeMap::new(),
            )
            .await
    };
    #[cfg(feature = "testing")]
    test_pause(prompt, "periodic-done").await;
    outcome
}

pub(crate) fn adopt_tools<'a>(
    prompt: &'a Prompt,
    tools: ToolSetAdoption,
    host: Option<HostAdoption>,
    delivery: Option<TurnDelivery>,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolAdoptOutcome>> + Send + 'a>> {
    Box::pin(async move {
        let (reply, result) = oneshot::channel();
        prompt
            .adoption
            .send(Adoption::Tools {
                tools,
                host,
                delivery,
                cancel,
                reply,
            })
            .map_err(|_| AgentError::Closed("Prompt".into()))?;
        result
            .await
            .map_err(|_| AgentError::Closed("Prompt".into()))?
    })
}

pub(crate) fn adopt_instructions<'a>(
    prompt: &'a Prompt,
    host: HostAdoption,
    delivery: Option<TurnDelivery>,
    cancel: CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ToolAdoptOutcome>> + Send + 'a>> {
    Box::pin(async move {
        let (reply, result) = oneshot::channel();
        prompt
            .adoption
            .send(Adoption::Instructions {
                host,
                delivery,
                cancel,
                reply,
            })
            .map_err(|_| AgentError::Closed("Prompt".into()))?;
        result
            .await
            .map_err(|_| AgentError::Closed("Prompt".into()))?
    })
}

pub async fn initial_completion(prompt: &Prompt) -> Result<()> {
    prompt.initial_completion_inner().await
}

pub fn snapshot(prompt: &Prompt) -> crate::prompt_state::PromptSnapshot {
    prompt.snapshot_inner()
}

pub async fn adopted_configuration(prompt: &Prompt) -> Result<(Option<ModelConfiguration>, u64)> {
    prompt.adopted_configuration_inner().await
}

pub async fn wait_pending(prompt: &Prompt, targets: &[PromptSourceTarget]) {
    let mut settled = prompt.pending_settled.subscribe();
    loop {
        let active = {
            let state = prompt.state.lock().unwrap();
            if state.closed {
                return;
            }
            let _ = settled.borrow_and_update();
            targets.iter().any(|target| {
                state
                    .owners
                    .get(&(target.source.clone(), target.scope.clone()))
                    .and_then(|owner| state.pending.get(owner))
                    .is_some_and(|pending| !pending.cancel.is_cancelled())
            })
        };
        if !active {
            return;
        }
        tokio::select! {
            biased;
            _ = prompt.branch_phase.closing() => return,
            _ = prompt.lifecycle.cancelled() => return,
            changed = settled.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}
