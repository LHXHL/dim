use super::{
    CatalogEntry, CatalogVersion, CatalogView, InstallOutcome, RefreshTarget, Replace,
    SelectedSkill, SkillIssue, SkillPreview, SkillsCatalog, SkillsError,
};
use crate::skill_settings::{SkillInstallSource, SkillInstallation};
use rutis::host::Key;
use std::{collections::BTreeMap, path::Path, sync::Arc};

/// The private binding of the catalog's management operations: the Session
/// view and the App Server's `skills.*` methods read them here, and other
/// languages do not.
pub fn management_key() -> Key<SkillsManagement> {
    Key::named("dim/skills/catalog-management")
}

/// What manages the catalog from inside the process. The `skillsCatalog` face
/// offers the plugin-content operations; discovery, enablement and
/// installation stay behind this key.
#[derive(Clone)]
pub struct SkillsManagement(Arc<SkillsCatalog>);
impl SkillsManagement {
    /// Binds the catalog its owner mounted, without copying state.
    pub fn new(owner: Arc<SkillsCatalog>) -> Self {
        Self(owner)
    }

    /// The assembled view, with `cwd`'s project root scanned.
    pub async fn query(&self, cwd: Option<&Path>) -> Result<CatalogView, SkillsError> {
        self.0.query(cwd).await
    }

    /// Enables or disables a Skill for the process; answers the entry it
    /// moved and the version the change committed.
    pub async fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
        cwd: Option<&Path>,
    ) -> Result<(CatalogEntry, CatalogVersion), SkillsError> {
        self.0.set_enabled(id, enabled, cwd).await
    }

    /// Rescans whole roots.
    pub async fn refresh(
        &self,
        target: RefreshTarget,
    ) -> Result<(CatalogVersion, Vec<SkillIssue>), SkillsError> {
        self.0.refresh(target).await
    }

    /// What installing `root` as `id` would do, without writing anything.
    pub async fn preview(
        &self,
        root: &Path,
        id: &str,
        cwd: Option<&Path>,
    ) -> Result<SkillPreview, SkillsError> {
        self.0.preview(root, id, cwd).await
    }

    /// Installs a selection from the acquired tree `root` as `id`.
    pub async fn install(
        &self,
        id: &str,
        source: SkillInstallSource,
        root: &Path,
        operation_dir: &Path,
        selection: &[SelectedSkill],
        replace: Replace,
    ) -> Result<InstallOutcome, SkillsError> {
        self.0
            .install(id, source, root, operation_dir, selection, replace)
            .await
    }

    /// Removes the files and the record of installation `id`.
    pub async fn uninstall(
        &self,
        id: &str,
    ) -> Result<(SkillInstallation, CatalogVersion), SkillsError> {
        self.0.uninstall(id).await
    }

    /// The installations the user made, by id.
    pub async fn installations(&self) -> Result<BTreeMap<String, SkillInstallation>, SkillsError> {
        self.0.installations().await
    }

    /// One recorded installation.
    pub async fn installation(&self, id: &str) -> Result<Option<SkillInstallation>, SkillsError> {
        self.0.installation(id).await
    }
}
