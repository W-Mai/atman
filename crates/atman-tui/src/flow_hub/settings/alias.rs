use atman_proto::{
    hosts::{EditHostModelDefinitionsRequest, ReadHostSettingsRequest},
    model_definitions::ModelDefinitionChange,
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};

use super::SettingsHost;
use crate::{
    flow_hub::Action,
    input::InputEditor,
    keys::KeyAction,
    settings_form::{self, Field, FieldHit, FormLayout},
};

#[derive(Clone)]
pub struct HostAliasSelection {
    pub host: SettingsHost,
    pub request: ReadHostSettingsRequest,
    pub scope: String,
    pub revision: String,
    pub original: Option<String>,
    pub model: String,
}

#[derive(Clone)]
pub struct SaveHostAlias {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub edit: EditHostModelDefinitionsRequest,
}

pub(in crate::flow_hub) struct AliasEditor {
    source: HostAliasSelection,
    fields: [InputEditor; 2],
    selected: usize,
    hits: Vec<FieldHit>,
    save: Option<Rect>,
}

impl AliasEditor {
    pub fn new(source: HostAliasSelection) -> Self {
        let mut fields = [InputEditor::default(), InputEditor::default()];
        if let Some(original) = &source.original {
            fields[0].replace_with(original);
            fields[1].replace_with(&source.model);
        }
        Self {
            selected: usize::from(source.original.is_some()),
            source,
            fields,
            hits: Vec::new(),
            save: None,
        }
    }

    fn submit(&self) -> Action {
        let name = self.fields[0].buf().trim();
        let model = self.fields[1].buf().trim();
        if name.is_empty() || model.is_empty() || self.save.is_none() {
            return Action::None;
        }
        Action::SaveHostAlias(Box::new(SaveHostAlias {
            host: self.source.host.clone(),
            read: self.source.request.clone(),
            edit: EditHostModelDefinitionsRequest {
                scope: self.source.scope.clone(),
                revision: self.source.revision.clone(),
                change: ModelDefinitionChange::SaveAlias {
                    original: self.source.original.clone(),
                    name: name.into(),
                    model: model.into(),
                },
            },
        }))
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        match key {
            KeyAction::Save => return self.submit(),
            KeyAction::Submit if self.selected == 1 => return self.submit(),
            KeyAction::Submit | KeyAction::Tab | KeyAction::BackTab => self.selected ^= 1,
            _ => {
                self.fields[self.selected].handle_key(&key);
            }
        }
        Action::None
    }

    pub fn paste(&mut self, text: &str) {
        self.fields[self.selected].paste_single_line(text);
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Action {
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return Action::None;
        }
        let point = (event.column, event.row).into();
        if let Some((index, hit)) = self
            .hits
            .iter()
            .enumerate()
            .find(|(_, hit)| hit.record.contains(point))
        {
            self.selected = index;
            if hit.value.contains(point) {
                self.fields[index].set_cursor_by_display(
                    0,
                    event
                        .column
                        .saturating_sub(hit.value.x)
                        .saturating_add(u16::try_from(hit.offset).unwrap_or(u16::MAX)),
                );
            }
        }
        if self.save.is_some_and(|button| button.contains(point)) {
            return self.submit();
        }
        Action::None
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, pending: bool, error: Option<&str>) {
        self.hits.clear();
        self.save = None;
        if area.width < 32 || area.height < 15 {
            return;
        }
        let width = area.width.saturating_sub(4).min(78);
        let area = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + 2,
            width,
            area.height.saturating_sub(4).min(19),
        );
        frame.render_widget(
            Paragraph::new(format!("{} · Model alias", self.source.host.label())),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let layout = FormLayout::with_actions(
            Rect::new(area.x, area.y + 2, area.width, area.height - 2),
            2,
            self.selected,
            1,
        );
        let theme = crate::theme::theme();
        for (index, rect) in layout.fields {
            self.hits.push(settings_form::render_field(
                frame,
                rect,
                &Field {
                    label: ["Alias", "Model"][index],
                    value: self.fields[index].buf(),
                    placeholder: "",
                    focused: self.selected == index && !pending,
                    hovered: false,
                    cursor: Some(self.fields[index].cursor_display_col()),
                    selector: false,
                    locked: pending,
                },
                &theme,
            ));
        }
        self.save = layout.actions.first().copied();
        if let Some(rect) = self.save {
            settings_form::render_action(
                frame,
                rect,
                &settings_form::Action {
                    label: if pending { "Saving…" } else { "Save" },
                    shortcut: "Ctrl+S",
                    disabled: pending,
                    ..Default::default()
                },
                &theme,
            );
        }
        if let Some(error) = error {
            frame.render_widget(
                Paragraph::new(error).wrap(ratatui::widgets::Wrap { trim: false }),
                layout.info,
            );
        }
        frame.render_widget(
            Paragraph::new("Tab focus · Ctrl+S save · Esc back"),
            layout.help,
        );
    }
}
