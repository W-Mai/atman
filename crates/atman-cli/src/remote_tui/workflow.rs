use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::conversation::{
    ConversationUsageLocator, ReadConversationWorkflowGraphResponse,
    ReadConversationWorkflowResponse,
};
use atman_runtime::projection::workflow::WorkflowReadGraph;
use atman_tui::{
    RemoteConversation, RemoteLive, RemoteWorkflow,
    flow_hub::{FlowHubPage, RemoteWorkflowOutline, RemoteWorkflowRequest},
};
use tokio::sync::watch;

pub(super) enum Load {
    Full(Arc<RemoteWorkflow>),
    Outline(Box<ConversationUsageLocator>),
}

pub(super) async fn load(client: &HttpClient, locator: ConversationUsageLocator) -> Result<Load> {
    use ReadConversationWorkflowGraphResponse::*;
    let response = match client.workflow_graph(locator.clone()).await {
        Err(atman_client::ClientError::Capability(_)) => {
            return Ok(Load::Outline(Box::new(locator)));
        }
        response => response?,
    };
    let (locator, graph) = match response {
        Ready { locator, graph } => (locator, graph),
        SourceChanged => bail!("The Workflow's history source changed"),
        Capacity { .. } => return Ok(Load::Outline(Box::new(locator))),
        Unavailable => bail!("The Host has no Workflow for this turn"),
    };
    let graph = serde_json::from_value::<WorkflowReadGraph>(graph)?.into_projection();
    ensure!(
        graph.turn_id.0.0 == locator.lease.turn,
        "The Host returned a different Workflow"
    );
    ensure!(
        !graph.root.is_empty(),
        "The Host has no Workflow for this turn"
    );
    Ok(Load::Full(Arc::new(RemoteWorkflow {
        locator: *locator,
        graph,
    })))
}

pub(crate) async fn outline(request: RemoteWorkflowRequest) -> Result<Box<FlowHubPage>> {
    let (client, host, _) = super::connect(
        &super::HostCatalog::load()?,
        &request.host.alias,
        Some(request.host.profile),
    )
    .await?;
    match client.workflow_outline(&request.query).await? {
        ReadConversationWorkflowResponse::Ready {
            summary,
            rows,
            inspector,
            total,
            supports_inspection,
            ..
        } => {
            let title = format!("{} · Workflow", host.alias);
            Ok(Box::new(FlowHubPage::RemoteWorkflowOutline(Box::new(
                RemoteWorkflowOutline {
                    request,
                    title,
                    summary,
                    rows,
                    inspector,
                    total,
                    supports_inspection: supports_inspection.unwrap_or(false),
                },
            ))))
        }
        ReadConversationWorkflowResponse::Capacity { .. } => {
            bail!("The Host could not serve the Workflow outline within its read limits")
        }
        ReadConversationWorkflowResponse::SourceChanged => {
            bail!("The Workflow's history source changed")
        }
        ReadConversationWorkflowResponse::Unavailable => {
            bail!("The Host has no Workflow outline for this turn")
        }
    }
}

pub(super) async fn observe(
    mut clients: watch::Receiver<HttpClient>,
    mut conversation: watch::Receiver<Arc<RemoteConversation>>,
    live: watch::Sender<RemoteLive>,
    wake: Arc<tokio::sync::Notify>,
) {
    loop {
        let client = clients.borrow_and_update().clone();
        live.send_if_modified(|previous| {
            let had = previous.workflow.take().is_some() || !previous.workflows.is_empty();
            previous.workflows.clear();
            had
        });
        tokio::select! {
            biased;
            _ = live.closed() => return,
            changed = clients.changed() => {
                if changed.is_err() {
                    return;
                }
            },
            _ = read(&client, &mut conversation, &live, &wake) => return,
        }
    }
}

async fn read(
    client: &HttpClient,
    conversation: &mut watch::Receiver<Arc<RemoteConversation>>,
    live: &watch::Sender<RemoteLive>,
    wake: &tokio::sync::Notify,
) {
    let mut cached_head: Option<atman_proto::history::HistoryHead> = None;
    let mut completed: std::collections::HashMap<(uuid::Uuid, u64), Arc<RemoteWorkflow>> =
        std::collections::HashMap::new();
    let mut unavailable: std::collections::HashSet<(uuid::Uuid, u64)> =
        std::collections::HashSet::new();
    loop {
        let current = conversation.borrow_and_update().clone();
        if current.disconnected.is_none() {
            if cached_head.as_ref() != Some(&current.page.head) {
                cached_head = Some(current.page.head.clone());
                completed.clear();
                unavailable.clear();
            }
            let locators = current.workflow_locators();
            let last_index = locators.len().saturating_sub(1);
            let mut workflows = Vec::with_capacity(locators.len());
            for (index, locator) in locators.into_iter().enumerate() {
                let key = (locator.lease.turn, locator.lease.epoch);
                if let Some(existing) = completed.get(&key) {
                    workflows.push(existing.clone());
                    continue;
                }
                if index < last_index && unavailable.contains(&key) {
                    continue;
                }
                match load(client, locator).await {
                    Ok(Load::Full(workflow)) => {
                        let finished = workflow.graph.root.iter().all(|node| {
                            matches!(
                                node.status,
                                atman_runtime::workflow::NodeStatus::Ok
                                    | atman_runtime::workflow::NodeStatus::Err
                                    | atman_runtime::workflow::NodeStatus::Cancelled
                            )
                        });
                        if finished {
                            completed.insert(key, workflow.clone());
                        }
                        workflows.push(workflow);
                    }
                    Ok(Load::Outline(_)) | Err(_) => {
                        if index < last_index {
                            unavailable.insert(key);
                        }
                    }
                }
            }
            if !workflows.is_empty() {
                let latest = workflows.last().cloned();
                live.send_modify(|updates| {
                    updates.workflow = latest;
                    updates.workflows = workflows;
                });
            }
        }
        tokio::select! {
            changed = conversation.changed() => if changed.is_err() { return; },
            _ = wake.notified(), if current.turn_active && current.disconnected.is_none() => {},
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}
