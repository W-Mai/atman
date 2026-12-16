//! Detached background watcher that delivers a remote Host's `FinalAnswer` into the local
//! caller's durable inbox using causal `flow.input_status` turn correlation when available.

use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::{
    flow_runtime::host::WeakRuntimeHost,
    flow_store::{
        FlowRef,
        inbox::{DeliveryMode, DeliveryRequest, FlowEventRef, InboxPayload, SenderIdentity},
    },
};

use super::{
    client::{RemoteHostClient, RemoteInputConsumption},
    config::ConfiguredHostEntry,
    handle::derive_deterministic_uuid,
};

const REPLY_WATCH_POLL: Duration = Duration::from_millis(250);
const REPLY_WATCH_MAX_DURATION: Duration = Duration::from_secs(30 * 60);

/// Spawn a detached background watcher that waits for the remote flow's `FinalAnswer` replying to
/// `request_id` (falling back to the next committed `FinalAnswer` after `baseline_pub_id` if the
/// peer daemon does not report `flow.input_status`) and delivers it into the local caller's
/// durable inbox (auto-reconnecting over SSH/HTTP on transient disconnects).
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_remote_reply_watcher(
    local_host: WeakRuntimeHost,
    local_recipient: FlowRef,
    entry: ConfiguredHostEntry,
    remote_session_id: Uuid,
    remote_instance_id: Uuid,
    request_id: Uuid,
    baseline_pub_id: Option<Uuid>,
    pre_submit_busy: bool,
    watch_id: Uuid,
) {
    tokio::spawn(async move {
        let started = Instant::now();
        let remote_handle = format!("{}:{remote_session_id}/{remote_instance_id}", entry.alias);
        let remote_flow_ref = FlowRef {
            session_id: remote_session_id.into(),
            instance_id: atman_rt::FlowInstanceId(remote_instance_id.into()),
        };
        let mut client_opt = RemoteHostClient::connect(&entry).await.ok();
        let mut backoff = REPLY_WATCH_POLL;
        let mut consumed_turn: Option<Uuid> = None;

        while started.elapsed() < REPLY_WATCH_MAX_DURATION {
            let Ok(host) = local_host.upgrade() else {
                return;
            };
            let Ok(worker) = host.flow(&local_recipient).await else {
                return;
            };
            if worker.is_stopped() {
                return;
            }
            drop(worker);
            drop(host);

            if client_opt.is_none() {
                client_opt = RemoteHostClient::connect(&entry).await.ok();
            }
            if let Some(client) = client_opt.as_ref() {
                // Step 1: Query `flow.input_status` for causal turn attribution so a busy target's
                // pre-existing Turn 1 FinalAnswer is never misread as the reply to a queued
                // `next_turn` submission.
                let mut wait_for_consumption = false;
                if consumed_turn.is_none() {
                    match client
                        .read_input_consumption(remote_session_id, remote_instance_id, request_id)
                        .await
                    {
                        RemoteInputConsumption::Committed { turn } => {
                            consumed_turn = Some(turn);
                        }
                        RemoteInputConsumption::Cancelled => {
                            return;
                        }
                        RemoteInputConsumption::Pending => {
                            // Input is still sitting in the remote inbox (e.g., Turn 1 is still
                            // running). Do not match any FinalAnswer until a turn actually commits
                            // this request_id!
                            wait_for_consumption = true;
                        }
                        RemoteInputConsumption::Unavailable => {
                            // Legacy peer or unrecorded mock: if the target wasn't known busy,
                            // fall back to matching the first publication after baseline.
                            wait_for_consumption = pre_submit_busy;
                        }
                    }
                }

                if !wait_for_consumption {
                    match client
                        .list_output_publications(
                            remote_session_id,
                            remote_instance_id,
                            baseline_pub_id,
                        )
                        .await
                    {
                        Ok(pubs) => {
                            backoff = REPLY_WATCH_POLL;
                            let matched = if let Some(target_turn) = consumed_turn {
                                // Match the FinalAnswer produced by the exact turn that consumed
                                // our request_id (or fall back to last new publication if wire
                                // item carries no turn metadata).
                                pubs.iter()
                                    .rev()
                                    .find(|p| p.turn_id == Some(target_turn))
                                    .or_else(|| {
                                        pubs.iter()
                                            .rev()
                                            .find(|p| {
                                                p.turn_id.is_none()
                                                    && (p.publication_id != baseline_pub_id
                                                        || baseline_pub_id.is_none())
                                            })
                                    })
                            } else {
                                pubs.iter().rev().find(|p| {
                                    p.publication_id != baseline_pub_id || baseline_pub_id.is_none()
                                })
                            };
                            if let Some(item) = matched {
                                deliver_remote_reply(
                                    &local_host,
                                    &local_recipient,
                                    watch_id,
                                    &entry.alias,
                                    &remote_handle,
                                    &remote_flow_ref,
                                    item.publication_id,
                                    &item.text,
                                )
                                .await;
                                return;
                            }
                        }
                        Err(_) => {
                            client_opt = None;
                            backoff = (backoff * 2).min(Duration::from_secs(5));
                        }
                    }
                }
            } else {
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
            tokio::time::sleep(backoff).await;
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn deliver_remote_reply(
    local_host: &WeakRuntimeHost,
    local_recipient: &FlowRef,
    watch_id: Uuid,
    host_alias: &str,
    remote_handle: &str,
    remote_flow: &FlowRef,
    publication_id: Option<Uuid>,
    answer_text: &str,
) {
    let Ok(host) = local_host.upgrade() else {
        return;
    };
    let Ok(worker) = host.flow(local_recipient).await else {
        return;
    };
    let pub_bytes = publication_id.map(|u| *u.as_bytes());
    let delivery_request_id = match &pub_bytes {
        Some(bytes) => {
            derive_deterministic_uuid(b"atman:remote-reply-delivery:v1:", &[watch_id.as_bytes(), bytes])
        }
        None => derive_deterministic_uuid(b"atman:remote-reply-delivery:v1:", &[watch_id.as_bytes()]),
    };

    let request = DeliveryRequest {
        expected_head: None,
        request_id: delivery_request_id,
        sender: SenderIdentity::Host(host.generation()),
        recipient: local_recipient.clone(),
        delivery: DeliveryMode::AtBoundary,
        cause: None,
        correlation: Some(watch_id),
        scope: None,
        payload: InboxPayload::Watcher {
            subscription: watch_id,
            source: FlowEventRef {
                flow: remote_flow.clone(),
                sequence: 0,
                index: 0,
            },
            content: serde_json::json!({
                "kind": "remote_final_answer",
                "host": host_alias,
                "handle": remote_handle,
                "publication_id": publication_id.map(|u| u.to_string()),
                "answer": answer_text,
            }),
        },
    };
    let _ = worker.accept_input(request, |_| Ok(())).await;
}
