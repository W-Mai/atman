//! `workspace.offload` tool (Compute Teleport): content-addressed dirty workspace sync to a
//! remote Host's ephemeral workspace, remote build/test execution with persistent cache reuse,
//! disconnect-resilient `request_id` receipt recovery, and safe artifact pull-back.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use base64::Engine as _;

use crate::{
    error::RuntimeError,
    flow_store::access::FlowAction,
    permission::ResourceProvenance,
    remote_host::{RemoteHostClient, connect_authorized, parse_request_id},
    teleport::{
        MAX_TELEPORT_WORKSPACE_BYTES, TeleportExecSpec, build_workspace_snapshot,
        pack_missing_blobs,
    },
    tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult},
    tools::flow_access_gate::provenance_for_remote_host,
    value::{Value, ValueJson},
};

const DEFAULT_OFFLOAD_TIMEOUT_MS: u64 = 600_000;

pub struct WorkspaceOffload;

fn optional_str(args: &ToolArgs, key: &str) -> Option<String> {
    match args.named(key) {
        Some(Value::Str(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    }
}

fn resolve_local_workspace(ctx: &ToolCtx) -> Result<PathBuf, RuntimeError> {
    if let Some(project) = ctx.project() {
        return Ok(project.root().to_path_buf());
    }
    if let Some(ws) = &ctx.fs_access.workspace {
        return Ok(ws.clone());
    }
    std::env::current_dir()
        .map_err(|e| RuntimeError::ToolFailed(format!("workspace.offload: resolve cwd: {e}")))
}

impl Tool for WorkspaceOffload {
    fn name(&self) -> &str {
        "workspace.offload"
    }

    fn tier(&self) -> Tier {
        Tier::Two
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Sync the current local dirty workspace (respecting .gitignore and excluding secrets \
             like .env/.local/keys) to an isolated ephemeral workspace on a configured remote Host, \
             execute a build/test/GPU command using a persistent remote build cache, and bring back \
             stdout/stderr, exit_code, and optional artifacts without dirtying local Git history.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "host": {
                    "type": "string",
                    "description": "Target remote Host alias from hosts.toml."
                },
                "command": {
                    "type": "string",
                    "description": "Shell command to execute inside the mirrored remote workspace."
                },
                "cwd_rel": {
                    "type": "string",
                    "description": "Optional workspace-relative subdirectory for execution."
                },
                "env": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "Explicit non-secret environment variables to set remotely (never forwards host OS env)."
                },
                "pull_artifacts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional workspace-relative artifact file paths to pull back into `.atman/teleport-artifacts/<request_id>/`."
                },
                "reuse_cache_key": {
                    "type": "string",
                    "description": "Optional persistent remote build cache key (defaults to the project slug)."
                },
                "remote_repo_hint": {
                    "type": "string",
                    "description": "Optional absolute path on the remote Host to seed existing unchanged blobs from."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 500,
                    "maximum": 3600000,
                    "default": 600000
                },
                "request_id": {
                    "type": "string",
                    "description": "Optional stable UUID for disconnect-resilient idempotent execution."
                }
            },
            "required": ["host", "command"]
        })
    }

    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        _ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let host = optional_str(args, "host")?;
            let command = optional_str(args, "command")?;
            Some(format!("[{host}] {command}"))
        })
    }

    fn invocation_provenance(
        &self,
        args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<ResourceProvenance, RuntimeError> {
        let Some(host) = optional_str(args, "host") else {
            return Ok(ResourceProvenance::none());
        };
        let cmd = optional_str(args, "command").unwrap_or_default();
        provenance_for_remote_host(
            ctx,
            &host,
            Some(format!("Offload workspace command to {host}: {cmd}")),
            ctx.project()
                .map(|p| p.root().to_string_lossy().into_owned()),
            &[FlowAction::Send],
        )
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let failed =
                |msg: String| RuntimeError::ToolFailed(format!("workspace.offload: {msg}"));
            let host = optional_str(&args, "host")
                .ok_or_else(|| failed("missing required `host`".into()))?;
            if host.eq_ignore_ascii_case("local") {
                return Err(failed(
                    "`host` must be a configured remote Host alias (use bash.spawn for local commands)"
                        .into(),
                ));
            }
            let command = optional_str(&args, "command")
                .ok_or_else(|| failed("missing required `command`".into()))?;
            let cwd_rel = optional_str(&args, "cwd_rel");
            let reuse_cache_key = optional_str(&args, "reuse_cache_key");
            let remote_repo_hint = optional_str(&args, "remote_repo_hint");
            let request_id = parse_request_id(&args, "workspace.offload")?;
            let timeout_ms = match args.named("timeout_ms") {
                None => DEFAULT_OFFLOAD_TIMEOUT_MS,
                Some(Value::Int(ms)) if *ms >= 500 && *ms <= 3_600_000 => *ms as u64,
                _ => {
                    return Err(failed(
                        "`timeout_ms` must be an integer in 500..=3600000".into(),
                    ));
                }
            };

            let mut env = BTreeMap::new();
            if let Some(val) = args.named("env") {
                let json = val
                    .to_json()
                    .map_err(|e| failed(format!("invalid `env`: {e}")))?;
                let obj = json
                    .as_object()
                    .ok_or_else(|| failed("`env` must be a string-valued object".into()))?;
                for (k, v) in obj {
                    let s = v
                        .as_str()
                        .ok_or_else(|| failed(format!("`env.{k}` must be a string")))?;
                    env.insert(k.clone(), s.to_owned());
                }
            }

            let mut pull_artifacts = Vec::new();
            if let Some(Value::List(items)) = args.named("pull_artifacts") {
                for item in items {
                    let Value::Str(s) = item else {
                        return Err(failed("`pull_artifacts` items must be strings".into()));
                    };
                    if !s.trim().is_empty() {
                        pull_artifacts.push(s.trim().to_owned());
                    }
                }
            }

            let local_root = resolve_local_workspace(ctx)?;
            let (entry, remote) =
                connect_authorized(ctx, &host, &[FlowAction::Send], "workspace.offload").await?;

            // 1. Build content-addressed workspace snapshot on a blocking thread.
            let root_for_snap = local_root.clone();
            let snapshot = tokio::task::spawn_blocking(move || {
                build_workspace_snapshot(&root_for_snap, MAX_TELEPORT_WORKSPACE_BYTES)
            })
            .await
            .map_err(|e| failed(e.to_string()))?
            .map_err(|e| failed(format!("{e:#}")))?;

            // 2. Probe remote content-addressed blob cache so we only upload missing/changed files!
            let missing_hashes = remote
                .teleport_probe(
                    &snapshot.project_slug,
                    remote_repo_hint.as_deref(),
                    &snapshot.manifest,
                )
                .await
                .map_err(|e| failed(format!("{e:#}")))?;

            let uploaded_file_count = missing_hashes.len();
            let total_file_count = snapshot.manifest.len();
            let excluded_sensitive = snapshot.excluded_sensitive_paths.clone();
            let project_slug = snapshot.project_slug.clone();
            let manifest = snapshot.manifest.clone();

            let blobs =
                tokio::task::spawn_blocking(move || pack_missing_blobs(&snapshot, &missing_hashes))
                    .await
                    .map_err(|e| failed(e.to_string()))?
                    .map_err(|e| failed(format!("{e:#}")))?;

            let spec = TeleportExecSpec {
                request_id,
                project_slug,
                reuse_cache_key,
                manifest,
                blobs,
                command,
                cwd_rel,
                env,
                pull_artifacts,
                timeout_ms,
            };

            // 3. Execute on remote Host; only invalidate a potentially dead SSH tunnel and retry on
            // transport/connection drops (not HTTP 4xx or JSON-RPC application/validation errors!).
            let outcome = match remote.teleport_exec(&spec).await {
                Ok(res) => res,
                Err(first_err) => {
                    let msg = format!("{first_err:#}").to_ascii_lowercase();
                    let is_transport = msg.contains("connect")
                        || msg.contains("broken pipe")
                        || msg.contains("connection reset")
                        || msg.contains("unexpected eof")
                        || msg.contains("channel closed")
                        || msg.contains("error sending request")
                        || msg.contains("timed out");
                    if !is_transport {
                        return Err(failed(format!("{first_err:#}")));
                    }
                    remote.invalidate_tunnel();
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    match RemoteHostClient::connect(&entry).await {
                        Ok(reconnected) => reconnected
                            .teleport_exec(&spec)
                            .await
                            .map_err(|e| failed(format!("{e:#}")))?,
                        Err(_) => return Err(failed(format!("{first_err:#}"))),
                    }
                }
            };

            // 4. Materialize any pulled artifacts safely under `.atman/teleport-artifacts/<request_id>/`
            // so local source files are NEVER overwritten implicitly.
            let mut saved_artifacts = Vec::new();
            if !outcome.artifacts.is_empty() {
                let artifact_base = local_root
                    .join(".atman")
                    .join("teleport-artifacts")
                    .join(request_id.simple().to_string());
                let payloads = outcome.artifacts;
                saved_artifacts = tokio::task::spawn_blocking(move || -> Result<Vec<_>, String> {
                    std::fs::create_dir_all(&artifact_base).map_err(|e| e.to_string())?;
                    let mut saved = Vec::with_capacity(payloads.len());
                    for art in payloads {
                        let rel = crate::teleport::snapshot::validate_safe_rel_path(&art.rel_path)
                            .map_err(|e| e.to_string())?;
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(art.content_b64.as_bytes())
                            .map_err(|e| e.to_string())?;
                        let dst = artifact_base.join(&rel);
                        if let Some(parent) = dst.parent() {
                            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                        }
                        std::fs::write(&dst, &bytes).map_err(|e| e.to_string())?;
                        saved.push(serde_json::json!({
                            "rel_path": art.rel_path,
                            "local_path": dst.to_string_lossy(),
                            "size": bytes.len(),
                        }));
                    }
                    Ok(saved)
                })
                .await
                .map_err(|e| failed(e.to_string()))?
                .map_err(failed)?;
            }

            Ok(Value::from_json(serde_json::json!({
                "host": host,
                "request_id": outcome.request_id.to_string(),
                "exit_code": outcome.exit_code,
                "timed_out": outcome.timed_out,
                "duration_ms": outcome.duration_ms,
                "stdout": outcome.stdout,
                "stderr": outcome.stderr,
                "remote_workspace": outcome.workspace_dir,
                "remote_cache": outcome.cache_dir,
                "synced_files_total": total_file_count,
                "uploaded_delta_blobs": uploaded_file_count,
                "excluded_sensitive_paths": excluded_sensitive,
                "pulled_artifacts": saved_artifacts,
                "reused_receipt": outcome.reused_receipt,
            })))
        })
    }
}
