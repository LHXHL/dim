pub mod config;
mod driver;
mod face;
mod identity;
mod models;
mod plugin;
pub mod recording;
mod request;
mod stream;

pub use models::AimuxModels;
pub use plugin::{AimuxPlugin, ConfiguredModelPlugin, ConfiguredModelsPlugin};

pub use identity::{ModelIdentity, environment_user_agent};

pub use identity::ENVIRONMENT_VARIABLE;

pub use driver::MediaTransport;

use aimux_provider::AiMuxError;
use dim_agent_capabilities::host::HostError;
use tokio_util::sync::CancellationToken;

pub fn failure(error: AiMuxError, cancel: &CancellationToken) -> HostError {
    stream::error(error, cancel)
}

pub fn accepted_reasoning_efforts(model_id: &str) -> Option<&'static [&'static str]> {
    aimux_providers::openai::language_model_capabilities::get_model_capabilities(model_id)
        .supported_reasoning_efforts
}

use dim_agent_runtime::AgentBuilder;

pub fn register_names(builder: &mut AgentBuilder) {
    dim_agent_runtime::names::register::<AimuxModels>(builder.catalog_mut(), None);
}

pub fn install(builder: &mut AgentBuilder) {
    register_names(builder);
    builder.require_feature(
        dim_agent_runtime::Feature::new("ConfiguredModel").session("ConfiguredModel", |names| {
            Ok(Box::new(ConfiguredModelPlugin::new(names)?))
        }),
    );
}
