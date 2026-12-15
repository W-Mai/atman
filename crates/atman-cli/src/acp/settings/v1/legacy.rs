//! The pre-0.13.5 ACP v1 model selector was removed from the SDK. Keep the
//! SDK's request decoding and setup responses, extending only their wire shape.

use agent_client_protocol::{JsonRpcRequest, JsonRpcResponse, v1::schema};
use serde::{Deserialize, Serialize};

use super::Snapshot;

macro_rules! setup_request {
    ($request:ident, $method:literal) => {
        #[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
        #[serde(transparent)]
        #[request(method = $method, response = WithModels<<schema::$request as JsonRpcRequest>::Response>)]
        pub(in crate::acp) struct $request(pub schema::$request);
    };
}

setup_request!(NewSessionRequest, "session/new");
setup_request!(LoadSessionRequest, "session/load");
setup_request!(ResumeSessionRequest, "session/resume");
setup_request!(ForkSessionRequest, "session/fork");

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
pub(in crate::acp) struct WithModels<T> {
    #[serde(flatten)]
    response: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<ModelState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelState {
    current_model_id: String,
    available_models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelInfo {
    model_id: String,
    name: String,
    description: Option<String>,
}

pub(in crate::acp) fn with_models<T>(response: T, snapshot: Snapshot) -> WithModels<T> {
    WithModels {
        response,
        models: snapshot.model.map(|model| ModelState {
            current_model_id: model.current,
            available_models: model
                .choices
                .into_iter()
                .map(|choice| ModelInfo {
                    model_id: choice.id,
                    name: choice.name,
                    description: choice.description,
                })
                .collect(),
        }),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[serde(rename_all = "camelCase")]
#[request(method = "session/set_model", response = SetModelResponse)]
pub(in crate::acp) struct SetModelRequest {
    pub session_id: schema::SessionId,
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
pub(in crate::acp) struct SetModelResponse {}
