//! Next-turn user-voiced prompt suggestions for focused empty composers.
//!
//! Suggestions are non-blocking, ephemeral, and strictly bound to a Flow's current
//! `HistoryHead` (durable flows) or `FlowPosition` (transient Quick Ask). They never
//! enter message history, never hold a turn lease, and never inherit invocation `effort`.

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use atman_rt::{InstanceActivity, InstanceState};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{
    Executor,
    config_hub::ConfigHub,
    flow_runtime::{FlowViewSnapshot, FlowWorker},
    flow_store::{FlowInstanceId, branches::HistoryHead, position::FlowPosition},
    memory::{goal::GoalStatus, todo::TodoStatus},
    message::{Message, MessageOrigin, MessagePart, MessageRole},
    provider::{LlmRequest, ReasoningSelection, user_text_message},
    session::FormRegistry,
};

const DEFAULT_MODEL_ALIAS: &str = "cheap";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const STALL_TIMEOUT_SECS: u64 = 8;
const MAX_CACHE_ENTRIES: usize = 24;
const MAX_RECENT_USER_TURNS: usize = 5;
const MAX_USER_TURN_CHARS: usize = 300;
const MAX_ANSWER_HEAD_CHARS: usize = 500;
const MAX_ANSWER_TAIL_CHARS: usize = 900;
const MAX_TOOL_SUMMARY_ITEMS: usize = 8;
const MAX_SUGGESTION_CHARS: usize = 120;

/// Freshness identity binding a prompt suggestion to one exact conversation state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FreshnessKey {
    Durable(HistoryHead),
    Transient(FlowPosition),
}

impl FreshnessKey {
    fn digest(&self) -> [u8; 32] {
        let bytes = match self {
            Self::Durable(head) => serde_json::to_vec(head).unwrap_or_default(),
            Self::Transient(position) => serde_json::to_vec(position).unwrap_or_default(),
        };
        *blake3::hash(&bytes).as_bytes()
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct CacheKey {
    flow_id: FlowInstanceId,
    freshness_digest: [u8; 32],
    prompt_hash: [u8; 32],
    model: String,
}

#[derive(Default)]
struct CacheInner {
    completed: HashMap<CacheKey, Option<String>>,
    order: VecDeque<CacheKey>,
    in_flight: HashMap<CacheKey, watch::Receiver<Option<Option<String>>>>,
}

/// Per-Session bounded cache with in-flight request coalescing.
#[derive(Default)]
pub struct PromptSuggestionCache {
    inner: Mutex<CacheInner>,
}

enum CacheLookup {
    Hit(Option<String>),
    Wait(watch::Receiver<Option<Option<String>>>),
    Lead(watch::Sender<Option<Option<String>>>),
}

struct InFlightGuard<'a> {
    cache: &'a PromptSuggestionCache,
    key: CacheKey,
    sender: Option<watch::Sender<Option<Option<String>>>>,
}

impl<'a> InFlightGuard<'a> {
    fn complete(mut self, value: Option<String>, store_in_cache: bool) {
        let mut inner = self.cache.inner.lock().unwrap();
        inner.in_flight.remove(&self.key);
        if store_in_cache {
            if !inner.completed.contains_key(&self.key) {
                inner.order.push_back(self.key.clone());
            }
            inner.completed.insert(self.key.clone(), value.clone());
            while inner.order.len() > MAX_CACHE_ENTRIES {
                if let Some(evicted) = inner.order.pop_front() {
                    inner.completed.remove(&evicted);
                }
            }
        }
        drop(inner);
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(Some(value));
        }
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let mut inner = self.cache.inner.lock().unwrap();
            inner.in_flight.remove(&self.key);
            drop(inner);
            // Dropping `sender` without sending `Some(None)` signals waiters that the leader
            // aborted/cancelled so non-cancelled waiters can retry as leader instead of getting
            // poisoned with `None`.
            drop(sender);
        }
    }
}

impl PromptSuggestionCache {
    fn lookup_or_lead(&self, key: CacheKey) -> CacheLookup {
        let mut inner = self.inner.lock().unwrap();
        if let Some(value) = inner.completed.get(&key) {
            return CacheLookup::Hit(value.clone());
        }
        if let Some(rx) = inner.in_flight.get(&key) {
            return CacheLookup::Wait(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        inner.in_flight.insert(key, rx);
        CacheLookup::Lead(tx)
    }
}

/// Seed the user-editable prompt file once (without clobbering edits) and load its current text
/// alongside a blake3 content hash so edits take effect immediately without restarting.
pub fn load_prompt_template(config_dir: &Path) -> (String, [u8; 32]) {
    let _ = crate::templates::ensure_user_prompt_suggestion_template(config_dir);
    let path = config_dir.join("prompts").join("prompt-suggestion.md");
    let text = match std::fs::read_to_string(&path) {
        Ok(content) if !content.trim().is_empty() => content,
        _ => crate::templates::PROMPT_SUGGESTION_MD.to_owned(),
    };
    let hash = *blake3::hash(text.as_bytes()).as_bytes();
    (text, hash)
}

/// Generate (or return cached) next-turn user-voiced prompt suggestion for one loaded FlowWorker.
///
/// Always returns `None` silently when disabled, ineligible, cancelled, timed out, or errored.
pub async fn generate_for_worker(
    worker: &FlowWorker,
    executor: &Executor,
    config_hub: &ConfigHub,
    freshness: FreshnessKey,
    extra_forms: Vec<Arc<FormRegistry>>,
    cancel: CancellationToken,
) -> Option<String> {
    if cancel.is_cancelled() || worker.is_stopped() {
        return None;
    }

    let config_hub_read = config_hub.clone();
    let settings = crate::read_work::capture(move || {
        let enabled = config_hub_read.prompt_suggestion_enabled().unwrap_or(true);
        if !enabled {
            return None;
        }
        let configured_model = config_hub_read.prompt_suggestion_model().ok().flatten();
        let (template, hash) = load_prompt_template(config_hub_read.config_dir());
        Some((configured_model, template, hash))
    })
    .await
    .ok()??;
    let (configured_model, system_prompt, prompt_hash) = settings;

    if cancel.is_cancelled() {
        return None;
    }

    let snapshot = worker.view_snapshot().await.ok()?;
    if !is_eligible(worker, &snapshot, &freshness, extra_forms) {
        return None;
    }

    let context = worker.context();
    let messages = context.messages_full();
    let user_prompt = extract_context(&messages, &snapshot, worker.is_transient())?;

    let preferred = context.input_preferences().and_then(|prefs| prefs.model);
    let (model_cfg, provider) =
        resolve_suggestion_model(executor, configured_model.as_deref(), preferred.as_deref())?;

    let cache_key = CacheKey {
        flow_id: worker.address().instance_id.clone(),
        freshness_digest: freshness.digest(),
        prompt_hash,
        model: model_cfg.api_model.clone(),
    };

    let cache = &context.prompt_suggestions;
    let mut attempts = 0u8;
    let guard = loop {
        match cache.lookup_or_lead(cache_key.clone()) {
            CacheLookup::Hit(value) => return value,
            CacheLookup::Wait(mut rx) => {
                let waited = loop {
                    if let Some(value) = rx.borrow_and_update().clone() {
                        return value;
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return None,
                        changed = rx.changed() => {
                            if changed.is_err() {
                                break false;
                            }
                        }
                    }
                };
                if waited || attempts >= 1 {
                    return None;
                }
                attempts += 1;
            }
            CacheLookup::Lead(sender) => {
                break InFlightGuard {
                    cache,
                    key: cache_key,
                    sender: Some(sender),
                };
            }
        }
    };

    let req = LlmRequest {
        model: model_cfg.api_model,
        messages: vec![user_text_message(user_prompt)],
        system: Some(system_prompt),
        input: atman_rt::Value::Unit,
        schema: None,
        cache_prompt: false,
        prompt_cache_key: None,
        tools: Vec::new(),
        reasoning: ReasoningSelection::ProviderDefault,
        stall_timeout_secs: STALL_TIMEOUT_SECS,
    };

    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => return None,
        result = tokio::time::timeout(REQUEST_TIMEOUT, provider.call(req)) => result,
    };

    match outcome {
        Ok(Ok(response)) => {
            let suggestion = extract_assistant_text(&response.message)
                .as_deref()
                .and_then(sanitize_suggestion);
            guard.complete(suggestion.clone(), true);
            suggestion
        }
        _ => {
            // Do not permanently cache transient network/provider errors or timeouts.
            guard.complete(None, false);
            None
        }
    }
}

fn resolve_suggestion_model(
    executor: &Executor,
    configured_model: Option<&str>,
    preferred_model: Option<&str>,
) -> Option<(
    crate::model_registry::ModelCallConfig,
    Arc<dyn crate::provider::Provider>,
)> {
    let try_alias = |alias: &str| {
        let trimmed = alias.trim();
        if trimmed.is_empty() {
            return None;
        }
        let cfg = executor.providers.models().model_call_config(trimmed);
        executor
            .providers
            .resolve_call(&cfg)
            .ok()
            .flatten()
            .map(|provider| (cfg, provider))
    };

    if let Some(alias) = configured_model
        && let Some(pair) = try_alias(alias)
    {
        return Some(pair);
    }
    if let Some(pair) = try_alias(DEFAULT_MODEL_ALIAS) {
        return Some(pair);
    }
    if let Some(alias) = preferred_model
        && let Some(pair) = try_alias(alias)
    {
        return Some(pair);
    }
    try_alias("smart")
}

fn is_eligible(
    worker: &FlowWorker,
    snapshot: &FlowViewSnapshot,
    freshness: &FreshnessKey,
    extra_forms: Vec<Arc<FormRegistry>>,
) -> bool {
    if !matches!(
        snapshot.status.execution.state(),
        InstanceState::Prepared | InstanceState::Open(InstanceActivity::Idle)
    ) {
        return false;
    }
    if !snapshot.pending.is_empty() {
        return false;
    }
    if snapshot
        .status
        .goal
        .as_ref()
        .is_some_and(|goal| goal.status == GoalStatus::Active)
    {
        return false;
    }
    match freshness {
        FreshnessKey::Durable(expected_head) => {
            if snapshot.status.history_head.as_ref() != Some(expected_head) {
                return false;
            }
        }
        FreshnessKey::Transient(expected_cursor) => {
            if &snapshot.status.cursor != expected_cursor {
                return false;
            }
        }
    }
    !worker.awaits_user(extra_forms)
}

fn is_authentic_user_message(message: &Message) -> bool {
    message.role == MessageRole::User
        && matches!(
            message.origin,
            MessageOrigin::User | MessageOrigin::Interjection
        )
}

fn extract_user_text(message: &Message) -> Option<String> {
    if let Some(presentation) = message.input_presentation() {
        let trimmed = presentation.prompt.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let mut joined = String::new();
    for part in &message.parts {
        if let MessagePart::Text { text } = part {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                if !joined.is_empty() {
                    joined.push('\n');
                }
                joined.push_str(trimmed);
            }
        }
    }
    (!joined.is_empty()).then_some(joined)
}

fn extract_assistant_text(message: &Message) -> Option<String> {
    let mut joined = String::new();
    for part in &message.parts {
        match part {
            MessagePart::Text { text } | MessagePart::FinalAnswerSummary { text } => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    if !joined.is_empty() {
                        joined.push('\n');
                    }
                    joined.push_str(trimmed);
                }
            }
            _ => {}
        }
    }
    (!joined.is_empty()).then_some(joined)
}

/// Build bounded, structured prompt context from authentic user messages, last assistant reply,
/// last-turn tool activity, and active plan/todos. Returns `None` if no authentic user turn
/// has received a reply yet.
pub fn extract_context(
    messages: &[Message],
    snapshot: &FlowViewSnapshot,
    is_quick_ask: bool,
) -> Option<String> {
    let mut user_turns: Vec<(usize, String)> = Vec::new();
    for (idx, msg) in messages.iter().enumerate() {
        if is_authentic_user_message(msg)
            && let Some(text) = extract_user_text(msg)
        {
            user_turns.push((idx, text));
        }
    }
    let &(last_user_idx, _) = user_turns.last()?;

    let last_reply = messages[last_user_idx + 1..]
        .iter()
        .rev()
        .find(|m| {
            m.role == MessageRole::Assistant
                && (m.origin == MessageOrigin::FinalAnswer || m.is_visible_assistant_reply())
        })
        .and_then(extract_assistant_text)?;

    let mut out = String::new();
    if is_quick_ask {
        out.push_str("<surface>quick_ask_side_conversation</surface>\n\n");
    }

    out.push_str("<recent_user_messages>\n");
    let start = user_turns.len().saturating_sub(MAX_RECENT_USER_TURNS);
    for (_, text) in &user_turns[start..] {
        out.push_str("- ");
        out.push_str(&clip_single_block(text, MAX_USER_TURN_CHARS));
        out.push('\n');
    }
    out.push_str("</recent_user_messages>\n\n");

    if !is_quick_ask {
        let mut plan_section = String::new();
        if let Some(goal) = snapshot.status.goal.as_ref() {
            plan_section.push_str(&format!(
                "Goal ({:?}): {}\n",
                goal.status,
                clip_single_block(&goal.objective, 200)
            ));
        }
        if let Some(plan) = snapshot.planning.plan(None) {
            plan_section.push_str(&format!("Plan: {}\n", clip_single_block(&plan.title, 120)));
            for step in plan.steps.iter().take(10) {
                let mark = if step.done { "[x]" } else { "[ ]" };
                plan_section.push_str(&format!(
                    "  {mark} {}\n",
                    clip_single_block(&step.text, 120)
                ));
            }
        }
        let open_todos: Vec<_> = snapshot
            .planning
            .todos
            .iter()
            .filter(|todo| todo.status != TodoStatus::Done)
            .take(8)
            .collect();
        if !open_todos.is_empty() {
            plan_section.push_str("Open todos:\n");
            for todo in open_todos {
                plan_section.push_str(&format!(
                    "  - ({:?}) {}: {}\n",
                    todo.status,
                    clip_single_block(&todo.where_, 80),
                    clip_single_block(&todo.how, 120)
                ));
            }
        }
        if !plan_section.is_empty() {
            out.push_str("<plan_and_todos>\n");
            out.push_str(&plan_section);
            out.push_str("</plan_and_todos>\n\n");
        }
    }

    let mut tools = Vec::new();
    let mut error_ids = std::collections::HashSet::new();
    for msg in &messages[last_user_idx + 1..] {
        for part in &msg.parts {
            if let MessagePart::ToolResult {
                tool_use_id,
                is_error: true,
                ..
            } = part
            {
                error_ids.insert(tool_use_id.as_str());
            }
        }
    }
    for msg in &messages[last_user_idx + 1..] {
        for part in &msg.parts {
            if let MessagePart::ToolUse {
                id, name, intent, ..
            } = part
            {
                if name == "final.answer" {
                    continue;
                }
                let status = if error_ids.contains(id.as_str()) {
                    "error"
                } else {
                    "ok"
                };
                let summary = intent
                    .as_ref()
                    .map(|i| clip_single_block(i.as_str(), 80))
                    .filter(|s| !s.is_empty());
                let entry = match summary {
                    Some(summary) => format!("- {name} ({status}): {summary}"),
                    None => format!("- {name} ({status})"),
                };
                tools.push(entry);
            }
        }
    }
    if !tools.is_empty() {
        out.push_str("<recent_tool_activity>\n");
        let tool_start = tools.len().saturating_sub(MAX_TOOL_SUMMARY_ITEMS);
        for line in &tools[tool_start..] {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str("</recent_tool_activity>\n\n");
    }

    out.push_str("<last_assistant_reply>\n");
    out.push_str(&clip_head_tail(
        &last_reply,
        MAX_ANSWER_HEAD_CHARS,
        MAX_ANSWER_TAIL_CHARS,
    ));
    out.push_str("\n</last_assistant_reply>\n");

    Some(out)
}

fn strip_think_blocks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<think>".len()..];
        if let Some(end) = after.find("</think>") {
            rest = &after[end + "</think>".len()..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Sanitize model output into a single concise user-voiced line, or `None` if empty/invalid.
pub fn sanitize_suggestion(raw: &str) -> Option<String> {
    let cleaned_raw = strip_think_blocks(raw);
    let mut line = cleaned_raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))?;

    for prefix in [
        "User:",
        "user:",
        "USER:",
        "Suggestion:",
        "suggestion:",
        "Next:",
        "next:",
        "Prompt:",
        "prompt:",
        "用户：",
        "用户:",
        "建议：",
        "建议:",
        "下一步：",
        "下一步:",
    ] {
        if let Some(rest) = line.strip_prefix(prefix) {
            line = rest.trim();
        }
    }

    for bullet in ["- ", "* ", "• ", "> "] {
        if let Some(rest) = line.strip_prefix(bullet) {
            line = rest.trim();
        }
    }
    if let Some((num, rest)) = line.split_once(". ")
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
    {
        line = rest.trim();
    }

    loop {
        let stripped = line
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| line.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .or_else(|| line.strip_prefix('`').and_then(|s| s.strip_suffix('`')))
            .or_else(|| line.strip_prefix('「').and_then(|s| s.strip_suffix('」')))
            .or_else(|| line.strip_prefix('『').and_then(|s| s.strip_suffix('』')))
            .or_else(|| line.strip_prefix('“').and_then(|s| s.strip_suffix('”')));
        match stripped {
            Some(inner) => line = inner.trim(),
            None => break,
        }
    }

    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }

    let lower = collapsed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "none"
            | "null"
            | "n/a"
            | "no suggestion"
            | "no_suggestion"
            | "nothing"
            | "empty"
            | "无"
            | "暂无"
            | "没有"
            | "无需建议"
    ) {
        return None;
    }

    for forbidden in [
        "would you like",
        "do you want me",
        "shall i ",
        "should i ",
        "i can ",
        "let me ",
        "here is ",
        "here's ",
        "我可以帮你",
        "需要我帮你",
        "需要我",
        "要不要我",
        "你是否需要",
        "请问您",
        "您可以",
    ] {
        if lower.starts_with(forbidden) {
            return None;
        }
    }

    let char_count = collapsed.chars().count();
    if char_count <= MAX_SUGGESTION_CHARS {
        Some(collapsed)
    } else {
        let clipped: String = collapsed.chars().take(MAX_SUGGESTION_CHARS).collect();
        // Avoid slicing ASCII words in half when whitespace is available near the end.
        if let Some(idx) = clipped.rfind(' ')
            && idx >= clipped.len() / 2
        {
            Some(clipped[..idx].trim_end().to_owned())
        } else {
            Some(clipped)
        }
    }
}

fn clip_single_block(text: &str, max_chars: usize) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = compact.chars().count();
    if count <= max_chars {
        compact
    } else {
        let mut clipped: String = compact.chars().take(max_chars.saturating_sub(1)).collect();
        clipped.push('…');
        clipped
    }
}

fn clip_head_tail(text: &str, head_chars: usize, tail_chars: usize) -> String {
    let total = text.chars().count();
    if total <= head_chars + tail_chars + 16 {
        return text.trim().to_owned();
    }
    let head: String = text.chars().take(head_chars).collect();
    let tail: String = text
        .chars()
        .skip(total.saturating_sub(tail_chars))
        .collect();
    format!("{}\n...\n{}", head.trim_end(), tail.trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow_runtime::host::RuntimeHost;
    use crate::flow_store::{EntrySnapshot, FlowDescriptor, FlowRef, SessionDescriptor};
    use crate::provider::{AssistantMessage, CallTiming, Provider, StopReason};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    #[test]
    fn sanitize_strips_wrapping_and_rejects_assistant_voice() {
        assert_eq!(
            sanitize_suggestion("  「跑一下单测看有没有挂」  "),
            Some("跑一下单测看有没有挂".into())
        );
        assert_eq!(
            sanitize_suggestion("User: \"Run cargo test on prompt_suggestion\""),
            Some("Run cargo test on prompt_suggestion".into())
        );
        assert_eq!(
            sanitize_suggestion("1. 继续把 Web UI 接上"),
            Some("继续把 Web UI 接上".into())
        );
        assert_eq!(sanitize_suggestion(""), None);
        assert_eq!(sanitize_suggestion("   \n  "), None);
        assert_eq!(sanitize_suggestion("NO_SUGGESTION"), None);
        assert_eq!(sanitize_suggestion("无"), None);
        assert_eq!(
            sanitize_suggestion("Would you like me to run the tests?"),
            None
        );
        assert_eq!(sanitize_suggestion("我可以帮你跑一下测试"), None);
        assert_eq!(sanitize_suggestion("要不要我直接提交代码？"), None);
        assert_eq!(
            sanitize_suggestion("<think>let me check what user wants</think>\nRun cargo test now"),
            Some("Run cargo test now".into())
        );
        assert_eq!(sanitize_suggestion("<think>unterminated reasoning"), None);
    }

    #[test]
    fn load_prompt_template_seeds_once_and_preserves_user_edits() {
        let dir = tempfile::tempdir().unwrap();
        let (default_text, default_hash) = load_prompt_template(dir.path());
        assert_eq!(default_text, crate::templates::PROMPT_SUGGESTION_MD);
        let path = dir.path().join("prompts/prompt-suggestion.md");
        assert!(path.is_file());

        let custom = "Always suggest a 3-word user command.";
        std::fs::write(&path, custom).unwrap();
        let (loaded, custom_hash) = load_prompt_template(dir.path());
        assert_eq!(loaded, custom);
        assert_ne!(default_hash, custom_hash);
        // Re-running ensure_managed_agent_at must preserve user edits.
        crate::templates::ensure_managed_agent_at(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), custom);
    }

    struct CountingProvider {
        calls: Arc<AtomicUsize>,
        reply: String,
    }

    impl Provider for CountingProvider {
        fn name(&self) -> &str {
            "test-cheap"
        }

        fn call<'a>(
            &'a self,
            req: LlmRequest,
        ) -> crate::tool::BoxFut<'a, Result<AssistantMessage, crate::RuntimeError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                let turn = crate::event::TurnId::new(Uuid::now_v7().into());
                Ok(AssistantMessage {
                    message: Message::assistant_text(turn, self.reply.clone()),
                    stop_reason: StopReason::End,
                    token_usage: Default::default(),
                    timing: CallTiming::default(),
                    model: req.model,
                    response_id: None,
                })
            })
        }

        fn call_streaming(&self, _req: LlmRequest) -> crate::Observable<AssistantMessage> {
            unimplemented!("call_streaming is unused in prompt_suggestion tests")
        }
    }

    #[tokio::test]
    async fn generate_for_worker_caches_coalesces_and_respects_toggle() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let config_dir = root.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            "[composer]\nprompt_suggestion_model = \"test-cheap/fast\"\n",
        )
        .unwrap();
        let hub = ConfigHub::from_config_dir(&config_dir);

        let host = RuntimeHost::default();
        let session_id = Uuid::now_v7();
        let session = host
            .create_session(
                &data,
                SessionDescriptor {
                    id: session_id,
                    title: "Prompt Suggestion".into(),
                    project: None,
                    configuration: Default::default(),
                },
            )
            .await
            .unwrap();
        let worker = session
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
                    bundle: crate::source_program::RevisionBundle {
                        entry: "entry:main.at".into(),
                        edges: Default::default(),
                        sources: [(
                            "entry:main.at".into(),
                            "flow main(input: string) -> string { return input }".into(),
                        )]
                        .into(),
                    },
                }
                .into(),
            })
            .await
            .unwrap();

        let head = worker
            .view_snapshot()
            .await
            .unwrap()
            .status
            .history_head
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let executor = Executor::new();
        executor.providers.register(Arc::new(CountingProvider {
            calls: calls.clone(),
            reply: "跑一下测试看下".into(),
        }));
        executor.providers.set_default("test-cheap");

        // Empty session with no authentic user turns returns None and calls no LLM.
        let empty = generate_for_worker(
            &worker,
            &executor,
            &hub,
            FreshnessKey::Durable(head.clone()),
            Vec::new(),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(empty, None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Seed an authentic user turn + final answer into context.
        let turn = crate::event::TurnId::new(Uuid::now_v7().into());
        worker.context().append_message(
            Message::user_text(turn.clone(), "把 config_hub 改好了"),
            None,
        );
        let mut reply = Message::assistant_text(turn, "已改完 config_hub 并通过编译。");
        reply.origin = MessageOrigin::FinalAnswer;
        worker.context().append_message(reply, None);

        // Concurrent requests for the same (flow, head) coalesce into 1 LLM call.
        let (a, b) = tokio::join!(
            generate_for_worker(
                &worker,
                &executor,
                &hub,
                FreshnessKey::Durable(head.clone()),
                Vec::new(),
                CancellationToken::new(),
            ),
            generate_for_worker(
                &worker,
                &executor,
                &hub,
                FreshnessKey::Durable(head.clone()),
                Vec::new(),
                CancellationToken::new(),
            ),
        );
        assert_eq!(a.as_deref(), Some("跑一下测试看下"));
        assert_eq!(b.as_deref(), Some("跑一下测试看下"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Subsequent request hits cache (still 1 LLM call).
        let c = generate_for_worker(
            &worker,
            &executor,
            &hub,
            FreshnessKey::Durable(head.clone()),
            Vec::new(),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(c.as_deref(), Some("跑一下测试看下"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Disabling via ConfigHub suppresses immediately.
        hub.set_prompt_suggestion_enabled(false).unwrap();
        let disabled = generate_for_worker(
            &worker,
            &executor,
            &hub,
            FreshnessKey::Durable(head),
            Vec::new(),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(disabled, None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn configured_model_failure_falls_back_through_cheap_preferred_and_smart() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let config_dir = root.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        // Configure an unresolvable prompt_suggestion_model alongside real fallback aliases.
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[composer]
prompt_suggestion_model = "missing-provider/gone"

[providers.cheap-provider]
kind = "openai-compat"
api_key = "test-key"
base_url = "https://gateway.example/v1"

[providers.pref-provider]
kind = "openai-compat"
api_key = "test-key"
base_url = "https://gateway.example/v1"

[providers.smart-provider]
kind = "openai-compat"
api_key = "test-key"
base_url = "https://gateway.example/v1"

[models.cheap_model]
provider = "cheap-provider"
model = "vendor/cheap-model"

[models.pref_model]
provider = "pref-provider"
model = "vendor/pref-model"

[models.smart_model]
provider = "smart-provider"
model = "vendor/smart-model"

[alias.cheap]
model = "cheap_model"

[alias.smart]
model = "smart_model"
"#,
        )
        .unwrap();
        let hub = ConfigHub::from_config_dir(&config_dir);
        hub.reload().unwrap();

        let cheap_calls = Arc::new(AtomicUsize::new(0));
        let pref_calls = Arc::new(AtomicUsize::new(0));
        let smart_calls = Arc::new(AtomicUsize::new(0));

        // 1) Configured model missing -> falls back to `cheap`.
        let mut exec_cheap = Executor::new();
        exec_cheap.providers = crate::provider::ProviderRegistry::with_models(hub.models().clone());
        exec_cheap
            .providers
            .register(Arc::new(NamedCountingProvider {
                name: "cheap-provider",
                calls: cheap_calls.clone(),
                reply: "fallback via cheap".into(),
            }));
        exec_cheap
            .providers
            .register(Arc::new(NamedCountingProvider {
                name: "smart-provider",
                calls: smart_calls.clone(),
                reply: "fallback via smart".into(),
            }));
        let (cfg, prov) = resolve_suggestion_model(
            &exec_cheap,
            Some("missing-provider/gone"),
            Some("pref_model"),
        )
        .expect("should fall back to cheap");
        assert_eq!(cfg.api_model, "vendor/cheap-model");
        assert_eq!(prov.name(), "cheap-provider");

        // 2) Configured & cheap both missing -> falls back to session preferred model.
        let mut exec_pref = Executor::new();
        exec_pref.providers = crate::provider::ProviderRegistry::with_models(hub.models().clone());
        exec_pref
            .providers
            .register(Arc::new(NamedCountingProvider {
                name: "pref-provider",
                calls: pref_calls.clone(),
                reply: "fallback via preferred".into(),
            }));
        exec_pref
            .providers
            .register(Arc::new(NamedCountingProvider {
                name: "smart-provider",
                calls: smart_calls.clone(),
                reply: "fallback via smart".into(),
            }));
        let (cfg, prov) = resolve_suggestion_model(
            &exec_pref,
            Some("missing-provider/gone"),
            Some("pref_model"),
        )
        .expect("should fall back to preferred");
        assert_eq!(cfg.api_model, "vendor/pref-model");
        assert_eq!(prov.name(), "pref-provider");

        // 3) Configured, cheap, and preferred all missing -> falls back to `smart`.
        let mut exec_smart = Executor::new();
        exec_smart.providers = crate::provider::ProviderRegistry::with_models(hub.models().clone());
        exec_smart
            .providers
            .register(Arc::new(NamedCountingProvider {
                name: "smart-provider",
                calls: smart_calls.clone(),
                reply: "fallback via smart".into(),
            }));
        let (cfg, prov) = resolve_suggestion_model(
            &exec_smart,
            Some("missing-provider/gone"),
            Some("pref_model"),
        )
        .expect("should fall back to smart");
        assert_eq!(cfg.api_model, "vendor/smart-model");
        assert_eq!(prov.name(), "smart-provider");

        // End-to-end check through `generate_for_worker` with unresolvable configured model.
        let host = RuntimeHost::default();
        let session_id = Uuid::now_v7();
        let session = host
            .create_session(
                &data,
                SessionDescriptor {
                    id: session_id,
                    title: "Fallback".into(),
                    project: None,
                    configuration: Default::default(),
                },
            )
            .await
            .unwrap();
        let worker = session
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
                    bundle: crate::source_program::RevisionBundle {
                        entry: "entry:main.at".into(),
                        edges: Default::default(),
                        sources: [(
                            "entry:main.at".into(),
                            "flow main(input: string) -> string { return input }".into(),
                        )]
                        .into(),
                    },
                }
                .into(),
            })
            .await
            .unwrap();
        let head = worker
            .view_snapshot()
            .await
            .unwrap()
            .status
            .history_head
            .unwrap();
        let turn = crate::event::TurnId::new(Uuid::now_v7().into());
        worker
            .context()
            .append_message(Message::user_text(turn.clone(), "check fallback"), None);
        let mut reply = Message::assistant_text(turn, "done");
        reply.origin = MessageOrigin::FinalAnswer;
        worker.context().append_message(reply, None);

        let suggestion = generate_for_worker(
            &worker,
            &exec_smart,
            &hub,
            FreshnessKey::Durable(head),
            Vec::new(),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(suggestion.as_deref(), Some("fallback via smart"));
        assert_eq!(smart_calls.load(Ordering::SeqCst), 1);
    }

    struct NamedCountingProvider {
        name: &'static str,
        calls: Arc<AtomicUsize>,
        reply: String,
    }

    impl Provider for NamedCountingProvider {
        fn name(&self) -> &str {
            self.name
        }

        fn call<'a>(
            &'a self,
            req: LlmRequest,
        ) -> crate::tool::BoxFut<'a, Result<AssistantMessage, crate::RuntimeError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let turn = crate::event::TurnId::new(Uuid::now_v7().into());
                Ok(AssistantMessage {
                    message: Message::assistant_text(turn, self.reply.clone()),
                    stop_reason: StopReason::End,
                    token_usage: Default::default(),
                    timing: CallTiming::default(),
                    model: req.model,
                    response_id: None,
                })
            })
        }

        fn call_streaming(&self, _req: LlmRequest) -> crate::Observable<AssistantMessage> {
            unimplemented!("call_streaming is unused in prompt_suggestion tests")
        }
    }
}
