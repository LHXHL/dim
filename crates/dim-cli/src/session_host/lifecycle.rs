use super::*;

impl Worker {
    pub(super) fn tool_modes(&self) -> Vec<String> {
        let mut modes = vec!["normal".to_owned()];
        if self.client.supports(&["session.tool_mode.codemode"]) {
            modes.push("codemode".to_owned());
        }
        if self.client.supports(&["session.tool_mode.shell"]) {
            modes.push("shell".to_owned());
        }
        modes
    }

    pub(super) async fn read_tool_mode(&mut self) {
        if self.session_id.is_empty() {
            let mode = configure::saved_tool_mode(&self.options.home)
                .unwrap_or_else(|| "normal".to_owned());
            let available = self.tool_modes();
            self.send(Update::ToolMode {
                effective: mode.clone(),
                mode,
                available,
                saved: false,
            });
            return;
        }
        if !self.client.supports(&["session.tool_mode"]) {
            return;
        }
        let params = json!({"sessionId": self.session_id});
        match self
            .client
            .typed::<ToolModeState>("session.tool_mode.get", params)
            .await
        {
            Ok(state) => self.send(Update::ToolMode {
                mode: state.mode,
                effective: state.effective,
                available: self.tool_modes(),
                saved: false,
            }),
            Err(error) => self.send(Update::Notice(format!("tool mode: {error}"))),
        }
    }

    pub(super) async fn fetch_session_envs(
        &mut self,
    ) -> Option<crate::model::session::SessionEnvs> {
        if self.session_id.is_empty() || !self.methods.contains("session.env.get") {
            return None;
        }
        let params = serde_json::to_value(SessionIdEnvRequest {
            session_id: &self.session_id,
        })
        .ok()?;
        let reply: SessionEnvsWire = self.client.typed("session.env.get", params).await.ok()?;
        Some(reply.into())
    }

    pub(super) async fn report_command_boundary(&mut self) {
        self.report_sandbox_backend().await;
        if !self.client.supports(&["settings.read", "settings.update"]) {
            return;
        }
        self.read_isolation().await;
        let review = self
            .client
            .typed::<serde_json::Value>(
                "settings.read",
                json!({"source": "approval-review", "scope": "user"}),
            )
            .await;
        self.auto_review_supported = !matches!(
            &review,
            Err(error) if client::app_error(error) == Some("settings_unknown_source")
        );
        self.send(Update::AutoReviewSupported(self.auto_review_supported));
    }

    pub(super) async fn report_sandbox_backend(&mut self) {
        if self.client.supports(&["host.execution.backend"]) {
            let backend = self
                .client
                .typed::<SandboxBackend>("host.execution.backend", json!({}))
                .await
                .map_err(|error| error.to_string());
            self.send(Update::IsolationBackend(backend));
        }
    }

    pub(super) async fn read_isolation(&mut self) {
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.read",
                json!({"source": "execution", "scope": "user"}),
            )
            .await
            .map_err(|error| error.to_string());
        if let Ok(value) = &response {
            self.isolation_preserved = Some(execution_preserved(value));
        }
        self.send(Update::Isolation(response.and_then(execution_snapshot)));
    }

    pub(super) async fn read_session_envs(&mut self) {
        let envs = self.fetch_session_envs().await;
        self.send(Update::SessionEnvironments(envs));
    }

    pub(super) async fn fetch_available_envs(
        &mut self,
    ) -> std::result::Result<Vec<crate::model::session::HostEnvironmentItem>, String> {
        if !self.client.supports(&["environments.list"]) {
            return Err("This daemon does not provide execution environments".into());
        }
        let params = serde_json::to_value(EmptyEnvRequest {}).map_err(|error| error.to_string())?;
        let reply: HostEnvironmentsWire = self
            .client
            .typed("environments.list", params)
            .await
            .map_err(|error| error.to_string())?;
        Ok(reply.environments.into_iter().map(Into::into).collect())
    }
}

impl Worker {
    pub(super) fn new(
        options: Options,
        client: Client,
        updates: mpsc::Sender<Update>,
        ctx: rutis::Ctx,
    ) -> Self {
        Self {
            options,
            client,
            updates,
            ctx,
            leaf_node: None,
            leaf_closed: None,
            ui_identity: None,
            session_id: String::new(),
            pending_switch: None,
            shutdown_interrupted: false,
            startup_pending: true,
            session_title: None,
            title_revision: 0,
            session_cwd: None,
            parked: String::new(),
            model_session: None,
            projection: Projection::default(),
            retired_inputs: Default::default(),
            question_responses: Vec::new(),
            approval_details: Default::default(),
            cursors: Default::default(),
            tool_origins: Default::default(),
            projection_id: 0,
            stream_revision: 0,
            default_branch: ROOT_BRANCH_ID.into(),
            focus: DEFAULT_BRANCH_ID.into(),
            following_default: true,
            focus_reset_revision: 0,
            permissions_pending: false,
            side: None,
            lines: Default::default(),
            task_history: Default::default(),
            task_history_queue: Default::default(),
            task_history_request: None,
            directory: None,
            directory_request: None,
            inherited: None,
            methods: Default::default(),
            report_generations: Default::default(),
            model_through: 0,
            task_stops: None,
            workflow: WorkflowReads::default(),
            active_loops: LoopCount::Hidden,
            loop_stale: false,
            loop_request: None,
            members: Members::default(),
            compaction: Default::default(),
            output: None,
            output_request: None,
            repository_request: None,
            catalog_request: None,
            active_sessions_request: None,
            account_read: None,
            account_expiration_request: None,
            expired_account: None,
            publish_at: None,
            shell: None,
            shell_list_request: None,
            ui_id: None,
            shell_stops: Vec::new(),
            model: None,
            line_configurations: Default::default(),
            unreadable_line: None,
            preview: None,
            elevation_noticed: None,
            pending: None,
            mcp_attempt: None,
            mcp_callbacks: unbounded_channel(),
            mcp_required: Default::default(),
            login: None,
            login_callbacks: unbounded_channel(),
            opening_reads: Vec::new(),
            moves: 0,
            context_stale: false,
            context_request: None,
            last_usage: None,
            compact_requests: Vec::new(),
            suggestion_methods: None,
            suggestion_throttle_noted: false,
            isolation_preserved: None,
            auto_review_supported: true,
        }
    }

    pub(super) async fn cancel_catalog(&mut self) -> crate::Result<()> {
        if let Some((request, ..)) = self.catalog_request.take()
            && self.client.offers("session.catalog.cancel")
        {
            self.client
                .send("session.catalog.cancel", json!({"requestId":request}))
                .await?;
        }
        Ok(())
    }

    pub(super) fn scope_cwd(&self, scope: &SessionsScope) -> Option<serde_json::Value> {
        scope_cwd(self.options.workspace().as_str(), scope)
    }

    pub(super) async fn open(&mut self) -> crate::Result<()> {
        if let Some(id) = self.options.resume.clone() {
            if self.options.permission.is_some()
                && !self.client.supports(&permission::PRESET_METHODS)
            {
                return Err(
                    "This daemon cannot change a Session's permission preset; omit --permission"
                        .into(),
                );
            }
            let deferred = self.options.permission.is_some()
                || self.options.startup.is_some()
                || self.options.effort.is_some()
                || self.options.model.is_some();
            self.attach(id.clone(), SwitchKind::Resumed, !deferred)
                .await?;
            if let Some(preset) = self.options.permission {
                let branch = self.default_branch.clone();
                permission::select(&mut self.client, &id, &branch, preset)
                    .await
                    .map_err(|error| {
                        client::resume_failure("Cannot set the permission preset", error)
                    })?;
            }
            let elevation =
                adopt_startup(&mut self.client, &self.options, &id, &self.default_branch).await?;
            self.notice_elevation(elevation);
            if deferred {
                self.register_ui().await?;
            }
            return Ok(());
        }
        self.report_command_boundary().await;
        let deadline = Instant::now() + STARTUP_PREVIEW_BUDGET;
        let wall_deadline = SystemTime::now() + STARTUP_PREVIEW_BUDGET;
        if self.client.offers("session.model.preview")
            && let Err(error) = self.preview_model(deadline).await
        {
            #[derive(serde::Serialize)]
            #[serde(rename_all = "camelCase")]
            struct ExpirationRequest {
                provider_id: &'static str,
                deadline_unix_ms: u64,
            }
            let notice = format!("Cannot preview startup model: {error}");
            if self.client.offers("account.plan.expiration")
                && error
                    .downcast_ref::<client::RpcError>()
                    .and_then(|rpc| rpc.data.as_ref())
                    .and_then(|data| data["defaultCandidatesExhausted"].as_bool())
                    == Some(true)
                && let Ok(unix_deadline) = wall_deadline.duration_since(UNIX_EPOCH)
                && Instant::now() < deadline
                && let Ok(id) = self
                    .client
                    .send(
                        "account.plan.expiration",
                        serde_json::to_value(ExpirationRequest {
                            provider_id: DIM_OAUTH_ID,
                            deadline_unix_ms: unix_deadline.as_millis() as u64,
                        })?,
                    )
                    .await
            {
                let (confirmed, confirmation) = tokio::sync::oneshot::channel();
                self.account_expiration_request = Some((id, deadline, confirmed));
                let updates = self.updates.clone();
                tokio::spawn(async move {
                    if !matches!(
                        tokio::time::timeout_at(deadline, confirmation).await,
                        Ok(Ok(()))
                    ) {
                        let _ = updates.send(Update::Notice(notice));
                    }
                });
            } else {
                self.send(Update::Notice(notice));
            }
        }
        self.read_skills().await;
        Ok(())
    }

    pub(super) fn notice_elevation(
        &mut self,
        elevation: Option<crate::wire::AutoCompactWindowElevation>,
    ) {
        let Some(elevation) = elevation else {
            return;
        };
        if self.elevation_noticed.as_ref() == Some(&elevation) {
            return;
        }
        let notice = elevation.notice();
        self.elevation_noticed = Some(elevation);
        self.send(Update::Notice(notice));
    }

    pub(super) async fn preview_model(&mut self, deadline: Instant) -> crate::Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Preview {
            model: ModelId,
            model_preferences: Option<dim_agent_types::ModelPreferences>,
            #[serde(default)]
            auto_compact_window_elevation: Option<crate::wire::AutoCompactWindowElevation>,
        }
        let preview: Preview = tokio::time::timeout_at(deadline, async {
            let mut params = session_create_from_options(&self.client, &self.options)?;
            let object = params.as_object_mut().expect("creation parameters");
            object.remove("permissionPolicy");
            object.remove("worktree");
            object.remove("toolMode");
            self.client.typed("session.model.preview", params).await
        })
        .await??;
        let configuration = Configuration {
            catalog_provider_id: None,
            provider_id: preview.model.provider_id,
            model_id: preview.model.model_id,
            capability_snapshot: None,
            model_preferences: preview.model_preferences,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
        };
        self.notice_elevation(preview.auto_compact_window_elevation);
        self.preview = Some(configuration.clone());
        self.send(Update::Ready(configuration));
        Ok(())
    }

    pub(super) async fn start_session(&mut self) -> crate::Result<()> {
        let attached_session = self.invalidate_projection();
        let initial = self.model.is_none() && self.model_session.is_none();
        let mut params = if initial {
            session_create_from_options(&self.client, &self.options)?
        } else {
            let mut params = session_create_params(&self.options);
            crate::add_creation_tool_mode(&self.client, &self.options, &mut params);
            crate::add_creation_worktree(&self.client, &self.options, &mut params)?;
            params
        };
        crate::add_creation_envs(&self.client, &self.options, &mut params)?;
        let from_session =
            self.model_session.is_some() && self.client.offers("session.create.modelFromSession");
        if let (false, Some((_, pending))) = (from_session, &self.pending) {
            let mut preferences = params["modelPreferences"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if let Some(effort) = &pending.reasoning_effort {
                preferences.insert("reasoningEffort".into(), json!(effort));
            }
            if let Some(tier) = &pending.service_tier {
                preferences.insert("serviceTier".into(), json!(tier));
            }
            params["modelPreferences"] = serde_json::Value::Object(preferences);
        }
        let mut target = if initial {
            self.options
                .provider
                .clone()
                .zip(self.options.model.clone())
        } else {
            None
        };
        let result = async {
            if let Some(source) = &self.model_session
                && self.client.offers("session.create.modelFromSession")
            {
                params["modelFromSession"] = json!(source);
            } else if let Some(model) = &self.model {
                let (provider, model) = (model.provider_id.clone(), model.model_id.clone());
                params["model"] = json!({"provider": provider, "modelId": model});
                target = Some((provider, model));
            }
            match self.client.typed::<Created>("session.create", params).await {
                Ok(created) => Ok(created),
                Err(error) => Err(crate::model_adoption_error(
                    &mut self.client,
                    target.as_ref().map(|(p, m)| (p.as_str(), m.as_str())),
                    error,
                )
                .await),
            }
        }
        .await;
        match result {
            Ok(created) => {
                let worktree = created.worktree.map(|worktree| {
                    format!(
                        "worktree: {}\t{}",
                        crate::sanitize::safe(&worktree.task_id),
                        crate::sanitize::safe(&worktree.root)
                    )
                });
                self.notice_elevation(created.auto_compact_window_elevation.clone());
                self.enter(
                    created.session_id,
                    Some(created.model),
                    SwitchKind::New,
                    attached_session,
                    true,
                )
                .await?;
                if let Some(worktree) = worktree {
                    self.send(Update::Notice(worktree));
                }
                Ok(())
            }
            Err(error) => {
                self.parked = attached_session;
                self.read_skills().await;
                Err(error)
            }
        }
    }

    pub(super) async fn enter(
        &mut self,
        session_id: String,
        model: Option<ModelId>,
        kind: SwitchKind,
        attached_session: String,
        register: bool,
    ) -> crate::Result<()> {
        self.pending_switch = Some(PendingSwitch {
            session_id: session_id.clone(),
            model: model.clone(),
            kind,
            register,
        });
        let result: crate::Result<()> = async {
            if !attached_session.is_empty() && attached_session != session_id {
                self.client
                    .rpc("session.detach", json!({"sessionId": attached_session}))
                    .await?;
                self.ui_id = None;
            }
            let mut params = json!({"sessionId": session_id});
            if self
                .client
                .supports(&["session.history.display", "session.history.detail"])
            {
                params["display"] = json!(true);
            }
            let attached: Attached = match self.client.typed("session.attach", params).await {
                Ok(attached) => attached,
                Err(error)
                    if kind != SwitchKind::New
                        && self.client.offers("report.prepare")
                        && crate::projection::report::session_admission_failed(&error) =>
                {
                    self.startup_pending = true;
                    self.pending_switch = None;
                    self.send(Update::Switched {
                        session_id: String::new(),
                        kind,
                        cwd: None,
                    });
                    self.read_skills().await;
                    self.reportable(
                        crate::projection::report::Captured::observed(
                            crate::projection::report::Operation::SessionRead,
                            dim_client::app_error(&error),
                            error.to_string(),
                        ),
                        true,
                    );
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let model_preferences = attached.model_preferences;
            let model = match attached.model.or(model) {
                Some(model) => model,
                None => self.model_of(&session_id).await?,
            };
            let configuration = Configuration {
                catalog_provider_id: attached.catalog_provider_id,
                provider_id: model.provider_id.clone(),
                model_id: model.model_id.clone(),
                capability_snapshot: attached.capability_snapshot,
                model_preferences,
                auto_compact_window: attached.auto_compact_window,
                auto_compact_window_explicit: attached.auto_compact_window_explicit,
            };
            self.session_title = stored_title(attached.title.as_deref()).map(str::to_owned);
            self.title_revision = attached.title_revision;
            self.session_id = session_id.clone();
            self.shutdown_interrupted = false;
            self.model_session = Some(session_id.clone());
            self.unreadable_line = None;
            self.methods.clear();
            let offered = self.suggestion_offered().await;
            self.suggestion_methods = Some(offered);
            self.send(Update::SuggestionMethods(offered));
            self.report_command_boundary().await;
            self.suggestion_throttle_noted = false;
            self.session_cwd = attached.cwd;
            if register {
                self.register_ui().await?;
            }
            self.mcp_required.clear();
            self.line_configurations.insert(
                ROOT_BRANCH_ID.into(),
                LineConfiguration {
                    sequence: 0,
                    configuration: configuration.clone(),
                },
            );
            self.preview = None;
            self.pending = None;
            self.default_branch = attached
                .default_branch
                .as_ref()
                .map(|cursor| cursor.branch_id.clone())
                .unwrap_or_else(|| ROOT_BRANCH_ID.into());
            if self.client.supports(&["session.branches"]) {
                let directory: dim_client::wire::BranchDirectory = self
                    .client
                    .typed("session.branches", json!({"sessionId":self.session_id}))
                    .await?;
                if attached.default_branch.is_none() {
                    self.default_branch = directory
                        .default_branch_id
                        .clone()
                        .unwrap_or_else(|| ROOT_BRANCH_ID.into());
                }
                self.register_directory(directory);
                self.directory_request = None;
            }
            self.reset_inherited();
            self.moves += 1;
            self.focus = self.default_branch.clone();
            self.following_default = true;
            self.reset_loops();
            let conversation_line = self.focus.clone();
            self.discover_branch(&conversation_line);
            if conversation_line != ROOT_BRANCH_ID {
                self.line_projection(&conversation_line);
            }
            let conversation_cursor = dim_client::wire::resume_cursor(
                attached.default_branch.as_ref(),
                attached.sequence,
                &conversation_line,
            );
            if self.client.offers("session.history.display.transcript")
                && let Some(cursor) = conversation_cursor
            {
                self.task_history
                    .get_mut(&conversation_line)
                    .expect("the conversation is discovered")
                    .window
                    .through = Some(cursor);
            }
            let seeded = attached.default_branch.is_none() || conversation_line == ROOT_BRANCH_ID;
            self.model_through = if seeded {
                conversation_cursor.unwrap_or(0)
            } else {
                0
            };
            self.poll_task_history().await?;
            if seeded {
                self.model = Some(configuration.clone());
                self.send(Update::Ready(configuration));
            } else {
                self.model = None;
                self.send(Update::NoModel);
            }
            self.send(catalog_features(None));
            self.send(Update::Skills(Vec::new()));
            self.startup_pending = false;
            self.pending_switch = None;
            self.send(Update::Switched {
                session_id: session_id.clone(),
                kind,
                cwd: self.session_cwd.clone(),
            });
            self.read_session_envs().await;
            let mut reads = Vec::new();
            if self.client.offers("provider.catalog") {
                reads.push((
                    "provider.catalog",
                    json!({"providerId":model.provider_id,"modelId":model.model_id}),
                    OpeningRead::Catalog(model),
                ));
            }
            if self.client.supports(&permission::PRESET_METHODS) {
                self.send(Update::PermissionsUnknown);
                self.permissions_pending = self.default_branch != ROOT_BRANCH_ID;
                reads.push((
                    "session.permission.get",
                    json!({"sessionId":session_id,"branchId":self.default_branch}),
                    OpeningRead::Permissions {
                        line: self.default_branch.clone(),
                        generation: self.moves,
                    },
                ));
            }
            for (method, params, kind) in reads {
                match self.client.send(method, params).await {
                    Ok(id) => self.opening_reads.push((id, kind)),
                    Err(error) => self.send(Update::Notice(format!("{method}: {error}"))),
                }
            }
            self.read_skills().await;
            self.context_stale = true;
            self.publish();
            Ok(())
        }
        .await;
        if let Err(error) = &result
            && !client::is_reconnectable_error(error)
        {
            self.pending_switch = None;
        }
        result
    }

    pub(super) async fn read_skills(&mut self) {
        if !self.client.offers("skills.catalog") {
            return;
        }
        let cwd = if self.session_id.is_empty() {
            self.options.workspace().as_str()
        } else if let Some(cwd) = self.session_cwd.as_deref() {
            cwd
        } else {
            self.send(Update::Notice(
                "Skills unavailable: the daemon did not report the Session workspace".into(),
            ));
            return;
        };
        match self.client.send("skills.catalog", json!({"cwd":cwd})).await {
            Ok(id) => self.opening_reads.push((id, OpeningRead::Skills)),
            Err(error) => self.send(Update::Notice(format!("skills.catalog: {error}"))),
        }
    }

    pub(super) fn opening_reply(
        &mut self,
        kind: OpeningRead,
        result: Result<Value, client::RpcError>,
    ) {
        match kind {
            OpeningRead::Catalog(model) => {
                if !self.model.as_ref().is_some_and(|current| {
                    current.provider_id == model.provider_id && current.model_id == model.model_id
                }) {
                    return;
                }
                let entry = result
                    .ok()
                    .and_then(|value| serde_json::from_value::<ProviderCatalogSnapshot>(value).ok())
                    .and_then(|snapshot| snapshot.catalog)
                    .and_then(|catalog| {
                        catalog
                            .models
                            .into_iter()
                            .find(|entry| entry.id == model.model_id)
                    });
                self.send(catalog_features(entry));
            }
            OpeningRead::Permissions { line, generation } => {
                if generation != self.moves || line != self.default_branch {
                    return;
                }
                let policy = result
                    .map_err(|error| error.to_string())
                    .and_then(|value| {
                        serde_json::from_value::<permission::State>(value)
                            .map_err(|error| error.to_string())
                    })
                    .map(|state| state.policy)
                    .map_err(|error| format!("permission: unavailable ({error})"));
                if policy.is_ok() {
                    self.permissions_pending = false;
                }
                self.send(Update::Permissions(policy));
            }
            OpeningRead::Skills => {
                if result
                    .as_ref()
                    .err()
                    .is_some_and(|error| error.code == -32601)
                {
                    self.send(Update::Skills(Vec::new()));
                    return;
                }
                match result.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<crate::commands::management::skills::Catalog>(value)
                        .map_err(|error| error.to_string())
                }) {
                    Ok(catalog) => self.send(Update::Skills(catalog.entries)),
                    Err(error) => self.send(Update::Notice(format!("Skills unavailable: {error}"))),
                }
            }
        }
    }

    pub(super) async fn model_features(&mut self, model: &ModelId) -> Update {
        catalog_features(self.catalog_entry(model).await)
    }

    pub(super) async fn catalog_entry(&mut self, model: &ModelId) -> Option<CatalogModel> {
        if !self.client.offers("provider.catalog") {
            return None;
        }
        let request = self.client.typed::<ProviderCatalogSnapshot>(
            "provider.catalog",
            json!({"providerId": model.provider_id,"modelId":model.model_id}),
        );
        let snapshot = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .ok()?
            .ok()?;
        snapshot
            .catalog?
            .models
            .into_iter()
            .find(|entry| entry.id == model.model_id)
    }

    pub(super) async fn compaction_window(
        &mut self,
        provider_id: &str,
        model_id: &str,
    ) -> Option<u64> {
        if let Some(model) = self
            .model
            .as_ref()
            .filter(|model| model.provider_id == provider_id && model.model_id == model_id)
            && let Some(window) = model
                .capability_snapshot
                .as_ref()
                .map(|snapshot| snapshot.capabilities.context_window)
        {
            return Some(window);
        }
        if self.client.offers("provider.catalog") {
            let model = ModelId {
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
            };
            if let Some(entry) = self.catalog_entry(&model).await {
                let declared = entry.capabilities.context_window;
                let window = match std::env::var("DIM_MAX_CONTEXT_TOKENS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|window| *window > 0)
                {
                    Some(startup) => Some(startup),
                    None => declared,
                };
                if let Some(window) = window {
                    return Some(window);
                }
            }
        }
        if !self.session_id.is_empty() {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct WindowUsage {
                context_window: f64,
            }
            if let Ok(usage) = self
                .client
                .typed::<WindowUsage>(
                    "session.context.usage",
                    json!({"sessionId": self.session_id, "branchId": self.default_branch}),
                )
                .await
                && usage.context_window.is_finite()
                && usage.context_window > 0.
            {
                return Some(usage.context_window as u64);
            }
        }
        None
    }

    pub(super) async fn attach(
        &mut self,
        session_id: String,
        kind: SwitchKind,
        register: bool,
    ) -> crate::Result<()> {
        let attached_session = self.invalidate_projection();
        self.enter(session_id, None, kind, attached_session, register)
            .await
    }

    pub(super) fn discard_stale_session_notices(&mut self, session_id: &str) {
        const LOSSY: [&str; 9] = [
            "session.event",
            "session.display",
            "session.state",
            "session.model.progress",
            "approval.request",
            "approval.cancelled",
            "approval.resolved",
            "session.notice",
            "session.lagged",
        ];
        self.client.notices.retain(|message| match message {
            Message::Notice { method, params } => {
                params["sessionId"].as_str() != Some(session_id)
                    || !LOSSY.contains(&method.as_str())
            }
            Message::Response { .. } => true,
        });
    }

    pub(super) async fn recover_or_fail(
        &mut self,
        cause: crate::Error,
        commands: &mut UnboundedReceiver<Command>,
        preparation: &mut tokio::task::JoinSet<Update>,
    ) -> ReconnectOutcome {
        if !client::is_reconnectable_error(&cause) {
            return ReconnectOutcome::Failed(cause);
        }
        let was_running = !self.session_id.is_empty()
            && (self.projection.running()
                || self.lines.values().any(|line| line.projection.running()));
        let was_interrupted = std::mem::take(&mut self.shutdown_interrupted);
        let focus_before = self.focus.clone();
        let old_instance = self.client.instance_id().to_owned();
        let config = self.client.connection_config().clone();
        preparation.abort_all();
        self.leaf_closed = None;
        self.ui_identity = None;
        self.ui_id = None;
        if let Some(node) = self.leaf_node.take() {
            let _ = node.dispose().await;
        }
        self.send(Update::Reconnecting);
        let budget = client::reconnect_budget();
        let deadline = Instant::now() + budget;
        let mut delay = client::RECONNECT_INITIAL_DELAY.min(budget);
        let mut next_attempt = Instant::now() + delay;
        let mut last_error = cause;
        loop {
            if Instant::now() >= deadline {
                return ReconnectOutcome::Failed(last_error);
            }
            let wake = next_attempt.min(deadline);
            tokio::select! {
                biased;
                command = commands.recv() => {
                    let Some(command) = command else {
                        return ReconnectOutcome::Exited;
                    };
                    match command {
                        Command::SubmitDraft { parts, .. } => {
                            self.send(Update::DraftNotSent {
                                parts,
                                message: "Reconnecting to App Server".into(),
                            });
                        }
                        Command::Submit { .. } => {
                            self.send(Update::SubmitNotSent("Reconnecting to App Server".into()));
                        }
                        Command::SubmitNow { .. } => {
                            self.send(Update::Stopped {
                                error: Some("Reconnecting to App Server".into()),
                            });
                        }
                        Command::ShellRun { run_id, .. } => {
                            self.send(Update::ShellDone {
                                run_id,
                                result: Err("Reconnecting to App Server".into()),
                            });
                        }
                        Command::ShellStop { run_id } => {
                            if let Some(shell) = &mut self.shell
                                && shell.run_id() == run_id
                            {
                                shell.set_stop_requested(true);
                            }
                        }
                        _ => {}
                    }
                }
                () = tokio::time::sleep_until(wake) => {
                    if Instant::now() >= deadline {
                        return ReconnectOutcome::Failed(last_error);
                    }
                    match client::reconnect_client(
                        &config,
                        &[dim_agent_types::SESSION_LAGGED_FEATURE],
                    )
                    .await
                    {
                        Ok(fresh) => {
                            self.client = fresh;
                            let restored = self
                                .restore_after_reconnect(
                                    &old_instance,
                                    &focus_before,
                                    was_running,
                                    was_interrupted,
                                )
                                .await;
                            match restored {
                                Ok(()) => return ReconnectOutcome::Restored,
                                Err(error) if client::is_reconnectable_error(&error) => {
                                    last_error = error;
                                }
                                Err(error) => return ReconnectOutcome::Failed(error),
                            }
                        }
                        Err(error) if client::is_reconnectable_error(&error) => {
                            if self.options.endpoint.is_some()
                                && client::is_endpoint_unavailable(&error)
                            {
                                return ReconnectOutcome::Failed(error);
                            }
                            if !client::is_endpoint_unavailable(&error) {
                                last_error = error;
                            }
                        }
                        Err(error) => return ReconnectOutcome::Failed(error),
                    }
                    delay = (delay * 2).min(client::RECONNECT_MAX_DELAY);
                    next_attempt = Instant::now() + delay;
                }
            }
        }
    }

    pub(super) async fn restore_after_reconnect(
        &mut self,
        old_instance: &str,
        focus_before: &str,
        was_running: bool,
        was_interrupted: bool,
    ) -> crate::Result<()> {
        let same_instance = self.client.instance_id() == old_instance;
        self.opening_reads.clear();
        self.catalog_request = None;
        self.active_sessions_request = None;
        self.requeue_interrupted_reads();
        self.directory_request = None;
        self.context_request = None;
        self.output_request = None;
        self.shell_list_request = None;
        self.repository_request = None;
        self.account_read = None;
        self.account_expiration_request = None;
        self.compact_requests.clear();
        self.question_responses.clear();
        self.approval_details.clear();
        let had_pending_shell_stop = !self.shell_stops.is_empty();
        self.shell_stops.clear();
        if had_pending_shell_stop && let Some(shell) = &mut self.shell {
            shell.set_stop_requested(true);
        }
        self.mcp_attempt = None;
        self.login = None;
        self.methods.clear();
        let can_drain = self.options.endpoint.is_none()
            && self.options.server.is_none()
            && self.client.offers("daemon.shutdown.drain");
        let environments_supported = self.client.offers("session.create.envs");
        self.send(Update::DaemonCapabilities {
            can_drain,
            environments_supported,
        });
        if let Some(pending) = self.pending_switch.clone() {
            let _ = self.invalidate_projection();
            self.enter(
                pending.session_id.clone(),
                pending.model,
                pending.kind,
                String::new(),
                pending.register,
            )
            .await?;
            if pending.kind == SwitchKind::Resumed
                && let Some(preset) = self.options.permission
                && self.client.supports(&permission::PRESET_METHODS)
            {
                let branch = self.default_branch.clone();
                if let Err(error) =
                    permission::select(&mut self.client, &pending.session_id, &branch, preset).await
                {
                    self.send(Update::Notice(format!(
                        "The permission preset was not applied: {error}"
                    )));
                }
            }
            self.restore_shell_after_reconnect(same_instance).await?;
            while let Some(notice) = self.client.next_buffered() {
                if let Err(error) = self.message(notice).await
                    && client::is_reconnectable_error(&error)
                {
                    return Err(error);
                }
            }
            self.publish();
            self.send(Update::Reconnected {
                same_instance,
                interrupted: false,
            });
            return Ok(());
        }
        if self.session_id.is_empty() {
            if let Some(shell) = self.shell.take() {
                self.send(Update::ShellDone {
                    run_id: shell.run_id().to_owned(),
                    result: Err("App Server connection closed".into()),
                });
            }
            self.report_command_boundary().await;
            if self.client.offers("session.model.preview") {
                let _ = self
                    .preview_model(Instant::now() + STARTUP_PREVIEW_BUDGET)
                    .await;
            }
            self.read_skills().await;
            self.send(Update::Reconnected {
                same_instance,
                interrupted: false,
            });
            return Ok(());
        }
        let caught = self.reattach_after_reconnect(same_instance).await?;
        self.restore_shell_after_reconnect(same_instance).await?;
        self.register_ui().await?;
        self.startup_pending = false;
        self.read_skills().await;
        while let Some(notice) = self.client.next_buffered() {
            if let Err(error) = self.message(notice).await
                && client::is_reconnectable_error(&error)
            {
                return Err(error);
            }
        }
        self.context_stale = true;
        self.publish();
        self.send(Update::Reconnected {
            same_instance,
            interrupted: !same_instance
                && self.focus == focus_before
                && (was_interrupted
                    || caught.turn_interrupted
                    || (was_running && !caught.turn_completed)),
        });
        Ok(())
    }

    pub(super) async fn restore_shell_after_reconnect(
        &mut self,
        same_instance: bool,
    ) -> crate::Result<()> {
        if self.shell.is_none() {
            return Ok(());
        }
        if !same_instance {
            if let Some(shell) = self.shell.take() {
                self.send(Update::ShellDone {
                    run_id: shell.run_id().to_owned(),
                    result: Err("App Server connection closed".into()),
                });
            }
            return Ok(());
        }
        if let Some(sequence) = self.shell.as_mut().and_then(ShellState::take_recorded) {
            let shell = self.shell.take().expect("shell");
            self.send(Update::ShellDone {
                run_id: shell.run_id().to_owned(),
                result: Ok(recorded_shell_result(sequence)),
            });
            return Ok(());
        }
        let still_running = if self.methods.contains("shell.list") {
            let run_id = self.shell.as_ref().expect("shell").run_id().to_owned();
            match self
                .client
                .typed::<ShellList>("shell.list", json!({"sessionId": self.session_id}))
                .await
            {
                Ok(list) => list.runs.iter().any(|run| run.run_id == run_id),
                Err(error) if client::is_reconnectable_error(&error) => return Err(error),
                Err(_) => false,
            }
        } else {
            false
        };
        if still_running {
            let shell = self
                .shell
                .take()
                .expect("shell")
                .into_detached(Instant::now() + SHELL_LIST_INTERVAL);
            let run_id = shell.run_id().to_owned();
            let retry_stop = shell.stop_requested();
            self.shell = Some(shell);
            if retry_stop {
                let params = json!({"sessionId": self.session_id, "runId": run_id});
                match self.client.send("shell.stop", params).await {
                    Ok(id) => self.shell_stops.push(id),
                    Err(error) => {
                        if client::is_reconnectable_error(&error) {
                            return Err(error);
                        }
                        self.send(Update::Notice(error.to_string()));
                    }
                }
            }
            return Ok(());
        }
        while let Some(notice) = self.client.next_buffered() {
            if let Err(error) = self.message(notice).await
                && client::is_reconnectable_error(&error)
            {
                return Err(error);
            }
        }
        if let Some(sequence) = self.shell.as_mut().and_then(ShellState::take_recorded) {
            let shell = self.shell.take().expect("shell");
            self.send(Update::ShellDone {
                run_id: shell.run_id().to_owned(),
                result: Ok(recorded_shell_result(sequence)),
            });
        } else if let Some(shell) = self.shell.take() {
            self.send(Update::ShellDone {
                run_id: shell.run_id().to_owned(),
                result: Err("App Server connection closed".into()),
            });
        }
        Ok(())
    }

    pub(super) fn adopt_default(
        &mut self,
        branch: String,
        root_configuration: Option<Configuration>,
        attached_has_default: bool,
    ) {
        if let Some(configuration) = &root_configuration {
            self.line_configurations.insert(
                ROOT_BRANCH_ID.into(),
                LineConfiguration {
                    sequence: 0,
                    configuration: configuration.clone(),
                },
            );
        }
        let seeded_root = !attached_has_default || branch == ROOT_BRANCH_ID;
        if self.default_branch == branch {
            if seeded_root && let Some(configuration) = root_configuration {
                self.model = Some(configuration);
            }
            return;
        }
        self.default_branch = branch;
        self.moves += 1;
        self.reset_inherited();
        self.directory_request = None;
        self.last_usage = None;
        self.context_request = None;
        self.context_stale = true;
        if self.default_branch != ROOT_BRANCH_ID {
            self.line_configurations.remove(&self.default_branch);
        }
        self.model_through = 0;
        self.unreadable_line = None;
        self.opening_reads
            .retain(|(_, read)| !matches!(read, OpeningRead::Permissions { .. }));
        if seeded_root && let Some(configuration) = root_configuration {
            self.model = Some(configuration.clone());
            self.send(Update::Ready(configuration));
        } else {
            self.model = None;
            self.send(Update::NoModel);
        }
        if self.client.supports(&permission::PRESET_METHODS) {
            self.permissions_pending = true;
            self.send(Update::PermissionsUnknown);
        }
    }

    pub(super) async fn adopt_default_model(&mut self) {
        let line = self.default_branch.clone();
        let mut adopted = self
            .line_configurations
            .get(&line)
            .map(|adopted| (adopted.sequence, Some(adopted.configuration.clone())));
        if adopted.is_none() && line != ROOT_BRANCH_ID {
            let through = self
                .task_history
                .get(&line)
                .and_then(|history| history.window.through)
                .into_iter()
                .chain(self.cursors.get(&line).copied())
                .max();
            adopted = self.line_configuration(&line, through).await;
        }
        if let Some((cutoff, configuration)) = adopted
            && line == self.default_branch
            && (self.model.is_none() || cutoff > self.model_through)
        {
            self.model_through = cutoff;
            if let Some(configuration) = configuration {
                self.model = Some(configuration.clone());
                self.line_configurations.insert(
                    line,
                    LineConfiguration {
                        sequence: cutoff,
                        configuration: configuration.clone(),
                    },
                );
                self.send(Update::Ready(configuration));
            }
        }
        if self.model.is_none() {
            self.send(Update::NoModel);
        }
    }

    pub(super) async fn request_default_permissions(&mut self, report_error: bool) {
        if !self.client.supports(&permission::PRESET_METHODS) {
            return;
        }
        self.opening_reads
            .retain(|(_, read)| !matches!(read, OpeningRead::Permissions { .. }));
        let params = json!({"sessionId": self.session_id, "branchId": self.default_branch});
        match self.client.send("session.permission.get", params).await {
            Ok(id) => self.opening_reads.push((
                id,
                OpeningRead::Permissions {
                    line: self.default_branch.clone(),
                    generation: self.moves,
                },
            )),
            Err(error) if report_error => self.send(Update::Notice(format!("permission: {error}"))),
            Err(_) => {}
        }
    }

    pub(super) async fn reattach_after_reconnect(
        &mut self,
        same_instance: bool,
    ) -> crate::Result<CatchUp> {
        if self.cursors.is_empty() {
            self.resync_session().await?;
            return Ok(CatchUp::default());
        }
        let session_id = self.session_id.clone();
        let mut params = json!({"sessionId": session_id});
        if self
            .client
            .supports(&["session.history.display", "session.history.detail"])
        {
            params["display"] = json!(true);
        }
        let attached: Attached = self.client.typed("session.attach", params).await?;
        self.projection.clear_approvals();
        for line in self.lines.values_mut() {
            line.projection.clear_approvals();
        }
        let configuration = attached.configuration();
        self.session_title = stored_title(attached.title.as_deref()).map(str::to_owned);
        self.title_revision = attached.title_revision;
        self.model_session = Some(session_id.clone());
        self.methods.clear();
        let offered = self.suggestion_offered().await;
        self.suggestion_methods = Some(offered);
        self.send(Update::SuggestionMethods(offered));
        self.report_command_boundary().await;
        self.read_session_envs().await;
        let mut directory = None;
        if self.client.supports(&["session.branches"]) {
            directory = Some(
                self.client
                    .typed("session.branches", json!({"sessionId": session_id}))
                    .await?,
            );
        }
        let next_default = next_default_branch(&attached, directory.as_ref());
        self.session_cwd = attached.cwd;
        let attached_has_default = attached.default_branch.is_some();
        self.adopt_default(next_default, configuration, attached_has_default);
        let mut chain = None;
        if let Some(directory) = directory {
            if self.default_branch != ROOT_BRANCH_ID {
                chain = Some(dim_client::window::ancestor_segments(
                    &directory,
                    &self.default_branch,
                ));
            }
            self.register_directory(directory);
        }
        if self.default_branch == ROOT_BRANCH_ID {
            self.reset_inherited();
        } else if let Some((segments, reaches_root)) = chain {
            if self.inherited.is_none() {
                self.reset_inherited();
            }
            if let Some(inherited) = &mut self.inherited {
                inherited.apply_chain(segments, reaches_root);
            }
        }
        let mut branches: Vec<String> = self.cursors.keys().cloned().collect();
        for branch in [
            Some(&self.focus),
            Some(&self.default_branch),
            self.side.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !branches.iter().any(|existing| existing == branch) {
                branches.push(branch.clone());
            }
        }
        let mut summary = CatchUp::default();
        let mut caught_through = std::collections::BTreeMap::new();
        for branch in branches {
            let last_seq = self.cursors.get(&branch).copied().unwrap_or(0);
            if last_seq == 0 {
                self.discover_branch(&branch);
                continue;
            }
            let caught = match self.catch_up_branch(&session_id, &branch, last_seq).await {
                Ok(caught) => caught,
                Err(error) if client::is_reconnectable_error(&error) => return Err(error),
                Err(_) => {
                    self.resync_session().await?;
                    return Ok(CatchUp::default());
                }
            };
            summary.turn_completed |= caught.turn_completed;
            summary.turn_interrupted |= caught.turn_interrupted;
            caught_through.insert(branch.clone(), caught.through);
            self.refresh_branch_inventory(&session_id, &branch, caught.through, same_instance)
                .await?;
            if let Some(history) = self.task_history.get_mut(&branch)
                && history.window_complete
                && !history.done
            {
                history.advance_inventory_through(caught.through);
            }
            if !same_instance && branch == self.default_branch && attached.turn_id.is_none() {
                if let Some(history) = self.task_history.get_mut(&branch) {
                    history.running = Some(false);
                }
                if let Some(transcript) =
                    transcript_mut(&mut self.projection, &mut self.lines, &branch)
                {
                    transcript.set_running(false);
                }
            }
        }
        let followed = self.following_default && self.focus != self.default_branch;
        if followed {
            self.focus = self.default_branch.clone();
            self.side = self.side.take().filter(|side| side != &self.focus);
        }
        let mut reread = Vec::new();
        for line in std::iter::once(&self.focus).chain(self.side.as_ref()) {
            let complete = self.task_history.get(line).is_some_and(|history| {
                history.window_complete && (history.done || self.cursors.contains_key(line))
            });
            if (followed && line == &self.focus) || !complete {
                reread.push(line.clone());
            }
        }
        self.read_lines_from_start(&reread);
        for line in &reread {
            let through = caught_through.get(line).copied().or_else(|| {
                dim_client::wire::resume_cursor(
                    attached.default_branch.as_ref(),
                    attached.sequence,
                    line,
                )
                .filter(|_| line == &self.default_branch)
            });
            if let Some(through) = through
                && let Some(history) = self.task_history.get_mut(line)
            {
                history.window.through = Some(through);
            }
        }
        self.rearm_incomplete_branches();
        if self.model.is_none()
            && self.default_branch != ROOT_BRANCH_ID
            && (self.focus != self.default_branch
                || self
                    .task_history
                    .get(&self.default_branch)
                    .is_some_and(|history| history.window_complete))
        {
            self.adopt_default_model().await;
        }
        self.request_default_permissions(false).await;
        self.reset_loops();
        self.begin_inherited();
        self.changed();
        Ok(summary)
    }

    pub(super) async fn catch_up_branch(
        &mut self,
        session_id: &str,
        branch: &str,
        start_after: u64,
    ) -> crate::Result<CatchUp> {
        let display = self
            .client
            .supports(&["session.history.display", "session.history.detail"]);
        let mut after = start_after;
        let mut fixed_through = None;
        let mut turn_completed = false;
        let mut turn_interrupted = false;
        loop {
            let mut params = json!({
                "sessionId": session_id,
                "branchId": branch,
                "after": after,
                "limit": 200,
            });
            if let Some(through) = fixed_through {
                params["through"] = json!(through);
            }
            let page: dim_client::wire::History = if display {
                self.client
                    .typed::<dim_client::wire::DisplayPage>("session.history.display", params)
                    .await?
                    .into()
            } else {
                self.client.typed("session.history", params).await?
            };
            let next = page.next(after, fixed_through)?;
            fixed_through = Some(page.through);
            for value in page.events {
                let event: Event = serde_json::from_value(value)?;
                if let EventContent::TurnEnd(data) = &event.content {
                    match data.outcome {
                        dim_agent_types::TurnOutcome::Completed { .. } => turn_completed = true,
                        dim_agent_types::TurnOutcome::Cancelled { .. }
                        | dim_agent_types::TurnOutcome::Failed { .. } => turn_interrupted = true,
                    }
                }
                self.replay(branch, event);
            }
            match next {
                Some(cursor) => after = cursor,
                None => {
                    return Ok(CatchUp {
                        through: page.through,
                        turn_completed,
                        turn_interrupted,
                    });
                }
            }
        }
    }

    pub(super) async fn refresh_branch_inventory(
        &mut self,
        session_id: &str,
        branch: &str,
        through: u64,
        same_instance: bool,
    ) -> crate::Result<()> {
        self.projection.clear_inventory(branch);
        if let Some(line) = self.lines.get_mut(branch) {
            line.projection.clear_inventory(branch);
        }
        for &method in &inventory::METHODS {
            if !same_instance && method == "session.question.pending" {
                continue;
            }
            if !self.methods.contains(method) {
                continue;
            }
            if matches!(
                method,
                "session.exec.finished" | "session.collaboration.finished"
            ) {
                continue;
            }
            let mut cursor: Option<Value> = None;
            loop {
                let mut params = json!({"sessionId": session_id, "branchId": branch});
                if method == "session.input.pending" {
                    if !self
                        .client
                        .supports(&["session.input.pending.blockPresence"])
                    {
                        break;
                    }
                    params["includeBlockPresence"] = json!(true);
                }
                if method != "session.goal.get" {
                    params["through"] = json!(through);
                }
                if let Some(after) = &cursor {
                    params["after"] = after.clone();
                }
                let value = match self.client.rpc(method, params).await {
                    Ok(value) => value,
                    Err(error) if client::is_reconnectable_error(&error) => return Err(error),
                    Err(_) => break,
                };
                match self.apply_inventory(branch, through, method, value) {
                    Ok(Some(next)) => cursor = Some(next),
                    Ok(None) | Err(_) => break,
                }
            }
        }
        Ok(())
    }

    pub(super) async fn resync_session(&mut self) -> crate::Result<()> {
        if self.session_id.is_empty() {
            return Ok(());
        }
        let session_id = self.session_id.clone();
        let mut params = json!({"sessionId": session_id});
        if self
            .client
            .supports(&["session.history.display", "session.history.detail"])
        {
            params["display"] = json!(true);
        }
        let attached: Attached = self.client.typed("session.attach", params).await?;
        self.discard_stale_session_notices(&session_id);
        if self.methods.is_empty() {
            let offered = self.suggestion_offered().await;
            self.suggestion_methods = Some(offered);
            self.send(Update::SuggestionMethods(offered));
        }
        let directory: Option<dim_client::wire::BranchDirectory> =
            if self.client.supports(&["session.branches"]) {
                Some(
                    self.client
                        .typed("session.branches", json!({"sessionId": session_id}))
                        .await?,
                )
            } else {
                None
            };
        self.apply_resync(attached, directory).await
    }

    pub(super) async fn apply_resync(
        &mut self,
        attached: Attached,
        directory: Option<dim_client::wire::BranchDirectory>,
    ) -> crate::Result<()> {
        let focus = self.focus.clone();
        let side = self.side.clone();
        let configuration = attached.configuration();
        let attached_has_default = attached.default_branch.is_some();
        let next_default = next_default_branch(&attached, directory.as_ref());
        self.session_title = stored_title(attached.title.as_deref()).map(str::to_owned);
        self.title_revision = attached.title_revision;
        self.session_cwd = attached.cwd;
        self.model_session = Some(self.session_id.clone());
        self.projection = Projection::default();
        self.lines.clear();
        self.task_history.clear();
        self.task_history_queue.clear();
        self.task_history_request = None;
        self.cursors.clear();
        self.tool_origins.clear();
        self.line_configurations.clear();
        self.watch_task_output(None);
        self.unreadable_line = None;
        self.adopt_default(next_default, configuration, attached_has_default);
        if let Some(directory) = directory {
            self.register_directory(directory);
        }
        self.directory_request = None;
        let default_branch = self.default_branch.clone();
        self.discover_branch(&default_branch);
        self.focus = if !self.following_default
            && (focus == ROOT_BRANCH_ID || self.task_history.contains_key(&focus))
        {
            focus
        } else {
            if !self.following_default {
                self.focus_reset_revision += 1;
            }
            self.following_default = true;
            self.default_branch.clone()
        };
        self.side = side
            .filter(|side| side != &self.focus)
            .filter(|side| side == &self.default_branch || self.task_history.contains_key(side));
        self.reset_inherited();
        let visible: Vec<String> = std::iter::once(self.focus.clone())
            .chain(self.side.clone().filter(|side| side != &self.focus))
            .collect();
        self.read_lines_from_start(&visible);
        if let Some(cursor) = dim_client::wire::resume_cursor(
            attached.default_branch.as_ref(),
            attached.sequence,
            &self.focus,
        ) && let Some(history) = self.task_history.get_mut(&self.focus)
        {
            history.window.through = Some(cursor);
        }
        if self.permissions_pending
            && !self.opening_reads.iter().any(|(_, read)| {
                matches!(
                    read,
                    OpeningRead::Permissions { line, generation }
                        if line == &self.default_branch && *generation == self.moves
                )
            })
        {
            self.request_default_permissions(false).await;
        }
        self.reset_loops();
        self.poll_task_history().await?;
        self.changed();
        Ok(())
    }

    pub(super) async fn save_isolation(
        &mut self,
        expected_revision: String,
        sandbox: bool,
        network: bool,
    ) {
        if self.isolation_preserved.is_none() {
            match self
                .client
                .typed::<serde_json::Value>(
                    "settings.read",
                    json!({"source": "execution", "scope": "user"}),
                )
                .await
            {
                Ok(value) => self.isolation_preserved = Some(execution_preserved(&value)),
                Err(error) => {
                    self.send(Update::Isolation(Err(error.to_string())));
                    return;
                }
            }
        }
        let document =
            isolation_update_document(sandbox, network, self.isolation_preserved.as_ref());
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.update",
                json!({
                    "source": "execution",
                    "scope": "user",
                    "expectedRevision": expected_revision,
                    "document": document,
                }),
            )
            .await;
        let saved = response.is_ok();
        if let Ok(value) = &response {
            self.isolation_preserved = Some(execution_preserved(value));
        }
        let conflict = matches!(
            &response,
            Err(error) if client::app_error(error) == Some("settings_conflict")
        );
        if saved {
            self.report_sandbox_backend().await;
        }
        self.send(Update::Isolation(
            response
                .map_err(|error| error.to_string())
                .and_then(execution_snapshot),
        ));
        if conflict {
            self.read_isolation().await;
            self.report_sandbox_backend().await;
        }
    }

    pub(super) async fn query_auto_review_models(
        &mut self,
        decision_only: bool,
    ) -> Vec<crate::model::session::AutoReviewModelOption> {
        if !self.client.supports(&["provider.models.query"]) {
            return Vec::new();
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModelRowWire {
            provider_id: String,
            provider_name: String,
            disabled: bool,
            model: ModelInfoWire,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModelInfoWire {
            id: String,
            name: String,
            #[serde(default)]
            unavailable_reason: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModelPageWire {
            models: Vec<ModelRowWire>,
            #[serde(default)]
            next: Option<dim_agent_types::ModelId>,
        }
        let mut options = Vec::new();
        let mut after: Option<dim_agent_types::ModelId> = None;
        for _ in 0..4 {
            let mut params = if decision_only {
                json!({"decisionOnly": true, "limit": 128})
            } else {
                json!({"selectableOnly": true, "limit": 128})
            };
            if let Some(cursor) = &after {
                params["after"] = json!(cursor);
            }
            let Ok(page) = self
                .client
                .typed::<ModelPageWire>("provider.models.query", params)
                .await
            else {
                break;
            };
            for row in page.models {
                if row.disabled || (!decision_only && row.model.unavailable_reason.is_some()) {
                    continue;
                }
                let label = if row.model.name.trim().is_empty() {
                    row.model.id.clone()
                } else {
                    row.model.name
                };
                options.push(crate::model::session::AutoReviewModelOption {
                    id: dim_agent_types::ModelId {
                        provider_id: row.provider_id,
                        model_id: row.model.id,
                    },
                    label,
                    provider_name: row.provider_name,
                });
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        options
    }

    pub(super) async fn read_auto_review(&mut self) {
        if !self.client.supports(&["settings.read", "settings.update"]) {
            self.send(Update::AutoReview(Err(
                "This daemon does not support auto-review settings".into(),
            )));
            return;
        }
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.read",
                json!({"source": "approval-review", "scope": "user"}),
            )
            .await
            .map_err(|error| error.to_string());
        let parsed = response.and_then(|value| {
            let revision = value["revision"]
                .as_str()
                .ok_or_else(|| "Invalid auto-review settings reply".to_owned())?
                .to_owned();
            let config = parse_auto_review_document(value["document"].clone())?;
            Ok((revision, config))
        });
        match parsed {
            Ok((revision, config)) => {
                let models = self.query_auto_review_models(false).await;
                let decision_models = self.query_auto_review_models(true).await;
                self.send(Update::AutoReview(Ok(
                    crate::model::session::AutoReviewSnapshot {
                        revision,
                        model: config.model,
                        decision_model: config.decision_model,
                        models,
                        decision_models,
                    },
                )));
            }
            Err(error) => self.send(Update::AutoReview(Err(error))),
        }
    }

    pub(super) async fn save_auto_review(
        &mut self,
        expected_revision: String,
        model: Option<dim_agent_types::ModelId>,
        decision_model: Option<dim_agent_types::ModelId>,
    ) {
        let mut document = serde_json::Map::new();
        if let Some(model) = model {
            document.insert("model".into(), json!(model));
        }
        if let Some(decision_model) = decision_model {
            document.insert("decisionModel".into(), json!(decision_model));
        }
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.update",
                json!({
                    "source": "approval-review",
                    "scope": "user",
                    "expectedRevision": expected_revision,
                    "document": document,
                }),
            )
            .await
            .map_err(|error| error.to_string());
        match response {
            Ok(value) => {
                let parsed = (|| -> Result<_, String> {
                    let revision = value["revision"]
                        .as_str()
                        .ok_or_else(|| "Invalid auto-review settings reply".to_owned())?
                        .to_owned();
                    let config = parse_auto_review_document(value["document"].clone())?;
                    Ok((revision, config))
                })();
                match parsed {
                    Ok((revision, config)) => {
                        let models = self.query_auto_review_models(false).await;
                        let decision_models = self.query_auto_review_models(true).await;
                        self.send(Update::AutoReview(Ok(
                            crate::model::session::AutoReviewSnapshot {
                                revision,
                                model: config.model,
                                decision_model: config.decision_model,
                                models,
                                decision_models,
                            },
                        )));
                    }
                    Err(error) => self.send(Update::AutoReview(Err(error))),
                }
            }
            Err(error) => self.send(Update::AutoReview(Err(error))),
        }
    }

    pub(super) async fn suggestion_offered(&mut self) -> bool {
        if !self.client.offers("session.methods") {
            return false;
        }
        match self
            .client
            .typed::<dim_client::wire::MethodTable>(
                "session.methods",
                json!({"sessionId": self.session_id}),
            )
            .await
        {
            Ok(table) => {
                self.methods = table.methods.into_iter().map(|decl| decl.name).collect();
                self.methods.contains("session.suggestion.request")
            }
            Err(_) => false,
        }
    }
}
