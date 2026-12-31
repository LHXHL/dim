use super::*;

impl App {
    pub(super) fn report_reply(
        &mut self,
        panel: u64,
        reply: crate::projection::report::Reply,
        open: impl FnOnce(&str) -> bool,
    ) {
        let action = if let Some(Prompt::Report(report)) = &mut self.prompt
            && report.id == panel
        {
            report.reply(reply, std::path::Path::new(&self.cwd_key), open)
        } else if let crate::projection::report::Reply::Prepared(session, prepared) = reply {
            Some(crate::projection::report::Action::Cancel {
                draft: crate::projection::report::Draft {
                    session,
                    report_id: prepared.report_id,
                    plan_id: prepared.plan.plan_id,
                },
                generation: false,
            })
        } else {
            None
        };
        if let Some(action) = action {
            self.host
                .send(Command::Report(crate::projection::report::Request {
                    panel,
                    action,
                }));
        }
    }

    pub(super) fn apply(&mut self, update: Update) {
        let menu_panel = self.prompt.as_ref().is_some_and(Self::command_panel);
        self.apply_update(update);
        if menu_panel
            && self.palette_return.is_some()
            && !self.prompt.as_ref().is_some_and(Self::command_panel)
        {
            self.palette_return = None;
        }
    }

    pub(super) fn apply_update(&mut self, update: Update) {
        match update {
            Update::Withdrawn(input) => {
                self.dismiss_suggestion();
                match &mut self.send_now {
                    Some(pending) if !pending.draft_lost => {
                        pending.at = self
                            .composer
                            .with_saved_draft(&mut pending.draft, |composer| {
                                composer.restore_at(pending.at, input)
                            });
                        if pending.in_composer
                            && let Some(draft) = pending.draft.as_deref()
                        {
                            self.composer.put_draft(draft.clone());
                        }
                    }
                    Some(_) => {}
                    None => self.composer.restore(input),
                }
            }
            Update::Stopped { error } => {
                let Some(pending) = self.send_now.take() else {
                    if let Some(error) = error {
                        self.notices.push(error);
                    }
                    return;
                };
                if pending.submit_cancelled {
                    if !pending.in_composer {
                        self.keep_send_now_draft(pending.draft);
                    }
                    if let Some(error) = error {
                        self.notices.push(error);
                    }
                    return;
                }
                if let Some(error) = error {
                    if !pending.in_composer {
                        self.keep_send_now_draft(pending.draft);
                    }
                    let error = crate::sanitize::safe_line(&error);
                    let text = if pending.draft_lost {
                        tf("Send now failed: {error}", &[("error", &error)])
                    } else {
                        tf(
                            "Send now failed: {error}; the draft was kept",
                            &[("error", &error)],
                        )
                    };
                    self.notices.push(text);
                    return;
                }
                debug_assert!(
                    !self.insertion_pending(),
                    "a read started while a send-now was settling"
                );
                if self.insertion_pending() {
                    if !pending.in_composer {
                        self.keep_send_now_draft(pending.draft);
                    }
                    self.set_notice(t("Send now is waiting for the insertion before sending"));
                    return;
                }
                self.submit_send_now(pending);
            }
            Update::CopyToTerminal(text) => self.terminal_requests.push(TerminalRequest::Copy {
                text,
                shortened: false,
            }),
            Update::Exported { format, path } => self.notices.push(tf(
                "Exported {format}: {path}",
                &[
                    ("format", format.label()),
                    ("path", &crate::sanitize::safe(&path.display().to_string())),
                ],
            )),
            Update::Ready(configuration) => {
                let switched = self.compaction_adopted.as_ref().is_some_and(|shown| {
                    configuration.provider_id != shown.provider_id
                        || configuration.model_id != shown.model_id
                });
                self.compaction_adopted = Some(configuration.clone());
                self.label = Some(ModelLabel::new(&configuration));
                let open = matches!(&self.prompt, Some(Prompt::Settings(_)));
                if switched {
                    self.compaction_setting = None;
                }
                if open {
                    self.host.send(Command::ReadCompactionSetting);
                }
                let row = self.compaction_row();
                if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                    if switched {
                        panel.cancel_compaction_edit();
                    }
                    if let Some(row) = row {
                        panel.set_compaction(row);
                    } else {
                        panel.set_compaction_unavailable();
                    }
                }
            }
            Update::NoModel => {
                if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                    panel.cancel_compaction_edit();
                    panel.set_compaction_unavailable();
                }
                self.compaction_setting = None;
                self.compaction_adopted = None;
                self.label = None;
            }
            Update::ModelFeatures {
                images,
                service_tiers,
            } => {
                self.composer.set_accepts_images(images);
                self.service_tiers = service_tiers;
            }
            Update::LineRefusal {
                projection_id,
                branch_id,
                text,
            } => {
                let shown = match &mut self.prompt {
                    Some(Prompt::Lines(panel)) => {
                        panel.refuse(projection_id, &branch_id, text.clone())
                    }
                    _ => false,
                };
                if !shown {
                    self.set_notice(text);
                }
            }
            Update::Snapshot(snapshot) => {
                let was_running = self.running();
                let switched = self
                    .snapshot
                    .as_ref()
                    .is_some_and(|shown| shown.focus != snapshot.focus);
                let manual = self.snapshot.as_ref().is_some_and(|shown| {
                    shown.focus_reset_revision != snapshot.focus_reset_revision
                });
                if switched {
                    self.switch_line(snapshot.focus.clone(), manual);
                } else if self
                    .snapshot
                    .as_ref()
                    .is_some_and(|shown| shown.window_error.is_some())
                    && snapshot.window_error.is_none()
                {
                    self.rearm_window();
                }
                if let Some(Prompt::Tasks(panel)) = &mut self.prompt {
                    if panel.projection_id == snapshot.projection_id {
                        panel.set_tasks(&snapshot);
                    } else {
                        self.prompt = None;
                    }
                }
                if let Some(Prompt::Lines(panel)) = &mut self.prompt {
                    if panel.current(&snapshot) {
                        panel.set_lines(&snapshot);
                    } else {
                        self.prompt = None;
                    }
                }
                if let Some(Prompt::Timeline(panel)) = &mut self.prompt {
                    if panel.current(&snapshot) {
                        panel.set_rows(&snapshot);
                    } else {
                        self.prompt = None;
                    }
                }
                if let Some(Prompt::Queue(panel)) = &mut self.prompt {
                    if panel.current(&snapshot) {
                        panel.set_rows(&snapshot);
                    } else {
                        self.prompt = None;
                    }
                }
                self.runs.observe(&snapshot);
                if self.snapshot.as_ref().is_none_or(|shown| {
                    shown.projection_id != snapshot.projection_id
                        || shown.stream_revision != snapshot.stream_revision
                }) {
                    self.stream_seed += 1;
                }
                let earlier = snapshot.earlier;
                let previous = self.snapshot.replace(*snapshot);
                if let Some(current) = self.snapshot.as_ref() {
                    if let Some(opening) = &mut self.line_draft
                        && opening.session_id == current.session_id
                    {
                        opening.projection_id = current.projection_id;
                    }
                    if let Some((Some(opening), _)) = &mut self.palette_line_stash
                        && opening.session_id == current.session_id
                    {
                        opening.projection_id = current.projection_id;
                    }
                }
                self.restore_retained_upload();
                self.follow_floors(previous.as_ref());
                if self.reveal_pending {
                    self.reveal_pending = !self.reveal_earlier()
                        && (earlier == Earlier::Reading
                            || earlier == Earlier::Unread
                                && previous
                                    .as_ref()
                                    .is_some_and(|s| s.earlier == Earlier::Unread));
                }
                self.refresh_compactions();
                self.refresh_cards();
                self.refresh_tool_origins();
                self.sync_tool_origins();
                if self.running() && !was_running {
                    self.run_started = Some(Instant::now());
                    self.last_pulse = 0;
                }
                if !self.running() {
                    self.run_started = None;
                    self.queue_rows = 0;
                }
                self.sync_prompt();
                self.sync_line_title();
                self.composer.set_context(self.context());
                self.queue_notification(was_running && !switched);
                self.queue_background_notifications();
            }
            Update::QuestionReply {
                session_id,
                call,
                reply,
            } => {
                if session_id == self.session_id
                    && let Some(Prompt::Ask(prompt)) = &mut self.prompt
                    && prompt.call == call
                {
                    match reply {
                        crate::model::question::Reply::Accepted => {}
                        crate::model::question::Reply::NotPending => {
                            prompt.sending = false;
                            prompt.error =
                                Some(t("Question not ready; press Enter to send again").to_owned());
                        }
                        crate::model::question::Reply::Rejected(error)
                        | crate::model::question::Reply::Failed(error) => {
                            prompt.sending = false;
                            prompt.error = Some(error);
                        }
                    }
                }
            }
            Update::TaskOutput {
                projection_id,
                target,
                text,
                state,
            } => {
                if let Some(Prompt::Tasks(panel)) = &mut self.prompt
                    && panel.projection_id == projection_id
                {
                    panel.output(&target, text, state);
                }
            }
            Update::MemberConversation {
                projection_id,
                session_id,
                target,
                snapshot,
                state,
                model,
                context,
            } => {
                if let Some(Prompt::Tasks(panel)) = &mut self.prompt
                    && panel.projection_id == projection_id
                    && panel
                        .member_target()
                        .is_some_and(|(_, current)| current == target)
                {
                    panel.member(&session_id, snapshot, state, model, context);
                }
            }
            Update::FilesChanged(count) => {
                self.notices.push(tf(
                    "files changed  {count}",
                    &[("count", &count.to_string())],
                ));
            }
            Update::Switched {
                session_id,
                kind,
                cwd,
            } => {
                if !session_id.is_empty() {
                    self.unsent = None;
                }
                self.show_workspace(cwd.as_deref());
                self.switch_session(session_id, kind)
            }
            Update::Skills(entries) => {
                self.composer.set_skills(
                    entries
                        .into_iter()
                        .filter(|entry| entry.can_use())
                        .map(|entry| crate::ui::composer::palette::Skill {
                            name: entry.name,
                            description: entry.description,
                            display_name: None,
                            display_description: None,
                        })
                        .collect(),
                );
            }
            Update::Sessions { id, paged, result } => {
                if let Some(Prompt::Sessions(panel)) = &mut self.prompt {
                    panel.page(&id, paged, result);
                }
            }
            Update::ActiveSessions { id, result } => {
                if let Some(Prompt::Sessions(panel)) = &mut self.prompt {
                    panel.active_sessions(&id, result);
                }
            }
            Update::RepositoryWorkspaces { picker, workspaces } => {
                if let Some(Prompt::Sessions(panel)) = &mut self.prompt
                    && panel.id == picker
                {
                    panel.repository(&self.cwd_key, workspaces);
                }
            }
            Update::Toast(text) => self.set_notice(text),
            Update::Reportable { error, show_error } => {
                let hint = t(crate::projection::report::HINT);
                let text = if show_error {
                    format!("{}\n{hint}", crate::sanitize::safe_line(&error.message))
                } else {
                    hint.to_owned()
                };
                if show_error
                    || !matches!(
                        error.operation,
                        crate::projection::report::Operation::ModelGeneration
                    )
                {
                    self.reports.push(Block::Status {
                        text,
                        tone: Tone::Warning,
                    });
                }
                if self.session_id.is_empty()
                    && matches!(
                        error.operation,
                        crate::projection::report::Operation::SessionRead
                    )
                {
                    self.report_error = Some(error);
                }
            }
            Update::ReportReply { panel, reply } => {
                self.report_reply(panel, reply, crate::commands::browser::open)
            }
            Update::Report { text, warning } => self.reports.push(Block::Status {
                text,
                tone: if warning { Tone::Warning } else { Tone::Muted },
            }),
            Update::Web { enabled, open, url } => {
                if enabled && open {
                    match url {
                        Some(url) => self.reports.push(Block::Status {
                            text: format!("Web interface on: {url}"),
                            tone: Tone::Muted,
                        }),
                        None => self.notices.push("Web interface is on".to_owned()),
                    }
                } else if open {
                    self.notices.push(
                        "Web switch off; the entry is still held by another client".to_owned(),
                    );
                } else {
                    self.notices.push("Web interface off".to_owned());
                }
            }
            Update::Permissions(policy) => match policy {
                Ok(policy) => {
                    if let Some(Prompt::Approvals(panel)) = &mut self.prompt {
                        panel.set_policy(Some(&policy));
                    }
                    self.permission_policy = Some(policy);
                    if let Some(Prompt::Settings(panel)) = &self.prompt {
                        self.open_settings(panel.selected());
                    }
                }
                Err(error) => {
                    self.notices.push(error);
                    self.show_permission_unknown();
                }
            },
            Update::PermissionsUnknown => self.show_permission_unknown(),
            Update::ToolMode {
                mode,
                effective,
                available,
                saved,
            } => {
                if saved
                    && let Some(error) = crate::client::configure::save_tool_mode(&self.home, &mode)
                {
                    self.notices.push(format!("Tool mode not saved: {error}"));
                }
                self.tool_mode = mode;
                self.tool_mode_effective = effective;
                self.tool_mode_available = available;
                if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                    let effective =
                        (!self.session_id.is_empty()).then_some(self.tool_mode_effective.as_str());
                    panel.set_tool_mode(&tool_mode_row(
                        &self.tool_mode,
                        effective,
                        &self.tool_mode_available,
                    ));
                }
            }
            Update::SessionEnvironments(envs) => {
                if envs.is_some() {
                    self.environments_supported = true;
                }
                self.session_envs = envs;
                if let Some(Prompt::Env(panel)) = &mut self.prompt {
                    panel.update_session(self.session_envs.as_ref());
                } else if let Some(Prompt::Permission(prompt)) = &mut self.prompt {
                    prompt.set_environments_supported(
                        self.environments_supported || self.session_envs.is_some(),
                    );
                }
            }
            Update::EnvironmentsPanel { session, available } => {
                if session.is_some() {
                    self.session_envs = session;
                }
                if let Some(Prompt::Env(panel)) = &mut self.prompt {
                    panel.update(
                        self.session_envs.as_ref(),
                        available.as_deref().map_err(Clone::clone),
                    );
                }
            }
            Update::PermissionSelected(preset) => {
                if let Some(error) = crate::ui::config::write(
                    &self.home,
                    "permission",
                    serde_json::json!(crate::args::permission::name(preset)),
                ) {
                    self.set_notice(format!(
                        "Permission: {} applied, but default could not be saved: {error}",
                        crate::args::permission::name(preset)
                    ));
                }
            }
            Update::Providers(providers) => {
                if let Some(Prompt::Providers(panel)) = &mut self.prompt {
                    panel.set_providers(providers);
                }
            }
            Update::Plugins(plugins) => {
                if let Some(Prompt::Plugins(panel)) = &mut self.prompt {
                    panel.set_items(plugins);
                }
            }
            Update::PluginResult {
                action,
                result,
                plugins,
            } => {
                if let Some(Prompt::Plugins(panel)) = &mut self.prompt {
                    panel.set_result(&action, result, plugins);
                }
            }
            Update::Runtimes {
                result,
                runtimes,
                plugins,
            } => {
                if let Some(Prompt::Runtime(panel)) = &mut self.prompt {
                    panel.set(result, runtimes, plugins);
                }
            }
            Update::Management(reply) => {
                let named = self.take_named(&reply.request);
                let creating = matches!(reply.request.action, ManagementAction::Add { .. });
                let write = match &reply.request.action {
                    ManagementAction::Add { .. } | ManagementAction::Save { .. } => true,
                    ManagementAction::Run { document, .. } => document.is_some(),
                    _ => false,
                };
                let reload = reply.request.action == ManagementAction::Reload;
                if reload {
                    self.management_edits
                        .retain(|kept| kept.area != reply.request.area);
                }
                let settled = if write {
                    self.take_draft(&reply.request)
                } else {
                    None
                };
                let same_area = matches!(
                    &self.prompt,
                    Some(Prompt::Management(panel)) if panel.area() == &reply.request.area
                );
                if same_area {
                    let Some(Prompt::Management(panel)) = &mut self.prompt else {
                        unreachable!("the matched prompt is a management panel")
                    };
                    panel.set_result(&reply);
                    if let Some(settled) = settled {
                        match &reply.result {
                            ManagementResult::Refused(ManagementRefusal::Conflict { .. })
                                if creating =>
                            {
                                panel.conflicted(
                                    &reply.request.area,
                                    true,
                                    &settled.draft.path().display().to_string(),
                                );
                                self.hold_draft(settled);
                            }
                            ManagementResult::Refused(ManagementRefusal::Conflict { .. }) => {
                                panel.conflicted(
                                    &reply.request.area,
                                    false,
                                    &settled.draft.path().display().to_string(),
                                );
                            }
                            ManagementResult::Refused(_) => {
                                panel.kept(
                                    &reply.request.area,
                                    &settled.draft.path().display().to_string(),
                                );
                                self.hold_draft(settled);
                            }
                            _ => settled.draft.remove(),
                        }
                    }
                } else if write {
                    match (&reply.result, settled) {
                        (ManagementResult::Refused(error), Some(settled)) => {
                            let where_it_is = tf(
                                "Your text is kept in {path}.",
                                &[("path", &settled.draft.path().display().to_string())],
                            );
                            self.set_notice(format!("{error} {where_it_is}"));
                            if creating
                                || matches!(
                                    &reply.result,
                                    ManagementResult::Refused(ManagementRefusal::Refused(_))
                                )
                            {
                                self.hold_draft(settled);
                            }
                        }
                        (ManagementResult::Refused(error), None) => {
                            self.set_notice(error.to_string())
                        }
                        (result, Some(settled)) => {
                            settled.draft.remove();
                            let note = reported_note(result).map_or_else(
                                || {
                                    management::applied_line(
                                        &reply.request.action,
                                        named.as_deref(),
                                    )
                                },
                                str::to_owned,
                            );
                            let read_error = match result {
                                ManagementResult::Applied { read_error, .. } => {
                                    Some(read_error.as_str())
                                }
                                _ => None,
                            };
                            self.set_notice(management_notice(&note, read_error));
                        }
                        (_, None) => {}
                    }
                } else if reload {
                    match &reply.result {
                        ManagementResult::View { view, .. } => {
                            let text = crate::ui::management_panel::reloaded(
                                &reply.request.area,
                                view.as_ref(),
                            );
                            self.reports.push(Block::Status {
                                text,
                                tone: Tone::Muted,
                            });
                        }
                        ManagementResult::Applied { note, read_error } => {
                            let line = note.clone().unwrap_or_else(|| {
                                management::applied_line(&reply.request.action, None)
                            });
                            self.set_notice(management_notice(&line, Some(read_error)))
                        }
                        ManagementResult::Refused(error) => self.set_notice(error.to_string()),
                        ManagementResult::Detail(_) => {}
                    }
                } else if let Some(note) = reported_note(&reply.result) {
                    let read_error = match &reply.result {
                        ManagementResult::Applied { read_error, .. } => Some(read_error.as_str()),
                        _ => None,
                    };
                    self.set_notice(management_notice(note, read_error));
                } else if let ManagementResult::Applied {
                    note: None,
                    read_error,
                } = &reply.result
                {
                    let line = management::applied_line(&reply.request.action, named.as_deref());
                    self.set_notice(management_notice(&line, Some(read_error)));
                }
            }
            Update::Login(account) => {
                if let Ok(account) = &account {
                    self.signed_in = account.is_some();
                    let issuer = account.as_ref().map(|account| account.issuer.clone());
                    if self.account_issuer != issuer {
                        self.account_issuer = issuer;
                        let mut reflow = false;
                        for block in &mut self.history {
                            if let Block::Error {
                                details: Some(details),
                                plan_links: cached_links,
                                ..
                            } = block
                                && let Some(plan) = details.plan_recovery
                            {
                                let links = plan_links(plan, self.account_issuer.as_deref());
                                if *cached_links != links {
                                    *cached_links = links;
                                    reflow = true;
                                }
                            }
                        }
                        if reflow {
                            self.request_reflow();
                        }
                    }
                }
                let signed_in = matches!(account, Ok(Some(_)));
                let dim = match &mut self.prompt {
                    Some(Prompt::Login(view)) => {
                        view.set_account(account);
                        Some(DIM_OAUTH_ID.to_owned())
                    }
                    Some(Prompt::Providers(panel)) => {
                        panel.set_account(account);
                        panel.dim_provider_id().map(str::to_owned)
                    }
                    _ => None,
                };
                if signed_in && let Some(provider_id) = dim {
                    self.host.send(Command::LoginUsage(provider_id));
                }
            }
            Update::Usage(usage) => match &mut self.prompt {
                Some(Prompt::Login(view)) => view.set_usage(usage),
                Some(Prompt::Providers(panel)) => panel.set_usage(usage),
                _ => {}
            },
            Update::UsageReport(usage) => self.reports.push(match usage {
                Ok(usage) => Block::AccountUsage(usage),
                Err(reason) => Block::Status {
                    text: format!(
                        "{} · {}",
                        t("DimAgent OAuth"),
                        tf("Usage: {reason}", &[("reason", &reason)])
                    ),
                    tone: Tone::Warning,
                },
            }),
            Update::Context(context) => self.context = context,
            Update::Compacted(reply) => {
                let (text, tone) = match reply {
                    CompactReply::Failed(message) => (
                        [t("Context compaction failed"), " · ", message.as_str()].concat(),
                        Tone::Warning,
                    ),
                    CompactReply::Busy => (
                        [
                            t("Context compaction skipped"),
                            " · ",
                            dim_agent_types::COMPACTION_BUSY,
                        ]
                        .concat(),
                        Tone::Warning,
                    ),
                    CompactReply::Unsupported => (
                        t("This daemon does not support context compaction").to_owned(),
                        Tone::Warning,
                    ),
                };
                self.reports.push(Block::Status { text, tone });
            }
            Update::Renamed(reply) => {
                let (text, tone) = match reply {
                    RenameReply::Titled(title) => {
                        (tf("Renamed to {title}", &[("title", &title)]), Tone::Muted)
                    }
                    RenameReply::Untitled => {
                        (t("The Session is now untitled.").to_owned(), Tone::Muted)
                    }
                    RenameReply::Unsupported => (
                        t("This daemon does not support renaming Sessions").to_owned(),
                        Tone::Warning,
                    ),
                    RenameReply::Failed(message) => (
                        [t("Renaming failed"), " · ", message.as_str()].concat(),
                        Tone::Warning,
                    ),
                };
                self.reports.push(Block::Status { text, tone });
            }
            Update::Deleted(reply) => {
                let DeleteReply {
                    session_id,
                    name,
                    outcome,
                } = reply;
                self.switches.end_delete(&session_id);
                let (text, tone) = match &outcome {
                    DeleteOutcome::Deleted => {
                        (tf("Deleted {name}.", &[("name", &name)]), Tone::Muted)
                    }
                    DeleteOutcome::NothingRemoved => (
                        tf(
                            "Nothing was removed: no stored Session {name}.",
                            &[("name", &name)],
                        ),
                        Tone::Warning,
                    ),
                    DeleteOutcome::Unsupported => (
                        t(crate::model::session::DELETE_UNSUPPORTED).to_owned(),
                        Tone::Warning,
                    ),
                    DeleteOutcome::ClosedNotRemoved(message) | DeleteOutcome::Failed(message) => (
                        [t("Delete failed"), " · ", message.as_str()].concat(),
                        Tone::Warning,
                    ),
                };
                if let Some(Prompt::Sessions(panel)) = &mut self.prompt {
                    panel.settled(&session_id, &outcome);
                    self.sync_sessions();
                }
                self.reports.push(Block::Status { text, tone });
            }
            Update::ForkFailed => self.switches.end(SwitchKind::Forked),
            Update::NewSessionDone => self.switches.end(SwitchKind::New),
            Update::ChatGptProfiles(result) => {
                if let Some(Prompt::Providers(panel)) = &mut self.prompt {
                    let effect = panel.set_chatgpt_profiles(result);
                    self.apply_effect(effect);
                }
            }
            Update::Oauth { attempt, event } => {
                let effect = match &mut self.prompt {
                    Some(Prompt::Providers(panel)) => panel.oauth_event(attempt, event),
                    Some(Prompt::Login(view)) => view.event(attempt, event),
                    _ => Effect::None,
                };
                self.apply_effect(effect);
            }
            Update::ProviderResult { result, providers } => {
                if let Some(Prompt::Providers(panel)) = &mut self.prompt {
                    panel.set_result(result);
                    panel.set_providers(providers);
                }
            }
            Update::Models {
                query,
                after,
                result,
            } => {
                if let Some(Prompt::Models(panel)) = &mut self.prompt {
                    let effect = panel.page(&query, after, result);
                    self.apply_effect(effect);
                }
            }
            Update::EffortChoices(result) => {
                if let Some(Prompt::Effort(prompt)) = &mut self.prompt {
                    prompt.set_choices(result);
                }
            }
            Update::Isolation(result) => {
                let error = match result {
                    Ok(execution) => {
                        self.command_boundary.execution = Some(execution);
                        None
                    }
                    Err(error) => Some(error),
                };
                self.show_command_boundary();
                for panel in self.permission_panels() {
                    panel.settle_save(error.clone());
                }
            }
            Update::IsolationBackend(result) => {
                if let Ok(backend) = result {
                    self.command_boundary.backend = Some(backend);
                    self.show_command_boundary();
                }
            }
            Update::AutoReviewSupported(supported) => {
                self.command_boundary.auto_review_supported = supported;
                self.show_command_boundary();
            }
            Update::AutoReview(result) => {
                if let Some(Prompt::AutoReview(panel)) = &mut self.prompt {
                    panel.set_snapshot(result);
                }
            }
            Update::SuggestionMethods(offered) => {
                self.suggestion_methods = offered;
                if let Some(Prompt::Settings(panel)) = &self.prompt {
                    self.open_settings(panel.selected());
                }
            }
            Update::SuggestionSetting(result) => match result {
                Ok(setting) => {
                    self.suggestion_setting = Some(setting.clone());
                    if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                        panel.set_prompt_suggestion(setting.document.enabled);
                    }
                    if std::mem::take(&mut self.suggestion_flip) {
                        self.save_suggestion_flip();
                    }
                }
                Err(error) => {
                    self.suggestion_flip = false;
                    self.suggestion_setting = None;
                    if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                        panel.set_prompt_suggestion_unavailable();
                    }
                    self.set_notice(tf("Prompt suggestion: {error}", &[("error", &error)]));
                }
            },
            Update::CompactionRead(result) => match result {
                Ok(setting) => {
                    self.compaction_setting = Some(setting);
                    let row = self.compaction_row();
                    if let Some(Prompt::Settings(panel)) = &mut self.prompt
                        && let Some(row) = row
                    {
                        panel.set_compaction(row);
                    }
                }
                Err(error) => {
                    self.compaction_setting = None;
                    if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                        panel.set_compaction_unavailable();
                    }
                    self.set_notice(tf("Compaction window: {error}", &[("error", &error)]));
                }
            },
            Update::CompactionWrite { result, raised } => match result {
                Ok(setting) => {
                    self.compaction_setting = Some(setting);
                    let row = self.compaction_row();
                    if let Some(Prompt::Settings(panel)) = &mut self.prompt
                        && let Some(row) = row
                    {
                        panel.set_compaction(row);
                    }
                    if let Some((configured, tokens)) = raised {
                        self.set_notice(tf(
                                "Compaction window {configured} raised to the shaping floor {tokens} for the current model",
                                &[
                                    ("configured", &configured.to_string()),
                                    ("tokens", &tokens.to_string()),
                                ],
                            ));
                    }
                }
                Err(error) => {
                    self.set_notice(tf("Compaction window: {error}", &[("error", &error)]));
                }
            },
            Update::PromptSettings {
                result,
                field,
                request,
            } => {
                let settled = request.is_some_and(|request| {
                    self.pending_prompt
                        .as_ref()
                        .is_some_and(|pending| pending.request == request)
                });
                match result {
                    Ok(setting) => {
                        self.prompt_setting = Some(setting.clone());
                        if settled {
                            if let Some(pending) = self.pending_prompt.take()
                                && let Some(draft) = pending.draft
                            {
                                draft.remove();
                            }
                            if field.is_some() {
                                self.set_notice(t("Prompt saved; applies to new Sessions"));
                            }
                        }
                        if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                            panel.set_prompts(&setting);
                        }
                    }
                    Err(error) => {
                        if settled {
                            let pending = self.pending_prompt.take().expect("settled prompt");
                            if let Some(draft) = pending.draft {
                                let path = draft.path().display().to_string();
                                self.prompt_draft = Some((pending.field, draft));
                                self.set_notice(tf(
                                    "{field}: {error} Your text is kept in {path}",
                                    &[
                                        ("field", pending.field.key()),
                                        ("error", &error),
                                        ("path", &path),
                                    ],
                                ));
                            } else {
                                self.set_notice(tf(
                                    "{field}: {error}",
                                    &[("field", pending.field.key()), ("error", &error)],
                                ));
                            }
                        } else if request.is_none() {
                            if let Some(Prompt::Settings(panel)) = &mut self.prompt {
                                panel.set_prompts_unavailable();
                            }
                            self.set_notice(tf("Prompts: {error}", &[("error", &error)]));
                        }
                    }
                }
            }
            Update::TurnCompleted { turn_id } => self.turn_completed(&turn_id),
            Update::SuggestionOffer { turn_id, text } => {
                self.suggestion = Some(Suggestion { turn_id, text });
            }
            Update::SuggestionCleared { turn_id } => {
                if self
                    .suggestion
                    .as_ref()
                    .is_some_and(|suggestion| suggestion.turn_id == turn_id)
                {
                    self.suggestion = None;
                }
            }
            Update::SuggestionThrottled => {
                self.notices.push(
                    t(
                        "Suggestions are paused in this session because offers went unused. \
                       Turn them off and on in /settings to resume.",
                    )
                    .to_owned(),
                );
            }
            Update::ModelPolicy(update) => {
                if let Some(Prompt::Models(panel)) = &mut self.prompt
                    && let Some(notice) = panel.set_policy(update)
                {
                    self.set_notice(notice);
                }
            }
            Update::ShellProgress {
                run_id,
                text,
                skipped,
            } => {
                if let Some(running) = self.shell.as_mut().filter(|r| r.run_id == run_id) {
                    running.progress(&text, skipped);
                }
            }
            Update::ShellDone { run_id, result } => {
                if self.shell.as_ref().is_some_and(|r| r.run_id == run_id) {
                    let running = self.shell.take().expect("shell run");
                    self.shell_done(running, result);
                }
            }
            Update::ModelDefault { folder, model } => {
                let notice = match folder {
                    Some(folder) => tf(
                        "Default for new sessions in {folder}: {model}",
                        &[("folder", &crate::ui::tilde(&folder)), ("model", &model)],
                    ),
                    None => tf("Default for new sessions: {model}", &[("model", &model)]),
                };
                self.notices.push(notice);
            }
            Update::Notice(text) => {
                self.notices.push(t(&text).to_owned());
            }
            Update::DimSubscriptionExpired(url) => {
                self.expired_dim_plan_url = url;
            }
            Update::DaemonCapabilities {
                can_drain,
                environments_supported,
            } => {
                self.daemon_can_drain = can_drain;
                self.environments_supported = environments_supported;
                if let Some(Prompt::Permission(prompt)) = &mut self.prompt {
                    prompt.set_environments_supported(
                        self.environments_supported || self.session_envs.is_some(),
                    );
                }
            }
            Update::Reconnecting => {
                for pending in self.deliveries.values_mut() {
                    pending.in_flight = false;
                }
                self.retain_preparing_draft();
                self.reconnecting = true;
                self.run_started = None;
            }
            Update::Reconnected {
                same_instance,
                interrupted,
            } => {
                self.reconnecting = false;
                self.failure = None;
                self.failure_committed = false;
                if !same_instance {
                    self.shell = None;
                    self.answered.clear();
                    if matches!(self.prompt, Some(Prompt::Permission(_) | Prompt::Ask(_))) {
                        self.prompt = None;
                    }
                    self.question_stash = None;
                }
                self.set_notice(t(if interrupted {
                    "Reconnected to App Server; previous turn interrupted. Continue below."
                } else {
                    "Reconnected to App Server."
                }));
                self.sync_prompt();
            }
            Update::Upgrade(offer) => {
                self.upgrade = Some(UpgradeDialog::new(offer));
                self.reopen_upgrade();
            }
            Update::UpgradeChecked(checked) => {
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|(text, _)| text == t("Checking for updates…"))
                {
                    self.notice = None;
                }
                match checked {
                    Ok(Some(offer)) => {
                        if self.pending_menu_return.is_some() {
                            if self.draft_started_during_update() {
                                self.abandon_pending_menu_return();
                            } else if !self.attachment_read_pending() {
                                self.palette_return = self.pending_menu_return.take();
                            }
                        }
                        self.upgrade = Some(UpgradeDialog::new(offer));
                        self.reopen_upgrade();
                    }
                    Ok(None) => {
                        if self.pending_menu_return.is_some() {
                            if self.draft_started_during_update() {
                                self.abandon_pending_menu_return();
                            } else if !self.attachment_read_pending() {
                                self.pending_menu_return = None;
                                self.restore_stashed_draft();
                            }
                        }
                        self.reports.push(Block::Status {
                            text: tf(
                                "DimCode {version} is up to date.",
                                &[("version", env!("CARGO_PKG_VERSION"))],
                            ),
                            tone: Tone::Muted,
                        });
                    }
                    Err(reason) => {
                        if self.pending_menu_return.is_some() {
                            if self.draft_started_during_update() {
                                self.abandon_pending_menu_return();
                            } else if !self.attachment_read_pending() {
                                self.pending_menu_return = None;
                                self.restore_stashed_draft();
                            }
                        }
                        self.reports.push(Block::Status {
                            text: reason,
                            tone: Tone::Warning,
                        });
                    }
                }
            }
            Update::ApprovalPending {
                branch_id,
                request_id,
            } => {
                self.answered
                    .remove(&(branch_id.clone(), request_id.clone()));
            }
            Update::Failed(message) => {
                self.reconnecting = false;
                for pending in self.deliveries.values_mut() {
                    pending.in_flight = false;
                }
                self.retain_preparing_draft();
                if let Some(Prompt::Report(report)) = &mut self.prompt {
                    report.disconnected(&message);
                }
                self.switches.clear();
                self.restore_unsent();
                self.failure = Some(message);
                self.failure_at_startup = false;
                self.failure_resume = None;
                self.run_started = None;
                if self.target.as_ref().is_some_and(|t| t.address.is_some()) {
                    if let Some(Prompt::Devices(panel)) = &mut self.prompt {
                        panel.disconnected();
                    } else {
                        self.open_devices(false);
                    }
                }
            }
            Update::RemoteDraftPrepared {
                session,
                line,
                mode,
                parts,
                error,
            } => {
                let Some(pending) = self.preparing_draft.take() else {
                    return;
                };
                if self.target_session() != Origin::Session(session.clone())
                    || self.target_line() != line
                {
                    self.retain_upload(session, line, parts);
                    self.set_notice(t(
                        "The session or line changed during upload; the draft was kept",
                    ));
                } else if pending.cancel.is_cancelled() {
                    self.leave_send_now_composer();
                    self.composer.restore_draft(parts);
                    self.set_notice(tf(
                        "{reason}; draft retained",
                        &[("reason", t("Attachment preparation cancelled"))],
                    ));
                } else if let Some(message) = error {
                    self.leave_send_now_composer();
                    self.composer.restore_draft(parts);
                    self.set_notice(tf("{reason}; draft retained", &[("reason", t(&message))]));
                } else {
                    let text: String = parts
                        .iter()
                        .filter_map(|p| match p {
                            DraftPart::Text(text) => Some(text.as_str()),
                            DraftPart::Block(block) => block.text(),
                            _ => None,
                        })
                        .collect();
                    if !text.trim().is_empty() {
                        history::append(&self.home, &self.history_key, text.trim());
                        self.composer.push_history(text.trim());
                    }
                    let scope = self.upload_scope(&session, &line);
                    let draft = Arc::new(PreparedDraft {
                        key: SubmissionKey::new(&session, &line),
                        parts,
                        mode,
                    });
                    self.deliveries.insert(
                        scope,
                        PendingDelivery {
                            draft: draft.clone(),
                            in_flight: true,
                        },
                    );
                    self.host.send(Command::DeliverDraft {
                        draft,
                        reconcile: false,
                    });
                }
            }
            Update::DraftDelivery { id, result } => {
                let Some((scope, pending)) = self
                    .deliveries
                    .iter_mut()
                    .find(|(_, pending)| pending.draft.key.submission_id == id)
                else {
                    return;
                };
                if let Delivery::Unconfirmed(message) = result {
                    pending.in_flight = false;
                    self.set_notice(tf(
                        "Delivery unconfirmed: {reason}",
                        &[("reason", t(&message))],
                    ));
                } else {
                    let scope = scope.clone();
                    if let Some(pending) = self.deliveries.remove(&scope)
                        && let Delivery::Refused(message) = result
                    {
                        self.retained_uploads
                            .insert(scope, Arc::unwrap_or_clone(pending.draft).parts);
                        self.restore_retained_upload();
                        self.set_notice(tf("{reason}; draft retained", &[("reason", t(&message))]));
                    }
                }
            }
            Update::DraftNotSent { parts, message } => {
                self.preparing_draft = None;
                self.notices.push(message);
                self.leave_send_now_composer();
                self.composer.restore_draft(parts);
            }
            Update::SubmitNotSent(message) => {
                self.retain_preparing_draft();
                self.notices.push(message);
                self.restore_unsent();
            }
            Update::StartupFailed { message, resumable } => {
                self.prompt = None;
                self.switches.clear();
                self.reconnecting = false;
                self.run_started = None;
                for pending in self.deliveries.values_mut() {
                    pending.in_flight = false;
                }
                self.failure = Some(message);
                self.failure_resumable = resumable;
                self.failure_at_startup = true;
                self.failure_resume = Some(self.session_id.clone())
                    .filter(|id| !id.is_empty())
                    .or_else(|| self.startup_session.clone());
                self.startup_session = None;
                let held = self.initial.is_some()
                    || self.unsent.is_some()
                    || self.preparing_draft.is_some()
                    || !self.composer.text().trim().is_empty();
                if held {
                    self.retain_preparing_draft();
                    self.restore_unsent();
                    self.exit_code = None;
                } else {
                    self.exit_code = Some(1);
                }
            }
            Update::Shutdown { reason } => {
                self.notices.push(tf(
                    "The App Server closed this interface: {reason}",
                    &[("reason", &reason)],
                ));
                self.exit_code = Some(0);
            }
        }
    }
}
