//! ACP observes the original permission queue and returns decisions to its owner.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, sync::OnceLock};

use anyhow::{Context, Result, ensure};
use atman_rt::RunId;
use atman_runtime::{
    Session,
    event::AtmanUuid,
    flow_runtime::FlowWorker,
    flow_store::{FlowRef, branches::HistoryHead},
    form::{
        FormAnswer, FormAnswerTiming, FormKind, FormSubmission, ObservedFormAnswer, PendingForm,
    },
    permission::{
        BatchResolution, ExecutionBoundary, PermissionAction, PermissionClientGuard,
        PermissionError, PermissionRequest, PermissionRequestId, UserApprovalOperation,
        UserApprovalSelection,
    },
    redact::Redactor,
    session::FormRegistry,
    stream::StreamFrame,
};
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

const MAX_PENDING: usize = 64;
const MAX_PATHS: usize = 12;
const MAX_LABEL: usize = 512;
const MAX_PREVIEW: usize = 8192;
static DEFAULT_REDACTOR: OnceLock<Redactor> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ApprovalChoice {
    AllowOnce,
    RejectOnce,
}

pub(super) struct PendingApproval {
    pub operation_id: Uuid,
    pub request_id: PermissionRequestId,
    pub revision: u64,
    pub run: RunId<AtmanUuid>,
    pub tool_use_id: Option<String>,
    pub tool_name: String,
    pub title: String,
    pub preview: Option<String>,
    pub cwd: Option<PathBuf>,
    pub paths: Vec<PathBuf>,
    pub boundary: Option<ExecutionBoundary>,
    pub can_allow: bool,
    source: FlowRef,
}

pub(super) struct Approvals {
    flow: FlowRef,
    context: Arc<Session>,
    principal: Uuid,
    notifications: broadcast::Receiver<StreamFrame>,
    _client: PermissionClientGuard,
}

impl Approvals {
    /// Attach before input is admitted so the broker can route a request to the user.
    pub fn new(worker: &FlowWorker, principal: Uuid) -> Self {
        let context = worker.context();
        let notifications = context.stream_subscribe();
        let client = context.permission_broker().register_client();
        Self {
            flow: worker.address().clone(),
            context,
            principal,
            notifications,
            _client: client,
        }
    }

    pub fn pending(&self) -> Result<Vec<PendingApproval>> {
        let mut pending = self
            .context
            .permission_broker()
            .inspect_user_queue(
                &self.context.id().to_string(),
                MAX_PENDING,
                |requests, _| {
                    requests
                        .into_iter()
                        .map(|request| review(self.flow.clone(), request))
                        .collect::<Vec<_>>()
                },
            )
            .context("Too many pending approvals")?;
        pending.sort_by_key(|request| request.request_id.clone());
        let configured = self.context.sink().redactor();
        let redactor = configured.as_deref().unwrap_or_else(|| default_redactor());
        for request in &mut pending {
            request.redact(redactor);
        }
        Ok(pending)
    }

    /// Audit frames are wake-ups. The broker snapshot remains the source of truth.
    pub async fn changed(&mut self) -> bool {
        loop {
            match self.notifications.recv().await {
                Ok(
                    StreamFrame::PermissionRequestCreated { .. }
                    | StreamFrame::PermissionRequestTargeted { .. }
                    | StreamFrame::PermissionRequestDeferred { .. }
                    | StreamFrame::PermissionRequestApproved { .. }
                    | StreamFrame::PermissionRequestDenied { .. }
                    | StreamFrame::PermissionRequestCancelled { .. },
                )
                | Err(broadcast::error::RecvError::Lagged(_)) => return true,
                Err(broadcast::error::RecvError::Closed) => return false,
                Ok(_) => {}
            }
        }
    }

    pub async fn resolve(
        &self,
        approval: &PendingApproval,
        choice: ApprovalChoice,
    ) -> Result<BatchResolution> {
        ensure!(
            approval.source == self.flow,
            "Approval belongs to another Flow"
        );
        let action = match choice {
            ApprovalChoice::AllowOnce => {
                ensure!(approval.can_allow, "Approval details are incomplete");
                PermissionAction::Approve
            }
            ApprovalChoice::RejectOnce => PermissionAction::Deny,
        };
        let operation = UserApprovalOperation {
            principal: self.principal,
            id: approval.operation_id,
            selection: UserApprovalSelection::Requests(BTreeMap::from([(
                approval.request_id.clone(),
                approval.revision,
            )])),
            action,
            scope: None,
        };
        let context = self.context.clone();
        let flow = self.flow.clone();
        let run = approval.run.clone();
        let results = self
            .context
            .apply_instance_effect(move || {
                let configured = context.sink().redactor();
                let redactor = configured.as_deref().unwrap_or_else(|| default_redactor());
                context.permission_broker().resolve_user_approval(
                    &context.id().to_string(),
                    operation,
                    |request| {
                        if request.requesting_run_id != run {
                            return Err(PermissionError::IdentityMismatch);
                        }
                        if action == PermissionAction::Approve {
                            let mut current = review(flow.clone(), request);
                            current.redact(redactor);
                            if !current.can_allow {
                                return Err(PermissionError::ActorNotAuthorized);
                            }
                        }
                        Ok(())
                    },
                )
            })
            .await??;
        results
            .into_iter()
            .next()
            .context("Approval has no decision receipt")
    }
}

fn default_redactor() -> &'static Redactor {
    DEFAULT_REDACTOR.get_or_init(Redactor::builtin)
}

fn review(source: FlowRef, request: &PermissionRequest) -> PendingApproval {
    let intent = &request.intent;
    let mut can_allow = true;
    let tool_name = bounded(&intent.tool_name, MAX_LABEL, &mut can_allow).unwrap_or_default();
    let title = intent
        .call_intent
        .as_ref()
        .and_then(|intent| bounded(intent.as_str(), MAX_LABEL, &mut can_allow))
        .unwrap_or_else(|| atman_runtime::message::tool_action_label(&tool_name));
    let preview = intent
        .preview
        .as_deref()
        .and_then(|text| bounded(text, MAX_PREVIEW, &mut can_allow));
    let cwd = intent
        .provenance
        .cwd
        .as_ref()
        .and_then(|path| bounded_path(path, &mut can_allow));
    let mut paths = Vec::new();
    for (index, path) in intent.provenance.authorized_targets().enumerate() {
        if index == MAX_PATHS {
            can_allow = false;
            break;
        }
        paths.extend(bounded_path(path, &mut can_allow));
    }
    PendingApproval {
        operation_id: Uuid::now_v7(),
        request_id: request.request_id.clone(),
        revision: request.revision,
        run: request.requesting_run_id.clone(),
        tool_use_id: bounded(&intent.tool_use_id, MAX_LABEL, &mut can_allow),
        tool_name,
        title,
        preview,
        cwd,
        paths,
        boundary: request.pending_process_boundary(),
        can_allow,
        source,
    }
}

impl PendingApproval {
    pub fn description(&self) -> String {
        let mut details = vec![format!("Tool {}", self.tool_name)];
        if let Some(cwd) = &self.cwd {
            details.push(format!("Working directory {}", cwd.display()));
        }
        if let Some(boundary) = self.boundary {
            details.push(match boundary {
                ExecutionBoundary::Direct => "Direct process execution".into(),
                ExecutionBoundary::Sandboxed => "Sandboxed process execution".into(),
            });
        }
        if let Some(preview) = &self.preview {
            details.push(preview.clone());
        }
        details.join("\n")
    }

    fn redact(&mut self, redactor: &Redactor) {
        self.tool_use_id = self
            .tool_use_id
            .take()
            .filter(|id| !id.is_empty() && redactor.scan(id).is_empty());
        for text in [&mut self.tool_name, &mut self.title] {
            let redacted = redactor.redact(text).0;
            *text = bounded(&redacted, MAX_LABEL, &mut self.can_allow).unwrap_or_default();
        }
        if let Some(text) = self.preview.take() {
            self.preview = bounded(&redactor.redact(&text).0, MAX_PREVIEW, &mut self.can_allow);
        }
        let target_count = self.paths.len();
        self.paths.retain(|path| clean_path(path, redactor));
        self.can_allow &= self.paths.len() == target_count;
        if self
            .cwd
            .as_ref()
            .is_some_and(|path| !clean_path(path, redactor))
        {
            self.cwd = None;
            self.can_allow = false;
        }
    }
}

fn clean_path(path: &std::path::Path, redactor: &Redactor) -> bool {
    path.to_str()
        .is_some_and(|text| redactor.scan(text).is_empty())
}

fn bounded(text: &str, limit: usize, complete: &mut bool) -> Option<String> {
    let fits = text.len() <= limit;
    *complete &= fits;
    fits.then(|| text.to_owned())
}

fn bounded_path(path: &std::path::Path, complete: &mut bool) -> Option<PathBuf> {
    let fits = path.is_absolute() && path.to_str().is_some_and(|text| text.len() <= MAX_LABEL);
    *complete &= fits;
    fits.then(|| path.to_owned())
}

pub(super) struct Forms {
    worker: FlowWorker,
    registries: Vec<Arc<FormRegistry>>,
    updates: Vec<watch::Receiver<Vec<PendingForm>>>,
}

pub(super) struct FormOffer {
    pub form: PendingForm,
    head: HistoryHead,
    timing: FormAnswerTiming,
    flow: FlowRef,
    registry: Arc<FormRegistry>,
}

impl FormOffer {
    pub(super) fn blocks_foreground(&self) -> bool {
        self.timing == FormAnswerTiming::Waiting
    }
}

impl Forms {
    pub fn new(worker: &FlowWorker) -> Self {
        Self::from_registries(worker, vec![worker.context().forms()])
    }

    pub fn from_registries(worker: &FlowWorker, registries: Vec<Arc<FormRegistry>>) -> Self {
        let inbox = worker.context();
        let updates = registries
            .iter()
            .map(|registry| registry.subscribe_for(inbox.deferred_form_inbox()))
            .collect();
        Self {
            worker: worker.clone(),
            registries,
            updates,
        }
    }

    pub fn pending(&self) -> Vec<FormOffer> {
        let inbox = self.worker.context().deferred_form_inbox();
        let Some(head) = inbox.history_head() else {
            return Vec::new();
        };
        let mut pending = Vec::new();
        for registry in &self.registries {
            pending.extend(registry.inspect_for_flow(
                &inbox,
                &head,
                MAX_PENDING - pending.len(),
                |form, timing| FormOffer {
                    form: form.clone(),
                    head: head.clone(),
                    timing,
                    flow: self.worker.address().clone(),
                    registry: registry.clone(),
                },
            ));
            if pending.len() >= MAX_PENDING {
                break;
            }
        }
        pending
    }

    pub async fn changed(&mut self) -> bool {
        futures::future::select_all(
            self.updates
                .iter_mut()
                .map(|update| Box::pin(update.changed())),
        )
        .await
        .0
        .is_ok()
    }

    /// Form mode describes choices with index identifiers. The submitted labels are
    /// restored from the original request, never accepted from the client.
    pub fn schema(&self, offer: &FormOffer) -> Value {
        let configured = self.worker.context().sink().redactor();
        let redactor = configured.as_deref().unwrap_or_else(|| default_redactor());
        let mut required = Vec::new();
        let mut properties = Map::new();
        for (index, question) in offer.form.form.questions.iter().enumerate() {
            let id = index.to_string();
            let title = redactor.redact(question.kind.prompt()).0;
            let property = match &question.kind {
                FormKind::Confirm { .. } => json!({ "type": "boolean", "title": title }),
                FormKind::Text { placeholder, .. } => {
                    let mut text = json!({ "type": "string", "title": title });
                    if let Some(placeholder) = placeholder {
                        text["description"] = json!(redactor.redact(placeholder).0);
                    }
                    text
                }
                FormKind::SingleSelect { options, .. } => json!({
                    "type": "string", "title": title, "oneOf": choices(options, redactor),
                }),
                FormKind::MultiSelect {
                    options, min, max, ..
                } => {
                    let mut array = json!({
                        "type": "array", "title": title, "items": { "anyOf": choices(options, redactor) },
                    });
                    if let Some(min) = min {
                        array["minItems"] = json!(min);
                    }
                    if let Some(max) = max {
                        array["maxItems"] = json!(max);
                    }
                    array
                }
            };
            required.push(id.clone());
            properties.insert(id, property);
        }
        json!({ "type": "object", "properties": properties, "required": required })
    }

    /// Missing content means decline or cancel. Present content must match every
    /// required field before the answer is submitted to the native form owner.
    pub async fn resolve(
        &self,
        offer: &FormOffer,
        content: Option<&Map<String, Value>>,
    ) -> Result<ObservedFormAnswer> {
        ensure!(
            &offer.flow == self.worker.address(),
            "Form belongs to another Flow"
        );
        let submission = if let Some(content) = content {
            let questions = &offer.form.form.questions;
            ensure!(
                content.len() == questions.len(),
                "Form answer does not match its questions"
            );
            let answers = questions
                .iter()
                .enumerate()
                .map(|(index, question)| answer(&question.kind, content.get(&index.to_string())?))
                .collect::<Option<Vec<_>>>()
                .context("Invalid form answer")?;
            FormSubmission::Submitted { answers }
        } else {
            FormSubmission::Rejected
        };
        ensure!(
            offer.form.form.accepts(&submission),
            "Form answer does not match its constraints"
        );
        Ok(offer
            .registry
            .submit_for_flow(
                &self.worker,
                &offer.form.form_id,
                offer.head.clone(),
                offer.timing,
                submission,
            )
            .await?)
    }
}

fn choices(options: &[String], redactor: &Redactor) -> Vec<Value> {
    options.iter().enumerate().map(|(index, option)| {
        json!({ "const": index.to_string(), "title": redactor.redact(option).0 })
    }).collect()
}

fn answer(kind: &FormKind, value: &Value) -> Option<FormAnswer> {
    Some(match kind {
        FormKind::Confirm { .. } => FormAnswer::Confirmed {
            value: value.as_bool()?,
        },
        FormKind::Text { .. } => FormAnswer::TextEntered {
            text: value.as_str()?.to_owned(),
        },
        FormKind::SingleSelect { options, .. } => {
            let index = value.as_str()?.parse().ok()?;
            FormAnswer::Selected {
                index,
                label: options.get(index)?.clone(),
            }
        }
        FormKind::MultiSelect { options, .. } => {
            let indices = value
                .as_array()?
                .iter()
                .map(|entry| entry.as_str()?.parse().ok())
                .collect::<Option<Vec<usize>>>()?;
            let mut unique = std::collections::BTreeSet::new();
            let labels = indices
                .iter()
                .map(|&index| options.get(index).filter(|_| unique.insert(index)).cloned())
                .collect::<Option<Vec<_>>>()?;
            FormAnswer::MultiSelected { indices, labels }
        }
    })
}
