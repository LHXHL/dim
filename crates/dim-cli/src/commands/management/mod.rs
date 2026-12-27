pub(crate) mod command;
pub mod editor;
pub mod hooks;
pub mod models;

pub mod mcp;

pub mod permissions;
pub mod scheduler;
pub mod skills;
pub mod workflow;
pub mod workspace_grants;

use crate::client::Client;
use crate::model::session::{
    ActionKind, Area, Entry, ManagementAction, ManagementEntry, ManagementGroup, ManagementRefusal,
    ManagementRequest, ManagementResult, ManagementView,
};
use crate::ui::i18n::{self, t, tf};

struct Methods {
    catalog: &'static str,
    kinds: &'static [(ActionKind, &'static [&'static str])],
    manages: &'static str,
}

impl Methods {
    fn methods(&self, kind: ActionKind) -> Option<&'static [&'static str]> {
        self.kinds
            .iter()
            .find(|(has, _)| *has == kind)
            .map(|(_, methods)| *methods)
    }
}

const SKILLS: Methods = Methods {
    catalog: "skills.catalog",
    manages: "skills",
    kinds: &[
        (ActionKind::Toggle, &["skills.set_enabled"]),
        (ActionKind::Reload, &["skills.refresh"]),
    ],
};

const HOOKS: Methods = Methods {
    catalog: "hooks.catalog",
    manages: "hooks",
    kinds: &[
        (ActionKind::Toggle, &["hooks.set_enabled"]),
        (ActionKind::Edit, &["hooks.save"]),
        (ActionKind::Reload, &["hooks.catalog"]),
    ],
};

const WORKFLOW: Methods = Methods {
    catalog: "workflow.list",
    manages: "workflow definitions",
    kinds: &[
        (ActionKind::Toggle, &["workflow.enable"]),
        (ActionKind::Reload, &["workflow.list"]),
        (ActionKind::Add, &["workflow.save"]),
        (ActionKind::Run, &["workflow.start"]),
        (ActionKind::Inspect, &["workflow.status"]),
    ],
};

const MCP: Methods = Methods {
    catalog: "mcp.catalog",
    manages: "MCP servers",
    kinds: &[
        (ActionKind::Toggle, &["mcp.set_enabled"]),
        (ActionKind::Edit, &["mcp.update"]),
        (ActionKind::Reload, &["mcp.catalog"]),
        (ActionKind::Add, &["mcp.save"]),
        (ActionKind::Remove, &["mcp.remove"]),
        (ActionKind::Run, &["mcp.test"]),
        (ActionKind::Inspect, &["mcp.inspect"]),
    ],
};

const SCHEDULED: Methods = Methods {
    catalog: "schedule.list",
    manages: "scheduled jobs",
    kinds: &[
        (ActionKind::Toggle, &["schedule.set_enabled"]),
        (ActionKind::Edit, &["schedule.save"]),
        (ActionKind::Reload, &["schedule.list"]),
        (ActionKind::Add, &["schedule.save"]),
        (ActionKind::Remove, &["schedule.delete"]),
        (ActionKind::Run, &["schedule.run_now"]),
        (ActionKind::Inspect, &["schedule.history"]),
    ],
};

const MODELS: Methods = Methods {
    catalog: "provider.management",
    manages: "models",
    kinds: &[
        (ActionKind::Toggle, &["provider.models.set_enabled"]),
        (ActionKind::Edit, &["provider.models.edit"]),
        (ActionKind::Reload, &["provider.management"]),
        (ActionKind::Add, &["provider.models.create"]),
        (ActionKind::Remove, &["provider.models.delete"]),
        (ActionKind::Inspect, &["provider.management"]),
    ],
};

const PERMISSIONS: Methods = Methods {
    catalog: "permission.rules",
    manages: "command rules",
    kinds: &[
        (ActionKind::Reload, &["permission.rules"]),
        (ActionKind::Add, &["permission.set_rules"]),
        (ActionKind::Remove, &["permission.set_rules"]),
    ],
};

const WORKSPACE_GRANTS: Methods = Methods {
    catalog: "workspace.grants.list",
    manages: "workspace grants",
    kinds: &[
        (ActionKind::Reload, &["workspace.grants.list"]),
        (ActionKind::Remove, &["workspace.grants.remove"]),
    ],
};

fn methods_of(area: &Area) -> &'static Methods {
    match area {
        Area::Skills => &SKILLS,
        Area::Hooks => &HOOKS,
        Area::Mcp => &MCP,
        Area::Scheduled => &SCHEDULED,
        Area::Models { .. } => &MODELS,
        Area::Workflow => &WORKFLOW,
        Area::Permissions => &PERMISSIONS,
        Area::WorkspaceGrants => &WORKSPACE_GRANTS,
    }
}

fn kind(action: &ManagementAction) -> Option<ActionKind> {
    match action {
        ManagementAction::List => None,
        ManagementAction::Toggle { .. } => Some(ActionKind::Toggle),
        ManagementAction::Reload => Some(ActionKind::Reload),
        ManagementAction::Save { .. } => Some(ActionKind::Edit),
        ManagementAction::Add { .. } => Some(ActionKind::Add),
        ManagementAction::Remove { .. } => Some(ActionKind::Remove),
        ManagementAction::Run { .. } => Some(ActionKind::Run),
        ManagementAction::Inspect { .. } => Some(ActionKind::Inspect),
    }
}

fn acts_on_the_area(kind: ActionKind) -> bool {
    matches!(kind, ActionKind::Reload | ActionKind::Add)
}

pub(super) fn area_kinds(available: &[ActionKind]) -> Vec<ActionKind> {
    available
        .iter()
        .copied()
        .filter(|kind| acts_on_the_area(*kind))
        .collect()
}

pub(super) fn entry_kinds(available: &[ActionKind]) -> Vec<ActionKind> {
    available
        .iter()
        .copied()
        .filter(|kind| !acts_on_the_area(*kind))
        .collect()
}

pub fn actions(client: &Client, area: &Area) -> Vec<ActionKind> {
    let methods = methods_of(area);
    if !client.supports(&[methods.catalog]) {
        return Vec::new();
    }
    methods
        .kinds
        .iter()
        .filter(|(_, needed)| client.supports(needed))
        .map(|(kind, _)| *kind)
        .collect()
}

pub fn supported(client: &Client, request: &ManagementRequest) -> Result<(), String> {
    match kind(&request.action) {
        Some(kind) => supports_kind(client, &request.area, kind),
        None => {
            let methods = methods_of(&request.area);
            if client.supports(&[methods.catalog]) {
                Ok(())
            } else {
                Err(unsupported(&request.area, None))
            }
        }
    }
}

pub fn supports_kind(client: &Client, area: &Area, kind: ActionKind) -> Result<(), String> {
    let methods = methods_of(area);
    if !client.supports(&[methods.catalog]) {
        return Err(unsupported(area, None));
    }
    match methods.methods(kind) {
        Some(needed) if client.supports(needed) => Ok(()),
        _ => Err(unsupported(area, Some(kind))),
    }
}

pub(crate) fn unsupported(area: &Area, kind: Option<ActionKind>) -> String {
    let methods = methods_of(area);
    let Some(kind) = kind else {
        return tf(
            "This daemon cannot manage {area}.",
            &[("area", t(methods.manages))],
        );
    };
    tf(kind_sentence(kind), &[("area", t(methods.manages))])
}

fn kind_sentence(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::UseSkill => unreachable!("drafting a Skill makes no management request"),
        ActionKind::Toggle => "This daemon lists {area} but cannot toggle them.",
        ActionKind::Edit => "This daemon lists {area} but cannot edit them.",
        ActionKind::Reload => "This daemon lists {area} but cannot reload them.",
        ActionKind::Add => "This daemon lists {area} but cannot add them.",
        ActionKind::Remove => "This daemon lists {area} but cannot remove them.",
        ActionKind::Run => "This daemon lists {area} but cannot run them.",
        ActionKind::Inspect => "This daemon lists {area} but cannot inspect them.",
    }
}

pub fn named_entry(action: &ManagementAction) -> Option<(&str, Option<&str>)> {
    match action {
        ManagementAction::Toggle { id, source, .. }
        | ManagementAction::Remove { id, source }
        | ManagementAction::Run { id, source, .. }
        | ManagementAction::Save {
            id: Some(id),
            source,
            ..
        } => Some((id, source.as_deref())),
        _ => None,
    }
}

pub fn named_id(action: &ManagementAction) -> Option<&str> {
    named_entry(action).map(|(id, _)| id)
}

pub fn entry_name<'a>(view: &'a ManagementView, action: &ManagementAction) -> Option<&'a str> {
    let (id, source) = named_entry(action)?;
    view.groups
        .iter()
        .flat_map(|group| &group.entries)
        .find(|entry| {
            entry.id == id && source.is_none_or(|source| entry.source.as_deref() == Some(source))
        })
        .map(|entry| entry.label.as_str())
}

pub fn applied_line(action: &ManagementAction, name: Option<&str>) -> String {
    match action {
        ManagementAction::Toggle { id, enabled, .. } => tf(
            if *enabled {
                "Enabled {name}."
            } else {
                "Disabled {name}."
            },
            &[("name", name.unwrap_or(id))],
        ),
        ManagementAction::Save { id: Some(id), .. } => {
            tf("Saved {name}.", &[("name", name.unwrap_or(id))])
        }
        ManagementAction::Save { id: None, .. } => t("Saved.").to_owned(),
        ManagementAction::Remove { id, .. } => {
            tf("Removed {name}.", &[("name", name.unwrap_or(id))])
        }
        ManagementAction::Reload => t("Reloaded.").to_owned(),
        ManagementAction::Add { .. } => t("Added.").to_owned(),
        ManagementAction::Run { id, .. } => tf("Ran {name}.", &[("name", name.unwrap_or(id))]),
        ManagementAction::List | ManagementAction::Inspect { .. } => {
            unreachable!("a read does not report an applied action")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLine {
    pub session_id: String,
    pub branch_id: String,
}

pub fn use_language(code: &str) {
    if let Some(locale) = i18n::Locale::from_code(code) {
        i18n::set(locale);
    }
}

fn named(workspace: Option<&str>) -> &str {
    workspace.expect("a request for this area names the workspace")
}

pub struct Applied {
    pub result: ManagementResult,
    pub skills: Option<Vec<Entry>>,
}

pub async fn apply(
    client: &mut Client,
    request: &ManagementRequest,
    workspace: Option<&str>,
    line: Option<&SessionLine>,
) -> Applied {
    if let Err(error) = supported(client, request) {
        return Applied {
            result: ManagementResult::Refused(ManagementRefusal::Refused(error)),
            skills: None,
        };
    }
    let actions = actions(client, &request.area);
    let mut entries = None;
    let result = match &request.area {
        Area::Skills => match skills::apply(client, &request.action, named(workspace)).await {
            skills::Outcome::Catalog(catalog) => {
                entries = Some(catalog.entries.clone());
                ManagementResult::View {
                    view: Box::new(skills::view(&catalog, &actions)),
                    note: None,
                }
            }
            skills::Outcome::ReadFailed(error) => ManagementResult::Applied {
                note: None,
                read_error: error,
            },
            skills::Outcome::Refused(message) => {
                ManagementResult::Refused(ManagementRefusal::Refused(message))
            }
        },
        Area::Hooks => match hooks::apply(client, &request.action, named(workspace)).await {
            Ok(catalog) => ManagementResult::View {
                view: Box::new(hooks::view(&catalog, &actions)),
                note: None,
            },
            Err(hooks::Failure::ReadFailed(error)) => ManagementResult::Applied {
                note: None,
                read_error: error,
            },
            Err(hooks::Failure::Refused(message)) => {
                ManagementResult::Refused(ManagementRefusal::Refused(message))
            }
            Err(hooks::Failure::Conflict { message, catalog }) => {
                ManagementResult::Refused(ManagementRefusal::Conflict {
                    message,
                    view: catalog.map(|catalog| Box::new(hooks::view(&catalog, &actions))),
                })
            }
        },
        Area::Workflow => {
            match workflow::apply(client, &request.action, named(workspace), line).await {
                Ok(workflow::Answer::Scripts { listing, note }) => ManagementResult::View {
                    view: Box::new(workflow::view(&listing, &actions, named(workspace))),
                    note,
                },
                Ok(workflow::Answer::Detail(detail)) => ManagementResult::Detail(detail),
                Err(workflow::Failure::ReadFailed { note, error }) => ManagementResult::Applied {
                    note,
                    read_error: error,
                },
                Err(workflow::Failure::Refused(message)) => {
                    ManagementResult::Refused(ManagementRefusal::Refused(message))
                }
            }
        }
        Area::Mcp => match mcp::apply(client, &request.action, named(workspace)).await {
            Ok(mcp::Answer::Area { catalog, note }) => {
                let view = mcp::view(client, named(workspace), &catalog, &actions).await;
                ManagementResult::View {
                    view: Box::new(view),
                    note,
                }
            }
            Ok(mcp::Answer::Tools { id, tools }) => {
                ManagementResult::Detail(mcp::tools_detail(&id, &tools))
            }
            Ok(mcp::Answer::Detail(detail)) => ManagementResult::Detail(detail),
            Err(mcp::Failure::ReadFailed { note, error }) => ManagementResult::Applied {
                note,
                read_error: error,
            },
            Err(mcp::Failure::Refused(message)) => {
                ManagementResult::Refused(ManagementRefusal::Refused(message))
            }
            Err(mcp::Failure::Conflict { message, catalog }) => {
                let view = match catalog {
                    Ok(catalog) => Ok(Box::new(
                        mcp::view(client, named(workspace), &catalog, &actions).await,
                    )),
                    Err(error) => Err(error),
                };
                ManagementResult::Refused(ManagementRefusal::Conflict { message, view })
            }
        },
        Area::Scheduled => match scheduler::apply(client, &request.action).await {
            Ok(scheduler::Answer::Jobs { catalog, note }) => ManagementResult::View {
                view: Box::new(scheduler::view(&catalog, &actions, workspace)),
                note,
            },
            Ok(scheduler::Answer::Detail(detail)) => ManagementResult::Detail(detail),
            Err(scheduler::Failure::ReadFailed { note, error }) => ManagementResult::Applied {
                note,
                read_error: error,
            },
            Err(scheduler::Failure::Refused(message)) => {
                ManagementResult::Refused(ManagementRefusal::Refused(message))
            }
            Err(scheduler::Failure::Conflict { message, catalog }) => {
                ManagementResult::Refused(ManagementRefusal::Conflict {
                    message,
                    view: catalog
                        .map(|catalog| Box::new(scheduler::view(&catalog, &actions, workspace))),
                })
            }
        },
        Area::Models { provider_id } => {
            match models::apply(client, provider_id, &request.action).await {
                Ok(models::Answer::Provider { provider, note }) => ManagementResult::View {
                    view: Box::new(models::view(&provider, &actions)),
                    note,
                },
                Ok(models::Answer::Detail(detail)) => ManagementResult::Detail(detail),
                Err(models::Failure::ReadFailed { note, error }) => ManagementResult::Applied {
                    note,
                    read_error: error,
                },
                Err(models::Failure::Refused(message)) => {
                    ManagementResult::Refused(ManagementRefusal::Refused(message))
                }
                Err(models::Failure::Conflict { message, provider }) => {
                    ManagementResult::Refused(ManagementRefusal::Conflict {
                        message,
                        view: provider.map(|provider| Box::new(models::view(&provider, &actions))),
                    })
                }
            }
        }
        Area::Permissions => match permissions::apply(client, &request.action).await {
            Ok(permissions::Answer::Rules { rules, note }) => ManagementResult::View {
                view: Box::new(permissions::view(&rules, &actions)),
                note,
            },
            Err(permissions::Failure::Refused(message)) => {
                ManagementResult::Refused(ManagementRefusal::Refused(message))
            }
            Err(permissions::Failure::Conflict { message, rules }) => {
                ManagementResult::Refused(ManagementRefusal::Conflict {
                    message,
                    view: Ok(Box::new(permissions::view(&rules, &actions))),
                })
            }
        },
        Area::WorkspaceGrants => {
            match workspace_grants::apply(client, &request.action, named(workspace)).await {
                Ok(workspace_grants::Answer::Grants { grants, note }) => ManagementResult::View {
                    view: Box::new(workspace_grants::view(&grants, &actions)),
                    note,
                },
                Err(workspace_grants::Failure::Refused(message)) => {
                    ManagementResult::Refused(ManagementRefusal::Refused(message))
                }
            }
        }
    };
    Applied {
        result,
        skills: entries,
    }
}

#[derive(Default)]
struct Groups(Vec<ManagementGroup>);

impl Groups {
    fn push(&mut self, heading: &str, entry: ManagementEntry) {
        match self.0.iter_mut().find(|group| group.heading == heading) {
            Some(group) => group.entries.push(entry),
            None => self.0.push(ManagementGroup {
                heading: heading.to_owned(),
                entries: vec![entry],
            }),
        }
    }

    fn into_vec(self) -> Vec<ManagementGroup> {
        self.0
    }
}
