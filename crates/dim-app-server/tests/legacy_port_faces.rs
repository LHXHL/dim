use dim_agent_capabilities::methods::{
    CallerConnection, Callers, Interruption, MethodDecl, MethodProvider, NotifyError,
};
use dim_app_server::{
    BoundAddresses, CallChannel, CallChannelError, ClosedRequest, ListenAddresses,
    ListenAddressesError, NotifyRequest,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost};
use rutis_bridge::session::call_service;
use serde_json::{Map, Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

async fn wire<T: serde::de::DeserializeOwned + serde::Serialize>(
    root: &Ctx,
    name: &str,
    method: &str,
    args: impl serde::Serialize,
) -> T {
    call_service(root, name, method, args)
        .await
        .unwrap_or_else(|error| panic!("{name}.{method}: {error}"))
}

#[tokio::test]
async fn the_bound_addresses_answer_the_same_through_the_binding_and_the_face() {
    let root = Ctx::root().unwrap();
    root.provide(ListenAddresses::for_test(
        Some(PathBuf::from("/tmp/dim.sock")),
        Some("dim-pipe".into()),
        Some("127.0.0.1:4100".parse().unwrap()),
    ))
    .unwrap();
    let binding = root.get::<ListenAddresses>().unwrap().read().unwrap();
    let face: BoundAddresses = wire(&root, "listenAddresses", "read", ()).await;
    assert_eq!(binding, face);
    assert_eq!(
        face,
        BoundAddresses {
            unix_path: Some("/tmp/dim.sock".into()),
            pipe_name: Some("dim-pipe".into()),
            websocket_address: Some("127.0.0.1:4100".into()),
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn non_utf8_unix_path_rejects_with_invalid_path_on_binding_and_wire() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let root = Ctx::root().unwrap();
    let invalid = PathBuf::from(OsStr::from_bytes(b"/tmp/dim-\xff.sock"));
    root.provide(ListenAddresses::for_test(Some(invalid), None, None))
        .unwrap();
    let binding = root.get::<ListenAddresses>().unwrap().read().unwrap_err();
    assert!(matches!(binding, ListenAddressesError::InvalidPath { .. }));
    let wire_error = call_service::<BoundAddresses>(&root, "listenAddresses", "read", ())
        .await
        .unwrap_err();
    assert_eq!(wire_error.code(), Some("invalid_path"), "{wire_error}");
}

type RecordedNotifications = Arc<Mutex<Vec<(String, Map<String, Value>)>>>;

struct StubConnection {
    id: &'static str,
    writes: RecordedNotifications,
    closed: CancellationToken,
    too_large: bool,
}

impl CallerConnection for StubConnection {
    fn id(&self) -> &str {
        self.id
    }
    fn notify(&self, method: &str, params: Map<String, Value>) -> Result<(), NotifyError> {
        if self.too_large {
            return Err(NotifyError::TooLarge);
        }
        self.writes
            .lock()
            .unwrap()
            .push((method.to_owned(), params));
        Ok(())
    }
    fn closed(&self) -> BoxFuture<'static, ()> {
        let closed = self.closed.clone();
        Box::pin(async move { closed.cancelled().await })
    }
    fn is_closed(&self) -> bool {
        self.closed.is_cancelled()
    }
}

#[tokio::test]
async fn call_channel_binding_and_wire_enforces_declarations_limits_and_close() {
    let root = Ctx::root().unwrap();
    let callers = Arc::new(Callers::default());
    root.provide(CallChannel::new(callers.clone())).unwrap();
    let channel = root.get::<CallChannel>().unwrap();

    let mut decl = MethodDecl::new("notes.read", false, Interruption::Drain);
    decl.notifications = vec!["notes.changed".into()];
    let provider = MethodProvider::new(
        &root,
        "notes",
        vec![decl],
        Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
        true,
    )
    .unwrap();

    let writes = Arc::new(Mutex::new(Vec::new()));
    let closed = CancellationToken::new();
    let conn: Arc<dyn CallerConnection> = Arc::new(StubConnection {
        id: "conn-1",
        writes: writes.clone(),
        closed: closed.clone(),
        too_large: false,
    });
    let registration = callers.record(
        root.instance(),
        &conn,
        conn.clone(),
        "call-1",
        &provider,
        &closed,
    );

    let mut params = Map::new();
    params.insert("step".into(), json!(1));
    channel
        .notify(
            &root,
            NotifyRequest {
                connection_id: "conn-1".into(),
                call_id: "call-1".into(),
                method: "notes.changed".into(),
                params: params.clone(),
            },
        )
        .unwrap();
    assert_eq!(
        *writes.lock().unwrap(),
        vec![("notes.changed".to_owned(), params)]
    );

    let undeclared = channel
        .notify(
            &root,
            NotifyRequest {
                connection_id: "conn-1".into(),
                call_id: "call-1".into(),
                method: "notes.other".into(),
                params: Map::new(),
            },
        )
        .unwrap_err();
    assert!(matches!(undeclared, CallChannelError::Undeclared { .. }));
    assert_eq!(
        serde_json::to_value(&undeclared).unwrap()["code"],
        "undeclared"
    );

    let gone = channel
        .notify(
            &root,
            NotifyRequest {
                connection_id: "missing".into(),
                call_id: "call-1".into(),
                method: "notes.changed".into(),
                params: Map::new(),
            },
        )
        .unwrap_err();
    assert!(matches!(gone, CallChannelError::Gone { .. }));
    assert_eq!(serde_json::to_value(&gone).unwrap()["code"], "gone");

    channel
        .closed(
            &root,
            ClosedRequest {
                connection_id: "missing".into(),
            },
        )
        .await;

    let big: Arc<dyn CallerConnection> = Arc::new(StubConnection {
        id: "conn-big",
        writes: writes.clone(),
        closed: CancellationToken::new(),
        too_large: true,
    });
    let _big_reg = callers.record(
        root.instance(),
        &big,
        big.clone(),
        "call-big",
        &provider,
        &CancellationToken::new(),
    );
    let too_large = channel
        .notify(
            &root,
            NotifyRequest {
                connection_id: "conn-big".into(),
                call_id: "call-big".into(),
                method: "notes.changed".into(),
                params: Map::new(),
            },
        )
        .unwrap_err();
    assert!(matches!(too_large, CallChannelError::TooLarge { .. }));
    assert_eq!(
        serde_json::to_value(&too_large).unwrap()["code"],
        "too_large"
    );

    let waiting = {
        let channel = channel.clone();
        let ctx = root.clone();
        tokio::spawn(async move {
            channel
                .closed(
                    &ctx,
                    ClosedRequest {
                        connection_id: "conn-1".into(),
                    },
                )
                .await
        })
    };
    tokio::task::yield_now().await;
    assert!(
        !waiting.is_finished(),
        "open connection keeps closed pending"
    );
    closed.cancel();
    waiting.await.unwrap();

    let no_caller = call_service::<()>(
        &root,
        "callChannel",
        "closed",
        (ClosedRequest {
            connection_id: "conn-1".into(),
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(no_caller.code(), Some("bad-value"), "{no_caller}");
    assert!(
        no_caller.to_string().contains("calling row's context"),
        "{no_caller}"
    );

    registration.finish();
    root.shutdown().await.unwrap();
}
