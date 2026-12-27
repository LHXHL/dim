use super::*;

impl Worker {
    pub(super) async fn mcp(&mut self, args: &str) -> crate::Result<()> {
        const USAGE: &str = "Usage: /mcp [list|login [--no-browser] ID|callback URL|logout ID|disconnect ID|enable ID|disable ID] [--source SOURCE]";
        let cwd = self
            .session_cwd
            .as_deref()
            .unwrap_or(self.options.workspace().as_str())
            .to_owned();
        let words: Vec<&str> = args.split_whitespace().collect();
        match words.as_slice() {
            [] | ["list"] => {
                let (rows, notes) = mcp::catalog_report(&mut self.client, &cwd).await?;
                let mut lines = rows;
                lines.extend(notes);
                if !self.session_id.is_empty() {
                    lines.extend(mcp::session_report(&mut self.client, &self.session_id).await?);
                }
                self.report(lines.join("\n"), false);
            }
            ["login", rest @ ..] => {
                let no_browser = rest.contains(&"--no-browser");
                if rest.contains(&"--client-secret") {
                    return Err("A client secret needs hidden input; run dimcode mcp login ID --client-secret in a terminal".into());
                }
                let (source, rest) = crate::client::mcp::take_source(rest)?;
                let ids: Vec<_> = rest.iter().filter(|word| !word.starts_with("--")).collect();
                let [id] = ids.as_slice() else {
                    return Err(USAGE.into());
                };
                self.mcp_login(id, source, no_browser).await?;
            }
            ["callback", url] => {
                let Some(attempt) = &self.mcp_attempt else {
                    return Err("No MCP sign-in is waiting; run /mcp login ID".into());
                };
                let attempt_id = attempt.attempt_id.clone();
                self.mcp_complete(attempt_id, url.to_string(), None).await;
            }
            ["logout", rest @ ..] => {
                #[derive(Deserialize)]
                struct LoggedOut {
                    revoked: bool,
                }
                let (source, rest) = crate::client::mcp::take_source(rest)?;
                let [id] = rest.as_slice() else {
                    return Err(USAGE.into());
                };
                let params = crate::commands::management::mcp::target_params(
                    &mut self.client,
                    &cwd,
                    id,
                    source,
                )
                .await?;
                let result: LoggedOut = self.client.typed("mcp.auth.logout", params).await?;
                self.report(
                    format!("Signed out of {id:?}. Revoked: {}.", result.revoked),
                    false,
                );
            }
            ["disconnect", rest @ ..] => {
                let (source, rest) = crate::client::mcp::take_source(rest)?;
                let id = rest.join(" ");
                if id.is_empty() {
                    return Err(USAGE.into());
                }
                let params = crate::commands::management::mcp::target_params(
                    &mut self.client,
                    &cwd,
                    &id,
                    source,
                )
                .await?;
                self.client.rpc("mcp.disconnect", params).await?;
                self.report(
                    format!("Disconnected {}.", crate::sanitize::safe(&id)),
                    false,
                );
            }
            ["enable", rest @ ..] | ["disable", rest @ ..] => {
                let (source, rest) = crate::client::mcp::take_source(rest)?;
                let id = rest.join(" ");
                if id.is_empty() {
                    return Err(USAGE.into());
                }
                let state = crate::commands::management::mcp::set_enabled(
                    &mut self.client,
                    &cwd,
                    &id,
                    source,
                    words[0] == "enable",
                )
                .await?;
                let mut lines = vec![state.sentence()];
                lines.extend(state.notes);
                self.report(lines.join("\n"), false);
            }
            _ => return Err(USAGE.into()),
        }
        Ok(())
    }

    pub(super) async fn recording(&mut self, args: &str) -> crate::Result<String> {
        let enabled = match args.split_whitespace().next() {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(_) => return Err("Usage: /settings recording [on|off]".into()),
        };
        let state = match enabled {
            Some(enabled) => crate::commands::recording::set(&mut self.client, enabled).await?,
            None => crate::commands::recording::read(&mut self.client).await?,
        };
        Ok(crate::commands::recording::report(&state, &self.options))
    }

    pub(super) async fn mcp_login(
        &mut self,
        id: &str,
        source: Option<&str>,
        no_browser: bool,
    ) -> crate::Result<()> {
        self.end_mcp_attempt();
        let cwd = self
            .session_cwd
            .as_deref()
            .unwrap_or(self.options.workspace().as_str());
        let params =
            crate::commands::management::mcp::target_params(&mut self.client, cwd, id, source)
                .await?;
        let started: mcp::Started = self.client.typed("mcp.auth.start", params).await?;
        let issuer = url::Url::parse(&started.issuer)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let deadline = tokio::time::Instant::now()
            + Duration::from_millis(started.expires_at.saturating_sub(now));
        let local_browser = !no_browser
            && std::env::var_os("SSH_CONNECTION").is_none()
            && std::env::var_os("SSH_TTY").is_none();
        let capture = if local_browser {
            mcp::Capture::bind(&started.redirect_uri).await
        } else {
            None
        };
        let mut lines = vec![
            format!("MCP server: {id:?}"),
            format!("Resource: {}", crate::sanitize::safe(&started.resource)),
            format!(
                "Authorization server: {}",
                crate::sanitize::safe(
                    issuer
                        .host_str()
                        .ok_or("Authorization server has no host")?
                )
            ),
            format!(
                "Open: {}",
                crate::sanitize::safe(&started.authorization_url)
            ),
        ];
        let listener = capture.map(|capture| {
            let callbacks = self.mcp_callbacks.0.clone();
            let attempt_id = started.attempt_id.clone();
            tokio::spawn(async move {
                let callback = tokio::select! {
                    callback = capture.receive() => callback,
                    _ = tokio::time::sleep_until(deadline) => Err("Sign-in expired".into()),
                };
                let _ = callbacks.send(McpCallback {
                    attempt_id,
                    callback,
                });
            })
        });
        lines.push(if listener.is_some() {
            "Waiting for the browser callback; you can also paste it with /mcp callback URL.".into()
        } else {
            "Copy the full URL from the browser address bar and paste it with /mcp callback URL."
                .into()
        });
        if local_browser {
            crate::commands::browser::open(&started.authorization_url);
        }
        self.report(lines.join("\n"), false);
        self.mcp_attempt = Some(McpAttempt {
            server_id: id.to_owned(),
            attempt_id: started.attempt_id,
            deadline,
            listener,
        });
        Ok(())
    }

    pub(super) fn end_mcp_attempt(&mut self) {
        if let Some(listener) = self.mcp_attempt.take().and_then(|attempt| attempt.listener) {
            listener.abort();
        }
    }

    pub(super) async fn mcp_callback(&mut self, callback: McpCallback) {
        if self
            .mcp_attempt
            .as_ref()
            .is_none_or(|attempt| attempt.attempt_id != callback.attempt_id)
        {
            return;
        }
        match callback.callback {
            Ok((url, stream)) => {
                self.mcp_complete(callback.attempt_id, url, Some(stream))
                    .await
            }
            Err(error) => {
                if let Some(attempt) = self.mcp_attempt.as_mut() {
                    attempt.listener = None;
                }
                self.report(
                    format!("{error}; paste the callback with /mcp callback URL, or run /mcp login ID again."),
                    true,
                );
            }
        }
    }

    pub(super) async fn mcp_complete(
        &mut self,
        attempt_id: String,
        url: String,
        browser: Option<tokio::net::TcpStream>,
    ) {
        let attempt = self.mcp_attempt.as_ref().expect("MCP attempt");
        if tokio::time::Instant::now() >= attempt.deadline {
            let id = attempt.server_id.clone();
            self.end_mcp_attempt();
            self.report(
                format!("Sign-in expired. Run /mcp login {id:?} to start again."),
                true,
            );
            return;
        }
        let result = self
            .client
            .rpc(
                "mcp.auth.complete",
                json!({"attemptId": attempt_id, "callbackUrl": url}),
            )
            .await;
        if let Some(stream) = browser {
            crate::commands::browser::answer_browser(stream, result.is_ok()).await;
        }
        let id = self
            .mcp_attempt
            .as_ref()
            .map(|attempt| attempt.server_id.clone())
            .unwrap_or_default();
        match result {
            Ok(_) => {
                self.end_mcp_attempt();
                self.report(format!("Signed in to {id:?}."), false);
            }
            Err(error)
                if error.downcast_ref::<client::RpcError>().and_then(app_error)
                    == Some("mcp_auth_callback_invalid") =>
            {
                self.report(
                    "Callback did not match this attempt; paste it again with /mcp callback URL."
                        .into(),
                    true,
                );
            }
            Err(error) => {
                self.end_mcp_attempt();
                self.report(mcp::error(error).to_string(), true);
            }
        }
    }

    pub(super) async fn plugins(&mut self) -> Result<Vec<PluginItem>, String> {
        if !self.client.supports(&["plugin.list"]) {
            return Err("This daemon cannot manage plugins".into());
        }
        self.client
            .typed("plugin.list", json!({}))
            .await
            .map_err(|error| error.to_string())
    }

    pub(super) async fn runtimes(&mut self) -> Result<Vec<RuntimeItem>, RuntimesError> {
        if !self.client.supports(&["runtime.list"]) {
            return Err(RuntimesError::Unsupported {
                version: self.client.server_version().to_owned(),
            });
        }
        self.client
            .typed("runtime.list", json!({}))
            .await
            .map_err(|error| RuntimesError::Failed(error.to_string()))
    }

    pub(super) async fn runtime_change(&mut self, action: &RuntimeAction) -> Result<(), String> {
        for (method, params) in runtime_calls(action) {
            self.client
                .rpc(method, params)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}
