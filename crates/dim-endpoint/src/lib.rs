pub mod links;

use std::path::PathBuf;
use std::time::Duration;

use dim_agent_capabilities::environment::{
    EnvManifestPlugin, EnvironmentManifest, MountTarget, MountTargetError, SERVICE_FILE_STORAGE,
    SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::file_storage::FileStoragePlugin;
use dim_agent_capabilities::host_platform::{HostPlatformPlugin, Os};
use rutis::Ctx;
use rutis::host::{CtxHost, FiberState, FiberView};
use rutis_bridge::channel::PeerId;
use rutis_bridge::session::call_service;
use rutis_bridge::{Channel, LocalId, Session};
use rutis_loader::runtime::binary::BinaryRuntimes;
use rutis_loader::runtime::go::Go;
use rutis_loader::{Chain, Loader, LoaderOptions, LoaderPlugin, ServiceCatalog};
use serde::{Deserialize, Serialize};

const PLUGIN_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum EndpointError {
    #[error("invalid endpoint argument: {0}")]
    InvalidArgs(String),
    #[error("invalid endpoint name: {0}")]
    InvalidTarget(#[from] MountTargetError),
    #[error("invalid peer id: {0}")]
    InvalidPeerId(#[from] rutis_bridge::channel::InvalidPeerId),
    #[error("endpoint I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("endpoint runtime error: {0}")]
    Runtime(String),
}

#[derive(Debug, Clone)]
pub struct EndpointConfig {
    pub target: MountTarget,
    pub roots: Vec<PathBuf>,
    pub home: Option<PathBuf>,
}

impl EndpointConfig {
    pub fn remote(
        name: impl Into<String>,
        roots: Vec<PathBuf>,
        home: Option<PathBuf>,
    ) -> Result<Self, EndpointError> {
        let target = MountTarget::remote(name)?;
        if roots.is_empty() {
            return Err(EndpointError::InvalidArgs(
                "at least one --root directory is required".into(),
            ));
        }
        let mut canonical_roots = Vec::with_capacity(roots.len());
        for root in roots {
            canonical_roots.push(std::fs::canonicalize(&root)?);
        }
        let home = match home {
            Some(dir) => Some(std::fs::canonicalize(dir)?),
            None => None,
        };
        Ok(Self {
            target,
            roots: canonical_roots,
            home,
        })
    }

    pub fn peer_id(&self) -> Result<PeerId, EndpointError> {
        Ok(PeerId::new(self.target.as_str())?)
    }
}

pub struct MountedEndpoint {
    pub files: FiberView,
    pub platform: FiberView,
    pub manifest: FiberView,
}

impl MountedEndpoint {
    pub async fn dispose(self) {
        let _ = self.manifest.dispose().await;
        let _ = self.platform.dispose().await;
        let _ = self.files.dispose().await;
    }
}

pub async fn mount_endpoint_plugins(
    ctx: &Ctx,
    config: &EndpointConfig,
) -> Result<MountedEndpoint, EndpointError> {
    let platform = ctx.plugin(HostPlatformPlugin::standalone(
        config.target.clone(),
        config.home.clone(),
    ));
    wait_fiber_active(&platform, PLUGIN_WAIT_TIMEOUT).await?;

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct HostInfoFacts {
        os: Os,
        arch: String,
        home: String,
    }

    let info: HostInfoFacts = match call_service(
        ctx,
        &config.target.service_name(SERVICE_HOST_PLATFORM),
        "info",
        (),
    )
    .await
    {
        Ok(info) => info,
        Err(error) => {
            let _ = platform.dispose().await;
            return Err(EndpointError::Runtime(error.to_string()));
        }
    };

    let endpoint_home = config
        .home
        .clone()
        .or_else(|| (!info.home.is_empty()).then(|| PathBuf::from(&info.home)));
    let mut files_plugin =
        FileStoragePlugin::for_target(config.roots.clone(), config.target.clone());
    if let Some(workspace) = config.roots.first() {
        let boundary_home = config
            .home
            .as_ref()
            .filter(|home| config.roots.iter().any(|root| home.starts_with(root)))
            .cloned()
            .unwrap_or_else(|| workspace.clone());
        let read_only_roots = match &endpoint_home {
            Some(home) if home.is_absolute() => {
                let dim_dir = home.join(".dim");
                vec![dim_dir.join("exec"), dim_dir.join("session-files")]
            }
            _ => Vec::new(),
        };
        files_plugin = files_plugin.workspace_boundary(
            dim_agent_capabilities::host_platform::FileToolBoundary {
                workspace: workspace.clone(),
                home: boundary_home,
                write_roots: config.roots[1..].to_vec(),
                read_only_roots,
            },
        );
    }
    if let Some(home) = &endpoint_home {
        files_plugin = files_plugin.resolution_home(home.clone());
    }
    let files = ctx.plugin(files_plugin);
    if let Err(error) = wait_fiber_active(&files, PLUGIN_WAIT_TIMEOUT).await {
        let _ = platform.dispose().await;
        return Err(error);
    }

    let manifest_data = EnvironmentManifest {
        target: config.target.as_str().to_owned(),
        os: info.os,
        arch: info.arch,
        home: info.home,
        roots: config
            .roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect(),
        services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
    };
    let manifest = ctx.plugin(EnvManifestPlugin::new(config.target.clone(), manifest_data));
    if let Err(error) = wait_fiber_active(&manifest, PLUGIN_WAIT_TIMEOUT).await {
        let _ = files.dispose().await;
        let _ = platform.dispose().await;
        return Err(error);
    }

    Ok(MountedEndpoint {
        files,
        platform,
        manifest,
    })
}

fn create_endpoint_root(peer: PeerId) -> Result<Ctx, EndpointError> {
    let root = Ctx::root().map_err(|error| EndpointError::Runtime(error.to_string()))?;
    if let Err(error) = root.provide(LocalId(peer)) {
        return Err(EndpointError::Runtime(error.to_string()));
    }
    Ok(root)
}

pub async fn serve_channel(config: EndpointConfig, channel: Channel) -> Result<(), EndpointError> {
    let peer = config.peer_id()?;
    let root = create_endpoint_root(peer)?;
    let outcome = async {
        let mounted = mount_endpoint_plugins(&root, &config).await?;
        let session = root.plugin(Session::new(channel));

        let mut states = session.watch();
        loop {
            let snapshot = states.borrow_and_update().clone();
            if matches!(snapshot.state, FiberState::Failed | FiberState::Disposed) {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown_signal() => break,
                changed = states.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
            }
        }

        let _ = session.dispose().await;
        mounted.dispose().await;
        Ok(())
    }
    .await;
    let _ = root.shutdown().await;
    outcome
}

#[derive(Debug, Clone)]
pub struct EndpointLinksConfig {
    pub endpoint: EndpointConfig,
    pub peer_id: Option<String>,
    pub go_plugin_dirs: Vec<PathBuf>,
    pub link_rows: Vec<links::LinkRow>,
    pub project_dir: PathBuf,
}

impl EndpointLinksConfig {
    pub fn peer_id(&self) -> Result<PeerId, EndpointError> {
        match &self.peer_id {
            Some(peer_id) => Ok(PeerId::new(peer_id)?),
            None => self.endpoint.peer_id(),
        }
    }
}

pub struct RunningEndpoint {
    root: Ctx,
    loader: Loader,
    loader_view: FiberView,
    go_runtimes: FiberView,
    mounted: MountedEndpoint,
    sessions: FiberView,
}

impl RunningEndpoint {
    pub fn root(&self) -> &Ctx {
        &self.root
    }

    pub fn loader(&self) -> &Loader {
        &self.loader
    }

    pub async fn shutdown(self) {
        let _ = self.loader.reconcile(Vec::new(), None).await;
        let _ = self.go_runtimes.dispose().await;
        let _ = self.loader_view.dispose().await;
        self.mounted.dispose().await;
        let _ = self.sessions.dispose().await;
        let _ = self.root.shutdown().await;
    }
}

pub async fn start_links(config: EndpointLinksConfig) -> Result<RunningEndpoint, EndpointError> {
    links::validate_link_rows(&config.link_rows).map_err(EndpointError::InvalidArgs)?;
    let peer = config.peer_id()?;
    let root = create_endpoint_root(peer)?;
    let started = async {
        let sessions = root.plugin(Session::service());
        wait_fiber_active(&sessions, PLUGIN_WAIT_TIMEOUT).await?;
        let mounted = mount_endpoint_plugins(&root, &config.endpoint).await?;

        let mut catalog = ServiceCatalog::default();
        catalog.register_shared(links::RUTIS_SESSIONS_SERVICE);
        let go_resolver = links::go_resolver(&config.go_plugin_dirs, &catalog);
        let loader_plugin = LoaderPlugin::new(
            Chain::new().with_shared(go_resolver.clone()),
            LoaderOptions {
                catalog,
                ..Default::default()
            },
        );
        let loader = loader_plugin.handle();
        let loader_view = root.plugin(loader_plugin);
        wait_fiber_active(&loader_view, PLUGIN_WAIT_TIMEOUT).await?;

        let go_runtimes = root.plugin(BinaryRuntimes::<Go>::new(
            go_resolver,
            &config.project_dir,
            links::PluginStderr::endpoint(&config.link_rows).spawner(),
        ));
        wait_fiber_active(&go_runtimes, PLUGIN_WAIT_TIMEOUT).await?;

        let report = loader
            .reconcile(vec![links::links_layer(&config.link_rows)], None)
            .await
            .map_err(|error| EndpointError::Runtime(error.to_string()))?;
        if !report.issues.is_empty() || !report.failures.is_empty() {
            return Err(EndpointError::Runtime(format!(
                "endpoint links reconcile failed: failures={:?} issues={:?}",
                report.failures, report.issues
            )));
        }

        Ok(RunningEndpoint {
            root: root.clone(),
            loader,
            loader_view,
            go_runtimes,
            mounted,
            sessions,
        })
    }
    .await;
    if started.is_err() {
        let _ = root.shutdown().await;
    }
    started
}

pub async fn serve_links(config: EndpointLinksConfig) -> Result<(), EndpointError> {
    let running = start_links(config).await?;
    shutdown_signal().await;
    running.shutdown().await;
    Ok(())
}

enum CliAction {
    Help,
    Version,
    ServeStdio(EndpointConfig),
    ServeLinks(EndpointLinksConfig),
}

pub fn run_cli(args: impl IntoIterator<Item = String>) -> Result<(), EndpointError> {
    let action = parse_cli_action(args)?;
    if !matches!(action, CliAction::Help | CliAction::Version) {
        let filter = std::env::var("RUST_LOG")
            .map(tracing_subscriber::EnvFilter::new)
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("error,dim_endpoint=warn"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .try_init();
    }

    match action {
        CliAction::Help => {
            println!(
                "dim-endpoint --stdio --name NAME --root DIR [--root DIR ...] [--home DIR]\n\
                 dim-endpoint --links FILE --name NAME --root DIR [--root DIR ...] (--go-plugins DIR [--go-plugins DIR ...] | --home DIR) [--peer-id ID]\n\
                 dim-endpoint --version\n\
                 dim-endpoint --help"
            );
            Ok(())
        }
        CliAction::Version => {
            println!("dim-endpoint {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        CliAction::ServeStdio(parsed) => {
            let channel = open_stdio_channel()?;
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(serve_channel(parsed, channel))
        }
        CliAction::ServeLinks(parsed) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(serve_links(parsed))
        }
    }
}

fn parse_cli_action(args: impl IntoIterator<Item = String>) -> Result<CliAction, EndpointError> {
    let mut iter = args.into_iter().peekable();
    if iter.peek().map(String::as_str) == Some("endpoint") {
        let _ = iter.next();
    }
    let collected: Vec<String> = iter.collect();
    if matches!(
        collected.as_slice(),
        [flag] if flag == "--help" || flag == "-h"
    ) {
        return Ok(CliAction::Help);
    }
    if matches!(
        collected.as_slice(),
        [flag] if flag == "--version" || flag == "-V"
    ) {
        return Ok(CliAction::Version);
    }

    let mut stdio = false;
    let mut name: Option<String> = None;
    let mut peer_id: Option<String> = None;
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut home: Option<PathBuf> = None;
    let mut links_file: Option<PathBuf> = None;
    let mut go_plugin_dirs: Vec<PathBuf> = Vec::new();

    let mut iter = collected.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--stdio" => stdio = true,
            "--name" => {
                let value = iter
                    .next()
                    .ok_or_else(|| EndpointError::InvalidArgs("missing value for --name".into()))?;
                name = Some(value);
            }
            "--peer-id" => {
                let value = iter.next().ok_or_else(|| {
                    EndpointError::InvalidArgs("missing value for --peer-id".into())
                })?;
                peer_id = Some(value);
            }
            "--root" => {
                let value = iter
                    .next()
                    .ok_or_else(|| EndpointError::InvalidArgs("missing value for --root".into()))?;
                roots.push(PathBuf::from(value));
            }
            "--home" => {
                let value = iter
                    .next()
                    .ok_or_else(|| EndpointError::InvalidArgs("missing value for --home".into()))?;
                home = Some(PathBuf::from(value));
            }
            "--links" => {
                let value = iter.next().ok_or_else(|| {
                    EndpointError::InvalidArgs("missing value for --links".into())
                })?;
                links_file = Some(PathBuf::from(value));
            }
            "--go-plugins" => {
                let value = iter.next().ok_or_else(|| {
                    EndpointError::InvalidArgs("missing value for --go-plugins".into())
                })?;
                go_plugin_dirs.push(PathBuf::from(value));
            }
            other => {
                return Err(EndpointError::InvalidArgs(format!(
                    "unknown endpoint option: {other}"
                )));
            }
        }
    }

    if stdio && links_file.is_some() {
        return Err(EndpointError::InvalidArgs(
            "--stdio and --links cannot be combined".into(),
        ));
    }
    if !stdio && links_file.is_none() {
        return Err(EndpointError::InvalidArgs(
            "specify --stdio or --links transport mode".into(),
        ));
    }
    let name = name.ok_or_else(|| EndpointError::InvalidArgs("--name is required".into()))?;
    let endpoint = EndpointConfig::remote(name, roots, home)?;
    if stdio {
        if peer_id.is_some() || !go_plugin_dirs.is_empty() {
            return Err(EndpointError::InvalidArgs(
                "--peer-id and --go-plugins require --links mode".into(),
            ));
        }
        return Ok(CliAction::ServeStdio(endpoint));
    }

    let links_path = links_file.expect("links_file checked");
    if let Some(home) = &endpoint.home {
        let default_dir = home.join("link-plugins");
        if !go_plugin_dirs.contains(&default_dir) {
            go_plugin_dirs.push(default_dir);
        }
    }
    if go_plugin_dirs.is_empty() {
        return Err(EndpointError::InvalidArgs(
            "--links requires at least one --go-plugins directory or --home".into(),
        ));
    }
    if !links_path.is_file() {
        return Err(EndpointError::InvalidArgs(format!(
            "links config file does not exist: {}",
            links_path.display()
        )));
    }
    let link_rows = links::read_links_file(&links_path).map_err(EndpointError::InvalidArgs)?;
    let project_dir = links_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(PathBuf::from)
        .or_else(|| endpoint.home.clone())
        .unwrap_or_else(|| endpoint.roots[0].clone());
    let links_config = EndpointLinksConfig {
        endpoint,
        peer_id,
        go_plugin_dirs,
        link_rows,
        project_dir,
    };
    let _ = links_config.peer_id()?;
    Ok(CliAction::ServeLinks(links_config))
}

#[cfg(unix)]
mod unix_stdio {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rutis_bridge::channel::{Close, Closer};
    use rutis_bridge::{Channel, pipe};

    use super::EndpointError;

    struct WakeState {
        closed: AtomicBool,
        wake_write: OwnedFd,
    }

    impl WakeState {
        fn wake(&self) {
            if self.closed.swap(true, Ordering::AcqRel) {
                return;
            }
            let byte: u8 = 1;
            // SAFETY: wake_write is an owned open non-blocking pipe descriptor.
            let _ = unsafe {
                libc::write(
                    self.wake_write.as_raw_fd(),
                    (&byte as *const u8).cast::<libc::c_void>(),
                    1,
                )
            };
        }
    }

    struct UnixStdioCloser {
        wake: Arc<WakeState>,
    }

    impl Closer for UnixStdioCloser {
        fn close(&self, _: Close) {
            self.wake.wake();
        }
    }

    struct WakeableReader {
        input: std::fs::File,
        wake_read: OwnedFd,
        wake: Arc<WakeState>,
    }

    impl io::Read for WakeableReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            loop {
                if self.wake.closed.load(Ordering::Acquire) {
                    return Ok(0);
                }
                let mut fds = [
                    libc::pollfd {
                        fd: self.input.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.wake_read.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: fds points to two valid open file descriptors for the duration of poll.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
                if ready < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if (fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
                    || self.wake.closed.load(Ordering::Acquire)
                {
                    return Ok(0);
                }
                if (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                    return self.input.read(buf);
                }
            }
        }
    }

    fn dup_cloexec(fd: libc::c_int) -> io::Result<OwnedFd> {
        // SAFETY: fd is an inherited open standard descriptor.
        let duplicated = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if duplicated < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: duplicated is a uniquely owned open file descriptor returned by fcntl.
        Ok(unsafe { OwnedFd::from_raw_fd(duplicated) })
    }

    fn create_wake_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut raw = [0 as libc::c_int; 2];
        // SAFETY: raw provides valid storage for two pipe descriptors.
        if unsafe { libc::pipe(raw.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw[0] and raw[1] are newly created uniquely owned pipe descriptors.
        let read_fd = unsafe { OwnedFd::from_raw_fd(raw[0]) };
        // SAFETY: raw[1] is a newly created uniquely owned pipe descriptor.
        let write_fd = unsafe { OwnedFd::from_raw_fd(raw[1]) };
        for fd in [&read_fd, &write_fd] {
            // SAFETY: fd is an owned open descriptor.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fd is an owned open descriptor.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fd is an owned open descriptor.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok((read_fd, write_fd))
    }

    pub(super) fn open_stdio_channel() -> Result<Channel, EndpointError> {
        let dup_in = dup_cloexec(libc::STDIN_FILENO)?;
        let dup_out = dup_cloexec(libc::STDOUT_FILENO)?;
        let (wake_read, wake_write) = create_wake_pipe()?;
        // SAFETY: redirecting STDOUT_FILENO to STDERR_FILENO keeps incidental stdout off the protocol stream.
        if unsafe { libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let wake = Arc::new(WakeState {
            closed: AtomicBool::new(false),
            wake_write,
        });
        let reader = WakeableReader {
            input: std::fs::File::from(dup_in),
            wake_read,
            wake: wake.clone(),
        };
        let writer = std::fs::File::from(dup_out);
        Ok(pipe::framed(
            reader,
            writer,
            Arc::new(UnixStdioCloser { wake }),
        ))
    }
}

#[cfg(unix)]
fn open_stdio_channel() -> Result<Channel, EndpointError> {
    unix_stdio::open_stdio_channel()
}

#[cfg(not(unix))]
fn open_stdio_channel() -> Result<Channel, EndpointError> {
    use std::sync::Arc;

    use rutis_bridge::channel::{Close, Closer};
    use rutis_bridge::pipe;

    struct StdioCloser;
    impl Closer for StdioCloser {
        fn close(&self, _: Close) {}
    }

    Ok(pipe::framed(
        std::io::stdin(),
        std::io::stdout(),
        Arc::new(StdioCloser),
    ))
}

async fn wait_fiber_active(view: &FiberView, timeout: Duration) -> Result<(), EndpointError> {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| EndpointError::InvalidArgs("timeout exceeds representable time".into()))?;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return Ok(()),
            FiberState::Failed => {
                let message = snapshot
                    .error
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "plugin failed".to_owned());
                return Err(EndpointError::Runtime(message));
            }
            FiberState::Disposed => {
                return Err(EndpointError::Runtime("plugin disposed".into()));
            }
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(EndpointError::Runtime(
                "timed out waiting for endpoint plugin".into(),
            ));
        }
        tokio::select! {
            biased;
            changed = states.changed() => {
                if changed.is_err() {
                    return Err(EndpointError::Runtime("plugin watch closed".into()));
                }
            }
            _ = tokio::time::sleep(remaining) => {
                return Err(EndpointError::Runtime(
                    "timed out waiting for endpoint plugin".into(),
                ));
            }
        }
    }
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigterm = signal(SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            if let Some(stream) = sigterm.as_mut() {
                stream.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
