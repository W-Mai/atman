//! Versioned ACP envelopes for the shared native form registry.

use agent_client_protocol::{Client, Error, v1, v2};
use serde_json::{Map, Value};

pub(super) fn supports_v1(capabilities: &v1::schema::ClientCapabilities) -> bool {
    capabilities
        .elicitation
        .as_ref()
        .is_some_and(v1::schema::ElicitationCapabilities::supports_form)
}

pub(super) fn supports_v2(capabilities: &v2::schema::ClientCapabilities) -> bool {
    capabilities
        .elicitation
        .as_ref()
        .is_some_and(v2::schema::ElicitationCapabilities::supports_form)
}

pub(super) async fn ask_v1(
    connection: v1::ConnectionTo<Client>,
    session: v1::schema::SessionId,
    schema: Value,
) -> Result<Option<Map<String, Value>>, Error> {
    use v1::schema::{
        CreateElicitationRequest, ElicitationAction, ElicitationFormMode, ElicitationSessionScope,
    };
    let schema = serde_json::from_value(schema).map_err(super::runtime_error)?;
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(session), schema);
    let request = connection.send_request(CreateElicitationRequest::new(
        mode,
        "Atman requests your input",
    ));
    let _cancel = super::CancelPendingRequest(request.cancellation_handle());
    let reply = request.block_task().await?;
    match reply.action {
        ElicitationAction::Accept(accepted) => {
            accepted_content(accepted.content.unwrap_or_default())
        }
        _ => Ok(None),
    }
}

pub(super) async fn ask_v2(
    connection: v2::ConnectionTo<Client>,
    session: v2::schema::SessionId,
    schema: Value,
) -> Result<Option<Map<String, Value>>, Error> {
    use v2::schema::{
        CreateElicitationRequest, ElicitationAction, ElicitationFormMode, ElicitationSessionScope,
    };
    let schema = serde_json::from_value(schema).map_err(super::runtime_error)?;
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(session), schema);
    let request = connection.send_request(CreateElicitationRequest::new(
        mode,
        "Atman requests your input",
    ));
    let _cancel = super::CancelPendingRequest(request.cancellation_handle());
    let reply = request.block_task().await?;
    match reply.action {
        ElicitationAction::Accept(accepted) => {
            accepted_content(accepted.content.unwrap_or_default())
        }
        _ => Ok(None),
    }
}

fn accepted_content(content: impl serde::Serialize) -> Result<Option<Map<String, Value>>, Error> {
    match serde_json::to_value(content).map_err(super::runtime_error)? {
        Value::Object(content) => Ok(Some(content)),
        _ => Err(super::invalid("expected form answer object")),
    }
}
