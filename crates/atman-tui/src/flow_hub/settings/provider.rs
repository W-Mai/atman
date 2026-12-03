use atman_proto::{
    hosts::ReadHostSettingsRequest,
    providers::{EditHostProviderRequest, ProviderChange, ProviderDraft, ProviderOptions},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Paragraph, Wrap},
};

use super::SettingsHost;
use crate::{
    flow_hub::Action,
    input::InputEditor,
    keys::KeyAction,
    settings_form::{self, Field, FieldHit, FormLayout},
};

const LABELS: [&str; 9] = [
    "Name",
    "Type",
    "Base URL",
    "API key",
    "Key environment",
    "API",
    "Reasoning format",
    "Max output tokens",
    "Max tools",
];
const SECRET: usize = 3;

#[derive(Clone)]
pub struct HostProviderSelection {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub scope: String,
    pub revision: String,
    pub original: Option<String>,
    pub kind: String,
    pub options: Option<ProviderOptions>,
    pub types: Vec<String>,
}

#[derive(Clone)]
pub struct SaveHostProvider {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub edit: EditHostProviderRequest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Save,
    Enabled,
    Cache,
    ClearKey,
    Remove,
}

pub(in crate::flow_hub) struct ProviderEditor {
    source: HostProviderSelection,
    fields: [InputEditor; LABELS.len()],
    selected: usize,
    hits: Vec<(usize, FieldHit)>,
    buttons: Vec<(Button, Rect)>,
    enabled: bool,
    confirming: bool,
    clear_key: bool,
    cache_key: Option<bool>,
    error: Option<String>,
}

impl ProviderEditor {
    pub fn new(source: HostProviderSelection) -> Self {
        let options = source.options.as_ref();
        let values = [
            source.original.clone(),
            Some(source.kind.clone()),
            options.and_then(|row| row.base_url.clone()),
            None,
            options.and_then(|row| row.api_key_env.clone()),
            options.and_then(|row| row.api.clone()),
            options.and_then(|row| row.reasoning_format.clone()),
            options.and_then(|row| row.max_tokens.map(|value| value.to_string())),
            options.and_then(|row| row.max_tools.map(|value| value.to_string())),
        ];
        let fields = values.map(|value| {
            let mut editor = InputEditor::default();
            if let Some(value) = value {
                editor.replace_with(&value);
            }
            editor
        });
        let enabled = options.is_none_or(|row| row.enabled);
        let cache_key = options.and_then(|row| row.prompt_cache_key);
        let selected = usize::from(source.original.is_some());
        Self {
            source,
            fields,
            selected,
            hits: vec![],
            buttons: vec![],
            enabled,
            confirming: false,
            clear_key: false,
            cache_key,
            error: None,
        }
    }

    fn command(&self, name: String, change: ProviderChange) -> Action {
        Action::SaveHostProvider(Box::new(SaveHostProvider {
            host: self.source.host.clone(),
            read: self.source.read.clone(),
            edit: EditHostProviderRequest {
                scope: self.source.scope.clone(),
                revision: self.source.revision.clone(),
                name,
                change,
                prompt_cache_key: self.cache_key,
            },
        }))
    }

    fn prepare(&self) -> Result<(String, ProviderDraft), String> {
        let [
            name,
            kind,
            endpoint,
            key,
            environment,
            api,
            reasoning,
            max_tokens,
            max_tools,
        ] = self.fields.each_ref().map(|field| field.buf().trim());
        if name.is_empty() {
            return Err("Enter a provider name".into());
        }
        if !self.source.types.iter().any(|value| value == kind) {
            return Err("Choose a supported provider type".into());
        }
        let options = self.source.options.as_ref();
        let prior_endpoint = options
            .and_then(|value| value.base_url.as_deref())
            .unwrap_or_default();
        let base_url = (endpoint != prior_endpoint).then(|| endpoint.to_owned());
        let api_key = if self.clear_key {
            Some(String::new())
        } else {
            optional(key)
        };
        let max_tokens = parse_limit::<u32>(max_tokens, "Max output tokens must be an integer")?;
        if max_tokens == Some(0) {
            return Err("Max output tokens must be positive".into());
        }
        Ok((
            name.to_owned(),
            ProviderDraft {
                create: self.source.original.is_none(),
                provider_type: kind.to_owned(),
                enabled: self.enabled,
                api_key,
                api_key_env: optional(environment),
                base_url,
                api: optional(api),
                reasoning_format: optional(reasoning),
                max_tokens,
                max_tools: parse_limit(max_tools, "Max tools must be an integer")?,
            },
        ))
    }

    fn activate(&mut self, button: Button) -> Action {
        if !self
            .buttons
            .iter()
            .any(|(value, hit)| *value == button && !hit.is_empty())
        {
            return Action::None;
        }
        self.error = None;
        if button != Button::Remove {
            self.confirming = false;
        }
        match button {
            Button::Save => match self.prepare() {
                Ok((name, draft)) => self.command(name, ProviderChange::Save { draft }),
                Err(error) => {
                    self.error = Some(error);
                    Action::None
                }
            },
            Button::Enabled => {
                self.enabled = !self.enabled;
                Action::None
            }
            Button::Cache => {
                self.cache_key = Some(!self.cache_key.unwrap_or(false));
                Action::None
            }
            Button::ClearKey => {
                self.clear_key = !self.clear_key;
                if self.clear_key {
                    self.fields[SECRET].replace_with("");
                }
                Action::None
            }
            Button::Remove if !self.confirming => {
                self.confirming = true;
                Action::None
            }
            Button::Remove => self.source.original.as_ref().map_or(Action::None, |name| {
                self.command(name.clone(), ProviderChange::Remove)
            }),
        }
    }

    fn focus(&mut self, direction: usize) {
        let total = self.fields.len() + self.buttons.len();
        self.selected = (self.selected + direction) % total;
        if self.selected == 0 && self.source.original.is_some() {
            self.selected = if direction == 1 { 1 } else { total - 1 };
        }
    }

    fn edited(&mut self) {
        self.confirming = false;
        self.error = None;
        if self.selected == SECRET && !self.fields[SECRET].buf().is_empty() {
            self.clear_key = false;
        }
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        match key {
            KeyAction::Save => return self.activate(Button::Save),
            KeyAction::Submit => {
                if let Some((button, _)) = self
                    .selected
                    .checked_sub(self.fields.len())
                    .and_then(|index| self.buttons.get(index))
                {
                    return self.activate(*button);
                }
                self.focus(1);
            }
            KeyAction::Tab => self.focus(1),
            KeyAction::BackTab => self.focus(self.fields.len() + self.buttons.len() - 1),
            _ if self.selected != 0 || self.source.original.is_none() => {
                if let Some(field) = self.fields.get_mut(self.selected) {
                    field.handle_key(&key);
                    self.edited();
                }
            }
            _ => {}
        }
        Action::None
    }

    pub fn paste(&mut self, value: &str) {
        if self.selected == 0 && self.source.original.is_some() {
            return;
        }
        if let Some(field) = self.fields.get_mut(self.selected) {
            field.paste_single_line(value);
            self.edited();
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Action {
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return Action::None;
        }
        let point = (event.column, event.row).into();
        if let Some((index, hit)) = self.hits.iter().find(|(index, hit)| {
            (*index != 0 || self.source.original.is_none()) && hit.record.contains(point)
        }) {
            self.selected = *index;
            self.confirming = false;
            if hit.value.contains(point) {
                let column = usize::from(event.column.saturating_sub(hit.value.x))
                    .saturating_add(hit.offset);
                let field = &mut self.fields[*index];
                if *index == SECRET {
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
        if let Some((index, (button, _))) = self
            .buttons
            .iter()
            .enumerate()
            .find(|(_, (_, hit))| hit.contains(point))
        {
            self.selected = self.fields.len() + index;
            return self.activate(*button);
        }
        Action::None
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, pending: bool, error: Option<&str>) {
        self.hits.clear();
        self.buttons.clear();
        if area.width < 32 || area.height < 15 {
            return;
        }
        let width = area.width.saturating_sub(4).min(100);
        let area = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + 2,
            width,
            area.height.saturating_sub(4).min(44),
        );
        frame.render_widget(
            Paragraph::new(format!("{} · Provider", self.source.host.label())),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let mut buttons = vec![Button::Save, Button::Enabled, Button::Cache];
        if self
            .source
            .options
            .as_ref()
            .is_some_and(|options| options.has_key)
        {
            buttons.push(Button::ClearKey);
        }
        if self.source.original.is_some() {
            buttons.push(Button::Remove);
        }
        let layout = FormLayout::with_actions(
            Rect::new(area.x, area.y + 2, area.width, area.height - 2),
            self.fields.len(),
            self.selected.min(self.fields.len() - 1),
            buttons.len(),
        );
        let theme = crate::theme::theme();
        for (index, rect) in layout.fields {
            let field = &self.fields[index];
            let (masked, cursor) = if index == SECRET {
                (
                    Some("•".repeat(field.buf().chars().count())),
                    field.buf()[..field.cursor()].chars().count(),
                )
            } else {
                (None, field.cursor_display_col())
            };
            let placeholder = match index {
                2 if self
                    .source
                    .options
                    .as_ref()
                    .is_some_and(|options| options.endpoint_hidden) =>
                {
                    "Configured · hidden"
                }
                SECRET if self.clear_key => "Cleared on save",
                SECRET
                    if self
                        .source
                        .options
                        .as_ref()
                        .is_some_and(|options| options.has_key) =>
                {
                    "Configured · hidden"
                }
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
                        locked: pending || index == 0 && self.source.original.is_some(),
                    },
                    &theme,
                ),
            ));
        }
        for (index, (button, rect)) in buttons.into_iter().zip(layout.actions).enumerate() {
            settings_form::render_action(
                frame,
                rect,
                &settings_form::Action {
                    label: match button {
                        Button::Save if pending => "Saving…",
                        Button::Save => "Save",
                        Button::Enabled if self.enabled => "Enabled",
                        Button::Enabled => "Disabled",
                        Button::Cache => match self.cache_key {
                            Some(true) => "Cache key on",
                            Some(false) => "Cache key off",
                            None => "Cache key auto",
                        },
                        Button::ClearKey if self.clear_key => "Clear on save",
                        Button::ClearKey => "Clear key",
                        Button::Remove if self.confirming => "Confirm remove",
                        Button::Remove => "Remove",
                    },
                    shortcut: if button == Button::Save { "Ctrl+S" } else { "" },
                    focused: self.selected == self.fields.len() + index,
                    disabled: pending,
                    ..Default::default()
                },
                &theme,
            );
            self.buttons.push((button, rect));
        }
        if let Some(error) = self.error.as_deref().or(error) {
            frame.render_widget(
                Paragraph::new(error).wrap(Wrap { trim: false }),
                layout.info,
            );
        }
        frame.render_widget(
            Paragraph::new("Tab focus · Ctrl+S save · Esc back"),
            layout.help,
        );
    }
}

fn optional(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn parse_limit<T: std::str::FromStr>(
    value: &str,
    error: &'static str,
) -> Result<Option<T>, String> {
    (!value.is_empty())
        .then(|| value.parse().map_err(|_| error.to_owned()))
        .transpose()
}
