use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::conversation::{ConversationUsageLocator, ReadConversationWorkflowGraphResponse};
use atman_runtime::projection::workflow::WorkflowReadGraph;
use atman_tui::{RemoteConversation, RemoteLive, RemoteWorkflow};
use tokio::sync::watch;

pub(super) async fn load(
    client: &HttpClient,
    locator: ConversationUsageLocator,
) -> Result<Arc<RemoteWorkflow>> {
    use ReadConversationWorkflowGraphResponse::*;
    let (locator, graph) = match client.workflow_graph(locator).await? {
        Ready { locator, graph } => (locator, graph),
        SourceChanged => bail!("The Workflow's history source changed"),
        Capacity { .. } => bail!("The Host could not serve this Workflow within its read limits"),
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
    Ok(Arc::new(RemoteWorkflow {
        locator: *locator,
        graph,
    }))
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
            && let Ok(workflow) = load(client, locator).await
        {
            live.send_modify(|updates| updates.workflow = Some(workflow));
        }
        if conversation.changed().await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
