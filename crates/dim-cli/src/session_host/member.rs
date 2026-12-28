use std::collections::{HashMap, HashSet, VecDeque};

use super::*;
use crate::model::session::MemberContext;
use crate::model::view::{Earlier, MemberConversationState, MemberTarget, TaskKind};

pub(super) enum Notice {
    Event(Event),
    Progress(Progress),
    State(bool),
}

enum Pending {
    Attach(u64),
    History(u64),
    Detach(u64),
    Turn(u64),
    Methods(u64),
    Goal(u64),
    Tool(u64, String, String),
}
impl Pending {
    fn request(&self) -> u64 {
        match self {
            Self::Attach(request)
            | Self::History(request)
            | Self::Detach(request)
            | Self::Turn(request)
            | Self::Methods(request)
            | Self::Goal(request)
            | Self::Tool(request, ..) => *request,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum EarlierRead {
    #[default]
    None,
    Asked,
    Reading,
}

struct Observation {
    projection_id: u64,
    projection: Projection,
    state: MemberConversationState,
    model: Option<String>,
    attached: bool,
    closing: bool,
    pending: Option<Pending>,
    window: dim_client::window::Window,
    model_through: u64,
    earlier: EarlierRead,
    goal_available: bool,
    tool_available: bool,
    goal_stale: bool,
    context_available: bool,
    context_stale: bool,
    context_request: Option<u64>,
    context: Option<MemberContext>,
    cursor: u64,
    live: Vec<Notice>,
}

impl Observation {
    fn apply(&mut self, notice: Notice) {
        match notice {
            Notice::Event(event) => self.event(event, false),
            Notice::Progress(progress) => self.projection.progress(&progress),
            Notice::State(running) => self.projection.set_running(running),
        }
    }

    fn event(&mut self, event: Event, replayed: bool) {
        if let EventContent::Configuration(configuration) = &event.content
            && event.sequence > self.model_through
        {
            self.model_through = event.sequence;
            self.model = Some(format!(
                "{} / {}",
                configuration.provider_id, configuration.model_id
            ));
        }
        if event.sequence > self.cursor {
            self.cursor = event.sequence;
            self.goal_stale |= crate::model::goal::changed(&event.content);
            self.context_stale |= matches!(
                event.content,
                EventContent::ModelEnd(_)
                    | EventContent::Compaction(_)
                    | EventContent::CompactionSummary(_)
                    | EventContent::Configuration(_)
            );
            match replayed {
                true => self.projection.replay(DEFAULT_BRANCH_ID, &event),
                false => self.projection.apply(DEFAULT_BRANCH_ID, &event),
            }
        }
    }

    fn release(&mut self) {
        self.closing = true;
        self.context_request = None;
        self.context = None;
        self.projection = Projection::default();
        self.model = None;
        self.window = Default::default();
        self.live = Vec::new();
        self.earlier = EarlierRead::None;
    }
}

#[derive(Default)]
pub(super) struct Members {
    observations: HashMap<String, Observation>,
    pub(super) selected: Option<(u64, String, TaskTarget)>,
    pages: VecDeque<String>,
    unavailable: HashSet<String>,
    agents: Option<(u64, u64, Vec<String>)>,
    ignored: HashSet<u64>,
}

impl Members {
    pub(super) fn owns(&mut self, request_id: u64) -> bool {
        if self.ignored.remove(&request_id) {
            return false;
        }
        self.agents
            .as_ref()
            .is_some_and(|(id, _, _)| *id == request_id)
            || self.request(request_id).is_some()
    }

    fn request(&self, request_id: u64) -> Option<String> {
        self.observations.iter().find_map(|(id, observation)| {
            (observation.context_request == Some(request_id)
                || matches!(
                    observation.pending,
                    Some(
                        Pending::Attach(at)
                            | Pending::History(at)
                            | Pending::Detach(at)
                            | Pending::Turn(at)
                            | Pending::Methods(at)
                            | Pending::Goal(at)
                            | Pending::Tool(at, _, _)
                    ) if at == request_id
                ))
            .then(|| id.clone())
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentSummary {
    agent_id: String,
    name: String,
}

impl Worker {
    pub(super) fn member_projection(&mut self, session_id: &str) -> Option<&mut Projection> {
        self.members
            .observations
            .get_mut(session_id)
            .filter(|observation| {
                !observation.closing && observation.projection_id == self.projection_id
            })
            .map(|observation| &mut observation.projection)
    }

    pub(super) fn watch_member(&mut self, member: Option<(String, TaskTarget)>) {
        let selected = member.map(|(id, task)| (self.projection_id, id, task));
        if selected == self.members.selected {
            return;
        }
        if let Some((_, id, _)) = &selected {
            self.members.unavailable.remove(id);
            if let Some(observation) = self.members.observations.get_mut(id) {
                observation.context_request = None;
                observation.context = None;
                observation.context_stale = true;
            }
        }
        self.members.selected = selected;
        self.publish_member();
    }

    pub(super) fn release_members(&mut self) {
        self.members.selected = None;
        self.members.unavailable.clear();
        self.members.pages.clear();
        for observation in self.members.observations.values_mut() {
            observation.release();
        }
    }

    pub(super) fn observes_member(&self, session_id: &str) -> bool {
        self.members
            .observations
            .get(session_id)
            .is_some_and(|observation| !observation.closing)
    }

    pub(super) fn earlier_observation(&self) -> Earlier {
        let Some((_, id, _)) = &self.members.selected else {
            return Earlier::AtStart;
        };
        self.members
            .observations
            .get(id)
            .map_or(Earlier::AtStart, |observation| {
                if observation.earlier != EarlierRead::None {
                    Earlier::Reading
                } else if observation.window.before.is_some() {
                    Earlier::Unread
                } else {
                    Earlier::AtStart
                }
            })
    }

    fn needed_members(&self) -> HashSet<String> {
        let mut needed = HashSet::new();
        if self
            .task_history
            .get(DEFAULT_BRANCH_ID)
            .is_some_and(|branch| branch.done)
        {
            needed.extend(self.projection.unfinished_members().map(str::to_owned));
        } else {
            needed.extend(self.members.observations.keys().cloned());
        }
        if let Some((projection_id, id, _)) = &self.members.selected
            && *projection_id == self.projection_id
        {
            needed.insert(id.clone());
        }
        needed.retain(|id| !self.members.unavailable.contains(id));
        needed
    }

    fn active_member(&self, id: &str) -> bool {
        let Some((generation, selected, target)) = &self.members.selected else {
            return false;
        };
        *generation == self.projection_id
            && selected == id
            && self.projection.tasks().iter().any(|task| {
                let TaskKind::Member(MemberTarget::Session(session)) = &task.kind else {
                    return false;
                };
                session == id
                    && task.id == target.task_id
                    && task.branch_id == target.branch_id
                    && task.finished.is_none()
            })
    }

    pub(super) async fn poll_member(&mut self) -> crate::Result<()> {
        self.poll_agents().await?;
        let needed = self.needed_members();
        for (id, observation) in &mut self.members.observations {
            if !needed.contains(id) || observation.projection_id != self.projection_id {
                observation.release();
            }
        }
        for id in needed {
            if !self.members.observations.contains_key(&id) {
                self.members.observations.insert(
                    id.clone(),
                    Observation {
                        projection_id: self.projection_id,
                        projection: Projection::default(),
                        state: MemberConversationState::Loading,
                        model: None,
                        attached: false,
                        closing: false,
                        pending: None,
                        window: Default::default(),
                        model_through: 0,
                        earlier: EarlierRead::None,
                        goal_available: false,
                        tool_available: false,
                        goal_stale: false,
                        context_available: false,
                        context_stale: true,
                        context_request: None,
                        context: None,
                        cursor: 0,
                        live: Vec::new(),
                    },
                );
                self.member_changed(&id);
            }
        }
        let ids: Vec<String> = self.members.observations.keys().cloned().collect();
        for id in ids {
            let observation = &self.members.observations[&id];
            if !observation.closing
                && observation.state == MemberConversationState::Live
                && observation.context_available
                && observation.context_stale
                && observation.context_request.is_none()
                && self.active_member(&id)
            {
                let params = json!({"sessionId":id, "branchId":DEFAULT_BRANCH_ID});
                let request = self.client.send("session.context.usage", params).await?;
                let observation = self.members.observations.get_mut(&id).unwrap();
                observation.context_request = Some(request);
                observation.context_stale = false;
            }
            let observation = &self.members.observations[&id];
            if observation.pending.is_some() {
                continue;
            }
            let missing = (self
                .members
                .selected
                .as_ref()
                .is_some_and(|(_, selected, _)| selected == &id)
                && observation.state == MemberConversationState::Live
                && observation.tool_available)
                .then(|| observation.projection.missing_tool())
                .flatten();
            let method = if observation.closing && !observation.attached {
                self.members.observations.remove(&id);
                continue;
            } else if observation.closing {
                "session.detach"
            } else if !observation.attached {
                "session.attach"
            } else if observation.state == MemberConversationState::Live
                && observation.goal_available
                && observation.goal_stale
            {
                "session.goal.get"
            } else if missing.is_some() {
                "session.tool.get"
            } else {
                continue;
            };
            let mut params = json!({"sessionId":id});
            if method == "session.attach"
                && self
                    .client
                    .supports(&["session.history.display", "session.history.detail"])
            {
                params["display"] = json!(true);
            }
            if method == "session.goal.get" {
                params["branchId"] = json!(DEFAULT_BRANCH_ID);
            }
            if method == "session.tool.get" {
                let (request, call) = missing.as_ref().unwrap();
                params["branchId"] = json!(DEFAULT_BRANCH_ID);
                params["requestId"] = json!(request);
                params["callId"] = json!(call);
                self.members
                    .observations
                    .get_mut(&id)
                    .unwrap()
                    .projection
                    .tool_lookup(request, call, None);
            }
            let request = self.client.send(method, params).await?;
            self.members
                .observations
                .get_mut(&id)
                .expect("admitted observation")
                .pending = Some(if method == "session.attach" {
                Pending::Attach(request)
            } else if method == "session.detach" {
                Pending::Detach(request)
            } else if method == "session.tool.get" {
                let (origin, call) = missing.unwrap();
                Pending::Tool(request, origin, call)
            } else {
                Pending::Goal(request)
            });
            if method == "session.goal.get" {
                self.members.observations.get_mut(&id).unwrap().goal_stale = false;
            }
        }
        let asked: Vec<String> = self
            .members
            .observations
            .iter_mut()
            .filter(|(_, observation)| {
                observation.earlier == EarlierRead::Asked && observation.pending.is_none()
            })
            .map(|(id, observation)| {
                observation.earlier = EarlierRead::Reading;
                id.clone()
            })
            .collect();
        self.members.pages.extend(asked);
        if self
            .members
            .observations
            .values()
            .any(|observation| matches!(observation.pending, Some(Pending::History(_))))
        {
            return Ok(());
        }
        while let Some(id) = self.members.pages.pop_front() {
            let Some(observation) = self.members.observations.get(&id) else {
                continue;
            };
            if observation.closing
                || observation.pending.is_some()
                || (observation.state != MemberConversationState::Loading
                    && observation.earlier == EarlierRead::None)
            {
                continue;
            }
            if !self.client.supports(&["session.history.latestTurn"]) {
                self.fail_member(
                    &id,
                    "This daemon cannot read a bounded transcript window".into(),
                );
                continue;
            }
            let params = observation.window.params_with_display(
                &id,
                DEFAULT_BRANCH_ID,
                dim_client::window::DisplayMode::negotiate(|feature| self.client.offers(feature)),
            );
            let method = if self
                .client
                .supports(&["session.history.display", "session.history.detail"])
            {
                "session.history.display"
            } else {
                "session.history"
            };
            let request = self.client.send(method, params).await?;
            self.members
                .observations
                .get_mut(&id)
                .expect("admitted observation")
                .pending = Some(Pending::History(request));
            break;
        }
        Ok(())
    }

    async fn poll_agents(&mut self) -> crate::Result<()> {
        if self.members.agents.is_some()
            || !self
                .task_history
                .get(DEFAULT_BRANCH_ID)
                .is_some_and(|branch| branch.done)
        {
            return Ok(());
        }
        let asked = self.projection.unnamed_agents();
        if asked.is_empty() {
            return Ok(());
        }
        let id = self.client.send("agent.list", json!({})).await?;
        self.members.agents = Some((id, self.projection_id, asked));
        Ok(())
    }

    pub(super) async fn member_reply(
        &mut self,
        request_id: u64,
        result: Result<serde_json::Value, client::RpcError>,
    ) {
        if let Some((_, projection_id, asked)) =
            self.members.agents.take_if(|(id, _, _)| *id == request_id)
        {
            if projection_id == self.projection_id {
                let names = result
                    .ok()
                    .and_then(|value| serde_json::from_value::<Vec<AgentSummary>>(value).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|agent| (agent.agent_id, agent.name))
                    .collect();
                self.projection.name_agents(names, asked);
                self.changed();
            }
            return;
        }
        let id = self
            .members
            .request(request_id)
            .expect("matched member request");
        if self.members.observations[&id].context_request == Some(request_id) {
            let active = self.active_member(&id);
            let observation = self.members.observations.get_mut(&id).unwrap();
            observation.context_request = None;
            if !active {
                return;
            }
            observation.context = Some(match result {
                Ok(value) => serde_json::from_value::<ContextUsage>(value)
                    .ok()
                    .filter(|usage| usage.window() > 0)
                    .map_or(MemberContext::Unavailable, |usage| {
                        MemberContext::Reading(usage.reading())
                    }),
                Err(error) => match app_error(&error) {
                    Some("context_not_configured") => MemberContext::Unanswered,
                    Some("context_usage_unavailable") => MemberContext::Waiting,
                    _ => MemberContext::Unavailable,
                },
            });
            self.publish_member();
            return;
        }
        let mut next = None;
        let mut ready = false;
        let observation = self
            .members
            .observations
            .get_mut(&id)
            .expect("matched observation");
        let pending = observation.pending.take().expect("matched member request");
        match pending {
            Pending::Attach(_) if observation.closing => {
                observation.attached = result.is_ok();
            }
            Pending::Attach(_) => match result {
                Ok(value) => {
                    let attached: Attached = match serde_json::from_value(value) {
                        Ok(attached) => attached,
                        Err(error) => {
                            self.fail_member(&id, error.to_string());
                            return;
                        }
                    };
                    observation.model_through = attached.sequence;
                    observation.model = attached
                        .model
                        .map(|model| format!("{} / {}", model.provider_id, model.model_id));
                    observation.attached = true;
                    self.members.pages.push_back(id.clone());
                }
                Err(error) => self.fail_member(&id, error.to_string()),
            },
            Pending::Detach(_) => {
                self.members.observations.remove(&id);
                if let Err(error) = result {
                    self.send(Update::Notice(format!("Member {id} detach: {error}")));
                }
            }
            Pending::History(_)
            | Pending::Turn(_)
            | Pending::Methods(_)
            | Pending::Goal(_)
            | Pending::Tool(..)
                if observation.closing => {}
            Pending::Turn(_) => {
                let read = result.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<crate::wire::TurnRead>(value)
                        .map_err(|error| error.to_string())
                });
                match read {
                    Ok(turn)
                        if turn.branch_id == DEFAULT_BRANCH_ID
                            && turn.through == observation.cursor =>
                    {
                        observation
                            .projection
                            .set_running(turn.turn.is_some_and(|turn| !turn.ended));
                        if let Some(output) = turn.output {
                            observation.projection.active_output(&output);
                        }
                        next = Some("session.methods");
                    }
                    Ok(_) => self.fail_member(&id, "Member state cutoff changed".into()),
                    Err(error) => self.fail_member(&id, error),
                }
            }
            Pending::Methods(_) => {
                let read = result.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<dim_client::wire::MethodTable>(value)
                        .map_err(|error| error.to_string())
                });
                match read {
                    Ok(table) => {
                        observation.context_available = table
                            .methods
                            .iter()
                            .any(|method| method.name == "session.context.usage");
                        observation.tool_available = table
                            .methods
                            .iter()
                            .any(|method| method.name == "session.tool.get");
                        observation.goal_available = table
                            .methods
                            .iter()
                            .any(|method| method.name == "session.goal.get");
                        observation.goal_stale = false;
                        if observation.goal_available {
                            next = Some("session.goal.get");
                        } else {
                            ready = true;
                        }
                    }
                    Err(error) => self.fail_member(&id, error),
                }
            }
            Pending::Goal(_) => {
                let read = result.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<dim_agent_types::GoalRead>(value)
                        .map_err(|error| error.to_string())
                });
                match read {
                    Ok(read) => {
                        observation.projection.goal = read.goal;
                        ready = true;
                    }
                    Err(error) if observation.state == MemberConversationState::Live => {
                        self.send(Update::Notice(format!("Member {id} goal: {error}")))
                    }
                    Err(error) => self.fail_member(&id, error),
                }
            }
            Pending::Tool(_, request, call) => {
                let read = result.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<dim_agent_types::ToolRead>(value)
                        .map_err(|error| error.to_string())
                });
                match read {
                    Ok(read)
                        if read.branch_id == DEFAULT_BRANCH_ID
                            && read.call.as_ref().is_none_or(|origin| {
                                origin.request_id == request && origin.call.id == call
                            }) =>
                    {
                        observation
                            .projection
                            .tool_lookup(&request, &call, read.call);
                        self.member_changed(&id);
                    }
                    Ok(_) => {
                        self.send(Update::Notice(format!("Member {id} tool identity changed")))
                    }
                    Err(error) => self.send(Update::Notice(format!("Member {id} tool: {error}"))),
                }
            }
            Pending::History(_) => {
                let mut at_start = false;
                let page = result.map_err(|error| error.to_string()).and_then(|value| {
                    let page = if self
                        .client
                        .supports(&["session.history.display", "session.history.detail"])
                    {
                        serde_json::from_value::<dim_client::wire::DisplayPage>(value).map(|page| {
                            at_start = page.done()
                                && self.client.offers("session.history.display.transcript");
                            page.into()
                        })
                    } else {
                        serde_json::from_value(value)
                    }
                    .map_err(|error| format!("Invalid history page: {error}"))?;
                    observation
                        .window
                        .push(page)
                        .map_err(|error| error.to_string())
                });
                match page {
                    Err(error) => self.fail_member(&id, error),
                    Ok(done) => {
                        if done {
                            let events = observation.window.take_transcript(at_start);
                            let missing_prefix = observation.window.dropped_pages()
                                || observation.window.before.is_some() && !at_start;
                            let earlier = observation.earlier == EarlierRead::Reading;
                            if earlier {
                                let mut older = Projection::default();
                                for event in events {
                                    older.replay(DEFAULT_BRANCH_ID, &event);
                                }
                                observation.projection.prepend(older);
                                observation.earlier = EarlierRead::None;
                            } else {
                                for event in events {
                                    observation.event(event, true);
                                }
                                observation.cursor =
                                    observation.window.through.expect("window cutoff");
                            }
                            if missing_prefix {
                                observation.projection.missing_history(DEFAULT_BRANCH_ID);
                            } else {
                                observation.projection.whole_history(DEFAULT_BRANCH_ID);
                            }
                            if !earlier {
                                observation.projection.trim(300);
                                next = Some("session.turn.get");
                            }
                        } else {
                            self.members.pages.push_back(id.clone());
                        }
                        self.member_changed(&id);
                    }
                }
            }
        }
        if let Some(method) = next {
            let mut params = json!({"sessionId":id});
            if method != "session.methods" {
                params["branchId"] = json!(DEFAULT_BRANCH_ID);
            }
            if method == "session.turn.get" {
                params["through"] = json!(self.members.observations[&id].cursor);
            }
            match self.client.send(method, params).await {
                Ok(request) => {
                    self.members.observations.get_mut(&id).unwrap().pending = Some(match method {
                        "session.turn.get" => Pending::Turn(request),
                        "session.methods" => Pending::Methods(request),
                        "session.goal.get" => Pending::Goal(request),
                        _ => unreachable!(),
                    })
                }
                Err(error) => self.fail_member(&id, error.to_string()),
            }
        }
        if ready {
            let observation = self.members.observations.get_mut(&id).unwrap();
            observation.state = MemberConversationState::Live;
            for notice in std::mem::take(&mut observation.live) {
                observation.apply(notice);
            }
            self.member_changed(&id);
        }
    }

    pub(super) fn earlier_member(&mut self, report_start: bool) -> bool {
        let Some((_, id, _)) = &self.members.selected else {
            return false;
        };
        let Some(observation) = self.members.observations.get_mut(id) else {
            return true;
        };
        if observation.earlier != EarlierRead::None
            || observation.state != MemberConversationState::Live
        {
            return true;
        }
        if observation.window.before.is_none() {
            if report_start {
                self.send(Update::Notice("Beginning of conversation".into()));
            }
            return true;
        }
        observation.earlier = if observation.pending.is_some() {
            EarlierRead::Asked
        } else {
            EarlierRead::Reading
        };
        if observation.earlier == EarlierRead::Reading {
            self.members.pages.push_back(id.clone());
        }
        true
    }

    pub(super) fn resync_member(&mut self, session_id: &str) {
        let Some(observation) = self.members.observations.get_mut(session_id) else {
            return;
        };
        if let Some(pending) = observation.pending.take() {
            self.members.ignored.insert(pending.request());
        }
        observation.projection = Projection::default();
        observation.state = MemberConversationState::Loading;
        observation.model = None;
        observation.attached = false;
        observation.closing = false;
        observation.window = Default::default();
        observation.model_through = 0;
        observation.earlier = EarlierRead::None;
        observation.context_request = None;
        observation.context = None;
        observation.context_available = false;
        observation.context_stale = true;
        observation.goal_available = false;
        observation.tool_available = false;
        observation.goal_stale = false;
        observation.cursor = 0;
        observation.live.clear();
        self.member_changed(session_id);
    }

    pub(super) fn member_notice(&mut self, session_id: &str, notice: Notice) {
        let observation = self
            .members
            .observations
            .get_mut(session_id)
            .expect("routed observation");
        if observation.state == MemberConversationState::Loading {
            observation.live.push(notice);
            return;
        }
        observation.apply(notice);
        self.member_changed(session_id);
    }

    pub(super) fn member_closed(&mut self, session_id: &str) {
        self.members
            .observations
            .get_mut(session_id)
            .expect("closed observation")
            .state = MemberConversationState::Closed;
        self.end_member(session_id);
    }

    fn fail_member(&mut self, session_id: &str, error: String) {
        let observation = self
            .members
            .observations
            .get_mut(session_id)
            .expect("failed observation");
        observation.state = MemberConversationState::ReadError(error);
        observation.live.clear();
        self.end_member(session_id);
    }

    fn end_member(&mut self, session_id: &str) {
        self.member_changed(session_id);
        self.publish_member();
        self.members
            .observations
            .get_mut(session_id)
            .expect("ended observation")
            .release();
        self.members.unavailable.insert(session_id.to_owned());
    }

    fn member_changed(&mut self, session_id: &str) {
        let observation = &self.members.observations[session_id];
        if observation.projection_id != self.projection_id {
            return;
        }
        self.projection.observe_member(
            session_id,
            observation.model.as_deref(),
            observation.projection.activity().as_deref(),
            &observation.state,
        );
        self.changed();
    }

    pub(super) fn publish_member(&self) {
        let Some((projection_id, session_id, target)) = &self.members.selected else {
            return;
        };
        if let Some(observation) = self.members.observations.get(session_id)
            && !observation.closing
            && observation.projection_id == *projection_id
            && *projection_id == self.projection_id
        {
            self.send(Update::MemberConversation {
                projection_id: *projection_id,
                session_id: session_id.clone(),
                target: target.clone(),
                snapshot: Box::new(observation.projection.snapshot()),
                state: observation.state.clone(),
                model: observation.model.clone(),
                context: observation.context,
            });
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::client::Message;

    fn window(before: Option<u64>, through: u64) -> dim_client::window::Window {
        let mut window = dim_client::window::Window::default();
        window.before = before;
        window.through = Some(through);
        window
    }

    fn observation(before: Option<u64>, pending: Option<Pending>) -> Observation {
        Observation {
            projection_id: 0,
            projection: Projection::default(),
            state: MemberConversationState::Live,
            model: None,
            attached: true,
            closing: false,
            pending,
            window: window(before, 9),
            model_through: 0,
            earlier: EarlierRead::None,
            goal_available: false,
            tool_available: false,
            goal_stale: false,
            context_available: false,
            context_stale: true,
            context_request: None,
            context: None,
            cursor: 0,
            live: Vec::new(),
        }
    }

    fn task() -> TaskTarget {
        TaskTarget {
            branch_id: "leader-line".into(),
            task_id: "task".into(),
        }
    }

    fn select(worker: &mut Worker, observation: Observation) {
        worker.session_id = "s1".into();
        worker.members.selected = Some((worker.projection_id, "member".into(), task()));
        worker
            .members
            .observations
            .insert("member".into(), observation);
    }

    #[tokio::test]
    async fn earlier_commands_at_the_start_report_only_explicit_requests() {
        for member in [false, true] {
            let (mut worker, receiver, _sent) =
                crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
            worker.session_id = "s1".into();
            worker.discover_branch("main");
            worker.task_history.get_mut("main").unwrap().done = true;
            if member {
                select(&mut worker, observation(None, None));
            }
            assert_eq!(worker.earlier_view(), Earlier::AtStart);
            receiver.try_iter().for_each(drop);
            for report_start in [false, false, true, false] {
                worker
                    .command(Command::Earlier {
                        line: "main".into(),
                        session: Origin::Session("s1".into()),
                        report_start,
                    })
                    .await
                    .unwrap();
                let notices: Vec<_> = receiver
                    .try_iter()
                    .filter_map(|update| match update {
                        Update::Notice(message) => Some(message),
                        _ => None,
                    })
                    .collect();
                let expected = if report_start {
                    vec!["Beginning of conversation"]
                } else {
                    Vec::new()
                };
                assert_eq!(
                    notices, expected,
                    "member={member}, explicit={report_start}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_complete_member_history_is_at_start_while_another_request_is_in_flight() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        select(&mut worker, observation(None, Some(Pending::Turn(1))));
        assert_eq!(
            worker.earlier_view(),
            Earlier::AtStart,
            "a complete history has nothing earlier to read, whatever else is in flight"
        );
    }

    #[tokio::test]
    async fn a_page_up_during_another_member_request_reads_once_it_settles() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        select(&mut worker, observation(Some(7), Some(Pending::Goal(1))));
        worker.earlier_member(false);
        assert_eq!(
            worker.earlier_view(),
            Earlier::Reading,
            "the recorded earlier read is reported from the moment it is recorded"
        );
        worker
            .message(Message::Response {
                id: 1,
                result: Ok(json!({"branchId":"member","through":9,"goal":null})),
            })
            .await
            .unwrap();
        assert!(
            worker.members.observations["member"].pending.is_none(),
            "the goal read settled"
        );
        worker.poll_member().await.unwrap();
        assert!(
            matches!(
                worker.members.observations["member"].pending,
                Some(Pending::History(_))
            ),
            "the recorded earlier read went out once nothing else was in flight"
        );
    }

    #[tokio::test]
    async fn a_failed_member_read_releases_the_observation_and_its_flag() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        let mut observation = observation(Some(7), None);
        observation.earlier = EarlierRead::Reading;
        select(&mut worker, observation);
        assert_eq!(
            worker.earlier_view(),
            Earlier::Reading,
            "the earlier read is in flight"
        );

        worker.fail_member("member", "the daemon dropped the read".into());
        assert!(worker.members.observations["member"].closing);
        assert_eq!(
            worker.earlier_view(),
            Earlier::AtStart,
            "a released observation reports its start, not a read in flight"
        );
    }

    #[tokio::test]
    async fn a_member_released_by_a_projection_change_reports_its_start() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        select(&mut worker, observation(Some(7), None));
        worker.earlier_member(false);
        assert_eq!(
            worker.earlier_view(),
            Earlier::Reading,
            "the earlier read went out"
        );

        worker.projection_id += 1;
        worker.poll_member().await.unwrap();

        assert!(
            worker.members.observations["member"].closing,
            "the observation the previous attachment owned is released"
        );
        assert_eq!(
            worker.earlier_view(),
            Earlier::AtStart,
            "a released observation reports its start, not the read it had in flight"
        );
    }

    #[tokio::test]
    async fn replacing_leaders_releases_member_display_before_admitted_requests_settle() {
        let (mut worker, _receiver, sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        let text = json!({
            "id":"old-text", "sequence":1, "create_at":2000,
            "type":"step", "name":"text",
            "data":{"turn_id":"t", "request_id":"r", "delta":"old member transcript"}
        });
        let mut expected_requests = 0;
        for iteration in 0..12 {
            worker.session_id = format!("leader-{iteration}");
            worker.watch_member(Some(("member".into(), task())));
            worker.poll_member().await.unwrap();
            let Some(Pending::Attach(attach)) = worker.members.observations["member"].pending
            else {
                panic!("each selection starts a fresh member attachment");
            };
            expected_requests += 1;
            let pending = if iteration % 2 == 0 {
                attach
            } else {
                worker
                    .message(Message::Response {
                        id: attach,
                        result: Ok(json!({"sequence":1})),
                    })
                    .await
                    .unwrap();
                worker.poll_member().await.unwrap();
                expected_requests += 1;
                let Some(Pending::History(history)) = worker.members.observations["member"].pending
                else {
                    panic!("the attached member starts its bounded history read");
                };
                let observation = worker.members.observations.get_mut("member").unwrap();
                observation
                    .projection
                    .replay("main", &serde_json::from_value(text.clone()).unwrap());
                observation.model = Some("observed model".into());
                assert_eq!(observation.projection.rows().len(), 1);
                history
            };
            worker.member_notice("member", Notice::State(true));
            assert!(!worker.members.observations["member"].live.is_empty());

            worker.invalidate_projection();
            let observation = &worker.members.observations["member"];
            assert!(observation.closing);
            assert!(observation.projection.rows().is_empty());
            assert!(observation.model.is_none());
            assert_eq!(observation.live.capacity(), 0);
            assert!(observation.window.through.is_none());
            assert!(worker.members.pages.is_empty());
            worker
                .message(Message::Notice {
                    method: "session.state".into(),
                    params: json!({"sessionId":"member","branchId":"main","running":true}),
                })
                .await
                .unwrap();
            assert!(worker.members.observations["member"].live.is_empty());
            worker.watch_member(Some(("member".into(), task())));
            worker.poll_member().await.unwrap();
            assert_eq!(worker.members.observations.len(), 1);
            worker
                .message(Message::Response {
                    id: pending,
                    result: Ok(json!({"sequence":1,"events":[text],"through":1,"nextBefore":1})),
                })
                .await
                .unwrap();
            assert!(
                worker.members.observations["member"]
                    .projection
                    .rows()
                    .is_empty()
            );
            assert!(worker.members.pages.is_empty());
            worker.poll_member().await.unwrap();
            let Some(Pending::Detach(detach)) = worker.members.observations["member"].pending
            else {
                panic!("the obsolete attachment is detached after its admitted request");
            };
            expected_requests += 1;
            worker.invalidate_projection();
            worker.watch_member(Some(("member".into(), task())));
            worker.poll_member().await.unwrap();
            assert!(matches!(
                worker.members.observations["member"].pending,
                Some(Pending::Detach(id)) if id == detach
            ));
            worker
                .message(Message::Response {
                    id: detach,
                    result: Ok(json!({})),
                })
                .await
                .unwrap();
            assert!(worker.members.observations.is_empty());
        }
        worker.poll_member().await.unwrap();
        for reply in [
            json!({"sequence":1}),
            json!({"events":[text],"through":1,"nextBefore":1,"nextAfter":1,"done":true}),
            json!({"branchId":"main","through":1,"turn":null,"output":null}),
            json!({"methods":[]}),
        ] {
            let id = match worker.members.observations["member"].pending {
                Some(
                    Pending::Attach(id)
                    | Pending::History(id)
                    | Pending::Turn(id)
                    | Pending::Methods(id),
                ) => id,
                _ => panic!("the current member completes its normal opening flow"),
            };
            worker
                .message(Message::Response {
                    id,
                    result: Ok(reply),
                })
                .await
                .unwrap();
            worker.poll_member().await.unwrap();
            expected_requests += 1;
        }
        assert_eq!(
            worker.members.observations["member"].state,
            MemberConversationState::Live
        );
        assert_eq!(
            worker.members.observations["member"].projection.rows()[0].text,
            "old member transcript"
        );
        worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"member","branchId":"main","running":true}),
            })
            .await
            .unwrap();
        assert!(
            worker.members.observations["member"]
                .projection
                .snapshot()
                .running
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while sent.lock().unwrap().len() < expected_requests {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let requests = sent.lock().unwrap();
        assert_eq!(requests.len(), expected_requests);
        assert_eq!(
            requests
                .iter()
                .filter(|r| r["method"] == "session.detach")
                .count(),
            12
        );
        assert_eq!(
            requests
                .iter()
                .filter(|r| r["method"] == "session.history")
                .count(),
            7
        );
    }

    const MEMBER_TRANSCRIPT_FEATURES: [&str; 7] = [
        "session.create",
        "session.history",
        "session.history.latestTurn",
        "session.input.pending.blockPresence",
        "session.history.display",
        "session.history.detail",
        "session.history.display.transcript",
    ];

    fn member_text(sequence: u64, id: &str, request: &str, delta: &str) -> serde_json::Value {
        json!({
            "id": id, "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "text",
            "data": {"turn_id": "t2", "request_id": request, "delta": delta}
        })
    }

    fn member_output_end(sequence: u64, request: &str) -> serde_json::Value {
        json!({
            "sequence": sequence, "create_at": 2000,
            "type": "step", "name": "model-output-end",
            "data": {"turn_id": "t2", "request_id": request, "status": "completed", "finish_reason": "end_turn"}
        })
    }

    fn member_page(
        items: Vec<serde_json::Value>,
        next_before: u64,
        done: bool,
    ) -> serde_json::Value {
        json!({
            "items": items, "through": 9, "nextBefore": next_before,
            "nextAfter": 9, "done": done,
        })
    }

    fn projection_rows(
        projection: &Projection,
    ) -> Vec<(crate::model::view::RowKind, String, String)> {
        projection
            .snapshot()
            .rows
            .iter()
            .map(|row| (row.kind, row.text.clone(), row.row_id.clone()))
            .collect()
    }

    fn member_rows(worker: &Worker) -> Vec<(crate::model::view::RowKind, String, String)> {
        projection_rows(&worker.members.observations["member"].projection)
    }

    fn member_whole_rows(
        events: &[serde_json::Value],
    ) -> Vec<(crate::model::view::RowKind, String, String)> {
        let mut whole = Projection::default();
        for event in events {
            let event: Event = serde_json::from_value(event.clone()).expect("a member event");
            whole.apply(DEFAULT_BRANCH_ID, &event);
        }
        whole.whole_history(DEFAULT_BRANCH_ID);
        projection_rows(&whole)
    }

    fn assert_member_thoughts_cover_whole(
        partial: &[(crate::model::view::RowKind, String, String)],
        whole: &[(crate::model::view::RowKind, String, String)],
        label: &str,
    ) {
        let thoughts: Vec<&str> = whole
            .iter()
            .filter(|(kind, ..)| *kind == crate::model::view::RowKind::Thinking)
            .map(|(_, text, _)| text.as_str())
            .collect();
        for (kind, text, row_id) in partial {
            if *kind != crate::model::view::RowKind::Thinking {
                continue;
            }
            assert!(
                thoughts.contains(&text.as_str()),
                "{label}: Thinking {text:?} (row {row_id}) is not the whole history's thought: partial {partial:?}, whole {whole:?}"
            );
        }
    }

    async fn member_history_page(worker: &mut Worker, request: u64, page: serde_json::Value) {
        worker
            .members
            .observations
            .get_mut("member")
            .unwrap()
            .pending = Some(Pending::History(request));
        worker.member_reply(request, Ok(page)).await;
    }

    #[tokio::test]
    async fn a_member_page_that_starts_inside_a_block_keeps_its_tag_literal() {
        use crate::model::view::RowKind;

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&MEMBER_TRANSCRIPT_FEATURES).await;
        select(&mut worker, observation(None, Some(Pending::History(1))));
        member_history_page(
            &mut worker,
            1,
            member_page(
                vec![
                    member_text(4, "text-2", "rA", "<thinking>literal</thinking> tail"),
                    member_output_end(5, "rA"),
                ],
                4,
                false,
            ),
        )
        .await;
        let events = [
            member_text(2, "text-1", "rA", "示例："),
            member_text(4, "text-2", "rA", "<thinking>literal</thinking> tail"),
            member_output_end(5, "rA"),
        ];
        let partial = member_rows(&worker);
        assert_eq!(
            partial,
            vec![(
                RowKind::AssistantMessage,
                "<thinking>literal</thinking> tail".to_owned(),
                "assistant-text-2".to_owned(),
            )],
            "the member page starts inside the block, so the tag stays literal: {partial:?}"
        );
        assert_member_thoughts_cover_whole(
            &partial,
            &member_whole_rows(&events),
            "member first page",
        );

        worker
            .members
            .observations
            .get_mut("member")
            .unwrap()
            .earlier = EarlierRead::Reading;
        member_history_page(
            &mut worker,
            2,
            member_page(vec![member_text(2, "text-1", "rA", "示例：")], 1, true),
        )
        .await;
        let joined = member_rows(&worker);
        assert_eq!(
            joined,
            member_whole_rows(&events),
            "the page that brings the prefix joins the block as one pass does: {joined:?}"
        );
        assert!(
            joined
                .iter()
                .any(|(kind, text, row_id)| *kind == RowKind::AssistantMessage
                    && text == "示例：<thinking>literal</thinking> tail"
                    && row_id == "assistant-text-1"),
            "the joined row keeps the first event's id: {joined:?}"
        );
    }

    #[tokio::test]
    async fn a_member_page_that_reaches_the_start_groups_its_leading_tag() {
        use crate::model::view::RowKind;

        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&MEMBER_TRANSCRIPT_FEATURES).await;
        let events = [
            member_text(4, "text-2", "rA", "<thinking>secret</thinking>answer"),
            member_output_end(5, "rA"),
        ];
        select(&mut worker, observation(None, Some(Pending::History(1))));
        member_history_page(&mut worker, 1, member_page(events.to_vec(), 4, false)).await;
        let partial = member_rows(&worker);
        assert_eq!(
            partial,
            vec![(
                RowKind::AssistantMessage,
                "<thinking>secret</thinking>answer".to_owned(),
                "assistant-text-2".to_owned(),
            )],
            "the page has no start event, so the tag stays literal: {partial:?}"
        );
        assert_member_thoughts_cover_whole(&partial, &member_whole_rows(&events), "member page");

        worker
            .members
            .observations
            .get_mut("member")
            .unwrap()
            .earlier = EarlierRead::Reading;
        member_history_page(&mut worker, 2, member_page(vec![], 1, true)).await;
        let rows = member_rows(&worker);
        assert_eq!(
            rows,
            member_whole_rows(&events),
            "the page that reaches the start groups the tag as one pass does: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(kind, text, row_id)| *kind == RowKind::Thinking
                    && text == "secret"
                    && row_id == "scan-thought-assistant-text-2"),
            "the thought keeps the scan id: {rows:?}"
        );
    }

    #[tokio::test]
    async fn only_the_selected_unfinished_delegation_reads_member_context() {
        let (mut worker, receiver, sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        for data in [
            json!({"id":"task", "sequence":1,"create_at":1,"type":"collaboration","name":"request",
                "data":{"turn_id":"t1","request_id":"r1","call_id":"c1","target":{"kind":"agent","agent_id":"agent"},"prompt":"look"}}),
            json!({"id":"delivered","sequence":2,"create_at":2,"type":"collaboration","name":"delivered",
                "data":{"op_event_id":"task","status":"ok","agent_id":"agent","session_id":"member"}}),
        ] {
            worker
                .projection
                .apply("leader-line", &serde_json::from_value(data).unwrap());
        }
        let mut live = observation(None, Some(Pending::Methods(42)));
        live.state = MemberConversationState::Loading;
        select(&mut worker, live);
        worker
            .member_reply(
                42,
                Ok(json!({"methods":[{"name":"session.context.usage","mutating":false}]})),
            )
            .await;
        worker.watch_member(None);
        worker.poll_member().await.unwrap();
        assert!(
            worker.members.observations["member"]
                .context_request
                .is_none()
        );
        worker.watch_member(Some(("member".into(), task())));
        worker.poll_member().await.unwrap();
        let request = worker.members.observations["member"]
            .context_request
            .unwrap();
        let call = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(value) = sent
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|value| value["id"] == request)
                    .cloned()
                {
                    break value;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(call["method"], "session.context.usage");
        assert_eq!(
            call["params"],
            json!({"sessionId":"member", "branchId":"main"})
        );
        worker.member_notice(
            "member",
            Notice::Event(serde_json::from_value(member_output_end(5, "r")).unwrap()),
        );
        worker.poll_member().await.unwrap();
        assert_eq!(
            worker.members.observations["member"].context_request,
            Some(request)
        );
        worker
            .message(Message::Response {
                id: request,
                result: Err(client::RpcError {
                    code: -1,
                    message: String::new(),
                    data: Some(json!({"appError":"context_not_configured"})),
                }),
            })
            .await
            .unwrap();
        assert!(receiver.try_iter().any(|update| matches!(
            update,
            Update::MemberConversation {
                context: Some(MemberContext::Unanswered),
                ..
            }
        )));
        worker.poll_member().await.unwrap();
        let usage = json!({"estimatedInputTokens":71999.9, "contextWindow":100000,"outputTokens":0,"thresholdTokens":80000,"baselineSource":"model"});
        worker
            .message(Message::Response {
                id: worker.members.observations["member"]
                    .context_request
                    .unwrap(),
                result: Ok(usage.clone()),
            })
            .await
            .unwrap();
        let mut seen = false;
        for update in receiver.try_iter() {
            assert!(!matches!(update, Update::Context(_)));
            if let Update::MemberConversation {
                context: Some(MemberContext::Reading(reading)),
                ..
            } = update
            {
                assert_eq!(
                    reading,
                    ContextReading {
                        input: 72000,
                        window: 100000,
                        threshold: 80000
                    }
                );
                seen = true;
            }
        }
        assert!(seen);
        worker.member_notice(
            "member",
            Notice::Event(serde_json::from_value(member_output_end(6, "r2")).unwrap()),
        );
        worker.poll_member().await.unwrap();
        let stale = worker.members.observations["member"]
            .context_request
            .unwrap();
        worker.watch_member(Some((
            "member".into(),
            TaskTarget {
                task_id: "previous".into(),
                ..task()
            },
        )));
        worker
            .message(Message::Response {
                id: stale,
                result: Ok(usage),
            })
            .await
            .unwrap();
        worker.poll_member().await.unwrap();
        assert!(
            worker.members.observations["member"]
                .context_request
                .is_none()
        );
        assert!(worker.members.observations["member"].context.is_none());
        worker.projection.apply("leader-line", &serde_json::from_value(json!({
            "sequence":3,"create_at":3,"type":"collaboration","name":"result",
            "data":{"request_event_id":"task","agent_id":"agent","session_id":"member","text":"done","status":"completed"}
        })).unwrap());
        worker.watch_member(Some(("member".into(), task())));
        worker.poll_member().await.unwrap();
        assert!(
            worker.members.observations["member"]
                .context_request
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_closed_member_reports_its_start() {
        let (mut worker, _receiver, _sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        select(&mut worker, observation(Some(7), None));
        assert_eq!(
            worker.earlier_view(),
            Earlier::Unread,
            "a live member with older history is unread"
        );

        worker.member_closed("member");
        assert_eq!(
            worker.earlier_view(),
            Earlier::AtStart,
            "a closed member has no earlier history to read"
        );
    }

    #[tokio::test]
    async fn a_lagged_member_is_reobserved_in_place() {
        let (mut worker, _receiver, sent) =
            crate::session_host::test_worker(&crate::session_host::TEST_FEATURES).await;
        select(&mut worker, observation(None, Some(Pending::History(42))));
        worker.resync_member("member");
        assert!(
            !worker.members.owns(42),
            "an in-flight window read from before the lag is ignored"
        );
        let observation = &worker.members.observations["member"];
        assert!(!observation.closing);
        assert!(!observation.attached);
        assert!(matches!(
            observation.state,
            MemberConversationState::Loading
        ));
        assert!(observation.projection.rows().is_empty());
        assert!(observation.cursor == 0);
        worker
            .poll_member()
            .await
            .expect("the member is reattached");
        let attach = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(request) = sent
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|request| {
                        request["method"] == "session.attach"
                            && request["params"]["sessionId"] == "member"
                    })
                    .cloned()
                {
                    break request;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the reset observation attaches again in place");
        assert!(
            !sent.lock().unwrap().iter().any(|request| {
                request["method"] == "session.detach" && request["params"]["sessionId"] == "member"
            }),
            "a lagged member never leaves the session unattended"
        );
        worker
            .member_reply(
                attach["id"].as_u64().unwrap(),
                Ok(json!({"sequence":1,"model":{"providerId":"test","modelId":"test"}})),
            )
            .await;
        worker.poll_member().await.expect("the window is reread");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if sent.lock().unwrap().iter().any(|request| {
                    request["method"] == "session.history"
                        && request["params"]["sessionId"] == "member"
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the reset observation refetches its window");
    }
    #[tokio::test]
    async fn collapsing_a_member_compaction_clears_its_loading_and_reopens_it() {
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.detail",
        ];
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        select(&mut worker, observation(None, None));
        let event = serde_json::from_value(serde_json::json!({
            "id": "compact-7",
            "sequence": 7,
            "create_at": 1,
            "type": "display",
            "name": "compaction",
            "data": {"strategy": "summary"}
        }))
        .unwrap();
        worker
            .member_projection("member")
            .unwrap()
            .apply(ROOT_BRANCH_ID, &event);
        let (event_id, sequence) = {
            let view = worker
                .member_projection("member")
                .unwrap()
                .rows()
                .iter()
                .find_map(|row| row.compaction.as_ref())
                .and_then(|view| view.detail.as_ref())
                .expect("a compaction detail");
            (view.event_id.clone(), view.sequence)
        };
        let target = crate::model::view::CompactionTarget {
            session_id: "member".into(),
            branch_id: ROOT_BRANCH_ID.into(),
            event_id,
            sequence,
            inherited: false,
        };
        worker.compaction_targets(std::collections::BTreeSet::from([target.clone()]));
        worker.poll_compaction().await;
        let loading = worker
            .member_projection("member")
            .unwrap()
            .rows()
            .iter()
            .find_map(|row| row.compaction.as_ref())
            .and_then(|view| view.detail.as_ref())
            .map(|view| view.state.clone());
        assert_eq!(
            loading,
            Some(crate::model::view::CompactionDetailState::Loading)
        );
        assert!(worker.compaction_in_flight());
        worker.compaction_targets(Default::default());
        worker.compaction_reply(Err(crate::client::RpcError {
            code: -32603,
            message: "late".into(),
            data: None,
        }));
        let unloaded = worker
            .member_projection("member")
            .unwrap()
            .rows()
            .iter()
            .find_map(|row| row.compaction.as_ref())
            .and_then(|view| view.detail.as_ref())
            .map(|view| view.state.clone());
        assert_eq!(
            unloaded,
            Some(crate::model::view::CompactionDetailState::Unloaded)
        );
        assert!(!worker.compaction_in_flight(), "the late reply is ignored");
        worker.compaction_targets(std::collections::BTreeSet::from([target]));
        worker.poll_compaction().await;
        assert!(worker.compaction_in_flight(), "reopening asks again");
    }

    #[tokio::test]
    async fn a_member_compaction_does_not_write_the_host_inherited_segment() {
        let features = [
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.input.pending.blockPresence",
            "session.history.detail",
            "session.branches",
        ];
        let (mut worker, _receiver, _sent) = crate::session_host::test_worker(&features).await;
        worker.session_id = "s1".into();
        worker.default_branch = "child".into();
        worker.focus = "child".into();
        worker.reset_inherited();
        worker.directory = Some(serde_json::from_value(serde_json::json!({
            "defaultBranchId": "child",
            "branches": [
                {"branchId": "main", "state": "open", "head": 8},
                {"branchId": "child", "parentBranchId": "main", "branchPoint": 8, "state": "open", "head": 2}
            ]
        }))
        .unwrap());
        worker.discover_branch("child");
        {
            let history = worker.task_history.get_mut("child").unwrap();
            history.done = true;
            history.window_complete = true;
            history.window.through = Some(2);
        }
        worker.begin_inherited();
        worker.poll_task_history().await.unwrap();
        let id = worker
            .inherited
            .as_ref()
            .and_then(|inherited| inherited.request.as_ref())
            .expect("the parent read")
            .id;
        let parent = serde_json::json!({
            "events": [
                {"id":"compact-6","sequence":6,"create_at":1,"type":"context","name":"compaction-start","data":{"through":2,"trigger":"threshold","strategy":"summary"}},
                {"id":"compact-7","sequence":7,"create_at":1,"type":"display","name":"compaction","data":{"start":6,"strategy":"summary"}}
            ],
            "through": 8,
            "nextBefore": 1,
            "nextAfter": 7
        });
        worker
            .message(Message::Response {
                id,
                result: Ok(parent),
            })
            .await
            .unwrap();
        select(&mut worker, observation(None, None));
        let event = serde_json::from_value(serde_json::json!({
            "id": "member-compact-7",
            "sequence": 7,
            "create_at": 1,
            "type": "display",
            "name": "compaction",
            "data": {"strategy": "summary"}
        }))
        .unwrap();
        worker
            .member_projection("member")
            .unwrap()
            .apply(ROOT_BRANCH_ID, &event);
        let (event_id, sequence) = {
            let view = worker
                .member_projection("member")
                .unwrap()
                .rows()
                .iter()
                .find_map(|row| row.compaction.as_ref())
                .and_then(|view| view.detail.as_ref())
                .expect("a member compaction detail");
            (view.event_id.clone(), view.sequence)
        };
        let target = crate::model::view::CompactionTarget {
            session_id: "member".into(),
            branch_id: ROOT_BRANCH_ID.into(),
            event_id,
            sequence,
            inherited: false,
        };
        worker.compaction_targets(std::collections::BTreeSet::from([target]));
        worker.poll_compaction().await;
        assert!(worker.compaction_in_flight());
        worker.compaction_reply(Ok(serde_json::json!({
            "eventId": "member-compact-7",
            "sequence": 7,
            "data": {
                "through": 8,
                "status": "completed",
                "retain_from": "member-compact-7",
                "replacement": [],
                "strategy": "summary",
                "diagnostics": {
                    "reason": "auto",
                    "trigger": "threshold",
                    "estimatedInputTokens": 300.0,
                    "entriesReplaced": 3,
                    "modelCallCount": 1,
                    "durationMs": 10,
                    "strategy": {"kind": "summary"}
                }
            }
        })));
        let member_state = worker
            .member_projection("member")
            .unwrap()
            .rows()
            .iter()
            .find_map(|row| row.compaction.as_ref()?.detail.as_ref())
            .map(|detail| detail.state.clone());
        assert_eq!(
            member_state,
            Some(crate::model::view::CompactionDetailState::Loaded)
        );
        let host_state = worker
            .inherited
            .as_ref()
            .unwrap()
            .rows()
            .find_map(|row| row.compaction.as_ref()?.detail.as_ref())
            .map(|detail| detail.state.clone());
        assert_eq!(
            host_state,
            Some(crate::model::view::CompactionDetailState::Unloaded),
            "the member detail does not land in the host's inherited copy"
        );
    }
}
