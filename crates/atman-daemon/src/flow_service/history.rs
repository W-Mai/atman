//! History intents and receipts use the original native owner and authenticated operator.

use super::{SessionService, core_address, history_wire};
use anyhow::Result;
use atman_proto::{flows::FlowAddress, history::*, methods::Method};
use atman_runtime::{
    flow_runtime::catalog::SessionCatalog,
    flow_store::{FlowRef, local_operator::LocalOperator},
    user_input::HumanInputAuthorization,
};
use serde_json::Value;

#[derive(Clone)]
pub(super) struct HistoryActor {
    id: uuid::Uuid,
    authorize: Option<HumanInputAuthorization>,
    authorize_images: Option<HumanInputAuthorization>,
}

impl HistoryActor {
    pub(super) fn local(id: uuid::Uuid) -> Self {
        Self {
            id,
            authorize: None,
            authorize_images: None,
        }
    }

    fn check(&self, flow: &FlowRef) -> std::io::Result<()> {
        self.authorize
            .as_ref()
            .map_or(Ok(()), |authorize| authorize(flow))
    }
}

impl SessionService {
    pub(super) async fn release_history_hold(&self, source: HistorySource) -> Result<Value> {
        let flow = source.flow.clone();
        let worker = self.host.flow(&core_address(flow.clone())).await?;
        let released = worker
            .release_observed_history_hold(history_wire::core_source(source))
            .await?;
        Ok(serde_json::to_value(HistoryHoldReleaseResponse {
            flow,
            released: released.map(history_wire::record).transpose()?,
        })?)
    }

    pub(super) async fn history_branches(&self, request: HistoryBranchesRequest) -> Result<Value> {
        let worker = self.host.flow(&core_address(request.flow)).await?;
        let page = worker
            .history_branches(
                super::wire::core_head(request.expected_head),
                request.offset,
                request.limit,
            )
            .await?;
        Ok(serde_json::to_value(history_wire::branches(page))?)
    }

    pub(super) async fn history_pending(&self, flow: FlowAddress) -> Result<Value> {
        let worker = self.host.flow(&core_address(flow.clone())).await?;
        let operation = worker
            .pending_operator_history_operation(LocalOperator::new(self.operator), |_| Ok(()))
            .await?;
        Ok(serde_json::to_value(HistoryPendingResponse {
            flow,
            operation: operation.map(history_wire::record).transpose()?,
        })?)
    }

    pub(super) async fn history_review(
        &self,
        request: HistoryReviewRequest,
        actor: HistoryActor,
    ) -> Result<Value> {
        let flow = core_address(request.flow.clone());
        let worker = self.host.flow(&flow).await?;
        Ok(serde_json::to_value(history_wire::review(
            worker
                .review_operator_history_operation(
                    LocalOperator::new(actor.id),
                    history_wire::intent(request, actor.id),
                    move |_| actor.check(&flow),
                )
                .await?,
        )?)?)
    }

    pub(super) async fn history_begin(
        &self,
        request: HistoryOperationRequest,
        actor: HistoryActor,
    ) -> Result<Value> {
        let flow = core_address(request.flow.clone());
        let worker = self.host.flow(&flow).await?;
        Ok(serde_json::to_value(history_wire::record(
            worker
                .begin_operator_history_operation(
                    LocalOperator::new(actor.id),
                    history_wire::command(request, actor.id),
                    move |_| actor.check(&flow),
                )
                .await?,
        )?)?)
    }

    pub(super) async fn history_action(
        &self,
        method: Method,
        request: HistoryOperationQuery,
        actor: HistoryActor,
    ) -> Result<Value> {
        let flow = core_address(request.flow);
        let worker = self.host.flow(&flow).await?;
        let operator = LocalOperator::new(actor.id);
        let authorize =
            move |_: &atman_runtime::flow_store::history_operation::HistoryOperationRecord| {
                actor.check(&flow)
            };
        let record = match method {
            Method::FlowHistoryStop => {
                worker
                    .stop_operator_history_operation(operator, request.request_id, authorize)
                    .await?
            }
            Method::FlowHistoryApply => {
                worker
                    .apply_operator_history_operation(operator, request.request_id, authorize)
                    .await?
            }
            Method::FlowHistoryAbort => {
                worker
                    .abort_operator_history_operation(operator, request.request_id, authorize)
                    .await?
            }
            _ => anyhow::bail!("unsupported history action"),
        };
        Ok(serde_json::to_value(history_wire::record(record)?)?)
    }
}

pub(super) async fn recover_input(
    state: &crate::DaemonState,
    request: HistoryRecoverInputRequest,
    actor: HistoryActor,
) -> Result<Value> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let catalog = SessionCatalog::new(
        state
            .session_service
            .get()
            .map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let flow = core_address(request.flow.clone());
    let value = catalog
        .recover_operator_history_input(
            &flow,
            LocalOperator::new(actor.id),
            request.request_id,
            request.input,
            |flow| actor.check(flow),
        )
        .await?;
    let head = super::wire::head(&value.head);
    anyhow::ensure!(
        head == request.applied_head,
        "Recovered input belongs to a different applied head"
    );
    value.require_text_and_image_composer()?;
    // Bound the aggregate decoded attachment bytes and return no host paths or executable settings.
    let response = tokio::task::spawn_blocking(move || -> Result<_> {
        if !value.content.images.is_empty()
            && let Some(authorize) = actor.authorize_images
        {
            authorize(&flow)?;
        }
        let images = value
            .retained_images(4 * 1024 * 1024)?
            .into_iter()
            .map(|bytes| atman_proto::InlineImage {
                data_base64: STANDARD.encode(bytes),
                name: None,
            })
            .collect();
        let (text, quote) = match value.content.presentation {
            Some(presentation) => (
                presentation.prompt,
                presentation.quote.map(|quote| quote.text),
            ),
            None => (value.content.text, None),
        };
        anyhow::ensure!(
            text.len()
                .saturating_add(quote.as_ref().map_or(0, String::len))
                <= 256 * 1024,
            "Recovered text exceeds its read limit"
        );
        Ok(HistoryRecoveredInput {
            flow: request.flow,
            request_id: value.operation,
            input: value.input,
            head,
            acceptance: super::wire::cursor(&value.acceptance)?,
            recoverable_inputs: value.recoverable_inputs,
            text,
            quote,
            images,
        })
    })
    .await??;
    Ok(serde_json::to_value(response)?)
}

pub(super) async fn status(
    state: &crate::DaemonState,
    request: HistoryOperationQuery,
    actor: HistoryActor,
) -> Result<Value> {
    let catalog = SessionCatalog::new(
        state
            .session_service
            .get()
            .map(|service| service.host.clone()),
        Some(state.data_dir().to_path_buf()),
    );
    let operation = catalog
        .observe_operator_history_operation(
            &core_address(request.flow.clone()),
            LocalOperator::new(actor.id),
            request.request_id,
            |flow| actor.check(flow),
        )
        .await?;
    Ok(serde_json::to_value(HistoryStatusResponse {
        flow: request.flow,
        request_id: request.request_id,
        operation: operation.map(history_wire::record).transpose()?,
    })?)
}

pub(crate) struct DeviceHistory(super::Request);

impl DeviceHistory {
    pub(crate) fn parse(method: Method, params: Value) -> Result<Self, atman_proto::JsonRpcError> {
        let request = super::Request::parse(method, params)?;
        match request {
            super::Request::HistoryBranches(_)
            | super::Request::HistoryReview(_)
            | super::Request::HistoryBegin(_)
            | super::Request::HistoryAction(_, _)
            | super::Request::HistoryStatus(_)
            | super::Request::HistoryRecoverInput(_) => Ok(Self(request)),
            _ => Err(atman_proto::JsonRpcError::invalid_params(
                "expected a device history method",
            )),
        }
    }

    pub(crate) fn target(&self) -> &FlowAddress {
        match &self.0 {
            super::Request::HistoryBranches(request) => &request.flow,
            super::Request::HistoryReview(request) => &request.flow,
            super::Request::HistoryBegin(request) => &request.flow,
            super::Request::HistoryAction(_, request) | super::Request::HistoryStatus(request) => {
                &request.flow
            }
            super::Request::HistoryRecoverInput(request) => &request.flow,
            _ => unreachable!("validated device history method"),
        }
    }

    pub(crate) async fn dispatch(
        self,
        state: &crate::DaemonState,
        id: uuid::Uuid,
        authorize: HumanInputAuthorization,
        authorize_images: HumanInputAuthorization,
        forwarded: bool,
    ) -> Result<Value> {
        let actor = HistoryActor {
            id,
            authorize: Some(authorize),
            authorize_images: Some(authorize_images),
        };
        let session_id = self.target().session_id.0;
        match self.0 {
            super::Request::HistoryStatus(request) => status(state, request, actor).await,
            super::Request::HistoryRecoverInput(request) => {
                recover_input(state, request, actor).await
            }
            request => {
                anyhow::ensure!(!state.is_stopping(), "daemon is stopping");
                let service = super::service(state);
                let _operation = service.host.retain_host_operation()?;
                let session = match service.host.session(session_id) {
                    Ok(session) => session,
                    Err(_) if !forwarded => service.attach(session_id, None).await?,
                    Err(error) => return Err(error.into()),
                };
                let _owner = session.retain_operation().await?;
                match request {
                    super::Request::HistoryBranches(request) => {
                        service.history_branches(request).await
                    }
                    super::Request::HistoryReview(request) => {
                        service.history_review(request, actor).await
                    }
                    super::Request::HistoryBegin(request) => {
                        service.history_begin(request, actor).await
                    }
                    super::Request::HistoryAction(method, request) => {
                        service.history_action(method, request, actor).await
                    }
                    _ => unreachable!("validated device history command"),
                }
            }
        }
    }
}
