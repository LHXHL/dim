use std::sync::{Arc, Mutex};
use std::time::Duration;

use rutis::host::ErrorKind;
use rutis::{Ctx, Plugin};
use tokio::sync::oneshot;

use crate::args::Options;
use crate::browser;
use crate::client::{self, Client};
use crate::session_host::SessionHost;
use crate::ui::{self, tui::WebOpened};

pub struct Connection {
    client: Mutex<Option<Client>>,
    notice: Mutex<Option<crate::client::DaemonNotice>>,
}

impl Connection {
    pub fn take(&self) -> Option<Client> {
        self.client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
    pub fn take_notice(&self) -> Option<crate::client::DaemonNotice> {
        self.notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

const CONNECTION_TAKEN: &str = "App Server connection is not available";

pub struct DaemonLink {
    pub options: Options,
    pub start: bool,
    pub locale: crate::locale::Locale,
    pub features: Vec<&'static str>,
}

impl Plugin for DaemonLink {
    type Deps = ();

    fn name(&self) -> &str {
        "DaemonLink"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        let linked = client::connect_inner_with_features(
            &self.options,
            self.start,
            self.locale,
            &self.features,
        )
        .await
        .map_err(ErrorKind::PluginFailed)?;
        let (client, notice) = match linked {
            Some(link) => (Some(link.client), link.notice),
            None => (None, None),
        };
        ctx.provide(Connection {
            client: Mutex::new(client),
            notice: Mutex::new(notice),
        })?;
        Ok(())
    }
}

pub struct Tui {
    pub env: ui::Env,
    pub options: Options,
    pub leave: Mutex<Option<oneshot::Sender<i32>>>,
    pub update: Mutex<Option<oneshot::Sender<ui::tui::UpdateRequest>>>,
}

impl Plugin for Tui {
    type Deps = (Arc<Connection>,);

    fn name(&self) -> &str {
        "Tui"
    }

    async fn apply(&self, ctx: &Ctx, (connection,): Self::Deps) -> rutis::Result {
        ctx.effect(|| async move {
            ui::terminal::restore_if_held();
            Ok(())
        })?;
        let mut client = connection
            .take()
            .ok_or_else(|| rutis::Error::from(ErrorKind::PluginFailed(CONNECTION_TAKEN.into())))?;
        let notice = connection.take_notice().map(|notice| {
            crate::daemon_notice(ui::i18n::interface_locale(&self.options.home), &notice)
        });
        let leave = self
            .leave
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| {
                rutis::Error::from(ErrorKind::PluginFailed("Tui was loaded twice".into()))
            })?;
        let language = ui::i18n::interface_locale(&self.options.home).code();
        let mut options = self.options.clone();
        let mut env = self.env.clone();
        if options.endpoint.is_some()
            && options.cwd_explicit
            && options.resume.is_none()
            && client.supports(&["workspace.files.directories"])
        {
            let path = crate::devices::Directories::read(&mut client, Some(env.workspace.clone()))
                .await
                .map_err(ErrorKind::PluginFailed)?
                .path
                .ok_or_else(|| ErrorKind::PluginFailed("Choose a directory".into()))?;
            options.set_workspace_path(path.clone());
            env.workspace = path;
        }
        let devices = crate::devices::Devices::new(options.clone());
        let target = devices.initial(&client);
        let host = SessionHost::start(options, client, language, notice);
        let update = self
            .update
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| {
                rutis::Error::from(ErrorKind::PluginFailed("Tui was loaded twice".into()))
            })?;
        let render = std::thread::Builder::new()
            .name("dim-tui".into())
            .spawn(move || {
                let _ = leave.send(ui::tui::run(Box::new(host), env, update, devices, target));
            })
            .map_err(|error| rutis::Error::from(ErrorKind::PluginFailed(error.into())))?;
        ctx.effect(|| async move {
            let deadline = std::time::Instant::now() + ui::terminal::EXIT_BUDGET;
            while !render.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if render.is_finished() {
                let _ = render.join();
            }
            Ok(())
        })?;
        Ok(())
    }
}

pub struct WebHold {
    pub port: Option<u16>,
    pub open_browser: bool,
    pub home: std::path::PathBuf,
    pub done: Mutex<Option<oneshot::Sender<crate::Result<i32>>>>,
}

impl Plugin for WebHold {
    type Deps = (Arc<Connection>,);

    fn name(&self) -> &str {
        "WebHold"
    }

    async fn apply(&self, ctx: &Ctx, (connection,): Self::Deps) -> rutis::Result {
        let mut client = connection
            .take()
            .ok_or_else(|| rutis::Error::from(ErrorKind::PluginFailed(CONNECTION_TAKEN.into())))?;
        let done = self
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .ok_or_else(|| {
                rutis::Error::from(ErrorKind::PluginFailed("WebHold was loaded twice".into()))
            })?;
        let signals = Signals::listen()
            .map_err(|error| rutis::Error::from(ErrorKind::PluginFailed(error.into())))?;
        let opened = self
            .open(&mut client)
            .await
            .map_err(ErrorKind::PluginFailed)?;
        if !opened {
            let _ = done.send(Ok(1));
            return Ok(());
        }
        let wait = tokio::spawn(async move {
            let _ = done.send(hold(client, signals).await);
        });
        ctx.effect(|| async move {
            wait.abort();
            Ok(())
        })?;
        Ok(())
    }
}

impl WebHold {
    async fn open(&self, client: &mut Client) -> crate::Result<bool> {
        #[derive(serde::Deserialize)]
        struct Opened {
            url: String,
            address: String,
        }
        let params = match self.port {
            Some(port) => serde_json::json!({ "port": port }),
            None => serde_json::json!({}),
        };
        let opened: Opened = match client.typed("web.open", params).await {
            Ok(opened) => opened,
            Err(error) => {
                let executable = std::env::current_exe().unwrap_or_default();
                let Some((problem, fix)) = client::web_hint(&error, &executable, &self.home) else {
                    return Err(error);
                };
                eprintln!("{problem}.\n{fix}.");
                return Ok(false);
            }
        };
        let fragment = opened.url.split_once('#').map_or("", |(_, f)| f);
        let url = format!("http://{}/chat/new", opened.address);
        let sign_in = format!("{url}#{fragment}");
        let opened_browser = self.open_browser && browser::open(&sign_in);
        ui::tui::print_web_panel(&WebOpened {
            url: &url,
            sign_in: (!opened_browser).then_some(sign_in.as_str()),
            session_id: None,
        });
        Ok(true)
    }
}

pub(crate) struct Signals {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

impl Signals {
    pub(crate) fn listen() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
            })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    pub(crate) async fn received(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn hold(mut client: Client, mut signals: Signals) -> crate::Result<i32> {
    tokio::select! {
        _ = signals.received() => {}
        error = async { loop { if let Err(error) = client.next().await { break error } } } => {
            return Err(format!("The App Server stopped; the Web workspace is closed ({error})").into());
        }
    }
    println!();
    println!("Web workspace stopped.");
    Ok(0)
}
