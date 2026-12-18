//! Focused-view next-turn prompt suggestion state and eligibility.

use atman_rt::{InstanceActivity, InstanceState};
use atman_runtime::{
    flow_store::{
        FlowRef,
        position::{FlowPosition, TransientPosition},
    },
    memory::goal::GoalStatus,
    prompt_suggestion::FreshnessKey,
};
use tokio_util::sync::CancellationToken;

use crate::{
    ControlSender, TuiControl,
    app::{AppState, OutputItem},
    control::{ControlTicket, ViewAddress},
    input::InputEditor,
    quick_ask::Phase as QuickAskPhase,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PromptSuggestionKey {
    pub(crate) flow: FlowRef,
    pub(crate) freshness: FreshnessKey,
}

struct PendingPromptSuggestion {
    key: PromptSuggestionKey,
    ticket: Option<ControlTicket>,
    cancellation: CancellationToken,
}

impl Drop for PendingPromptSuggestion {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[derive(Default)]
pub(crate) struct PromptSuggestionState {
    cached_key: Option<PromptSuggestionKey>,
    cached_text: Option<String>,
    dismissed_key: Option<PromptSuggestionKey>,
    pending: Option<PendingPromptSuggestion>,
}

impl AppState {
    fn has_completed_exchange(&self) -> bool {
        let mut saw_user = false;
        for item in self.items.iter() {
            match item {
                OutputItem::UserTurn { .. } | OutputItem::Interjection { .. } => {
                    saw_user = true;
                }
                OutputItem::AssistantMd {
                    md,
                    streaming: false,
                    ..
                } if saw_user && !md.trim().is_empty() => {
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    pub(crate) fn remote_prompt_suggestion_setting(&self) -> Option<bool> {
        self.items
            .remote
            .prompt_suggestion
            .or_else(|| {
                self.items
                    .remote
                    .composer
                    .as_ref()
                    .and_then(|composer| composer.prompt_suggestion)
            })
            .or_else(|| {
                self.question
                    .as_ref()
                    .and_then(|ask| ask.remote_prompt_suggestion)
            })
    }

    pub(crate) fn prompt_suggestion_enabled(&self) -> bool {
        if self.active_host_alias().is_some() || self.settings.is_remote() {
            return self.remote_prompt_suggestion_setting().unwrap_or(true);
        }
        if self.settings.config().is_ok() {
            self.settings.render_preferences().prompt_suggestion
        } else {
            self.render_preferences().prompt_suggestion
        }
    }

    pub(crate) fn eligible_prompt_suggestion_key(
        &self,
        editor: &InputEditor,
        composer_focused: bool,
    ) -> Option<PromptSuggestionKey> {
        if !composer_focused || !self.prompt_suggestion_enabled() {
            return None;
        }
        if !editor.buf().is_empty()
            || !editor.pending_images().is_empty()
            || editor.has_preparing_images()
            || self.pending_quote.is_some()
        {
            return None;
        }
        if self.conversation_closed
            || self.items.is_archive()
            || self.pending_submission.is_some()
            || self.flow_loading.is_some()
            || self.navigation_loading.is_some()
            || self.streaming
            || self.has_running_workflow()
            || self.pending_below_rows() > 0
            || !self.pending_permissions.is_empty()
            || !self.queued_submissions.is_empty()
        {
            return None;
        }
        if self
            .goal_record()
            .is_some_and(|goal| goal.status == GoalStatus::Active)
        {
            return None;
        }
        if !self.has_completed_exchange() {
            return None;
        }

        if let Some(ask) = &self.question {
            if ask.pending().is_some() || ask.retention_pending() || ask.retrying() {
                return None;
            }
            match ask.phase() {
                QuickAskPhase::Draft => return None,
                QuickAskPhase::Transient(flow) => {
                    if ask.remote_host.is_some() {
                        let pos = ask.remote_position()?;
                        let cursor = FlowPosition::Transient {
                            transient: TransientPosition {
                                host_generation: pos.host_generation,
                                flow_id: pos.flow_id,
                                sequence: pos.sequence,
                                digest: pos.digest,
                            },
                        };
                        return Some(PromptSuggestionKey {
                            flow,
                            freshness: FreshnessKey::Transient(cursor),
                        });
                    }
                    let snapshot = self.items.snapshot()?;
                    if !matches!(
                        snapshot.status.execution.state(),
                        InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle)
                    ) || !snapshot.pending.is_empty()
                    {
                        return None;
                    }
                    return Some(PromptSuggestionKey {
                        flow: snapshot.status.execution.address().clone(),
                        freshness: FreshnessKey::Transient(snapshot.status.cursor.clone()),
                    });
                }
                QuickAskPhase::Kept(_) => {}
            }
        }

        if let Some(snapshot) = self.items.snapshot() {
            if !matches!(
                snapshot.status.execution.state(),
                InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle)
            ) || !snapshot.pending.is_empty()
            {
                return None;
            }
            let head = snapshot.status.history_head.clone()?;
            return Some(PromptSuggestionKey {
                flow: snapshot.status.execution.address().clone(),
                freshness: FreshnessKey::Durable(head),
            });
        }

        if let (Some(ViewAddress::Remote { flow, .. }), Some(head)) =
            (&self.items.remote.address, &self.items.remote.head)
        {
            return Some(PromptSuggestionKey {
                flow: flow.clone(),
                freshness: FreshnessKey::Durable(head.clone()),
            });
        }

        None
    }

    pub(crate) fn sync_prompt_suggestion(
        &mut self,
        editor: &InputEditor,
        composer_focused: bool,
        control_tx: Option<&ControlSender>,
    ) {
        self.composer_focused = composer_focused;
        let Some(key) = self.eligible_prompt_suggestion_key(editor, composer_focused) else {
            self.prompt_suggestion.pending = None;
            return;
        };
        if self.prompt_suggestion.dismissed_key.as_ref() == Some(&key)
            || self.prompt_suggestion.cached_key.as_ref() == Some(&key)
        {
            if self
                .prompt_suggestion
                .pending
                .as_ref()
                .is_some_and(|pending| pending.key != key)
            {
                self.prompt_suggestion.pending = None;
            }
            return;
        }
        if self
            .prompt_suggestion
            .pending
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            return;
        }
        self.prompt_suggestion.pending = None;
        let Some(tx) = control_tx else {
            return;
        };
        let cancellation = CancellationToken::new();
        if let Ok(ticket) = tx.send_tracked(TuiControl::RequestPromptSuggestion {
            freshness: key.freshness.clone(),
            cancellation: cancellation.clone(),
        }) {
            self.prompt_suggestion.pending = Some(PendingPromptSuggestion {
                key,
                ticket,
                cancellation,
            });
        }
    }

    pub(crate) fn apply_prompt_suggestion(
        &mut self,
        ticket: Option<&ControlTicket>,
        freshness: FreshnessKey,
        suggestion: Option<String>,
    ) {
        let matches = self.prompt_suggestion.pending.as_ref().is_some_and(|p| {
            p.key.freshness == freshness && (ticket.is_none() || p.ticket.as_ref() == ticket)
        });
        if !matches {
            return;
        }
        let Some(pending) = self.prompt_suggestion.pending.take() else {
            return;
        };
        self.prompt_suggestion.cached_key = Some(pending.key.clone());
        self.prompt_suggestion.cached_text = suggestion.filter(|text| !text.trim().is_empty());
        self.mark_visual_dirty();
    }

    pub(crate) fn visible_prompt_suggestion(&self, editor: &InputEditor) -> Option<&str> {
        let key = self.eligible_prompt_suggestion_key(editor, self.composer_focused)?;
        if self.prompt_suggestion.dismissed_key.as_ref() == Some(&key) {
            return None;
        }
        if self.prompt_suggestion.cached_key.as_ref() != Some(&key) {
            return None;
        }
        self.prompt_suggestion
            .cached_text
            .as_deref()
            .filter(|text| !text.is_empty())
    }

    pub(crate) fn accept_prompt_suggestion(&self, editor: &InputEditor) -> Option<String> {
        self.visible_prompt_suggestion(editor).map(str::to_owned)
    }

    pub(crate) fn dismiss_prompt_suggestion(&mut self, editor: &InputEditor) -> bool {
        let Some(key) = self.eligible_prompt_suggestion_key(editor, self.composer_focused) else {
            return false;
        };
        if self.prompt_suggestion.dismissed_key.as_ref() == Some(&key) {
            return false;
        }
        if self.prompt_suggestion.cached_key.as_ref() != Some(&key)
            || self
                .prompt_suggestion
                .cached_text
                .as_deref()
                .is_none_or(str::is_empty)
        {
            return false;
        }
        self.prompt_suggestion.dismissed_key = Some(key);
        self.prompt_suggestion.pending = None;
        self.mark_visual_dirty();
        true
    }

    pub(crate) fn cancel_prompt_suggestion(&mut self) {
        self.composer_focused = false;
        self.prompt_suggestion.pending = None;
    }

    pub(crate) fn clear_prompt_suggestion(&mut self) {
        self.prompt_suggestion = Default::default();
    }

    #[cfg(test)]
    pub(crate) fn install_prompt_suggestion_for_test(
        &mut self,
        key: PromptSuggestionKey,
        suggestion: &str,
    ) {
        self.prompt_suggestion.cached_key = Some(key);
        self.prompt_suggestion.cached_text = Some(suggestion.to_owned());
        self.prompt_suggestion.dismissed_key = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        UiState,
        app::OutputItem,
        control::RemoteHost,
        input::InputEditor,
        keys::KeyAction,
        render::{ComposerLayout, render_composer},
    };
    use atman_runtime::flow_store::branches::HistoryHead;
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};
    use uuid::Uuid;

    fn remote_idle_state() -> (UiState, PromptSuggestionKey) {
        let mut ui = UiState::new(AppState::default());
        let flow = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
        };
        let head = HistoryHead::initial(&flow, Uuid::now_v7());
        ui.app.items.remote.address = Some(ViewAddress::Remote {
            host: RemoteHost {
                alias: "remote".into(),
                profile: Uuid::now_v7(),
            },
            flow: flow.clone(),
        });
        ui.app.items.remote.head = Some(head.clone());
        ui.app.items.replace(vec![
            OutputItem::UserTurn {
                text: "把 config 改好了".into(),
                presentation: None,
                images: Vec::new(),
            },
            OutputItem::AssistantMd {
                md: "已改完。".into(),
                streaming: false,
                retried: false,
            },
        ]);
        let key = PromptSuggestionKey {
            flow,
            freshness: FreshnessKey::Durable(head),
        };
        (ui, key)
    }

    #[test]
    fn right_arrow_accepts_ghost_tab_does_not_and_escape_dismisses() {
        let (mut ui, key) = remote_idle_state();
        let mut editor = InputEditor::default();
        let (tx, mut rx) = ControlSender::channel();

        // Unfocused view must neither request nor expose ghost text.
        ui.app.sync_prompt_suggestion(&editor, false, Some(&tx));
        assert!(rx.try_recv().is_err());
        assert_eq!(ui.app.visible_prompt_suggestion(&editor), None);

        // Focused idle view dispatches one non-durable prompt suggestion request.
        ui.app.sync_prompt_suggestion(&editor, true, Some(&tx));
        let received = rx
            .try_recv()
            .expect("focused view should request suggestion");
        let TuiControl::RequestPromptSuggestion {
            freshness,
            cancellation,
        } = received
        else {
            panic!("expected RequestPromptSuggestion");
        };
        assert_eq!(freshness, key.freshness);
        assert!(!cancellation.is_cancelled());

        // Losing focus cancels the in-flight request immediately.
        ui.app.cancel_prompt_suggestion();
        assert!(cancellation.is_cancelled());

        // Install a suggestion on the focused view.
        ui.app.composer_focused = true;
        ui.app
            .install_prompt_suggestion_for_test(key, "跑一下测试看下");
        assert_eq!(
            ui.app.visible_prompt_suggestion(&editor),
            Some("跑一下测试看下")
        );

        // Tab must NEVER accept the ghost text (leaves editor empty).
        let mut interrupt = None;
        crate::key_handler::handle_key(
            KeyAction::Tab,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            Some(&tx),
        );
        assert!(editor.buf().is_empty(), "Tab must not accept ghost prompt");

        // Escape dismisses visible ghost text without emitting CancelFlow.
        crate::key_handler::handle_key(
            KeyAction::Escape,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            Some(&tx),
        );
        assert_eq!(ui.app.visible_prompt_suggestion(&editor), None);
        assert!(rx.try_recv().is_err());

        // Re-install and accept with Right Arrow.
        ui.app.prompt_suggestion.dismissed_key = None;
        crate::key_handler::handle_key(
            KeyAction::CursorRight,
            &mut ui,
            &mut editor,
            &mut interrupt,
            None,
            Some(&tx),
        );
        assert_eq!(editor.buf(), "跑一下测试看下");
        assert_eq!(ui.app.visible_prompt_suggestion(&editor), None);
    }

    #[test]
    fn ghost_text_renders_in_focused_composer_without_changing_height() {
        let (mut ui, key) = remote_idle_state();
        let editor = InputEditor::default();
        let area = Rect::new(0, 0, 80, 10);

        let before = ComposerLayout::bottom(&ui, &editor, area);
        ui.app.composer_focused = true;
        ui.app
            .install_prompt_suggestion_for_test(key, "run cargo test next");
        let after = ComposerLayout::bottom(&ui, &editor, area);
        assert_eq!(before.input_rect, after.input_rect);

        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let editing = crate::layout::input_editor_rect(after.input_rect);
        for theme in crate::theme::Theme::test_modes() {
            theme.with(|| {
                terminal
                    .draw(|frame| render_composer(frame, &mut ui, &editor, &after))
                    .unwrap();
                let buffer = terminal.backend().buffer();
                let row: String = (editing.x..editing.right())
                    .map(|x| buffer[(x, editing.y)].symbol())
                    .collect();
                assert!(
                    row.contains("run cargo test next") && row.contains("→"),
                    "focused empty composer should render ghost prompt, got: {row:?}"
                );
                let first_cell = &buffer[(editing.x, editing.y)];
                assert_eq!(first_cell.fg, theme.work_meta_fg.into());
                assert!(!first_cell.modifier.contains(ratatui::style::Modifier::DIM));

                let arrow_x = (editing.x..editing.right())
                    .find(|&x| buffer[(x, editing.y)].symbol() == "→")
                    .expect("expected trailing arrow cell");
                let expected_hint_fg = match theme.mode {
                    crate::theme::ThemeMode::Dark => theme.work_boundary_fg.into(),
                    crate::theme::ThemeMode::Light => theme.meta_fg.into(),
                };
                assert_eq!(buffer[(arrow_x, editing.y)].fg, expected_hint_fg);
                assert!(
                    !buffer[(arrow_x, editing.y)]
                        .modifier
                        .contains(ratatui::style::Modifier::DIM)
                );
            });
        }

        // Unfocused composer must render blank editing cells.
        ui.app.composer_focused = false;
        terminal
            .draw(|frame| render_composer(frame, &mut ui, &editor, &after))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row: String = (editing.x..editing.right())
            .map(|x| buffer[(x, editing.y)].symbol())
            .collect();
        assert!(
            row.trim().is_empty(),
            "unfocused composer must not render ghost prompt, got: {row:?}"
        );
    }

    #[tokio::test]
    async fn remote_view_prompt_suggestion_ignores_local_disabled_setting_and_tracks_remote_state()
    {
        let (mut ui, key) = remote_idle_state();
        let editor = InputEditor::default();

        // Local presentation_settings has prompt_suggestion = false, but the view is attached to a
        // remote host whose setting is unknown (defaults to true) or enabled.
        let local_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            local_dir.path().join("config.toml"),
            "[composer]\nprompt_suggestion = false\n",
        )
        .unwrap();
        let local_hub = atman_runtime::config_hub::ConfigHub::from_config_dir(local_dir.path());
        local_hub.reload().unwrap();
        let mut local_source = crate::settings::SettingsSource::from(local_hub);
        let _ = local_source.settled().await;
        assert!(!local_source.render_preferences().prompt_suggestion);
        ui.app.presentation_settings = Some(local_source);

        assert!(ui.app.prompt_suggestion_enabled());
        assert_eq!(
            ui.app.eligible_prompt_suggestion_key(&editor, true),
            Some(key.clone())
        );

        // Remote `:prompt-suggestion` preference read reflects the remote host value (On = 0),
        // not local ConfigHub (Off = 1).
        let mut read = crate::settings::PreferenceRead::start(
            crate::settings::Preference::PromptSuggestion,
            ui.app.settings.clone(),
            None,
            Some(ui.app.prompt_suggestion_enabled()),
        )
        .unwrap();
        let (_, selected) = read.next().await.unwrap();
        assert_eq!(selected, 0);

        // Remote host disables prompt suggestions -> eligibility gates off immediately,
        // and reopening `:prompt-suggestion` selects Off (1).
        ui.app.items.remote.prompt_suggestion = Some(false);
        assert!(!ui.app.prompt_suggestion_enabled());
        assert_eq!(ui.app.eligible_prompt_suggestion_key(&editor, true), None);

        let mut read_off = crate::settings::PreferenceRead::start(
            crate::settings::Preference::PromptSuggestion,
            ui.app.settings.clone(),
            None,
            Some(ui.app.prompt_suggestion_enabled()),
        )
        .unwrap();
        let (_, selected_off) = read_off.next().await.unwrap();
        assert_eq!(selected_off, 1);

        // Stale composer snapshot with previously-observed value does not clobber explicit toggle;
        // an authoritative change from the remote host updates state cleanly.
        ui.app
            .items
            .remote
            .observe_composer_prompt_suggestion(Some(false));
        assert!(!ui.app.prompt_suggestion_enabled());
        ui.app
            .items
            .remote
            .observe_composer_prompt_suggestion(Some(true));
        assert!(ui.app.prompt_suggestion_enabled());
        assert_eq!(
            ui.app.eligible_prompt_suggestion_key(&editor, true),
            Some(key)
        );
    }
}
