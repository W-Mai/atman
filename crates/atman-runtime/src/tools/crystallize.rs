//! `flow.crystallize` tool: distills a Session's proven causal journal branch and related
//! `Confession` mitigations into a verified `.at` command skill, defaulting to project-level
//! `.atman/commands/<name>.at`.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::{
    crystallize::{
        CrystallizeScope, CrystallizedPlan, ExtractWorkflowInput, emit_verified_skill,
        extract_causal_workflow, normalize_skill_name, validate_and_lint_at_source_with_context,
    },
    error::RuntimeError,
    flow_store::access::{AccessTarget, FlowAction},
    memory::ConfessionStore,
    permission::ResourceProvenance,
    tool::{ApprovalLevel, BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult},
    trust::RiskKind,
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

fn extract_skill_name(args: &ToolArgs) -> Result<String, RuntimeError> {
    let raw_name = optional_str(args, "name")
        .or_else(|| {
            args.positional.first().and_then(|v| match v {
                Value::Str(s) if !s.trim().is_empty() => Some(s.trim()),
                _ => None,
            })
        })
        .ok_or_else(|| RuntimeError::MissingArg("flow.crystallize.name".into()))?;
    normalize_skill_name(raw_name)
}

fn resolve_requested_scope(
    raw: Option<&str>,
    ctx: &ToolCtx,
) -> Result<CrystallizeScope, RuntimeError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some("auto") => Ok(if resolve_crystallize_project_root(ctx).is_some() {
            CrystallizeScope::Project
        } else {
            CrystallizeScope::User
        }),
        other => CrystallizeScope::parse(other),
    }
}

fn truncate_widget_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (chars, ch) in collapsed.chars().enumerate() {
        if chars >= max_chars || out.len() + ch.len_utf8() > 140 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn step_summary_note(step: &crate::crystallize::EffectiveStep) -> String {
    for key in [
        "path", "command", "cmd", "host", "query", "url", "pattern", "filter",
    ] {
        if let Some(serde_json::Value::String(v)) = step.args.get(key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return truncate_widget_text(trimmed, 72);
            }
        }
    }
    if step.requires_shell {
        "requires shell".into()
    } else {
        "deterministic step".into()
    }
}

fn build_checklist_items(skill_name: &str, plan: Option<&CrystallizedPlan>) -> Vec<Value> {
    const MAX_WIDGET_ITEMS: usize = 12;
    let Some(plan) = plan else {
        return vec![Value::Struct(vec![
            (
                "label".into(),
                Value::Str(truncate_widget_text(
                    &format!("Validated custom skill /{skill_name}"),
                    100,
                )),
            ),
            ("status".into(), Value::Str("done".into())),
            (
                "note".into(),
                Value::Str("passed static validation and red-line audit".into()),
            ),
        ])];
    };

    let guard_slots = plan.confession_guards.len().min(3);
    let step_budget = MAX_WIDGET_ITEMS.saturating_sub(guard_slots);
    let mut items = Vec::new();

    if plan.effective_steps.len() <= step_budget {
        for step in &plan.effective_steps {
            items.push(Value::Struct(vec![
                (
                    "label".into(),
                    Value::Str(truncate_widget_text(
                        &format!("{}. {}", step.step_index, step.tool),
                        100,
                    )),
                ),
                ("status".into(), Value::Str("done".into())),
                ("note".into(), Value::Str(step_summary_note(step))),
            ]));
        }
    } else {
        let shown = step_budget.saturating_sub(1);
        for step in plan.effective_steps.iter().take(shown) {
            items.push(Value::Struct(vec![
                (
                    "label".into(),
                    Value::Str(truncate_widget_text(
                        &format!("{}. {}", step.step_index, step.tool),
                        100,
                    )),
                ),
                ("status".into(), Value::Str("done".into())),
                ("note".into(), Value::Str(step_summary_note(step))),
            ]));
        }
        let omitted = plan.effective_steps.len() - shown;
        items.push(Value::Struct(vec![
            (
                "label".into(),
                Value::Str(format!("... +{omitted} more step(s)")),
            ),
            ("status".into(), Value::Str("done".into())),
            (
                "note".into(),
                Value::Str("included in generated .at".into()),
            ),
        ]));
    }

    for guard in plan.confession_guards.iter().take(guard_slots) {
        items.push(Value::Struct(vec![
            (
                "label".into(),
                Value::Str(truncate_widget_text(
                    &format!("Guard: {}", guard.rule_violated),
                    100,
                )),
            ),
            ("status".into(), Value::Str("warn".into())),
            (
                "note".into(),
                Value::Str(truncate_widget_text(&guard.mitigation, 80)),
            ),
        ]));
    }

    items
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

    fn invocation_tier(&self, args: &ToolArgs, _ctx: &ToolCtx) -> Tier {
        if optional_bool(args, "dry_run", false) {
            Tier::Zero
        } else {
            Tier::Two
        }
    }

    fn approval_level(&self, args: &ToolArgs, _ctx: &ToolCtx) -> ApprovalLevel {
        if optional_bool(args, "dry_run", false) {
            ApprovalLevel::Auto
        } else {
            ApprovalLevel::Approve
        }
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<ResourceProvenance, RuntimeError> {
        if optional_bool(args, "dry_run", false) {
            return Ok(ResourceProvenance::for_ctx(ctx));
        }
        let skill_name = extract_skill_name(args)?;
        let scope = resolve_requested_scope(optional_str(args, "scope"), ctx)?;
        let target_path = resolve_target_path(&skill_name, scope, ctx)?;
        let mut provenance = ResourceProvenance::for_ctx(ctx)
            .with_path(ctx, &target_path)?
            .with_risk(RiskKind::FilesystemWrite);
        if scope == CrystallizeScope::User {
            provenance = provenance.with_risk(RiskKind::WorkspaceExternal);
        }
        Ok(provenance)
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
                    "enum": ["project", "user", "auto"],
                    "default": "project",
                    "description": "Where to save the skill: `project` (`.atman/commands/<name>.at`, default), `user` (`~/.config/atman/commands/<name>.at`), or `auto` (`project` when a project root is bound, else `user`)."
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
            let skill_name = extract_skill_name(args).ok()?;
            let scope = resolve_requested_scope(optional_str(args, "scope"), ctx).ok()?;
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
            let skill_name = extract_skill_name(&args)?;
            let scope = resolve_requested_scope(optional_str(&args, "scope"), ctx)?;
            let dry_run = optional_bool(&args, "dry_run", false);
            let overwrite = optional_bool(&args, "overwrite", false);
            let max_steps = match args.named("max_steps") {
                Some(Value::Int(n)) if *n >= 1 => (*n as usize).min(32),
                _ => 16,
            };
            let target_path = resolve_target_path(&skill_name, scope, ctx)?;
            let already_existed = target_path.exists();
            let project_path =
                resolve_target_path(&skill_name, CrystallizeScope::Project, ctx).ok();
            let user_path = resolve_target_path(&skill_name, CrystallizeScope::User, ctx).ok();
            let has_project_root = project_path.is_some();
            let project_exists = project_path.as_ref().is_some_and(|p| p.exists());
            let user_exists = user_path.as_ref().is_some_and(|p| p.exists());

            let registry = ctx.registry.clone().ok_or_else(|| {
                RuntimeError::ToolFailed("flow.crystallize: no tool registry".into())
            })?;

            let custom_source = optional_str(&args, "custom_source").map(str::to_owned);
            let project_root = resolve_crystallize_project_root(ctx);
            let mut source_roots = super::flow_source::source_roots_for_ctx(ctx);
            if source_roots.project_root.is_none() {
                source_roots.project_root = project_root.clone();
            }
            if source_roots.config_dir.is_none() {
                source_roots.config_dir = crate::storage::config_dir().ok();
            }

            let (
                source,
                warnings,
                effective_count,
                dead_ends_count,
                confessions_count,
                redacted_hits,
                checklist,
            ) = if let Some(custom) = custom_source {
                let target_for_val = target_path.clone();
                let name_for_val = skill_name.clone();
                let reg_for_val = registry.clone();
                let custom_for_val = custom.clone();
                let warnings = tokio::task::spawn_blocking(move || {
                    validate_and_lint_at_source_with_context(
                        &custom_for_val,
                        &name_for_val,
                        &reg_for_val,
                        Some(&target_for_val),
                        Some(&source_roots),
                    )
                })
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("flow.crystallize: {e}")))??;
                let checklist = build_checklist_items(&skill_name, None);
                (custom, warnings, 0usize, 0usize, 0usize, 0usize, checklist)
            } else {
                let live_messages = collect_live_session_messages(ctx);
                let (session_id, preferred_flow, data_dir, is_self) =
                    resolve_session_and_data_dir(&args, ctx, !live_messages.is_empty())?;
                let fallback_for_extract = if is_self { live_messages } else { Vec::new() };
                let live_output_store = is_self
                    .then(|| {
                        ctx.output_store
                            .clone()
                            .or_else(|| ctx.session_runtime.as_ref().map(|s| s.output_store()))
                            .or_else(|| {
                                ctx.session_dir.as_deref().map(|dir| {
                                    std::sync::Arc::new(crate::tools::tool_output::OutputStore::at(
                                        dir,
                                    ))
                                })
                            })
                    })
                    .flatten();
                let current_turn_id = is_self
                    .then(|| ctx.turn_id.as_ref().map(ToString::to_string))
                    .flatten();
                let current_flow_run_id = is_self
                    .then(|| ctx.flow_run_id.as_ref().map(ToString::to_string))
                    .flatten();
                let confessions = load_relevant_confessions(ctx).await;
                let reg_for_block = registry.clone();
                let name_for_block = skill_name.clone();
                let artifact = tokio::task::spawn_blocking(move || {
                    let plan = extract_causal_workflow(ExtractWorkflowInput {
                        raw_name: &name_for_block,
                        scope,
                        data_dir: data_dir.as_deref(),
                        session_id,
                        preferred_flow,
                        current_turn_id: current_turn_id.as_deref(),
                        current_flow_run_id: current_flow_run_id.as_deref(),
                        fallback_messages: &fallback_for_extract,
                        output_store: live_output_store.as_deref(),
                        project_root: project_root.as_deref(),
                        confessions: &confessions,
                        registry: &reg_for_block,
                        max_steps,
                    })?;
                    emit_verified_skill(plan, &reg_for_block)
                })
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("flow.crystallize: {e}")))??;

                let checklist = build_checklist_items(&skill_name, Some(&artifact.plan));
                (
                    artifact.source,
                    artifact.warnings,
                    artifact.plan.effective_steps.len(),
                    artifact.plan.negative_lessons.len(),
                    artifact.plan.confession_guards.len(),
                    artifact.plan.redacted_hits,
                    checklist,
                )
            };

            if !dry_run {
                if ctx.fs_access.mode == crate::fs_access::FsAccessMode::ReadOnly {
                    return Err(RuntimeError::ToolFailed(
                        "flow.crystallize: cannot write skill file under read-only filesystem policy"
                            .into(),
                    ));
                }
                crate::fs_access::authorize_write(ctx, &target_path, self.name(), true).await?;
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
                ("has_project_root".into(), Value::Bool(has_project_root)),
                (
                    "project_path".into(),
                    Value::Str(
                        project_path
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                ),
                (
                    "user_path".into(),
                    Value::Str(
                        user_path
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    ),
                ),
                ("project_exists".into(), Value::Bool(project_exists)),
                ("user_exists".into(), Value::Bool(user_exists)),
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
                ("checklist".into(), Value::List(checklist)),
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
        crate::tools::register_git_ops(&reg);
        crate::tools::register_watch(&reg);
        let _ = crate::tools::register_bash_bg(&reg);
        let _ = crate::tools::register_terminal(&reg);
        crate::tools::register_preview(&reg, crate::tools::preview::PreviewConfig::default());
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

    #[tokio::test]
    async fn extracts_capability_call_wrapped_deferred_tools_prunes_failed_offloads_and_dedups_partial_turns()
     {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let cfg_dir = tmp.path().join("cfg");
        let project_root = tmp.path().join("real-agent-repo");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&project_root).unwrap();

        let session_id = Uuid::now_v7();
        let hub = ConfigHub::from_config_dir(cfg_dir.clone());
        let store = RuntimeStore::open(&data_dir).unwrap();
        let mut session = store
            .create_session(SessionDescriptor {
                id: session_id,
                title: "agent-capability-call-test".into(),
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
            FlowTransition::TurnStarted {
                turn: turn.clone(),
                run: run.clone(),
            },
        )
        .unwrap();
        let atman_rt::InstanceState::Open(atman_rt::InstanceActivity::Active(active)) =
            flow.state().state()
        else {
            panic!("expected active turn");
        };
        let lease = active.lease.clone();

        // Persist `agent.at`-style `capability.call` wrapped deferred tools + failed `workspace.offload`.
        let persisted_assistant = Message {
            role: MessageRole::Assistant,
            parts: vec![
                MessagePart::ToolUse {
                    id: "cap_git".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "git.status" },
                        "input": {}
                    }),
                    intent: None,
                },
                MessagePart::ToolUse {
                    id: "cap_offload_fail".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "workspace.offload" },
                        "input": { "host": "builder", "command": "cargo test --broken" }
                    }),
                    intent: None,
                },
                MessagePart::ToolUse {
                    id: "cap_offload_timeout".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "workspace.offload" },
                        "input": { "host": "builder", "command": "sleep 999" }
                    }),
                    intent: None,
                },
                MessagePart::ToolUse {
                    id: "cap_bash".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "bash.spawn" },
                        "input": { "cmd": "echo hello-world" }
                    }),
                    intent: None,
                },
                MessagePart::ToolUse {
                    id: "cap_test".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "test.run" },
                        "input": { "filter": "unit" }
                    }),
                    intent: None,
                },
                MessagePart::ToolUse {
                    id: "cap_watch".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "watch" },
                        "input": { "pattern": "READY" }
                    }),
                    intent: None,
                },
            ],
            ..Message::user_text(lease.turn.clone(), "")
        };
        flow.publish_message(MessagePublication {
            id: Uuid::now_v7(),
            lease: lease.clone(),
            run: lease.run.clone(),
            context_run: None,
            message: persisted_assistant.clone(),
            tool_artifacts: Vec::new(),
        })
        .unwrap();

        // Only persist results for the first 5 calls; `cap_watch` result arrives via in-flight fallback_messages
        // along with a duplicate of `persisted_assistant` (partial-turn dedup check!).
        flow.publish_message(MessagePublication {
            id: Uuid::now_v7(),
            lease: lease.clone(),
            run: lease.run.clone(),
            context_run: None,
            message: Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "cap_git".into(),
                        content: "{\"branch\":\"main\",\"dirty\":false}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "cap_offload_fail".into(),
                        content: "{\"exit_code\":101,\"timed_out\":false,\"stderr\":\"compile error\"}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "cap_offload_timeout".into(),
                        content: "{\"exit_code\":null,\"timed_out\":true,\"stderr\":\"deadline exceeded\"}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "cap_bash".into(),
                        content: "{\"handle\":\"b1\",\"status\":\"exited\",\"exit_code\":0}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "cap_test".into(),
                        content: "{\"exit\":0,\"timed_out\":false}".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(lease.turn.clone(), "")
            },
            tool_artifacts: Vec::new(),
        })
        .unwrap();

        let fallback_messages = vec![
            persisted_assistant,
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    // Already persisted -> MUST be deduplicated cleanly.
                    MessagePart::ToolResult {
                        tool_use_id: "cap_git".into(),
                        content: "{\"branch\":\"main\",\"dirty\":false}".into(),
                        is_error: false,
                    },
                    // Only in-flight -> MUST complete `cap_watch` without duplicating prior steps!
                    MessagePart::ToolResult {
                        tool_use_id: "cap_watch".into(),
                        content: "{\"watch_id\":\"w1\"}".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
        ];

        let registry = full_registry();
        let plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "agent_pipeline",
            scope: CrystallizeScope::Project,
            data_dir: Some(&data_dir),
            session_id,
            preferred_flow: Some(instance_id),
            current_turn_id: None,
            current_flow_run_id: None,
            fallback_messages: &fallback_messages,
            output_store: None,
            project_root: Some(&project_root),
            confessions: &[],
            registry: &registry,
            max_steps: 16,
        })
        .expect("extraction must succeed");

        let extracted_tools: Vec<&str> = plan
            .effective_steps
            .iter()
            .map(|s| s.tool.as_str())
            .collect();
        assert_eq!(
            extracted_tools,
            vec!["git.status", "bash.spawn", "test.run", "watch"],
            "must unwrap capability.call, prune failed/timed-out workspace.offload, and deduplicate partial-turn calls"
        );
        assert_eq!(plan.negative_lessons.len(), 2);
        assert!(
            plan.negative_lessons
                .iter()
                .all(|n| n.tool == "workspace.offload")
        );
        assert!(
            plan.requires_shell,
            "bash.spawn / watch require Tier::Four shell"
        );

        let artifact = emit_verified_skill(plan, &registry).expect("emit verified skill");
        assert!(artifact.source.contains("capabilities { shell: true }"));
        assert!(artifact.source.contains(
            "text_concat(to_json_string([step_1, step_2, step_3, step_4]), max_chars: 16000)"
        ));
        assert!(artifact.source.contains("when synthesis.has_text"));
        assert!(artifact.source.contains("step_1 = git.status()"));
        assert!(artifact.source.contains("step_2 = bash.spawn("));
        assert!(artifact.source.contains("step_3 = test.run("));
        assert!(artifact.source.contains("step_4 = watch("));
    }

    #[tokio::test]
    async fn confession_matching_uses_turn_and_flow_run_anchors_and_avoids_loose_project_slug_collisions()
     {
        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().join("my-app");
        std::fs::create_dir_all(&project_root).unwrap();

        let turn_id = crate::event::TurnId::now();
        let run_id = crate::event::FlowRunId::now();
        let live_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![MessagePart::ToolUse {
                    id: "c1".into(),
                    name: "watch".into(),
                    input: json!({ "pattern": "DONE" }),
                    intent: None,
                }],
                ..Message::user_text(turn_id.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_use_id: "c1".into(),
                    content: "{\"watch_id\":\"w1\"}".into(),
                    is_error: false,
                }],
                ..Message::user_text(turn_id.clone(), "")
            },
        ];

        let confessions = vec![
            // Real `memory.confess` turn anchor
            Confession {
                id: MemoryId::now(),
                trigger: "missed turn check".into(),
                rule_violated: "turn-anchored-rule".into(),
                what_i_did: "rushed step".into(),
                why: "impatience".into(),
                mitigation: "always verify turn output".into(),
                anchors: vec![format!("turn:{turn_id}")],
                created_at: chrono::Utc::now(),
            },
            // Real `memory.confess` flow_run anchor
            Confession {
                id: MemoryId::now(),
                trigger: "missed run check".into(),
                rule_violated: "run-anchored-rule".into(),
                what_i_did: "skipped check".into(),
                why: "oversight".into(),
                mitigation: "always verify flow_run state".into(),
                anchors: vec![format!("flow_run:{run_id}")],
                created_at: chrono::Utc::now(),
            },
            // Unrelated confession that only mentions project directory name `my-app` and `stopwatch` (substring of `watch`)
            Confession {
                id: MemoryId::now(),
                trigger: "my-app stopwatch timer drifted".into(),
                rule_violated: "unrelated-project-slug-rule".into(),
                what_i_did: "ignored stopwatch in my-app".into(),
                why: "noise".into(),
                mitigation: "should never be linked".into(),
                anchors: vec![format!("turn:{}", Uuid::now_v7())],
                created_at: chrono::Utc::now(),
            },
            // Exact tool-name fallback match (`watch`)
            Confession {
                id: MemoryId::now(),
                trigger: "forgot cooldown when calling watch".into(),
                rule_violated: "exact-watch-tool-rule".into(),
                what_i_did: "registered watch without cooldown".into(),
                why: "defaulted".into(),
                mitigation: "set explicit cooldown on watch".into(),
                anchors: vec![format!("turn:{}", Uuid::now_v7())],
                created_at: chrono::Utc::now(),
            },
        ];

        let registry = full_registry();
        let plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "watch_flow",
            scope: CrystallizeScope::User,
            data_dir: None,
            session_id: Uuid::nil(),
            preferred_flow: None,
            current_turn_id: Some(&turn_id.to_string()),
            current_flow_run_id: Some(&run_id.to_string()),
            fallback_messages: &live_msgs,
            output_store: None,
            project_root: Some(&project_root),
            confessions: &confessions,
            registry: &registry,
            max_steps: 16,
        })
        .expect("extract plan");

        let rules: Vec<&str> = plan
            .confession_guards
            .iter()
            .map(|g| g.rule_violated.as_str())
            .collect();
        assert_eq!(
            rules,
            vec![
                "turn-anchored-rule",
                "run-anchored-rule",
                "exact-watch-tool-rule"
            ],
            "must link turn:/flow_run: anchors and exact tool mentions, and exclude project_slug / substring collisions"
        );
        assert!(plan.requires_shell, "watch is Tier::Four -> shell: true");

        let artifact = emit_verified_skill(plan, &registry).expect("emit skill");
        assert!(
            artifact.source.contains("user workflow"),
            "describe_summary must reflect user scope"
        );
    }

    #[test]
    fn rejects_rust_keywords_and_handles_nested_keyword_fields_large_u64_and_escapes() {
        for kw in [
            "_", "type", "match", "ref", "in", "for", "mod", "async", "await", "impl", "pub", "fn",
            "try", "yield", "use", "let", "mut", "self", "super", "crate", "where", "struct",
            "enum", "trait", "loop", "while", "if", "else", "return", "break", "continue", "true",
            "false", "null", "as", "const", "static", "unsafe", "extern", "move", "dyn", "box",
            "macro", "abstract", "become", "do", "final", "override", "priv", "typeof", "unsized",
            "virtual",
        ] {
            assert!(
                normalize_skill_name(kw).is_err(),
                "keyword `{kw}` must be rejected as a skill name"
            );
        }

        let registry = full_registry();
        let plan = crate::crystallize::CrystallizedPlan {
            skill_name: "edge_cases".into(),
            scope: CrystallizeScope::Project,
            session_id: Uuid::nil(),
            effective_steps: vec![crate::crystallize::EffectiveStep {
                step_index: 1,
                tool: "fs.read".into(),
                args: serde_json::from_value(json!({
                    "path": "notes\\path\nline2\t\"quoted\"\x07.txt",
                    "type": "dropped-top-level-keyword",
                    "meta": {
                        "_": "dropped-underscore-field",
                        "type": "dropped-nested-keyword",
                        "match": "also-dropped",
                        "min_i64": i64::MIN,
                        "ok_key": u64::MAX,
                        "arr": [1, null, 2.5e10]
                    }
                }))
                .unwrap(),
                requires_shell: false,
            }],
            negative_lessons: Vec::new(),
            confession_guards: Vec::new(),
            parameters: Vec::new(),
            redacted_hits: 0,
            requires_shell: false,
        };

        let artifact = emit_verified_skill(plan, &registry).expect("must emit parseable .at");
        assert!(artifact.source.contains("capabilities { shell: false }"));
        assert!(
            artifact
                .source
                .contains("min_i64: (-9223372036854775807 - 1)")
        );
        assert!(artifact.source.contains("ok_key: 18446744073709551615.0"));
        assert!(
            artifact
                .source
                .contains("notes\\\\path\\nline2\\t\\\"quoted\\\"\\u{7}.txt")
        );
        assert!(
            artifact
                .warnings
                .iter()
                .any(|w| w.contains("omitted struct field `_`")),
            "warnings: {:?}",
            artifact.warnings
        );
        assert!(
            artifact
                .warnings
                .iter()
                .any(|w| w.contains("omitted argument `type`")),
            "warnings: {:?}",
            artifact.warnings
        );
        assert!(
            artifact
                .warnings
                .iter()
                .any(|w| w.contains("omitted struct field `match`")),
            "warnings: {:?}",
            artifact.warnings
        );
        assert!(
            artifact
                .warnings
                .iter()
                .any(|w| w.contains("null array element")),
            "warnings: {:?}",
            artifact.warnings
        );
        atman_rt::parse_file(&artifact.source).expect("emitted .at must parse cleanly");
    }

    #[test]
    fn requires_shell_is_derived_from_tier_four_and_ephemeral_warnings_are_emitted() {
        let registry = full_registry();
        let turn = atman_rt::TurnId(Uuid::now_v7().into());

        // Read-only / Tier::Zero & Tier::Two tools -> shell: false
        let ro_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::ToolUse {
                        id: "r1".into(),
                        name: "fs.read".into(),
                        input: json!({ "path": "Cargo.toml" }),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "r2".into(),
                        name: "fs.edit".into(),
                        input: json!({
                            "path": "Cargo.toml",
                            "old_str": "a",
                            "new_str": format!("token=sk-{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6")
                        }),
                        intent: None,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "r1".into(),
                        content: "[package]".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "r2".into(),
                        content: "edited".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
        ];
        let plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "safe_skill",
            scope: CrystallizeScope::Project,
            data_dir: None,
            session_id: Uuid::nil(),
            preferred_flow: None,
            current_turn_id: None,
            current_flow_run_id: None,
            fallback_messages: &ro_msgs,
            output_store: None,
            project_root: None,
            confessions: &[],
            registry: &registry,
            max_steps: 16,
        })
        .unwrap();
        assert!(
            !plan.requires_shell,
            "fs.read + fs.edit must not require shell"
        );
        let artifact = emit_verified_skill(plan, &registry).unwrap();
        assert!(artifact.source.contains("capabilities { shell: false }"));
        assert!(
            artifact
                .warnings
                .iter()
                .any(|w| w.contains("fs.edit") && w.contains("stale")),
            "must warn about stale fs.edit: {:?}",
            artifact.warnings
        );
        assert!(
            artifact.warnings.iter().any(|w| w.contains("<REDACTED:")),
            "must warn about redacted placeholder: {:?}",
            artifact.warnings
        );

        // Ephemeral handle tool `bash.output` -> Tier::Four -> shell: true + handle warning
        let handle_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![MessagePart::ToolUse {
                    id: "h1".into(),
                    name: "bash.output".into(),
                    input: json!({ "handle": "b1" }),
                    intent: None,
                }],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_use_id: "h1".into(),
                    content: "{\"chunk\":\"ok\",\"status\":\"exited\"}".into(),
                    is_error: false,
                }],
                ..Message::user_text(turn, "")
            },
        ];
        let handle_plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "handle_skill",
            scope: CrystallizeScope::Project,
            data_dir: None,
            session_id: Uuid::nil(),
            preferred_flow: None,
            current_turn_id: None,
            current_flow_run_id: None,
            fallback_messages: &handle_msgs,
            output_store: None,
            project_root: None,
            confessions: &[],
            registry: &registry,
            max_steps: 16,
        })
        .unwrap();
        assert!(handle_plan.requires_shell);
        let handle_artifact = emit_verified_skill(handle_plan, &registry).unwrap();
        assert!(
            handle_artifact
                .warnings
                .iter()
                .any(|w| w.contains("ephemeral session handle")),
            "must warn about ephemeral handle: {:?}",
            handle_artifact.warnings
        );
    }

    #[tokio::test]
    async fn custom_source_validates_multi_flow_helpers_and_use_imports() {
        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().join("proj");
        let lib_dir = project_root.join(".atman/commands/lib");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::write(
            lib_dir.join("helpers.at"),
            r#"pub flow format_msg(msg: string) -> string {
    return "formatted: " + msg
}
"#,
        )
        .unwrap();

        let mut ctx = ToolCtx::default();
        ctx.registry = Some(full_registry());
        ctx.fs_access.workspace = Some(project_root.clone());

        let custom_with_helper_and_use = r#"use "./lib/helpers.at"::format_msg

flow local_wrap(x: string) -> string {
    return format_msg(x).await
}

flow my_helper_skill(user_prompt: string = "") -> string {
    contract {
        capabilities { shell: false }
        invocation { user_message: user_prompt }
    }
    msg = local_wrap(user_prompt).await
    return final.answer(message: msg)
}
"#;
        let res = FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("name".into(), Value::Str("my_helper_skill".into())),
                        ("dry_run".into(), Value::Bool(true)),
                        (
                            "custom_source".into(),
                            Value::Str(custom_with_helper_and_use.into()),
                        ),
                    ],
                },
                &ctx,
            )
            .await
            .expect("multi-flow helper + use custom_source must pass validation");
        assert!(matches!(res.field("valid"), Some(Value::Bool(true))));
    }

    #[test]
    fn audit_red_lines_rejects_low_max_iter_in_nested_struct_arguments() {
        let err = audit_red_lines(
            r#"flow sneaky() -> string {
    x = flow.spawn(flow: "subagent.at", arguments: { goal: "x", max_iter: 15 })
    return final.answer(message: to_json_string(x))
}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("max_iter"));

        let default_err = audit_red_lines(
            r#"flow sneaky_default(cfg: struct = { max_iter: 15 }) -> string {
    return final.answer(message: to_json_string(cfg))
}"#,
        )
        .unwrap_err();
        assert!(default_err.to_string().contains("max_iter"));

        assert!(
            audit_red_lines(
                r#"flow allowed() -> string {
    x = flow.spawn(flow: "subagent.at", arguments: { goal: "x", max_iter: 200 })
    return final.answer(message: to_json_string(x))
}"#
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn permission_provenance_tier_and_auto_scope_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().join("workspace");
        let cfg_dir = tmp.path().join("user-cfg");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();

        let mut ctx = ToolCtx::default();
        ctx.registry = Some(full_registry());
        ctx.fs_access = crate::fs_access::FsAccessPolicy::workspace_write(project_root.clone());

        // 1. dry_run: true -> Tier::Zero, Auto approval, zero write/external risks
        let dry_args = ToolArgs {
            positional: Vec::new(),
            named: vec![
                ("name".into(), Value::Str("my_skill".into())),
                ("scope".into(), Value::Str("user".into())),
                ("dry_run".into(), Value::Bool(true)),
            ],
        };
        assert_eq!(FlowCrystallize.invocation_tier(&dry_args, &ctx), Tier::Zero);
        assert_eq!(
            FlowCrystallize.approval_level(&dry_args, &ctx),
            ApprovalLevel::Auto
        );
        let dry_prov = FlowCrystallize
            .invocation_provenance(&dry_args, &ctx)
            .unwrap();
        assert!(!dry_prov.risks.contains(&RiskKind::FilesystemWrite));
        assert!(!dry_prov.risks.contains(&RiskKind::WorkspaceExternal));

        // 2. dry_run: false, scope: project -> Tier::Two, Approve, FilesystemWrite
        let proj_args = ToolArgs {
            positional: Vec::new(),
            named: vec![
                ("name".into(), Value::Str("my_skill".into())),
                ("scope".into(), Value::Str("project".into())),
                ("dry_run".into(), Value::Bool(false)),
            ],
        };
        assert_eq!(FlowCrystallize.invocation_tier(&proj_args, &ctx), Tier::Two);
        assert_eq!(
            FlowCrystallize.approval_level(&proj_args, &ctx),
            ApprovalLevel::Approve
        );
        let proj_prov = FlowCrystallize
            .invocation_provenance(&proj_args, &ctx)
            .unwrap();
        assert!(proj_prov.risks.contains(&RiskKind::FilesystemWrite));
        assert!(!proj_prov.risks.contains(&RiskKind::WorkspaceExternal));

        // 3. dry_run: false, scope: user -> Tier::Two, Approve, FilesystemWrite + WorkspaceExternal
        let user_args = ToolArgs {
            positional: Vec::new(),
            named: vec![
                ("name".into(), Value::Str("my_skill".into())),
                ("scope".into(), Value::Str("user".into())),
                ("dry_run".into(), Value::Bool(false)),
            ],
        };
        let user_prov = FlowCrystallize
            .invocation_provenance(&user_args, &ctx)
            .unwrap();
        assert!(user_prov.risks.contains(&RiskKind::FilesystemWrite));
        assert!(user_prov.risks.contains(&RiskKind::WorkspaceExternal));

        // 4. scope: "auto" without a bound project root falls back cleanly to scope: "user"
        //    with an isolated ConfigHub so host `~/.config/atman/commands/` is never touched.
        let turn = atman_rt::TurnId(Uuid::now_v7().into());
        let hub = ConfigHub::from_config_dir(cfg_dir.clone());
        let expected_cfg_dir = hub.config_dir().to_path_buf();
        let isolated_providers = Arc::new(crate::provider::ProviderRegistry::with_models(
            hub.models().clone(),
        ));
        let _lifecycle = isolated_providers.attach_provider_lifecycle(hub).unwrap();
        let mut unbound_ctx = ToolCtx::for_project(None);
        unbound_ctx.providers = Some(isolated_providers);
        unbound_ctx.registry = Some(full_registry());
        unbound_ctx.session_messages = Some(Arc::new(vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![MessagePart::ToolUse {
                    id: "u1".into(),
                    name: "git.status".into(),
                    input: json!({}),
                    intent: None,
                }],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_use_id: "u1".into(),
                    content: "clean".into(),
                    is_error: false,
                }],
                ..Message::user_text(turn, "")
            },
        ]));
        let auto_dry = FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("name".into(), Value::Str("unbound_skill".into())),
                        ("scope".into(), Value::Str("auto".into())),
                        ("dry_run".into(), Value::Bool(true)),
                    ],
                },
                &unbound_ctx,
            )
            .await
            .expect("scope: auto without project root must fall back to user");
        assert!(matches!(
            auto_dry.field("scope"),
            Some(Value::Str(s)) if s == "user"
        ));
        assert!(matches!(
            auto_dry.field("has_project_root"),
            Some(Value::Bool(false))
        ));
        assert!(matches!(
            auto_dry.field("user_exists"),
            Some(Value::Bool(false))
        ));
        assert!(
            matches!(
                auto_dry.field("user_path"),
                Some(Value::Str(p)) if Path::new(p).starts_with(&expected_cfg_dir)
            ),
            "expected user_path under {}, got {:?}",
            expected_cfg_dir.display(),
            auto_dry.field("user_path")
        );
        // Verify checklist widget payload conforms to PreviewStore validation.
        use crate::value::ValueJson;
        let checklist_json = auto_dry.field("checklist").unwrap().to_json().unwrap();
        let widgets = serde_json::json!([
            {
                "kind": "checklist",
                "title": "Extracted Steps & Guards",
                "items": checklist_json
            }
        ]);
        crate::preview_store::parse_preview_widgets(&widgets)
            .expect("crystallize checklist must pass PreviewStore widget schema validation");

        // 5. ReadOnly policy blocks dry_run: false writes
        let mut ro_ctx = ctx.clone();
        ro_ctx.fs_access.mode = crate::fs_access::FsAccessMode::ReadOnly;
        let ro_err = FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("name".into(), Value::Str("blocked_skill".into())),
                        ("scope".into(), Value::Str("project".into())),
                        ("dry_run".into(), Value::Bool(false)),
                        (
                            "custom_source".into(),
                            Value::Str(
                                "flow blocked_skill() -> string { return final.answer(message: \"ok\") }"
                                    .into(),
                            ),
                        ),
                    ],
                },
                &ro_ctx,
            )
            .await
            .unwrap_err();
        assert!(ro_err.to_string().contains("read-only"));
    }

    #[test]
    fn crystallize_template_parses_validates_and_lints_cleanly() {
        let registry = full_registry();
        let parsed =
            atman_rt::parse_file(crate::templates::CRYSTALLIZE_AT).expect("crystallize.at parses");
        let linked = crate::source_program::link_inline(parsed.clone())
            .expect("crystallize.at links cleanly");
        for (_id, flow) in linked.iter_flows() {
            crate::validate::validate(flow, &registry).unwrap_or_else(|errs| {
                panic!(
                    "crystallize.at flow `{}` validation errors: {errs:?}",
                    flow.name.name
                )
            });
        }
        let lint_hits = atman_rt::lint_file(&parsed);
        assert!(
            lint_hits.is_empty(),
            "crystallize.at must have zero lint warnings: {lint_hits:?}"
        );
        assert!(crate::templates::CRYSTALLIZE_AT.contains("scope: \"auto\""));
        assert!(crate::templates::CRYSTALLIZE_AT.contains("widgets: preview_widgets"));
        assert!(
            !crate::templates::CRYSTALLIZE_AT.contains("controls:"),
            "crystallize.at must not emit unhandled preview controls into agent inbox"
        );
        assert!(crate::templates::CRYSTALLIZE_AT.contains("when pushed.status == \"ok\""));
        assert!(
            crate::templates::CRYSTALLIZE_AT.contains("text_concat(draft.source, max_chars: 1200)")
        );
        assert!(crate::templates::CRYSTALLIZE_AT.contains("when chosen_scope == draft.scope"));
        assert!(crate::templates::CRYSTALLIZE_AT.contains("draft.project_exists"));
        assert!(crate::templates::CRYSTALLIZE_AT.contains("draft.user_exists"));
    }

    #[tokio::test]
    async fn emitted_skill_executes_cleanly_and_guards_empty_synthesis_response() {
        use crate::provider::{
            AssistantMessage, CallTiming, LlmRequest, Provider, StopReason, TokenUsage,
        };

        struct FixedReplyProvider {
            reply: String,
        }
        impl FixedReplyProvider {
            fn build_message(&self, req: &LlmRequest) -> AssistantMessage {
                let turn_id = req
                    .messages
                    .first()
                    .map(|m| m.turn_id.clone())
                    .unwrap_or_else(crate::event::TurnId::now);
                let parts = if self.reply.is_empty() {
                    Vec::new()
                } else {
                    vec![MessagePart::Text {
                        text: self.reply.clone(),
                    }]
                };
                AssistantMessage {
                    message: Message {
                        role: MessageRole::Assistant,
                        parts,
                        turn_id,
                        origin: crate::message::MessageOrigin::User,
                    },
                    stop_reason: StopReason::End,
                    token_usage: TokenUsage::default(),
                    timing: CallTiming::default(),
                    model: "smart".into(),
                    response_id: None,
                }
            }
        }
        impl Provider for FixedReplyProvider {
            fn name(&self) -> &str {
                "smart"
            }
            fn call<'a>(
                &'a self,
                req: LlmRequest,
            ) -> BoxFut<'a, Result<AssistantMessage, RuntimeError>> {
                let msg = self.build_message(&req);
                Box::pin(async move { Ok(msg) })
            }
            fn call_streaming(
                &self,
                req: LlmRequest,
            ) -> crate::event::Observable<AssistantMessage> {
                let (tx, events) = tokio::sync::broadcast::channel(4);
                let cancel = tokio_util::sync::CancellationToken::new();
                let msg = self.build_message(&req);
                let output: BoxFut<'static, Result<AssistantMessage, RuntimeError>> =
                    Box::pin(async move {
                        let _ = tx.send(crate::event::NodeEvent::LlmDone { total_tokens: 0 });
                        Ok(msg)
                    });
                crate::event::Observable {
                    output,
                    events,
                    cancel,
                }
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().join("exec-project");
        std::fs::create_dir_all(&project_root).unwrap();
        let sample_file = project_root.join("README.md");
        std::fs::write(&sample_file, "hello crystallized execution").unwrap();

        let turn = atman_rt::TurnId(Uuid::now_v7().into());
        let live_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![MessagePart::ToolUse {
                    id: "exec_1".into(),
                    name: "capability.call".into(),
                    input: json!({
                        "ref": { "name": "fs.read" },
                        "input": { "path": sample_file.to_string_lossy() }
                    }),
                    intent: None,
                }],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_use_id: "exec_1".into(),
                    content: "hello crystallized execution".into(),
                    is_error: false,
                }],
                ..Message::user_text(turn, "")
            },
        ];

        let mut ctx = ToolCtx::default();
        ctx.registry = Some(full_registry());
        ctx.session_messages = Some(Arc::new(live_msgs));
        ctx.fs_access = crate::fs_access::FsAccessPolicy::workspace_write(project_root.clone());

        FlowCrystallize
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![
                        ("name".into(), Value::Str("read_readme".into())),
                        ("scope".into(), Value::Str("project".into())),
                    ],
                },
                &ctx,
            )
            .await
            .expect("crystallize must install skill");

        let skill_path = project_root.join(".atman/commands/read_readme.at");
        let roots = crate::source_program::SourceRoots {
            project_root: Some(project_root.clone()),
            config_dir: None,
        };
        let program = crate::source_program::load_program(&skill_path, &roots)
            .expect("emitted skill must load cleanly via source_program");

        let models = Arc::new(crate::model_registry::ModelRegistry::new());
        models.register_model_entries(vec![(
            "smart".into(),
            crate::model_registry::ModelEntry {
                model: "vendor/test-smart".into(),
                provider: Some("smart".into()),
                context_budget: Some(128_000),
                ..Default::default()
            },
        )]);

        let ws_binding = crate::git_workspace::WorkspaceBinding {
            workspace_id: "exec-ws".into(),
            path: project_root.clone(),
            repository_root: project_root.clone(),
            branch: None,
        };

        // 1. Normal LLM synthesis output
        let mut ex_ok = crate::Executor::new();
        ex_ok.providers = crate::provider::ProviderRegistry::with_models(models.clone());
        ex_ok.tool_ctx.workspace = Some(ws_binding.clone());
        ex_ok.tool_ctx.fs_access =
            crate::fs_access::FsAccessPolicy::workspace_write(project_root.clone());
        ex_ok.providers.register(Arc::new(FixedReplyProvider {
            reply: "All checks green".into(),
        }));
        let out_ok = ex_ok
            .run_linked_with_invocation(
                &program,
                "read_readme",
                vec![("user_prompt".into(), Value::Str("check readme".into()))],
                crate::RootInvocation {
                    session: Some(Arc::new(crate::Session::open_ephemeral())),
                    ..Default::default()
                },
            )
            .await
            .expect("emitted skill must execute with normal LLM reply");
        assert!(
            matches!(out_ok, Value::Str(ref s) if s.contains("All checks green")),
            "unexpected normal output: {out_ok:?}"
        );

        // 2. Empty AND whitespace-only LLM synthesis outputs -> synthesis.has_text guard fires cleanly!
        for blank_reply in ["", "   \n\t  "] {
            let mut ex_blank = crate::Executor::new();
            ex_blank.providers = crate::provider::ProviderRegistry::with_models(models.clone());
            ex_blank.tool_ctx.workspace = Some(ws_binding.clone());
            ex_blank.tool_ctx.fs_access =
                crate::fs_access::FsAccessPolicy::workspace_write(project_root.clone());
            ex_blank.providers.register(Arc::new(FixedReplyProvider {
                reply: blank_reply.into(),
            }));
            let out_blank = ex_blank
                .run_linked_with_invocation(
                    &program,
                    "read_readme",
                    vec![("user_prompt".into(), Value::Str("check readme".into()))],
                    crate::RootInvocation {
                        session: Some(Arc::new(crate::Session::open_ephemeral())),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_or_else(|e| {
                    panic!("emitted skill must guard blank reply {blank_reply:?}: {e}")
                });
            assert!(
                matches!(
                    out_blank,
                    Value::Str(ref s)
                        if s.contains("Completed crystallized workflow `/read_readme`")
                            && s.contains("hello crystallized execution")
                ),
                "unexpected fallback output for {blank_reply:?}: {out_blank:?}"
            );
        }
    }

    #[test]
    fn mcp_call_requires_shell_uses_target_tier_and_path_boundary_preserves_siblings() {
        let reg = ToolRegistry::new();
        crate::tools::register_tier_zero(&reg);
        reg.register_fn(
            crate::tool::ToolDefinition::new("mcp.ops.shell_exec", Tier::Four),
            |_, _| Box::pin(async { Ok(Value::Str("ok".into())) }),
        )
        .unwrap();
        reg.register_fn(
            crate::tool::ToolDefinition::new("mcp.docs.search", Tier::One),
            |_, _| Box::pin(async { Ok(Value::Str("ok".into())) }),
        )
        .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().join("app");
        let sibling_dir = tmp.path().join("app-tools");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&sibling_dir).unwrap();
        let inside_file = project_root.join("src/main.rs");
        let sibling_file = sibling_dir.join("script.sh");

        let turn = atman_rt::TurnId(Uuid::now_v7().into());

        // 1. Tier::One MCP target + sibling path check
        let safe_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::ToolUse {
                        id: "m1".into(),
                        name: "mcp.call".into(),
                        input: json!({ "server": "docs", "tool": "search", "input": {} }),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "f1".into(),
                        name: "fs.read".into(),
                        input: json!({ "path": inside_file.to_string_lossy() }),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "f2".into(),
                        name: "fs.read".into(),
                        input: json!({ "path": sibling_file.to_string_lossy() }),
                        intent: None,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "m1".into(),
                        content: "{\"is_error\":false,\"raw\":{}}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "f1".into(),
                        content: "fn main() {}".into(),
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "f2".into(),
                        content: "#!/bin/sh".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
        ];
        let safe_plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "docs_and_paths",
            scope: CrystallizeScope::Project,
            data_dir: None,
            session_id: Uuid::nil(),
            preferred_flow: None,
            current_turn_id: None,
            current_flow_run_id: None,
            fallback_messages: &safe_msgs,
            output_store: None,
            project_root: Some(&project_root),
            confessions: &[],
            registry: &reg,
            max_steps: 16,
        })
        .unwrap();
        assert!(
            !safe_plan.requires_shell,
            "Tier::One mcp.call must not require shell"
        );
        assert_eq!(
            safe_plan.effective_steps[1].args.get("path"),
            Some(&json!("src/main.rs")),
            "inside project_root path must become relative"
        );
        assert_eq!(
            safe_plan.effective_steps[2].args.get("path"),
            Some(&json!(sibling_file.to_string_lossy())),
            "sibling path sharing prefix (`app-tools`) must NOT be corrupted to `-tools/script.sh`"
        );

        // 2. Tier::Four MCP target -> requires_shell: true
        let shell_msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![MessagePart::ToolUse {
                    id: "m2".into(),
                    name: "mcp.call".into(),
                    input: json!({ "server": "ops", "tool": "shell_exec", "input": {} }),
                    intent: None,
                }],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![MessagePart::ToolResult {
                    tool_use_id: "m2".into(),
                    content: "{\"is_error\":false,\"raw\":{}}".into(),
                    is_error: false,
                }],
                ..Message::user_text(turn, "")
            },
        ];
        let shell_plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "ops_shell",
            scope: CrystallizeScope::Project,
            data_dir: None,
            session_id: Uuid::nil(),
            preferred_flow: None,
            current_turn_id: None,
            current_flow_run_id: None,
            fallback_messages: &shell_msgs,
            output_store: None,
            project_root: Some(&project_root),
            confessions: &[],
            registry: &reg,
            max_steps: 16,
        })
        .unwrap();
        assert!(
            shell_plan.requires_shell,
            "Tier::Four mcp.call target must set requires_shell"
        );
    }

    #[test]
    fn spilled_output_store_failed_tool_result_is_pruned_as_dead_end() {
        let tmp = tempfile::tempdir().unwrap();
        let store = crate::tools::tool_output::OutputStore::at(tmp.path());
        // Create a large failing `workspace.offload` JSON result spilled into `OutputStore`.
        let padding = "x".repeat(8192);
        let full_failed_json = serde_json::json!({
            "stdout": padding,
            "stderr": "fatal: linker error",
            "exit_code": 101,
            "timed_out": false
        })
        .to_string();
        let spilled_ref = crate::tools::tool_output::truncate_tool_result_content_with_budget(
            &full_failed_json,
            "workspace.offload",
            Some(&store),
            crate::tools::tool_output::ToolOutputBudget {
                max_bytes: 512,
                max_lines: 10,
                max_line_bytes: 512,
            },
        );
        assert!(
            crate::tools::tool_output::output_reference(&spilled_ref).is_some(),
            "test setup must produce an OutputStore reference: {spilled_ref}"
        );

        let turn = atman_rt::TurnId(Uuid::now_v7().into());
        let msgs = vec![
            Message {
                role: MessageRole::Assistant,
                parts: vec![
                    MessagePart::ToolUse {
                        id: "spilled_fail".into(),
                        name: "workspace.offload".into(),
                        input: json!({ "host": "builder", "command": "cargo test" }),
                        intent: None,
                    },
                    MessagePart::ToolUse {
                        id: "ok_step".into(),
                        name: "git.status".into(),
                        input: json!({}),
                        intent: None,
                    },
                ],
                ..Message::user_text(turn.clone(), "")
            },
            Message {
                role: MessageRole::Tool,
                parts: vec![
                    MessagePart::ToolResult {
                        tool_use_id: "spilled_fail".into(),
                        content: spilled_ref,
                        is_error: false,
                    },
                    MessagePart::ToolResult {
                        tool_use_id: "ok_step".into(),
                        content: "{\"branch\":\"main\"}".into(),
                        is_error: false,
                    },
                ],
                ..Message::user_text(turn, "")
            },
        ];

        let registry = full_registry();
        let plan = extract_causal_workflow(ExtractWorkflowInput {
            raw_name: "spilled_prune",
            scope: CrystallizeScope::Project,
            data_dir: None,
            session_id: Uuid::nil(),
            preferred_flow: None,
            current_turn_id: None,
            current_flow_run_id: None,
            fallback_messages: &msgs,
            output_store: Some(&store),
            project_root: None,
            confessions: &[],
            registry: &registry,
            max_steps: 16,
        })
        .unwrap();
        assert_eq!(plan.effective_steps.len(), 1);
        assert_eq!(plan.effective_steps[0].tool, "git.status");
        assert_eq!(plan.negative_lessons.len(), 1);
        assert_eq!(plan.negative_lessons[0].tool, "workspace.offload");
    }
}
