use ratatui::Frame;
use ratatui::layout::Rect;

use super::component::HitRegion;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModalKind {
    Form,
    CompactReview,
    HandoffConflict,
    SessionSwitcher,
    HistorySearch,
    ProjectPicker,
    ProviderManager,
    AliasManager,
    ModelPicker,
    ModelManager,
    McpEditor,
    Onboarding,
    Palette,
    ThemePicker,
    TrustModePicker,
    ReasoningPicker,
    InputConsole,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PickerAction {
    Select(usize),
    Cancel,
}

#[derive(Default)]
pub struct ModalManager {
    pub(crate) pending_mcp_edit: Option<String>,
    pub(crate) mcp_read_error: Option<String>,
    pub(crate) settings_actions: Vec<(bool, Rect)>,
    pub(crate) settings_hover: Option<usize>,
    pub(crate) settings: crate::settings::SettingsSource,
    pub palette: crate::palette::CommandPalette,
    pub form_modal: crate::form_modal::FormModal,
    pub provider_manager: crate::provider_manager::ProviderManager,
    pub alias_manager: crate::alias_manager::AliasManager,
    pub model_picker: crate::model_picker::ModelPicker,
    pub model_manager: crate::model_manager::ModelManager,
    pub mcp_editor: crate::mcp_manager::McpEditor,
    pub session_switcher: crate::session_switcher::SessionSwitcher,
    pub project_picker: crate::project_picker::Picker,
    pub history_search: crate::history_search_modal::HistorySearchModal,
    pub onboarding: crate::onboarding::OnboardingState,
    pub onboarding_open: bool,
    pub compact_review: Option<crate::compact_review_modal::CompactReviewModal>,
    pub handoff_conflict: Option<crate::handoff_conflict_modal::HandoffConflictModal>,
    pub theme_picker_open: bool,
    pub trust_mode_picker_open: bool,
    pub(crate) reasoning_picker: crate::input_reasoning::Picker,
    pub(crate) input_console: crate::input_console::Permissions,
    pub trust_draft: Option<atman_runtime::trust::TrustConfig>,
    pub(crate) picker_hits: Vec<(PickerAction, Rect)>,
    pub(crate) picker_hover: Option<PickerAction>,
    pub(crate) picker_kind: Option<ModalKind>,
    pub(crate) remote_settings: Option<(String, u64, crate::settings::SettingsSource)>,
    pub(crate) next_remote_settings_id: u64,
}

impl ModalManager {
    fn uses_settings(kind: ModalKind) -> bool {
        matches!(
            kind,
            ModalKind::ProviderManager
                | ModalKind::ModelManager
                | ModalKind::ModelPicker
                | ModalKind::AliasManager
                | ModalKind::Onboarding
        )
    }

    fn settings_for(&self, kind: ModalKind) -> &crate::settings::SettingsSource {
        match kind {
            ModalKind::ModelManager => &self.model_manager.settings,
            ModalKind::ProviderManager => &self.provider_manager.settings,
            ModalKind::AliasManager => &self.alias_manager.settings,
            _ => &self.settings,
        }
    }

    pub(super) fn settings_blocked(&self, kind: ModalKind) -> bool {
        if kind == ModalKind::McpEditor {
            return self.pending_mcp_edit.is_some();
        }
        if kind == ModalKind::Form {
            return self.form_modal.is_loading_preference()
                || self.form_modal.preference_read_error().is_some();
        }
        if kind == ModalKind::ModelPicker && self.model_picker.has_remote_source() {
            return false;
        }
        let settings = self.settings_for(kind);
        Self::uses_settings(kind)
            && !settings.has_prepared_snapshot()
            && (settings.initial_loading() || settings.failure().is_some())
    }

    pub(crate) fn has_active_animation(&self, kind: ModalKind) -> bool {
        if kind == ModalKind::McpEditor && self.pending_mcp_edit.is_some() {
            return self.settings.is_waiting();
        }
        if kind == ModalKind::Form {
            return self.form_modal.is_loading_preference()
                || self.form_modal.is_submitting()
                || self.form_modal.history_loading();
        }
        if self.has_pending_save(kind) {
            return true;
        }
        if Self::uses_settings(kind) && self.settings_for(kind).initial_loading() {
            return true;
        }
        match kind {
            ModalKind::HandoffConflict => self
                .handoff_conflict
                .as_ref()
                .is_some_and(|modal| modal.is_pending()),
            ModalKind::SessionSwitcher => self.session_switcher.is_waiting(),
            ModalKind::HistorySearch => self.history_search.is_waiting(),
            ModalKind::ProjectPicker => self.project_picker.waiting(),
            _ => false,
        }
    }

    pub(crate) fn has_pending_save(&self, kind: ModalKind) -> bool {
        match kind {
            ModalKind::ProviderManager => self.provider_manager.has_pending_mutation(),
            ModalKind::ModelManager => self.model_manager.has_pending_mutation(),
            ModalKind::AliasManager => self.alias_manager.has_pending_mutation(),
            ModalKind::ModelPicker => self.model_picker.is_pending(),
            ModalKind::McpEditor => self.mcp_editor.has_pending_mutation(),
            ModalKind::Onboarding => self.onboarding.has_pending_save(),
            _ => false,
        }
    }

    pub(crate) fn bind_settings(&mut self, settings: crate::settings::SettingsSource) {
        self.settings = settings.clone();
        if !self.provider_manager.open || !self.provider_manager.settings.is_remote() {
            self.provider_manager.settings = settings.clone();
        }
        if !self.model_manager.open || !self.model_manager.settings.is_remote() {
            self.model_manager.settings = settings.clone();
        }
        if !self.alias_manager.open || !self.alias_manager.settings.is_remote() {
            self.alias_manager.settings = settings.clone();
        }
        self.model_picker.settings = settings.clone();
        self.onboarding.settings = settings;
    }

    fn resolve_settings_for_host(
        &mut self,
        host: Option<String>,
        app: &crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> crate::settings::SettingsSource {
        match host {
            None => {
                if app.active_host_alias().is_some() {
                    app.presentation_settings.clone().unwrap_or_default()
                } else {
                    self.settings.clone()
                }
            }
            Some(alias) => self.request_remote_settings(alias, tx),
        }
    }

    fn request_remote_settings(
        &mut self,
        host: String,
        tx: Option<&crate::ControlSender>,
    ) -> crate::settings::SettingsSource {
        self.next_remote_settings_id = self.next_remote_settings_id.wrapping_add(1).max(1);
        let request_id = self.next_remote_settings_id;
        let mut source = crate::settings::SettingsSource::remote_loading(host.clone());
        let sent = tx.is_some_and(|tx| {
            tx.send(crate::TuiControl::ReadRemoteSettings {
                host: host.clone(),
                request_id,
            })
            .is_ok()
        });
        if !sent {
            source.apply_remote_result(Err(format!("Host {host} settings loader is unavailable")));
        }
        self.remote_settings = Some((host, request_id, source.clone()));
        source
    }

    fn retry_remote_settings(&mut self, kind: ModalKind, tx: Option<&crate::ControlSender>) {
        let Some(host) = self.settings_for(kind).remote_host() else {
            return;
        };
        let source = self.request_remote_settings(host.clone(), tx);
        if self.model_manager.settings.remote_host().as_deref() == Some(host.as_str()) {
            self.model_manager.settings = source.clone();
        }
        if self.provider_manager.settings.remote_host().as_deref() == Some(host.as_str()) {
            self.provider_manager.settings = source.clone();
        }
        if self.alias_manager.settings.remote_host().as_deref() == Some(host.as_str()) {
            self.alias_manager.settings = source;
        }
    }

    pub(crate) fn open_model_manager_for(
        &mut self,
        host: Option<String>,
        app: &crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        let source = self.resolve_settings_for_host(host, app, tx);
        self.model_manager.settings = source;
        self.model_manager.open();
    }

    pub(crate) fn open_provider_manager_for(
        &mut self,
        host: Option<String>,
        app: &crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        if self.provider_manager.open && self.provider_manager.settings.remote_host() == host {
            self.provider_manager.close();
            return;
        }
        let source = self.resolve_settings_for_host(host, app, tx);
        self.provider_manager.settings = source;
        self.provider_manager.open();
    }

    pub(crate) fn open_alias_manager_for(
        &mut self,
        host: Option<String>,
        app: &crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        if self.alias_manager.open && self.alias_manager.settings.remote_host() == host {
            self.alias_manager.close();
            return;
        }
        let source = self.resolve_settings_for_host(host, app, tx);
        self.alias_manager.settings = source;
        self.alias_manager.open();
    }

    pub(crate) fn apply_remote_settings(
        &mut self,
        host: &str,
        request_id: u64,
        result: Result<crate::settings::RemoteHostSettingsSnapshot, String>,
    ) {
        let Some((active_host, active_id, source)) = self.remote_settings.as_mut() else {
            return;
        };
        if active_host != host || (request_id != 0 && *active_id != request_id) {
            return;
        }
        source.apply_remote_result(result);
        let updated = source.clone();
        if self.model_manager.settings.remote_host().as_deref() == Some(host) {
            self.model_manager.settings = updated.clone();
            self.model_manager.refresh();
        }
        if self.provider_manager.settings.remote_host().as_deref() == Some(host) {
            self.provider_manager.settings = updated.clone();
            self.provider_manager.refresh_list();
        }
        if self.alias_manager.settings.remote_host().as_deref() == Some(host) {
            self.alias_manager.settings = updated;
            self.alias_manager.catalog_changed();
        }
    }

    pub(crate) fn sync_local_presentation_settings(
        &mut self,
        source: &crate::settings::SettingsSource,
    ) {
        if self.model_manager.open && !self.model_manager.settings.is_remote() {
            self.model_manager.settings = source.clone();
            self.model_manager.refresh();
        }
        if self.provider_manager.open && !self.provider_manager.settings.is_remote() {
            self.provider_manager.settings = source.clone();
            self.provider_manager.refresh_list();
        }
        if self.alias_manager.open && !self.alias_manager.settings.is_remote() {
            self.alias_manager.settings = source.clone();
            self.alias_manager.catalog_changed();
        }
    }
    pub fn open_mcp_add(&mut self) {
        self.pending_mcp_edit = None;
        self.mcp_read_error = None;
        self.mcp_editor.open_add();
    }

    pub fn open_mcp_edit(&mut self, name: &str) -> Result<(), String> {
        if self.settings.is_waiting() || self.settings.failure().is_some() {
            self.mcp_editor.open_add();
            self.pending_mcp_edit = Some(name.into());
            self.mcp_read_error = None;
            return Ok(());
        }
        self.load_mcp_edit(name)
    }

    fn load_mcp_edit(&mut self, name: &str) -> Result<(), String> {
        let config = self
            .settings
            .local_mcp()?
            .into_iter()
            .find(|config| config.name == name)
            .ok_or_else(|| format!("MCP server {name:?} is not locally editable"))?;
        self.mcp_editor.open_edit(config);
        Ok(())
    }

    pub(crate) fn settings_prepared(&mut self) {
        if self.settings.is_waiting() || self.settings.failure().is_some() {
            return;
        }
        if let Some(name) = self.pending_mcp_edit.clone() {
            match self.load_mcp_edit(&name) {
                Ok(()) => {
                    self.pending_mcp_edit = None;
                    self.mcp_read_error = None;
                }
                Err(error) => self.mcp_read_error = Some(error),
            }
        }
    }

    pub(crate) fn retains_settings_operation(&self) -> bool {
        self.pending_mcp_edit.is_some()
            || self.form_modal.retains_settings_operation()
            || self.provider_manager.has_pending_mutation()
            || self.model_manager.has_pending_mutation()
            || self.alias_manager.has_pending_mutation()
            || self.mcp_editor.has_pending_mutation()
            || self.model_picker.is_pending()
            || self.input_console.is_pending()
    }

    pub fn open_trust_mode_picker(&mut self, app: &mut crate::app::AppState) {
        if self.input_console.is_pending() {
            self.input_console.open(app, false);
            return;
        }
        self.trust_mode_picker_open = true;
        self.trust_draft = Some(app.trust.clone());
        app.picker_selected = atman_runtime::trust::TrustMode::all()
            .iter()
            .position(|mode| *mode == app.trust.mode)
            .unwrap_or_default();
    }

    pub fn cursor_visible(&self, kind: ModalKind) -> bool {
        if self.settings_blocked(kind) {
            return false;
        }
        match kind {
            ModalKind::ProviderManager => self.provider_manager.has_text_focus(),
            ModalKind::ModelManager => self.model_manager.has_text_focus(),
            ModalKind::Form
            | ModalKind::CompactReview
            | ModalKind::ModelPicker
            | ModalKind::HistorySearch
            | ModalKind::ProjectPicker
            | ModalKind::McpEditor => self.cursor_position(kind).is_some(),
            ModalKind::Palette => true,
            ModalKind::AliasManager => self.cursor_position(kind).is_some(),
            _ => false,
        }
    }

    pub fn any_open(&self) -> bool {
        self.palette.open
            || self.form_modal.open
            || self.provider_manager.open
            || self.alias_manager.open
            || self.model_picker.open
            || self.model_manager.open
            || self.mcp_editor.open
            || self.session_switcher.open
            || self.history_search.open
            || self.project_picker.open
            || self.onboarding_open
            || self.compact_review.is_some()
            || self.handoff_conflict.is_some()
            || self.theme_picker_open
            || self.trust_mode_picker_open
            || self.reasoning_picker.open
            || self.input_console.open
    }

    pub fn open_kinds(&self) -> Vec<ModalKind> {
        let mut kinds = Vec::new();
        if self.form_modal.open {
            kinds.push(ModalKind::Form);
        }
        if self.compact_review.is_some() {
            kinds.push(ModalKind::CompactReview);
        }
        if self.handoff_conflict.is_some() {
            kinds.push(ModalKind::HandoffConflict);
        }
        if self.session_switcher.open {
            kinds.push(ModalKind::SessionSwitcher);
        }
        if self.history_search.open {
            kinds.push(ModalKind::HistorySearch);
        }
        if self.project_picker.open {
            kinds.push(ModalKind::ProjectPicker);
        }
        if self.provider_manager.open {
            kinds.push(ModalKind::ProviderManager);
        }
        if self.alias_manager.open {
            kinds.push(ModalKind::AliasManager);
        }
        if self.model_picker.open {
            kinds.push(ModalKind::ModelPicker);
        }
        if self.model_manager.open {
            kinds.push(ModalKind::ModelManager);
        }
        if self.mcp_editor.open {
            kinds.push(ModalKind::McpEditor);
        }
        if self.onboarding_open {
            kinds.push(ModalKind::Onboarding);
        }
        if self.palette.open {
            kinds.push(ModalKind::Palette);
        }
        if self.theme_picker_open {
            kinds.push(ModalKind::ThemePicker);
        }
        if self.trust_mode_picker_open {
            kinds.push(ModalKind::TrustModePicker);
        }
        if self.reasoning_picker.open {
            kinds.push(ModalKind::ReasoningPicker);
        }
        if self.input_console.open {
            kinds.push(ModalKind::InputConsole);
        }
        kinds
    }
}

/// Result of a modal hit-test.
#[derive(Debug, Clone)]
pub enum HitTestResult {
    /// Click is inside the modal. Returns hit regions for dispatch.
    Inside(Vec<HitRegion>),
    /// Click is outside the modal.
    Outside,
}

/// What happens when the user clicks outside the modal's rect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutsideClickPolicy {
    /// Swallow the click — it doesn't reach lower layers, but the modal
    /// stays open. This is the default.
    Consume,
    /// Close the modal on outside click.
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModalEntry {
    pub kind: ModalKind,
    pub pre_modal_focus: Option<crate::wm::WindowId>,
}

/// Side effect a modal wants to carry out once it closes (or as it consumes a
/// key event). `Some` means the key was consumed; `None` means it fell through.
#[derive(Debug, Clone)]
pub enum ModalAction {
    Consumed,
    Dispatched(crate::palette::PaletteEntryId),
    OpenModelManager(String),
    OpenAliasForModel(String),
    OpenAliasManager,
}

pub trait ModalOverlay {
    fn render_content(
        &mut self,
        f: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        app: &crate::app::AppState,
        t: &crate::theme::Theme,
    );
    fn handle_key(
        &mut self,
        action: &crate::keys::KeyAction,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> Option<ModalAction>;
    fn cursor_position(&self) -> Option<(u16, u16)>;
    fn title(&self) -> ratatui::text::Line<'static>;
    fn icon(&self) -> &str;
    fn accent(&self, t: &crate::theme::Theme) -> ratatui::style::Color;
    fn handle_paste(&mut self, _text: &str) {}
}

// ── ModalManager dispatch methods ──

impl ModalManager {
    pub fn dispatch_paste(
        &mut self,
        kind: ModalKind,
        text: &str,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        if self.settings_blocked(kind) {
            return;
        }
        match kind {
            ModalKind::Palette => self.palette.handle_paste(text),
            ModalKind::Form => self.form_modal.handle_paste(text),
            ModalKind::CompactReview => {
                if let Some(modal) = self.compact_review.as_mut() {
                    modal.handle_paste(text);
                }
            }
            ModalKind::SessionSwitcher => self.session_switcher.handle_paste(text),
            ModalKind::HistorySearch => self.history_search.handle_paste(text),
            ModalKind::ProjectPicker => self.project_picker.paste(text),
            ModalKind::ProviderManager => self.provider_manager.handle_paste(text),
            ModalKind::AliasManager => self.alias_manager.handle_paste(text),
            ModalKind::ModelManager => self.model_manager.handle_paste(text),
            ModalKind::ModelPicker => {
                if self.model_picker.matches_view(app) {
                    self.model_picker.handle_paste(text);
                    self.model_picker.dispatch_search(tx);
                }
            }
            ModalKind::McpEditor => self.mcp_editor.handle_paste(text),
            ModalKind::Onboarding
            | ModalKind::HandoffConflict
            | ModalKind::ThemePicker
            | ModalKind::TrustModePicker
            | ModalKind::ReasoningPicker => {}
            ModalKind::InputConsole => {}
        }
    }

    /// Render the topmost modal's content inside the shell-provided area.
    pub fn render_top(
        &mut self,
        kind: ModalKind,
        f: &mut Frame,
        area: Rect,
        app: &mut crate::app::AppState,
        t: &crate::theme::Theme,
    ) {
        self.settings_actions.clear();
        if self.settings_blocked(kind) {
            use ratatui::widgets::{Paragraph, Wrap};
            let width = area.width.saturating_sub(4).min(52);
            let x = area.x + area.width.saturating_sub(width) / 2;
            let y = area.y + area.height.saturating_sub(6) / 2;
            let active_settings = self.settings_for(kind);
            let failed = if kind == ModalKind::Form {
                !self.form_modal.is_loading_preference()
            } else {
                !active_settings.is_waiting()
            };
            if failed {
                f.render_widget(
                    Paragraph::new(if kind == ModalKind::Form {
                        self.form_modal
                            .preference_read_error()
                            .unwrap_or_default()
                            .to_owned()
                    } else if kind == ModalKind::McpEditor {
                        self.mcp_read_error
                            .clone()
                            .or_else(|| self.settings.problem())
                            .unwrap_or_default()
                    } else {
                        active_settings.failure().unwrap_or_default()
                    })
                    .wrap(Wrap { trim: false })
                    .style(ratatui::style::Style::default().fg(t.error.into())),
                    Rect::new(x, y, width, area.bottom().saturating_sub(y).min(3)),
                );
            } else {
                let label = active_settings
                    .remote_host()
                    .map(|host| format!("Loading {host} settings"))
                    .unwrap_or_else(|| "Loading settings".to_owned());
                f.render_widget(
                    Paragraph::new(crate::loading::line(&label, app.animation_frame, width)),
                    Rect::new(x, y, width, 1),
                );
            }
            let count = if failed { 2 } else { 1 };
            let button_width = (width / count).min(16);
            let total = button_width * count;
            let start = x + width.saturating_sub(total) / 2;
            for index in 0..count {
                let retry = index == 1;
                let rect = Rect::new(
                    start + index * button_width,
                    area.bottom().saturating_sub(3).max(area.y),
                    button_width.min(area.right().saturating_sub(start + index * button_width)),
                    area.height.min(3),
                );
                crate::settings_form::render_action(
                    f,
                    rect,
                    &crate::settings_form::Action {
                        label: if retry { "Retry" } else { "Close" },
                        shortcut: if retry { "R" } else { "Esc" },
                        hovered: self.settings_hover == Some(index as usize),
                        ..Default::default()
                    },
                    t,
                );
                self.settings_actions.push((retry, rect));
            }
            return;
        }
        self.settings_hover = None;
        match kind {
            ModalKind::Palette => self.palette.render_content(f, area, app, t),
            ModalKind::Form => self.form_modal.render_content(f, area, app, t),
            ModalKind::CompactReview => {
                if let Some(m) = self.compact_review.as_mut() {
                    m.render_content(f, area, app, t);
                }
            }
            ModalKind::HandoffConflict => {
                if let Some(m) = self.handoff_conflict.as_mut() {
                    m.render_content(f, area, app, t);
                }
            }
            ModalKind::SessionSwitcher => self.session_switcher.render_content(f, area, app, t),
            ModalKind::HistorySearch => self.history_search.render_content(f, area, app, t),
            ModalKind::ProjectPicker => self.project_picker.render(f, area, t, app.animation_frame),
            ModalKind::ProviderManager => self.provider_manager.render_content(f, area, app, t),
            ModalKind::AliasManager => self.alias_manager.render_content(f, area, app, t),
            ModalKind::ModelPicker => self.model_picker.render_content(f, area, app, t),
            ModalKind::ModelManager => self.model_manager.render_content(f, area, app, t),
            ModalKind::McpEditor => self.mcp_editor.render_content(f, area, app, t),
            ModalKind::Onboarding => self.onboarding.render_content(f, area, app, t),
            ModalKind::ThemePicker => self.render_theme_picker_content(f, area, app, t),
            ModalKind::TrustModePicker => self.render_trust_mode_picker_content(f, area, app, t),
            ModalKind::ReasoningPicker => self.reasoning_picker.render(f, area, app),
            ModalKind::InputConsole => self.input_console.render(f, app),
        }
    }

    /// Handle a key for the topmost modal. Returns (consumed, carried action).
    /// `consumed` is true if the key was handled and should not fall through.
    /// `carried` is the modal's side-effect (e.g. a palette entry to dispatch).
    pub fn handle_key_top(
        &mut self,
        kind: ModalKind,
        action: &crate::keys::KeyAction,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> (bool, Option<ModalAction>) {
        if matches!(action, crate::keys::KeyAction::Quit) {
            app.should_quit = true;
            return (true, Some(ModalAction::Consumed));
        }
        if self.settings_blocked(kind) && matches!(action, crate::keys::KeyAction::Escape) {
            self.settings_actions.clear();
            self.settings_hover = None;
            if kind == ModalKind::McpEditor {
                self.pending_mcp_edit = None;
                self.mcp_read_error = None;
            }
        }
        if self.settings_blocked(kind) && !matches!(action, crate::keys::KeyAction::Escape) {
            if matches!(action, crate::keys::KeyAction::Char('r' | 'R')) {
                if kind == ModalKind::Form {
                    self.form_modal.retry_preference_read();
                } else if self.settings_for(kind).is_remote() {
                    if !self.settings_for(kind).is_waiting() {
                        self.retry_remote_settings(kind, tx);
                    }
                } else if !self.settings.is_waiting() {
                    self.mcp_read_error = None;
                    self.settings.invalidate();
                }
            }
            return (true, Some(ModalAction::Consumed));
        }
        match kind {
            ModalKind::InputConsole => {
                if self.input_console.key(action, app, tx) {
                    self.open_trust_mode_picker(app);
                }
                (true, None)
            }
            ModalKind::ReasoningPicker => {
                self.reasoning_picker.key(action, app, tx);
                (true, None)
            }
            ModalKind::ModelPicker => {
                if self.model_picker.open && self.model_picker.matches_view(app) {
                    self.model_picker.handle_key(action);
                    self.model_picker.dispatch_search(tx);
                    self.dispatch_model_switch(app, tx);
                }
                (true, None)
            }
            ModalKind::ModelManager => {
                if self.model_manager.open {
                    let mm_action = crate::wm::modal::ModalOverlay::handle_key(
                        &mut self.model_manager,
                        action,
                        app,
                        tx,
                    );
                    self.dispatch_manager_action(mm_action);
                    (true, None)
                } else {
                    (false, None)
                }
            }
            ModalKind::McpEditor => {
                let result = if self.mcp_editor.open {
                    self.mcp_editor.handle_key(action, app, tx)
                } else {
                    None
                };
                (result.is_some(), result)
            }
            ModalKind::Onboarding => {
                if self.onboarding_open {
                    let event = self.onboarding.handle_key(action);
                    self.dispatch_onboarding_event(event, app, tx);
                }
                (true, None)
            }
            ModalKind::ProviderManager => {
                if self.provider_manager.open {
                    let pm_action = self.provider_manager.handle_key(action, tx);
                    self.dispatch_manager_action(pm_action);
                    self.drain_provider_feedback(app);
                }
                (true, None)
            }
            ModalKind::AliasManager => {
                if self.alias_manager.open {
                    self.alias_manager.handle_key(action, tx);
                    self.sync_model_alias_references();
                }
                (true, None)
            }
            ModalKind::ThemePicker => {
                if self.theme_picker_open {
                    self.handle_theme_picker_key(action, app);
                }
                (true, None)
            }
            ModalKind::TrustModePicker => {
                if self.trust_mode_picker_open {
                    self.handle_trust_mode_picker_key(action, app, tx);
                }
                (true, None)
            }
            ModalKind::Palette => {
                if self.palette.open {
                    let result = self.palette.handle_key(action, app, tx);
                    let consumed = result.is_some();
                    (consumed, result)
                } else {
                    (true, None)
                }
            }
            ModalKind::ProjectPicker => {
                self.project_picker.key(action, tx);
                (true, None)
            }
            ModalKind::HistorySearch => {
                let result = if self.history_search.open {
                    self.history_search.handle_key(action, app, tx)
                } else {
                    None
                };
                (result.is_some(), result)
            }
            ModalKind::Form => {
                let result = if self.form_modal.open {
                    self.form_modal.handle_key(action, app, tx)
                } else {
                    None
                };
                (result.is_some(), result)
            }
            ModalKind::CompactReview => {
                let result = if let Some(m) = &mut self.compact_review {
                    m.handle_key(action, app, tx)
                } else {
                    None
                };
                (result.is_some(), result)
            }
            ModalKind::HandoffConflict => {
                let result = if let Some(m) = &mut self.handoff_conflict {
                    let result = m.handle_key(action, app, tx);
                    if m.is_dismissed() {
                        self.handoff_conflict = None;
                    }
                    result
                } else {
                    None
                };
                (result.is_some(), result)
            }
            ModalKind::SessionSwitcher => {
                let result = if self.session_switcher.open {
                    self.session_switcher.handle_key(action, app, tx)
                } else {
                    None
                };
                (result.is_some(), result)
            }
        }
    }

    pub(crate) fn handle_settings_mouse(
        &mut self,
        kind: ModalKind,
        event: &crossterm::event::MouseEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        if !self.settings_blocked(kind) {
            return false;
        }
        let hovered = self
            .settings_actions
            .iter()
            .position(|(_, rect)| rect.contains((event.column, event.row).into()));
        if hovered != self.settings_hover {
            self.settings_hover = hovered;
            app.mark_visual_dirty();
        }
        if matches!(event.kind, MouseEventKind::Up(MouseButton::Left))
            && let Some((retry, _)) = hovered.and_then(|index| self.settings_actions.get(index))
        {
            let action = if *retry {
                crate::keys::KeyAction::Char('r')
            } else {
                crate::keys::KeyAction::Escape
            };
            self.handle_key_top(kind, &action, app, tx);
        }
        true
    }

    fn dispatch_model_switch(
        &mut self,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        if let Some(request) = self.model_picker.take_switch_request() {
            let dispatched = tx.is_some_and(|tx| {
                let command = if app.question.is_some() {
                    if app
                        .question
                        .as_ref()
                        .is_some_and(|ask| ask.remote_host.is_some())
                        && !self
                            .model_picker
                            .can_select_question_model(app, &request.model)
                    {
                        return false;
                    }
                    crate::TuiControl::Question(crate::quick_ask::Command::SwitchModel {
                        request_id: request.request_id,
                        model: request.model.clone(),
                        effort: app.input_reasoning.clone(),
                    })
                } else if self.model_picker.has_remote_source() {
                    let Some((expected_revision, expected_model)) =
                        self.model_picker.remote_selection(app, &request.model)
                    else {
                        return false;
                    };
                    crate::TuiControl::SwitchRemoteModel {
                        request_id: request.request_id,
                        model: request.model.clone(),
                        expected_model,
                        expected_revision,
                    }
                } else {
                    crate::TuiControl::SwitchModel {
                        request_id: request.request_id,
                        model: request.model.clone(),
                    }
                };
                tx.send(command).is_ok()
            });
            if !dispatched {
                self.model_picker
                    .finish_switch(request.request_id, &request.model, false);
                app.push_toast(
                    "model switch is unavailable".to_string(),
                    crate::app::NoteLevel::Error,
                    std::time::Duration::from_secs(5),
                    crate::app::ToastPosition::TopRight,
                );
            }
        }
    }

    pub(super) fn handle_model_picker_mouse(
        &mut self,
        event: &crossterm::event::MouseEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        if !self.model_picker.matches_view(app) {
            return;
        }
        self.model_picker.handle_mouse(event);
        self.dispatch_model_switch(app, tx);
    }

    pub(crate) fn dispatch_onboarding_event(
        &mut self,
        event: crate::onboarding::OnboardingEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        use crate::onboarding::OnboardingEvent;
        match event {
            OnboardingEvent::None => {}
            OnboardingEvent::OpenProviderManager => self.provider_manager.open_add(),
            OnboardingEvent::OpenModelManager => self.model_manager.open(),
            OnboardingEvent::Save => self.onboarding.save(tx),
            OnboardingEvent::Completed | OnboardingEvent::Skipped => {
                self.onboarding_open = false;
                app.onboarding_skipped = true;
                if event == OnboardingEvent::Completed {
                    app.hints_dismissed = false;
                }
                app.save_ui_state();
                let (message, level) = if event == OnboardingEvent::Completed {
                    (
                        "Setup complete — smart model configured",
                        crate::app::NoteLevel::Success,
                    )
                } else {
                    (
                        "Open Provider Manager to finish setup",
                        crate::app::NoteLevel::Warn,
                    )
                };
                app.push_toast(
                    message,
                    level,
                    std::time::Duration::from_secs(5),
                    crate::app::ToastPosition::TopRight,
                );
            }
        }
    }

    pub(super) fn handle_onboarding_mouse(
        &mut self,
        event: &crossterm::event::MouseEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        let event = self.onboarding.handle_mouse(event);
        self.dispatch_onboarding_event(event, app, tx);
    }

    pub(super) fn handle_provider_mouse(
        &mut self,
        event: &crossterm::event::MouseEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        let action = self.provider_manager.handle_mouse(event, tx);
        self.dispatch_manager_action(action);
        self.drain_provider_feedback(app);
    }

    pub(super) fn handle_model_mouse(
        &mut self,
        event: &crossterm::event::MouseEvent,
        tx: Option<&crate::ControlSender>,
    ) {
        let action = self.model_manager.handle_mouse(event, tx);
        self.dispatch_manager_action(action);
    }

    fn dispatch_manager_action(&mut self, action: Option<ModalAction>) {
        match action {
            Some(ModalAction::OpenModelManager(provider)) => {
                self.model_manager.settings = self.provider_manager.settings.clone();
                self.model_manager.open_with_provider(&provider);
            }
            Some(ModalAction::OpenAliasForModel(model)) => {
                self.alias_manager.settings = self.model_manager.settings.clone();
                self.alias_manager.open_form_with_model(&model);
            }
            Some(ModalAction::OpenAliasManager) => {
                self.alias_manager.settings = self.model_manager.settings.clone();
                self.alias_manager.open();
            }
            _ => {}
        }
    }

    pub(super) fn handle_alias_mouse(
        &mut self,
        event: &crossterm::event::MouseEvent,
        tx: Option<&crate::ControlSender>,
    ) {
        self.alias_manager.handle_mouse(event, tx);
        self.sync_model_alias_references();
    }

    fn sync_model_alias_references(&mut self) {
        if !self.alias_manager.open {
            self.model_manager.refresh_delete_references();
        }
    }

    fn drain_provider_feedback(&mut self, app: &mut crate::app::AppState) {
        if self.onboarding_open
            && !self.provider_manager.open
            && !self.provider_manager.has_pending_mutation()
        {
            self.onboarding.check_provider_manager_closed();
        }
        while let Some(feedback) = self.provider_manager.take_feedback() {
            let (message, level, duration) = match feedback {
                crate::provider_manager::ProviderFeedback::RefreshStarted => (
                    "refreshing models…",
                    crate::app::NoteLevel::Info,
                    std::time::Duration::from_secs(2),
                ),
                crate::provider_manager::ProviderFeedback::TestStarted => (
                    "testing directory connection…",
                    crate::app::NoteLevel::Info,
                    std::time::Duration::from_secs(5),
                ),
                crate::provider_manager::ProviderFeedback::DispatchUnavailable => (
                    "provider operation is unavailable",
                    crate::app::NoteLevel::Error,
                    std::time::Duration::from_secs(5),
                ),
                crate::provider_manager::ProviderFeedback::InvalidTestConfiguration => (
                    "provider test configuration is invalid",
                    crate::app::NoteLevel::Error,
                    std::time::Duration::from_secs(5),
                ),
            };
            app.push_toast(
                message.to_string(),
                level,
                duration,
                crate::app::ToastPosition::TopRight,
            );
        }
    }

    pub fn resolve_model_switch(
        &mut self,
        app: &mut crate::app::AppState,
        request_id: u64,
        model: String,
        result: Result<String, String>,
    ) {
        let succeeded = result.is_ok();
        if !self
            .model_picker
            .finish_switch(request_id, &model, succeeded)
        {
            return;
        }
        match result {
            Ok(active_model) => {
                if let Some(question) = &app.question {
                    question.set_model(active_model.clone());
                }
                app.context.model = active_model.clone();
                if app.reconcile_input_reasoning() {
                    app.save_ui_state();
                }
                app.push_toast(
                    format!("model switched to {active_model}"),
                    crate::app::NoteLevel::Success,
                    std::time::Duration::from_secs(3),
                    crate::app::ToastPosition::TopRight,
                );
            }
            Err(error) => app.push_toast(
                format!("failed to switch to {model}: {error}"),
                crate::app::NoteLevel::Error,
                std::time::Duration::from_secs(5),
                crate::app::ToastPosition::TopRight,
            ),
        }
    }

    /// Get cursor position for the topmost modal.
    pub fn cursor_position(&self, kind: ModalKind) -> Option<(u16, u16)> {
        if self.settings_blocked(kind) {
            return None;
        }
        match kind {
            ModalKind::Palette => self.palette.cursor_position(),
            ModalKind::HistorySearch => self.history_search.cursor_position(),
            ModalKind::ProjectPicker => self.project_picker.cursor(),
            ModalKind::Form => self.form_modal.cursor_position(),
            ModalKind::CompactReview => self.compact_review.as_ref()?.cursor_position(),
            ModalKind::AliasManager => self.alias_manager.cursor_position(),
            ModalKind::McpEditor => self.mcp_editor.cursor_position(),
            ModalKind::ModelPicker => self.model_picker.cursor_position(),
            _ => None,
        }
    }

    /// Compute the modal's centered rect within the viewport.
    pub fn compute_rect(&self, kind: ModalKind, canvas: Rect) -> Rect {
        match kind {
            ModalKind::InputConsole => Rect::default(),
            ModalKind::ProjectPicker => center_rect(
                canvas,
                canvas.width.saturating_sub(4).min(82),
                canvas.height.saturating_sub(4).min(26),
            ),
            ModalKind::ReasoningPicker => self.reasoning_picker.bounds(canvas),
            ModalKind::Palette => {
                let w = canvas.width.saturating_sub(4).clamp(40, 80);
                let desired = 4 + self.palette.display_len() as u16 + 2;
                let h = canvas.height.saturating_sub(4).min(desired).max(6);
                center_rect(canvas, w, h)
            }
            ModalKind::Form => {
                let outer_width = (canvas.width.saturating_mul(3) / 4).clamp(50, 100);
                let content_lines = self
                    .form_modal
                    .content_height(outer_width.saturating_sub(4));
                let outer_height = (content_lines + 6).min(canvas.height.saturating_sub(4).max(6));
                center_rect(canvas, outer_width, outer_height)
            }
            ModalKind::CompactReview => {
                let w = canvas.width.saturating_sub(4).clamp(60, 140);
                let h = canvas.height.saturating_sub(4).clamp(16, 40);
                center_rect(canvas, w, h)
            }
            ModalKind::HandoffConflict => {
                let w = canvas.width.saturating_sub(4).clamp(56, 92);
                let h = canvas.height.saturating_sub(4).clamp(14, 28);
                center_rect(canvas, w, h)
            }
            ModalKind::SessionSwitcher => {
                let w = canvas
                    .width
                    .saturating_sub(4)
                    .clamp(72, crate::session_switcher::SESSION_SWITCHER_WIDTH);
                let max_height = canvas.height.saturating_sub(4);
                let h = session_switcher_height(
                    self.session_switcher.desired_list_height(),
                    max_height,
                );
                center_rect(canvas, w, h)
            }
            ModalKind::HistorySearch => {
                let w = canvas.width.saturating_sub(4).clamp(70, 140);
                let h = canvas.height.saturating_sub(4).clamp(20, 42);
                center_rect(canvas, w, h)
            }
            ModalKind::ProviderManager => {
                if canvas.width < 55 || canvas.height < 22 {
                    canvas
                } else {
                    center_rect(
                        canvas,
                        canvas.width.saturating_sub(4).min(108),
                        canvas.height.saturating_sub(2).min(42),
                    )
                }
            }
            ModalKind::AliasManager => {
                if canvas.width < 55 || canvas.height < 22 {
                    canvas
                } else if self.alias_manager.show_form {
                    let w = canvas.width.saturating_sub(4).min(96);
                    let h = canvas.height.saturating_sub(2).min(40);
                    center_rect(canvas, w, h)
                } else {
                    let w = canvas.width.saturating_sub(4).min(84);
                    let h = canvas.height.saturating_sub(2).min(32);
                    center_rect(canvas, w, h)
                }
            }
            ModalKind::ModelPicker => {
                let w = canvas.width.saturating_sub(4).min(84);
                let h = canvas.height.saturating_sub(2).min(34);
                center_rect(canvas, w, h)
            }
            ModalKind::ModelManager => {
                if canvas.width < 55 || canvas.height < 22 {
                    canvas
                } else {
                    center_rect(
                        canvas,
                        canvas.width.saturating_sub(4).min(108),
                        canvas.height.saturating_sub(2).min(42),
                    )
                }
            }
            ModalKind::McpEditor => {
                let w = canvas.width.saturating_sub(4).min(96);
                let h = canvas.height.saturating_sub(2).min(40);
                center_rect(canvas, w, h)
            }
            ModalKind::Onboarding => {
                if canvas.width < 60 || canvas.height < 20 {
                    canvas
                } else {
                    let w = canvas.width.saturating_sub(4).clamp(54, 82);
                    let h = canvas.height.saturating_sub(2).clamp(18, 30);
                    center_rect(canvas, w, h)
                }
            }
            ModalKind::ThemePicker => {
                let h = 5u16 * 3 + 7;
                let w = 70u16.min(canvas.width);
                center_rect(canvas, w, h)
            }
            ModalKind::TrustModePicker => {
                let h = atman_runtime::trust::TrustMode::all().len() as u16 * 3 + 7;
                let w = 70u16.min(canvas.width);
                center_rect(canvas, w, h)
            }
        }
    }

    /// Title for the modal shell header.
    pub fn title_for(&self, kind: ModalKind) -> ratatui::text::Line<'static> {
        let t = crate::theme::theme();
        use ratatui::style::{Modifier, Style};
        use ratatui::text::{Line, Span};
        match kind {
            ModalKind::ReasoningPicker => Line::from("Reasoning"),
            ModalKind::ProjectPicker => Line::from("New Project"),
            ModalKind::InputConsole => Line::from("Permissions"),
            ModalKind::Palette => Line::from(Span::styled(
                if self.palette.has_host_selector() {
                    "Command Palette (Tab: host · Esc: close)"
                } else {
                    "Command Palette (Esc to close)"
                },
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::Form => {
                let title = self
                    .form_modal
                    .current_kind()
                    .map(|kind| match kind.discriminator() {
                        "text" => "Text Input",
                        "confirm" => "Confirm",
                        "select" => "Select",
                        _ => "Form",
                    })
                    .unwrap_or("Form");
                Line::from(Span::styled(
                    title.to_string(),
                    Style::default().fg(t.tinted_fg.into()),
                ))
            }
            ModalKind::CompactReview => {
                if let Some(m) = &self.compact_review {
                    Line::from(Span::styled(
                        format!(
                            "Review Compaction — slice {}..{} ({} msgs, ~{} tokens)",
                            m.pending.range_start,
                            m.pending.range_end,
                            m.pending.slice_count,
                            m.pending.tokens_before,
                        ),
                        Style::default().fg(t.warn.into()),
                    ))
                } else {
                    Line::default()
                }
            }
            ModalKind::HandoffConflict => self
                .handoff_conflict
                .as_ref()
                .map(|m| m.title())
                .unwrap_or_default(),
            ModalKind::SessionSwitcher => {
                let title = if self.session_switcher.rename_mode {
                    format!(
                        " Rename · {}▏ · Enter save · Esc cancel ",
                        self.session_switcher.rename_buf.buf()
                    )
                } else if self.session_switcher.delete_armed.is_some() {
                    " Delete? · d again to confirm · any other key cancels ".to_string()
                } else if self.session_switcher.filter_mode {
                    format!(
                        " Filter · {}▏ · Esc/Enter done ",
                        self.session_switcher.filter.buf()
                    )
                } else {
                    format!(" Sessions · {} ", self.session_switcher.scope.label())
                };
                let color = if self.session_switcher.rename_mode {
                    t.warn
                } else if self.session_switcher.delete_armed.is_some() {
                    t.error
                } else {
                    t.accent
                };
                Line::from(Span::styled(
                    title,
                    Style::default()
                        .fg(color.into())
                        .add_modifier(Modifier::BOLD),
                ))
            }
            ModalKind::HistorySearch => self.history_search.title(),
            ModalKind::ProviderManager => Line::from(Span::styled(
                match self.provider_manager.settings.remote_host() {
                    Some(host) => format!("Provider Manager · {host}"),
                    None => "Provider Manager".into(),
                },
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::AliasManager => Line::from(Span::styled(
                {
                    let base = if self.alias_manager.show_form {
                        "Alias Form"
                    } else {
                        "Aliases"
                    };
                    match self.alias_manager.settings.remote_host() {
                        Some(host) => format!("{base} · {host}"),
                        None => base.into(),
                    }
                },
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::ModelPicker => Line::from(Span::styled(
                "Switch Model",
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::ModelManager => Line::from(Span::styled(
                match self.model_manager.settings.remote_host() {
                    Some(host) => format!("Model Manager · {host}"),
                    None => "Model Manager".into(),
                },
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::McpEditor => self.mcp_editor.title(),
            ModalKind::Onboarding => Line::from(Span::styled(
                "Welcome to atman",
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::ThemePicker => Line::from(Span::styled(
                "Theme",
                Style::default().fg(t.tinted_fg.into()),
            )),
            ModalKind::TrustModePicker => Line::from(Span::styled(
                "Trust Mode",
                Style::default().fg(t.tinted_fg.into()),
            )),
        }
    }

    /// Icon for the modal shell header.
    pub fn icon_for(&self, kind: ModalKind) -> &'static str {
        match kind {
            ModalKind::Palette => "⌘",
            ModalKind::Form => "✎",
            ModalKind::CompactReview => "◫",
            ModalKind::HandoffConflict => "!",
            ModalKind::SessionSwitcher => "▣",
            ModalKind::HistorySearch => "⌕",
            ModalKind::ProjectPicker => "+",
            ModalKind::ProviderManager => "⚙",
            ModalKind::AliasManager => "@",
            ModalKind::ModelPicker => "\u{25C6}",
            ModalKind::ModelManager => "\u{25C6}",
            ModalKind::McpEditor => "⚙",
            ModalKind::Onboarding => "\u{2726}",
            ModalKind::ThemePicker => "◐",
            ModalKind::TrustModePicker => "⚡",
            ModalKind::ReasoningPicker => "⋯",
            ModalKind::InputConsole => "▰",
        }
    }

    /// Accent color for the modal shell header.
    pub fn accent_for(&self, kind: ModalKind, t: &crate::theme::Theme) -> ratatui::style::Color {
        match kind {
            ModalKind::CompactReview | ModalKind::HandoffConflict => t.warn.into(),
            ModalKind::SessionSwitcher => {
                if self.session_switcher.rename_mode {
                    t.warn.into()
                } else if self.session_switcher.delete_armed.is_some() {
                    t.error.into()
                } else {
                    t.accent.into()
                }
            }
            ModalKind::HistorySearch => match self.history_search.scope {
                crate::history_search_modal::HistorySearchScope::Session
                | crate::history_search_modal::HistorySearchScope::Hosts => t.accent.into(),
                crate::history_search_modal::HistorySearchScope::Project => t.warn.into(),
            },
            _ => t.accent.into(),
        }
    }

    // ── Theme picker ──

    fn render_theme_picker_content(
        &mut self,
        f: &mut Frame,
        area: Rect,
        app: &crate::app::AppState,
        t: &crate::theme::Theme,
    ) {
        use ratatui::style::{Modifier, Style};
        use ratatui::text::{Line, Span};

        let themes = [
            ("default", "calm / steady / eager / reckless"),
            ("wuxia", "守拙 / 行云 / 破竹 / 逍遥"),
            ("animal", "🦔 hedgehog / 🐱 cat / 🐶 dog / 🦡 honey-badger"),
            ("weather", "🌧 drizzle / ☀️ clear / ⛈ storm / 🌪 tornado"),
            ("drink", "💧 water / ☕ coffee / ☕ espresso / 🧪 bleach"),
        ];
        let items: Vec<Line> = themes
            .iter()
            .map(|(id, desc)| {
                let is_current = app.trust.theme.to_string() == *id;
                let marker = if is_current { "  ← current" } else { "" };
                Line::from(vec![
                    Span::styled(
                        format!(" {:<10}", id),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("  {}{}", desc, marker)),
                ])
            })
            .collect();
        self.render_picker_rows(
            ModalKind::ThemePicker,
            f,
            area,
            items,
            app.picker_selected,
            t,
        );
    }

    fn handle_theme_picker_key(
        &mut self,
        action: &crate::keys::KeyAction,
        app: &mut crate::app::AppState,
    ) {
        let themes = atman_runtime::trust::Theme::all();
        let max = themes.len();
        match action {
            crate::keys::KeyAction::Escape => {
                self.theme_picker_open = false;
            }
            crate::keys::KeyAction::HistoryUp | crate::keys::KeyAction::CursorLeft => {
                app.picker_selected = app.picker_selected.checked_sub(1).unwrap_or(max - 1);
            }
            crate::keys::KeyAction::HistoryDown | crate::keys::KeyAction::CursorRight => {
                app.picker_selected = (app.picker_selected + 1) % max;
            }
            crate::keys::KeyAction::Submit | crate::keys::KeyAction::Char('\r') => {
                app.trust.theme = themes[app.picker_selected.min(max - 1)];
                self.theme_picker_open = false;
                app.save_ui_state();
            }
            crate::keys::KeyAction::Quit => app.should_quit = true,
            _ => {}
        }
    }

    // ── Trust mode picker ──

    fn render_trust_mode_picker_content(
        &mut self,
        f: &mut Frame,
        area: Rect,
        app: &crate::app::AppState,
        t: &crate::theme::Theme,
    ) {
        use ratatui::style::{Modifier, Style};
        use ratatui::text::{Line, Span};

        let draft = if app.input_preferences.is_some() {
            &app.trust
        } else {
            self.trust_draft.as_ref().unwrap_or(&app.trust)
        };
        let modes = atman_runtime::trust::TrustMode::all();
        let policy_pending = app.items.remote.address.is_some()
            && app
                .items
                .remote
                .composer
                .as_ref()
                .is_none_or(|composer| composer.eager_policy.is_none());
        let items: Vec<Line> = modes
            .iter()
            .map(|&m| {
                let d = app.trust.theme.display(m);
                let color = match d.color {
                    atman_runtime::trust::ModeColor::Cyan => t.accent.into(),
                    atman_runtime::trust::ModeColor::Green => t.success.into(),
                    atman_runtime::trust::ModeColor::Yellow => t.warn.into(),
                    atman_runtime::trust::ModeColor::Orange => {
                        ratatui::style::Color::Rgb(208, 135, 22)
                    }
                    atman_runtime::trust::ModeColor::Red => t.error.into(),
                };
                let marker = if m == app.trust.mode {
                    "← current"
                } else {
                    ""
                };
                let matrix = if policy_pending {
                    marker.to_owned()
                } else if m == atman_runtime::trust::TrustMode::Reckless {
                    "T0–T4: unrestricted".to_owned()
                } else {
                    let config = atman_runtime::trust::TrustConfig {
                        mode: m,
                        ..draft.clone()
                    };
                    let tiers = [
                        atman_runtime::tool::Tier::Zero,
                        atman_runtime::tool::Tier::One,
                        atman_runtime::tool::Tier::Two,
                        atman_runtime::tool::Tier::Three,
                        atman_runtime::tool::Tier::Four,
                    ];
                    let actions = tiers
                        .iter()
                        .map(|tier| format!("{:?}", config.resolve_tier(*tier)))
                        .collect::<Vec<_>>();
                    let risks = [
                        (
                            "x",
                            config.resolve_risk(atman_runtime::trust::RiskKind::WorkspaceExternal),
                        ),
                        (
                            "n",
                            config.resolve_risk(atman_runtime::trust::RiskKind::Network),
                        ),
                        (
                            "i",
                            config.resolve_risk(atman_runtime::trust::RiskKind::Irreversible),
                        ),
                        (
                            "w",
                            config.resolve_risk(atman_runtime::trust::RiskKind::FilesystemWrite),
                        ),
                        (
                            "p",
                            config.resolve_risk(atman_runtime::trust::RiskKind::ProcessSpawn),
                        ),
                        (
                            "r",
                            config.resolve_risk(atman_runtime::trust::RiskKind::RepositoryMutation),
                        ),
                    ];
                    let risk_summary = risks
                        .iter()
                        .map(|(key, action)| format!("{key}:{action:?}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!(
                        "T0–T4 {} · risks {risk_summary} · escalation {}",
                        actions.join("/"),
                        config.escalation.label()
                    )
                };
                Line::from(vec![
                    Span::styled(format!(" {} ", d.emoji), Style::default().fg(color)),
                    Span::styled(
                        format!("{:<14}", d.name),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(if policy_pending {
                        format!("  {}  {matrix}", d.description)
                    } else {
                        format!("  {} · {}  {marker}", d.description, matrix)
                    }),
                ])
            })
            .collect();
        self.render_picker_rows(
            ModalKind::TrustModePicker,
            f,
            area,
            items,
            app.picker_selected,
            t,
        );
    }

    fn render_picker_rows(
        &mut self,
        kind: ModalKind,
        f: &mut Frame,
        area: Rect,
        rows: Vec<ratatui::text::Line<'_>>,
        selected: usize,
        t: &crate::theme::Theme,
    ) {
        use ratatui::{style::Style, widgets::Paragraph};
        self.picker_hits.clear();
        if self.picker_kind != Some(kind) {
            self.picker_hover = None;
        }
        self.picker_kind = Some(kind);
        let footer_height = 3.min(area.height);
        let list_height = area.height.saturating_sub(footer_height + 1);
        let visible = (list_height / 3).max(1) as usize;
        let start = selected / visible * visible;
        for (slot, (index, line)) in rows
            .into_iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            let rect = Rect::new(
                area.x,
                area.y + slot as u16 * 3,
                area.width,
                3.min(list_height),
            );
            if rect.is_empty() {
                continue;
            }
            let action = PickerAction::Select(index);
            let bg = crate::settings_form::render_record(
                f,
                rect,
                index == selected,
                self.picker_hover == Some(action),
                t,
            );
            f.render_widget(
                Paragraph::new(line).style(Style::default().fg(t.tinted_fg.into()).bg(bg)),
                Rect::new(
                    rect.x + 2.min(rect.width),
                    rect.y + rect.height.saturating_sub(1) / 2,
                    rect.width.saturating_sub(4),
                    1,
                ),
            );
            self.picker_hits.push((action, rect));
        }
        let footer = Rect::new(
            area.x,
            area.bottom().saturating_sub(footer_height),
            area.width,
            footer_height,
        );
        let cancel = Rect::new(
            footer.right().saturating_sub(14.min(footer.width)),
            footer.y,
            14.min(footer.width),
            footer.height,
        );
        crate::settings_form::render_action(
            f,
            cancel,
            &crate::settings_form::Action {
                label: "Cancel",
                shortcut: "Esc",
                hovered: self.picker_hover == Some(PickerAction::Cancel),
                ..Default::default()
            },
            t,
        );
        self.picker_hits.push((PickerAction::Cancel, cancel));
        f.render_widget(
            Paragraph::new("↑↓ select · Enter / click apply")
                .style(Style::default().fg(t.subtle_fg.into())),
            Rect::new(
                footer.x,
                footer.y + footer.height.saturating_sub(1) / 2,
                footer.width.saturating_sub(cancel.width + 1),
                1,
            ),
        );
    }

    pub fn handle_picker_mouse(
        &mut self,
        kind: ModalKind,
        event: &crossterm::event::MouseEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        use crate::keys::KeyAction;
        use crossterm::event::{MouseButton, MouseEventKind};
        if self.picker_kind != Some(kind) {
            return;
        }
        let hit = self
            .picker_hits
            .iter()
            .find(|(_, rect)| rect.contains((event.column, event.row).into()))
            .map(|(action, _)| *action);
        let key = match event.kind {
            MouseEventKind::Moved => {
                self.picker_hover = hit;
                None
            }
            MouseEventKind::Down(MouseButton::Left) => match hit {
                Some(PickerAction::Select(index)) => {
                    app.picker_selected = index;
                    Some(KeyAction::Submit)
                }
                Some(PickerAction::Cancel) => Some(KeyAction::Escape),
                None => None,
            },
            MouseEventKind::ScrollUp => Some(KeyAction::HistoryUp),
            MouseEventKind::ScrollDown => Some(KeyAction::HistoryDown),
            _ => None,
        };
        if let Some(key) = key {
            self.handle_key_top(kind, &key, app, tx);
        }
    }

    fn handle_trust_mode_picker_key(
        &mut self,
        action: &crate::keys::KeyAction,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        use atman_runtime::user_input::preferences::PreferenceEdit;

        if app.input_preferences_waiting()
            && matches!(
                action,
                crate::keys::KeyAction::Submit | crate::keys::KeyAction::Char(_)
            )
        {
            return;
        }
        let modes = atman_runtime::trust::TrustMode::all();
        let remote = app.items.remote.address.is_some();
        let edit_rules = !remote
            || app.items.remote.composer.as_ref().is_some_and(|view| {
                view.edit_revisions
                    .as_ref()
                    .is_some_and(|revisions| revisions.eager_policy.is_some())
            });
        let max = modes.len();
        let draft = self.trust_draft.get_or_insert_with(|| app.trust.clone());
        if app.input_preferences.is_some() || remote {
            draft.clone_from(&app.trust);
        }
        let update =
            |app: &mut crate::app::AppState, edit, draft: &atman_runtime::trust::TrustConfig| {
                if let Err(error) = app.edit_input_trust(edit, draft.clone(), tx) {
                    app.push_note(error, crate::app::NoteLevel::Warn);
                    return false;
                }
                true
            };
        match action {
            crate::keys::KeyAction::Escape => {
                self.trust_mode_picker_open = false;
                self.trust_draft = None;
            }
            crate::keys::KeyAction::HistoryUp | crate::keys::KeyAction::CursorLeft => {
                app.picker_selected = app.picker_selected.checked_sub(1).unwrap_or(max - 1);
            }
            crate::keys::KeyAction::HistoryDown | crate::keys::KeyAction::CursorRight => {
                app.picker_selected = (app.picker_selected + 1) % max;
            }
            crate::keys::KeyAction::Char(c @ '0'..='4')
                if edit_rules
                    && modes[app.picker_selected.min(max - 1)]
                        == atman_runtime::trust::TrustMode::Eager =>
            {
                let tier = match c {
                    '0' => atman_runtime::tool::Tier::Zero,
                    '1' => atman_runtime::tool::Tier::One,
                    '2' => atman_runtime::tool::Tier::Two,
                    '3' => atman_runtime::tool::Tier::Three,
                    _ => atman_runtime::tool::Tier::Four,
                };
                let current = draft.resolve_tier(tier);
                let slot = match tier {
                    atman_runtime::tool::Tier::Zero => &mut draft.tiers.eager.tier0,
                    atman_runtime::tool::Tier::One => &mut draft.tiers.eager.tier1,
                    atman_runtime::tool::Tier::Two => &mut draft.tiers.eager.tier2,
                    atman_runtime::tool::Tier::Three => &mut draft.tiers.eager.tier3,
                    atman_runtime::tool::Tier::Four => &mut draft.tiers.eager.tier4,
                };
                let action = Some(next_policy_action(current));
                *slot = action;
                update(app, PreferenceEdit::EagerTier { tier, action }, draft);
            }
            crate::keys::KeyAction::Char(c @ ('n' | 'w' | 'i' | 'x' | 'p' | 'r'))
                if edit_rules
                    && modes[app.picker_selected.min(max - 1)]
                        == atman_runtime::trust::TrustMode::Eager =>
            {
                let risk = match c {
                    'n' => atman_runtime::trust::RiskKind::Network,
                    'w' => atman_runtime::trust::RiskKind::FilesystemWrite,
                    'i' => atman_runtime::trust::RiskKind::Irreversible,
                    'x' => atman_runtime::trust::RiskKind::WorkspaceExternal,
                    'p' => atman_runtime::trust::RiskKind::ProcessSpawn,
                    _ => atman_runtime::trust::RiskKind::RepositoryMutation,
                };
                let current = draft.resolve_risk(risk);
                let slot = match c {
                    'n' => &mut draft.risks.eager.network,
                    'w' => &mut draft.risks.eager.filesystem_write,
                    'i' => &mut draft.risks.eager.irreversible,
                    'x' => &mut draft.risks.eager.outside_workspace,
                    'p' => &mut draft.risks.eager.process_spawn,
                    _ => &mut draft.risks.eager.repository_mutation,
                };
                let action = Some(next_policy_action(current));
                *slot = action;
                update(app, PreferenceEdit::EagerRisk { risk, action }, draft);
            }
            crate::keys::KeyAction::Char('e')
                if modes[app.picker_selected.min(max - 1)]
                    == atman_runtime::trust::TrustMode::Eager =>
            {
                draft.escalation = draft.escalation.next();
                update(app, PreferenceEdit::Escalation(draft.escalation), draft);
            }
            crate::keys::KeyAction::Submit | crate::keys::KeyAction::Char('\r') => {
                let new_mode = modes[app.picker_selected.min(max - 1)];
                let prev = app.trust.mode;
                if new_mode != prev {
                    draft.mode = new_mode;
                    if !update(app, PreferenceEdit::TrustMode(new_mode), draft) {
                        return;
                    }
                    let display = app.trust.theme.display(new_mode);
                    if let Some(warning) = new_mode.warning(&display) {
                        app.push_note(&warning, crate::app::NoteLevel::Warn);
                    }
                }
                self.trust_mode_picker_open = false;
                self.trust_draft = None;
            }
            crate::keys::KeyAction::Quit => app.should_quit = true,
            _ => {}
        }
    }
}

// ── Helpers ──

fn next_policy_action(
    action: atman_runtime::trust::PolicyAction,
) -> atman_runtime::trust::PolicyAction {
    match action {
        atman_runtime::trust::PolicyAction::Auto => atman_runtime::trust::PolicyAction::Ask,
        atman_runtime::trust::PolicyAction::Ask => atman_runtime::trust::PolicyAction::Deny,
        atman_runtime::trust::PolicyAction::Deny => atman_runtime::trust::PolicyAction::Auto,
    }
}

const SESSION_SWITCHER_MIN_HEIGHT: u16 = 10;
const SESSION_SWITCHER_SHELL_HEIGHT: u16 = 3;
const SESSION_SWITCHER_IDENTITY_HEIGHT: u16 = 4;
const SESSION_SWITCHER_LIST_INSET_HEIGHT: u16 = 2;

fn session_switcher_height(list_height: u16, max_height: u16) -> u16 {
    let desired = SESSION_SWITCHER_SHELL_HEIGHT
        + SESSION_SWITCHER_IDENTITY_HEIGHT
        + crate::session_switcher::FOOTER_HEIGHT
        + SESSION_SWITCHER_LIST_INSET_HEIGHT
        + list_height;
    desired.max(SESSION_SWITCHER_MIN_HEIGHT).min(max_height)
}

fn center_rect(canvas: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(canvas.width);
    let h = h.min(canvas.height);
    Rect {
        x: canvas.x + canvas.width.saturating_sub(w) / 2,
        y: canvas.y + canvas.height.saturating_sub(h) / 2,
        width: w,
        height: h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_mouse_uses_rendered_rows_and_the_keyboard_action_path() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        for (width, height) in [(40, 14), (100, 40)] {
            for kind in [ModalKind::ThemePicker, ModalKind::TrustModePicker] {
                let mut wm = crate::wm::WindowManager::default();
                let mut app = crate::app::AppState::default();
                wm.modals.theme_picker_open = kind == ModalKind::ThemePicker;
                wm.modals.trust_mode_picker_open = kind == ModalKind::TrustModePicker;
                let selected = if kind == ModalKind::ThemePicker { 4 } else { 3 };
                app.picker_selected = selected;
                let canvas = Rect::new(0, 0, width, height);
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap();
                terminal
                    .draw(|frame| wm.render(frame, canvas, &mut app))
                    .unwrap();
                let rect = wm
                    .modals
                    .picker_hits
                    .iter()
                    .find(|(hit, _)| *hit == PickerAction::Select(selected))
                    .unwrap()
                    .1;
                assert_eq!(rect.height, 3);
                assert_eq!(rect.intersection(canvas), rect);
                let mut mouse = MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: rect.x + 1,
                    row: rect.bottom() - 1,
                    modifiers: KeyModifiers::NONE,
                };
                assert!(wm.dispatch_mouse(&mouse, &mut app, None).0);
                assert!(wm.modals.picker_hover == Some(PickerAction::Select(selected)));
                let (tx, mut rx) = crate::ControlSender::channel();
                mouse.kind = MouseEventKind::Down(MouseButton::Left);
                assert!(wm.dispatch_mouse(&mouse, &mut app, Some(&tx)).0);
                if kind == ModalKind::ThemePicker {
                    assert!(!wm.modals.theme_picker_open);
                    assert_eq!(app.trust.theme, atman_runtime::trust::Theme::Drink);
                } else {
                    assert!(!wm.modals.trust_mode_picker_open);
                    assert!(
                        matches!(rx.try_recv(), Ok(crate::TuiControl::UpdateTrust(config)) if config.mode == atman_runtime::trust::TrustMode::all()[selected])
                    );
                }
                wm.modals.theme_picker_open = kind == ModalKind::ThemePicker;
                wm.modals.trust_mode_picker_open = kind == ModalKind::TrustModePicker;
                terminal
                    .draw(|frame| wm.render(frame, canvas, &mut app))
                    .unwrap();
                mouse.kind = MouseEventKind::ScrollUp;
                wm.dispatch_mouse(&mouse, &mut app, None);
                assert_eq!(app.picker_selected, selected - 1);
                let cancel = wm
                    .modals
                    .picker_hits
                    .iter()
                    .find(|(hit, _)| *hit == PickerAction::Cancel)
                    .unwrap()
                    .1;
                mouse.kind = MouseEventKind::Down(MouseButton::Left);
                mouse.column = cancel.x;
                mouse.row = cancel.y;
                wm.dispatch_mouse(&mouse, &mut app, None);
                assert!(!wm.modals.theme_picker_open && !wm.modals.trust_mode_picker_open);
            }
        }
    }

    #[test]
    fn settings_forms_fit_small_and_wide_canvases() {
        let mut manager = ModalManager::default();
        manager.provider_manager.in_form = true;
        manager.model_manager.show_form = true;
        for (width, height) in [(40, 14), (80, 30), (140, 60)] {
            let canvas = Rect::new(3, 2, width, height);
            for kind in [
                ModalKind::ProviderManager,
                ModalKind::ModelManager,
                ModalKind::AliasManager,
                ModalKind::McpEditor,
            ] {
                let rect = manager.compute_rect(kind, canvas);
                assert_eq!(rect.intersection(canvas), rect);
                let max_width =
                    if matches!(kind, ModalKind::ProviderManager | ModalKind::ModelManager) {
                        108
                    } else {
                        96
                    };
                assert!(rect.width <= max_width && rect.height <= 44);
            }
        }
    }

    #[test]
    fn modal_geometry_never_exceeds_the_terminal_canvas() {
        for canvas in [
            Rect::new(3, 2, 1, 1),
            Rect::new(3, 2, 40, 14),
            Rect::new(3, 2, 80, 30),
        ] {
            for kind in [
                ModalKind::Palette,
                ModalKind::Form,
                ModalKind::CompactReview,
                ModalKind::HandoffConflict,
                ModalKind::SessionSwitcher,
                ModalKind::HistorySearch,
                ModalKind::AliasManager,
                ModalKind::ModelPicker,
                ModalKind::Onboarding,
                ModalKind::ThemePicker,
                ModalKind::TrustModePicker,
            ] {
                let rect = ModalManager::default().compute_rect(kind, canvas);
                assert_eq!(rect.intersection(canvas), rect, "{kind:?}");
            }
        }
    }

    #[test]
    fn session_switcher_height_accounts_for_dynamic_list_height() {
        assert_eq!(session_switcher_height(3, 40), 18);
        assert_eq!(session_switcher_height(4, 40), 19);
        assert_eq!(session_switcher_height(10, 40), 25);
        assert_eq!(session_switcher_height(10, 16), 16);
        assert_eq!(session_switcher_height(3, 8), 8);
    }

    #[test]
    fn trust_picker_starts_from_the_active_session_mode() {
        let mut manager = ModalManager {
            trust_draft: Some(atman_runtime::trust::TrustConfig::default()),
            ..Default::default()
        };
        let mut app = crate::app::AppState::new("session".into(), None);
        app.trust.mode = atman_runtime::trust::TrustMode::Reckless;
        app.picker_selected = 0;

        manager.open_trust_mode_picker(&mut app);

        assert!(manager.trust_mode_picker_open);
        assert_eq!(manager.trust_draft, Some(app.trust.clone()));
        assert_eq!(
            atman_runtime::trust::TrustMode::all()[app.picker_selected],
            atman_runtime::trust::TrustMode::Reckless
        );
    }

    #[test]
    fn model_switch_result_requires_the_pending_request() {
        let mut manager = ModalManager::default();
        manager.model_picker.open = true;
        let request = manager.model_picker.begin_switch("alias".into()).unwrap();
        let mut app = crate::app::AppState::new("session".into(), None);
        app.context.model = "old-model".into();
        app.input_reasoning = Some(atman_runtime::provider::ReasoningSelection::Disabled);

        manager.resolve_model_switch(
            &mut app,
            request.request_id + 1,
            request.model.clone(),
            Ok("new-model".into()),
        );
        manager.resolve_model_switch(
            &mut app,
            request.request_id,
            "other-alias".into(),
            Ok("new-model".into()),
        );
        assert!(manager.model_picker.is_pending());
        assert!(manager.model_picker.open);
        assert_eq!(app.context.model, "old-model");
        assert!(app.toasts.is_empty());

        manager.resolve_model_switch(
            &mut app,
            request.request_id,
            request.model,
            Err("update rejected".into()),
        );
        assert!(!manager.model_picker.is_pending());
        assert!(manager.model_picker.open);
        assert_eq!(app.context.model, "old-model");
        assert_eq!(
            app.input_reasoning,
            Some(atman_runtime::provider::ReasoningSelection::Disabled)
        );
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].level, crate::app::NoteLevel::Error);

        app.input_reasoning = None;
        let retry = manager.model_picker.begin_switch("alias".into()).unwrap();
        manager.resolve_model_switch(
            &mut app,
            retry.request_id,
            retry.model,
            Ok("new-model".into()),
        );
        assert!(!manager.model_picker.open);
        assert_eq!(app.context.model, "new-model");
        assert_eq!(app.toasts.len(), 2);
        assert_eq!(app.toasts[1].level, crate::app::NoteLevel::Success);
    }

    #[test]
    fn hiding_a_pending_provider_mutation_does_not_fail_onboarding() {
        let mut manager = ModalManager {
            onboarding_open: true,
            ..Default::default()
        };
        manager.provider_manager.open();
        let (tx, _rx) = crate::ControlSender::channel();
        assert_eq!(
            manager.provider_manager.begin_mutation(
                crate::ProviderMutation::Refresh {
                    provider_id: "provider-id".into(),
                },
                Some(&tx),
            ),
            crate::provider_manager::ProviderDispatchOutcome::Started
        );
        let mut app = crate::app::AppState::new("session".into(), None);

        manager.handle_key_top(
            ModalKind::ProviderManager,
            &crate::keys::KeyAction::Escape,
            &mut app,
            Some(&tx),
        );

        assert!(!manager.provider_manager.open);
        assert!(manager.provider_manager.has_pending_mutation());
        assert!(manager.onboarding.error.is_none());
        manager.handle_key_top(
            ModalKind::ProviderManager,
            &crate::keys::KeyAction::Quit,
            &mut app,
            Some(&tx),
        );
        assert!(app.should_quit);
        assert!(manager.provider_manager.has_pending_mutation());
    }

    #[tokio::test]
    async fn unavailable_provider_dispatch_becomes_one_error_toast_on_key() {
        let mut manager = ModalManager::default();
        manager.settings.ready().await;
        manager.bind_settings(manager.settings.clone());
        manager.provider_manager.open();
        assert_eq!(
            manager.provider_manager.begin_mutation(
                crate::ProviderMutation::Refresh {
                    provider_id: "provider-id".into(),
                },
                None,
            ),
            crate::provider_manager::ProviderDispatchOutcome::Unavailable
        );
        let mut app = crate::app::AppState::new("session".into(), None);

        manager.handle_key_top(
            ModalKind::ProviderManager,
            &crate::keys::KeyAction::Char('x'),
            &mut app,
            None,
        );
        manager.handle_key_top(
            ModalKind::ProviderManager,
            &crate::keys::KeyAction::Char('x'),
            &mut app,
            None,
        );

        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].level, crate::app::NoteLevel::Error);
        assert_eq!(app.toasts[0].message, "provider operation is unavailable");
    }
}
