use super::{Modality, refusal};
use crate::Result;
use crate::args::ModalityFlags;
use crate::sanitize::{safe, safe_line};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use dim_client::Message;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

pub(crate) const WAIT_MS: u64 = 600_000;

const CHUNK_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) struct Output<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    pub json: bool,
    pub progress: bool,
}

pub(crate) fn terminal(state: &str) -> bool {
    matches!(state, "succeeded" | "failed" | "cancelled" | "interrupted")
}

pub(crate) async fn submit(
    modality: &mut Modality<'_>,
    request: Value,
    flags: &ModalityFlags,
    output: &mut Output<'_>,
) -> Result<i32> {
    let record = modality.submit(request).await?;
    let id = task_id(&record)?.to_owned();
    if flags.no_wait {
        if output.json {
            line(output.out, &serde_json::to_string(&record)?)?;
        } else {
            line(output.out, &id)?;
        }
        return Ok(0);
    }
    let Some(record) = wait(modality, &id, output).await? else {
        line(output.out, &id)?;
        line(output.err, "Stopped waiting; the task continues.")?;
        return Ok(130);
    };
    let out = flags.out.clone().unwrap_or_else(|| PathBuf::from("."));
    finish(modality, record, Some(&out), output).await
}

pub(crate) async fn wait(
    modality: &mut Modality<'_>,
    task_id: &str,
    output: &mut Output<'_>,
) -> Result<Option<Value>> {
    loop {
        let waiting = async {
            let request = modality
                .client()
                .send(
                    "modality.task.wait",
                    json!({"task_id": task_id, "timeout_ms": WAIT_MS}),
                )
                .await?;
            loop {
                match modality.client().next().await? {
                    Message::Response { id, result } if id == request => {
                        return result.map_err(|error| refusal(error.into()));
                    }
                    Message::Notice { method, params }
                        if method == "management.progress"
                            && params["id"].as_u64() == Some(request) =>
                    {
                        render_progress(output, &params["data"])?;
                    }
                    _ => {}
                }
            }
        };
        let record = tokio::select! {
            record = waiting => record?,
            _ = tokio::signal::ctrl_c() => return Ok(None),
        };
        let state = record["task"]["state"]
            .as_str()
            .ok_or("modality.task.wait answered without a task state")?;
        if terminal(state) {
            return Ok(Some(record));
        }
    }
}

fn render_progress(output: &mut Output<'_>, data: &Value) -> Result<()> {
    if !output.progress {
        return Ok(());
    }
    let text = progress_text(data);
    if !text.is_empty() {
        line(output.err, &text)?;
    }
    Ok(())
}

pub(crate) fn progress_text(data: &Value) -> String {
    let mut text = String::new();
    if let Some(fraction) = data["fraction"].as_f64() {
        text.push_str(&format!("{:.0}%", fraction * 100.0));
    }
    if let Some(message) = data["message"].as_str() {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&safe(message));
    }
    text
}

pub(crate) async fn finish(
    modality: &mut Modality<'_>,
    record: Value,
    out: Option<&Path>,
    output: &mut Output<'_>,
) -> Result<i32> {
    let task = record["task"].clone();
    let id = task_id(&record)?.to_owned();
    let state = task["state"]
        .as_str()
        .ok_or("a task record has no state")?
        .to_owned();
    if output.json {
        line(output.out, &serde_json::to_string(&record)?)?;
    }
    Ok(match state.as_str() {
        "succeeded" => match out {
            Some(out) => match write_results(modality, &task, &id, out).await? {
                Written::Stopped => return stopped_transfer(output, &id),
                Written::Files(paths) => {
                    if !output.json {
                        for path in paths {
                            line(output.out, &safe_line(&path.display().to_string()))?;
                        }
                    }
                    0
                }
            },
            None => {
                if !output.json {
                    line(output.out, &format!("Succeeded {id}."))?;
                }
                0
            }
        },
        "failed" => {
            let error = &task["error"];
            let code = error["code"].as_str().unwrap_or("");
            let message = error["message"].as_str().unwrap_or("The task failed");
            line(
                output.err,
                &format!("{id} failed: {}", safe_line(&nonempty(code, message))),
            )?;
            2
        }
        "cancelled" => {
            if !output.json {
                line(output.out, &format!("Cancelled {id}."))?;
            }
            130
        }
        "interrupted" => {
            line(output.err, &format!("{id} was interrupted."))?;
            1
        }
        other => {
            line(output.err, &format!("{id} is {other}."))?;
            1
        }
    })
}

fn nonempty<'a>(code: &'a str, message: &'a str) -> String {
    if code.is_empty() {
        message.to_owned()
    } else {
        format!("{code}: {message}")
    }
}

pub(crate) enum Written {
    Files(Vec<PathBuf>),
    Stopped,
}

pub(crate) enum Read {
    Bytes(Vec<u8>),
    Stopped,
}

pub(crate) fn stopped_transfer(output: &mut Output<'_>, id: &str) -> Result<i32> {
    line(output.out, id)?;
    line(
        output.err,
        &format!(
            "Stopped; the task keeps its results. Fetch them with: \
             dimcode modality task wait {id} --out <dir>"
        ),
    )?;
    Ok(130)
}

pub(crate) async fn write_results(
    modality: &mut Modality<'_>,
    task: &Value,
    id: &str,
    out: &Path,
) -> Result<Written> {
    let files: Vec<String> = task["result"]["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["name"].as_str().map(str::to_owned))
        .collect();
    if files.is_empty() {
        return Ok(Written::Files(Vec::new()));
    }
    for name in &files {
        if !one_component(name) {
            return Err(format!("{name} is not a result file name").into());
        }
    }
    check_targets(out, &files, id)?;
    std::fs::create_dir_all(out).map_err(|error| format!("{}: {error}", out.display()))?;
    let mut written = Vec::with_capacity(files.len());
    for name in files {
        let path = out.join(&name);
        let transfer = transfer(modality, id, &name, &path);
        tokio::select! {
            result = transfer => result?,
            _ = tokio::signal::ctrl_c() => return Ok(Written::Stopped),
        }
        written.push(path);
    }
    Ok(Written::Files(written))
}

pub(super) fn one_component(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub(super) fn check_targets(out: &Path, names: &[String], id: &str) -> Result<()> {
    let existing: Vec<&str> = names
        .iter()
        .filter(|name| out.join(name.as_str()).symlink_metadata().is_ok())
        .map(String::as_str)
        .collect();
    if existing.is_empty() {
        return Ok(());
    }
    Err(refused(&existing, id))
}

fn refused(names: &[&str], id: &str) -> crate::Error {
    format!(
        "{} already exists; nothing was written. Fetch the results into another directory: \
         dimcode modality task wait {id} --out <dir>",
        names.join(", ")
    )
    .into()
}

struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn transfer(
    modality: &mut Modality<'_>,
    task_id: &str,
    name: &str,
    path: &Path,
) -> Result<()> {
    let partial = Partial(partial_path(path));
    let mut file = std::fs::File::create_new(&partial.0)
        .map_err(|error| format!("{}: {error}", partial.0.display()))?;
    let mut offset = 0;
    loop {
        let chunk = modality
            .call(
                "modality.task.result",
                json!({
                    "task_id": task_id,
                    "name": name,
                    "offset": offset,
                    "length": CHUNK_BYTES,
                }),
            )
            .await?;
        let data = STANDARD
            .decode(chunk["data_base64"].as_str().unwrap_or_default())
            .map_err(|_| format!("{name}: the daemon sent invalid base64"))?;
        if data.is_empty() && chunk["eof"].as_bool() != Some(true) {
            return Err(format!("{name}: the daemon returned no data before the end").into());
        }
        file.write_all(&data)?;
        offset += data.len() as u64;
        if chunk["eof"].as_bool() == Some(true) {
            break;
        }
    }
    file.flush()?;
    drop(file);
    place(&partial.0, path, name, task_id)
}

fn place(partial: &Path, path: &Path, name: &str, id: &str) -> Result<()> {
    match std::fs::hard_link(partial, path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(refused(&[name], id))
        }
        Err(_) => copy_in_place(partial, path, name, id),
    }
}

pub(super) fn copy_in_place(partial: &Path, path: &Path, name: &str, id: &str) -> Result<()> {
    let mut target = match std::fs::File::create_new(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(refused(&[name], id));
        }
        Err(error) => return Err(format!("{}: {error}", path.display()).into()),
    };
    let copied = std::fs::File::open(partial)
        .and_then(|mut source| std::io::copy(&mut source, &mut target).map(|_| ()))
        .and_then(|()| target.flush());
    if let Err(error) = copied {
        drop(target);
        let _ = std::fs::remove_file(path);
        return Err(format!("{}: {error}", path.display()).into());
    }
    Ok(())
}

fn partial_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("result");
    path.with_file_name(format!(".{name}.partial-{}", uuid::Uuid::new_v4()))
}

fn task_id(record: &Value) -> Result<&str> {
    record["task"]["task_id"]
        .as_str()
        .ok_or_else(|| "a task record has no task id".into())
}

fn line(writer: &mut dyn Write, text: &str) -> Result<()> {
    writeln!(writer, "{text}")?;
    writer.flush()?;
    Ok(())
}

pub(crate) async fn read_result(
    modality: &mut Modality<'_>,
    task_id: &str,
    name: &str,
) -> Result<Read> {
    let reading = async {
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            let chunk = modality
                .call(
                    "modality.task.result",
                    json!({
                        "task_id": task_id,
                        "name": name,
                        "offset": offset,
                        "length": CHUNK_BYTES,
                    }),
                )
                .await?;
            let data = STANDARD
                .decode(chunk["data_base64"].as_str().unwrap_or_default())
                .map_err(|_| format!("{name}: the daemon sent invalid base64"))?;
            if data.is_empty() && chunk["eof"].as_bool() != Some(true) {
                return Err(format!("{name}: the daemon returned no data before the end").into());
            }
            bytes.extend_from_slice(&data);
            offset += data.len() as u64;
            if chunk["eof"].as_bool() == Some(true) {
                return Ok::<Vec<u8>, crate::Error>(bytes);
            }
        }
    };
    tokio::select! {
        bytes = reading => Ok(Read::Bytes(bytes?)),
        _ = tokio::signal::ctrl_c() => Ok(Read::Stopped),
    }
}
