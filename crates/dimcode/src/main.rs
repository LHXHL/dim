#![allow(
    linker_messages,
    reason = "Apple's ld prints the compact-unwind message only when the debug binary links, which a check build never does; an expectation would be unfulfilled there"
)]

const CLIENT_IDS: Option<(&str, &str)> = match (
    present(option_env!("DIM_OAUTH_CLIENT_ID_CN")),
    present(option_env!("DIM_OAUTH_CLIENT_ID_GLOBAL")),
) {
    (Some(cn), Some(global)) => Some((cn, global)),
    (None, None) => None,
    _ => panic!("set DIM_OAUTH_CLIENT_ID_CN and DIM_OAUTH_CLIENT_ID_GLOBAL together"),
};

const fn present(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

fn product_home(args: impl IntoIterator<Item = String>) -> Option<std::path::PathBuf> {
    let mut home = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--defaults" {
            args.next();
        } else if arg == "--product-home" {
            home = args.next().map(Into::into);
        } else if arg == "--home" {
            home.get_or_insert_with(|| args.next().unwrap_or_default().into());
        }
    }
    home
}

fn install(builder: &mut dim_agent_runtime::AgentBuilder) {
    dim_session_title::install(builder);
    dim_agent_scheduler::install(builder);
    dim_workflow::install(builder, product_home(std::env::args().skip(1)));
    dim_event_hub::install(builder);
    dim_goal::install(builder);
    dim_report::install(builder);
    dim_modality_aimux::install(builder);
    dim_modality::install_with(
        builder,
        dim_modality::InstallOptions {
            ocr_helper: std::env::current_exe().ok(),
            ..dim_modality::InstallOptions::default()
        },
    );
    dim_image_understanding::install(builder);
}

const GIT_COMMIT: Option<&str> = match option_env!("DIM_GIT_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};

const BUILD_ID: Option<&str> = match option_env!("DIM_BUILD_ID") {
    Some(build_id) if !build_id.is_empty() => Some(build_id),
    _ => None,
};

const RELEASE: bool = present(option_env!("DIM_RELEASE_BUILD")).is_some();

fn main() {
    #[cfg(windows)]
    dim_agent_capabilities::host_platform::maybe_run_windows_sandbox_helper();
    #[cfg(target_os = "macos")]
    dim_agent_capabilities::workspace_tools::files::install_process_umask();
    dim_agent_capabilities::build::install(GIT_COMMIT, BUILD_ID, RELEASE);
    #[cfg(target_os = "linux")]
    unsafe {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        mallopt(-3, 64 * 1024);
        mallopt(-8, 1);
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("sharing-account-owner"))
    {
        if let Err(error) = dim_oauth::remote_host::run(
            std::env::args_os().nth(2),
            CLIENT_IDS.is_some(),
            option_env!("DIM_REMOTE_ACCESS_PROFILES"),
        ) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("evidence-redact")) {
        if dim_report::redaction::serve(std::io::stdin().lock(), std::io::stdout().lock()).is_err()
        {
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("ocr-helper") {
        let mut stdout = std::io::stdout();
        let mut stderr = std::io::stderr();
        std::process::exit(dim_ocr::helper_main(
            std::env::args_os().skip(2),
            &mut stdout,
            &mut stderr,
        ));
    }
    if std::env::args().nth(1).as_deref() == Some("--migrate-prompt-references") {
        if let Err(error) = dim_app_server::cli::run(std::env::args().skip(1)) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("endpoint") {
        if let Err(error) = dim_app_server::endpoint::run_cli(std::env::args().skip(2)) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("app-server") {
        let provider = CLIENT_IDS.map(|(cn, global)| {
            dim_oauth::row(dim_oauth::ClientIds {
                cn: cn.into(),
                global: global.into(),
            })
        });
        if let Err(error) = dim_app_server::cli::process_entry(
            std::env::args().skip(2),
            provider,
            install,
            dim_cli::hold_installation,
        ) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    std::process::exit(dim_cli::run_cli());
}
