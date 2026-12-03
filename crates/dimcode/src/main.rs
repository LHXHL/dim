//! One executable for the product: the terminal client, which starts this
//! same file as its App Server daemon with the hidden `app-server`
//! subcommand, and as the OCR helper with the hidden `ocr-helper`
//! subcommand.

#![allow(
    linker_messages,
    reason = "Apple's ld prints the compact-unwind message only when the debug binary links, which a check build never does; an expectation would be unfulfilled there"
)]

/// The Dim account's OAuth client IDs, injected at build time so that they
/// never enter the repository. With both set the executable is the account
/// build; with neither it is the API-key build.
const CLIENT_IDS: Option<(&str, &str)> = match (
    present(option_env!("DIM_OAUTH_CLIENT_ID_CN")),
    present(option_env!("DIM_OAUTH_CLIENT_ID_GLOBAL")),
) {
    (Some(cn), Some(global)) => Some((cn, global)),
    (None, None) => None,
    _ => panic!("set DIM_OAUTH_CLIENT_ID_CN and DIM_OAUTH_CLIENT_ID_GLOBAL together"),
};

/// CI exports an unset secret as an empty variable.
const fn present(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

static WORKFLOW_OWNER: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The startup inputs that decide whether a package row loads: the plugin
/// home PluginManager reads and its optional defaults file.
#[derive(Default)]
struct WorkflowSelection {
    home: Option<std::path::PathBuf>,
    defaults: Option<std::path::PathBuf>,
}

impl WorkflowSelection {
    fn from_args(args: impl IntoIterator<Item = String>) -> Self {
        let mut selection = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--defaults" {
                selection.defaults = args.next().map(Into::into);
            } else if let Some(path) = arg.strip_prefix("--defaults=") {
                selection.defaults = Some(path.into());
            } else if arg == "--product-home" {
                selection.home = args.next().map(Into::into);
            } else if arg == "--home" {
                selection
                    .home
                    .get_or_insert_with(|| args.next().unwrap_or_default().into());
            }
        }
        selection
    }
}

/// Chooses one Workflow owner before assembly: an explicit environment
/// override, otherwise a `workflow` package row that PluginManager would
/// load, otherwise native.
fn select_workflow_owner() -> Result<(), String> {
    let override_ = match std::env::var("DIM_WORKFLOW_OWNER") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("DIM_WORKFLOW_OWNER must be valid UTF-8".into());
        }
    };
    let selection = WorkflowSelection::from_args(std::env::args().skip(1));
    let owner = workflow_owner(override_.as_deref(), &selection)?;
    let _ = WORKFLOW_OWNER.set(owner);
    Ok(())
}

fn workflow_owner(
    override_: Option<&str>,
    selection: &WorkflowSelection,
) -> Result<&'static str, String> {
    match override_ {
        Some("package") => Ok("package"),
        Some("native") => Ok("native"),
        Some(other) => Err(format!(
            "DIM_WORKFLOW_OWNER must be \"package\" or \"native\", got {other:?}"
        )),
        None => {
            let Some(home) = &selection.home else {
                return Ok("native");
            };
            let package = dim_app_server::plugin_manager::package_row_loads(
                home,
                selection.defaults.as_deref(),
                "workflow",
            )?;
            Ok(if package { "package" } else { "native" })
        }
    }
}

/// The product's native plugins, added to the App Server before assembly.
fn install(builder: &mut dim_agent_runtime::AgentBuilder) {
    dim_session_title::install(builder);
    dim_agent_scheduler::install(builder);
    match WORKFLOW_OWNER.get().copied().unwrap_or("native") {
        "package" => eprintln!("workflow owner: package"),
        _ => {
            eprintln!("workflow owner: native");
            dim_workflow::install(builder);
        }
    }
    dim_event_hub::install(builder);
    dim_goal::install(builder);
    dim_report::install(builder);
    dim_modality_aimux::install(builder);
    // Host tasks run this executable with the hidden `ocr-helper`
    // subcommand.
    dim_modality::install_with(
        builder,
        dim_modality::InstallOptions {
            ocr_helper: std::env::current_exe().ok(),
            ..dim_modality::InstallOptions::default()
        },
    );
    dim_image_understanding::install(builder);
}

/// The commit this source build was made from, which `build.rs` reads at build
/// time. A release build gets nothing here, so its output cannot change.
const GIT_COMMIT: Option<&str> = match option_env!("DIM_GIT_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};

/// The stamp of the artifact this build produced, which `build.rs` reads from a
/// packaging caller. Two builds of one version carry different stamps; a source
/// build nobody stamped carries none.
const BUILD_ID: Option<&str> = match option_env!("DIM_BUILD_ID") {
    Some(build_id) if !build_id.is_empty() => Some(build_id),
    _ => None,
};

/// Whether the release flow produced this build, which `build.rs` forwards from
/// `DIM_RELEASE_BUILD`. Keeping it in the final binary crate means toggling
/// `DIM_RELEASE_BUILD` never recompiles upstream crates.
const RELEASE: bool = present(option_env!("DIM_RELEASE_BUILD")).is_some();

fn main() {
    #[cfg(target_os = "macos")]
    dim_agent_capabilities::workspace_tools::files::install_process_umask();
    // Both roles this executable serves read one installed identity: the CLI's
    // `--version`, the daemon's report `Dim` line and its MCP client
    // declaration, so a log, a report and a screenshot name one commit. The
    // client and the daemon also compare their stamps, so a client that meets a
    // daemon of another build of the same version can say so.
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
    // The offline store commands run without the `app-server` prefix: they
    // touch a database no daemon serves and exit, so a bare `dimcode
    // --migrate-prompt-references ...` is the whole invocation the guard's
    // error asks for. It goes through the App Server's list, which keeps one
    // implementation and one usage text for both entry points.
    if std::env::args().nth(1).as_deref() == Some("--migrate-prompt-references") {
        if let Err(error) = dim_app_server::cli::run(std::env::args().skip(1)) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("app-server") {
        if let Err(error) = select_workflow_owner() {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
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

#[cfg(test)]
mod tests {
    use super::{WorkflowSelection, workflow_owner};
    use std::path::{Path, PathBuf};

    fn package(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("index.mjs"), "export {};").unwrap();
        std::fs::write(
            dir.join("dim-plugin.json"),
            r#"{"name":"@dimcode/workflow","version":"1.0.0","code":{"entry":"index.mjs"}}"#,
        )
        .unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn workflow_owner_follows_resolved_plugin_rows() {
        let home = tempfile::tempdir().unwrap();
        let package = package(&home.path().join("package"));
        let defaults = home.path().join("defaults.json");
        let selection = WorkflowSelection {
            home: Some(home.path().to_owned()),
            defaults: Some(defaults.clone()),
        };
        std::fs::write(
            &defaults,
            serde_json::json!({"plugins": {"workflow": package}}).to_string(),
        )
        .unwrap();
        assert_eq!(workflow_owner(None, &selection).unwrap(), "package");

        std::fs::write(
            &defaults,
            serde_json::json!({"optional": {"workflow": package}}).to_string(),
        )
        .unwrap();
        assert_eq!(workflow_owner(None, &selection).unwrap(), "native");

        std::fs::write(
            home.path().join("plugins.json"),
            serde_json::json!({
                "version": 3,
                "installed": [{
                    "id": "workflow-1",
                    "name": "workflow",
                    "source": {"optional": "workflow"},
                    "dir": package,
                    "kinds": ["code"],
                    "version": "1.0.0"
                }],
                "names": {"workflow": {"use": "workflow-1"}}
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(workflow_owner(None, &selection).unwrap(), "package");

        std::fs::write(
            home.path().join("plugins.json"),
            serde_json::json!({
                "version": 2,
                "installed": [{
                    "id": "workflow-1",
                    "name": "workflow",
                    "source": {"path": package},
                    "dir": package,
                    "kinds": ["code"]
                }],
                "names": {"workflow": {"use": "workflow-1"}}
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(workflow_owner(None, &selection).unwrap(), "package");
        let installed = WorkflowSelection {
            home: Some(home.path().to_owned()),
            defaults: None,
        };
        assert_eq!(workflow_owner(None, &installed).unwrap(), "package");

        std::fs::write(
            home.path().join("plugins.json"),
            serde_json::json!({
                "version": 2,
                "installed": [{
                    "id": "workflow-1",
                    "name": "workflow",
                    "source": {"path": package},
                    "dir": package,
                    "kinds": ["code"]
                }],
                "names": {"workflow": {"use": "workflow-1", "off": true}}
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(workflow_owner(None, &selection).unwrap(), "native");

        assert_eq!(
            workflow_owner(Some("package"), &selection).unwrap(),
            "package"
        );
        assert_eq!(
            workflow_owner(Some("native"), &selection).unwrap(),
            "native"
        );
        assert!(workflow_owner(Some("typo"), &selection).is_err());
        assert_eq!(
            workflow_owner(None, &WorkflowSelection::default()).unwrap(),
            "native"
        );
    }
}
