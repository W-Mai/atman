//! Read the original owner's pending forms and compact review.

use std::sync::{Arc, OnceLock};

use atman_proto::{JsonRpcError, flows::FlowAddress, interactions::*};
use atman_runtime::{
    flow_runtime::{FlowWorker, host::SessionHandle},
    form::{FormAnswerTiming, FormKind, PendingForm},
    redact::Redactor,
    session::{FormRegistry, PendingCompactReview},
};
use uuid::Uuid;

use super::{SessionService, core_address, wire};
use crate::DaemonState;

mod reply;
pub(super) use reply::ReplyReceipts;
pub(crate) use reply::{compact_result, status, submit, validate_operation, validate_reply};

const MAX_FORMS: usize = 8;
const MAX_QUESTIONS: usize = 24;
const MAX_OPTIONS: usize = 48;
const MAX_FORM_BYTES: usize = 16 * 1024;
const MAX_PROMPT_BYTES: usize = 2048;
const MAX_OPTION_BYTES: usize = 512;
const MAX_SUMMARY_BYTES: usize = 64 * 1024;
const MAX_PREVIEW_BYTES: usize = 16 * 1024;
static BUILTIN_REDACTOR: OnceLock<Redactor> = OnceLock::new();

pub(crate) fn snapshot(
    state: &DaemonState,
    request: ReadFlowInteractionsRequest,
    operator: bool,
) -> Result<serde_json::Value, JsonRpcError> {
    let reply = read(state, request, operator);
    serde_json::to_value(reply)
        .map_err(|_| JsonRpcError::internal("Pending interactions could not be encoded"))
}

fn read(
    state: &DaemonState,
    request: ReadFlowInteractionsRequest,
    operator: bool,
) -> ReadFlowInteractionsResponse {
    use ReadFlowInteractionsResponse::*;

    let ReadFlowInteractionsRequest { flow, head } = request;
    let Some(service) = state.session_service.get().filter(|_| !state.is_stopping()) else {
        return Unavailable { flow, head };
    };
    let Some((_, worker)) = loaded_flow(service, &flow) else {
        return Unavailable { flow, head };
    };
    let context = worker.context();
    let inbox = context.deferred_form_inbox();
    let expected = wire::core_head(head.clone());
    if inbox.history_head().as_ref() != Some(&expected) {
        return SourceChanged { flow, head };
    }
    let configured = context.sink().redactor();
    let redactor = configured
        .as_deref()
        .unwrap_or_else(|| BUILTIN_REDACTOR.get_or_init(Redactor::builtin));
    let mut forms = Vec::new();
    let mut omitted = false;
    let mut remaining = MAX_FORMS;
    for registry in registries(state, service, context.forms()) {
        let observed =
            registry.inspect_for_flow(&inbox, &expected, remaining + 1, |form, timing| {
                self::form(redactor, form, timing)
            });
        let count = observed.len().min(remaining);
        omitted |= observed.len() > count;
        for item in observed.into_iter().take(count) {
            match item {
                Some(item) => forms.push(item),
                None => omitted = true,
            }
        }
        remaining -= count;
        if omitted && remaining == 0 {
            break;
        }
    }
    let compact = worker.inspect_compact_review(&expected, |review| self::review(redactor, review));
    omitted |= compact.as_ref().is_some_and(Option::is_none);
    if inbox.history_head().as_ref() != Some(&expected) {
        return SourceChanged { flow, head };
    }
    Ready {
        flow,
        head,
        host_generation: state.daemon_generation().to_owned(),
        forms,
        compact: compact.flatten(),
        manual_compact: operator
            .then(|| Box::new(manual_receipt(context.compaction.manual.snapshot()))),
        omitted,
    }
}

pub(super) fn loaded_flow(
    service: &SessionService,
    flow: &FlowAddress,
) -> Option<(SessionHandle, FlowWorker)> {
    let address = core_address(flow.clone());
    let session = service.host.session(address.session_id.0).ok()?;
    let worker = session.loaded_flow(&address.instance_id)?;
    (!worker.is_stopped() && !worker.is_transient()).then_some((session, worker))
}

pub(super) fn registries(
    state: &DaemonState,
    service: &SessionService,
    local: Arc<FormRegistry>,
) -> Vec<Arc<FormRegistry>> {
    let mut registries = vec![local];
    if !Arc::ptr_eq(&registries[0], &state.forms) {
        registries.push(state.forms.clone());
    }
    if let Some(shared) = &service.prompts {
        for registry in shared.form_registries() {
            if !registries
                .iter()
                .any(|current| Arc::ptr_eq(current, &registry))
            {
                registries.push(registry);
            }
        }
    }
    registries
}

fn form(redactor: &Redactor, pending: &PendingForm, timing: FormAnswerTiming) -> Option<FlowForm> {
    let id = Uuid::parse_str(&pending.form_id)
        .ok()
        .filter(|id| !id.is_nil())?;
    let questions = &pending.form.questions;
    if questions.is_empty() || questions.len() > MAX_QUESTIONS {
        return None;
    }
    let mut remaining = MAX_FORM_BYTES;
    let mut project = |text: &str, max: usize| {
        let limit = remaining.min(max);
        let text = bounded(redactor, text, limit)?;
        remaining -= text.len();
        Some(text)
    };
    let questions = questions
        .iter()
        .map(|question| {
            let prompt = project(question.kind.prompt(), MAX_PROMPT_BYTES)?;
            let mut options = |values: &[String]| {
                if values.len() > MAX_OPTIONS {
                    return None;
                }
                values
                    .iter()
                    .map(|value| project(value, MAX_OPTION_BYTES))
                    .collect::<Option<Vec<_>>>()
            };
            let input = match &question.kind {
                FormKind::Confirm { .. } => FlowFormInput::Confirm,
                FormKind::SingleSelect {
                    options: values, ..
                } => FlowFormInput::SingleSelect {
                    options: options(values)?,
                },
                FormKind::MultiSelect {
                    options: values,
                    min,
                    max,
                    ..
                } => FlowFormInput::MultiSelect {
                    options: options(values)?,
                    min: *min,
                    max: *max,
                },
                FormKind::Text {
                    placeholder,
                    multiline,
                    ..
                } => FlowFormInput::Text {
                    placeholder: match placeholder {
                        Some(value) => Some(project(value, MAX_PROMPT_BYTES)?),
                        None => None,
                    },
                    multiline: *multiline,
                },
            };
            Some(FlowFormQuestion { prompt, input })
        })
        .collect::<Option<Vec<_>>>()?;
    let timing = match timing {
        FormAnswerTiming::Waiting => FlowFormTiming::Waiting,
        FormAnswerTiming::Deferred => FlowFormTiming::Deferred,
    };
    Some(FlowForm {
        id,
        run_id: pending.run_id.0.0,
        timing,
        questions,
    })
}

fn review(redactor: &Redactor, pending: &PendingCompactReview) -> Option<FlowCompactReview> {
    Some(FlowCompactReview {
        id: Uuid::parse_str(&pending.review_id)
            .ok()
            .filter(|id| !id.is_nil())?,
        summary: bounded(redactor, &pending.summary, MAX_SUMMARY_BYTES)?,
        slice_preview: bounded(redactor, &pending.slice_preview, MAX_PREVIEW_BYTES),
        slice_count: pending.slice_count,
        range_start: pending.range_start,
        range_end: pending.range_end,
        tokens_before: pending.tokens_before,
    })
}

fn bounded(redactor: &Redactor, value: &str, max: usize) -> Option<String> {
    if value.len() > max {
        return None;
    }
    let redacted = redactor.redact(value).0;
    (redacted.len() <= max).then_some(redacted)
}

fn manual_receipt(
    receipt: atman_runtime::compaction::manual::ManualReceipt,
) -> ManualCompactReceipt {
    use ManualCompactOutcome as Wire;
    use atman_runtime::compaction::{CompactOutcome, manual::ManualState};
    ManualCompactReceipt {
        revision: receipt.revision,
        request_id: receipt.request_id,
        head: receipt.head.as_ref().map(wire::head),
        outcome: match receipt.state {
            ManualState::Idle => Wire::Idle,
            ManualState::Running => Wire::Running,
            ManualState::Finished(CompactOutcome::Applied(result)) => Wire::Applied {
                before_tokens: result.before_tokens,
                after_tokens: result.after_tokens,
            },
            ManualState::Finished(CompactOutcome::Rejected) => Wire::Rejected,
            ManualState::Finished(CompactOutcome::Unchanged) => Wire::Unchanged,
            ManualState::Failed => Wire::Failed,
        },
    }
}

pub(super) async fn start_compact(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: StartManualCompactRequest,
) -> anyhow::Result<serde_json::Value> {
    use anyhow::Context;
    let (session, worker) =
        loaded_flow(service, &request.flow).context("The original Flow is unavailable")?;
    let host = service.host.retain_host_operation()?;
    let owner = session.retain_operation().await?;
    let context = worker.context();
    let head = wire::core_head(request.head);
    anyhow::ensure!(
        context.deferred_form_inbox().history_head().as_ref() == Some(&head),
        "The compaction history head changed"
    );
    let (receipt, work) = context.compaction.manual.begin(
        request.expected_revision,
        request.request_id,
        Some(head),
    )?;
    if let Some(work) = work {
        let state = state.clone();
        // The owner keeps accepted work, including a pending review, when the observing browser disconnects.
        tokio::spawn(atman_runtime::operator_work::background(async move {
            let (_host, _owner) = (host, owner);
            // Embedded TUI hosts retain a review only while an operator is observing it.
            let _review = context.compact_reviews().subscribe();
            let project = worker.project().await?;
            let catalog = session.snapshot().await?;
            let executor = super::service(&state)
                .executor(
                    &state,
                    &catalog.catalog.descriptor,
                    project.as_ref(),
                    super::execution::launcher_home(&state),
                )
                .await?;
            let model = context.last_model();
            work.run(
                &context,
                if model.is_empty() { "smart" } else { &model },
                &executor.providers,
            )
            .await?;
            anyhow::Ok(())
        }));
    }
    Ok(serde_json::to_value(StartManualCompactResponse {
        flow: request.flow,
        receipt: manual_receipt(receipt),
    })?)
}
