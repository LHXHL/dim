use dim_agent_types::{AgentEvent, EventKind, ReferencedAttachments, UserInput};
use std::path::PathBuf;

pub(crate) struct Message {
    pub text: String,
    pub input: Option<UserInput>,
    pub files: Vec<(String, PathBuf)>,
    pub revision: Option<isize>,
    #[cfg(target_os = "macos")]
    pub images: Vec<(&'static str, Vec<u8>)>,
    #[cfg(target_os = "macos")]
    exports: Vec<(tempfile::TempDir, PathBuf)>,
}

impl Message {
    pub fn new(text: String, files: Vec<(String, PathBuf)>) -> Self {
        Self {
            text,
            input: None,
            files,
            revision: revision(),
            #[cfg(target_os = "macos")]
            images: Vec::new(),
            #[cfg(target_os = "macos")]
            exports: Vec::new(),
        }
    }

    pub async fn load(
        &mut self,
        config: &dim_client::ConnectionConfig,
        instance: &str,
        session: &str,
        branch: &str,
        sequence: u64,
    ) -> crate::Result<()> {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct History<'a> {
            session_id: &'a str,
            branch_id: &'a str,
            after: u64,
            through: u64,
            limit: usize,
        }
        #[derive(serde::Deserialize)]
        struct Page {
            events: Vec<AgentEvent>,
        }
        let mut client = dim_client::Client::connect(config).await?;
        if client.instance_id() != instance {
            return Ok(());
        }
        let mut page: Page = client
            .typed(
                "session.history",
                serde_json::to_value(History {
                    session_id: session,
                    branch_id: branch,
                    after: sequence.saturating_sub(2),
                    through: sequence,
                    limit: 2,
                })?,
            )
            .await?;
        let Some(event) = page.events.pop().filter(|event| event.sequence == sequence) else {
            return Ok(());
        };
        let refs = ReferencedAttachments::preceding(&event, page.events.last())?;
        let EventKind::InputMessage(mut data) = event.kind else {
            return Ok(());
        };
        if let Some(refs) = refs {
            data.restore_attachment_refs(refs.attachments)?;
        }
        let Some(input) = data.user else {
            return Ok(());
        };
        let shown = crate::projection::user_display(&input.content)
            .unwrap_or_else(|| crate::projection::user_text(&input.content));
        if shown != self.text {
            return Ok(());
        }
        if self.files.is_empty()
            && input
                .content
                .iter()
                .all(|block| matches!(block, dim_agent_types::ContentBlock::Text { .. }))
        {
            return Ok(());
        }
        self.input = Some(input);
        #[cfg(target_os = "macos")]
        if self.revision.is_some() {
            self.load_media(&mut client, session).await?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn load_media(
        &mut self,
        client: &mut dim_client::Client,
        session: &str,
    ) -> crate::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use dim_agent_types::{ContentBlock, ImageSourceType};
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Read<'a> {
            session_id: &'a str,
            file_id: &'a str,
            offset: usize,
        }
        #[derive(serde::Deserialize)]
        struct Chunk {
            data: String,
            eof: bool,
        }
        let mut remaining = super::IMAGE_READ_LIMIT;
        for block in &self.input.as_ref().expect("loaded input").content {
            let mut bytes = Vec::new();
            let file_id = match block {
                ContentBlock::Attachment { file_id, bytes, .. } if *bytes <= remaining as u64 => {
                    Some(file_id)
                }
                ContentBlock::Image { source } => match source.source_type {
                    ImageSourceType::File => source.file_id.as_ref(),
                    ImageSourceType::Base64 => {
                        STANDARD
                            .decode_vec(source.data.as_deref().unwrap_or_default(), &mut bytes)?;
                        None
                    }
                    ImageSourceType::Url => continue,
                },
                _ => continue,
            };
            if let Some(file_id) = file_id {
                loop {
                    let chunk: Chunk = client
                        .typed(
                            "attachment.read",
                            serde_json::to_value(Read {
                                session_id: session,
                                file_id,
                                offset: bytes.len(),
                            })?,
                        )
                        .await?;
                    if chunk.data.is_empty() && !chunk.eof {
                        return Ok(());
                    }
                    STANDARD.decode_vec(chunk.data, &mut bytes)?;
                    if bytes.len() > remaining {
                        return Ok(());
                    }
                    if chunk.eof {
                        break;
                    }
                }
            }
            if bytes.len() > remaining {
                continue;
            }
            remaining -= bytes.len();
            match block {
                ContentBlock::Attachment {
                    name, bytes: size, ..
                } if bytes.len() as u64 == *size => {
                    let Some(name) = std::path::Path::new(name).file_name() else {
                        continue;
                    };
                    let folder = tempfile::tempdir()?;
                    let path = folder.path().join(name);
                    tokio::fs::write(&path, bytes).await?;
                    self.exports.push((folder, path));
                }
                ContentBlock::Image { .. } => {
                    let kind = match image::guess_format(&bytes) {
                        Ok(image::ImageFormat::Png) => "public.png",
                        Ok(image::ImageFormat::Jpeg) => "public.jpeg",
                        Ok(image::ImageFormat::WebP) => "org.webmproject.webp",
                        Ok(image::ImageFormat::Gif) => "com.compuserve.gif",
                        _ => continue,
                    };
                    self.images.push((kind, bytes));
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn write(&mut self, board: &objc2_app_kit::NSPasteboard) -> bool {
        use objc2::runtime::ProtocolObject;
        use objc2_app_kit::NSPasteboardItem;
        use objc2_foundation::{NSArray, NSData, NSString};
        let mut items = Vec::new();
        for (kind, bytes) in self.images.drain(..) {
            let item = NSPasteboardItem::new();
            if item.setData_forType(&NSData::with_bytes(&bytes), &NSString::from_str(kind)) {
                items.push(item);
            }
        }
        for path in self
            .files
            .iter()
            .map(|(_, path)| path)
            .chain(self.exports.iter().map(|(_, path)| path))
        {
            let Ok(url) = url::Url::from_file_path(path) else {
                continue;
            };
            let item = NSPasteboardItem::new();
            if item.setString_forType(
                &NSString::from_str(url.as_str()),
                &NSString::from_str("public.file-url"),
            ) {
                items.push(item);
            }
        }
        if items.is_empty() {
            items.push(NSPasteboardItem::new());
        }
        if !items[0].setString_forType(
            &NSString::from_str(&self.text),
            &NSString::from_str("public.utf8-plain-text"),
        ) {
            return false;
        }
        let objects: Vec<_> = items
            .iter()
            .map(|item| ProtocolObject::from_ref(&**item))
            .collect();
        board.clearContents();
        let written = board.writeObjects(&NSArray::from_slice(&objects));
        self.revision = Some(board.changeCount());
        written
    }
}

pub fn revision() -> Option<isize> {
    #[cfg(target_os = "macos")]
    if !super::terminal::native_unreachable() {
        return Some(objc2::rc::autoreleasepool(|_| {
            objc2_app_kit::NSPasteboard::generalPasteboard().changeCount()
        }));
    }
    None
}
