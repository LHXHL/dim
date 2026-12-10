pub(crate) mod command;
pub(crate) mod media;
pub(crate) mod ocr;
pub(crate) mod task;

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod tests_scripted;

use crate::client::{Client, RpcError, app_error};
use crate::sanitize::safe_line;
use crate::{Result, args::Options};
use serde_json::{Value, json};
use std::path::PathBuf;

pub(crate) const CAPABILITIES: &str = "modality.capabilities";

const NOT_AVAILABLE: &str = "This daemon serves no Modality.";

#[derive(Clone, Debug)]
pub(crate) enum Command {
    List,
    SetDefault {
        operation: String,
        model: Option<String>,
        clear: bool,
    },
    Submit(media::Submit),
    TaskList,
    TaskStatus {
        task_id: String,
    },
    TaskWait {
        task_id: String,
    },
    TaskCancel {
        task_id: String,
    },
    Ocr {
        file: PathBuf,
    },
}

pub(crate) struct Modality<'a> {
    client: &'a mut Client,
}

impl<'a> Modality<'a> {
    pub(crate) fn open(client: &'a mut Client) -> Result<Self> {
        if !client.supports(&[CAPABILITIES]) {
            return Err(NOT_AVAILABLE.into());
        }
        Ok(Self { client })
    }

    pub(crate) async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.client.rpc(method, params).await.map_err(|error| {
            if matches!(
                app_error(&error),
                Some("unknown_method" | "service_reloading")
            ) {
                NOT_AVAILABLE.into()
            } else {
                error
            }
        })
    }

    pub(crate) async fn capabilities(&mut self) -> Result<Value> {
        self.call(CAPABILITIES, json!({})).await
    }

    pub(crate) async fn submit(&mut self, params: Value) -> Result<Value> {
        self.call("modality.task.submit", params)
            .await
            .map_err(refusal)
    }

    pub(crate) fn client(&mut self) -> &mut Client {
        self.client
    }
}

pub(crate) fn refusal(error: crate::Error) -> crate::Error {
    match error.downcast::<RpcError>() {
        Ok(error) => error.message.into(),
        Err(error) => error,
    }
}

pub(crate) fn model_reference(reference: &str) -> Result<Value> {
    let Some((provider_id, model_id)) = reference.split_once('/') else {
        return Err(format!("{reference} is not PROVIDER/MODEL").into());
    };
    if provider_id.is_empty() || model_id.is_empty() {
        return Err(format!("{reference} is not PROVIDER/MODEL").into());
    }
    Ok(json!({"providerId": provider_id, "modelId": model_id}))
}

pub(crate) fn operation_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('.') {
        Some((category, operation)) => (category, Some(operation)),
        None => (key, None),
    }
}

fn row(category: &Value, operation: &Value) -> String {
    let cell = |value: String| safe_line(&value);
    [
        cell(text(&category["category"])),
        cell(text(&operation["operation"])),
        cell(if operation["available"] == true {
            "yes".to_owned()
        } else {
            "no".to_owned()
        }),
        cell(model(&operation["default"])),
        cell(effective(&operation["effective"])),
        cell(reasons(&operation["reasons"])),
    ]
    .join("\t")
}

const HEADER: &str = "CATEGORY\tOPERATION\tAVAILABLE\tDEFAULT\tEFFECTIVE\tREASON";

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("-").to_owned()
}

fn model(value: &Value) -> String {
    match (value["providerId"].as_str(), value["modelId"].as_str()) {
        (Some(provider_id), Some(model_id)) => format!("{provider_id}/{model_id}"),
        _ => "-".to_owned(),
    }
}

fn effective(value: &Value) -> String {
    if value.is_null() {
        return "-".to_owned();
    }
    format!("{} ({})", model(value), text(&value["source"]))
}

fn reasons(value: &Value) -> String {
    let lines: Vec<String> = value
        .as_array()
        .into_iter()
        .flatten()
        .map(|reason| {
            format!(
                "{}: {}",
                text(&reason["dimension"]),
                text(&reason["detail"])
            )
        })
        .collect();
    if lines.is_empty() {
        "-".to_owned()
    } else {
        lines.join("; ")
    }
}

pub(crate) fn table(snapshot: &Value) -> String {
    let mut output = format!("{HEADER}\n");
    for category in snapshot["categories"].as_array().into_iter().flatten() {
        for operation in category["operations"].as_array().into_iter().flatten() {
            output.push_str(&row(category, operation));
            output.push('\n');
        }
    }
    output
}

pub(crate) fn row_of(snapshot: &Value, key: &str) -> Option<String> {
    let (category_name, operation_name) = operation_key(key);
    let category = snapshot["categories"]
        .as_array()?
        .iter()
        .find(|category| category["category"].as_str() == Some(category_name))?;
    let operation = category["operations"]
        .as_array()?
        .iter()
        .find(|operation| {
            operation_name.is_none_or(|name| operation["operation"].as_str() == Some(name))
        })?;
    Some(row(category, operation))
}

pub(crate) async fn run(
    client: &mut Client,
    options: &Options,
    command: &Command,
    output: &mut task::Output<'_>,
) -> Result<i32> {
    command::run(client, options, command, output).await
}
