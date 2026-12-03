//! Attach a Fork operation to the selected remote document and its original operator.

use anyhow::{Result, ensure};
use atman_client::HttpClient;
use atman_proto::{
    flows::FlowAddress,
    history::{ForkProgress, ForkStatusRequest},
};
use atman_tui::{
    control::ControlTicket,
    conversation_history::{Command, Response},
};

pub(super) async fn dispatch(
    client: &HttpClient,
    flow: &FlowAddress,
    command: Command,
    ticket: &ControlTicket,
) -> Result<Response> {
    match command {
        Command::ForkReview(review) => {
            ensure!(
                &review.observed.flow == flow,
                "Fork source belongs to another Flow"
            );
            ensure!(
                ticket.history_head.as_ref().is_some_and(|head| {
                    head.branch.as_uuid() == &review.expected_head.branch
                        && head.version.get() == review.expected_head.version
                }),
                "The displayed history changed. Select the Fork position again."
            );
            Ok(Response::ForkReview(Box::new(
                client.review_fork(&review).await?,
            )))
        }
        Command::ForkCreate(request) => {
            ensure!(
                &request.review.observed.flow == flow,
                "Fork source belongs to another Flow"
            );
            let response = match client.create_fork(&request).await {
                Ok(response) => response,
                Err(error) => {
                    let recovered = client
                        .fork_status(&ForkStatusRequest {
                            operation_id: request.operation_id,
                            source: flow.clone(),
                        })
                        .await;
                    match recovered {
                        Ok(response) if !matches!(response.progress, ForkProgress::Unseen) => {
                            response
                        }
                        _ => return Err(error.into()),
                    }
                }
            };
            Ok(Response::ForkStatus(response))
        }
        Command::ForkStatus(request) => {
            ensure!(
                &request.source == flow,
                "Fork status belongs to another Flow"
            );
            Ok(Response::ForkStatus(client.fork_status(&request).await?))
        }
        _ => anyhow::bail!("This history operation is unavailable on the connected Host"),
    }
}
