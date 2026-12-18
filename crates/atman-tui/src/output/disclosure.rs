//! Exact disclosure transitions prepared with the retained document body.

use super::*;
use crate::flow_view::ToolDisclosureAction;

#[derive(Default)]
pub(super) struct Hints {
    markdown: Option<Disclosure>,
    tools: Vec<(String, Disclosure, Disclosure)>,
}

impl Hints {
    pub(super) fn prepare(item: &OutputItem, width: u16) -> Arc<Self> {
        let mut hints = Self::default();
        match item {
            OutputItem::Thinking {
                text, disclosure, ..
            } => {
                hints.markdown = Some(next_thinking_disclosure(text, *disclosure, width));
            }
            OutputItem::CompactionSummary {
                summary,
                disclosure,
                ..
            } => {
                hints.markdown = Some(next_compaction_disclosure(summary, *disclosure, width));
            }
            OutputItem::Delivery {
                kind,
                body,
                disclosure,
                ..
            } => {
                hints.markdown = Some(next_compaction_disclosure(
                    &crate::history::delivery_markdown(*kind, body),
                    *disclosure,
                    width,
                ));
            }
            OutputItem::ToolDispatch { calls } => {
                hints.tools = calls
                    .iter()
                    .map(|call| {
                        (
                            call.id.clone(),
                            toggle_tool_call_content_disclosure(call),
                            toggle_tool_call_detail_disclosure(call, width),
                        )
                    })
                    .collect();
            }
            _ => {}
        }
        Arc::new(hints)
    }
}

impl LayoutCache {
    fn disclosure_hints(&self, document: &FlowDocument, index: usize) -> Option<&Hints> {
        if self.source_identity.as_ref() != Some(&document.identity()) {
            return None;
        }
        let entry = self.entries.get(index)?;
        let actual = document.revisions().get(index)?;
        let prepared = entry.revision;
        (prepared.id == actual.id
            && prepared.semantic == actual.semantic
            && prepared.source_generation == actual.source_generation
            && prepared.layout == actual.layout
            && !entry.content_hidden
            && entry.has_retained_lines())
        .then_some(entry.disclosure.as_ref())
    }

    pub(crate) fn next_markdown_disclosure(
        &self,
        document: &FlowDocument,
        index: usize,
    ) -> Option<Disclosure> {
        self.disclosure_hints(document, index)?.markdown
    }

    pub(crate) fn next_tool_disclosure(
        &self,
        document: &FlowDocument,
        index: usize,
        id: &str,
        action: ToolDisclosureAction,
    ) -> Option<Disclosure> {
        if let ToolDisclosureAction::Detail { width } = action
            && self.entries.get(index)?.outer_width != width
        {
            return None;
        }
        let hints = self.disclosure_hints(document, index)?;
        let (_, content, detail) = hints.tools.iter().find(|(call, _, _)| call == id)?;
        Some(match action {
            ToolDisclosureAction::Content => *content,
            ToolDisclosureAction::Detail { .. } => *detail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{AppState, ToolCallStatus, ToolCallView},
        flow_view::OutputMutation,
    };
    use std::time::{Duration, Instant};

    fn update(cache: &mut LayoutCache, document: &FlowDocument) {
        cache.update_dirty(
            LayoutKey {
                width: 80,
                theme: crate::theme::current_mode(),
            },
            document,
            &RenderCtx::empty(),
            LayoutRequest {
                scroll_offset: 0,
                viewport_rows: 80,
                follow_tail_rows: None,
            },
        );
    }

    fn settle(cache: &mut LayoutCache, document: &FlowDocument) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            update(cache, document);
            assert!(cache.preparation_error().is_none());
            if !cache.preparing() {
                break;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn prepared_disclosure_preserves_exact_cycles_and_rejects_changed_sources() {
        for text in [
            "short".to_owned(),
            "line 汉\n\n".repeat(100),
            "```rust\nlet value = 1;\n```".into(),
        ] {
            let mut app = AppState::new("test".into(), None);
            app.items.replace(vec![OutputItem::Thinking {
                text: text.clone(),
                disclosure: Disclosure::Summary,
                done: true,
                retried: false,
            }]);
            app.layout_cache.enable_background();
            for _ in 0..4 {
                settle(&mut app.layout_cache, &app.items);
                let OutputItem::Thinking { disclosure, .. } = &app.items[0] else {
                    unreachable!()
                };
                let expected = next_thinking_disclosure(&text, *disclosure, 80);
                reset_perf_counters();
                app.cycle_card_disclosure(0);
                assert!(
                    matches!(&app.items[0], OutputItem::Thinking { disclosure, .. } if *disclosure == expected)
                );
                assert_eq!(
                    perf_counters().item_renders,
                    0,
                    "input cannot render a body"
                );
            }
            settle(&mut app.layout_cache, &app.items);
            app.items.touch(0, OutputMutation::Paint);
            assert!(
                app.layout_cache
                    .next_markdown_disclosure(&app.items, 0)
                    .is_some()
            );
            app.items.touch(0, OutputMutation::Semantic);
            assert!(
                app.layout_cache
                    .next_markdown_disclosure(&app.items, 0)
                    .is_none()
            );
            let other = FlowDocument::from(vec![app.items[0].clone()]);
            assert!(
                app.layout_cache
                    .next_markdown_disclosure(&other, 0)
                    .is_none()
            );
        }
    }

    #[test]
    fn alt_t_cycles_the_bottom_visible_card_of_any_kind() {
        let open = |app: &AppState, index: usize| match &app.items[index] {
            OutputItem::Thinking { disclosure, .. }
            | OutputItem::CompactionSummary { disclosure, .. }
            | OutputItem::Delivery { disclosure, .. } => *disclosure != Disclosure::Summary,
            _ => unreachable!(),
        };
        let mut app = AppState::new("test".into(), None);
        app.items.replace(vec![
            OutputItem::Delivery {
                kind: crate::app::DeliveryKind::Watcher,
                label: "watch match".into(),
                time: String::new(),
                body: "matched".into(),
                disclosure: Disclosure::Summary,
                remote: None,
            },
            OutputItem::Thinking {
                text: "thought".into(),
                disclosure: Disclosure::Summary,
                done: true,
                retried: false,
            },
            OutputItem::CompactionSummary {
                phase: atman_runtime::stream::CompactionPhase::Finished,
                range_start: 0,
                range_end: 1,
                summary: "summary".into(),
                before_tokens: 10,
                after_tokens: 5,
                compacted_count: 1,
                disclosure: Disclosure::Summary,
            },
        ]);
        app.layout_cache.enable_background();
        settle(&mut app.layout_cache, &app.items);
        app.last_transcript_rect = Some(ratatui::layout::Rect::new(0, 0, 80, 9));
        app.last_item_ranges = (0..3)
            .map(|index| ItemRange {
                item_index: index,
                start_row: index as u32 * 3,
                end_row: index as u32 * 3 + 3,
            })
            .collect();
        assert!(app.toggle_last_card_disclosure());
        assert!(open(&app, 2) && !open(&app, 1) && !open(&app, 0));
        // Only the first card is on screen: it is the one that opens.
        app.last_transcript_rect = Some(ratatui::layout::Rect::new(0, 0, 80, 3));
        settle(&mut app.layout_cache, &app.items);
        assert!(app.toggle_last_card_disclosure());
        assert!(open(&app, 0) && !open(&app, 1));
        // No card on screen: the latest card of the document closes again.
        app.scroll_offset = 100;
        settle(&mut app.layout_cache, &app.items);
        assert!(app.toggle_last_card_disclosure());
        assert!(!open(&app, 2));
        app.items.replace(Vec::new());
        assert!(!app.toggle_last_card_disclosure());
    }

    #[test]
    fn alt_t_cycles_a_table_result_through_preview_and_full() {
        use crate::output::{Align, Column, Field, Row, Seg, Sizing, TableData, Tone};
        let table = TableData {
            heading: "instances",
            headers: vec![(None, "1 instance".into())],
            columns: vec![Column {
                label: "name",
                sizing: Sizing::Flex { weight: 1, min: 8 },
                align: Align::Left,
                drop: 0,
            }],
            rows: vec![Row {
                cells: vec![vec![Seg::new("one", Tone::Value)]],
                details: vec![Field::new("id", "abc")],
            }],
            facts: Vec::new(),
            cursor: None,
            empty: "",
            hint: "ids and receipts",
        };
        let call = ToolCallView {
            id: "call".into(),
            tool: "flow.instances".into(),
            intent: "list".into(),
            input: serde_json::json!({}),
            status: ToolCallStatus::Ok,
            disclosure: Disclosure::Summary,
            detail: Some(std::sync::Arc::new(OutputItem::FsDetail {
                view: crate::app::FsDetail::Table {
                    table: std::sync::Arc::new(table),
                    diff: None,
                },
                expanded: false,
            })),
            draft_index: None,
            draft_preview: Default::default(),
            applied_edit: None,
            started_at: Instant::now(),
            ended_at: None,
        };
        let mut app = AppState::new("test".into(), None);
        app.items
            .replace(vec![OutputItem::ToolDispatch { calls: vec![call] }]);
        app.layout_cache.enable_background();
        app.last_transcript_rect = Some(ratatui::layout::Rect::new(0, 0, 80, 80));
        let disclosure = |app: &AppState| match &app.items[0] {
            OutputItem::ToolDispatch { calls } => calls[0].disclosure,
            _ => unreachable!(),
        };
        let drawn = |app: &AppState| {
            let ctx = crate::output::RenderCtx {
                expanded_tools: &app.expanded_tools,
                panel_width: 80,
                ..crate::output::RenderCtx::empty()
            };
            crate::output::render_item(&app.items[0], &ctx)
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(
            !drawn(&app).contains("1 instance"),
            "the group starts closed"
        );
        settle(&mut app.layout_cache, &app.items);
        assert!(app.toggle_last_card_disclosure());
        assert!(
            drawn(&app).contains("1 instance"),
            "the first press shows the table header:\n{}",
            drawn(&app)
        );
        assert_eq!(disclosure(&app), Disclosure::Preview);
        // Full (the row has ids to show), then closed again, then the preview.
        for expected in [Disclosure::Full, Disclosure::Summary, Disclosure::Preview] {
            settle(&mut app.layout_cache, &app.items);
            assert!(app.toggle_last_card_disclosure());
            assert_eq!(disclosure(&app), expected);
        }
    }

    #[test]
    fn tool_transitions_use_prepared_body_and_leave_missing_preparation_untouched() {
        for long in [false, true] {
            let call = ToolCallView {
                id: "call".into(),
                tool: "fs.read".into(),
                intent: "read".into(),
                input: serde_json::json!({"path":"source.rs"}),
                status: ToolCallStatus::Ok,
                disclosure: Disclosure::Summary,
                detail: Some(std::sync::Arc::new(OutputItem::Bash {
                    handle: "log".into(),
                    title: None,
                    command: None,
                    output: "line\n".repeat(if long { 1000 } else { 1 }),
                    outcome: Default::default(),
                    done: true,
                    expanded: false,
                })),
                draft_index: None,
                draft_preview: Default::default(),
                applied_edit: None,
                started_at: Instant::now(),
                ended_at: None,
            };
            let mut app = AppState::new("test".into(), None);
            app.items.replace(vec![OutputItem::ToolDispatch {
                calls: vec![call.clone()],
            }]);
            app.layout_cache.enable_background();
            app.last_transcript_rect = Some(ratatui::layout::Rect::new(0, 0, 80, 80));
            app.toggle_tool_call_content(0, "call");
            assert!(
                matches!(&app.items[0], OutputItem::ToolDispatch { calls } if calls[0].disclosure == Disclosure::Summary)
            );
            settle(&mut app.layout_cache, &app.items);
            app.toggle_tool_call_content(0, "call");
            settle(&mut app.layout_cache, &app.items);
            let mut preview = call;
            preview.disclosure = Disclosure::Preview;
            let expected = toggle_tool_call_detail_disclosure(&preview, 80);
            reset_perf_counters();
            app.toggle_tool_call_detail(0, "call");
            assert!(
                matches!(&app.items[0], OutputItem::ToolDispatch { calls } if calls[0].disclosure == expected)
            );
            assert_eq!(perf_counters().item_renders, 0);
            assert!(
                app.layout_cache
                    .next_tool_disclosure(&app.items, 0, "wrong", ToolDisclosureAction::Content)
                    .is_none()
            );
        }
    }
}
