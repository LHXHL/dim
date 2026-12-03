mod branch;
mod config;
mod interpreter;
mod process;
mod session;

pub use branch::{CodeModeLine, RunProgram};
pub use config::CodeModeConfig;
pub use process::{ProgramSlots, ServiceError, WorkFn};

use dim_agent_runtime::{AgentBuilder, BRANCH_GROUP, names::register};

pub const CODEMODE_TOOL: &str = "codemode";

/// Adds the process row and its parts as optional parts. A host that wants
/// the `codemode` tool to gate Session publication uses [`install_required`].
pub fn install(builder: &mut AgentBuilder) {
    register_names(builder.catalog_mut());
    builder.plugin(|names| Ok(Box::new(process::CodeModeProcessPlugin::new(names)?)));
}

/// Registers Code Mode's line face without installing the row: an assembly
/// that must resolve the name for its catalog keeps the tool out of its
/// Sessions until it installs the row.
pub fn register_names(catalog: &mut dim_agent_runtime::names::ServiceCatalog) {
    register::<CodeModeLine>(catalog, Some(BRANCH_GROUP));
    catalog.register_shared_instance("codeModeLine", BRANCH_GROUP);
}

pub fn install_required(builder: &mut AgentBuilder) {
    install(builder);
    builder
        .require_part("CodeModeSession")
        .require_part("CodeModeBranch");
}
