use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState};
use rutis::internal::CtxInternal;
use rutis_bridge::channel::PeerId;
use rutis_bridge::pipe::Processes;
use rutis_bridge::runtime::{
    GREETING, Launcher, RuntimeHandle, RuntimeState, RuntimeStates, Stdio, UndeclaredPolicy,
    ended_status,
};
use rutis_bridge::{Session, session_key};
use rutis_loader::runtime::binary::{Binaries, BinaryResolver, Spawn, Spawned};
use rutis_loader::runtime::go::Go;
use rutis_loader::{Layer, Patch, ServiceCatalog};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const LINKS_LAYER: &str = "links";
pub const RUTIS_SESSIONS_SERVICE: &str = "rutis/sessions";
pub const LINK_ROW_ID_PREFIX: &str = "link-";
const MAX_LINK_ID_LEN: usize = 64;
static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_config_object() -> Value {
    Value::Object(Default::default())
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkRow {
    pub id: String,
    pub name: String,
    #[serde(default = "default_config_object")]
    pub config: Value,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl LinkRow {
    pub fn validate(&self) -> Result<(), String> {
        validate_link_id(&self.id)?;
        let name = self.name.trim();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err(format!("invalid link plugin name {:?}", self.name));
        }
        if !self.config.is_object() {
            return Err(format!(
                "link row {:?} config must be a JSON object",
                self.id
            ));
        }
        Ok(())
    }

    pub fn loader_row_id(&self) -> String {
        loader_row_id(&self.id)
    }

    pub fn to_loader_row(&self) -> Value {
        json!({
            "id": self.loader_row_id(),
            "name": self.name,
            "config": self.config,
        })
    }
}

pub fn loader_row_id(id: &str) -> String {
    format!("{LINK_ROW_ID_PREFIX}{id}")
}

pub fn validate_link_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_LINK_ID_LEN {
        return Err(format!(
            "link id must be between 1 and {MAX_LINK_ID_LEN} characters"
        ));
    }
    if id.starts_with('.') || id.contains("..") {
        return Err(format!("invalid link id {id:?}"));
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid link id {id:?}"));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinksFile {
    #[serde(default)]
    pub rows: Vec<LinkRow>,
}

pub fn validate_link_rows(rows: &[LinkRow]) -> Result<(), String> {
    let mut seen = HashSet::with_capacity(rows.len());
    for row in rows {
        row.validate()?;
        if !seen.insert(row.id.as_str()) {
            return Err(format!("duplicate link row id {:?}", row.id));
        }
    }
    Ok(())
}

pub fn read_links_file(path: &Path) -> Result<Vec<LinkRow>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    let parsed: LinksFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid links config {}: {error}", path.display()))?;
    validate_link_rows(&parsed.rows)?;
    Ok(parsed.rows)
}

pub fn write_links_file(path: &Path, rows: &[LinkRow]) -> Result<(), String> {
    validate_link_rows(rows)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing to write symlink {}", path.display()));
    }
    let payload = serde_json::to_vec_pretty(&LinksFile {
        rows: rows.to_vec(),
    })
    .map_err(|error| error.to_string())?;
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("links.json");
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = options.open(&temp)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("failed to write {}: {error}", path.display()));
    }
    Ok(())
}

pub fn links_layer(rows: &[LinkRow]) -> Layer {
    let entries: Vec<Value> = rows
        .iter()
        .filter(|row| row.enabled)
        .map(LinkRow::to_loader_row)
        .collect();
    if entries.is_empty() {
        return Layer::new(LINKS_LAYER, Vec::new());
    }
    Layer::new(
        LINKS_LAYER,
        vec![Patch {
            insert: Some(entries),
            ..Default::default()
        }],
    )
}

pub fn go_resolver(dirs: &[PathBuf], catalog: &ServiceCatalog) -> Arc<BinaryResolver<Go>> {
    let mut binaries = Binaries::new();
    for dir in dirs {
        binaries = binaries.dir(dir);
    }
    Arc::new(
        BinaryResolver::<Go>::new(binaries)
            .with_catalog(catalog)
            .reserve(["node", "py"]),
    )
}

pub fn go_spawner() -> Spawn {
    Arc::new(|name: &str, launcher: Launcher, anchor: &Path| {
        let runtime = GoBinaryRuntime::new(name, launcher, anchor);
        Spawned {
            handle: runtime.handle(),
            processes: runtime.processes(),
            plugin: Box::new(runtime),
        }
    })
}

fn log_stderr(name: String) -> Stdio {
    Stdio::Pipe(Arc::new(move || {
        let (reader, writer) = std::io::pipe()?;
        let label = name.clone();
        std::thread::Builder::new()
            .name(format!("{label} stderr"))
            .spawn(move || {
                let mut reader = std::io::BufReader::new(reader);
                let mut line = Vec::new();
                while matches!(reader.read_until(b'\n', &mut line), Ok(read) if read > 0) {
                    let text = String::from_utf8_lossy(&line);
                    tracing::info!(runtime = %label, "{}", text.trim_end());
                    line.clear();
                }
            })?;
        Ok(writer.into())
    }))
}

struct GoBinaryRuntime {
    row: String,
    launcher: Launcher,
    anchor: PathBuf,
    states: RuntimeStates,
    processes: Processes,
}

impl GoBinaryRuntime {
    fn new(name: &str, launcher: Launcher, anchor: &Path) -> Self {
        let processes = Processes::default();
        let states = RuntimeStates::new(name, anchor).processes(processes.clone());
        let launcher = launcher
            .stdin(Stdio::Null)
            .stdout(Stdio::Null)
            .stderr(log_stderr(name.to_owned()));
        Self {
            row: name.to_owned(),
            launcher,
            anchor: anchor.to_path_buf(),
            states,
            processes,
        }
    }

    fn handle(&self) -> RuntimeHandle {
        self.states.handle()
    }

    fn processes(&self) -> Processes {
        self.processes.clone()
    }
}

impl DynPlugin for GoBinaryRuntime {
    fn platform(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        &self.row
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let failed = |why: String| {
                self.states.failed(why.clone());
                rutis::Error::from(ErrorKind::PluginFailed(why.into()))
            };
            ctx.mark_row(&self.row)?;
            self.states.announce(ctx);
            self.states.starting();
            let peer = PeerId::new(&self.row).map_err(|error| failed(error.to_string()))?;
            let channel = tokio::select! {
                started = async {
                    let channel = self
                        .launcher
                        .start(&peer, &self.anchor, &self.processes)
                        .await
                        .map_err(|error| error.to_string())?;
                    rutis_bridge::pipe::greeted(channel, GREETING).await
                } => started.map_err(failed)?,
                () = ctx.cancelled() => {
                    self.processes.kill();
                    self.processes.ended().await;
                    self.states.stopped();
                    return Ok(Effect::Done);
                }
            };
            let session = ctx.plugin(Session::new(channel).undeclared(UndeclaredPolicy::default()));
            let mut watch = session.watch();
            loop {
                let snapshot = watch.borrow_and_update().clone();
                match snapshot.state {
                    FiberState::Active => break,
                    FiberState::Failed | FiberState::Disposed => {
                        return Err(failed(
                            snapshot
                                .error
                                .map(|error| error.to_string())
                                .unwrap_or_else(|| "the Go runtime ended as it started".into()),
                        ));
                    }
                    _ => {}
                }
                tokio::select! {
                    changed = watch.changed() => {
                        if changed.is_err() {
                            return Err(failed("the Go runtime ended as it started".into()));
                        }
                    }
                    () = ctx.cancelled() => {
                        self.processes.kill();
                        self.processes.ended().await;
                        self.states.stopped();
                        return Ok(Effect::Done);
                    }
                }
            }
            let process = ctx
                .get_at(&session_key(&self.row))
                .and_then(|handle| handle.process())
                .ok_or_else(|| failed(format!("{} runs no plugins", self.row)))?;
            self.states.ready(process.clone());
            let (states, owner, processes) =
                (self.states.clone(), ctx.clone(), self.processes.clone());
            let watcher = tokio::spawn(async move {
                let mut watch = session.watch();
                let _ = watch
                    .wait_for(|snapshot| {
                        matches!(snapshot.state, FiberState::Failed | FiberState::Disposed)
                    })
                    .await;
                if !owner.cancellation_token().is_cancelled() {
                    processes.ended().await;
                    states.failed(ended_status(&process));
                }
            });
            let states = self.states.clone();
            ctx.effect(move || async move {
                watcher.abort();
                if !matches!(states.handle().state(), RuntimeState::Down(_)) {
                    states.stopped();
                }
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}
