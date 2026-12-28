use super::{
    ConnectionUse, CredentialAuthority, ProductResolver, ProviderService, managed_authority,
};
use dim_agent_capabilities::host::{
    HostError, HostErrorKind, ModelConnection, ModelDecisionReply, ModelDecisionRequest,
    ModelFailurePolicy, ModelPortError, ResolveModelConnection, ResolvedModelConnection,
};
use dim_agent_capabilities::model_provider::auxiliary::{self as auxiliary_model, Collected};
use dim_agent_capabilities::model_provider::service::{
    AdoptStartupFn, AdoptStartupReply, AdoptStartupRequest, CredentialReply, CredentialRequest,
    InvokeMode, InvokeReply, InvokeRequest, MediaRouteReply, MediaRouteRequest, PreferencesRequest,
    ProviderOperations, ResolveRequest, RetainStartupRequest, SelectableReply, SelectableRequest,
};
use dim_agent_capabilities::model_provider::{RecoveryContext, invoke_with_recovery};
use dim_agent_types::{ModelId, ModelSelection};
use std::{sync::Arc, time::Instant};
use tokio_util::sync::CancellationToken;

pub(super) struct Face(pub(super) Arc<ProviderService>);

struct OncePolicy;

impl ModelFailurePolicy for OncePolicy {
    fn forbids_retry(&self, error: &HostError) -> bool {
        !matches!(
            error,
            HostError::Failed {
                kind: HostErrorKind::Http {
                    status: Some(401),
                    ..
                },
                ..
            }
        )
    }
}

impl ProviderOperations for Face {
    fn resolve(
        &self,
        request: ResolveRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, ModelSelection> {
        let owner = self.0.clone();
        let cwd = request.cwd.map(std::path::PathBuf::from);
        Box::pin(async move {
            owner
                .configuration_at_defaults(
                    request.explicit,
                    cwd.as_deref(),
                    request.reasoning_effort,
                    &cancel,
                )
                .await
        })
    }

    fn preferences(
        &self,
        request: PreferencesRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, ModelSelection> {
        let owner = self.0.clone();
        Box::pin(async move {
            owner
                .apply_preferences(&request.current, &request.update, &cancel)
                .await
        })
    }

    fn selectable(
        &self,
        _request: SelectableRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, SelectableReply> {
        let owner = self.0.clone();
        Box::pin(async move {
            let models = owner.selectable_models(&cancel).await?;
            let modality = owner.selectable_modality_models(&cancel).await?;
            let default = owner
                .selection(None, &cancel)
                .await?
                .map(|selection| ModelId {
                    provider_id: selection.provider_id,
                    model_id: selection.model_id,
                });
            Ok(SelectableReply {
                models,
                default,
                modality,
            })
        })
    }

    fn invoke(
        &self,
        request: InvokeRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, InvokeReply> {
        self.invoke_observed(
            request,
            Instant::now(),
            auxiliary_model::FirstChunkTiming::default(),
            cancel,
        )
    }

    fn invoke_observed(
        &self,
        request: InvokeRequest,
        started: Instant,
        first_chunk: auxiliary_model::FirstChunkTiming,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, InvokeReply> {
        let owner = self.0.clone();
        Box::pin(async move {
            let operation = owner.stop.child_token();
            let call = invoke(
                owner.clone(),
                request,
                started,
                first_chunk,
                operation.clone(),
            );
            tokio::pin!(call);
            tokio::select! {
                result = &mut call => result,
                _ = cancel.cancelled() => {
                    operation.cancel();
                    call.await
                }
                _ = owner.stop.cancelled() => {
                    operation.cancel();
                    call.await
                }
            }
        })
    }

    fn decide(
        &self,
        request: ModelDecisionRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, ModelDecisionReply> {
        let owner = self.0.clone();
        Box::pin(async move {
            let operation = owner.stop.child_token();
            let call = async {
                let resolution = owner
                    .resolve_connection(
                        &request.provider_id,
                        &request.model_id,
                        ConnectionUse::Decision,
                        &operation,
                    )
                    .await?;
                owner
                    .host
                    .0
                    .decide(
                        Arc::new(request),
                        resolution.connection.connection,
                        operation.clone(),
                    )
                    .await
            };
            tokio::pin!(call);
            tokio::select! {
                result = &mut call => result,
                _ = cancel.cancelled() => {
                    operation.cancel();
                    call.await
                }
                _ = owner.stop.cancelled() => {
                    operation.cancel();
                    call.await
                }
            }
        })
    }

    fn adopt_startup(
        &self,
        request: AdoptStartupRequest,
        adopt: AdoptStartupFn,
        cancel: CancellationToken,
    ) -> rutis::host::BoxFuture<'_, Result<AdoptStartupReply, ModelPortError>> {
        let owner = self.0.clone();
        Box::pin(async move {
            let target = crate::protocol::ModelSelection {
                provider: request.target.provider,
                model_id: request.target.model_id,
            };
            let cwd = std::path::PathBuf::from(&request.cwd);
            let mut selection = owner
                .startup_configuration(
                    target,
                    &cwd,
                    request.preferences,
                    request.input,
                    request.selection_scope.as_deref(),
                    request.current.as_ref(),
                    &cancel,
                )
                .await
                .map_err(ModelPortError::from)?;
            let model = selection.model.clone();
            let adopted = adopt(model.clone()).await?;
            #[cfg(feature = "testing")]
            {
                let hold = owner.before_retain_hold.lock().unwrap().take();
                if let Some(hold) = hold {
                    hold.entered.notify_one();
                    hold.release.notified().await;
                }
            }
            retain_startup_for(
                &owner,
                &adopted.session_id,
                adopted.generation.as_deref(),
                &model,
                &cancel,
            )
            .map_err(ModelPortError::from)?;
            #[cfg(feature = "testing")]
            {
                let hold = owner.after_retain_hold.lock().unwrap().take();
                if let Some(hold) = hold {
                    hold.entered.notify_one();
                    hold.release.notified().await;
                }
            }
            let auto_compact_window_elevation = selection.auto_compact_window_elevation.take();
            Ok(AdoptStartupReply {
                model,
                auto_compact_window_elevation,
                adopted,
            })
        })
    }

    fn retain_startup(
        &self,
        request: RetainStartupRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, ()> {
        let owner = self.0.clone();
        Box::pin(async move {
            owner.check(&cancel)?;
            #[cfg(feature = "testing")]
            {
                let hold = owner.before_retain_hold.lock().unwrap().take();
                if let Some(hold) = hold {
                    hold.entered.notify_one();
                    hold.release.notified().await;
                }
            }
            retain_startup_for(
                &owner,
                &request.session_id,
                request.generation.as_deref(),
                &request.model,
                &cancel,
            )
        })
    }

    fn media_route(
        &self,
        request: MediaRouteRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, MediaRouteReply> {
        let owner = self.0.clone();
        Box::pin(async move {
            let resolution = owner
                .resolve_connection(
                    &request.target.provider_id,
                    &request.target.model_id,
                    ConnectionUse::Modality {
                        operation: &request.operation,
                    },
                    &cancel,
                )
                .await?;
            let credential_owner = owner
                .credential_owner(&request.target.provider_id, &cancel)
                .await?;
            Ok(MediaRouteReply {
                protocol: resolution.protocol,
                model: request.target.model_id,
                realtime: resolution.realtime,
                credential_owner,
            })
        })
    }

    fn credential(
        &self,
        request: CredentialRequest,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, CredentialReply> {
        let owner = self.0.clone();
        Box::pin(async move {
            let resolution = owner
                .resolve_connection(
                    &request.target.provider_id,
                    &request.target.model_id,
                    ConnectionUse::Modality {
                        operation: &request.operation,
                    },
                    &cancel,
                )
                .await?;
            let generation = owner
                .credential_generation(
                    &request.target.provider_id,
                    &request.target.model_id,
                    &cancel,
                )
                .await?;
            let ResolvedModelConnection { connection, .. } = resolution.connection;
            let ModelConnection::Http(connection) = connection else {
                return Err(HostError::classified(
                    HostErrorKind::InvalidRequest,
                    "This route's credential is not a single HTTP value",
                ));
            };
            Ok(CredentialReply {
                generation,
                protocol: Some(connection.protocol),
                base_url: Some(connection.base_url),
                headers: connection.headers.into_iter().collect(),
                bearer: connection.bearer,
                api_key: connection.api_key,
            })
        })
    }
}

fn retain_startup_for(
    owner: &Arc<ProviderService>,
    session_id: &str,
    generation: Option<&str>,
    model: &ModelSelection,
    cancel: &CancellationToken,
) -> Result<(), HostError> {
    let has_connection = model
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.startup.as_ref())
        .and_then(|startup| startup.connection.as_ref())
        .is_some();
    if !has_connection {
        return Ok(());
    }
    owner.check(cancel)?;
    let index = owner.index.as_ref().ok_or_else(|| {
        HostError::failed("Session directory is unavailable for startup retention")
    })?;
    let (_, session) = index
        .session(session_id)
        .ok_or_else(|| HostError::failed("Session is closed; cannot retain startup connection"))?;
    if session.is_closing() {
        return Err(HostError::failed(
            "Session is closed; cannot retain startup connection",
        ));
    }
    if let Some(expected) = generation {
        let actual = session
            .instance()
            .map_err(|_| HostError::failed("Session is closed; cannot retain startup connection"))?
            .to_string();
        if actual != expected {
            return Err(HostError::failed(
                "Session generation changed; cannot retain startup connection",
            ));
        }
    }
    owner.retain_startup(&session, model)
}

async fn invoke(
    owner: Arc<ProviderService>,
    InvokeRequest { mut request, mode }: InvokeRequest,
    started: Instant,
    first_chunk: auxiliary_model::FirstChunkTiming,
    cancel: CancellationToken,
) -> Result<InvokeReply, HostError> {
    let model = ModelId {
        provider_id: request.provider_id.clone(),
        model_id: request.model_id.clone(),
    };
    if request.config.is_none() || request.capability_snapshot.is_none() {
        let selection = owner
            .configuration_at_defaults(Some(model.clone()), None, None, &cancel)
            .await?;
        if request.capability_snapshot.is_none() {
            request.capability_snapshot = selection.capability_snapshot;
        }
        if request.config.is_none() {
            request.config = selection.config;
        }
    }
    if let (Some(config), Some(snapshot)) = (&mut request.config, &request.capability_snapshot) {
        let allowance = dim_agent_capabilities::context::model::output_allowance(
            snapshot.capabilities.context_window,
            snapshot.capabilities.max_output_tokens,
        ) as f64;
        config.max_tokens = Some(
            config
                .max_tokens
                .map_or(allowance, |max| max.min(allowance)),
        );
    }
    if request.messages.is_empty() {
        return Err(HostError::classified(
            HostErrorKind::InvalidRequest,
            "messages must not be empty",
        ));
    }
    if request
        .config
        .as_ref()
        .and_then(|config| config.max_tokens)
        .is_some_and(|max| max <= 0.0)
    {
        return Err(HostError::classified(
            HostErrorKind::InvalidRequest,
            "maxOutputTokens must be positive",
        ));
    }
    let request = Arc::new(request);
    let images = auxiliary_model::explicit_images(&request)?;
    let mut resolved = <ProductResolver as ResolveModelConnection>::resolve(
        &ProductResolver(owner.clone()),
        request.clone(),
        cancel.clone(),
    )
    .await?;
    let destination = resolved.connection.image_destination();
    for source in images {
        auxiliary_model::require_sendable_image(
            destination.protocol,
            destination.preset,
            &source.media_type,
        )?;
    }
    if mode == InvokeMode::Once {
        resolved.failure_policy = Some(Arc::new(OncePolicy));
    }
    let mut observer = auxiliary_model::FirstChunkObserver {
        started,
        first_chunk,
    };
    let result = invoke_with_recovery(
        &owner.host,
        &request,
        RecoveryContext::Standalone,
        resolved,
        &cancel,
        &mut observer,
        |stream, observer, _, _| {
            Box::pin(auxiliary_model::collect_observed(
                stream,
                observer.started,
                &observer.first_chunk,
            ))
        },
    )
    .await;
    auxiliary_model::record(&model, started, result.as_ref());
    result.map(
        |Collected {
             text,
             stop_reason,
             usage,
         }| InvokeReply {
            text,
            stop_reason,
            usage,
        },
    )
}

impl ProviderService {
    async fn credential_owner(
        self: &Arc<Self>,
        provider_id: &str,
        cancel: &CancellationToken,
    ) -> Result<String, HostError> {
        if self
            .oauth
            .contains(provider_id, cancel)
            .await
            .map_err(super::failure)?
        {
            return Ok("dimAccount".into());
        }
        Ok(match managed_authority(provider_id) {
            CredentialAuthority::OpenaiCodex => "codexAccount".into(),
            CredentialAuthority::Grok => "grokAccount".into(),
            CredentialAuthority::Static => "providerService".into(),
        })
    }

    async fn credential_generation(
        self: &Arc<Self>,
        provider_id: &str,
        model_id: &str,
        cancel: &CancellationToken,
    ) -> Result<String, HostError> {
        if self
            .oauth
            .contains(provider_id, cancel)
            .await
            .map_err(super::failure)?
        {
            return Ok(self
                .oauth
                .status(provider_id, cancel)
                .await
                .map_err(super::failure)?
                .generation
                .to_string());
        }
        let authority = managed_authority(provider_id);
        if authority != CredentialAuthority::Static {
            let lease = self.managed_credential(authority, None, cancel).await?;
            return Ok(lease.generation());
        }
        let catalog = self
            .catalog_target(provider_id.to_owned(), model_id.to_owned(), None, cancel)
            .await?;
        Ok(catalog.map_or_else(|| "0".into(), |catalog| catalog.version.to_string()))
    }
}
