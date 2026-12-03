//! The process host ports whose owner is a Settings source or a model
//! catalogue: the switches, the installed runtimes and the two model ports.
//! Each face is served under its own name for any language, the documented
//! request object is `{}`, and the Rust binding calls the same operations.
//! These tests pin that the binding and the wire answer the same, and that a
//! failure keeps the code its caller acts on
//! ([service faces §4.10](../../../docs/design/service-faces.md#410-宿主读取端口与-provider-选择)).
use dim_agent_capabilities::execution_settings::ExecutionSettingsError;
use dim_agent_capabilities::file_storage::{FileStorage, FileStoragePlugin};
use dim_agent_capabilities::host::{
    HostError, ModalityModelsReply, ModelPortError, ModelSelectionHost, ModelSelectionRequest,
    SelectableModelsHost, SelectableModelsReply,
};
use dim_agent_capabilities::host_platform::ExecShellSettingsHost;
use dim_agent_capabilities::prompt_suggestion::PromptSuggestionSettingsError;
use dim_agent_capabilities::toolchain::{
    InstalledToolchain, ToolchainSourceHost, ToolchainSourceReply, ToolchainView,
};
use dim_agent_types::{ModalityModelSnapshot, ModelId, ModelProtocol, ModelSelection};
use futures_util::FutureExt;
use rutis::Ctx;
use rutis::host::{CtxHost, FiberState, Key};
use rutis_bridge::session::{Error, HostDispatch, Value as RpcValue, host_key};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The face `name` is provided under, as a caller of another language reads
/// it.
fn face(root: &Ctx, name: &str) -> Arc<dyn HostDispatch> {
    root.get_at::<dyn HostDispatch>(&host_key(name))
        .unwrap_or_else(|| panic!("{name} is a data face"))
}

/// One call of `port`'s face with its request object, waiting for its result.
async fn call(port: &Arc<dyn HostDispatch>, method: &str, request: Value) -> Result<Value, Error> {
    match port.invoke(method, RpcValue::List(vec![request.into()]))? {
        RpcValue::Reference(reply) if reply.is_future() => Ok(reply.wait_async().await?.json()?),
        value => Ok(value.json()?),
    }
}

/// What the face `name` answers `method` to its documented `{}` request.
async fn wire<T: DeserializeOwned>(root: &Ctx, name: &str, method: &str) -> T {
    let reply = call(&face(root, name), method, json!({}))
        .await
        .unwrap_or_else(|error| panic!("{name}.{method}: {error}"));
    serde_json::from_value(reply).unwrap_or_else(|error| panic!("{name}.{method}: {error}"))
}

/// What the face `name` answers `method` to `args`.
async fn call_args(
    port: &Arc<dyn HostDispatch>,
    method: &str,
    args: Vec<RpcValue>,
) -> Result<Value, Error> {
    match port.invoke(method, RpcValue::List(args))? {
        RpcValue::Reference(reply) if reply.is_future() => Ok(reply.wait_async().await?.json()?),
        value => Ok(value.json()?),
    }
}

/// A cancellation callback that never resolves: the call is not cancelled.
fn never_callback() -> RpcValue {
    let pending = RpcValue::future(std::future::pending::<Result<RpcValue, Error>>());
    RpcValue::callback(move |_| Ok(pending.clone()))
}

/// What an operation of the face `name` answers to the empty request.
async fn wire_without_request<T: DeserializeOwned>(root: &Ctx, name: &str, method: &str) -> T {
    let reply = match face(root, name)
        .invoke(method, serde_json::json!([{}]).into())
        .unwrap_or_else(|error| panic!("{name}.{method}: {error}"))
    {
        RpcValue::Reference(reply) if reply.is_future() => reply
            .wait_async()
            .await
            .unwrap_or_else(|error| panic!("{name}.{method}: {error}"))
            .json()
            .unwrap_or_else(|error| panic!("{name}.{method}: {error}")),
        value => value
            .json()
            .unwrap_or_else(|error| panic!("{name}.{method}: {error}")),
    };
    serde_json::from_value(reply).unwrap_or_else(|error| panic!("{name}.{method}: {error}"))
}

#[tokio::test]
async fn the_installed_runtimes_answer_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    let installed = vec![
        InstalledToolchain {
            bin: "/home/runtimes/node-v22/bin".into(),
            root: "/home/runtimes/node-v22".into(),
        },
        InstalledToolchain {
            bin: "/home/runtimes/python/bin".into(),
            root: "/home/runtimes/python".into(),
        },
    ];
    dim_agent_capabilities::toolchain::provide(&root, &ToolchainSourceHost::fixed(installed))
        .unwrap();
    let binding = root.get::<ToolchainSourceHost>().unwrap();
    let listed =
        wire_without_request::<ToolchainSourceReply>(&root, "toolchainSourceHost", "list").await;
    assert_eq!(
        binding.list(dim_agent_capabilities::Empty {}).unwrap(),
        listed
    );
    assert_eq!(
        listed,
        ToolchainSourceReply {
            toolchains: vec![
                ToolchainView {
                    bin: "/home/runtimes/node-v22/bin".into(),
                    root: "/home/runtimes/node-v22".into(),
                },
                ToolchainView {
                    bin: "/home/runtimes/python/bin".into(),
                    root: "/home/runtimes/python".into(),
                },
            ],
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_runtime_whose_path_cannot_cross_is_left_out_and_the_others_still_list() {
    use std::os::unix::ffi::OsStringExt;
    let root = Ctx::root().unwrap();
    let odd = std::ffi::OsString::from_vec(vec![b'/', b'r', 0xff, b'n']);
    let installed = vec![
        InstalledToolchain {
            bin: "/home/runtimes/node/bin".into(),
            root: "/home/runtimes/node".into(),
        },
        InstalledToolchain {
            bin: odd.into(),
            root: "/home/runtimes/odd".into(),
        },
    ];
    dim_agent_capabilities::toolchain::provide(&root, &ToolchainSourceHost::fixed(installed))
        .unwrap();
    let listed = root
        .get::<ToolchainSourceHost>()
        .unwrap()
        .list(dim_agent_capabilities::Empty {})
        .unwrap();
    assert_eq!(
        listed.toolchains,
        [ToolchainView {
            bin: "/home/runtimes/node/bin".into(),
            root: "/home/runtimes/node".into(),
        }],
        "one unrepresentable entry does not remove the runtimes a child can use"
    );
}

#[tokio::test]
async fn the_selectable_models_answer_their_documented_empty_request() {
    let root = Ctx::root().unwrap();
    let declared = || ModalityModelSnapshot {
        target: ModelId {
            provider_id: "provider".into(),
            model_id: "media".into(),
        },
        operations: vec!["image.generate".into()],
        protocol: ModelProtocol::OpenaiCompatible,
    };
    let selectable = SelectableModelsHost::new(
        Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
        Arc::new(move |_| Box::pin(async move { Ok(vec![declared()]) })),
    );
    dim_agent_capabilities::host::provide_selectable_models(&root, &selectable).unwrap();
    let binding = root.get::<SelectableModelsHost>().unwrap();
    let empty =
        wire::<SelectableModelsReply>(&root, "selectableModelsHost", "selectableModels").await;
    assert!(empty.models.is_empty());
    assert_eq!(
        binding
            .selectable_models(CancellationToken::new())
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        empty
    );
    let modality =
        wire::<ModalityModelsReply>(&root, "selectableModelsHost", "selectableForModality").await;
    assert_eq!(
        binding
            .selectable_for_modality(CancellationToken::new())
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        modality
    );
    assert_eq!(modality.models, vec![declared()]);
    let refused = call(
        &face(&root, "selectableModelsHost"),
        "selectableModels",
        json!([]),
    )
    .await
    .expect_err("a positional array is not the documented request object");
    assert_eq!(refused.code(), Some("invalid_request"));
    let refused = call(
        &face(&root, "selectableModelsHost"),
        "selectableModels",
        json!({"unexpected": true}),
    )
    .await
    .expect_err("an unknown request field is refused");
    assert_eq!(refused.code(), Some("invalid_request"));
}

#[tokio::test]
async fn the_model_selection_answers_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    let selection = ModelSelectionHost::new(Arc::new(|explicit, _, _| {
        Box::pin(async move {
            let id = explicit.unwrap_or(ModelId {
                provider_id: "provider".into(),
                model_id: "default".into(),
            });
            Ok(ModelSelection {
                provider_id: id.provider_id,
                model_id: id.model_id,
                capability_snapshot: None,
                config: None,
                metadata: None,
            })
        })
    }));
    dim_agent_capabilities::host::provide_model_selection(&root, &selection).unwrap();
    let binding = root.get::<ModelSelectionHost>().unwrap();
    let request = ModelSelectionRequest::at(
        Some(ModelId {
            provider_id: "provider".into(),
            model_id: "chosen".into(),
        }),
        Some(std::path::Path::new("/work")),
    )
    .unwrap();
    let reply = call(
        &face(&root, "modelSelectionHost"),
        "resolve",
        serde_json::to_value(&request).unwrap(),
    )
    .await
    .unwrap();
    let selected: ModelSelection = serde_json::from_value(reply).unwrap();
    assert_eq!(
        binding
            .resolve(request, CancellationToken::new())
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        selected
    );
    assert_eq!(selected.model_id, "chosen");
}

#[tokio::test]
async fn a_host_failure_keeps_the_code_its_caller_acts_on() {
    let root = Ctx::root().unwrap();
    let selectable = SelectableModelsHost::new(
        Arc::new(|_| Box::pin(async { Err(HostError::Cancelled("the owner closed".into())) })),
        Arc::new(|_| Box::pin(async { Err(HostError::failed("storage")) })),
    );
    dim_agent_capabilities::host::provide_selectable_models(&root, &selectable).unwrap();
    let cancelled = call(
        &face(&root, "selectableModelsHost"),
        "selectableModels",
        json!({}),
    )
    .await
    .expect_err("the owner fails");
    assert_eq!(cancelled.code(), Some("cancelled"));
    let failed = call(
        &face(&root, "selectableModelsHost"),
        "selectableForModality",
        json!({}),
    )
    .await
    .expect_err("the owner fails");
    assert_eq!(failed.code(), Some("failed"));
    let binding = root.get::<SelectableModelsHost>().unwrap();
    let cancelled = binding.selectable_models(CancellationToken::new()).await;
    assert!(
        matches!(cancelled, Err(ModelPortError::Cancelled { .. })),
        "{cancelled:?}"
    );
    let failed = binding
        .selectable_for_modality(CancellationToken::new())
        .await;
    assert!(
        matches!(failed, Err(ModelPortError::Failed { .. })),
        "{failed:?}"
    );
}

/// A switch read that runs on its own worker, as an owner's catalog read does:
/// the worker holds the call's token, so it observes a cancellation that drops
/// the call's future.
#[test]
fn the_port_errors_cross_as_code_and_message() {
    let cancelled = serde_json::to_value(ModelPortError::Cancelled {
        message: "stop".into(),
    })
    .unwrap();
    assert_eq!(cancelled, json!({"code": "cancelled", "message": "stop"}));
    let closed = serde_json::to_value(ModelPortError::OwnerClosed {
        message: "reload".into(),
    })
    .unwrap();
    assert_eq!(closed, json!({"code": "owner_closed", "message": "reload"}));
    let failed = serde_json::to_value(ExecutionSettingsError::Failed {
        message: "no document".into(),
    })
    .unwrap();
    assert_eq!(failed, json!({"code": "failed", "message": "no document"}));
    let failed = serde_json::to_value(PromptSuggestionSettingsError::Failed {
        message: "no document".into(),
    })
    .unwrap();
    assert_eq!(failed, json!({"code": "failed", "message": "no document"}));
}

#[tokio::test]
async fn command_rule_reads_carry_the_callers_cancellation_to_the_owner() {
    use dim_agent_capabilities::{host::HostFuture, permission::ReadCommandRules};
    use dim_agent_types::CommandRule;
    struct Rules(tokio::sync::mpsc::UnboundedSender<CancellationToken>);
    impl ReadCommandRules for Rules {
        fn rules(&self, cancel: CancellationToken) -> HostFuture<'_, Vec<CommandRule>> {
            if cancel.is_cancelled() {
                return Box::pin(async {
                    Err(dim_agent_capabilities::host::HostError::Cancelled(
                        "command rules read cancelled".into(),
                    ))
                });
            }
            self.0.send(cancel.clone()).unwrap();
            Box::pin(async move {
                cancel.cancelled().await;
                Err(dim_agent_capabilities::host::HostError::Cancelled(
                    "command rules read cancelled".into(),
                ))
            })
        }
    }
    let (started, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let binding = Arc::new(Rules(started));
    let caller = CancellationToken::new();
    let owner = binding.clone();
    let cancel = caller.clone();
    let task = tokio::spawn(async move {
        owner
            .rules(cancel)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    let owner_cancel = tokio::time::timeout(std::time::Duration::from_secs(5), reads.recv())
        .await
        .expect("the command rules owner receives the read")
        .unwrap();
    assert!(!owner_cancel.is_cancelled());
    caller.cancel();
    assert!(task.await.unwrap().is_err());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(binding.rules(cancelled).await.is_err());
    assert!(
        reads.try_recv().is_err(),
        "a pre-cancelled read never enters the owner"
    );
}

struct PromptRead {
    started: Option<tokio::sync::mpsc::UnboundedSender<CancellationToken>>,
    failure: Option<HostError>,
}
impl PromptRead {
    fn read(
        &self,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, Option<Arc<str>>> {
        Box::pin(async move {
            if let Some(started) = &self.started {
                started.send(cancel).unwrap();
                std::future::pending::<()>().await;
            }
            match &self.failure {
                Some(error) => Err(error.clone()),
                None => Ok(None),
            }
        })
    }
}
impl dim_agent_capabilities::prompt_sources::BasePromptSettings for PromptRead {
    fn base(
        &self,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, Option<Arc<str>>> {
        self.read(cancel)
    }
}
impl dim_agent_capabilities::skills::SkillsInstructionsSettings for PromptRead {
    fn instructions(
        &self,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, Option<Arc<str>>> {
        self.read(cancel)
    }
}
impl dim_agent_capabilities::summary_strategy::SummaryPromptSettings for PromptRead {
    fn system_prompt(
        &self,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, Option<Arc<str>>> {
        self.read(cancel)
    }
}
#[tokio::test]
async fn prompt_override_ports_forward_missing_text_and_owner_failures() {
    for failure in [None, Some(HostError::failed("prompts settings: closed"))] {
        let owner = Arc::new(PromptRead {
            started: None,
            failure: failure.clone(),
        });
        let reads = [
            (
                dim_agent_capabilities::prompt_sources::BasePromptSettings::base(
                    &*owner,
                    CancellationToken::new(),
                ),
                "base",
            ),
            (
                dim_agent_capabilities::skills::SkillsInstructionsSettings::instructions(
                    &*owner,
                    CancellationToken::new(),
                ),
                "instructions",
            ),
            (
                dim_agent_capabilities::summary_strategy::SummaryPromptSettings::system_prompt(
                    &*owner,
                    CancellationToken::new(),
                ),
                "systemPrompt",
            ),
        ];
        for (read, port) in reads {
            match (&failure, read.await) {
                (Some(error), Err(got)) => {
                    assert_eq!(got.to_string(), error.to_string(), "{port}");
                }
                (None, Ok(text)) => assert!(text.is_none(), "{port}"),
                (failure, got) => panic!("{port} answered {got:?} with failure {failure:?}"),
            }
        }
    }
}

#[tokio::test]
async fn the_exec_shell_preference_answers_through_the_face() {
    let dir = std::env::temp_dir().join(format!("dim-exec-shell-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let root = Ctx::root().unwrap();
    let plugin = root.plugin(FileStoragePlugin::new(vec![dir.clone()]));
    let mut status = plugin.watch();
    while status.borrow().state != FiberState::Active {
        assert_ne!(
            status.borrow().state,
            FiberState::Failed,
            "{:?}",
            *status.borrow()
        );
        status.changed().await.unwrap();
    }
    let storage = root.get::<FileStorage>().unwrap();
    let host = ExecShellSettingsHost::new(
        Some((storage, 0, "exec-shell.json".into())),
        std::env::vars_os().collect(),
    );
    let binding = host.clone();
    root.provide_at(Key::<ExecShellSettingsHost>::of(), Arc::new(host))
        .unwrap();

    let methods = face(&root, "execShellSettingsHost")
        .methods()
        .expect("a data face");
    assert_eq!(methods["read"], "async");
    assert_eq!(methods["update"], "async");

    let never = || -> dim_agent_capabilities::host::CancelledFn {
        let token = CancellationToken::new();
        Arc::new(move || {
            let token = token.clone();
            Box::pin(async move {
                token.cancelled().await;
                Ok(())
            }) as rutis::host::BoxFuture<'static, Result<(), rutis::Error>>
        })
    };
    let read = binding
        .read(dim_agent_capabilities::Empty {}, never())
        .await
        .unwrap();
    let wire_read = call_args(
        &face(&root, "execShellSettingsHost"),
        "read",
        vec![serde_json::json!({}).into(), never_callback()],
    )
    .await
    .unwrap();
    assert_eq!(
        wire_read,
        serde_json::to_value(&read).unwrap(),
        "the binding and the wire answer the same"
    );
    assert_eq!(read.revision, "absent");
    assert!(read.config_error.is_none());
    let shell = read
        .shells
        .first()
        .expect("a detected shell")
        .executable_path
        .clone();

    let updated = binding
        .update(
            dim_agent_capabilities::host_platform::UpdateExecShellSettings {
                expected_revision: "absent".into(),
                executable_path: Some(shell.clone()),
            },
            never(),
        )
        .await
        .unwrap();
    assert_eq!(updated.executable_path.as_deref(), Some(shell.as_str()));
    assert_ne!(updated.revision, "absent");

    let request = json!({"expectedRevision": "absent", "executablePath": shell});
    let wire_conflict = call_args(
        &face(&root, "execShellSettingsHost"),
        "update",
        vec![RpcValue::Data(request.clone()), never_callback()],
    )
    .await
    .unwrap_err();
    let text = format!("{wire_conflict:?}");
    assert!(text.contains("conflict"), "{text}");
    let conflict = binding
        .update(
            dim_agent_capabilities::host_platform::UpdateExecShellSettings {
                expected_revision: "absent".into(),
                executable_path: Some(shell),
            },
            never(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        conflict,
        dim_agent_capabilities::host_platform::ExecShellSettingsError::Conflict
    ));
    std::fs::remove_dir_all(dir).unwrap();
}
