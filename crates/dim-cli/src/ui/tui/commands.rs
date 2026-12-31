use super::*;

impl App {
    pub(super) fn program_status(&self) -> Status {
        match &self.snapshot {
            _ if self.failure.is_some() => Status::Error,
            Some(snapshot) => self.runs.status(snapshot, &self.answered),
            None => Status::Idle,
        }
    }

    pub(super) fn topic(&self) -> Option<String> {
        let snapshot = self.snapshot.as_ref()?;
        let topic = snapshot
            .session_title
            .as_deref()
            .or(snapshot.main_topic.as_deref())?;
        crate::ui::title::topic(topic)
    }

    pub(super) fn settings(&mut self, args: &str) {
        let mut words = args.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (None, _, _) => {
                if self.suggestion_methods {
                    self.host.send(Command::ReadSuggestionSetting);
                }
                self.host.send(Command::ReadCompactionSetting);
                self.host.send(Command::ReadPromptSettings);
                self.host.send(Command::ReadToolMode);
                self.open_settings(Setting::Theme);
            }
            (Some("recording"), None, None) => {
                self.host.send(Command::Recording(String::new()));
            }
            (Some("recording"), Some(on @ ("on" | "off")), None) => {
                self.host.send(Command::Recording(on.to_owned()));
            }
            _ => self.set_notice("Usage: /settings [recording [on|off]]".to_owned()),
        }
    }

    pub(super) fn open_settings(&mut self, select: Setting) {
        let theme = self
            .theme_context
            .as_ref()
            .map_or("system", |c| c.active.as_str());
        let theme = crate::ui::theme_panel::label_of(theme);
        let language = match i18n::saved_locale(&self.home) {
            Some(locale) => locale.label().to_owned(),
            None => tf(
                "System default ({locale})",
                &[("locale", i18n::system_locale().label())],
            ),
        };
        let values = SettingValues {
            theme: theme.to_owned(),
            language,
            fullscreen_default: crate::ui::config::saved_fullscreen(&self.home),
            default_send_mode: self.default_send_mode,
            tool_detail: self.tool_detail,
            thinking_expanded: self.thinking_detail == Detail::Expanded,
            mouse: self.mouse,
            notify: self.notify,
            acp_sessions: crate::ui::config::saved_show_acp(&self.home),
            prompt_suggestion_supported: self.suggestion_methods,
            prompt_suggestion: self
                .suggestion_setting
                .as_ref()
                .map(|setting| setting.document.enabled),
            compaction: self.compaction_row(),
            prompts: self.prompt_origins(),
            tool_mode: tool_mode_row(
                &self.tool_mode,
                (!self.session_id.is_empty()).then_some(self.tool_mode_effective.as_str()),
                &self.tool_mode_available,
            ),
            permission: self.permission_policy.as_ref().map_or_else(
                || "Unavailable".to_owned(),
                |policy| crate::args::permission::name(policy.preset).to_owned(),
            ),
        };
        self.open_prompt(Prompt::Settings(Box::new(SettingsPanel::new(
            &values, select,
        ))));
    }

    pub(super) fn compaction_row(&self) -> Option<crate::ui::settings_panel::CompactionRow> {
        let setting = self.compaction_setting.as_ref()?;
        let adopted = self.compaction_adopted.as_ref()?;
        let (provider_id, model_id) = (&adopted.provider_id, &adopted.model_id);
        let effective = setting.document.spec_for(provider_id, model_id);
        let entry = setting
            .document
            .models
            .get(&format!("{provider_id}/{model_id}"))
            .copied();
        Some(crate::ui::settings_panel::CompactionRow {
            effective,
            entry,
            capacity: setting.capacity,
            startup_window: adopted.auto_compact_window,
            startup_window_explicit: adopted.auto_compact_window_explicit,
        })
    }

    pub(super) fn prompt_origins(&self) -> [Option<bool>; 3] {
        PromptField::ALL.map(|field| {
            self.prompt_setting
                .as_ref()
                .map(|setting| setting.text(field).is_some())
        })
    }

    pub(super) fn setting(&mut self, setting: Setting) {
        self.settings_return = Some(setting);
        match setting {
            Setting::RemoteAccess => self.open_prompt(Prompt::RemoteAccess(Box::new(
                super::remote_access::RemoteAccess::new(self.home.clone()),
            ))),
            Setting::Theme => {
                self.settings_return = None;
                self.run_command("theme", "");
                self.settings_return = self.prompt.is_some().then_some(setting);
            }
            Setting::Language => {
                self.open_prompt(Prompt::Language(LanguagePanel::new(i18n::saved_locale(
                    &self.home,
                ))));
            }
            Setting::BasePrompt | Setting::SummaryPrompt | Setting::SkillsPrompt => {
                self.settings_return = None;
            }
            Setting::Permission => {
                let panel = self.permissions_panel();
                self.open_prompt(Prompt::Approvals(panel));
            }
            Setting::ToolMode => {
                let next = next_tool_mode(&self.tool_mode);
                self.host.send(Command::SetToolMode {
                    mode: next.to_owned(),
                    session: self.target_session(),
                });
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::AutoReview => {
                let panel = crate::ui::auto_review_panel::AutoReviewPanel::new();
                self.open_prompt(Prompt::AutoReview(Box::new(panel)));
                self.host.send(Command::ReadAutoReview);
            }
            Setting::Isolation => {
                let panel = self.permissions_panel().focus_sandbox();
                self.open_prompt(Prompt::Approvals(panel));
            }
            Setting::StartupForm => {
                let fullscreen = !crate::ui::config::saved_fullscreen(&self.home);
                if let Some(error) = crate::ui::config::save_fullscreen(&self.home, fullscreen) {
                    self.set_notice(error);
                }
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::DefaultSendMode => {
                let mode = self.default_send_mode.opposite();
                if let Some(error) = crate::ui::config::write(
                    &self.home,
                    DEFAULT_SEND_MODE_KEY,
                    mode.as_str().into(),
                ) {
                    self.set_notice(error);
                } else {
                    self.default_send_mode = mode;
                }
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::Notify => {
                self.notify.toggle();
                let key = crate::ui::notify::NOTIFY_KEY;
                if let Some(error) = crate::ui::config::write(&self.home, key, self.notify.into()) {
                    self.set_notice(error);
                }
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::AcpSessions => {
                let show = !crate::ui::config::saved_show_acp(&self.home);
                if let Some(error) = crate::ui::config::save_show_acp(&self.home, show) {
                    self.set_notice(error);
                }
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::ToolDetails => {
                self.toggle_tool_details();
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::ThinkingDetails => {
                self.expand_all = None;
                self.thinking_detail = self.thinking_detail.flipped();
                let expanded = self.thinking_detail == Detail::Expanded;
                self.thinking_gesture += 1;
                let choices = self.thinking_choices.get(&self.tool_scope());
                for block in &mut self.history {
                    if let Block::Thinking {
                        source_id,
                        expanded: value,
                        ..
                    } = block
                    {
                        *value = choices
                            .and_then(|choices| choices.get(source_id))
                            .copied()
                            .unwrap_or(expanded);
                    }
                }
                for block in &mut self.history {
                    if let Block::ToolGroup(group) = block {
                        group.detail = self.tool_detail;
                    }
                }
                self.request_reflow();
                if let Some(error) =
                    crate::ui::config::write(&self.home, THINKING_DETAILS_KEY, expanded.into())
                {
                    self.set_notice(tf(
                        "Thinking details not saved: {error}",
                        &[("error", &error)],
                    ));
                }
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::Mouse => {
                self.mouse.toggle();
                let value = if self.mouse { "on" } else { "off" };
                if let Some(error) = crate::ui::config::write(&self.home, MOUSE_KEY, value.into()) {
                    self.set_notice(error);
                }
                self.settings_return = None;
                self.open_settings(setting);
            }
            Setting::PromptSuggestion => {
                self.settings_return = None;
                if self.suggestion_setting.is_some() {
                    self.save_suggestion_flip();
                } else {
                    self.suggestion_flip = true;
                    self.host.send(Command::ReadSuggestionSetting);
                }
                self.open_settings(setting);
            }
            Setting::Compaction => {
                self.settings_return = None;
            }
        }
    }

    pub(super) fn toggle_tool_details(&mut self) {
        self.expand_all = None;
        let detail = self.tool_detail.next();
        self.tool_detail = detail;
        self.tool_gesture += 1;
        for block in &mut self.history {
            match block {
                Block::ToolGroup(group) => group.detail = detail,
                Block::Compaction {
                    expanded,
                    text,
                    detail: lazy,
                    ..
                } => {
                    *expanded = detail == Detail::Expanded;
                    if !*expanded && lazy.is_some() {
                        *text = "".into();
                    }
                }
                Block::Hook { expanded, .. } => *expanded = detail == Detail::Expanded,
                Block::Error { expanded, .. } => *expanded = detail != Detail::Collapsed,
                _ => {}
            }
        }
        let thinking_choices = self.thinking_choices.get(&self.tool_scope());
        let thinking_expanded = self.thinking_detail == Detail::Expanded;
        for block in &mut self.history {
            if let Block::Thinking {
                source_id,
                expanded,
                ..
            } = block
            {
                *expanded = thinking_choices
                    .and_then(|choices| choices.get(source_id))
                    .copied()
                    .unwrap_or(thinking_expanded);
            }
        }
        self.refresh_tool_choices();
        self.request_reflow();
        self.sync_compaction_details();
        self.sync_tool_origins();
        if let Some(error) =
            crate::ui::config::write(&self.home, TOOL_DETAILS_KEY, detail.label().into())
        {
            self.set_notice(tf("Tool details not saved: {error}", &[("error", &error)]));
        }
    }

    pub(super) fn open_management(&mut self, area: Area, note: Option<String>) {
        self.open_prompt(Prompt::Management(Box::new(ManagementPanel::new(
            area.clone(),
            note,
        ))));
        self.host.send(Command::Management(ManagementRequest {
            area,
            action: ManagementAction::List,
        }));
    }

    pub(super) fn open_management_create(&mut self, area: Area) {
        self.open_prompt(Prompt::Management(Box::new(
            ManagementPanel::opening_create(area.clone()),
        )));
        self.host.send(Command::Management(ManagementRequest {
            area,
            action: ManagementAction::List,
        }));
    }

    pub(super) fn take_management_effect(&mut self) -> Option<Effect> {
        match &mut self.prompt {
            Some(Prompt::Management(panel)) => panel.take_effect(),
            _ => None,
        }
    }

    pub(super) fn plugins(&mut self, args: &str) {
        let args = args.trim();
        if args.is_empty() {
            self.open_prompt(Prompt::Plugins(PluginsPanel::new()));
            self.host.send(Command::ListPlugins);
            return;
        }
        let Some(path) = args
            .strip_prefix("install")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map(str::trim)
        else {
            self.set_notice(t("Usage: /plugins [install PATH]"));
            return;
        };
        let path = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
            _ => PathBuf::from(&self.cwd_key).join(path),
        };
        self.open_prompt(Prompt::Plugins(PluginsPanel::installing(&path)));
        self.host.send(Command::Plugin(
            crate::model::session::PluginAction::Install(path),
        ));
    }

    pub(super) fn runtime(&mut self, args: &str) {
        use crate::model::session::{RuntimeAction, RuntimeSource};
        let usage =
            "Usage: /runtime [install NAME | source NAME download|system | auto NAME on|off]";
        let words: Vec<&str> = args.split_whitespace().collect();
        let action = match words.as_slice() {
            [] => None,
            ["install", name] => Some(RuntimeAction::Install((*name).to_owned())),
            ["source", name, source] => {
                RuntimeSource::parse(source).map(|source| RuntimeAction::Configure {
                    name: (*name).to_owned(),
                    source: Some(source),
                    auto: None,
                })
            }
            ["auto", name, state] => match *state {
                "on" => Some(true),
                "off" => Some(false),
                _ => None,
            }
            .map(|auto| RuntimeAction::Configure {
                name: (*name).to_owned(),
                source: None,
                auto: Some(auto),
            }),
            _ => None,
        };
        if action.is_none() && !words.is_empty() {
            self.set_notice(t(usage));
            return;
        }
        self.open_prompt(Prompt::Runtime(RuntimePanel::new()));
        match action {
            Some(action) => self.host.send(Command::Runtime(action)),
            None => self.host.send(Command::ListRuntimes),
        }
    }

    pub(super) fn run_command(&mut self, name: &str, args: &str) -> Outcome {
        self.pending_menu_return = None;
        if let Some(command) = COMMANDS.iter().find(|c| c.name == name)
            && !command.available(self.context())
        {
            self.set_notice(match command.needs {
                Needs::Session => tf(
                    "/{name} needs a session — send a message first",
                    &[("name", name)],
                ),
                Needs::Run => t("Nothing is running").to_owned(),
                Needs::Queue => t("No queued message").to_owned(),
                Needs::Fullscreen => t("Only in fullscreen (/tui)").to_owned(),
                Needs::Nothing => String::new(),
            });
            return Outcome::Continue;
        }
        match name {
            "interrupt" => {
                self.interrupt();
                Outcome::Continue
            }
            "steer" => {
                self.steer();
                Outcome::Continue
            }
            "scroll-top" => {
                self.jump = Some(Jump::Top);
                Outcome::Continue
            }
            "scroll-bottom" => {
                self.jump = Some(Jump::Bottom);
                Outcome::Continue
            }
            "pick-message" => {
                self.jump = Some(Jump::Pick);
                Outcome::Continue
            }
            "usage" => {
                self.host.send(Command::Usage {
                    line: self.default_line(),
                    session: self.target_session(),
                });
                Outcome::Continue
            }
            "compact" => {
                let request = match dim_agent_types::ContextCompactData::new(Some(args.trim())) {
                    Ok(request) => request,
                    Err(message) => {
                        self.set_notice(message);
                        return Outcome::Continue;
                    }
                };
                self.host.send(Command::Compact {
                    focus: request.focus,
                    line: self.target_line(),
                    session: self.target_session(),
                });
                Outcome::Continue
            }
            "copy" => {
                if args.trim().is_empty() {
                    self.copying = None;
                    self.copied = None;
                    self.host.send(Command::Copy {
                        line: self.target_line(),
                        session: self.target_session(),
                    });
                } else {
                    self.set_notice(t("Usage: /copy"));
                }
                Outcome::Continue
            }
            "earlier" => {
                self.show_earlier(true);
                Outcome::Continue
            }
            "export" => {
                let mut panel = ListPanel::new(
                    "Export session",
                    t("Enter export · Esc cancel"),
                    "",
                    "",
                    "",
                    false,
                )
                .without_filter();
                panel.set_items(
                    Ok(vec![
                        Item::new("markdown", "Markdown (.md)", ""),
                        Item::new("json", "JSON (.json)", ""),
                    ]),
                    Some("markdown"),
                );
                self.open_prompt(Prompt::Export(panel));
                Outcome::Continue
            }
            "rename" => {
                let title = args.trim();
                let title = if title == "--clear" {
                    None
                } else {
                    Some(title.to_owned())
                };
                self.host.send(Command::Rename(title));
                Outcome::Continue
            }
            "goal" => {
                match crate::model::goal::request(args) {
                    Some(request) => self.host.send(Command::Goal {
                        request,
                        line: self.target_line(),
                        session: self.target_session(),
                        draft: if args.trim().is_empty() {
                            "/goal".to_owned()
                        } else {
                            format!("/goal {}", args.trim())
                        },
                    }),
                    None => self.reports.push(Block::Status {
                        text: crate::model::goal::USAGE.to_owned(),
                        tone: Tone::Muted,
                    }),
                }
                Outcome::Continue
            }
            "loop" => {
                match crate::model::loop_view::request(args) {
                    Some(request) => self.host.send(Command::Loop {
                        request,
                        line: self.target_line(),
                        session: self.target_session(),
                        draft: if args.trim().is_empty() {
                            "/loop".to_owned()
                        } else {
                            format!("/loop {}", args.trim())
                        },
                    }),
                    None => self.reports.push(Block::Status {
                        text: crate::model::loop_view::USAGE.to_owned(),
                        tone: Tone::Muted,
                    }),
                }
                Outcome::Continue
            }
            "mcp" => {
                if args.trim().is_empty() {
                    self.open_management(Area::Mcp, None);
                } else {
                    self.host.send(Command::Mcp(args.to_owned()));
                }
                Outcome::Continue
            }
            "effort" | "fast" | "agent" => {
                if name == "effort" && args.trim().is_empty() {
                    self.open_prompt(Prompt::Effort(EffortPrompt::new()));
                }
                let text = format!("/{name} {args}");
                self.host.send(Command::Configure {
                    text: text.trim_end().to_owned(),
                    line: self.target_line(),
                    session: self.target_session(),
                });
                Outcome::Continue
            }
            "report" => {
                if !args.trim().is_empty() {
                    self.set_notice(t("Usage: /report"));
                    return Outcome::Continue;
                }
                let target = if !self.session_id.is_empty() {
                    crate::projection::report::Target::Session(self.session_id.clone())
                } else if let Some(error) = self.report_error.clone() {
                    crate::projection::report::Target::Error(error)
                } else {
                    self.set_notice(t("No session to report."));
                    return Outcome::Continue;
                };
                self.report_sequence += 1;
                let panel = self.report_sequence;
                self.open_prompt(Prompt::Report(Box::new(report_panel::Panel::new(
                    panel,
                    target.clone(),
                ))));
                self.host
                    .send(Command::Report(crate::projection::report::Request {
                        panel,
                        action: crate::projection::report::Action::Prepare(target),
                    }));
                Outcome::Continue
            }
            "exit" => Outcome::Exit(0),
            "tui" => Outcome::SwitchMode,
            "new" => {
                self.switches.begin(SwitchKind::New);
                self.host.send(Command::NewSession);
                Outcome::Continue
            }
            "devices" => {
                self.open_devices(false);
                Outcome::Continue
            }
            "web" => Outcome::Web,
            "resume" => {
                let current_session =
                    (!self.session_id.is_empty()).then(|| self.session_id.clone());
                let panel = SessionsPanel::new(crate::ui::config::saved_show_acp(&self.home))
                    .with_current_session(current_session);
                let picker = panel.id;
                self.open_prompt(Prompt::Sessions(Box::new(panel)));
                self.host.send(Command::FindRepository { picker });
                self.sync_sessions();
                Outcome::Continue
            }
            "lines" => {
                if let Some(snapshot) = &self.snapshot {
                    let panel = LinesPanel::new(snapshot);
                    self.open_prompt(Prompt::Lines(Box::new(panel)));
                }
                Outcome::Continue
            }
            "timeline" => {
                if let Some(snapshot) = &self.snapshot {
                    let panel = TimelinePanel::new(snapshot);
                    self.open_prompt(Prompt::Timeline(Box::new(panel)));
                }
                Outcome::Continue
            }
            "queue" => {
                if let Some(snapshot) = &self.snapshot {
                    let panel = QueuePanel::new(snapshot);
                    self.open_prompt(Prompt::Queue(panel));
                }
                Outcome::Continue
            }
            "branch" if args.is_empty() => {
                self.detach_send_now_for_overlay();
                self.dismiss_suggestion();
                self.composer.set_command_draft("/branch ");
                Outcome::Continue
            }
            "branch" => self.open_branch_command(args, None),
            "fork" => {
                if let Some(at) = self.head_cut() {
                    self.ask_fork(None, at, args.to_owned(), None);
                }
                Outcome::Continue
            }
            "tasks" => {
                self.open_tasks(None);
                Outcome::Continue
            }
            "theme" => {
                if let Some(context) = &self.theme_context {
                    let panel = ThemePanel::new(context.mode, context.appearance, &context.active);
                    self.open_prompt(Prompt::Theme(panel));
                }
                Outcome::Continue
            }
            "permissions" | "approvals" | "approval" => {
                if args.trim().is_empty() {
                    let panel = self.permissions_panel();
                    self.open_prompt(Prompt::Approvals(panel));
                } else {
                    self.open_management(
                        Area::Permissions,
                        Some(t("Use the line prompt or dimcode permissions.").to_owned()),
                    );
                }
                Outcome::Continue
            }
            "plugins" => {
                self.plugins(args);
                Outcome::Continue
            }
            "runtime" => {
                self.runtime(args);
                Outcome::Continue
            }
            "skills" => {
                self.open_management(Area::Skills, None);
                Outcome::Continue
            }
            "reload-skills" => {
                self.host.send(Command::Management(ManagementRequest {
                    area: Area::Skills,
                    action: ManagementAction::Reload,
                }));
                Outcome::Continue
            }
            "hooks" => {
                self.open_management(Area::Hooks, None);
                Outcome::Continue
            }
            "scheduled" => {
                self.open_management(Area::Scheduled, None);
                Outcome::Continue
            }
            "workflow" => {
                self.open_management(Area::Workflow, None);
                Outcome::Continue
            }
            "workflow:save" => {
                self.open_management_create(Area::Workflow);
                Outcome::Continue
            }
            "connect" => {
                self.open_prompt(Prompt::Providers(Box::new(ProvidersPanel::new())));
                self.host.send(Command::ListProviders);
                Outcome::Continue
            }
            "login" => {
                self.login_attempts += 1_000;
                self.open_prompt(Prompt::Login(Box::new(OauthView::dim(
                    DIM_OAUTH_ID,
                    "DimAgent",
                    self.login_attempts,
                ))));
                self.host.send(Command::LoginStatus(DIM_OAUTH_ID.into()));
                Outcome::Continue
            }
            "models" => {
                self.open_prompt(Prompt::Models(Box::new(ModelsPanel::new())));
                self.host.send(Command::ListModels);
                Outcome::Continue
            }
            "tools" => {
                self.toggle_tool_details();
                Outcome::Continue
            }
            "keys" => {
                let rows =
                    crate::ui::keys::report(self.fullscreen, self.mouse, self.default_send_mode);
                self.reports.push(Block::Status {
                    text: rows.join("\n"),
                    tone: Tone::Muted,
                });
                Outcome::Continue
            }
            "update" => {
                self.set_notice(t("Checking for updates…"));
                self.host.send(Command::CheckUpdate);
                Outcome::Continue
            }
            "settings" => {
                self.settings(args);
                Outcome::Continue
            }
            "language" => {
                self.open_prompt(Prompt::Language(LanguagePanel::new(i18n::saved_locale(
                    &self.home,
                ))));
                Outcome::Continue
            }
            "env" => {
                self.open_prompt(Prompt::Env(EnvPanel::new(
                    !self.session_id.is_empty(),
                    self.session_envs.as_ref(),
                )));
                self.host.send(Command::ListEnvironments);
                Outcome::Continue
            }
            other => unreachable!("{other} is not in the command table"),
        }
    }
}
