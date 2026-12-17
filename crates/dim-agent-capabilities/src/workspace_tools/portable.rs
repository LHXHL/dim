use super::files::FileTools;
use dim_agent_types::{JsonObject, ToolContent, ToolResult};
use serde_json::Value;

fn display_file(path: &str) -> Option<&str> {
    let file = path.rsplit(['/', '\\']).next()?;
    (!file.is_empty() && file != "." && file != "..").then_some(file)
}

pub fn operation_summary(
    name: &str,
    input: &JsonObject,
    text: fn(&str) -> bool,
    allowed: fn(&str) -> bool,
) -> JsonObject {
    let mut summary = JsonObject::new();
    if FileTools::handles(name) {
        if let Some(file) = input
            .get("path")
            .and_then(Value::as_str)
            .and_then(display_file)
            .filter(|file| text(file))
        {
            summary.insert("path".into(), file.into());
        }
    } else if name == "exec"
        && let Some(title) = input.get("title").and_then(Value::as_str)
        && title.len() <= 256
        && allowed(title)
    {
        summary.insert("title".into(), title.into());
    }
    summary
}

pub fn result_summary(
    name: &str,
    result: &ToolResult,
    fields: &JsonObject,
    text: fn(&str) -> bool,
    allowed: fn(&str) -> bool,
) -> (Option<ToolContent>, JsonObject) {
    let mut content = None;
    let mut metadata = JsonObject::new();
    match name {
        "exec" if fields.get("type").and_then(Value::as_str) == Some("finished") => {
            if let Some(code) = fields.get("exitCode").and_then(Value::as_i64) {
                metadata.insert("exitCode".into(), code.into());
            }
            if let Some(preview) = fields.get("preview").and_then(Value::as_str)
                && !preview.is_empty()
                && preview.len() <= 8192
                && allowed(preview)
                && result.blob_refs.as_ref().is_none_or(Vec::is_empty)
            {
                content = Some(ToolContent::Text(preview.to_owned()));
            }
        }
        "read" if fields.get("kind").is_some_and(|kind| kind == "text") => {
            if let Some(size) = fields.get("size").and_then(Value::as_u64) {
                metadata.insert("size".into(), size.into());
                metadata.insert("kind".into(), "text".into());
            }
        }
        "edit" | "write" => {
            if let Some(file) = fields
                .get("path")
                .and_then(Value::as_str)
                .and_then(display_file)
                .filter(|file| text(file))
            {
                metadata.insert("path".into(), file.into());
                if name == "edit"
                    && let Some(diff) = fields.get("diff").and_then(Value::as_str)
                    && diff.len() <= 16384
                    && allowed(diff)
                {
                    metadata.insert("diff".into(), diff.into());
                }
            }
        }
        _ => {}
    }
    (content, metadata)
}
