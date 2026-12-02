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
    register::<ProgramSlots>(builder.catalog_mut(), None);
    builder.catalog_mut().register_shared("codeMode");
    register::<CodeModeLine>(builder.catalog_mut(), Some(BRANCH_GROUP));
    builder
        .catalog_mut()
        .register_shared_instance("codeModeLine", BRANCH_GROUP);
    builder.plugin(|names| Ok(Box::new(process::CodeModeProcessPlugin::new(names)?)));
}

pub fn install_required(builder: &mut AgentBuilder) {
    install(builder);
    builder
        .require_part("CodeModeSession")
        .require_part("CodeModeBranch");
}
