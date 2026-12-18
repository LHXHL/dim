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
pub struct OfficialLinkChecksums {
    pub linux_amd64: &'static str,
    pub linux_arm64: &'static str,
    pub darwin_amd64: &'static str,
    pub darwin_arm64: &'static str,
    pub windows_amd64: &'static str,
}

impl OfficialLinkChecksums {
    fn for_host(&self, goos: &str, goarch: &str) -> Option<&'static str> {
        match (goos, goarch) {
            ("linux", "amd64") => Some(self.linux_amd64),
            ("linux", "arm64") => Some(self.linux_arm64),
            ("darwin", "amd64") => Some(self.darwin_amd64),
            ("darwin", "arm64") => Some(self.darwin_arm64),
            ("windows", "amd64") => Some(self.windows_amd64),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfficialLinkPlugin {
    pub kind: &'static str,
    pub binary: &'static str,
    pub version: &'static str,
    pub release_path: &'static str,
    pub plugins: &'static [&'static str],
    pub checksums: OfficialLinkChecksums,
}

pub const OFFICIAL_LINK_PLUGINS: &[OfficialLinkPlugin] = &[
    OfficialLinkPlugin {
        kind: "websocket",
        binary: "link-websocket",
        version: "v0.3.0",
        release_path: "link/websocket/v0.3.0",
        plugins: &["go:link-websocket-dial", "go:link-websocket-listen"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "aea12edb2cd7dc3af61812315596d2859d56ab166388cd276bb4b95dcdb196cf",
            linux_arm64: "7ef609f9f261d93031e9fdaeb97b61fc677bbf69ce5532aa2b33310f2393e6a5",
            darwin_amd64: "85a092f580e30a5bbadd9ab65c030b9e2661ec280823d2235f513e9223c72a8b",
            darwin_arm64: "b76ca9bf19301c5fec1cdcd83cc26002bb7e50a8a3ef28ddedee2d71589afa6c",
            windows_amd64: "279b1e14d60bd367e27c16e7ed38b0672c869b4cbe6b696bd83709c53009f770",
        },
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
        checksums: OfficialLinkChecksums {
            linux_amd64: "340991aa2bdc095b02e60e4bfb14ea5c49c7ef3ba0a2d5882f04efdeb7fe5cb5",
            linux_arm64: "393bec6170e9b5c57043920e4d377a1bc5a62822496a80268200ed9eb41c6b9f",
            darwin_amd64: "7203fc8b75ad2d9113bd13e59abf04fcea485cbdc0d00136ee266a84c4f432a7",
            darwin_arm64: "2f07e80c03ea5ba39c18e97f636316f9e1bd9ca5a49f1aebf13a1527b22a20a4",
            windows_amd64: "a09fbba76e7eeca444996187a0015dd16c028bc32b5a51afac49f6f5711b03c7",
        },
    },
    OfficialLinkPlugin {
        kind: "tailscale",
        binary: "link-tailscale",
        version: "v0.3.0",
        release_path: "link/tailscale/v0.3.0",
        plugins: &["go:link-tailscale"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "84c8dddfa5451f693ecbb41deb78afb6c75c40995f68e9c123aa9f36b43e7b45",
            linux_arm64: "894d8069a45179a27a13f97f1394f29925282b62923e468085150d928bbbb87e",
            darwin_amd64: "d51e3b8341b3e1f4e6ff46532e1fb6d732af5f256c1eae8ab6a7c21245d13288",
            darwin_arm64: "4f654fc464724be24eac341cd6bd73c4224fdcd87afdb064174e262e260b838d",
            windows_amd64: "e28a867bbb39027c167f37f704726fc1c4ac717bbc45496c24bd1d55ea589b43",
        },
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
        checksums: OfficialLinkChecksums {
            linux_amd64: "9546f1916b6880ce3cba22a93c1cb7dbfa72da8ed7cf3f7eb81f9168218dd036",
            linux_arm64: "b69023b22ff96ab12299ee34a203b11907170f64dcca753ca022bb7e1283c1b8",
            darwin_amd64: "b40d3609f578a1725d5c4b26e58f930f274d4309ebd0b0f89d278f8831b71783",
            darwin_arm64: "70af749faff5293d23982ee4cc9245514fdd9baef8cd7fa14374d586eeef00df",
            windows_amd64: "2c6ad4522398226916437e10372c7839a58e1a9fd880de99b178f130252b14d4",
        },
    },
    OfficialLinkPlugin {
        kind: "grpc",
        binary: "link-grpc",
        version: "v0.4.0",
        release_path: "link/grpc/v0.4.0",
        plugins: &["go:link-grpc-dial", "go:link-grpc-listen"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "7aad22b35b916df41359bab4a1f513d44e0edd759600f3d31871fc7837657515",
            linux_arm64: "668bb421d07df80f9d4ced8aec8f222c3586c33cfb4aa469192db54ed474f8d3",
            darwin_amd64: "21fe84af047c9df9c403906f2eeab1d6b95231b8cd20f9d5e4465b54299e8107",
            darwin_arm64: "b16340ad9ef7ffe9cfdbe7992240908273e915e17cb44232b350f293343217e5",
            windows_amd64: "9e218e7660c25702fba1461c287dc79d652cc80a4eff2f324fa80a69ecda98fc",
        },
    },
    OfficialLinkPlugin {
        kind: "cloudflared",
        binary: "link-cloudflared",
        version: "v0.2.1",
        release_path: "link/cloudflared/v0.2.1",
        plugins: &["go:link-cloudflared-dial", "go:link-cloudflared-listen"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "8d092b61059246e8e8ecfbd150472692b486e44836ea131c12053e50aad56169",
            linux_arm64: "b38e8943316bb11e50ee90302083baa2d55e02c84e3235e3aee5c0c62300ad37",
            darwin_amd64: "cb133f678873053cf40bf52f3f746d102cf55ffd1422b40b4ba2cfa72bba1b35",
            darwin_arm64: "39e099b84197e8964dcf8fb7f2f24e5e95167b65985cbdafabf2b24140b43754",
            windows_amd64: "c157dd6b03af6226b95c67cc642db6ec13dc90c3f082341db8b8c0e283809f5e",
        },
    },
    OfficialLinkPlugin {
        kind: "quic",
        binary: "link-quic",
        version: "v0.1.0",
        release_path: "link/quic/v0.1.0",
        plugins: &["go:link-quic-dial", "go:link-quic-listen"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "502b2702b776b4884c9ebe084c2d8393d904a392ea031bd2eda9eb1a3a9d5370",
            linux_arm64: "f285897505063475f105fc91fd22827095ace533af259f3bb41e14ab9de0513b",
            darwin_amd64: "1ab93e40046054437de070938e6b788191067bb3cfeb4f11bfc8678696233b59",
            darwin_arm64: "29576a110dcd339479d81e49a4837561b21d622ac0d3598a890c1c2e0c810f00",
            windows_amd64: "a00137f8826bbbe42e530dbee735efba6106e015732104d30f0761a95053ee25",
        },
    },
    OfficialLinkPlugin {
        kind: "libp2p",
        binary: "link-libp2p",
        version: "v0.2.1",
        release_path: "link/libp2p/v0.2.1",
        plugins: &["go:link-libp2p-dial", "go:link-libp2p-listen"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "20ad02883b252ec1e7e5e5d8f750a9a2111e396a99166259ef3c960d98233694",
            linux_arm64: "92d0b2b757633dd1867ebcd13354b86e32f0f533feb96981c26594fa2f5e74ed",
            darwin_amd64: "3de3ce8707a53ca64a7315e6c07fc10d86cbbb6b65ee506b1aa83497a2f54485",
            darwin_arm64: "01872a3bc3b158b8929a76d0ec44184277e548b3be999cb8328ccca47f53fe02",
            windows_amd64: "6bcd561d61d57ff88d68a4e7fc492ab695a2984cafd0ccbcc17726ba44903340",
        },
    },
    OfficialLinkPlugin {
        kind: "webrtc",
        binary: "link-webrtc",
        version: "v0.2.1",
        release_path: "link/webrtc/v0.2.1",
        plugins: &["go:link-webrtc-dial", "go:link-webrtc-listen"],
        checksums: OfficialLinkChecksums {
            linux_amd64: "f28e6616bb4bfec10345c18645d1b66091ec9cd532a34a235b9be82a0253f65e",
            linux_arm64: "39e7425975872412e726029ed68369402c96a8f325a213ffc7f9aad212263cb4",
            darwin_amd64: "b3b6607af5001169b380c26fac2259a4e1c962f7c79d44d71f90ce0622102090",
            darwin_arm64: "0cb6c2b048855f4edafb933d7210e3d05ec17de703d11b0c8c6ad4e6bdeb4032",
            windows_amd64: "e597aac95531fbc3561d9b227bc61f6e9e5356a5dbf7b1748abe464e870e842e",
        },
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload_errors: Vec<String>,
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

enum ReleaseSource {
    PinnedOfficial(Url),
    CustomOverride(Url),
}

fn resolve_release_source(
    plugin: &OfficialLinkPlugin,
    override_url: Option<&str>,
) -> Result<ReleaseSource, String> {
    let (raw, is_custom) = match override_url.map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => (url.to_owned(), true),
        None => match std::env::var(RELEASE_BASE_URL_ENV)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            Some(url) => (url, false),
            None => (
                format!("{DEFAULT_RELEASE_HOST_BASE}/{}", plugin.release_path),
                false,
            ),
        },
    };
    let parsed =
        Url::parse(&raw).map_err(|error| format!("invalid releaseUrl {raw:?}: {error}"))?;
    if !is_allowed_release_url(&parsed) {
        return Err(format!(
            "releaseUrl must be an HTTPS URL (or loopback HTTP for local mirrors): {raw}"
        ));
    }
    if is_custom {
        Ok(ReleaseSource::CustomOverride(parsed))
    } else {
        Ok(ReleaseSource::PinnedOfficial(parsed))
    }
}

pub async fn install_official_plugin(
    install_dir: &Path,
    search_dirs: &[PathBuf],
    plugin: &OfficialLinkPlugin,
    release_url: Option<&str>,
    force: bool,
) -> Result<LinkInstallReply, String> {
    if !force && let Some(existing) = find_installed_binary(search_dirs, plugin) {
        return Ok(LinkInstallReply {
            kind: plugin.kind.to_owned(),
            binary: plugin.binary.to_owned(),
            version: plugin.version.to_owned(),
            binary_path: existing.to_string_lossy().into_owned(),
            already_installed: true,
            reload_errors: Vec::new(),
        });
    }

    let source = resolve_release_source(plugin, release_url)?;
    install_from_source(install_dir, plugin, source).await
}

async fn install_from_source(
    install_dir: &Path,
    plugin: &OfficialLinkPlugin,
    source: ReleaseSource,
) -> Result<LinkInstallReply, String> {
    let spec = current_host_archive_spec()?;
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

    let (base, expected_sha256) = match source {
        ReleaseSource::PinnedOfficial(release_base) => {
            let pinned = plugin
                .checksums
                .for_host(spec.goos, spec.goarch)
                .ok_or_else(|| {
                    format!(
                        "missing pinned SHA-256 for `{}` on {}/{}",
                        plugin.binary, spec.goos, spec.goarch
                    )
                })?;
            (release_base, pinned.to_owned())
        }
        ReleaseSource::CustomOverride(release_base) => {
            let base_str = release_base.as_str().trim_end_matches('/');
            let checksums_url = format!("{base_str}/SHA256SUMS");
            let checksums_bytes =
                fetch_bounded(&client, &checksums_url, MAX_CHECKSUMS_BYTES, "SHA256SUMS").await?;
            let checksums_text = String::from_utf8(checksums_bytes)
                .map_err(|error| format!("SHA256SUMS is not valid UTF-8: {error}"))?;
            let digest = find_sha256_entry(&checksums_text, &archive_name)
                .ok_or_else(|| format!("SHA256SUMS does not list `{archive_name}`"))?;
            (release_base, digest)
        }
    };

    let archive_url = format!("{}/{archive_name}", base.as_str().trim_end_matches('/'));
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
        reload_errors: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::Path as AxumPath, http::StatusCode, routing::get};
    use std::collections::HashMap;
    use std::sync::Arc;

    #[test]
    fn official_catalog_pins_valid_sha256_for_all_platforms() {
        for plugin in OFFICIAL_LINK_PLUGINS {
            for (platform, digest) in [
                ("linux/amd64", plugin.checksums.linux_amd64),
                ("linux/arm64", plugin.checksums.linux_arm64),
                ("darwin/amd64", plugin.checksums.darwin_amd64),
                ("darwin/arm64", plugin.checksums.darwin_arm64),
                ("windows/amd64", plugin.checksums.windows_amd64),
            ] {
                assert_eq!(
                    digest.len(),
                    64,
                    "{} {platform} digest must be 64 hex chars",
                    plugin.kind
                );
                assert!(
                    digest
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
                    "{} {platform} digest must be lowercase hex",
                    plugin.kind
                );
            }
        }
    }

    #[tokio::test]
    async fn pinned_official_source_rejects_tampered_archive_even_with_matching_remote_checksums() {
        let plugin = lookup_official_plugin("websocket").expect("official websocket");
        let archive_name = archive_filename_for_current_host(plugin).expect("host archive name");
        let tampered_archive = b"not-the-official-release-tarball".to_vec();
        let fake_sha = sha256_hex(&tampered_archive);
        let files: Arc<HashMap<String, Vec<u8>>> = Arc::new(HashMap::from([
            (
                "SHA256SUMS".to_owned(),
                format!("{fake_sha}  {archive_name}\n").into_bytes(),
            ),
            (archive_name, tampered_archive),
        ]));
        let router = Router::new().route(
            "/{name}",
            get(move |AxumPath(name): AxumPath<String>| {
                let files = files.clone();
                async move {
                    match files.get(&name) {
                        Some(bytes) => (StatusCode::OK, bytes.clone()),
                        None => (StatusCode::NOT_FOUND, Vec::new()),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mock server");
        let addr = listener.local_addr().expect("mock addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let install_dir = std::env::temp_dir().join(format!("dim-pinned-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&install_dir).expect("create temp install dir");
        let url = Url::parse(&format!("http://127.0.0.1:{}", addr.port())).expect("mock url");
        let error = install_from_source(&install_dir, plugin, ReleaseSource::PinnedOfficial(url))
            .await
            .expect_err("pinned official download must reject tampered archive");
        assert!(
            error.contains("SHA-256 mismatch"),
            "expected SHA-256 mismatch, got: {error}"
        );
        assert!(!install_dir.join(binary_filename(plugin)).exists());

        server.abort();
        let _ = std::fs::remove_dir_all(&install_dir);
    }
}
