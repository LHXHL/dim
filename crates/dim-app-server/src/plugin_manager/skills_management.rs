use crate::{
    methods::{ManagementMethods, SelectionScope},
    plugin_manager::{
        PluginError,
        acquire::{self, Staging},
    },
    protocol::{canonical_cwd, optional_non_null},
    settings::{
        Settings, SettingsError, SettingsFaceError, SettingsScope, SettingsSnapshot,
        SourceDeclaration,
    },
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_capabilities::skills::{
    InstallOutcome, RefreshTarget, Replace, SelectedSkill, SkillPreview, SkillStatus,
    SkillsCatalog, SkillsError, SkillsFaceError, SkillsManagement, selection_path,
    valid_installation_id,
};
use dim_agent_capabilities::{
    host_platform::HostPlatform,
    skills::settings::{
        SOURCE, SettingsVersion, SkillInstallSource, SkillInstallation, SkillSettings,
        SkillSettingsError, SkillSettingsSnapshot,
    },
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

const STAGING: &str = ".agents/.staging";

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SkillDocument {
    disabled_skill_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    enabled_project_skill_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    plugin_skills: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    installations: BTreeMap<String, SkillInstallation>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}
impl SkillDocument {
    fn validate(&self) -> crate::settings::Result<()> {
        if self.extra.contains_key("disabledSkillIds")
            || self.extra.contains_key("enabledProjectSkillIds")
            || self.extra.contains_key("pluginSkills")
            || self.extra.contains_key("installations")
        {
            return Err(SettingsError::Invalid("reserved Skill configuration field"));
        }
        if self
            .disabled_skill_ids
            .iter()
            .chain(&self.enabled_project_skill_ids)
            .any(|id| id.trim().is_empty())
        {
            return Err(SettingsError::Invalid("empty Skill id"));
        }
        if self
            .plugin_skills
            .iter()
            .any(|(plugin, root)| plugin.trim().is_empty() || !root.is_absolute())
        {
            return Err(SettingsError::Invalid("invalid plugin Skills root"));
        }
        for (id, installation) in &self.installations {
            if !valid_installation_id(id) {
                return Err(SettingsError::Invalid("invalid Skill installation id"));
            }
            if installation.skills.is_empty() {
                return Err(SettingsError::Invalid("Skill installation selects nothing"));
            }
            if installation
                .skills
                .iter()
                .any(|path| selection_path(path).is_none())
            {
                return Err(SettingsError::Invalid(
                    "invalid Skill installation selection path",
                ));
            }
            if let SkillInstallSource::Path { path } = &installation.source
                && !path.is_absolute()
            {
                return Err(SettingsError::Invalid(
                    "Skill installation source path is not absolute",
                ));
            }
        }
        Ok(())
    }
}

fn check_skill_document(value: &serde_json::Value) -> Result<(), &'static str> {
    let document: SkillDocument =
        serde_json::from_value(value.clone()).map_err(|_| "invalid Skill settings document")?;
    document
        .validate()
        .map_err(|error| error.reason().unwrap_or("invalid Skill settings document"))
}

fn skill_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "skills.json".into(),
        project_file: None,
        schema: serde_json::json!({
            "type": "object",
            "properties": {
                "disabledSkillIds": { "type": "array", "default": [] },
                "enabledProjectSkillIds": { "type": "array" },
                "pluginSkills": { "type": "object" },
                "installations": { "type": "object" }
            }
        }),
        user_only: Vec::new(),
    }
}

async fn read_skill_document(
    settings: &Settings,
    cancel: &CancellationToken,
) -> std::result::Result<SettingsSnapshot<SkillDocument>, SkillSettingsError> {
    let snapshot = crate::settings::read_private(settings, SOURCE, SettingsScope::User, cancel)
        .await
        .map_err(SettingsFaceError::from)
        .map_err(settings_face_error)?;
    let document: SkillDocument = serde_json::from_value(snapshot.document)
        .map_err(|error| SkillSettingsError::Failed(error.to_string()))?;
    Ok(SettingsSnapshot {
        revision: snapshot.revision,
        document,
    })
}

async fn replace_skill_document(
    settings: &Settings,
    expected_revision: &str,
    document: SkillDocument,
    cancel: &CancellationToken,
) -> std::result::Result<SettingsSnapshot<SkillDocument>, SkillSettingsError> {
    let value = serde_json::to_value(document)
        .map_err(|error| SkillSettingsError::Failed(error.to_string()))?;
    let snapshot = crate::settings::replace_private(
        settings,
        SOURCE,
        SettingsScope::User,
        expected_revision,
        value,
        cancel,
    )
    .await
    .map_err(SettingsFaceError::from)
    .map_err(settings_face_error)?;
    let document: SkillDocument = serde_json::from_value(snapshot.document)
        .map_err(|error| SkillSettingsError::Failed(error.to_string()))?;
    Ok(SettingsSnapshot {
        revision: snapshot.revision,
        document,
    })
}

fn settings_face_error(error: SettingsFaceError) -> SkillSettingsError {
    match error {
        SettingsFaceError::Conflict => SkillSettingsError::Conflict,
        SettingsFaceError::Invalid | SettingsFaceError::InvalidDocument { .. } => {
            SkillSettingsError::Invalid(error.to_string())
        }
        SettingsFaceError::Closed => SkillSettingsError::Closed,
        SettingsFaceError::Cancelled => SkillSettingsError::Cancelled,
        error => SkillSettingsError::Failed(error.to_string()),
    }
}

struct SkillStorage {
    settings: Arc<Settings>,
}
impl SkillSettings for SkillStorage {
    fn skills(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SkillSettingsSnapshot, SkillSettingsError>> {
        Box::pin(async move {
            let snapshot = loop {
                let mut current = read_skill_document(&self.settings, &cancel).await?;
                let mut upgraded = false;
                for record in current.document.installations.values_mut() {
                    if record.instance_id.is_nil() {
                        record.instance_id = uuid::Uuid::new_v4();
                        upgraded = true;
                    }
                }
                if !upgraded {
                    break current;
                }
                match replace_skill_document(
                    &self.settings,
                    &current.revision,
                    current.document,
                    &cancel,
                )
                .await
                {
                    Ok(saved) => break saved,
                    Err(SkillSettingsError::Conflict) => continue,
                    Err(error) => return Err(error),
                }
            };
            Ok(SkillSettingsSnapshot {
                version: snapshot.revision,
                disabled: snapshot.document.disabled_skill_ids.into_iter().collect(),
                enabled_project: snapshot
                    .document
                    .enabled_project_skill_ids
                    .into_iter()
                    .collect(),
                plugins: snapshot.document.plugin_skills,
                installations: snapshot.document.installations,
            })
        })
    }
    fn update_skills(
        self: Arc<Self>,
        expected: SettingsVersion,
        id: String,
        enabled: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<SettingsVersion, SkillSettingsError>> {
        Box::pin(async move {
            if id.trim().is_empty() {
                return Err(SkillSettingsError::Invalid("empty Skill id".into()));
            }
            let current = read_skill_document(&self.settings, &cancel).await?;
            if current.revision != expected {
                return Err(SkillSettingsError::Conflict);
            }
            let mut document = current.document;
            if id.starts_with("workspace:") {
                let stale_disabled = document.disabled_skill_ids.contains(&id);
                let currently_enabled = document.enabled_project_skill_ids.contains(&id);
                if currently_enabled == enabled && !stale_disabled {
                    return Ok(current.revision);
                }
                document.disabled_skill_ids.retain(|value| value != &id);
                if enabled {
                    if !currently_enabled {
                        document.enabled_project_skill_ids.push(id);
                    }
                } else {
                    document
                        .enabled_project_skill_ids
                        .retain(|value| value != &id);
                }
            } else {
                if document.disabled_skill_ids.contains(&id) != enabled {
                    return Ok(current.revision);
                }
                if enabled {
                    document.disabled_skill_ids.retain(|value| value != &id);
                } else {
                    document.disabled_skill_ids.push(id);
                }
            }
            Ok(
                replace_skill_document(&self.settings, &expected, document, &cancel)
                    .await?
                    .revision,
            )
        })
    }
    fn set_plugin(
        self: Arc<Self>,
        plugin: String,
        root: Option<PathBuf>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<SettingsVersion, SkillSettingsError>> {
        Box::pin(async move { SkillStorage::set_plugin(&self, plugin, root, cancel).await })
    }
    fn set_installation(
        self: Arc<Self>,
        id: String,
        installation: Option<SkillInstallation>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<SettingsVersion, SkillSettingsError>> {
        Box::pin(
            async move { SkillStorage::set_installation(&self, id, installation, cancel).await },
        )
    }
}
impl SkillStorage {
    async fn set_plugin(
        &self,
        plugin: String,
        root: Option<PathBuf>,
        cancel: CancellationToken,
    ) -> Result<SettingsVersion, SkillSettingsError> {
        loop {
            let current = read_skill_document(&self.settings, &cancel).await?;
            let mut document = current.document;
            let unchanged = match &root {
                Some(root) => document.plugin_skills.get(&plugin) == Some(root),
                None => !document.plugin_skills.contains_key(&plugin),
            };
            if unchanged {
                return Ok(current.revision);
            }
            match &root {
                Some(root) => document.plugin_skills.insert(plugin.clone(), root.clone()),
                None => document.plugin_skills.remove(&plugin),
            };
            match replace_skill_document(&self.settings, &current.revision, document, &cancel).await
            {
                Ok(snapshot) => return Ok(snapshot.revision),
                Err(SkillSettingsError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
    }

    async fn set_installation(
        &self,
        id: String,
        installation: Option<SkillInstallation>,
        cancel: CancellationToken,
    ) -> Result<SettingsVersion, SkillSettingsError> {
        loop {
            let current = read_skill_document(&self.settings, &cancel).await?;
            let mut document = current.document;
            let unchanged = match &installation {
                Some(installation) => document.installations.get(&id) == Some(installation),
                None => !document.installations.contains_key(&id),
            };
            if unchanged {
                return Ok(current.revision);
            }
            match &installation {
                Some(installation) => document
                    .installations
                    .insert(id.clone(), installation.clone()),
                None => document.installations.remove(&id),
            };
            match replace_skill_document(&self.settings, &current.revision, document, &cancel).await
            {
                Ok(snapshot) => return Ok(snapshot.revision),
                Err(SkillSettingsError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetSkillEnabled {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwd: Option<String>,
    pub id: String,
    pub enabled: bool,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_instance_id: Option<String>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillEntry {
    pub id: String,
    pub source: String,
    pub name: String,
    pub description: String,
    pub file_path: String,
    pub allowed_tools: Vec<String>,
    pub model_invocable: bool,
    pub user_invocable: bool,
    pub enabled: bool,
    pub shadowed_by: Option<String>,
}
#[derive(Debug, Serialize)]
pub struct SkillIssue {
    pub path: String,
    pub message: String,
}
#[derive(Debug, Serialize)]
pub struct SkillsCatalogResult {
    pub version: u64,
    pub entries: Vec<SkillEntry>,
    pub issues: Vec<SkillIssue>,
}
#[derive(Debug, Serialize)]
pub struct SkillsRefreshResult {
    pub version: u64,
    pub issues: Vec<SkillIssue>,
}
#[derive(Debug, Serialize)]
pub struct SkillsVersion {
    pub version: u64,
}

#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum SourceParams {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref", default)]
        reference: Option<String>,
    },
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewParams {
    pub source: SourceParams,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub cwd: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallParams {
    pub source: SourceParams,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub id: Option<String>,
    pub skills: Vec<SelectedSkillParams>,
    #[serde(default)]
    pub overwrite: bool,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectedSkillParams {
    pub path: String,
    pub revision: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallationParams {
    pub id: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub expected_instance_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum SourceReply {
    Path {
        path: String,
    },
    Git {
        git: String,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        commit: String,
    },
}
impl From<&SkillInstallSource> for SourceReply {
    fn from(source: &SkillInstallSource) -> Self {
        match source {
            SkillInstallSource::Path { path } => Self::Path {
                path: path.to_string_lossy().into_owned(),
            },
            SkillInstallSource::Git {
                git,
                reference,
                commit,
            } => Self::Git {
                git: acquire::git_url_safe(git),
                reference: reference.clone(),
                commit: commit.clone(),
            },
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSkill {
    pub path: String,
    pub name: String,
    pub description: String,
    pub revision: String,
}
#[derive(Debug, Serialize)]
pub struct PreviewNamed {
    pub path: String,
    pub name: String,
    pub by: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillsPreviewResult {
    pub source: SourceReply,
    pub skills: Vec<PreviewSkill>,
    pub conflicts: Vec<PreviewNamed>,
    pub shadows: Vec<PreviewNamed>,
    pub issues: Vec<SkillIssue>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationSkill {
    pub path: String,
    pub id: String,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationReply {
    pub id: String,
    pub instance_id: uuid::Uuid,
    pub source: SourceReply,
    pub revision: String,
    pub skills: Vec<InstallationSkill>,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallResult {
    pub installation: InstallationReply,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<InstallationReply>,
    pub version: u64,
    pub issues: Vec<SkillIssue>,
}
#[derive(Debug, Serialize)]
pub struct InstallationsResult {
    pub installations: Vec<InstallationReply>,
}

fn installation(id: &str, record: &SkillInstallation) -> InstallationReply {
    InstallationReply {
        id: id.to_owned(),
        instance_id: record.instance_id,
        source: SourceReply::from(&record.source),
        revision: record.revision.clone(),
        skills: record
            .skills
            .iter()
            .map(|path| InstallationSkill {
                path: path.clone(),
                id: format!("user:{id}/{path}"),
            })
            .collect(),
    }
}

pub(crate) fn skills_error(error: SkillsError) -> RpcError {
    if matches!(error, SkillsError::Closed) {
        return RpcError::reloading();
    }
    let kind = error.code();
    RpcError::app(-32000, kind, error.to_string())
}

pub(crate) fn skills_face_error(error: SkillsFaceError) -> RpcError {
    if matches!(error, SkillsFaceError::Closed) {
        return RpcError::reloading();
    }
    RpcError::app(-32000, error.code(), error.to_string())
}

fn issue(issue: dim_agent_capabilities::skills::SkillIssue) -> SkillIssue {
    use dim_agent_capabilities::skills::SkillIssue as Source;
    match issue {
        Source::InvalidManifest { path, reason } | Source::Unreadable { path, reason } => {
            SkillIssue {
                path: path.to_string_lossy().into_owned(),
                message: reason,
            }
        }
        Source::RootUnreadable { root, reason } => SkillIssue {
            path: root.to_string_lossy().into_owned(),
            message: reason,
        },
        Source::ScanLimitReached { root } => SkillIssue {
            path: root.to_string_lossy().into_owned(),
            message: "Skill scan limit reached".into(),
        },
    }
}

fn invalid(message: &str) -> RpcError {
    RpcError::app(-32000, "skills_source_invalid", message)
}

fn acquire_error(error: PluginError) -> RpcError {
    match error.code {
        "invalid_source" | "invalid_id" | "invalid_manifest" => invalid(
            "Use an absolute directory or an https:// or ssh:// Git URL; check the source and ref",
        ),
        _ => RpcError::app(
            -32000,
            "skills_acquire_failed",
            "Skill source acquisition failed; check access and filesystem permissions",
        ),
    }
}

fn clean_staging(home: &Path) {
    let mut path = home.to_owned();
    for part in STAGING.split('/') {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            _ => return,
        }
    }
    let _ = std::fs::remove_dir_all(&path);
}

struct Acquired {
    source: SkillInstallSource,
    root: PathBuf,
    staging: Option<Staging>,
}
impl Acquired {
    fn operation_dir(&mut self, home: &Path) -> Result<&Path, RpcError> {
        if self.staging.is_none() {
            self.staging = Some(Staging::in_root(&home.join(STAGING)).map_err(acquire_error)?);
        }
        Ok(self
            .staging
            .as_ref()
            .expect("the staging directory just created")
            .path())
    }
}

async fn acquire(params: SourceParams, home: &Path) -> Result<Acquired, RpcError> {
    match params {
        SourceParams::Path { path } => {
            if !path.is_absolute() {
                return Err(invalid("Use an absolute source directory"));
            }
            let root = tokio::fs::canonicalize(&path)
                .await
                .map_err(|_| invalid("The source directory does not exist"))?;
            let meta = tokio::fs::metadata(&root)
                .await
                .map_err(|_| invalid("The source directory cannot be read"))?;
            if !meta.is_dir() {
                return Err(invalid("The source is not a directory"));
            }
            acquire::check_links(&root, &root).map_err(acquire_error)?;
            Ok(Acquired {
                source: SkillInstallSource::Path { path: root.clone() },
                root,
                staging: None,
            })
        }
        SourceParams::Git { git, reference } => {
            acquire::check_git_url(&git).map_err(acquire_error)?;
            if let Some(reference) = &reference {
                acquire::check_ref(reference).map_err(acquire_error)?;
            }
            let staging = Staging::in_root(&home.join(STAGING)).map_err(acquire_error)?;
            let commit = acquire::clone(&git, reference.as_deref(), &staging)
                .await
                .map_err(acquire_error)?;
            let root = tokio::fs::canonicalize(acquire::work_dir(&staging))
                .await
                .map_err(|_| invalid("The acquired source cannot be read"))?;
            Ok(Acquired {
                source: SkillInstallSource::Git {
                    git,
                    reference,
                    commit,
                },
                root,
                staging: Some(staging),
            })
        }
    }
}

fn recorded(source: &SkillInstallSource) -> SourceParams {
    match source {
        SkillInstallSource::Path { path } => SourceParams::Path { path: path.clone() },
        SkillInstallSource::Git { git, reference, .. } => SourceParams::Git {
            git: git.clone(),
            reference: reference.clone(),
        },
    }
}

pub struct SkillsCatalogPlugin {
    platform: Key<HostPlatform>,
    settings: Key<Settings>,
    methods: Key<ManagementMethods>,
    parts: Key<dim_agent_runtime::PartRegistry>,
    instructions: Option<Key<dim_agent_capabilities::prompt::settings::PromptSettings>>,
}
impl SkillsCatalogPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            platform: names.key()?,
            settings: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            instructions: names
                .registered::<dim_agent_capabilities::prompt::settings::PromptSettings>()
                .then(|| names.key::<dim_agent_capabilities::prompt::settings::PromptSettings>())
                .transpose()?,
        })
    }
}
impl DynPlugin for SkillsCatalogPlugin {
    fn name(&self) -> &str {
        "SkillsCatalog"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.platform.erase(),
            self.settings.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            let home = PathBuf::from(
                platform
                    .info()
                    .await
                    .map_err(|error| rutis::Error::msg(error.to_string()))?
                    .home,
            );
            clean_staging(&home);
            crate::settings::register_private_checked(
                &settings,
                ctx,
                skill_declaration(),
                check_skill_document,
            )?;
            let settings: Arc<dyn SkillSettings> = Arc::new(SkillStorage { settings });
            let catalog = dim_agent_capabilities::skills::SkillsCatalogPlugin::mount(
                ctx,
                platform,
                settings,
                self.instructions.clone(),
            )
            .await?;
            let management = Arc::new(SkillsManagement::new(catalog.clone()));
            ctx.provide_at(
                dim_agent_capabilities::skills::management_key(),
                management.clone(),
            )?;
            ctx.provide_as::<SkillsCatalog>(catalog)?;
            dim_agent_capabilities::skills::register_parts(ctx, &parts)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "skills",
                [
                    "skills.catalog",
                    "skills.set_enabled",
                    "skills.refresh",
                    "skills.preview",
                    "skills.install",
                    "skills.update",
                    "skills.remove",
                    "skills.installations",
                ]
                .into_iter()
                .map(|name| {
                    MethodDecl::new(
                        name,
                        !matches!(
                            name,
                            "skills.catalog" | "skills.preview" | "skills.installations"
                        ),
                        Interruption::Report,
                    )
                })
                .collect(),
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let management = management.clone();
                    let home = home.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "skills.catalog" => {
                                let p: SelectionScope = params(value)?;
                                let cwd = match p.cwd {
                                    Some(cwd) => Some(canonical_cwd(&cwd).await?),
                                    None => None,
                                };
                                let view = management
                                    .query(cwd.as_deref())
                                    .await
                                    .map_err(skills_error)?;
                                reply(SkillsCatalogResult {
                                    version: view.version,
                                    entries: view
                                        .entries
                                        .into_iter()
                                        .map(|entry| SkillEntry {
                                            id: entry.definition.id.clone(),
                                            source: entry.source.to_string(),
                                            name: entry.definition.name.clone(),
                                            description: entry.definition.description.clone(),
                                            file_path: entry
                                                .definition
                                                .file_path
                                                .to_string_lossy()
                                                .into_owned(),
                                            allowed_tools: entry.definition.allowed_tools.clone(),
                                            model_invocable: entry.definition.model_invocable,
                                            user_invocable: entry.definition.user_invocable,
                                            enabled: entry.enabled,
                                            shadowed_by: match entry.status {
                                                SkillStatus::Active => None,
                                                SkillStatus::Shadowed { by } => Some(by),
                                            },
                                        })
                                        .collect(),
                                    issues: view.issues.into_iter().map(issue).collect(),
                                })
                            }
                            "skills.set_enabled" => {
                                let p: SetSkillEnabled = params(value)?;
                                if p.id.trim().is_empty() {
                                    return Err(RpcError::invalid("id must not be empty"));
                                }
                                let cwd = match p.cwd {
                                    Some(cwd) => Some(canonical_cwd(&cwd).await?),
                                    None => None,
                                };
                                let (_, version) = management
                                    .set_enabled_if(
                                        &p.id,
                                        p.enabled,
                                        cwd.as_deref(),
                                        p.expected_instance_id.as_deref(),
                                    )
                                    .await
                                    .map_err(skills_error)?;
                                reply(SkillsVersion { version })
                            }
                            "skills.refresh" => {
                                let p: SelectionScope = params(value)?;
                                let project = match p.cwd {
                                    Some(cwd) => Some(canonical_cwd(&cwd).await?),
                                    None => None,
                                };
                                let (version, issues) = management
                                    .refresh(RefreshTarget {
                                        user: true,
                                        project,
                                    })
                                    .await
                                    .map_err(skills_error)?;
                                reply(SkillsRefreshResult {
                                    version,
                                    issues: issues.into_iter().map(issue).collect(),
                                })
                            }
                            "skills.preview" => {
                                let p: PreviewParams = params(value)?;
                                let cwd = match p.cwd {
                                    Some(cwd) => Some(canonical_cwd(&cwd).await?),
                                    None => None,
                                };
                                let acquired = acquire(p.source, &home).await?;
                                let id = p.id.unwrap_or_else(|| acquired.source.default_id());
                                let preview: SkillPreview = management
                                    .preview(&acquired.root, &id, cwd.as_deref())
                                    .await
                                    .map_err(skills_error)?;
                                reply(SkillsPreviewResult {
                                    source: SourceReply::from(&acquired.source),
                                    skills: preview
                                        .skills
                                        .into_iter()
                                        .map(|skill| PreviewSkill {
                                            path: skill.path,
                                            name: skill.name,
                                            description: skill.description,
                                            revision: skill.revision,
                                        })
                                        .collect(),
                                    conflicts: preview
                                        .conflicts
                                        .into_iter()
                                        .map(|conflict| PreviewNamed {
                                            path: conflict.path,
                                            name: conflict.name,
                                            by: conflict.by,
                                        })
                                        .collect(),
                                    shadows: preview
                                        .shadows
                                        .into_iter()
                                        .map(|shadow| PreviewNamed {
                                            path: shadow.path,
                                            name: shadow.name,
                                            by: shadow.by,
                                        })
                                        .collect(),
                                    issues: preview.issues.into_iter().map(issue).collect(),
                                })
                            }
                            "skills.install" => {
                                let p: InstallParams = params(value)?;
                                let mut acquired = acquire(p.source, &home).await?;
                                let id = p.id.unwrap_or_else(|| acquired.source.default_id());
                                let selection: Vec<SelectedSkill> = p
                                    .skills
                                    .into_iter()
                                    .map(|skill| SelectedSkill {
                                        path: skill.path,
                                        revision: Some(skill.revision),
                                    })
                                    .collect();
                                let operation_dir = acquired.operation_dir(&home)?.to_owned();
                                let replace = match p.overwrite {
                                    true => Replace::Recorded,
                                    false => Replace::Create,
                                };
                                let outcome = management
                                    .install(
                                        &id,
                                        acquired.source.clone(),
                                        &acquired.root,
                                        &operation_dir,
                                        &selection,
                                        replace,
                                    )
                                    .await
                                    .map_err(skills_error)?;
                                reply(install_result(&id, outcome))
                            }
                            "skills.update" => {
                                let p: InstallationParams = params(value)?;
                                let record = management
                                    .matching_installation(&p.id, p.expected_instance_id.as_deref())
                                    .await
                                    .map_err(skills_error)?;
                                let mut acquired = acquire(recorded(&record.source), &home).await?;
                                let selection: Vec<SelectedSkill> = record
                                    .skills
                                    .iter()
                                    .map(|path| SelectedSkill {
                                        path: path.clone(),
                                        revision: None,
                                    })
                                    .collect();
                                let operation_dir = acquired.operation_dir(&home)?.to_owned();
                                let outcome = management
                                    .install(
                                        &p.id,
                                        acquired.source.clone(),
                                        &acquired.root,
                                        &operation_dir,
                                        &selection,
                                        if p.expected_instance_id.is_some() {
                                            Replace::Conditional(record)
                                        } else {
                                            Replace::Expected(record)
                                        },
                                    )
                                    .await
                                    .map_err(skills_error)?;
                                reply(install_result(&p.id, outcome))
                            }
                            "skills.remove" => {
                                let p: InstallationParams = params(value)?;
                                let (_, version) = management
                                    .uninstall_if(&p.id, p.expected_instance_id.as_deref())
                                    .await
                                    .map_err(skills_error)?;
                                reply(SkillsVersion { version })
                            }
                            "skills.installations" => {
                                let recorded =
                                    management.installations().await.map_err(skills_error)?;
                                reply(InstallationsResult {
                                    installations: recorded
                                        .iter()
                                        .map(|(id, record)| installation(id, record))
                                        .collect(),
                                })
                            }
                            _ => unreachable!("registered Skills management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

fn install_result(id: &str, outcome: InstallOutcome) -> InstallResult {
    InstallResult {
        installation: installation(id, &outcome.installation),
        previous: outcome
            .previous
            .as_ref()
            .map(|record| installation(id, record)),
        version: outcome.version,
        issues: outcome.issues.into_iter().map(issue).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_from_before_this_field_loads_and_unknown_members_survive() {
        let mut document: SkillDocument =
            serde_json::from_str(r#"{"disabledSkillIds":["user:a"],"customField":{"kept":true}}"#)
                .unwrap();
        assert!(document.installations.is_empty());
        document.validate().unwrap();
        document.installations.insert(
            "acme".into(),
            SkillInstallation {
                instance_id: uuid::Uuid::new_v4(),
                source: SkillInstallSource::Path {
                    path: PathBuf::from("/src/skills"),
                },
                revision: "sha256:x".into(),
                skills: vec!["writing/review".into()],
                extra: BTreeMap::new(),
            },
        );
        let text = serde_json::to_string(&document).unwrap();
        assert!(text.contains(r#""customField":{"kept":true}"#), "{text}");
        assert!(text.contains(r#""installations":{"acme":"#), "{text}");
        let reloaded: SkillDocument = serde_json::from_str(&text).unwrap();
        reloaded.validate().unwrap();
        assert_eq!(reloaded.installations["acme"].skills, ["writing/review"]);
    }

    #[test]
    fn enabled_project_skill_ids_validate_and_round_trip() {
        let mut document: SkillDocument = serde_json::from_str(
            r#"{"disabledSkillIds":["user:a"],"enabledProjectSkillIds":["workspace:/repo/.agents/skills:check"],"customField":{"kept":true}}"#,
        )
        .unwrap();
        document.validate().unwrap();
        let text = serde_json::to_string(&document).unwrap();
        assert!(
            text.contains(r#""enabledProjectSkillIds":["workspace:/repo/.agents/skills:check"]"#),
            "{text}"
        );
        let reloaded: SkillDocument = serde_json::from_str(&text).unwrap();
        reloaded.validate().unwrap();
        assert_eq!(
            reloaded.enabled_project_skill_ids,
            ["workspace:/repo/.agents/skills:check"]
        );

        let empty_entry: SkillDocument =
            serde_json::from_str(r#"{"disabledSkillIds":[],"enabledProjectSkillIds":["  "]}"#)
                .unwrap();
        assert!(empty_entry.validate().is_err());

        document
            .extra
            .insert("enabledProjectSkillIds".into(), serde_json::json!([]));
        assert!(document.validate().is_err());

        let legacy: SkillDocument = serde_json::from_str(r#"{"disabledSkillIds":[]}"#).unwrap();
        assert!(legacy.enabled_project_skill_ids.is_empty());
        assert!(
            !serde_json::to_string(&legacy)
                .unwrap()
                .contains("enabledProjectSkillIds")
        );
    }

    #[test]
    fn an_invalid_installation_is_refused_at_the_document_boundary() {
        for text in [
            r#"{"disabledSkillIds":[],"installations":{"Bad Id":{"source":{"path":"/src"},"revision":"x","skills":["a"]}}}"#,
            r#"{"disabledSkillIds":[],"installations":{"a":{"source":{"path":"relative"},"revision":"x","skills":["a"]}}}"#,
            r#"{"disabledSkillIds":[],"installations":{"a":{"source":{"path":"/src"},"revision":"x","skills":["../a"]}}}"#,
            r#"{"disabledSkillIds":[],"installations":{"a":{"source":{"path":"/src"},"revision":"x","skills":[]}}}"#,
        ] {
            let document: SkillDocument = serde_json::from_str(text).unwrap();
            assert!(document.validate().is_err(), "{text}");
        }
    }
}
