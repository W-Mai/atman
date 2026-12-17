//! Quick Ask uses the authenticated requester and the source Session configuration.

use std::{io, num::NonZeroUsize, sync::Arc};

use anyhow::{Context, Result, ensure};
use atman_proto::{
    JsonRpcError,
    composer::FlowComposerRequest,
    execution::FlowExecutionPhase,
    flows::FlowAddress,
    flows::SubmittedUserContent,
    history::{HistoryHead, HistorySource},
    methods::Method,
    questions::*,
};
use atman_rt::{InstanceActivity, InstanceState, TurnPhase};
use atman_runtime::{
    flow_runtime::question::{self as runtime, QuestionPreparation, QuestionRequest},
    flow_store::{
        FlowRef,
        control::{ControlAction, ExecutionControlObservation},
        input_observation::{InputDisposition, InputObservation},
        local_operator::LocalOperator,
        position::{FlowPosition, TransientPosition},
        retention::RetentionReceipt,
        source_capture::SourceSelection,
    },
    provider::ReasoningSelection,
    user_input::controls::InputControlSource,
};
use serde_json::Value;
use uuid::Uuid;

use super::{
    Request, SessionService, address, composer, conversation, core_address, events, execution,
    human, wire,
};
use crate::DaemonState;

const TRANSCRIPT_WIRE_BYTES: usize = 768 * 1024;
static TRANSCRIPT_READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);

type Authorization = Arc<dyn Fn(&FlowRef) -> io::Result<()> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Actor {
    user: Uuid,
    authorize: Option<Authorization>,
}

impl Actor {
    pub(crate) fn device(
        user: Uuid,
        authorize: impl Fn(&FlowRef) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            user,
            authorize: Some(Arc::new(authorize)),
        }
    }

    pub(super) fn local(user: Uuid) -> Self {
        Self {
            user,
            authorize: None,
        }
    }

    fn check(&self, source: &FlowRef) -> io::Result<()> {
        self.authorize
            .as_ref()
            .map_or(Ok(()), |authorize| authorize(source))
    }
}

pub(super) async fn dispatch(
    state: &Arc<DaemonState>,
    request: Request,
    actor: Actor,
) -> Result<Value> {
    match request {
        Request::QuestionStatus(request) => status(state, request, actor.user).await,
        Request::QuestionTranscript(request) => transcript(state, request, actor.user).await,
        Request::QuestionImage(request) => image(state, request, actor.user).await,
        Request::QuestionObserve(request) => observe(state, request, actor.user).await,
        Request::QuestionFollowupStatus(request) => {
            followup_status(state, request, actor.user).await
        }
        Request::QuestionExecution(request) => observe_execution(state, request, actor.user).await,
        Request::QuestionDiscardStatus(request) => discard_status(state, request, actor.user),
        Request::QuestionRefreshStatus(request) => refresh_status(state, request, actor.user).await,
        Request::QuestionKeepStatus(request) => keep_status(state, request, actor.user),
        Request::QuestionModelCheck(request) => check_model(state, request, actor.user).await,
        Request::QuestionModelOptions(request) => model_options(state, request, actor.user).await,
        Request::QuestionPromptSuggestion(request) => {
            prompt_suggestion(state, request, actor.user).await
        }
        Request::QuestionStart(request) => {
            super::service(state)
                .start_question(state, request, actor)
                .await
        }
        Request::QuestionFollowup(request) => {
            super::service(state)
                .question_followup(request, actor)
                .await
        }
        Request::QuestionStop(request) => super::service(state).stop_question(request, actor).await,
        Request::QuestionDiscard(request) => {
            super::service(state).discard_question(request, actor).await
        }
        Request::QuestionRefresh(request) => {
            super::service(state)
                .refresh_question(state, request, actor)
                .await
        }
        Request::QuestionKeep(request) => super::service(state).keep_question(request, actor).await,
        Request::QuestionKeepInstalled(request) => {
            super::service(state)
                .install_kept_question(request, actor)
                .await
        }
        _ => unreachable!("expected a validated Quick Ask request"),
    }
}

pub(crate) struct DeviceQuestion(Request);

impl DeviceQuestion {
    pub(crate) fn supports(method: Method) -> bool {
        matches!(
            method,
            Method::QuestionStart
                | Method::QuestionStatus
                | Method::QuestionTranscript
                | Method::QuestionImage
                | Method::QuestionObserve
                | Method::QuestionFollowup
                | Method::QuestionFollowupStatus
                | Method::QuestionExecution
                | Method::QuestionStop
                | Method::QuestionDiscard
                | Method::QuestionDiscardStatus
                | Method::QuestionRefresh
                | Method::QuestionRefreshStatus
                | Method::QuestionKeep
                | Method::QuestionKeepStatus
                | Method::QuestionKeepInstalled
                | Method::QuestionModelCheck
                | Method::QuestionModelOptions
                | Method::QuestionPromptSuggestion
        )
    }

    pub(crate) fn parse(method: Method, params: Value) -> Result<Self, JsonRpcError> {
        Request::parse(method, params).map(Self)
    }

    pub(crate) fn source(&self) -> &FlowAddress {
        self.0
            .question_source()
            .expect("validated Quick Ask request")
    }

    pub(crate) fn includes_images(&self) -> bool {
        match &self.0 {
            Request::QuestionStart(request) => !request.user.images.is_empty(),
            Request::QuestionFollowup(request) => !request.user.images.is_empty(),
            _ => false,
        }
    }

    pub(crate) fn writes(&self) -> bool {
        self.0.question_writes()
    }

    pub(crate) async fn dispatch(
        self,
        state: &Arc<DaemonState>,
        actor: Actor,
        forwarded: bool,
    ) -> Result<Value> {
        let source = core_address(self.source().clone());
        if matches!(
            &self.0,
            Request::QuestionStatus(QuestionStatusRequest {
                owner_generation: None,
                ..
            }) | Request::QuestionModelOptions(QuestionModelOptionsRequest { question: None, .. })
        ) {
            ensure!(!state.is_stopping(), "daemon is stopping");
            let service = super::service(state);
            let _operation = service.host.retain_host_operation()?;
            if !forwarded && !service.host.sessions().contains(&source.session_id.0) {
                service
                    .host
                    .open_session(state.data_dir(), source.session_id.0)
                    .await?;
            }
            if matches!(&self.0, Request::QuestionModelOptions(_)) {
                let worker = service.host.flow(&source).await?;
                ensure!(
                    !worker.is_transient(),
                    "Quick Ask requires a committed source Flow"
                );
            }
        }
        if self.writes() {
            ensure!(!state.is_stopping(), "daemon is stopping");
        }
        dispatch(state, self.0, actor).await
    }
}

pub(super) fn validate_start(request: &StartQuestionRequest) -> Result<(), JsonRpcError> {
    validate_identity(&request.identity, Some(request.owner_generation))?;
    validate_source(
        &request.identity.source,
        &request.expected_head,
        &request.observed,
    )?;
    validate_prompt(&request.user, &request.model, request.effort.as_deref())
}

fn validate_source(
    flow: &FlowAddress,
    head: &HistoryHead,
    source: &HistorySource,
) -> Result<(), JsonRpcError> {
    let position = &source.cursor;
    if &source.flow != flow
        || source.branch != head.branch
        || source.branch.is_nil()
        || position.journal_id != source.flow.instance_id
        || position.sequence == 0
        || position.digest.len() != 64
        || !position.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(JsonRpcError::invalid_params(
            "Quick Ask requires the exact displayed source",
        ));
    }
    Ok(())
}

fn validate_prompt(
    user: &SubmittedUserContent,
    model: &str,
    effort: Option<&str>,
) -> Result<(), JsonRpcError> {
    validate_model(model, effort)?;
    if user.text.trim().is_empty() && user.images.is_empty() && user.quote.is_none() {
        return Err(JsonRpcError::invalid_params(
            "Quick Ask requires authored content",
        ));
    }
    Ok(())
}

fn validate_model(model: &str, effort: Option<&str>) -> Result<(), JsonRpcError> {
    if model.trim().is_empty() || model.len() > 512 {
        return Err(JsonRpcError::invalid_params(
            "Quick Ask model must contain 1 to 512 bytes",
        ));
    }
    if let Some(effort) = effort
        && (effort.len() > 128 || effort.parse::<ReasoningSelection>().is_err())
    {
        return Err(JsonRpcError::invalid_params("invalid Quick Ask effort"));
    }
    Ok(())
}

pub(super) fn validate_identity(
    identity: &QuestionIdentity,
    owner: Option<Uuid>,
) -> Result<(), JsonRpcError> {
    if identity.source.session_id.0.is_nil()
        || identity.source.instance_id.is_nil()
        || identity.question_id.is_nil()
        || identity.request_id.is_nil()
        || identity.question_id == identity.request_id
        || identity.question_id == identity.source.instance_id
        || owner.is_some_and(|owner| owner.is_nil())
    {
        return Err(JsonRpcError::invalid_params("invalid Quick Ask identity"));
    }
    Ok(())
}

pub(super) fn validate_transcript(
    request: &ReadQuestionTranscriptRequest,
) -> Result<(), JsonRpcError> {
    validate_identity(&request.identity, Some(request.owner_generation))?;
    if request.host_generation.is_nil()
        || !(1..=32).contains(&request.limit)
        || request.after.as_ref().is_some_and(|position| {
            !matches_position(&request.identity, request.host_generation, position)
        })
    {
        return Err(JsonRpcError::invalid_params(
            "invalid temporary Quick Ask transcript boundary",
        ));
    }
    Ok(())
}

pub(super) fn validate_image(request: &ReadQuestionImageRequest) -> Result<(), JsonRpcError> {
    let locator = &request.locator;
    validate_target(&locator.question, None)?;
    if !matches_position(
        &locator.question.identity,
        locator.question.host_generation,
        &locator.position,
    ) || locator.item.commit != locator.position.sequence
        || locator.item.item != 0
    {
        return Err(JsonRpcError::invalid_params(
            "image requires an observed Quick Ask message part",
        ));
    }
    Ok(())
}

pub(super) fn validate_observation(
    request: &ReadQuestionObservationRequest,
) -> Result<(), JsonRpcError> {
    validate_transcript(&request.page)?;
    if request.known.as_ref().is_some_and(|known| {
        known.host_generation != request.page.host_generation || known.worker_incarnation.is_nil()
    }) {
        return Err(JsonRpcError::invalid_params(
            "invalid temporary Quick Ask draft edition",
        ));
    }
    Ok(())
}

pub(super) fn validate_target(
    question: &QuestionTarget,
    request: Option<Uuid>,
) -> Result<(), JsonRpcError> {
    validate_identity(&question.identity, Some(question.owner_generation))?;
    if question.host_generation.is_nil()
        || request.is_some_and(|request| {
            request.is_nil()
                || request == question.identity.request_id
                || request == question.identity.question_id
        })
    {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask operation identity",
        ));
    }
    Ok(())
}

pub(super) fn validate_followup(request: &QuestionFollowupRequest) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, Some(request.followup_request_id))?;
    if !matches_position(
        &question.identity,
        question.host_generation,
        &request.observed,
    ) {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask follow-up position",
        ));
    }
    validate_prompt(&request.user, &request.model, request.effort.as_deref())
}

pub(super) fn validate_stop(request: &QuestionStopRequest) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, Some(request.stop_request_id))?;
    let lease = &request.lease;
    if lease.flow.session_id != question.identity.source.session_id
        || lease.flow.instance_id != question.identity.question_id
        || lease.turn.is_nil()
        || lease.run.is_nil()
    {
        return Err(JsonRpcError::invalid_params(
            "Quick Ask stop requires the observed question turn",
        ));
    }
    Ok(())
}

pub(super) fn validate_discard(request: &QuestionDiscardRequest) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, Some(request.discard_request_id))?;
    if !matches_position(
        &question.identity,
        question.host_generation,
        &request.observed,
    ) {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask discard position",
        ));
    }
    Ok(())
}

pub(super) fn validate_refresh(request: &QuestionRefreshRequest) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, Some(request.refresh_request_id))?;
    if !matches_position(
        &question.identity,
        question.host_generation,
        &request.expected,
    ) {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask refresh position",
        ));
    }
    validate_source(
        &question.identity.source,
        &request.source_head,
        &request.observed_source,
    )?;
    validate_model(&request.model, request.effort.as_deref())
}

pub(super) fn validate_keep(request: &QuestionKeepRequest) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, Some(request.keep_request_id))?;
    if !matches_position(
        &question.identity,
        question.host_generation,
        &request.expected,
    ) {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask Keep position",
        ));
    }
    Ok(())
}

pub(super) fn validate_model_check(
    request: &QuestionModelCheckRequest,
) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, None)?;
    if !matches_position(
        &question.identity,
        question.host_generation,
        &request.expected,
    ) {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask model check position",
        ));
    }
    validate_model(&request.model, request.effort.as_deref())
}

async fn check_model(
    state: &DaemonState,
    request: QuestionModelCheckRequest,
    user: Uuid,
) -> Result<Value> {
    let service = state
        .session_service
        .get()
        .ok_or_else(|| anyhow::anyhow!("Quick Ask host is unavailable"))?;
    let effort = parse_effort(request.effort.as_deref())?;
    let budget = service
        .host
        .check_question_model(
            &core_target(&request.question),
            LocalOperator::new(user),
            core_position(request.expected.clone()),
            &request.model,
            effort.as_ref(),
        )
        .await?;
    Ok(serde_json::to_value(QuestionModelCheckResponse {
        question: request.question,
        checked: request.expected,
        model: budget.model,
    })?)
}

pub(super) fn validate_model_options(
    request: &QuestionModelOptionsRequest,
) -> Result<(), JsonRpcError> {
    if request.flow.session_id.0.is_nil() || request.flow.instance_id.is_nil() {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask model source",
        ));
    }
    if let Some(question) = &request.question {
        validate_target(question, None)?;
        if question.identity.source != request.flow {
            return Err(JsonRpcError::invalid_params(
                "Quick Ask model source changed",
            ));
        }
    }
    composer::validate(&FlowComposerRequest {
        flow: request.flow.clone(),
        model: Some(request.model.clone()),
        reasoning: request.reasoning.clone(),
        catalog_query: request.catalog_query.clone(),
    })
}

async fn model_options(
    state: &DaemonState,
    request: QuestionModelOptionsRequest,
    user: Uuid,
) -> Result<Value> {
    let service = state
        .session_service
        .get()
        .context("Quick Ask host is unavailable")?;
    let reasoning = request
        .reasoning
        .map(composer::core_reasoning)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let snapshot = if let Some(question) = &request.question {
        service
            .host
            .question_model_options(
                &core_target(question),
                LocalOperator::new(user),
                request.model,
                reasoning,
                request.catalog_query,
            )
            .await?
    } else {
        let flow = core_address(request.flow.clone());
        let session = service.host.session(flow.session_id.0)?;
        let worker = session
            .loaded_flow(&flow.instance_id)
            .filter(|worker| !worker.is_transient())
            .context("Quick Ask model options require the loaded source Flow")?;
        let source = InputControlSource::for_flow(&session, &worker).await?;
        let snapshot = source
            .question_models(request.model, reasoning, request.catalog_query)
            .await?;
        let context = worker.context();
        ensure!(
            session
                .loaded_flow(&flow.instance_id)
                .is_some_and(|current| Arc::ptr_eq(&context, &current.context())),
            "Quick Ask source detached during model observation"
        );
        snapshot
    };
    Ok(serde_json::to_value(QuestionModelOptionsResponse {
        flow: request.flow,
        question: request.question,
        model: composer::model(snapshot.model),
        catalog: snapshot.catalog.map(composer::catalog),
    })?)
}

pub(super) fn validate_prompt_suggestion(
    request: &QuestionPromptSuggestionRequest,
) -> Result<(), JsonRpcError> {
    let question = &request.question;
    validate_target(question, None)?;
    if !matches_position(
        &question.identity,
        question.host_generation,
        &request.observed,
    ) {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask prompt suggestion position",
        ));
    }
    Ok(())
}

async fn prompt_suggestion(
    state: &Arc<DaemonState>,
    request: QuestionPromptSuggestionRequest,
    user: Uuid,
) -> Result<Value> {
    let suggestion = if state.is_stopping() {
        None
    } else if let Some(service) = state.session_service.get() {
        if let Some((session, worker)) = service
            .host
            .loaded_question(&core_target(&request.question), user)
            .await?
        {
            super::prompt_suggestion::generate_for_loaded(
                state,
                service,
                &session,
                &worker,
                atman_runtime::prompt_suggestion::FreshnessKey::Transient(
                    FlowPosition::Transient {
                        transient: core_position(request.observed.clone()),
                    },
                ),
            )
            .await
        } else {
            None
        }
    } else {
        None
    };
    Ok(serde_json::to_value(QuestionPromptSuggestionResponse {
        question: request.question,
        observed: request.observed,
        suggestion,
    })?)
}

pub(super) fn validate_keep_installed(
    request: &QuestionKeepInstalledRequest,
) -> Result<(), JsonRpcError> {
    validate_target(&request.question, Some(request.keep_request_id))?;
    let installed = &request.installed;
    if installed.journal_id != request.question.identity.question_id
        || installed.sequence == 0
        || installed.digest.len() != 64
        || !installed
            .digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(JsonRpcError::invalid_params(
            "invalid Quick Ask installed position",
        ));
    }
    Ok(())
}

fn matches_position(identity: &QuestionIdentity, host: Uuid, position: &QuestionPosition) -> bool {
    position.host_generation == host
        && position.flow_id == identity.question_id
        && position.sequence > 0
        && position.digest.len() == 64
        && position.digest.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn transcript(
    state: &DaemonState,
    request: ReadQuestionTranscriptRequest,
    user: Uuid,
) -> Result<Value> {
    let (page, _) = read_transcript(state, request, None, user).await?;
    Ok(serde_json::to_value(page)?)
}

async fn image(
    state: &DaemonState,
    request: ReadQuestionImageRequest,
    user: Uuid,
) -> Result<Value> {
    use ReadQuestionImageResponse as Reply;
    use runtime::QuestionImageState as Read;

    let Some(service) = state.session_service.get() else {
        return Ok(serde_json::to_value(Reply::Retired)?);
    };
    let locator = request.locator;
    let request = runtime::QuestionImageRequest {
        target: core_target(&locator.question),
        user,
        position: core_position(locator.position.clone()),
        item: conversation::core_item(locator.item),
        part: locator.part,
    };
    let shutdown = state.shutdown_signal();
    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => Read::Retired,
        observed = service.host.read_question_image(request) => observed?,
    };
    let reply = match result {
        Read::Ready { media_type, bytes } => {
            let (media_type, data_base64) = conversation::image_payload(&media_type, &bytes)
                .context("Unsupported retained image type")?;
            Reply::Ready {
                locator: Box::new(locator),
                media_type,
                data_base64,
            }
        }
        Read::Capacity {
            required_at_least,
            allowed,
        } => Reply::Capacity {
            required_at_least,
            allowed,
        },
        Read::ByteLimit { allowed } => Reply::ByteLimit { allowed },
        Read::ReadersBusy => Reply::ReadersBusy,
        Read::Unavailable => Reply::Unavailable,
        Read::Retired => Reply::Retired,
    };
    Ok(serde_json::to_value(reply)?)
}

async fn observe(
    state: &DaemonState,
    request: ReadQuestionObservationRequest,
    user: Uuid,
) -> Result<Value> {
    let drafts = runtime::QuestionDraftRead {
        known: request
            .known
            .map(|known| (known.worker_incarnation, known.revision)),
    };
    let (page, drafts) = read_transcript(state, request.page, Some(drafts), user).await?;
    Ok(serde_json::to_value(ReadQuestionObservationResponse {
        page,
        drafts,
    })?)
}

async fn read_transcript(
    state: &DaemonState,
    request: ReadQuestionTranscriptRequest,
    drafts: Option<runtime::QuestionDraftRead>,
    user: Uuid,
) -> Result<(
    ReadQuestionTranscriptResponse,
    Option<QuestionDraftSnapshot>,
)> {
    let mut response = ReadQuestionTranscriptResponse {
        identity: request.identity,
        owner_generation: request.owner_generation,
        host_generation: request.host_generation,
        transcript: QuestionTranscriptState::Retired,
    };
    let Some(service) = state.session_service.get() else {
        return Ok((response, None));
    };
    let Ok(_reader) = TRANSCRIPT_READERS.try_acquire() else {
        response.transcript = QuestionTranscriptState::ReadersBusy;
        return Ok((response, None));
    };
    let shutdown = state.shutdown_signal();
    let request = runtime::QuestionTranscriptRequest {
        identity: core_identity(&response.identity),
        user,
        owner_generation: response.owner_generation,
        host_generation: response.host_generation,
        after: request.after.map(core_position),
        limit: NonZeroUsize::new(request.limit as usize).expect("validated Quick Ask limit"),
        wait: request.wait,
    };
    let (observed, drafts) = tokio::select! {
        biased;
        _ = shutdown.cancelled() => (runtime::QuestionTranscriptState::Retired, None),
        observed = service.host.read_question_observation(request, drafts) => observed?,
    };
    response.transcript = match observed {
        runtime::QuestionTranscriptState::Unavailable => QuestionTranscriptState::Unavailable,
        runtime::QuestionTranscriptState::Retired => QuestionTranscriptState::Retired,
        runtime::QuestionTranscriptState::Capacity {
            required_at_least,
            allowed,
        } => QuestionTranscriptState::Capacity {
            required_at_least,
            allowed,
        },
        runtime::QuestionTranscriptState::Ready(page) => project_page(page)?,
    };
    let bytes = serde_json::to_vec(&response)?;
    if bytes.len() > TRANSCRIPT_WIRE_BYTES {
        response.transcript = QuestionTranscriptState::Capacity {
            required_at_least: bytes.len(),
            allowed: TRANSCRIPT_WIRE_BYTES,
        };
        return Ok((response, None));
    }
    let drafts = drafts.map(super::live::project_question).transpose()?;
    Ok((response, drafts))
}

/// Batches are oldest first, so a result names the nearest earlier call across batches.
pub(super) fn project_page(
    page: atman_runtime::flow_store::position::FlowPage<
        atman_runtime::flow_store::branches::ConversationItem,
    >,
) -> Result<QuestionTranscriptState> {
    let mut tools = std::collections::HashMap::new();
    Ok(QuestionTranscriptState::Ready {
        batches: page
            .batches
            .into_iter()
            .map(|batch| {
                Ok(QuestionTranscriptBatch {
                    receipt: transcript_position(batch.receipt)?,
                    items: batch
                        .facts
                        .into_iter()
                        .map(|item| {
                            let shown = conversation::Shown {
                                source_parts: true,
                                tool_input: false,
                                redactor: conversation::builtin_redactor(),
                            };
                            conversation::project_item(item, shown, None, &mut tools)
                        })
                        .collect(),
                })
            })
            .collect::<Result<_>>()?,
        next: page.next.map(transcript_position).transpose()?,
        has_more: page.has_more,
    })
}

pub(super) fn transcript_position(position: FlowPosition) -> Result<QuestionPosition> {
    match position {
        FlowPosition::Transient { transient } => Ok(question_position(transient)),
        FlowPosition::Durable(_) => {
            anyhow::bail!("Quick Ask transcript no longer has a temporary position")
        }
    }
}

async fn status(state: &DaemonState, request: QuestionStatusRequest, user: Uuid) -> Result<Value> {
    let identity = core_identity(&request.identity);
    let observed = if let Some(service) = state.session_service.get() {
        service
            .host
            .observe_question_start(&identity, user, request.owner_generation)
            .await?
    } else {
        runtime::QuestionStartObservation {
            owner_generation: None,
            state: if request.owner_generation.is_some() {
                runtime::QuestionStartState::Retired
            } else {
                runtime::QuestionStartState::Unseen
            },
        }
    };
    let attempt = match observed.state {
        runtime::QuestionStartState::Unseen => QuestionStartState::Unseen,
        runtime::QuestionStartState::Preparing => QuestionStartState::Preparing,
        runtime::QuestionStartState::Retryable => QuestionStartState::Retryable,
        runtime::QuestionStartState::Accepted(receipt) => QuestionStartState::Accepted {
            receipt: Box::new(start_receipt(*receipt)),
        },
        runtime::QuestionStartState::Retired => QuestionStartState::Retired,
    };
    Ok(serde_json::to_value(QuestionStatusResponse {
        identity: request.identity,
        owner_generation: observed.owner_generation,
        attempt,
    })?)
}

async fn followup_status(
    state: &DaemonState,
    request: QuestionFollowupStatusRequest,
    user: Uuid,
) -> Result<Value> {
    let followup = if let Some(service) = state.session_service.get() {
        service
            .host
            .observe_question_followup(
                &core_target(&request.question),
                LocalOperator::new(user),
                request.followup_request_id,
            )
            .await?
    } else {
        runtime::QuestionFollowupState::Retired
    };
    let followup = match followup {
        runtime::QuestionFollowupState::Unavailable => QuestionFollowupState::Unavailable,
        runtime::QuestionFollowupState::Retired => QuestionFollowupState::Retired,
        runtime::QuestionFollowupState::Unseen => QuestionFollowupState::Unseen,
        runtime::QuestionFollowupState::Observed(input) => QuestionFollowupState::Observed {
            observation: Box::new(input_observation(*input)?),
        },
    };
    Ok(serde_json::to_value(QuestionFollowupStatusResponse {
        question: request.question,
        followup_request_id: request.followup_request_id,
        followup,
    })?)
}

async fn observe_execution(
    state: &DaemonState,
    request: QuestionExecutionRequest,
    user: Uuid,
) -> Result<Value> {
    let execution = if let Some(service) = state.session_service.get() {
        service
            .host
            .observe_question_execution(
                &core_target(&request.question),
                LocalOperator::new(user),
                request.stop_request_id,
            )
            .await?
    } else {
        runtime::QuestionExecutionState::Retired
    };
    let execution = match execution {
        runtime::QuestionExecutionState::Unavailable => QuestionExecutionState::Unavailable,
        runtime::QuestionExecutionState::Retired => QuestionExecutionState::Retired,
        runtime::QuestionExecutionState::Observed(observed) => QuestionExecutionState::Observed {
            observation: Box::new(execution_observation(*observed, state.is_stopping())?),
        },
    };
    Ok(serde_json::to_value(QuestionExecutionResponse {
        question: request.question,
        stop_request_id: request.stop_request_id,
        execution,
    })?)
}

fn discard_status(
    state: &DaemonState,
    request: QuestionDiscardStatusRequest,
    user: Uuid,
) -> Result<Value> {
    let discard = if let Some(service) = state.session_service.get() {
        service.host.observe_question_discard(
            &core_target(&request.question),
            LocalOperator::new(user),
            request.discard_request_id,
        )?
    } else {
        runtime::QuestionDiscardState::Retired
    };
    Ok(serde_json::to_value(QuestionDiscardResponse {
        question: request.question,
        discard_request_id: request.discard_request_id,
        discard: match discard {
            runtime::QuestionDiscardState::Unseen => QuestionDiscardState::Unseen,
            runtime::QuestionDiscardState::Draining => QuestionDiscardState::Draining,
            runtime::QuestionDiscardState::Retryable => QuestionDiscardState::Retryable,
            runtime::QuestionDiscardState::Discarded => QuestionDiscardState::Discarded,
            runtime::QuestionDiscardState::Retired => QuestionDiscardState::Retired,
        },
    })?)
}

fn execution_observation(
    observed: ExecutionControlObservation,
    stopping: bool,
) -> Result<QuestionExecutionObservation> {
    let execution = &observed.execution;
    let stoppable = match execution.state() {
        InstanceState::Open(InstanceActivity::Active(active))
            if !stopping && active.phase != TurnPhase::Cancelling =>
        {
            Some(wire::input_turn(&active.lease))
        }
        _ => None,
    };
    let stop = observed
        .control
        .filter(|record| record.action == ControlAction::CancelTurn)
        .map(|record| -> Result<_> {
            Ok(QuestionStopReceipt {
                accepted: transcript_position(record.accepted)?,
                applied: record.applied.map(transcript_position).transpose()?,
            })
        })
        .transpose()?;
    Ok(QuestionExecutionObservation {
        cursor: transcript_position(observed.cursor)?,
        revision: execution.revision(),
        phase: FlowExecutionPhase::observe(execution.state(), true),
        stoppable,
        stop,
    })
}

fn input_observation(input: InputObservation) -> Result<QuestionInputObservation> {
    Ok(QuestionInputObservation {
        message_id: input.message_id,
        accepted: transcript_position(input.accepted)?,
        observed_receipt: transcript_position(input.observed_receipt)?,
        input: match input.input {
            InputDisposition::Pending => QuestionInputConsumption::Pending,
            InputDisposition::Cancelled { receipt } => QuestionInputConsumption::Cancelled {
                receipt: transcript_position(receipt)?,
            },
            InputDisposition::Committed { receipt, lease } => QuestionInputConsumption::Committed {
                receipt: transcript_position(receipt)?,
                lease: wire::input_turn(&lease),
            },
        },
    })
}

fn core_identity(identity: &QuestionIdentity) -> runtime::QuestionIdentity {
    runtime::QuestionIdentity {
        source: core_address(identity.source.clone()),
        question: identity.question_id,
        request: identity.request_id,
    }
}

fn core_target(target: &QuestionTarget) -> runtime::QuestionTarget {
    runtime::QuestionTarget {
        identity: core_identity(&target.identity),
        owner_generation: target.owner_generation,
        host_generation: target.host_generation,
    }
}

async fn refresh_status(
    state: &DaemonState,
    request: QuestionRefreshStatusRequest,
    user: Uuid,
) -> Result<Value> {
    let refresh = if let Some(service) = state.session_service.get() {
        service
            .host
            .observe_question_refresh(
                &core_target(&request.question),
                LocalOperator::new(user),
                request.refresh_request_id,
            )
            .await?
    } else {
        runtime::QuestionRefreshState::Retired
    };
    let refresh = match refresh {
        runtime::QuestionRefreshState::Unseen => QuestionRefreshState::Unseen,
        runtime::QuestionRefreshState::Unavailable => QuestionRefreshState::Unavailable,
        runtime::QuestionRefreshState::Retired => QuestionRefreshState::Retired,
        runtime::QuestionRefreshState::Applied(receipt) => QuestionRefreshState::Applied {
            receipt: Box::new(refresh_receipt(*receipt)?),
        },
    };
    Ok(serde_json::to_value(QuestionRefreshStatusResponse {
        question: request.question,
        refresh_request_id: request.refresh_request_id,
        refresh,
    })?)
}

fn keep_status(
    state: &DaemonState,
    request: QuestionKeepStatusRequest,
    user: Uuid,
) -> Result<Value> {
    let keep = if let Some(service) = state.session_service.get() {
        service.host.observe_question_keep(
            &core_target(&request.question),
            LocalOperator::new(user),
            request.keep_request_id,
        )?
    } else {
        runtime::QuestionKeepState::Retired
    };
    keep_response(request.question, request.keep_request_id, keep)
}

impl SessionService {
    async fn keep_question(&self, request: QuestionKeepRequest, actor: Actor) -> Result<Value> {
        let source = core_address(request.question.identity.source.clone());
        let keep = self
            .host
            .keep_question_authorized(
                &core_target(&request.question),
                LocalOperator::new(actor.user),
                request.keep_request_id,
                core_position(request.expected),
                move || actor.check(&source),
            )
            .await?;
        keep_response(request.question, request.keep_request_id, keep)
    }

    async fn install_kept_question(
        &self,
        request: QuestionKeepInstalledRequest,
        actor: Actor,
    ) -> Result<Value> {
        let source = core_address(request.question.identity.source.clone());
        let keep = self
            .host
            .install_kept_question_authorized(
                &core_target(&request.question),
                LocalOperator::new(actor.user),
                request.keep_request_id,
                events::receipt(request.installed),
                move || actor.check(&source),
            )
            .await?;
        keep_response(request.question, request.keep_request_id, keep)
    }

    async fn refresh_question(
        &self,
        state: &Arc<DaemonState>,
        request: QuestionRefreshRequest,
        actor: Actor,
    ) -> Result<Value> {
        let source = core_address(request.question.identity.source.clone());
        let target = core_target(&request.question);
        let receipt = self
            .host
            .refresh_observed_question_authorized(
                &target,
                LocalOperator::new(actor.user),
                runtime::QuestionRefreshRequest {
                    id: request.refresh_request_id,
                    question: target.address(),
                    expected: FlowPosition::Transient {
                        transient: core_position(request.expected),
                    },
                    source: core_source(request.observed_source),
                    model: request.model,
                    effort: parse_effort(request.effort.as_deref())?,
                },
                wire::core_head(request.source_head),
                self.question_preparation(state, &target.identity.source),
                move || actor.check(&source),
            )
            .await?;
        Ok(serde_json::to_value(QuestionRefreshResponse {
            question: request.question,
            refresh_request_id: request.refresh_request_id,
            receipt: refresh_receipt(receipt)?,
        })?)
    }

    async fn discard_question(
        &self,
        request: QuestionDiscardRequest,
        actor: Actor,
    ) -> Result<Value> {
        let source = core_address(request.question.identity.source.clone());
        self.host
            .discard_question_authorized(
                &core_target(&request.question),
                LocalOperator::new(actor.user),
                request.discard_request_id,
                core_position(request.observed),
                move || actor.check(&source),
            )
            .await?;
        Ok(serde_json::to_value(QuestionDiscardResponse {
            question: request.question,
            discard_request_id: request.discard_request_id,
            discard: QuestionDiscardState::Discarded,
        })?)
    }

    async fn stop_question(&self, request: QuestionStopRequest, actor: Actor) -> Result<Value> {
        let source = core_address(request.question.identity.source.clone());
        let accepted = self
            .host
            .stop_question_turn_authorized(
                &core_target(&request.question),
                LocalOperator::new(actor.user),
                request.stop_request_id,
                request.expected_revision,
                wire::core_turn(request.lease),
                move || actor.check(&source),
            )
            .await?;
        Ok(serde_json::to_value(QuestionStopResponse {
            question: request.question,
            stop_request_id: request.stop_request_id,
            accepted: transcript_position(accepted)?,
        })?)
    }

    async fn question_followup(
        &self,
        request: QuestionFollowupRequest,
        actor: Actor,
    ) -> Result<Value> {
        let source = core_address(request.question.identity.source.clone());
        let accepted = self
            .host
            .submit_question_followup_authorized(
                &core_target(&request.question),
                LocalOperator::new(actor.user),
                runtime::QuestionFollowupRequest {
                    request_id: request.followup_request_id,
                    observed: core_position(request.observed),
                    content: human::authored_content(request.user)?,
                    model: request.model,
                    effort: parse_effort(request.effort.as_deref())?,
                },
                move || actor.check(&source),
            )
            .await?;
        Ok(serde_json::to_value(QuestionFollowupResponse {
            question: request.question,
            followup_request_id: request.followup_request_id,
            message_id: accepted.message_id,
            accepted: transcript_position(accepted.receipt)?,
        })?)
    }

    async fn start_question(
        &self,
        state: &Arc<DaemonState>,
        request: StartQuestionRequest,
        actor: Actor,
    ) -> Result<Value> {
        let flow = core_address(request.identity.source.clone());
        let effort = parse_effort(request.effort.as_deref())?;
        let ask = QuestionRequest {
            id: request.identity.question_id,
            request_id: request.identity.request_id,
            source: core_source(request.observed),
            user: actor.user,
            content: human::authored_content(request.user)?,
            model: request.model,
            effort,
        };
        let authorized = flow.clone();
        let receipt = self
            .host
            .start_observed_question(
                request.owner_generation,
                ask,
                wire::core_head(request.expected_head),
                self.question_preparation(state, &flow),
                move |candidate| {
                    if candidate != &authorized {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Quick Ask source changed",
                        ));
                    }
                    actor.check(candidate)
                },
            )
            .await?;
        Ok(serde_json::to_value(StartQuestionResponse {
            identity: request.identity,
            owner_generation: request.owner_generation,
            receipt: start_receipt(receipt),
        })?)
    }

    async fn question_preparation(
        &self,
        state: &Arc<DaemonState>,
        flow: &FlowRef,
    ) -> Result<QuestionPreparation> {
        let session = self.session(flow.session_id.0)?;
        let snapshot = session.snapshot().await?;
        let worker = self.host.flow(flow).await?;
        ensure!(
            !worker.is_transient() && !worker.is_stopped(),
            "Quick Ask source is unavailable"
        );
        let project = worker.project().await?;
        let descriptor = &snapshot.catalog.descriptor;
        let config = execution::config(descriptor)?;
        let executor = self
            .executor(
                state,
                descriptor,
                project.as_ref(),
                execution::launcher_home(state),
            )
            .await?;
        QuestionPreparation::for_installed_entry(
            config,
            project,
            executor,
            execution::YIELD_INTERVAL,
        )
        .await
    }
}

fn core_source(source: HistorySource) -> SourceSelection {
    SourceSelection {
        flow: core_address(source.flow),
        branch: source.branch.into(),
        cursor: events::receipt(source.cursor),
    }
}

fn history_source(source: SourceSelection) -> HistorySource {
    HistorySource {
        flow: address(&source.flow),
        branch: *source.branch.as_uuid(),
        cursor: events::cursor(&source.cursor),
    }
}

fn refresh_receipt(receipt: runtime::QuestionRefreshReceipt) -> Result<QuestionRefreshReceipt> {
    Ok(QuestionRefreshReceipt {
        source: history_source(receipt.source),
        applied: transcript_position(receipt.applied)?,
    })
}

fn keep_response(
    question: QuestionTarget,
    keep_request_id: Uuid,
    keep: runtime::QuestionKeepState,
) -> Result<Value> {
    Ok(serde_json::to_value(QuestionKeepResponse {
        question,
        keep_request_id,
        keep: match keep {
            runtime::QuestionKeepState::Unseen => QuestionKeepState::Unseen,
            runtime::QuestionKeepState::Pending => QuestionKeepState::Pending,
            runtime::QuestionKeepState::Published(receipt) => QuestionKeepState::Published {
                receipt: Box::new(keep_receipt(*receipt)),
            },
            runtime::QuestionKeepState::Installed(receipt) => QuestionKeepState::Installed {
                receipt: Box::new(keep_receipt(*receipt)),
            },
            runtime::QuestionKeepState::Retired => QuestionKeepState::Retired,
        },
    })?)
}

fn keep_receipt(receipt: RetentionReceipt) -> QuestionKeepReceipt {
    QuestionKeepReceipt {
        flow: address(&receipt.flow),
        source: question_position(receipt.source),
        destination: events::cursor(&receipt.destination),
        outputs_digest: receipt.outputs_digest,
    }
}

fn parse_effort(effort: Option<&str>) -> Result<Option<ReasoningSelection>> {
    effort
        .map(str::parse)
        .transpose()
        .map_err(anyhow::Error::msg)
}

fn start_receipt(receipt: runtime::QuestionStartReceipt) -> QuestionStartReceipt {
    QuestionStartReceipt {
        source: history_source(receipt.source),
        launch: question_position(receipt.launch),
        accepted: question_position(receipt.accepted),
        message_id: receipt.message,
    }
}

fn question_position(position: TransientPosition) -> QuestionPosition {
    QuestionPosition {
        host_generation: position.host_generation,
        flow_id: position.flow_id,
        sequence: position.sequence,
        digest: position.digest,
    }
}

fn core_position(position: QuestionPosition) -> TransientPosition {
    TransientPosition {
        host_generation: position.host_generation,
        flow_id: position.flow_id,
        sequence: position.sequence,
        digest: position.digest,
    }
}
