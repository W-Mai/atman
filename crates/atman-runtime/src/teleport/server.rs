//! Remote Host execution engine for Compute Teleport (`workspace.teleport_probe` &
//! `workspace.teleport_exec`): content-addressed `blake3` blob cache, isolated ephemeral
//! workspaces, persistent project build caches, disconnect-resilient idempotent receipts,
//! bounded artifact pull-back, and bounded disk GC.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::Read as _,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use command_group::AsyncCommandGroup;
use serde::{Deserialize, Serialize};
use tokio::{io::AsyncReadExt as _, sync::watch};
use uuid::Uuid;

use super::snapshot::{
    MAX_TELEPORT_WORKSPACE_BYTES, TeleportFileEntry, is_sensitive_teleport_path,
    validate_safe_rel_path,
};
use crate::flow_runtime::host::HostOperationToken;

const WORKSPACE_TTL: Duration = Duration::from_secs(2 * 3600);
const RECEIPT_TTL: Duration = Duration::from_secs(24 * 3600);
const BLOB_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
const MAX_BLOB_STORE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(14 * 24 * 3600);
const BLOB_TOUCH_INTERVAL: Duration = Duration::from_secs(3600);
const PROBE_PIN_TTL: Duration = Duration::from_secs(10 * 60);
const GC_COOLDOWN_SECS: u64 = 60;
const MAX_OUTPUT_CAPTURE_BYTES: usize = 512 * 1024;
pub const MAX_PULL_ARTIFACT_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TIMEOUT_MS: u64 = 3_600_000;
const IO_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
const CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(2);

type InFlightOutcome = Option<std::result::Result<TeleportExecOutcome, String>>;

struct InFlightEntry {
    cache_key: String,
    blob_hashes: HashSet<String>,
    rx: watch::Receiver<InFlightOutcome>,
}

static IN_FLIGHT_EXECS: OnceLock<Mutex<HashMap<Uuid, InFlightEntry>>> = OnceLock::new();
static PROBED_BLOB_PINS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
static LAST_GC_EPOCH_SECS: AtomicU64 = AtomicU64::new(0);

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn pin_probed_blob(hash: &str) {
    let map = PROBED_BLOB_PINS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = lock_unpoisoned(map);
    guard.insert(hash.to_ascii_lowercase(), Instant::now());
}

fn active_probed_pins() -> HashSet<String> {
    let Some(map) = PROBED_BLOB_PINS.get() else {
        return HashSet::new();
    };
    let now = Instant::now();
    let mut guard = lock_unpoisoned(map);
    guard.retain(|_, pinned_at| now.saturating_duration_since(*pinned_at) < PROBE_PIN_TTL);
    guard.keys().cloned().collect()
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifact_warnings: Vec<String>,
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

fn resolve_cache_key(project_slug: &str, reuse_cache_key: Option<&str>) -> String {
    let slug = sanitize_slug(project_slug);
    sanitize_slug(reuse_cache_key.unwrap_or(&slug))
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

fn touch_blob_mtime_if_stale(path: &Path) {
    let now = SystemTime::now();
    let stale = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|mtime| now.duration_since(mtime).ok())
        .is_some_and(|age| age >= BLOB_TOUCH_INTERVAL);
    if stale && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(now);
    }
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
        touch_blob_mtime_if_stale(&target);
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!("tmp.{}", Uuid::now_v7().simple()));
    if let Err(err) = std::fs::write(&tmp, bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        if !target.is_file() {
            return Err(err.into());
        }
    }
    Ok(())
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    let limit = max_bytes.saturating_add(1);
    file.take(limit).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Ok(None);
    }
    Ok(Some(buf))
}

fn slash_rel_path(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Probe which `blake3` digests from `manifest` are missing in `<data_dir>/teleport/blobs/`.
/// Opportunistically seeds matching non-sensitive regular files from `remote_repo_hint` if that
/// directory exists locally and canonical containment holds.
pub fn probe_teleport_blobs(
    data_dir: &Path,
    remote_repo_hint: Option<&str>,
    manifest: &[TeleportFileEntry],
) -> Result<TeleportProbeOutcome> {
    let root = teleport_root(data_dir);
    gc_expired_teleport_state(&root);

    let canonical_hint = remote_repo_hint
        .map(Path::new)
        .filter(|p| p.is_absolute() && p.is_dir())
        .and_then(|p| std::fs::canonicalize(p).ok())
        .filter(|p| p.is_dir());

    let mut missing = Vec::new();
    let mut seen_missing = HashSet::new();
    let mut cached_count = 0usize;

    for item in manifest {
        let lower_hash = item.blake3.to_ascii_lowercase();
        validate_blake3_hex(&lower_hash)?;
        let rel_clean = validate_safe_rel_path(&item.rel_path)?;

        let cached_file = blob_path(&root, &lower_hash);
        if cached_file.is_file() {
            touch_blob_mtime_if_stale(&cached_file);
            pin_probed_blob(&lower_hash);
            cached_count += 1;
            continue;
        }
        if let Some(ref repo) = canonical_hint
            && !is_sensitive_teleport_path(&item.rel_path)
            && item.size <= MAX_TELEPORT_WORKSPACE_BYTES
        {
            let candidate = repo.join(&rel_clean);
            if let Ok(smeta) = std::fs::symlink_metadata(&candidate)
                && !smeta.file_type().is_symlink()
                && smeta.is_file()
                && smeta.len() == item.size
                && smeta.len() <= MAX_TELEPORT_WORKSPACE_BYTES
                && let Ok(canonical_candidate) = std::fs::canonicalize(&candidate)
                && canonical_candidate.starts_with(repo)
                && let Ok(canon_rel) = canonical_candidate.strip_prefix(repo)
                && !is_sensitive_teleport_path(&slash_rel_path(canon_rel))
                && let Ok(Some(bytes)) = read_bounded_file(&canonical_candidate, item.size)
                && bytes.len() as u64 == item.size
                && blake3::hash(&bytes).to_hex().as_str() == lower_hash
                && store_verified_blob(&root, &lower_hash, &bytes).is_ok()
            {
                pin_probed_blob(&lower_hash);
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
    Follower(watch::Receiver<InFlightOutcome>),
}

struct InFlightLeaderGuard {
    request_id: Uuid,
    tx: watch::Sender<InFlightOutcome>,
    finished: bool,
}

impl InFlightLeaderGuard {
    fn complete(&mut self, result: std::result::Result<&TeleportExecOutcome, &anyhow::Error>) {
        let payload = match result {
            Ok(outcome) => Ok(outcome.clone()),
            Err(err) => Err(format!("{err:#}")),
        };
        let _ = self.tx.send(Some(payload));
        self.finished = true;
    }
}

impl Drop for InFlightLeaderGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.tx.send(Some(Err(format!(
                "in-flight teleport job `{}` terminated unexpectedly before recording a receipt",
                self.request_id
            ))));
        }
        if let Some(map) = IN_FLIGHT_EXECS.get() {
            lock_unpoisoned(map).remove(&self.request_id);
        }
    }
}

fn acquire_flight_slot(
    request_id: Uuid,
    cache_key: String,
    blob_hashes: HashSet<String>,
) -> FlightSlot {
    let map = IN_FLIGHT_EXECS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = lock_unpoisoned(map);
    if let Some(existing) = guard.get(&request_id) {
        return FlightSlot::Follower(existing.rx.clone());
    }
    let (tx, rx) = watch::channel(None);
    guard.insert(
        request_id,
        InFlightEntry {
            cache_key,
            blob_hashes,
            rx,
        },
    );
    FlightSlot::Leader(InFlightLeaderGuard {
        request_id,
        tx,
        finished: false,
    })
}

fn active_in_flight_snapshots() -> (HashSet<String>, HashSet<String>, HashSet<String>) {
    let Some(map) = IN_FLIGHT_EXECS.get() else {
        return (HashSet::new(), HashSet::new(), HashSet::new());
    };
    let guard = lock_unpoisoned(map);
    let workspaces = guard
        .keys()
        .map(|id| format!("tp_{}", id.simple()))
        .collect();
    let caches = guard
        .values()
        .map(|entry| entry.cache_key.clone())
        .collect();
    let blobs = guard
        .values()
        .flat_map(|entry| entry.blob_hashes.iter().cloned())
        .collect();
    (workspaces, caches, blobs)
}

/// Execute a Compute Teleport job inside a detached task so transient HTTP client drops never
/// abort the build, and retries with the same `request_id` join or read the finished receipt.
pub async fn execute_teleport(
    data_dir: PathBuf,
    spec: TeleportExecSpec,
) -> Result<TeleportExecOutcome> {
    execute_teleport_with_operation(data_dir, spec, None).await
}

/// Same as `execute_teleport`, retaining an optional `HostOperationToken` inside the detached
/// leader worker so graceful daemon shutdown waits even if the HTTP caller disconnects mid-build.
pub async fn execute_teleport_with_operation(
    data_dir: PathBuf,
    spec: TeleportExecSpec,
    operation: Option<HostOperationToken>,
) -> Result<TeleportExecOutcome> {
    ensure!(
        !spec.command.trim().is_empty(),
        "teleport command must not be empty"
    );
    let root = teleport_root(&data_dir);
    if let Some(done) = read_existing_receipt(&root, spec.request_id) {
        return Ok(done);
    }

    let cache_key = resolve_cache_key(&spec.project_slug, spec.reuse_cache_key.as_deref());
    let manifest_blobs: HashSet<String> = spec
        .manifest
        .iter()
        .map(|entry| entry.blake3.to_ascii_lowercase())
        .collect();
    match acquire_flight_slot(spec.request_id, cache_key, manifest_blobs) {
        FlightSlot::Follower(mut rx) => {
            let observed = rx
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|g| g.clone());
            if let Some(res) = observed {
                return match res {
                    Ok(mut outcome) => {
                        outcome.reused_receipt = true;
                        Ok(outcome)
                    }
                    Err(err_msg) => Err(anyhow::anyhow!("{err_msg}")),
                };
            }
            if let Some(done) = read_existing_receipt(&root, spec.request_id) {
                return Ok(done);
            }
            bail!(
                "in-flight teleport job `{}` ended without recording a receipt",
                spec.request_id
            );
        }
        FlightSlot::Leader(mut leader_guard) => {
            // Double-check disk after acquiring the leader slot in case a previous leader just finished.
            if let Some(done) = read_existing_receipt(&root, spec.request_id) {
                leader_guard.complete(Ok(&done));
                return Ok(done);
            }
            // Spawn detached so cancelling the caller's HTTP request future does NOT cancel the
            // build or release the HostOperationToken prematurely!
            let handle = tokio::spawn(async move {
                let _operation = operation;
                let result = run_teleport_leader(root, spec).await;
                leader_guard.complete(result.as_ref());
                drop(leader_guard);
                result
            });
            handle
                .await
                .map_err(|e| anyhow::anyhow!("teleport worker panicked: {e}"))?
        }
    }
}

struct WorkspaceCleanupGuard(Option<PathBuf>);

impl WorkspaceCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn take(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for WorkspaceCleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

struct BoundedCapture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_cap: usize,
    tail_cap: usize,
    total_bytes: u64,
}

impl BoundedCapture {
    fn new(limit: usize) -> Self {
        let head_cap = limit / 2;
        let tail_cap = limit.saturating_sub(head_cap);
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            head_cap,
            tail_cap,
            total_bytes: 0,
        }
    }

    fn push(&mut self, mut chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(chunk.len() as u64);
        let head_rem = self.head_cap.saturating_sub(self.head.len());
        if head_rem > 0 {
            let take = chunk.len().min(head_rem);
            self.head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
        }
        if chunk.is_empty() || self.tail_cap == 0 {
            return;
        }
        if chunk.len() >= self.tail_cap {
            self.tail.clear();
            self.tail.extend(&chunk[chunk.len() - self.tail_cap..]);
        } else {
            let new_len = self.tail.len() + chunk.len();
            if new_len > self.tail_cap {
                let drop_count = new_len - self.tail_cap;
                self.tail.drain(..drop_count);
            }
            self.tail.extend(chunk);
        }
    }

    fn render(&mut self) -> String {
        let kept = (self.head.len() + self.tail.len()) as u64;
        if self.total_bytes <= kept {
            let mut combined = Vec::with_capacity(kept as usize);
            combined.extend_from_slice(&self.head);
            combined.extend_from_slice(self.tail.make_contiguous());
            return String::from_utf8_lossy(&combined).into_owned();
        }
        let omitted = self.total_bytes.saturating_sub(kept);
        format!(
            "{}\n... [truncated {omitted} bytes] ...\n{}",
            String::from_utf8_lossy(&self.head),
            String::from_utf8_lossy(self.tail.make_contiguous()),
        )
    }
}

async fn drain_bounded_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    capture: Arc<Mutex<BoundedCapture>>,
) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                lock_unpoisoned(&capture).push(&buf[..n]);
            }
        }
    }
}

async fn run_teleport_leader(root: PathBuf, spec: TeleportExecSpec) -> Result<TeleportExecOutcome> {
    let root_prep = root.clone();
    let blobs = spec.blobs;
    let manifest = spec.manifest;
    let cache_key = resolve_cache_key(&spec.project_slug, spec.reuse_cache_key.as_deref());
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
        let mut ws_guard = WorkspaceCleanupGuard::new(ws_dir.clone());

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
            touch_blob_mtime_if_stale(&src_blob);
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
        let _ = std::fs::write(cache_dir.join(".last_used"), b"");

        let _ = ws_guard.take();
        Ok((ws_dir, exec_cwd, cache_dir))
    })
    .await??;

    // Ensure single-use workspace is always removed when execution finishes or errors.
    let mut ws_cleanup = WorkspaceCleanupGuard::new(workspace_dir.clone());

    // 3. Spawn command as a process group (Unix pgid / Windows Job Object) inside
    // `platform::with_process_creation`, streaming stdout/stderr into bounded 512 KiB buffers.
    let timeout = Duration::from_millis(spec.timeout_ms.clamp(500, MAX_TIMEOUT_MS));
    let cargo_target = cache_dir.join("cargo-target");
    let started = Instant::now();

    let mut cmd = build_shell_command(&spec.command);
    cmd.current_dir(&exec_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !spec.env.contains_key("CARGO_TARGET_DIR") {
        cmd.env("CARGO_TARGET_DIR", &cargo_target);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }

    let mut child =
        crate::platform::with_process_creation(|| cmd.group().kill_on_drop(true).spawn())
            .with_context(|| format!("spawn teleport command `{}`", spec.command))?;

    let stdout_buf = Arc::new(Mutex::new(BoundedCapture::new(MAX_OUTPUT_CAPTURE_BYTES)));
    let stderr_buf = Arc::new(Mutex::new(BoundedCapture::new(MAX_OUTPUT_CAPTURE_BYTES)));

    let stdout_task = child.inner().stdout.take().map(|stream| {
        let capture = Arc::clone(&stdout_buf);
        tokio::spawn(drain_bounded_stream(stream, capture))
    });
    let stderr_task = child.inner().stderr.take().map(|stream| {
        let capture = Arc::clone(&stderr_buf);
        tokio::spawn(drain_bounded_stream(stream, capture))
    });

    let mut timed_out = false;
    let exit_code = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => status.code(),
        Ok(Err(err)) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(CHILD_REAP_TIMEOUT, child.wait()).await;
            if let Some(task) = stdout_task {
                task.abort();
            }
            if let Some(task) = stderr_task {
                task.abort();
            }
            bail!("wait for teleport command failed: {err}");
        }
        Err(_) => {
            timed_out = true;
            // Kill the entire process group / Windows job object and reap cleanly.
            let _ = child.start_kill();
            let _ = tokio::time::timeout(CHILD_REAP_TIMEOUT, child.wait()).await;
            None
        }
    };

    // Drain any buffered pipe output up to IO_DRAIN_TIMEOUT; even if a detached descendant kept
    // an fd open and we abort the reader, `stdout_buf`/`stderr_buf` retain all captured output.
    if let Some(mut task) = stdout_task
        && tokio::time::timeout(IO_DRAIN_TIMEOUT, &mut task)
            .await
            .is_err()
    {
        task.abort();
        let _ = task.await;
    }
    if let Some(mut task) = stderr_task
        && tokio::time::timeout(IO_DRAIN_TIMEOUT, &mut task)
            .await
            .is_err()
    {
        task.abort();
        let _ = task.await;
    }

    // Ensure any surviving process-group / Windows Job Object descendants are terminated and the
    // child handle is dropped BEFORE scanning artifacts or deleting the single-use workspace.
    let _ = child.start_kill();
    drop(child);

    let stdout = lock_unpoisoned(&stdout_buf).render();
    let mut stderr = lock_unpoisoned(&stderr_buf).render();
    if timed_out {
        if stderr.is_empty() {
            stderr = format!("Command timed out after {} ms", timeout.as_millis());
        } else {
            stderr.push_str(&format!(
                "\n[Command timed out after {} ms]",
                timeout.as_millis()
            ));
        }
    }
    let duration_ms = started.elapsed().as_millis() as u64;

    // 4. Collect requested pull_artifacts safely without aborting the build receipt on warnings.
    let ws_for_artifacts = workspace_dir.clone();
    let cargo_target_for_artifacts = cargo_target.clone();
    let requested_artifacts = spec.pull_artifacts.clone();
    let (artifacts, artifact_warnings) = match tokio::task::spawn_blocking(move || {
        collect_pull_artifacts(
            &ws_for_artifacts,
            &cargo_target_for_artifacts,
            &requested_artifacts,
        )
    })
    .await
    {
        Ok(res) => res,
        Err(err) => (
            Vec::new(),
            vec![format!("artifact collector worker failed: {err}")],
        ),
    };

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
        artifact_warnings,
        reused_receipt: false,
    };

    // 5. Persist receipt and immediately remove the single-use workspace while keeping caches.
    let root_for_finish = root.clone();
    let outcome_for_receipt = outcome.clone();
    let ws_to_remove = ws_cleanup.take();
    let _ = tokio::task::spawn_blocking(move || {
        write_receipt(&root_for_finish, &outcome_for_receipt);
        if let Some(ws_path) = ws_to_remove {
            let _ = std::fs::remove_dir_all(&ws_path);
        }
    })
    .await;

    Ok(outcome)
}

fn normalize_artifact_pattern(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "empty artifact path");
    ensure!(!trimmed.contains('\0'), "NUL byte in artifact path");
    let mut norm = trimmed.replace('\\', "/");
    while let Some(rest) = norm.strip_prefix("./") {
        norm = rest.to_owned();
    }
    ensure!(
        !norm.is_empty(),
        "empty normalized artifact path `{trimmed}`"
    );
    let path = Path::new(&norm);
    ensure!(
        !path.is_absolute() && !norm.starts_with('/'),
        "artifact path must be relative: `{trimmed}`"
    );
    let mut segments = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                ensure!(
                    !s.eq_ignore_ascii_case(".git"),
                    "`.git` paths are forbidden in pull_artifacts"
                );
                segments.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("path traversal forbidden in pull_artifacts: `{trimmed}`");
            }
        }
    }
    ensure!(!segments.is_empty(), "empty artifact path `{trimmed}`");
    Ok(segments.join("/"))
}

fn is_glob_pattern(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?')
}

fn static_dir_prefix(pattern: &str) -> PathBuf {
    let mut prefix = PathBuf::new();
    let parts: Vec<&str> = pattern.split('/').collect();
    // Exclude the last component (file name or wildcard) from the walk root prefix.
    for seg in parts.iter().take(parts.len().saturating_sub(1)) {
        if is_glob_pattern(seg) {
            break;
        }
        prefix.push(seg);
    }
    prefix
}

fn shallow_glob_max_depth(root_pattern: &str, prefix_dir: &Path) -> Option<usize> {
    if root_pattern.contains("**") {
        return None;
    }
    let total_segments = root_pattern.split('/').filter(|s| !s.is_empty()).count();
    let prefix_segments = prefix_dir.components().count();
    Some(total_segments.saturating_sub(prefix_segments).max(1))
}

fn glob_to_regex(pattern: &str) -> Result<regex::Regex> {
    let mut out = String::with_capacity(pattern.len() * 2 + 4);
    out.push('^');
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '*' {
            if i + 1 < chars.len() && chars[i + 1] == '*' {
                if i + 2 < chars.len() && chars[i + 2] == '/' {
                    out.push_str("(?:.*/)?");
                    i += 3;
                } else {
                    out.push_str(".*");
                    i += 2;
                }
            } else {
                out.push_str("[^/]*");
                i += 1;
            }
        } else if chars[i] == '?' {
            out.push_str("[^/]");
            i += 1;
        } else {
            out.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }
    out.push('$');
    regex::Regex::new(&out).with_context(|| format!("compile artifact glob `{pattern}`"))
}

fn collect_pull_artifacts(
    workspace_dir: &Path,
    cargo_target_dir: &Path,
    requested: &[String],
) -> (Vec<TeleportArtifactPayload>, Vec<String>) {
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    if requested.is_empty() {
        return (out, warnings);
    }

    let canonical_ws = match std::fs::canonicalize(workspace_dir) {
        Ok(p) => p,
        Err(err) => {
            warnings.push(format!(
                "cannot resolve teleport workspace for artifacts: {err}"
            ));
            return (out, warnings);
        }
    };
    let canonical_cargo_target = cargo_target_dir
        .is_dir()
        .then(|| std::fs::canonicalize(cargo_target_dir).ok())
        .flatten();

    let mut total_bytes = 0u64;
    let mut seen_logical = HashSet::<String>::new();

    for raw_rel in requested {
        let trimmed = raw_rel.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = match normalize_artifact_pattern(trimmed) {
            Ok(p) => p,
            Err(err) => {
                warnings.push(format!("artifact `{trimmed}`: {err}"));
                continue;
            }
        };

        let mut search_roots: Vec<(&Path, &str, &str)> = vec![(&canonical_ws, "", norm.as_str())];
        if let Some(sub) = norm.strip_prefix("target/")
            && let Some(ref target_root) = canonical_cargo_target
        {
            search_roots.push((target_root.as_path(), "target/", sub));
        }

        if !is_glob_pattern(&norm) {
            let mut matched = false;
            let mut rejected = false;
            for (root_dir, logical_prefix, sub_rel) in &search_roots {
                let candidate = root_dir.join(sub_rel);
                let smeta = match std::fs::symlink_metadata(&candidate) {
                    Ok(m) => m,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        warnings.push(format!("artifact `{trimmed}`: stat failed: {err}"));
                        rejected = true;
                        break;
                    }
                };
                if smeta.file_type().is_symlink() {
                    warnings.push(format!("artifact `{trimmed}`: symlinks are not allowed"));
                    rejected = true;
                    break;
                }
                if !smeta.is_file() {
                    warnings.push(format!("artifact `{trimmed}`: not a regular file"));
                    rejected = true;
                    break;
                }
                let canonical_file = match std::fs::canonicalize(&candidate) {
                    Ok(p) => p,
                    Err(err) => {
                        warnings.push(format!("artifact `{trimmed}`: resolve failed: {err}"));
                        rejected = true;
                        break;
                    }
                };
                if !canonical_file.starts_with(root_dir) {
                    warnings.push(format!(
                        "artifact `{trimmed}`: path escapes allowed teleport root"
                    ));
                    rejected = true;
                    break;
                }
                let logical_rel = format!("{logical_prefix}{sub_rel}");
                matched = true;
                if !seen_logical.insert(logical_rel.clone()) {
                    break;
                }
                try_append_artifact(
                    &canonical_file,
                    &logical_rel,
                    smeta.len(),
                    &mut total_bytes,
                    &mut out,
                    &mut warnings,
                );
                break;
            }
            if !matched && !rejected {
                warnings.push(format!("artifact `{trimmed}`: not found"));
            }
            continue;
        }

        // Glob pattern: collect sorted matches across allowed roots while keeping `.gitignore` off
        // so ignored build outputs under `dist/` or `target/` are found cleanly.
        let mut matched_files: Vec<(String, PathBuf, u64)> = Vec::new();
        for (root_dir, logical_prefix, root_pattern) in &search_roots {
            let re = match glob_to_regex(root_pattern) {
                Ok(r) => r,
                Err(err) => {
                    warnings.push(format!("artifact `{trimmed}`: {err}"));
                    continue;
                }
            };
            let prefix_dir = static_dir_prefix(root_pattern);
            let walk_start = if prefix_dir.as_os_str().is_empty() {
                root_dir.to_path_buf()
            } else {
                root_dir.join(&prefix_dir)
            };
            if !walk_start.exists() {
                continue;
            }
            let Ok(canonical_start) = std::fs::canonicalize(&walk_start) else {
                continue;
            };
            if !canonical_start.starts_with(root_dir) {
                warnings.push(format!(
                    "artifact `{trimmed}`: pattern root escapes allowed teleport root"
                ));
                continue;
            }
            let mut builder = ignore::WalkBuilder::new(&canonical_start);
            builder
                .hidden(false)
                .require_git(false)
                .git_ignore(false)
                .git_global(false)
                .git_exclude(false)
                .ignore(false)
                .parents(false)
                .follow_links(false)
                .max_depth(shallow_glob_max_depth(root_pattern, &prefix_dir))
                .filter_entry(|entry| {
                    entry.depth() == 0
                        || entry
                            .file_name()
                            .to_str()
                            .is_none_or(|name| !name.eq_ignore_ascii_case(".git"))
                });
            for entry in builder.build().flatten() {
                let path = entry.path();
                let Ok(smeta) = std::fs::symlink_metadata(path) else {
                    continue;
                };
                if smeta.file_type().is_symlink() || !smeta.is_file() {
                    continue;
                }
                let Ok(canonical_file) = std::fs::canonicalize(path) else {
                    continue;
                };
                if !canonical_file.starts_with(root_dir) {
                    continue;
                }
                let Ok(rel) = canonical_file.strip_prefix(root_dir) else {
                    continue;
                };
                let rel_slash = slash_rel_path(rel);
                if re.is_match(&rel_slash) {
                    let logical_rel = format!("{logical_prefix}{rel_slash}");
                    matched_files.push((logical_rel, canonical_file, smeta.len()));
                }
            }
        }

        matched_files.sort_by(|a, b| a.0.cmp(&b.0));
        if matched_files.is_empty() {
            warnings.push(format!("artifact `{trimmed}`: matched no files"));
            continue;
        }
        for (logical_rel, canonical_file, file_len) in matched_files {
            if !seen_logical.insert(logical_rel.clone()) {
                continue;
            }
            try_append_artifact(
                &canonical_file,
                &logical_rel,
                file_len,
                &mut total_bytes,
                &mut out,
                &mut warnings,
            );
        }
    }

    (out, warnings)
}

fn try_append_artifact(
    canonical_file: &Path,
    logical_rel: &str,
    file_len: u64,
    total_bytes: &mut u64,
    out: &mut Vec<TeleportArtifactPayload>,
    warnings: &mut Vec<String>,
) {
    let remaining = MAX_PULL_ARTIFACT_TOTAL_BYTES.saturating_sub(*total_bytes);
    if file_len > MAX_PULL_ARTIFACT_TOTAL_BYTES || file_len > remaining {
        warnings.push(format!(
            "artifact `{logical_rel}` ({file_len} bytes) skipped: exceeds 16 MiB total pull budget (used {} bytes)",
            *total_bytes
        ));
        return;
    }
    match read_bounded_file(canonical_file, remaining) {
        Ok(Some(bytes)) => {
            let actual_len = bytes.len() as u64;
            *total_bytes = total_bytes.saturating_add(actual_len);
            out.push(TeleportArtifactPayload {
                rel_path: logical_rel.to_owned(),
                size: actual_len,
                content_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            });
        }
        Ok(None) => {
            warnings.push(format!(
                "artifact `{logical_rel}` skipped: grew past 16 MiB total pull budget during read"
            ));
        }
        Err(err) => {
            warnings.push(format!("artifact `{logical_rel}`: read failed: {err}"));
        }
    }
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

fn gc_expired_teleport_state(root: &Path) {
    let now = SystemTime::now();
    let now_secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let last = LAST_GC_EPOCH_SECS.load(Ordering::Relaxed);
    if now_secs > 0 && now_secs.saturating_sub(last) < GC_COOLDOWN_SECS {
        return;
    }
    if LAST_GC_EPOCH_SECS
        .compare_exchange(last, now_secs, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let (active_workspaces, active_caches, mut protected_blobs) = active_in_flight_snapshots();
    protected_blobs.extend(active_probed_pins());
    gc_expired_teleport_state_with_limits(
        root,
        now,
        WORKSPACE_TTL,
        RECEIPT_TTL,
        BLOB_TTL,
        MAX_BLOB_STORE_BYTES,
        CACHE_TTL,
        &active_workspaces,
        &active_caches,
        &protected_blobs,
    );
}

#[allow(clippy::too_many_arguments)]
fn gc_expired_teleport_state_with_limits(
    root: &Path,
    now: SystemTime,
    workspace_ttl: Duration,
    receipt_ttl: Duration,
    blob_ttl: Duration,
    max_blob_bytes: u64,
    cache_ttl: Duration,
    active_workspaces: &HashSet<String>,
    active_caches: &HashSet<String>,
    protected_blobs: &HashSet<String>,
) {
    // 1. Clean expired workspaces (skipping active IN_FLIGHT_EXECS) and receipts.
    for (subdir, ttl, protect) in [
        ("workspaces", workspace_ttl, Some(active_workspaces)),
        ("receipts", receipt_ttl, None),
    ] {
        let Ok(entries) = std::fs::read_dir(root.join(subdir)) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Some(protected) = protect
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| protected.contains(name))
            {
                continue;
            }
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

    // 2. Clean expired caches (skipping active cache keys).
    if let Ok(entries) = std::fs::read_dir(root.join("caches")) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| active_caches.contains(name))
            {
                continue;
            }
            let path = entry.path();
            let latest_mtime = [
                path.join(".last_used"),
                path.join("cargo-target"),
                path.clone(),
            ]
            .into_iter()
            .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
            .max();
            let expired = latest_mtime
                .and_then(|mtime| now.duration_since(mtime).ok())
                .is_some_and(|age| age >= cache_ttl);
            if expired {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    // 3. Clean expired blobs (mtime TTL) and enforce total blob byte cap (oldest mtime evicted first).
    let blobs_root = root.join("blobs");
    if let Ok(shards) = std::fs::read_dir(&blobs_root) {
        let mut live_blobs: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total_blob_bytes: u64 = 0;

        for shard in shards.flatten() {
            let shard_path = shard.path();
            if !shard_path.is_dir() {
                continue;
            }
            let Ok(files) = std::fs::read_dir(&shard_path) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                let Ok(meta) = file.metadata() else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let age = now.duration_since(mtime).unwrap_or_default();
                let file_name = file.file_name();
                let file_name_str = file_name.to_str().unwrap_or_default();
                let is_temp = file_name_str.contains(".tmp.");
                if is_temp {
                    // Never feed in-progress upload temp files into LRU eviction; only reap
                    // abandoned temp files older than 1 hour.
                    if age >= Duration::from_secs(3600) {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                let len = meta.len();
                if protected_blobs.contains(&file_name_str.to_ascii_lowercase()) {
                    total_blob_bytes = total_blob_bytes.saturating_add(len);
                    continue;
                }
                if age >= blob_ttl {
                    let _ = std::fs::remove_file(&path);
                } else {
                    total_blob_bytes = total_blob_bytes.saturating_add(len);
                    live_blobs.push((path, len, mtime));
                }
            }
        }

        if total_blob_bytes > max_blob_bytes {
            live_blobs.sort_by_key(|(_, _, mtime)| *mtime);
            for (path, len, _) in live_blobs {
                if total_blob_bytes <= max_blob_bytes {
                    break;
                }
                if std::fs::remove_file(&path).is_ok() {
                    total_blob_bytes = total_blob_bytes.saturating_sub(len);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_entry(rel_path: &str, bytes: &[u8]) -> TeleportFileEntry {
        TeleportFileEntry {
            rel_path: rel_path.to_owned(),
            blake3: blake3::hash(bytes).to_hex().to_string(),
            size: bytes.len() as u64,
            executable: false,
        }
    }

    #[test]
    fn probe_remote_repo_hint_rejects_sensitive_paths_symlinks_and_oversized_entries() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(repo.join("keys")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let ok_bytes = b"pub fn hello() {}\n";
        let env_bytes = b"SECRET=super-secret\n";
        let key_bytes = b"PRIVATE-KEY-DATA\n";
        let outside_bytes = b"outside-file-secret\n";

        std::fs::write(repo.join("ok.rs"), ok_bytes).unwrap();
        std::fs::write(repo.join(".env"), env_bytes).unwrap();
        std::fs::write(repo.join("keys/id_ed25519"), key_bytes).unwrap();
        std::fs::write(outside.join("leak.txt"), outside_bytes).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("leak.txt"), repo.join("escape_link.txt"))
                .unwrap();
            std::os::unix::fs::symlink(repo.join(".env"), repo.join("alias_env.txt")).unwrap();
        }

        let mut manifest = vec![
            file_entry("ok.rs", ok_bytes),
            file_entry(".env", env_bytes),
            file_entry("keys/id_ed25519", key_bytes),
            TeleportFileEntry {
                rel_path: "huge.bin".into(),
                blake3: blake3::hash(b"x").to_hex().to_string(),
                size: MAX_TELEPORT_WORKSPACE_BYTES + 1,
                executable: false,
            },
        ];
        #[cfg(unix)]
        {
            manifest.push(file_entry("escape_link.txt", outside_bytes));
            manifest.push(file_entry("alias_env.txt", env_bytes));
        }

        let outcome =
            probe_teleport_blobs(&data_dir, Some(repo.to_str().unwrap()), &manifest).unwrap();
        assert_eq!(
            outcome.cached_count, 1,
            "only ok.rs may be seeded from remote_repo_hint"
        );
        let ok_hash = blake3::hash(ok_bytes).to_hex().to_string();
        assert!(!outcome.missing_hashes.contains(&ok_hash));
        assert!(
            outcome
                .missing_hashes
                .contains(&blake3::hash(env_bytes).to_hex().to_string()),
            ".env must never be seeded from remote_repo_hint"
        );
        assert!(
            outcome
                .missing_hashes
                .contains(&blake3::hash(key_bytes).to_hex().to_string()),
            "private key must never be seeded from remote_repo_hint"
        );
        #[cfg(unix)]
        assert!(
            outcome
                .missing_hashes
                .contains(&blake3::hash(outside_bytes).to_hex().to_string()),
            "escaping symlink must never be seeded from remote_repo_hint"
        );
    }

    #[test]
    fn collect_pull_artifacts_supports_globs_cargo_target_budget_and_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let cargo_target = dir.path().join("cargo-target");
        std::fs::create_dir_all(ws.join("dist")).unwrap();
        std::fs::create_dir_all(ws.join("logs/nested")).unwrap();
        std::fs::create_dir_all(cargo_target.join("release/deps")).unwrap();

        std::fs::write(ws.join(".gitignore"), "dist/\n*.log\n").unwrap();
        std::fs::write(ws.join("dist/a.json"), r#"{"a":1}"#).unwrap();
        std::fs::write(ws.join("dist/b.json"), r#"{"b":2}"#).unwrap();
        std::fs::write(ws.join("dist/skip.txt"), "skip").unwrap();
        std::fs::write(ws.join("root.log"), "root-log").unwrap();
        std::fs::write(ws.join("logs/nested/app.log"), "nested-log").unwrap();
        std::fs::write(cargo_target.join("release/app.bin"), b"BIN-PAYLOAD").unwrap();
        std::fs::write(cargo_target.join("release/deps/nested.bin"), b"NESTED-DEP").unwrap();

        assert_eq!(
            shallow_glob_max_depth("release/*.bin", Path::new("release")),
            Some(1)
        );
        assert_eq!(
            shallow_glob_max_depth("dist/*/*.json", Path::new("dist")),
            Some(2)
        );
        assert_eq!(shallow_glob_max_depth("**/*.log", Path::new("")), None);

        // Create a sparse >16 MiB file so metadata.len() check rejects it WITHOUT reading into RAM.
        let huge_path = ws.join("dist/huge.bin");
        let huge_file = std::fs::File::create(&huge_path).unwrap();
        huge_file
            .set_len(MAX_PULL_ARTIFACT_TOTAL_BYTES + 4096)
            .unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(ws.join("dist/a.json"), ws.join("dist/sym.json")).unwrap();

        let requested = vec![
            "dist/*.json".into(),
            "**/*.log".into(),
            "target/release/*.bin".into(),
            "dist/huge.bin".into(),
            "missing/nope.txt".into(),
            "../escape.txt".into(),
            "dist/sym.json".into(),
        ];

        let (artifacts, warnings) = collect_pull_artifacts(&ws, &cargo_target, &requested);
        let rels: Vec<&str> = artifacts.iter().map(|a| a.rel_path.as_str()).collect();
        assert_eq!(
            rels,
            vec![
                "dist/a.json",
                "dist/b.json",
                "logs/nested/app.log",
                "root.log",
                "target/release/app.bin",
            ]
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("dist/huge.bin") && w.contains("16 MiB")),
            "expected budget warning in {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("missing/nope.txt") && w.contains("not found")),
            "expected not found warning in {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("../escape.txt")),
            "expected traversal warning in {warnings:?}"
        );
        #[cfg(unix)]
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("dist/sym.json") && w.contains("symlink")),
            "expected symlink warning in {warnings:?}"
        );
    }

    #[test]
    fn bounded_capture_keeps_head_and_tail_within_limit() {
        let mut cap = BoundedCapture::new(20);
        cap.push(b"0123456789");
        cap.push(b"abcdefghij");
        assert_eq!(cap.render(), "0123456789abcdefghij");

        let mut overflow = BoundedCapture::new(10);
        overflow.push(b"AAAAABBBBBCCCCCDDDDD");
        let rendered = overflow.render();
        assert!(rendered.starts_with("AAAAA"), "{rendered}");
        assert!(rendered.ends_with("DDDDD"), "{rendered}");
        assert!(rendered.contains("truncated 10 bytes"), "{rendered}");
    }

    #[test]
    fn gc_enforces_ttls_blob_cap_and_protects_active_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let active_ws = root.join("workspaces/tp_active");
        let stale_ws = root.join("workspaces/tp_stale");
        let active_cache = root.join("caches/active-proj");
        let stale_cache = root.join("caches/stale-proj");
        let stale_receipt = root.join("receipts/old.json");
        let blob_old = root.join("blobs/aa").join("a".repeat(64));
        let blob_mid = root.join("blobs/bb").join("b".repeat(64));
        let blob_new = root.join("blobs/cc").join("c".repeat(64));
        let pinned_hash = "d".repeat(64);
        let blob_pinned = root.join("blobs/dd").join(&pinned_hash);
        let blob_fresh_tmp = root
            .join("blobs/ee")
            .join(format!("{}.tmp.123", "e".repeat(64)));
        let blob_stale_tmp = root
            .join("blobs/ee")
            .join(format!("{}.tmp.old", "f".repeat(64)));

        for d in [&active_ws, &stale_ws, &active_cache, &stale_cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(stale_receipt.parent().unwrap()).unwrap();
        for b in [
            &blob_old,
            &blob_mid,
            &blob_new,
            &blob_pinned,
            &blob_fresh_tmp,
            &blob_stale_tmp,
        ] {
            std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        }
        std::fs::write(&stale_receipt, b"{}").unwrap();
        std::fs::write(&blob_old, vec![1u8; 60]).unwrap();
        std::fs::write(&blob_mid, vec![2u8; 60]).unwrap();
        std::fs::write(&blob_new, vec![3u8; 60]).unwrap();
        std::fs::write(&blob_pinned, vec![4u8; 60]).unwrap();
        std::fs::write(&blob_fresh_tmp, vec![5u8; 200]).unwrap();
        std::fs::write(&blob_stale_tmp, vec![6u8; 200]).unwrap();

        let now = SystemTime::now();
        let set_age = |p: &Path, secs: u64| {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_modified(now - Duration::from_secs(secs)).unwrap();
        };
        set_age(&blob_old, 1000);
        set_age(&blob_mid, 500);
        set_age(&blob_new, 100);
        // Simulate a probed/in-flight blob whose mtime is 50 min old (< BLOB_TOUCH_INTERVAL)
        // AND older than `blob_ttl`! Pinning must protect it from both TTL and LRU eviction.
        set_age(&blob_pinned, 3000);
        set_age(&blob_fresh_tmp, 5);
        set_age(&blob_stale_tmp, 4000);
        set_age(&stale_receipt, 1000);

        let active_workspaces: HashSet<String> = ["tp_active".into()].into_iter().collect();
        let active_caches: HashSet<String> = ["active-proj".into()].into_iter().collect();
        let protected_blobs: HashSet<String> = [pinned_hash].into_iter().collect();

        // Cap at 120 bytes: `blob_pinned` (60B) + `blob_new` (60B) = 120B; `blob_old` & `blob_mid`
        // must be evicted oldest-first while `blob_pinned` AND `blob_fresh_tmp` survive!
        gc_expired_teleport_state_with_limits(
            root,
            now + Duration::from_secs(10),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(2000),
            120,
            Duration::from_secs(1),
            &active_workspaces,
            &active_caches,
            &protected_blobs,
        );

        assert!(active_ws.exists(), "in-flight workspace must be protected");
        assert!(!stale_ws.exists(), "stale workspace must be cleaned");
        assert!(active_cache.exists(), "in-flight cache must be protected");
        assert!(!stale_cache.exists(), "stale cache must be cleaned");
        assert!(!stale_receipt.exists(), "stale receipt must be cleaned");
        assert!(!blob_old.exists(), "oldest blob must be evicted first");
        assert!(
            !blob_mid.exists(),
            "second-oldest blob must be evicted to satisfy cap"
        );
        assert!(blob_new.exists(), "newest blob within cap must remain");
        assert!(
            blob_pinned.exists(),
            "pinned active/probed blob must survive both TTL and LRU eviction"
        );
        assert!(
            blob_fresh_tmp.exists(),
            "fresh in-progress .tmp. upload file must never be LRU-evicted"
        );
        assert!(
            !blob_stale_tmp.exists(),
            "abandoned .tmp. file older than 1h must be cleaned"
        );

        // Also verify `probe_teleport_blobs` pins a 50-min-old cached blob (< BLOB_TOUCH_INTERVAL)
        // in `active_probed_pins()` so GC protects it before `execute_teleport` runs.
        let probe_data_dir = tempfile::tempdir().unwrap();
        let probe_root = teleport_root(probe_data_dir.path());
        let probed_bytes = b"probed-50-min-old-blob";
        let probed_hash = blake3::hash(probed_bytes).to_hex().to_string();
        store_verified_blob(&probe_root, &probed_hash, probed_bytes).unwrap();
        set_age(&blob_path(&probe_root, &probed_hash), 50 * 60);
        let probe_out = probe_teleport_blobs(
            probe_data_dir.path(),
            None,
            &[file_entry("src/probed.rs", probed_bytes)],
        )
        .unwrap();
        assert_eq!(probe_out.cached_count, 1);
        let pins = active_probed_pins();
        assert!(
            pins.contains(&probed_hash),
            "probe_teleport_blobs must pin confirmed blobs against premature LRU eviction"
        );
    }

    #[tokio::test]
    async fn execute_teleport_cleans_workspace_immediately_and_propagates_errors_to_followers() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        // 1. Successful run cleans up `workspaces/tp_<id>` immediately while preserving cache.
        let req_ok = Uuid::now_v7();
        let outcome = execute_teleport(
            data_dir.clone(),
            TeleportExecSpec {
                request_id: req_ok,
                project_slug: "cleanup-proj".into(),
                reuse_cache_key: None,
                manifest: vec![],
                blobs: vec![],
                command: "echo cleaned-ok".into(),
                cwd_rel: None,
                env: BTreeMap::new(),
                pull_artifacts: vec![],
                timeout_ms: 10_000,
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome.exit_code, Some(0));
        assert_eq!(outcome.stdout.trim(), "cleaned-ok");
        assert!(
            !Path::new(&outcome.workspace_dir).exists(),
            "single-use workspace {} must be removed right after write_receipt",
            outcome.workspace_dir
        );
        assert!(
            Path::new(&outcome.cache_dir).join("cargo-target").is_dir(),
            "persistent cargo-target cache must be preserved"
        );

        // 2. Leader failure before receipt propagates real root error to waiting follower.
        let req_fail = Uuid::now_v7();
        let missing_hash = blake3::hash(b"never-uploaded").to_hex().to_string();
        let bad_spec = TeleportExecSpec {
            request_id: req_fail,
            project_slug: "fail-proj".into(),
            reuse_cache_key: None,
            manifest: vec![TeleportFileEntry {
                rel_path: "src/missing.rs".into(),
                blake3: missing_hash,
                size: 14,
                executable: false,
            }],
            blobs: vec![],
            command: "echo unreachable".into(),
            cwd_rel: None,
            env: BTreeMap::new(),
            pull_artifacts: vec![],
            timeout_ms: 10_000,
        };
        let (r1, r2) = tokio::join!(
            execute_teleport(data_dir.clone(), bad_spec.clone()),
            execute_teleport(data_dir, bad_spec),
        );
        let e1 = r1.unwrap_err().to_string();
        let e2 = r2.unwrap_err().to_string();
        assert!(e1.contains("missing cached blob"), "leader error: {e1}");
        assert!(
            e2.contains("missing cached blob"),
            "follower must receive real root error, got: {e2}"
        );
    }
}
