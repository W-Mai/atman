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
use uuid::Uuid;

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
    let result = client.set_composer_preference(request).await;
    let outcome = match result {
        Ok(response) if response.outcome != ComposerPreferenceOutcome::Pending => response.outcome,
        _ => tokio::time::timeout(Duration::from_secs(8), async {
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
