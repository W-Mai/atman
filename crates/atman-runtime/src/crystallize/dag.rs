//! Causal DAG extractor: walks a Session's active `HistoryHead` branch, separates successful
//! deterministic tool invocations from failed dead-ends, aligns relevant `Confession` guards,
//! redacts sensitive literals, and parameterizes workspace/host constants.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{
    error::RuntimeError,
    flow_store::{FlowInstanceId, RuntimeStore},
    memory::Confession,
    message::{Message, MessageOrigin, MessagePart},
    redact::Redactor,
    tool::ToolRegistry,
};

use super::{
    ConfessionGuard, CrystallizedPlan, EffectiveStep, ExtractedParameter, NegativeStep,
    normalize_skill_name,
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

fn is_shell_tool(tool: &str) -> bool {
    tool.starts_with("bash.")
        || tool.starts_with("term.")
        || tool == "workspace.offload"
        || tool == "test.run"
}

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

fn load_active_branch_messages(
    data_dir: Option<&Path>,
    session_id: Uuid,
    preferred_flow: Option<FlowInstanceId>,
    fallback_messages: &[Message],
) -> Result<Vec<Message>, RuntimeError> {
    let mut messages = Vec::new();
    if let Some(dir) = data_dir {
        match RuntimeStore::inspect_session(dir, session_id) {
            Ok(read) => {
                let flow_id = preferred_flow
                    .filter(|id| read.projection.flows.iter().any(|entry| entry.id == *id))
                    .or_else(|| read.projection.default_flow.clone())
                    .or_else(|| read.projection.flows.first().map(|entry| entry.id.clone()));
                if let Some(flow_id) = flow_id {
                    let active_spans = read
                        .inspect_history_branches(&flow_id)
                        .ok()
                        .and_then(|history| history.ancestry(history.head.branch).ok());
                    read.inspect_flow_updates(&flow_id, |pos, facts| {
                        if let Some(spans) = &active_spans {
                            let seq = pos.sequence();
                            let on_active_branch = spans.iter().any(|span| {
                                span.first_sequence <= seq && seq <= span.last_sequence
                            });
                            if !on_active_branch {
                                return Ok(());
                            }
                        }
                        for update in facts {
                            for msg in update.shared_messages() {
                                if msg.origin != MessageOrigin::Internal {
                                    messages.push(msg.clone());
                                }
                            }
                            if let crate::flow_store::view::FlowUpdate::LegacyRecords(records) =
                                update
                            {
                                for record in records {
                                    if let Some(
                                        crate::event::Event::UserMsg { message, .. }
                                        | crate::event::Event::AssistantMsg { message, .. }
                                        | crate::event::Event::ToolResultMsg { message, .. },
                                    ) = record.project_event()?
                                        && message.origin != MessageOrigin::Internal
                                    {
                                        messages.push(message);
                                    }
                                }
                            }
                        }
                        Ok(())
                    })
                    .map_err(|err| {
                        RuntimeError::ToolFailed(format!(
                            "flow.crystallize: inspect active branch {session_id}/{flow_id}: {err}"
                        ))
                    })?;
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

    if messages.is_empty() {
        messages.extend(
            fallback_messages
                .iter()
                .filter(|m| m.origin != MessageOrigin::Internal)
                .cloned(),
        );
    } else if !fallback_messages.is_empty() {
        // Append any in-flight current-turn tool calls/results not yet reflected in disk facts.
        let mut seen_ids = HashSet::new();
        for msg in &messages {
            for part in &msg.parts {
                match part {
                    MessagePart::ToolUse { id, .. } => {
                        seen_ids.insert(format!("use:{id}"));
                    }
                    MessagePart::ToolResult { tool_use_id, .. } => {
                        seen_ids.insert(format!("res:{tool_use_id}"));
                    }
                    _ => {}
                }
            }
        }
        for msg in fallback_messages {
            if msg.origin == MessageOrigin::Internal {
                continue;
            }
            let has_unseen_tool_fact = msg.parts.iter().any(|part| match part {
                MessagePart::ToolUse { id, .. } => !seen_ids.contains(&format!("use:{id}")),
                MessagePart::ToolResult { tool_use_id, .. } => {
                    !seen_ids.contains(&format!("res:{tool_use_id}"))
                }
                _ => false,
            });
            if has_unseen_tool_fact {
                messages.push(msg.clone());
            }
        }
    }
    Ok(messages)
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
            let normalized = if let Some(root) = project_root_str {
                if scrubbed == root {
                    ".".to_owned()
                } else if let Some(rel) = scrubbed.strip_prefix(root) {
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
    pub data_dir: Option<&'a Path>,
    pub session_id: Uuid,
    pub preferred_flow: Option<FlowInstanceId>,
    pub fallback_messages: &'a [Message],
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
        data_dir,
        session_id,
        preferred_flow,
        fallback_messages,
        project_root,
        confessions,
        registry,
        max_steps,
    } = input;
    let skill_name = normalize_skill_name(raw_name)?;
    let max_steps = max_steps.clamp(1, 32);
    let messages =
        load_active_branch_messages(data_dir, session_id, preferred_flow, fallback_messages)?;
    let redactor = Redactor::builtin();

    let canonical_root = project_root.map(|root| {
        std::fs::canonicalize(root)
            .unwrap_or_else(|_| root.to_path_buf())
            .to_string_lossy()
            .into_owned()
    });
    let raw_root = project_root.map(|root| root.to_string_lossy().into_owned());

    let mut result_by_call_id: HashMap<String, (bool, String)> = HashMap::new();
    for msg in &messages {
        for part in &msg.parts {
            if let MessagePart::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = part
            {
                result_by_call_id.insert(tool_use_id.clone(), (*is_error, content.clone()));
            }
        }
    }

    let mut raw_effective: Vec<(String, Map<String, Value>)> = Vec::new();
    let mut negative_lessons: Vec<NegativeStep> = Vec::new();
    let mut seen_negative: HashSet<(String, String)> = HashSet::new();
    let mut redacted_hits = 0usize;

    for msg in &messages {
        for part in &msg.parts {
            let MessagePart::ToolUse {
                id, name, input, ..
            } = part
            else {
                continue;
            };
            if EPHEMERAL_OR_META_TOOLS.contains(&name.as_str()) || !registry.has(name) {
                continue;
            }
            let Some((is_error, result_text)) = result_by_call_id.get(id) else {
                // Skip uncompleted/cancelled tool calls.
                continue;
            };
            let soft_failed =
                !*is_error && crate::tools::result_shape::tool_result_failed(name, result_text);
            if *is_error || soft_failed {
                let (scrubbed_err, hits) = redactor.redact(result_text);
                redacted_hits += hits.len();
                let excerpt = truncate_clean_single_line(&scrubbed_err, 140);
                if negative_lessons.len() < 8
                    && seen_negative.insert((name.clone(), excerpt.clone()))
                {
                    negative_lessons.push(NegativeStep {
                        tool: name.clone(),
                        error_excerpt: excerpt,
                    });
                }
                continue;
            }

            let sanitized_first = sanitize_and_parameterize_value(
                input,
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
                .is_some_and(|(prev_tool, prev_args)| prev_tool == name && prev_args == &args_map)
            {
                continue;
            }
            raw_effective.push((name.clone(), args_map));
        }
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

    let mut used_tools: HashSet<String> = HashSet::new();
    let mut requires_shell = false;
    let effective_steps: Vec<EffectiveStep> = raw_effective
        .into_iter()
        .enumerate()
        .map(|(idx, (tool, args))| {
            let shell = is_shell_tool(&tool);
            requires_shell |= shell;
            used_tools.insert(tool.clone());
            EffectiveStep {
                step_index: idx + 1,
                tool,
                args,
                requires_shell: shell,
            }
        })
        .collect();

    // Match relevant Confession guards by session anchor or tool mention.
    let sid_str = session_id.to_string();
    let project_slug = project_root
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();

    let mut confession_guards = Vec::new();
    for conf in confessions {
        let anchored_here = conf.anchors.iter().any(|a| a.contains(&sid_str));
        let haystack = format!(
            "{} {} {} {}",
            conf.trigger, conf.rule_violated, conf.what_i_did, conf.mitigation
        )
        .to_ascii_lowercase();
        let mentions_tool = used_tools
            .iter()
            .any(|tool| haystack.contains(&tool.to_ascii_lowercase()));
        let mentions_project =
            !project_slug.is_empty() && project_slug.len() >= 3 && haystack.contains(&project_slug);

        if anchored_here || mentions_tool || mentions_project {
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
            if confession_guards.len() >= 5 {
                break;
            }
        }
    }

    Ok(CrystallizedPlan {
        skill_name,
        session_id,
        effective_steps,
        negative_lessons,
        confession_guards,
        parameters,
        redacted_hits,
        requires_shell,
    })
}
