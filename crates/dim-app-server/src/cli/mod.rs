#[cfg(windows)]
mod pipe_client;

use crate::{
    ServerConfig, ShutdownReason, collaboration,
    permissions::rules as permission_rules,
    plugin_manager::hooks_settings,
    plugin_manager::runtime_manager::Runtimes,
    plugin_manager::session_typescript::{PythonConfig, SessionTypeScriptConfig},
    serve,
};
use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    context::model::ProductContextModel,
    context::summary_strategy::ProductSummaryStrategyConfig,
    defaults,
    defaults::adapters::{DefaultPrepareModelPlugin, MockTools},
    history::HistoryRenderer,
    host::PrepareContextHost,
    model_provider::ModelProviderPlugin,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

pub fn run(args: impl IntoIterator<Item = String>) -> Result<(), Box<dyn std::error::Error>> {
    run_with(args, None, |_| {})
}

pub fn process_entry(
    args: impl IntoIterator<Item = String>,
    managed_provider: Option<crate::provider::managed_provider::ManagedProviderRow>,
    install: fn(&mut AgentBuilder),
    acquire: fn() -> Result<(), String>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    close_inherited_descriptors();
    acquire()?;
    run_with(args, managed_provider, install)
}

#[cfg(unix)]
fn close_inherited_descriptors() {
    #[cfg(target_os = "linux")]
    if close_range_above_standard_error() {
        return;
    }
    if close_enumerated_descriptors() {
        return;
    }
    close_bounded_descriptors();
}

#[cfg(target_os = "linux")]
fn close_range_above_standard_error() -> bool {
    // SAFETY: the range covers descriptors this process owns and closing
    // them is what the call does.
    let closed = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_long,
            libc::c_uint::MAX as libc::c_long,
            0 as libc::c_long,
        )
    };
    closed == 0
}

#[cfg(unix)]
fn close_enumerated_descriptors() -> bool {
    #[cfg(target_os = "linux")]
    let directories = ["/proc/self/fd", "/dev/fd"];
    #[cfg(not(target_os = "linux"))]
    let directories = ["/dev/fd"];
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        let descriptors = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter(|descriptor| *descriptor > 2)
            .collect::<Vec<_>>();
        for descriptor in descriptors {
            // SAFETY: close is async-signal-safe and the descriptor belongs
            // to this process; EBADF means it was already released.
            unsafe { libc::close(descriptor) };
        }
        return true;
    }
    false
}

#[cfg(unix)]
fn close_bounded_descriptors() {
    let (bound, source) = descriptor_bound();
    eprintln!(
        "Could not list this process's inherited descriptors; closing 3 up to {bound} ({source})"
    );
    for descriptor in 3..bound {
        // SAFETY: as above.
        unsafe { libc::close(descriptor) };
    }
}

#[cfg(unix)]
fn descriptor_bound() -> (libc::c_int, &'static str) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes only into the struct given to it.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
        if let Some(bound) = descriptor_limit(limit.rlim_cur) {
            return (bound, "soft limit");
        }
        if let Some(bound) = descriptor_limit(limit.rlim_max) {
            return (bound, "hard limit");
        }
    }
    // SAFETY: sysconf reads no memory the caller owns.
    let open_max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    if open_max > 0 && open_max <= libc::c_int::MAX as libc::c_long {
        return (open_max as libc::c_int, "_SC_OPEN_MAX");
    }
    (65_536, "fixed cap")
}

#[cfg(unix)]
fn descriptor_limit(limit: libc::rlim_t) -> Option<libc::c_int> {
    (limit != libc::RLIM_INFINITY && limit <= libc::c_int::MAX as libc::rlim_t)
        .then_some(limit as libc::c_int)
}

pub fn model_profile(
    path: &std::path::Path,
) -> Result<(Arc<AimuxModels>, crate::protocol::DaemonProfile), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path)?;
    let file: ModelConfigFile = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid model configuration {} at line {}, column {}",
            path.display(),
            error.line(),
            error.column()
        )
    })?;
    let models = Arc::new(AimuxModels::from_config(file)?);
    let profile = crate::protocol::DaemonProfile::Configured {
        model_config_sha256: {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(&bytes))
        },
    };
    Ok((models, profile))
}

pub fn product_session_defaults(defaults: &mut dim_agent_runtime::SessionConfig) {
    defaults.tools = None;
    defaults.permission_policy.preset = dim_agent_types::PermissionPreset::WorkspaceWrite;
}

const MIGRATE_PROMPT_REFERENCES_USAGE: &str =
    "--migrate-prompt-references --database PATH --session ID --branch NAME";

pub fn user_agent_from_environment() -> Result<Option<String>, String> {
    let variable = match std::env::var(dim_agent_aimux::ENVIRONMENT_VARIABLE) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!(
                "{} must be valid Unicode",
                dim_agent_aimux::ENVIRONMENT_VARIABLE
            ));
        }
    };
    dim_agent_aimux::environment_user_agent(variable).map_err(|error| error.to_string())
}

pub fn run_with(
    args: impl IntoIterator<Item = String>,
    managed_provider: Option<crate::provider::managed_provider::ManagedProviderRow>,
    install: fn(&mut AgentBuilder),
) -> Result<(), Box<dyn std::error::Error>> {
    let argv: Vec<String> = args.into_iter().collect();
    if argv.first().map(String::as_str) == Some("--connect-pipe") {
        let mut args = argv.iter().skip(1);
        let name = args.next().ok_or("--connect-pipe requires a name")?;
        if args.next().is_some() {
            return Err("--connect-pipe cannot be combined with server options".into());
        }
        #[cfg(windows)]
        return crate::cli::pipe_client::run(name).map_err(Into::into);
        #[cfg(not(windows))]
        {
            let _ = name;
            return Err("--connect-pipe requires Windows".into());
        }
    }
    if argv.first().map(String::as_str) == Some("--import-postgres") {
        let [_, flag, database] = argv.as_slice() else {
            return Err("Use --import-postgres --database PATH".into());
        };
        if flag != "--database" {
            return Err("Use --import-postgres --database PATH".into());
        }
        let url_file = std::env::var_os("DIM_SESSION_POSTGRES_URL_FILE")
            .ok_or("--import-postgres requires DIM_SESSION_POSTGRES_URL_FILE")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let sessions = runtime.block_on(async {
            let pg =
                crate::storage::PostgresStorage::prepare_url_file(std::path::Path::new(&url_file))
                    .await?;
            crate::storage::postgres::import::import_postgres(std::path::Path::new(database), &pg)
                .await
        })?;
        println!("SQLite import complete ({sessions} Sessions)");
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("--export-timeline") {
        let [session, flag, database] = &argv[1..] else {
            return Err("Use --export-timeline SESSION_ID --database PATH".into());
        };
        if flag != "--database" {
            return Err("Use --export-timeline SESSION_ID --database PATH".into());
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        runtime.block_on(crate::storage::export_timeline(
            PathBuf::from(database),
            session,
            &mut out,
        ))?;
        return Ok(());
    }
    if matches!(
        argv.first().map(String::as_str),
        Some("--backup" | "--restore")
    ) {
        let [operation, source, destination] = argv.as_slice() else {
            return Err("Use --backup DATABASE ARCHIVE or --restore ARCHIVE DIRECTORY".into());
        };
        if operation == "--backup" {
            crate::storage::backup_store(source.into(), destination.into())?;
        } else {
            crate::storage::restore_store(source.into(), destination.into())?;
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("--vacuum") {
        let [flag, database] = &argv[1..] else {
            return Err("Use --vacuum --database PATH".into());
        };
        if flag != "--database" {
            return Err("Use --vacuum --database PATH".into());
        }
        let path = PathBuf::from(database);
        let vacuumed = crate::storage::vacuum_store(path.clone())?;
        println!(
            "Vacuumed {}: {} -> {} bytes\nRemoved {} unreachable content rows holding {} bytes",
            path.display(),
            vacuumed.before,
            vacuumed.after,
            vacuumed.reclaimed.rows,
            vacuumed.reclaimed.bytes
        );
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("--migrate") {
        let [flag, database] = &argv[1..] else {
            return Err("Use --migrate --database PATH".into());
        };
        if flag != "--database" {
            return Err("Use --migrate --database PATH".into());
        }
        let path = PathBuf::from(database);
        let migrated = crate::storage::migrate_store(path.clone())?;
        if let Some(backup) = &migrated.backup {
            println!(
                "Migrated {} from format v{} to v{}: {} -> {} bytes\nBackup saved at {}",
                path.display(),
                migrated.from,
                migrated.to,
                migrated.before_bytes,
                migrated.after_bytes,
                backup.display()
            );
        } else {
            println!(
                "Database {} is already at format v{} ({} bytes)",
                path.display(),
                migrated.to,
                migrated.after_bytes
            );
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("--migrate-prompt-references") {
        let mut session = None;
        let mut branch = None;
        let mut database = None;
        let mut args = argv.iter().skip(1);
        let usage = || -> Box<dyn std::error::Error> {
            format!("Use {MIGRATE_PROMPT_REFERENCES_USAGE}").into()
        };
        while let Some(flag) = args.next() {
            let value = args.next().ok_or_else(usage)?;
            match flag.as_str() {
                "--database" => database = Some(PathBuf::from(value)),
                "--session" => session = Some(value.clone()),
                "--branch" => branch = Some(value.clone()),
                _ => return Err(usage()),
            }
        }
        let (Some(database), Some(session), Some(branch)) = (database, session, branch) else {
            return Err(usage());
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let migrated = runtime.block_on(crate::storage::migrate_prompt_references(
            database.clone(),
            session.clone(),
            branch.clone(),
        ))?;
        println!(
            "{} prompt reference(s) for Session {session}, branch {branch} in {}",
            if migrated.written {
                "Wrote 1"
            } else {
                "Wrote 0"
            },
            database.display()
        );
        return Ok(());
    }
    let filter = std::env::var("RUST_LOG")
        .map(tracing_subscriber::EnvFilter::new)
        .unwrap_or_else(|_| {
            tracing_subscriber::EnvFilter::new(
                "error,dim_app_server=warn,dim_agent_aimux=warn,dim_codemode=warn",
            )
        });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .with_writer(std::io::stderr)
        .init();
    let mut config = ServerConfig {
        session_postgres_url_file: std::env::var_os("DIM_SESSION_POSTGRES_URL_FILE")
            .map(PathBuf::from),
        websocket_address: Some(([127, 0, 0, 1], 8787).into()),
        tool_modes: vec![
            dim_agent_types::ToolMode::Codemode,
            dim_agent_types::ToolMode::Shell,
        ],
        ..Default::default()
    };
    #[cfg(debug_assertions)]
    if let Some(timeout) = std::env::var("DIM_TEST_APP_SERVER_STARTUP_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        config.startup_timeout = std::time::Duration::from_millis(timeout);
    }
    let mut sharing_helper = None;
    let mut no_sharing = false;
    let mut threads = 2usize;
    let mut model_config = None;
    let mut mock_model = false;
    let mut node = None;
    let mut js_runtime = None;
    let mut session_rows = None;
    let mut python = None;
    let mut roots = Vec::new();
    let mut blob_store_kind = env_non_empty("DIM_BLOB_STORE");
    let mut blob_s3_bucket = env_non_empty("DIM_BLOB_S3_BUCKET");
    let mut blob_s3_region = env_non_empty("DIM_BLOB_S3_REGION");
    let mut blob_s3_endpoint = env_non_empty("DIM_BLOB_S3_ENDPOINT");
    let mut blob_s3_prefix = env_non_empty("DIM_BLOB_S3_PREFIX");
    let mut blob_s3_path_style = env_bool("DIM_BLOB_S3_PATH_STYLE")?;
    let mut blob_s3_credentials_file =
        std::env::var_os("DIM_BLOB_S3_CREDENTIALS_FILE").map(PathBuf::from);
    let mut code_mode = dim_codemode::CodeModeConfig::default();
    let mut code_mode_overridden = false;
    let mut args = argv.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--unix" => {
                config.unix_path = Some(PathBuf::from(args.next().ok_or("--unix requires a path")?))
            }
            "--pipe" => config.pipe_name = Some(args.next().ok_or("--pipe requires a name")?),
            "--ws" => {
                config.websocket_address = Some(
                    args.next()
                        .ok_or("--ws requires an address")?
                        .parse::<SocketAddr>()?,
                )
            }
            "--no-ws" => config.websocket_address = None,
            "--offline-migration-from" => {
                let from = args
                    .next()
                    .ok_or("--offline-migration-from needs a value")?;
                config.offline_migration = match from.as_str() {
                    "unconfirmed" => crate::storage::OfflineMigration::RequireConfirmation,
                    _ => crate::storage::OfflineMigration::ConfirmedFrom(from.parse()?),
                };
            }
            "--sharing-helper" => {
                sharing_helper = Some(PathBuf::from(
                    args.next().ok_or("--sharing-helper needs a path")?,
                ))
            }
            "--no-sharing" => no_sharing = true,
            "--database" => {
                config.database_path = Some(PathBuf::from(
                    args.next().ok_or("--database requires a path")?,
                ))
            }
            "--home" => {
                config.target_home =
                    Some(PathBuf::from(args.next().ok_or("--home requires a path")?));
            }
            "--product-home" => {
                config.product_home = Some(PathBuf::from(
                    args.next().ok_or("--product-home requires a path")?,
                ));
            }
            "--platform-home" => {
                let value = args
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or("--platform-home requires a directory")?;
                config.platform_home = Some(PathBuf::from(value));
            }
            "--web-assets" => {
                config.web_assets = Some(PathBuf::from(
                    args.next().ok_or("--web-assets requires a path")?,
                ))
            }
            "--threads" => threads = args.next().ok_or("--threads requires a count")?.parse()?,
            "--model-config" => {
                model_config = Some(PathBuf::from(
                    args.next().ok_or("--model-config requires a path")?,
                ))
            }
            "--mock-model" => mock_model = true,
            "--node" => node = Some(PathBuf::from(args.next().ok_or("--node requires a path")?)),
            "--js-runtime" => {
                js_runtime = Some(PathBuf::from(
                    args.next().ok_or("--js-runtime requires a path")?,
                ))
            }
            "--session-rows" => {
                session_rows = Some(PathBuf::from(
                    args.next().ok_or("--session-rows requires a path")?,
                ))
            }
            "--defaults" => {
                config.plugin_defaults = Some(std::fs::canonicalize(
                    args.next().ok_or("--defaults requires a path")?,
                )?)
            }
            _ if arg.starts_with("--defaults=") => {
                let path = arg
                    .strip_prefix("--defaults=")
                    .filter(|path| !path.is_empty())
                    .ok_or("--defaults requires a path")?;
                config.plugin_defaults = Some(std::fs::canonicalize(path)?);
            }
            "--python" => {
                python = Some(PathBuf::from(
                    args.next().ok_or("--python requires a path")?,
                ))
            }
            "--peer-id" => {
                config.peer_id = Some(args.next().ok_or("--peer-id requires an id")?);
            }
            "--expose-env" => {
                config.expose_env = Some(args.next().ok_or("--expose-env requires a target name")?);
            }
            "--mcp-disable-local-stdio" => {
                config.mcp_disable_local_stdio = true;
            }
            "--mcp-max-inline-text-bytes" => {
                let bytes: usize = parse_flag_value(&mut args, &arg, "a positive byte count")?;
                if bytes == 0 {
                    return Err("--mcp-max-inline-text-bytes must be greater than 0".into());
                }
                config.mcp_max_inline_text_bytes = bytes;
            }
            "--go-plugins" => {
                config.go_plugin_dirs.push(PathBuf::from(
                    args.next().ok_or("--go-plugins requires a directory")?,
                ));
            }
            "--links" => {
                config.links_file =
                    Some(PathBuf::from(args.next().ok_or("--links requires a path")?));
            }
            "--bridge-config" => {
                config.bridge_file = Some(PathBuf::from(
                    args.next().ok_or("--bridge-config requires a path")?,
                ));
            }
            "--secrets-store" => {
                let value = args
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or("--secrets-store requires a file path")?;
                config.secrets_store = Some(PathBuf::from(value));
            }
            "--secrets-key-file" => {
                let value = args
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or("--secrets-key-file requires a file path")?;
                config.secrets_key_file = Some(PathBuf::from(value));
            }
            "--root" => {
                let value = args
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or("--root requires a directory")?;
                roots.push(PathBuf::from(value));
            }
            "--blob-store" => {
                blob_store_kind = Some(args.next().ok_or("--blob-store requires local or s3")?);
            }
            "--blob-s3-bucket" => {
                blob_s3_bucket = Some(
                    args.next()
                        .ok_or("--blob-s3-bucket requires a bucket name")?,
                );
            }
            "--blob-s3-region" => {
                blob_s3_region = Some(args.next().ok_or("--blob-s3-region requires a region")?);
            }
            "--blob-s3-endpoint" => {
                blob_s3_endpoint = Some(args.next().ok_or("--blob-s3-endpoint requires a URL")?);
            }
            "--blob-s3-prefix" => {
                blob_s3_prefix = Some(
                    args.next()
                        .ok_or("--blob-s3-prefix requires a key prefix")?,
                );
            }
            "--blob-s3-path-style" => {
                blob_s3_path_style = true;
            }
            "--blob-s3-credentials-file" => {
                let value = args
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with('-'))
                    .ok_or("--blob-s3-credentials-file requires a file path")?;
                blob_s3_credentials_file = Some(PathBuf::from(value));
            }
            "--help" => {
                println!(
                    "dim-app-server (--product-home PATH | --model-config PATH | --mock-model) [--unix PATH | --pipe NAME] [--ws HOST:PORT | --no-ws] [--no-sharing] [--threads COUNT] [--home PATH | --database PATH] [--platform-home DIR] [--root DIR] [--blob-store local|s3 [--blob-s3-bucket NAME --blob-s3-region REGION [--blob-s3-endpoint URL] [--blob-s3-prefix PREFIX] [--blob-s3-path-style] [--blob-s3-credentials-file FILE]]] [--secrets-store FILE [--secrets-key-file FILE]] [--peer-id ID] [--expose-env NAME] [--mcp-disable-local-stdio] [--mcp-max-inline-text-bytes BYTES] [--codemode-max-programs COUNT] [--codemode-max-programs-per-session COUNT] [--codemode-max-memory-bytes BYTES] [--codemode-max-total-memory-bytes BYTES] [--codemode-max-runtime-ms MS] [--codemode-max-calls COUNT] [--codemode-max-parallel-calls COUNT] [--codemode-max-code-bytes BYTES] [--codemode-max-output-bytes BYTES] [--codemode-max-single-result-bytes BYTES] [--go-plugins DIR] [--links FILE] [--bridge-config FILE] [--defaults FILE|--defaults=FILE] [--session-rows FILE] [--node PATH --js-runtime PATH] [--python PATH] [--web-assets PATH]\n\
                     dim-app-server --import-postgres --database PATH\n\
                     dim-app-server --export-timeline SESSION_ID --database PATH\n\
                     dim-app-server --vacuum --database PATH\n\
                     dim-app-server --migrate --database PATH\n\
                     dim-app-server --migrate-prompt-references --database PATH --session ID --branch NAME\n\
                     dim-app-server endpoint --stdio --name NAME --root DIR [--root DIR ...] [--home DIR]\n\
                     dim-app-server endpoint --links FILE --name NAME --root DIR [--root DIR ...] (--go-plugins DIR [--go-plugins DIR ...] | --home DIR) [--peer-id ID]"
                );
                return Ok(());
            }
            _ if arg == "--migrate-prompt-references" => {
                return Err(
                    format!("Use {MIGRATE_PROMPT_REFERENCES_USAGE} as the first argument").into(),
                );
            }
            _ => {
                if parse_code_mode_flag(&arg, &mut args, &mut code_mode)? {
                    code_mode_overridden = true;
                } else {
                    return Err(format!("Unknown argument: {arg}").into());
                }
            }
        }
    }
    let anchor = session_rows
        .clone()
        .or_else(|| config.plugin_defaults.clone());
    if (node.is_some() || js_runtime.is_some() || python.is_some()) && anchor.is_none() {
        return Err("--node, --js-runtime and --python need --session-rows or --defaults".into());
    }
    if config.product_home.is_some() {
        config.managed_provider = managed_provider;
    }
    if config.web_assets.is_none() {
        config.web_assets = config.product_home.as_ref().map(|home| home.join("web"));
    }
    if node.is_some() != js_runtime.is_some() || (python.is_some() && node.is_none()) {
        return Err("--node and --js-runtime go together, and --python needs them".into());
    }
    if session_rows.is_some() && (node.is_none() || js_runtime.is_none()) {
        return Err("--session-rows requires --node and --js-runtime".into());
    }
    if let (Some(path), Some(node), Some(js_runtime)) = (anchor, node, js_runtime) {
        let unreadable =
            |error: std::io::Error| format!("Cannot read Session rows {}: {error}", path.display());
        let anchor = std::fs::canonicalize(&path).map_err(unreadable)?;
        let bytes = std::fs::read(&anchor).map_err(unreadable)?;
        let rows: Vec<serde_json::Value> = if session_rows.is_some() {
            serde_json::from_slice(&bytes).map_err(|error| {
                format!(
                    "Invalid Session rows {} at line {}, column {}",
                    path.display(),
                    error.line(),
                    error.column()
                )
            })?
        } else {
            vec![]
        };
        let python = python.map(|interpreter| PythonConfig {
            interpreter,
            project: anchor.parent().expect("a file has a directory").to_owned(),
            packages: None,
        });
        config.session_typescript = Some(SessionTypeScriptConfig {
            node,
            js_runtime,
            anchor,
            python,
            acquire: None,
            rows,
        });
    } else if let Some(defaults) = &config.plugin_defaults {
        let home = config
            .product_home
            .as_ref()
            .or(config.target_home.as_ref())
            .ok_or("--defaults needs --product-home or --home")?;
        let home = std::path::absolute(home)?;
        let preset = crate::plugin_manager::Defaults::read(defaults)?.runtimes;
        let runtimes = Arc::new(Runtimes::load(&home, &preset, None)?);
        config.session_typescript =
            Some(SessionTypeScriptConfig::acquired(&home, runtimes, vec![]));
    }
    if threads == 0 {
        return Err("--threads must be positive".into());
    }
    if no_sharing && sharing_helper.is_some() {
        return Err("Cannot combine --no-sharing and --sharing-helper".into());
    }
    if mock_model && model_config.is_some() {
        return Err("Cannot combine --model-config and --mock-model".into());
    }
    if config.product_home.is_some() && (mock_model || model_config.is_some()) {
        return Err("Cannot combine --product-home with a development model profile".into());
    }
    if !mock_model && model_config.is_none() && config.product_home.is_none() {
        return Err("Product home is required; use --product-home PATH, --model-config PATH or --mock-model".into());
    }
    if config.secrets_key_file.is_some() && config.secrets_store.is_none() {
        return Err("--secrets-key-file requires --secrets-store".into());
    }
    if config.secrets_store.is_some() && config.product_home.is_none() {
        return Err("--secrets-store requires --product-home".into());
    }
    config.blob_store = resolve_blob_store_config(BlobStoreCliArgs {
        kind: blob_store_kind,
        bucket: blob_s3_bucket,
        region: blob_s3_region,
        endpoint_url: blob_s3_endpoint,
        key_prefix: blob_s3_prefix,
        force_path_style: blob_s3_path_style,
        credentials_file: blob_s3_credentials_file,
    })?;
    if code_mode_overridden && mock_model {
        return Err("Code Mode flags require --product-home or --model-config".into());
    }
    code_mode.validate()?;
    if config.product_home.is_none() && config.plugin_files.is_none() {
        config.plugin_files = config.target_home.clone();
    }
    if !roots.is_empty() {
        if mock_model {
            return Err("--root requires --product-home or --model-config".into());
        }
        let (canonical_roots, boundary) =
            workspace_boundary_from_roots(&roots, config.platform_home.as_deref())?;
        let default_cwd = boundary
            .workspace
            .to_str()
            .ok_or("--root path must be valid UTF-8")?
            .to_owned();
        config.session_defaults.cwd = default_cwd;
        for root in canonical_roots {
            if !config.file_roots.contains(&root) {
                config.file_roots.push(root);
            }
        }
        config.workspace_boundary = Some(boundary);
    }
    if config.product_home.is_some() || model_config.is_some() {
        product_session_defaults(&mut config.session_defaults);
        config.code_mode = Some(code_mode);
    } else {
        config.session_defaults.permission_policy.allowed_tools =
            vec!["echo".into(), "wait".into()];
    }
    let models = if let Some(path) = model_config.as_deref() {
        let (models, profile) = model_profile(path)?;
        config.daemon_profile = profile;
        Some(models)
    } else {
        config.daemon_profile = if config.product_home.is_some() {
            crate::protocol::DaemonProfile::Product
        } else {
            crate::protocol::DaemonProfile::Mock
        };
        None
    };
    config.user_agent = user_agent_from_environment()?;
    let mut agent_config = AgentConfig::default();
    if let Some(models) = &models {
        config.compaction_settings = models.compaction_settings();
        config.model_catalog = Some(models.clone());
        agent_config.model = models.default_model().clone();
        config.session_defaults.model = dim_agent_types::ModelSelection {
            provider_id: models.default_model().provider_id.clone(),
            model_id: models.default_model().model_id.clone(),
            capability_snapshot: None,
            config: None,
            metadata: None,
        };
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_all()
        .build()?;
    let operation = async move {
        let mut builder = AgentBuilder::new(agent_config);
        if config.product_home.is_some() || models.is_some() {
            let product_home = config
                .product_home
                .as_ref()
                .cloned()
                .unwrap_or_else(|| std::env::temp_dir().join("dimcode"));
            let output_root = std::env::current_dir()?
                .join(
                    config
                        .target_home
                        .clone()
                        .or_else(|| {
                            config
                                .database_path
                                .as_ref()
                                .and_then(|path| path.parent().map(PathBuf::from))
                        })
                        .unwrap_or_else(|| product_home.join("rust")),
                )
                .join(crate::storage::COMMAND_OUTPUT_DIRECTORY);
            config.output_root = Some(output_root.clone());
            defaults::install_local_execution(
                &mut builder,
                ModelProviderPlugin::process,
                WorkspaceToolsConfig {
                    boundary: config.workspace_boundary.clone(),
                    output_root,
                },
                dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
            );
            permission_rules::install(&mut builder);
            hooks_settings::install(&mut builder);
            dim_agent_capabilities::hooks::install(&mut builder);
            crate::permissions::session_grants::install(&mut builder);
            dim_agent_capabilities::permission::file_access::install(&mut builder);
            builder
                .session_value(Arc::new(HistoryRenderer::default()))
                .session_value(Arc::new(PrepareContextHost(Arc::new(
                    crate::provider::CatalogContext::new(config.provider_adoption.clone()),
                ))));
            if let Some(models) = &models {
                defaults::install_compaction(
                    &mut builder,
                    models.clone(),
                    ProductSummaryStrategyConfig::default(),
                );
                dim_agent_aimux::install(&mut builder);
            } else {
                use dim_agent_capabilities::context::compaction_settings::CompactionContextModel;
                defaults::install_compaction(
                    &mut builder,
                    Arc::new(CompactionContextModel::new(
                        Arc::new(crate::provider::RouteContextModel::new(
                            Arc::new(ProductContextModel),
                            config.provider_routes.clone(),
                            config.provider_adoption.clone(),
                        )),
                        config.compaction_settings.clone(),
                    )),
                    ProductSummaryStrategyConfig::default(),
                );
                builder.require_feature(
                    dim_agent_runtime::Feature::new("PrepareModelHost")
                        .session("PrepareModelHost", |names| {
                            Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
                        }),
                );
            }
            dim_agent_capabilities::agent_loop::prompt_suggestion::install(&mut builder);
            collaboration::install(&mut builder);
            dim_agent_questions::install(&mut builder);
            if let Some(root) = config
                .product_home
                .as_ref()
                .or(config.plugin_files.as_ref())
            {
                super::create_private_directory(&root.join("scheduler"))?;
                super::create_private_directory(&root.join("eventhub"))?;
                super::create_private_directory(&root.join("workflow"))?;
            }
            install(&mut builder);
        } else if mock_model {
            defaults::install(&mut builder);
            defaults::mock_model_hosts(&mut builder);
        }
        if mock_model {
            defaults::tool_host(&mut builder, Arc::new(MockTools));
            collaboration::install(&mut builder);
        }
        let sharing_home = config.target_home.clone();
        config.sharing_helper = (!no_sharing).then_some(sharing_helper.clone()).flatten();
        let server = serve(builder, config).await?;
        let endpoint = server
            .unix_path
            .clone()
            .or_else(|| server.pipe_name.as_ref().map(PathBuf::from));
        let shutdown = server.shutdown_signal();
        let sharing_stop = tokio_util::sync::CancellationToken::new();
        let sharing = if no_sharing {
            None
        } else {
            let helper = sharing_helper.or_else(|| {
                std::env::current_exe().ok().map(|exe| {
                    exe.with_file_name(format!("dim-sharing{}", std::env::consts::EXE_SUFFIX))
                })
            });
            helper
                .filter(|path| path.is_file())
                .zip(sharing_home.zip(endpoint))
                .map(|(helper, (home, endpoint))| {
                    tokio::spawn(supervise_sharing(
                        helper,
                        home,
                        endpoint,
                        sharing_stop.clone(),
                    ))
                })
        };
        println!(
            "{}",
            serde_json::json!({"unixPath": server.unix_path, "pipeName": server.pipe_name, "websocketAddress": server.websocket_address.map(|a| a.to_string())})
        );
        let join = server.join();
        tokio::pin!(join);
        let result = tokio::select! {
            result = &mut join => result,
            signal = tokio::signal::ctrl_c() => { signal?; shutdown.cancel(); join.await },
            signal = terminate_signal() => { signal?; shutdown.cancel(); join.await }
        };
        sharing_stop.cancel();
        if let Some(task) = sharing {
            let _ = task.await;
        }
        result
    };
    let reason = runtime.block_on(operation)?;
    if reason == ShutdownReason::Forced {
        std::process::exit(0);
    }
    Ok(())
}

fn workspace_boundary_from_roots(
    roots: &[PathBuf],
    platform_home: Option<&Path>,
) -> Result<
    (
        Vec<PathBuf>,
        dim_agent_capabilities::host_platform::FileToolBoundary,
    ),
    Box<dyn std::error::Error>,
> {
    let mut canonical = Vec::with_capacity(roots.len());
    for root in roots {
        let resolved = std::fs::canonicalize(root)
            .map_err(|error| format!("Cannot resolve --root {}: {error}", root.display()))?;
        if !resolved.is_dir() {
            return Err(format!("--root {} is not a directory", root.display()).into());
        }
        if !canonical.contains(&resolved) {
            canonical.push(resolved);
        }
    }
    let workspace = canonical[0].clone();
    let write_roots = canonical[1..].to_vec();
    let home = platform_home
        .and_then(|home| {
            let absolute = std::path::absolute(home).ok()?;
            std::fs::canonicalize(&absolute)
                .ok()
                .or_else(|| dim_agent_capabilities::host_platform::canonical_prefix(absolute).ok())
        })
        .filter(|home| canonical.iter().any(|root| home.starts_with(root)))
        .unwrap_or_else(|| workspace.clone());
    Ok((
        canonical,
        dim_agent_capabilities::host_platform::FileToolBoundary {
            workspace,
            home,
            write_roots,
            read_only_roots: Vec::new(),
        },
    ))
}

async fn supervise_sharing(
    helper: PathBuf,
    home: PathBuf,
    endpoint: PathBuf,
    stop: tokio_util::sync::CancellationToken,
) {
    use std::{process::Stdio, time::Duration};
    let mut command = tokio::process::Command::new(helper);
    command
        .arg("--home")
        .arg(home)
        .arg("serve")
        .arg(endpoint)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    let mut delay = Duration::from_secs(1);
    while !stop.is_cancelled() {
        match command.spawn() {
            Ok(mut child) => {
                let lifetime = child.stdin.take();
                tokio::select! {
                    status = child.wait() => eprintln!("Remote sharing stopped: {status:?}"),
                    () = stop.cancelled() => {
                        drop(lifetime);
                        if tokio::time::timeout(Duration::from_secs(15), child.wait())
                            .await
                            .is_err()
                        {
                            let _ = child.kill().await;
                        }
                        return;
                    }
                }
            }
            Err(error) => eprintln!("Remote sharing could not start: {error}"),
        }
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

async fn terminate_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
            .recv()
            .await;
        Ok(())
    }
    #[cfg(windows)]
    {
        tokio::signal::windows::ctrl_break()?.recv().await;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    std::future::pending().await
}

fn parse_flag_value<T>(
    args: &mut impl Iterator<Item = String>,
    flag: &str,
    expected: &str,
) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let raw = args
        .next()
        .filter(|value| !value.is_empty() && !value.starts_with("--"))
        .ok_or_else(|| format!("{flag} requires {expected}"))?;
    raw.parse::<T>()
        .map_err(|error| format!("Invalid {flag} value {raw:?}: {error}"))
}

fn parse_code_mode_flag(
    arg: &str,
    args: &mut impl Iterator<Item = String>,
    config: &mut dim_codemode::CodeModeConfig,
) -> Result<bool, String> {
    match arg {
        "--codemode-max-programs" => {
            config.max_programs = parse_flag_value(args, arg, "a count")?;
        }
        "--codemode-max-programs-per-session" => {
            config.max_programs_per_session = parse_flag_value(args, arg, "a count")?;
        }
        "--codemode-max-memory-bytes" => {
            config.max_memory_bytes = parse_flag_value(args, arg, "a byte count")?;
        }
        "--codemode-max-total-memory-bytes" => {
            config.max_total_memory_bytes = parse_flag_value(args, arg, "a byte count")?;
        }
        "--codemode-max-runtime-ms" => {
            config.max_runtime_ms = parse_flag_value(args, arg, "a duration in milliseconds")?;
        }
        "--codemode-max-calls" => {
            config.max_calls = parse_flag_value(args, arg, "a count")?;
        }
        "--codemode-max-parallel-calls" => {
            config.max_parallel_calls = parse_flag_value(args, arg, "a count")?;
        }
        "--codemode-max-code-bytes" => {
            config.max_code_bytes = parse_flag_value(args, arg, "a byte count")?;
        }
        "--codemode-max-output-bytes" => {
            config.max_output_bytes = parse_flag_value(args, arg, "a byte count")?;
        }
        "--codemode-max-single-result-bytes" => {
            config.max_single_result_bytes = parse_flag_value(args, arg, "a byte count")?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

struct BlobStoreCliArgs {
    kind: Option<String>,
    bucket: Option<String>,
    region: Option<String>,
    endpoint_url: Option<String>,
    key_prefix: Option<String>,
    force_path_style: bool,
    credentials_file: Option<PathBuf>,
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn env_bool(name: &str) -> Result<bool, String> {
    let Some(raw) = env_non_empty(name) else {
        return Ok(false);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" => Ok(false),
        _ => Err(format!(
            "{name} must be a boolean (true/false/1/0), got {raw:?}"
        )),
    }
}

fn resolve_blob_store_config(
    args: BlobStoreCliArgs,
) -> Result<crate::storage::BlobStoreConfig, String> {
    let has_s3_option = args.bucket.is_some()
        || args.region.is_some()
        || args.endpoint_url.is_some()
        || args.key_prefix.is_some()
        || args.force_path_style
        || args.credentials_file.is_some();
    let effective_kind = match args.kind.as_deref().map(str::trim) {
        Some("local") => {
            if has_s3_option {
                return Err("Cannot combine --blob-store local with --blob-s3-* options".to_owned());
            }
            "local"
        }
        Some("s3") => "s3",
        Some(other) => {
            return Err(format!(
                "Unknown --blob-store value {other:?}; expected \"local\" or \"s3\""
            ));
        }
        None if has_s3_option => "s3",
        None => "local",
    };
    if effective_kind == "local" {
        return Ok(crate::storage::BlobStoreConfig::LocalFs);
    }
    let bucket = args.bucket.ok_or_else(|| {
        "S3 blob storage requires --blob-s3-bucket or DIM_BLOB_S3_BUCKET".to_owned()
    })?;
    let region = args
        .region
        .or_else(|| env_non_empty("AWS_REGION"))
        .or_else(|| env_non_empty("AWS_DEFAULT_REGION"))
        .ok_or_else(|| {
            "S3 blob storage requires --blob-s3-region, DIM_BLOB_S3_REGION, AWS_REGION, or AWS_DEFAULT_REGION"
                .to_owned()
        })?;
    let credentials = match args.credentials_file {
        Some(path) => crate::storage::S3CredentialsSource::File(path),
        None => crate::storage::S3CredentialsSource::Environment,
    };
    Ok(crate::storage::BlobStoreConfig::S3(
        crate::storage::S3BlobStoreConfig {
            bucket,
            region,
            endpoint_url: args.endpoint_url,
            key_prefix: args.key_prefix,
            force_path_style: args.force_path_style,
            credentials,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_store_cli_resolution_defaults_to_local_and_validates_s3_options() {
        let default = resolve_blob_store_config(BlobStoreCliArgs {
            kind: None,
            bucket: None,
            region: None,
            endpoint_url: None,
            key_prefix: None,
            force_path_style: false,
            credentials_file: None,
        })
        .unwrap();
        assert_eq!(default, crate::storage::BlobStoreConfig::LocalFs);

        assert!(
            resolve_blob_store_config(BlobStoreCliArgs {
                kind: Some("local".into()),
                bucket: Some("b".into()),
                region: None,
                endpoint_url: None,
                key_prefix: None,
                force_path_style: false,
                credentials_file: None,
            })
            .is_err()
        );

        assert!(
            resolve_blob_store_config(BlobStoreCliArgs {
                kind: Some("gcs".into()),
                bucket: None,
                region: None,
                endpoint_url: None,
                key_prefix: None,
                force_path_style: false,
                credentials_file: None,
            })
            .is_err()
        );

        let s3 = resolve_blob_store_config(BlobStoreCliArgs {
            kind: None,
            bucket: Some("dim-blobs".into()),
            region: Some("us-east-1".into()),
            endpoint_url: Some("http://127.0.0.1:9000".into()),
            key_prefix: Some("prod".into()),
            force_path_style: true,
            credentials_file: Some(PathBuf::from("/etc/dim/s3.json")),
        })
        .unwrap();
        assert_eq!(
            s3,
            crate::storage::BlobStoreConfig::S3(crate::storage::S3BlobStoreConfig {
                bucket: "dim-blobs".into(),
                region: "us-east-1".into(),
                endpoint_url: Some("http://127.0.0.1:9000".into()),
                key_prefix: Some("prod".into()),
                force_path_style: true,
                credentials: crate::storage::S3CredentialsSource::File(PathBuf::from(
                    "/etc/dim/s3.json"
                )),
            })
        );
    }
}
