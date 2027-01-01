use crate::{gateway::encode_native, outbox::Reply, rpc::Rpc};
use agent_client_protocol::{
    Client as AcpClient, ConnectionTo, Error, v1::schema as acp, v2::schema as v2,
};
use dim_client::{Client, callback::Capture};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

#[derive(Clone)]
pub struct Login {
    pub directory: String,
    pub redirect_uri: String,
    pub open_browser: Option<fn(&str) -> bool>,
    pub terminal_args: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    provider_id: String,
    display_name: String,
    login_methods: Vec<String>,
}
#[derive(Clone)]
pub(crate) struct Method {
    pub id: String,
    pub provider: String,
    flow: &'static str,
    pub terminal: Option<Vec<String>>,
    display_name: String,
}
macro_rules! auth_method {
    ($name:ident, $wire:ident) => {
        pub(crate) fn $name(&self) -> $wire::AuthMethod {
            let name = format!("{} ({})", self.display_name, self.flow);
            if let Some(args) = &self.terminal {
                $wire::AuthMethod::Terminal(
                    $wire::AuthMethodTerminal::new(self.id.clone(), name).args(args.clone()),
                )
            } else {
                $wire::AuthMethod::Agent($wire::AuthMethodAgent::new(self.id.clone(), name))
            }
        }
    };
}
impl Method {
    auth_method!(value, acp);
    auth_method!(v2_value, v2);
}
enum Route<'a> {
    Url,
    Terminal(&'a [String]),
    Browser,
}

fn methods(providers: Vec<Provider>, route: Route<'_>) -> Vec<Method> {
    let (flow, handler) = match route {
        Route::Url => ("device", "url"),
        Route::Terminal(_) => ("device", "terminal"),
        Route::Browser => ("browser", "agent"),
    };
    let mut methods = Vec::new();
    for provider in providers {
        if !provider
            .login_methods
            .iter()
            .any(|candidate| candidate == flow)
        {
            continue;
        }
        let id = json!(["dim", provider.provider_id, flow, handler]).to_string();
        methods.push(Method {
            terminal: if let Route::Terminal(args) = route {
                let mut args = args.to_vec();
                args.extend(["--auth-setup".into(), id.clone()]);
                Some(args)
            } else {
                None
            },
            id,
            provider: provider.provider_id,
            flow,
            display_name: provider.display_name,
        });
    }
    methods
}

pub(crate) async fn discover(
    rpc: &Rpc,
    login: Option<&Login>,
    terminal: bool,
    url: bool,
    v2: bool,
) -> Result<Vec<Method>, Error> {
    if !rpc.supports("account.providers")
        || (v2 || url) && !rpc.supports("account.status")
        || v2 && !rpc.supports("account.logout")
    {
        return Ok(Vec::new());
    }
    let providers: Vec<Provider> = rpc.typed("account.providers", json!({})).await?;
    for provider in &providers {
        rpc.call("account.status", json!({"providerId":provider.provider_id}))
            .await?;
    }
    let Some(login) = login else {
        return Ok(Vec::new());
    };
    let poll = rpc.supports("account.login.status") && rpc.supports("account.login.cancel");
    let route = if url {
        if !poll || !rpc.supports("account.login.begin") {
            return Ok(Vec::new());
        }
        Route::Url
    } else if terminal && let Some(args) = &login.terminal_args {
        Route::Terminal(args)
    } else if login.open_browser.is_some()
        && (!v2
            || poll
                && rpc.supports("account.login.browser.begin")
                && rpc.supports("account.login.browser.complete"))
    {
        Route::Browser
    } else {
        return Ok(Vec::new());
    };
    Ok(methods(providers, route))
}

pub async fn terminal_method(client: &mut Client, id: &str) -> dim_client::Result<(String, bool)> {
    let providers: Vec<Provider> = client.typed("account.providers", json!({})).await?;
    let method = methods(providers, Route::Terminal(&[]))
        .into_iter()
        .find(|method| method.id == id && method.terminal.is_some())
        .ok_or("Unknown terminal authentication method")?;
    Ok((method.provider, method.flow == "device"))
}

fn failed(message: &str) -> Error {
    Error::new(-32001, message).data(json!({"code":"authentication_failed"}))
}

pub(crate) async fn ensure(rpc: &Rpc, provider: &str, managed: &[String]) -> Result<(), Error> {
    if managed.iter().any(|candidate| candidate == provider) {
        let account: Account = rpc
            .typed("account.status", json!({"providerId":provider}))
            .await?;
        if account.account.is_none() {
            return Err(Error::new(
                -32000,
                "Authentication required for the selected provider",
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Account {
    account: Option<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Target<'a> {
    provider_id: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    attempt_id: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    user_code: String,
    expires_at: u64,
}

fn verification_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let local = match url.host()? {
        Host::Domain(host) => host == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    (!value.bytes().any(|b| b.is_ascii_control())
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https" || url.scheme() == "http" && local))
        .then_some(url)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Attempt<'a> {
    provider_id: &'a str,
    attempt_id: &'a str,
}

enum Success {
    Existing,
    Browser,
    Device(String),
}

pub(crate) struct SignIn<'a> {
    pub tasks: &'a tokio_util::task::TaskTracker,
    pub rpc: &'a Rpc,
    pub method: &'a Method,
    pub generation: u64,
    pub reply: &'a Reply,
    pub stop: &'a CancellationToken,
}

impl SignIn<'_> {
    async fn wait<T>(&self, work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        let cancel = self.reply.cancellation();
        let interrupt = async {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Error::request_cancelled(),
                () = self.stop.cancelled() => Error::request_cancelled(),
                () = self.rpc.disconnected(self.generation) => crate::rpc::unavailable(),
            }
        };
        tokio::pin!(interrupt);
        if let Some(error) = interrupt.as_mut().now_or_never() {
            return Err(error);
        }
        tokio::select! {
            biased;
            result = work => result.map_err(|error| interrupt.now_or_never().unwrap_or(error)),
            error = &mut interrupt => Err(error),
        }
    }

    async fn begin<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        directory: &str,
        redirect_uri: Option<&str>,
        attempt_id: impl FnOnce(T) -> String + Send + 'static,
    ) -> Result<T, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Begin<'a> {
            provider_id: &'a str,
            directory: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            redirect_uri: Option<&'a str>,
        }
        let method = if redirect_uri.is_some() {
            "account.login.browser.begin"
        } else {
            "account.login.begin"
        };
        let params = encode_native(Begin {
            provider_id: &self.method.provider,
            directory,
            redirect_uri,
        })?;
        let mut begin = None;
        let result = self
            .wait(async {
                let rpc = self.rpc.clone();
                let started = begin
                    .insert(Box::pin(async move { rpc.typed(method, params).await }))
                    .await;
                begin = None;
                started
            })
            .await;
        if let Some(begin) = begin {
            let rpc = self.rpc.clone();
            let provider_id = self.method.provider.clone();
            self.tasks.spawn(async move {
                if let Ok(started) = begin.await
                    && let Ok(attempt) = encode_native(Attempt {
                        provider_id: &provider_id,
                        attempt_id: &attempt_id(started),
                    })
                {
                    rpc.cancel_login(attempt).await;
                }
            });
        }
        result
    }

    async fn account(&self) -> Result<bool, Error> {
        let target = encode_native(Target {
            provider_id: &self.method.provider,
        })?;
        self.wait(self.rpc.typed::<Account>("account.status", target))
            .await
            .map(|status| status.account.is_some())
    }

    async fn confirm(&self) -> Result<(), Error> {
        if tokio::time::timeout(Duration::from_secs(5), self.account())
            .await
            .map_err(|_| failed("Login confirmation timed out"))??
        {
            Ok(())
        } else {
            Err(failed("Login completed without an account"))
        }
    }

    async fn poll(&self, pending: &mut Option<Value>, expires_at: u64) -> Result<(), Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::internal_error())?;
        let remaining = Duration::from_millis(expires_at).saturating_sub(now);
        tokio::time::timeout(remaining, async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let attempt = pending.as_ref().expect("polling an active attempt");
                let state = self
                    .rpc
                    .call("account.login.status", attempt.clone())
                    .await?;
                match state["status"].as_str() {
                    Some("pending") => continue,
                    Some("completed") => {
                        *pending = None;
                        return Ok(());
                    }
                    Some("failed" | "expired" | "cancelled") => *pending = None,
                    _ => {}
                }
                return Err(failed("Login ended without an account"));
            }
        })
        .await
        .map_err(|_| failed("Login expired"))?
    }

    async fn browser(&self, login: &Login, pending: &mut Option<Value>) -> Result<Success, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Browser {
            attempt_id: String,
            authorization_url: String,
            expires_at: u64,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Complete<'a> {
            #[serde(flatten)]
            attempt: Attempt<'a>,
            callback_url: &'a str,
        }
        let capture = self
            .wait(async {
                Capture::bind(&login.redirect_uri)
                    .await
                    .ok_or_else(|| failed("Cannot bind the configured login callback"))
            })
            .await?;
        let browser = self
            .begin(
                &login.directory,
                Some(&login.redirect_uri),
                |browser: Browser| browser.attempt_id,
            )
            .await?;
        let attempt = Attempt {
            provider_id: &self.method.provider,
            attempt_id: &browser.attempt_id,
        };
        *pending = Some(encode_native(&attempt)?);
        let callback = self
            .wait(async {
                if !login
                    .open_browser
                    .is_some_and(|open| open(&browser.authorization_url))
                {
                    return Err(failed("Cannot open the login browser"));
                }
                tokio::select! {
                    callback = capture.receive() => callback.map(Some)
                        .map_err(|_| failed("Cannot capture the login callback")),
                    result = self.poll(pending, browser.expires_at) => result.map(|()| None),
                }
            })
            .await?;
        if let Some((url, mut stream)) = callback {
            let result = self
                .wait(async {
                    let params = encode_native(Complete {
                        attempt,
                        callback_url: &url,
                    })?;
                    self.rpc
                        .call("account.login.browser.complete", params)
                        .await
                })
                .await;
            let response = if result.is_ok() {
                *pending = None;
                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice()
            } else {
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .as_slice()
            };
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.write_all(response)).await;
            result?;
        }
        self.confirm().await?;
        Ok(Success::Browser)
    }

    async fn device(
        &self,
        login: &Login,
        id: v2::RequestId,
        pending: &mut Option<Value>,
    ) -> Result<(Device, Value), Error> {
        let device = self
            .begin(&login.directory, None, |device: Device| device.attempt_id)
            .await?;
        *pending = Some(encode_native(Attempt {
            provider_id: &self.method.provider,
            attempt_id: &device.attempt_id,
        })?);
        let target = device
            .verification_uri_complete
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&device.verification_uri);
        let url = verification_url(target).ok_or_else(|| failed("Invalid verification address"))?;
        if device.user_code.contains("://") || device.user_code.chars().any(char::is_control) {
            return Err(failed("Invalid login code"));
        }
        let request = v2::CreateElicitationRequest::new(
            v2::ElicitationUrlMode::new(
                v2::ElicitationRequestScope::new(id),
                device.attempt_id.clone(),
                url.as_str(),
            ),
            format!(
                "Sign in to {} and confirm code: {}",
                self.method.display_name, device.user_code
            ),
        );
        Ok((device, encode_native(request)?))
    }

    pub(crate) async fn authenticate(
        &self,
        login: &Login,
        cx: &ConnectionTo<AcpClient>,
    ) -> Option<Value> {
        let rpc = self.rpc;
        let reply = self.reply;
        let browser = self.method.flow == "browser";
        let v2 = cx.protocol_version() == Some(agent_client_protocol::schema::ProtocolVersion::V2);
        let mut pending = None;
        let mut answer = None;
        let result = async {
            let question = (!browser).then(|| reply.child()).transpose()?;
            if self.account().await? {
                return Ok(Success::Existing);
            }
            let Some((id, child)) = question else {
                return self.browser(login, &mut pending).await;
            };
            let (device, request) = self.device(login, id, &mut pending).await?;
            let ask = answer.insert(Box::pin(async move {
                reply
                    .outbox
                    .request(&child, cx, "elicitation/create", request)
                    .await
            }));
            let poll = async {
                self.wait(self.poll(&mut pending, device.expires_at))
                    .await?;
                self.confirm().await
            };
            tokio::pin!(poll);
            tokio::select! {
                biased;
                result = &mut poll => result?,
                response = ask.as_mut() => {
                    let response = response.map_err(|_| failed("Device login failed"))?;
                    let answer: v2::CreateElicitationResponse = serde_json::from_value(response)
                        .map_err(|_| failed("Invalid login response"))?;
                    if !matches!(answer.action, v2::ElicitationAction::Accept(_)) {
                        return Err(failed("Device login declined"));
                    }
                    poll.await?;
                }
            }
            Ok(Success::Device(device.attempt_id))
        }
        .await;
        let refresh = matches!(result, Ok(Success::Browser | Success::Device(_)));
        reply.decide(|| match result {
            Ok(success) => {
                if let Success::Device(id) = success {
                    let _ = encode_native(v2::CompleteElicitationNotification::new(id))
                        .and_then(|params| reply.outbox.notify(cx, "elicitation/complete", params));
                }
                if v2 {
                    encode_native(v2::LoginAuthResponse::new())
                } else {
                    encode_native(acp::AuthenticateResponse::new())
                }
            }
            Err(_) if reply.cancellation().is_cancelled() || self.stop.is_cancelled() => {
                Err(Error::request_cancelled())
            }
            Err(_) if browser && rpc.generation() != self.generation => {
                Err(crate::rpc::unavailable())
            }
            Err(_) if v2 => Err(v2::Error::auth_required().into()),
            Err(error)
                if browser || error.code == agent_client_protocol::ErrorCode::INVALID_REQUEST =>
            {
                Err(error)
            }
            Err(_) => Err(failed("Device login failed")),
        });
        if refresh
            && rpc.supports("provider.refresh")
            && let Ok(target) = encode_native(Target {
                provider_id: &self.method.provider,
            })
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                self.wait(rpc.call("provider.refresh", target)),
            )
            .await;
        }
        pending
    }
}
