use dim_agent_types::{AgentEvent, EventKind, ReferencedAttachments, UserInput};
#[cfg(target_os = "macos")]
use std::path::PathBuf;

fn stored_name(path: &str) -> Option<&str> {
    let mut segments = path.rsplitn(3, ['/', '\\']);
    let name = segments.next()?;
    uuid::Uuid::parse_str(segments.next()?).ok()?;
    let directory = segments.next()?;
    if directory != "blob:session-files" {
        let absolute = directory.starts_with('/')
            || directory.starts_with("\\\\")
            || directory.get(1..3) == Some(":\\");
        let base = directory.rsplit(['/', '\\']).next()?;
        if !absolute || base.strip_suffix(".session-files")?.is_empty() {
            return None;
        }
    }
    (!name.is_empty()).then_some(name)
}

fn redact_storage_labels(mut text: String, history_missing: bool) -> String {
    for (prefix, suffix) in [
        ("[Pasted text: ", " lines)]"),
        ("[Attached file: ", "]"),
        ("\n@", "\n"),
        ("](<", ">)"),
        ("](", ")"),
    ] {
        if !history_missing && prefix.starts_with("](") {
            continue;
        }
        let mut cursor = 0;
        while let Some(offset) = text[cursor..].find(prefix) {
            cursor += offset + prefix.len();
            let rest = &text[cursor..];
            let mut path = if prefix == "[Attached file: " {
                let start = cursor - prefix.len();
                if start != 0 && !text[..start].ends_with('\n') {
                    continue;
                }
                let Some(path) = rest
                    .lines()
                    .next()
                    .and_then(|line| line.strip_suffix(suffix))
                else {
                    continue;
                };
                if let Some((_, trailing)) = path.rsplit_once(']')
                    && let Some((prose, other)) = trailing.split_once('[')
                    && prose.starts_with(char::is_whitespace)
                    && !prose.contains(['/', '\\'])
                    && stored_name(other).is_some()
                {
                    continue;
                }
                path
            } else {
                match rest.split_once(suffix) {
                    Some((path, _)) => path,
                    None if prefix == "\n@" => rest,
                    None => break,
                }
            };
            if path.contains('\n') || (prefix == "](" && path.contains(char::is_whitespace)) {
                continue;
            }
            if prefix == "[Pasted text: " {
                let Some((file, count)) = path.rsplit_once(" (") else {
                    continue;
                };
                if count.parse::<usize>().is_err() {
                    continue;
                }
                path = file;
            }
            if let Some(name) = stored_name(path) {
                text.replace_range(cursor..cursor + path.len() - name.len(), "");
            }
        }
    }
    text
}

pub(crate) struct Message {
    pub text: String,
    pub submission_id: Option<String>,
    #[cfg(target_os = "macos")]
    media: bool,
    pub input: Option<UserInput>,
    pub files: Vec<crate::media::attachments::SentFile>,
    pub revision: Option<isize>,
    #[cfg(target_os = "macos")]
    pub images: Vec<(&'static str, Vec<u8>)>,
    #[cfg(target_os = "macos")]
    exports: Vec<(tempfile::TempDir, PathBuf)>,
}

impl Message {
    pub fn may_have_attachments(text: &str, display: Option<&str>) -> bool {
        display.is_some()
            || text.contains("](")
            || text.contains("[Pasted text:")
            || text.contains("[Attached file:")
            || text.contains("\n@")
    }

    pub fn new(text: String, _media: bool) -> Self {
        Self {
            text,
            submission_id: None,
            #[cfg(target_os = "macos")]
            media: _media,
            input: None,
            files: Vec::new(),
            revision: revision(),
            #[cfg(target_os = "macos")]
            images: Vec::new(),
            #[cfg(target_os = "macos")]
            exports: Vec::new(),
        }
    }

    pub fn prepare_text(&mut self) {
        let text = match &self.input {
            Some(input) => {
                crate::projection::user_lines(&input.content, |_, name| format!("[{name}]"))
            }
            None => std::mem::take(&mut self.text),
        };
        self.text = redact_storage_labels(text, self.input.is_none());
    }

    pub async fn load(
        &mut self,
        config: &dim_client::ConnectionConfig,
        instance: &str,
        session: &str,
        branch: &str,
        sequence: u64,
    ) -> crate::Result<()> {
        use dim_client::{window::DisplayMode, wire::HistoryWindow};
        let mut client = dim_client::Client::connect(config).await?;
        if client.instance_id() != instance {
            return Ok(());
        }
        let (mut before, mut through) = (None, None);
        let (event, preceding) = loop {
            let params = DisplayMode::Legacy.page_params(session, branch, before, through, 128);
            let page: HistoryWindow = client.typed("session.history", params).await?;
            before = page.next(before, through)?;
            through = Some(page.through);
            let mut events = page.events.into_iter().rev();
            if let Some(value) = events.find(|value| value["sequence"] == sequence) {
                break (
                    serde_json::from_value::<AgentEvent>(value)?,
                    events.next().map(serde_json::from_value).transpose()?,
                );
            }
            if before.is_none_or(|first| first <= sequence) {
                return Ok(());
            }
        };
        let refs = ReferencedAttachments::preceding(&event, preceding.as_ref())?;
        let EventKind::InputMessage(mut data) = event.kind else {
            return Ok(());
        };
        if let Some(refs) = refs {
            data.restore_attachment_refs(refs.attachments)?;
        }
        let Some(input) = data.user else {
            return Ok(());
        };
        let shown = crate::projection::user_lines(&input.content, |text, _| text.to_owned());
        if shown != self.text {
            return Ok(());
        }
        self.submission_id = data.submission_id;
        self.input = Some(input);
        #[cfg(target_os = "macos")]
        if self.media && self.revision.is_some() {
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
            .filter(|_| self.media)
            .map(|file| &file.path)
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
