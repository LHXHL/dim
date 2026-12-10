use super::Modality;
use super::media::{file_name, input};
use super::task::{self, Output};
use crate::Result;
use crate::args::Options;
use crate::client::Client;
use crate::sanitize::{safe, safe_line};
use serde_json::{Map, Value, json};
use std::io::Read as _;
use std::path::{Path, PathBuf};

const INLINE_BYTES: u64 = 64 * 1024;
const INLINE_UNITS: usize = 30_000;
const PREVIEW_CHARS: usize = 2_000;
const PREVIEW_BYTES: usize = 8 * 1024;

pub(crate) async fn run(
    client: &mut Client,
    file: &Path,
    options: &Options,
    output: &mut Output<'_>,
) -> Result<i32> {
    let request = request(file, options.modality.output_mode.as_deref())?;
    let mut modality = Modality::open(client)?;
    let record = modality.submit(request).await?;
    let id = record["task"]["task_id"]
        .as_str()
        .ok_or("modality.task.submit answered without a task")?
        .to_owned();
    if options.modality.no_wait {
        if output.json {
            writeln!(output.out, "{}", serde_json::to_string(&record)?)?;
        } else {
            writeln!(output.out, "{id}")?;
        }
        return Ok(0);
    }
    let Some(record) = task::wait(&mut modality, &id, output).await? else {
        writeln!(output.out, "{id}")?;
        writeln!(output.err, "Stopped waiting; the task continues.")?;
        return Ok(130);
    };
    let state = record["task"]["state"].as_str().unwrap_or_default();
    if state != "succeeded" {
        return task::finish(&mut modality, record, None, output).await;
    }
    succeed(&mut modality, &record, options, output).await
}

async fn succeed(
    modality: &mut Modality<'_>,
    record: &Value,
    options: &Options,
    output: &mut Output<'_>,
) -> Result<i32> {
    let task = &record["task"];
    let id = task["task_id"]
        .as_str()
        .ok_or("a task record has no task id")?;
    let mode = options.modality.output_mode.as_deref().unwrap_or("text");
    let out = options
        .modality
        .out
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let has_text = task["result"]["files"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|file| file["name"] == "text.txt");
    if mode != "layout" && options.modality.out.is_none() {
        match inline_text(modality, id, task).await? {
            Inline::Stopped => return task::stopped_transfer(output, id),
            Inline::Fits(text) => {
                if output.json {
                    writeln!(output.out, "{}", serde_json::to_string(record)?)?;
                } else {
                    print_text(output, &text)?;
                }
                return Ok(0);
            }
            Inline::DoesNotFit => {}
        }
    }
    let written = match task::write_results(modality, task, id, &out).await? {
        task::Written::Stopped => return task::stopped_transfer(output, id),
        task::Written::Files(paths) => paths,
    };
    if output.json {
        writeln!(output.out, "{}", serde_json::to_string(record)?)?;
        return Ok(0);
    }
    match mode {
        "layout" => print_paths(output, &written)?,
        _ if has_text => {
            let path = out.join("text.txt");
            match inline_text_written(&path)? {
                Some(text) => print_text(output, &text)?,
                None => {
                    print_text(output, &preview(&path)?)?;
                    writeln!(
                        output.out,
                        "Full text: {}",
                        safe_line(&path.display().to_string())
                    )?;
                }
            }
        }
        _ => print_paths(output, &written)?,
    }
    Ok(0)
}

enum Inline {
    Fits(String),
    DoesNotFit,
    Stopped,
}

async fn inline_text(modality: &mut Modality<'_>, id: &str, task: &Value) -> Result<Inline> {
    let Some(file) = task["result"]["files"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|file| file["name"] == "text.txt")
    else {
        return Ok(Inline::DoesNotFit);
    };
    if file["bytes"].as_u64().unwrap_or(u64::MAX) > INLINE_BYTES {
        return Ok(Inline::DoesNotFit);
    }
    match task::read_result(modality, id, "text.txt").await? {
        task::Read::Stopped => Ok(Inline::Stopped),
        task::Read::Bytes(bytes) => Ok(match fitting(&bytes) {
            Some(text) => Inline::Fits(text),
            None => Inline::DoesNotFit,
        }),
    }
}

fn inline_text_written(path: &Path) -> Result<Option<String>> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(INLINE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > INLINE_BYTES {
        return Ok(None);
    }
    Ok(fitting(&bytes))
}

pub(super) fn fitting(bytes: &[u8]) -> Option<String> {
    if bytes.len() as u64 > INLINE_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(bytes).to_string();
    (text.encode_utf16().count() <= INLINE_UNITS).then_some(text)
}

fn print_text(output: &mut Output<'_>, text: &str) -> Result<()> {
    let text = safe(text);
    write!(output.out, "{text}")?;
    if !text.ends_with('\n') {
        writeln!(output.out)?;
    }
    Ok(())
}

fn print_paths(output: &mut Output<'_>, written: &[PathBuf]) -> Result<()> {
    for path in written {
        writeln!(output.out, "{}", safe_line(&path.display().to_string()))?;
    }
    Ok(())
}

fn preview(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(PREVIEW_BYTES as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes)
        .chars()
        .take(PREVIEW_CHARS)
        .collect())
}

fn request(file: &Path, output_mode: Option<&str>) -> Result<Value> {
    let name = file_name(file)?;
    let metadata =
        std::fs::metadata(file).map_err(|error| format!("{}: {error}", file.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", file.display()).into());
    }
    let mut params = Map::new();
    if let Some(mode) = output_mode {
        params.insert("outputMode".to_owned(), json!(mode));
    }
    Ok(json!({
        "category": "ocr",
        "operation": "recognize",
        "params": Value::Object(params),
        "files": [input(name, file)?],
    }))
}
