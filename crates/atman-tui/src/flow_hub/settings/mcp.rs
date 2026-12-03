use atman_proto::{
    hosts::ReadHostSettingsRequest,
    mcp_browser::{EditHostMcpRequest, McpConfigChange, McpConfigRow, McpDestination},
    overview::OverviewMcpTransport,
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Paragraph, Wrap},
};
use serde::de::DeserializeOwned;

use super::SettingsHost;
use crate::{
    flow_hub::Action,
    input::InputEditor,
    keys::KeyAction,
    settings_form::{self, Field, FieldHit, FormLayout},
};

const LABELS: [&str; 9] = [
    "Name",
    "Transport",
    "Destination",
    "Arguments",
    "Approval tier",
    "Timeout (ms)",
    "Environment",
    "Headers",
    "Token",
];

#[derive(Clone)]
pub struct HostMcpSelection {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub scope: String,
    pub row: Option<McpConfigRow>,
}

#[derive(Clone)]
pub struct SaveHostMcp {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub edit: EditHostMcpRequest,
}

pub(in crate::flow_hub) struct McpEditor {
    source: HostMcpSelection,
    fields: [InputEditor; LABELS.len()],
    selected: usize,
    hits: Vec<(usize, FieldHit)>,
    buttons: Vec<Rect>,
    disabled: bool,
    confirming: bool,
    clear_token: bool,
    error: Option<String>,
}

impl McpEditor {
    pub fn new(source: HostMcpSelection) -> Self {
        let mut fields = std::array::from_fn(|_| InputEditor::default());
        let row = source.row.as_ref();
        fields[0].replace_with(row.map_or("", |row| &row.name));
        fields[1].replace_with(row.map_or("stdio", |row| transport(row.transport)));
        fields[4].replace_with(&row.map_or(3, |row| row.tier).to_string());
        fields[5].replace_with(&row.map_or(30_000, |row| row.timeout_ms).to_string());
        let disabled = row.is_some_and(|row| row.disabled);
        Self {
            source,
            fields,
            selected: 0,
            hits: vec![],
            buttons: vec![],
            disabled,
            confirming: false,
            clear_token: false,
            error: None,
        }
    }

    fn command(&self, original: String, change: McpConfigChange) -> Action {
        Action::SaveHostMcp(Box::new(SaveHostMcp {
            host: self.source.host.clone(),
            read: self.source.read.clone(),
            edit: EditHostMcpRequest {
                scope: self.source.scope.clone(),
                original,
                expected_revision: self.source.row.as_ref().map(|row| row.revision.clone()),
                change,
            },
        }))
    }

    fn prepare(&self) -> Result<(String, McpConfigChange), String> {
        let [
            name,
            mode,
            destination,
            args,
            tier,
            timeout,
            env,
            headers,
            token,
        ] = self.fields.each_ref().map(|field| field.buf().trim());
        let row = self.source.row.as_ref();
        if name.is_empty() {
            return Err("Enter a server name".into());
        }
        let tier = tier
            .parse::<u8>()
            .ok()
            .filter(|value| *value <= 4)
            .ok_or("Enter an approval tier from 0 to 4")?;
        let timeout_ms = timeout
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or("Enter a positive timeout")?;
        let destination =
            if destination.is_empty() && row.is_some_and(|row| mode == transport(row.transport)) {
                if !args.is_empty() {
                    return Err("Enter the executable when replacing its arguments".into());
                }
                None
            } else {
                if destination.is_empty() {
                    return Err("Enter a destination for this transport".into());
                }
                Some(match mode {
                    "stdio" => McpDestination::Stdio {
                        command: destination.into(),
                        args: optional_json(args, "Arguments must be a JSON array of strings")?
                            .unwrap_or_default(),
                    },
                    "http" | "sse" if !args.is_empty() => {
                        return Err("Arguments belong to the stdio transport".into());
                    }
                    "http" => McpDestination::Http {
                        url: destination.into(),
                    },
                    "sse" => McpDestination::Sse {
                        url: destination.into(),
                    },
                    _ => return Err("Enter stdio, http, or sse for the transport".into()),
                })
            };
        Ok((
            row.map_or_else(|| name.to_owned(), |row| row.name.clone()),
            McpConfigChange::Save {
                name: name.into(),
                tier,
                timeout_ms,
                disabled: self.disabled,
                keep_credentials: destination.is_none(),
                destination,
                env: optional_json(env, "Environment must be a JSON object of strings")?,
                headers: optional_json(headers, "Headers must be a JSON object of strings")?,
                token: if self.clear_token {
                    Some(String::new())
                } else {
                    (!token.is_empty()).then(|| token.to_owned())
                },
            },
        ))
    }

    fn activate(&mut self, button: usize) -> Action {
        if self.buttons.get(button).is_none_or(|rect| rect.is_empty()) {
            return Action::None;
        }
        self.error = None;
        match button {
            0 => match self.prepare() {
                Ok((original, edit)) => self.command(original, edit),
                Err(error) => {
                    self.error = Some(error);
                    Action::None
                }
            },
            1 => {
                self.disabled = !self.disabled;
                self.confirming = false;
                Action::None
            }
            2 if !self.confirming => {
                self.confirming = true;
                Action::None
            }
            2 => self.source.row.as_ref().map_or(Action::None, |row| {
                self.command(row.name.clone(), McpConfigChange::Remove)
            }),
            3 => {
                self.clear_token = !self.clear_token;
                self.confirming = false;
                if self.clear_token {
                    self.fields[8].replace_with("");
                }
                Action::None
            }
            _ => Action::None,
        }
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        let total = self.fields.len() + self.buttons.len();
        match key {
            KeyAction::Save => return self.activate(0),
            KeyAction::Submit => {
                if let Some(index) = self.selected.checked_sub(self.fields.len()) {
                    return self.activate(index);
                }
                self.selected = (self.selected + 1) % total;
            }
            KeyAction::Tab => self.selected = (self.selected + 1) % total,
            KeyAction::BackTab => self.selected = (self.selected + total - 1) % total,
            _ => {
                if let Some(field) = self.fields.get_mut(self.selected) {
                    field.handle_key(&key);
                    if self.selected == 8 && !field.buf().is_empty() {
                        self.clear_token = false;
                    }
                    self.confirming = false;
                    self.error = None;
                }
            }
        }
        Action::None
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(field) = self.fields.get_mut(self.selected) {
            field.paste_single_line(text);
            if self.selected == 8 && !field.buf().is_empty() {
                self.clear_token = false;
            }
            self.confirming = false;
            self.error = None;
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Action {
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return Action::None;
        }
        let point = (event.column, event.row).into();
        if let Some((index, hit)) = self.hits.iter().find(|(_, hit)| hit.record.contains(point)) {
            self.selected = *index;
            self.confirming = false;
            if hit.value.contains(point) {
                let column = usize::from(event.column.saturating_sub(hit.value.x))
                    .saturating_add(hit.offset);
                let field = &mut self.fields[*index];
                if *index >= 6 {
                    let position = field
                        .buf()
                        .char_indices()
                        .nth(column)
                        .map_or(field.buf().len(), |(index, _)| index);
                    field.set_cursor(position);
                } else {
                    field.set_cursor_by_display(0, u16::try_from(column).unwrap_or(u16::MAX));
                }
            }
        }
        if let Some(index) = self
            .buttons
            .iter()
            .position(|button| button.contains(point))
        {
            self.selected = self.fields.len() + index;
            return self.activate(index);
        }
        Action::None
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, pending: bool, error: Option<&str>) {
        self.hits.clear();
        self.buttons.clear();
        if area.width < 32 || area.height < 15 {
            return;
        }
        let width = area.width.saturating_sub(4).min(88);
        let area = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + 2,
            width,
            area.height.saturating_sub(4).min(44),
        );
        frame.render_widget(
            Paragraph::new(format!("{} · MCP server", self.source.host.label())),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let layout = FormLayout::with_actions(
            Rect::new(area.x, area.y + 2, area.width, area.height - 2),
            self.fields.len(),
            self.selected.min(self.fields.len() - 1),
            2 + usize::from(self.source.row.is_some())
                + usize::from(self.source.row.as_ref().is_some_and(|row| row.has_token)),
        );
        let theme = crate::theme::theme();
        for (index, rect) in layout.fields {
            let field = &self.fields[index];
            let (masked, cursor) = if index >= 6 {
                (
                    Some("•".repeat(field.buf().chars().count())),
                    field.buf()[..field.cursor()].chars().count(),
                )
            } else {
                (None, field.cursor_display_col())
            };
            let placeholder = match index {
                2 => self
                    .source
                    .row
                    .as_ref()
                    .map_or("Executable or URL", |row| &row.destination),
                3 => "JSON array",
                6 | 7 => "JSON object",
                _ => "",
            };
            self.hits.push((
                index,
                settings_form::render_field(
                    frame,
                    rect,
                    &Field {
                        label: LABELS[index],
                        value: masked.as_deref().unwrap_or(field.buf()),
                        placeholder,
                        focused: self.selected == index && !pending,
                        hovered: false,
                        cursor: Some(cursor),
                        selector: false,
                        locked: pending,
                    },
                    &theme,
                ),
            ));
        }
        for (index, rect) in layout.actions.iter().copied().enumerate() {
            settings_form::render_action(
                frame,
                rect,
                &settings_form::Action {
                    label: match index {
                        0 if pending => "Saving…",
                        0 => "Save",
                        1 if self.disabled => "Disabled",
                        1 => "Enabled",
                        2 if self.confirming => "Confirm remove",
                        3 if self.clear_token => "Clear on save",
                        3 => "Clear token",
                        _ => "Remove",
                    },
                    shortcut: if index == 0 { "Ctrl+S" } else { "" },
                    focused: self.selected == self.fields.len() + index,
                    disabled: pending,
                    ..Default::default()
                },
                &theme,
            );
        }
        self.buttons = layout.actions;
        let hint = self
            .error
            .as_deref()
            .or(error)
            .unwrap_or("A new destination uses the credentials entered here.");
        frame.render_widget(Paragraph::new(hint).wrap(Wrap { trim: false }), layout.info);
        frame.render_widget(
            Paragraph::new("Tab focus · Ctrl+S save · Esc back"),
            layout.help,
        );
    }
}

fn transport(mode: OverviewMcpTransport) -> &'static str {
    match mode {
        OverviewMcpTransport::Stdio => "stdio",
        OverviewMcpTransport::Http => "http",
        OverviewMcpTransport::Sse => "sse",
    }
}

fn optional_json<T: DeserializeOwned>(
    value: &str,
    error: &'static str,
) -> Result<Option<T>, String> {
    (!value.is_empty())
        .then(|| serde_json::from_str(value).map_err(|_| error.to_owned()))
        .transpose()
}
