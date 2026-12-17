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

fn find_latest_interactive_preview(app: &AppState) -> Option<InteractivePreviewTarget> {
    for item in app.items.iter().rev() {
        let OutputItem::ToolDispatch { calls } = item else {
            continue;
        };
        for call in calls.iter().rev() {
            if call.tool != "preview.push" {
                continue;
            }
            let result_json = match call.detail.as_deref() {
                Some(OutputItem::FsDetail {
                    view: FsDetail::Raw { content, .. },
                    ..
                }) => serde_json::from_str::<Value>(content).ok(),
                _ => None,
            };
            let project_id = result_json
                .as_ref()
                .and_then(|v| v.get("project_id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let topic_id = call
                .input
                .get("topic")
                .and_then(Value::as_str)
                .or_else(|| {
                    result_json
                        .as_ref()
                        .and_then(|v| v.get("topic_id"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("preview")
                .to_owned();
            let block_id = result_json
                .as_ref()
                .and_then(|v| v.get("block_id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let title = call
                .input
                .get("title")
                .and_then(Value::as_str)
                .or_else(|| {
                    result_json
                        .as_ref()
                        .and_then(|v| v.get("title"))
                        .and_then(Value::as_str)
                })
                .unwrap_or(topic_id.as_str())
                .to_owned();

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

fn format_interaction_submission(
    target: &InteractivePreviewTarget,
    spec: &PreviewControlSpec,
    payload: Value,
) -> TuiSubmission {
    let envelope = json!({
        "type": "preview_interaction",
        "topic_id": target.topic_id,
        "block_id": target.block_id,
        "title": target.title,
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
        Ok(())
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
                        &state.target,
                        spec,
                        json!({}),
                    )));
                    self.close();
                } else {
                    self.install_preview_control_fields(state.target, *index);
                }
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
                    &state.target,
                    spec,
                    payload_val,
                )));
                self.close();
            }
        }
    }
}
