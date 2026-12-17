//! Read-only next-turn prompt suggestions for loaded Flows and Quick Ask windows.

use std::sync::Arc;

use atman_proto::composer::{FlowPromptSuggestionRequest, FlowPromptSuggestionResponse};
use atman_runtime::{
    flow_runtime::{FlowWorker, host::SessionHandle},
    prompt_suggestion::{FreshnessKey, generate_for_worker},
};
use serde_json::Value;

use super::{SessionService, execution, interactions, wire};
use crate::DaemonState;

pub(crate) async fn flow(
    state: &Arc<DaemonState>,
    request: FlowPromptSuggestionRequest,
) -> anyhow::Result<Value> {
    let suggestion = if state.is_stopping() {
        None
    } else if let Some(service) = state.session_service.get() {
        if let Some((session, worker)) = interactions::loaded_flow(service, &request.flow) {
            generate_for_loaded(
                state,
                service,
                &session,
                &worker,
                FreshnessKey::Durable(wire::core_head(request.head.clone())),
            )
            .await
        } else {
            None
        }
    } else {
        None
    };
    Ok(serde_json::to_value(FlowPromptSuggestionResponse {
        flow: request.flow,
        head: request.head,
        suggestion,
    })?)
}

pub(super) async fn generate_for_loaded(
    state: &Arc<DaemonState>,
    service: &SessionService,
    session: &SessionHandle,
    worker: &FlowWorker,
    freshness: FreshnessKey,
) -> Option<String> {
    if state.is_stopping() || worker.is_stopped() {
        return None;
    }
    let snapshot = session.snapshot().await.ok()?;
    let descriptor = &snapshot.catalog.descriptor;
    let config = execution::config(descriptor).ok()?;
    let project = worker.project().await.ok()?;
    let executor = service
        .executor(
            state,
            descriptor,
            project.as_ref(),
            execution::launcher_home(state),
        )
        .await
        .ok()?;
    let registries = interactions::registries(state, service, worker.context().forms());
    generate_for_worker(
        worker,
        &executor,
        &config,
        freshness,
        registries,
        state.shutdown_signal(),
    )
    .await
}
