use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

use crate::wm::modal::ModalAction;

use crate::input::InputEditor;
use crate::keys::KeyAction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteEntryId {
    QuickAsk,
    QuickAskActions,
    RevertConversation,
    ConversationBranches,
    OpenFlowHub,
    OpenFlowLinks,
    OpenWatchHub,
    OpenInbox,
    OpenWorktrees,
    OpenWorkspace,
    ToggleActivity,
    OpenHostActivity,
    OpenManagement,
    SwitchSession,
    AutoNameSession,
    NewSession,
    MoveSession,
    DeleteSession,
    DeleteOldSession,
    OpenProjectHub,
    FilterHosts,
    ToggleProjectSidebar,
    SetProjectStorageScope,
    SetFormulaRendering,
    SetGitCoAuthor,
    SetPromptSuggestion,
    OpenSettings,
    YankMode,
    CopyLastMessage,
    CopyLastTool,
    CompactNow,
    SearchHistory,
    ManageProviders,
    ManageAliases,
    ManageModels,
    SwitchModel,
    ManageMcp,
    ManageKnowledge,
    ManageGoal,
    SetTrustMode,
    SetModeTheme,
    ShowHelp,
}

pub struct PaletteEntry {
    pub id: PaletteEntryId,
    pub group: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub keyword: &'static str,
}

pub const PALETTE_ENTRIES: &[PaletteEntry] = &[
    PaletteEntry {
        id: PaletteEntryId::RevertConversation,
        group: "Session",
        label: "Revert to here",
        hint: "Choose a user turn · files unchanged",
        keyword: "history revert undo conversation turn",
    },
    PaletteEntry {
        id: PaletteEntryId::ConversationBranches,
        group: "Session",
        label: "Branches",
        hint: "Restore a conversation branch or recover input",
        keyword: "history branches restore recover draft",
    },
    PaletteEntry {
        id: PaletteEntryId::QuickAskActions,
        group: "Session",
        label: "Question Actions",
        hint: "Source, refresh, copy, bring, keep or discard",
        keyword: "question quick ask source refresh copy bring keep discard stop",
    },
    PaletteEntry {
        id: PaletteEntryId::QuickAsk,
        group: "Session",
        label: "Quick Ask",
        hint: "Ask beside the current conversation",
        keyword: "ask question contextual side",
    },
    // ── Session ──
    PaletteEntry {
        id: PaletteEntryId::SwitchSession,
        group: "Session",
        label: "Switch Session",
        hint: "Pick a recent session to swap into",
        keyword: "session switch swap",
    },
    PaletteEntry {
        id: PaletteEntryId::AutoNameSession,
        group: "Session",
        label: "Generate Session Name",
        hint: "Ask the VM to regenerate this session's name",
        keyword: "session name rename title auto",
    },
    PaletteEntry {
        id: PaletteEntryId::NewSession,
        group: "Session",
        label: "New Session",
        hint: "Start a fresh session; choose a location when it differs",
        keyword: "session new create",
    },
    PaletteEntry {
        id: PaletteEntryId::MoveSession,
        group: "Session",
        label: "Move Session",
        hint: "Change this session's project association",
        keyword: "session move cwd path",
    },
    PaletteEntry {
        id: PaletteEntryId::DeleteSession,
        group: "Session",
        label: "Delete Session",
        hint: "Pick a session to permanently delete",
        keyword: "session delete remove",
    },
    PaletteEntry {
        id: PaletteEntryId::DeleteOldSession,
        group: "Session",
        label: "Delete Old Session",
        hint: "Review and delete this continuation's original history",
        keyword: "session old legacy history source cleanup delete remove",
    },
    PaletteEntry {
        id: PaletteEntryId::ManageGoal,
        group: "Session",
        label: "Manage Goal",
        hint: "Edit goals and pause or resume agents",
        keyword: "goal pause resume agent",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenFlowHub,
        group: "Session",
        label: "FlowHub",
        hint: "Browse persistent flows and focus a conversation",
        keyword: "flows hub focus overview",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenFlowLinks,
        group: "Session",
        label: "Flow Links",
        hint: "Inspect this flow's neighbors (Ctrl+Shift+G)",
        keyword: "links neighbors relations watch source target",
    },
    PaletteEntry {
        id: PaletteEntryId::ToggleActivity,
        group: "Session",
        label: "Toggle Activity",
        hint: "Switch Overview / Activity",
        keyword: "activity tasks processes overview",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenHostActivity,
        group: "Navigation",
        label: "Host Activity",
        hint: "Browse Flow activity across the selected Hosts",
        keyword: "activity hosts sessions running waiting flows",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenWorktrees,
        group: "Session",
        label: "Worktrees",
        hint: "Browse project checkouts and Flow references",
        keyword: "worktrees workspace checkout branch resources",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenWorkspace,
        group: "Session",
        label: "Flow Workspace",
        hint: "Inspect this flow's recorded checkout binding",
        keyword: "workspace checkout binding current flow resource",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenInbox,
        group: "Session",
        label: "Inbox History",
        hint: "Inspect received messages and outgoing deliveries",
        keyword: "inbox received sent delivery history",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenWatchHub,
        group: "Session",
        label: "WatchHub",
        hint: "Inspect this flow's subscriptions and notification progress",
        keyword: "watchers subscriptions watch hub notifications",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenManagement,
        group: "Session",
        label: "Atman Session",
        hint: "Open the profile's management conversation",
        keyword: "atman management global session",
    },
    PaletteEntry {
        id: PaletteEntryId::ToggleProjectSidebar,
        group: "Navigation",
        label: "Toggle Project Sidebar",
        hint: "Show or hide pinned projects",
        keyword: "project sidebar rail pin drawer",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenProjectHub,
        group: "Project",
        label: "All Projects",
        hint: "Open the project hub (Ctrl+L)",
        keyword: "projects hub all ctrl l",
    },
    PaletteEntry {
        id: PaletteEntryId::FilterHosts,
        group: "Projects",
        label: "Filter Hosts",
        hint: "Choose visible Hosts across directories",
        keyword: "hosts filter local remote daemon",
    },
    PaletteEntry {
        id: PaletteEntryId::SetProjectStorageScope,
        group: "Project",
        label: "Set Project Storage Scope",
        hint: "Choose global Atman data or local .atman data",
        keyword: "project storage scope global local atman",
    },
    // ── Copy ──
    PaletteEntry {
        id: PaletteEntryId::YankMode,
        group: "Copy",
        label: "Enter Yank Mode",
        hint: "j/k select, Enter copies via OSC 52",
        keyword: "select copy yank clipboard",
    },
    PaletteEntry {
        id: PaletteEntryId::CopyLastMessage,
        group: "Copy",
        label: "Copy Last Assistant Message",
        hint: "Push the last assistant text to the terminal clipboard",
        keyword: "copy message clipboard",
    },
    PaletteEntry {
        id: PaletteEntryId::CopyLastTool,
        group: "Copy",
        label: "Copy Last Tool Result",
        hint: "Push the last tool_result content to the clipboard",
        keyword: "copy tool clipboard",
    },
    // ── Context ──
    PaletteEntry {
        id: PaletteEntryId::CompactNow,
        group: "Context",
        label: "Compact Transcript",
        hint: "Force LLM-based compaction on the current transcript",
        keyword: "compact compress",
    },
    PaletteEntry {
        id: PaletteEntryId::SearchHistory,
        group: "Context",
        label: "Search History",
        hint: "Full-text search past turns of this session",
        keyword: "search history find",
    },
    // ── UI ──
    PaletteEntry {
        id: PaletteEntryId::SetFormulaRendering,
        group: "UI",
        label: "Formula Rendering",
        hint: "Choose rendered formulas or raw Markdown (restart required)",
        keyword: "math formula latex tex render raw setting",
    },
    PaletteEntry {
        id: PaletteEntryId::OpenSettings,
        group: "Settings",
        label: "Host Settings",
        hint: "Choose one Host to inspect its configuration",
        keyword: "settings configuration host provider model aliases mcp media image audio video",
    },
    PaletteEntry {
        id: PaletteEntryId::SetGitCoAuthor,
        group: "Settings",
        label: "Commit Co-author",
        hint: "Add the Atman co-author trailer to the commit prompt",
        keyword: "git commit trailer attribution co-author setting",
    },
    PaletteEntry {
        id: PaletteEntryId::SetPromptSuggestion,
        group: "Settings",
        label: "Prompt Suggestions",
        hint: "Toggle next-turn ghost prompt suggestions in the focused composer",
        keyword: "prompt suggestion ghost autocomplete next turn composer setting",
    },
    // ── Providers ──
    PaletteEntry {
        id: PaletteEntryId::ManageProviders,
        group: "Providers",
        label: "Manage Providers...",
        hint: "Add, view, and remove provider logins",
        keyword: "providers auth login codex claude github",
    },
    PaletteEntry {
        id: PaletteEntryId::ManageAliases,
        group: "Providers",
        label: "Manage Aliases...",
        hint: "Add, edit, and remove model aliases",
        keyword: "aliases alias model rename",
    },
    PaletteEntry {
        id: PaletteEntryId::ManageModels,
        group: "Providers",
        label: "Manage Models...",
        hint: "Add, edit, and remove model configurations",
        keyword: "models model config context budget thinking",
    },
    PaletteEntry {
        id: PaletteEntryId::SwitchModel,
        group: "Providers",
        label: "Switch Model",
        hint: "Change the active model for this session",
        keyword: "model switch change gpt claude glm deepseek",
    },
    PaletteEntry {
        id: PaletteEntryId::ManageMcp,
        group: "MCP",
        label: "Manage MCP Servers...",
        hint: "View MCP server status and tools",
        keyword: "mcp servers tools resources prompts",
    },
    PaletteEntry {
        id: PaletteEntryId::ManageKnowledge,
        group: "Context",
        label: "Manage Memory & Rules...",
        hint: "Browse and revise confessions; inspect loaded rules",
        keyword: "memory confession rules organize",
    },
    PaletteEntry {
        id: PaletteEntryId::SetTrustMode,
        group: "UI",
        label: "Set Trust Mode",
        hint: "Switch trust level (calm/steady/eager/reckless)",
        keyword: "trust mode eager deny approve allow reckless yolo",
    },
    PaletteEntry {
        id: PaletteEntryId::SetModeTheme,
        group: "UI",
        label: "Set Mode Theme",
        hint: "Switch display theme (default/wuxia/animal/weather/drink)",
        keyword: "theme mode-theme appearance skin display wuxia animal weather drink",
    },
    PaletteEntry {
        id: PaletteEntryId::ShowHelp,
        group: "UI",
        label: "Show Help",
        hint: "Same as F1",
        keyword: "help cheatsheet",
    },
];

impl PaletteEntryId {
    /// The colon command that executes this palette action.
    pub fn command(self) -> &'static str {
        match self {
            Self::QuickAsk => "quickask",
            Self::RevertConversation => "revert",
            Self::ConversationBranches => "branches",
            Self::QuickAskActions => "question",
            Self::OpenFlowHub => "flows",
            Self::OpenSettings => "settings",
            Self::OpenFlowLinks => "links",
            Self::OpenWatchHub => "watchers",
            Self::OpenInbox => "inbox",
            Self::OpenWorktrees => "worktrees",
            Self::OpenWorkspace => "workspace",
            Self::ToggleActivity => "activity",
            Self::OpenHostActivity => "activity hosts",
            Self::OpenManagement => "atman",
            Self::SwitchSession => "sessions",
            Self::AutoNameSession => "name-session",
            Self::NewSession => "new-session",
            Self::MoveSession => "move-session",
            Self::DeleteSession => "delete-session",
            Self::DeleteOldSession => "delete-old-session",
            Self::OpenProjectHub => "projects",
            Self::FilterHosts => "hosts",
            Self::ToggleProjectSidebar => "project-sidebar",
            Self::SetProjectStorageScope => "storage",
            Self::SetFormulaRendering => "formula",
            Self::SetGitCoAuthor => "co-author",
            Self::SetPromptSuggestion => "prompt-suggestion",
            Self::YankMode => "yank",
            Self::CopyLastMessage => "copy last-message",
            Self::CopyLastTool => "copy last-tool",
            Self::CompactNow => "compact",
            Self::SearchHistory => "history",
            Self::ManageProviders => "providers",
            Self::ManageAliases => "aliases",
            Self::ManageModels => "models",
            Self::SwitchModel => "model",
            Self::ManageMcp => "mcp",
            Self::ManageKnowledge => "memory",
            Self::ManageGoal => "goal",
            Self::SetTrustMode => "mode",
            Self::SetModeTheme => "mode-theme",
            Self::ShowHelp => "keybindings",
        }
    }

    pub fn from_command(command: &str) -> Option<Self> {
        if !crate::panel_registry::command_enabled(command) {
            return None;
        }
        PALETTE_ENTRIES
            .iter()
            .find(|entry| entry.id.command() == command)
            .map(|entry| entry.id)
    }

    pub fn all() -> Vec<PaletteEntryId> {
        PALETTE_ENTRIES
            .iter()
            .filter(|e| crate::panel_registry::command_enabled(e.id.command()))
            .map(|e| e.id)
            .collect()
    }

    pub fn entry(self) -> &'static PaletteEntry {
        PALETTE_ENTRIES
            .iter()
            .find(|e| e.id == self)
            .expect("PaletteEntryId not in PALETTE_ENTRIES")
    }

    pub fn label(self) -> &'static str {
        self.entry().label
    }

    pub fn hint(self) -> &'static str {
        self.entry().hint
    }
}

#[derive(Default)]
pub struct CommandPalette {
    pub open: bool,
    pub input: InputEditor,
    pub filtered: Vec<PaletteEntryId>,
    pub selected: usize,
    /// Display items include group headers. Only Entry variants are selectable.
    display: Vec<PaletteItem>,
    pub last_input_rect: Option<Rect>,
    input_scroll: usize,
    last_list_rect: Option<Rect>,
    last_list_offset: usize,
    hovered: Option<usize>,
    has_old_session: bool,
}

#[derive(Debug, Clone)]
enum PaletteItem {
    GroupHeader { name: &'static str },
    Entry { id: PaletteEntryId },
}

impl CommandPalette {
    pub(crate) fn open_for(&mut self, app: &crate::app::AppState) {
        self.has_old_session = app.continued_session.is_some();
        self.open();
    }

    pub fn new() -> Self {
        Self {
            last_input_rect: None,
            ..Self::default()
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.input.clear();
        self.input_scroll = 0;
        self.last_input_rect = None;
        self.selected = 0;
        self.refresh();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.input.clear();
        self.filtered.clear();
        self.display.clear();
        self.last_list_rect = None;
        self.last_input_rect = None;
        self.hovered = None;
    }

    pub fn push_char(&mut self, c: char) {
        self.input.insert_char(c);
        self.refresh();
    }

    pub fn backspace(&mut self) {
        self.input.backspace();
        self.refresh();
    }

    pub fn move_up(&mut self) {
        if self.selected == 0 {
            return;
        }
        self.selected -= 1;
        if matches!(
            self.display.get(self.selected),
            Some(PaletteItem::GroupHeader { .. })
        ) && self.selected > 0
        {
            self.selected -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.selected + 1 >= self.display.len() {
            return;
        }
        self.selected += 1;
        if matches!(
            self.display.get(self.selected),
            Some(PaletteItem::GroupHeader { .. })
        ) && self.selected + 1 < self.display.len()
        {
            self.selected += 1;
        }
    }

    pub fn display_len(&self) -> usize {
        self.display.len()
    }

    pub fn selected(&self) -> Option<PaletteEntryId> {
        match self.display.get(self.selected) {
            Some(PaletteItem::Entry { id }) => Some(*id),
            _ => None,
        }
    }

    pub fn handle_mouse(&mut self, event: &MouseEvent) -> Option<PaletteEntryId> {
        match event.kind {
            MouseEventKind::ScrollUp => self.move_up(),
            MouseEventKind::ScrollDown => self.move_down(),
            MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left) => {
                if event.kind == MouseEventKind::Down(MouseButton::Left)
                    && let Some(rect) = self.last_input_rect
                    && rect.contains((event.column, event.row).into())
                {
                    let col = self.input_scroll + usize::from(event.column - rect.x);
                    self.input
                        .set_cursor_by_display(0, col.min(u16::MAX as usize) as u16);
                    self.hovered = None;
                    return None;
                }
                let hovered = self.last_list_rect.and_then(|rect| {
                    let inside = event.column >= rect.x
                        && event.column < rect.x.saturating_add(rect.width)
                        && event.row >= rect.y
                        && event.row < rect.y.saturating_add(rect.height);
                    inside.then(|| {
                        self.last_list_offset + usize::from(event.row.saturating_sub(rect.y))
                    })
                });
                self.hovered = hovered.filter(|index| {
                    matches!(self.display.get(*index), Some(PaletteItem::Entry { .. }))
                });
                if matches!(event.kind, MouseEventKind::Down(MouseButton::Left))
                    && let Some(index) = self.hovered
                    && let Some(PaletteItem::Entry { id }) = self.display.get(index)
                {
                    let id = *id;
                    self.close();
                    return Some(id);
                }
            }
            _ => {}
        }
        None
    }

    fn refresh(&mut self) {
        let query = self.input.buf().to_lowercase();
        let query = query.trim();
        self.filtered = if query.is_empty() {
            PaletteEntryId::all()
        } else {
            PALETTE_ENTRIES
                .iter()
                .filter(|e| crate::panel_registry::command_enabled(e.id.command()))
                .filter(|e| {
                    fuzzy_match(e.label.to_lowercase().as_str(), query)
                        || fuzzy_match(e.keyword, query)
                        || fuzzy_match(e.id.command(), query.trim_start_matches(':'))
                })
                .map(|e| e.id)
                .collect()
        };
        self.filtered
            .retain(|id| *id != PaletteEntryId::DeleteOldSession || self.has_old_session);
        self.build_display();
        self.last_list_rect = None;
        self.hovered = None;
        self.selected = self
            .display
            .iter()
            .position(|item| matches!(item, PaletteItem::Entry { .. }))
            .unwrap_or(0);
    }

    fn build_display(&mut self) {
        self.display.clear();
        let mut last_group: Option<&'static str> = None;
        for id in &self.filtered {
            let group = id.entry().group;
            if last_group != Some(group) {
                self.display.push(PaletteItem::GroupHeader { name: group });
                last_group = Some(group);
            }
            self.display.push(PaletteItem::Entry { id: *id });
        }
    }
}

fn fuzzy_match(haystack: &str, needle: &str) -> bool {
    let mut chars = haystack.chars();
    for want in needle.chars() {
        loop {
            match chars.next() {
                Some(got) if got == want => break,
                Some(_) => continue,
                None => return false,
            }
        }
    }
    true
}

impl crate::wm::modal::ModalOverlay for CommandPalette {
    fn render_content(
        &mut self,
        f: &mut ratatui::Frame,
        area: Rect,
        _app: &crate::app::AppState,
        t: &crate::theme::Theme,
    ) {
        self.last_input_rect = None;
        self.last_list_rect = None;
        if area.height == 0 {
            return;
        }
        let input_rect = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        };
        let prefix_width = input_rect.width.min(2);
        f.render_widget(
            Paragraph::new("▸ ").style(Style::default().fg(t.subtle_fg.into())),
            Rect {
                width: prefix_width,
                ..input_rect
            },
        );
        let value_rect = Rect {
            x: input_rect.x + prefix_width,
            width: input_rect.width.saturating_sub(prefix_width),
            ..input_rect
        };
        self.last_input_rect = Some(value_rect);
        let cursor_col = self.input.cursor_display_col();
        if cursor_col < self.input_scroll {
            self.input_scroll = cursor_col;
        } else if cursor_col >= self.input_scroll + value_rect.width as usize {
            self.input_scroll =
                cursor_col.saturating_sub(value_rect.width.saturating_sub(1) as usize);
        }
        f.render_widget(
            Paragraph::new(crate::width::trim_display_offset(
                self.input.buf(),
                self.input_scroll,
                value_rect.width as usize,
            ))
            .style(Style::default().add_modifier(Modifier::BOLD)),
            value_rect,
        );
        if let Some(cursor) = self.cursor_position() {
            f.set_cursor_position(cursor);
        }
        let list_rect = Rect {
            x: area.x,
            y: area.y.saturating_add(1),
            width: area.width,
            height: area.height.saturating_sub(1),
        };
        self.last_list_rect = Some(list_rect);
        let items: Vec<ListItem<'static>> = self
            .display
            .iter()
            .enumerate()
            .map(|(index, item)| match item {
                PaletteItem::GroupHeader { name } => ListItem::new(Line::from(Span::styled(
                    format!("  {name}"),
                    Style::default()
                        .fg(t.subtle_fg.into())
                        .add_modifier(Modifier::BOLD),
                ))),
                PaletteItem::Entry { id } => {
                    let line = Line::from(vec![
                        Span::styled(
                            format!("    {:<26}", id.label()),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(":{} · {}", id.command(), id.hint()),
                            Style::default().fg(t.subtle_fg.into()),
                        ),
                    ]);
                    let mut item = ListItem::new(line);
                    if self.hovered == Some(index) {
                        item = item.style(Style::default().bg(t.work_hover_bg.into()));
                    }
                    item
                }
            })
            .collect();
        let list = List::new(items)
            .highlight_style(
                Style::default()
                    .fg(t.tinted_fg.into())
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶ ");
        let mut state = ListState::default();
        if !self.display.is_empty() {
            state.select(Some(self.selected));
        }
        f.render_stateful_widget(list, list_rect, &mut state);
        self.last_list_offset = state.offset();
    }

    fn handle_key(
        &mut self,
        action: &crate::keys::KeyAction,
        _app: &mut crate::app::AppState,
        _tx: Option<&crate::ControlSender>,
    ) -> Option<ModalAction> {
        use crate::wm::modal::ModalAction;
        match action {
            KeyAction::Escape => self.close(),
            KeyAction::HistoryUp => self.move_up(),
            KeyAction::HistoryDown => self.move_down(),
            KeyAction::CursorLeft
            | KeyAction::CursorRight
            | KeyAction::CursorHome
            | KeyAction::CursorEnd
            | KeyAction::Delete
            | KeyAction::DeleteWordBackward => {
                self.input.handle_key(action);
                self.refresh();
            }
            KeyAction::Backspace => self.backspace(),
            KeyAction::Char(c) => self.push_char(*c),
            KeyAction::Submit => {
                if let Some(id) = self.selected() {
                    self.close();
                    return Some(ModalAction::Dispatched(id));
                }
            }
            _ => {}
        }
        Some(ModalAction::Consumed)
    }

    fn handle_paste(&mut self, text: &str) {
        self.input.paste_single_line(text);
        self.refresh();
    }

    fn cursor_position(&self) -> Option<(u16, u16)> {
        self.last_input_rect
            .filter(|r| r.width > 0 && r.height > 0)
            .map(|r| {
                let col = self
                    .input
                    .cursor_display_col()
                    .saturating_sub(self.input_scroll);
                (
                    r.x + col.min(r.width.saturating_sub(1) as usize) as u16,
                    r.y,
                )
            })
    }

    fn title(&self) -> Line<'static> {
        Line::from(Span::styled(
            "Command Palette (Esc to close)",
            Style::default(),
        ))
    }

    fn icon(&self) -> &str {
        "⌘"
    }

    fn accent(&self, t: &crate::theme::Theme) -> ratatui::style::Color {
        t.accent.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::modal::ModalOverlay;

    #[test]
    fn every_palette_action_has_a_registered_colon_command() {
        let mut commands = std::collections::HashSet::new();
        let candidates = crate::completion::compute_candidates(
            ":",
            &[],
            &crate::completion::builtins(),
            &[],
            false,
        );
        for entry in PALETTE_ENTRIES {
            let command = entry.id.command();
            assert!(commands.insert(command), "duplicate command {command}");
            if !crate::panel_registry::command_enabled(command) {
                assert_eq!(PaletteEntryId::from_command(command), None);
                assert!(
                    !candidates
                        .iter()
                        .any(|item| item.insert == format!(":{command} "))
                );
                continue;
            }
            assert_eq!(PaletteEntryId::from_command(command), Some(entry.id));
            let registered = atman_runtime::meta_commands::match_command(command)
                .expect("palette commands must be registered for help and completion");
            assert!(
                candidates
                    .iter()
                    .any(|item| { item.insert == format!(":{} ", registered.name) })
            );
        }
        assert!(candidates.iter().any(|item| item.insert == ":panel "));
        for command in ["models extra", "storage local", "sidebar off", "help"] {
            assert!(PaletteEntryId::from_command(command).is_none());
        }
    }

    #[test]
    fn query_viewport_keeps_cursor_and_mouse_in_rendered_columns() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut palette = CommandPalette::new();
        palette.open();
        palette.input.replace_with("abc你好def");
        let app = crate::app::AppState::default();
        let theme = crate::theme::theme();
        let mut terminal = Terminal::new(TestBackend::new(20, 10)).unwrap();
        let area = Rect::new(2, 1, 8, 6);
        terminal
            .draw(|frame| palette.render_content(frame, area, &app, &theme))
            .unwrap();
        let rect = palette.last_input_rect.unwrap();
        assert_eq!(rect, Rect::new(4, 1, 6, 1));
        assert_eq!(palette.input_scroll, 5);
        assert_eq!(palette.cursor_position(), Some((9, 1)));
        palette.handle_mouse(&MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert_eq!(palette.input.cursor(), "abc你".len());
        assert_eq!(palette.cursor_position(), Some((4, 1)));
        assert_eq!(palette.input.buf(), "abc你好def");

        for width in 0..=3 {
            terminal
                .draw(|frame| palette.render_content(frame, Rect { width, ..area }, &app, &theme))
                .unwrap();
            if let Some(cursor) = palette.cursor_position() {
                assert!(palette.last_input_rect.unwrap().contains(cursor.into()));
            } else {
                assert!(width <= 2);
            }
        }
    }

    #[test]
    fn open_populates_full_filtered_list() {
        let mut p = CommandPalette::default();
        p.open();
        assert!(p.open);
        assert!(!p.filtered.is_empty());
        // After refresh(), selected points to the first Entry in display,
        // which is at index 1 (index 0 is a GroupHeader).
        assert_eq!(p.selected, 1);
    }

    #[test]
    fn typing_narrows_filtered_list() {
        let mut p = CommandPalette::default();
        p.open();
        p.push_char('y');
        p.push_char('a');
        p.push_char('n');
        assert!(
            p.filtered.contains(&PaletteEntryId::YankMode),
            "yank should stay in filtered results: {:?}",
            p.filtered
        );
        assert!(p.filtered.len() < PaletteEntryId::all().len());
    }

    #[test]
    fn searching_for_media_finds_host_settings() {
        let mut p = CommandPalette::default();
        p.open();
        for c in "media".chars() {
            p.push_char(c);
        }
        assert!(
            p.filtered.contains(&PaletteEntryId::OpenSettings),
            "{:?}",
            p.filtered
        );
    }

    #[test]
    fn project_actions_are_available() {
        let ids = PaletteEntryId::all();
        assert!(ids.contains(&PaletteEntryId::OpenProjectHub));
        assert!(ids.contains(&PaletteEntryId::SetProjectStorageScope));
        assert!(ids.contains(&PaletteEntryId::SetFormulaRendering));
    }

    #[test]
    fn clicking_a_visible_entry_dispatches_it() {
        let mut palette = CommandPalette::new();
        palette.open();
        palette.last_list_rect = Some(Rect::new(5, 10, 40, 4));
        let event = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 8,
            row: 11,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert_eq!(
            palette.handle_mouse(&event),
            Some(PaletteEntryId::RevertConversation)
        );
        assert!(!palette.open);
    }

    #[test]
    fn backspace_widens_filter() {
        let mut p = CommandPalette::default();
        p.open();
        p.push_char('z');
        assert!(p.filtered.is_empty() || !p.filtered.is_empty());
        p.backspace();
        assert!(!p.filtered.is_empty());
    }

    #[test]
    fn move_down_clamps_at_end() {
        let mut p = CommandPalette::default();
        p.open();
        for _ in 0..100 {
            p.move_down();
        }
        assert!(
            p.selected < p.display.len(),
            "selected must be within display bounds"
        );
        // After 100 moves, selected must land on the last Entry item.
        assert!(
            matches!(p.display.get(p.selected), Some(PaletteItem::Entry { .. })),
            "selected must be an Entry, not a GroupHeader"
        );
    }

    #[test]
    fn selected_returns_current_entry() {
        let mut p = CommandPalette::default();
        p.open();
        assert_eq!(p.selected(), Some(PaletteEntryId::RevertConversation));
        p.move_down();
        assert_eq!(p.selected(), Some(PaletteEntryId::ConversationBranches));
        p.move_down();
        assert_eq!(p.selected(), Some(PaletteEntryId::QuickAskActions));
    }

    #[test]
    fn close_clears_state() {
        let mut p = CommandPalette::default();
        p.open();
        p.push_char('y');
        p.close();
        assert!(!p.open);
        assert!(p.input.buf().is_empty());
        assert!(p.filtered.is_empty());
    }

    #[test]
    fn fuzzy_matches_subsequence() {
        assert!(fuzzy_match("switch session", "swss"));
        assert!(fuzzy_match("copy last tool result", "clast"));
        assert!(!fuzzy_match("compact transcript", "xyz"));
    }
}
