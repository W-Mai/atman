//! One `[media.*]` section as a form. The fields, their help and their defaults come from the
//! host, so the page cannot write a key the host's parser does not know. Layout and event
//! handling follow `mcp.rs`.
use std::collections::BTreeMap;

use atman_proto::{
    hosts::ReadHostSettingsRequest,
    media_settings::{
        EditHostMediaRequest, MediaChange, MediaFieldType, MediaKind, MediaSectionView, MediaValue,
    },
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

#[derive(Clone)]
pub struct HostMediaSelection {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub scope: String,
    pub revision: String,
    pub section: MediaSectionView,
    pub providers: Vec<String>,
    /// The documentation's example for video, to start an empty section from.
    pub example: BTreeMap<String, MediaValue>,
}

#[derive(Clone)]
pub struct SaveHostMedia {
    pub host: SettingsHost,
    pub read: ReadHostSettingsRequest,
    pub edit: EditHostMediaRequest,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Save,
    Example,
    Remove,
    ClearKey,
}

pub(in crate::flow_hub) struct MediaEditor {
    source: HostMediaSelection,
    fields: Vec<InputEditor>,
    selected: usize,
    hits: Vec<(usize, FieldHit)>,
    buttons: Vec<Rect>,
    confirming: bool,
    clear_key: bool,
    error: Option<String>,
    /// A save or removal is in flight, as of the last frame. Another one would carry the same
    /// revision and be refused as stale.
    pending: bool,
}

fn show(value: Option<&MediaValue>) -> String {
    match value {
        None => String::new(),
        Some(MediaValue::Number(number)) => number.to_string(),
        Some(MediaValue::Text(text)) => text.clone(),
        Some(MediaValue::List(items)) => items.join(", "),
    }
}

pub(in crate::flow_hub) fn title(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "Image",
        MediaKind::Audio => "Audio",
        MediaKind::Video => "Video",
    }
}

impl MediaEditor {
    pub fn new(source: HostMediaSelection) -> Self {
        let fields = source
            .section
            .fields
            .iter()
            .map(|field| {
                let mut editor = InputEditor::default();
                editor.replace_with(&show(source.section.values.get(&field.key)));
                editor
            })
            .collect();
        Self {
            source,
            fields,
            selected: 0,
            hits: vec![],
            buttons: vec![],
            confirming: false,
            clear_key: false,
            error: None,
            pending: false,
        }
    }

    fn button_kinds(&self) -> Vec<Button> {
        let section = &self.source.section;
        let mut kinds = vec![Button::Save];
        if section.kind == MediaKind::Video
            && !section.configured
            && !self.source.example.is_empty()
        {
            kinds.push(Button::Example);
        }
        if section.configured {
            kinds.push(Button::Remove);
        }
        if section.has_api_key {
            kinds.push(Button::ClearKey);
        }
        kinds
    }

    fn command(&self, change: MediaChange) -> Action {
        Action::SaveHostMedia(Box::new(SaveHostMedia {
            host: self.source.host.clone(),
            read: self.source.read.clone(),
            edit: EditHostMediaRequest {
                scope: self.source.scope.clone(),
                revision: self.source.revision.clone(),
                change,
            },
        }))
    }

    fn prepare(&self) -> Result<MediaChange, String> {
        let mut values = BTreeMap::new();
        for (field, editor) in self.source.section.fields.iter().zip(&self.fields) {
            let text = editor.buf().trim();
            if text.is_empty() {
                if field.required {
                    return Err(format!("Enter {}", field.label.to_lowercase()));
                }
                continue;
            }
            let value = match field.field_type {
                MediaFieldType::Number => MediaValue::Number(
                    text.parse()
                        .map_err(|_| format!("{} must be a whole number", field.label))?,
                ),
                MediaFieldType::List => MediaValue::List(
                    text.split(',')
                        .map(str::trim)
                        .filter(|item| !item.is_empty())
                        .map(str::to_owned)
                        .collect(),
                ),
                MediaFieldType::Text | MediaFieldType::Choice => MediaValue::Text(text.to_owned()),
            };
            values.insert(field.key.clone(), value);
        }
        Ok(MediaChange::Save {
            kind: self.source.section.kind,
            values,
            clear_api_key: self.clear_key,
        })
    }

    fn activate(&mut self, button: usize) -> Action {
        if self.pending || self.buttons.get(button).is_none_or(|rect| rect.is_empty()) {
            return Action::None;
        }
        let Some(kind) = self.button_kinds().get(button).copied() else {
            return Action::None;
        };
        self.error = None;
        match kind {
            Button::Save => match self.prepare() {
                Ok(change) => self.command(change),
                Err(error) => {
                    self.error = Some(error);
                    Action::None
                }
            },
            Button::Example => {
                for (field, editor) in self.source.section.fields.iter().zip(&mut self.fields) {
                    editor.replace_with(&show(self.source.example.get(&field.key)));
                }
                self.selected = 0;
                Action::None
            }
            Button::Remove if !self.confirming => {
                self.confirming = true;
                Action::None
            }
            Button::Remove => self.command(MediaChange::Remove {
                kind: self.source.section.kind,
            }),
            Button::ClearKey => {
                self.clear_key = !self.clear_key;
                self.confirming = false;
                Action::None
            }
        }
    }

    /// Step a choice field through "default" (empty) and its choices.
    fn cycle(&mut self, index: usize, forward: bool) {
        let Some(field) = self.source.section.fields.get(index) else {
            return;
        };
        if field.field_type != MediaFieldType::Choice {
            return;
        }
        let options: Vec<&str> = std::iter::once("")
            .chain(field.choices.iter().map(String::as_str))
            .collect();
        let at = options
            .iter()
            .position(|option| *option == self.fields[index].buf())
            .unwrap_or(0);
        let next = if forward {
            (at + 1) % options.len()
        } else {
            (at + options.len() - 1) % options.len()
        };
        self.fields[index].replace_with(options[next]);
    }

    fn is_choice(&self, index: usize) -> bool {
        self.source
            .section
            .fields
            .get(index)
            .is_some_and(|field| field.field_type == MediaFieldType::Choice)
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        let total = self.fields.len() + self.button_kinds().len();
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
            KeyAction::CursorLeft | KeyAction::CursorRight if self.is_choice(self.selected) => {
                self.cycle(self.selected, key == KeyAction::CursorRight);
                self.confirming = false;
                self.error = None;
            }
            _ if self.is_choice(self.selected) => {}
            _ => {
                if let Some(field) = self.fields.get_mut(self.selected) {
                    field.handle_key(&key);
                    self.confirming = false;
                    self.error = None;
                }
            }
        }
        Action::None
    }

    pub fn paste(&mut self, text: &str) {
        if self.is_choice(self.selected) {
            return;
        }
        if let Some(field) = self.fields.get_mut(self.selected) {
            field.paste_single_line(text);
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
            let (index, hit) = (*index, *hit);
            self.selected = index;
            self.confirming = false;
            if let Some((left, right)) = hit.arrows
                && (left.contains(point) || right.contains(point))
            {
                self.cycle(index, right.contains(point));
            } else if hit.value.contains(point) && !self.is_choice(index) {
                let column = usize::from(event.column.saturating_sub(hit.value.x))
                    .saturating_add(hit.offset);
                self.fields[index]
                    .set_cursor_by_display(0, u16::try_from(column).unwrap_or(u16::MAX));
            } else if hit.value.contains(point) {
                self.cycle(index, true);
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

    fn help(&self) -> String {
        let Some(field) = self.source.section.fields.get(self.selected) else {
            return match self.button_kinds().get(self.selected - self.fields.len()) {
                Some(Button::Example) => {
                    "Fills every field with the example of docs/media-generation.md. Nothing is saved until you save.".into()
                }
                Some(Button::Remove) => {
                    "Removes this section from config.toml, with a key stored in it. The tool is no longer offered.".into()
                }
                Some(Button::ClearKey) => {
                    "Removes the plain api_key stored in this section when you save. Its value is never shown.".into()
                }
                _ => "Saving checks the section. A missing key variable is reported after the save, not refused. Applies to new Sessions. Open Sessions keep their tools.".into(),
            };
        };
        let mut help = format!("{} · {}", field.group, field.help);
        if let Some(default) = &field.default {
            help.push_str(&format!(" Default: {default}."));
        }
        if field.key == "provider" {
            help.push_str(&if self.source.providers.is_empty() {
                " No OpenAI-compatible provider is configured.".to_owned()
            } else {
                format!(" Configured: {}.", self.source.providers.join(", "))
            });
        }
        help
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, pending: bool, error: Option<&str>) {
        self.hits.clear();
        self.buttons.clear();
        self.pending = pending;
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
        let section = &self.source.section;
        frame.render_widget(
            Paragraph::new(format!(
                "{} · Media · {}{}",
                self.source.host.label(),
                title(section.kind),
                if section.configured {
                    ""
                } else {
                    " (not set up)"
                }
            )),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let kinds = self.button_kinds();
        let layout = FormLayout::with_actions(
            Rect::new(area.x, area.y + 2, area.width, area.height - 2),
            self.fields.len(),
            self.selected.min(self.fields.len() - 1),
            kinds.len(),
        );
        let theme = crate::theme::theme();
        for (index, rect) in layout.fields {
            let spec = &section.fields[index];
            let field = &self.fields[index];
            let placeholder = match (&spec.default, spec.field_type) {
                (Some(default), _) => format!("default {default}"),
                (None, MediaFieldType::List) => "comma separated".to_owned(),
                (None, _) if spec.required => "required".to_owned(),
                _ => String::new(),
            };
            self.hits.push((
                index,
                settings_form::render_field(
                    frame,
                    rect,
                    &Field {
                        label: &spec.label,
                        value: field.buf(),
                        placeholder: &placeholder,
                        focused: self.selected == index && !pending,
                        hovered: false,
                        cursor: Some(field.cursor_display_col()),
                        selector: spec.field_type == MediaFieldType::Choice,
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
                    label: match kinds[index] {
                        Button::Save if pending => "Saving…",
                        Button::Save => "Save",
                        Button::Example => "Add from example",
                        Button::Remove if self.confirming => "Confirm remove",
                        Button::Remove => "Remove",
                        Button::ClearKey if self.clear_key => "Clear on save",
                        Button::ClearKey => "Clear stored key",
                    },
                    shortcut: if kinds[index] == Button::Save {
                        "Ctrl+S"
                    } else {
                        ""
                    },
                    focused: self.selected == self.fields.len() + index,
                    disabled: pending,
                    ..Default::default()
                },
                &theme,
            );
        }
        self.buttons = layout.actions;
        let help = self.help();
        let hint = self.error.as_deref().or(error).unwrap_or(&help);
        frame.render_widget(Paragraph::new(hint).wrap(Wrap { trim: false }), layout.info);
        frame.render_widget(
            Paragraph::new(if section.has_api_key {
                "Tab focus · ←→ choose · Ctrl+S save · Esc back · A stored key is kept"
            } else {
                "Tab focus · ←→ choose · Ctrl+S save · Esc back"
            }),
            layout.help,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_proto::media_settings::MediaField;

    fn field(key: &str, label: &str, field_type: MediaFieldType, required: bool) -> MediaField {
        MediaField {
            key: key.into(),
            label: label.into(),
            group: "Group".into(),
            field_type,
            choices: if field_type == MediaFieldType::Choice {
                vec!["mp3".into(), "wav".into()]
            } else {
                vec![]
            },
            required,
            default: None,
            help: "Help text.".into(),
        }
    }

    fn selection(configured: bool, has_api_key: bool) -> HostMediaSelection {
        HostMediaSelection {
            host: SettingsHost::Local,
            read: ReadHostSettingsRequest {
                section: atman_proto::hosts::HostSettingsSection::Media,
                query: String::new(),
                offset: 0,
            },
            scope: "s".repeat(64),
            revision: "r".repeat(64),
            section: MediaSectionView {
                kind: MediaKind::Video,
                fields: vec![
                    field("model", "Model", MediaFieldType::Text, true),
                    field("format", "Format", MediaFieldType::Choice, false),
                    field("done_values", "Done values", MediaFieldType::List, false),
                    field(
                        "poll_interval_ms",
                        "Poll interval",
                        MediaFieldType::Number,
                        false,
                    ),
                ],
                configured,
                values: BTreeMap::new(),
                has_api_key,
            },
            providers: vec![],
            example: BTreeMap::from([
                ("model".into(), MediaValue::Text("video-model".into())),
                (
                    "done_values".into(),
                    MediaValue::List(vec!["completed".into(), "done".into()]),
                ),
                ("poll_interval_ms".into(), MediaValue::Number(5000)),
            ]),
        }
    }

    fn draw(editor: &mut MediaEditor) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        terminal
            .draw(|frame| editor.render(frame, frame.area(), false, None))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn type_text(editor: &mut MediaEditor, text: &str) {
        editor.paste(text);
    }

    #[test]
    fn settings_list_media_generation_and_open_one_editor_per_kind() {
        use super::super::SettingsPage;
        use atman_proto::{
            hosts::{HostSettingsPage, HostSettingsSection},
            media_settings::MediaCatalog,
        };
        let sections = SettingsPage::Sections {
            host: SettingsHost::Local,
        };
        assert_eq!(sections.total(), 5);
        assert!(
            sections
                .rows()
                .iter()
                .any(|row| row.title == "Media generation")
        );
        let mut configured = selection(true, false).section;
        configured.kind = MediaKind::Image;
        configured.values = BTreeMap::from([
            ("model".into(), MediaValue::Text("img".into())),
            ("provider".into(), MediaValue::Text("gateway".into())),
        ]);
        let mut unset = selection(false, false).section;
        unset.kind = MediaKind::Audio;
        let page = SettingsPage::Catalog {
            host: SettingsHost::Local,
            request: ReadHostSettingsRequest {
                section: HostSettingsSection::Media,
                query: String::new(),
                offset: 0,
            },
            page: HostSettingsPage::Media {
                catalog: MediaCatalog {
                    scope: "s".repeat(64),
                    revision: "r".repeat(64),
                    problems: vec![],
                    providers: vec!["gateway".into()],
                    sections: vec![configured, unset],
                    video_example: BTreeMap::new(),
                },
            },
        };
        let rows = page.rows();
        assert_eq!(page.total(), 2);
        assert_eq!(rows[0].title, "Image");
        assert_eq!(rows[0].detail, "img · gateway");
        assert_eq!(rows[1].title, "Audio");
        assert_eq!(rows[1].detail, "Not set up");
        assert!(
            rows.iter()
                .all(|row| matches!(row.action, Action::EditHostMedia(_)))
        );
        assert!(page.next().is_none());
    }

    #[test]
    fn problems_and_save_warnings_show_as_notice_rows_after_the_sections() {
        use super::super::SettingsPage;
        use atman_proto::{
            hosts::{HostSettingsPage, HostSettingsSection},
            media_settings::MediaCatalog,
        };
        let page = SettingsPage::Catalog {
            host: SettingsHost::Local,
            request: ReadHostSettingsRequest {
                section: HostSettingsSection::Media,
                query: String::new(),
                offset: 0,
            },
            page: HostSettingsPage::Media {
                catalog: MediaCatalog {
                    scope: "s".repeat(64),
                    revision: "r".repeat(64),
                    problems: vec!["first".into(), "second".into()],
                    providers: vec![],
                    sections: vec![selection(false, false).section],
                    video_example: BTreeMap::new(),
                },
            },
        };
        let rows = page.rows();
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows[0].action, Action::EditHostMedia(_)));
        assert_eq!(
            (rows[1].title.as_str(), rows[1].detail.as_str()),
            ("Notice", "first")
        );
        assert_eq!(
            (rows[2].title.as_str(), rows[2].detail.as_str()),
            ("Notice 2", "second")
        );
        assert!(
            rows[1..]
                .iter()
                .all(|row| matches!(row.action, Action::None))
        );
    }

    #[test]
    fn a_second_save_while_one_is_in_flight_is_ignored() {
        let mut editor = MediaEditor::new(selection(true, false));
        type_text(&mut editor, "m");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        let mut frame = |editor: &mut MediaEditor, pending| {
            terminal
                .draw(|frame| editor.render(frame, frame.area(), pending, None))
                .unwrap();
        };
        frame(&mut editor, false);
        assert!(matches!(
            editor.key(KeyAction::Save),
            Action::SaveHostMedia(_)
        ));
        // The page shows "Saving…" now: Ctrl+S and a click on Save send nothing.
        frame(&mut editor, true);
        assert!(matches!(editor.key(KeyAction::Save), Action::None));
        assert!(matches!(editor.activate(0), Action::None));
        // After a refusal the editor is free again.
        frame(&mut editor, false);
        assert!(matches!(
            editor.key(KeyAction::Save),
            Action::SaveHostMedia(_)
        ));
    }

    #[test]
    fn the_remove_help_says_that_a_stored_key_goes_with_the_section() {
        let mut editor = MediaEditor::new(selection(true, true));
        // Buttons: Save, Remove, Clear stored key.
        editor.selected = editor.fields.len() + 1;
        assert!(
            editor.help().contains("with a key stored in it"),
            "{}",
            editor.help()
        );
    }

    #[test]
    fn the_save_help_says_when_a_saved_section_takes_effect() {
        let mut editor = MediaEditor::new(selection(false, false));
        editor.selected = editor.fields.len();
        let help = editor.help();
        assert!(
            help.contains("new Sessions") && help.contains("Open Sessions keep"),
            "{help}"
        );
    }

    #[test]
    fn the_page_shows_the_host_fields_the_example_button_and_the_help() {
        let mut editor = MediaEditor::new(selection(false, false));
        let screen = draw(&mut editor);
        for expected in [
            "Media · Video (not set up)",
            "Model",
            "Format",
            "Done values",
            "Add from example",
            "Save",
            "Group · Help text.",
        ] {
            assert!(screen.contains(expected), "{expected}\n{screen}");
        }
        assert!(!screen.contains("Remove"));
    }

    #[test]
    fn example_fills_the_fields_and_save_sends_typed_values() {
        let mut editor = MediaEditor::new(selection(false, false));
        draw(&mut editor);
        // The model is required: an empty form is refused here, not sent.
        assert!(matches!(editor.key(KeyAction::Save), Action::None));
        assert_eq!(editor.error.as_deref(), Some("Enter model"));
        editor.activate(1);
        let Action::SaveHostMedia(save) = editor.key(KeyAction::Save) else {
            panic!("save was not sent");
        };
        let MediaChange::Save {
            kind,
            values,
            clear_api_key,
        } = save.edit.change
        else {
            panic!("not a save");
        };
        assert_eq!(kind, MediaKind::Video);
        assert!(!clear_api_key);
        assert_eq!(values["model"], MediaValue::Text("video-model".into()));
        assert_eq!(
            values["done_values"],
            MediaValue::List(vec!["completed".into(), "done".into()])
        );
        assert_eq!(values["poll_interval_ms"], MediaValue::Number(5000));
        assert!(!values.contains_key("format"));
        assert_eq!(save.edit.scope, "s".repeat(64));
    }

    #[test]
    fn a_number_that_is_not_a_number_keeps_the_draft_and_says_why() {
        let mut editor = MediaEditor::new(selection(true, false));
        draw(&mut editor);
        type_text(&mut editor, "m");
        editor.selected = 3;
        type_text(&mut editor, "soon");
        assert!(matches!(editor.key(KeyAction::Save), Action::None));
        assert_eq!(
            editor.error.as_deref(),
            Some("Poll interval must be a whole number")
        );
        assert_eq!(editor.fields[3].buf(), "soon");
    }

    #[test]
    fn a_choice_cycles_through_default_and_its_values_and_ignores_typing() {
        let mut editor = MediaEditor::new(selection(true, false));
        editor.selected = 1;
        editor.key(KeyAction::CursorRight);
        assert_eq!(editor.fields[1].buf(), "mp3");
        editor.key(KeyAction::CursorRight);
        editor.key(KeyAction::CursorRight);
        assert_eq!(editor.fields[1].buf(), "");
        editor.key(KeyAction::CursorLeft);
        assert_eq!(editor.fields[1].buf(), "wav");
        type_text(&mut editor, "ogg");
        assert_eq!(editor.fields[1].buf(), "wav");
    }

    #[test]
    fn remove_needs_a_second_press_and_the_key_is_cleared_only_when_asked() {
        let mut editor = MediaEditor::new(selection(true, true));
        draw(&mut editor);
        // Buttons: Save, Remove, Clear stored key.
        assert!(matches!(editor.activate(1), Action::None));
        assert!(matches!(
            editor.activate(1),
            Action::SaveHostMedia(save) if matches!(save.edit.change, MediaChange::Remove { kind: MediaKind::Video })
        ));
        editor.activate(2);
        type_text(&mut editor, "m");
        editor.selected = 0;
        type_text(&mut editor, "x");
        let Action::SaveHostMedia(save) = editor.activate(0) else {
            panic!("save was not sent");
        };
        assert!(matches!(
            save.edit.change,
            MediaChange::Save {
                clear_api_key: true,
                ..
            }
        ));
    }
}
