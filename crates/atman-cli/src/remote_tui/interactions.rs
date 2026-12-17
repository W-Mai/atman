//! Bind terminal forms and compaction reviews to the remote owner's interaction identity.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use atman_client::{ClientError, HttpClient};
use atman_proto::{
    flows::FlowAddress,
    history::HistoryHead,
    interactions::{
        FlowForm, FlowFormAnswer, FlowFormInput, FlowFormTiming, FlowInteractionKind,
        FlowInteractionOperation, FlowInteractionOutcome, FlowInteractionReply,
        ReadFlowInteractionsRequest, ReadFlowInteractionsResponse, ReplyFlowInteractionRequest,
    },
};
use atman_runtime::{
    PendingCompactReview,
    form::{CompositeForm, FormAnswer, FormKind, FormQuestion, FormSubmission, PendingForm},
};
use atman_tui::{RemoteConversation, RemoteLive, TuiHandle};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone)]
struct Target {
    id: Uuid,
    head: HistoryHead,
    generation: String,
    kind: FlowInteractionKind,
}

impl Target {
    // A change of generation, head or answer timing retires the previously displayed action.
    fn view_id(&self) -> String {
        format!(
            "{}:{}:{}:{}:{:?}",
            self.generation, self.id, self.head.branch, self.head.version, self.kind
        )
    }
}

type Targets = HashMap<String, Target>;

#[derive(Clone)]
pub(super) struct Interactions(watch::Receiver<Targets>);

impl Interactions {
    pub(super) fn start(
        handle: &mut TuiHandle,
        clients: watch::Receiver<HttpClient>,
        mut conversation: watch::Receiver<Arc<RemoteConversation>>,
        live: watch::Sender<RemoteLive>,
        wake: Arc<tokio::sync::Notify>,
    ) -> Self {
        let (forms, form_rx) = watch::channel(Vec::new());
        let (compact, compact_rx) = watch::channel(None);
        let (targets, target_rx) = watch::channel(HashMap::new());
        handle.form_rx = Some(form_rx);
        handle.compact_review_rx = Some(compact_rx);
        tokio::spawn(async move {
            let mut pulse = tokio::time::interval(Duration::from_millis(200));
            pulse.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut running = true;
            loop {
                tokio::select! {
                    _ = forms.closed() => return,
                    changed = conversation.changed() => if changed.is_err() { return; },
                    _ = wake.notified(), if running => {},
                    _ = pulse.tick(), if running => {},
                }
                let view = conversation.borrow_and_update().clone();
                running = atman_tui::status::HeaderState::from_instance(&view.state, 0).spins();
                if view.disconnected.is_some() {
                    continue;
                }
                let loaded = async {
                    let client = clients.borrow().clone();
                    client
                        .interactions(ReadFlowInteractionsRequest {
                            flow: view.page.flow.clone(),
                            head: view.page.head.clone(),
                        })
                        .await
                };
                let observed = tokio::select! {
                    _ = forms.closed() => return,
                    observed = loaded => observed,
                };
                let current = conversation.borrow();
                if current.generation != view.generation
                    || current.page.head != view.page.head
                    || current.disconnected != view.disconnected
                {
                    continue;
                }
                let mut next = Targets::new();
                let mut pending_forms = Vec::new();
                let mut pending_review = None;
                let Ok(observed) = observed else {
                    // Retry on the next 200ms pulse even if the Flow is already Idle (e.g. deferred form).
                    running = true;
                    continue;
                };
                let mut waiting = None;
                if let ReadFlowInteractionsResponse::Ready {
                    head,
                    host_generation,
                    forms,
                    compact,
                    ..
                } = observed
                {
                    if !forms.is_empty() || compact.is_some() {
                        waiting = Some((view.generation.clone(), head.clone()));
                    }
                    for form in forms {
                        let kind = match form.timing {
                            FlowFormTiming::Waiting => FlowInteractionKind::WaitingForm,
                            FlowFormTiming::Deferred => FlowInteractionKind::DeferredForm,
                        };
                        let target = Target {
                            id: form.id,
                            head: head.clone(),
                            generation: host_generation.clone(),
                            kind,
                        };
                        if let Some(pending) = pending_form(form, &mut next, target) {
                            pending_forms.push(pending);
                        }
                    }
                    if let Some(review) = compact {
                        let target = Target {
                            id: review.id,
                            head,
                            generation: host_generation,
                            kind: FlowInteractionKind::CompactReview,
                        };
                        let review_id = target.view_id();
                        next.insert(review_id.clone(), target);
                        pending_review = Some(PendingCompactReview {
                            review_id,
                            summary: review.summary,
                            slice_preview: review.slice_preview.unwrap_or_default(),
                            slice_count: review.slice_count,
                            range_start: review.range_start,
                            range_end: review.range_end,
                            tokens_before: review.tokens_before,
                            emitted_at: chrono::Utc::now(),
                        });
                    }
                }
                targets.send_replace(next);
                live.send_if_modified(|projection| {
                    if projection.waiting_interaction == waiting {
                        return false;
                    }
                    projection.waiting_interaction = waiting;
                    true
                });
                forms.send_if_modified(|current| {
                    if current
                        .iter()
                        .map(|form: &PendingForm| &form.form_id)
                        .eq(pending_forms.iter().map(|form| &form.form_id))
                    {
                        return false;
                    }
                    *current = pending_forms;
                    true
                });
                compact.send_if_modified(|current| {
                    if current
                        .as_ref()
                        .map(|review: &PendingCompactReview| &review.review_id)
                        == pending_review.as_ref().map(|review| &review.review_id)
                    {
                        return false;
                    }
                    *current = pending_review;
                    true
                });
            }
        });
        Self(target_rx)
    }

    pub(super) async fn reply(
        &self,
        client: &HttpClient,
        flow: &FlowAddress,
        request_id: Uuid,
        id: &str,
        reply: FlowInteractionReply,
    ) -> Result<bool> {
        let target = self
            .0
            .borrow()
            .get(id)
            .cloned()
            .context("The Host interaction has changed or is no longer pending")?;
        let operation = FlowInteractionOperation {
            flow: flow.clone(),
            head: target.head,
            host_generation: target.generation,
            interaction_id: target.id,
            request_id,
            kind: target.kind,
        };
        let request = ReplyFlowInteractionRequest {
            operation: operation.clone(),
            reply,
        };
        let status = match client.reply_interaction(request).await {
            Ok(result) => result,
            Err(ClientError::Transport(_)) => client.interaction_status(&operation).await?,
            Err(error) => return Err(error.into()),
        };
        match status.outcome {
            FlowInteractionOutcome::Resumed
            | FlowInteractionOutcome::Dismissed
            | FlowInteractionOutcome::Deferred { .. }
            | FlowInteractionOutcome::Decided => Ok(true),
            FlowInteractionOutcome::Unavailable => Ok(false),
            FlowInteractionOutcome::InvalidAnswer => anyhow::bail!("The Host rejected this answer"),
            FlowInteractionOutcome::Pending | FlowInteractionOutcome::Unknown => {
                anyhow::bail!("Could not confirm Host interaction {request_id}")
            }
        }
    }
}

pub(super) fn form_reply(submission: FormSubmission) -> FlowInteractionReply {
    match submission {
        FormSubmission::Rejected => FlowInteractionReply::RejectForm,
        FormSubmission::Submitted { answers } => FlowInteractionReply::AnswerForm {
            answers: answers
                .into_iter()
                .map(|answer| match answer {
                    FormAnswer::Confirmed { value } => FlowFormAnswer::Confirm { value },
                    FormAnswer::Selected { index, .. } => FlowFormAnswer::Select { index },
                    FormAnswer::MultiSelected { indices, .. } => {
                        FlowFormAnswer::MultiSelect { indices }
                    }
                    FormAnswer::TextEntered { text } => FlowFormAnswer::Text { text },
                    FormAnswer::Cancelled => FlowFormAnswer::Skip,
                })
                .collect(),
        },
    }
}

fn pending_form(form: FlowForm, targets: &mut Targets, target: Target) -> Option<PendingForm> {
    let id = target.view_id();
    let questions = form
        .questions
        .into_iter()
        .enumerate()
        .map(|(index, question)| {
            let prompt = question.prompt;
            let kind = match question.input {
                FlowFormInput::Confirm => FormKind::Confirm { prompt },
                FlowFormInput::SingleSelect { options } => {
                    FormKind::SingleSelect { prompt, options }
                }
                FlowFormInput::MultiSelect { options, min, max } => FormKind::MultiSelect {
                    prompt,
                    options,
                    min,
                    max,
                },
                FlowFormInput::Text {
                    placeholder,
                    multiline,
                } => FormKind::Text {
                    prompt,
                    placeholder,
                    multiline,
                },
            };
            FormQuestion {
                id: index.to_string(),
                kind,
            }
        })
        .collect::<Vec<_>>();
    let kind = questions.first()?.kind.clone();
    targets.insert(id.clone(), target);
    Some(PendingForm {
        form_id: id,
        tool_use_id: form.id.to_string(),
        run_id: atman_rt::RunId(form.run_id.into()),
        form: CompositeForm { questions },
        kind,
        emitted_at: chrono::Utc::now(),
    })
}
