use crate::error::RuntimeError;
use crate::tool::ToolArgs;
use crate::value::AtmanPayload;
use crate::value::Value;

#[derive(Clone)]
pub struct LlmNodeArgs {
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub messages_override: Option<Vec<crate::message::Message>>,
    pub system: Option<String>,
    pub input: Value,
    pub retry_count: u32,
    pub retry_kinds: Option<std::collections::HashSet<crate::error::ErrorKind>>,
    pub cache_prompt: bool,
    pub context_budget: Option<u64>,
    pub context_mode: String,
    pub context_records: Option<Vec<String>>,
    pub context_latest: Option<Vec<String>>,
    pub record_response: bool,
    pub return_response: bool,
    pub fallback_value: Option<crate::value::Value>,
    pub tool_specs: Vec<crate::tool::ToolSpec>,
    pub(crate) mcp_scope: crate::tool::McpToolScope,
    pub(crate) deferred_catalog: Option<std::sync::Arc<crate::tools::capability::ToolCatalog>>,
    pub reasoning: Option<crate::provider::ReasoningSelection>,
    pub call_purpose: crate::context_plan::ContextCallPurpose,
    pub stall_timeout_secs: u64,
}

pub fn parse_llm_args_from_toolargs(
    args: &ToolArgs,
    tools: &crate::tool::ToolRegistry,
) -> Result<LlmNodeArgs, RuntimeError> {
    let mut model: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut messages_override: Option<Vec<crate::message::Message>> = None;
    let mut system: Option<String> = None;
    let mut input: Value = Value::Unit;
    let mut retry_count: u32 = 0;
    let mut retry_kinds: Option<std::collections::HashSet<crate::error::ErrorKind>> = None;
    let mut cache_prompt = false;
    let mut context_budget: Option<u64> = None;
    let mut context_mode = String::from("none");
    let mut context_records = None;
    let mut context_latest = None;
    let mut record_response = true;
    let mut return_response = false;
    let registered_tools = tools.snapshot();
    let mut tool_specs: Vec<crate::tool::ToolSpec> = Vec::new();
    let mut deferred = None;
    let mut native_selectors: &[Value] = &[];
    let mut deferred_selectors: &[Value] = &[];
    let mut reasoning: Option<crate::provider::ReasoningSelection> = None;
    let mut reasoning_arg: Option<&'static str> = None;
    let mut legacy_thinking: Option<bool> = None;
    let mut stall_timeout_secs: u64 = 120;
    let mut fallback_value: Option<crate::value::Value> = None;
    for (k, v) in &args.named {
        match k.as_str() {
            "context_records" | "context_latest" => {
                let Value::List(keys) = v else {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "list of context record keys".into(),
                        actual: v.kind_name().into(),
                    });
                };
                let selection = Some(
                    keys.iter()
                        .map(|key| match key {
                            Value::Str(key) => Ok(key.clone()),
                            other => Err(RuntimeError::TypeMismatch {
                                expected: "string context record key".into(),
                                actual: other.kind_name().into(),
                            }),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                );
                if k == "context_latest" {
                    context_latest = selection;
                } else {
                    context_records = selection;
                }
                continue;
            }
            "record" => {
                let Value::Bool(enabled) = v else {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "bool (record assistant response)".into(),
                        actual: v.kind_name().into(),
                    });
                };
                record_response = *enabled;
                continue;
            }
            "output" => {
                return_response = match v {
                    Value::Str(mode) if mode == "value" => false,
                    Value::Str(mode) if mode == "response" => true,
                    _ => {
                        return Err(RuntimeError::ToolFailed(
                            "llm.output: expected value or response".into(),
                        ));
                    }
                };
                continue;
            }
            "retry_classified" => {
                let items = match v {
                    Value::List(items) => items,
                    other => {
                        return Err(RuntimeError::TypeMismatch {
                            expected: "list of strings".into(),
                            actual: other.kind_name().into(),
                        });
                    }
                };
                let mut kinds = std::collections::HashSet::new();
                for item in items {
                    let name = match item {
                        Value::Str(s) => s.clone(),
                        other => {
                            return Err(RuntimeError::TypeMismatch {
                                expected: "string kind name".into(),
                                actual: other.kind_name().into(),
                            });
                        }
                    };
                    match crate::error::ErrorKind::from_name(&name) {
                        Some(k) => {
                            kinds.insert(k);
                        }
                        None => {
                            return Err(RuntimeError::ToolFailed(format!(
                                "retry_classified: unknown error kind `{name}`"
                            )));
                        }
                    }
                }
                retry_kinds = Some(kinds);
                continue;
            }
            "tools" => {
                let items = match v {
                    Value::List(items) => items,
                    other => {
                        return Err(RuntimeError::TypeMismatch {
                            expected: "list of tool references".into(),
                            actual: other.kind_name().into(),
                        });
                    }
                };
                tool_specs = resolve_tools(items, &registered_tools, false)
                    .map_err(RuntimeError::ToolFailed)?
                    .iter()
                    .map(|tool| crate::tool::tool_spec(tool.as_ref()))
                    .collect();
                native_selectors = items;
                continue;
            }
            "deferred_tools" => {
                let Value::List(selectors) = v else {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "list of deferred tool references".into(),
                        actual: v.kind_name().into(),
                    });
                };
                deferred = Some(
                    resolve_tools(selectors, &registered_tools, true)
                        .map_err(RuntimeError::ToolFailed)?,
                );
                deferred_selectors = selectors;
                continue;
            }
            "context" => {
                context_mode = match v {
                    Value::Str(s) => s.clone(),
                    other => {
                        return Err(RuntimeError::ToolFailed(format!(
                            "llm.context: expected string like `session` or `none`, got {}",
                            other.kind_name()
                        )));
                    }
                };
                continue;
            }
            _ => {}
        }
        match k.as_str() {
            "model" => match v {
                Value::Str(s) => model = Some(s.clone()),
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "string".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "prompt" => match v {
                Value::Str(s) => prompt = Some(s.clone()),
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "string".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "messages" => match v {
                Value::List(items) => {
                    let mut msgs = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            Value::Host(
                                AtmanPayload::Message(m)
                                | AtmanPayload::ProducedMessage(crate::value::ProducedMessage {
                                    message: m,
                                    ..
                                }),
                            ) => msgs.push(m.clone()),
                            other => {
                                return Err(RuntimeError::TypeMismatch {
                                    expected: "message".into(),
                                    actual: other.kind_name().into(),
                                });
                            }
                        }
                    }
                    messages_override = Some(msgs);
                }
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "list of message".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "system" => match v {
                Value::Str(s) => system = Some(s.clone()),
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "string (system prompt)".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "input" => input = v.clone(),
            "retry" => match v {
                Value::Int(n) if *n >= 0 => retry_count = *n as u32,
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "non-negative int".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "cache" => match v {
                Value::Bool(b) => cache_prompt = *b,
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "bool".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "context_budget" => match v {
                Value::Int(n) if *n > 0 => context_budget = Some(*n as u64),
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "positive int".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "reasoning" => match v {
                Value::Str(value) => {
                    set_reasoning_arg(
                        &mut reasoning,
                        &mut reasoning_arg,
                        "reasoning",
                        value.parse().map_err(|error: String| {
                            RuntimeError::ToolFailed(format!("llm.reasoning: {error}"))
                        })?,
                    )?;
                }
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "string (default, off, auto, effort, effort@mode, or budget:N)"
                            .into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "effort" => match v {
                Value::Unit => {}
                Value::Str(value) => {
                    set_reasoning_arg(
                        &mut reasoning,
                        &mut reasoning_arg,
                        "effort",
                        value.parse().map_err(|error: String| {
                            RuntimeError::ToolFailed(format!("llm.effort: {error}"))
                        })?,
                    )?;
                }
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "string (off, auto, effort, effort@mode, or budget:N), or unit"
                            .into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "reasoning_budget" => match v {
                Value::Int(tokens) if *tokens > 0 => {
                    let tokens =
                        u32::try_from(*tokens).map_err(|_| RuntimeError::TypeMismatch {
                            expected: "positive int within u32 range (reasoning token budget)"
                                .into(),
                            actual: tokens.to_string(),
                        })?;
                    set_reasoning_arg(
                        &mut reasoning,
                        &mut reasoning_arg,
                        "reasoning_budget",
                        crate::provider::ReasoningSelection::BudgetTokens { tokens },
                    )?;
                }
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "positive int (reasoning token budget)".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "thinking" => match v {
                Value::Bool(enabled) => legacy_thinking = Some(*enabled),
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "bool (legacy thinking toggle)".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "stall_timeout" => match v {
                Value::Int(n) if *n >= 0 => stall_timeout_secs = *n as u64,
                other => {
                    return Err(RuntimeError::TypeMismatch {
                        expected: "non-negative int (seconds)".into(),
                        actual: other.kind_name().into(),
                    });
                }
            },
            "fallback" => {
                fallback_value = Some(v.clone());
            }
            _ => {}
        }
    }

    if matches!(input, Value::Unit) {
        if let Ok(v) = args.positional(0) {
            input = v.clone();
        }
    }

    let deferred_catalog = if let Some(mut selected) = deferred {
        use crate::tools::capability::{NAMES, ToolCatalog};
        selected.retain(|tool| !tool_specs.iter().any(|spec| spec.name == tool.name()));
        for name in NAMES {
            if !tool_specs.iter().any(|spec| spec.name == name) {
                let tool = registered_tools.get(name).ok_or_else(|| {
                    RuntimeError::ToolFailed(format!(
                        "llm.deferred_tools requires the registered {name} tool"
                    ))
                })?;
                tool_specs.push(crate::tool::tool_spec(tool.as_ref()));
            }
        }
        Some(std::sync::Arc::new(ToolCatalog::capture(
            &registered_tools,
            selected,
        )?))
    } else {
        None
    };

    Ok(LlmNodeArgs {
        model,
        prompt,
        messages_override,
        system,
        input,
        retry_count,
        retry_kinds,
        cache_prompt,
        context_budget,
        context_mode,
        context_records,
        context_latest,
        record_response,
        return_response,
        fallback_value,
        tool_specs,
        mcp_scope: mcp_scope_from_values(native_selectors.iter().chain(deferred_selectors)),
        deferred_catalog,
        reasoning: reasoning.or_else(|| {
            legacy_thinking.map(|enabled| {
                if enabled {
                    crate::provider::ReasoningSelection::Auto {
                        execution_mode: None,
                    }
                } else {
                    crate::provider::ReasoningSelection::Disabled
                }
            })
        }),
        call_purpose: crate::context_plan::ContextCallPurpose::General,
        stall_timeout_secs,
    })
}

fn mcp_scope_from_values<'a>(
    values: impl IntoIterator<Item = &'a Value>,
) -> crate::tool::McpToolScope {
    let mut broker = false;
    let mut selectors = std::collections::BTreeSet::new();
    for value in values {
        let Value::Str(name) = value else {
            continue;
        };
        if crate::tools::mcp::CONTROL_TOOL_NAMES.contains(&name.as_str()) {
            broker = true;
        } else if name.starts_with("mcp.") {
            selectors.insert(name.clone());
        }
    }
    if broker && selectors.is_empty() {
        crate::tool::McpToolScope::All
    } else {
        crate::tool::McpToolScope::Selectors(selectors)
    }
}

fn set_reasoning_arg(
    reasoning: &mut Option<crate::provider::ReasoningSelection>,
    source: &mut Option<&'static str>,
    next_source: &'static str,
    selection: crate::provider::ReasoningSelection,
) -> Result<(), RuntimeError> {
    if let Some(previous) = source {
        return Err(RuntimeError::ToolFailed(format!(
            "llm: `{previous}` and `{next_source}` cannot be used together"
        )));
    }
    *reasoning = Some(selection);
    *source = Some(next_source);
    Ok(())
}

pub fn resolve_tool_specs_from_values(
    values: &[Value],
    tools: &crate::tool::ToolRegistry,
) -> Result<Vec<crate::tool::ToolSpec>, String> {
    Ok(resolve_tools(values, &tools.snapshot(), false)?
        .iter()
        .map(|tool| crate::tool::tool_spec(tool.as_ref()))
        .collect())
}

fn resolve_tools(
    values: &[Value],
    tools: &crate::tool::RegisteredTools,
    deferred: bool,
) -> Result<Vec<std::sync::Arc<dyn crate::tool::Tool>>, String> {
    let mut out = Vec::with_capacity(values.len());
    let mut seen = std::collections::HashSet::new();
    for item in values {
        let Value::Str(name) = item else {
            return Err(format!(
                "llm tool selector: expected a string name or \"ns.*\", got {:?}",
                item.kind_name()
            ));
        };
        if let Some(prefix) = wildcard_prefix_value(name) {
            let mut matches: Vec<_> = tools
                .iter()
                .filter(|(tool_name, _)| {
                    tool_name.starts_with(&prefix)
                        && if deferred {
                            crate::tools::capability::can_defer(tool_name)
                        } else {
                            prefix != "mcp."
                                || !crate::tools::mcp::CONTROL_TOOL_NAMES
                                    .contains(&tool_name.as_str())
                        }
                })
                .collect();
            matches.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            for (tool_name, tool) in matches {
                if seen.insert(tool_name.as_str()) {
                    out.push(tool.clone());
                }
            }
        } else {
            let tool = tools
                .get(name)
                .ok_or_else(|| format!("llm.tools: unknown tool `{name}`"))?;
            if deferred && !crate::tools::capability::can_defer(name) {
                return Err(format!("llm.deferred_tools: `{name}` must stay native"));
            }
            if seen.insert(name.as_str()) {
                out.push(tool.clone());
            }
        }
    }
    Ok(out)
}

/// If the value is a string ending with `.*`, return the prefix
/// (everything before the `.*`), e.g. `"mcp.*"` → `Some("mcp.")`.
fn wildcard_prefix_value(s: &str) -> Option<String> {
    s.strip_suffix(".*").map(|prefix| {
        if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}.")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_scope_uses_explicit_selectors_and_broker_grants() {
        let scope = |names: &[&str]| {
            mcp_scope_from_values(
                &names
                    .iter()
                    .map(|name| Value::Str((*name).into()))
                    .collect::<Vec<_>>(),
            )
        };
        assert!(!scope(&[]).permits("mcp.files.read"));
        assert!(scope(&["mcp.tools", "mcp.call"]).permits("mcp.files.read"));
        let restricted = scope(&["mcp.tools", "mcp.call", "mcp.files.*"]);
        assert!(restricted.permits("mcp.files.read"));
        assert!(!restricted.permits("mcp.mail.send"));
        assert!(!restricted.permits("mcp.call"));
        assert!(scope(&["mcp.*"]).permits("mcp.mail.send"));
    }

    struct NamedTool(String);

    impl crate::tool::Tool for NamedTool {
        fn name(&self) -> &str {
            &self.0
        }

        fn tier(&self) -> crate::tool::Tier {
            crate::tool::Tier::Zero
        }

        fn call<'a>(
            &'a self,
            _args: crate::tool::ToolArgs,
            _ctx: &'a crate::tool::ToolCtx,
        ) -> crate::tool::BoxFut<'a, crate::tool::ToolResult> {
            Box::pin(async { Ok(Value::Unit) })
        }
    }

    #[test]
    fn a_wildcard_after_an_exact_name_lists_each_tool_once() {
        // `image.read` is named on its own and also matched by `image.*`, which is how the media
        // tools are offered next to it.
        let registry = crate::tool::ToolRegistry::new();
        for name in ["image.read", "image.generate", "audio.generate", "fs.read"] {
            registry.register(std::sync::Arc::new(NamedTool(name.into())));
        }
        let selectors = |names: &[&str]| -> Vec<Value> {
            names
                .iter()
                .map(|name| Value::Str((*name).into()))
                .collect()
        };
        let names = |tools: Vec<std::sync::Arc<dyn crate::tool::Tool>>| -> Vec<String> {
            tools.iter().map(|tool| tool.name().to_string()).collect()
        };
        let listed = resolve_tools(
            &selectors(&["fs.read", "image.read", "image.*", "audio.*", "video.*"]),
            &registry.snapshot(),
            true,
        )
        .unwrap();
        assert_eq!(
            names(listed),
            ["fs.read", "image.read", "image.generate", "audio.generate"]
        );
        // A wildcard that matches nothing, such as an unconfigured kind, is not an error.
        assert!(
            resolve_tools(&selectors(&["video.*"]), &registry.snapshot(), true)
                .unwrap()
                .is_empty()
        );
    }

    fn parse(named: Vec<(String, Value)>) -> Result<LlmNodeArgs, RuntimeError> {
        parse_llm_args_from_toolargs(
            &ToolArgs {
                positional: Vec::new(),
                named,
            },
            &crate::tool::ToolRegistry::new(),
        )
    }

    #[test]
    fn record_selection_requires_an_explicit_string_list() {
        assert!(parse(vec![]).unwrap().context_records.is_none());
        assert!(parse(vec![]).unwrap().context_latest.is_none());
        assert_eq!(
            parse(vec![("context_records".into(), Value::List(vec![]))])
                .unwrap()
                .context_records,
            Some(vec![])
        );
        for value in [Value::Bool(false), Value::List(vec![Value::Int(1)])] {
            for name in ["context_records", "context_latest"] {
                assert!(parse(vec![(name.into(), value.clone())]).is_err());
            }
        }
        assert_eq!(
            parse(vec![(
                "context_latest".into(),
                Value::List(vec![Value::Str("source".into())]),
            )])
            .unwrap()
            .context_latest,
            Some(vec!["source".into()])
        );
    }

    #[test]
    fn parses_exact_reasoning_selection() {
        let args = parse(vec![("reasoning".into(), Value::Str("high@pro".into()))]).unwrap();
        assert_eq!(
            args.reasoning,
            Some(crate::provider::ReasoningSelection::Effort {
                effort: crate::provider::ReasoningEffort::High,
                execution_mode: Some(crate::provider::ReasoningExecutionMode::Pro),
            })
        );
    }

    #[test]
    fn exact_reasoning_takes_precedence_over_legacy_thinking() {
        let args = parse(vec![
            ("thinking".into(), Value::Bool(true)),
            ("reasoning".into(), Value::Str("off".into())),
        ])
        .unwrap();
        assert_eq!(
            args.reasoning,
            Some(crate::provider::ReasoningSelection::Disabled)
        );
    }

    #[test]
    fn rejects_reasoning_budget_outside_u32_range() {
        let result = parse(vec![(
            "reasoning_budget".into(),
            Value::Int(i64::from(u32::MAX) + 1),
        )]);
        assert!(matches!(result, Err(RuntimeError::TypeMismatch { .. })));
    }

    #[test]
    fn parses_effort_alias() {
        let args = parse(vec![("effort".into(), Value::Str("high".into()))]).unwrap();
        assert_eq!(
            args.reasoning,
            Some(crate::provider::ReasoningSelection::Effort {
                effort: crate::provider::ReasoningEffort::High,
                execution_mode: None,
            })
        );
    }

    #[test]
    fn absent_invocation_effort_uses_no_explicit_selection() {
        let args = parse(vec![("effort".into(), Value::Unit)]).unwrap();
        assert_eq!(args.reasoning, None);
    }

    #[test]
    fn rejects_multiple_explicit_reasoning_arguments() {
        let result = parse(vec![
            ("effort".into(), Value::Str("high".into())),
            ("reasoning".into(), Value::Str("auto".into())),
        ]);
        assert!(
            matches!(result, Err(RuntimeError::ToolFailed(message)) if message.contains("cannot be used together"))
        );
    }

    #[test]
    fn rejects_multiple_explicit_reasoning_arguments_in_reverse_order() {
        let result = parse(vec![
            ("reasoning".into(), Value::Str("auto".into())),
            ("effort".into(), Value::Str("high".into())),
        ]);
        assert!(
            matches!(result, Err(RuntimeError::ToolFailed(message)) if message.contains("cannot be used together"))
        );
    }

    #[test]
    fn rejects_reasoning_with_reasoning_budget() {
        let result = parse(vec![
            ("reasoning".into(), Value::Str("auto".into())),
            ("reasoning_budget".into(), Value::Int(4_096)),
        ]);
        assert!(
            matches!(result, Err(RuntimeError::ToolFailed(message)) if message.contains("cannot be used together"))
        );
    }

    #[test]
    fn rejects_effort_with_reasoning_budget_in_either_order() {
        for named in [
            vec![
                ("effort".into(), Value::Str("high".into())),
                ("reasoning_budget".into(), Value::Int(4_096)),
            ],
            vec![
                ("reasoning_budget".into(), Value::Int(4_096)),
                ("effort".into(), Value::Str("high".into())),
            ],
        ] {
            let result = parse(named);
            assert!(
                matches!(result, Err(RuntimeError::ToolFailed(message)) if message.contains("cannot be used together"))
            );
        }
    }

    #[test]
    fn tool_resolution_is_stable_and_deduplicates_overlapping_selectors() {
        fn registry(names: &[&str]) -> crate::tool::ToolRegistry {
            let registry = crate::tool::ToolRegistry::new();
            for name in names {
                registry.register(std::sync::Arc::new(NamedTool((*name).into())));
            }
            registry
        }

        let selectors = vec![
            Value::Str("native.read".into()),
            Value::Str("mcp.*".into()),
            Value::Str("mcp.zeta".into()),
        ];
        let left = resolve_tool_specs_from_values(
            &selectors,
            &registry(&["mcp.zeta", "native.read", "mcp.status", "mcp.alpha"]),
        )
        .unwrap();
        let right = resolve_tool_specs_from_values(
            &selectors,
            &registry(&["mcp.alpha", "mcp.status", "mcp.zeta", "native.read"]),
        )
        .unwrap();

        let names: Vec<_> = left.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["native.read", "mcp.alpha", "mcp.zeta"]);
        assert_eq!(
            serde_json::to_vec(&left).unwrap(),
            serde_json::to_vec(&right).unwrap()
        );
    }

    #[test]
    fn effort_takes_precedence_over_legacy_thinking_in_either_order() {
        for named in [
            vec![
                ("effort".into(), Value::Str("high".into())),
                ("thinking".into(), Value::Bool(false)),
            ],
            vec![
                ("thinking".into(), Value::Bool(false)),
                ("effort".into(), Value::Str("high".into())),
            ],
        ] {
            let args = parse(named).unwrap();
            assert_eq!(
                args.reasoning,
                Some(crate::provider::ReasoningSelection::Effort {
                    effort: crate::provider::ReasoningEffort::High,
                    execution_mode: None,
                })
            );
        }
    }
}
