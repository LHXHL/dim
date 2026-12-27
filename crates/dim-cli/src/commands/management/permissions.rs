use dim_agent_types::{CommandMatch, CommandRule, CommandRuleDecision};

use super::Groups;
use crate::args::permission::{self, Added, Removed, Rules};
use crate::client::Client;
use crate::model::session::{
    ActionKind, ManagementAction, ManagementEntry, ManagementView, RemoveVerb,
};
use crate::ui::i18n::{t, tf};

fn rule_id(rule: &CommandRule) -> String {
    format!(
        "{} {} {}",
        permission::decision_name(rule.decision),
        permission::match_name(rule.matching),
        rule.command
    )
}

fn parse_rule(id: &str) -> Result<CommandRule, Failure> {
    let words: Vec<&str> = id.split_whitespace().collect();
    let Some((decision, matching, command)) = permission::parse_rule_words(&words) else {
        return Err(named_rule());
    };
    permission::rule(&command, matching, decision)
        .map_err(|error| Failure::Refused(error.to_string()))
}

fn named_rule() -> Failure {
    Failure::Refused(
        t("A command rule is DECISION MATCH COMMAND, such as deny prefix git push.").to_owned(),
    )
}

pub enum Answer {
    Rules { rules: Rules, note: Option<String> },
}

pub enum Failure {
    Conflict { message: String, rules: Rules },
    Refused(String),
}

pub async fn apply(client: &mut Client, action: &ManagementAction) -> Result<Answer, Failure> {
    match action {
        ManagementAction::List | ManagementAction::Reload => read(client).await,
        ManagementAction::Add { document } => add(client, document).await,
        ManagementAction::Remove { id, .. } => remove(client, id).await,
        ManagementAction::Toggle { .. }
        | ManagementAction::Save { .. }
        | ManagementAction::Run { .. }
        | ManagementAction::Inspect { .. } => Err(Failure::Refused(
            "A command rule has no such action.".to_owned(),
        )),
    }
}

async fn read(client: &mut Client) -> Result<Answer, Failure> {
    let rules = permission::rules(client).await.map_err(refused)?;
    Ok(Answer::Rules { rules, note: None })
}

async fn add(client: &mut Client, document: &serde_json::Value) -> Result<Answer, Failure> {
    let rule: CommandRule = serde_json::from_value(document.clone())
        .map_err(|error| Failure::Refused(error.to_string()))?;
    let rule = permission::rule(&rule.command, rule.matching, rule.decision)
        .map_err(|error| Failure::Refused(error.to_string()))?;
    let described = permission::describe(&rule);
    match permission::add_rule(client, rule).await.map_err(refused)? {
        Added::Added(rules) => Ok(Answer::Rules {
            rules,
            note: Some(tf("Rule added: {rule}.", &[("rule", &described)])),
        }),
        Added::Present => {
            let rules = permission::rules(client).await.map_err(refused)?;
            Ok(Answer::Rules {
                rules,
                note: Some(tf("Rule already present: {rule}.", &[("rule", &described)])),
            })
        }
    }
}

async fn remove(client: &mut Client, id: &str) -> Result<Answer, Failure> {
    let wanted = parse_rule(id)?;
    let seen = permission::rules(client).await.map_err(refused)?;
    let Some(index) = seen
        .command_rules
        .iter()
        .position(|rule| permission::same_rule(rule, &wanted))
    else {
        return Err(Failure::Conflict {
            message: t("That command rule is no longer listed; nothing was removed.").to_owned(),
            rules: seen,
        });
    };
    match permission::remove_rule(client, &seen, index)
        .await
        .map_err(refused)?
    {
        Removed::Removed { rule, rules } => Ok(Answer::Rules {
            rules,
            note: Some(tf(
                "Rule removed: {rule}.",
                &[("rule", &permission::describe(&rule))],
            )),
        }),
        Removed::Conflict(rules) => Err(Failure::Conflict {
            message: t("Command rules changed since they were read; nothing was removed.")
                .to_owned(),
            rules,
        }),
    }
}

fn refused(error: crate::Error) -> Failure {
    Failure::Refused(error.to_string())
}

pub(super) fn view(rules: &Rules, actions: &[ActionKind]) -> ManagementView {
    let mut groups = Groups::default();
    for rule in &rules.command_rules {
        let id = rule_id(rule);
        groups.push(
            t("user"),
            ManagementEntry {
                id: id.clone(),
                source: None,
                label: id,
                detail: detail(rule),
                enabled: None,
                states: Vec::new(),
                actions: super::entry_kinds(actions),
                remove_verb: RemoveVerb::Remove,
                document: None,
                run: None,
            },
        );
    }
    ManagementView {
        title: None,
        revision: None,
        document: None,
        create: Some(create()),
        actions: super::area_kinds(actions),
        groups: groups.into_vec(),
        issues: Vec::new(),
    }
}

fn create() -> serde_json::Value {
    serde_json::json!({
        "command": "replace-with-a-command",
        "match": "prefix",
        "decision": "deny"
    })
}

fn detail(rule: &CommandRule) -> Vec<String> {
    let matching = match rule.matching {
        CommandMatch::Exact => t("Matches only this command."),
        CommandMatch::Prefix => t("Matches commands whose first words are these."),
    };
    let decision = match rule.decision {
        CommandRuleDecision::Allow => t("Allows a simple command that would otherwise ask."),
        CommandRuleDecision::Deny => t("Denies the command under every preset."),
    };
    vec![
        tf("Command: {command}", &[("command", &rule.command)]),
        matching.to_owned(),
        decision.to_owned(),
        t("Applies in every Session, in every workspace.").to_owned(),
    ]
}
