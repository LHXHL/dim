use crate::{
    Result,
    client::{self, Client},
};
use dim_agent_types::{
    ApprovalCallView, COMMAND_SEPARATORS, CommandMatch, CommandRule, CommandRuleDecision,
    PermissionChangedData, PermissionPolicy, PermissionPreset,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

pub const PRESETS: [PermissionPreset; 4] = [
    PermissionPreset::ReadOnly,
    PermissionPreset::WorkspaceWrite,
    PermissionPreset::AutoReview,
    PermissionPreset::FullAccess,
];
pub const PRESET_METHODS: [&str; 2] = ["session.permission.get", "session.permission.update"];
pub const RULE_METHODS: [&str; 2] = ["permission.rules", "permission.set_rules"];

#[derive(Clone, Copy)]
pub enum PresetSelection {
    Preset(PermissionPreset),
    Next,
}

impl PresetSelection {
    pub fn resolve(self, current: PermissionPreset) -> PermissionPreset {
        match self {
            Self::Preset(preset) => preset,
            Self::Next => match current {
                PermissionPreset::ReadOnly => PermissionPreset::WorkspaceWrite,
                PermissionPreset::WorkspaceWrite => PermissionPreset::AutoReview,
                PermissionPreset::AutoReview => PermissionPreset::FullAccess,
                PermissionPreset::FullAccess => PermissionPreset::ReadOnly,
            },
        }
    }
}

pub fn creation_policy(options: &crate::args::Options) -> Option<Value> {
    options.permission.map(|preset| json!({"preset": preset}))
}

pub async fn select_preset(
    client: &mut Client,
    session_id: &str,
    branch_id: &str,
    selection: PresetSelection,
) -> Result<PermissionPolicy> {
    #[derive(Deserialize)]
    struct Updated {
        #[serde(rename = "version")]
        _version: u64,
    }
    let mut state = read(client, session_id, branch_id).await?;
    for _ in 0..ATTEMPTS {
        let preset = selection.resolve(state.policy.preset);
        if state.policy.preset == preset {
            return Ok(state.policy);
        }
        state.policy.preset = preset;
        match client.typed::<Updated>(
            "session.permission.update",
            json!({"sessionId":session_id,"branchId":branch_id,"expectedVersion":state.version,"policy":state.policy}),
        ).await {
            Ok(_) => return Ok(state.policy),
            Err(error) if client::app_error(&error) == Some("permission_conflict") => {
                state = read(client, session_id, branch_id).await?;
            }
            Err(error) => return Err(error),
        }
    }
    Err("The Session's permissions kept changing; try again".into())
}
const ATTEMPTS: usize = 3;

pub fn parse_preset(value: &str) -> Result<PermissionPreset> {
    PRESETS
        .into_iter()
        .find(|preset| name(*preset) == value)
        .ok_or_else(|| {
            "Unknown permission preset; use read-only, workspace-write, auto-review or full-access"
                .into()
        })
}

pub fn name(preset: PermissionPreset) -> &'static str {
    match preset {
        PermissionPreset::ReadOnly => "read-only",
        PermissionPreset::WorkspaceWrite => "workspace-write",
        PermissionPreset::AutoReview => "auto-review",
        PermissionPreset::FullAccess => "full-access",
    }
}

#[derive(Deserialize)]
pub struct State {
    pub version: u64,
    pub policy: PermissionPolicy,
}

pub async fn read(client: &mut Client, session_id: &str, branch_id: &str) -> Result<State> {
    client
        .typed(
            "session.permission.get",
            json!({"sessionId":session_id,"branchId":branch_id}),
        )
        .await
}

async fn update(
    client: &mut Client,
    session_id: &str,
    branch_id: &str,
    state: &State,
    preset: PermissionPreset,
) -> Result<u64> {
    #[derive(Deserialize)]
    struct Updated {
        version: u64,
    }
    let policy = PermissionPolicy {
        preset,
        ..state.policy.clone()
    };
    let updated: Updated = client
        .typed(
            "session.permission.update",
            json!({"sessionId":session_id,"branchId":branch_id,"expectedVersion":state.version,"policy":policy}),
        )
        .await?;
    Ok(updated.version)
}

pub enum Switch {
    Unchanged,
    Switched(u64),
    Conflict(State),
}

pub async fn switch(
    client: &mut Client,
    session_id: &str,
    branch_id: &str,
    seen: &State,
    preset: PermissionPreset,
) -> Result<Switch> {
    if seen.policy.preset == preset {
        return Ok(Switch::Unchanged);
    }
    match update(client, session_id, branch_id, seen, preset).await {
        Ok(version) => Ok(Switch::Switched(version)),
        Err(error) if client::app_error(&error) == Some("permission_conflict") => {
            Ok(Switch::Conflict(read(client, session_id, branch_id).await?))
        }
        Err(error) => Err(error),
    }
}

pub async fn select(
    client: &mut Client,
    session_id: &str,
    branch_id: &str,
    preset: PermissionPreset,
) -> Result<PermissionPolicy> {
    let mut state = read(client, session_id, branch_id).await?;
    for _ in 0..ATTEMPTS {
        match switch(client, session_id, branch_id, &state, preset).await? {
            Switch::Conflict(current) => state = current,
            Switch::Unchanged | Switch::Switched(_) => {
                state.policy.preset = preset;
                return Ok(state.policy);
            }
        }
    }
    Err("The Session's permission preset kept changing; try again".into())
}

pub fn changed(event: &Value) -> Option<(u64, PermissionPolicy)> {
    if event["type"] != "permission" || event["name"] != "changed" {
        return None;
    }
    let data = PermissionChangedData::deserialize(&event["data"]).ok()?;
    Some((event["sequence"].as_u64()?, data.policy))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rules {
    pub revision: String,
    pub command_rules: Vec<CommandRule>,
}

pub async fn rules(client: &mut Client) -> Result<Rules> {
    client.typed("permission.rules", json!({})).await
}

pub struct Request {
    pub method: &'static str,
    pub params: Value,
}

fn read_rules() -> Request {
    Request {
        method: "permission.rules",
        params: json!({}),
    }
}

fn set_rules(revision: &str, rules: &[CommandRule]) -> Request {
    Request {
        method: "permission.set_rules",
        params: json!({"expectedRevision":revision,"commandRules":rules}),
    }
}

fn decode<T: DeserializeOwned>(value: Value, method: &str) -> Result<T> {
    serde_json::from_value(value).map_err(|_| format!("Invalid {method} response").into())
}

fn written(value: Value) -> Result<String> {
    #[derive(Deserialize)]
    struct Revision {
        revision: String,
    }
    Ok(decode::<Revision>(value, "permission.set_rules")?.revision)
}

pub fn decision_name(decision: CommandRuleDecision) -> &'static str {
    match decision {
        CommandRuleDecision::Allow => "allow",
        CommandRuleDecision::Deny => "deny",
    }
}

pub fn match_name(matching: CommandMatch) -> &'static str {
    match matching {
        CommandMatch::Exact => "exact",
        CommandMatch::Prefix => "prefix",
    }
}

pub fn describe(rule: &CommandRule) -> String {
    format!(
        "{} {} `{}`",
        decision_name(rule.decision),
        match_name(rule.matching),
        rule.command
    )
}

pub fn rule(
    command: &str,
    matching: CommandMatch,
    decision: CommandRuleDecision,
) -> Result<CommandRule> {
    let words: Vec<_> = command.split_whitespace().collect();
    if words.is_empty() || command.contains(COMMAND_SEPARATORS) {
        return Err("A command rule needs a simple command without ; & | ` ( ) < > or $".into());
    }
    Ok(CommandRule {
        command: words.join(" "),
        matching,
        decision,
    })
}

pub fn same_rule(one: &CommandRule, other: &CommandRule) -> bool {
    one.decision == other.decision
        && one.matching == other.matching
        && one
            .command
            .split_whitespace()
            .eq(other.command.split_whitespace())
}

pub fn parse_rule_words(words: &[&str]) -> Option<(CommandRuleDecision, CommandMatch, String)> {
    let (decision, rest) = words.split_first()?;
    let (matching, command) = rest.split_first()?;
    let decision = match *decision {
        "allow" => CommandRuleDecision::Allow,
        "deny" => CommandRuleDecision::Deny,
        _ => return None,
    };
    let matching = match *matching {
        "exact" => CommandMatch::Exact,
        "prefix" => CommandMatch::Prefix,
        _ => return None,
    };
    if command.is_empty() {
        return None;
    }
    Some((decision, matching, command.join(" ")))
}

fn with_rule(rules: &[CommandRule], rule: &CommandRule) -> Option<Vec<CommandRule>> {
    let present = rules.iter().any(|existing| same_rule(existing, rule));
    (!present).then(|| {
        let mut rules = rules.to_vec();
        rules.push(rule.clone());
        rules
    })
}

pub enum Added {
    Added(Rules),
    Present,
}

pub enum Step {
    Send(Request),
    Done(Result<Added>),
}

pub struct AddRule {
    rule: CommandRule,
    attempts: usize,
    writing: Option<Vec<CommandRule>>,
}

impl AddRule {
    pub fn start(rule: CommandRule) -> (Self, Request) {
        let add = Self {
            rule,
            attempts: 1,
            writing: None,
        };
        (add, read_rules())
    }

    pub fn rule(&self) -> &CommandRule {
        &self.rule
    }

    pub fn reply(&mut self, reply: Result<Value>) -> Step {
        let Some(sent) = self.writing.take() else {
            let current = match reply.and_then(|value| decode::<Rules>(value, "permission.rules")) {
                Ok(current) => current,
                Err(error) => return Step::Done(Err(error)),
            };
            let Some(rules) = with_rule(&current.command_rules, &self.rule) else {
                return Step::Done(Ok(Added::Present));
            };
            let request = set_rules(&current.revision, &rules);
            self.writing = Some(rules);
            return Step::Send(request);
        };
        match reply {
            Ok(value) => Step::Done(written(value).map(|revision| {
                Added::Added(Rules {
                    revision,
                    command_rules: sent,
                })
            })),
            Err(error) if client::app_error(&error) == Some("permission_rules_conflict") => {
                if self.attempts == ATTEMPTS {
                    return Step::Done(Err("Command rules kept changing; try again".into()));
                }
                self.attempts += 1;
                Step::Send(read_rules())
            }
            Err(error) => Step::Done(Err(error)),
        }
    }
}

pub async fn add_rule(client: &mut Client, rule: CommandRule) -> Result<Added> {
    let (mut add, mut request) = AddRule::start(rule);
    loop {
        let reply = client.rpc(request.method, request.params).await;
        match add.reply(reply) {
            Step::Send(next) => request = next,
            Step::Done(added) => return added,
        }
    }
}

pub enum Removed {
    Removed { rule: CommandRule, rules: Rules },
    Conflict(Rules),
}

pub async fn remove_rule(client: &mut Client, seen: &Rules, index: usize) -> Result<Removed> {
    if index >= seen.command_rules.len() {
        return Err("No such rule in the list".into());
    }
    let mut next = seen.command_rules.clone();
    let rule = next.remove(index);
    let request = set_rules(&seen.revision, &next);
    match client.rpc(request.method, request.params).await {
        Ok(value) => Ok(Removed::Removed {
            rule,
            rules: Rules {
                revision: written(value)?,
                command_rules: next,
            },
        }),
        Err(error) if client::app_error(&error) == Some("permission_rules_conflict") => {
            Ok(Removed::Conflict(rules(client).await?))
        }
        Err(error) => Err(error),
    }
}

pub fn always_command(call: &ApprovalCallView) -> Option<&str> {
    if !matches!(call.name.as_str(), "exec" | "execute") {
        return None;
    }
    let Some(Value::String(command)) = call.input.get("command") else {
        return None;
    };
    (!command.contains(COMMAND_SEPARATORS) && command.split_whitespace().next().is_some())
        .then_some(command.as_str())
}

pub fn validate_suggested_rule(
    pending_command: &str,
    candidate: &CommandRule,
) -> Option<CommandRule> {
    if candidate.decision != CommandRuleDecision::Allow {
        return None;
    }
    if pending_command.contains(COMMAND_SEPARATORS) {
        return None;
    }
    let normalized = rule(
        &candidate.command,
        candidate.matching,
        CommandRuleDecision::Allow,
    )
    .ok()?;
    let pending_words: Vec<_> = pending_command.split_whitespace().collect();
    let rule_words: Vec<_> = normalized.command.split_whitespace().collect();
    if pending_words.is_empty() || rule_words.is_empty() {
        return None;
    }
    let matches = match normalized.matching {
        CommandMatch::Exact => pending_words == rule_words,
        CommandMatch::Prefix => pending_words.starts_with(&rule_words),
    };
    matches.then_some(normalized)
}

pub fn suggested_command_rule(
    call: &ApprovalCallView,
    command: &str,
    matching: CommandMatch,
) -> Option<CommandRule> {
    let pending = always_command(call)?;
    let candidate = rule(command, matching, CommandRuleDecision::Allow).ok()?;
    validate_suggested_rule(pending, &candidate)
}

pub fn proposed(command: &str, typed: &str) -> Option<CommandRule> {
    let words: Vec<_> = command.split_whitespace().collect();
    let chosen: Vec<_> = typed.split_whitespace().collect();
    let (matching, chosen) = if chosen.is_empty() || chosen == words {
        (CommandMatch::Exact, words)
    } else if words.starts_with(&chosen) {
        (CommandMatch::Prefix, chosen)
    } else {
        return None;
    };
    Some(CommandRule {
        command: chosen.join(" "),
        matching,
        decision: CommandRuleDecision::Allow,
    })
}

pub fn allow(session_id: &str, branch_id: &str, request_id: &str) -> Request {
    Request {
        method: "approval.respond",
        params: json!({"sessionId":session_id,"branchId":branch_id,"requestId":request_id,"decision":"allow"}),
    }
}
