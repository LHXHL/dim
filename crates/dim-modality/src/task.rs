//! Task records and files in `pluginFiles` (Modality §2, A.4, format version
//! 1).
//!
//! Everything lives under the Modality root: `modality/tasks/<task_id>/task.json`
//! is the record, `input/` holds the inline inputs, `result/` the result files
//! and `work/` the directory the adapter writes results into. A record write
//! takes the file's lock and compares `revision`; the first terminal write
//! wins and a later outcome is discarded.
use crate::adapter::AdapterProgress;
use dim_agent_capabilities::file_storage::Bytes;
use dim_agent_types::ModelId;
use dim_app_server::plugin_files::{
    NameRequest, PluginFileError, PluginFiles, WithLock, WithLockChange,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::io::{self, Read};
use std::sync::{Arc, Mutex};

/// The record format this build reads and writes (A.4).
pub const FORMAT_VERSION: u32 = 1;
/// Every task directory, relative to the plugin files root.
pub const TASKS_DIR: &str = "modality/tasks";
/// The cache directory host targets read and write, relative to the plugin
/// files root; a helper's HOME points at it.
pub const OCR_CACHE_DIR: &str = "modality/ocr/cache";

/// The record file of `task_id`, relative to the plugin files root.
pub fn record_name(task_id: &str) -> String {
    format!("{}/{task_id}/task.json", TASKS_DIR)
}
/// The task's directory, relative to the plugin files root.
pub fn task_dir(task_id: &str) -> String {
    format!("{}/{task_id}", TASKS_DIR)
}
/// The task's inline input file `name`.
pub fn input_name(task_id: &str, name: &str) -> String {
    format!("{}/input/{name}", task_dir(task_id))
}
/// The task's input directory.
pub fn input_dir_name(task_id: &str) -> String {
    format!("{}/input", task_dir(task_id))
}
/// The task's result file `name`.
pub fn result_name(task_id: &str, name: &str) -> String {
    format!("{}/result/{name}", task_dir(task_id))
}
/// The task's result directory.
pub fn result_dir_name(task_id: &str) -> String {
    format!("{}/result", task_dir(task_id))
}
/// The task's work directory.
pub fn work_name(task_id: &str) -> String {
    format!("{}/work", task_dir(task_id))
}

/// One task state (A.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}
impl TaskState {
    /// Whether no later write may change the task (A.4, §4).
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

/// The target a host-executed task runs (A.1, A.4): the local engine and the
/// model this daemon runs itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostTarget {
    pub provider_id: String,
    pub model_id: String,
}

/// Who runs the task (A.4). `adapter` is the provider id for a provider copy,
/// or `modalityAdapter` for the family copy. A host task runs on the control
/// node itself, and its record says which target it ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Executor {
    Provider {
        provider: ModelId,
        adapter: String,
    },
    Host {
        node: Option<String>,
        target: HostTarget,
        /// The confinement result HostPlatform reported for the helper's
        /// run (A.4, A14); null when none was recorded: the helper never
        /// started, or its run ended without one, as when it is killed at
        /// its timeout.
        #[serde(default)]
        confined: Option<bool>,
    },
}

/// One input file of a record (A.4): an inline file under `input/`, or the
/// caller's `node_path`, which Modality reads once and never copies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputFile {
    pub name: String,
    pub media_type: String,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_path: Option<String>,
}

/// One result file (A.4): `bytes` and `sha256` are computed while Modality
/// streams it into `result/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultFile {
    pub name: String,
    pub media_type: String,
    pub bytes: u64,
    pub sha256: String,
}

/// The result of a succeeded task (A.4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskResult {
    pub files: Vec<ResultFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Why a task failed (A.4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskError {
    pub code: String,
    pub message: String,
}

/// One task record (A.4), format version 1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskRecord {
    pub version: u32,
    pub task_id: String,
    pub client_task_id: Option<String>,
    /// The revision of this write; every write increments it (A.4).
    pub revision: u64,
    pub category: String,
    pub operation: String,
    pub executor: Executor,
    /// The validated parameters; the input files are replaced by their
    /// metadata under `files` (A.4).
    pub params: Value,
    pub state: TaskState,
    pub remote_handle: Option<String>,
    pub progress: Option<AdapterProgress>,
    pub result: Option<TaskResult>,
    pub error: Option<TaskError>,
    pub remote_cancel: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

/// Why a record could not be read or written.
#[derive(Debug)]
pub enum StoreError {
    /// The file store refused the operation.
    Files(PluginFileError),
    /// The stored text is not a version 1 task record of this shape.
    Invalid(String),
}
impl From<PluginFileError> for StoreError {
    fn from(error: PluginFileError) -> Self {
        Self::Files(error)
    }
}
impl std::fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Files(error) => write!(formatter, "{error}"),
            Self::Invalid(detail) => write!(formatter, "invalid task record: {detail}"),
        }
    }
}

/// What a write accepted as the current record.
#[derive(Clone, Copy, Debug)]
pub enum Expect {
    /// The record is at this revision; any state may still change it.
    Revision(u64),
    /// The record is at this revision and has not started yet.
    Queued(u64),
    /// The record is at this revision and is not terminal; the caller
    /// decided a terminal outcome at that revision, so the first terminal
    /// write wins (§4).
    NonTerminal(u64),
}

/// What a write did.
#[derive(Debug)]
pub enum Write {
    Written(TaskRecord),
    /// Another write got there first; the current record is returned.
    Discarded(Option<TaskRecord>),
}

fn parse(text: &str) -> Result<TaskRecord, serde_json::Error> {
    serde_json::from_str(text)
}

/// Reads a task record, or `None` when it does not exist. The file's lock is
/// taken and the bytes are left unchanged.
pub async fn load(files: &PluginFiles, task_id: &str) -> Result<Option<TaskRecord>, StoreError> {
    let value = files
        .with_lock(
            WithLock {
                name: record_name(task_id),
            },
            |text| {
                Box::pin(async move {
                    let record = match text.as_deref().map(parse).transpose() {
                        Ok(record) => record,
                        Err(error) => {
                            return Err(PluginFileError::Rejected {
                                reason: "modality".into(),
                                message: error.to_string(),
                            });
                        }
                    };
                    Ok(Some(WithLockChange {
                        text: None,
                        value: record
                            .map(|record| serde_json::to_value(record).unwrap_or_default())
                            .unwrap_or_default(),
                    }))
                })
            },
        )
        .await?;
    match value {
        Value::Null => Ok(None),
        value => serde_json::from_value(value)
            .map(Some)
            .map_err(|error| StoreError::Invalid(error.to_string())),
    }
}

/// Writes the first revision of a new record. The file must not exist yet.
pub async fn create(files: &PluginFiles, record: TaskRecord) -> Result<TaskRecord, StoreError> {
    match write(files, record, Expect::Revision(0)).await? {
        Write::Written(record) => Ok(record),
        Write::Discarded(_) => Err(StoreError::Invalid("task id already exists".into())),
    }
}

/// Writes `record` under the file's lock when `expect` accepts the current
/// record; `record.revision` becomes one more than the current revision.
pub async fn write(
    files: &PluginFiles,
    record: TaskRecord,
    expect: Expect,
) -> Result<Write, StoreError> {
    let name = record_name(&record.task_id);
    let record = Arc::new(Mutex::new(Some(record)));
    let value = files
        .with_lock(
            WithLock { name },
            move |text| {
                let mut record = record
                    .lock()
                    .unwrap()
                    .take()
                    .expect("one task record write");
                Box::pin(async move {
                    let current = match text.as_deref() {
                        Some(text) => match parse(text) {
                            Ok(current) => Some(current),
                            Err(error) => {
                                return Err(PluginFileError::Rejected {
                                    reason: "modality".into(),
                                    message: error.to_string(),
                                });
                            }
                        },
                        None => None,
                    };
                    let (expected, accepted) = match expect {
                        Expect::Revision(expected) => {
                            let accepted = match &current {
                                Some(current) => current.revision == expected,
                                None => expected == 0,
                            };
                            (expected, accepted)
                        }
                        Expect::Queued(expected) => {
                            let accepted = current.as_ref().is_some_and(|current| {
                                current.revision == expected && current.state == TaskState::Queued
                            });
                            (expected, accepted)
                        }
                        Expect::NonTerminal(expected) => {
                            let accepted = current.as_ref().is_some_and(|current| {
                                current.revision == expected && !current.state.is_terminal()
                            });
                            (expected, accepted)
                        }
                    };
                    if !accepted {
                        return Ok(Some(WithLockChange {
                            text: None,
                            value: serde_json::json!({
                                "discarded": current.as_ref().map(|current| serde_json::to_value(current).unwrap_or_default()),
                            }),
                        }));
                    }
                    record.revision = expected + 1;
                    match serde_json::to_string(&record) {
                        Ok(text) => Ok(Some(WithLockChange {
                            text: Some(text),
                            value: serde_json::json!({
                                "written": serde_json::to_value(&record).unwrap_or_default(),
                            }),
                        })),
                        Err(error) => Err(PluginFileError::Rejected {
                            reason: "modality".into(),
                            message: error.to_string(),
                        }),
                    }
                })
            },
        )
        .await?;
    if let Some(written) = value.get("written") {
        return serde_json::from_value(written.clone())
            .map(Write::Written)
            .map_err(|error| StoreError::Invalid(error.to_string()));
    }
    let discarded = value.get("discarded").cloned().unwrap_or(Value::Null);
    match discarded {
        Value::Null => Ok(Write::Discarded(None)),
        value => serde_json::from_value(value)
            .map(|current| Write::Discarded(Some(current)))
            .map_err(|error| StoreError::Invalid(error.to_string())),
    }
}

/// Writes an inline input file of `task_id`.
pub async fn write_input(
    files: &PluginFiles,
    task_id: &str,
    name: &str,
    bytes: Vec<u8>,
) -> Result<(), StoreError> {
    write_chunks(files, input_name(task_id, name), bytes).await?;
    Ok(())
}

/// Replaces `name` with `bytes` through the async chunk source.
pub async fn write_chunks(
    files: &PluginFiles,
    name: String,
    bytes: Vec<u8>,
) -> Result<(), StoreError> {
    let bytes = Arc::new(Mutex::new(Some(bytes)));
    files
        .write(NameRequest { name }, move || {
            let bytes = bytes.clone();
            Box::pin(async move {
                let next = bytes.lock().unwrap().take();
                Ok(next.map(Bytes::new))
            })
        })
        .await?;
    Ok(())
}

/// The byte count and SHA-256 of what a streamed write read.
#[derive(Clone, Default)]
pub struct Digest {
    state: Arc<Mutex<DigestState>>,
}
#[derive(Default)]
struct DigestState {
    hasher: Sha256,
    bytes: u64,
}
impl Digest {
    /// Counts and hashes `bytes`.
    pub fn update(&self, bytes: &[u8]) {
        let mut state = self.state.lock().unwrap();
        state.hasher.update(bytes);
        state.bytes += bytes.len() as u64;
    }
    /// The bytes read so far.
    pub fn bytes(&self) -> u64 {
        self.state.lock().unwrap().bytes
    }
    /// The lowercase hex SHA-256 of the bytes read so far.
    pub fn sha256(&self) -> String {
        hex(&self.state.lock().unwrap().hasher.clone().finalize())
    }
    /// A reader of `source` that counts and hashes what it yields.
    pub fn reader<R: Read>(&self, source: R) -> DigestReader<R> {
        DigestReader {
            source,
            digest: self.clone(),
        }
    }
}
pub struct DigestReader<R> {
    source: R,
    digest: Digest,
}
impl<R: Read> Read for DigestReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        let mut state = self.digest.state.lock().unwrap();
        state.hasher.update(&buffer[..count]);
        state.bytes += count as u64;
        Ok(count)
    }
}
/// The lowercase hex form of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}
/// The SHA-256 of `bytes`, as a record stores it.
pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Streams `source` into the result file `name` of `task_id`, returning the
/// bytes written and their SHA-256.
pub async fn write_result(
    files: &PluginFiles,
    task_id: &str,
    name: &str,
    source: impl Read + Send + 'static,
) -> Result<(u64, String), StoreError> {
    let digest = Digest::default();
    let source = Arc::new(Mutex::new(source));
    let counted = digest.clone();
    files
        .write(
            NameRequest {
                name: result_name(task_id, name),
            },
            move || {
                let source = source.clone();
                let digest = counted.clone();
                Box::pin(async move {
                    let mut buffer = vec![0; 64 * 1024];
                    let count = source
                        .lock()
                        .unwrap()
                        .read(&mut buffer)
                        .map_err(|error| PluginFileError::Io(error.to_string()))?;
                    if count == 0 {
                        return Ok(None);
                    }
                    digest.update(&buffer[..count]);
                    Ok(Some(Bytes::new(&buffer[..count])))
                })
            },
        )
        .await?;
    Ok((digest.bytes(), digest.sha256()))
}

/// Copies the result file `source_name` to `result_name` page by page,
/// answering the byte count and digest. `cap` refuses a source over the
/// limit before any byte is written.
pub async fn write_result_from(
    files: &Arc<PluginFiles>,
    task_id: &str,
    name: &str,
    source_name: &str,
    cap: Option<u64>,
) -> Result<(u64, String), StoreError> {
    let first = files
        .read(dim_app_server::plugin_files::Read {
            name: source_name.to_owned(),
            offset: 0,
            length: dim_app_server::plugin_files::PAGE_BYTES,
        })
        .await?;
    let Some(_) = first.data else {
        return Err(StoreError::Invalid("the result source is missing".into()));
    };
    if cap.is_some_and(|cap| first.size > cap) {
        return Err(StoreError::Invalid(
            "the result source exceeds its size limit".into(),
        ));
    }
    let digest = Digest::default();
    let counted = digest.clone();
    let files_ref = files.clone();
    let source_name = source_name.to_owned();
    let offset = Arc::new(Mutex::new(0u64));
    let page = offset.clone();
    files
        .write(
            NameRequest {
                name: result_name(task_id, name),
            },
            move || {
                let source_name = source_name.clone();
                let page = page.clone();
                let digest = counted.clone();
                let files_ref = files_ref.clone();
                Box::pin(async move {
                    let at = *page.lock().unwrap();
                    let reply = files_ref
                        .read(dim_app_server::plugin_files::Read {
                            name: source_name.clone(),
                            offset: at,
                            length: dim_app_server::plugin_files::PAGE_BYTES,
                        })
                        .await?;
                    let Some(data) = reply.data else {
                        return Ok(None);
                    };
                    let bytes = data
                        .decode()
                        .map_err(|error| PluginFileError::Io(error.to_string()))?;
                    if bytes.is_empty() {
                        return Ok(None);
                    }
                    *page.lock().unwrap() = at + bytes.len() as u64;
                    digest.update(&bytes);
                    Ok(Some(Bytes::new(&bytes)))
                })
            },
        )
        .await?;
    Ok((digest.bytes(), digest.sha256()))
}

/// Removes one result file of `task_id`, if it exists.
pub async fn remove_result(
    files: &PluginFiles,
    task_id: &str,
    name: &str,
) -> Result<(), StoreError> {
    files
        .remove(NameRequest {
            name: result_name(task_id, name),
        })
        .await?;
    Ok(())
}

/// Removes the task's work directory, if it exists.
pub async fn remove_work(files: &PluginFiles, task_id: &str) -> Result<(), StoreError> {
    files
        .remove(NameRequest {
            name: work_name(task_id),
        })
        .await?;
    Ok(())
}

/// Removes the whole task directory with its inputs and results.
pub async fn remove_task(files: &PluginFiles, task_id: &str) -> Result<(), StoreError> {
    files
        .remove(NameRequest {
            name: task_dir(task_id),
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_state_is_final() {
        for terminal in [
            TaskState::Succeeded,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Interrupted,
        ] {
            assert!(terminal.is_terminal());
        }
        assert!(!TaskState::Queued.is_terminal());
        assert!(!TaskState::Running.is_terminal());
    }

    #[test]
    fn hex_and_sha256_agree_with_the_known_digest() {
        assert_eq!(
            sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(sha256(b"abc")[..8], *"ba7816bf");
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn a_digest_reader_counts_and_hashes_what_it_yields() {
        let digest = Digest::default();
        let mut reader = digest.reader(io::Cursor::new(b"abc".to_vec()));
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"abc");
        assert_eq!(digest.bytes(), 3);
        assert_eq!(digest.sha256(), sha256(b"abc"));
    }

    #[test]
    fn names_live_under_the_task_directory() {
        assert_eq!(record_name("mt_1"), "modality/tasks/mt_1/task.json");
        assert_eq!(
            input_name("mt_1", "a.png"),
            "modality/tasks/mt_1/input/a.png"
        );
        assert_eq!(
            result_name("mt_1", "a.png"),
            "modality/tasks/mt_1/result/a.png"
        );
        assert_eq!(work_name("mt_1"), "modality/tasks/mt_1/work");
    }
}
