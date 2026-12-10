use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::session::Area;

const DIRECTORY: &str = "edit";

static NEXT: AtomicU64 = AtomicU64::new(0);

pub struct Draft {
    path: PathBuf,
}

impl Draft {
    pub fn open(home: &Path, area: Area, text: &str) -> Result<Self, String> {
        Self::open_text(home, area.name(), "json", text)
    }

    pub fn open_text(home: &Path, name: &str, extension: &str, text: &str) -> Result<Self, String> {
        let directory = home.join(DIRECTORY);
        create_private(&directory)?;
        let path = create_private_file(&directory, name, extension, text)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn text(&self) -> Result<String, String> {
        std::fs::read_to_string(&self.path)
            .map_err(|error| format!("{}: {error}", self.path.display()))
    }

    pub fn remove(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn command(path: &Path) -> Command {
    let name = ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .next()
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "notepad".into()
            } else {
                "vi".into()
            }
        });
    if cfg!(windows) {
        let mut parts = name.split_whitespace();
        let mut command = Command::new(parts.next().unwrap_or("vi"));
        command.args(parts);
        command.arg(path);
        return command;
    }
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(format!("{name} \"$@\""))
        .arg(&name)
        .arg(path);
    command
}

pub fn exited(status: std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("The editor exited with status {code}."),
        None => format!("The editor stopped without a status code ({status})."),
    }
}

fn create_private_file(
    directory: &Path,
    area: &str,
    extension: &str,
    text: &str,
) -> Result<PathBuf, String> {
    for _ in 0..32 {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = directory.join(format!(
            "{area}-{}-{nanos}-{unique}.{extension}",
            std::process::id()
        ));
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        match file.open(&path) {
            Ok(mut file) => {
                file.write_all(text.as_bytes())
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    Err(format!("{}: no free draft name", directory.display()))
}

fn create_private(directory: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(directory)
        .map_err(|error| format!("{}: {error}", directory.display()))
}
