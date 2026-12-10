use rutis::Ctx;
use rutis::host::{CtxHost, Key};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledToolchain {
    pub bin: PathBuf,
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolchainView {
    pub bin: String,
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolchainSourceReply {
    pub toolchains: Vec<ToolchainView>,
}

#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ToolchainSourceError {
    #[error("{message}")]
    Failed { message: String },
}

pub type InstalledToolchains = Arc<dyn Fn() -> Vec<InstalledToolchain> + Send + Sync>;

#[derive(Clone)]
pub struct ToolchainSourceHost(InstalledToolchains);

impl ToolchainSourceHost {
    pub fn new(toolchains: InstalledToolchains) -> Self {
        Self(toolchains)
    }

    pub fn fixed(toolchains: Vec<InstalledToolchain>) -> Self {
        Self::new(Arc::new(move || toolchains.clone()))
    }
}

#[rutis::service]
impl ToolchainSourceHost {
    pub fn list(
        &self,
        _request: crate::port_faces::Empty,
    ) -> std::result::Result<ToolchainSourceReply, ToolchainSourceError> {
        let toolchains = (self.0)().iter().filter_map(view).collect();
        Ok(ToolchainSourceReply { toolchains })
    }
}

pub fn provide(ctx: &Ctx, host: &ToolchainSourceHost) -> rutis::Result<()> {
    let host = Arc::new(host.clone());
    ctx.provide_at(Key::<ToolchainSourceHost>::of(), host)?;
    Ok(())
}

fn view(toolchain: &InstalledToolchain) -> Option<ToolchainView> {
    fn text(path: &Path) -> Option<String> {
        path.to_str().map(str::to_owned)
    }
    let bin = text(&toolchain.bin)?;
    let root = text(&toolchain.root)?;
    Some(ToolchainView { bin, root })
}
