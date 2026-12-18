//! `workspace.offload` tool (Compute Teleport): content-addressed dirty workspace sync to a
//! remote Host's ephemeral workspace, remote build/test execution with persistent cache reuse,
//! disconnect-resilient `request_id` receipt recovery, and safe artifact pull-back.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::Write as _,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use base64::Engine as _;
use uuid::Uuid;

use crate::{
    error::RuntimeError,
    flow_store::access::FlowAction,
    permission::ResourceProvenance,
    remote_host::{RemoteHostClient, connect_authorized, parse_request_id},
    teleport::{
        MAX_PULL_ARTIFACT_TOTAL_BYTES, MAX_TELEPORT_WORKSPACE_BYTES, TeleportArtifactPayload,
        TeleportExecSpec, build_workspace_snapshot, pack_missing_blobs,
    },
    tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult},
    tools::flow_access_gate::provenance_for_remote_host,
    trust::RiskKind,
    value::{Value, ValueJson},
};

const DEFAULT_OFFLOAD_TIMEOUT_MS: u64 = 600_000;
const RETRY_BACKOFF_MS: [u64; 3] = [500, 1_000, 2_000];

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

/// Distinguish transient transport/tunnel failures from remote application or HTTP 4xx errors.
pub(crate) fn is_transport_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    // Remote JSON-RPC errors (`-32xxx`) and HTTP 4xx client errors are never transport drops.
    if msg.contains("error (-32") || msg.contains("returned http 4") {
        return false;
    }
    for cause in err.chain() {
        if let Some(req_err) = cause.downcast_ref::<reqwest::Error>() {
            return req_err.is_connect()
                || req_err.is_timeout()
                || req_err.is_body()
                || req_err.is_request();
        }
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            return matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::NotConnected
            );
        }
    }
    msg.contains("connection refused")
        || msg.contains("connection reset")
        || msg.contains("connection closed")
        || msg.contains("connection aborted")
        || msg.contains("broken pipe")
        || msg.contains("unexpected eof")
        || msg.contains("channel closed")
        || msg.contains("error sending request")
        || msg.contains("error reading a body from connection")
        || msg.contains("timed out")
        || msg.contains("returned http 502")
        || msg.contains("returned http 503")
        || msg.contains("returned http 504")
}

fn ensure_real_dir_component(parent: &Path, name: &OsStr, req_str: &str) -> Result<PathBuf, String> {
    let next = parent.join(name);
    match std::fs::symlink_metadata(&next) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to follow symlink directory `{}` (request_id={req_str})",
                    next.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!(
                    "expected directory at `{}` (request_id={req_str})",
                    next.display()
                ));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&next)
                .map_err(|e| format!("create dir `{}`: {e} (request_id={req_str})", next.display()))?;
        }
        Err(err) => {
            return Err(format!(
                "stat `{}`: {err} (request_id={req_str})",
                next.display()
            ));
        }
    }
    Ok(next)
}

fn write_artifact_no_symlink(dst: &Path, bytes: &[u8], raw_rel: &str, req_str: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(dst) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to overwrite symlink at `{}` (request_id={req_str})",
                    dst.display()
                ));
            }
            if !meta.is_file() {
                return Err(format!(
                    "refusing to overwrite non-file at `{}` (request_id={req_str})",
                    dst.display()
                ));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "stat artifact target `{raw_rel}`: {err} (request_id={req_str})"
            ));
        }
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(dst).map_err(|e| {
        format!(
            "open artifact `{raw_rel}` at `{}`: {e} (request_id={req_str})",
            dst.display()
        )
    })?;
    file.write_all(bytes)
        .map_err(|e| format!("write artifact `{raw_rel}`: {e} (request_id={req_str})"))?;
    Ok(())
}

/// Safely decode and write pulled artifacts into `.atman/teleport-artifacts/<request_id>/`,
/// enforcing write permissions (`FsAccessMode`), symlink rejection + canonical containment,
/// and the 16 MiB total decoded byte cap before touching disk.
pub(crate) async fn materialize_pulled_artifacts(
    ctx: &ToolCtx,
    local_root: &Path,
    request_id: Uuid,
    payloads: Vec<TeleportArtifactPayload>,
) -> Result<Vec<serde_json::Value>, RuntimeError> {
    if payloads.is_empty() {
        return Ok(Vec::new());
    }
    let artifact_base = local_root
        .join(".atman")
        .join("teleport-artifacts")
        .join(request_id.simple().to_string());
    crate::fs_access::authorize_write(ctx, &artifact_base, "workspace.offload", false)
        .await
        .map_err(|err| RuntimeError::ToolFailed(format!("{err} (request_id={request_id})")))?;

    let req_str = request_id.to_string();
    let req_simple = request_id.simple().to_string();
    let local_root = local_root.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<Vec<serde_json::Value>, String> {
        let mut decoded_items: Vec<(String, PathBuf, Vec<u8>)> =
            Vec::with_capacity(payloads.len());
        let mut total_decoded: u64 = 0;

        for art in payloads {
            let rel = crate::teleport::snapshot::validate_safe_rel_path(&art.rel_path)
                .map_err(|e| format!("{e} (request_id={req_str})"))?;
            // Reject obviously oversized base64 strings against remaining budget BEFORE decoding.
            let remaining = MAX_PULL_ARTIFACT_TOTAL_BYTES.saturating_sub(total_decoded);
            let max_b64_len = (remaining as usize / 3 + 2) * 4;
            if art.content_b64.len() > max_b64_len {
                return Err(format!(
                    "pulled artifact `{}` exceeds 16 MiB decoded budget (request_id={req_str})",
                    art.rel_path
                ));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(art.content_b64.as_bytes())
                .map_err(|e| {
                    format!(
                        "decode pulled artifact `{}`: {e} (request_id={req_str})",
                        art.rel_path
                    )
                })?;
            total_decoded = total_decoded.saturating_add(bytes.len() as u64);
            if total_decoded > MAX_PULL_ARTIFACT_TOTAL_BYTES {
                return Err(format!(
                    "pulled artifacts exceed 16 MiB decoded budget (request_id={req_str})"
                ));
            }
            decoded_items.push((art.rel_path, rel, bytes));
        }

        // Reject symlinks along `.atman` -> `teleport-artifacts` -> `<request_id>` before creating
        // or writing anything, and confirm canonical containment under `local_root`.
        let canonical_root = std::fs::canonicalize(&local_root)
            .map_err(|e| format!("resolve local workspace root: {e} (request_id={req_str})"))?;
        let atman_dir = ensure_real_dir_component(&canonical_root, OsStr::new(".atman"), &req_str)?;
        let artifacts_root =
            ensure_real_dir_component(&atman_dir, OsStr::new("teleport-artifacts"), &req_str)?;
        let safe_base =
            ensure_real_dir_component(&artifacts_root, OsStr::new(&req_simple), &req_str)?;
        let canonical_base = std::fs::canonicalize(&safe_base)
            .map_err(|e| format!("resolve artifact dir: {e} (request_id={req_str})"))?;
        if !canonical_base.starts_with(&canonical_root) {
            return Err(format!(
                "artifact directory `{}` escapes workspace root (request_id={req_str})",
                canonical_base.display()
            ));
        }

        let mut saved = Vec::with_capacity(decoded_items.len());
        for (raw_rel, rel, bytes) in decoded_items {
            let components: Vec<&OsStr> = rel
                .components()
                .map(|c| match c {
                    Component::Normal(seg) => Ok(seg),
                    _ => Err(format!(
                        "unsafe artifact path `{raw_rel}` (request_id={req_str})"
                    )),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let Some((file_name, parent_dirs)) = components.split_last() else {
                return Err(format!(
                    "empty artifact path `{raw_rel}` (request_id={req_str})"
                ));
            };

            let mut cur_dir = canonical_base.clone();
            for dir_seg in parent_dirs {
                cur_dir = ensure_real_dir_component(&cur_dir, dir_seg, &req_str)?;
            }
            let canonical_parent = std::fs::canonicalize(&cur_dir)
                .map_err(|e| format!("resolve artifact parent dir: {e} (request_id={req_str})"))?;
            if !canonical_parent.starts_with(&canonical_base) {
                return Err(format!(
                    "artifact parent `{}` escapes artifact root (request_id={req_str})",
                    canonical_parent.display()
                ));
            }

            let dst = canonical_parent.join(file_name);
            write_artifact_no_symlink(&dst, &bytes, &raw_rel, &req_str)?;
            saved.push(serde_json::json!({
                "rel_path": raw_rel,
                "local_path": dst.to_string_lossy(),
                "size": bytes.len(),
            }));
        }
        Ok(saved)
    })
    .await
    .map_err(|e| {
        RuntimeError::ToolFailed(format!(
            "workspace.offload: artifact writer panicked: {e} (request_id={request_id})"
        ))
    })?
    .map_err(|msg| RuntimeError::ToolFailed(format!("workspace.offload: {msg}")))
}

impl Tool for WorkspaceOffload {
    fn name(&self) -> &str {
        "workspace.offload"
    }

    fn tier(&self) -> Tier {
        Tier::Four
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
                    "description": "Optional workspace-relative artifact file paths or globs (including `target/...` from CARGO_TARGET_DIR) to pull back into `.atman/teleport-artifacts/<request_id>/`."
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
        let mut prov = if let Some(host) = optional_str(args, "host") {
            let cmd = optional_str(args, "command").unwrap_or_default();
            provenance_for_remote_host(
                ctx,
                &host,
                Some(format!("Offload workspace command to {host}: {cmd}")),
                ctx.project()
                    .map(|p| p.root().to_string_lossy().into_owned()),
                &[FlowAction::Send],
            )?
        } else {
            ResourceProvenance::for_ctx(ctx)
        };
        if prov.workspace_root.is_none() {
            let base = ResourceProvenance::for_ctx(ctx);
            prov.workspace_id = base.workspace_id;
            prov.workspace_root = base.workspace_root;
            prov.repository_root = base.repository_root;
        }
        Ok(prov.with_risk(RiskKind::ProcessSpawn))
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
            let failed_req = |msg: String| {
                RuntimeError::ToolFailed(format!(
                    "workspace.offload (request_id={request_id}): {msg}"
                ))
            };
            let timeout_ms = match args.named("timeout_ms") {
                None => DEFAULT_OFFLOAD_TIMEOUT_MS,
                Some(Value::Int(ms)) if *ms >= 500 && *ms <= 3_600_000 => *ms as u64,
                _ => {
                    return Err(failed_req(
                        "`timeout_ms` must be an integer in 500..=3600000".into(),
                    ));
                }
            };

            let mut env = BTreeMap::new();
            if let Some(val) = args.named("env") {
                let json = val
                    .to_json()
                    .map_err(|e| failed_req(format!("invalid `env`: {e}")))?;
                let obj = json
                    .as_object()
                    .ok_or_else(|| failed_req("`env` must be a string-valued object".into()))?;
                for (k, v) in obj {
                    let s = v
                        .as_str()
                        .ok_or_else(|| failed_req(format!("`env.{k}` must be a string")))?;
                    env.insert(k.clone(), s.to_owned());
                }
            }

            let mut pull_artifacts = Vec::new();
            if let Some(Value::List(items)) = args.named("pull_artifacts") {
                for item in items {
                    let Value::Str(s) = item else {
                        return Err(failed_req("`pull_artifacts` items must be strings".into()));
                    };
                    if !s.trim().is_empty() {
                        pull_artifacts.push(s.trim().to_owned());
                    }
                }
            }

            let local_root = resolve_local_workspace(ctx)?;
            if !pull_artifacts.is_empty() {
                let artifact_base = local_root
                    .join(".atman")
                    .join("teleport-artifacts")
                    .join(request_id.simple().to_string());
                crate::fs_access::authorize_write(ctx, &artifact_base, self.name(), false)
                    .await
                    .map_err(|err| failed_req(err.to_string()))?;
            }

            let (entry, remote) =
                connect_authorized(ctx, &host, &[FlowAction::Send], "workspace.offload").await?;

            // 1. Build content-addressed workspace snapshot on a blocking thread.
            let root_for_snap = local_root.clone();
            let snapshot = tokio::task::spawn_blocking(move || {
                build_workspace_snapshot(&root_for_snap, MAX_TELEPORT_WORKSPACE_BYTES)
            })
            .await
            .map_err(|e| failed_req(e.to_string()))?
            .map_err(|e| failed_req(format!("{e:#}")))?;

            // 2. Probe remote content-addressed blob cache so we only upload missing/changed files!
            let missing_hashes = remote
                .teleport_probe(
                    &snapshot.project_slug,
                    remote_repo_hint.as_deref(),
                    &snapshot.manifest,
                )
                .await
                .map_err(|e| failed_req(format!("{e:#}")))?;

            let uploaded_file_count = missing_hashes.len();
            let total_file_count = snapshot.manifest.len();
            let excluded_sensitive = snapshot.excluded_sensitive_paths.clone();
            let project_slug = snapshot.project_slug.clone();
            let manifest = snapshot.manifest.clone();

            let blobs =
                tokio::task::spawn_blocking(move || pack_missing_blobs(&snapshot, &missing_hashes))
                    .await
                    .map_err(|e| failed_req(e.to_string()))?
                    .map_err(|e| failed_req(format!("{e:#}")))?;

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

            // 3. Execute on remote Host; on transport drop after upload, retry with bounded
            // backoff sending empty `blobs: []` so we join the in-flight job or read its receipt
            // without re-uploading workspace blobs. If the initial request never reached the
            // server (`missing cached blob`), fall back once with full blobs.
            let outcome = match remote.teleport_exec_with_blobs(&spec, true).await {
                Ok(res) => res,
                Err(first_err) => {
                    if !is_transport_error(&first_err) {
                        return Err(failed_req(format!("{first_err:#}")));
                    }
                    let mut last_err = first_err;
                    let mut retried_with_full_blobs = spec.blobs.is_empty();
                    let mut recovered = None;

                    for backoff_ms in RETRY_BACKOFF_MS {
                        remote.invalidate_tunnel();
                        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        let reconnected = match RemoteHostClient::connect(&entry).await {
                            Ok(client) => client,
                            Err(err) => {
                                last_err = err;
                                continue;
                            }
                        };
                        match reconnected.teleport_exec_with_blobs(&spec, false).await {
                            Ok(res) => {
                                recovered = Some(res);
                                break;
                            }
                            Err(retry_err) => {
                                let retry_msg = format!("{retry_err:#}");
                                if !retried_with_full_blobs
                                    && retry_msg.contains("missing cached blob")
                                {
                                    retried_with_full_blobs = true;
                                    match reconnected.teleport_exec_with_blobs(&spec, true).await {
                                        Ok(res) => {
                                            recovered = Some(res);
                                            break;
                                        }
                                        Err(full_err) => {
                                            if !is_transport_error(&full_err) {
                                                return Err(failed_req(format!("{full_err:#}")));
                                            }
                                            last_err = full_err;
                                            continue;
                                        }
                                    }
                                }
                                if !is_transport_error(&retry_err) {
                                    return Err(failed_req(retry_msg));
                                }
                                last_err = retry_err;
                            }
                        }
                    }

                    match recovered {
                        Some(res) => res,
                        None => return Err(failed_req(format!("{last_err:#}"))),
                    }
                }
            };

            // 4. Materialize any pulled artifacts safely under `.atman/teleport-artifacts/<request_id>/`
            // so local source files are NEVER overwritten implicitly.
            let saved_artifacts =
                materialize_pulled_artifacts(ctx, &local_root, request_id, outcome.artifacts)
                    .await?;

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
                "artifact_warnings": outcome.artifact_warnings,
                "reused_receipt": outcome.reused_receipt,
            })))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_access::{FsAccessMode, FsAccessPolicy};

    #[test]
    fn transport_error_classifier_excludes_app_and_http_4xx_errors() {
        // App errors mentioning "connect" must NOT be misclassified as transport errors!
        assert!(!is_transport_error(&anyhow::anyhow!(
            "remote `gpu-box` `workspace.teleport_exec` error (-32000): failed to connect to database"
        )));
        assert!(!is_transport_error(&anyhow::anyhow!(
            "remote host `gpu-box` returned HTTP 400 for `workspace.teleport_exec`: bad connect param"
        )));
        assert!(!is_transport_error(&anyhow::anyhow!(
            "remote `gpu-box` `workspace.teleport_exec` error (-32000): missing cached blob abc; re-probe required"
        )));

        // Genuine transport / IO errors must be classified as transport errors.
        let io_reset = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "peer reset",
        ));
        assert!(is_transport_error(&io_reset));
        let io_eof = anyhow::Error::new(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "eof",
        ));
        assert!(is_transport_error(&io_eof));
        assert!(is_transport_error(&anyhow::anyhow!(
            "RPC `workspace.teleport_exec` to remote host `gpu-box` failed: error sending request for url"
        )));
        assert!(is_transport_error(&anyhow::anyhow!(
            "remote host `gpu-box` returned HTTP 502 for `workspace.teleport_exec`: bad gateway"
        )));
    }

    #[test]
    fn workspace_offload_requires_tier_four_and_process_spawn_risk() {
        let tool = WorkspaceOffload;
        assert_eq!(tool.tier(), Tier::Four);

        let ctx = ToolCtx::default();
        let args = ToolArgs {
            positional: vec![],
            named: [
                ("host".into(), Value::Str("gpu-box".into())),
                ("command".into(), Value::Str("cargo test".into())),
            ]
            .into(),
        };
        let prov = tool.invocation_provenance(&args, &ctx).unwrap();
        assert!(
            prov.risks.contains(&RiskKind::CrossHost),
            "must include CrossHost risk: {:?}",
            prov.risks
        );
        assert!(
            prov.risks.contains(&RiskKind::ProcessSpawn),
            "must include ProcessSpawn risk: {:?}",
            prov.risks
        );
    }

    #[tokio::test]
    async fn workspace_offload_respects_shell_false_and_process_spawn_deny() {
        use std::sync::Arc;
        use crate::{
            approval::{ApprovalOutcome, request_approval},
            flow_authority::EffectiveAuthority,
            permission::PermissionBroker,
            tools::agent_ctrl::FlowRegistry,
            trust::{PolicyAction, RiskPolicyConfig, RiskPolicyOverrides, TrustConfig, TrustMode},
        };

        let deny_spawn = TrustConfig {
            mode: TrustMode::Eager,
            risks: RiskPolicyConfig {
                eager: RiskPolicyOverrides {
                    process_spawn: Some(PolicyAction::Deny),
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        let flows = Arc::new(FlowRegistry::new());
        let run_id = crate::event::FlowRunId::now();
        let identity = flows
            .register_root(
                "tp-perm-test".into(),
                run_id.clone(),
                EffectiveAuthority::root(&deny_spawn, true, None),
            )
            .unwrap();
        let broker = PermissionBroker::shared(Arc::clone(&flows));
        let _guard = broker.register_client();
        let mut ctx = ToolCtx::default();
        ctx.session_id = Some(identity.session_id.clone());
        ctx.flow_run_id = Some(run_id);
        ctx.flow_identity = Some(identity);
        ctx.flow_registry = Some(flows);
        ctx.permission_broker = Some(broker);
        ctx.trust = Some(deny_spawn);

        let args = ToolArgs {
            positional: vec![],
            named: [
                ("host".into(), Value::Str("gpu-box".into())),
                ("command".into(), Value::Str("cargo test".into())),
            ]
            .into(),
        };
        let outcome = request_approval(
            &ctx,
            "call_tp_deny",
            WorkspaceOffload.name(),
            &args,
            WorkspaceOffload.approval_level(&args, &ctx),
            Some(&WorkspaceOffload),
        )
        .await;
        assert!(
            matches!(outcome, ApprovalOutcome::Deny { .. }),
            "risks.eager.process_spawn = Deny must deny workspace.offload immediately"
        );

        // Also verify `capabilities { shell: false }` rejects Tier::Four workspace.offload in broker!
        let allow_trust = TrustConfig {
            mode: TrustMode::Eager,
            escalation: crate::trust::EscalationPolicy::Allow,
            ..Default::default()
        };
        let flows2 = Arc::new(FlowRegistry::new());
        let run_id2 = crate::event::FlowRunId::now();
        let identity2 = flows2
            .register_root(
                "tp-noshell-test".into(),
                run_id2.clone(),
                EffectiveAuthority::root(&allow_trust, false, None),
            )
            .unwrap();
        let broker2 = PermissionBroker::shared(Arc::clone(&flows2));
        let _guard2 = broker2.register_client();
        let mut ctx2 = ToolCtx::default();
        ctx2.session_id = Some(identity2.session_id.clone());
        ctx2.flow_run_id = Some(run_id2);
        ctx2.flow_identity = Some(identity2);
        ctx2.flow_registry = Some(flows2);
        ctx2.permission_broker = Some(broker2);
        ctx2.trust = Some(allow_trust);

        let outcome2 = request_approval(
            &ctx2,
            "call_tp_noshell",
            WorkspaceOffload.name(),
            &args,
            WorkspaceOffload.approval_level(&args, &ctx2),
            Some(&WorkspaceOffload),
        )
        .await;
        assert!(
            matches!(outcome2, ApprovalOutcome::Deny { .. }),
            "shell: false authority must deny Tier::Four workspace.offload"
        );
    }

    #[tokio::test]
    async fn materialize_pulled_artifacts_enforces_readonly_and_16mib_budget() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let req_id = Uuid::now_v7();
        let small = TeleportArtifactPayload {
            rel_path: "dist/report.json".into(),
            size: 11,
            content_b64: base64::engine::general_purpose::STANDARD.encode(b"{\"ok\":true}"),
        };

        // 1. ReadOnly fs_access blocks writing artifacts!
        let mut ro_ctx = ToolCtx::default();
        ro_ctx.fs_access = FsAccessPolicy {
            mode: FsAccessMode::ReadOnly,
            workspace: Some(root.clone()),
        };
        let ro_err = materialize_pulled_artifacts(&ro_ctx, &root, req_id, vec![small.clone()])
            .await
            .unwrap_err();
        assert!(
            ro_err.to_string().contains("read-only")
                && ro_err.to_string().contains(&req_id.to_string()),
            "expected read-only error with request_id, got {ro_err}"
        );
        assert!(
            !root.join(".atman/teleport-artifacts").exists(),
            "must not create artifact dir in read-only mode"
        );

        // 2. Decoded payload > 16 MiB is rejected before writing!
        let mut rw_ctx = ToolCtx::default();
        rw_ctx.fs_access = FsAccessPolicy::workspace_write(root.clone());
        let nine_mib = vec![b'x'; 9 * 1024 * 1024];
        let b64 = base64::engine::general_purpose::STANDARD.encode(&nine_mib);
        let over_budget = vec![
            TeleportArtifactPayload {
                rel_path: "a.bin".into(),
                size: nine_mib.len() as u64,
                content_b64: b64.clone(),
            },
            TeleportArtifactPayload {
                rel_path: "b.bin".into(),
                size: nine_mib.len() as u64,
                content_b64: b64,
            },
        ];
        let budget_err = materialize_pulled_artifacts(&rw_ctx, &root, req_id, over_budget)
            .await
            .unwrap_err();
        assert!(
            budget_err.to_string().contains("16 MiB"),
            "expected 16 MiB budget error, got {budget_err}"
        );
        assert!(
            !root.join(".atman/teleport-artifacts").exists(),
            "must not partially write files when decoded total exceeds 16 MiB"
        );

        // 3. Valid payload materializes cleanly under `.atman/teleport-artifacts/<request_id>/`.
        let saved = materialize_pulled_artifacts(&rw_ctx, &root, req_id, vec![small])
            .await
            .unwrap();
        assert_eq!(saved.len(), 1);
        let local_path = saved[0]["local_path"].as_str().unwrap();
        assert_eq!(std::fs::read_to_string(local_path).unwrap(), "{\"ok\":true}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn materialize_pulled_artifacts_rejects_symlink_dirs_and_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        let root_a = dir.path().join("ws_a");
        let root_b = dir.path().join("ws_b");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(root_a.join(".atman")).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();

        let victim = outside.join("victim.txt");
        std::fs::write(&victim, "untouched").unwrap();

        let payload = TeleportArtifactPayload {
            rel_path: "dist/report.json".into(),
            size: 11,
            content_b64: base64::engine::general_purpose::STANDARD.encode(b"{\"ok\":true}"),
        };

        // Case 1: `.atman/teleport-artifacts` itself is a symlink to an outside directory.
        std::os::unix::fs::symlink(&outside, root_a.join(".atman/teleport-artifacts")).unwrap();
        let mut ctx_a = ToolCtx::default();
        ctx_a.fs_access = FsAccessPolicy::workspace_write(root_a.clone());
        let req_a = Uuid::now_v7();
        let err_a = materialize_pulled_artifacts(&ctx_a, &root_a, req_a, vec![payload.clone()])
            .await
            .unwrap_err();
        assert!(
            err_a.to_string().contains("symlink"),
            "expected symlink dir rejection, got {err_a}"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");

        // Case 2: pre-existing symlink at target artifact path (e.g. before retry with same request_id).
        let req_b = Uuid::now_v7();
        let dist_dir = root_b
            .join(".atman/teleport-artifacts")
            .join(req_b.simple().to_string())
            .join("dist");
        std::fs::create_dir_all(&dist_dir).unwrap();
        std::os::unix::fs::symlink(&victim, dist_dir.join("report.json")).unwrap();
        let mut ctx_b = ToolCtx::default();
        ctx_b.fs_access = FsAccessPolicy::workspace_write(root_b.clone());
        let err_b = materialize_pulled_artifacts(&ctx_b, &root_b, req_b, vec![payload])
            .await
            .unwrap_err();
        assert!(
            err_b.to_string().contains("symlink"),
            "expected target symlink rejection, got {err_b}"
        );
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "untouched",
            "symlink target must never be overwritten"
        );
    }
}
