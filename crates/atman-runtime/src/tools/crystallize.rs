//! `flow.crystallize` tool: distills a Session's proven causal journal branch and related
//! `Confession` mitigations into a verified `.at` command skill, defaulting to project-level
//! `.atman/commands/<name>.at`.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::{
    crystallize::{
        CrystallizeScope, ExtractWorkflowInput, emit_verified_skill, extract_causal_workflow,
        normalize_skill_name, validate_and_lint_at_source,
    },
    error::RuntimeError,
    flow_store::access::{AccessTarget, FlowAction},
    memory::ConfessionStore,
    tool::{ApprovalLevel, BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult},
    value::Value,
};

pub struct FlowCrystallize;

fn optional_str<'a>(args: &'a ToolArgs, key: &str) -> Option<&'a str> {
    match args.named(key) {
        Some(Value::Str(s)) if !s.trim().is_empty() => Some(s.trim()),
        _ => None,
    }
}

fn optional_bool(args: &ToolArgs, key: &str, default: bool) -> bool {
    match args.named(key) {
        Some(Value::Bool(b)) => *b,
        _ => default,
    }
}

fn resolve_crystallize_project_root(ctx: &ToolCtx) -> Option<PathBuf> {
    if ctx
        .flow_identity
        .as_ref()
        .is_some_and(|identity| identity.instance.is_some())
        || ctx.has_project_binding()
    {
        return super::flow_source::project_root_for_ctx(ctx);
    }
    ctx.workspace
        .as_ref()
        .map(|workspace| workspace.path.clone())
        .or_else(|| ctx.fs_access.workspace.clone())
        .or_else(super::flow_source::current_project_root)
}

fn resolve_target_path(
    name: &str,
    scope: CrystallizeScope,
    ctx: &ToolCtx,
) -> Result<PathBuf, RuntimeError> {
    let roots = super::flow_source::source_roots_for_ctx(ctx);
    match scope {
        CrystallizeScope::Project => {
            let project_root = resolve_crystallize_project_root(ctx).ok_or_else(|| {
                RuntimeError::ToolFailed(
                    "flow.crystallize: `project` scope requires a bound project workspace root (or pass `scope: \"user\"`)"
                        .into(),
                )
            })?;
            Ok(project_root
                .join(".atman")
                .join("commands")
                .join(format!("{name}.at")))
        }
        CrystallizeScope::User => {
            let config_dir = roots
                .config_dir
                .or_else(|| crate::storage::config_dir().ok())
                .ok_or_else(|| {
                    RuntimeError::ToolFailed(
                        "flow.crystallize: could not resolve user Atman config directory".into(),
                    )
                })?;
            Ok(config_dir.join("commands").join(format!("{name}.at")))
        }
    }
}

fn collect_live_session_messages(ctx: &ToolCtx) -> Vec<crate::message::Message> {
    if let Some(session) = ctx.session_runtime.as_ref() {
        let msgs = session.messages_full();
        if !msgs.is_empty() {
            return std::sync::Arc::unwrap_or_clone(msgs);
        }
    }
    if let Some(handle) = ctx.session_messages_handle.as_ref()
        && let Ok(guard) = handle.lock()
        && !guard.is_empty()
    {
        return guard.clone();
    }
    if let Some(msgs) = ctx.session_messages.as_ref() {
        return (**msgs).clone();
    }
    Vec::new()
}

fn resolve_session_and_data_dir(
    args: &ToolArgs,
    ctx: &ToolCtx,
    has_live_fallback: bool,
) -> Result<
    (
        Uuid,
        Option<crate::flow_store::FlowInstanceId>,
        Option<PathBuf>,
        bool,
    ),
    RuntimeError,
> {
    let explicit_sid = optional_str(args, "session_id");
    if let Ok(Some(client)) = ctx.instance_client() {
        let target_uuid = match explicit_sid {
            Some(raw) => Uuid::parse_str(raw).map_err(|_| {
                RuntimeError::ToolFailed(format!(
                    "flow.crystallize: invalid `session_id` UUID `{raw}`"
                ))
            })?,
            None => client.source().session_id.0,
        };
        let is_self = target_uuid == client.source().session_id.0;
        if !is_self
            && !client.allows_scope(&AccessTarget::Session(target_uuid), FlowAction::ReadContext)
        {
            return Err(RuntimeError::ToolFailed(format!(
                "permission denied: read_context on session {target_uuid} is not authorized"
            )));
        }
        let data_hint = ctx.runtime_data_dir.as_deref().or(ctx.data_root.as_deref());
        let data_dir = client
            .resolve_data_dir(data_hint)
            .or_else(|| crate::storage::data_dir().ok());
        if data_dir.is_none() && !(is_self && has_live_fallback) {
            return Err(RuntimeError::ToolFailed(
                "flow.crystallize: runtime data_dir is unavailable".into(),
            ));
        }
        let preferred_flow = is_self.then(|| client.source().instance_id.clone());
        return Ok((target_uuid, preferred_flow, data_dir, is_self));
    }

    let is_self = explicit_sid.is_none();
    let target_uuid = match explicit_sid.or(ctx.session_id.as_deref()) {
        Some(sid_raw) => Uuid::parse_str(sid_raw).map_err(|_| {
            RuntimeError::ToolFailed(format!(
                "flow.crystallize: invalid session_id UUID `{sid_raw}`"
            ))
        })?,
        None if has_live_fallback => Uuid::nil(),
        None => {
            return Err(RuntimeError::ToolFailed(
                "flow.crystallize: no active session_id on context (pass `session_id`)".into(),
            ));
        }
    };
    let data_dir = ctx
        .runtime_data_dir
        .clone()
        .or_else(|| ctx.data_root.clone())
        .or_else(|| crate::storage::data_dir().ok());
    if data_dir.is_none() && !(is_self && has_live_fallback) {
        return Err(RuntimeError::ToolFailed(
            "flow.crystallize: runtime data_dir is unavailable".into(),
        ));
    }
    Ok((target_uuid, None, data_dir, is_self))
}

async fn load_relevant_confessions(ctx: &ToolCtx) -> Vec<crate::memory::Confession> {
    let confession_dir = ctx
        .project()
        .map(|p| p.storage_root().join("confessions"))
        .or_else(|| ctx.data_root.as_ref().map(|r| r.join("confessions")));
    let Some(dir) = confession_dir else {
        return Vec::new();
    };
    if !dir.exists() {
        return Vec::new();
    }
    ConfessionStore::at(dir).list().await.unwrap_or_default()
}

fn write_skill_atomically(path: &Path, content: &str, overwrite: bool) -> Result<(), RuntimeError> {
    if path.exists() && !overwrite {
        return Err(RuntimeError::ToolFailed(format!(
            "flow.crystallize: `{}` already exists (pass `overwrite: true` to replace it)",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            RuntimeError::ToolFailed(format!("flow.crystallize: mkdir {}: {e}", parent.display()))
        })?;
    }
    crate::platform::atomic_replace(path, content.as_bytes()).map_err(|e| {
        RuntimeError::ToolFailed(format!("flow.crystallize: write {}: {e}", path.display()))
    })
}

impl Tool for FlowCrystallize {
    fn name(&self) -> &str {
        "flow.crystallize"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn approval_level(&self, args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        if optional_bool(args, "dry_run", false) {
            ApprovalLevel::Auto
        } else {
            ApprovalLevel::Approve
        }
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Distill a proven multi-step workflow from the active Session journal branch and \
             related Confessions into a statically validated `.at` command skill. Defaults to \
             project-level `.atman/commands/<name>.at` (`scope: \"project\"`). Automatically \
             prunes failed dead-ends and reverted branches, embeds Confession mitigations, \
             redacts sensitive tokens, and enforces `flow.check` static validation before saving. \
             Pass `dry_run: true` first to preview the generated `.at` code before writing.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Skill command name (normalized to snake_case, e.g. `deploy_check` -> `/deploy_check`)."
                },
                "scope": {
                    "type": "string",
                    "enum": ["project", "user"],
                    "default": "project",
                    "description": "Where to save the skill: `project` (`.atman/commands/<name>.at`, default) or `user` (`~/.config/atman/commands/<name>.at`)."
                },
                "dry_run": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, generates and statically validates the `.at` code without writing to disk."
                },
                "overwrite": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow replacing an existing `<name>.at` skill file when `dry_run` is false."
                },
                "custom_source": {
                    "type": "string",
                    "description": "Optional agent-refined `.at` source; still must pass secret redaction, project red-line checks, and `flow.check` validation before saving."
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional source Session UUID (defaults to the current Session)."
                },
                "max_steps": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 32,
                    "default": 16,
                    "description": "Maximum number of effective deterministic steps to include."
                }
            },
            "required": ["name"]
        })
    }

    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let raw_name = optional_str(args, "name")?;
            let skill_name = normalize_skill_name(raw_name).ok()?;
            let scope = CrystallizeScope::parse(optional_str(args, "scope")).ok()?;
            let dry_run = optional_bool(args, "dry_run", false);
            let target = resolve_target_path(&skill_name, scope, ctx).ok()?;
            if dry_run {
                Some(format!("preview /{skill_name} ({})", target.display()))
            } else {
                Some(format!("install /{skill_name} -> {}", target.display()))
            }
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let raw_name = optional_str(&args, "name")
                .or_else(|| {
                    args.positional.first().and_then(|v| match v {
                        Value::Str(s) if !s.trim().is_empty() => Some(s.trim()),
                        _ => None,
                    })
                })
                .ok_or_else(|| RuntimeError::MissingArg("flow.crystallize.name".into()))?;
            let skill_name = normalize_skill_name(raw_name)?;
            let scope = CrystallizeScope::parse(optional_str(&args, "scope"))?;
            let dry_run = optional_bool(&args, "dry_run", false);
            let overwrite = optional_bool(&args, "overwrite", false);
            let max_steps = match args.named("max_steps") {
                Some(Value::Int(n)) if *n >= 1 => (*n as usize).min(32),
                _ => 16,
            };
            let target_path = resolve_target_path(&skill_name, scope, ctx)?;
            let already_existed = target_path.exists();
            let registry = ctx.registry.clone().ok_or_else(|| {
                RuntimeError::ToolFailed("flow.crystallize: no tool registry".into())
            })?;

            let custom_source = optional_str(&args, "custom_source").map(str::to_owned);
            let project_root = resolve_crystallize_project_root(ctx);

            let (
                source,
                warnings,
                effective_count,
                dead_ends_count,
                confessions_count,
                redacted_hits,
            ) = if let Some(custom) = custom_source {
                let warnings = validate_and_lint_at_source(&custom, &skill_name, &registry)?;
                (custom, warnings, 0usize, 0usize, 0usize, 0usize)
            } else {
                let live_messages = collect_live_session_messages(ctx);
                let (session_id, preferred_flow, data_dir, is_self) =
                    resolve_session_and_data_dir(&args, ctx, !live_messages.is_empty())?;
                let fallback_for_extract = if is_self { live_messages } else { Vec::new() };
                let confessions = load_relevant_confessions(ctx).await;
                let reg_for_block = registry.clone();
                let name_for_block = skill_name.clone();
                let artifact = tokio::task::spawn_blocking(move || {
                    let plan = extract_causal_workflow(ExtractWorkflowInput {
                        raw_name: &name_for_block,
                        data_dir: data_dir.as_deref(),
                        session_id,
                        preferred_flow,
                        fallback_messages: &fallback_for_extract,
                        project_root: project_root.as_deref(),
                        confessions: &confessions,
                        registry: &reg_for_block,
                        max_steps,
                    })?;
                    emit_verified_skill(plan, &reg_for_block)
                })
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("flow.crystallize: {e}")))??;

                (
                    artifact.source,
                    artifact.warnings,
                    artifact.plan.effective_steps.len(),
                    artifact.plan.negative_lessons.len(),
                    artifact.plan.confession_guards.len(),
                    artifact.plan.redacted_hits,
                )
            };

            if !dry_run {
                if ctx.fs_access.mode == crate::fs_access::FsAccessMode::ReadOnly {
                    return Err(RuntimeError::ToolFailed(
                        "flow.crystallize: cannot write skill file under read-only filesystem policy"
                            .into(),
                    ));
                }
                let path_for_write = target_path.clone();
                let src_for_write = source.clone();
                tokio::task::spawn_blocking(move || {
                    write_skill_atomically(&path_for_write, &src_for_write, overwrite)
                })
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("flow.crystallize: {e}")))??;
            }

            Ok(Value::Struct(vec![
                (
                    "status".into(),
                    Value::Str(if dry_run { "dry_run" } else { "installed" }.into()),
                ),
                ("name".into(), Value::Str(skill_name)),
                ("scope".into(), Value::Str(scope.as_str().into())),
                (
                    "path".into(),
                    Value::Str(target_path.to_string_lossy().into_owned()),
                ),
                ("already_exists".into(), Value::Bool(already_existed)),
                ("valid".into(), Value::Bool(true)),
                ("effective_steps".into(), Value::Int(effective_count as i64)),
                (
                    "avoided_dead_ends".into(),
                    Value::Int(dead_ends_count as i64),
                ),
                (
                    "confessions_guarded".into(),
                    Value::Int(confessions_count as i64),
                ),
                ("redacted_hits".into(), Value::Int(redacted_hits as i64)),
                (
                    "warnings".into(),
                    Value::List(warnings.into_iter().map(Value::Str).collect()),
                ),
                ("source".into(), Value::Str(source)),
            ]))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use atman_rt::FlowInstanceId;
    use serde_json::json;

    use super::*;
    use crate::{
        config_hub::ConfigHub,
        crystallize::audit_red_lines,
        flow_authority::EffectiveAuthority,
        flow_store::{
            EntrySnapshot, FlowDescriptor, FlowRef, FlowTransition, RuntimeStore,
            SessionConfiguration, SessionDescriptor,
            inbox::SenderIdentity,
            launch::{EntryBinding, EntryRequest, EntryStart, LaunchInput},
            publication::MessagePublication,
        },
        memory::{Confession, MemoryId},
        message::{Message, MessagePart, MessageRole},
        source_program::RevisionBundle,
        tool::ToolRegistry,
    };

    fn full_registry() -> Arc<ToolRegistry> {
        let reg = ToolRegistry::new();
        crate::tools::register_tier_zero(&reg);
        Arc::new(reg)
    }

    #[tokio::test]
    async fn crystallizes_active_journal_and_confessions_into_project_commands_and_passes_flow_check()
     {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cfg_dir = tmp.path().join("cfg");
        let project_root = tmp.path().join("my-app");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&project_root).unwrap();

        // 1. Seed a Confession anchored to our session / tool.
        let session_id = Uuid::now_v7();
        let confessions_dir = data_dir.join("confessions");
        std::fs::create_dir_all(&confessions_dir).unwrap();
        let confession_store = ConfessionStore::at(&confessions_dir);
        confession_store
            .append(Confession {
                id: MemoryId::now(),
                trigger: "running workspace.offload before checking git.status".into(),
                rule_violated: "verify-dirty-files-first".into(),
                what_i_did: "offloaded stale build without checking modified tracked files".into(),
                why: "skipped status check".into(),
                mitigation: "always inspect git.status before workspace.offload".into(),
                anchors: vec![format!("session:{session_id}")],
                created_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        // 2. Seed a persistent RuntimeStore session with:
        //    - a dead-end failed fs.read call
        //    - a valid git.status call with absolute project_root path
        //    - a valid workspace.offload call containing a sensitive bearer token that MUST be redacted
        let hub = ConfigHub::from_config_dir(cfg_dir.clone());
        let store = RuntimeStore::open(&data_dir).unwrap();
        let mut session = store
            .create_session(SessionDescriptor {
                id: session_id,
                title: "crystallize-test".into(),
                configuration: SessionConfiguration::Atman(hub.source()),
                project: None,
            })
            .unwrap();
        let instance_id = FlowInstanceId::now();
        let flow_ref = FlowRef {
            session_id: session_id.into(),
            instance_id: instance_id.clone(),
        };
        let mut flow = session
            .create_flow(FlowDescriptor {
                address: flow_ref.clone(),
                creation_request: Uuid::now_v7(),
                created_by: None,
                content: EntrySnapshot {
                    name: "agent".into(),
                    path: "agent.at".into(),
                    bundle: RevisionBundle {
                        entry: "agent.at".into(),
                        sources: [("agent.at".into(), "flow agent() { }".into())].into(),
                        edges: Default::default(),
                    },
                }
                .into(),
            })
            .unwrap();

        let turn = atman_rt::TurnId(Uuid::now_v7().into());
        let run = atman_rt::RunId(Uuid::now_v7().into());
        flow.activate_entry(
            LaunchInput {
                name: None,
                display_label: None,
                scope: None,
                workspace: None,
                initial_goal: None,
                request: EntryRequest {
                    request_id: flow.descriptor().creation_request,
                    sender: SenderIdentity::User(Uuid::now_v7()),
                    recipient: flow_ref,
                    arguments: Default::default(),
                    invocation: Default::default(),
                    start: EntryStart::Waiting,
                },
                inherited_context: vec![],
                inherited_outputs: vec![],
                continued_from: None,
                result_route: None,
                execution: Some(EntryBinding {
                    user_routes: false,
                    session_start: false,
                    first_turn: turn.clone(),
                    first_run: run.clone(),
                    authority: EffectiveAuthority::root(&Default::default(), true, None),
                }),
            },
            None,
            |_| Ok(()),
        )
        .unwrap();
        flow.transition(
            flow.state().revision(),
            FlowTransition::TurnStarted { turn, run },
        )
        .unwrap();
        let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) =
            flow.state().state()
        else {
            panic!("expected active turn");
        };
        let lease = active.lease.clone();

        let abs_subpath = project_root.join("crates/core/lib.rs");
        let fake_secret = format!("sk-{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6");

        // Assistant emits 3 tool calls (1 dead-end + 2 effective).
        flow.publish_message(MessagePublication {
            id: Uuid::now_v7(),
            lease: lease.clone(),
            run: lease.run.clone(),
            context_run: None,
            message: Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::ToolUse {
                        id: "call_dead".into(),
                        name: "fs.read".into(),
                        input: json!({ "path": "nonexistent.toml", "_atman_intent": "probe" }),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "call_ok_1".into(),
                        name: "fs.read".into(),
                        input: json!({
                            "path": abs_subpath.to_string_lossy(),
                            "_atman_intent": "read core lib"
                        }),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "call_ok_2".into(),
                        name: "workspace.offload".into(),
                        input: json!({
                            "host": "linux-builder",
                            "command": format!("cargo test --locked # {fake_secret}"),
                            "_atman_intent": "run remote Linux tests"
                        }),
                        intent: None,
                    },
                ],
                ..Message::user_text(lease.turn.clone(), "")
            },
            tool_artifacts: Vec::new(),
        })
        .unwrap();

        flow.publish_message(MessagePublication {
            id: Uuid::now_v7(),
            lease: lease.clone(),
            run: lease.run.clone(),
            context_run: None,
            message: Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "call_dead".into(),
                        content: "file not found: nonexistent.toml".into(),
                        is_error: true,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "call_ok_1".into(),
                        content: "pub fn ok() {}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "call_ok_2".into(),
                        content: "{\"exit_code\":0}".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(lease.turn.clone(), "")
            },
            tool_artifacts: Vec::new(),
        })
        .unwrap();

        // 3. Invoke FlowCrystallize with default scope (must land at `<project_root>/.atman/commands/remote_check.at`!).
        let registry = full_registry();
        let mut ctx = ToolCtx::default();
        ctx.registry = Some(registry.clone());
        ctx.session_id = Some(session_id.to_string());
        ctx.runtime_data_dir = Some(data_dir.clone());
        ctx.data_root = Some(data_dir.clone());
        ctx.fs_access.workspace = Some(project_root.clone());

        let args = ToolArgs {
            positional: Vec::new(),
            named: vec![("name".into(), Value::Str("Remote-Check".into()))]
                .into_iter()
                .collect(),
        };
        let res = FlowCrystallize
            .call(args, &ctx)
            .await
            .expect("flow.crystallize must succeed");

        let expected_file = project_root
            .join(".atman")
            .join("commands")
            .join("remote_check.at");
        assert!(
            expected_file.is_file(),
            "must write to project .atman/commands"
        );

        let written = std::fs::read_to_string(&expected_file).unwrap();
        assert!(written.contains("flow remote_check("));
        assert!(written.contains("target_host: string = \"linux-builder\""));
        assert!(written.contains("host: target_host"));
        assert!(written.contains("crates/core/lib.rs"));
        assert!(
            !written.contains("nonexistent.toml") || written.contains("Pruned dead-end [fs.read]"),
            "dead-end fs.read must not be emitted as an executable step"
        );
        assert!(
            !written.contains("step_1 = fs.read(path: \"nonexistent.toml\")"),
            "failed call must be excluded from executable steps"
        );
        assert!(
            written.contains("verify-dirty-files-first"),
            "must embed matched Confession guard"
        );
        assert!(
            !written.contains(&fake_secret),
            "must never bake secret tokens into crystallized .at source"
        );

        let Value::Struct(fields) = res else {
            panic!("expected struct result");
        };
        let lookup = |k: &str| fields.iter().find(|(name, _)| name == k).map(|(_, v)| v);
        assert!(matches!(lookup("scope"), Some(Value::Str(s)) if s == "project"));
        assert!(matches!(lookup("effective_steps"), Some(Value::Int(2))));
        assert!(matches!(lookup("avoided_dead_ends"), Some(Value::Int(1))));
        assert!(matches!(lookup("confessions_guarded"), Some(Value::Int(1))));

        // 4. Verify immediate discoverability via `resolve_installed_command` & `FlowCheck`!
        let resolved = crate::tools::flow_source::resolve_installed_command(
            "remote_check",
            Some(&cfg_dir),
            Some(&project_root),
        )
        .expect("project command must be immediately discoverable");
        assert_eq!(
            resolved.scope,
            crate::tools::flow_source::FlowSourceScope::Project
        );
        assert_eq!(resolved.path, expected_file);

        let check_res = crate::tools::flow_check::FlowCheck
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![(
                        "flow".into(),
                        Value::Str(expected_file.to_string_lossy().into_owned()),
                    )]
                    .into_iter()
                    .collect(),
                },
                &ctx,
            )
            .await
            .expect("flow.check must succeed");
        let Value::Struct(check_fields) = check_res else {
            panic!("expected struct");
        };
        assert!(
            check_fields
                .iter()
                .any(|(k, v)| k == "valid" && matches!(v, Value::Bool(true))),
            "flow.check must report valid=true: {check_fields:?}"
        );
    }

    #[test]
    fn red_line_auditor_rejects_low_max_iter_implicit_effort_and_secrets() {
        assert!(
            audit_red_lines(
                r#"flow ok_skill(p: string) -> string {
    r = llm.call(model: "smart", effort: env("effort"), prompt: p)
    return final.answer(message: text_concat(r.message))
}"#
            )
            .is_ok()
        );

        let bad_max_iter = audit_red_lines(
            r#"flow bad1() -> string {
    x = flow.spawn(flow: "subagent.at", max_iter: 25)
    return "no"
}"#,
        )
        .unwrap_err();
        assert!(bad_max_iter.to_string().contains("max_iter"));

        let bad_extract_effort = audit_red_lines(
            r#"flow bad2() -> string {
    x = llm.extract(model: "cheap", effort: env("effort"), prompt: "hi")
    return "no"
}"#,
        )
        .unwrap_err();
        assert!(bad_extract_effort.to_string().contains("llm.extract"));

        let bad_hardcoded_effort = audit_red_lines(
            r#"flow bad3() -> string {
    x = llm.call(model: "smart", effort: "high", prompt: "hi")
    return "no"
}"#,
        )
        .unwrap_err();
        assert!(bad_hardcoded_effort.to_string().contains("env(\"effort\")"));
    }

    #[tokio::test]
    async fn crystallizes_same_turn_in_memory_session_and_reports_already_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().join("ephemeral-project");
        std::fs::create_dir_all(&project_root).unwrap();

        let turn = atman_rt::TurnId(Uuid::now_v7().into());
        let live_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::ToolUse {
                        id: "live_1".into(),
                        name: "git.status".into(),
                        input: json!({}),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "live_2".into(),
                        name: "test.run".into(),
                        input: json!({ "filter": "smoke" }),
                        intent: None,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "live_1".into(),
                        content: "clean".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "live_2".into(),
                        content: "ok".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(turn, "")
            },
        ];

        let mut ctx = ToolCtx::default();
        ctx.registry = Some(full_registry());
        ctx.session_messages = Some(Arc::new(live_msgs));
        ctx.fs_access.workspace = Some(project_root.clone());

        // 1. Proactive dry_run during the same turn succeeds without touching disk and reports already_exists=false.
        let dry = FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("name".into(), Value::Str("smoke_verify".into())),
                        ("dry_run".into(), Value::Bool(true)),
                    ]
                    .into_iter()
                    .collect(),
                },
                &ctx,
            )
            .await
            .expect("same-turn dry_run must succeed");
        let expected_path = project_root
            .join(".atman")
            .join("commands")
            .join("smoke_verify.at");
        assert!(!expected_path.exists(), "dry_run must not write to disk");
        let Value::Struct(dry_fields) = dry else {
            panic!("expected struct");
        };
        assert!(
            dry_fields
                .iter()
                .any(|(k, v)| k == "already_exists" && matches!(v, Value::Bool(false)))
        );

        // 2. Installing writes `.atman/commands/smoke_verify.at`, and a subsequent dry_run reports already_exists=true.
        FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![("name".into(), Value::Str("smoke_verify".into()))]
                        .into_iter()
                        .collect(),
                },
                &ctx,
            )
            .await
            .expect("install must succeed");
        assert!(expected_path.is_file());

        let second_dry = FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("name".into(), Value::Str("smoke_verify".into())),
                        ("dry_run".into(), Value::Bool(true)),
                    ]
                    .into_iter()
                    .collect(),
                },
                &ctx,
            )
            .await
            .expect("second dry_run must succeed");
        let Value::Struct(second_fields) = second_dry else {
            panic!("expected struct");
        };
        assert!(
            second_fields
                .iter()
                .any(|(k, v)| k == "already_exists" && matches!(v, Value::Bool(true)))
        );
    }
}
