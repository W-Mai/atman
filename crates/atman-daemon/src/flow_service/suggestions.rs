//! Local operator review of a proposal generated from the focused ordinary Flow.
use super::*;
use atman_proto::interactions::{
    FlowSuggestionAction as Action, FlowSuggestionOutcome as Wire, FlowSuggestionRequest,
    FlowSuggestionResponse,
};
use atman_runtime::suggest::{
    self,
    review::{Outcome, Receipt},
};

pub(super) fn validate(request: &FlowSuggestionRequest) -> Result<(), JsonRpcError> {
    let invalid = match &request.action {
        Action::Inspect => false,
        Action::Generate {
            revision,
            request_id,
        } => revision.is_nil() || request_id.is_nil(),
        Action::Discard { revision } | Action::Install { revision } => revision.is_nil(),
    };
    if invalid || request.head.branch.is_nil() {
        return Err(JsonRpcError::invalid_params("Invalid suggestion identity"));
    }
    Ok(())
}

pub(super) async fn handle(
    state: &Arc<DaemonState>,
    service: &SessionService,
    request: FlowSuggestionRequest,
) -> Result<Value> {
    let (session, worker) = interactions::loaded_flow(service, &request.flow)
        .context("The original Flow is unavailable")?;
    let owner = session.retain_operation().await?;
    let context = worker.context();
    let head = wire::core_head(request.head.clone());
    let inbox = context.deferred_form_inbox();
    anyhow::ensure!(
        inbox.history_head().as_ref() == Some(&head),
        "The suggestion history changed"
    );
    let receipt = match request.action {
        Action::Inspect => context.suggestions.snapshot(),
        Action::Generate {
            revision,
            request_id,
        } => {
            let (receipt, work) = context
                .suggestions
                .begin(revision, request_id, head.clone())?;
            if let Some(pending) = work {
                let state = state.clone();
                let messages = context.messages_full();
                anyhow::ensure!(
                    inbox.history_head().as_ref() == Some(&head),
                    "The suggestion history changed"
                );
                let stop = state.shutdown_signal();
                let generate = async move {
                    let _owner = owner;
                    let catalog = session.snapshot().await?;
                    let project = worker.project().await?;
                    let hub = execution::config(&catalog.catalog.descriptor)?;
                    let executor = super::service(&state)
                        .executor(
                            &state,
                            &catalog.catalog.descriptor,
                            project.as_ref(),
                            execution::launcher_home(&state),
                        )
                        .await?;
                    let transcript =
                        suggest::recent_messages(&messages, suggest::recent_turns_limit());
                    let proposal = suggest::prepare(&executor, &transcript).await?;
                    if let Some(value) = &proposal {
                        anyhow::ensure!(
                            value.source().len() <= 65536,
                            "Proposal exceeds the review limit"
                        );
                        let redactor = context.sink().redactor().unwrap_or_else(|| {
                            Arc::new(atman_runtime::redact::Redactor::builtin())
                        });
                        anyhow::ensure!(
                            redactor.redact(value.source()).0 == value.source(),
                            "The complete proposal cannot be displayed"
                        );
                    }
                    pending
                        .review(proposal, hub.config_dir().to_path_buf())
                        .await;
                    anyhow::Ok(())
                };
                tokio::spawn(atman_runtime::operator_work::background(async move {
                    tokio::select! { biased; _ = stop.cancelled() => {}, _ = generate => {} }
                }));
            }
            receipt
        }
        Action::Discard { revision } => context.suggestions.discard(revision, &head)?,
        Action::Install { revision } => {
            let host = service.host.retain_host_operation()?;
            anyhow::ensure!(!state.is_stopping(), "daemon is stopping");
            let (receipt, installation) = context.suggestions.install(revision, &head)?;
            if let Some(installation) = installation {
                tokio::task::spawn_blocking(move || {
                    let (_owner, _host) = (owner, host);
                    installation.commit()
                });
            }
            receipt
        }
    };
    let Receipt {
        revision,
        head: original,
        outcome,
        ..
    } = receipt;
    let same = original.as_ref() == Some(&wire::core_head(request.head.clone()));
    let outcome = match outcome {
        Outcome::Generating => Wire::Generating,
        Outcome::Installing => Wire::Installing,
        _ if !same => Wire::Idle,
        Outcome::Idle => Wire::Idle,
        Outcome::NoneFound => Wire::NoneFound,
        Outcome::Review {
            proposal,
            directory,
            expires,
            ..
        } => Wire::Review {
            name: proposal.name().to_owned(),
            source: proposal.source().to_owned(),
            directory: directory.display().to_string(),
            remaining_ms: expires
                .saturating_duration_since(std::time::Instant::now())
                .as_millis() as u64,
        },
        Outcome::Installed { name, path } => Wire::Installed {
            name,
            path: path.display().to_string(),
        },
        Outcome::Discarded => Wire::Discarded,
        Outcome::Expired => Wire::Expired,
        Outcome::Failed => Wire::Failed,
    };
    Ok(serde_json::to_value(FlowSuggestionResponse {
        flow: request.flow,
        head: request.head,
        revision,
        outcome,
    })?)
}
