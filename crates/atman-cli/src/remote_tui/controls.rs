//! One retained Profile batch per selected Host.

use anyhow::Result;
use atman_proto::{
    SessionId,
    flows::{ControlFlowBatchRequest, ControlFlowRequest, FlowAddress, FlowControl},
};
use atman_runtime::flow_store::control::ControlAction;
use atman_tui::{
    control::RemoteHost,
    flow_hub::{ControlBatchPage, OperatorControl},
};
use uuid::Uuid;

use super::{HostCatalog, connect};

pub(crate) async fn operate(
    host: &RemoteHost,
    id: Uuid,
    targets: &[OperatorControl],
    submit: bool,
) -> Result<ControlBatchPage> {
    let (client, _, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let request_id = stable_id(&[
        id.as_bytes(),
        host.profile.as_bytes(),
        host.alias.as_bytes(),
    ]);
    let commands = targets
        .iter()
        .map(|target| {
            let session = target.target.session_id.0;
            let flow = target.target.instance_id.0.0;
            ControlFlowRequest {
                flow: FlowAddress {
                    session_id: SessionId(session),
                    instance_id: flow,
                },
                request_id: stable_id(&[
                    request_id.as_bytes(),
                    session.as_bytes(),
                    flow.as_bytes(),
                ]),
                expected_revision: target.expected_revision,
                action: match target.action {
                    ControlAction::Pause => FlowControl::Pause,
                    ControlAction::Resume => FlowControl::Resume,
                    ControlAction::CancelTurn => FlowControl::CancelTurn,
                    ControlAction::Recover => FlowControl::Recover,
                    ControlAction::Close => FlowControl::Close,
                    ControlAction::ReleasePause => FlowControl::ReleasePause,
                },
                pause_key: target.pause_key,
            }
        })
        .collect();
    let request = ControlFlowBatchRequest {
        request_id,
        commands,
    };
    let record = if submit {
        match client.control_batch(&request).await {
            Err(atman_client::ClientError::Transport(_)) => {
                client.control_batch_status(&request).await?
            }
            result => result?,
        }
    } else {
        client.control_batch_status(&request).await?
    };
    Ok(ControlBatchPage {
        record,
        issues: vec![],
    })
}

fn stable_id(fields: &[&[u8]]) -> Uuid {
    let mut hash = blake3::Hasher::new_derive_key("atman selected host controls v1");
    for field in fields {
        hash.update(field);
    }
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash.finalize().as_bytes()[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}
