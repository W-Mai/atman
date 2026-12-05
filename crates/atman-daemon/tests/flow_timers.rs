//! `flow.timers` and `flow.cancel_timer` read and control the timers of a real Flow owner.

use std::sync::Arc;

use atman_daemon::{DaemonState, SharedHostServices, dispatch};
use atman_proto::{JsonRpcRequest, methods};
use atman_runtime::{
    flow_runtime::{
        FlowWorker,
        host::{HostServices, RuntimeHost, SessionHandle},
    },
    flow_store::{
        EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, FlowTransition,
        SessionConfiguration, SessionDescriptor,
        timer::{Timer, TimerStatus},
    },
    permission::PermissionClients,
    source_program::RevisionBundle,
};
use serde_json::{Value, json};
use uuid::Uuid;

async fn create_flow(session: &SessionHandle, session_id: Uuid) -> FlowWorker {
    session
        .create_flow(FlowDescriptor {
            address: FlowRef {
                session_id: session_id.into(),
                instance_id: FlowInstanceId::now(),
            },
            creation_request: Uuid::now_v7(),
            created_by: None,
            content: EntrySnapshot {
                name: "main".into(),
                path: "main.at".into(),
                bundle: RevisionBundle {
                    entry: "main.at".into(),
                    sources: [("main.at".into(), "flow main() { }".into())].into(),
                    edges: Default::default(),
                },
            }
            .into(),
        })
        .await
        .unwrap()
}

fn address(worker: &FlowWorker) -> Value {
    json!({
        "session_id": worker.address().session_id.0,
        "instance_id": worker.address().instance_id.0.0,
    })
}

async fn call(
    state: &Arc<DaemonState>,
    method: &str,
    params: Value,
) -> atman_proto::JsonRpcResponse {
    dispatch(state.clone(), JsonRpcRequest::new(1, method, params)).await
}

#[tokio::test]
async fn timers_are_listed_masked_and_cancelled_through_their_owner() {
    let directory = tempfile::tempdir().unwrap();
    let permissions = Arc::new(PermissionClients::default());
    let host = RuntimeHost::with_services(HostServices {
        permission_clients: Arc::downgrade(&permissions),
        ..HostServices::default()
    });
    let state = Arc::new(DaemonState::with_shared_host(
        directory.path().to_path_buf(),
        host.generation().to_string(),
        SharedHostServices {
            host: host.clone(),
            permissions,
            operator: Uuid::now_v7(),
            prompts: None,
        },
    ));
    let session_id = Uuid::now_v7();
    let session = host
        .create_session(
            directory.path(),
            SessionDescriptor {
                id: session_id,
                title: "Timer fixture".into(),
                project: None,
                configuration: SessionConfiguration::HostProvided,
            },
        )
        .await
        .unwrap();
    let flow = create_flow(&session, session_id).await;
    let other = create_flow(&session, session_id).await;
    for worker in [&flow, &other] {
        worker
            .transition(
                worker.state().await.unwrap().revision(),
                FlowTransition::Activated,
            )
            .await
            .unwrap();
    }
    let id = Uuid::now_v7();
    flow.schedule_timer(
        Timer {
            id,
            due_at: chrono::Utc::now() + chrono::Duration::hours(2),
            content: json!("deploy with API_KEY=abc123\nnow"),
        },
        |_| Ok(()),
    )
    .await
    .unwrap();

    let listed = call(
        &state,
        methods::FLOW_TIMERS,
        json!({"flow": address(&flow)}),
    )
    .await;
    assert!(listed.error.is_none(), "{:?}", listed.error);
    let page = listed.result.unwrap();
    assert_eq!(page["total"], 1);
    let row = &page["timers"][0];
    assert_eq!(row["id"], json!(id));
    assert_eq!(row["status"], "scheduled");
    assert_eq!(row["label"], "deploy with API_KEY=•••••••• now");
    assert!(!page.to_string().contains("abc123"));

    // Another Flow of the same Session has no such timer: nothing to cancel there.
    let wrong = call(
        &state,
        methods::FLOW_CANCEL_TIMER,
        json!({"flow": address(&other), "id": id}),
    )
    .await;
    assert!(wrong.error.is_some());
    assert_eq!(
        flow.timers(|_| Ok(())).await.unwrap()[0].status,
        TimerStatus::Scheduled
    );

    let cancelled = call(
        &state,
        methods::FLOW_CANCEL_TIMER,
        json!({"flow": address(&flow), "id": id}),
    )
    .await;
    assert!(cancelled.error.is_none(), "{:?}", cancelled.error);
    let receipt = cancelled.result.unwrap();
    assert_eq!(receipt["id"], json!(id));
    assert!(receipt["receipt"]["sequence"].as_u64().unwrap() > 0);
    let after = call(
        &state,
        methods::FLOW_TIMERS,
        json!({"flow": address(&flow)}),
    )
    .await;
    let row = &after.result.unwrap()["timers"][0];
    assert_eq!(row["status"], "cancelled");
    assert!(row["ended_at"].is_string());

    // A nil identity and an unknown field are refused before any read.
    let nil = call(
        &state,
        methods::FLOW_CANCEL_TIMER,
        json!({"flow": address(&flow), "id": Uuid::nil()}),
    )
    .await;
    assert!(nil.error.is_some());
    let extra = call(
        &state,
        methods::FLOW_TIMERS,
        json!({"flow": address(&flow), "all": true}),
    )
    .await;
    assert!(extra.error.is_some());
}
