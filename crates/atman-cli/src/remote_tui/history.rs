//! Drive the original remote writer through the reviewed history operation.

use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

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
    history_search_modal::SelectedHistoryResult,
};
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

pub(crate) async fn search_selected(
    root: PathBuf,
    search: atman_runtime::history_search::SearchService,
    query: String,
    hidden: BTreeSet<String>,
    cancellation: CancellationToken,
    replies: &ControlReplies,
) {
    use atman_runtime::history_search::{SearchRequest, SearchScope, SearchSource};
    let catalog = crate::host_catalog::HostCatalog::load().map(Arc::new);
    if let Err(error) = &catalog {
        let _ = replies.send(TuiCommand::SelectedHistoryResults(
            SelectedHistoryResult::Remote {
                alias: "Hosts".into(),
                result: Err(format!("{error:#}")),
            },
        ));
    }
    let local = futures::stream::once(async {
        if hidden.contains("local") {
            return None;
        }
        let result = search
            .search(
                root,
                SearchSource::Catalog,
                SearchRequest {
                    query: query.clone(),
                    scope: SearchScope::Catalog,
                },
                cancellation.child_token(),
            )
            .await
            .map_err(|error| format!("{error:#}"));
        Some(SelectedHistoryResult::Local(result))
    })
    .filter_map(std::future::ready);
    let remotes = match &catalog {
        Ok(catalog) => catalog
            .aliases()
            .filter(|alias| !hidden.contains(*alias))
            .map(|alias| (catalog.clone(), alias.to_owned()))
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let catalogs = futures::stream::iter(remotes)
        .map(|(catalog, alias)| {
            let query = query.clone();
            async move {
                let result = async {
                    let (client, _, _) = super::connect(&catalog, &alias, None).await?;
                    Ok::<_, anyhow::Error>(
                        client
                            .search_host_history(&wire::HostHistorySearchRequest { query })
                            .await?,
                    )
                }
                .await
                .map_err(|error| format!("{error:#}"));
                SelectedHistoryResult::Remote { alias, result }
            }
        })
        .buffer_unordered(4);
    let batches = futures::stream::select(local, catalogs);
    tokio::pin!(batches);
    loop {
        let next = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return,
            _ = replies.closed() => return,
            next = batches.next() => next,
        };
        let Some(batch) = next else {
            break;
        };
        if replies
            .send(TuiCommand::SelectedHistoryResults(batch))
            .is_err()
        {
            return;
        }
    }
    let _ = replies.send(TuiCommand::SelectedHistoryResults(
        SelectedHistoryResult::Finished,
    ));
}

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
        Command::RemoteWorkflow { row, locator } => {
            ensure!(
                &locator.source.flow == flow
                    && replies
                        .history_head()
                        .is_some_and(|head| wire_head(head) == locator.head),
                "Workflow source differs from the displayed history"
            );
            Ok(match super::workflow::load(client, *locator).await? {
                super::workflow::Load::Full(workflow) => Response::RemoteWorkflow { row, workflow },
                super::workflow::Load::Outline(locator) => {
                    Response::RemoteWorkflowOutline { row, locator }
                }
            })
        }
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
