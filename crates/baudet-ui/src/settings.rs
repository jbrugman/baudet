use crate::palette;
use crate::speech::SpeechLocale;
use baudet_i18n::{Key, Language, Texts};
use baudet_provider::{ListingError, Model, Protocol, Provider};
use baudet_settings::config::{Appearance, ContextStrategy, ToolMode};
use baudet_settings::{ReadOutcome, Settings, SettingsFile, WriteError};
use egui::Ui;

pub enum SettingsCommand {
    McpStartupErrors(Vec<baudet_tool::mcp::McpStartupError>),
    ApplyMcp { servers: String, allowed: String },
    ClearMcpAllow,
    AllowMcp(String),
    AllowCommand(String),
    Fetch { endpoint: String, api_key: Option<String> },
    Probe { endpoint: String, api_key: Option<String> },
    Save(Box<Settings>),
    SaveAppearance(Appearance),
    SaveZoomFactor(f32),
    SaveSidebarOpen { key: String, open: bool },
    SaveChatLayout { composer: i32, thinking: i32 },
    SaveReasoningVisibility(bool),
    LearnContext { key: String, tokens: u32 },
    ApplyTrusted(Vec<String>),
    ClearTrusted,
    ClearAlways,
}

pub enum SettingsEvent {
    McpStartupErrors(Vec<baudet_tool::mcp::McpStartupError>),
    McpUpdated {
        servers: Vec<baudet_core::mcp::McpServerConfig>,
        allowed: Vec<String>,
        refresh_servers: bool,
        status: String,
        outcome: Result<(), WriteError>,
    },
    Listing(Result<Vec<Model>, ListingError>, String),
    Probed(Result<Vec<Protocol>, String>, String),
    ConnectionChanged(Option<String>),
    Saved(Result<(), WriteError>),
    ContextLearned {
        key: String,
        tokens: u32,
    },
    TrustedApplied {
        trusted: Vec<String>,
        always: Vec<String>,
        dropped: usize,
        outcome: Result<(), WriteError>,
    },
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SettingsView {
    base_url: String,
    model: Option<String>,
    protocol: Option<String>,
    tool_mode: ToolMode,
    reasoning: Reasoning,
    thinking_template: bool,
    max_output_tokens: String,
    max_tool_iterations: String,
    stored_max_tool_iterations: u32,
    stored_context: Settings,
    context_strategy: ContextStrategy,
    context_budget: String,
    context_keep_recent: String,
    temperature: String,
    top_p: String,
    max_parallel_turns: String,
    use_responses_api: bool,
    store_responses: bool,
    use_server_session: bool,
    auto_approve_safe_commands: bool,
    transcript_wrap: bool,
    honesty_footer: bool,
    system_prompt: String,
    trusted_text: String,
    mcp_servers_text: String,
    mcp_allow_text: String,
    mcp_startup_errors: Vec<baudet_tool::mcp::McpStartupError>,
    auto_allow_text: String,
    api_key: String,
    api_key_env_var: String,

    models: Vec<Model>,
    fetching: bool,
    status: String,
    path: Option<std::path::PathBuf>,
    blocked: bool,
    model_window: Option<u32>,
    fetched_for: Option<String>,
    listing_answered: bool,
    probed: Option<(String, Vec<Protocol>)>,
    probing: bool,
    reveal_key: bool,
    language: Language,
    speech_locale: Option<String>,
    speech_supported: bool,
    speech_locales: Vec<SpeechLocale>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reasoning {
    #[default]
    Unset,
    Off,
    Minimal,
    Low,
    Medium,
    High,
}

impl Reasoning {
    const ALL: [Reasoning; 6] =
        [Reasoning::Unset, Reasoning::Off, Reasoning::Minimal, Reasoning::Low, Reasoning::Medium, Reasoning::High];

    fn as_str(self) -> Option<&'static str> {
        match self {
            Reasoning::Unset => None,
            Reasoning::Off => Some(baudet_backend::openai::REASONING_NONE),
            Reasoning::Minimal => Some("minimal"),
            Reasoning::Low => Some("low"),
            Reasoning::Medium => Some("medium"),
            Reasoning::High => Some("high"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Reasoning::Unset => Texts::get(Key::ReasoningDefault),
            Reasoning::Off => Texts::get(Key::ReasoningOff),
            Reasoning::Minimal => Texts::get(Key::ReasoningMinimal),
            Reasoning::Low => Texts::get(Key::ReasoningLow),
            Reasoning::Medium => Texts::get(Key::ReasoningMedium),
            Reasoning::High => Texts::get(Key::ReasoningHigh),
        }
    }

    pub(crate) fn from_stored(stored: Option<&str>) -> Reasoning {
        match stored.map(str::trim).filter(|s| !s.is_empty()) {
            Some(baudet_backend::openai::REASONING_NONE) => Reasoning::Off,
            Some("minimal") => Reasoning::Minimal,
            Some("low") => Reasoning::Low,
            Some("medium") => Reasoning::Medium,
            Some("high") => Reasoning::High,
            _ => Reasoning::Unset,
        }
    }
}

impl SettingsView {
    pub(crate) fn transcript_wrap(&self) -> bool {
        self.transcript_wrap
    }

    pub(crate) fn honesty_footer(&self) -> bool {
        self.honesty_footer
    }

    pub fn new() -> SettingsView {
        SettingsView::default()
    }

    pub fn load(&mut self, file: &SettingsFile) {
        self.path = Some(file.path().to_path_buf());
        self.status = describe_path(file.path());
        match file.read() {
            ReadOutcome::Loaded(settings) | ReadOutcome::Absent(settings) => {
                self.blocked = false;
                self.adopt(&settings);
            }
            ReadOutcome::Ignored { settings, reason, preserved } => {
                self.blocked = true;
                self.adopt(&settings);
                self.status = Texts::fmt(Key::SettingsRecovery, &[&reason]);
                let _ = preserved;
            }
        }
    }

    fn adopt(&mut self, settings: &Settings) {
        self.base_url = settings.base_url.clone();
        self.model = settings.model.clone();
        self.reasoning = Reasoning::from_stored(settings.reasoning.as_deref());
        self.thinking_template = settings.thinking_template;
        self.max_output_tokens = settings.max_output_tokens.map(|n| n.to_string()).unwrap_or_default();
        self.max_tool_iterations = settings.max_tool_iterations.to_string();
        self.stored_max_tool_iterations = settings.max_tool_iterations;
        self.api_key = settings.api_key.clone().unwrap_or_default();
        self.api_key_env_var = settings.api_key_env_var.clone();
        self.protocol = settings.protocol_word().map(str::to_string);
        self.tool_mode = settings.tool_mode;
        self.context_strategy = settings.context_strategy;
        self.context_budget = settings.context_budget_tokens.to_string();
        self.context_keep_recent = settings.context_keep_recent_messages.to_string();
        self.temperature = settings.temperature.to_string();
        self.top_p = settings.top_p.map(|p| p.to_string()).unwrap_or_default();
        self.max_parallel_turns = settings.max_parallel_turns.to_string();
        self.use_responses_api = settings.use_responses_api;
        self.store_responses = settings.store_responses;
        self.use_server_session = settings.use_server_session;
        self.auto_approve_safe_commands = settings.auto_approve_safe_commands;
        self.stored_context.show_reasoning = settings.show_reasoning;
        self.stored_context.appearance = settings.appearance;
        self.stored_context.zoom_factor = settings.zoom_factor.clamp(0.2, 5.0);
        self.transcript_wrap = settings.transcript_wrap;
        self.honesty_footer = settings.honesty_footer;
        self.system_prompt = settings.system_prompt.clone();
        self.trusted_text = settings.trusted_commands.join("\n");
        self.mcp_servers_text = mcp_text(&settings.mcp_servers);
        self.mcp_allow_text = settings.mcp_allow_servers.join("\n");
        self.stored_context.mcp_servers = settings.mcp_servers.clone();
        self.stored_context.mcp_allow_servers = settings.mcp_allow_servers.clone();
        self.auto_allow_text = settings.auto_allow_commands.join("\n");
        self.stored_context.use_server_session = settings.use_server_session;
        self.stored_context.learned_context_window = settings.learned_context_window;
        self.stored_context.learned_context_key = settings.learned_context_key.clone();
        self.stored_context.learned_context_windows = settings.learned_context_windows.clone();
        self.stored_context.listed_context_windows = settings.listed_context_windows.clone();
        self.stored_context.left_divider = settings.left_divider;
        self.stored_context.right_divider = settings.right_divider;
        self.stored_context.right_panel_width = settings.right_panel_width;
        self.stored_context.diff_window_size = settings.diff_window_size;
        self.stored_context.sidebar_open = settings.sidebar_open.clone();
        self.stored_context.files_divider = settings.files_divider;
        self.stored_context.composer_height = settings.composer_height;
        self.stored_context.thinking_height = settings.thinking_height;
        self.language = settings.language;
        self.speech_locale = settings.speech_locale.clone();
        self.fetched_for = None;
        self.listing_answered = false;
        self.model_window = settings.reported_context_window(&settings.context_limits().identity_key());
        self.probed = None;
        self.probing = false;
    }

    pub(crate) fn draft(&self) -> Result<Settings, String> {
        let max_output_tokens = if self.max_output_tokens.trim().is_empty() {
            None
        } else {
            Some(
                self.max_output_tokens
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| format!("{} is not a whole number of tokens", self.max_output_tokens.trim()))?,
            )
        };
        let max_tool_iterations = match self.tool_mode {
            ToolMode::Off => self.stored_max_tool_iterations,
            _ => self.max_tool_iterations.trim().parse::<u32>().ok().filter(|n| *n > 0).ok_or_else(|| {
                format!("max tool iterations is not a positive number: {}", self.max_tool_iterations.trim())
            })?,
        };
        Ok(Settings {
            max_tool_iterations,
            base_url: self.base_url.trim().to_string(),
            model: self.model.clone().filter(|m| !m.trim().is_empty()),
            reasoning: self.reasoning.as_str().map(str::to_string),
            thinking_template: self.thinking_template,
            max_output_tokens,
            api_key: Some(self.api_key.clone()).filter(|k| !k.trim().is_empty()),
            api_key_env_var: self.api_key_env_var.trim().to_string(),
            protocol: self.protocol_word().map(str::to_string),
            tool_mode: self.tool_mode,
            context_budget_tokens: parse_context_budget(&self.context_budget)?,
            context_strategy: self.context_strategy,
            context_keep_recent_messages: parse_keep_recent(&self.context_keep_recent)?,
            temperature: parse_temperature(&self.temperature)?,
            top_p: parse_top_p(&self.top_p)?,
            max_parallel_turns: parse_parallel_turns(&self.max_parallel_turns)?,
            use_responses_api: self.use_responses_api,
            store_responses: self.store_responses,
            use_server_session: self.use_server_session,
            auto_approve_safe_commands: self.auto_approve_safe_commands,
            show_reasoning: self.stored_context.show_reasoning,
            transcript_wrap: self.transcript_wrap,
            honesty_footer: self.honesty_footer,
            system_prompt: self.system_prompt.clone(),
            trusted_commands: self.stored_context.trusted_commands.clone(),
            mcp_servers: self.stored_context.mcp_servers.clone(),
            mcp_allow_servers: self.stored_context.mcp_allow_servers.clone(),
            auto_allow_commands: self.stored_context.auto_allow_commands.clone(),
            learned_context_window: self.stored_context.learned_context_window,
            learned_context_key: self.stored_context.learned_context_key.clone(),
            learned_context_windows: self.stored_context.learned_context_windows.clone(),
            listed_context_windows: self.stored_context.listed_context_windows.clone(),
            left_divider: self.stored_context.left_divider,
            right_divider: self.stored_context.right_divider,
            right_panel_width: self.stored_context.right_panel_width,
            diff_window_size: self.stored_context.diff_window_size,
            sidebar_open: self.stored_context.sidebar_open.clone(),
            files_divider: self.stored_context.files_divider,
            composer_height: self.stored_context.composer_height,
            thinking_height: self.stored_context.thinking_height,
            language: self.language,
            speech_locale: self.speech_locale.clone(),
            appearance: self.appearance(),
            zoom_factor: self.zoom_factor(),
        })
    }

    pub(crate) fn sidebar_open(&self) -> &std::collections::BTreeMap<String, bool> {
        &self.stored_context.sidebar_open
    }

    pub(crate) fn zoom_factor(&self) -> f32 {
        self.stored_context.zoom_factor
    }

    pub(crate) fn set_zoom_factor(&mut self, zoom_factor: f32) {
        self.stored_context.zoom_factor = zoom_factor;
    }

    pub(crate) fn appearance(&self) -> Appearance {
        self.stored_context.appearance
    }

    pub(crate) fn set_appearance(&mut self, appearance: Appearance) {
        self.stored_context.appearance = appearance;
    }

    pub(crate) fn show_reasoning(&self) -> bool {
        self.stored_context.show_reasoning
    }

    pub(crate) fn set_show_reasoning(&mut self, show: bool) {
        self.stored_context.show_reasoning = show;
    }

    pub fn dividers(&self) -> crate::layout::Dividers {
        crate::layout::Dividers {
            left: self.stored_context.left_divider,
            right: self.stored_context.right_divider,
            right_width: self.stored_context.right_panel_width,
            files: self.stored_context.files_divider,
            composer: self.stored_context.composer_height,
            thinking: self.stored_context.thinking_height,
        }
    }

    pub fn set_dividers(&mut self, dividers: &crate::layout::Dividers) {
        self.stored_context.left_divider = dividers.left;
        self.stored_context.right_divider = dividers.right;
        self.stored_context.right_panel_width = dividers.right_width;
        self.stored_context.files_divider = dividers.files;
        self.stored_context.composer_height = dividers.composer;
        self.stored_context.thinking_height = dividers.thinking;
    }

    pub(crate) fn diff_window_size(&self) -> Option<[f32; 2]> {
        self.stored_context.diff_window_size
    }

    pub(crate) fn set_diff_window_size(&mut self, size: [f32; 2]) {
        self.stored_context.diff_window_size = Some(size);
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub(crate) fn speech_locale(&self) -> Option<&str> {
        self.speech_locale.as_deref()
    }

    pub(crate) fn set_speech_options(&mut self, supported: bool, locales: Vec<SpeechLocale>) {
        self.speech_supported = supported;
        self.speech_locales = locales;
    }

    pub fn file_path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    pub fn geometry_draft(&self, dividers: &crate::layout::Dividers) -> Result<Settings, String> {
        let mut settings = self.draft()?;
        settings.left_divider = dividers.left;
        settings.right_divider = dividers.right;
        settings.right_panel_width = dividers.right_width;
        settings.files_divider = dividers.files;
        settings.composer_height = dividers.composer;
        settings.thinking_height = dividers.thinking;
        Ok(settings)
    }

    pub fn apply_event(&mut self, event: SettingsEvent) {
        match event {
            SettingsEvent::Listing(result, endpoint) => {
                self.fetching = false;
                self.listing_answered = true;
                match result {
                    Ok(models) => {
                        self.models = models;
                        self.status = Texts::fmt(Key::ModelsFromEndpoint, &[&self.models.len(), &self.base_url.trim()]);
                        self.fetched_for = Some(endpoint);
                    }
                    Err(error) => {
                        self.status = error.to_string();
                    }
                }
            }
            SettingsEvent::Probed(result, endpoint) => {
                self.probing = false;
                if endpoint != self.base_url.trim() {
                    return;
                }
                self.probed = None;
                match result {
                    Ok(protocols) if !protocols.is_empty() => {
                        self.probed = Some((endpoint, protocols));
                        self.status.clear();
                    }
                    Ok(_) => self.status = Texts::fmt(Key::NoEndpointDialect, &[&endpoint]),
                    Err(problem) => self.status = problem,
                }
            }
            SettingsEvent::ConnectionChanged(_) => {}
            SettingsEvent::ContextLearned { key, tokens } => {
                if let Ok(endpoint) = Provider::from_base_url(&self.base_url) {
                    if key == baudet_store::window_key(endpoint.base_url(), self.model.as_deref().unwrap_or("")) {
                        self.model_window = Some(tokens);
                    }
                }
                self.stored_context.record_context_window(key, tokens);
            }
            SettingsEvent::McpStartupErrors(errors) => self.mcp_startup_errors = errors,
            SettingsEvent::McpUpdated { servers, allowed, refresh_servers, status, outcome } => match outcome {
                Ok(()) => {
                    if refresh_servers {
                        self.mcp_startup_errors.clear();
                        self.mcp_servers_text = mcp_text(&servers);
                    }
                    self.mcp_allow_text = allowed.join("\n");
                    self.stored_context.mcp_servers = servers;
                    self.stored_context.mcp_allow_servers = allowed;
                    self.status = status;
                }
                Err(error) => self.status = error.to_string(),
            },
            SettingsEvent::Saved(result) => {
                self.status = match result {
                    Ok(()) => Texts::fmt(
                        Key::SettingsSavedTo,
                        &[&self.path.as_deref().map(describe_path).unwrap_or_default()],
                    ),
                    Err(WriteError::WouldDiscard { reason, .. }) => {
                        self.blocked = true;
                        reason
                    }
                    Err(other) => other.to_string(),
                };
            }
            SettingsEvent::TrustedApplied { trusted, always, dropped, outcome } => {
                if let Ok(()) = outcome {
                    self.stored_context.trusted_commands = trusted.clone();
                    self.stored_context.auto_allow_commands = always.clone();
                    self.trusted_text = trusted.join("\n");
                    self.auto_allow_text = always.join("\n");
                }
                self.status = match outcome {
                    Ok(()) => Texts::fmt(Key::TrustedDropped, &[&dropped]),
                    Err(WriteError::WouldDiscard { reason, .. }) => {
                        self.blocked = true;
                        reason
                    }
                    Err(other) => other.to_string(),
                };
            }
        }
    }
}

impl SettingsView {
    pub fn set_endpoint(&mut self, address: &str) {
        self.base_url = address.trim().to_string();
        self.fetched_for = None;
        self.listing_answered = false;
        self.probed = None;
    }

    pub fn protocol_word(&self) -> Option<&str> {
        Protocol::preferred(self.confirmed_protocols(), self.use_responses_api)
            .map(|dialect| dialect.word())
            .or_else(|| self.protocol.as_deref().map(str::trim).filter(|w| !w.is_empty()))
    }

    fn confirmed_protocols(&self) -> &[Protocol] {
        self.probed
            .as_ref()
            .filter(|(endpoint, _)| endpoint == self.base_url.trim())
            .map_or(&[], |(_, protocols)| protocols.as_slice())
    }

    pub fn request_fetch(&mut self, tx: &std::sync::mpsc::Sender<SettingsCommand>) {
        if self.fetching {
            return;
        }
        let _ = tx.send(self.fetch_command());
    }

    fn fetch_command(&mut self) -> SettingsCommand {
        self.fetching = true;
        self.status = Texts::fmt(Key::FetchingFromEndpoint, &[&self.base_url.trim()]);
        SettingsCommand::Fetch {
            endpoint: self.base_url.trim().to_string(),
            api_key: Settings::resolve_key(Some(&self.api_key), &self.api_key_env_var),
        }
    }

    pub fn pick_model(&mut self, tx: &std::sync::mpsc::Sender<SettingsCommand>) {
        let Some(chosen) = self.model.clone().filter(|m| !m.trim().is_empty()) else {
            self.status = Texts::get(Key::SettingsPickModelFirst).to_owned();
            return;
        };
        match self.draft() {
            Ok(mut settings) => {
                settings.model = Some(chosen);
                self.status = Texts::get(Key::SettingsSaving).to_owned();
                let _ = tx.send(SettingsCommand::Save(Box::new(settings)));
            }
            Err(problem) => self.status = problem,
        }
    }

    pub fn listing_answered(&self) -> bool {
        self.listing_answered
    }

    pub fn endpoint(&self) -> String {
        self.base_url.trim().to_string()
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    pub fn chosen_model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub fn choose_model(&mut self, id: &str) {
        self.model = Some(id.to_string());
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub(crate) fn report(&mut self, problem: String) {
        self.status = problem;
    }

    pub fn is_fetching(&self) -> bool {
        self.fetching
    }

    pub fn listing_words(&self) -> &'static str {
        if !self.models.is_empty() {
            ""
        } else if self.fetched_for.is_some() {
            Texts::get(Key::EndpointListsNoModels)
        } else {
            Texts::get(Key::ModelsNotFetched)
        }
    }
}

pub const FIELD_ENDPOINT: &str = "settings-endpoint-field";

const LABEL_COLUMN: f32 = 168.0;

pub const ROW_GAP: f32 = 8.0;

fn clearance_for_frame(gap: f32) -> f32 {
    if gap <= 0.0 {
        0.0
    } else {
        gap + 5.0
    }
}

pub const GROUP_GAP: f32 = 16.0;

fn form_row(ui: &mut Ui, label: impl Into<String>, build: impl FnOnce(&mut Ui)) {
    form_row_with_gap(ui, ROW_GAP, label, build);
}

fn form_row_with_gap(ui: &mut Ui, above: f32, label: impl Into<String>, build: impl FnOnce(&mut Ui)) {
    if above > 0.0 {
        ui.add_space(clearance_for_frame(above));
    }
    let text = dim(label);
    if ui.available_width() < LABEL_COLUMN + ROW_GAP + 180.0 {
        ui.add(egui::Label::new(text).wrap().selectable(false));
        build(ui);
    } else {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ROW_GAP;
            ui.allocate_ui_with_layout(egui::vec2(LABEL_COLUMN, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(LABEL_COLUMN);
                ui.add(egui::Label::new(text).wrap().selectable(false));
            });
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                build(ui);
            });
        });
    }
}

pub fn body(ui: &mut Ui, view: &mut SettingsView, tx: &std::sync::mpsc::Sender<SettingsCommand>) {
    let mut commands = Vec::new();
    egui::Panel::bottom("settings-actions").show(ui, |ui| {
        ui.horizontal(|ui| {
            save_row(ui, view, &mut commands);
            if !view.status.is_empty() {
                ui.add(egui::Label::new(dim(&view.status)).truncate()).on_hover_text(&view.status);
            }
        });
    });
    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
    let scroll = egui::ScrollArea::vertical()
        .id_salt("settings-form")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .content_margin(egui::Margin { top: 15, right: 15, ..egui::Margin::ZERO })
        .auto_shrink([false, false]);
    scroll.show(ui, |ui| {
        if view.blocked {
            ui.colored_label(palette::DIFF_REMOVED, "Your settings file is unreadable.");
            ui.label(dim(
                "Saving is disabled until it is fixed, so a save can never replace what is still in that file.",
            ));
            group_break(ui);
        }
        language_row(ui, view, 0.0);
        if view.speech_supported {
            speech_locale_row(ui, view, ROW_GAP);
        }
        group_break(ui);
        let endpoint_enter = endpoint_row(ui, view);
        key_row(ui, view, ROW_GAP);
        endpoint_actions(ui, view, &mut commands, endpoint_enter);
        toggle_rows(
            ui,
            [
                (&mut view.use_responses_api, Key::UseResponsesApi),
                (&mut view.store_responses, Key::StoreResponses),
                (&mut view.use_server_session, Key::SendPreviousResponseId),
            ],
        );
        model_row(ui, view, ROW_GAP);
        group_break(ui);
        reasoning_row(ui, view, 0.0);
        sampling_rows(ui, view);
        tokens_row(ui, view);
        context_rows(ui, view);
        system_prompt_row(ui, view);
        group_break(ui);
        iterations_row(ui, view);
        parallel_row(ui, view);
        toggle_rows(ui, [(&mut view.auto_approve_safe_commands, Key::AutoApproveSafe)]);
        group_break(ui);
        command_rows(ui, view, &mut commands);
        group_break(ui);
        mcp_rows(ui, view, &mut commands);
        group_break(ui);
        toggle_rows(
            ui,
            [(&mut view.transcript_wrap, Key::TranscriptWrap), (&mut view.honesty_footer, Key::HonestyFooter)],
        );
    });
    for command in commands {
        let _ = tx.send(command);
    }
}

fn mcp_text(servers: &[baudet_core::mcp::McpServerConfig]) -> String {
    servers
        .iter()
        .map(|server| serde_json::to_string(server).expect("serializable MCP configuration"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn mcp_rows(ui: &mut Ui, view: &mut SettingsView, commands: &mut Vec<SettingsCommand>) {
    ui.strong(Texts::get(Key::McpManagerTitle));
    ui.label(Texts::get(Key::McpServersLabel));
    ui.add(
        egui::TextEdit::multiline(&mut view.mcp_servers_text)
            .code_editor()
            .desired_rows(4)
            .desired_width(f32::INFINITY),
    )
    .on_hover_text(Texts::get(Key::McpServersHint));
    ui.label(Texts::get(Key::McpAllowLabel));
    ui.add(egui::TextEdit::multiline(&mut view.mcp_allow_text).desired_rows(2).desired_width(f32::INFINITY))
        .on_hover_text(Texts::get(Key::McpAllowHint));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
        if ui.add_enabled(!view.blocked, egui::Button::new(Texts::get(Key::ApplyMcpButton))).clicked() {
            commands.push(SettingsCommand::ApplyMcp {
                servers: view.mcp_servers_text.clone(),
                allowed: view.mcp_allow_text.clone(),
            });
        }
        if ui.add_enabled(!view.blocked, egui::Button::new(Texts::get(Key::ClearMcpAllowButton))).clicked() {
            commands.push(SettingsCommand::ClearMcpAllow);
        }
    });
    if !view.mcp_startup_errors.is_empty() {
        ui.colored_label(palette::GIT_DELETED, Texts::get(Key::McpStartupErrorsLabel));
        for error in &view.mcp_startup_errors {
            ui.colored_label(palette::GIT_DELETED, format!("{}: {}", error.server, error.error));
        }
    }
}

fn language_row(ui: &mut Ui, view: &mut SettingsView, above: f32) {
    form_row_with_gap(ui, above, Texts::get(Key::LanguageLabel), |ui| {
        let mut current = view.language;
        let picker = egui::ComboBox::from_id_salt("settings-language")
            .width(ui.available_width())
            .truncate()
            .selected_text(view.language.native_name())
            .show_ui(ui, |ui| {
                for option in Language::ALL {
                    ui.selectable_value(&mut current, option, option.native_name());
                }
            })
            .response;
        picker.on_hover_text(Texts::get(Key::TipLanguage));
        view.language = current;
    });
}

fn speech_locale_row(ui: &mut Ui, view: &mut SettingsView, above: f32) {
    form_row_with_gap(ui, above, Texts::get(Key::SpeechLanguageLabel), |ui| {
        let system = Texts::get(Key::SpeechLanguageSystem);
        let selected = match view.speech_locale.as_deref() {
            None => system.to_owned(),
            Some(id) => view
                .speech_locales
                .iter()
                .find(|locale| locale.id == id)
                .map_or_else(|| id.to_owned(), |locale| locale.label.to_owned()),
        };
        let mut current = view.speech_locale.clone();
        let picker = egui::ComboBox::from_id_salt("settings-speech-language")
            .width(ui.available_width())
            .truncate()
            .selected_text(selected)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut current, None, system);
                for option in &view.speech_locales {
                    ui.selectable_value(&mut current, Some(option.id.to_owned()), option.label);
                }
                if let Some(id) =
                    view.speech_locale.as_deref().filter(|id| !view.speech_locales.iter().any(|l| l.id == *id))
                {
                    ui.selectable_value(&mut current, Some(id.to_owned()), id);
                }
            })
            .response;
        picker.on_hover_text(Texts::get(Key::TipSpeechLanguage));
        view.speech_locale = current;
    });
}

fn endpoint_row(ui: &mut Ui, view: &mut SettingsView) -> bool {
    let mut enter = false;
    form_row_with_gap(ui, 0.0, Texts::get(Key::BaseUrlLabel), |ui| {
        let field = ui.make_persistent_id(FIELD_ENDPOINT);
        let response = ui
            .add_sized(
                [ui.available_width(), 20.0],
                egui::TextEdit::singleline(&mut view.base_url)
                    .id(field)
                    .hint_text("http://127.0.0.1:8000/v1")
                    .desired_width(f32::INFINITY),
            )
            .on_hover_text(Texts::get(Key::TipBaseUrl));
        if response.changed() {
            view.fetched_for = None;
        }
        enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
    });
    enter
}

fn endpoint_actions(ui: &mut Ui, view: &mut SettingsView, commands: &mut Vec<SettingsCommand>, enter: bool) {
    form_row(ui, "", |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
            let fetch = ui
                .add_enabled(
                    !view.fetching,
                    egui::Button::new(if view.fetching {
                        Texts::get(Key::Fetching)
                    } else {
                        Texts::get(Key::FetchModels)
                    }),
                )
                .clicked();
            if (fetch || enter) && !view.fetching {
                commands.push(view.fetch_command());
            }
            let scan = ui
                .add_enabled(
                    !view.probing,
                    egui::Button::new(if view.probing {
                        Texts::get(Key::ScanningEndpoint)
                    } else {
                        Texts::get(Key::ScanEndpoint)
                    }),
                )
                .clicked();
            if scan {
                view.probing = true;
                view.status = Texts::fmt(Key::ScanningEndpointAt, &[&view.base_url.trim()]);
                commands.push(SettingsCommand::Probe {
                    endpoint: view.base_url.trim().to_string(),
                    api_key: Settings::resolve_key(Some(&view.api_key), &view.api_key_env_var),
                });
            }
            if let Some(word) = view.protocol_word() {
                ui.label(dim(Texts::fmt(Key::EndpointProtocol, &[&word])));
            }
            let confirmed = view.confirmed_protocols();
            if !confirmed.is_empty() {
                let names = confirmed.iter().map(Protocol::word).collect::<Vec<_>>().join(", ");
                ui.label(dim(Texts::fmt(Key::EndpointConfirmedProtocols, &[&names])));
            }
        });
    });
}

fn model_row(ui: &mut Ui, view: &mut SettingsView, above: f32) {
    let saved = view.model.clone().filter(|saved| !saved.trim().is_empty());
    if view.models.is_empty() {
        if let Some(saved) = saved {
            let listed = view.fetched_for.is_some();
            form_row_with_gap(ui, above, Texts::get(Key::ModelLabel), |ui| {
                let label = saved_model_label(&saved, view.model_window, listed);
                ui.add(egui::Label::new(egui::RichText::new(&label).monospace()).truncate()).on_hover_text(label);
            });
            return;
        }
        form_row_with_gap(ui, above, Texts::get(Key::ModelLabel), |ui| {
            let note = if view.fetched_for.is_some() {
                Texts::get(Key::EndpointListsNoModels)
            } else {
                Texts::get(Key::ModelsNotFetched)
            };
            ui.label(dim(note));
        });
        return;
    }
    form_row(ui, Texts::get(Key::ModelLabel), |ui| {
        let row_labels: Vec<String> = view.models.iter().map(row_for).collect();
        let current = view.model.clone().unwrap_or_default();
        let mut labels: Vec<String> = row_labels.clone();
        if let Some(saved) = saved.as_ref().filter(|saved| !view.models.iter().any(|m| m.id == **saved)) {
            labels.insert(0, saved_model_label(saved, view.model_window, view.fetched_for.is_some()));
        }
        let mut chosen = current.clone();
        let selected = view
            .models
            .iter()
            .find(|m| m.id == current)
            .map(row_for)
            .or_else(|| labels.iter().find(|l| *l == &current).cloned())
            .or_else(|| saved.as_ref().map(|s| saved_model_label(s, view.model_window, view.fetched_for.is_some())))
            .unwrap_or_else(|| "choose…".to_string());
        egui::ComboBox::from_id_salt("settings-model")
            .width(ui.available_width())
            .truncate()
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for (model, label) in view.models.iter().zip(row_labels.iter()) {
                    ui.selectable_value(&mut chosen, model.id.clone(), label.as_str());
                }
            })
            .response
            .on_hover_text(Texts::get(Key::TipModel));
        if chosen != current && view.models.iter().any(|m| m.id == chosen) {
            view.model = Some(chosen);
        }
    });
}

fn saved_model_label(saved: &str, window: Option<u32>, listed: bool) -> String {
    let venster = match window {
        Some(tokens) if tokens >= 1024 => {
            let mut power: u64 = 1024;
            while power < tokens as u64 {
                power *= 2;
            }
            let lager = power / 2;
            let dichtstbij =
                if lager >= 1024 && (tokens as u64) - lager < power - (tokens as u64) { lager } else { power };
            let kib = dichtstbij / 1024;
            if kib >= 1024 && kib % 1024 == 0 {
                format!("{}m", kib / 1024)
            } else {
                format!("{kib}k")
            }
        }
        Some(tokens) => tokens.to_string(),
        None => String::new(),
    };
    let bevestiging = if listed { Texts::get(Key::ModelNotListed) } else { Texts::get(Key::ModelsNotFetched) };
    if venster.is_empty() {
        return format!("{saved}  ({bevestiging})");
    }
    format!("{saved} · {venster}  ({bevestiging})")
}

pub(crate) fn row_for(model: &Model) -> String {
    match model.window_label() {
        Some(window) => format!("{} · {}", model.display(), window),
        None => model.display().to_string(),
    }
}

fn reasoning_row(ui: &mut Ui, view: &mut SettingsView, above: f32) {
    form_row_with_gap(ui, above, Texts::get(Key::ReasoningEffortLabel), |ui| {
        let mut current = view.reasoning;
        let reasoning = egui::ComboBox::from_id_salt("settings-reasoning")
            .width(ui.available_width())
            .truncate()
            .selected_text(view.reasoning.label())
            .show_ui(ui, |ui| {
                for option in Reasoning::ALL {
                    ui.selectable_value(&mut current, option, option.label());
                }
            })
            .response;
        reasoning.on_hover_text(Texts::get(Key::TipReasoning));
        view.reasoning = current;
    });
    ui.checkbox(&mut view.thinking_template, Texts::get(Key::ThinkingTemplate));
}

fn toggle_rows<const N: usize>(ui: &mut Ui, toggles: [(&mut bool, Key); N]) {
    for (value, key) in toggles {
        ui.add_space(ROW_GAP);
        let response = ui.checkbox(value, Texts::get(key));
        let tip = match key {
            Key::StoreResponses => Key::TipStoreResponses,
            Key::AutoApproveSafe => Key::TipAutoApproveSafe,
            Key::TranscriptWrap => Key::TipTranscriptWrap,
            Key::HonestyFooter => Key::TipHonestyFooter,
            _ => key,
        };
        response.on_hover_text(Texts::get(tip));
    }
}

fn command_rows(ui: &mut Ui, view: &mut SettingsView, commands: &mut Vec<SettingsCommand>) {
    let title = Texts::get(Key::CommandManagerTitle);
    ui.add_space(GROUP_GAP);
    ui.label(egui::RichText::new(title).weak());
    ui.add_space(ROW_GAP);
    form_row_with_gap(ui, 0.0, Texts::get(Key::TrustedPrefixesLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 0.0],
            egui::TextEdit::multiline(&mut view.trusted_text)
                .hint_text("mvn\ngit commit")
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TrustedPrefixesHint));
    });
    let mut families = std::collections::HashSet::new();
    for (line, entry) in view.trusted_text.lines().enumerate() {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let line = line + 1;
        use baudet_tool::safe_commands::{inspect_trusted_entry, TrustedEntryError};
        match inspect_trusted_entry(entry) {
            Ok(family) => {
                if !families.insert(family.clone()) {
                    ui.label(Texts::fmt(Key::TrustedDuplicateLine, &[&line, &entry, &family]));
                } else if family != entry {
                    ui.label(Texts::fmt(Key::TrustedFamilyPreview, &[&line, &entry, &family]));
                }
            }
            Err(error) => {
                let reason = Texts::get(match error {
                    TrustedEntryError::ShellSyntax => Key::TrustedInvalidShell,
                    TrustedEntryError::UnsupportedFamily => Key::TrustedUnsupportedFamily,
                    TrustedEntryError::Arguments => Key::TrustedInvalidArguments,
                });
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    Texts::fmt(Key::TrustedRejectedLine, &[&line, &entry, &reason]),
                );
            }
        }
    }
    form_row_with_gap(ui, ROW_GAP, Texts::get(Key::AlwaysAllowLabel), |ui| {
        ui.add_enabled(
            false,
            egui::TextEdit::multiline(&mut view.auto_allow_text).desired_rows(3).desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::AlwaysAllowHint));
    });
    ui.add_space(clearance_for_frame(ROW_GAP));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = palette::ACTION_SPACING;
        let apply =
            ui.button(Texts::get(Key::ApplyTrustedButton)).on_hover_text(Texts::get(Key::TipApplyTrusted)).clicked();
        let clear_trusted =
            ui.button(Texts::get(Key::ClearTrustedButton)).on_hover_text(Texts::get(Key::TipClearTrusted)).clicked();
        let clear_always =
            ui.button(Texts::get(Key::ClearAlwaysButton)).on_hover_text(Texts::get(Key::TipClearAlways)).clicked();
        if apply {
            commands.push(SettingsCommand::ApplyTrusted(split_trusted_lines(&view.trusted_text)));
        }
        if clear_trusted {
            commands.push(SettingsCommand::ClearTrusted);
        }
        if clear_always {
            commands.push(SettingsCommand::ClearAlways);
        }
    });
}

fn split_trusted_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect()
}

fn system_prompt_row(ui: &mut Ui, view: &mut SettingsView) {
    form_row(ui, Texts::get(Key::SystemPromptLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 0.0],
            egui::TextEdit::multiline(&mut view.system_prompt)
                .hint_text(Texts::get(Key::BuiltInPromptPlaceholder))
                .desired_rows(5)
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipSystemPrompt));
    });
}

fn sampling_rows(ui: &mut Ui, view: &mut SettingsView) {
    form_row(ui, Texts::get(Key::TemperatureLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 20.0],
            egui::TextEdit::singleline(&mut view.temperature)
                .hint_text(Texts::fmt(Key::ExamplePlaceholder, &[&"0.7"]))
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipTemperature));
    });
    form_row(ui, Texts::get(Key::TopPLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 20.0],
            egui::TextEdit::singleline(&mut view.top_p)
                .hint_text(Texts::get(Key::OmittedSettingPlaceholder))
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipTopP));
    });
}

fn parallel_row(ui: &mut Ui, view: &mut SettingsView) {
    form_row(ui, Texts::get(Key::MaxParallelTurnsLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 20.0],
            egui::TextEdit::singleline(&mut view.max_parallel_turns).hint_text("1").desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipMaxParallelTurns));
    });
}

fn tokens_row(ui: &mut Ui, view: &mut SettingsView) {
    form_row(ui, Texts::get(Key::MaxTokensLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 20.0],
            egui::TextEdit::singleline(&mut view.max_output_tokens)
                .hint_text(Texts::fmt(Key::ExamplePlaceholder, &[&"4096"]))
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipMaxTokens));
    });
}

fn iterations_row(ui: &mut Ui, view: &mut SettingsView) {
    let label = |mode| {
        Texts::get(match mode {
            ToolMode::Off => Key::ToolModeOff,
            ToolMode::Ask => Key::ToolModeAsk,
            ToolMode::Auto => Key::ToolModeAuto,
        })
    };
    form_row(ui, Texts::get(Key::ToolModeLabel), |ui| {
        egui::ComboBox::from_id_salt("settings-tool-mode")
            .width(ui.available_width())
            .truncate()
            .selected_text(label(view.tool_mode))
            .show_ui(ui, |ui| {
                for mode in [ToolMode::Off, ToolMode::Ask, ToolMode::Auto] {
                    ui.selectable_value(&mut view.tool_mode, mode, label(mode));
                }
            })
            .response
            .on_hover_text(Texts::get(Key::TipToolMode));
    });
    form_row(ui, Texts::get(Key::MaxToolIterationsLabel), |ui| {
        ui.add_enabled(
            view.tool_mode != ToolMode::Off,
            egui::TextEdit::singleline(&mut view.max_tool_iterations)
                .hint_text(Texts::fmt(Key::ExamplePlaceholder, &[&"8"]))
                .desired_width(ui.available_width()),
        )
        .on_hover_text(Texts::get(Key::TipMaxIterations));
    });
}

fn context_rows(ui: &mut Ui, view: &mut SettingsView) {
    form_row(ui, Texts::get(Key::ContextStrategyLabel), |ui| {
        let mut chosen = view.context_strategy;
        egui::ComboBox::from_id_salt("settings-context-strategy")
            .width(ui.available_width())
            .truncate()
            .selected_text(strategy_label(view.context_strategy))
            .show_ui(ui, |ui| {
                for option in ContextStrategy::ALL {
                    ui.selectable_value(&mut chosen, option, strategy_label(option));
                }
            })
            .response
            .on_hover_text(Texts::get(Key::TipContextStrategy));
        view.context_strategy = chosen;
    });
    form_row(ui, Texts::get(Key::ContextBudgetLabel), |ui| {
        ui.add_sized(
            [ui.available_width(), 20.0],
            egui::TextEdit::singleline(&mut view.context_budget)
                .hint_text(Texts::get(Key::AutoBudgetPlaceholder))
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipContextBudget));
    });
    form_row(ui, Texts::get(Key::KeepRecentLabel), |ui| {
        ui.add_enabled(
            view.context_strategy.trims_by_turn_count(),
            egui::TextEdit::singleline(&mut view.context_keep_recent)
                .hint_text(Texts::fmt(Key::ExamplePlaceholder, &[&"6"]))
                .desired_width(ui.available_width()),
        )
        .on_hover_text(Texts::get(Key::TipKeepRecent));
    });
}

fn strategy_label(strategy: ContextStrategy) -> &'static str {
    match strategy {
        ContextStrategy::RecentMessages => Texts::get(Key::StrategyRecent),
        ContextStrategy::RollingWindow => Texts::get(Key::StrategyRolling),
        ContextStrategy::StopAtLimit => Texts::get(Key::StrategyStop),
        ContextStrategy::AutoCompact => Texts::get(Key::StrategyAutoCompact),
    }
}

fn parse_context_budget(text: &str) -> Result<u32, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    trimmed.parse::<u32>().map_err(|_| Texts::get(Key::ErrContextBudget).to_owned())
}

fn parse_keep_recent(text: &str) -> Result<u32, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(1);
    }
    trimmed.parse::<u32>().map(|n| n.max(1)).map_err(|_| Texts::get(Key::ErrKeepRecent).to_owned())
}

fn parse_temperature(text: &str) -> Result<f64, String> {
    let trimmed = text.trim();
    let value = trimmed.parse::<f64>().map_err(|_| Texts::get(Key::ErrTemperature).to_owned())?;
    if (0.0..=2.0).contains(&value) {
        Ok(value)
    } else {
        Err(Texts::get(Key::ErrTemperature).to_owned())
    }
}

fn parse_top_p(text: &str) -> Result<Option<f64>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value = trimmed.parse::<f64>().map_err(|_| Texts::get(Key::ErrTopP).to_owned())?;
    if (0.0..=1.0).contains(&value) {
        Ok(Some(value))
    } else {
        Err(Texts::get(Key::ErrTopP).to_owned())
    }
}

fn parse_parallel_turns(text: &str) -> Result<u32, String> {
    let trimmed = text.trim();
    let value = trimmed.parse::<u32>().map_err(|_| Texts::get(Key::ErrMaxParallelTurns).to_string())?;
    if value >= 1 {
        Ok(value)
    } else {
        Err(Texts::get(Key::ErrMaxParallelTurns).to_string())
    }
}

fn key_row(ui: &mut Ui, view: &mut SettingsView, above: f32) {
    form_row_with_gap(ui, above, Texts::get(Key::ApiKeyLabel), |ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), 20.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let toggle = Texts::get(if view.reveal_key { Key::HideApiKey } else { Key::ShowApiKey });
                if ui.small_button(toggle).clicked() {
                    view.reveal_key = !view.reveal_key;
                }
                ui.add_sized(
                    [ui.available_width(), 20.0],
                    egui::TextEdit::singleline(&mut view.api_key)
                        .password(!view.reveal_key)
                        .desired_width(f32::INFINITY),
                )
                .on_hover_text(Texts::get(Key::TipApiKey));
            },
        );
    });
    form_row(ui, Texts::get(Key::OrEnvVar), |ui| {
        ui.add_sized(
            [ui.available_width(), 20.0],
            egui::TextEdit::singleline(&mut view.api_key_env_var)
                .hint_text(baudet_settings::DEFAULT_KEY_ENV_VAR)
                .desired_width(f32::INFINITY),
        )
        .on_hover_text(Texts::get(Key::TipEnvVar));
    });
}

fn save_row(ui: &mut Ui, view: &mut SettingsView, commands: &mut Vec<SettingsCommand>) {
    let save = ui
        .add_enabled(!view.blocked, egui::Button::new(Texts::get(Key::SaveButton)))
        .on_hover_text(Texts::get(Key::TipSave))
        .clicked();
    if save {
        match view.draft() {
            Ok(settings) => {
                Texts::set_language(settings.language);
                view.status = Texts::get(Key::SettingsSaving).to_owned();
                commands.push(SettingsCommand::Save(Box::new(settings)));
            }
            Err(problem) => view.status = problem,
        }
    }
}

fn dim(text: impl Into<String>) -> egui::WidgetText {
    egui::RichText::new(text.into()).color(palette::DIM).into()
}

fn group_break(ui: &mut Ui) {
    ui.add(egui::Separator::default().spacing(GROUP_GAP));
}

fn describe_path(path: &std::path::Path) -> String {
    format!("{}", path.display())
}

#[cfg(test)]
mod tests {
    use super::{
        body, command_rows, endpoint_actions, mcp_rows, palette, save_row, speech_locale_row, split_trusted_lines, Key,
        Language, Reasoning, SettingsCommand, SettingsEvent, SettingsView, SpeechLocale, Texts, ToolMode,
    };
    use baudet_provider::{ListingError, Model};
    use std::path::PathBuf;

    #[test]
    fn given_changed_duplicate_and_rejected_trusted_rules_when_rendered_then_the_outcomes_are_visible_before_apply() {
        let ctx = egui::Context::default();
        let mut view = SettingsView::new();
        view.trusted_text = "grep -rn needle .\ngrep\ngrep needle > file".into();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0))),
            ..Default::default()
        };
        let mut commands = Vec::new();

        let output = ctx.run_ui(input, |ui| command_rows(ui, &mut view, &mut commands));

        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect();
        let reason = Texts::get(Key::TrustedInvalidShell);
        let expected = [
            Texts::fmt(Key::TrustedFamilyPreview, &[&1, &"grep -rn needle .", &"grep"]),
            Texts::fmt(Key::TrustedDuplicateLine, &[&2, &"grep", &"grep"]),
            Texts::fmt(Key::TrustedRejectedLine, &[&3, &"grep needle > file", &reason]),
        ];
        for label in &expected {
            assert!(labels.contains(&label.as_str()), "missing preview {label:?}: {labels:?}");
        }
        assert!(commands.is_empty());
        output.drop_without_applying_deltas();
    }

    #[test]
    fn given_an_mcp_startup_error_when_the_settings_are_drawn_then_the_error_names_the_affected_server() {
        let ctx = egui::Context::default();
        let mut view = SettingsView::new();
        view.apply_event(SettingsEvent::McpStartupErrors(vec![baudet_tool::mcp::McpStartupError {
            server: "broken".into(),
            error: "could not start".into(),
        }]));
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 600.0))),
            ..Default::default()
        };
        let mut commands = Vec::new();
        let output = ctx.run_ui(input, |ui| mcp_rows(ui, &mut view, &mut commands));
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&Texts::get(Key::McpStartupErrorsLabel)), "{labels:?}");
        assert!(labels.contains(&"broken: could not start"), "{labels:?}");
        output.drop_without_applying_deltas();
    }

    #[test]
    fn given_either_theme_when_settings_actions_are_drawn_then_their_button_frames_have_a_gap() {
        let groups: [&[Key]; 3] = [
            &[Key::FetchModels, Key::ScanEndpoint],
            &[Key::ApplyMcpButton, Key::ClearMcpAllowButton],
            &[Key::ApplyTrustedButton, Key::ClearTrustedButton, Key::ClearAlwaysButton],
        ];
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let ctx = egui::Context::default();
            palette::install(&ctx);
            ctx.set_theme(theme);
            let mut view = SettingsView::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0))),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                let mut commands = Vec::new();
                endpoint_actions(ui, &mut view, &mut commands, false);
                mcp_rows(ui, &mut view, &mut commands);
                command_rows(ui, &mut view, &mut commands);
            });
            let shapes = output.shapes.clone();
            output.drop_without_applying_deltas();
            let button_frame = |key| {
                let label = Texts::get(key);
                let center = shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => {
                            Some(text.pos + text.galley.size() / 2.0)
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("missing action {label}"));
                shapes
                    .iter()
                    .filter_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect) if rect.corner_radius.nw > 0 && rect.rect.contains(center) => {
                            Some(rect.rect)
                        }
                        _ => None,
                    })
                    .min_by(|a, b| a.area().total_cmp(&b.area()))
                    .unwrap_or_else(|| panic!("missing button frame for {label}"))
            };
            for group in groups {
                for pair in group.windows(2) {
                    let [left, right] = [button_frame(pair[0]), button_frame(pair[1])];
                    assert!(right.left() - left.right() >= 6.0, "{theme:?}: {pair:?} frames {left:?}, {right:?}");
                }
            }
        }
    }

    #[test]
    fn given_the_endpoint_field_has_focus_when_enter_is_pressed_then_models_are_requested() {
        use super::{endpoint_actions, endpoint_row, FIELD_ENDPOINT};

        let ctx = egui::Context::default();
        let mut view = SettingsView::new();
        view.base_url = "http://127.0.0.1:8000/v1".into();
        let mut commands = Vec::new();
        for pressed in [false, true] {
            let events = pressed
                .then_some(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                })
                .into_iter()
                .collect();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(280.0, 300.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                let enter = endpoint_row(ui, &mut view);
                if !pressed {
                    let id = ui.make_persistent_id(FIELD_ENDPOINT);
                    ui.memory_mut(|memory| memory.request_focus(id));
                }
                endpoint_actions(ui, &mut view, &mut commands, enter);
            })
            .drop_without_applying_deltas();
        }
        assert!(
            matches!(commands.as_slice(), [SettingsCommand::Fetch { endpoint, .. }] if endpoint == "http://127.0.0.1:8000/v1")
        );
    }

    #[test]
    fn connection_fields_fill_the_form_and_save_stays_visible() {
        use super::{body, palette};
        use baudet_i18n::{Key, Texts};

        for width in [280.0, 940.0] {
            let ctx = egui::Context::default();
            palette::install(&ctx);
            let mut view = SettingsView::new();
            view.base_url = "http://127.0.0.1:8000/v1".into();
            view.api_key = "settings-placeholder-secret".into();
            view.api_key_env_var = "BAUDET_LAYOUT_TEST_KEY".into();
            view.model = Some("fixture-model".into());
            let (tx, _) = std::sync::mpsc::channel();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 660.0));
            let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let output = ctx.run_ui(input(), |ui| body(ui, &mut view, &tx));
            let text_rect = |label: &str| {
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == label => Some(text.visual_bounding_rect()),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("Missing settings label: {label}"))
            };
            let endpoint = text_rect(Texts::get(Key::BaseUrlLabel));
            let key = text_rect(Texts::get(Key::ApiKeyLabel));
            let env = text_rect(Texts::get(Key::OrEnvVar));
            let model = text_rect(Texts::get(Key::ModelLabel));
            assert!(endpoint.top() < key.top() && key.top() < env.top() && env.top() < model.top());
            let language = text_rect(view.language.native_name());
            let (picker, clip) = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) if rect.rect.contains(language.center()) && rect.stroke.width > 0.0 => {
                        Some((rect.rect, shape.clip_rect))
                    }
                    _ => None,
                })
                .expect("Language picker border");
            assert!(picker.bottom() <= clip.bottom());
            assert!(picker.top() >= clip.top() + 10.0);
            let scrollbar = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.rect.width() <= 7.0
                            && rect.rect.height() > 40.0
                            && rect.rect.right() > width - 12.0 =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("Settings scrollbar");
            assert!(scrollbar.left() - picker.right() >= 15.0);
            let url = text_rect(&view.base_url);
            if width < 300.0 {
                assert!(url.top() >= endpoint.bottom());
                assert!((url.left() - endpoint.left()).abs() < 16.0);
            } else {
                assert!(url.left() >= endpoint.left() + super::LABEL_COLUMN);
            }
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Rect(field) if field.fill == palette::FIELD
                    && field.rect.contains(url.center())
                    && field.rect.right() >= width - 26.0
                    && scrollbar.left() - field.rect.right() >= 15.0
            )));
            assert!(!output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Text(text) if text.galley.text().contains(&view.api_key)
            )));
            let save = text_rect(Texts::get(Key::SaveButton));
            assert!(save.bottom() > screen.bottom() - 40.0);
            output.drop_without_applying_deltas();

            let mut hovered = input();
            hovered.events.push(egui::Event::PointerMoved(scrollbar.center()));
            let output = ctx.run_ui(hovered, |ui| body(ui, &mut view, &tx));
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Rect(rect) if rect.rect == scrollbar
            )));
            output.drop_without_applying_deltas();

            let mut scrolled = input();
            scrolled.events = vec![
                egui::Event::PointerMoved(egui::pos2(width / 2.0, 180.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    delta: egui::vec2(0.0, -500.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ];
            let output = ctx.run_ui(scrolled, |ui| body(ui, &mut view, &tx));
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape,
                egui::Shape::Text(text) if text.galley.text() == Texts::get(Key::SaveButton)
                    && text.visual_bounding_rect() == save
            )));
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn given_speech_is_unsupported_when_settings_are_drawn_then_no_speech_language_setting_appears() {
        let ctx = egui::Context::default();
        palette::install(&ctx);
        let mut view = SettingsView::new();
        let (tx, _) = std::sync::mpsc::channel();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(940.0, 660.0));
        let output = ctx
            .run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| body(ui, &mut view, &tx));

        assert!(!output.shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Text(text) if text.galley.text() == Texts::get(Key::SpeechLanguageLabel)
        )));
        output.drop_without_applying_deltas();
    }

    #[test]
    fn given_speech_is_supported_when_a_speech_language_is_chosen_then_it_is_saved_with_the_settings() {
        let ctx = egui::Context::default();
        palette::install(&ctx);
        let mut view = SettingsView::new();
        view.max_tool_iterations = "8".into();
        view.temperature = "0.7".into();
        view.max_parallel_turns = "1".into();
        view.set_speech_options(
            true,
            vec![
                SpeechLocale { id: "nl-NL", label: "Nederlands (Nederland)" },
                SpeechLocale { id: "en-GB", label: "English (UK)" },
            ],
        );
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(940.0, 660.0));
        let mut paint = |events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| speech_locale_row(ui, &mut view, 0.0));
            let shapes = output.shapes.clone();
            output.textures_delta.clear();
            output.drop_without_applying_deltas();
            shapes
        };
        let click = |pos: egui::Pos2, pressed: bool| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let text_center = |shapes: &[egui::epaint::ClippedShape], label: &str| {
            shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos + text.galley.size() / 2.0),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing label {label}"))
        };

        let shapes = paint(Vec::new());
        assert!(shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Text(text) if text.galley.text() == Texts::get(Key::SpeechLanguageLabel)
        )));
        let picker = text_center(&shapes, Texts::get(Key::SpeechLanguageSystem));

        for pressed in [true, false] {
            paint(click(picker, pressed));
        }
        let opened = paint(Vec::new());
        let dutch = text_center(&opened, "Nederlands (Nederland)");

        for pressed in [true, false] {
            paint(click(dutch, pressed));
        }
        paint(Vec::new());
        assert_eq!(view.speech_locale(), Some("nl-NL"));
        assert_eq!(view.draft().unwrap().speech_locale.as_deref(), Some("nl-NL"));

        let mut commands = Vec::new();
        let mut render_save = |events: Vec<egui::Event>, commands: &mut Vec<SettingsCommand>| {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| save_row(ui, &mut view, commands));
            let shapes = output.shapes.clone();
            output.textures_delta.clear();
            output.drop_without_applying_deltas();
            shapes
        };
        let shapes = render_save(Vec::new(), &mut commands);
        let save = text_center(&shapes, Texts::get(Key::SaveButton));
        for pressed in [true, false] {
            render_save(click(save, pressed), &mut commands);
        }
        assert!(
            matches!(commands.as_slice(), [SettingsCommand::Save(settings)] if settings.speech_locale.as_deref() == Some("nl-NL"))
        );
    }

    fn model(id: &str) -> Model {
        Model { id: id.to_string(), label: None, context_window: None }
    }

    #[test]
    fn a_saved_model_stands_without_a_listing() {
        use baudet_settings::Settings;
        let stored = Settings {
            base_url: "http://127.0.0.1:1234/v1".to_string(),
            model: Some("google/gemma-4-26b-a4b-qat".to_string()),
            ..Default::default()
        };
        let mut panel = SettingsView::new();
        panel.adopt(&stored);
        assert!(panel.models.is_empty(), "this scenario is without a listing");
        assert_eq!(panel.fetched_for, None, "nothing was ever asked");
        assert_eq!(panel.chosen_model(), Some("google/gemma-4-26b-a4b-qat"));

        let drafted = panel.draft().expect("a saved model must not be refused");
        assert_eq!(drafted.model.as_deref(), Some("google/gemma-4-26b-a4b-qat"));
        let mut back = SettingsView::new();
        back.adopt(&drafted);
        assert_eq!(back.model.as_deref(), Some("google/gemma-4-26b-a4b-qat"));
    }

    #[test]
    fn the_saved_model_word_tells_the_truth() {
        use super::saved_model_label;
        assert_eq!(saved_model_label("gemma-4", None, false), "gemma-4  (not fetched yet)");
        assert_eq!(saved_model_label("gemma-4", None, true), "gemma-4  (not listed)");
        assert_eq!(saved_model_label("gemma-4", Some(131072), false), "gemma-4 · 128k  (not fetched yet)");
        assert_eq!(saved_model_label("gemma-4", Some(8194), true), "gemma-4 · 8k  (not listed)");
        assert_eq!(saved_model_label("gemma-4", Some(1048576), false), "gemma-4 · 1m  (not fetched yet)");
        assert_eq!(saved_model_label("gemma-4", Some(999), false), "gemma-4 · 999  (not fetched yet)");
        assert!(!saved_model_label("gemma-4", None, false).contains("·"));
    }

    #[test]
    fn a_learned_window_only_counts_for_the_same_combination() {
        use baudet_settings::Settings;

        let mut settings = Settings::default();
        settings.base_url = "http://127.0.0.1:1234/v1".to_string();
        settings.model = Some("gemma-4".to_string());
        settings.learned_context_window = 131072;
        settings.learned_context_key = baudet_store::window_key(&settings.base_url, "gemma-4");
        let mut own = SettingsView::new();
        own.adopt(&settings);
        assert_eq!(own.model_window, Some(131072), "the window of this combination stays");

        let mut elsewhere = settings.clone();
        elsewhere.learned_context_key = baudet_store::window_key("http://elsewhere:8000/v1", "gemma-4");
        let mut foreign = SettingsView::new();
        foreign.adopt(&elsewhere);
        assert_eq!(foreign.model_window, None, "a window for another address is no proof");

        let bare = Settings { model: Some("gemma-4".to_string()), ..Default::default() };
        let mut blank = SettingsView::new();
        blank.adopt(&bare);
        assert_eq!(blank.model_window, None);
    }

    #[test]
    fn the_context_policy_rounds_trip_and_hits_the_floors() {
        use baudet_settings::config::ContextStrategy;
        let mut view = view();
        view.context_strategy = ContextStrategy::RollingWindow;
        view.context_budget = "48000".to_string();
        view.context_keep_recent = String::new();
        let drafted = view.draft().expect("a valid context policy must not be refused");
        assert_eq!(drafted.context_strategy, ContextStrategy::RollingWindow);
        assert_eq!(drafted.context_budget_tokens, 48000);
        assert_eq!(drafted.context_keep_recent_messages, 1, "blank falls to the floor of 1");

        view.context_budget = "0".to_string();
        view.context_keep_recent = "0".to_string();
        let drafted = view.draft().expect("zero must not be an error");
        assert_eq!(drafted.context_budget_tokens, 0);
        assert_eq!(drafted.context_keep_recent_messages, 1);

        view.context_budget = "many".to_string();
        assert!(view.draft().is_err(), "a word as a budget must be refused");
    }

    #[test]
    fn sampling_and_parallel_round_trip_and_hit_the_floors() {
        let mut view = view();
        view.temperature = "0.3".to_string();
        view.top_p = "0.9".to_string();
        view.max_parallel_turns = "3".to_string();
        let drafted = view.draft().expect("valid sampling must not be refused");
        assert_eq!(drafted.temperature, 0.3);
        assert_eq!(drafted.top_p, Some(0.9));
        assert_eq!(drafted.max_parallel_turns, 3);

        view.top_p = String::new();
        let drafted = view.draft().expect("a blank top_p is a choice and not an error");
        assert_eq!(drafted.top_p, None, "blank means do not steer");

        view.temperature = String::new();
        assert!(view.draft().is_err(), "a blank temperature must not quietly fall back to 0.7");
        view.temperature = "0.7".to_string();
        view.max_parallel_turns = String::new();
        assert!(view.draft().is_err(), "a blank parallel setting must not quietly fall back to 1");
        view.max_parallel_turns = "1".to_string();

        view.temperature = "3".to_string();
        assert!(view.draft().is_err(), "a temperature above 2 is not taste but a typo");
        view.temperature = "0.7".to_string();
        view.top_p = "1.5".to_string();
        assert!(view.draft().is_err(), "a top_p above 1 must be refused");
        view.top_p = String::new();
        view.max_parallel_turns = "0".to_string();
        assert!(view.draft().is_err(), "zero turns at once is not 'serial' but 'nothing'");
    }

    #[test]
    fn tool_and_display_flags_survive_a_form_round_trip() {
        let mut view = view();
        view.use_responses_api = false;
        view.use_server_session = false;
        let drafted = view.draft().expect("changing the boxes must not break `draft`");
        assert!(!drafted.use_responses_api);
        assert!(!drafted.use_server_session, "the checkbox wins over the old stock");
        assert!(drafted.auto_approve_safe_commands);
        assert!(drafted.transcript_wrap);
        assert!(drafted.honesty_footer);
    }

    #[test]
    fn a_list_button_takes_the_decision_and_never_the_half_text() {
        let mut view = view();
        view.trusted_text = "mvn
git com"
            .into();
        let drafted = view.draft().expect("a half typed family must not break the form");
        assert_eq!(drafted.trusted_commands, view.stored_context.trusted_commands, "saving trusts nothing new");

        let lines = split_trusted_lines("mvn\n\n  git commit  \n");
        assert_eq!(lines, vec!["mvn".to_string(), "git commit".to_string()], "every line trimmed");
    }

    #[test]
    fn an_empty_system_prompt_stays_empty_whatever_the_built_in_prompt_wants() {
        let mut view = view();
        assert!(view.system_prompt.trim().is_empty(), "the fixture starts without its own prompt");
        assert!(view.draft().expect("blank must not be an error").system_prompt.is_empty());

        view.system_prompt = "Focus on Swift.\nSecond line.".into();
        assert_eq!(view.draft().unwrap().system_prompt, "Focus on Swift.\nSecond line.");
    }

    fn view() -> SettingsView {
        SettingsView {
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            max_output_tokens: String::new(),
            api_key_env_var: baudet_settings::DEFAULT_KEY_ENV_VAR.to_string(),
            max_tool_iterations: baudet_settings::DEFAULT_MAX_TOOL_ITERATIONS.to_string(),
            stored_max_tool_iterations: baudet_settings::DEFAULT_MAX_TOOL_ITERATIONS,
            temperature: baudet_settings::config::DEFAULT_TEMPERATURE.to_string(),
            max_parallel_turns: baudet_settings::DEFAULT_MAX_PARALLEL_TURNS.to_string(),
            use_responses_api: true,
            store_responses: true,
            use_server_session: true,
            auto_approve_safe_commands: true,
            transcript_wrap: true,
            honesty_footer: true,
            ..SettingsView::default()
        }
    }

    #[test]
    fn the_chosen_language_travels_along_to_the_file() {
        let mut panel = view();
        assert_eq!(panel.language, Language::En, "a panel without a file begins at English");
        panel.language = Language::Nl;
        assert_eq!(panel.draft().unwrap().language, Language::Nl);
        panel.adopt(&panel.draft().unwrap());
        assert_eq!(panel.language, Language::Nl);
        let dividers =
            crate::layout::Dividers { left: 1, right: 2, right_width: 4, files: 3, composer: 140, thinking: 60 };
        assert_eq!(panel.geometry_draft(&dividers).unwrap().language, Language::Nl);
    }

    #[test]
    fn an_empty_ceiling_says_nothing_rather_than_guessing_one() {
        let settings = view().draft().unwrap();
        assert_eq!(settings.max_output_tokens, None);
        assert_eq!(settings.model, None);
        assert_eq!(settings.api_key, None);
    }

    fn fetch_of(
        view: &mut SettingsView,
        tx: &std::sync::mpsc::Sender<SettingsCommand>,
        rx: &std::sync::mpsc::Receiver<SettingsCommand>,
    ) -> (String, Option<String>) {
        view.request_fetch(tx);
        let SettingsCommand::Fetch { endpoint, api_key } =
            rx.try_recv().expect("the fetch command this helper just sent")
        else {
            unreachable!("request_fetch only ever sends a fetch")
        };
        view.apply_event(SettingsEvent::Listing(Ok(Vec::new()), endpoint.clone()));
        (endpoint, api_key)
    }

    #[test]
    fn a_fetch_uses_the_credential_the_panel_promises_not_only_a_typed_one() {
        let name = "BAUDET_FETCH_KEY_TEST_ENV";
        // This fixture uses a dedicated environment variable.
        unsafe { std::env::set_var(name, "a-fake-value-for-tests-only") };
        let mut panel = view();
        panel.api_key_env_var = name.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let fetched = fetch_of(&mut panel, &tx, &rx);
        assert_eq!(fetched.0, "http://127.0.0.1:8000/v1");
        assert_eq!(fetched.1.as_deref(), Some("a-fake-value-for-tests-only"));

        panel.api_key = "typed-wins".to_string();
        assert_eq!(fetch_of(&mut panel, &tx, &rx).1.as_deref(), Some("typed-wins"));

        unsafe { std::env::remove_var(name) };
        let mut bare = view();
        bare.api_key_env_var = name.to_string();
        assert_eq!(
            fetch_of(&mut bare, &tx, &rx).1,
            None,
            "an unresolved key must not become an empty string in a header"
        );
    }

    #[test]
    fn a_failed_listing_counts_as_an_answer_but_not_as_a_current_list() {
        let mut view = view();
        assert!(!view.listing_answered(), "nothing asked yet, nothing answered");
        view.request_fetch(&std::sync::mpsc::channel().0);
        assert!(view.fetching, "a request is in flight");
        view.apply_event(SettingsEvent::Listing(
            Err(ListingError::NotAListing {
                endpoint: "http://127.0.0.1:8000/v1/models".to_string(),
                status: 401,
                detail: "API key required".to_string(),
            }),
            "http://127.0.0.1:8000/v1".to_string(),
        ));
        assert!(view.listing_answered(), "a named failure is an answer");
        assert!(!view.fetching);
        assert!(view.status.contains("401"), "the failure is what the panel shows: {}", view.status);
        assert_eq!(view.fetched_for, None, "a failure must not claim the picker is current");

        view.set_endpoint("http://192.168.1.2:8000/v1");
        assert!(!view.listing_answered());
    }

    #[test]
    fn the_iteration_cap_survives_a_panel_round_trip() {
        let mut panel = view();
        panel.max_tool_iterations = "12".into();
        assert_eq!(panel.draft().unwrap().max_tool_iterations, 12);
    }

    #[test]
    fn a_blank_or_nonsense_cap_is_refused_rather_than_repaired() {
        for text in ["", "   ", "lots", "0", "-1", "2.5"] {
            let mut panel = view();
            panel.max_tool_iterations = text.into();
            let problem = panel.draft().unwrap_err();
            assert!(
                problem.contains("not a positive number"),
                "whitespace and nonsense must be named, not repaired: {problem}"
            );
        }
    }

    #[test]
    fn switching_tools_off_keeps_the_cap_the_person_chose() {
        let mut panel = view();
        panel.max_tool_iterations = "3".into();
        panel.stored_max_tool_iterations = 3;
        panel.max_tool_iterations.clear();
        panel.tool_mode = ToolMode::Off;
        assert_eq!(panel.draft().unwrap().max_tool_iterations, 3, "the loop off must not erase a limit");

        panel.tool_mode = ToolMode::Ask;
        assert!(panel.draft().is_err(), "back on must hear the blank field");
    }

    #[test]
    fn a_ceiling_that_cannot_be_a_number_is_refused_loudly() {
        let mut broken = view();
        broken.max_output_tokens = "lots".to_string();
        let problem = broken.draft().unwrap_err();
        assert!(problem.contains("lots"), "{problem}");
        assert!(broken.draft().is_err(), "a nonsense ceiling must never become a saveable draft");

        let mut whitespace = view();
        whitespace.max_output_tokens = "   ".to_string();
        assert_eq!(whitespace.draft().unwrap().max_output_tokens, None, "blanks are an empty field");

        let mut filled = view();
        filled.max_output_tokens = " 4096 ".to_string();
        assert_eq!(filled.draft().unwrap().max_output_tokens, Some(4096));
    }

    #[test]
    fn a_stored_level_survives_the_panel_and_an_unknown_one_does_not_become_a_level() {
        for level in [Reasoning::Off, Reasoning::Minimal, Reasoning::Low, Reasoning::Medium, Reasoning::High] {
            let stored = level.as_str();
            assert_eq!(Reasoning::from_stored(stored), level, "round trip for {stored:?}");
        }
        assert_eq!(Reasoning::from_stored(Some("ultra")), Reasoning::Unset);
        assert_eq!(Reasoning::from_stored(Some("")), Reasoning::Unset);
        assert_eq!(Reasoning::from_stored(Some("  ")), Reasoning::Unset);
        assert_eq!(Reasoning::from_stored(None), Reasoning::Unset);
        assert_eq!(Reasoning::Unset.as_str(), None, "default must send no reasoning field at all");
    }

    #[test]
    fn a_draft_writes_back_the_level_that_was_read() {
        let mut panel = view();
        panel.reasoning = Reasoning::from_stored(Some("high"));
        panel.model = Some("DeepSeek-V4-Flash".to_string());
        panel.api_key = "typed-by-hand".to_string();
        let settings = panel.draft().unwrap();
        assert_eq!(settings.reasoning.as_deref(), Some("high"));
        assert_eq!(settings.model.as_deref(), Some("DeepSeek-V4-Flash"));
        assert_eq!(settings.api_key.as_deref(), Some("typed-by-hand"));
        assert_eq!(settings.base_url, "http://127.0.0.1:8000/v1");

        panel.adopt(&baudet_settings::Settings { reasoning: Some("none".into()), thinking_template: true, ..settings });
        assert_eq!(panel.reasoning, Reasoning::Off);
        let settings = panel.draft().unwrap();
        assert_eq!(settings.reasoning.as_deref(), Some("none"));
        assert!(settings.thinking_template);
    }

    #[test]
    fn a_row_with_a_window_still_saves_the_bare_id() {
        let mut panel = view();
        panel.models =
            vec![Model { id: "Qwen3.8-Flash-Next-oQ4e-mtp".to_string(), label: None, context_window: Some(262144) }];
        panel.model = Some("Qwen3.8-Flash-Next-oQ4e-mtp".to_string());
        assert_eq!(super::row_for(&panel.models[0]), "Qwen3.8-Flash-Next-oQ4e-mtp · 256k");
        let settings = panel.draft().unwrap();
        assert_eq!(settings.model.as_deref(), Some("Qwen3.8-Flash-Next-oQ4e-mtp"));
        assert!(!settings.model.as_deref().unwrap().contains(" · "), "a stored model id carries no row suffix");
    }

    #[test]
    fn a_listing_only_counts_when_it_answers_the_endpoint_still_on_screen() {
        let mut panel = view();
        panel.fetching = true;
        panel.apply_event(SettingsEvent::Listing(Ok(vec![model("a"), model("b")]), panel.base_url.clone()));
        assert_eq!(panel.models.len(), 2);
        assert!(!panel.fetching, "a finished fetch must free the button");
        assert!(panel.status.contains("2 models"), "{}", panel.status);
        assert_eq!(panel.fetched_for.as_deref(), Some("http://127.0.0.1:8000/v1"));

        let mut moved = view();
        moved.base_url = "http://192.168.1.2:8000/v1".to_string();
        moved.apply_event(SettingsEvent::Listing(Ok(vec![model("stale")]), "http://127.0.0.1:8000/v1".to_string()));
        assert_eq!(moved.fetched_for.as_deref(), Some("http://127.0.0.1:8000/v1"));
        assert_ne!(moved.fetched_for.as_deref(), Some(moved.base_url.as_str()));
    }

    #[test]
    fn a_failed_refresh_keeps_the_models_it_did_not_replace() {
        let mut panel = view();
        panel.apply_event(SettingsEvent::Listing(Ok(vec![model("keep")]), panel.base_url.clone()));
        panel.apply_event(SettingsEvent::Listing(
            Err(ListingError::NotAListing {
                endpoint: "http://127.0.0.1:8000/v1".to_string(),
                status: 401,
                detail: "API key required".to_string(),
            }),
            "http://127.0.0.1:8000/v1".to_string(),
        ));
        assert_eq!(panel.models.len(), 1, "an endpoint that blinked must not empty a working list");
        assert!(panel.status.contains("401"), "{}", panel.status);
    }

    #[test]
    fn a_refused_save_keeps_the_panel_refusing() {
        let mut panel = view();
        panel.path = Some(PathBuf::from("/tmp/baudet-tests/settings.json"));
        panel.apply_event(SettingsEvent::Saved(Err(baudet_settings::WriteError::WouldDiscard {
            path: PathBuf::from("/tmp/baudet-tests/settings.json"),
            reason: "expected a settings object".to_string(),
        })));
        assert!(panel.blocked, "a refused save must re-block the panel");
        assert!(panel.status.contains("expected a settings object"), "{}", panel.status);

        let mut recovered = view();
        recovered.blocked = true;
        recovered.path = Some(PathBuf::from("/tmp/baudet-tests/settings.json"));
        recovered.apply_event(SettingsEvent::Saved(Ok(())));
        assert!(recovered.status.contains("saved to"), "{}", recovered.status);
    }

    #[test]
    fn a_fetched_window_shows_beside_the_name_it_belongs_to() {
        let windowed = |id: &str, tokens| Model { id: id.to_string(), label: None, context_window: tokens };
        assert_eq!(
            super::row_for(&windowed("Qwen3.8-Flash-Next-oQ4e-mtp", Some(262144))),
            "Qwen3.8-Flash-Next-oQ4e-mtp · 256k"
        );
        assert_eq!(super::row_for(&windowed("google/gemma-4-26b-a4b", None)), "google/gemma-4-26b-a4b");
        let named =
            Model { id: "qwen-turbo".to_string(), label: Some("Turbo".to_string()), context_window: Some(131072) };
        assert_eq!(super::row_for(&named), "Turbo · 128k");
    }
}
