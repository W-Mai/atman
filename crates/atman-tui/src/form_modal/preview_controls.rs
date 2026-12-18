use atman_runtime::preview_store::{
    PreviewControlField, PreviewControlSpec, PreviewFieldKind, PreviewInteractionDelivery,
    PreviewStore, extract_block_controls, parse_preview_controls, validate_preview_interaction,
};
use serde_json::{Map, Value, json};

use crate::{
    ControlSender, TuiControl, TuiSubmission,
    app::{AppState, FsDetail, OutputItem},
};

use super::{FormAnswer, FormKind, FormModal, FormQuestion, FormSubmission};

#[derive(Debug, Clone)]
pub(super) struct InteractivePreviewTarget {
    pub topic_id: String,
    pub block_id: Option<String>,
    pub title: String,
    pub controls: Vec<PreviewControlSpec>,
}

#[derive(Debug, Clone)]
pub(super) enum PreviewFormStep {
    SelectAction,
    FillControl(usize),
    EditInlineText {
        card_key: String,
        ctrl_idx: usize,
        field_name: String,
    },
}

#[derive(Debug, Clone)]
pub(super) struct PreviewControlsForm {
    target: InteractivePreviewTarget,
    step: PreviewFormStep,
}

impl PreviewControlsForm {
    pub(super) fn title(&self) -> &'static str {
        " Preview Controls "
    }
}

fn extract_preview_summary_meta(
    detail: Option<&OutputItem>,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let mut project_id = None;
    let mut topic_id = None;
    let mut block_id = None;
    let mut title = None;

    match detail {
        Some(OutputItem::FsDetail {
            view: FsDetail::Raw { content, .. },
            ..
        }) => {
            if let Ok(v) = serde_json::from_str::<Value>(content) {
                project_id = v
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                topic_id = v.get("topic_id").and_then(Value::as_str).map(str::to_owned);
                block_id = v.get("block_id").and_then(Value::as_str).map(str::to_owned);
                title = v.get("title").and_then(Value::as_str).map(str::to_owned);
            }
        }
        Some(OutputItem::FsDetail {
            view: FsDetail::Summary { subject, rows, .. },
            ..
        }) => {
            if !subject.trim().is_empty() {
                title = Some(subject.trim().to_owned());
            }
            for row in rows {
                let Some((first, rest)) = row.split_first() else {
                    continue;
                };
                let key = first.text.trim();
                let value: String = rest.iter().map(|seg| seg.text.as_str()).collect();
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                match key {
                    "project_id" => project_id = Some(value.to_owned()),
                    "topic_id" => topic_id = Some(value.to_owned()),
                    "block_id" => block_id = Some(value.to_owned()),
                    "title" if title.is_none() => title = Some(value.to_owned()),
                    "topic" => {
                        if let Some((tid, bid)) = value.split_once(" · ") {
                            if !tid.trim().is_empty() {
                                topic_id = Some(tid.trim().to_owned());
                            }
                            if !bid.trim().is_empty() {
                                block_id = Some(bid.trim().to_owned());
                            }
                        } else {
                            topic_id = Some(value.to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }

    (project_id, topic_id, block_id, title)
}

fn find_latest_interactive_preview(app: &AppState) -> Option<InteractivePreviewTarget> {
    for item in app.items.iter().rev() {
        if let OutputItem::InteractiveCard(spec) = item
            && !spec.controls.is_empty()
        {
            return Some(InteractivePreviewTarget {
                topic_id: spec.topic_id.clone(),
                block_id: spec.block_id.clone(),
                title: spec.title.clone(),
                controls: spec.controls.clone(),
            });
        }
        let OutputItem::ToolDispatch { calls } = item else {
            continue;
        };
        for call in calls.iter().rev() {
            if call.tool != "preview.push" {
                continue;
            }
            let (project_id, detail_topic_id, block_id, detail_title) =
                extract_preview_summary_meta(call.detail.as_deref());
            let topic_id = call
                .input
                .get("topic")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(detail_topic_id)
                .unwrap_or_else(|| "preview".to_owned());
            let title = call
                .input
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(detail_title)
                .unwrap_or_else(|| topic_id.clone());

            let mut controls = call
                .input
                .get("controls")
                .and_then(|raw| parse_preview_controls(raw).ok())
                .unwrap_or_default();

            if controls.is_empty()
                && let (Some(pid), Some(bid)) = (&project_id, &block_id)
                && let Ok(data_dir) = atman_runtime::storage::data_dir()
                && let Ok(Some((_topic, block))) =
                    PreviewStore::from_data_dir(data_dir).read_block(pid, &topic_id, bid)
            {
                controls = extract_block_controls(&block.payload);
            }

            if !controls.is_empty() {
                return Some(InteractivePreviewTarget {
                    topic_id,
                    block_id,
                    title,
                    controls,
                });
            }
        }
    }
    None
}

fn build_field_question(field: &PreviewControlField) -> (FormQuestion, Option<FormAnswer>) {
    let label = field.prompt.as_deref().unwrap_or(&field.name);
    match &field.kind {
        PreviewFieldKind::Confirm { default } => (
            FormQuestion {
                id: field.name.clone(),
                kind: FormKind::Confirm {
                    prompt: label.to_owned(),
                },
            },
            Some(FormAnswer::Confirmed { value: *default }),
        ),
        PreviewFieldKind::SingleSelect { options, default } => {
            let def = default
                .as_deref()
                .and_then(|val| options.iter().position(|opt| opt == val))
                .map(|index| FormAnswer::Selected {
                    index,
                    label: options[index].clone(),
                });
            (
                FormQuestion {
                    id: field.name.clone(),
                    kind: FormKind::SingleSelect {
                        prompt: label.to_owned(),
                        options: options.clone(),
                    },
                },
                def,
            )
        }
        PreviewFieldKind::MultiSelect { options, min, max } => (
            FormQuestion {
                id: field.name.clone(),
                kind: FormKind::MultiSelect {
                    prompt: label.to_owned(),
                    options: options.clone(),
                    min: *min,
                    max: *max,
                },
            },
            None,
        ),
        PreviewFieldKind::Number { min, max, default } => {
            let bounds = match (min, max) {
                (Some(lo), Some(hi)) => format!(" ({lo}..={hi})"),
                (Some(lo), None) => format!(" (>={lo})"),
                (None, Some(hi)) => format!(" (<={hi})"),
                (None, None) => String::new(),
            };
            let default_str = default.map(|n| n.to_string());
            let def = default_str
                .as_ref()
                .map(|text| FormAnswer::TextEntered { text: text.clone() });
            (
                FormQuestion {
                    id: field.name.clone(),
                    kind: FormKind::Text {
                        prompt: format!("{label}{bounds}"),
                        placeholder: default_str.or_else(|| Some("0".into())),
                        multiline: false,
                    },
                },
                def,
            )
        }
        PreviewFieldKind::Text {
            placeholder,
            multiline,
            default,
        } => {
            let def = default
                .as_ref()
                .map(|text| FormAnswer::TextEntered { text: text.clone() });
            (
                FormQuestion {
                    id: field.name.clone(),
                    kind: FormKind::Text {
                        prompt: label.to_owned(),
                        placeholder: placeholder.clone().or_else(|| default.clone()),
                        multiline: *multiline,
                    },
                },
                def,
            )
        }
    }
}

pub(crate) fn format_interaction_submission(
    topic_id: &str,
    block_id: Option<&str>,
    title: &str,
    spec: &PreviewControlSpec,
    payload: Value,
) -> TuiSubmission {
    let envelope = json!({
        "type": "preview_interaction",
        "topic_id": topic_id,
        "block_id": block_id,
        "title": title,
        "action": spec.action,
        "payload": payload,
    });
    let body = serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".into());
    let text = match spec.delivery {
        PreviewInteractionDelivery::AtBoundary => format!("!nudge {body}"),
        PreviewInteractionDelivery::NextTurn => body,
    };
    TuiSubmission {
        text,
        images: Vec::new(),
        reasoning: None,
        presentation: None,
    }
}

impl FormModal {
    pub(crate) fn open_preview_controls(&mut self, app: &AppState) -> Result<(), String> {
        if self.open {
            return Err("Finish or close the current form first".into());
        }
        let target = find_latest_interactive_preview(app).ok_or_else(|| {
            "No interactive preview.push controls found in this conversation".to_owned()
        })?;
        self.open_preview_target(target);
        Ok(())
    }

    pub(crate) fn open_preview_controls_for_card(
        &mut self,
        spec: &crate::inline_widget::InteractiveCardSpec,
    ) -> Result<(), String> {
        if self.open {
            return Err("Finish or close the current form first".into());
        }
        if spec.controls.is_empty() {
            return Err("This preview card has no interactive controls".into());
        }
        self.open_preview_target(InteractivePreviewTarget {
            topic_id: spec.topic_id.clone(),
            block_id: spec.block_id.clone(),
            title: spec.title.clone(),
            controls: spec.controls.clone(),
        });
        Ok(())
    }

    pub(crate) fn open_inline_text_edit(
        &mut self,
        spec: &crate::inline_widget::InteractiveCardSpec,
        ctrl_idx: usize,
        field_idx: usize,
        current_text: String,
    ) -> Result<(), String> {
        if self.open {
            return Err("Finish or close the current form first".into());
        }
        let field = spec
            .controls
            .get(ctrl_idx)
            .and_then(|c| c.fields.get(field_idx))
            .ok_or_else(|| "Inline text field not found".to_owned())?;
        let (question, _) = build_field_question(field);
        self.attach_content(uuid::Uuid::now_v7().to_string(), vec![question]);
        if let Some(slot) = self.draft_answers.first_mut() {
            *slot = Some(FormAnswer::TextEntered { text: current_text });
        }
        self.reset_question_state();
        self.preview_controls = Some(PreviewControlsForm {
            target: InteractivePreviewTarget {
                topic_id: spec.topic_id.clone(),
                block_id: spec.block_id.clone(),
                title: spec.title.clone(),
                controls: spec.controls.clone(),
            },
            step: PreviewFormStep::EditInlineText {
                card_key: spec.card_key(),
                ctrl_idx,
                field_name: field.name.clone(),
            },
        });
        Ok(())
    }

    fn open_preview_target(&mut self, target: InteractivePreviewTarget) {
        if target.controls.len() == 1 {
            self.install_preview_control_fields(target, 0);
        } else {
            let options: Vec<String> = target
                .controls
                .iter()
                .map(|c| format!("{} ({})", c.label, c.action))
                .collect();
            let prompt = format!("Choose interactive action for '{}'", target.title);
            self.attach_content(
                uuid::Uuid::now_v7().to_string(),
                vec![FormQuestion {
                    id: "preview_action".into(),
                    kind: FormKind::SingleSelect { prompt, options },
                }],
            );
            self.preview_controls = Some(PreviewControlsForm {
                target,
                step: PreviewFormStep::SelectAction,
            });
        }
    }

    fn install_preview_control_fields(
        &mut self,
        target: InteractivePreviewTarget,
        control_idx: usize,
    ) {
        let Some(spec) = target.controls.get(control_idx) else {
            return;
        };
        let mut questions = Vec::new();
        let mut defaults = Vec::new();
        if spec.fields.is_empty() {
            questions.push(FormQuestion {
                id: spec.action.clone(),
                kind: FormKind::Confirm {
                    prompt: format!(
                        "Send preview action '{}' ({}) for '{}'?",
                        spec.label, spec.action, target.title
                    ),
                },
            });
            defaults.push(Some(FormAnswer::Confirmed { value: true }));
        } else {
            for field in &spec.fields {
                let (q, def) = build_field_question(field);
                questions.push(q);
                defaults.push(def);
            }
        }
        self.attach_content(uuid::Uuid::now_v7().to_string(), questions);
        for (slot, def) in self.draft_answers.iter_mut().zip(defaults) {
            *slot = def;
        }
        self.reset_question_state();
        self.preview_controls = Some(PreviewControlsForm {
            target,
            step: PreviewFormStep::FillControl(control_idx),
        });
    }

    pub(super) fn dispatch_preview_controls(
        &mut self,
        submission: FormSubmission,
        tx: Option<&ControlSender>,
    ) {
        let Some(state) = self.preview_controls.clone() else {
            return;
        };
        let FormSubmission::Submitted { answers } = submission else {
            self.close();
            return;
        };

        match state.step {
            PreviewFormStep::SelectAction => {
                let Some(FormAnswer::Selected { index, .. }) = answers.first() else {
                    self.pending_submission = None;
                    self.error = Some("Select an action to run".into());
                    return;
                };
                let Some(spec) = state.target.controls.get(*index) else {
                    self.close();
                    return;
                };
                if spec.fields.is_empty() {
                    let Some(tx) = tx else {
                        self.pending_submission = None;
                        self.error = Some("Session submission channel is unavailable".into());
                        return;
                    };
                    let _ = tx.send(TuiControl::Submit(format_interaction_submission(
                        &state.target.topic_id,
                        state.target.block_id.as_deref(),
                        &state.target.title,
                        spec,
                        json!({}),
                    )));
                    self.close();
                } else {
                    self.install_preview_control_fields(state.target, *index);
                }
            }
            PreviewFormStep::EditInlineText {
                card_key,
                ctrl_idx,
                field_name,
            } => {
                let text = match answers.first() {
                    Some(FormAnswer::TextEntered { text }) => text.clone(),
                    _ => String::new(),
                };
                self.inline_text_result = Some((card_key, ctrl_idx, field_name, text));
                self.close();
            }
            PreviewFormStep::FillControl(idx) => {
                let Some(spec) = state.target.controls.get(idx) else {
                    self.close();
                    return;
                };
                let mut payload = Map::new();
                if spec.fields.is_empty() {
                    if !matches!(answers.first(), Some(FormAnswer::Confirmed { value: true })) {
                        self.close();
                        return;
                    }
                } else {
                    for (field, answer) in spec.fields.iter().zip(answers.iter()) {
                        match (&field.kind, answer) {
                            (PreviewFieldKind::Confirm { .. }, FormAnswer::Confirmed { value }) => {
                                payload.insert(field.name.clone(), Value::Bool(*value));
                            }
                            (
                                PreviewFieldKind::SingleSelect { .. },
                                FormAnswer::Selected { label, .. },
                            ) => {
                                payload.insert(field.name.clone(), Value::String(label.clone()));
                            }
                            (
                                PreviewFieldKind::MultiSelect { .. },
                                FormAnswer::MultiSelected { labels, .. },
                            ) => {
                                payload.insert(
                                    field.name.clone(),
                                    Value::Array(
                                        labels.iter().cloned().map(Value::String).collect(),
                                    ),
                                );
                            }
                            (PreviewFieldKind::Number { .. }, FormAnswer::TextEntered { text }) => {
                                let trimmed = text.trim();
                                let Ok(num) = trimmed.parse::<f64>() else {
                                    self.pending_submission = None;
                                    self.error = Some(format!(
                                        "'{}' must be a valid number",
                                        field.prompt.as_deref().unwrap_or(&field.name)
                                    ));
                                    return;
                                };
                                let Some(json_num) = serde_json::Number::from_f64(num) else {
                                    self.pending_submission = None;
                                    self.error = Some(format!(
                                        "'{}' must be a finite number",
                                        field.prompt.as_deref().unwrap_or(&field.name)
                                    ));
                                    return;
                                };
                                payload.insert(field.name.clone(), Value::Number(json_num));
                            }
                            (PreviewFieldKind::Text { .. }, FormAnswer::TextEntered { text }) => {
                                payload.insert(field.name.clone(), Value::String(text.clone()));
                            }
                            _ => {}
                        }
                    }
                }

                let payload_val = Value::Object(payload);
                if let Err(err) =
                    validate_preview_interaction(&state.target.controls, &spec.action, &payload_val)
                {
                    self.pending_submission = None;
                    self.error = Some(err.message);
                    return;
                }
                let Some(tx) = tx else {
                    self.pending_submission = None;
                    self.error = Some("Session submission channel is unavailable".into());
                    return;
                };
                let _ = tx.send(TuiControl::Submit(format_interaction_submission(
                    &state.target.topic_id,
                    state.target.block_id.as_deref(),
                    &state.target.title,
                    spec,
                    payload_val,
                )));
                self.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Disclosure, SummarySegment, SummaryTone, ToolCallStatus, ToolCallView};
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn find_latest_interactive_preview_extracts_block_id_from_summary_card() {
        let mut app = AppState::default();
        let summary_detail = OutputItem::FsDetail {
            view: FsDetail::Summary {
                glyph: "▣",
                heading: "preview".into(),
                subject: "Microapp Demo".into(),
                tone: SummaryTone::Accent,
                right: vec![SummarySegment::new("html", SummaryTone::Meta)],
                rows: vec![vec![
                    SummarySegment::new("topic    ", SummaryTone::Meta),
                    SummarySegment::new("microapp-demo · blk_019abc", SummaryTone::Value),
                ]],
            },
            expanded: false,
        };
        app.items.push(OutputItem::ToolDispatch {
            calls: vec![ToolCallView {
                id: "call_1".into(),
                tool: "preview.push".into(),
                intent: "Push microapp".into(),
                input: json!({
                    "topic": "microapp-demo",
                    "title": "Microapp Demo",
                    "kind": "html",
                    "controls": [
                        { "action": "microapp_ping", "label": "Ping" }
                    ]
                }),
                status: ToolCallStatus::Ok,
                disclosure: Disclosure::Summary,
                detail: Some(Arc::new(summary_detail)),
                draft_index: None,
                draft_preview: Default::default(),
                applied_edit: None,
                started_at: Instant::now(),
                ended_at: Some(Instant::now()),
            }],
        });

        let target = find_latest_interactive_preview(&app).expect("interactive preview target");
        assert_eq!(target.topic_id, "microapp-demo");
        assert_eq!(target.block_id.as_deref(), Some("blk_019abc"));
        assert_eq!(target.title, "Microapp Demo");
        assert_eq!(target.controls.len(), 1);
        assert_eq!(target.controls[0].action, "microapp_ping");
    }
}
