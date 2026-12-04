//! The terminal UI's settings in `<home>/config.json`.

use std::path::Path;

pub(crate) use crate::config::{read, remove, write};

/// `config.json` key of the default terminal UI mode.
const TERMINAL_MODE_KEY: &str = "tuiMode";

/// True when the saved default terminal UI mode is fullscreen; scrollback
/// is the default when nothing was saved.
pub fn saved_fullscreen(home: &Path) -> bool {
    read(home, TERMINAL_MODE_KEY).is_some_and(|mode| mode == "fullscreen")
}

/// Saves the default terminal UI mode; the error text on failure.
pub fn save_fullscreen(home: &Path, fullscreen: bool) -> Option<String> {
    let mode = if fullscreen {
        "fullscreen"
    } else {
        "scrollback"
    };
    write(home, TERMINAL_MODE_KEY, mode.into())
}

/// `config.json` key of the `/resume` "Show ACP sessions" preference (#557).
const SHOW_ACP_KEY: &str = "showAcpSessions";

/// Whether `/resume` lists ACP-created Sessions; off when nothing was saved.
pub fn saved_show_acp(home: &Path) -> bool {
    read(home, SHOW_ACP_KEY).is_some_and(|value| value == true)
}

/// Saves the "Show ACP sessions" preference; the error text on failure.
pub fn save_show_acp(home: &Path, show: bool) -> Option<String> {
    write(home, SHOW_ACP_KEY, show.into())
}

const PERMISSION_KEY: &str = "permission";

/// The saved default for sessions the terminal UI creates or resumes.
pub fn saved_permission(home: &Path) -> Option<String> {
    read(home, PERMISSION_KEY)
        .or_else(|| read(home, "permissionPreset"))
        .and_then(|value| value.as_str().map(str::to_owned))
}
