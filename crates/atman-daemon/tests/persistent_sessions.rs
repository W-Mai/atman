use std::{collections::BTreeMap, sync::Arc};

use atman_daemon::{DaemonState, dispatch, dispatch_as, run::RunLauncher};
use atman_proto::{JsonRpcError, JsonRpcRequest, methods};
use atman_runtime::flow_store::{
    EntrySnapshot, FlowDescriptor, FlowRef, FlowTransition, RuntimeStore, SessionDescriptor,
};
use atman_runtime::source_program::RevisionBundle;
use serde_json::{Value, json};
use uuid::Uuid;

async fn rpc(state: &Arc<DaemonState>, method: &str, params: Value) -> Value {
    let response = dispatch(state.clone(), JsonRpcRequest::new(1, method, params)).await;
    assert!(response.error.is_none(), "{:?}", response.error);
    response.result.unwrap()
}

fn descriptor(session: Uuid) -> FlowDescriptor {
    FlowDescriptor {
        address: FlowRef {
            session_id: session.into(),
            instance_id: atman_rt::FlowInstanceId::now(),
        },
        creation_request: Uuid::now_v7(),
        created_by: None,
        content: EntrySnapshot {
            name: "main".into(),
            path: "main.at".into(),
            bundle: RevisionBundle {
                entry: "entry:main.at".into(),
                edges: BTreeMap::new(),
                sources: BTreeMap::from([(
                    "entry:main.at".into(),
                    "flow main() -> string { return \"saved\" }".into(),
                )]),
            },
        }
        .into(),
    }
}

#[tokio::test]
async fn execution_query_observes_bound_stop_completion_and_recover_without_attaching() {
    use atman_proto::execution::{FlowExecutionPhase, FlowExecutionResponse, FlowInterruption};
    use atman_proto::flows::FlowControl;
    use atman_rt::{InstanceActivity, InstanceState, TurnOutcome};
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::new_v4();
    let mut session = root
        .create_session(SessionDescriptor {
            id,
            project: None,
            configuration: Default::default(),
            title: "Execution controls".into(),
        })
        .unwrap();
    let descriptor = descriptor(id);
    let mut flow = session.create_flow(descriptor.clone()).unwrap();
    flow.transition(flow.state().revision(), FlowTransition::Activated)
        .unwrap();
    let journal = flow.dir().unwrap().join("events.jsonl");
    drop((flow, session));
    let before = std::fs::read(&journal).unwrap();
    let observe =
        async |state: &Arc<DaemonState>, request_id: Option<Uuid>| -> FlowExecutionResponse {
            let value = rpc(
                state,
                methods::FLOW_EXECUTION,
                json!({"flow": descriptor.address, "request_id": request_id}),
            )
            .await;
            let typed = serde_json::from_value::<FlowExecutionResponse>(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(&typed).unwrap(), value);
            typed
        };
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let detached = observe(&state, None).await;
    assert!(!detached.loaded);
    assert_eq!(detached.phase, FlowExecutionPhase::Idle);
    assert!(detached.allowed_actions.is_empty());
    assert_eq!(std::fs::read(&journal).unwrap(), before);
    assert!(!root.root().join("host").exists());
    assert!(state.runtime_host().sessions().is_empty());

    rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    let worker = state
        .runtime_host()
        .flow(&descriptor.address)
        .await
        .unwrap();
    worker
        .transition(
            detached.revision,
            FlowTransition::TurnStarted {
                turn: atman_rt::TurnId::now(),
                run: atman_rt::RunId::now(),
            },
        )
        .await
        .unwrap();
    let current = worker.state().await.unwrap();
    let InstanceState::Open(InstanceActivity::Active(active)) = current.state() else {
        panic!("active fixture");
    };
    let running = observe(&state, None).await;
    assert_eq!(running.phase, FlowExecutionPhase::Running);
    assert_eq!(running.allowed_actions, [FlowControl::CancelTurn]);
    let stop_id = Uuid::new_v4();
    let stop_request = json!({"flow": descriptor.address, "request_id": stop_id, "expected_revision": running.revision, "action": "cancel_turn"});
    let accepted = rpc(&state, methods::FLOW_CONTROL, stop_request.clone()).await;
    let cancelling = observe(&state, Some(stop_id)).await;
    assert_eq!(cancelling.phase, FlowExecutionPhase::Cancelling);
    assert!(cancelling.allowed_actions.is_empty());
    let receipt = cancelling.control.unwrap();
    assert_eq!(
        serde_json::to_value(&receipt.accepted).unwrap(),
        accepted["receipt"]
    );
    assert!(receipt.applied.is_none());
    assert!(
        observe(&state, Some(Uuid::new_v4()))
            .await
            .control
            .is_none()
    );
    assert_eq!(
        rpc(&state, methods::FLOW_CONTROL, stop_request).await,
        accepted
    );

    let completion = worker
        .transition(
            cancelling.revision,
            FlowTransition::TurnFinished {
                lease: active.lease.clone(),
                outcome: TurnOutcome::Completed,
            },
        )
        .await
        .unwrap();
    let interrupted = observe(&state, Some(stop_id)).await;
    assert_eq!(interrupted.phase, FlowExecutionPhase::Interrupted);
    assert_eq!(interrupted.interruption, Some(FlowInterruption::Cancelled));
    assert_eq!(interrupted.allowed_actions, [FlowControl::Recover]);
    let stop = interrupted.control.unwrap();
    assert_eq!(
        serde_json::to_value(stop.applied.as_ref().unwrap()).unwrap(),
        serde_json::to_value(completion).unwrap()
    );
    assert_ne!(stop.accepted, *stop.applied.as_ref().unwrap());
    let recover_id = Uuid::new_v4();
    let recovered = rpc(&state, methods::FLOW_CONTROL, json!({"flow": descriptor.address, "request_id": recover_id, "expected_revision": interrupted.revision, "action": "recover"})).await;
    let idle = observe(&state, Some(recover_id)).await;
    assert_eq!(idle.phase, FlowExecutionPhase::Idle);
    let recover = idle.control.unwrap();
    assert_eq!(recover.applied.as_ref(), Some(&recover.accepted));
    assert_eq!(
        serde_json::to_value(&recover.accepted).unwrap(),
        recovered["receipt"]
    );

    drop(worker);
    state.shutdown().await.unwrap();
    let restarted = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let detached = observe(&restarted, Some(stop_id)).await;
    assert!(!detached.loaded);
    assert_eq!(detached.control, Some(stop));
    assert_eq!(
        observe(&restarted, Some(recover_id)).await.control,
        Some(recover)
    );
    assert!(restarted.runtime_host().sessions().is_empty());
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_head_wire_rejects_stale_input_and_preserves_accepted_retries() {
    use atman_proto::history::{HISTORY_ADMISSION_ERROR, HistoryAdmissionError, HistoryHead};
    use atman_runtime::flow_store::{
        completion::InvocationResult, source_capture::ConversationCutoff,
    };
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::new_v4();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id,
            project: None,
            configuration: Default::default(),
            title: "History wire".into(),
        })
        .unwrap();
    let descriptor = descriptor(id);
    let mut flow = catalog.create_flow(descriptor.clone()).unwrap();
    flow.transition(flow.state().revision(), FlowTransition::Activated)
        .unwrap();
    flow.transition(
        flow.state().revision(),
        FlowTransition::TurnStarted {
            turn: atman_rt::TurnId::now(),
            run: atman_rt::RunId::now(),
        },
    )
    .unwrap();
    let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) =
        flow.state().state()
    else {
        panic!("active fixture")
    };
    let lease = active.lease.clone();
    let completed = flow
        .finish_turn(
            lease.clone(),
            InvocationResult::Unobserved(atman_rt::TurnOutcome::Completed),
        )
        .unwrap();
    let cutoff = ConversationCutoff::AfterCompletedTurn {
        lease,
        receipt: completed.receipt.require_durable().unwrap().clone(),
    };
    drop((flow, catalog));

    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    let before = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    let initial: HistoryHead = serde_json::from_value(before["history_head"].clone()).unwrap();
    assert_eq!(initial.version, 0);
    let page_request =
        json!({"flow": descriptor.address, "expected_head": initial, "offset": 0, "limit": 1});
    let original_page = rpc(&state, methods::FLOW_HISTORY_BRANCHES, page_request.clone()).await;
    assert_eq!(original_page["total"], 1);
    assert_eq!(original_page["head"], before["history_head"]);
    assert_eq!(original_page["observed"], before["cursor"]);
    assert_eq!(original_page["branches"][0]["id"], json!(initial.branch));
    assert!(original_page["branches"][0]["parent"].is_null());
    assert!(original_page["next_offset"].is_null());
    let original =
        json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "arguments": {}});
    let accepted = rpc(&state, methods::FLOW_INVOKE, original.clone()).await;
    rpc(&state, methods::GOAL_SET, json!({"session_id": id, "instance_id": descriptor.address.instance_id, "request_id": Uuid::new_v4(), "text": "retained objective"})).await;
    let observed = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    let review = rpc(&state, methods::FLOW_HISTORY_REVIEW, json!({
        "flow": descriptor.address, "request_id": Uuid::new_v4(), "expected_head": initial,
        "target": {"kind": "revert", "observed": {"flow": descriptor.address, "branch": initial.branch, "cursor": observed["cursor"]}, "cutoff": cutoff, "branch": Uuid::new_v4()}
    })).await;
    let typed: atman_proto::history::HistoryReviewResponse =
        serde_json::from_value(review.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), review);
    let unchanged = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    assert_eq!(unchanged["cursor"], observed["cursor"]);
    let query = json!({"flow": descriptor.address, "request_id": review["request"]["request_id"]});
    let prepared = rpc(
        &state,
        methods::FLOW_HISTORY_BEGIN,
        review["request"].clone(),
    )
    .await;
    assert_eq!(prepared["status"]["state"], "preparing");
    assert_eq!(
        rpc(
            &state,
            methods::FLOW_HISTORY_BEGIN,
            review["request"].clone()
        )
        .await,
        prepared
    );
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_HISTORY_APPLY, query.clone())
        )
        .await
        .error
        .is_some()
    );
    state.shutdown().await.unwrap();
    // Cold status must not reconcile preparation, recover execution or rewrite the journal.
    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    let path = dir
        .path()
        .join("runtime-v1/sessions")
        .join(id.to_string())
        .join("flows")
        .join(descriptor.address.instance_id.to_string())
        .join("events.jsonl");
    let bytes = std::fs::read(&path).unwrap();
    let status = rpc(&state, methods::FLOW_HISTORY_STATUS, query.clone()).await;
    assert_eq!(status["operation"], prepared);
    let status_typed: atman_proto::history::HistoryStatusResponse =
        serde_json::from_value(status.clone()).unwrap();
    assert_eq!(serde_json::to_value(status_typed).unwrap(), status);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_GET, json!({"flow": descriptor.address}))
        )
        .await
        .error
        .is_some()
    );
    rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    // The attached catalog still has no loaded Flow; observation remains read-only.
    assert_eq!(
        rpc(&state, methods::FLOW_HISTORY_STATUS, query.clone()).await["operation"],
        prepared
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let ready = rpc(&state, methods::FLOW_HISTORY_STOP, query.clone()).await;
    assert_eq!(ready["status"]["state"], "ready");
    let applied = rpc(&state, methods::FLOW_HISTORY_APPLY, query.clone()).await;
    assert_eq!(applied["status"]["state"], "applied");
    assert_eq!(
        rpc(&state, methods::FLOW_HISTORY_APPLY, query.clone()).await,
        applied
    );
    assert_eq!(
        rpc(&state, methods::FLOW_HISTORY_STATUS, query.clone()).await["operation"],
        applied
    );
    let current = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    let selected: HistoryHead = serde_json::from_value(current["history_head"].clone()).unwrap();
    assert_eq!(selected.version, 1);
    assert_ne!(selected.branch, initial.branch);
    let conflict = dispatch(
        state.clone(),
        JsonRpcRequest::new(1, methods::FLOW_HISTORY_BRANCHES, page_request),
    )
    .await;
    assert_eq!(conflict.error.unwrap().code, HISTORY_ADMISSION_ERROR);
    let page_request =
        json!({"flow": descriptor.address, "expected_head": selected, "offset": 0, "limit": 1});
    let first_page = rpc(&state, methods::FLOW_HISTORY_BRANCHES, page_request.clone()).await;
    assert_eq!(first_page["branches"], original_page["branches"]);
    assert_eq!(first_page["total"], 2);
    assert_eq!(first_page["next_offset"], 1);
    let mut next_page_request = page_request.clone();
    next_page_request["offset"] = first_page["next_offset"].clone();
    let last_page = rpc(
        &state,
        methods::FLOW_HISTORY_BRANCHES,
        next_page_request.clone(),
    )
    .await;
    let typed: atman_proto::history::HistoryBranchesResponse =
        serde_json::from_value(last_page.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), last_page);
    assert_eq!(last_page["branches"].as_array().unwrap().len(), 1);
    assert_eq!(last_page["branches"][0]["id"], json!(selected.branch));
    assert_eq!(
        last_page["branches"][0]["parent"]["branch"],
        json!(initial.branch)
    );
    assert_eq!(last_page["head"], first_page["head"]);
    assert!(last_page["next_offset"].is_null());
    for (key, value) in [
        ("offset", json!(u64::MAX)),
        ("limit", json!(0)),
        ("limit", json!(101)),
    ] {
        let mut invalid = page_request.clone();
        invalid[key] = value;
        assert!(
            dispatch(
                state.clone(),
                JsonRpcRequest::new(1, methods::FLOW_HISTORY_BRANCHES, invalid)
            )
            .await
            .error
            .is_some()
        );
    }
    assert_eq!(
        rpc(
            &state,
            methods::FLOW_GET,
            json!({"flow": descriptor.address})
        )
        .await["cursor"],
        current["cursor"]
    );
    assert_eq!(rpc(&state, methods::FLOW_INVOKE, original).await, accepted);
    let goal = rpc(
        &state,
        methods::GOAL_GET,
        json!({"session_id": id, "instance_id": descriptor.address.instance_id}),
    )
    .await;
    assert_eq!(goal["history_head"], current["history_head"]);
    assert_eq!(goal["goal"]["status"], "paused");

    for method in [methods::FLOW_INVOKE, methods::GOAL_RESUME] {
        for observed in [None, Some(&initial)] {
            let mut request = if method == methods::FLOW_INVOKE {
                json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "arguments": {}})
            } else {
                json!({"session_id": id, "instance_id": descriptor.address.instance_id, "request_id": Uuid::new_v4(), "goal_id": goal["goal"]["id"], "expected_revision": goal["goal"]["revision"]})
            };
            if let Some(head) = observed {
                request["expected_head"] = json!(head);
            }
            let error = dispatch(state.clone(), JsonRpcRequest::new(1, method, request))
                .await
                .error
                .unwrap();
            assert_eq!(error.code, HISTORY_ADMISSION_ERROR, "{error:?}");
            let detail: HistoryAdmissionError =
                serde_json::from_value(error.data.unwrap()).unwrap();
            assert_eq!(
                detail,
                match observed {
                    None => HistoryAdmissionError::Required {
                        current: selected.clone()
                    },
                    Some(expected) => HistoryAdmissionError::Changed {
                        expected: expected.clone(),
                        current: selected.clone()
                    },
                }
            );
        }
    }
    let unchanged = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    assert_eq!(unchanged["cursor"], current["cursor"]);
    let resumed = rpc(&state, methods::GOAL_RESUME, json!({"session_id": id, "instance_id": descriptor.address.instance_id, "request_id": Uuid::new_v4(), "goal_id": goal["goal"]["id"], "expected_revision": goal["goal"]["revision"], "expected_head": selected})).await;
    assert_eq!(resumed["goal"]["status"], "active");
    let fresh = json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "arguments": {}, "expected_head": selected});
    let accepted = rpc(&state, methods::FLOW_INVOKE, fresh.clone()).await;
    assert_eq!(rpc(&state, methods::FLOW_INVOKE, fresh).await, accepted);
    let restore_intent = json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "expected_head": selected, "target": {"kind": "restore", "branch": initial.branch}});
    let restore = rpc(&state, methods::FLOW_HISTORY_REVIEW, restore_intent.clone()).await;
    assert!(restore["affected_turns"].is_null());
    let mut competing_intent = restore_intent;
    competing_intent["request_id"] = json!(Uuid::new_v4());
    let competing = rpc(&state, methods::FLOW_HISTORY_REVIEW, competing_intent).await;
    let query = json!({"flow": descriptor.address, "request_id": restore["request"]["request_id"]});
    rpc(
        &state,
        methods::FLOW_HISTORY_BEGIN,
        restore["request"].clone(),
    )
    .await;
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_HISTORY_BEGIN, competing["request"].clone())
        )
        .await
        .error
        .is_some()
    );
    let aborted = rpc(&state, methods::FLOW_HISTORY_ABORT, query.clone()).await;
    assert_eq!(aborted["status"]["state"], "aborted");
    assert_eq!(
        rpc(&state, methods::FLOW_HISTORY_ABORT, query.clone()).await,
        aborted
    );
    assert_eq!(
        rpc(&state, methods::FLOW_HISTORY_STOP, query).await,
        aborted
    );
    let query =
        json!({"flow": descriptor.address, "request_id": competing["request"]["request_id"]});
    rpc(
        &state,
        methods::FLOW_HISTORY_BEGIN,
        competing["request"].clone(),
    )
    .await;
    rpc(&state, methods::FLOW_HISTORY_STOP, query.clone()).await;
    let restored = rpc(&state, methods::FLOW_HISTORY_APPLY, query.clone()).await;
    assert_eq!(restored["status"]["head"]["branch"], json!(initial.branch));
    assert_eq!(restored["status"]["head"]["version"], 2);
    assert_eq!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_HISTORY_BRANCHES, next_page_request)
        )
        .await
        .error
        .unwrap()
        .code,
        HISTORY_ADMISSION_ERROR
    );
    assert_eq!(
        rpc(
            &state,
            methods::FLOW_HISTORY_BEGIN,
            competing["request"].clone()
        )
        .await,
        restored
    );
    state.shutdown().await.unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    assert_eq!(
        rpc(&state, methods::FLOW_HISTORY_STATUS, query).await["operation"],
        restored
    );
    rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    let page = rpc(&state, methods::FLOW_HISTORY_BRANCHES, json!({"flow": descriptor.address, "expected_head": restored["status"]["head"], "offset": 0, "limit": 100})).await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["branches"][0], first_page["branches"][0]);
    assert_eq!(page["branches"][1], last_page["branches"][0]);
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn history_operations_reject_forged_sender_before_opening_storage() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("unopened");
    let state = Arc::new(DaemonState::new(data.clone()));
    for method in [
        methods::FLOW_HISTORY_BRANCHES,
        methods::FLOW_HISTORY_REVIEW,
        methods::FLOW_HISTORY_BEGIN,
        methods::FLOW_HISTORY_STOP,
        methods::FLOW_HISTORY_APPLY,
        methods::FLOW_HISTORY_ABORT,
        methods::FLOW_HISTORY_STATUS,
    ] {
        let params = json!({"flow": {"session_id": Uuid::new_v4(), "instance_id": Uuid::new_v4()}, "request_id": Uuid::new_v4(), "sender": {"user": Uuid::new_v4()}});
        let response = dispatch_as(
            state.clone(),
            JsonRpcRequest::new(1, method, params.clone()),
            "foreign",
        )
        .await;
        assert_eq!(
            response.error.unwrap().code,
            JsonRpcError::APPLICATION_ERROR
        );
        let response = dispatch(state.clone(), JsonRpcRequest::new(1, method, params)).await;
        assert_eq!(response.error.unwrap().code, JsonRpcError::INVALID_PARAMS);
        assert!(!data.exists());
    }
}

async fn control_http(
    state: &Arc<DaemonState>,
    token: Option<&str>,
    method: &str,
    params: Value,
) -> (axum::http::StatusCode, Value) {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let app = atman_daemon::http::router(Arc::new(atman_daemon::http::HttpState {
        daemon: state.clone(),
        auth_token: "batch-test".into(),
    }));
    let mut request = Request::builder()
        .method("POST")
        .uri("/rpc")
        .header("Content-Type", "application/json");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(
            request
                .body(Body::from(
                    serde_json::to_vec(&JsonRpcRequest::new(1, method, params)).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1_000_000)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn batch_control_rpc_rejects_untrusted_or_invalid_requests_before_opening_storage() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    let command = json!({"request_id": Uuid::new_v4(), "flow": {"session_id": Uuid::new_v4(), "instance_id": Uuid::new_v4()}, "expected_revision": 1, "action": "pause"});
    let valid = json!({"request_id": Uuid::new_v4(), "commands": [command.clone()]});
    for method in [
        methods::FLOW_CONTROL_BATCH,
        methods::FLOW_CONTROL_STATUS,
        methods::FLOW_CONTROL_HISTORY,
    ] {
        for token in [None, Some("wrong")] {
            assert_eq!(
                control_http(&state, token, method, valid.clone()).await.0,
                axum::http::StatusCode::UNAUTHORIZED
            );
        }
        assert!(
            dispatch_as(
                state.clone(),
                JsonRpcRequest::new(1, method, valid.clone()),
                "untrusted"
            )
            .await
            .error
            .is_some()
        );
    }
    let mut forged = valid.clone();
    forged["sender"] = json!({"user": Uuid::new_v4()});
    let mut nested = valid.clone();
    nested["commands"][0]["sender"] = json!({"user": Uuid::new_v4()});
    let mut nil_target = valid.clone();
    nil_target["commands"][0]["flow"]["instance_id"] = json!(Uuid::nil());
    let mut nil_control = valid.clone();
    nil_control["commands"][0]["request_id"] = json!(Uuid::nil());
    let mut missing_key = valid.clone();
    missing_key["commands"][0]["action"] = json!("release_pause");
    let mut wrong_action = valid.clone();
    wrong_action["commands"][0]["pause_key"] = json!(Uuid::new_v4());
    let mut nil_key = missing_key.clone();
    nil_key["commands"][0]["pause_key"] = json!(Uuid::nil());
    for params in [
        forged,
        nested,
        nil_target,
        nil_control,
        missing_key,
        wrong_action,
        nil_key,
        json!({"request_id": Uuid::nil(), "commands": [command.clone()]}),
        json!({"request_id": Uuid::new_v4(), "commands": []}),
        json!({"request_id": Uuid::new_v4(), "commands": [command.clone(), command]}),
    ] {
        let (status, response) = control_http(
            &state,
            Some("batch-test"),
            methods::FLOW_CONTROL_BATCH,
            params,
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::OK);
        assert_eq!(response["error"]["code"], -32602, "{response}");
    }
    for params in [
        json!({"request_id": Uuid::nil()}),
        json!({"request_id": Uuid::new_v4(), "sender": "another user"}),
    ] {
        let (_, response) = control_http(
            &state,
            Some("batch-test"),
            methods::FLOW_CONTROL_STATUS,
            params,
        )
        .await;
        assert_eq!(response["error"]["code"], -32602);
    }
    for params in [
        json!({"limit": 201}),
        json!({"limit": 10, "before": Uuid::nil()}),
        json!({"limit": 10, "sender": Uuid::new_v4()}),
    ] {
        let (_, response) = control_http(
            &state,
            Some("batch-test"),
            methods::FLOW_CONTROL_HISTORY,
            params,
        )
        .await;
        assert_eq!(response["error"]["code"], -32602);
    }
    assert!(!dir.path().join("runtime-v1").exists());
}

#[tokio::test]
async fn operator_rpc_releases_only_the_selected_peer_pause() {
    use atman_runtime::flow_store::control::{ControlAction, ControlRequest};
    use atman_runtime::flow_store::inbox::SenderIdentity;
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::new_v4();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id,
            project: None,
            configuration: Default::default(),
            title: "Paused controller".into(),
        })
        .unwrap();
    let descriptor = descriptor(id);
    let mut flow = catalog.create_flow(descriptor.clone()).unwrap();
    flow.transition(flow.state().revision(), FlowTransition::Activated)
        .unwrap();
    let peer_key = Uuid::new_v4();
    flow.control(ControlRequest {
        id: Uuid::new_v4(),
        sender: SenderIdentity::Flow(descriptor.address.clone()),
        target: descriptor.address.clone(),
        expected_revision: flow.state().revision(),
        pause_key: peer_key.into(),
        action: ControlAction::Pause,
    })
    .unwrap();
    drop((flow, catalog));
    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    let before = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    assert_eq!(before["execution"]["pause_keys"], json!([peer_key]));
    rpc(&state, methods::FLOW_CONTROL, json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "expected_revision": before["execution"]["revision"], "action": "resume"})).await;
    let still_paused = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    assert_eq!(still_paused["execution"]["pause_count"], 1);
    rpc(&state, methods::FLOW_CONTROL, json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "expected_revision": still_paused["execution"]["revision"], "action": "pause"})).await;
    let paused = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    assert_eq!(paused["execution"]["pause_count"], 2);
    let release = json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "expected_revision": paused["execution"]["revision"], "action": "release_pause", "pause_key": peer_key});
    let (_, response) = control_http(
        &state,
        Some("batch-test"),
        methods::FLOW_CONTROL,
        release.clone(),
    )
    .await;
    assert!(response["error"].is_null(), "{response}");
    let released = rpc(
        &state,
        methods::FLOW_GET,
        json!({"flow": descriptor.address}),
    )
    .await;
    assert_eq!(
        released["execution"]["pause_keys"],
        json!([Uuid::from_bytes(*b"atman-user-pause")])
    );
    assert_eq!(released["execution"]["can_start_turn"], false);
    let mut unknown = release.clone();
    unknown["request_id"] = json!(Uuid::new_v4());
    unknown["expected_revision"] = released["execution"]["revision"].clone();
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_CONTROL, unknown)
        )
        .await
        .error
        .is_some()
    );
    assert_eq!(
        rpc(
            &state,
            methods::FLOW_GET,
            json!({"flow": descriptor.address})
        )
        .await,
        released
    );
    assert_eq!(
        rpc(&state, methods::FLOW_CONTROL, release).await,
        response["result"]
    );
    rpc(&state, methods::FLOW_CONTROL, json!({"flow": descriptor.address, "request_id": Uuid::new_v4(), "expected_revision": released["execution"]["revision"], "action": "resume"})).await;
    assert_eq!(
        rpc(
            &state,
            methods::FLOW_GET,
            json!({"flow": descriptor.address})
        )
        .await["execution"]["can_start_turn"],
        true
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn batch_control_rpc_preserves_partial_results_and_retry_receipts_across_restart() {
    use atman_runtime::flow_store::profile::{ControlBatchRecord, ControlProgress};
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let mut commands = Vec::new();
    let mut addresses = Vec::new();
    let mut journals = Vec::new();
    for action in ["pause", "close"] {
        let id = Uuid::new_v4();
        let mut catalog = root
            .create_session(SessionDescriptor {
                id,
                project: None,
                configuration: Default::default(),
                title: action.into(),
            })
            .unwrap();
        let descriptor = descriptor(id);
        let mut flow = catalog.create_flow(descriptor.clone()).unwrap();
        flow.transition(flow.state().revision(), FlowTransition::Activated)
            .unwrap();
        commands.push(json!({"request_id": Uuid::new_v4(), "flow": descriptor.address, "expected_revision": flow.state().revision(), "action": action}));
        addresses.push(descriptor.address);
        journals.push(flow.dir().unwrap().join("events.jsonl"));
    }
    commands.push(json!({"request_id": Uuid::new_v4(), "flow": descriptor(Uuid::new_v4()).address, "expected_revision": 0, "action": "pause"}));
    let id = Uuid::new_v4();
    let params = json!({"request_id": id, "commands": commands});
    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    let (first, retry) = tokio::join!(
        control_http(
            &state,
            Some("batch-test"),
            methods::FLOW_CONTROL_BATCH,
            params.clone()
        ),
        control_http(
            &state,
            Some("batch-test"),
            methods::FLOW_CONTROL_BATCH,
            params.clone()
        ),
    );
    for response in [&first, &retry] {
        assert_eq!(response.0, axum::http::StatusCode::OK);
        assert!(response.1["error"].is_null(), "{}", response.1);
    }
    assert_eq!(
        first.1["result"]["submitted"],
        retry.1["result"]["submitted"]
    );
    let finished = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let value = rpc(
                &state,
                methods::FLOW_CONTROL_STATUS,
                json!({"request_id": id}),
            )
            .await;
            let wire: atman_proto::execution::FlowControlBatchRecord =
                serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(wire).unwrap(), value);
            let record: ControlBatchRecord = serde_json::from_value(value).unwrap();
            if record.items.iter().all(|item| item.is_terminal()) {
                break record;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(finished.items.len(), 3);
    for item in &finished.items[..2] {
        assert!(matches!(
            item.history[0].progress,
            ControlProgress::Accepted { .. }
        ));
        assert!(matches!(
            item.history[1].progress,
            ControlProgress::Applied { .. }
        ));
    }
    assert!(
        matches!(&finished.items[2].history[0].progress, ControlProgress::Failed { reason } if !reason.is_empty())
    );
    let paused = rpc(&state, methods::FLOW_GET, json!({"flow": addresses[0]})).await;
    assert_eq!(paused["execution"]["pause_count"], 1);
    // Single-target resume must release the exact key held by the batch pause.
    rpc(&state, methods::FLOW_CONTROL, json!({"flow": addresses[0], "request_id": Uuid::new_v4(), "expected_revision": paused["execution"]["revision"], "action": "resume"})).await;
    let resumed = rpc(&state, methods::FLOW_GET, json!({"flow": addresses[0]})).await;
    assert_eq!(resumed["execution"]["pause_count"], 0);
    let reconciled_id = Uuid::new_v4();
    rpc(
        &state,
        methods::FLOW_CONTROL_BATCH,
        json!({"request_id": reconciled_id, "commands": [commands[0].clone()]}),
    )
    .await;
    let reconciled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let record: ControlBatchRecord = serde_json::from_value(
                rpc(
                    &state,
                    methods::FLOW_CONTROL_STATUS,
                    json!({"request_id": reconciled_id}),
                )
                .await,
            )
            .unwrap();
            if record.items[0].is_terminal() {
                break record;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        reconciled.items[0].history[0].progress,
        finished.items[0].history[0].progress
    );
    assert!(matches!(
        reconciled.items[0].history[1].progress,
        ControlProgress::Applied { .. }
    ));
    assert_eq!(
        rpc(&state, methods::FLOW_GET, json!({"flow": addresses[0]})).await,
        resumed
    );
    let mut conflict = params.clone();
    conflict["commands"][0]["action"] = json!("close");
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_CONTROL_BATCH, conflict)
        )
        .await
        .error
        .is_some()
    );
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(
                1,
                methods::FLOW_CONTROL_STATUS,
                json!({"request_id": Uuid::new_v4()})
            )
        )
        .await
        .error
        .is_some()
    );
    state.shutdown().await.unwrap();
    journals.push(root.root().join("host/events.jsonl"));
    let original = journals
        .iter()
        .map(std::fs::read)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_owned()));
    let queried = rpc(
        &state,
        methods::FLOW_CONTROL_STATUS,
        json!({"request_id": id}),
    )
    .await;
    assert_eq!(queried, serde_json::to_value(&finished).unwrap());
    let (_, history) = Box::pin(control_http(
        &state,
        Some("batch-test"),
        methods::FLOW_CONTROL_HISTORY,
        json!({"limit": 1}),
    ))
    .await;
    let first: atman_proto::execution::FlowControlHistoryPage =
        serde_json::from_value(history["result"].clone()).unwrap();
    assert_eq!(first.total, 2);
    assert_eq!(first.next, Some(reconciled_id));
    assert_eq!(first.batches[0].applied, 1);
    let second: atman_proto::execution::FlowControlHistoryPage = serde_json::from_value(
        Box::pin(rpc(
            &state,
            methods::FLOW_CONTROL_HISTORY,
            json!({"limit": 1, "before": first.next}),
        ))
        .await,
    )
    .unwrap();
    assert_eq!(second.next, None);
    assert_eq!(second.batches[0].id, id);
    assert_eq!(second.batches[0].applied, 2);
    assert_eq!(second.batches[0].failed, 1);
    assert_eq!(
        rpc(&state, methods::FLOW_CONTROL_BATCH, params).await,
        queried
    );
    // Settled batch queries and retries must not acquire target owners or replay the old pause.
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::FLOW_GET, json!({"flow": addresses[0]}))
        )
        .await
        .error
        .is_some()
    );
    state.shutdown().await.unwrap();
    assert_eq!(
        journals
            .iter()
            .map(std::fs::read)
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
        original
    );
}

#[tokio::test]
async fn session_open_reuses_the_owner_loaded_by_control_recovery() {
    use atman_runtime::flow_store::{
        control::{ControlAction, ControlRequest},
        inbox::SenderIdentity,
        profile::{ControlBatchRequest, ProfileStore},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::new_v4();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id,
            project: None,
            configuration: Default::default(),
            title: "Recovered control".into(),
        })
        .unwrap();
    let descriptor = descriptor(id);
    let mut flow = catalog.create_flow(descriptor.clone()).unwrap();
    flow.transition(flow.state().revision(), FlowTransition::Activated)
        .unwrap();
    let sender = SenderIdentity::User(Uuid::new_v4());
    ProfileStore::open(&root)
        .unwrap()
        .submit_controls(ControlBatchRequest {
            id: Uuid::new_v4(),
            sender: sender.clone(),
            commands: vec![ControlRequest {
                id: Uuid::new_v4(),
                sender,
                target: descriptor.address.clone(),
                expected_revision: flow.state().revision(),
                pause_key: Uuid::new_v4().into(),
                action: ControlAction::Pause,
            }],
        })
        .unwrap();
    drop((flow, catalog));
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    rpc(&state, methods::MANAGEMENT_GET, json!({})).await;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let response = dispatch(
                state.clone(),
                JsonRpcRequest::new(1, methods::FLOW_GET, json!({"flow": descriptor.address})),
            )
            .await;
            if response
                .result
                .is_some_and(|value| value["execution"]["pause_count"] == 1)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let opened = rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    assert_eq!(opened["title"], "Recovered control");
    assert_eq!(opened["flow_count"], 1);
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn management_open_is_idempotent_and_restores_without_starting_flows() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let view = rpc(&state, methods::MANAGEMENT_GET, json!({})).await;
    assert!(view["profile"]["management"].is_null());
    assert!(RuntimeStore::session_ids(dir.path()).unwrap().is_empty());
    let (first, second) = tokio::join!(
        rpc(&state, methods::MANAGEMENT_OPEN, json!({})),
        rpc(&state, methods::MANAGEMENT_OPEN, json!({}))
    );
    assert_eq!(first, second);
    assert_eq!(
        first["profile"]["profile_id"],
        view["profile"]["profile_id"]
    );
    assert_eq!(first["session"]["flow_count"], 0);
    assert!(first["session"]["default_flow"].is_null());
    assert_eq!(first["profile"]["management"]["grants"], json!([]));
    state.shutdown().await.unwrap();
    let restarted = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    assert_eq!(
        rpc(&restarted, methods::MANAGEMENT_OPEN, json!({})).await,
        first
    );
    assert_eq!(RuntimeStore::session_ids(dir.path()).unwrap().len(), 1);
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn management_selection_preserves_receipts_across_replacement_restart_and_missing_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let target = Uuid::new_v4();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id: target,
            project: None,
            configuration: Default::default(),
            title: "Controller".into(),
        })
        .unwrap();
    let flow = descriptor(target);
    catalog.create_flow(flow.clone()).unwrap();
    drop(catalog);
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let initial = rpc(&state, methods::MANAGEMENT_OPEN, json!({})).await;
    let request = json!({
        "request_id": Uuid::new_v4(), "expected": initial["profile"]["cursor"], "session_id": target,
        "grants": [{"id": Uuid::new_v4(), "instance_id": flow.address.instance_id, "target": {"kind": "all_sessions"}, "actions": ["discover", "watch", "approve_permission"]}],
    });
    let selected = rpc(&state, methods::MANAGEMENT_SELECT, request.clone()).await;
    assert_eq!(
        selected["current"]["profile"]["management"]["session"]["id"],
        json!(target)
    );
    assert_eq!(
        selected["current"]["profile"]["management"]["grants"][0]["grantee"],
        json!(flow.address)
    );
    assert!(
        selected["current"]["profile"]["management"]["grants"][0]["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("approve_permission"))
    );
    let restored = rpc(
        &state,
        methods::MANAGEMENT_SELECT,
        json!({
            "request_id": Uuid::new_v4(), "expected": selected["receipt"],
            "session_id": initial["profile"]["management"]["session"]["id"], "grants": [],
        }),
    )
    .await;
    let retry = rpc(&state, methods::MANAGEMENT_SELECT, request.clone()).await;
    assert_eq!(retry["receipt"], selected["receipt"]);
    assert_eq!(retry["current"], restored["current"]);
    let mut stale = request.clone();
    stale["request_id"] = json!(Uuid::new_v4());
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::MANAGEMENT_SELECT, stale)
        )
        .await
        .error
        .is_some()
    );
    state.shutdown().await.unwrap();
    // Retrying an acknowledged request must not require reopening its old target.
    std::fs::remove_dir_all(root.root().join("sessions").join(target.to_string())).unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    assert_eq!(
        rpc(&state, methods::MANAGEMENT_SELECT, request.clone()).await,
        retry
    );
    let mut conflict = request;
    conflict["grants"] = json!([]);
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::MANAGEMENT_SELECT, conflict)
        )
        .await
        .error
        .is_some()
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_management_binding_is_reported_and_can_be_replaced_explicitly() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let initial = rpc(&state, methods::MANAGEMENT_OPEN, json!({})).await;
    let old = initial["profile"]["management"]["session"]["id"]
        .as_str()
        .unwrap();
    state.shutdown().await.unwrap();
    std::fs::remove_dir_all(dir.path().join("runtime-v1/sessions").join(old)).unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let view = rpc(&state, methods::MANAGEMENT_GET, json!({})).await;
    assert!(view["unavailable"].is_string());
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::MANAGEMENT_OPEN, json!({}))
        )
        .await
        .error
        .is_some()
    );
    assert!(RuntimeStore::session_ids(dir.path()).unwrap().is_empty());
    let target = Uuid::new_v4();
    rpc(
        &state,
        methods::SESSION_CREATE,
        json!({"session_id":target,"title":"Repair"}),
    )
    .await;
    rpc(&state, methods::MANAGEMENT_SELECT, json!({"request_id":Uuid::new_v4(),"expected":view["profile"]["cursor"],"session_id":target,"grants":[]})).await;
    let fixed = rpc(&state, methods::MANAGEMENT_OPEN, json!({})).await;
    assert!(fixed["unavailable"].is_null());
    assert_eq!(
        fixed["profile"]["management"]["session"]["id"],
        json!(target)
    );
    assert_eq!(fixed["session"]["flow_count"], 0);
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn management_transport_authentication_precedes_profile_creation() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    for method in [
        methods::MANAGEMENT_GET,
        methods::MANAGEMENT_OPEN,
        methods::MANAGEMENT_SELECT,
    ] {
        assert!(
            dispatch_as(
                state.clone(),
                JsonRpcRequest::new(1, method, json!({})),
                "untrusted-flow"
            )
            .await
            .error
            .is_some()
        );
    }
    assert!(!dir.path().join("runtime-v1").exists());
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(
                1,
                methods::MANAGEMENT_OPEN,
                json!({"session_id":Uuid::new_v4()})
            )
        )
        .await
        .error
        .is_some()
    );
    assert!(!dir.path().join("runtime-v1").exists());
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn broken_profile_does_not_fail_unrelated_execution() {
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    drop(atman_runtime::flow_store::profile::ProfileStore::open(&root).unwrap());
    std::fs::write(root.root().join("host/identity.json"), "broken").unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    state.set_launcher(Arc::new(
        RunLauncher::new(dir.path().to_path_buf(), Some(config), None).unwrap(),
    ));
    assert!(
        dispatch(
            state.clone(),
            JsonRpcRequest::new(1, methods::MANAGEMENT_GET, json!({}))
        )
        .await
        .error
        .is_some()
    );
    let id = Uuid::new_v4();
    let session = rpc(
        &state,
        methods::SESSION_CREATE,
        json!({"session_id":id,"title":"Work"}),
    )
    .await;
    let source = dir.path().join("work.at");
    std::fs::write(
        &source,
        "flow main() -> string { return final.answer(message: \"independent\") }",
    )
    .unwrap();
    let address = json!({"session_id":id,"instance_id":Uuid::new_v4()});
    rpc(&state, methods::FLOW_LAUNCH, json!({
        "flow":address,"request_id":Uuid::new_v4(),"expected_catalog_sequence":session["catalog"]["sequence"],
        "path":source,"entry":"main"
    })).await;
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let view = rpc(&state, methods::FLOW_GET, json!({"flow":address})).await;
            if !view["last_completion"].is_null() {
                assert_eq!(
                    view["last_completion"]["result"]["kind"], "returned",
                    "{view}"
                );
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn persistent_management_shares_catalog_pages_and_independent_pause_controls() {
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::now_v7();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id,
            title: "Saved work".into(),
            project: None,
            configuration: Default::default(),
        })
        .unwrap();
    let first = descriptor(id);
    let second = descriptor(id);
    for descriptor in [&first, &second] {
        let mut flow = catalog.create_flow(descriptor.clone()).unwrap();
        flow.transition(flow.state().revision(), FlowTransition::Activated)
            .unwrap();
        if descriptor == &second {
            flow.transition(
                flow.state().revision(),
                FlowTransition::ExecutionPaused {
                    key: Uuid::now_v7().into(),
                },
            )
            .unwrap();
        }
    }
    drop(catalog);
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let opened = rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    assert_eq!(opened["flow_count"], 2);
    assert_eq!(opened["default_flow"], json!(first.address.instance_id));
    let page = rpc(
        &state,
        methods::SESSION_FLOWS,
        json!({"session_id": id, "limit": 1}),
    )
    .await;
    assert_eq!(page["total"], 2);
    let typed: atman_proto::responses::FlowListPage =
        serde_json::from_value(page.clone()).expect("typed session.flows page");
    assert_eq!(typed.total, page["total"].as_u64().unwrap() as usize);
    assert_eq!(page["instances"][0]["flow"], json!(second.address));
    assert!(page["instances"][0]["unavailable"].is_null());
    let earlier = rpc(
        &state,
        methods::SESSION_FLOWS,
        json!({"session_id": id, "limit": 1, "before": page["next"]}),
    )
    .await;
    assert_eq!(earlier["instances"][0]["flow"], json!(first.address));
    assert!(earlier["next"].is_null());
    let invalid_cursor = dispatch(
        state.clone(),
        JsonRpcRequest::new(
            1,
            methods::SESSION_FLOWS,
            json!({"session_id": id, "before": Uuid::now_v7()}),
        ),
    )
    .await;
    assert!(invalid_cursor.error.is_some());

    let request = json!({"flow": second.address});
    let before = rpc(&state, methods::FLOW_GET, request.clone()).await;
    let selected = rpc(&state, methods::SESSION_SELECT_FLOW, request.clone()).await;
    assert_eq!(selected["default_flow"], json!(second.address.instance_id));
    assert_eq!(
        rpc(&state, methods::FLOW_GET, request.clone()).await,
        before,
        "view selection must not change execution"
    );
    let control = json!({"request_id": Uuid::now_v7(), "flow": second.address, "expected_revision": before["execution"]["revision"], "action": "pause"});
    let receipt = rpc(&state, methods::FLOW_CONTROL, control.clone()).await;
    assert_eq!(
        rpc(&state, methods::FLOW_CONTROL, control.clone()).await,
        receipt
    );
    let mut stale_request = control.clone();
    stale_request["request_id"] = json!(Uuid::now_v7());
    let stale = dispatch(
        state.clone(),
        JsonRpcRequest::new(1, methods::FLOW_CONTROL, stale_request),
    )
    .await;
    assert!(stale.error.is_some());
    let paused = rpc(&state, methods::FLOW_GET, request.clone()).await;
    assert_eq!(paused["execution"]["pause_count"], 2);
    rpc(&state, methods::FLOW_CONTROL, json!({"request_id": Uuid::now_v7(), "flow": second.address, "expected_revision": paused["execution"]["revision"], "action": "resume"})).await;
    let resumed = rpc(&state, methods::FLOW_GET, request.clone()).await;
    assert_eq!(rpc(&state, methods::FLOW_CONTROL, control).await, receipt);
    assert_eq!(rpc(&state, methods::FLOW_GET, request).await, resumed);
    assert_eq!(resumed["execution"]["pause_count"], 1);
    assert_eq!(resumed["execution"]["can_start_turn"], false);
    assert_eq!(
        rpc(&state, methods::FLOW_GET, json!({"flow": first.address})).await["execution"]["can_start_turn"],
        true
    );
}

#[tokio::test]
async fn session_creation_is_idempotent_and_unknown_principals_never_acquire_storage() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let state = Arc::new(DaemonState::new(data.clone()));
    state.set_launcher(Arc::new(
        RunLauncher::new(dir.path().to_path_buf(), Some(config), None).unwrap(),
    ));
    let id = Uuid::now_v7();
    let params = json!({"session_id": id, "title": "Projectless work", "project_root": null});
    let denied = dispatch_as(
        state.clone(),
        JsonRpcRequest::new(1, methods::SESSION_CREATE, params.clone()),
        "another-principal",
    )
    .await;
    assert!(denied.error.is_some());
    assert!(!data.join("runtime-v1").exists());
    for (method, invalid) in [
        (
            methods::SESSION_CREATE,
            json!({"session_id": id, "title": "  "}),
        ),
        (methods::SESSION_OPEN, json!({"session_id": Uuid::nil()})),
        (
            methods::FLOW_CONTROL,
            json!({"flow": {"session_id": id, "instance_id": Uuid::now_v7()}, "action": "pause"}),
        ),
        (
            methods::FLOW_CONTROL,
            json!({"flow": {"session_id": id, "instance_id": Uuid::now_v7()}, "action": "pause", "expected_revision": 0}),
        ),
        (
            methods::SESSION_FLOWS,
            json!({"session_id": id, "limit": 0}),
        ),
        (
            methods::SESSION_FLOWS,
            json!({"session_id": id, "limit": 51}),
        ),
    ] {
        let reply = dispatch(state.clone(), JsonRpcRequest::new(1, method, invalid)).await;
        assert_eq!(reply.error.unwrap().code, JsonRpcError::INVALID_PARAMS);
    }
    assert!(!data.join("runtime-v1").exists());
    let (first, repeated) = tokio::join!(
        rpc(&state, methods::SESSION_CREATE, params.clone()),
        rpc(&state, methods::SESSION_CREATE, params)
    );
    assert_eq!(first, repeated);
    assert!(first["project_root"].is_null());
    assert!(first["default_flow"].is_null());
    let conflicting = dispatch(
        state.clone(),
        JsonRpcRequest::new(
            1,
            methods::SESSION_CREATE,
            json!({"session_id": id, "title": "Conflicting title"}),
        ),
    )
    .await;
    assert!(conflicting.error.is_some());
    assert_eq!(
        rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await["title"],
        "Projectless work"
    );
}

#[test]
fn daemon_reopening_preserves_selection_and_pause_without_starting_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::now_v7();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id,
            title: "Reopen work".into(),
            project: None,
            configuration: Default::default(),
        })
        .unwrap();
    let first = descriptor(id);
    let second = descriptor(id);
    for descriptor in [&first, &second] {
        let mut flow = catalog.create_flow(descriptor.clone()).unwrap();
        flow.transition(flow.state().revision(), FlowTransition::Activated)
            .unwrap();
    }
    drop(catalog);
    let before = {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
            rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
            rpc(&state, methods::SESSION_SELECT_FLOW, json!({"flow": second.address})).await;
            let before = rpc(&state, methods::FLOW_GET, json!({"flow": second.address})).await;
            rpc(&state, methods::FLOW_CONTROL, json!({"request_id": Uuid::now_v7(), "flow": second.address, "expected_revision": before["execution"]["revision"], "action": "pause"})).await;
            rpc(&state, methods::FLOW_GET, json!({"flow": second.address})).await
        })
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
        let summary = rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
        assert_eq!(summary["default_flow"], json!(second.address.instance_id));
        let reopened = rpc(&state, methods::FLOW_GET, json!({"flow": second.address})).await;
        assert_eq!(reopened, before);
        rpc(&state, methods::FLOW_CONTROL, json!({"request_id": Uuid::now_v7(), "flow": second.address, "expected_revision": reopened["execution"]["revision"], "action": "resume"})).await;
        let resumed = rpc(&state, methods::FLOW_GET, json!({"flow": second.address})).await;
        assert_eq!(resumed["execution"]["pause_count"], 0);
        assert_eq!(resumed["execution"]["state"], reopened["execution"]["state"]);
        assert_eq!(resumed["execution"]["can_start_turn"], true);
    });
}

#[tokio::test]
async fn missing_flow_remains_in_catalog_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::now_v7();
    let mut catalog = root
        .create_session(SessionDescriptor {
            id,
            title: "Incomplete storage".into(),
            project: None,
            configuration: Default::default(),
        })
        .unwrap();
    let first = descriptor(id);
    let missing = descriptor(id);
    drop(catalog.create_flow(first.clone()).unwrap());
    let flow = catalog.create_flow(missing.clone()).unwrap();
    let path = flow.dir().unwrap().to_path_buf();
    drop(flow);
    drop(catalog);
    std::fs::rename(path, dir.path().join("unavailable-flow")).unwrap();
    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    rpc(&state, methods::SESSION_OPEN, json!({"session_id": id})).await;
    let page = rpc(
        &state,
        methods::SESSION_FLOWS,
        json!({"session_id": id, "limit": 1}),
    )
    .await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["instances"][0]["flow"], json!(missing.address));
    assert!(page["instances"][0]["execution"].is_null());
    assert!(page["instances"][0]["unavailable"].is_string());
    let earlier = rpc(
        &state,
        methods::SESSION_FLOWS,
        json!({"session_id": id, "limit": 1, "before": page["next"]}),
    )
    .await;
    assert_eq!(earlier["instances"][0]["flow"], json!(first.address));
    assert_eq!(
        earlier["instances"][0]["execution"]["state"],
        json!(atman_rt::InstanceState::<atman_runtime::event::AtmanUuid>::Prepared)
    );
}

#[tokio::test]
async fn watcher_rpc_replaces_the_observed_registration_and_cancels_the_new_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = RuntimeStore::open(dir.path()).unwrap();
    let id = Uuid::now_v7();
    let mut session = root
        .create_session(SessionDescriptor {
            id,
            title: "Watchers".into(),
            project: None,
            configuration: Default::default(),
        })
        .unwrap();
    let descriptor = descriptor(id);
    let mut instance = session.create_flow(descriptor.clone()).unwrap();
    instance
        .transition(instance.state().revision(), FlowTransition::Activated)
        .unwrap();
    let journal = instance.dir().unwrap().join("events.jsonl");
    drop((instance, session));
    let cursor = std::fs::metadata(&journal).unwrap().len();

    let state = Arc::new(DaemonState::new(dir.path().to_path_buf()));
    let flow = json!(descriptor.address);
    let listing = rpc(&state, methods::FLOW_WATCHERS, json!({"flow": flow})).await;
    assert_eq!(listing["records"], json!([]));
    assert_eq!(std::fs::metadata(&journal).unwrap().len(), cursor);

    let original = json!({
        "id": Uuid::now_v7(), "once": false, "source": {
            "kind": "flow", "source": flow, "filter": {"kind": "final_answers"}
        }
    });
    rpc(
        &state,
        methods::FLOW_SAVE_WATCHER,
        json!({"flow": flow, "replacement": original}),
    )
    .await;
    let page = rpc(&state, methods::FLOW_WATCHERS, json!({"flow": flow})).await;
    let expected = &page["records"][0]["definition"];
    let mut replacement = expected.clone();
    replacement["id"] = json!(Uuid::now_v7());
    replacement["once"] = json!(true);
    let change = json!({"flow": flow, "expected": expected, "replacement": replacement});
    let applied = rpc(&state, methods::FLOW_SAVE_WATCHER, change.clone()).await;
    assert_eq!(
        applied,
        rpc(&state, methods::FLOW_SAVE_WATCHER, change).await
    );
    let page = rpc(&state, methods::FLOW_WATCHERS, json!({"flow": flow})).await;
    assert_eq!(page["records"][0]["status"], "active");
    assert_eq!(page["records"][1]["status"], "cancelled");
    assert_eq!(page["records"][0]["definition"], replacement);
    let cancelled = rpc(
        &state,
        methods::FLOW_CANCEL_WATCHER,
        json!({"flow": flow, "id": applied["id"]}),
    )
    .await;
    assert_eq!(cancelled["receipt"]["journal_id"], flow["instance_id"]);
    let page = rpc(&state, methods::FLOW_WATCH_DIRECTORY, json!({"flow": flow})).await;
    assert_eq!(page["owners"][0]["total"], 2);
    assert_eq!(page["owners"][0]["active"], 0);
}
