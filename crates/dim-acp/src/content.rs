use crate::rpc::Rpc;
use agent_client_protocol::{Error, v1::schema as acp, v2::schema as v2};
use base64::{Engine, engine::general_purpose::STANDARD};
use dim_agent_types::{ContentBlock, ImageSource, ImageSourceType, UserInput};
use serde::Deserialize;
use serde_json::json;

pub(crate) enum Part {
    Inline(ContentBlock),
    Attachment {
        uri: String,
        text: String,
        media_type: Option<String>,
    },
}

pub(crate) fn parse(blocks: Vec<acp::ContentBlock>, attachments: bool) -> Result<Vec<Part>, Error> {
    if blocks.is_empty() {
        return Err(Error::invalid_params());
    }
    blocks
        .into_iter()
        .map(|block| {
            let inline = match block {
                acp::ContentBlock::Text(text) => ContentBlock::Text { text: text.text },
                acp::ContentBlock::ResourceLink(link) => ContentBlock::Text {
                    text: format!("@{}", link.uri),
                },
                acp::ContentBlock::Image(i) => return image(i.data, i.mime_type),
                acp::ContentBlock::Resource(r) => match r.resource {
                    acp::EmbeddedResourceResource::TextResourceContents(r) => {
                        return resource(r.uri, r.text, r.mime_type, attachments);
                    }
                    _ => return Err(crate::protocol::unsupported_content()),
                },
                _ => return Err(crate::protocol::unsupported_content()),
            };
            Ok(Part::Inline(inline))
        })
        .collect()
}

pub(crate) fn parse_v2(
    blocks: Vec<v2::ContentBlock>,
    attachments: bool,
) -> Result<Vec<Part>, Error> {
    let unsupported = || Error::invalid_params().data(json!({"code":"unsupported_content"}));
    blocks
        .into_iter()
        .map(|b| match b {
            v2::ContentBlock::Text(t) => Ok(Part::Inline(ContentBlock::Text { text: t.text })),
            v2::ContentBlock::ResourceLink(r) => Ok(Part::Inline(ContentBlock::Text {
                text: format!("@{}", r.uri),
            })),
            v2::ContentBlock::Image(i) => image(i.data, i.mime_type.to_string()),
            v2::ContentBlock::Resource(r) => match r.resource {
                v2::EmbeddedResourceResource::TextResourceContents(r) => resource(
                    r.uri,
                    r.text,
                    r.mime_type.map(|m| m.to_string()),
                    attachments,
                ),
                _ => Err(unsupported()),
            },
            _ => Err(unsupported()),
        })
        .collect()
}

fn image(data: String, media_type: String) -> Result<Part, Error> {
    if !matches!(
        media_type.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) || STANDARD.decode(&data).is_err()
    {
        return Err(Error::invalid_params());
    }
    Ok(Part::Inline(ContentBlock::Image {
        source: ImageSource {
            file_id: None,
            source_type: ImageSourceType::Base64,
            media_type,
            data: Some(data),
            url: None,
        },
    }))
}
fn resource(
    uri: String,
    text: String,
    media_type: Option<String>,
    attachments: bool,
) -> Result<Part, Error> {
    if text.len() > 10 * 1024 * 1024 {
        return Err(Error::invalid_params());
    }
    if text.len() > 32 * 1024 {
        if !attachments {
            return Err(crate::protocol::unsupported_content());
        }
        return Ok(Part::Attachment {
            uri,
            text,
            media_type,
        });
    }
    Ok(Part::Inline(ContentBlock::Text {
        text: format!("{uri}\n{text}"),
    }))
}

pub(crate) async fn upload(
    rpc: &Rpc,
    session: &str,
    parts: Vec<Part>,
    source_references: bool,
) -> Result<UserInput, Error> {
    let mut content = Vec::new();
    for part in parts {
        content.push(match part {
            Part::Inline(ContentBlock::Image { source })
                if source.source_type == ImageSourceType::Base64 =>
            {
                let bytes = STANDARD
                    .decode(source.data.as_deref().ok_or_else(Error::invalid_params)?)
                    .map_err(|_| Error::invalid_params())?;
                let mut file =
                    tempfile::NamedTempFile::new().map_err(|_| Error::internal_error())?;
                std::io::Write::write_all(&mut file, &bytes)
                    .map_err(|_| Error::internal_error())?;
                #[derive(Deserialize)]
                struct Imported {
                    image: ImageSource,
                }
                let reply: Imported = rpc
                    .typed(
                        "attachment.import",
                        json!({"sessionId":session,"path":file.path(),"image":true}),
                    )
                    .await?;
                ContentBlock::Image {
                    source: reply.image,
                }
            }
            Part::Inline(block) => block,
            Part::Attachment {
                uri,
                text,
                media_type,
            } => {
                let uploaded: dim_agent_types::native_files::ImportedFile = rpc
                    .typed("attachment.put", json!({"sessionId":session,"text":text}))
                    .await?;
                let text = format!("{uri}\n@{}", uploaded.path);
                uploaded.into_content(text, "paste.txt".into(), media_type, source_references)
            }
        });
    }
    Ok(UserInput { content })
}
