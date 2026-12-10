use crate::wm::modal::{ModalAction, ModalOverlay};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph};

mod discovery;

use crate::key_handler::request_session_switch;
use crate::keys::KeyAction;
use crate::output::loading_sweep;
use crate::project_hub::SessionTarget;
use crate::{SessionPickerRow, TuiControl};

pub const SESSION_SWITCHER_WIDTH: u16 = 104;
pub(crate) const FOOTER_HEIGHT: u16 = 6;

fn selection_action(action: &KeyAction) -> bool {
    matches!(
        action,
        KeyAction::Submit | KeyAction::Delete | KeyAction::Char('r' | 'R' | 'a' | 'A' | 'd' | 'D')
    )
}

#[derive(Clone, Debug)]
pub struct SessionSelection {
    pub target: crate::project_hub::SessionTarget,
    pub destination: Option<crate::control::ViewAddress>,
    pub expected: Option<atman_runtime::event_log::journal::CommitReceipt>,
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug)]
pub struct RenameChoice {
    pub selection: SessionSelection,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionScope {
    #[default]
    Project,
    All,
}

impl SessionScope {
    pub fn toggle(self) -> Self {
        match self {
            SessionScope::Project => SessionScope::All,
            SessionScope::All => SessionScope::Project,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SessionScope::Project => "project only",
            SessionScope::All => "all projects",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionSortMode {
    #[default]
    Recent,
    Busiest,
}

impl SessionSortMode {
    pub fn toggle(self) -> Self {
        match self {
            SessionSortMode::Recent => SessionSortMode::Busiest,
            SessionSortMode::Busiest => SessionSortMode::Recent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SessionSortMode::Recent => "recent",
            SessionSortMode::Busiest => "busiest",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionRowHit {
    index: usize,
    rect: Rect,
}

pub enum RemoteChoices {
    Host {
        alias: String,
        result: Result<Vec<SessionPickerRow>, String>,
    },
    Finished(Result<std::collections::BTreeSet<String>, String>),
}

#[derive(Default)]
pub struct SessionSwitcher {
    discovery: discovery::LegacyDiscovery,
    native: bool,
    project: Option<String>,
    pending: Option<crate::control::ControlTicket>,
    remote_pending: Option<crate::control::ControlTicket>,
    unavailable_hosts: std::collections::BTreeMap<String, String>,
    hidden_hosts: std::collections::BTreeSet<String>,
    loaded_source: Option<uuid::Uuid>,
    indexed_pending: bool,
    saving: Option<crate::project_hub::SessionTarget>,
    error: Option<String>,
    pub open: bool,
    pub scope: SessionScope,
    pub all_rows: Vec<SessionPickerRow>,
    pub rows: Vec<SessionPickerRow>,
    pub selected: usize,
    pub delete_armed: Option<String>,
    pub sort_mode: SessionSortMode,
    pub filter: crate::input::InputEditor,
    pub filter_mode: bool,
    pub rename_mode: bool,
    pub rename_buf: crate::input::InputEditor,
    pub rename_target: Option<String>,
    rename_selection: Option<SessionSelection>,
    viewport_offset: usize,
    hovered: Option<usize>,
    list_rect: Option<Rect>,
    row_hits: Vec<SessionRowHit>,
    buttons: Vec<(Rect, KeyAction)>,
    button_hover: Option<usize>,
}

impl std::fmt::Debug for SessionSwitcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSwitcher")
            .field("open", &self.open)
            .field("rows", &self.rows.len())
            .field("selected", &self.selected)
            .finish()
    }
}

impl SessionSwitcher {
    pub(crate) fn is_waiting(&self) -> bool {
        self.open
            && (self.pending.is_some()
                || self.remote_pending.is_some()
                || self.indexed_pending
                || self.discovery.is_waiting())
    }

    pub(crate) fn has_legacy_load(&self) -> bool {
        self.discovery.is_waiting()
    }

    pub(crate) async fn next_legacy_update(&mut self) {
        let result = self.discovery.next().await;
        if !self.open || self.native {
            return;
        }
        match result {
            Ok(rows) => {
                let selected = self.selected_id();
                self.set_rows(rows);
                if let Some(index) = self
                    .rows
                    .iter()
                    .position(|row| Some(&row.id) == selected.as_ref())
                {
                    self.selected = index;
                    self.ensure_selected_visible();
                }
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub(crate) fn refresh_legacy(&mut self, app: &crate::app::AppState) {
        if !self.open || self.native {
            return;
        }
        self.error = self
            .discovery
            .request(app.session.clone(), self.scope)
            .err();
    }

    pub fn open_for(&mut self, app: &crate::app::AppState, tx: Option<&crate::ControlSender>) {
        let scope = SessionScope::Project;
        if let Some(tx) = tx.filter(|tx| tx.binding().is_some()) {
            if self.native {
                self.close();
                self.open = true;
            } else {
                self.open_with(Vec::new(), scope);
            }
            self.native = true;
            self.project = app.project_root.clone();
            let remote_view = tx.binding().is_some_and(|binding| {
                matches!(
                    binding.flow,
                    crate::control::ViewAddress::Remote { .. }
                        | crate::control::ViewAddress::Directory { .. }
                )
            });
            let sidebar = app.project_sidebar.lock().unwrap();
            self.hidden_hosts = sidebar.hidden_hosts();
            let discover_remote = remote_view || sidebar.has_configured_hosts();
            drop(sidebar);
            if discover_remote {
                if remote_view || self.project.is_none() {
                    self.scope = SessionScope::All;
                }
                self.all_rows.retain(|row| {
                    !row.selection.as_ref().is_some_and(|selection| {
                        matches!(&selection.target, SessionTarget::Remote { host, .. }
                            if self.hidden_hosts.contains(host.alias.as_ref()))
                    })
                });
                if let Ok(Some(ticket)) = tx.send_tracked(TuiControl::ListRemoteSessionChoices {
                    hidden: self.hidden_hosts.clone(),
                }) {
                    self.remote_pending = Some(ticket);
                }
            }
            for row in &mut self.all_rows {
                row.is_current = !app.conversation_closed
                    && row.selection.as_ref().is_some_and(|selection| {
                        tx.binding().is_some_and(|binding| {
                            binding.flow.session_target().as_ref() == Some(&selection.target)
                        })
                    });
            }
            self.sync_current_project();
            self.rebuild_view();
            if !self.hidden_hosts.contains("local") {
                self.request(tx, TuiControl::ListSessionChoices);
            }
        } else {
            self.open_with(Vec::new(), scope);
            self.refresh_legacy(app);
        }
    }

    fn request(&mut self, tx: &crate::ControlSender, command: TuiControl) {
        self.error = None;
        match tx.send_tracked(command) {
            Ok(Some(ticket)) => self.pending = Some(ticket),
            _ => self.error = Some("Session picker is disconnected".into()),
        }
    }

    pub(crate) fn receive(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<Vec<SessionPickerRow>, String>,
    ) -> bool {
        if !self.open
            || self
                .pending
                .as_ref()
                .is_none_or(|pending| Some(pending) != ticket)
        {
            return false;
        }
        self.pending = None;
        match result {
            Ok(mut rows) => {
                if let Some(current) = rows.iter().find(|row| row.is_current) {
                    self.project = current.project.clone();
                }
                self.loaded_source = ticket.map(|ticket| ticket.request_id);
                rows.extend(
                    self.all_rows
                        .iter()
                        .filter(|row| {
                            row.selection.as_ref().is_some_and(|selection| {
                                matches!(
                                    selection.target,
                                    SessionTarget::Indexed(_) | SessionTarget::Remote { .. }
                                )
                            })
                        })
                        .cloned(),
                );
                self.set_rows(rows);
                return true;
            }
            Err(error) => self.error = Some(error),
        }
        false
    }

    pub(crate) fn receive_remote(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        batch: RemoteChoices,
    ) {
        if !self.open
            || self
                .remote_pending
                .as_ref()
                .is_none_or(|pending| Some(pending) != ticket)
        {
            return;
        }
        match batch {
            RemoteChoices::Host {
                alias,
                result: Ok(remote),
            } => {
                self.unavailable_hosts.remove(&alias);
                let mut rows = std::mem::take(&mut self.all_rows);
                rows.retain(|row| {
                    !row.selection.as_ref().is_some_and(|selection| {
                        matches!(&selection.target, SessionTarget::Remote { host, .. } if host.alias.as_ref() == alias)
                    })
                });
                rows.extend(remote);
                self.set_rows(rows);
                self.sync_current_project();
            }
            RemoteChoices::Host {
                alias,
                result: Err(error),
            } => {
                self.unavailable_hosts.insert(alias, error);
            }
            RemoteChoices::Finished(result) => {
                self.remote_pending = None;
                match result {
                    Ok(aliases) => {
                        let mut rows = std::mem::take(&mut self.all_rows);
                        rows.retain(|row| !row.selection.as_ref().is_some_and(|selection| {
                            matches!(&selection.target, SessionTarget::Remote { host, .. } if !aliases.contains(host.alias.as_ref()))
                        }));
                        self.set_rows(rows);
                    }
                    Err(error) => self.error = Some(error),
                }
            }
        }
    }

    pub(crate) fn browse_details(
        &mut self,
        source: uuid::Uuid,
        session: uuid::Uuid,
        details: &crate::project_hub::SessionBrowseDetails,
    ) {
        if self.loaded_source != Some(source) || self.pending.is_some() {
            return;
        }
        let selected = self.selected_id();
        for row in &mut self.all_rows {
            if row.selection.as_ref().is_some_and(|selection| {
                selection.target == crate::project_hub::SessionTarget::Persistent(session)
            }) {
                row.message_count = details.message_count;
                row.goal = details.goal.clone();
            }
        }
        self.rebuild_view();
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref())
        {
            self.selected = index;
            self.ensure_selected_visible();
        }
    }

    pub(crate) fn indexed(
        &mut self,
        source: uuid::Uuid,
        result: Option<&crate::project_hub::IndexedSessionsResult>,
    ) {
        if !self.open || self.loaded_source != Some(source) {
            return;
        }
        self.indexed_pending = result.is_none();
        if self.pending.is_some() && self.saving.is_none() {
            return;
        }
        if let Some(result) = result {
            match result {
                Ok(indexed) => {
                    let mut rows = self.all_rows.clone();
                    rows.retain(|row| {
                        !row.selection.as_ref().is_some_and(|selection| {
                            matches!(
                                selection.target,
                                crate::project_hub::SessionTarget::Indexed(_)
                            )
                        })
                    });
                    rows.extend(indexed.iter().map(|session| {
                        SessionPickerRow {
                            id: format!(
                                "indexed:{}:{}",
                                session.source.index.display(),
                                session.source.session
                            ),
                            is_current: false,
                            name: Some(session.title()),
                            project: session
                                .project
                                .as_ref()
                                .map(|path| path.display().to_string()),
                            message_count: session.user_messages as usize,
                            updated_at: session.updated_at.clone(),
                            goal: None,
                            selection: Some(SessionSelection {
                                target: crate::project_hub::SessionTarget::Indexed(
                                    session.source.clone(),
                                ),
                                destination: None,
                                expected: None,
                                unavailable: None,
                            }),
                        }
                    }));
                    self.set_rows(rows);
                }
                Err(error) => self.error = Some(error.clone()),
            }
        }
    }

    pub(crate) fn renamed(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        result: Result<RenameChoice, String>,
    ) {
        if !self.open
            || self
                .pending
                .as_ref()
                .is_none_or(|pending| Some(pending) != ticket)
        {
            return;
        }
        self.pending = None;
        match result {
            Ok(change) => {
                if let Some(saved) = self.saving.take() {
                    if saved != change.selection.target {
                        self.error =
                            Some("Session rename response targets another selection".into());
                        return;
                    }
                    for row in &mut self.all_rows {
                        if row
                            .selection
                            .as_ref()
                            .is_some_and(|old| old.target == change.selection.target)
                        {
                            row.name = change.title.clone();
                            row.selection = Some(change.selection.clone());
                        }
                    }
                    self.cancel_rename();
                    self.rebuild_view();
                }
            }
            Err(error) => {
                self.saving = None;
                self.error = Some(error);
            }
        }
    }

    pub(crate) fn name_changed(
        &mut self,
        target: &crate::project_hub::SessionTarget,
        title: Option<&str>,
    ) {
        let selected = self.selected_id();
        let offset = self.viewport_offset;
        let mut changed = false;
        for row in &mut self.all_rows {
            if row
                .selection
                .as_ref()
                .is_some_and(|selection| &selection.target == target)
                && row.name.as_deref() != title
            {
                row.name = title.map(str::to_owned);
                changed = true;
            }
        }
        if changed {
            self.rebuild_view();
            if let Some(index) = self
                .rows
                .iter()
                .position(|row| Some(&row.id) == selected.as_ref())
            {
                self.selected = index;
                self.viewport_offset = offset.min(index);
            }
        }
    }

    pub fn open_with(&mut self, rows: Vec<SessionPickerRow>, scope: SessionScope) {
        self.close();
        self.native = false;
        self.hidden_hosts.clear();
        self.scope = scope;
        self.all_rows = rows;
        self.filter.clear();
        self.filter_mode = false;
        self.selected = 0;
        self.open = true;
        self.rebuild_view();
    }

    pub fn set_rows(&mut self, rows: Vec<SessionPickerRow>) {
        let selected = self.selected_id();
        self.all_rows = rows;
        self.rebuild_view();
        self.selected = self
            .rows
            .iter()
            .position(|row| Some(&row.id) == selected.as_ref())
            .unwrap_or_default();
        self.ensure_selected_visible();
    }

    fn sync_current_project(&mut self) {
        if let Some(current) = self.all_rows.iter().find(|row| row.is_current) {
            self.project = current.project.clone();
        }
    }

    pub(crate) fn project_changed(
        &mut self,
        session: uuid::Uuid,
        project: Option<&std::path::Path>,
        tx: Option<&crate::ControlSender>,
    ) {
        for row in &mut self.all_rows {
            if row.selection.as_ref().is_some_and(|selection| {
                selection.target == crate::project_hub::SessionTarget::Persistent(session)
            }) {
                row.project = project.map(|root| root.to_string_lossy().into_owned());
            }
        }
        self.sync_current_project();
        let rows = std::mem::take(&mut self.all_rows);
        self.set_rows(rows);
        if self.open
            && let Some(tx) = tx
        {
            self.request(tx, TuiControl::ListSessionChoices);
        }
    }

    pub fn close(&mut self) {
        self.indexed_pending = false;
        self.discovery.cancel();
        self.pending = None;
        self.remote_pending = None;
        self.unavailable_hosts.clear();
        self.saving = None;
        self.error = None;
        self.cancel_rename();
        self.open = false;
        if !self.native {
            self.rows.clear();
            self.all_rows.clear();
        }
        self.filter.clear();
        self.filter_mode = false;
        self.delete_armed = None;
        self.reset_viewport();
    }

    pub fn toggle_sort(&mut self) {
        self.sort_mode = self.sort_mode.toggle();
        self.rebuild_view();
    }

    pub fn enter_filter_mode(&mut self) {
        self.filter_mode = true;
    }

    pub fn leave_filter_mode(&mut self) {
        self.filter_mode = false;
    }

    pub fn filter_push(&mut self, c: char) {
        self.filter.insert_char(c);
        self.rebuild_view();
    }

    pub fn filter_pop(&mut self) {
        self.filter.backspace();
        self.rebuild_view();
    }

    pub fn filter_clear(&mut self) {
        self.filter.clear();
        self.rebuild_view();
    }

    fn rebuild_view(&mut self) {
        let needle = self.filter.buf().to_lowercase();
        let mut view: Vec<SessionPickerRow> = self
            .all_rows
            .iter()
            .filter(|row| {
                let alias = row
                    .selection
                    .as_ref()
                    .and_then(|selection| match &selection.target {
                        SessionTarget::Remote { host, .. } => Some(host.alias.as_ref()),
                        _ => None,
                    })
                    .unwrap_or("local");
                !self.hidden_hosts.contains(alias)
            })
            .filter(|r| {
                !self.native || self.scope == SessionScope::All || r.project == self.project
            })
            .filter(|r| row_matches_filter(r, &needle))
            .cloned()
            .collect();
        match self.sort_mode {
            SessionSortMode::Recent => {
                view.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            }
            SessionSortMode::Busiest => {
                view.sort_by(|a, b| {
                    b.message_count
                        .cmp(&a.message_count)
                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                });
            }
        }
        self.rows = view;
        if self.selected >= self.rows.len() {
            self.selected = self.rows.len().saturating_sub(1);
        }
        self.reset_viewport();
    }

    fn reset_viewport(&mut self) {
        self.viewport_offset = 0;
        self.hovered = None;
        self.list_rect = None;
        self.row_hits.clear();
    }

    fn invalidate_hits(&mut self) {
        self.hovered = None;
        self.row_hits.clear();
    }

    pub(crate) fn desired_list_height(&self) -> u16 {
        if self.is_waiting() && self.rows.is_empty() {
            return 7;
        }
        self.rows
            .iter()
            .map(session_row_height)
            .fold(0, u16::saturating_add)
            .max(3)
    }

    fn visible_indices(&self, height: u16) -> Vec<usize> {
        let mut used = 0;
        self.rows
            .iter()
            .enumerate()
            .skip(self.viewport_offset)
            .take_while(|(_, row)| {
                let next = used + session_row_height(row);
                if next <= height {
                    used = next;
                    true
                } else {
                    false
                }
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn ensure_selected_visible(&mut self) {
        if self.rows.is_empty() {
            self.viewport_offset = 0;
            return;
        }
        self.selected = self.selected.min(self.rows.len() - 1);
        self.viewport_offset = self.viewport_offset.min(self.selected);
        let height = self.list_rect.map_or(0, |rect| rect.height);
        if height == 0 {
            return;
        }
        while self.viewport_offset < self.selected {
            let selected_visible = self
                .visible_indices(height)
                .last()
                .is_some_and(|last| *last >= self.selected);
            if selected_visible {
                break;
            }
            self.viewport_offset += 1;
        }
    }

    fn row_at(&self, column: u16, row: u16) -> Option<usize> {
        self.row_hits
            .iter()
            .find(|hit| crate::render::rect_contains(hit.rect, column, row))
            .map(|hit| hit.index)
    }

    pub fn handle_mouse(&mut self, event: &MouseEvent) {
        self.button_hover = self
            .buttons
            .iter()
            .position(|(rect, _)| crate::render::rect_contains(*rect, event.column, event.row));
        if self.rename_mode || (self.is_waiting() && self.rows.is_empty()) {
            return;
        }
        let over_list = self
            .list_rect
            .is_some_and(|rect| crate::render::rect_contains(rect, event.column, event.row));
        match event.kind {
            MouseEventKind::Moved => {
                self.hovered = self.row_at(event.column, event.row);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hovered = self.row_at(event.column, event.row);
                if let Some(index) = self.hovered {
                    self.selected = index;
                    self.delete_armed = None;
                    self.ensure_selected_visible();
                }
            }
            MouseEventKind::ScrollUp if over_list => self.move_up(),
            MouseEventKind::ScrollDown if over_list => self.move_down(),
            _ => {
                if !over_list {
                    self.hovered = None;
                }
            }
        }
    }

    pub(crate) fn interact_mouse(
        &mut self,
        event: &MouseEvent,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) {
        self.handle_mouse(event);
        if event.kind == MouseEventKind::Up(MouseButton::Left) {
            let action = self
                .button_hover
                .and_then(|index| self.buttons.get(index).map(|(_, action)| action.clone()));
            if let Some(action) = action {
                self.handle_key(&action, app, tx);
            } else if !self.rename_mode
                && !self.filter_mode
                && let Some(index) = self.row_at(event.column, event.row)
            {
                self.selected = index;
                self.handle_key(&KeyAction::Submit, app, tx);
            }
        }
    }

    pub fn remove_selected(&mut self) -> Option<String> {
        if self.selected >= self.rows.len() {
            return None;
        }
        let removed = self.rows.remove(self.selected);
        self.all_rows.retain(|r| r.id != removed.id);
        if self.selected >= self.rows.len() {
            self.selected = self.rows.len().saturating_sub(1);
        }
        self.delete_armed = None;
        self.invalidate_hits();
        self.ensure_selected_visible();
        Some(removed.id)
    }

    pub fn arm_delete(&mut self) -> Option<&str> {
        let sid = self.rows.get(self.selected)?.id.clone();
        self.delete_armed = Some(sid);
        self.delete_armed.as_deref()
    }

    pub fn delete_armed_matches_selected(&self) -> bool {
        match (&self.delete_armed, self.rows.get(self.selected)) {
            (Some(armed), Some(row)) => armed == &row.id,
            _ => false,
        }
    }

    pub fn clear_delete_arm(&mut self) {
        self.delete_armed = None;
    }

    pub fn begin_rename(&mut self) -> Option<&str> {
        let row = self.rows.get(self.selected)?;
        self.rename_target = Some(row.id.clone());
        self.rename_selection = row.selection.clone();
        self.rename_buf
            .replace_with(row.name.as_deref().unwrap_or_default());
        self.rename_mode = true;
        self.rename_target.as_deref()
    }

    pub fn commit_rename(&mut self) -> Option<(String, Option<String>)> {
        let sid = self.rename_target.take()?;
        let title = self.rename_buf.buf().trim();
        let value = if title.is_empty() {
            None
        } else {
            Some(title.to_string())
        };
        if let Some(row) = self.all_rows.iter_mut().find(|r| r.id == sid) {
            row.name = value.clone();
        }
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == sid) {
            row.name = value.clone();
        }
        self.rename_mode = false;
        self.rename_buf.clear();
        self.invalidate_hits();
        self.ensure_selected_visible();
        Some((sid, value))
    }

    pub fn cancel_rename(&mut self) {
        self.rename_mode = false;
        self.rename_buf.clear();
        self.rename_target = None;
        self.rename_selection = None;
    }

    pub fn rename_push(&mut self, c: char) {
        self.rename_buf.insert_char(c);
    }

    pub fn rename_pop(&mut self) {
        self.rename_buf.backspace();
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
        self.ensure_selected_visible();
        self.invalidate_hits();
    }

    pub fn move_down(&mut self) {
        if self.selected + 1 < self.rows.len() {
            self.selected += 1;
        }
        self.ensure_selected_visible();
        self.invalidate_hits();
    }

    pub fn selected_id(&self) -> Option<String> {
        self.rows.get(self.selected).map(|r| r.id.clone())
    }

    fn selected_choice(&self) -> Option<&SessionSelection> {
        self.rows.get(self.selected)?.selection.as_ref()
    }
}

fn session_row_height(row: &SessionPickerRow) -> u16 {
    if row.goal.as_deref().is_some_and(|goal| !goal.is_empty()) {
        4
    } else {
        3
    }
}

fn format_local_timestamp(raw: &str) -> String {
    if raw.is_empty() {
        return "No activity".into();
    }
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|timestamp| {
            timestamp
                .with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| crate::width::truncate(raw, 11))
}

fn row_matches_filter(row: &SessionPickerRow, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if row.id.to_lowercase().contains(needle) {
        return true;
    }
    if session_display_name(row).to_lowercase().contains(needle) {
        return true;
    }
    if let Some(g) = row.goal.as_deref()
        && g.to_lowercase().contains(needle)
    {
        return true;
    }
    if let Some(p) = row.project.as_deref()
        && p.to_lowercase().contains(needle)
    {
        return true;
    }
    false
}

fn session_display_name(row: &SessionPickerRow) -> std::borrow::Cow<'_, str> {
    let title = row.name.as_deref().unwrap_or("Untitled session");
    if let Some(SessionTarget::Remote { host, .. }) =
        row.selection.as_ref().map(|selection| &selection.target)
    {
        format!("{} · {title}", host.alias).into()
    } else {
        title.into()
    }
}

impl crate::wm::modal::ModalOverlay for SessionSwitcher {
    fn render_content(
        &mut self,
        f: &mut ratatui::Frame,
        area: Rect,
        app: &crate::app::AppState,
        t: &crate::theme::Theme,
    ) {
        self.buttons.clear();
        if area.height == 0 {
            return;
        }
        let identity_height = area.height.min(4);
        let content_width = area.width.saturating_sub(6) as usize;
        let selected = self.rows.get(self.selected);
        let name = crate::width::truncate(
            selected.map_or("No session selected", |row| {
                row.name.as_deref().unwrap_or("Untitled session")
            }),
            content_width.saturating_sub(18),
        );
        let goal = crate::width::truncate(
            selected
                .and_then(|row| row.goal.as_deref())
                .unwrap_or("No goal"),
            content_width,
        );
        let project = crate::width::middle_truncate(
            selected
                .and_then(|row| row.project.as_deref())
                .unwrap_or("-"),
            content_width,
        );
        let identity = vec![
            Line::from(vec![
                Span::styled(
                    "Selected session",
                    Style::default()
                        .fg(t.accent.into())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {name}"),
                    Style::default()
                        .fg(t.heading.into())
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(Span::styled(
                format!("  Goal: {goal}"),
                Style::default().fg(t.tinted_fg.into()),
            )),
            Line::from(Span::styled(
                format!("  Project: {project}"),
                Style::default().fg(t.success.into()),
            )),
        ];
        let identity_rect = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: identity_height,
        };
        f.render_widget(
            Paragraph::new(identity)
                .style(Style::default().bg(t.panel_bg.into()))
                .block(
                    crate::surface::block(crate::surface::Role::Overlay)
                        .padding(Padding::new(1, 1, 0, 1)),
                ),
            identity_rect,
        );
        let area = Rect {
            x: area.x,
            y: area.y.saturating_add(identity_height),
            width: area.width,
            height: area.height.saturating_sub(identity_height),
        };
        if area.height == 0 {
            return;
        }
        let footer_height = area.height.min(FOOTER_HEIGHT);
        if footer_height == FOOTER_HEIGHT {
            let mut status = self.error.clone().unwrap_or_else(|| {
                if self.saving.is_some() {
                    format!(
                        "{} Updating session name…",
                        crate::output::spinner_char(app.animation_frame)
                    )
                } else if self.is_waiting() && self.rows.is_empty() {
                    "Esc close".into()
                } else {
                    let progress = if self.is_waiting() {
                        format!(
                            " · {} Loading sessions…",
                            loading_sweep(app.animation_frame, 8)
                        )
                    } else {
                        " · Esc close".into()
                    };
                    format!(
                        "{} / {} sessions · {} · {}{progress}",
                        if self.rows.is_empty() {
                            0
                        } else {
                            self.selected + 1
                        },
                        self.rows.len(),
                        self.sort_mode.label(),
                        self.scope.label()
                    )
                }
            });
            if !self.unavailable_hosts.is_empty() && self.error.is_none() {
                let hosts = self
                    .unavailable_hosts
                    .iter()
                    .map(|(alias, reason)| format!("{alias} ({reason})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                status.push_str(&format!(" · Unavailable: {hosts}"));
            }
            f.render_widget(
                Paragraph::new(status)
                    .wrap(ratatui::widgets::Wrap { trim: false })
                    .style(
                        Style::default().fg(if self.error.is_some() {
                            t.error
                        } else {
                            t.subtle_fg
                        }
                        .into()),
                    ),
                Rect::new(
                    area.x + 1,
                    area.bottom() - 6,
                    area.width.saturating_sub(2),
                    2,
                ),
            );
            let buttons = if self.rename_mode {
                vec![
                    ("Save Ctrl+S", KeyAction::Save),
                    ("Cancel Esc", KeyAction::Escape),
                ]
            } else if self.filter_mode {
                vec![("Done Enter", KeyAction::Submit)]
            } else {
                vec![
                    ("Open Enter", KeyAction::Submit),
                    ("Find F", KeyAction::Char('f')),
                    ("Scope Tab", KeyAction::Tab),
                    ("Sort S", KeyAction::Char('s')),
                    ("Rename R", KeyAction::Char('r')),
                    ("Auto A", KeyAction::Char('a')),
                    ("Delete D", KeyAction::Char('d')),
                ]
            };
            let width = area.width.saturating_sub(2) / buttons.len() as u16;
            for (index, (label, action)) in buttons.into_iter().enumerate() {
                let label = match label {
                    "Open Enter" if width < 12 => "Open ↵",
                    "Scope Tab" if width < 11 => "Scope ⇥",
                    "Rename R" if width < 10 => "Name R",
                    "Delete D" if width < 10 => "Del D",
                    _ => label,
                };
                let rect = Rect::new(
                    area.x + 1 + index as u16 * width,
                    area.bottom() - 3,
                    width.saturating_sub(1),
                    3,
                );
                let disabled = self.rows.is_empty() && selection_action(&action);
                let background = if disabled {
                    t.panel_bg.into()
                } else if self.button_hover == Some(index) {
                    t.panel_bg.lerp(t.work_hover_bg, 0.24)
                } else {
                    t.modal_bg.into()
                };
                f.render_widget(
                    Paragraph::new(format!("\n{label}"))
                        .alignment(ratatui::layout::Alignment::Center)
                        .style(
                            Style::default()
                                .fg(if disabled { t.subtle_fg } else { t.heading }.into())
                                .bg(background),
                        ),
                    rect,
                );
                self.buttons.push((rect, action));
            }
        }
        let list_height = area.height.saturating_sub(footer_height);
        let list_area = Rect {
            x: area.x.saturating_add(1),
            y: area.y.saturating_add(1),
            width: area.width.saturating_sub(2),
            height: list_height.saturating_sub(2),
        };
        self.list_rect = Some(list_area);
        self.row_hits.clear();
        if self.rows.is_empty() {
            self.hovered = None;
            if self.is_waiting() {
                let style = Style::default()
                    .fg(t.subtle_fg.into())
                    .bg(t.modal_bg.into());
                f.render_widget(Paragraph::new("").style(style), list_area);
                let sweep = Span::styled(
                    loading_sweep(app.animation_frame, 8),
                    Style::default().fg(t.accent.into()),
                );
                let lines = match list_area.height {
                    0 => return,
                    1 => vec![Line::from(vec![sweep, Span::raw(" Loading sessions…")])],
                    2 => vec![Line::from(sweep), Line::from("Loading sessions…")],
                    _ => vec![
                        Line::from(sweep),
                        Line::default(),
                        Line::from("Loading sessions…"),
                    ],
                };
                let height = lines.len() as u16;
                let centered = Rect::new(
                    list_area.x,
                    list_area.y + (list_area.height - height) / 2,
                    list_area.width,
                    height,
                );
                f.render_widget(
                    Paragraph::new(lines)
                        .alignment(ratatui::layout::Alignment::Center)
                        .style(style),
                    centered,
                );
                return;
            }
            let hint = Line::from(match self.scope {
                SessionScope::Project => {
                    "no sessions found in this project · press Tab to see all projects"
                }
                SessionScope::All => "no other sessions exist yet",
            });
            f.render_widget(
                Paragraph::new(hint)
                    .block(Block::default().padding(Padding::horizontal(2)))
                    .style(
                        Style::default()
                            .fg(t.subtle_fg.into())
                            .bg(t.modal_bg.into()),
                    ),
                list_area,
            );
            return;
        }
        self.ensure_selected_visible();
        let visible = self.visible_indices(list_area.height);
        let mut y = list_area.y;
        for index in visible {
            let row = self.rows[index].clone();
            let selected = index == self.selected;
            let hovered = self.hovered == Some(index);
            let height = session_row_height(&row);
            let rect = Rect::new(list_area.x, y, list_area.width, height);
            let background = if selected {
                t.modal_bg.lerp(t.accent, 0.22)
            } else if hovered {
                t.modal_bg.lerp(t.work_hover_bg, 0.24)
            } else {
                t.modal_bg.lerp(t.panel_bg, 0.14)
            };
            let marker = if selected { "▌ " } else { "  " };
            let marker_style = Style::default().fg(t.accent.into()).bg(background);
            let inner_width = rect.width.saturating_sub(4) as usize;
            let meta_width = 24.min(inner_width / 3);
            let project_width = 30.min(inner_width / 3);
            let name_width = inner_width
                .saturating_sub(meta_width)
                .saturating_sub(project_width)
                .saturating_sub(4)
                .max(12);
            let name_column_width = name_width.saturating_sub(2);
            let name = crate::width::pad_right(
                &crate::width::truncate(&session_display_name(&row), name_column_width),
                name_column_width,
            );
            let timestamp = crate::width::pad_right(&format_local_timestamp(&row.updated_at), 11);
            let message_label =
                if row.selection.as_ref().is_some_and(|selection| {
                    matches!(selection.target, SessionTarget::Remote { .. })
                }) {
                    "—".to_owned()
                } else {
                    format!("{} msgs", row.message_count)
                };
            let message_width = meta_width.saturating_sub(14);
            let meta = format!(
                "{} · {timestamp}  ",
                crate::width::pad_right(&message_label, message_width),
            );
            let project_label = crate::width::pad_right(
                &crate::width::middle_truncate(
                    row.project.as_deref().unwrap_or("-"),
                    project_width,
                ),
                project_width,
            );
            let current = if row.is_current { "● " } else { "  " };
            let mut lines = vec![Line::from(Span::styled(marker, marker_style))];
            lines.push(Line::from(vec![
                Span::styled(marker, marker_style),
                Span::styled(
                    current,
                    Style::default()
                        .fg(t.accent.into())
                        .bg(background)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    name,
                    Style::default()
                        .fg(t.heading.into())
                        .bg(background)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(meta, Style::default().fg(t.subtle_fg.into()).bg(background)),
                Span::styled(
                    project_label,
                    Style::default().fg(t.success.into()).bg(background),
                ),
            ]));
            if let Some(goal) = row.goal.as_deref().filter(|goal| !goal.is_empty()) {
                let goal = crate::width::truncate(goal, inner_width.saturating_sub(4));
                lines.push(Line::from(vec![
                    Span::styled(marker, marker_style),
                    Span::styled(
                        format!("  {goal}"),
                        Style::default().fg(t.tinted_fg.into()).bg(background),
                    ),
                ]));
            }
            lines.push(Line::from(Span::styled(marker, marker_style)));
            f.render_widget(
                Paragraph::new(lines).style(Style::default().bg(background)),
                rect,
            );
            self.row_hits.push(SessionRowHit { index, rect });
            y = y.saturating_add(height);
        }
    }

    fn handle_key(
        &mut self,
        action: &crate::keys::KeyAction,
        app: &mut crate::app::AppState,
        tx: Option<&crate::ControlSender>,
    ) -> Option<ModalAction> {
        if !self.rename_mode
            && !self.filter_mode
            && self.rows.is_empty()
            && selection_action(action)
        {
            return Some(ModalAction::Consumed);
        }
        if self.pending.is_some() && self.saving.is_some() {
            if matches!(action, KeyAction::Escape) {
                self.close();
            }
            return Some(ModalAction::Consumed);
        }
        if self.rename_mode {
            match action {
                KeyAction::Escape => {
                    self.cancel_rename();
                    app.push_note("rename cancelled", crate::app::NoteLevel::Info);
                }
                KeyAction::Submit | KeyAction::Save => {
                    if self.native {
                        if let Some(selection) = self.rename_selection.clone()
                            && let Some(tx) = tx
                        {
                            let title = self.rename_buf.buf().trim();
                            let change = RenameChoice {
                                selection,
                                title: (!title.is_empty()).then(|| title.to_owned()),
                            };
                            self.saving = Some(change.selection.target.clone());
                            self.request(tx, TuiControl::RenameSessionChoice(Box::new(change)));
                        }
                        return Some(ModalAction::Consumed);
                    }
                    if let Some((sid, title)) = self.commit_rename() {
                        if sid == app.session_id {
                            app.session_name = title.clone();
                        }
                        if let Some(tx) = tx {
                            let _ = tx.send(TuiControl::RenameSession {
                                session_id: sid.clone(),
                                title: title.clone(),
                            });
                        }
                        let msg = match &title {
                            Some(t) => format!("renamed {sid} → {t}"),
                            None => format!("cleared title on {sid}"),
                        };
                        app.push_note(msg, crate::app::NoteLevel::Info);
                    }
                }
                KeyAction::Backspace
                | KeyAction::Delete
                | KeyAction::DeleteWordBackward
                | KeyAction::CursorLeft
                | KeyAction::CursorRight
                | KeyAction::CursorHome
                | KeyAction::CursorEnd
                | KeyAction::Char(_) => {
                    self.rename_buf.handle_key(action);
                }
                _ => {}
            }
            return Some(ModalAction::Consumed);
        }
        if self.native
            && !self.filter_mode
            && matches!(action, KeyAction::Char('d' | 'D') | KeyAction::Delete)
        {
            if let Some(selection) = self.selected_choice().cloned() {
                app.open_flow_hub = Some(crate::flow_hub::Action::Load(
                    crate::flow_hub::HubRequest::SessionRemoval {
                        session: selection.target,
                    },
                ));
                self.close();
            }
            return Some(ModalAction::Consumed);
        }
        if self.filter_mode {
            match action {
                KeyAction::Escape | KeyAction::Submit => {
                    self.leave_filter_mode();
                }
                KeyAction::Backspace
                | KeyAction::Delete
                | KeyAction::DeleteWordBackward
                | KeyAction::CursorLeft
                | KeyAction::CursorRight
                | KeyAction::CursorHome
                | KeyAction::CursorEnd
                | KeyAction::Char(_) => {
                    self.filter.handle_key(action);
                    self.rebuild_view();
                }
                _ => {}
            }
            return Some(ModalAction::Consumed);
        }
        if let KeyAction::Char('d') | KeyAction::Char('D') = action {
            if self.delete_armed_matches_selected() {
                if let Some(sid) = self.remove_selected() {
                    if let Some(tx) = tx {
                        let _ = tx.send(TuiControl::DeleteSession(sid.clone()));
                    }
                    app.push_note(
                        format!("deleted session {sid}"),
                        crate::app::NoteLevel::Info,
                    );
                }
            } else {
                let armed = self.arm_delete().map(str::to_owned);
                match armed {
                    Some(sid) => app.push_note(
                        format!("press d again to confirm delete {sid}"),
                        crate::app::NoteLevel::Warn,
                    ),
                    None => app.push_note("no session selected", crate::app::NoteLevel::Warn),
                }
            }
            return Some(ModalAction::Consumed);
        }
        if self.delete_armed.is_some() {
            self.clear_delete_arm();
            app.push_note("delete cancelled", crate::app::NoteLevel::Info);
        }
        if let KeyAction::Char('s') | KeyAction::Char('S') = action {
            self.toggle_sort();
            return Some(ModalAction::Consumed);
        }
        if let KeyAction::Char('f') | KeyAction::Char('F') = action {
            self.enter_filter_mode();
            return Some(ModalAction::Consumed);
        }
        if let KeyAction::Char('a') | KeyAction::Char('A') = action {
            if self.native {
                if let Some(selection) = self.selected_choice().cloned()
                    && let Some(tx) = tx
                {
                    self.saving = Some(selection.target.clone());
                    self.request(tx, TuiControl::AutoNameSessionChoice(Box::new(selection)));
                }
                return Some(ModalAction::Consumed);
            }
            if self
                .rows
                .get(self.selected)
                .is_none_or(|row| !row.is_current)
            {
                self.error = Some("Automatic naming is unavailable for this session".into());
                return Some(ModalAction::Consumed);
            }
            if let Some(tx) = tx {
                let _ = tx.send(TuiControl::AutoNameSession);
            }
            return Some(ModalAction::Consumed);
        }
        if let KeyAction::Char('r') | KeyAction::Char('R') = action {
            if self.begin_rename().is_none() {
                app.push_note("no session selected", crate::app::NoteLevel::Warn);
            }
            return Some(ModalAction::Consumed);
        }
        match action {
            KeyAction::Escape => self.close(),
            KeyAction::HistoryUp => self.move_up(),
            KeyAction::HistoryDown => self.move_down(),
            KeyAction::Tab => {
                let new_scope = self.scope.toggle();
                self.scope = new_scope;
                if self.native {
                    self.rebuild_view();
                } else {
                    self.rows.clear();
                    self.all_rows.clear();
                    self.reset_viewport();
                    self.refresh_legacy(app);
                }
            }
            KeyAction::Submit => {
                if let Some(row) = self.rows.get(self.selected) {
                    if let Some(selection) = &row.selection {
                        if let Some(error) = &selection.unavailable {
                            self.error = Some(error.clone());
                        } else if let Some(destination) = selection.destination.clone() {
                            app.open_flow_hub = Some(match selection.target {
                                crate::project_hub::SessionTarget::Persistent(id) => {
                                    crate::flow_hub::Action::OpenSession {
                                        session: id,
                                        placement: crate::control::FlowPlacement::Main,
                                    }
                                }
                                _ => crate::flow_hub::Action::Focus(destination),
                            });
                            self.close();
                        } else if let crate::project_hub::SessionTarget::Indexed(source) =
                            &selection.target
                        {
                            app.open_flow_hub = Some(crate::flow_hub::Action::Load(
                                crate::flow_hub::HubRequest::IndexedHistory {
                                    source: source.clone(),
                                },
                            ));
                            self.close();
                        } else if let crate::project_hub::SessionTarget::Remote { host, session } =
                            &selection.target
                        {
                            app.open_flow_hub = Some(crate::flow_hub::Action::OpenRemoteSession {
                                host: host.clone(),
                                session: *session,
                                placement: crate::control::FlowPlacement::Main,
                            });
                            self.close();
                        } else if let crate::project_hub::SessionTarget::Legacy(id) =
                            &selection.target
                        {
                            match uuid::Uuid::parse_str(id) {
                                Ok(session) => {
                                    app.open_flow_hub =
                                        Some(crate::flow_hub::Action::OpenLegacySession {
                                            session,
                                            placement: crate::control::FlowPlacement::Main,
                                        });
                                    self.close();
                                }
                                Err(error) => self.error = Some(error.to_string()),
                            }
                        } else {
                            self.error = Some(
                                if crate::panel_registry::EXTENDED {
                                    "This session has no default flow. Open FlowHub to choose one."
                                } else {
                                    "This session has no default conversation. Select another session."
                                }.into(),
                            );
                        }
                        return Some(ModalAction::Consumed);
                    }
                    let sid = row.id.clone();
                    let is_current = row.is_current;
                    self.close();
                    if !is_current {
                        request_session_switch(app, tx, sid);
                    }
                }
            }
            _ => {}
        }
        Some(ModalAction::Consumed)
    }

    fn handle_paste(&mut self, text: &str) {
        if self.rename_mode {
            self.rename_buf.paste_single_line(text);
        } else {
            if !self.filter_mode {
                self.enter_filter_mode();
            }
            self.filter.paste_single_line(text);
            self.rebuild_view();
        }
    }

    fn cursor_position(&self) -> Option<(u16, u16)> {
        None
    }

    fn title(&self) -> Line<'static> {
        if self.rename_mode {
            Line::from(format!(
                " Rename · {}▏ · Enter save · Esc cancel ",
                self.rename_buf.buf()
            ))
        } else if self.delete_armed.is_some() {
            Line::from(" Delete? · d again to confirm · any other key cancels ")
        } else if self.filter_mode {
            Line::from(format!(
                " Filter · {}▏ · Esc/Enter done ",
                self.filter.buf()
            ))
        } else {
            Line::from(format!(" Sessions · {} ", self.scope.label()))
        }
    }

    fn icon(&self) -> &str {
        "⟲"
    }

    fn accent(&self, t: &crate::theme::Theme) -> ratatui::style::Color {
        t.accent.into()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keyboard_selection_owns_summary_and_every_session_action() {
        use super::*;
        use crate::{control::ViewBinding, project_hub::SessionTarget};
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};
        let current = FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let target = FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        for action in [
            KeyAction::Char('D'),
            KeyAction::Char('R'),
            KeyAction::Char('A'),
            KeyAction::Submit,
        ] {
            let (commands, mut requests) = tokio::sync::mpsc::unbounded_channel();
            let (tx, _) = crate::ControlSender::for_flow(
                ViewBinding {
                    view_id: uuid::Uuid::now_v7(),
                    revision: 1,
                    flow: current.clone().into(),
                },
                commands,
            );
            let mut app = crate::app::AppState::new(current.session_id.0.to_string(), None);
            app.session_name = Some("Current session".into());
            app.goal = Some("Current goal".into());
            let mut picker = SessionSwitcher::default();
            picker.open_for(&app, Some(&tx));
            let request = requests.try_recv().unwrap();
            let choices = [&current, &target]
                .map(|flow| {
                    let mut choice = row(&flow.session_id.0.to_string(), 0);
                    choice.name = Some(
                        if flow == &current {
                            "Current session"
                        } else {
                            "Selected target"
                        }
                        .into(),
                    );
                    choice.goal = Some(
                        if flow == &current {
                            "Current goal"
                        } else {
                            "Target goal"
                        }
                        .into(),
                    );
                    choice.selection = Some(SessionSelection {
                        target: SessionTarget::Persistent(flow.session_id.0),
                        destination: Some(flow.clone().into()),
                        expected: None,
                        unavailable: None,
                    });
                    choice.is_current = flow == &current;
                    choice
                })
                .to_vec();
            picker.receive(Some(&request.ticket), Ok(choices));
            picker.handle_key(&KeyAction::HistoryDown, &mut app, Some(&tx));
            assert_eq!(
                picker.selected_choice().unwrap().target,
                SessionTarget::Persistent(target.session_id.0)
            );
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(104, 30)).unwrap();
            terminal
                .draw(|frame| {
                    picker.render_content(frame, frame.area(), &app, &crate::theme::theme())
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            let summary: String = buffer.content[..104 * 4]
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(summary.contains("Selected target") && summary.contains("Target goal"));
            assert!(!summary.contains("Current session") && !summary.contains("Current goal"));
            picker.handle_key(&action, &mut app, Some(&tx));
            match action {
                KeyAction::Char('D') => assert!(
                    matches!(app.open_flow_hub, Some(crate::flow_hub::Action::Load(crate::flow_hub::HubRequest::SessionRemoval { session })) if session == SessionTarget::Persistent(target.session_id.0))
                ),
                KeyAction::Char('R') => {
                    assert_eq!(picker.rename_buf.buf(), "Selected target");
                    picker.rename_buf.replace_with("Renamed target");
                    picker.handle_key(&KeyAction::Save, &mut app, Some(&tx));
                    assert!(
                        matches!(requests.try_recv().unwrap().command, TuiControl::RenameSessionChoice(change) if change.selection.target == SessionTarget::Persistent(target.session_id.0))
                    );
                }
                KeyAction::Char('A') => assert!(
                    matches!(requests.try_recv().unwrap().command, TuiControl::AutoNameSessionChoice(selection) if selection.target == SessionTarget::Persistent(target.session_id.0))
                ),
                KeyAction::Submit => assert!(
                    matches!(app.open_flow_hub, Some(crate::flow_hub::Action::OpenSession { session: id, placement: crate::control::FlowPlacement::Main }) if id == target.session_id.0)
                ),
                _ => unreachable!(),
            }
            assert_eq!(app.session_name.as_deref(), Some("Current session"));
        }
    }

    #[test]
    fn loading_animation_follows_the_request_lifetime_and_keeps_filtering_available() {
        use super::*;
        use crate::control::{ViewAddress, ViewBinding};
        let binding = ViewBinding {
            view_id: uuid::Uuid::now_v7(),
            revision: 1,
            flow: ViewAddress::Legacy {
                session: uuid::Uuid::now_v7(),
                owner: atman_runtime::event_log::legacy::LegacyFlowKey::Default,
            },
        };
        let (commands, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (tx, _) = crate::ControlSender::for_flow(binding, commands);
        let mut app = crate::app::AppState::new("test".into(), None);
        let mut picker = SessionSwitcher::default();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(104, 18)).unwrap();
        picker.open_for(&app, Some(&tx));
        let request = requests.try_recv().unwrap();
        assert!(picker.is_waiting());
        for tick in [0, 1] {
            app.animation_frame = tick;
            terminal
                .draw(|frame| {
                    picker.render_content(frame, frame.area(), &app, &crate::theme::theme())
                })
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert_eq!(text.matches("Loading sessions…").count(), 1);
            assert!(text.contains(&loading_sweep(tick, 8)));
        }
        picker.handle_key(&KeyAction::Char('a'), &mut app, Some(&tx));
        assert!(
            requests.try_recv().is_err(),
            "unavailable actions must not start background work"
        );
        picker.handle_key(&KeyAction::Tab, &mut app, Some(&tx));
        assert_eq!(picker.scope, SessionScope::All);
        picker.handle_key(&KeyAction::Char('f'), &mut app, Some(&tx));
        picker.handle_key(&KeyAction::Char('z'), &mut app, Some(&tx));
        picker.receive(
            Some(&request.ticket),
            Ok(vec![row("zebra", 1), row("other", 2)]),
        );
        assert!(!picker.is_waiting());
        assert_eq!(picker.rows.len(), 1);
        assert_eq!(picker.rows[0].id, "zebra");
        picker.open_for(&app, Some(&tx));
        let request = requests.try_recv().unwrap();
        picker.receive(Some(&request.ticket), Err("unavailable".into()));
        assert!(!picker.is_waiting());
        picker.open_for(&app, Some(&tx));
        let request = requests.try_recv().unwrap();
        picker.handle_key(&KeyAction::Escape, &mut app, Some(&tx));
        assert!(!picker.is_waiting());
        picker.receive(Some(&request.ticket), Ok(vec![row("late", 1)]));
        assert_eq!(picker.all_rows.len(), 2);
        assert!(!picker.all_rows.iter().any(|row| row.id == "late"));
        assert!(!picker.open);
    }

    #[test]
    fn legacy_selection_uses_registered_navigation_without_eager_ownership() {
        use super::*;
        let id = uuid::Uuid::now_v7();
        let mut choice = row("legacy", 1);
        choice.selection = Some(SessionSelection {
            target: crate::project_hub::SessionTarget::Legacy(id.to_string()),
            destination: None,
            expected: None,
            unavailable: None,
        });
        let mut picker = SessionSwitcher::default();
        picker.open_with(vec![choice], SessionScope::All);
        let mut app = crate::app::AppState::new("test".into(), None);
        picker.handle_key(&KeyAction::Submit, &mut app, None);
        assert!(!picker.open);
        assert!(
            matches!(crate::panel_registry::navigation(app.open_flow_hub.take().unwrap()), crate::flow_hub::Action::OpenLegacySession { session, placement: crate::control::FlowPlacement::Main } if session == id)
        );
    }
    use super::*;
    use crate::wm::modal::ModalOverlay;

    #[test]
    fn native_picker_retains_request_ownership_and_saves_before_leaving_editing() {
        use crate::control::{ViewAddress, ViewBinding};
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};
        let flow = FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let binding = ViewBinding {
            view_id: uuid::Uuid::now_v7(),
            revision: 1,
            flow: flow.clone().into(),
        };
        let (commands, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (tx, _replies) = crate::ControlSender::for_flow(binding, commands);
        let mut app = crate::app::AppState::new("current".into(), None);
        let mut picker = SessionSwitcher::default();
        picker.open_for(&app, Some(&tx));
        let old = requests.try_recv().unwrap();
        picker.close();
        picker.open_for(&app, Some(&tx));
        let request = requests.try_recv().unwrap();
        assert!(matches!(request.command, TuiControl::ListSessionChoices));
        picker.receive(Some(&old.ticket), Ok(vec![row("stale", 1)]));
        assert!(picker.rows.is_empty());
        let mut choice = row("target", 4);
        choice.name = Some("Original".into());
        choice.selection = Some(SessionSelection {
            target: crate::project_hub::SessionTarget::Persistent(flow.session_id.0),
            destination: Some(ViewAddress::Instance(flow.clone())),
            expected: None,
            unavailable: None,
        });
        let mut other = row("different project", 3);
        other.project = Some("/another-project".into());
        picker.receive(Some(&request.ticket), Ok(vec![choice, other]));
        assert_eq!(picker.rows.len(), 1);
        picker.handle_key(&KeyAction::Tab, &mut app, Some(&tx));
        assert_eq!(picker.rows.len(), 2);
        picker.handle_key(&KeyAction::Tab, &mut app, Some(&tx));
        picker.handle_key(&KeyAction::Char('f'), &mut app, Some(&tx));
        picker.handle_key(&KeyAction::Char('d'), &mut app, Some(&tx));
        assert!(picker.open);
        assert!(app.open_flow_hub.is_none());
        assert_eq!(picker.filter.buf(), "d");
        picker.handle_key(&KeyAction::Backspace, &mut app, Some(&tx));
        picker.handle_key(&KeyAction::Submit, &mut app, Some(&tx));
        picker.handle_key(&KeyAction::Char('r'), &mut app, Some(&tx));
        assert_eq!(picker.rename_buf.buf(), "Original");
        picker.rename_buf.replace_with("Changed");
        picker.handle_key(&KeyAction::Save, &mut app, Some(&tx));
        let saving = requests.try_recv().unwrap();
        assert!(picker.rename_mode);
        picker.renamed(Some(&saving.ticket), Err("catalog changed".into()));
        assert!(picker.rename_mode);
        assert_eq!(picker.rename_buf.buf(), "Changed");
        assert_eq!(picker.rows[0].name.as_deref(), Some("Original"));
        picker.handle_key(&KeyAction::Submit, &mut app, Some(&tx));
        let retry = requests.try_recv().unwrap();
        let TuiControl::RenameSessionChoice(change) = retry.command else {
            panic!("rename expected")
        };
        picker.renamed(Some(&saving.ticket), Ok((*change).clone()));
        assert!(picker.rename_mode);
        picker.renamed(Some(&retry.ticket), Ok(*change));
        assert!(!picker.rename_mode);
        assert_eq!(picker.rows[0].name.as_deref(), Some("Changed"));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(104, 26)).unwrap();
        terminal
            .draw(|frame| picker.render_content(frame, frame.area(), &app, &crate::theme::theme()))
            .unwrap();
        let rect = picker.row_hits[0].rect;
        picker.interact_mouse(
            &MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: rect.x + 2,
                row: rect.y + 1,
                modifiers: crossterm::event::KeyModifiers::NONE,
            },
            &mut app,
            Some(&tx),
        );
        assert!(!picker.open);
        assert!(
            matches!(app.open_flow_hub, Some(crate::flow_hub::Action::OpenSession { session: id, placement: crate::control::FlowPlacement::Main }) if id == flow.session_id.0)
        );
    }

    #[test]
    fn warm_picker_keeps_rows_and_selection_while_refreshing_and_rejects_old_details() {
        use crate::control::{ViewAddress, ViewBinding};
        let current = ViewAddress::Legacy {
            session: uuid::Uuid::now_v7(),
            owner: atman_runtime::event_log::legacy::LegacyFlowKey::Default,
        };
        let (commands, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (tx, _) = crate::ControlSender::for_flow(
            ViewBinding {
                view_id: uuid::Uuid::now_v7(),
                revision: 1,
                flow: current,
            },
            commands,
        );
        let mut app = crate::app::AppState::new("test".into(), None);
        let mut picker = SessionSwitcher::default();
        picker.open_for(&app, Some(&tx));
        let first = requests.try_recv().unwrap();
        let id = uuid::Uuid::now_v7();
        let mut choice = row("saved", 2);
        choice.selection = Some(SessionSelection {
            target: crate::project_hub::SessionTarget::Persistent(id),
            destination: None,
            expected: None,
            unavailable: None,
        });
        picker.receive(Some(&first.ticket), Ok(vec![row("other", 1), choice]));
        picker.selected = 1;
        picker.close();
        picker.open_for(&app, Some(&tx));
        let second = requests.try_recv().unwrap();
        assert_eq!(picker.rows.len(), 2);
        assert_eq!(picker.selected_id().as_deref(), Some("saved"));
        picker.handle_key(&KeyAction::Char('r'), &mut app, Some(&tx));
        assert!(
            picker.rename_mode,
            "cached rows remain interactive during metadata refresh"
        );
        picker.cancel_rename();
        let rows = picker.all_rows.clone();
        picker.receive(Some(&second.ticket), Ok(rows));
        let details = crate::project_hub::SessionBrowseDetails {
            message_count: 42,
            goal: None,
            preview: None,
        };
        picker.browse_details(first.ticket.request_id, id, &details);
        assert_eq!(picker.rows[picker.selected].message_count, 2);
        picker.browse_details(second.ticket.request_id, id, &details);
        assert_eq!(picker.rows[picker.selected].message_count, 42);
        assert_eq!(picker.selected_id().as_deref(), Some("saved"));
        let indexed = Ok(vec![atman_runtime::history_index::IndexedSession {
            source: atman_runtime::history_index::IndexedSource {
                index: "/index/example/index.db".into(),
                session: id,
            },
            project: None,
            user_messages: 3,
            updated_at: "2030-01-01T00:00:00Z".into(),
            snippet: "Indexed question".into(),
        }]);
        picker.indexed(second.ticket.request_id, None);
        assert!(picker.is_waiting());
        picker.indexed(first.ticket.request_id, Some(&indexed));
        assert_eq!(picker.rows.len(), 2);
        picker.indexed(second.ticket.request_id, Some(&indexed));
        assert_eq!(picker.rows.len(), 3);
        assert!(!picker.is_waiting());
        assert_eq!(picker.selected_id().as_deref(), Some("saved"));
        picker.indexed(second.ticket.request_id, None);
        picker.request(&tx, TuiControl::ListSessionChoices);
        picker.indexed(second.ticket.request_id, Some(&indexed));
        assert!(
            !picker.indexed_pending,
            "a superseded read cannot leave an animation running"
        );
    }

    fn row(id: &str, msgs: usize) -> SessionPickerRow {
        SessionPickerRow {
            selection: None,
            id: id.into(),
            is_current: false,
            name: None,
            project: None,
            message_count: msgs,
            updated_at: "2026-07-08T00:00:00Z".into(),
            goal: None,
        }
    }

    fn row_with(id: &str, msgs: usize, updated: &str, goal: Option<&str>) -> SessionPickerRow {
        SessionPickerRow {
            selection: None,
            id: id.into(),
            is_current: false,
            name: None,
            project: None,
            message_count: msgs,
            updated_at: updated.into(),
            goal: goal.map(|s| s.into()),
        }
    }

    #[test]
    fn native_project_scope_tracks_current_session_membership_after_move() {
        let id = uuid::Uuid::now_v7();
        let mut picker = SessionSwitcher {
            native: true,
            project: Some("/project-a".into()),
            ..Default::default()
        };
        let mut current = row(&id.to_string(), 1);
        current.is_current = true;
        current.project = Some("/project-a".into());
        current.selection = Some(SessionSelection {
            target: crate::project_hub::SessionTarget::Persistent(id),
            destination: None,
            expected: None,
            unavailable: None,
        });
        picker.all_rows = vec![current];
        picker.project_changed(id, Some(std::path::Path::new("/project-b")), None);
        assert_eq!(picker.project.as_deref(), Some("/project-b"));
        assert_eq!(picker.rows.len(), 1);
        assert!(picker.rows[0].is_current);
        picker.project_changed(id, None, None);
        assert!(picker.project.is_none());
        assert_eq!(picker.rows.len(), 1);
    }

    #[test]
    fn recent_sort_default_puts_newest_first() {
        let mut s = SessionSwitcher::default();
        s.open_with(
            vec![
                row_with("old", 500, "2026-01-01T00:00:00Z", None),
                row_with("new", 3, "2026-07-08T00:00:00Z", None),
            ],
            SessionScope::Project,
        );
        assert_eq!(s.rows[0].id, "new");
    }

    #[test]
    fn busiest_sort_puts_most_messages_first() {
        let mut s = SessionSwitcher::default();
        s.open_with(
            vec![
                row_with("recent-small", 3, "2026-07-08T00:00:00Z", None),
                row_with("old-big", 500, "2026-01-01T00:00:00Z", None),
            ],
            SessionScope::Project,
        );
        s.toggle_sort();
        assert_eq!(s.sort_mode, SessionSortMode::Busiest);
        assert_eq!(s.rows[0].id, "old-big");
    }

    #[test]
    fn filter_narrows_visible_rows() {
        let mut s = SessionSwitcher::default();
        s.open_with(
            vec![
                row_with("aaa11111", 1, "2026-07-01T00:00:00Z", Some("refactor auth")),
                row_with("bbb22222", 2, "2026-07-02T00:00:00Z", Some("write tests")),
            ],
            SessionScope::Project,
        );
        s.filter_push('a');
        s.filter_push('u');
        s.filter_push('t');
        s.filter_push('h');
        assert_eq!(s.rows.len(), 1);
        assert_eq!(s.rows[0].id, "aaa11111");
        s.filter_clear();
        assert_eq!(s.rows.len(), 2);
    }

    #[test]
    fn open_with_rows_sets_selection_to_zero() {
        let mut s = SessionSwitcher::default();
        s.open_with(vec![row("a", 1), row("b", 2)], SessionScope::Project);
        assert!(s.open);
        assert_eq!(s.selected, 0);
        assert_eq!(s.selected_id().as_deref(), Some("a"));
        assert_eq!(s.scope, SessionScope::Project);
    }

    #[test]
    fn move_down_clamps_at_end() {
        let mut s = SessionSwitcher::default();
        s.open_with(vec![row("a", 1), row("b", 2)], SessionScope::Project);
        s.move_down();
        s.move_down();
        s.move_down();
        assert_eq!(s.selected, 1);
        assert_eq!(s.selected_id().as_deref(), Some("b"));
    }

    #[test]
    fn current_session_supports_manual_and_auto_naming_without_switching() {
        let mut current = row("current", 1);
        current.is_current = true;
        current.name = Some("Old name".into());
        let mut switcher = SessionSwitcher::default();
        switcher.open_with(vec![current], SessionScope::Project);
        let mut app = crate::app::AppState::new("current".into(), None);
        let (tx, mut rx) = crate::ControlSender::channel();

        switcher.handle_key(&KeyAction::Submit, &mut app, Some(&tx));
        assert!(rx.try_recv().is_err());

        let mut current = row("current", 1);
        current.is_current = true;
        current.name = Some("Old name".into());
        switcher.open_with(vec![current], SessionScope::Project);
        switcher.handle_key(&KeyAction::Char('a'), &mut app, Some(&tx));
        assert!(matches!(rx.try_recv(), Ok(TuiControl::AutoNameSession)));

        switcher.handle_key(&KeyAction::Char('r'), &mut app, Some(&tx));
        assert!(switcher.rename_mode);
        switcher.rename_buf.replace_with("New name");
        switcher.handle_key(&KeyAction::Submit, &mut app, Some(&tx));
        assert_eq!(app.session_name.as_deref(), Some("New name"));
        assert!(matches!(
            rx.try_recv(),
            Ok(TuiControl::RenameSession { session_id, title })
                if session_id == "current" && title.as_deref() == Some("New name")
        ));
    }

    #[test]
    fn close_clears_state() {
        let mut s = SessionSwitcher::default();
        s.open_with(vec![row("a", 1)], SessionScope::All);
        s.close();
        assert!(!s.open);
        assert!(s.rows.is_empty());
    }

    #[test]
    fn filter_matches_session_name() {
        let mut named = row("aaa11111", 1);
        named.name = Some("Fix authentication flow".into());
        let mut s = SessionSwitcher::default();
        s.open_with(vec![named, row("bbb22222", 2)], SessionScope::Project);
        for ch in "authentication".chars() {
            s.filter_push(ch);
        }
        assert_eq!(s.rows.len(), 1);
        assert_eq!(s.rows[0].id, "aaa11111");
    }

    #[test]
    fn scope_toggle_flips_between_project_and_all() {
        assert_eq!(SessionScope::Project.toggle(), SessionScope::All);
        assert_eq!(SessionScope::All.toggle(), SessionScope::Project);
    }

    #[test]
    fn row_height_tracks_optional_goal() {
        assert_eq!(session_row_height(&row("plain", 1)), 3);
        assert_eq!(
            session_row_height(&row_with(
                "goal",
                1,
                "2026-07-08T00:00:00Z",
                Some("ship it")
            )),
            4
        );
    }

    #[test]
    fn mixed_rows_only_include_complete_records() {
        let mut switcher = SessionSwitcher::default();
        switcher.open_with(
            vec![
                row_with("a", 1, "2026-07-10T00:00:00Z", Some("goal")),
                row_with("b", 1, "2026-07-09T00:00:00Z", None),
                row_with("c", 1, "2026-07-08T00:00:00Z", Some("goal")),
            ],
            SessionScope::Project,
        );

        assert_eq!(switcher.visible_indices(6), vec![0]);
        assert_eq!(switcher.visible_indices(7), vec![0, 1]);
    }

    #[test]
    fn selection_moves_viewport_to_keep_whole_row_visible() {
        let mut switcher = SessionSwitcher::default();
        switcher.open_with(
            vec![
                row_with("a", 1, "2026-07-10T00:00:00Z", Some("goal")),
                row_with("b", 1, "2026-07-09T00:00:00Z", None),
                row_with("c", 1, "2026-07-08T00:00:00Z", Some("goal")),
            ],
            SessionScope::Project,
        );
        switcher.list_rect = Some(Rect::new(2, 3, 40, 7));

        switcher.move_down();
        assert_eq!(switcher.viewport_offset, 0);
        switcher.move_down();
        assert_eq!(switcher.viewport_offset, 1);
        assert_eq!(switcher.visible_indices(7), vec![1, 2]);
    }

    #[test]
    fn mouse_hits_every_line_and_click_only_selects() {
        let mut switcher = SessionSwitcher::default();
        switcher.open_with(
            vec![
                row_with("a", 1, "2026-07-10T00:00:00Z", Some("goal")),
                row_with("b", 1, "2026-07-09T00:00:00Z", None),
            ],
            SessionScope::Project,
        );
        switcher.list_rect = Some(Rect::new(5, 10, 30, 7));
        switcher.row_hits = vec![
            SessionRowHit {
                index: 0,
                rect: Rect::new(5, 10, 30, 4),
            },
            SessionRowHit {
                index: 1,
                rect: Rect::new(5, 14, 30, 3),
            },
        ];

        for row in 10..14 {
            assert_eq!(switcher.row_at(8, row), Some(0));
        }
        switcher.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 8,
            row: 16,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(switcher.open);
        assert_eq!(switcher.selected, 1);
    }

    #[test]
    fn hover_clears_outside_list_and_wheel_clamps() {
        let mut switcher = SessionSwitcher::default();
        switcher.open_with(
            vec![
                row_with("a", 1, "2026-07-10T00:00:00Z", None),
                row_with("b", 1, "2026-07-09T00:00:00Z", None),
            ],
            SessionScope::Project,
        );
        switcher.list_rect = Some(Rect::new(5, 10, 30, 6));
        switcher.row_hits = vec![SessionRowHit {
            index: 0,
            rect: Rect::new(5, 10, 30, 3),
        }];
        let event = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };

        switcher.handle_mouse(&event(MouseEventKind::Moved, 8, 11));
        assert_eq!(switcher.hovered, Some(0));
        switcher.handle_mouse(&event(MouseEventKind::Moved, 1, 1));
        assert_eq!(switcher.hovered, None);
        switcher.handle_mouse(&event(MouseEventKind::ScrollUp, 8, 11));
        assert_eq!(switcher.selected, 0);
        switcher.handle_mouse(&event(MouseEventKind::ScrollDown, 8, 11));
        switcher.handle_mouse(&event(MouseEventKind::ScrollDown, 8, 11));
        assert_eq!(switcher.selected, 1);
    }

    #[test]
    fn selected_marker_and_background_cover_the_whole_record() {
        let mut switcher = SessionSwitcher::default();
        switcher.open_with(
            vec![row_with(
                "selected",
                1,
                "2026-07-10T00:00:00Z",
                Some("goal goal goal goal goal goal goal goal goal goal goal goal goal goal goal goal goal goal goal goal"),
            )],
            SessionScope::Project,
        );
        let app = crate::app::AppState::new("selected".into(), None);
        let theme = crate::theme::theme();
        let expected_background = theme.modal_bg.lerp(theme.accent, 0.22);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 20)).unwrap();

        terminal
            .draw(|frame| {
                <SessionSwitcher as ModalOverlay>::render_content(
                    &mut switcher,
                    frame,
                    frame.area(),
                    &app,
                    &theme,
                );
            })
            .unwrap();

        let rect = switcher.row_hits[0].rect;
        assert_eq!(rect.height, 4);
        let buffer = terminal.backend().buffer();
        for y in rect.y..rect.y + rect.height {
            assert_eq!(buffer[(rect.x, y)].symbol(), "▌");
            for x in rect.x..rect.x + rect.width {
                assert_eq!(buffer[(x, y)].bg, expected_background);
            }
        }
        let goal_y = rect.y + 2;
        for x in rect.x + rect.width - 4..rect.x + rect.width {
            assert_eq!(buffer[(x, goal_y)].symbol(), " ");
        }
    }
}
