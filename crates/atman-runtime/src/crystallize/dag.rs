//! Causal DAG extractor: walks a Session's active `HistoryHead` branch, separates successful
//! deterministic tool invocations from failed dead-ends, aligns relevant `Confession` guards,
//! redacts sensitive literals, and parameterizes workspace/host constants.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{
    error::RuntimeError,
    event::Event,
    flow_store::{FlowInstanceId, FlowTransition, RuntimeStore, view::FlowUpdate},
    memory::Confession,
    message::{Message, MessageOrigin, MessagePart},
    redact::Redactor,
    tool::{Tier, ToolRegistry},
    tools::tool_output::OutputStore,
};

use super::{
    ConfessionGuard, CrystallizeScope, CrystallizedPlan, EffectiveStep, ExtractedParameter,
    NegativeStep, normalize_skill_name,
};

const EPHEMERAL_OR_META_TOOLS: &[&str] = &[
    "final.answer",
    "extract_final_answer",
    "finalize_response",
    "extract_tool_uses",
    "dispatch_all",
    "flow.crystallize",
    "capability.search",
    "capability.describe",
    "capability.call",
    "plan.read",
    "plan.write",
    "plan.tick",
    "memory.goal.get",
    "memory.goal.set",
    "memory.goal.pause",
    "memory.recent_turns",
    "memory.fetch_confessions",
    "memory.confess",
    "rule.fetch",
    "form.ask",
    "session.push",
    "context.record",
    "help.show",
    "sleep",
];

/// Upper bound of raw error text retained for redaction + 140-char excerpting.
const MAX_ERROR_EXCERPT_SOURCE_BYTES: usize = 4096;
/// Upper bound of a tool result retained only when its `ToolResult` arrived before its `ToolUse`.
const MAX_DEFERRED_RESULT_BYTES: usize = 256 * 1024;

fn truncate_clean_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut s: String = collapsed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn tool_can_soft_fail(tool: &str) -> bool {
    tool.starts_with("mcp.")
        || matches!(
            tool,
            "bash.spawn"
                | "bash.status"
                | "bash.output"
                | "test.run"
                | "workspace.offload"
                | "git.push"
                | "flow.check"
                | "flow.result"
                | "web.fetch"
        )
}

fn resolve_output_store_content<'a>(content: &'a str, stores: &[&OutputStore]) -> Cow<'a, str> {
    if stores.is_empty() || crate::tools::tool_output::output_reference(content).is_none() {
        return Cow::Borrowed(content);
    }
    for store in stores {
        if let Some(retained) = store.retained_content(content) {
            return Cow::Owned(retained.to_string());
        }
        if let Ok(Some((_, full))) = store.retain_reference(content) {
            return Cow::Owned(full);
        }
    }
    Cow::Borrowed(content)
}

fn bounded_utf8_prefix(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

fn contains_exact_tool_name(haystack_lower: &str, tool_lower: &str) -> bool {
    if tool_lower.is_empty() {
        return false;
    }
    let is_ident_char =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-');
    let bytes = haystack_lower.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack_lower[offset..].find(tool_lower) {
        let start = offset + pos;
        let end = start + tool_lower.len();
        let left_ok = start == 0 || !is_ident_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

struct RawToolUse {
    id: String,
    name: String,
    input: Value,
}

enum ToolResultOutcome {
    Ok,
    Failed(String),
    DeferredCheck(String),
}

#[derive(Default)]
struct ActiveBranchEvidence {
    seen_tool_uses: HashSet<String>,
    tool_name_by_call_id: HashMap<String, String>,
    tool_uses: Vec<RawToolUse>,
    tool_results: HashMap<String, ToolResultOutcome>,
    turn_ids: HashSet<String>,
    flow_run_ids: HashSet<String>,
}

impl ActiveBranchEvidence {
    fn record_turn_id(&mut self, raw: String) {
        if !raw.is_empty() && raw != Uuid::nil().to_string() {
            self.turn_ids.insert(raw);
        }
    }

    fn record_flow_run_id(&mut self, raw: String) {
        if !raw.is_empty() && raw != Uuid::nil().to_string() {
            self.flow_run_ids.insert(raw);
        }
    }

    fn observe_message(
        &mut self,
        msg: &Message,
        registry: &ToolRegistry,
        output_stores: &[&OutputStore],
    ) {
        if msg.origin == MessageOrigin::Internal {
            return;
        }
        self.record_turn_id(msg.turn_id.to_string());
        for part in &msg.parts {
            match part {
                MessagePart::ToolUse {
                    id, name, input, ..
                } => {
                    if !self.seen_tool_uses.insert(id.clone()) {
                        continue;
                    }
                    let (tool_name, tool_input) =
                        crate::presentation::presented_tool_use(name, input);
                    self.tool_name_by_call_id
                        .insert(id.clone(), tool_name.to_owned());
                    if !EPHEMERAL_OR_META_TOOLS.contains(&tool_name) && registry.has(tool_name) {
                        self.tool_uses.push(RawToolUse {
                            id: id.clone(),
                            name: tool_name.to_owned(),
                            input: tool_input.clone(),
                        });
                    }
                }
                MessagePart::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    if self.tool_results.contains_key(tool_use_id) {
                        continue;
                    }
                    if *is_error {
                        let resolved = resolve_output_store_content(content, output_stores);
                        self.tool_results.insert(
                            tool_use_id.clone(),
                            ToolResultOutcome::Failed(bounded_utf8_prefix(
                                resolved.as_ref(),
                                MAX_ERROR_EXCERPT_SOURCE_BYTES,
                            )),
                        );
                    } else if let Some(tool_name) = self.tool_name_by_call_id.get(tool_use_id) {
                        let outcome = if tool_can_soft_fail(tool_name) {
                            let resolved = resolve_output_store_content(content, output_stores);
                            if crate::tools::result_shape::tool_result_failed(
                                tool_name,
                                resolved.as_ref(),
                            ) {
                                ToolResultOutcome::Failed(bounded_utf8_prefix(
                                    resolved.as_ref(),
                                    MAX_ERROR_EXCERPT_SOURCE_BYTES,
                                ))
                            } else {
                                ToolResultOutcome::Ok
                            }
                        } else {
                            ToolResultOutcome::Ok
                        };
                        self.tool_results.insert(tool_use_id.clone(), outcome);
                    } else if content.len() <= MAX_DEFERRED_RESULT_BYTES {
                        let resolved = resolve_output_store_content(content, output_stores);
                        self.tool_results.insert(
                            tool_use_id.clone(),
                            ToolResultOutcome::DeferredCheck(resolved.into_owned()),
                        );
                    } else {
                        self.tool_results
                            .insert(tool_use_id.clone(), ToolResultOutcome::Ok);
                    }
                }
                _ => {}
            }
        }
    }

    fn observe_update(
        &mut self,
        update: &FlowUpdate,
        registry: &ToolRegistry,
        output_stores: &[&OutputStore],
    ) -> std::io::Result<()> {
        match update {
            FlowUpdate::MessagePublished(pub_msg) => {
                self.record_flow_run_id(pub_msg.run.to_string());
                self.record_flow_run_id(pub_msg.lease.run.to_string());
                self.record_turn_id(pub_msg.lease.turn.to_string());
            }
            FlowUpdate::InputCommitted(input) => {
                self.record_flow_run_id(input.lease.run.to_string());
                self.record_turn_id(input.lease.turn.to_string());
            }
            FlowUpdate::Transition(FlowTransition::TurnStarted { turn, run }) => {
                self.record_turn_id(turn.to_string());
                self.record_flow_run_id(run.to_string());
            }
            FlowUpdate::ExecutionEvents(events) => {
                for ev in events {
                    if let Some(lease) = ev.scope.lease() {
                        self.record_turn_id(lease.turn.to_string());
                        self.record_flow_run_id(lease.run.to_string());
                    }
                    match &ev.event {
                        Event::FlowStart { run_id, .. }
                        | Event::FlowEnd { run_id, .. }
                        | Event::GoalTurnStarted { run_id, .. } => {
                            self.record_flow_run_id(run_id.to_string());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        for msg in update.shared_messages() {
            self.observe_message(msg, registry, output_stores);
        }

        if let FlowUpdate::LegacyRecords(records) = update {
            for record in records {
                if let Some(
                    Event::UserMsg { message, .. }
                    | Event::AssistantMsg { message, .. }
                    | Event::ToolResultMsg { message, .. },
                ) = record.project_event()?
                {
                    self.observe_message(&message, registry, output_stores);
                }
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn load_active_branch_evidence(
    data_dir: Option<&Path>,
    session_id: Uuid,
    preferred_flow: Option<FlowInstanceId>,
    current_turn_id: Option<&str>,
    current_flow_run_id: Option<&str>,
    fallback_messages: &[Message],
    output_store: Option<&OutputStore>,
    registry: &ToolRegistry,
) -> Result<ActiveBranchEvidence, RuntimeError> {
    let mut evidence = ActiveBranchEvidence::default();
    if let Some(turn_id) = current_turn_id {
        evidence.record_turn_id(turn_id.to_owned());
    }
    if let Some(run_id) = current_flow_run_id {
        evidence.record_flow_run_id(run_id.to_owned());
    }
    let mut persisted_flow_store: Option<OutputStore> = None;

    if let Some(dir) = data_dir {
        match RuntimeStore::inspect_session(dir, session_id) {
            Ok(read) => {
                let flow_id = preferred_flow
                    .filter(|id| read.projection.flows.iter().any(|entry| entry.id == *id))
                    .or_else(|| read.projection.default_flow.clone())
                    .or_else(|| read.projection.flows.first().map(|entry| entry.id.clone()));
                if let Some(flow_id) = flow_id {
                    let flow_store = read.flow_output_store(&flow_id);
                    let mut stores: Vec<&OutputStore> = vec![&flow_store];
                    if let Some(live_store) = output_store {
                        stores.push(live_store);
                    }
                    let active_spans = read
                        .inspect_history_branches(&flow_id)
                        .ok()
                        .and_then(|history| history.ancestry(history.head.branch).ok());
                    read.inspect_flow_updates_without_images(&flow_id, |pos, facts| {
                        if let Some(spans) = &active_spans {
                            let seq = pos.sequence();
                            let on_active_branch = spans.iter().any(|span| {
                                span.first_sequence <= seq && seq <= span.last_sequence
                            });
                            if !on_active_branch {
                                return Ok(());
                            }
                        }
                        for update in &facts {
                            evidence.observe_update(update, registry, &stores)?;
                        }
                        Ok(())
                    })
                    .map_err(|err| {
                        RuntimeError::ToolFailed(format!(
                            "flow.crystallize: inspect active branch {session_id}/{flow_id}: {err}"
                        ))
                    })?;
                    persisted_flow_store = Some(flow_store);
                }
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound && !fallback_messages.is_empty() => {}
            Err(err) => {
                return Err(RuntimeError::ToolFailed(format!(
                    "flow.crystallize: inspect session {session_id}: {err}"
                )));
            }
        }
    }

    // Merge any in-flight current-turn tool calls/results not yet reflected in disk facts,
    // deduplicated strictly at the individual ToolUse call-ID / ToolResult tool_use_id level.
    let mut fallback_stores: Vec<&OutputStore> = Vec::new();
    if let Some(live_store) = output_store {
        fallback_stores.push(live_store);
    }
    if let Some(flow_store) = persisted_flow_store.as_ref() {
        fallback_stores.push(flow_store);
    }
    for msg in fallback_messages {
        evidence.observe_message(msg, registry, &fallback_stores);
    }

    Ok(evidence)
}

fn sanitize_and_parameterize_value(
    val: &Value,
    redactor: &Redactor,
    project_root_str: Option<&str>,
    redacted_hits: &mut usize,
) -> Value {
    match val {
        Value::String(s) => {
            let (scrubbed, hits) = redactor.redact(s);
            *redacted_hits += hits.len();
            let normalized = if let Some(root) = project_root_str.filter(|r| !r.is_empty()) {
                if scrubbed == root {
                    ".".to_owned()
                } else if let Some(rel) = scrubbed.strip_prefix(root) {
                    if rel.is_empty() {
                        ".".to_owned()
                    } else if rel.starts_with(['/', '\\']) || root.ends_with(['/', '\\']) {
                        let trimmed = rel.trim_start_matches(['/', '\\']);
                        if trimmed.is_empty() {
                            ".".to_owned()
                        } else {
                            trimmed.to_owned()
                        }
                    } else {
                        scrubbed
                    }
                } else {
                    scrubbed
                }
            } else {
                scrubbed
            };
            Value::String(normalized)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| {
                    sanitize_and_parameterize_value(item, redactor, project_root_str, redacted_hits)
                })
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if k == "_atman_intent" || v.is_null() {
                    continue;
                }
                out.insert(
                    k.clone(),
                    sanitize_and_parameterize_value(v, redactor, project_root_str, redacted_hits),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub struct ExtractWorkflowInput<'a> {
    pub raw_name: &'a str,
    pub scope: CrystallizeScope,
    pub data_dir: Option<&'a Path>,
    pub session_id: Uuid,
    pub preferred_flow: Option<FlowInstanceId>,
    pub current_turn_id: Option<&'a str>,
    pub current_flow_run_id: Option<&'a str>,
    pub fallback_messages: &'a [Message],
    pub output_store: Option<&'a OutputStore>,
    pub project_root: Option<&'a Path>,
    pub confessions: &'a [Confession],
    pub registry: &'a ToolRegistry,
    pub max_steps: usize,
}

pub fn extract_causal_workflow(
    input: ExtractWorkflowInput<'_>,
) -> Result<CrystallizedPlan, RuntimeError> {
    let ExtractWorkflowInput {
        raw_name,
        scope,
        data_dir,
        session_id,
        preferred_flow,
        current_turn_id,
        current_flow_run_id,
        fallback_messages,
        output_store,
        project_root,
        confessions,
        registry,
        max_steps,
    } = input;
    let skill_name = normalize_skill_name(raw_name)?;
    let max_steps = max_steps.clamp(1, 32);
    let evidence = load_active_branch_evidence(
        data_dir,
        session_id,
        preferred_flow,
        current_turn_id,
        current_flow_run_id,
        fallback_messages,
        output_store,
        registry,
    )?;
    let redactor = Redactor::builtin();

    let canonical_root = project_root.map(|root| {
        std::fs::canonicalize(root)
            .unwrap_or_else(|_| root.to_path_buf())
            .to_string_lossy()
            .into_owned()
    });
    let raw_root = project_root.map(|root| root.to_string_lossy().into_owned());

    let mut raw_effective: Vec<(String, Map<String, Value>)> = Vec::new();
    let mut negative_lessons: Vec<NegativeStep> = Vec::new();
    let mut seen_negative: HashSet<(String, String)> = HashSet::new();
    let mut redacted_hits = 0usize;

    for raw_use in &evidence.tool_uses {
        let Some(outcome) = evidence.tool_results.get(&raw_use.id) else {
            // Skip uncompleted/cancelled tool calls.
            continue;
        };
        let failed_excerpt_source = match outcome {
            ToolResultOutcome::Ok => None,
            ToolResultOutcome::Failed(excerpt_src) => Some(excerpt_src.as_str()),
            ToolResultOutcome::DeferredCheck(raw_content) => {
                crate::tools::result_shape::tool_result_failed(&raw_use.name, raw_content)
                    .then_some(raw_content.as_str())
            }
        };
        if let Some(result_text) = failed_excerpt_source {
            let (scrubbed_err, hits) = redactor.redact(result_text);
            redacted_hits += hits.len();
            let excerpt = truncate_clean_single_line(&scrubbed_err, 140);
            if negative_lessons.len() < 8
                && seen_negative.insert((raw_use.name.clone(), excerpt.clone()))
            {
                negative_lessons.push(NegativeStep {
                    tool: raw_use.name.clone(),
                    error_excerpt: excerpt,
                });
            }
            continue;
        }

        let sanitized_first = sanitize_and_parameterize_value(
            &raw_use.input,
            &redactor,
            canonical_root.as_deref(),
            &mut redacted_hits,
        );
        let sanitized = if raw_root != canonical_root {
            sanitize_and_parameterize_value(
                &sanitized_first,
                &redactor,
                raw_root.as_deref(),
                &mut redacted_hits,
            )
        } else {
            sanitized_first
        };
        let Value::Object(mut args_map) = sanitized else {
            continue;
        };
        // Strip ephemeral per-call idempotency tokens so crystallized skills never replay stale receipts.
        args_map.remove("request_id");
        args_map.remove("spawn_token");

        // Deduplicate consecutive identical tool calls.
        if raw_effective
            .last()
            .is_some_and(|(prev_tool, prev_args)| prev_tool == &raw_use.name && prev_args == &args_map)
        {
            continue;
        }
        raw_effective.push((raw_use.name.clone(), args_map));
    }

    // Keep the most recent `max_steps` effective tool calls when the session is long.
    if raw_effective.len() > max_steps {
        let start = raw_effective.len() - max_steps;
        raw_effective.drain(0..start);
    }

    // Detect if a uniform remote `host` argument appears so we can expose `target_host` parameter.
    let mut host_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_tool, args) in &raw_effective {
        if let Some(Value::String(h)) = args.get("host")
            && !h.trim().is_empty()
        {
            *host_counts.entry(h.trim().to_owned()).or_default() += 1;
        }
    }
    let mut parameters = Vec::new();
    if host_counts.len() == 1
        && let Some((default_host, _count)) = host_counts.into_iter().next()
    {
        parameters.push(ExtractedParameter {
            name: "target_host".into(),
            default_value: default_host,
            description: "Target remote Host alias from hosts.toml".into(),
        });
    }

    let mut relevant_tools: HashSet<String> = HashSet::new();
    let mut requires_shell = false;
    let effective_steps: Vec<EffectiveStep> = raw_effective
        .into_iter()
        .enumerate()
        .map(|(idx, (tool, args))| {
            // Derive shell requirement dynamically from the live ToolRegistry (matching eval's Tier::Four rule).
            let shell = if tool == "mcp.call" {
                match (
                    args.get("server").and_then(Value::as_str),
                    args.get("tool").and_then(Value::as_str),
                ) {
                    (Some(server), Some(target)) if !server.is_empty() && !target.is_empty() => {
                        let fq = format!("{}{target}", crate::mcp::mcp_tool_namespace(server));
                        registry.get(&fq).is_some_and(|t| t.tier() == Tier::Four)
                    }
                    _ => false,
                }
            } else {
                registry
                    .get(&tool)
                    .is_some_and(|t| t.tier() == Tier::Four)
            };
            requires_shell |= shell;
            relevant_tools.insert(tool.to_ascii_lowercase());
            EffectiveStep {
                step_index: idx + 1,
                tool,
                args,
                requires_shell: shell,
            }
        })
        .collect();
    for neg in &negative_lessons {
        relevant_tools.insert(neg.tool.to_ascii_lowercase());
    }

    // Match relevant Confession guards by active-branch anchors (`turn:<id>`, `flow_run:<id>`,
    // and backward-compatible `session:<id>`) or exact tool-name mention from extracted steps/dead-ends.
    let mut expected_anchors: HashSet<String> = HashSet::new();
    if !session_id.is_nil() {
        expected_anchors.insert(format!("session:{session_id}"));
    }
    for turn_id in &evidence.turn_ids {
        expected_anchors.insert(format!("turn:{turn_id}"));
    }
    for run_id in &evidence.flow_run_ids {
        expected_anchors.insert(format!("flow_run:{run_id}"));
    }

    let mut anchored_matches: Vec<&Confession> = Vec::new();
    let mut tool_matches: Vec<&Confession> = Vec::new();
    for conf in confessions {
        let anchored_here = conf
            .anchors
            .iter()
            .any(|anchor| expected_anchors.contains(anchor.trim()));
        if anchored_here {
            anchored_matches.push(conf);
            continue;
        }
        let haystack = format!(
            "{} {} {} {}",
            conf.trigger, conf.rule_violated, conf.what_i_did, conf.mitigation
        )
        .to_ascii_lowercase();
        let mentions_tool = relevant_tools
            .iter()
            .any(|tool| contains_exact_tool_name(&haystack, tool));
        if mentions_tool {
            tool_matches.push(conf);
        }
    }

    let mut confession_guards = Vec::new();
    for conf in anchored_matches.into_iter().chain(tool_matches).take(5) {
        let (trigger, h1) = redactor.redact(&conf.trigger);
        let (rule_violated, h2) = redactor.redact(&conf.rule_violated);
        let (mitigation, h3) = redactor.redact(&conf.mitigation);
        redacted_hits += h1.len() + h2.len() + h3.len();
        confession_guards.push(ConfessionGuard {
            id: conf.id.to_string(),
            trigger: truncate_clean_single_line(&trigger, 120),
            rule_violated: truncate_clean_single_line(&rule_violated, 120),
            mitigation: truncate_clean_single_line(&mitigation, 200),
        });
    }

    Ok(CrystallizedPlan {
        skill_name,
        scope,
        session_id,
        effective_steps,
        negative_lessons,
        confession_guards,
        parameters,
        redacted_hits,
        requires_shell,
    })
}
