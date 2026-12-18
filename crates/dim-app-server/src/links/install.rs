use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

pub const DEFAULT_RELEASE_HOST_BASE: &str =
    "https://github.com/arcships/rutis-network/releases/download";
pub const RELEASE_BASE_URL_ENV: &str = "DIM_LINK_RELEASE_BASE_URL";

const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_REDIRECTS: usize = 5;
const MAX_CHECKSUMS_BYTES: usize = 256 * 1024;
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_BINARY_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfficialLinkPlugin {
    pub kind: &'static str,
    pub binary: &'static str,
    pub version: &'static str,
    pub release_path: &'static str,
    pub plugins: &'static [&'static str],
}

pub const OFFICIAL_LINK_PLUGINS: &[OfficialLinkPlugin] = &[
    OfficialLinkPlugin {
        kind: "websocket",
        binary: "link-websocket",
        version: "v0.3.0",
        release_path: "link/websocket/v0.3.0",
        plugins: &["go:link-websocket-dial", "go:link-websocket-listen"],
    },
    OfficialLinkPlugin {
        kind: "ssh",
        binary: "link-ssh",
        version: "v0.2.1",
        release_path: "link/ssh/v0.2.1",
        plugins: &[
            "go:link-ssh-dial",
            "go:link-ssh-listen",
            "go:link-ssh-signer",
            "go:link-ssh-tunnel",
        ],
    },
    OfficialLinkPlugin {
        kind: "tailscale",
        binary: "link-tailscale",
        version: "v0.3.0",
        release_path: "link/tailscale/v0.3.0",
        plugins: &["go:link-tailscale"],
    },
    OfficialLinkPlugin {
        kind: "tcp",
        binary: "link-tcp",
        version: "v0.3.0",
        release_path: "link/tcp/v0.3.0",
        plugins: &[
            "go:link-tcp-dial",
            "go:link-tcp-listen",
            "go:link-tcp-attach",
        ],
    },
    OfficialLinkPlugin {
        kind: "grpc",
        binary: "link-grpc",
        version: "v0.4.0",
        release_path: "link/grpc/v0.4.0",
        plugins: &["go:link-grpc-dial", "go:link-grpc-listen"],
    },
    OfficialLinkPlugin {
        kind: "cloudflared",
        binary: "link-cloudflared",
        version: "v0.2.1",
        release_path: "link/cloudflared/v0.2.1",
        plugins: &["go:link-cloudflared-dial", "go:link-cloudflared-listen"],
    },
    OfficialLinkPlugin {
        kind: "quic",
        binary: "link-quic",
        version: "v0.1.0",
        release_path: "link/quic/v0.1.0",
        plugins: &["go:link-quic-dial", "go:link-quic-listen"],
    },
    OfficialLinkPlugin {
        kind: "libp2p",
        binary: "link-libp2p",
        version: "v0.2.1",
        release_path: "link/libp2p/v0.2.1",
        plugins: &["go:link-libp2p-dial", "go:link-libp2p-listen"],
    },
    OfficialLinkPlugin {
        kind: "webrtc",
        binary: "link-webrtc",
        version: "v0.2.1",
        release_path: "link/webrtc/v0.2.1",
        plugins: &["go:link-webrtc-dial", "go:link-webrtc-listen"],
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableLinkPluginEntry {
    pub kind: String,
    pub binary: String,
    pub version: String,
    pub plugins: Vec<String>,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkInstallReply {
    pub kind: String,
    pub binary: String,
    pub version: String,
    pub binary_path: String,
    pub already_installed: bool,
}

#[derive(Clone, Copy, Debug)]
struct HostArchiveSpec {
    goos: &'static str,
    goarch: &'static str,
    archive_ext: &'static str,
    binary_suffix: &'static str,
}

fn current_host_archive_spec() -> Result<HostArchiveSpec, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok(HostArchiveSpec {
            goos: "darwin",
            goarch: "arm64",
            archive_ext: "tar.gz",
            binary_suffix: "",
        }),
        ("macos", "x86_64") => Ok(HostArchiveSpec {
            goos: "darwin",
            goarch: "amd64",
            archive_ext: "tar.gz",
            binary_suffix: "",
        }),
        ("linux", "aarch64") => Ok(HostArchiveSpec {
            goos: "linux",
            goarch: "arm64",
            archive_ext: "tar.gz",
            binary_suffix: "",
        }),
        ("linux", "x86_64") => Ok(HostArchiveSpec {
            goos: "linux",
            goarch: "amd64",
            archive_ext: "tar.gz",
            binary_suffix: "",
        }),
        ("windows", "x86_64") => Ok(HostArchiveSpec {
            goos: "windows",
            goarch: "amd64",
            archive_ext: "zip",
            binary_suffix: ".exe",
        }),
        (os, arch) => Err(format!(
            "prebuilt rutis-network Go link plugins are unavailable for {os}/{arch}"
        )),
    }
}

pub fn binary_filename(plugin: &OfficialLinkPlugin) -> String {
    format!("{}{}", plugin.binary, std::env::consts::EXE_SUFFIX)
}

pub fn lookup_official_plugin(spec: &str) -> Option<&'static OfficialLinkPlugin> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    for entry in OFFICIAL_LINK_PLUGINS {
        if entry.plugins.iter().any(|plugin| *plugin == lowered) {
            return Some(entry);
        }
    }
    let bare = lowered.strip_prefix("go:").unwrap_or(&lowered);
    let kind_part = bare.strip_prefix("link-").unwrap_or(bare);
    OFFICIAL_LINK_PLUGINS.iter().find(|entry| {
        kind_part == entry.kind
            || kind_part
                .strip_prefix(entry.kind)
                .is_some_and(|rest| rest.starts_with('-'))
    })
}

pub fn find_installed_binary(dirs: &[PathBuf], plugin: &OfficialLinkPlugin) -> Option<PathBuf> {
    let filename = binary_filename(plugin);
    for dir in dirs {
        let candidate = dir.join(&filename);
        if let Ok(meta) = std::fs::metadata(&candidate)
            && meta.is_file()
            && meta.len() > 0
        {
            return Some(candidate);
        }
    }
    None
}

pub fn available_plugins(dirs: &[PathBuf]) -> Vec<AvailableLinkPluginEntry> {
    OFFICIAL_LINK_PLUGINS
        .iter()
        .map(|entry| {
            let installed_path = find_installed_binary(dirs, entry);
            AvailableLinkPluginEntry {
                kind: entry.kind.to_owned(),
                binary: entry.binary.to_owned(),
                version: entry.version.to_owned(),
                plugins: entry
                    .plugins
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect(),
                installed: installed_path.is_some(),
                binary_path: installed_path.map(|path| path.to_string_lossy().into_owned()),
            }
        })
        .collect()
}

pub fn archive_filename_for_current_host(plugin: &OfficialLinkPlugin) -> Result<String, String> {
    let spec = current_host_archive_spec()?;
    Ok(format!(
        "{}-{}-{}-{}.{}",
        plugin.binary, plugin.version, spec.goos, spec.goarch, spec.archive_ext
    ))
}

fn is_allowed_release_url(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if url.query().is_some() || url.fragment().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(
            url.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        ),
        _ => false,
    }
}

fn resolve_release_base_url(
    plugin: &OfficialLinkPlugin,
    override_url: Option<&str>,
) -> Result<Url, String> {
    let raw = match override_url.map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => url.to_owned(),
        None => match std::env::var(RELEASE_BASE_URL_ENV)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            Some(url) => url,
            None => format!("{DEFAULT_RELEASE_HOST_BASE}/{}", plugin.release_path),
        },
    };
    let parsed =
        Url::parse(&raw).map_err(|error| format!("invalid releaseUrl {raw:?}: {error}"))?;
    if !is_allowed_release_url(&parsed) {
        return Err(format!(
            "releaseUrl must be an HTTPS URL (or loopback HTTP for local mirrors): {raw}"
        ));
    }
    Ok(parsed)
}

pub async fn install_official_plugin(
    install_dir: &Path,
    search_dirs: &[PathBuf],
    plugin: &OfficialLinkPlugin,
    release_url: Option<&str>,
) -> Result<LinkInstallReply, String> {
    if let Some(existing) = find_installed_binary(search_dirs, plugin) {
        return Ok(LinkInstallReply {
            kind: plugin.kind.to_owned(),
            binary: plugin.binary.to_owned(),
            version: plugin.version.to_owned(),
            binary_path: existing.to_string_lossy().into_owned(),
            already_installed: true,
        });
    }

    let spec = current_host_archive_spec()?;
    let release_base = resolve_release_base_url(plugin, release_url)?;
    let archive_name = format!(
        "{}-{}-{}-{}.{}",
        plugin.binary, plugin.version, spec.goos, spec.goarch, spec.archive_ext
    );
    let expected_entry = format!("plugins/go/{}{}", plugin.binary, spec.binary_suffix);
    let destination = install_dir.join(format!("{}{}", plugin.binary, spec.binary_suffix));

    let client = reqwest::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if !is_allowed_release_url(attempt.url()) {
                return attempt.error("refusing disallowed redirect target");
            }
            if let Some(prev) = attempt.previous().last()
                && prev.scheme() == "https"
                && attempt.url().scheme() != "https"
            {
                return attempt.error("refusing HTTPS downgrade on redirect");
            }
            attempt.follow()
        }))
        .build()
        .map_err(|error| format!("failed to build HTTP client: {error}"))?;

    let base = release_base.as_str().trim_end_matches('/');
    let checksums_url = format!("{base}/SHA256SUMS");
    let archive_url = format!("{base}/{archive_name}");

    let checksums_bytes =
        fetch_bounded(&client, &checksums_url, MAX_CHECKSUMS_BYTES, "SHA256SUMS").await?;
    let checksums_text = String::from_utf8(checksums_bytes)
        .map_err(|error| format!("SHA256SUMS is not valid UTF-8: {error}"))?;
    let expected_sha256 = find_sha256_entry(&checksums_text, &archive_name)
        .ok_or_else(|| format!("SHA256SUMS does not list `{archive_name}`"))?;

    let archive_bytes =
        fetch_bounded(&client, &archive_url, MAX_ARCHIVE_BYTES, &archive_name).await?;
    let actual_sha256 = sha256_hex(&archive_bytes);
    if actual_sha256 != expected_sha256 {
        return Err(format!(
            "SHA-256 mismatch for `{archive_name}`: expected {expected_sha256}, got {actual_sha256}"
        ));
    }

    let is_zip = spec.archive_ext == "zip";
    let destination_path = destination.clone();
    tokio::task::spawn_blocking(move || {
        extract_and_persist_binary(&archive_bytes, &expected_entry, is_zip, &destination_path)
    })
    .await
    .map_err(|error| format!("plugin extraction task failed: {error}"))??;

    Ok(LinkInstallReply {
        kind: plugin.kind.to_owned(),
        binary: plugin.binary.to_owned(),
        version: plugin.version.to_owned(),
        binary_path: destination.to_string_lossy().into_owned(),
        already_installed: false,
    })
}

async fn fetch_bounded(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("failed to download {label}: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "download {label} returned HTTP {}",
            response.status()
        ));
    }
    if let Some(content_length) = response.content_length()
        && content_length > max_bytes as u64
    {
        return Err(format!("{label} exceeds {max_bytes}-byte limit"));
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("failed reading {label}: {error}"))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("{label} exceeds {max_bytes}-byte limit"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn find_sha256_entry(checksums: &str, filename: &str) -> Option<String> {
    for line in checksums.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(digest) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        let normalized = name.strip_prefix('*').unwrap_or(name);
        if normalized == filename
            && digest.len() == 64
            && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn extract_from_tar_gz(archive_bytes: &[u8], expected_entry: &str) -> Result<Vec<u8>, String> {
    let decoder = GzDecoder::new(archive_bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| format!("invalid link plugin archive: {error}"))?;
    for entry_result in entries {
        let entry =
            entry_result.map_err(|error| format!("invalid link plugin archive entry: {error}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|error| format!("invalid archive entry path: {error}"))?;
        let normalized = path
            .to_string_lossy()
            .trim_start_matches("./")
            .replace('\\', "/");
        if normalized == expected_entry {
            let mut limited = entry.take((MAX_BINARY_BYTES as u64) + 1);
            let mut buf = Vec::new();
            limited
                .read_to_end(&mut buf)
                .map_err(|error| format!("failed extracting `{expected_entry}`: {error}"))?;
            if buf.len() > MAX_BINARY_BYTES {
                return Err(format!(
                    "`{expected_entry}` exceeds {MAX_BINARY_BYTES}-byte limit"
                ));
            }
            if buf.is_empty() {
                return Err(format!("`{expected_entry}` is empty"));
            }
            return Ok(buf);
        }
    }
    Err(format!(
        "archive is missing regular file `{expected_entry}`"
    ))
}

fn extract_from_zip(archive_bytes: &[u8], expected_entry: &str) -> Result<Vec<u8>, String> {
    let cursor = std::io::Cursor::new(archive_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|error| format!("invalid link plugin zip archive: {error}"))?;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("invalid link plugin zip entry: {error}"))?;
        if !entry.is_file() {
            continue;
        }
        let name = entry
            .name()
            .map_err(|error| format!("invalid link plugin zip entry name: {error}"))?;
        let normalized = name.trim_start_matches("./").replace('\\', "/");
        if normalized == expected_entry {
            let mut limited = entry.take((MAX_BINARY_BYTES as u64) + 1);
            let mut buf = Vec::new();
            limited
                .read_to_end(&mut buf)
                .map_err(|error| format!("failed extracting `{expected_entry}`: {error}"))?;
            if buf.len() > MAX_BINARY_BYTES {
                return Err(format!(
                    "`{expected_entry}` exceeds {MAX_BINARY_BYTES}-byte limit"
                ));
            }
            if buf.is_empty() {
                return Err(format!("`{expected_entry}` is empty"));
            }
            return Ok(buf);
        }
    }
    Err(format!(
        "archive is missing regular file `{expected_entry}`"
    ))
}

fn extract_and_persist_binary(
    archive_bytes: &[u8],
    expected_entry: &str,
    is_zip: bool,
    destination: &Path,
) -> Result<(), String> {
    let bytes = if is_zip {
        extract_from_zip(archive_bytes, expected_entry)?
    } else {
        extract_from_tar_gz(archive_bytes, expected_entry)?
    };

    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "failed creating Go plugin directory {}: {error}",
                parent.display()
            )
        })?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(destination)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to overwrite symlink {}",
            destination.display()
        ));
    }

    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("link-plugin");
    let temp = destination.with_file_name(format!(".{file_name}.tmp.{}", Uuid::new_v4()));
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&temp, destination)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "failed installing link plugin at {}: {error}",
            destination.display()
        ));
    }
    Ok(())
}
