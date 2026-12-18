//! Local dirty workspace scanner with `.gitignore` respect, sensitive-path hard exclusion,
//! 64 MiB transfer guardrail, and `blake3` content-addressed manifest generation.

use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::server::TeleportBlobPayload;

pub const MAX_TELEPORT_WORKSPACE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TeleportFileEntry {
    pub rel_path: String,
    pub blake3: String,
    pub size: u64,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Clone, Debug)]
pub struct WorkspaceSnapshot {
    pub project_slug: String,
    pub root: PathBuf,
    pub total_bytes: u64,
    pub manifest: Vec<TeleportFileEntry>,
    pub excluded_sensitive_paths: Vec<String>,
    blob_paths: HashMap<String, PathBuf>,
}

/// Returns `true` when a workspace-relative path must NEVER be shipped to a remote Host by default
/// (secrets, private keys, `.local/` configs, credentials).
pub fn is_sensitive_teleport_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return true;
    }
    for seg in &parts {
        let lower = seg.to_ascii_lowercase();
        if lower == ".git" || lower == ".local" {
            return true;
        }
    }
    // Skip `.atman/worktrees` and `.atman/teleport-artifacts` ephemeral subtrees.
    if parts.len() >= 2
        && parts[0].eq_ignore_ascii_case(".atman")
        && (parts[1].eq_ignore_ascii_case("worktrees")
            || parts[1].eq_ignore_ascii_case("teleport-artifacts"))
    {
        return true;
    }

    let file_name = parts.last().copied().unwrap_or_default();
    let lower = file_name.to_ascii_lowercase();

    if lower == ".env" {
        return true;
    }
    if lower.starts_with(".env.") {
        let allowed_template = lower.ends_with(".example")
            || lower.ends_with(".sample")
            || lower.ends_with(".template");
        if !allowed_template {
            return true;
        }
    }
    if matches!(
        lower.as_str(),
        "credentials.json"
            | "client_secret.json"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | "hosts.toml"
            | "auth.json"
    ) {
        return true;
    }
    if (lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_dsa"))
        && !lower.ends_with(".pub")
    {
        return true;
    }
    for ext in [".pem", ".key", ".p12", ".pfx", ".keystore", ".jks"] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

pub(crate) fn validate_safe_rel_path(rel_path: &str) -> Result<PathBuf> {
    ensure!(
        !rel_path.is_empty() && !rel_path.contains('\0'),
        "invalid empty or NUL path"
    );
    ensure!(
        !rel_path.contains('\\'),
        "backslashes are forbidden in teleport paths: `{rel_path}`"
    );
    let path = Path::new(rel_path);
    ensure!(
        !path.is_absolute(),
        "teleport path must be relative: `{rel_path}`"
    );
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                ensure!(
                    !s.eq_ignore_ascii_case(".git"),
                    "`.git` paths are forbidden in teleport manifests"
                );
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("path traversal forbidden in teleport manifest: `{rel_path}`");
            }
        }
    }
    ensure!(
        !clean.as_os_str().is_empty(),
        "empty normalized relative path"
    );
    Ok(clean)
}

pub fn derive_project_slug(root: &Path) -> String {
    let base_name = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace");
    let sanitized: String = base_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(36)
        .collect();
    let trimmed = sanitized.trim_matches('-');
    let prefix = if trimmed.is_empty() {
        "workspace"
    } else {
        trimmed
    };
    let root_hash = blake3::hash(root.to_string_lossy().as_bytes()).to_hex();
    format!("{prefix}-{}", &root_hash[..10])
}

/// Scan `root` respecting `.gitignore` while hard-excluding sensitive files and enforcing
/// `max_workspace_bytes` (default `MAX_TELEPORT_WORKSPACE_BYTES` = 64 MiB).
pub fn build_workspace_snapshot(
    root: &Path,
    max_workspace_bytes: u64,
) -> Result<WorkspaceSnapshot> {
    let canonical_root = std::fs::canonicalize(root)
        .with_context(|| format!("resolve workspace root `{}`", root.display()))?;
    ensure!(
        canonical_root.is_dir(),
        "workspace root `{}` is not a directory",
        canonical_root.display()
    );

    let root_for_filter = canonical_root.clone();
    let pruned_sensitive = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let pruned_for_filter = std::sync::Arc::clone(&pruned_sensitive);

    let mut builder = ignore::WalkBuilder::new(&canonical_root);
    builder
        .hidden(false)
        .require_git(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .follow_links(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
            if !is_dir {
                return true;
            }
            let Some(name) = entry.file_name().to_str() else {
                return true;
            };
            if name.eq_ignore_ascii_case(".git") || name == "node_modules" {
                return false;
            }
            if name.eq_ignore_ascii_case(".local") {
                if let Ok(rel) = entry.path().strip_prefix(&root_for_filter) {
                    let rel_slash = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");
                    if !rel_slash.is_empty() {
                        pruned_for_filter.lock().unwrap().push(rel_slash);
                    }
                }
                return false;
            }
            // Prune Cargo build output `target/` only beside a `Cargo.toml` so non-Rust
            // workspaces with a tracked top-level `target/` directory and source modules like
            // `src/target/` are never accidentally dropped.
            if name == "target"
                && entry
                    .path()
                    .parent()
                    .is_some_and(|parent| parent.join("Cargo.toml").is_file())
            {
                return false;
            }
            // Prune ephemeral `.atman/worktrees` and `.atman/teleport-artifacts` subtrees.
            if let Ok(rel) = entry.path().strip_prefix(&root_for_filter) {
                let parts: Vec<_> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect();
                if parts.len() == 2
                    && parts[0].eq_ignore_ascii_case(".atman")
                    && (parts[1].eq_ignore_ascii_case("worktrees")
                        || parts[1].eq_ignore_ascii_case("teleport-artifacts"))
                {
                    return false;
                }
            }
            true
        });

    let mut manifest = Vec::new();
    let mut excluded_sensitive_paths = Vec::new();
    let mut blob_paths: HashMap<String, PathBuf> = HashMap::new();
    let mut total_bytes: u64 = 0;
    let mut sized_files: Vec<(u64, String)> = Vec::new();

    for item in builder.build() {
        let entry = match item {
            Ok(e) => e,
            Err(_) => continue,
        };
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let abs_path = entry.path();
        let Ok(rel) = abs_path.strip_prefix(&canonical_root) else {
            continue;
        };
        let rel_slash = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if rel_slash.is_empty() {
            continue;
        }

        // Skip `.atman/worktrees` and `.atman/teleport-artifacts` quietly without flagging as secret.
        if rel_slash.starts_with(".atman/worktrees/")
            || rel_slash.starts_with(".atman/teleport-artifacts/")
        {
            continue;
        }

        if is_sensitive_teleport_path(&rel_slash) {
            excluded_sensitive_paths.push(rel_slash);
            continue;
        }

        let meta = std::fs::metadata(abs_path)
            .with_context(|| format!("stat `{}`", abs_path.display()))?;
        let size = meta.len();
        total_bytes = total_bytes.saturating_add(size);
        sized_files.push((size, rel_slash.clone()));
        if total_bytes > max_workspace_bytes {
            sized_files.sort_by_key(|(sz, _)| std::cmp::Reverse(*sz));
            let top5 = sized_files
                .into_iter()
                .take(5)
                .map(|(sz, p)| format!("{p} ({:.2} MiB)", sz as f64 / (1024.0 * 1024.0)))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "workspace size >= {:.2} MiB exceeds teleport budget {:.2} MiB; add large artifacts to .gitignore. Top files so far: {top5}",
                total_bytes as f64 / (1024.0 * 1024.0),
                max_workspace_bytes as f64 / (1024.0 * 1024.0),
            );
        }

        let bytes =
            std::fs::read(abs_path).with_context(|| format!("read `{}`", abs_path.display()))?;
        let digest = blake3::hash(&bytes).to_hex().to_string();
        let executable = is_executable(&meta);

        blob_paths
            .entry(digest.clone())
            .or_insert_with(|| abs_path.to_path_buf());
        manifest.push(TeleportFileEntry {
            rel_path: rel_slash,
            blake3: digest,
            size: bytes.len() as u64,
            executable,
        });
    }

    excluded_sensitive_paths.extend(pruned_sensitive.lock().unwrap().drain(..));
    manifest.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    excluded_sensitive_paths.sort();
    excluded_sensitive_paths.dedup();

    Ok(WorkspaceSnapshot {
        project_slug: derive_project_slug(&canonical_root),
        root: canonical_root,
        total_bytes,
        manifest,
        excluded_sensitive_paths,
        blob_paths,
    })
}

/// Read and base64-encode only the blobs requested by `missing_hashes`.
pub fn pack_missing_blobs(
    snapshot: &WorkspaceSnapshot,
    missing_hashes: &[String],
) -> Result<Vec<TeleportBlobPayload>> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(missing_hashes.len());
    for hash in missing_hashes {
        if !seen.insert(hash.as_str()) {
            continue;
        }
        let path = snapshot
            .blob_paths
            .get(hash)
            .with_context(|| format!("missing local blob for hash `{hash}`"))?;
        let bytes =
            std::fs::read(path).with_context(|| format!("read blob `{}`", path.display()))?;
        let actual = blake3::hash(&bytes).to_hex().to_string();
        ensure!(
            actual == *hash,
            "workspace file `{}` changed during snapshot packing; retry offload",
            path.display()
        );
        out.push(TeleportBlobPayload {
            blake3: hash.clone(),
            content_b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        });
    }
    Ok(out)
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_filter_blocks_secrets_and_allows_env_templates() {
        assert!(is_sensitive_teleport_path(".env"));
        assert!(is_sensitive_teleport_path("config/.env.production"));
        assert!(is_sensitive_teleport_path(".local/hosts.toml"));
        assert!(is_sensitive_teleport_path("certs/server.key"));
        assert!(is_sensitive_teleport_path("keys/id_ed25519"));
        assert!(!is_sensitive_teleport_path(".env.example"));
        assert!(!is_sensitive_teleport_path("src/main.rs"));
        assert!(!is_sensitive_teleport_path("keys/id_ed25519.pub"));
    }

    #[test]
    fn snapshot_rejects_oversized_workspace_before_reading() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.bin"), vec![0u8; 4096]).unwrap();
        let err = build_workspace_snapshot(dir.path(), 1024).unwrap_err();
        assert!(err.to_string().contains("exceeds teleport budget"));
    }

    #[test]
    fn snapshot_prunes_ignored_and_sensitive_subtrees_before_walking() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Rust workspace root (`Cargo.toml` present) + legitimate `src/target/mod.rs` source module!
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers=[\"subcrate\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src/target")).unwrap();
        std::fs::write(root.join("src/target/mod.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::create_dir_all(root.join("subcrate/src")).unwrap();
        std::fs::write(root.join("subcrate/Cargo.toml"), "[package]\nname=\"s\"\n").unwrap();
        std::fs::write(root.join("subcrate/src/lib.rs"), "pub fn sub() {}\n").unwrap();

        // Huge files inside pruned subtrees that would blow the 4 KiB budget if walked!
        for pruned_dir in [
            ".git/objects",
            ".local/cache",
            ".atman/worktrees/wt1",
            ".atman/teleport-artifacts/run1",
            "target/debug",
            "subcrate/target/release",
            "web/node_modules/pkg",
        ] {
            let full = root.join(pruned_dir);
            std::fs::create_dir_all(&full).unwrap();
            std::fs::write(full.join("huge.bin"), vec![1u8; 64 * 1024]).unwrap();
        }

        let snap = build_workspace_snapshot(root, 4096).expect("pruned subtrees must not count");
        let paths: Vec<&str> = snap.manifest.iter().map(|e| e.rel_path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "Cargo.toml",
                "src/target/mod.rs",
                "subcrate/Cargo.toml",
                "subcrate/src/lib.rs",
            ]
        );
        assert!(
            snap.excluded_sensitive_paths.contains(&".local".to_owned()),
            "pruned .local dir should be noted in excluded_sensitive_paths: {:?}",
            snap.excluded_sensitive_paths
        );

        // Non-Rust workspace without root `Cargo.toml` keeps its tracked top-level `target/` dir!
        let non_rust = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(non_rust.path().join("target")).unwrap();
        std::fs::write(non_rust.path().join("target/config.yaml"), "env: prod\n").unwrap();
        let non_rust_snap = build_workspace_snapshot(non_rust.path(), 4096).unwrap();
        assert!(
            non_rust_snap
                .manifest
                .iter()
                .any(|e| e.rel_path == "target/config.yaml"),
            "non-Rust top-level target/ must not be pruned: {:?}",
            non_rust_snap.manifest
        );

        // `validate_safe_rel_path` rejects backslashes on all platforms.
        assert!(validate_safe_rel_path("src\\main.rs").is_err());
    }
}
