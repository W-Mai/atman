use std::sync::Arc;

use atman_proto::{
    SessionId,
    capabilities::CapabilitiesRequest,
    flows::{FlowAddress, FlowCursor, InputStatusRequest, InvokeFlowRequest, SessionRequest},
    responses::{FlowEventBatch, FlowEventPage},
};
use atman_runtime::{
    flow_runtime::host::RuntimeHost,
    flow_store::{EntrySnapshot, FlowDescriptor, FlowTransition, RuntimeStore, SessionDescriptor},
    source_program::RevisionBundle,
};
use futures::StreamExt;
use uuid::Uuid;

use crate::{ClientError, EventSubscription, HttpClient, NativeClient};

fn batch(flow: &FlowAddress, sequence: u64) -> FlowEventBatch {
    FlowEventBatch {
        receipt: FlowCursor {
            journal_id: flow.instance_id,
            sequence,
            digest: format!("{sequence:064x}"),
        },
        facts: Vec::new(),
    }
}

fn observer(
    flow: &FlowAddress,
    after: Option<FlowCursor>,
    batches: Vec<FlowEventBatch>,
) -> EventSubscription {
    let page = FlowEventPage {
        next: batches.last().map(|batch| batch.receipt.clone()),
        batches,
        has_more: false,
    };
    EventSubscription::new(
        flow.clone(),
        after,
        futures::stream::iter([Ok(page)]).boxed(),
    )
}

#[tokio::test]
async fn reconnect_cursor_never_skips_an_undelivered_batch() {
    let flow = FlowAddress {
        session_id: SessionId(Uuid::now_v7()),
        instance_id: Uuid::now_v7(),
    };
    let mut stream = observer(&flow, None, vec![batch(&flow, 1), batch(&flow, 2)]);
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(stream.last(), Some(&first.receipt));
    let after = stream.last().cloned();
    drop(stream);
    let mut reconnected = observer(&flow, after, vec![batch(&flow, 1), batch(&flow, 2)]);
    assert_eq!(
        reconnected.next().await.unwrap().unwrap().receipt.sequence,
        2
    );
    assert!(reconnected.next().await.is_none());
}

#[tokio::test]
async fn foreign_source_is_rejected_before_advancing_a_cursor() {
    let flow = FlowAddress {
        session_id: SessionId(Uuid::now_v7()),
        instance_id: Uuid::now_v7(),
    };
    let other = FlowAddress {
        session_id: flow.session_id.clone(),
        instance_id: Uuid::now_v7(),
    };
    let mut stream = observer(&flow, None, vec![batch(&flow, 1), batch(&other, 2)]);
    assert!(matches!(
        stream.next().await,
        Some(Err(ClientError::EventSource))
    ));
    assert!(stream.last().is_none());
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn native_client_borrows_the_original_owner_without_stopping_it() {
    let directory = tempfile::tempdir().unwrap();
    let store = RuntimeStore::open(directory.path()).unwrap();
    let id = Uuid::now_v7();
    let mut seeded = store
        .create_session(SessionDescriptor {
            id,
            title: "Shared owner".into(),
            project: None,
            configuration: Default::default(),
        })
        .unwrap();
    let address = atman_runtime::flow_store::FlowRef {
        session_id: id.into(),
        instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
    };
    let mut flow = seeded
        .create_flow(FlowDescriptor {
            address: address.clone(),
            creation_request: Uuid::now_v7(),
            created_by: None,
            content: EntrySnapshot {
                name: "main".into(),
                path: directory.path().join("unavailable-entry.at"),
                bundle: RevisionBundle {
                    entry: "entry:main.at".into(),
                    sources: std::collections::BTreeMap::from([(
                        "entry:main.at".into(),
                        "flow main() -> int { return 1 }".into(),
                    )]),
                    edges: std::collections::BTreeMap::new(),
                },
            }
            .into(),
        })
        .unwrap();
    flow.transition(flow.state().revision(), FlowTransition::Activated)
        .unwrap();
    drop(flow);
    drop(seeded);
    let host = RuntimeHost::default();
    let original = host.open_session(directory.path(), id).await.unwrap();
    let client = NativeClient::new(
        host.clone(),
        directory.path().into(),
        Arc::<str>::from("original-host"),
    );
    let description = client
        .open_session(SessionRequest {
            session_id: SessionId(id),
        })
        .await
        .unwrap();
    assert_eq!(
        description.catalog.sequence,
        original.snapshot().await.unwrap().cursor.sequence
    );
    assert!(
        store.open_session(id).is_err(),
        "the original writer must remain exclusive"
    );
    let capabilities = client
        .capabilities(CapabilitiesRequest::default())
        .await
        .unwrap();
    assert_eq!(capabilities.host_generation, "original-host");
    assert!(!capabilities.methods.contains_key("flow.launch"));
    let rpc = NativeClient::legacy_rpc(host.clone(), directory.path().into(), "original-host");
    let flow = FlowAddress {
        session_id: SessionId(id),
        instance_id: address.instance_id.0.0,
    };
    let request_id = Uuid::new_v4();
    let request = || InvokeFlowRequest {
        flow: flow.clone(),
        request_id,
        arguments: Default::default(),
        invocation: Default::default(),
        user: None,
        expected_head: None,
    };
    let (native, legacy) = tokio::join!(client.invoke(request()), rpc.invoke(request()));
    let accepted = native.unwrap();
    assert_eq!(
        accepted.acceptance.message_id,
        legacy.unwrap().acceptance.message_id,
    );
    let observation = rpc
        .input_status(InputStatusRequest {
            flow: flow.clone(),
            request_id,
        })
        .await
        .unwrap()
        .observation
        .unwrap();
    assert_eq!(observation.accepted, accepted.acceptance.receipt);
    let mut conflicting = request();
    conflicting
        .arguments
        .insert("different".into(), true.into());
    assert!(rpc.invoke(conflicting).await.is_err());
    drop(rpc);
    drop(client);
    assert_eq!(original.snapshot().await.unwrap().catalog.descriptor.id, id);
    assert!(store.open_session(id).is_err());
    host.shutdown().await.unwrap();
}

#[test]
fn credentials_and_queries_cannot_be_embedded_in_an_endpoint() {
    for endpoint in [
        "http://user:secret@localhost/",
        "http://localhost/?token=secret",
        "http://localhost/#secret",
        "file:///tmp/host",
    ] {
        assert!(HttpClient::new(endpoint, "separate-token").is_err());
    }
}

#[tokio::test]
async fn http_client_preserves_error_body_and_detects_silent_sse_streams() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            let n = stream.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    // 1. Non-2xx response preserves server error body text.
    let err_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err_addr = err_listener.local_addr().unwrap();
    let err_server = tokio::spawn(async move {
        let (mut socket, _) = err_listener.accept().await.unwrap();
        let _ = read_http_request(&mut socket).await;
        let body = "remote origin mismatch";
        let resp = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
    });

    let client = HttpClient::new(&format!("http://{err_addr}"), "test-token")
        .unwrap()
        .with_event_idle_timeout(std::time::Duration::from_millis(80));
    let err = client
        .capabilities(atman_proto::capabilities::CapabilitiesRequest::default())
        .await
        .unwrap_err();
    match &err {
        crate::ClientError::HttpStatus { status, message } => {
            assert_eq!(*status, 403);
            assert_eq!(message, "remote origin mismatch");
        }
        other => panic!("expected HttpStatus, got {other:?}"),
    }
    assert_eq!(err.http_status(), Some(403));
    assert!(!err.is_unknown_outcome());
    err_server.await.unwrap();

    // 2. Silent SSE stream trips the keepalive idle timeout.
    let sse_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sse_addr = sse_listener.local_addr().unwrap();
    let sse_server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = sse_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let req = read_http_request(&mut socket).await;
                if req.starts_with("POST /rpc") {
                    let mut methods = std::collections::BTreeMap::new();
                    methods.insert(
                        "flow.events".to_owned(),
                        atman_proto::capabilities::MethodCapability {
                            revision: 1,
                            request_schema: None,
                            response_schema: None,
                            features: Vec::new(),
                        },
                    );
                    let cap = atman_proto::capabilities::CapabilitiesResponse {
                        protocol_revision: atman_proto::capabilities::PROTOCOL_REVISION,
                        schema_revision: atman_proto::capabilities::SCHEMA_REVISION,
                        host_generation: "test-gen".to_owned(),
                        methods,
                    };
                    let body = serde_json::to_string(&atman_proto::JsonRpcResponse::ok(
                        Some(serde_json::Value::from(1u64)),
                        serde_json::to_value(cap).unwrap(),
                    ))
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /events") {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.flush().await;
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            });
        }
    });

    let sse_client = HttpClient::new(&format!("http://{sse_addr}"), "test-token")
        .unwrap()
        .with_event_idle_timeout(std::time::Duration::from_millis(80));
    let mut sub = sse_client
        .subscribe_events(atman_proto::flows::ReadFlowEventsRequest {
            flow: atman_proto::flows::FlowAddress {
                session_id: atman_proto::SessionId(uuid::Uuid::now_v7()),
                instance_id: uuid::Uuid::now_v7(),
            },
            after: None,
            limit: 16,
        })
        .await
        .unwrap();
    let stream_err = sub.next().await.unwrap().unwrap_err();
    assert!(
        stream_err.to_string().contains("keepalive"),
        "unexpected error: {stream_err}"
    );
    sse_server.abort();
}
