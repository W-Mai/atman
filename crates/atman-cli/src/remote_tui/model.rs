use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::{
    composer::{
        ComposerModelState, ComposerPreferenceEdit, ComposerPreferenceOutcome,
        ComposerPreferenceStatusRequest, FlowComposerRequest, SetComposerPreferenceRequest,
    },
    flows::FlowAddress,
};
use atman_tui::{TuiCommand, control::ControlReplies, model_picker::RemoteModelMatches};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) async fn matches(
    client: &HttpClient,
    flow: FlowAddress,
    query: String,
) -> Result<RemoteModelMatches> {
    let response = client
        .composer(FlowComposerRequest {
            flow,
            model: None,
            reasoning: None,
            catalog_query: Some(query),
        })
        .await?;
    Ok(RemoteModelMatches {
        catalog: response
            .catalog
            .context("The Host has no model catalog for this Flow")?,
        model_revision: response.edit_revisions.map(|revisions| revisions.model),
    })
}

pub(super) async fn publish_search(
    replies: ControlReplies,
    cancel: CancellationToken,
    read: impl Future<Output = Result<RemoteModelMatches>>,
) {
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        _ = replies.closed() => return,
        result = async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            read.await
        } => result,
    };
    let _ = replies.send(TuiCommand::RemoteModelMatches(
        result.map_err(|error| error.to_string()),
    ));
}

pub(super) async fn switch(
    client: &HttpClient,
    flow: &FlowAddress,
    request_id: Uuid,
    key: &str,
    expected_model: &str,
    expected_revision: String,
) -> Result<String> {
    edit(
        client,
        SetComposerPreferenceRequest {
            flow: flow.clone(),
            request_id,
            session_only: true,
            expected_revision,
            edit: ComposerPreferenceEdit::Model { key: key.into() },
        },
    )
    .await?;
    let current = client
        .composer(FlowComposerRequest {
            flow: flow.clone(),
            model: None,
            reasoning: None,
            catalog_query: None,
        })
        .await
        .context("Host saved the selection but its current model could not be read")?;
    let ComposerModelState::Ready { model, .. } = current.model else {
        bail!("Host saved the selection but no current model is available");
    };
    ensure!(
        model == expected_model,
        "Host model changed after this switch"
    );
    Ok(model)
}

pub(super) async fn edit(client: &HttpClient, request: SetComposerPreferenceRequest) -> Result<()> {
    let flow = request.flow.clone();
    let request_id = request.request_id;
    let mut result = client.set_composer_preference(request.clone()).await;
    if request.session_only
        && matches!(
            &result,
            Err(atman_client::ClientError::Rpc(
                atman_proto::client::RpcDecodeError::Remote(err)
            )) if err.code == atman_proto::JsonRpcError::INVALID_PARAMS
                && err.message.contains("unknown field")
        )
    {
        // Older peer hosts reject `session_only`; omitting it when false falls back cleanly.
        let mut legacy = request;
        legacy.session_only = false;
        result = client.set_composer_preference(legacy).await;
    }
    let outcome = match result {
        Ok(response) if response.outcome != ComposerPreferenceOutcome::Pending => response.outcome,
        Err(atman_client::ClientError::Rpc(err)) => {
            return Err(anyhow::Error::new(atman_client::ClientError::Rpc(err)));
        }
        Ok(_) | Err(_) => tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let response = client
                    .composer_preference_status(ComposerPreferenceStatusRequest {
                        flow: flow.clone(),
                        request_id,
                    })
                    .await?;
                if response.outcome != ComposerPreferenceOutcome::Pending {
                    break Ok::<_, atman_client::ClientError>(response.outcome);
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context("Host did not confirm the preference edit")??,
    };
    match outcome {
        ComposerPreferenceOutcome::Applied => Ok(()),
        ComposerPreferenceOutcome::Conflict => {
            bail!("Host preference changed. Review the refreshed value.")
        }
        ComposerPreferenceOutcome::Rejected { reason } => {
            bail!("Host rejected the preference edit ({reason:?})")
        }
        _ => bail!("Host did not confirm the preference edit"),
    }
}
