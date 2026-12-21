use dim_agent_capabilities::host::{ModelProtocol, adopted_preferences, reasoning_config};
use dim_agent_types::*;

pub(crate) fn expresses_service_tier(protocol: ModelProtocol) -> bool {
    matches!(
        protocol,
        ModelProtocol::OpenaiChat
            | ModelProtocol::OpenaiResponses
            | ModelProtocol::OpenaiCompatible
    )
}

pub(super) fn catalog_defaults(
    base: &ModelConfig,
    snapshot: &ModelCapabilitySnapshot,
    protocol: ModelProtocol,
) -> ModelConfig {
    let mut config = base.clone();
    let adopted = adopted_preferences(&config, protocol);
    if adopted
        .as_ref()
        .is_none_or(|adopted| adopted.reasoning_effort.is_none())
        && let Some(effort) = declared_effort(snapshot)
        && let Ok(applied) = reasoning_config(&config, snapshot, protocol, &effort)
    {
        config = applied;
    }
    if adopted
        .as_ref()
        .is_none_or(|adopted| adopted.service_tier.is_none())
        && let Some(tier) = declared_service_tier(snapshot)
    {
        let preferences = ModelPreferences {
            reasoning_effort: None,
            service_tier: Some(tier),
        };
        if let Ok(applied) = configure(&preferences, snapshot, protocol, &config) {
            config = applied;
        }
    }
    config
}

pub(super) fn merge(stated: &ModelPreferences, saved: &ModelPreferences) -> ModelPreferences {
    ModelPreferences {
        reasoning_effort: stated
            .reasoning_effort
            .clone()
            .or_else(|| saved.reasoning_effort.clone()),
        service_tier: stated
            .service_tier
            .clone()
            .or_else(|| saved.service_tier.clone()),
    }
}

pub(super) fn effective(
    stated: &ModelPreferences,
    saved: &ModelPreferences,
    snapshot: &ModelCapabilitySnapshot,
    protocol: ModelProtocol,
    base: &ModelConfig,
    provider_id: &str,
    model_id: &str,
) -> Result<ModelConfig, &'static str> {
    let merged = merge(stated, saved);
    if let Ok(config) = configure(&merged, snapshot, protocol, base) {
        return Ok(config);
    }
    let accepts =
        |preferences: &ModelPreferences| configure(preferences, snapshot, protocol, base).is_ok();
    let mut kept = stated.clone();
    if kept.reasoning_effort.is_none()
        && let Some(effort) = &saved.reasoning_effort
    {
        let single = ModelPreferences {
            reasoning_effort: Some(effort.clone()),
            service_tier: None,
        };
        if accepts(&single) {
            kept.reasoning_effort = Some(effort.clone());
        } else {
            tracing::warn!(
                provider_id,
                model_id,
                field = "reasoningEffort",
                "Saved model preference is not accepted by the model; using the declared default"
            );
        }
    }
    if kept.service_tier.is_none()
        && let Some(tier) = &saved.service_tier
    {
        let single = ModelPreferences {
            reasoning_effort: None,
            service_tier: Some(tier.clone()),
        };
        if accepts(&single) {
            kept.service_tier = Some(tier.clone());
        } else {
            tracing::warn!(
                provider_id,
                model_id,
                field = "serviceTier",
                "Saved model preference is not accepted by the model; using the declared default"
            );
        }
    }
    configure(&kept, snapshot, protocol, base)
}

fn declared_effort(snapshot: &ModelCapabilitySnapshot) -> Option<String> {
    let reasoning = snapshot.reasoning.as_ref()?;
    if !reasoning.supported || !snapshot.capabilities.reasoning {
        return None;
    }
    if reasoning.default_enabled == Some(false) {
        return reasoning.off.as_ref().map(|_| "none".to_owned());
    }
    let effort = reasoning.effort.as_ref()?;
    reasoning
        .offered_efforts()
        .iter()
        .any(|option| option == effort)
        .then(|| effort.clone())
}

fn declared_service_tier(snapshot: &ModelCapabilitySnapshot) -> Option<String> {
    let tier = snapshot.service_tier.as_ref()?;
    let default = tier.default.as_ref()?;
    (tier.supported && !default.is_empty() && tier.options.contains(default))
        .then(|| default.clone())
}

fn declared_summary(
    config: &mut ModelConfig,
    snapshot: &ModelCapabilitySnapshot,
    protocol: ModelProtocol,
) {
    let declares = protocol == ModelProtocol::OpenaiResponses
        && snapshot.capabilities.reasoning
        && snapshot
            .reasoning
            .as_ref()
            .is_some_and(|reasoning| reasoning.supported && reasoning.summaries == Some(true));
    if !declares {
        return;
    }
    let configured = config
        .provider_options
        .as_ref()
        .and_then(|options| options.openai.as_ref())
        .and_then(|options| options.summary)
        .or_else(|| {
            config
                .reasoning
                .as_ref()
                .and_then(|reasoning| reasoning.summary)
        });
    if configured.is_some_and(|style| style != SummaryStyle::Detailed) {
        return;
    }
    let derived = adopted_preferences(config, protocol)
        .and_then(|preferences| preferences.reasoning_effort)
        .is_some_and(|effort| effort != "none")
        .then_some(SummaryStyle::Detailed);
    if let Some(reasoning) = config.reasoning.as_mut() {
        reasoning.summary = None;
        if *reasoning == ProviderReasoningConfig::default() {
            config.reasoning = None;
        }
    }
    match derived {
        Some(style) => {
            config
                .provider_options
                .get_or_insert_default()
                .openai
                .get_or_insert_default()
                .summary = Some(style);
        }
        None => {
            if let Some(options) = config
                .provider_options
                .as_mut()
                .and_then(|options| options.openai.as_mut())
            {
                options.summary = None;
            }
        }
    }
}

pub(super) fn configure(
    preferences: &ModelPreferences,
    snapshot: &ModelCapabilitySnapshot,
    protocol: ModelProtocol,
    base: &ModelConfig,
) -> Result<ModelConfig, &'static str> {
    if protocol == ModelProtocol::Bedrock && *preferences != ModelPreferences::default() {
        return Err("Model preferences are not supported by Bedrock");
    }
    let mut config = match &preferences.reasoning_effort {
        Some(effort) => reasoning_config(base, snapshot, protocol, effort)?,
        None => base.clone(),
    };
    if let Some(tier) = &preferences.service_tier {
        let supported = snapshot
            .service_tier
            .as_ref()
            .is_some_and(|s| s.supported && !tier.is_empty() && s.options.contains(tier));
        if !supported {
            return Err("Service tier is not supported by this model");
        }
        let options = config.provider_options.get_or_insert_default();
        match protocol {
            ModelProtocol::OpenaiChat | ModelProtocol::OpenaiResponses => {
                options.openai.get_or_insert_default().service_tier = Some(tier.clone());
            }
            ModelProtocol::OpenaiCompatible => {
                options
                    .openai_compatible
                    .get_or_insert_default()
                    .service_tier = Some(tier.clone());
            }
            _ => return Err("Service tier is not supported by this protocol"),
        }
    }
    declared_summary(&mut config, snapshot, protocol);
    Ok(config)
}

fn restore<T: Clone>(current: &mut Option<T>, declared: Option<&T>) {
    *current = declared.cloned();
}

fn options_for<'a, T: Default>(
    config: &'a mut ModelConfig,
    declared: Option<&T>,
    slot: impl FnOnce(&mut ProviderOptions) -> &mut Option<T>,
) -> Option<&'a mut T> {
    match declared {
        Some(_) => {
            Some(slot(config.provider_options.get_or_insert_default()).get_or_insert_default())
        }
        None => slot(config.provider_options.as_mut()?).as_mut(),
    }
}

pub(super) fn restore_reasoning(
    config: &mut ModelConfig,
    declared: &ModelConfig,
    protocol: ModelProtocol,
) {
    let declared_reasoning = declared.reasoning.as_ref();
    let reasoning = config.reasoning.get_or_insert_default();
    restore(
        &mut reasoning.effort,
        declared_reasoning.and_then(|value| value.effort.as_ref()),
    );
    restore(
        &mut reasoning.enabled,
        declared_reasoning.and_then(|value| value.enabled.as_ref()),
    );
    restore(
        &mut reasoning.budget_tokens,
        declared_reasoning.and_then(|value| value.budget_tokens.as_ref()),
    );
    if *reasoning == ProviderReasoningConfig::default() {
        config.reasoning = None;
    }
    let declared_options = declared.provider_options.as_ref();
    match protocol {
        ModelProtocol::Anthropic => {
            let declared = declared_options
                .and_then(|options| options.anthropic.as_ref())
                .filter(|value| value.effort.is_some() || value.thinking.is_some());
            if let Some(options) = options_for(config, declared, |options| &mut options.anthropic) {
                restore(
                    &mut options.effort,
                    declared.and_then(|value| value.effort.as_ref()),
                );
                restore(
                    &mut options.thinking,
                    declared.and_then(|value| value.thinking.as_ref()),
                );
            }
        }
        ModelProtocol::OpenaiCompatible => {
            let declared = declared_options
                .and_then(|options| options.openai_compatible.as_ref())
                .filter(|value| {
                    value.reasoning_effort.is_some()
                        || value.thinking.is_some()
                        || value.enable_thinking.is_some()
                });
            if let Some(options) =
                options_for(config, declared, |options| &mut options.openai_compatible)
            {
                restore(
                    &mut options.reasoning_effort,
                    declared.and_then(|value| value.reasoning_effort.as_ref()),
                );
                restore(
                    &mut options.thinking,
                    declared.and_then(|value| value.thinking.as_ref()),
                );
                restore(
                    &mut options.enable_thinking,
                    declared.and_then(|value| value.enable_thinking.as_ref()),
                );
            }
        }
        ModelProtocol::OpenaiChat | ModelProtocol::OpenaiResponses => {
            let declared = declared_options
                .and_then(|options| options.openai.as_ref())
                .filter(|value| value.reasoning_effort.is_some());
            if let Some(options) = options_for(config, declared, |options| &mut options.openai) {
                restore(
                    &mut options.reasoning_effort,
                    declared.and_then(|value| value.reasoning_effort.as_ref()),
                );
            }
        }
        ModelProtocol::Xai | ModelProtocol::XaiResponses => {
            let declared = declared_options
                .and_then(|options| options.xai.as_ref())
                .filter(|value| value.reasoning_effort.is_some());
            if let Some(options) = options_for(config, declared, |options| &mut options.xai) {
                restore(
                    &mut options.reasoning_effort,
                    declared.and_then(|value| value.reasoning_effort.as_ref()),
                );
            }
        }
        ModelProtocol::Gemini => {
            let declared = declared_options
                .and_then(|options| options.gemini.as_ref())
                .and_then(|options| options.thinking_config.as_ref())
                .and_then(|config| config.thinking_budget);
            match declared {
                Some(budget) => {
                    config
                        .provider_options
                        .get_or_insert_default()
                        .gemini
                        .get_or_insert_default()
                        .thinking_config
                        .get_or_insert_default()
                        .thinking_budget = Some(budget);
                }
                None => {
                    if let Some(options) = config
                        .provider_options
                        .as_mut()
                        .and_then(|options| options.gemini.as_mut())
                        .and_then(|options| options.thinking_config.as_mut())
                    {
                        options.thinking_budget = None;
                    }
                }
            }
        }
        ModelProtocol::Bedrock | ModelProtocol::Jev => {}
    }
}

pub(super) fn restore_service_tier(
    config: &mut ModelConfig,
    declared: &ModelConfig,
    protocol: ModelProtocol,
) {
    let declared_options = declared.provider_options.as_ref();
    match protocol {
        ModelProtocol::OpenaiChat | ModelProtocol::OpenaiResponses => {
            let declared = declared_options
                .and_then(|options| options.openai.as_ref())
                .filter(|value| value.service_tier.is_some());
            if let Some(options) = options_for(config, declared, |options| &mut options.openai) {
                restore(
                    &mut options.service_tier,
                    declared.and_then(|value| value.service_tier.as_ref()),
                );
            }
        }
        ModelProtocol::OpenaiCompatible => {
            let declared = declared_options
                .and_then(|options| options.openai_compatible.as_ref())
                .filter(|value| value.service_tier.is_some());
            if let Some(options) =
                options_for(config, declared, |options| &mut options.openai_compatible)
            {
                restore(
                    &mut options.service_tier,
                    declared.and_then(|value| value.service_tier.as_ref()),
                );
            }
        }
        _ => {}
    }
}
