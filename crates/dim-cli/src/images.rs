use crate::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
pub use dim_agent_capabilities::file_storage::images::is_image;
use dim_agent_capabilities::file_storage::images::{
    ImageRefusal, ImageSize, MAX_PIXELS, image_extension, image_header,
};
use dim_agent_types::{ContentBlock, ImageSource, ImageSourceType};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq)]
pub struct Attached {
    pub source: ImageSource,
    pub original: ImageSize,
    pub sent: ImageSize,
    pub source_media_type: Option<&'static str>,
    pub scaled: bool,
    pub animated: bool,
}

impl Attached {
    fn new(
        image: dim_agent_capabilities::file_storage::images::ScaledImage,
        source_media_type: Option<&'static str>,
    ) -> Self {
        Self {
            source: ImageSource {
                file_id: None,
                source_type: ImageSourceType::Base64,
                media_type: image.media_type.into(),
                data: Some(STANDARD.encode(&image.bytes)),
                url: None,
            },
            original: image.original,
            sent: image.sent,
            source_media_type,
            scaled: image.scaled,
            animated: image.animated,
        }
    }

    pub fn block(&self) -> ContentBlock {
        ContentBlock::Image {
            source: self.source.clone(),
        }
    }

    pub fn sizes(&self) -> String {
        format!(
            "{}×{} → {}×{}",
            self.original.width, self.original.height, self.sent.width, self.sent.height
        )
    }

    pub fn media_types(&self) -> Option<String> {
        let source = self.source_media_type?;
        (source != self.source.media_type).then(|| format!("{source} → {}", self.source.media_type))
    }

    pub fn resized(&self) -> bool {
        self.original != self.sent
    }

    pub fn differs(&self) -> bool {
        self.scaled && self.source_media_type.is_some()
    }

    pub fn reencoded(&self) -> bool {
        self.differs() && !self.resized() && !self.animated && self.media_types().is_none()
    }
}

pub enum Item {
    Image(Attached),
    Text(String),
}

pub struct Loaded {
    pub images: Vec<Attached>,
    pub notes: Vec<String>,
}

pub fn load(paths: &[PathBuf]) -> Result<Loaded> {
    let mut loaded = Loaded {
        images: Vec::new(),
        notes: Vec::new(),
    };
    if paths.len() > 20 {
        return Err("At most 20 images are allowed per submission".into());
    }
    for path in paths {
        let item =
            file(path).map_err(|error| format!("Cannot use image {}: {error}", path.display()))?;
        let Item::Image(image) = item else {
            return Err(format!(
                "Cannot use image {}: Expected PNG, JPEG, WebP or GIF image data",
                path.display()
            )
            .into());
        };
        if let Some(note) = scaled_note(path, &image) {
            loaded.notes.push(note);
        }
        loaded.images.push(image);
    }
    Ok(loaded)
}

pub fn file(path: &Path) -> Result<Item> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err("Expected a local ordinary file".into());
    }
    let mut bytes = Vec::new();
    (&mut file).take(32).read_to_end(&mut bytes)?;
    if !image_header(&bytes) && !image_extension(path) {
        return Ok(Item::Text(
            path.to_str().ok_or("File paths must be UTF-8")?.into(),
        ));
    }
    file.seek(SeekFrom::Start(0))?;
    scale(BufReader::new(file)).map(Item::Image)
}

pub fn from_bytes(bytes: Vec<u8>) -> Result<Attached> {
    scale(std::io::Cursor::new(bytes))
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub fn from_pixels(image: image::DynamicImage) -> Result<Attached> {
    let image =
        dim_agent_capabilities::file_storage::images::scale_pixels(image).map_err(refusal)?;
    attach(image, None)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn guard((width, height): (u32, u32)) -> Result<()> {
    let size = ImageSize { width, height };
    if size.pixels() > MAX_PIXELS {
        return Err(refusal(ImageRefusal::TooManyPixels(size)));
    }
    Ok(())
}

pub fn refusal(error: ImageRefusal) -> crate::Error {
    match error {
        ImageRefusal::NotAnImage => "Expected PNG, JPEG, WebP or GIF image data".into(),
        ImageRefusal::UnsupportedFormat(name) => format!("{name} images are not supported").into(),
        ImageRefusal::TooManyPixels(size) => format!(
            "Image is {}×{} px; images above {} megapixels are refused",
            size.width,
            size.height,
            MAX_PIXELS / 1_000_000
        )
        .into(),
        ImageRefusal::Invalid { kind, reason } => {
            format!("Invalid or truncated {} image: {reason}", kind.name()).into()
        }
        ImageRefusal::Cancelled => "Image processing was cancelled".into(),
    }
}

pub fn marker(index: usize, details: &str) -> String {
    format!("[Image #{index}{details}]")
}

fn scaled_note(path: &Path, image: &Attached) -> Option<String> {
    let name = path.file_name().unwrap_or(path.as_os_str());
    if image.resized() {
        let mut note = format!(
            "Scaled {} from {}×{} to {}×{} px ({})",
            name.to_string_lossy(),
            image.original.width,
            image.original.height,
            image.sent.width,
            image.sent.height,
            image.source.media_type
        );
        if image.animated {
            note.push_str("; only the first frame is sent");
        }
        return Some(note);
    }
    if image.animated {
        return Some(format!(
            "Only the first frame of {} is sent ({})",
            name.to_string_lossy(),
            image.source.media_type
        ));
    }
    if image.differs() {
        return Some(format!(
            "Re-encoded {} as {} ({}×{} px)",
            name.to_string_lossy(),
            image.source.media_type,
            image.sent.width,
            image.sent.height
        ));
    }
    None
}

fn scale<R: BufRead + Seek>(source: R) -> Result<Attached> {
    let image =
        dim_agent_capabilities::file_storage::images::scale_image(source).map_err(refusal)?;
    let source_media_type = image.kind.media_type();
    attach(image, Some(source_media_type))
}

fn attach(
    image: dim_agent_capabilities::file_storage::images::ScaledImage,
    source_media_type: Option<&'static str>,
) -> Result<Attached> {
    if image.original.width == 0 || image.original.height == 0 {
        return Err(refusal(ImageRefusal::Invalid {
            kind: image.kind,
            reason: "the image dimensions are zero".into(),
        }));
    }
    Ok(Attached::new(image, source_media_type))
}

pub async fn import(
    client: &mut crate::client::Client,
    session: &str,
    blocks: &mut [ContentBlock],
    remote: bool,
) -> crate::Result<()> {
    for block in blocks {
        let ContentBlock::Image { source } = block else {
            continue;
        };
        if source.source_type != ImageSourceType::Base64 {
            continue;
        }
        let bytes = STANDARD.decode(source.data.as_deref().ok_or("Image data is missing")?)?;
        if remote {
            let stored = client
                .upload_session_file(
                    dim_agent_types::native_files::Header {
                        session_id: session.into(),
                        name: "image".into(),
                        byte_length: bytes.len() as u64,
                        image: true,
                    },
                    bytes.as_slice(),
                )
                .await?;
            *source = stored.image.ok_or("Target did not return an image")?;
            continue;
        }
        let mut file = tempfile::NamedTempFile::new()?;
        std::io::Write::write_all(&mut file, &bytes)?;
        #[derive(serde::Deserialize)]
        struct Imported {
            image: ImageSource,
        }
        let imported: Imported = client
            .typed(
                "attachment.import",
                serde_json::json!({"sessionId":session,"path":file.path(),"image":true}),
            )
            .await?;
        *source = imported.image;
    }
    Ok(())
}
