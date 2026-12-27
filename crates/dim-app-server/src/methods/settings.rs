use crate::{
    methods::ManagementMethods,
    protocol::Empty,
    settings::{
        DeclaredSource, DeclaredSources, ReadUser, ReplaceUser, Settings, SettingsFaceError,
        SettingsSnapshot,
    },
};
use dim_agent_capabilities::{
    host::cancelled_on,
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

#[derive(Serialize)]
struct SourcesReply {
    dialect: &'static str,
    sources: Vec<SourceListing>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceListing {
    source: String,
    schema: Value,
    scopes: Vec<&'static str>,
    user_only: Vec<String>,
    write_only: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RedactedSnapshot {
    revision: String,
    document: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    write_only_set: Vec<String>,
}

fn redact_sandbox_snapshot(mut snapshot: SettingsSnapshot<Value>) -> RedactedSnapshot {
    let mut write_only_set = Vec::new();
    if let Some(e2b) = snapshot
        .document
        .get_mut("e2b")
        .and_then(Value::as_object_mut)
        && let Some(raw) = e2b.remove("apiKey")
        && raw.as_str().is_some_and(|value| !value.trim().is_empty())
    {
        write_only_set.push("/e2b/apiKey".to_owned());
    }
    RedactedSnapshot {
        revision: snapshot.revision,
        document: snapshot.document,
        write_only_set,
    }
}

fn prepare_sandbox_update(document: &mut Value, existing: Option<&Value>) {
    let Some(e2b) = document.get_mut("e2b").and_then(Value::as_object_mut) else {
        return;
    };
    match e2b.get("apiKey") {
        None => {
            if let Some(existing_key) = existing
                .and_then(|doc| doc.get("e2b"))
                .and_then(|section| section.get("apiKey"))
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
            {
                e2b.insert("apiKey".into(), Value::String(existing_key.to_owned()));
            }
        }
        Some(Value::Null) => {
            e2b.remove("apiKey");
        }
        Some(Value::String(value)) if value.trim().is_empty() => {
            e2b.remove("apiKey");
        }
        Some(_) => {}
    }
}

#[derive(Serialize)]
struct ProjectsReply {
    projects: Vec<ProjectListing>,
}

#[derive(Serialize)]
struct ProjectListing {
    root: usize,
    cwd: String,
}

impl From<DeclaredSource> for SourceListing {
    fn from(declared: DeclaredSource) -> Self {
        let mut scopes = vec!["user"];
        if declared.project {
            scopes.push("project");
        }
        Self {
            source: declared.id.source,
            schema: declared.schema,
            scopes,
            user_only: declared.user_only,
            write_only: declared.write_only_hint,
        }
    }
}

fn wire(error: SettingsFaceError, document_from_client: bool) -> RpcError {
    let kind = match &error {
        SettingsFaceError::InvalidScope { .. } => {
            return RpcError::invalid(error.to_string());
        }
        SettingsFaceError::InvalidDocument { .. } if document_from_client => {
            return RpcError::invalid(error.to_string());
        }
        SettingsFaceError::Closed => return RpcError::reloading(),
        SettingsFaceError::Cancelled => "operation_interrupted",
        SettingsFaceError::UnknownSource => "settings_unknown_source",
        SettingsFaceError::Conflict => "settings_conflict",
        SettingsFaceError::Unsynced { .. } => "settings_unsynced",
        _ => "settings_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

pub struct SettingsMethodsPlugin {
    service: Key<Settings>,
    methods: Key<ManagementMethods>,
}
impl SettingsMethodsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            service: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for SettingsMethodsPlugin {
    fn name(&self) -> &str {
        "SettingsMethods"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.service.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let service = ctx.require_at(&self.service)?;
            let methods = ctx.require_at(&self.methods)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "settings",
                vec![
                    MethodDecl::new("settings.read", false, Interruption::Report),
                    MethodDecl::new("settings.update", true, Interruption::Report),
                    MethodDecl::new("settings.sources", false, Interruption::Report),
                    MethodDecl::new("settings.projects", false, Interruption::Report),
                ],
                Arc::new(move |call, stopping, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let service = service.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "settings.read" => {
                                let request: ReadUser = params(value)?;
                                let is_sandbox =
                                    request.source == crate::environment::sandbox_settings::SOURCE;
                                let snapshot = service
                                    .read_user(request, cancelled_on(&stopping))
                                    .await
                                    .map_err(|error| wire(error, false))?;
                                if is_sandbox {
                                    reply(redact_sandbox_snapshot(snapshot))
                                } else {
                                    reply(snapshot)
                                }
                            }
                            "settings.update" => {
                                let mut update: ReplaceUser = params(value)?;
                                let is_sandbox =
                                    update.source == crate::environment::sandbox_settings::SOURCE;
                                if is_sandbox {
                                    let existing = service
                                        .read_user(
                                            ReadUser {
                                                source: update.source.clone(),
                                                scope: update.scope,
                                            },
                                            cancelled_on(&stopping),
                                        )
                                        .await
                                        .ok();
                                    prepare_sandbox_update(
                                        &mut update.document,
                                        existing.as_ref().map(|snap| &snap.document),
                                    );
                                }
                                let snapshot = service
                                    .replace_user(update, cancelled_on(&stopping))
                                    .await
                                    .map_err(|error| wire(error, true))?;
                                if is_sandbox {
                                    reply(redact_sandbox_snapshot(snapshot))
                                } else {
                                    reply(snapshot)
                                }
                            }
                            "settings.sources" => {
                                let _: Empty = params(value)?;
                                reply(SourcesReply {
                                    dialect: DIALECT,
                                    sources: service
                                        .declared_sources(DeclaredSources { instance: None })
                                        .into_iter()
                                        .map(SourceListing::from)
                                        .collect(),
                                })
                            }
                            "settings.projects" => {
                                let _: Empty = params(value)?;
                                reply(ProjectsReply {
                                    projects: service
                                        .authorized_projects()
                                        .into_iter()
                                        .map(|project| ProjectListing {
                                            root: project.root,
                                            cwd: project.cwd,
                                        })
                                        .collect(),
                                })
                            }
                            _ => unreachable!("registered settings management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
