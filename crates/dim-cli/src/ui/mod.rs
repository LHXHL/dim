use std::path::PathBuf;

#[derive(Clone)]
pub struct Initial {
    pub text: String,
    pub images: Vec<crate::images::Attached>,
}

#[derive(Clone)]
pub struct Env {
    pub home: PathBuf,
    pub workspace: String,
    pub fullscreen: bool,
    pub resume: Option<String>,
    pub program: String,
    pub invocation: String,
    pub initial: Option<Initial>,
    pub draft: Option<update_drafts::UpdateDrafts>,
}

pub(crate) fn tilde(path: &str) -> String {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    if let Some(home) = home.as_deref().filter(|home| !home.is_empty())
        && let Some(rest) = path.strip_prefix(home.to_string_lossy().as_ref())
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\'))
    {
        return format!("~{rest}");
    }
    if cfg!(windows)
        && let Some(tail) = path.strip_prefix(r"\\?\")
    {
        if let Some(unc) = tail.strip_prefix(r"UNC\") {
            return format!(r"\\{unc}");
        }
        if matches!(
            tail.as_bytes(),
            [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
        ) {
            return tail.to_owned();
        }
    }
    path.to_owned()
}

pub mod approvals_panel;
pub mod auto_review_panel;
pub mod commands;
pub mod composer;
pub mod config;
mod device_panel;
pub mod env_panel;
pub mod i18n;
pub mod isolation_panel;
pub mod keys;
pub mod language_panel;
pub mod line_input;
pub mod lines_panel;
pub mod list_panel;
pub mod management_panel;
pub mod models_panel;
pub mod notify;
pub mod oauth_view;
pub mod plugins_panel;
pub mod progress;
pub mod prompts;
pub mod providers_panel;
pub mod queue_panel;
mod remote_access;
pub mod render;
mod report_panel;
pub mod rows;
pub mod runtime_panel;
pub mod sessions_panel;
pub mod settings_panel;
pub mod shell;
pub mod status;
pub mod tasks_panel;
pub mod terminal;
pub mod text;
pub mod theme;
pub mod theme_panel;
pub mod timeline_panel;
pub mod title;
pub mod transcript;
pub mod tui;
pub mod update_drafts;
pub mod upgrade_dialog;
