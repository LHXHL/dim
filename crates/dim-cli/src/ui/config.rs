use std::path::Path;

pub(crate) use crate::client::configure::config::{read, remove, write};

const TERMINAL_MODE_KEY: &str = "tuiMode";

pub fn saved_fullscreen(home: &Path) -> bool {
    read(home, TERMINAL_MODE_KEY).is_some_and(|mode| mode == "fullscreen")
}

pub fn save_fullscreen(home: &Path, fullscreen: bool) -> Option<String> {
    let mode = if fullscreen {
        "fullscreen"
    } else {
        "scrollback"
    };
    write(home, TERMINAL_MODE_KEY, mode.into())
}

const SHOW_ACP_KEY: &str = "showAcpSessions";

pub fn saved_show_acp(home: &Path) -> bool {
    read(home, SHOW_ACP_KEY).is_some_and(|value| value == true)
}

pub fn save_show_acp(home: &Path, show: bool) -> Option<String> {
    write(home, SHOW_ACP_KEY, show.into())
}

const PERMISSION_KEY: &str = "permission";

pub fn saved_permission(home: &Path) -> Option<String> {
    read(home, PERMISSION_KEY)
        .or_else(|| read(home, "permissionPreset"))
        .and_then(|value| value.as_str().map(str::to_owned))
}
