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
) {
    loop {
        let client = clients.borrow_and_update().clone();
        live.send_if_modified(|previous| previous.workflow.take().is_some());
        tokio::select! {
            biased;
            _ = live.closed() => return,
            changed = clients.changed() => {
                if changed.is_err() {
                    return;
                }
            },
            _ = read(&client, &mut conversation, &live) => return,
        }
    }
}

async fn read(
    client: &HttpClient,
    conversation: &mut watch::Receiver<Arc<RemoteConversation>>,
    live: &watch::Sender<RemoteLive>,
) {
    loop {
        let current = conversation.borrow_and_update().clone();
        if let Some(locator) = current
            .workflow_locator()
            .filter(|_| current.disconnected.is_none())
            && let Ok(Load::Full(workflow)) = load(client, locator).await
        {
            live.send_modify(|updates| updates.workflow = Some(workflow));
        }
        if conversation.changed().await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
