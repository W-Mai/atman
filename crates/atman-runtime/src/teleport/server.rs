//! Remote Host execution engine for Compute Teleport (`workspace.teleport_probe` &
//! `workspace.teleport_exec`): content-addressed `blake3` blob cache, isolated ephemeral
//! workspaces, persistent project build caches, disconnect-resilient idempotent receipts,
//! bounded artifact pull-back, and 2-hour TTL cleanup.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use uuid::Uuid;

use super::snapshot::{
    MAX_TELEPORT_WORKSPACE_BYTES, TeleportFileEntry, is_sensitive_teleport_path,
    validate_safe_rel_path,
};

const WORKSPACE_TTL: Duration = Duration::from_secs(2 * 3600);
const RECEIPT_TTL: Duration = Duration::from_secs(24 * 3600);
const MAX_OUTPUT_CAPTURE_BYTES: usize = 512 * 1024;
const MAX_PULL_ARTIFACT_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TIMEOUT_MS: u64 = 3_600_000;

static IN_FLIGHT_EXECS: OnceLock<Mutex<HashMap<Uuid, Arc<Notify>>>> = OnceLock::new();

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TeleportBlobPayload {
    pub blake3: String,
    pub content_b64: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TeleportArtifactPayload {
    pub rel_path: String,
    pub size: u64,
    pub content_b64: String,
}

#[derive(Clone, Debug)]
pub struct TeleportProbeOutcome {
    pub missing_hashes: Vec<String>,
    pub cached_count: usize,
}

#[derive(Clone, Debug)]
pub struct TeleportExecSpec {
    pub request_id: Uuid,
    pub project_slug: String,
    pub reuse_cache_key: Option<String>,
    pub manifest: Vec<TeleportFileEntry>,
    pub blobs: Vec<TeleportBlobPayload>,
    pub command: String,
    pub cwd_rel: Option<String>,
    pub env: BTreeMap<String, String>,
    pub pull_artifacts: Vec<String>,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TeleportExecOutcome {
    pub request_id: Uuid,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub workspace_dir: String,
    pub cache_dir: String,
    pub artifacts: Vec<TeleportArtifactPayload>,
    #[serde(default)]
    pub reused_receipt: bool,
}

fn validate_blake3_hex(hash: &str) -> Result<()> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid blake3 hex digest `{hash}`"
    );
    Ok(())
}

fn sanitize_slug(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "default".into()
    } else {
        trimmed.to_owned()
    }
}

fn teleport_root(data_dir: &Path) -> PathBuf {
    data_dir.join("teleport")
}

fn blob_path(root: &Path, hash: &str) -> PathBuf {
    let prefix = &hash[..2];
    root.join("blobs").join(prefix).join(hash)
}

fn receipt_path(root: &Path, request_id: Uuid) -> PathBuf {
    root.join("receipts").join(format!("{request_id}.json"))
}

fn store_verified_blob(root: &Path, hash: &str, bytes: &[u8]) -> Result<()> {
    let lower_hash = hash.to_ascii_lowercase();
    validate_blake3_hex(&lower_hash)?;
    let actual = blake3::hash(bytes).to_hex().to_string();
    ensure!(
        actual == lower_hash,
        "blob digest mismatch: expected `{lower_hash}`, got `{actual}`"
    );
    let target = blob_path(root, &lower_hash);
    if target.is_file() {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!("tmp.{}", Uuid::now_v7().simple()));
    std::fs::write(&tmp, bytes)?;
    let _ = std::fs::rename(&tmp, &target);
    let _ = std::fs::remove_file(&tmp);
    Ok(())
}

/// Probe which `blake3` digests from `manifest` are missing in `<data_dir>/teleport/blobs/`.
/// Opportunistically seeds matching files from `remote_repo_hint` if that directory exists locally.
pub fn probe_teleport_blobs(
    data_dir: &Path,
    remote_repo_hint: Option<&str>,
    manifest: &[TeleportFileEntry],
) -> Result<TeleportProbeOutcome> {
    let root = teleport_root(data_dir);
    gc_expired_teleport_state(&root);

    let hint_dir = remote_repo_hint
        .map(Path::new)
        .filter(|p| p.is_absolute() && p.is_dir());

    let mut missing = Vec::new();
    let mut seen_missing = HashSet::new();
    let mut cached_count = 0usize;

    for item in manifest {
        let lower_hash = item.blake3.to_ascii_lowercase();
        validate_blake3_hex(&lower_hash)?;
        let rel_clean = validate_safe_rel_path(&item.rel_path)?;

        let cached_file = blob_path(&root, &lower_hash);
        if cached_file.is_file() {
            cached_count += 1;
            continue;
        }
        if let Some(repo) = hint_dir {
            let candidate = repo.join(&rel_clean);
            if let Ok(meta) = std::fs::metadata(&candidate)
                && meta.is_file()
                && meta.len() == item.size
                && let Ok(bytes) = std::fs::read(&candidate)
                && blake3::hash(&bytes).to_hex().as_str() == lower_hash
            {
                let _ = store_verified_blob(&root, &lower_hash, &bytes);
                cached_count += 1;
                continue;
            }
        }
        if seen_missing.insert(lower_hash.clone()) {
            missing.push(lower_hash);
        }
    }

    Ok(TeleportProbeOutcome {
        missing_hashes: missing,
        cached_count,
    })
}

fn read_existing_receipt(root: &Path, request_id: Uuid) -> Option<TeleportExecOutcome> {
    let bytes = std::fs::read(receipt_path(root, request_id)).ok()?;
    let mut outcome: TeleportExecOutcome = serde_json::from_slice(&bytes).ok()?;
    outcome.reused_receipt = true;
    Some(outcome)
}

fn write_receipt(root: &Path, outcome: &TeleportExecOutcome) {
    let path = receipt_path(root, outcome.request_id);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::now_v7().simple()));
    if let Ok(encoded) = serde_json::to_vec_pretty(outcome)
        && std::fs::write(&tmp, encoded).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
    let _ = std::fs::remove_file(&tmp);
}

enum FlightSlot {
    Leader(InFlightLeaderGuard),
    Follower(std::pin::Pin<Box<tokio::sync::futures::OwnedNotified>>),
}

struct InFlightLeaderGuard {
    request_id: Uuid,
    notify: Arc<Notify>,
}

impl Drop for InFlightLeaderGuard {
    fn drop(&mut self) {
        if let Some(map) = IN_FLIGHT_EXECS.get() {
            map.lock().unwrap().remove(&self.request_id);
        }
        self.notify.notify_waiters();
    }
}

fn acquire_flight_slot(request_id: Uuid) -> FlightSlot {
    let map = IN_FLIGHT_EXECS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap();
    if let Some(existing) = guard.get(&request_id) {
        // Register the waiter BEFORE releasing `IN_FLIGHT_EXECS` so `notify_waiters()` on leader
        // drop can never race ahead of `.await` and cause a lost-wakeup hang.
        let mut notified = Box::pin(Arc::clone(existing).notified_owned());
        notified.as_mut().enable();
        return FlightSlot::Follower(notified);
    }
    let notify = Arc::new(Notify::new());
    guard.insert(request_id, Arc::clone(&notify));
    FlightSlot::Leader(InFlightLeaderGuard { request_id, notify })
}

/// Execute a Compute Teleport job inside a detached task so transient HTTP client drops never
/// abort the build, and retries with the same `request_id` join or read the finished receipt.
pub async fn execute_teleport(
    data_dir: PathBuf,
    spec: TeleportExecSpec,
) -> Result<TeleportExecOutcome> {
    ensure!(
        !spec.command.trim().is_empty(),
        "teleport command must not be empty"
    );
    let root = teleport_root(&data_dir);
    if let Some(done) = read_existing_receipt(&root, spec.request_id) {
        return Ok(done);
    }

    match acquire_flight_slot(spec.request_id) {
        FlightSlot::Follower(notified) => {
            notified.await;
            if let Some(done) = read_existing_receipt(&root, spec.request_id) {
                return Ok(done);
            }
            bail!(
                "in-flight teleport job `{}` ended without recording a receipt",
                spec.request_id
            );
        }
        FlightSlot::Leader(leader_guard) => {
            // Double-check disk after acquiring the leader slot in case a previous leader just finished.
            if let Some(done) = read_existing_receipt(&root, spec.request_id) {
                return Ok(done);
            }
            // Spawn detached so cancelling the caller's HTTP request future does NOT cancel the build!
            let handle = tokio::spawn(async move {
                let _leader_guard = leader_guard;
                run_teleport_leader(root, spec).await
            });
            handle
                .await
                .map_err(|e| anyhow::anyhow!("teleport worker panicked: {e}"))?
        }
    }
}

async fn run_teleport_leader(root: PathBuf, spec: TeleportExecSpec) -> Result<TeleportExecOutcome> {
    let root_prep = root.clone();
    let blobs = spec.blobs;
    let manifest = spec.manifest;
    let project_slug = sanitize_slug(&spec.project_slug);
    let cache_key = sanitize_slug(spec.reuse_cache_key.as_deref().unwrap_or(&project_slug));
    let request_id = spec.request_id;
    let cwd_rel = spec.cwd_rel.clone();

    let (workspace_dir, exec_cwd, cache_dir) = tokio::task::spawn_blocking(move || -> Result<_> {
        gc_expired_teleport_state(&root_prep);

        // 1. Validate & store uploaded blobs into content-addressed store.
        let mut uploaded_bytes = 0u64;
        for blob in &blobs {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(blob.content_b64.as_bytes())
                .with_context(|| format!("decode base64 for blob `{}`", blob.blake3))?;
            uploaded_bytes = uploaded_bytes.saturating_add(decoded.len() as u64);
            ensure!(
                uploaded_bytes <= MAX_TELEPORT_WORKSPACE_BYTES,
                "uploaded blob payload exceeds 64 MiB limit"
            );
            store_verified_blob(&root_prep, &blob.blake3, &decoded)?;
        }

        // 2. Materialize clean ephemeral workspace `workspaces/tp_<request_id>`.
        let ws_dir = root_prep
            .join("workspaces")
            .join(format!("tp_{}", request_id.simple()));
        if ws_dir.exists() {
            let _ = std::fs::remove_dir_all(&ws_dir);
        }
        std::fs::create_dir_all(&ws_dir)?;

        let mut total_manifest_bytes = 0u64;
        for entry in &manifest {
            ensure!(
                !is_sensitive_teleport_path(&entry.rel_path),
                "sensitive path `{}` rejected by remote teleport guard",
                entry.rel_path
            );
            let rel = validate_safe_rel_path(&entry.rel_path)?;
            let lower_hash = entry.blake3.to_ascii_lowercase();
            validate_blake3_hex(&lower_hash)?;
            let src_blob = blob_path(&root_prep, &lower_hash);
            ensure!(
                src_blob.is_file(),
                "missing cached blob `{lower_hash}` for `{}`; re-probe required",
                entry.rel_path
            );
            let bytes = std::fs::read(&src_blob)?;
            total_manifest_bytes = total_manifest_bytes.saturating_add(bytes.len() as u64);
            ensure!(
                total_manifest_bytes <= MAX_TELEPORT_WORKSPACE_BYTES,
                "materialized workspace exceeds 64 MiB limit"
            );
            let dst = ws_dir.join(&rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dst, &bytes)?;
            #[cfg(unix)]
            if entry.executable {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&dst)?.permissions();
                perms.set_mode(perms.mode() | 0o755);
                std::fs::set_permissions(&dst, perms)?;
            }
        }

        let exec_cwd = match cwd_rel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(sub) => {
                let rel = validate_safe_rel_path(sub)?;
                let joined = ws_dir.join(rel);
                ensure!(
                    joined.is_dir(),
                    "cwd_rel `{sub}` does not exist in teleported workspace"
                );
                joined
            }
            None => ws_dir.clone(),
        };

        let cache_dir = root_prep.join("caches").join(&cache_key);
        std::fs::create_dir_all(cache_dir.join("cargo-target"))?;
        Ok((ws_dir, exec_cwd, cache_dir))
    })
    .await??;

    // 3. Spawn command using `platform::with_process_creation` with persistent CARGO_TARGET_DIR.
    let timeout = Duration::from_millis(spec.timeout_ms.clamp(500, MAX_TIMEOUT_MS));
    let cargo_target = cache_dir.join("cargo-target");
    let started = Instant::now();

    let mut cmd = build_shell_command(&spec.command);
    cmd.current_dir(&exec_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    if !spec.env.contains_key("CARGO_TARGET_DIR") {
        cmd.env("CARGO_TARGET_DIR", &cargo_target);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }

    let child = crate::platform::with_process_creation(|| cmd.spawn())
        .with_context(|| format!("spawn teleport command `{}`", spec.command))?;
    #[cfg(unix)]
    let child_pid = child.id();

    let mut timed_out = false;
    let (exit_code, stdout, stderr) =
        match tokio::time::timeout(timeout, child.wait_with_output()).await {
            Ok(Ok(output)) => (
                output.status.code(),
                truncate_utf8(&output.stdout, MAX_OUTPUT_CAPTURE_BYTES),
                truncate_utf8(&output.stderr, MAX_OUTPUT_CAPTURE_BYTES),
            ),
            Ok(Err(err)) => bail!("wait for teleport command failed: {err}"),
            Err(_) => {
                timed_out = true;
                #[cfg(unix)]
                if let Some(pid) = child_pid {
                    // Kill the full process group so grandchild builds (`cargo`/`rustc`) don't leak.
                    unsafe {
                        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                    }
                }
                (
                    None,
                    String::new(),
                    format!("Command timed out after {} ms", timeout.as_millis()),
                )
            }
        };
    let duration_ms = started.elapsed().as_millis() as u64;

    // 4. Collect requested pull_artifacts safely inside `workspace_dir`.
    let ws_for_artifacts = workspace_dir.clone();
    let requested_artifacts = spec.pull_artifacts.clone();
    let artifacts = tokio::task::spawn_blocking(move || {
        collect_pull_artifacts(&ws_for_artifacts, &requested_artifacts)
    })
    .await??;

    let outcome = TeleportExecOutcome {
        request_id,
        exit_code,
        timed_out,
        duration_ms,
        stdout,
        stderr,
        workspace_dir: workspace_dir.to_string_lossy().into_owned(),
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        artifacts,
        reused_receipt: false,
    };
    write_receipt(&root, &outcome);
    Ok(outcome)
}

fn collect_pull_artifacts(
    workspace_dir: &Path,
    requested: &[String],
) -> Result<Vec<TeleportArtifactPayload>> {
    let mut out = Vec::new();
    let mut total_bytes = 0u64;
    let canonical_ws = std::fs::canonicalize(workspace_dir)?;

    for raw_rel in requested {
        let trimmed = raw_rel.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rel = validate_safe_rel_path(trimmed)?;
        let candidate = canonical_ws.join(&rel);
        let Ok(canonical_file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        ensure!(
            canonical_file.starts_with(&canonical_ws),
            "artifact `{trimmed}` escapes teleport workspace"
        );
        if !canonical_file.is_file() {
            continue;
        }
        let bytes = std::fs::read(&canonical_file)?;
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        ensure!(
            total_bytes <= MAX_PULL_ARTIFACT_TOTAL_BYTES,
            "pulled artifacts exceed 16 MiB total budget"
        );
        out.push(TeleportArtifactPayload {
            rel_path: rel.to_string_lossy().replace('\\', "/"),
            size: bytes.len() as u64,
            content_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        });
    }
    Ok(out)
}

fn build_shell_command(command: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", command]);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", command]);
        c
    }
}

fn truncate_utf8(bytes: &[u8], limit: usize) -> String {
    if bytes.len() <= limit {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let head = limit / 2;
    let tail = limit - head;
    let omitted = bytes.len() - limit;
    format!(
        "{}\n... [truncated {omitted} bytes] ...\n{}",
        String::from_utf8_lossy(&bytes[..head]),
        String::from_utf8_lossy(&bytes[bytes.len() - tail..]),
    )
}

fn gc_expired_teleport_state(root: &Path) {
    let now = SystemTime::now();
    for (subdir, ttl) in [("workspaces", WORKSPACE_TTL), ("receipts", RECEIPT_TTL)] {
        let Ok(entries) = std::fs::read_dir(root.join(subdir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let expired = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .is_some_and(|age| age >= ttl);
            if expired {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}
