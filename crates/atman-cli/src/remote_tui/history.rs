//! Drive the original remote writer through the reviewed history operation.

use anyhow::{Context, Result, ensure};
use atman_client::HttpClient;
use atman_proto::{
    flows::{FlowAddress, FlowCursor, FlowRequest},
    history as wire,
    methods::Method,
};
use atman_runtime::{
    event_log::journal::CommitReceipt,
    flow_store::{FlowRef, branches, source_capture::SourceSelection},
};
use atman_tui::{
    TuiCommand,
    control::ControlReplies,
    conversation_history::{Command, PreparedRecovery, Response},
};

pub(super) async fn dispatch(
    client: &HttpClient,
    flow: &FlowAddress,
    command: Command,
    replies: &ControlReplies,
) -> Result<Response> {
    let query = |request_id| wire::HistoryOperationQuery {
        flow: flow.clone(),
        request_id,
    };
    match command {
        Command::Pending => {
            let record = client
                .pending_history(&FlowRequest { flow: flow.clone() })
                .await?;
            Ok(Response::RemoteOperation(record.map(Box::new)))
        }
        Command::Branches { expected, offset } => {
            ensure!(
                replies.history_head() == Some(&expected),
                "History differs from the displayed head"
            );
            let page = client
                .history_branches(&wire::HistoryBranchesRequest {
                    flow: flow.clone(),
                    expected_head: wire_head(&expected),
                    offset,
                    limit: 32,
                })
                .await?;
            Ok(Response::Branches(Box::new(branches::HistoryBranchPage {
                flow: core_flow(page.flow),
                head: expected,
                observed: receipt(page.observed),
                branches: page
                    .branches
                    .into_iter()
                    .map(|row| branches::ConversationBranch {
                        id: row.id.into(),
                        parent: row.parent.map(|source| SourceSelection {
                            flow: core_flow(source.flow),
                            branch: source.branch.into(),
                            cursor: receipt(source.cursor),
                        }),
                        created: receipt(row.created),
                    })
                    .collect(),
                total: page.total,
                next_offset: page.next_offset,
            })))
        }
        Command::RemoteReview(request) => {
            ensure!(
                &request.flow == flow,
                "History review belongs to another Flow"
            );
            ensure!(
                replies
                    .history_head()
                    .is_some_and(|head| wire_head(head) == request.expected_head),
                "History differs from the displayed head"
            );
            Ok(Response::RemoteReview(Box::new(
                client.review_history(&request).await?,
            )))
        }
        Command::RemoteConfirm(request) => {
            ensure!(
                &request.flow == flow,
                "History review belongs to another Flow"
            );
            let identity = query(request.request_id);
            let record = match client.begin_history(&request).await {
                Ok(record) => record,
                Err(error) => match client.history_status(&identity).await {
                    Ok(Some(record)) if record.request == *request => record,
                    _ => return Err(error.into()),
                },
            };
            let record = finish(client, &identity, replies, record).await?;
            Ok(Response::RemoteOperation(Some(Box::new(record))))
        }
        Command::Status(id) => {
            let record = client.history_status(&query(id)).await?;
            Ok(Response::RemoteOperation(record.map(Box::new)))
        }
        Command::Abort(id) => {
            let record = client
                .change_history(Method::FlowHistoryAbort, &query(id))
                .await?;
            Ok(Response::RemoteOperation(Some(Box::new(record))))
        }
        Command::Recover { operation, input } => {
            let record = client
                .history_status(&query(operation))
                .await?
                .context("History operation is unavailable")?;
            let wire::HistoryOperationStatus::Applied { head, .. } = record.status else {
                anyhow::bail!("Input recovery requires an applied history operation");
            };
            let recovered = client
                .recover_history_input(&wire::HistoryRecoverInputRequest {
                    flow: flow.clone(),
                    request_id: operation,
                    input,
                    applied_head: head,
                })
                .await?;
            Ok(Response::Recovered(Box::new(
                tokio::task::spawn_blocking(move || PreparedRecovery::from_remote(recovered))
                    .await??,
            )))
        }
        _ => anyhow::bail!("History request belongs to another source"),
    }
}

async fn finish(
    client: &HttpClient,
    identity: &wire::HistoryOperationQuery,
    replies: &ControlReplies,
    mut record: wire::HistoryOperationRecord,
) -> Result<wire::HistoryOperationRecord> {
    use wire::HistoryOperationStatus::*;
    let mut observed = None;
    let mut commits = None;
    loop {
        if matches!(record.status, Applied { .. } | Aborted { .. }) {
            return Ok(record);
        }
        if observed.as_ref() != Some(&record.status) {
            observed = Some(record.status.clone());
            let _ = replies.send(TuiCommand::ConversationHistory {
                result: Ok(Response::RemoteOperation(Some(Box::new(record.clone())))),
                finished: false,
            });
        }
        record = match record.status {
            Preparing => {
                client
                    .change_history(Method::FlowHistoryStop, identity)
                    .await?
            }
            Ready { .. } => {
                client
                    .change_history(Method::FlowHistoryApply, identity)
                    .await?
            }
            Stopping => {
                if commits.is_none() {
                    let after = record
                        .cancellation
                        .as_ref()
                        .map_or(&record.accepted, |value| &value.receipt);
                    commits = Some(super::open_events(client, &identity.flow, after).await?);
                }
                commits
                    .as_mut()
                    .unwrap()
                    .next()
                    .await
                    .context("History owner disconnected. Check the retained operation.")??;
                client
                    .history_status(identity)
                    .await?
                    .context("Accepted history operation is unavailable")?
            }
            Applied { .. } | Aborted { .. } => return Ok(record),
        };
    }
}

fn wire_head(head: &branches::HistoryHead) -> wire::HistoryHead {
    wire::HistoryHead {
        branch: *head.branch.as_uuid(),
        version: head.version.get(),
    }
}

fn core_flow(flow: FlowAddress) -> FlowRef {
    FlowRef {
        session_id: flow.session_id.0.into(),
        instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
    }
}

fn receipt(value: FlowCursor) -> CommitReceipt {
    CommitReceipt {
        journal_id: value.journal_id,
        sequence: value.sequence,
        digest: value.digest,
    }
}
