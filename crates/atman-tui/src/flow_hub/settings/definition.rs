use atman_proto::{
    composer::ComposerReasoning,
    hosts::{EditHostModelDefinitionsRequest, ReadHostSettingsRequest},
    model_definitions::{DefinitionOptions, ModelDefinitionChange},
};
use atman_runtime::provider::ReasoningSelection;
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

#[derive(Clone)]
pub struct HostDefinitionSelection {
    pub host: SettingsHost,
    pub request: ReadHostSettingsRequest,
    pub scope: String,
    pub revision: String,
    pub original: Option<String>,
    pub model: String,
    pub options: Option<DefinitionOptions>,
}

#[derive(Clone)]
pub struct SaveHostDefinition {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub edit: EditHostModelDefinitionsRequest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Save,
    Enabled,
    Default,
    Remove,
}

pub(in crate::flow_hub) struct DefinitionEditor {
    source: HostDefinitionSelection,
    fields: Vec<(&'static str, InputEditor)>,
    selected: usize,
    hits: Vec<(usize, FieldHit)>,
    buttons: Vec<(Button, Rect)>,
    enabled: bool,
    edited: bool,
    confirming: bool,
    error: Option<String>,
}

impl DefinitionEditor {
    pub fn new(source: HostDefinitionSelection) -> Self {
        let mut fields = vec![];
        let mut field = |label, value: &str| {
            let mut editor = InputEditor::default();
            editor.replace_with(value);
            fields.push((label, editor));
        };
        let enabled = source
            .options
            .as_ref()
            .is_none_or(|options| options.enabled);
        field(
            if source.options.is_some() {
                "Name"
            } else {
                "Alias"
            },
            source.original.as_deref().unwrap_or_default(),
        );
        field(
            if source.options.is_some() {
                "Provider model ID"
            } else {
                "Model"
            },
            &source.model,
        );
        if let Some(options) = &source.options {
            let reasoning = crate::instance_view::reasoning_selection(&options.reasoning)
                .map_or_else(String::new, |value| value.to_string());
            field("Provider", options.provider.as_deref().unwrap_or_default());
            field("API", options.api.as_deref().unwrap_or_default());
            field(
                "Context budget",
                &options
                    .context_budget
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
            );
            field(
                "Max output tokens",
                &options
                    .max_tokens
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
            );
            field("Reasoning", &reasoning);
        }
        Self {
            selected: usize::from(source.original.is_some() && source.options.is_none()),
            source,
            fields,
            hits: vec![],
            buttons: vec![],
            enabled,
            edited: false,
            confirming: false,
            error: None,
        }
    }

    fn command(&self, change: ModelDefinitionChange) -> Action {
        Action::SaveHostDefinition(Box::new(SaveHostDefinition {
            host: self.source.host.clone(),
            read: self.source.request.clone(),
            edit: EditHostModelDefinitionsRequest {
                scope: self.source.scope.clone(),
                revision: self.source.revision.clone(),
                change,
            },
        }))
    }

    fn prepare(&self) -> Result<ModelDefinitionChange, String> {
        let value = |index: usize| self.fields[index].1.buf().trim();
        let name = value(0);
        let model = value(1);
        if name.is_empty() {
            return Err("Enter a name".into());
        }
        let Some(options) = &self.source.options else {
            return if model.is_empty() {
                Err("Choose a model for this alias".into())
            } else {
                Ok(ModelDefinitionChange::SaveAlias {
                    original: self.source.original.clone(),
                    name: name.into(),
                    model: model.into(),
                })
            };
        };
        let reasoning = value(6);
        let previous = crate::instance_view::reasoning_selection(&options.reasoning)
            .map_or_else(String::new, |value| value.to_string());
        let reasoning = if reasoning == previous {
            options.reasoning.clone()
        } else {
            let parsed: ReasoningSelection = reasoning.parse()?;
            match parsed {
                ReasoningSelection::ProviderDefault => ComposerReasoning::ProviderDefault,
                ReasoningSelection::Disabled => ComposerReasoning::Disabled,
                ReasoningSelection::Auto { execution_mode } => ComposerReasoning::Auto {
                    execution_mode: execution_mode.map(|value| value.to_string()),
                },
                ReasoningSelection::Effort {
                    effort,
                    execution_mode,
                } => ComposerReasoning::Effort {
                    effort: effort.to_string(),
                    execution_mode: execution_mode.map(|value| value.to_string()),
                },
                ReasoningSelection::BudgetTokens { tokens } => {
                    ComposerReasoning::BudgetTokens { tokens }
                }
            }
        };
        let optional = |index| (!value(index).is_empty()).then(|| value(index));
        let context_budget = optional(4)
            .map(|value| {
                value
                    .parse::<u64>()
                    .map_err(|_| "Context budget must be an integer")
            })
            .transpose()?;
        let max_tokens = optional(5)
            .map(|value| {
                value
                    .parse::<u32>()
                    .map_err(|_| "Max output tokens must be an integer")
            })
            .transpose()?;
        if context_budget == Some(0) || max_tokens == Some(0) {
            return Err("Token limits must be positive".into());
        }
        let api = optional(3)
            .map(str::parse::<atman_runtime::provider::OpenAiApi>)
            .transpose()?
            .map(|api| api.to_string());
        Ok(ModelDefinitionChange::SaveModel {
            original: self.source.original.clone(),
            name: name.into(),
            model: model.into(),
            options: DefinitionOptions {
                provider: optional(2).map(str::to_owned),
                api,
                context_budget,
                max_tokens,
                reasoning,
                enabled: self.enabled,
            },
        })
    }

    fn activate(&mut self, button: Button) -> Action {
        if !self
            .buttons
            .iter()
            .any(|(available, _)| *available == button)
        {
            return Action::None;
        }
        self.error = None;
        if button != Button::Remove {
            self.confirming = false;
        }
        match button {
            Button::Save => match self.prepare() {
                Ok(change) => self.command(change),
                Err(error) => {
                    self.error = Some(error);
                    Action::None
                }
            },
            Button::Enabled => {
                self.enabled = !self.enabled;
                self.edited = true;
                Action::None
            }
            Button::Default if self.edited => {
                self.error = Some("Save the model edits before setting the default".into());
                Action::None
            }
            Button::Default => self.source.original.as_ref().map_or(Action::None, |name| {
                self.command(ModelDefinitionChange::SetDefault { name: name.clone() })
            }),
            Button::Remove if !self.confirming => {
                self.confirming = true;
                Action::None
            }
            Button::Remove => self.source.original.as_ref().map_or(Action::None, |name| {
                self.command(if self.source.options.is_some() {
                    ModelDefinitionChange::RemoveModel { name: name.clone() }
                } else {
                    ModelDefinitionChange::RemoveAlias { name: name.clone() }
                })
            }),
        }
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        let total = self.fields.len() + self.buttons.len();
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
                if self.selected + 1 == self.fields.len() {
                    return self.activate(Button::Save);
                }
                self.selected = (self.selected + 1) % total;
            }
            KeyAction::Tab => self.selected = (self.selected + 1) % total,
            KeyAction::BackTab => self.selected = (self.selected + total - 1) % total,
            _ => {
                if let Some((_, field)) = self.fields.get_mut(self.selected) {
                    let before = field.buf().to_owned();
                    field.handle_key(&key);
                    self.edited |= field.buf() != before;
                    self.confirming = false;
                    self.error = None;
                }
            }
        }
        Action::None
    }

    pub fn paste(&mut self, text: &str) {
        if let Some((_, field)) = self.fields.get_mut(self.selected) {
            field.paste_single_line(text);
            self.edited = true;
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
                self.fields[*index].1.set_cursor_by_display(
                    0,
                    event
                        .column
                        .saturating_sub(hit.value.x)
                        .saturating_add(u16::try_from(hit.offset).unwrap_or(u16::MAX)),
                );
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
        let width = area.width.saturating_sub(4).min(88);
        let model = self.source.options.is_some();
        let area = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + 2,
            width,
            area.height
                .saturating_sub(4)
                .min(if model { 37 } else { 19 }),
        );
        frame.render_widget(
            Paragraph::new(format!(
                "{} · {}",
                self.source.host.label(),
                if model {
                    "Model definition"
                } else {
                    "Model alias"
                }
            )),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let mut buttons = vec![Button::Save];
        if model {
            buttons.push(Button::Enabled);
            if self.source.original.is_some()
                && self
                    .source
                    .options
                    .as_ref()
                    .is_some_and(|options| options.enabled)
            {
                buttons.push(Button::Default);
            }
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
            let (label, value) = &self.fields[index];
            self.hits.push((
                index,
                settings_form::render_field(
                    frame,
                    rect,
                    &Field {
                        label,
                        value: value.buf(),
                        placeholder: if model && index == 1 {
                            "Uses the name"
                        } else {
                            ""
                        },
                        focused: self.selected == index && !pending,
                        hovered: false,
                        cursor: Some(value.cursor_display_col()),
                        selector: false,
                        locked: pending,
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
                        Button::Default => "Make default",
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
