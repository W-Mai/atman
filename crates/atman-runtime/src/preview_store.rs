//! Shared on-disk store for Atman artifact previews (`preview.push`).
//!
//! Both the `preview.push` tool, the standalone `atman preview serve` HTTP UI, and the main
//! `atman-daemon` JSON-RPC endpoints read and write through this store so pushed artifacts
//! (`markdown`, `mermaid`, `html`, `image`, `diff`) are immediately available inline inside
//! Web UI, Paired Mobile, and external browsers without needing a localhost HTTP hop.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_PREVIEW_BYTES: usize = 1_000_000;

static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn write_lock() -> &'static Mutex<()> {
    WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewStoreErrorKind {
    Invalid,
    NotFound,
    Conflict,
    Internal,
}

#[derive(Debug, Clone)]
pub struct PreviewStoreError {
    pub kind: PreviewStoreErrorKind,
    pub message: String,
}

impl PreviewStoreError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: PreviewStoreErrorKind::Invalid,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            kind: PreviewStoreErrorKind::NotFound,
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: PreviewStoreErrorKind::Conflict,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            kind: PreviewStoreErrorKind::Internal,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PreviewStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PreviewStoreError {}

pub type PreviewStoreResult<T> = Result<T, PreviewStoreError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviewProjectRecord {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub scope: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PreviewTopicRecord {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub blocks: Vec<PreviewBlockRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PreviewBlockRecord {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviewTopicSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub block_count: usize,
}

#[derive(Debug, Clone)]
pub struct PreviewStore {
    preview_root: PathBuf,
    data_dir: Option<PathBuf>,
}

impl PreviewStore {
    pub fn from_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            preview_root: data_dir.join("preview"),
            data_dir: Some(data_dir),
        }
    }

    pub fn with_roots(preview_root: impl Into<PathBuf>, data_dir: Option<PathBuf>) -> Self {
        Self {
            preview_root: preview_root.into(),
            data_dir,
        }
    }

    pub fn preview_root(&self) -> &Path {
        &self.preview_root
    }

    pub fn projects_file(&self) -> PathBuf {
        self.preview_root.join("projects.json")
    }

    pub fn list_projects(&self) -> PreviewStoreResult<Vec<PreviewProjectRecord>> {
        Ok(read_json(&self.projects_file())?.unwrap_or_default())
    }

    pub fn find_project(&self, project_id: &str) -> PreviewStoreResult<PreviewProjectRecord> {
        valid_id(project_id)?;
        self.list_projects()?
            .into_iter()
            .find(|project| project.id == project_id)
            .ok_or_else(|| PreviewStoreError::not_found("project not found"))
    }

    pub fn find_project_by_root(
        &self,
        project_root: &Path,
    ) -> PreviewStoreResult<Option<PreviewProjectRecord>> {
        let canonical =
            std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
        Ok(self
            .list_projects()?
            .into_iter()
            .find(|project| project.path == canonical || project.path == project_root))
    }

    pub fn register_project(
        &self,
        abs_path: &Path,
        hint_slug: Option<&str>,
    ) -> PreviewStoreResult<PreviewProjectRecord> {
        let path = std::fs::canonicalize(abs_path)
            .map_err(|error| PreviewStoreError::invalid(error.to_string()))?;
        if !path.is_dir() {
            return Err(PreviewStoreError::invalid("abs_path must be a directory"));
        }
        let name = hint_slug
            .filter(|slug| !slug.is_empty())
            .unwrap_or_else(|| {
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("project")
            });
        let slug = safe_slug(name);
        let fingerprint = crate::session_meta::fingerprint_from_root(&path);
        let id = format!("{slug}-{}", &fingerprint[..8]);
        let scope = self.resolve_scope(&path)?;
        let candidate = PreviewProjectRecord {
            id,
            name: name.to_string(),
            path,
            scope,
        };
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let mut projects = self.list_projects()?;
        let saved = upsert_project(&mut projects, candidate)?;
        write_json(&self.projects_file(), &projects)?;
        Ok(saved)
    }

    pub fn list_topics(&self, project_id: &str) -> PreviewStoreResult<Vec<PreviewTopicSummary>> {
        let project = self.find_project(project_id)?;
        let mut topics = read_topics(&project)?;
        topics.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(topics
            .into_iter()
            .map(|topic| PreviewTopicSummary {
                id: topic.id,
                title: topic.title,
                updated_at: topic.updated_at,
                block_count: topic.blocks.len(),
            })
            .collect())
    }

    pub fn register_topic(
        &self,
        project_id: &str,
        topic_id: &str,
        title: &str,
    ) -> PreviewStoreResult<PreviewTopicRecord> {
        valid_id(topic_id)?;
        if title.trim().is_empty() || title.len() > 240 {
            return Err(PreviewStoreError::invalid("title must be 1-240 bytes"));
        }
        let project = self.find_project(project_id)?;
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let path = topic_path(&project, topic_id);
        let now = chrono::Utc::now().to_rfc3339();
        let mut topic = read_json::<PreviewTopicRecord>(&path)?.unwrap_or(PreviewTopicRecord {
            id: topic_id.to_string(),
            title: title.to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
            blocks: Vec::new(),
        });
        topic.title = title.to_string();
        topic.updated_at = now;
        write_json(&path, &topic)?;
        Ok(topic)
    }

    pub fn read_topic(
        &self,
        project_id: &str,
        topic_id: &str,
    ) -> PreviewStoreResult<Option<PreviewTopicRecord>> {
        valid_id(topic_id)?;
        let project = self.find_project(project_id)?;
        read_json(&topic_path(&project, topic_id))
    }

    pub fn read_block(
        &self,
        project_id: &str,
        topic_id: &str,
        block_id: &str,
    ) -> PreviewStoreResult<Option<(PreviewTopicRecord, PreviewBlockRecord)>> {
        valid_id(topic_id)?;
        valid_id(block_id)?;
        let Some(topic) = self.read_topic(project_id, topic_id)? else {
            return Ok(None);
        };
        let Some(block) = topic.blocks.iter().find(|b| b.id == block_id).cloned() else {
            return Ok(None);
        };
        Ok(Some((topic, block)))
    }

    pub fn push_block(
        &self,
        project_id: &str,
        topic_id: &str,
        mut payload: Value,
    ) -> PreviewStoreResult<(PreviewBlockRecord, usize)> {
        valid_id(topic_id)?;
        let project = self.find_project(project_id)?;
        let kind = payload["kind"]
            .as_str()
            .ok_or_else(|| PreviewStoreError::invalid("kind is required"))?
            .to_string();
        validate_block(&mut payload, &kind, &project)?;
        let _guard = write_lock().lock().unwrap_or_else(|e| e.into_inner());
        let path = topic_path(&project, topic_id);
        let Some(mut topic) = read_json::<PreviewTopicRecord>(&path)? else {
            return Err(PreviewStoreError::not_found("topic not found"));
        };
        let id = format!("blk_{}", uuid::Uuid::now_v7().simple());
        let now = chrono::Utc::now().to_rfc3339();
        let record = PreviewBlockRecord {
            id,
            created_at: now.clone(),
            kind,
            payload,
        };
        topic.blocks.push(record.clone());
        topic.updated_at = now;
        let position = topic.blocks.len() - 1;
        write_json(&path, &topic)?;
        Ok((record, position))
    }

    /// Convenience single-step write used directly by `preview.push` for local hosts:
    /// registers/reuses project, creates/updates topic, validates and appends the block.
    pub fn push_local_artifact(
        &self,
        abs_path: &Path,
        hint_slug: Option<&str>,
        topic_id: &str,
        title: &str,
        payload: Value,
    ) -> PreviewStoreResult<(
        PreviewProjectRecord,
        PreviewTopicRecord,
        PreviewBlockRecord,
        usize,
    )> {
        let project = self.register_project(abs_path, hint_slug)?;
        let topic = self.register_topic(&project.id, topic_id, title)?;
        let (block, position) = self.push_block(&project.id, &topic.id, payload)?;
        Ok((project, topic, block, position))
    }

    fn resolve_scope(&self, path: &Path) -> PreviewStoreResult<PathBuf> {
        if let Some(data_dir) = &self.data_dir {
            if let Ok(hub) = crate::config_hub::ConfigHub::global()
                && let Ok(scope) = crate::storage::resolve_project_scope_with(&hub, path, data_dir)
            {
                return Ok(scope);
            }
            return crate::storage::resolve_project_storage_root(
                path,
                &crate::storage::StorageConfig::default(),
                data_dir,
            )
            .map_err(|error| PreviewStoreError::internal(error.to_string()));
        }
        crate::storage::resolve_project_scope_for(path)
            .map_err(|error| PreviewStoreError::internal(error.to_string()))
    }
}

pub fn valid_id(id: &str) -> PreviewStoreResult<()> {
    if id.is_empty()
        || id.len() > 100
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(PreviewStoreError::invalid(
            "id must use letters, digits, '-' or '_'",
        ));
    }
    Ok(())
}

pub fn safe_slug(name: &str) -> String {
    let slug = name
        .chars()
        .take(40)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "project".into()
    } else {
        trimmed.into()
    }
}

pub fn topic_path(project: &PreviewProjectRecord, id: &str) -> PathBuf {
    project
        .scope
        .join("preview/topics")
        .join(format!("{id}.json"))
}

fn upsert_project(
    projects: &mut Vec<PreviewProjectRecord>,
    mut project: PreviewProjectRecord,
) -> PreviewStoreResult<PreviewProjectRecord> {
    if let Some(existing) = projects
        .iter_mut()
        .find(|existing| existing.path == project.path)
    {
        project.id = existing.id.clone();
        *existing = project.clone();
        return Ok(project);
    }
    if projects.iter().any(|existing| existing.id == project.id) {
        return Err(PreviewStoreError::conflict("project id collision"));
    }
    projects.push(project.clone());
    Ok(project)
}

fn read_topics(project: &PreviewProjectRecord) -> PreviewStoreResult<Vec<PreviewTopicRecord>> {
    let dir = project.scope.join("preview/topics");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut topics = Vec::new();
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|ext| ext == "json")
            && let Some(topic) = read_json(&entry.path())?
        {
            topics.push(topic);
        }
    }
    Ok(topics)
}

fn validate_block(
    payload: &mut Value,
    kind: &str,
    project: &PreviewProjectRecord,
) -> PreviewStoreResult<()> {
    match kind {
        "markdown" => {
            require_text(payload, "content")?;
        }
        "mermaid" => {
            require_text(payload, "source")?;
        }
        "html" => {
            require_text(payload, "fragment")?;
        }
        "image" => {
            let image = require_text(payload, "image_base64")?;
            if image.len() > MAX_PREVIEW_BYTES {
                return Err(PreviewStoreError::invalid("image too large"));
            }
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(image)
                .map_err(|_| PreviewStoreError::invalid("image_base64 is invalid"))?;
            let media = payload["media_type"].as_str().unwrap_or("image/png");
            if !["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&media) {
                return Err(PreviewStoreError::invalid("unsupported image media_type"));
            }
        }
        "diff" => {
            if payload["mode"] == "commit_diff" {
                let sha = require_text(payload, "commit_sha")?;
                let repo = require_text(payload, "repo_path")?;
                if sha.len() < 7 || sha.len() > 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(PreviewStoreError::invalid(
                        "commit_sha must be a hex object id",
                    ));
                }
                let path = std::fs::canonicalize(repo)
                    .map_err(|error| PreviewStoreError::invalid(error.to_string()))?;
                if !path.starts_with(&project.path) {
                    return Err(PreviewStoreError::invalid(
                        "repo_path must be inside the registered project",
                    ));
                }
                let output = crate::platform::with_process_creation(|| {
                    std::process::Command::new("git")
                        .arg("-C")
                        .arg(&path)
                        .arg("show")
                        .arg("--format=")
                        .arg("--no-ext-diff")
                        .arg("--no-textconv")
                        .arg(sha)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                })
                .and_then(|child| child.wait_with_output())
                .map_err(|error| PreviewStoreError::internal(error.to_string()))?;
                if !output.status.success() || output.stdout.len() > MAX_PREVIEW_BYTES {
                    return Err(PreviewStoreError::invalid(
                        "commit diff unavailable or too large",
                    ));
                }
                payload["patch_text"] =
                    Value::String(String::from_utf8_lossy(&output.stdout).into_owned());
            } else {
                require_text(payload, "patch_text")?;
            }
        }
        _ => return Err(PreviewStoreError::invalid("unsupported block kind")),
    }
    Ok(())
}

fn require_text<'a>(payload: &'a Value, name: &str) -> PreviewStoreResult<&'a str> {
    payload[name]
        .as_str()
        .ok_or_else(|| PreviewStoreError::invalid(format!("{name} is required")))
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> PreviewStoreResult<Option<T>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(PreviewStoreError::internal(error.to_string())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| PreviewStoreError::internal(error.to_string()))
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> PreviewStoreResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| PreviewStoreError::internal(error.to_string()))?;
    }
    let bytes = serde_json::to_vec(value)
        .map_err(|error| PreviewStoreError::internal(error.to_string()))?;
    crate::platform::atomic_replace(path, &bytes)
        .map_err(|error| PreviewStoreError::internal(error.to_string()))
}
