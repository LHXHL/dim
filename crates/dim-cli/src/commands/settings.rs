use crate::{Result, args::Options, client::Client, commands::management::editor};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::IsTerminal;

#[derive(Clone, Debug)]
pub(crate) enum Command {
    List,
    Get { source: String },
    Edit { source: String },
    Set { source: String, path: String },
    Reset { source: String },
}

#[derive(Serialize)]
struct SourcesRequest {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Scope {
    User,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadRequest {
    source: String,
    scope: Scope,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRequest {
    source: String,
    scope: Scope,
    expected_revision: String,
    document: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourcesReply {
    sources: Vec<SourceListing>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceListing {
    source: String,
    schema: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsDocument {
    revision: String,
    document: Value,
}

pub(crate) async fn run(client: &mut Client, options: &Options, command: Command) -> Result<i32> {
    let methods = ["settings.sources", "settings.read", "settings.update"];
    if !client.supports(&methods) {
        return Err("This daemon does not provide settings management".into());
    }
    match command {
        Command::List => list(client, options).await,
        Command::Get { source } => get(client, options, &source).await,
        Command::Edit { source } => edit(client, options, &source).await,
        Command::Set { source, path } => set(client, options, &source, &path).await,
        Command::Reset { source } => reset(client, options, &source).await,
    }
}

fn params(request: impl Serialize) -> Value {
    serde_json::to_value(request).expect("a settings request is plain data")
}

async fn read(client: &mut Client, options: &Options, source: &str) -> Result<SettingsDocument> {
    let snapshot: SettingsDocument = client
        .typed(
            "settings.read",
            params(ReadRequest {
                source: source.to_owned(),
                scope: Scope::User,
            }),
        )
        .await?;
    warn_dead_file(options, source, &snapshot);
    Ok(snapshot)
}

fn warn_dead_file(options: &Options, source: &str, snapshot: &SettingsDocument) {
    if options.endpoint.is_some() || !snapshot.revision.starts_with("native:user/") {
        return;
    }
    if !valid_name(source) {
        return;
    }
    let file = options.home.join(format!("{source}.json"));
    if file.is_file() {
        eprintln!(
            "{} is no longer read: the first import moved this document into the settings store; \
             edit it with dimcode settings edit {source} or delete the file",
            file.display()
        );
    }
}

fn valid_name(source: &str) -> bool {
    !source.is_empty()
        && source
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

fn fill(schema: &Value, value: &mut Value) {
    let (Some(properties), Value::Object(members)) =
        (schema.get("properties").and_then(Value::as_object), value)
    else {
        return;
    };
    for (name, property) in properties {
        if let Some(default) = property.get("default")
            && !members.contains_key(name)
        {
            members.insert(name.clone(), default.clone());
        }
        if let Some(member) = members.get_mut(name) {
            fill(property, member);
        }
    }
}

fn default_document(schema: &Value) -> Value {
    let mut document = json!({});
    fill(schema, &mut document);
    document
}

fn unchanged(schema: &Value, candidate: &Value, document: &Value) -> bool {
    let mut candidate = candidate.clone();
    fill(schema, &mut candidate);
    &candidate == document
}

async fn declarations(client: &mut Client) -> Result<Vec<SourceListing>> {
    let reply: SourcesReply = client
        .typed("settings.sources", params(SourcesRequest {}))
        .await?;
    Ok(reply.sources)
}

async fn declaration(client: &mut Client, source: &str) -> Result<SourceListing> {
    if !valid_name(source) {
        return Err(format!("invalid settings source: {source}").into());
    }
    declarations(client)
        .await?
        .into_iter()
        .find(|listing| listing.source == source)
        .ok_or_else(|| format!("unknown settings source: {source}").into())
}

async fn list(client: &mut Client, options: &Options) -> Result<i32> {
    let sources = declarations(client).await?;
    if sources.is_empty() {
        eprintln!("No settings source is registered.");
        return Ok(0);
    }
    for listing in sources {
        let snapshot = read(client, options, &listing.source).await?;
        let state = if snapshot.document == default_document(&listing.schema) {
            "at defaults"
        } else {
            "custom"
        };
        println!("{}\t{}", listing.source, state);
    }
    Ok(0)
}

async fn get(client: &mut Client, options: &Options, source: &str) -> Result<i32> {
    let snapshot = read(client, options, source).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&snapshot.document).map_err(|error| error.to_string())?
    );
    Ok(0)
}

async fn write(
    client: &mut Client,
    listing: &SourceListing,
    snapshot: &SettingsDocument,
    document: Value,
    saved: &str,
) -> Result<i32> {
    if unchanged(&listing.schema, &document, &snapshot.document) {
        println!("No change.");
        return Ok(0);
    }
    client
        .typed::<SettingsDocument>(
            "settings.update",
            params(UpdateRequest {
                source: listing.source.clone(),
                scope: Scope::User,
                expected_revision: snapshot.revision.clone(),
                document,
            }),
        )
        .await?;
    println!("{}: {saved}", listing.source);
    Ok(0)
}

fn kept(error: crate::Error, draft: &editor::Draft) -> crate::Error {
    format!("{error} Your text is kept in {}.", draft.path().display()).into()
}

fn drop_error(
    error: crate::Error,
    removal: std::io::Result<()>,
    draft: &editor::Draft,
) -> crate::Error {
    let remains = !matches!(
        std::fs::symlink_metadata(draft.path()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    );
    if !remains {
        return error;
    }
    let path = draft.path().display();
    format!(
        "{error} A partially written file is still in {path}; it is not a recovery copy.{}",
        removal
            .err()
            .map(|refused| format!(" The removal failed: {refused}"))
            .unwrap_or_default(),
    )
    .into()
}

fn stdin_text(draft: &editor::Draft) -> Result<String> {
    let staged = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(draft.path())
            .map_err(|error| format!("{}: {error}", draft.path().display()))?;
        std::io::copy(&mut std::io::stdin().lock(), &mut file)?;
        Ok(())
    })();
    if let Err(error) = staged {
        let removal = std::fs::remove_file(draft.path());
        return Err(drop_error(error, removal, draft));
    }
    (|| -> Result<String> {
        let bytes = std::fs::read(draft.path())
            .map_err(|error| format!("{}: {error}", draft.path().display()))?;
        String::from_utf8(bytes).map_err(|error| error.to_string().into())
    })()
    .map_err(|error| kept(error, draft))
}

async fn set(client: &mut Client, options: &Options, source: &str, path: &str) -> Result<i32> {
    let (document, listing, draft) = if path == "-" {
        let listing = declaration(client, source).await?;
        let draft = editor::Draft::open_text(&options.home, "stdin", "json", "")
            .map_err(|error| error.to_string())?;
        let text = stdin_text(&draft)?;
        let document: Value =
            serde_json::from_str(&text).map_err(|error| kept(error.into(), &draft))?;
        (document, listing, Some(draft))
    } else {
        let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
        let document: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        (document, declaration(client, source).await?, None)
    };
    let snapshot = match read(client, options, source).await {
        Ok(snapshot) => snapshot,
        Err(error) => match &draft {
            Some(draft) => return Err(kept(error, draft)),
            None => return Err(error),
        },
    };
    let outcome = write(client, &listing, &snapshot, document, "saved").await;
    match (outcome, draft) {
        (Err(error), Some(draft)) => Err(kept(error, &draft)),
        (outcome, draft) => {
            if let Some(draft) = draft {
                draft.remove();
            }
            outcome
        }
    }
}

async fn edit(client: &mut Client, options: &Options, source: &str) -> Result<i32> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(format!(
            "settings edit needs a terminal; settings set {source} PATH writes a file, or - its input"
        )
        .into());
    }
    let listing = declaration(client, source).await?;
    let snapshot = read(client, options, source).await?;
    let text = serde_json::to_string_pretty(&snapshot.document)
        .map(|text| format!("{text}\n"))
        .map_err(|error| error.to_string())?;
    let draft = editor::Draft::open_text(&options.home, source, "json", &text)
        .map_err(|error| error.to_string())?;
    let kept = draft.path().display().to_string();
    let mut command = editor::command(draft.path());
    let program = command.get_program().to_string_lossy().into_owned();
    let status = match command.status() {
        Ok(status) => status,
        Err(error) => {
            draft.remove();
            return Err(format!("{program}: {error}").into());
        }
    };
    if !status.success() {
        return Err(format!(
            "{} Nothing was written. Your text is kept in {kept}.",
            editor::exited(status)
        )
        .into());
    }
    let text = draft
        .text()
        .map_err(|error| format!("{error} Your text is kept in {kept}."))?;
    let document: Value = serde_json::from_str(&text)
        .map_err(|error| format!("{error} Your text is kept in {kept}."))?;
    let outcome = write(client, &listing, &snapshot, document, "saved").await;
    if outcome.is_ok() {
        draft.remove();
    }
    outcome.map_err(|error| format!("{error} Your text is kept in {kept}.").into())
}

async fn reset(client: &mut Client, options: &Options, source: &str) -> Result<i32> {
    let listing = declaration(client, source).await?;
    let snapshot = read(client, options, source).await?;
    let document = default_document(&listing.schema);
    if snapshot.document == document {
        println!("{source}: already at defaults");
        return Ok(0);
    }
    client
        .typed::<SettingsDocument>(
            "settings.update",
            params(UpdateRequest {
                source: listing.source.clone(),
                scope: Scope::User,
                expected_revision: snapshot.revision.clone(),
                document,
            }),
        )
        .await?;
    println!("{source}: reset to defaults");
    Ok(0)
}

#[cfg(test)]
mod drop_error_tests {
    use super::*;

    fn staging_error() -> crate::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "the copy broke").into()
    }

    fn refusal(error: crate::Error) -> String {
        format!("{error}")
    }

    #[test]
    fn drop_error_keeps_the_staging_error_and_reports_a_draft_the_drop_leaves() {
        let home = tempfile::tempdir().unwrap();

        let draft = editor::Draft::open_text(home.path(), "stdin", "json", "").unwrap();
        let removal = std::fs::remove_file(draft.path());
        let error = drop_error(staging_error(), removal, &draft);
        assert_eq!(format!("{error}"), "the copy broke");

        let draft = editor::Draft::open_text(home.path(), "stdin", "json", "").unwrap();
        let path = draft.path().to_owned();
        let refused = Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the filesystem refuses the removal",
        ));
        let error = refusal(drop_error(staging_error(), refused, &draft));
        assert!(error.contains("the copy broke"), "{error}");
        assert!(
            error.contains(&format!(
                "A partially written file is still in {}",
                path.display()
            )),
            "{error}"
        );
        assert!(error.contains("it is not a recovery copy"), "{error}");
        assert!(
            error.contains("The removal failed: the filesystem refuses the removal"),
            "{error}"
        );
        assert!(!error.contains("Your text is kept in"), "{error}");
        std::fs::remove_file(&path).unwrap();

        let draft = editor::Draft::open_text(home.path(), "stdin", "json", "").unwrap();
        let path = draft.path().to_owned();
        let error = refusal(drop_error(staging_error(), Ok(()), &draft));
        assert!(error.contains("the copy broke"), "{error}");
        assert!(
            error.contains(&format!(
                "A partially written file is still in {}",
                path.display()
            )),
            "{error}"
        );
        assert!(error.contains("it is not a recovery copy"), "{error}");
        assert!(!error.contains("The removal failed:"), "{error}");
        assert!(!error.contains("Your text is kept in"), "{error}");
        std::fs::remove_file(&path).unwrap();
    }
}
