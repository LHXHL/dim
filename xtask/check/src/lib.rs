pub mod access;
pub mod boundaries;
mod events_types;
pub mod i18n;
pub mod literal_main;
pub mod modules;
pub mod npm;
pub mod plugin_skills;
mod retired;
pub mod root_ctx;
pub mod types;

use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

pub fn check_all(root: &Path) -> Result<()> {
    boundaries::check(root)?;
    types::check(root)?;
    access::check(root)?;
    npm::check(root)?;
    plugin_skills::check(root)?;
    i18n::check(root)?;
    literal_main::check(root)?;
    root_ctx::check(root)?;
    retired::check(root)?;
    Ok(())
}
