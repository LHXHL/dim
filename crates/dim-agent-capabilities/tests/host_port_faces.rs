//! The process host ports whose owner is a Settings source or a model
//! catalogue: the switches, the installed runtimes, PromptSuggestion's
//! document and the two model ports. Each face is served under its own name
//! for any language, the documented request object is `{}`, and the Rust
//! binding calls the same operations. These tests pin that the binding and the
//! wire answer the same, that a cancelled or abandoned call ends the owner's
//! read, and that a failure keeps the code its caller acts on
//! ([service faces §4.10](../../../docs/design/service-faces.md#410-宿主读取端口与-provider-选择)).
use dim_agent_capabilities::execution_settings::{
    ExecutionSettings, ExecutionSettingsError, ExecutionSettingsHost,
};
use dim_agent_capabilities::file_storage::{FileStorage, FileStoragePlugin};
use dim_agent_capabilities::host::{HostError, HostErrorKind, HostFuture, ModelPortError};
use dim_agent_capabilities::host_platform::ExecShellSettingsHost;
use dim_agent_capabilities::prompt_suggestion::{
    PromptSuggestionSettings, PromptSuggestionSettingsError, PromptSuggestionSettingsHost,
};
use dim_agent_capabilities::provider_service::{
    ProviderOperations, ProviderService, ResolveRequest, SelectableReply, SelectableRequest,
};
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
use std::sync::{Arc, Mutex};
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
async fn the_execution_switches_answer_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    let switches = ExecutionSettings {
        sandbox: true,
        network: false,
    };
    dim_agent_capabilities::execution_settings::provide(
        &root,
        &ExecutionSettingsHost::fixed(switches),
    )
    .unwrap();
    let binding = root.get::<ExecutionSettingsHost>().unwrap();
    let cancel = CancellationToken::new();
    assert_eq!(
        binding
            .read(cancel.clone())
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        wire::<ExecutionSettings>(&root, "executionSettingsHost", "read").await
    );
    assert_eq!(
        wire::<ExecutionSettings>(&root, "executionSettingsHost", "read").await,
        switches
    );
    assert!(
        !cancel.is_cancelled(),
        "a completed read preserves its caller's token"
    );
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
async fn the_prompt_suggestion_document_answers_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    let document = PromptSuggestionSettings {
        enabled: true,
        max_chars: 120,
    };
    let read =
        PromptSuggestionSettingsHost::new(Arc::new(move |_| Box::pin(async move { Ok(document) })));
    dim_agent_capabilities::prompt_suggestion::provide_settings(&root, &read).unwrap();
    let binding = root.get::<PromptSuggestionSettingsHost>().unwrap();
    let over_the_wire =
        wire::<PromptSuggestionSettings>(&root, "promptSuggestionSettingsHost", "read").await;
    assert_eq!(
        binding
            .read(CancellationToken::new())
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        over_the_wire
    );
    assert_eq!(
        over_the_wire, document,
        "the document keeps its Settings spelling"
    );
}

struct SelectableOwner;

impl ProviderOperations for SelectableOwner {
    fn resolve(
        &self,
        request: ResolveRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ModelSelection> {
        let id = request.explicit.unwrap_or(ModelId {
            provider_id: "provider".into(),
            model_id: "default".into(),
        });
        Box::pin(async move {
            Ok(ModelSelection {
                provider_id: id.provider_id,
                model_id: id.model_id,
                capability_snapshot: None,
                config: None,
                metadata: None,
            })
        })
    }

    fn preferences(
        &self,
        _request: dim_agent_capabilities::provider_service::PreferencesRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ModelSelection> {
        Box::pin(async { Err(HostError::failed("not offered")) })
    }

    fn selectable(
        &self,
        _request: SelectableRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, SelectableReply> {
        Box::pin(async {
            Ok(SelectableReply {
                models: Vec::new(),
                default: None,
                modality: vec![ModalityModelSnapshot {
                    target: ModelId {
                        provider_id: "provider".into(),
                        model_id: "media".into(),
                    },
                    operations: vec!["image.generate".into()],
                    protocol: ModelProtocol::OpenaiCompatible,
                }],
            })
        })
    }

    fn invoke(
        &self,
        _request: dim_agent_capabilities::provider_service::InvokeRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, dim_agent_capabilities::provider_service::InvokeReply> {
        Box::pin(async { Err(HostError::failed("not offered")) })
    }
}

#[tokio::test]
async fn the_provider_snapshot_answers_its_documented_request() {
    let root = Ctx::root().unwrap();
    root.provide(ProviderService::new(Arc::new(SelectableOwner)))
        .unwrap();
    let binding = root.get::<ProviderService>().unwrap();
    let empty = wire::<SelectableReply>(&root, "providerService", "selectable").await;
    assert!(empty.models.is_empty());
    assert_eq!(
        binding
            .selectable(SelectableRequest {})
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        empty
    );
    assert_eq!(empty.modality.len(), 1);
    let refused = call(&face(&root, "providerService"), "selectable", json!([]))
        .await
        .expect_err("a positional array is not the documented request object");
    assert_eq!(refused.code(), Some("invalid_request"));
    let refused = call(
        &face(&root, "providerService"),
        "selectable",
        json!({"unexpected": true}),
    )
    .await
    .expect_err("an unknown request field is refused");
    assert_eq!(refused.code(), Some("invalid_request"));
}

#[tokio::test]
async fn the_model_selection_answers_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    root.provide(ProviderService::new(Arc::new(SelectableOwner)))
        .unwrap();
    let binding = root.get::<ProviderService>().unwrap();
    let request = ResolveRequest {
        explicit: Some(ModelId {
            provider_id: "provider".into(),
            model_id: "chosen".into(),
        }),
        cwd: Some("/work".into()),
    };
    let reply = call(
        &face(&root, "providerService"),
        "resolve",
        serde_json::to_value(&request).unwrap(),
    )
    .await
    .unwrap();
    let selected: ModelSelection = serde_json::from_value(reply).unwrap();
    assert_eq!(
        binding
            .resolve(request)
            .now_or_never()
            .expect("a ready native read needs no bridge task")
            .unwrap(),
        selected
    );
    assert_eq!(selected.model_id, "chosen");
}

struct FailingOwner;

impl ProviderOperations for FailingOwner {
    fn resolve(
        &self,
        _request: ResolveRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ModelSelection> {
        Box::pin(async { Err(HostError::Cancelled("the owner closed".into())) })
    }

    fn preferences(
        &self,
        _request: dim_agent_capabilities::provider_service::PreferencesRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ModelSelection> {
        Box::pin(async { Err(HostError::failed("not offered")) })
    }

    fn selectable(
        &self,
        _request: SelectableRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, SelectableReply> {
        Box::pin(async { Err(HostError::classified(HostErrorKind::Other, "storage")) })
    }

    fn invoke(
        &self,
        _request: dim_agent_capabilities::provider_service::InvokeRequest,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, dim_agent_capabilities::provider_service::InvokeReply> {
        Box::pin(async { Err(HostError::failed("not offered")) })
    }
}

#[tokio::test]
async fn a_host_failure_keeps_the_code_its_caller_acts_on() {
    let root = Ctx::root().unwrap();
    root.provide(ProviderService::new(Arc::new(FailingOwner)))
        .unwrap();
    let cancelled = call(&face(&root, "providerService"), "resolve", json!({}))
        .await
        .expect_err("the owner fails");
    assert_eq!(cancelled.code(), Some("cancelled"));
    let failed = call(&face(&root, "providerService"), "selectable", json!({}))
        .await
        .expect_err("the owner fails");
    assert_eq!(failed.code(), Some("failed"));
    let binding = root.get::<ProviderService>().unwrap();
    let cancelled = binding.resolve(ResolveRequest::default()).await;
    assert!(
        matches!(cancelled, Err(ModelPortError::Cancelled { .. })),
        "{cancelled:?}"
    );
    let failed = binding.selectable(SelectableRequest {}).await;
    assert!(
        matches!(failed, Err(ModelPortError::Failed { .. })),
        "{failed:?}"
    );
}

/// A switch read that runs on its own worker, as an owner's catalog read does:
/// the worker holds the call's token, so it observes a cancellation that drops
/// the call's future.
fn watched(
    started: Arc<tokio::sync::Notify>,
    cancelled: Arc<Mutex<Option<bool>>>,
    settled: Arc<tokio::sync::Notify>,
) -> ExecutionSettingsHost {
    ExecutionSettingsHost::new(Arc::new(move |cancel: CancellationToken| {
        let started = started.clone();
        let cancelled = cancelled.clone();
        let settled = settled.clone();
        Box::pin(async move {
            let worker = cancel.clone();
            tokio::spawn(async move {
                worker.cancelled().await;
                *cancelled.lock().unwrap() = Some(true);
                settled.notify_one();
            });
            started.notify_one();
            std::future::pending::<()>().await;
            unreachable!("the call's own future never answers")
        })
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_native_and_abandoned_native_or_wire_reads_settle_the_owner() {
    for mode in ["wire_drop", "native_drop", "native_cancel"] {
        let root = Ctx::root().unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let cancelled = Arc::new(Mutex::new(None));
        let settled = Arc::new(tokio::sync::Notify::new());
        dim_agent_capabilities::execution_settings::provide(
            &root,
            &watched(started.clone(), cancelled.clone(), settled.clone()),
        )
        .unwrap();
        let caller = CancellationToken::new();
        let entered = started.notified();
        let held = if mode == "wire_drop" {
            let reply = face(&root, "executionSettingsHost")
                .invoke("read", RpcValue::List(vec![json!({}).into()]))
                .unwrap();
            let RpcValue::Reference(wait) = reply else {
                panic!("the face answers a future");
            };
            tokio::spawn(async move {
                wait.wait_async()
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
        } else {
            let binding = root.get::<ExecutionSettingsHost>().unwrap();
            let cancel = caller.clone();
            tokio::spawn(async move {
                binding
                    .read(cancel)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), entered)
            .await
            .expect("the owner's read starts once its wait does");
        if mode == "native_cancel" {
            caller.cancel();
            let result = tokio::time::timeout(std::time::Duration::from_secs(5), held)
                .await
                .expect("cancelling the caller ends its read")
                .unwrap();
            assert!(
                result.is_err(),
                "{mode}: cancellation is not a successful read"
            );
        } else {
            held.abort();
            let _ = held.await;
            assert!(
                !caller.is_cancelled(),
                "{mode}: dropping a read preserves its caller's token"
            );
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), settled.notified())
            .await
            .expect("ending the call cancels the owner's worker");
        assert_eq!(*cancelled.lock().unwrap(), Some(true), "{mode}");
    }
}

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
async fn command_rule_reads_cancel_the_same_owner_work_through_native_and_wire_calls() {
    use dim_agent_capabilities::{
        host::HostFuture,
        permission::{CommandRules, ReadCommandRules},
    };
    use dim_agent_types::CommandRule;
    struct Rules(tokio::sync::mpsc::UnboundedSender<CancellationToken>);
    impl ReadCommandRules for Rules {
        fn rules(&self, cancel: CancellationToken) -> HostFuture<'_, Vec<CommandRule>> {
            self.0.send(cancel).unwrap();
            Box::pin(std::future::pending())
        }
    }
    for mode in ["native_cancel", "native_drop", "wire_drop"] {
        let (started, mut reads) = tokio::sync::mpsc::unbounded_channel();
        let binding = Arc::new(CommandRules(Arc::new(Rules(started))));
        let caller = CancellationToken::new();
        let task = if mode == "wire_drop" {
            let face: Arc<dyn HostDispatch> = binding.clone();
            tokio::spawn(async move {
                call(&face, "read", json!({}))
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
        } else {
            let owner = binding.clone();
            let cancel = caller.clone();
            tokio::spawn(async move {
                owner
                    .read(cancel)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
        };
        let owner_cancel = tokio::time::timeout(std::time::Duration::from_secs(5), reads.recv())
            .await
            .expect("the command rules owner receives the read")
            .unwrap();
        if mode == "native_cancel" {
            caller.cancel();
            assert!(task.await.unwrap().is_err());
        } else {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(
                !caller.is_cancelled(),
                "dropping a read must preserve its caller token"
            );
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), owner_cancel.cancelled())
            .await
            .expect("ending the read cancels its owner's work");
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(binding.read(cancelled).await.is_err());
        assert!(
            reads.try_recv().is_err(),
            "a pre-cancelled read never enters the owner"
        );
    }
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
fn prompt_ports(owner: Arc<PromptRead>) -> [(Arc<dyn HostDispatch>, &'static str); 3] {
    [
        (
            Arc::new(dim_agent_capabilities::prompt_sources::BasePromptSettingsHost(owner.clone())),
            "base",
        ),
        (
            Arc::new(dim_agent_capabilities::skills::SkillsInstructionsSettingsHost(owner.clone())),
            "instructions",
        ),
        (
            Arc::new(dim_agent_capabilities::summary_strategy::SummaryPromptSettingsHost(owner)),
            "systemPrompt",
        ),
    ]
}

#[tokio::test]
async fn prompt_override_faces_preserve_missing_text_and_owner_failures() {
    for failure in [None, Some(HostError::failed("prompts settings: closed"))] {
        let owner = Arc::new(PromptRead {
            started: None,
            failure: failure.clone(),
        });
        for (port, method) in prompt_ports(owner) {
            let result = call(&port, method, json!({})).await;
            if let Some(error) = &failure {
                let rejected = result.unwrap_err();
                assert_eq!(rejected.code(), Some("failed"));
                assert!(rejected.to_string().contains(&error.to_string()));
            } else {
                assert_eq!(result.unwrap(), Value::Null);
            }
            assert_eq!(
                call(&port, method, json!({"extra":true}))
                    .await
                    .unwrap_err()
                    .code(),
                Some("invalid_request")
            );
        }
    }
}

#[tokio::test]
async fn abandoning_each_prompt_override_face_cancels_its_owner_read() {
    let (started, mut reads) = tokio::sync::mpsc::unbounded_channel();
    let owner = Arc::new(PromptRead {
        started: Some(started),
        failure: None,
    });
    for (port, method) in prompt_ports(owner) {
        let read = tokio::spawn(async move { call(&port, method, json!({})).await });
        let cancel = tokio::time::timeout(std::time::Duration::from_secs(5), reads.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!cancel.is_cancelled());
        read.abort();
        let _ = read.await;
        tokio::time::timeout(std::time::Duration::from_secs(5), cancel.cancelled())
            .await
            .expect("dropping the wire wait cancels the owner read");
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
