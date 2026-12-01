use super::{LlmRequest, OpenAiApi, ProviderRegistry, ReasoningSelection};
use tokio_util::sync::CancellationToken;

/// An unsaved model target. Probing uses a fixed prompt and never dispatches returned tools.
pub struct DraftModelProbe<'a> {
    pub identity: Option<&'a str>,
    pub provider: &'a str,
    pub model: &'a str,
    pub api: Option<OpenAiApi>,
    pub max_tokens: Option<u32>,
    pub reasoning: &'a ReasoningSelection,
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("Model test cancelled")]
    Cancelled,
    #[error("{0}")]
    Reasoning(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    TimedOut(String),
}

pub async fn test_model_endpoint(
    registry: &ProviderRegistry,
    draft: DraftModelProbe<'_>,
    cancel: &CancellationToken,
) -> Result<String, ProbeError> {
    if cancel.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    let snapshot = registry.models().draft_model_call_config(
        draft.identity,
        draft.provider,
        draft.model,
        draft.api,
        draft.max_tokens,
    );
    let reasoning = snapshot
        .resolve_reasoning(draft.reasoning)
        .map_err(ProbeError::Reasoning)?;
    let provider = registry
        .resolve_call(&snapshot)
        .map_err(|error| ProbeError::Unavailable(error.to_string()))?
        .ok_or_else(|| {
            ProbeError::Unavailable(format!("Provider {} is unavailable", draft.provider))
        })?;
    let endpoint = registry
        .models()
        .all_provider_entries()
        .into_iter()
        .find(|(name, _)| name == draft.provider)
        .and_then(|(_, entry)| entry.api_endpoint(draft.api))
        .unwrap_or_else(|| "provider-managed endpoint".into());
    let request = LlmRequest {
        model: draft.model.to_owned(),
        messages: vec![crate::provider::user_text_message(
            "Reply with OK. Do not call any tools.",
        )],
        system: None,
        input: crate::Value::Unit,
        schema: None,
        cache_prompt: false,
        prompt_cache_key: None,
        tools: vec![crate::tool::ToolSpec {
            name: "connection_probe".into(),
            description: Some("A test-only function with no external effects.".into()),
            input_schema: serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
        }],
        reasoning: reasoning.clone(),
        stall_timeout_secs: 0,
    };
    let observable = provider.call_streaming(request);
    let _cancel_on_drop = observable.cancel.drop_guard();
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(ProbeError::Cancelled),
        result = tokio::time::timeout(std::time::Duration::from_secs(60), observable.output) => result,
    };
    let label = format!(
        "{} / {} · {endpoint} · reasoning {}",
        draft.provider, draft.model, reasoning
    );
    match result {
        Ok(Ok(_)) => Ok(format!("{label}: request accepted; no tools executed")),
        Ok(Err(error)) => Err(ProbeError::Failed(format!("{label}: {error}"))),
        Err(_) => Err(ProbeError::TimedOut(format!(
            "{label}: timed out after 60s"
        ))),
    }
}
