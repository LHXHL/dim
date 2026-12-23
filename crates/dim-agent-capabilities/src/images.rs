use base64::Engine;
use dim_agent_types::{ImageSource, ImageSourceType, ModelProtocol};
use image::{
    AnimationDecoder, DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Rgb,
    RgbImage, codecs::jpeg::JpegEncoder, imageops::FilterType, metadata::Orientation,
};
use sha2::{Digest, Sha256};
use std::io::{BufRead, Cursor, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{fs::OpenOptions, path::Path};

const UNSENDABLE: &str = "[Image omitted: the image cannot be sent to this model.]";

pub const MISSING_STORED_FILE: &str = "[Image omitted: the stored file is missing.]";

const GEMINI_IMAGE_FORMATS: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/heic",
    "image/heif",
];

const XAI_IMAGE_FORMATS: [&str; 2] = ["image/png", "image/jpeg"];

pub(crate) const REQUEST_IMAGE_FORMATS: [&str; 4] =
    ["image/png", "image/jpeg", "image/webp", "image/gif"];

#[derive(Clone, Copy, Default)]
pub struct ImageDestination<'a> {
    pub protocol: Option<ModelProtocol>,
    pub preset: Option<&'a str>,
}

pub fn takes_image_format(
    protocol: Option<ModelProtocol>,
    preset: Option<&str>,
    media_type: &str,
) -> bool {
    match (protocol, preset) {
        (Some(ModelProtocol::Gemini), _) => GEMINI_IMAGE_FORMATS.contains(&media_type),
        (Some(ModelProtocol::Xai | ModelProtocol::XaiResponses), _)
        | (Some(ModelProtocol::OpenaiCompatible), Some("xai")) => {
            XAI_IMAGE_FORMATS.contains(&media_type)
        }
        _ => REQUEST_IMAGE_FORMATS.contains(&media_type),
    }
}

pub fn image_reference(source: &ImageSource) -> Option<String> {
    if source.source_type != ImageSourceType::Base64
        || !REQUEST_IMAGE_FORMATS.contains(&source.media_type.as_str())
    {
        return None;
    }
    let data = source.data.as_deref().filter(|data| !data.is_empty())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    let digest = format!("{:x}", Sha256::digest(bytes));
    Some(format!("img:{}", &digest[..16]))
}

pub fn image_reference_or_placeholder(source: &ImageSource) -> String {
    image_reference(source).unwrap_or_else(|| UNSENDABLE.into())
}

pub(crate) const REQUEST_IMAGE_BYTES: usize = 32 * 1024 * 1024;

pub struct RequestImageBudget {
    count: usize,
    bytes: usize,
    max_count: usize,
    max_bytes: usize,
}

impl RequestImageBudget {
    pub fn new(limits: Option<dim_agent_types::ModelInputLimits>) -> Self {
        let limits = limits.unwrap_or_default();
        Self {
            count: 0,
            bytes: 0,
            max_count: limits.max_images.map_or(usize::MAX, |n| n.get() as usize),
            max_bytes: limits.max_request_bytes.map_or(REQUEST_IMAGE_BYTES, |n| {
                REQUEST_IMAGE_BYTES.min(n.get() as usize)
            }),
        }
    }

    pub fn check_submission(
        mut self,
        files: &[(&str, u64)],
        destination: ImageDestination<'_>,
    ) -> Result<(), crate::host::HostError> {
        for &(media_type, raw_bytes) in files {
            if raw_bytes > 0
                && takes_image_format(destination.protocol, destination.preset, media_type)
            {
                self.include(base64_len(raw_bytes) as usize)?;
            }
        }
        Ok(())
    }

    pub fn include(&mut self, encoded: usize) -> Result<(), crate::host::HostError> {
        use crate::host::{HostError, HostErrorKind};
        if self.count == self.max_count {
            return Err(HostError::classified(
                HostErrorKind::InvalidRequest,
                format!(
                    "The model accepts at most {} images per request. Send fewer images at a time.",
                    self.max_count
                ),
            ));
        }
        if encoded > self.max_bytes - self.bytes {
            return Err(HostError::classified(
                HostErrorKind::InvalidRequest,
                format!(
                    "Model request images exceed the {}-byte encoded limit. Send fewer or smaller images at a time.",
                    self.max_bytes
                ),
            ));
        }
        self.bytes += encoded;
        self.count += 1;
        Ok(())
    }
}

pub const MAX_EDGE: u32 = 2048;
pub const MAX_BASE64_BYTES: u64 = 5_000_000;
pub const MAX_PIXELS: u64 = 100_000_000;
pub const MAX_DECODE_BYTES: u64 = MAX_PIXELS * 8;
const JPEG_QUALITY: u8 = 85;
const SNIFF_BYTES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    WebP,
    Gif,
    Tiff,
}

impl ImageKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
            Self::Gif => "GIF",
            Self::Tiff => "TIFF",
        }
    }

    pub fn media_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::WebP => "image/webp",
            Self::Gif => "image/gif",
            Self::Tiff => "image/tiff",
        }
    }

    fn format(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::WebP => ImageFormat::WebP,
            Self::Gif => ImageFormat::Gif,
            Self::Tiff => ImageFormat::Tiff,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

impl ImageSize {
    pub fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniffed {
    Image(ImageKind),
    Unsupported(&'static str),
}

pub fn sniff(bytes: &[u8]) -> Option<Sniffed> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(Sniffed::Image(ImageKind::Png));
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return Some(Sniffed::Image(ImageKind::Jpeg));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(Sniffed::Image(ImageKind::Gif));
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(Sniffed::Image(ImageKind::WebP));
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some(match &bytes[8..12] {
            b"avif" | b"avis" => Sniffed::Unsupported("AVIF"),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs" => {
                Sniffed::Unsupported("HEIC/HEIF")
            }
            b"mif1" | b"msf1" => Sniffed::Unsupported("HEIF/AVIF"),
            _ => return None,
        });
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaledImage {
    pub bytes: Vec<u8>,
    pub media_type: &'static str,
    pub kind: ImageKind,
    pub original: ImageSize,
    pub sent: ImageSize,
    pub scaled: bool,
    pub animated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageRefusal {
    NotAnImage,
    UnsupportedFormat(&'static str),
    TooManyPixels(ImageSize),
    Invalid { kind: ImageKind, reason: String },
}

pub fn scale_image<R: BufRead + Seek>(mut source: R) -> Result<ScaledImage, ImageRefusal> {
    let kind = match sniffed(&mut source)? {
        Some(Sniffed::Image(kind)) => kind,
        Some(Sniffed::Unsupported(name)) => return Err(ImageRefusal::UnsupportedFormat(name)),
        None => return Err(ImageRefusal::NotAnImage),
    };
    match kind {
        ImageKind::Gif => {
            rewind(&mut source, kind)?;
            let (stored, _) = read_header(&mut source, kind)?;
            rewind(&mut source, kind)?;
            let (image, animated) = {
                let mut decoder = image::codecs::gif::GifDecoder::new(&mut source)
                    .map_err(|error| invalid(kind, error))?;
                decoder
                    .set_limits(decode_limits())
                    .map_err(|error| decode_refusal(kind, stored, error))?;
                first_frame(kind, stored, decoder.into_frames())?
            };
            if let Some(image) = unchanged(
                &mut source,
                kind,
                stored,
                Orientation::NoTransforms,
                animated,
            )? {
                return Ok(image);
            }
            reencoded(kind, stored, Orientation::NoTransforms, image, animated)
        }
        ImageKind::WebP => {
            rewind(&mut source, kind)?;
            check_webp_metadata(&mut source, kind)?;
            rewind(&mut source, kind)?;
            let decoder = image::codecs::webp::WebPDecoder::new(&mut source)
                .map_err(|error| invalid(kind, error))?;
            let stored = size(decoder.dimensions());
            guard(stored)?;
            let mut decoder = decoder;
            let orientation = decoder
                .orientation()
                .map_err(|error| decode_refusal(kind, stored, error))?;
            if decoder.has_animation() {
                let (image, animated) = first_frame(kind, stored, decoder.into_frames())?;
                return reencoded(kind, stored, orientation, image, animated);
            }
            drop(decoder);
            if let Some(image) = unchanged(&mut source, kind, stored, orientation, false)? {
                return Ok(image);
            }
            rewind(&mut source, kind)?;
            let decoder = image::codecs::webp::WebPDecoder::new(&mut source)
                .map_err(|error| invalid(kind, error))?;
            let image = DynamicImage::from_decoder(decoder)
                .map_err(|error| decode_refusal(kind, stored, error))?;
            reencoded(kind, stored, orientation, image, false)
        }
        _ => {
            rewind(&mut source, kind)?;
            let (stored, orientation) = read_header(&mut source, kind)?;
            if let Some(image) = unchanged(&mut source, kind, stored, orientation, false)? {
                return Ok(image);
            }
            rewind(&mut source, kind)?;
            let mut reader = ImageReader::with_format(&mut source, kind.format());
            reader.limits(decode_limits());
            let decoder = reader
                .into_decoder()
                .map_err(|error| decode_refusal(kind, stored, error))?;
            let image = DynamicImage::from_decoder(decoder)
                .map_err(|error| decode_refusal(kind, stored, error))?;
            reencoded(kind, stored, orientation, image, false)
        }
    }
}

pub fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits
}

pub fn decode_refusal(
    kind: ImageKind,
    stored: ImageSize,
    error: image::ImageError,
) -> ImageRefusal {
    if matches!(
        &error,
        image::ImageError::Limits(limit)
            if limit.kind() == image::error::LimitErrorKind::InsufficientMemory
    ) {
        return ImageRefusal::TooManyPixels(stored);
    }
    invalid(kind, error)
}

pub fn scale_pixels(image: DynamicImage) -> Result<ScaledImage, ImageRefusal> {
    let stored = size(image.dimensions());
    guard(stored)?;
    reencoded(
        ImageKind::Png,
        stored,
        Orientation::NoTransforms,
        image,
        false,
    )
}

fn sniffed<R: BufRead + Seek>(source: &mut R) -> Result<Option<Sniffed>, ImageRefusal> {
    let mut prefix = [0u8; SNIFF_BYTES];
    let mut filled = 0;
    while filled < prefix.len() {
        match source.read(&mut prefix[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(None),
        }
    }
    Ok(sniff(&prefix[..filled]))
}

fn read_header<R: BufRead + Seek>(
    source: &mut R,
    kind: ImageKind,
) -> Result<(ImageSize, Orientation), ImageRefusal> {
    let (stored, orientation) = {
        let mut reader = ImageReader::with_format(&mut *source, kind.format());
        reader.limits(decode_limits());
        let mut decoder = reader
            .into_decoder()
            .map_err(|error| invalid(kind, error))?;
        let stored = size(decoder.dimensions());
        let orientation = decoder
            .orientation()
            .map_err(|error| decode_refusal(kind, stored, error))?;
        (stored, orientation)
    };
    guard(stored)?;
    Ok((stored, orientation))
}

fn check_webp_metadata<R: BufRead + Seek>(
    source: &mut R,
    kind: ImageKind,
) -> Result<(), ImageRefusal> {
    let length = source
        .seek(SeekFrom::End(0))
        .map_err(|error| invalid(kind, error))?;
    let mut position = 12u64;
    loop {
        if position + 8 > length {
            return Ok(());
        }
        source
            .seek(SeekFrom::Start(position))
            .map_err(|error| invalid(kind, error))?;
        let mut chunk = [0u8; 8];
        source
            .read_exact(&mut chunk)
            .map_err(|error| invalid(kind, error))?;
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        if &chunk[..4] == b"EXIF" && (size > MAX_DECODE_BYTES || position + 8 + size > length) {
            return Err(ImageRefusal::Invalid {
                kind,
                reason: "the EXIF metadata is larger than the memory bound or the file".into(),
            });
        }
        if position == 12 && &chunk[..4] != b"VP8X" {
            return Ok(());
        }
        position += 8 + size + (size & 1);
    }
}

fn first_frame(
    kind: ImageKind,
    stored: ImageSize,
    mut frames: image::Frames<'_>,
) -> Result<(DynamicImage, bool), ImageRefusal> {
    let first = frames
        .next()
        .ok_or_else(|| ImageRefusal::Invalid {
            kind,
            reason: "the animation has no frames".into(),
        })?
        .map_err(|error| decode_refusal(kind, stored, error))?;
    let animated = frames.next().is_some();
    Ok((DynamicImage::ImageRgba8(first.into_buffer()), animated))
}

fn unchanged<R: BufRead + Seek>(
    source: &mut R,
    kind: ImageKind,
    stored: ImageSize,
    orientation: Orientation,
    animated: bool,
) -> Result<Option<ScaledImage>, ImageRefusal> {
    let length = source
        .seek(SeekFrom::End(0))
        .map_err(|error| invalid(kind, error))?;
    let fits = !animated
        && orientation == Orientation::NoTransforms
        && stored.width <= MAX_EDGE
        && stored.height <= MAX_EDGE
        && fits_base64(length);
    if !fits {
        return Ok(None);
    }
    rewind(source, kind)?;
    let mut bytes = Vec::new();
    (&mut *source)
        .take(length + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| invalid(kind, error))?;
    if bytes.len() as u64 > length {
        return Ok(None);
    }
    Ok(Some(ScaledImage {
        bytes,
        media_type: kind.media_type(),
        kind,
        original: stored,
        sent: stored,
        scaled: false,
        animated,
    }))
}

fn reencoded(
    kind: ImageKind,
    stored: ImageSize,
    orientation: Orientation,
    mut image: DynamicImage,
    animated: bool,
) -> Result<ScaledImage, ImageRefusal> {
    if orientation != Orientation::NoTransforms {
        image.apply_orientation(orientation);
    }
    let (bytes, media_type, sent) = encode(&image, kind)?;
    Ok(ScaledImage {
        bytes,
        media_type,
        kind,
        original: oriented(stored, orientation),
        sent,
        scaled: true,
        animated,
    })
}

fn oriented(stored: ImageSize, orientation: Orientation) -> ImageSize {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => ImageSize {
            width: stored.height,
            height: stored.width,
        },
        _ => stored,
    }
}

pub fn base64_len(raw: u64) -> u64 {
    raw.div_ceil(3) * 4
}

fn fits_base64(raw_bytes: u64) -> bool {
    base64_len(raw_bytes) <= MAX_BASE64_BYTES
}

fn rewind<R: Seek>(source: &mut R, kind: ImageKind) -> Result<(), ImageRefusal> {
    source
        .seek(SeekFrom::Start(0))
        .map(|_| ())
        .map_err(|error| invalid(kind, error))
}

fn encode(
    image: &DynamicImage,
    kind: ImageKind,
) -> Result<(Vec<u8>, &'static str, ImageSize), ImageRefusal> {
    let mut fitted = fit(image);
    if kind == ImageKind::Png {
        let encoded = png(&fitted).map_err(|error| invalid(kind, error))?;
        if fits_base64(encoded.len() as u64) {
            return Ok((encoded, "image/png", size(fitted.dimensions())));
        }
    }
    loop {
        let encoded = jpeg(&fitted)?;
        if fits_base64(encoded.len() as u64) {
            return Ok((encoded, "image/jpeg", size(fitted.dimensions())));
        }
        let (width, height) = fitted.dimensions();
        let next = ((width * 7 / 8).max(1), (height * 7 / 8).max(1));
        if next == (width, height) {
            return Err(ImageRefusal::Invalid {
                kind,
                reason: "the image cannot be encoded within the byte limit".into(),
            });
        }
        fitted = fitted.resize_exact(next.0, next.1, FilterType::Lanczos3);
    }
}

fn fit(image: &DynamicImage) -> DynamicImage {
    if image.width() <= MAX_EDGE && image.height() <= MAX_EDGE {
        return image.clone();
    }
    image.resize(MAX_EDGE, MAX_EDGE, FilterType::Lanczos3)
}

fn png(image: &DynamicImage) -> image::ImageResult<Vec<u8>> {
    let mut encoded = Cursor::new(Vec::new());
    image.write_to(&mut encoded, ImageFormat::Png)?;
    Ok(encoded.into_inner())
}

fn jpeg(image: &DynamicImage) -> Result<Vec<u8>, ImageRefusal> {
    let mut encoded = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut encoded, JPEG_QUALITY);
    encoder
        .encode_image(&flattened(image))
        .map_err(|error| invalid(ImageKind::Jpeg, error))?;
    Ok(encoded)
}

fn flattened(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (out, pixel) in rgb.pixels_mut().zip(rgba.pixels()) {
        let alpha = u32::from(pixel[3]);
        let mix = |channel: u8| ((u32::from(channel) * alpha + 255 * (255 - alpha)) / 255) as u8;
        *out = Rgb([mix(pixel[0]), mix(pixel[1]), mix(pixel[2])]);
    }
    rgb
}

fn guard(stored: ImageSize) -> Result<(), ImageRefusal> {
    if stored.pixels() > MAX_PIXELS {
        return Err(ImageRefusal::TooManyPixels(stored));
    }
    Ok(())
}

fn size((width, height): (u32, u32)) -> ImageSize {
    ImageSize { width, height }
}

fn invalid(kind: ImageKind, error: impl std::fmt::Display) -> ImageRefusal {
    ImageRefusal::Invalid {
        kind,
        reason: error.to_string(),
    }
}

pub fn is_image(path: &Path) -> bool {
    if image_extension(path) {
        return true;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let Ok(file) = options.open(path) else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut bytes = Vec::new();
    file.take(32).read_to_end(&mut bytes).is_ok() && image_header(&bytes)
}

pub fn image_header(bytes: &[u8]) -> bool {
    matches!(
        image::guess_format(bytes),
        Ok(image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif)
    )
}

pub fn image_extension(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        image::ImageFormat::from_extension(extension).is_some()
            || extension
                .to_str()
                .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "svg" | "heic" | "heif"))
    })
}
