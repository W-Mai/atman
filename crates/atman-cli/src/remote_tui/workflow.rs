use std::{sync::Arc, time::Duration};

use atman_client::HttpClient;
use atman_proto::conversation::ReadConversationWorkflowGraphResponse;
use atman_runtime::projection::workflow::WorkflowReadGraph;
use atman_tui::{RemoteConversation, RemoteLive, RemoteWorkflow};
use tokio::sync::watch;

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
            && let Ok(ReadConversationWorkflowGraphResponse::Ready { locator, graph }) =
                client.workflow_graph(locator).await
            && let Ok(graph) = serde_json::from_value::<WorkflowReadGraph>(graph)
        {
            let graph = graph.into_projection();
            if graph.turn_id.0.0 == locator.lease.turn {
                live.send_modify(|updates| {
                    updates.workflow = Some(Arc::new(RemoteWorkflow {
                        locator: *locator,
                        graph,
                    }));
                });
            }
        }
        if conversation.changed().await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
