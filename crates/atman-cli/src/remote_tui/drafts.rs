use std::{sync::Arc, time::Duration};

use atman_client::HttpClient;
use atman_proto::{
    flows::FlowAddress,
    live::{FlowDraftEdition, ReadFlowDraftsRequest, ReadFlowDraftsResponse},
};
use atman_tui::{RemoteConversation, RemoteLive};
use tokio::sync::watch;

pub(super) async fn observe(
    mut clients: watch::Receiver<HttpClient>,
    flow: FlowAddress,
    mut conversation: watch::Receiver<Arc<RemoteConversation>>,
    live: watch::Sender<RemoteLive>,
    wake: Arc<tokio::sync::Notify>,
) {
    loop {
        let client = clients.borrow_and_update().clone();
        live.send_if_modified(|previous| previous.drafts.take().is_some());
        tokio::select! {
            biased;
            _ = live.closed() => return,
            changed = clients.changed() => {
                if changed.is_err() {
                    return;
                }
            },
            _ = read(&client, &flow, &mut conversation, &live, &wake) => return,
        }
    }
}

async fn read(
    client: &HttpClient,
    flow: &FlowAddress,
    conversation: &mut watch::Receiver<Arc<RemoteConversation>>,
    live: &watch::Sender<RemoteLive>,
    wake: &tokio::sync::Notify,
) {
    loop {
        let page = conversation.borrow_and_update().clone();
        if page.disconnected.is_some() {
            live.send_if_modified(|previous| previous.drafts.take().is_some());
            if conversation.changed().await.is_err() {
                return;
            }
            continue;
        }
        let head = page.page.head.clone();
        let previous = live
            .borrow()
            .drafts
            .as_ref()
            .filter(|snapshot| snapshot.head == head)
            .cloned();
        let known = previous.as_ref().map(|snapshot| FlowDraftEdition {
            host_generation: snapshot.host_generation,
            worker_incarnation: snapshot.worker_incarnation,
            revision: snapshot.revision,
        });
        let result = client
            .drafts(ReadFlowDraftsRequest {
                flow: flow.clone(),
                head: head.clone(),
                known,
            })
            .await;
        let current = conversation.borrow().clone();
        if current.page.head != head || current.disconnected.is_some() {
            live.send_if_modified(|previous| previous.drafts.take().is_some());
            continue;
        }
        match result {
            Ok(ReadFlowDraftsResponse::Ready { snapshot }) => {
                if let Some(previous) = previous
                    && snapshot.host_generation == previous.host_generation
                    && snapshot.worker_incarnation == previous.worker_incarnation
                    && (snapshot.revision <= previous.revision
                        || snapshot.after.sequence < previous.after.sequence
                        || (snapshot.after.sequence == previous.after.sequence
                            && snapshot.after != previous.after))
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                let has_tools = snapshot.calls.iter().any(|call| {
                    call.parts.iter().any(|part| {
                        matches!(
                            part.body,
                            atman_proto::live::FlowDraftPartBody::Tool { .. }
                        )
                    })
                });
                live.send_modify(|updates| updates.drafts = Some(Arc::from(snapshot)));
                if has_tools {
                    wake.notify_waiters();
                }
            }
            Ok(ReadFlowDraftsResponse::Unchanged { .. }) => {}
            _ => {
                live.send_if_modified(|previous| previous.drafts.take().is_some());
                tokio::select! {
                    changed = conversation.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    },
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
            }
        }
    }
}
