//! `flow.media` reads the files the media tools saved, and only those, through a Flow's Session.

use std::sync::Arc;

use atman_daemon::{DaemonState, SharedHostServices, dispatch};
use atman_proto::{JsonRpcRequest, methods};
use atman_runtime::{
    flow_runtime::{
        FlowWorker,
        host::{HostServices, RuntimeHost, SessionHandle},
    },
    flow_store::{
        EntrySnapshot, FlowDescriptor, FlowInstanceId, FlowRef, RuntimeStore, SessionConfiguration,
        SessionDescriptor,
    },
    permission::PermissionClients,
    source_program::RevisionBundle,
};
use base64::Engine;
use serde_json::{Value, json};
use uuid::Uuid;

const NAME: &str = "0123456789abcdef0123456789abcdef.png";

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

async fn call(state: &Arc<DaemonState>, params: Value) -> atman_proto::JsonRpcResponse {
    dispatch(
        state.clone(),
        JsonRpcRequest::new(1, methods::FLOW_MEDIA, params),
    )
    .await
}

#[tokio::test]
async fn saved_media_is_read_in_chunks_and_nothing_else_is() {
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
                title: "Media fixture".into(),
                project: None,
                configuration: SessionConfiguration::HostProvided,
            },
        )
        .await
        .unwrap();
    let flow = create_flow(&session, session_id).await;
    // The media tools write under the storage directory of the Flow's execution context.
    let media = flow
        .context()
        .storage_directory()
        .expect("a persistent Flow has a storage directory")
        .join("media");
    assert_eq!(
        media,
        RuntimeStore::session_directory(directory.path(), session_id)
            .join("flows")
            .join(flow.address().instance_id.to_string())
            .join("media")
    );
    std::fs::create_dir_all(&media).unwrap();
    let content: Vec<u8> = (0..=255u8).cycle().take(2500).collect();
    std::fs::write(media.join(NAME), &content).unwrap();
    std::fs::write(media.join("usage.json"), "{}").unwrap();

    // Two chunks cover the file; the last one says it is the end.
    let mut received = Vec::new();
    let mut offset = 0u64;
    loop {
        let reply = call(
            &state,
            json!({"flow": address(&flow), "name": NAME, "offset": offset, "length": 1000}),
        )
        .await;
        assert!(reply.error.is_none(), "{:?}", reply.error);
        let chunk = reply.result.unwrap();
        assert_eq!(chunk["mime"], "image/png");
        assert_eq!(chunk["size"], 2500);
        assert_eq!(chunk["offset"], offset);
        received.extend(
            base64::engine::general_purpose::STANDARD
                .decode(chunk["data_base64"].as_str().unwrap())
                .unwrap(),
        );
        offset = received.len() as u64;
        if chunk["eof"] == true {
            break;
        }
    }
    assert_eq!(received, content);

    // A name the tools never make is refused before any file is touched.
    for name in [
        "usage.json",
        "../events.jsonl",
        "0123456789abcdef0123456789abcdef.exe",
        "0123456789ABCDEF0123456789ABCDEF.png",
    ] {
        let reply = call(
            &state,
            json!({"flow": address(&flow), "name": name, "offset": 0, "length": 10}),
        )
        .await;
        assert!(reply.error.is_some(), "{name}");
    }
    // A chunk over the limit is refused, and a file that does not exist is an error.
    let too_big = call(
        &state,
        json!({"flow": address(&flow), "name": NAME, "offset": 0, "length": 1_048_577}),
    )
    .await;
    assert!(too_big.error.is_some());
    let missing = call(
        &state,
        json!({"flow": address(&flow), "name": "fedcba9876543210fedcba9876543210.mp4", "offset": 0, "length": 10}),
    )
    .await;
    assert!(missing.error.is_some());
    // Another Flow of the same Session has its own folder and does not see this one's file.
    let sibling = create_flow(&session, session_id).await;
    let neighbour = call(
        &state,
        json!({"flow": address(&sibling), "name": NAME, "offset": 0, "length": 10}),
    )
    .await;
    assert!(neighbour.error.is_some());
    // A folder on disk that no Flow of the Session owns is not readable, even with a file in it.
    let unowned = Uuid::now_v7();
    let unowned_media = RuntimeStore::session_directory(directory.path(), session_id)
        .join("flows")
        .join(unowned.to_string())
        .join("media");
    std::fs::create_dir_all(&unowned_media).unwrap();
    std::fs::write(unowned_media.join(NAME), b"x").unwrap();
    let unregistered = call(
        &state,
        json!({"flow": {"session_id": session_id, "instance_id": unowned}, "name": NAME, "offset": 0, "length": 10}),
    )
    .await;
    assert!(unregistered.error.is_some());
    // A Flow of another Session cannot read this Session's files.
    let stranger = json!({"session_id": Uuid::now_v7(), "instance_id": Uuid::now_v7()});
    let other = call(
        &state,
        json!({"flow": stranger, "name": NAME, "offset": 0, "length": 10}),
    )
    .await;
    assert!(other.error.is_some());
}
