use dim_agent_capabilities::{
    defaults, host_platform::testing::ensure_write_root_ace_raw,
    model_provider::ModelProviderPlugin, workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionConfig};
use dim_agent_types::{PermissionPolicy, PermissionPreset};
use dim_app_server::{ServerConfig, serve};
use serde_json::{Value, json};
use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, PSECURITY_DESCRIPTOR, PSID,
    },
    System::SystemServices::ACCESS_ALLOWED_ACE_TYPE,
};

async fn rpc(
    client: &mut BufReader<NamedPipeClient>,
    id: u32,
    method: &str,
    params: Value,
) -> Value {
    let mut frame = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .unwrap();
    frame.push(b'\n');
    client.get_mut().write_all(&frame).await.unwrap();
    loop {
        let mut line = String::new();
        assert_ne!(client.read_line(&mut line).await.unwrap(), 0);
        let reply: Value = serde_json::from_str(&line).unwrap();
        if reply["id"] == id {
            assert!(reply.get("error").is_none(), "{reply}");
            return reply["result"].clone();
        }
    }
}

fn dacl_has_sid(path: &Path, sid_str: &str) -> bool {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16; `sd` is freed below with `LocalFree`.
    let code = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    assert_eq!(code, ERROR_SUCCESS, "GetNamedSecurityInfoW failed: {code}");
    let mut info = ACL_SIZE_INFORMATION::default();
    if !dacl.is_null() {
        // SAFETY: `dacl` is a valid non-null ACL inside `sd`.
        assert_ne!(
            unsafe {
                GetAclInformation(
                    dacl,
                    (&raw mut info).cast(),
                    std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            },
            0
        );
    }
    let sid_wide: Vec<u16> = sid_str.encode_utf16().chain(std::iter::once(0)).collect();
    let mut target_sid: PSID = ptr::null_mut();
    // SAFETY: `sid_wide` is NUL-terminated UTF-16; `target_sid` is freed below.
    assert_ne!(
        unsafe { ConvertStringSidToSidW(sid_wide.as_ptr(), &mut target_sid) },
        0
    );
    let mut found = false;
    for index in 0..info.AceCount {
        let mut ace_ptr: *mut std::ffi::c_void = ptr::null_mut();
        // SAFETY: `index < info.AceCount` for live ACL `dacl`.
        if unsafe { GetAce(dacl, index, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
            continue;
        }
        // SAFETY: every ACE begins with `ACE_HEADER`.
        let header = unsafe { &*ace_ptr.cast::<ACE_HEADER>() };
        if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE {
            continue;
        }
        // SAFETY: `ACCESS_ALLOWED_ACE_TYPE` guarantees `ACCESS_ALLOWED_ACE` layout.
        let ace = unsafe { &*ace_ptr.cast::<ACCESS_ALLOWED_ACE>() };
        let ace_sid = (&raw const ace.SidStart).cast_mut().cast();
        // SAFETY: both SID pointers are valid.
        if unsafe { EqualSid(ace_sid, target_sid) } != 0 {
            found = true;
            break;
        }
    }
    // SAFETY: `target_sid` was allocated by `ConvertStringSidToSidW`.
    unsafe { LocalFree(target_sid as HLOCAL) };
    if !sd.is_null() {
        // SAFETY: `sd` was allocated by `GetNamedSecurityInfoW`.
        unsafe { LocalFree(sd as HLOCAL) };
    }
    found
}

fn normalized_key(path: &Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap();
    canonical
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_ascii_lowercase()
}

fn read_cap_sids(product_home: &Path) -> serde_json::Map<String, Value> {
    let raw = std::fs::read_to_string(product_home.join("sandbox").join("windows-cap-sids.json"))
        .unwrap();
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    parsed["roots"].as_object().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grant_removal_revokes_windows_cap_sid_aces_respecting_shared_and_active_references() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let root =
            std::env::temp_dir().join(format!("dim-win-grant-revoke-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = PathBuf::from(
            std::fs::canonicalize(&root)
                .unwrap()
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_owned(),
        );
        let product_home = root.join("dimcode");
        let native = product_home.join("rust");
        let work_a = root.join("work-a");
        let work_b = root.join("work-b");
        let single_dir = root.join("single-dir");
        let shared_dir = root.join("shared-dir");
        let deleted_dir = root.join("deleted-dir");
        for dir in [
            &product_home,
            &work_a,
            &work_b,
            &single_dir,
            &shared_dir,
            &deleted_dir,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let sid_single = "S-1-5-21-1001-2001-3001-4001";
        let sid_shared = "S-1-5-21-1002-2002-3002-4002";
        let sid_work_b = "S-1-5-21-1003-2003-3003-4003";
        let sid_deleted = "S-1-5-21-1004-2004-3004-4004";
        ensure_write_root_ace_raw(&single_dir, sid_single, true).unwrap();
        ensure_write_root_ace_raw(&shared_dir, sid_shared, true).unwrap();
        ensure_write_root_ace_raw(&work_b, sid_work_b, true).unwrap();
        ensure_write_root_ace_raw(&deleted_dir, sid_deleted, true).unwrap();

        let single_key = normalized_key(&single_dir);
        let shared_key = normalized_key(&shared_dir);
        let work_b_key = normalized_key(&work_b);
        let deleted_key = normalized_key(&deleted_dir);
        let sandbox_dir = product_home.join("sandbox");
        std::fs::create_dir_all(&sandbox_dir).unwrap();
        let mut roots = serde_json::Map::new();
        roots.insert(single_key.clone(), json!(sid_single));
        roots.insert(shared_key.clone(), json!(sid_shared));
        roots.insert(work_b_key.clone(), json!(sid_work_b));
        roots.insert(deleted_key.clone(), json!(sid_deleted));
        std::fs::write(
            sandbox_dir.join("windows-cap-sids.json"),
            serde_json::to_vec_pretty(&json!({ "roots": roots })).unwrap(),
        )
        .unwrap();

        assert!(dacl_has_sid(&single_dir, sid_single));
        assert!(dacl_has_sid(&shared_dir, sid_shared));
        assert!(dacl_has_sid(&work_b, sid_work_b));

        let pipe_name = format!(r"\\.\pipe\dim-win-grant-revoke-{}", uuid::Uuid::new_v4());
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::install_local_execution(
            &mut builder,
            ModelProviderPlugin::new,
            WorkspaceToolsConfig {
                boundary: None,
                output_root: native.join("outputs"),
            },
            dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
        );
        dim_app_server::permissions::rules::install(&mut builder);
        dim_app_server::permissions::session_grants::install(&mut builder);
        dim_agent_capabilities::permission::file_access::install(&mut builder);
        defaults::mock_model_hosts(&mut builder);

        let server = serve(
            builder,
            ServerConfig {
                product_home: Some(product_home.clone()),
                target_home: Some(native),
                pipe_name: Some(pipe_name.clone()),
                websocket_address: None,
                session_defaults: SessionConfig {
                    tools: Some(vec!["read".into(), "write".into()]),
                    permission_policy: PermissionPolicy {
                        preset: PermissionPreset::WorkspaceWrite,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut client = BufReader::new(ClientOptions::new().open(&pipe_name).unwrap());
        let mut next_id = 1u32;
        let mut id = || {
            let current = next_id;
            next_id += 1;
            current
        };
        rpc(
            &mut client,
            id(),
            "hello",
            json!({"protocolVersion": 3, "clientKind": "cli"}),
        )
        .await;
        let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
        let entry = json!({
            "modelId": "alpha",
            "displayName": "alpha",
            "status": "active",
            "capabilities": caps,
        });
        rpc(
            &mut client,
            id(),
            "provider.create",
            json!({
                "providerId": "018ec73f-0000-7000-8000-000000000001",
                "displayName": "Fixture",
                "connection": {
                    "driverKind": "openai-compatible",
                    "baseUrl": "https://model.example/v1",
                    "auth": {"type": "bearer"},
                    "credential": {"action": "set", "value": "fixture-access"},
                },
                "models": [entry],
                "enabled": true,
            }),
        )
        .await;
        rpc(
            &mut client,
            id(),
            "provider.select",
            json!({"providerId": "018ec73f-0000-7000-8000-000000000001", "modelId": "alpha"}),
        )
        .await;

        let sid_b =
            rpc(&mut client, id(), "session.create", json!({"cwd": work_b})).await["sessionId"]
                .as_str()
                .unwrap()
                .to_owned();

        rpc(
            &mut client,
            id(),
            "workspace.grants.add",
            json!({"workspaceRoot": work_a, "path": single_dir, "kind": "dir", "mode": "write"}),
        )
        .await;
        rpc(
            &mut client,
            id(),
            "workspace.grants.remove",
            json!({"workspaceRoot": work_a, "path": single_dir}),
        )
        .await;
        assert!(!dacl_has_sid(&single_dir, sid_single));
        assert!(!read_cap_sids(&product_home).contains_key(&single_key));

        rpc(
            &mut client,
            id(),
            "workspace.grants.add",
            json!({"workspaceRoot": work_a, "path": shared_dir, "kind": "dir", "mode": "write"}),
        )
        .await;
        rpc(
            &mut client,
            id(),
            "session.grants.add",
            json!({"sessionId": sid_b, "path": shared_dir, "kind": "dir", "mode": "write"}),
        )
        .await;
        rpc(
            &mut client,
            id(),
            "workspace.grants.remove",
            json!({"workspaceRoot": work_a, "path": shared_dir}),
        )
        .await;
        assert!(dacl_has_sid(&shared_dir, sid_shared));
        assert!(read_cap_sids(&product_home).contains_key(&shared_key));
        rpc(
            &mut client,
            id(),
            "session.grants.remove",
            json!({"sessionId": sid_b, "path": shared_dir}),
        )
        .await;
        assert!(!dacl_has_sid(&shared_dir, sid_shared));
        assert!(!read_cap_sids(&product_home).contains_key(&shared_key));

        rpc(
            &mut client,
            id(),
            "workspace.grants.add",
            json!({"workspaceRoot": work_a, "path": work_b, "kind": "dir", "mode": "write"}),
        )
        .await;
        rpc(
            &mut client,
            id(),
            "workspace.grants.remove",
            json!({"workspaceRoot": work_a, "path": work_b}),
        )
        .await;
        assert!(dacl_has_sid(&work_b, sid_work_b));
        assert!(read_cap_sids(&product_home).contains_key(&work_b_key));

        rpc(
            &mut client,
            id(),
            "workspace.grants.add",
            json!({"workspaceRoot": work_a, "path": deleted_dir, "kind": "dir", "mode": "write"}),
        )
        .await;
        std::fs::remove_dir_all(&deleted_dir).unwrap();
        rpc(
            &mut client,
            id(),
            "workspace.grants.remove",
            json!({"workspaceRoot": work_a, "path": deleted_dir}),
        )
        .await;
        assert!(!read_cap_sids(&product_home).contains_key(&deleted_key));

        server.shutdown();
        server.join().await.unwrap();
        let _ = std::fs::remove_dir_all(&root);
    })
    .await
    .unwrap();
}
