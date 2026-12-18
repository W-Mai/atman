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
            let has_rich = payload
                .get("widgets")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
                || payload
                    .get("controls")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
            if has_rich {
                if payload.get("content").is_none_or(Value::is_null) {
                    payload["content"] = Value::String(String::new());
                } else {
                    require_text(payload, "content")?;
                }
            } else {
                require_text(payload, "content")?;
            }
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
    if let Some(raw_controls) = payload.get("controls")
        && !raw_controls.is_null()
    {
        let parsed = parse_preview_controls(raw_controls)?;
        payload["controls"] =
            serde_json::to_value(&parsed).map_err(|e| PreviewStoreError::invalid(e.to_string()))?;
    }
    if let Some(raw_widgets) = payload.get("widgets")
        && !raw_widgets.is_null()
    {
        let parsed = parse_preview_widgets(raw_widgets)?;
        payload["widgets"] =
            serde_json::to_value(&parsed).map_err(|e| PreviewStoreError::invalid(e.to_string()))?;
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

// ============================================================================
// Shared Foundation B: Capability-Scoped Preview Controls & Schema Validation
// ============================================================================

pub const MAX_PREVIEW_INTERACTION_PAYLOAD_BYTES: usize = 64 * 1024;
const PREVIEW_TOKEN_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const RATE_LIMIT_CAPACITY: f64 = 5.0;
const RATE_LIMIT_REFILL_PER_SEC: f64 = 2.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewInteractionDelivery {
    #[default]
    NextTurn,
    AtBoundary,
}

impl PreviewInteractionDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NextTurn => "next_turn",
            Self::AtBoundary => "at_boundary",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewFieldKind {
    Confirm {
        #[serde(default)]
        default: bool,
    },
    SingleSelect {
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
    MultiSelect {
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<usize>,
    },
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default)]
        multiline: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
    Number {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<f64>,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewControlField {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "label")]
    pub prompt: Option<String>,
    /// Defaults to `true` for backwards compatibility; set `required: false` for optional fields.
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(flatten)]
    pub kind: PreviewFieldKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewControlSpec {
    pub action: String,
    pub label: String,
    #[serde(default)]
    pub delivery: PreviewInteractionDelivery,
    #[serde(default)]
    pub fields: Vec<PreviewControlField>,
}

fn default_hundred() -> f64 {
    100.0
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewWidgetTone {
    #[default]
    Neutral,
    Accent,
    Success,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewKpiItem {
    pub label: String,
    pub value: String,
    #[serde(default)]
    pub tone: PreviewWidgetTone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewChecklistStatus {
    #[default]
    Pending,
    Running,
    Done,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreviewChecklistItem {
    pub label: String,
    #[serde(default)]
    pub status: PreviewChecklistStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Declarative inline document-stream widgets rendered natively in TUI and Web UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewWidgetSpec {
    Kpi {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        items: Vec<PreviewKpiItem>,
    },
    Progress {
        #[serde(alias = "title")]
        label: String,
        value: f64,
        #[serde(default = "default_hundred")]
        max: f64,
        #[serde(default)]
        tone: PreviewWidgetTone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Checklist {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        items: Vec<PreviewChecklistItem>,
    },
}

pub fn parse_preview_widgets(raw: &Value) -> PreviewStoreResult<Vec<PreviewWidgetSpec>> {
    let Some(arr) = raw.as_array() else {
        return Err(PreviewStoreError::invalid("widgets must be an array"));
    };
    if arr.len() > 12 {
        return Err(PreviewStoreError::invalid(
            "widgets may contain at most 12 entries",
        ));
    }
    let mut specs = Vec::with_capacity(arr.len());
    for entry in arr {
        let mut normalized = entry.clone();
        if let Some(obj) = normalized.as_object_mut()
            && obj.get("kind").and_then(Value::as_str) == Some("progress")
            && obj.contains_key("label")
            && obj.contains_key("title")
        {
            let label_is_empty = obj
                .get("label")
                .is_some_and(|v| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()));
            if label_is_empty {
                obj.remove("label");
            } else if obj
                .get("label")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
            {
                obj.remove("title");
            }
        }
        let mut spec: PreviewWidgetSpec = serde_json::from_value(normalized)
            .map_err(|e| PreviewStoreError::invalid(format!("invalid widget spec: {e}")))?;
        match &mut spec {
            PreviewWidgetSpec::Kpi { title, items } => {
                if let Some(t) = title {
                    let trimmed = t.trim();
                    if trimmed.is_empty() {
                        *title = None;
                    } else if trimmed.len() > 120 {
                        return Err(PreviewStoreError::invalid(
                            "kpi widget title must be <= 120 bytes",
                        ));
                    } else {
                        *t = trimmed.to_owned();
                    }
                }
                if items.is_empty() || items.len() > 12 {
                    return Err(PreviewStoreError::invalid(
                        "kpi widget must have 1..=12 items",
                    ));
                }
                for item in items.iter_mut() {
                    item.label = item.label.trim().to_owned();
                    item.value = item.value.trim().to_owned();
                    if item.label.is_empty() || item.value.is_empty() {
                        return Err(PreviewStoreError::invalid(
                            "kpi item label and value must be non-empty",
                        ));
                    }
                    if item.label.len() > 80 || item.value.len() > 80 {
                        return Err(PreviewStoreError::invalid(
                            "kpi item label/value must be <= 80 bytes",
                        ));
                    }
                    if let Some(note) = &mut item.note {
                        let trimmed = note.trim();
                        if trimmed.is_empty() {
                            item.note = None;
                        } else {
                            *note = trimmed.chars().take(120).collect();
                        }
                    }
                }
            }
            PreviewWidgetSpec::Progress {
                label,
                value,
                max,
                note,
                ..
            } => {
                *label = label.trim().to_owned();
                if label.is_empty() || label.len() > 120 {
                    return Err(PreviewStoreError::invalid(
                        "progress widget label must be 1..=120 bytes",
                    ));
                }
                if !value.is_finite() || !max.is_finite() || *max <= 0.0 || *value < 0.0 {
                    return Err(PreviewStoreError::invalid(
                        "progress widget requires finite value >= 0 and max > 0",
                    ));
                }
                if let Some(n) = note {
                    let trimmed = n.trim();
                    if trimmed.is_empty() {
                        *note = None;
                    } else {
                        *n = trimmed.chars().take(120).collect();
                    }
                }
            }
            PreviewWidgetSpec::Checklist { title, items } => {
                if let Some(t) = title {
                    let trimmed = t.trim();
                    if trimmed.is_empty() {
                        *title = None;
                    } else if trimmed.len() > 120 {
                        return Err(PreviewStoreError::invalid(
                            "checklist widget title must be <= 120 bytes",
                        ));
                    } else {
                        *t = trimmed.to_owned();
                    }
                }
                if items.is_empty() || items.len() > 12 {
                    return Err(PreviewStoreError::invalid(
                        "checklist widget must have 1..=12 items",
                    ));
                }
                for item in items.iter_mut() {
                    item.label = item.label.trim().to_owned();
                    if item.label.is_empty() || item.label.len() > 160 {
                        return Err(PreviewStoreError::invalid(
                            "checklist item label must be 1..=160 bytes",
                        ));
                    }
                    if let Some(n) = &mut item.note {
                        let trimmed = n.trim();
                        if trimmed.is_empty() {
                            item.note = None;
                        } else {
                            *n = trimmed.chars().take(120).collect();
                        }
                    }
                }
            }
        }
        specs.push(spec);
    }
    Ok(specs)
}

pub fn extract_block_widgets(payload: &Value) -> Vec<PreviewWidgetSpec> {
    payload
        .get("widgets")
        .and_then(|v| parse_preview_widgets(v).ok())
        .unwrap_or_default()
}

fn valid_control_ident(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn parse_preview_controls(raw: &Value) -> PreviewStoreResult<Vec<PreviewControlSpec>> {
    let arr = raw
        .as_array()
        .ok_or_else(|| PreviewStoreError::invalid("controls must be an array"))?;
    if arr.len() > 24 {
        return Err(PreviewStoreError::invalid(
            "controls cannot exceed 24 actions per preview block",
        ));
    }
    let mut specs: Vec<PreviewControlSpec> = serde_json::from_value(raw.clone())
        .map_err(|e| PreviewStoreError::invalid(format!("invalid controls schema: {e}")))?;
    let mut seen_actions = std::collections::HashSet::new();
    for spec in &mut specs {
        spec.action = spec.action.trim().to_owned();
        spec.label = spec.label.trim().to_owned();
        if !valid_control_ident(&spec.action) {
            return Err(PreviewStoreError::invalid(format!(
                "invalid control action identifier `{}`",
                spec.action
            )));
        }
        if spec.label.is_empty() || spec.label.len() > 160 {
            return Err(PreviewStoreError::invalid(format!(
                "control `{}` requires a non-empty label (<= 160 bytes)",
                spec.action
            )));
        }
        if !seen_actions.insert(spec.action.clone()) {
            return Err(PreviewStoreError::invalid(format!(
                "duplicate control action `{}`",
                spec.action
            )));
        }
        if spec.fields.len() > 24 {
            return Err(PreviewStoreError::invalid(format!(
                "control `{}` cannot exceed 24 fields",
                spec.action
            )));
        }
        let mut seen_fields = std::collections::HashSet::new();
        for field in &mut spec.fields {
            field.name = field.name.trim().to_owned();
            if !valid_control_ident(&field.name) {
                return Err(PreviewStoreError::invalid(format!(
                    "invalid field name `{}` on control `{}`",
                    field.name, spec.action
                )));
            }
            if !seen_fields.insert(field.name.clone()) {
                return Err(PreviewStoreError::invalid(format!(
                    "duplicate field `{}` on control `{}`",
                    field.name, spec.action
                )));
            }
            match &mut field.kind {
                PreviewFieldKind::SingleSelect { options, .. }
                | PreviewFieldKind::MultiSelect { options, .. } => {
                    let mut seen_opts = std::collections::HashSet::new();
                    options.retain(|opt| !opt.is_empty() && seen_opts.insert(opt.clone()));
                    if options.is_empty() || options.len() > 48 {
                        return Err(PreviewStoreError::invalid(format!(
                            "field `{}` options must contain 1..=48 unique non-empty entries",
                            field.name
                        )));
                    }
                }
                PreviewFieldKind::Number { min, max, .. } => {
                    if let (Some(lo), Some(hi)) = (min, max)
                        && (!lo.is_finite() || !hi.is_finite() || lo > hi)
                    {
                        return Err(PreviewStoreError::invalid(format!(
                            "field `{}` has invalid min/max bounds",
                            field.name
                        )));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(specs)
}

pub fn extract_block_controls(payload: &Value) -> Vec<PreviewControlSpec> {
    payload
        .get("controls")
        .and_then(|v| parse_preview_controls(v).ok())
        .unwrap_or_default()
}

fn preview_token_secret() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        key
    })
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn compute_preview_token_mac(
    host_generation: &str,
    session_id: uuid::Uuid,
    instance_id: uuid::Uuid,
    project_id: &str,
    topic_id: &str,
    block_id: &str,
    expires_ms: u64,
) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new_keyed(preview_token_secret());
    hasher.update(b"atman:preview-capability:v1:");
    hasher.update(host_generation.as_bytes());
    hasher.update(b":");
    hasher.update(session_id.as_bytes());
    hasher.update(instance_id.as_bytes());
    hasher.update(project_id.as_bytes());
    hasher.update(b"/");
    hasher.update(topic_id.as_bytes());
    hasher.update(b"/");
    hasher.update(block_id.as_bytes());
    hasher.update(&expires_ms.to_le_bytes());
    hasher.finalize()
}

/// Issue a short-lived capability token binding `(host_generation, flow, project_id, topic_id, block_id)`.
pub fn issue_preview_interaction_token(
    host_generation: &str,
    session_id: uuid::Uuid,
    instance_id: uuid::Uuid,
    project_id: &str,
    topic_id: &str,
    block_id: &str,
) -> String {
    let expires_ms = now_unix_ms().saturating_add(PREVIEW_TOKEN_TTL_MS);
    let mac = compute_preview_token_mac(
        host_generation,
        session_id,
        instance_id,
        project_id,
        topic_id,
        block_id,
        expires_ms,
    );
    format!("{expires_ms}.{}", mac.to_hex())
}

/// Verify a preview capability token in constant time (via `blake3::Hash` equality) and check expiry.
pub fn verify_preview_interaction_token(
    token: &str,
    host_generation: &str,
    session_id: uuid::Uuid,
    instance_id: uuid::Uuid,
    project_id: &str,
    topic_id: &str,
    block_id: &str,
) -> PreviewStoreResult<()> {
    let Some((exp_str, hex_mac)) = token.trim().split_once('.') else {
        return Err(PreviewStoreError::invalid(
            "Malformed preview capability token",
        ));
    };
    let expires_ms: u64 = exp_str
        .parse()
        .map_err(|_| PreviewStoreError::invalid("Invalid preview capability token timestamp"))?;
    if now_unix_ms() > expires_ms {
        return Err(PreviewStoreError::conflict(
            "Preview capability token expired; reload the preview block",
        ));
    }
    let provided = blake3::Hash::from_hex(hex_mac)
        .map_err(|_| PreviewStoreError::invalid("Invalid preview capability token signature"))?;
    let expected = compute_preview_token_mac(
        host_generation,
        session_id,
        instance_id,
        project_id,
        topic_id,
        block_id,
        expires_ms,
    );
    // `blake3::Hash::eq` uses constant_time_eq internally.
    if provided != expected {
        return Err(PreviewStoreError::invalid(
            "Preview capability token does not match target Flow or block",
        ));
    }
    Ok(())
}

struct TokenBucket {
    tokens: f64,
    last_refill: std::time::Instant,
}

type RateBucketKey = (uuid::Uuid, uuid::Uuid, String);
type RateBucketMap = std::collections::HashMap<RateBucketKey, TokenBucket>;

/// Enforce 2 req/s (burst 5) per `(session_id, instance_id, block_id)`.
pub fn check_preview_rate_limit(
    session_id: uuid::Uuid,
    instance_id: uuid::Uuid,
    block_id: &str,
) -> PreviewStoreResult<()> {
    static BUCKETS: OnceLock<Mutex<RateBucketMap>> = OnceLock::new();
    let map = BUCKETS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap();
    if guard.len() > 2048 {
        let cutoff = std::time::Instant::now() - std::time::Duration::from_secs(60);
        guard.retain(|_, b| b.last_refill >= cutoff);
    }
    let now = std::time::Instant::now();
    let bucket = guard
        .entry((session_id, instance_id, block_id.to_owned()))
        .or_insert(TokenBucket {
            tokens: RATE_LIMIT_CAPACITY,
            last_refill: now,
        });
    let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
    bucket.tokens = (bucket.tokens + elapsed * RATE_LIMIT_REFILL_PER_SEC).min(RATE_LIMIT_CAPACITY);
    bucket.last_refill = now;
    if bucket.tokens < 1.0 {
        return Err(PreviewStoreError::conflict(
            "Preview interaction rate limit exceeded; wait a moment before sending again",
        ));
    }
    bucket.tokens -= 1.0;
    Ok(())
}

/// Validate `(action, payload)` against the block's declared `controls` whitelist and field types.
pub fn validate_preview_interaction(
    controls: &[PreviewControlSpec],
    action: &str,
    payload: &Value,
) -> PreviewStoreResult<PreviewInteractionDelivery> {
    if controls.is_empty() {
        return Err(PreviewStoreError::invalid(
            "Preview block does not declare interactive controls",
        ));
    }
    let encoded_len = serde_json::to_vec(payload)
        .map_err(|e| PreviewStoreError::invalid(e.to_string()))?
        .len();
    if encoded_len > MAX_PREVIEW_INTERACTION_PAYLOAD_BYTES {
        return Err(PreviewStoreError::invalid(
            "Preview interaction payload exceeds 64 KiB limit",
        ));
    }
    let spec = controls
        .iter()
        .find(|c| c.action == action.trim())
        .ok_or_else(|| {
            let allowed = controls
                .iter()
                .map(|c| c.action.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            PreviewStoreError::invalid(format!(
                "Action `{action}` is not permitted by this preview block's controls (allowed: {allowed})"
            ))
        })?;
    let obj = payload.as_object().ok_or_else(|| {
        PreviewStoreError::invalid("Preview interaction payload must be a JSON object")
    })?;
    for field in &spec.fields {
        let Some(val) = obj.get(&field.name).filter(|v| !v.is_null()) else {
            if !field.required {
                continue;
            }
            return Err(PreviewStoreError::invalid(format!(
                "Missing required field `{}` for action `{}`",
                field.name, spec.action
            )));
        };
        match &field.kind {
            PreviewFieldKind::Confirm { .. } => {
                if !val.is_boolean() {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be a boolean",
                        field.name
                    )));
                }
            }
            PreviewFieldKind::SingleSelect { options, .. } => {
                let Some(s) = val.as_str() else {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be a string option",
                        field.name
                    )));
                };
                if !options.iter().any(|opt| opt == s) {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` value `{s}` is outside allowed options",
                        field.name
                    )));
                }
            }
            PreviewFieldKind::MultiSelect { options, min, max } => {
                let Some(arr) = val.as_array() else {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be an array of options",
                        field.name
                    )));
                };
                if let Some(lo) = min
                    && arr.len() < *lo
                {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` requires at least {lo} selection(s)",
                        field.name
                    )));
                }
                if let Some(hi) = max
                    && arr.len() > *hi
                {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` allows at most {hi} selection(s)",
                        field.name
                    )));
                }
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return Err(PreviewStoreError::invalid(format!(
                            "Field `{}` items must be strings",
                            field.name
                        )));
                    };
                    if !options.iter().any(|opt| opt == s) {
                        return Err(PreviewStoreError::invalid(format!(
                            "Field `{}` item `{s}` is outside allowed options",
                            field.name
                        )));
                    }
                }
            }
            PreviewFieldKind::Text { .. } => {
                if !val.is_string() {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be a string",
                        field.name
                    )));
                }
            }
            PreviewFieldKind::Number { min, max, .. } => {
                let Some(n) = val.as_f64().filter(|n| n.is_finite()) else {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be a finite number",
                        field.name
                    )));
                };
                if let Some(lo) = min
                    && n < *lo
                {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be >= {lo}",
                        field.name
                    )));
                }
                if let Some(hi) = max
                    && n > *hi
                {
                    return Err(PreviewStoreError::invalid(format!(
                        "Field `{}` must be <= {hi}",
                        field.name
                    )));
                }
            }
        }
    }
    Ok(spec.delivery)
}

/// Deterministically derive the durable inbox `DeliveryRequest.request_id` for a preview
/// interaction from `(session_id, instance_id, scope_id, request_id)` (where `scope_id` is
/// `block_id` when present, falling back to `topic_id`).
pub fn derive_preview_interaction_request_id(
    session_id: uuid::Uuid,
    instance_id: uuid::Uuid,
    scope_id: &str,
    request_id: uuid::Uuid,
) -> uuid::Uuid {
    let mut id_hasher = blake3::Hasher::new();
    id_hasher.update(b"atman:preview-interact:v1:");
    id_hasher.update(session_id.as_bytes());
    id_hasher.update(instance_id.as_bytes());
    id_hasher.update(scope_id.as_bytes());
    id_hasher.update(request_id.as_bytes());
    let mut derived_bytes = [0u8; 16];
    derived_bytes.copy_from_slice(&id_hasher.finalize().as_bytes()[..16]);
    derived_bytes[6] = (derived_bytes[6] & 0x0f) | 0x50;
    derived_bytes[8] = (derived_bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(derived_bytes)
}

/// Build the canonical JSON content object persisted inside
/// `InboxPayload::Internal { kind: "preview_interaction", content }`.
pub fn build_preview_interaction_content(
    project_id: Option<&str>,
    topic_id: &str,
    topic_title: &str,
    block_id: Option<&str>,
    request_id: uuid::Uuid,
    action: &str,
    payload: Value,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("kind".into(), Value::String("preview_interaction".into()));
    obj.insert("request_id".into(), Value::String(request_id.to_string()));
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("project_id".into(), Value::String(pid.to_owned()));
    }
    obj.insert("topic_id".into(), Value::String(topic_id.to_owned()));
    obj.insert("topic_title".into(), Value::String(topic_title.to_owned()));
    if let Some(bid) = block_id.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("block_id".into(), Value::String(bid.to_owned()));
    }
    obj.insert("action".into(), Value::String(action.trim().to_owned()));
    obj.insert("payload".into(), payload);
    Value::Object(obj)
}

/// Format a native (`kind == "preview_interaction"`) or legacy (`type == "preview_interaction"`)
/// preview interaction JSON object into a concise single-line queue/history summary.
pub fn format_preview_interaction_summary(value: &Value) -> Option<String> {
    let obj = value.as_object()?;
    let is_native = obj.get("kind").and_then(Value::as_str) == Some("preview_interaction");
    let is_legacy = obj.get("type").and_then(Value::as_str) == Some("preview_interaction");
    if !is_native && !is_legacy {
        return None;
    }
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("interact");
    let non_empty_str = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let topic = non_empty_str("topic_title")
        .or_else(|| non_empty_str("title"))
        .or_else(|| non_empty_str("topic_id"));
    let mut summary = match topic {
        Some(topic) => format!("{action} · {topic}"),
        None => action.to_owned(),
    };
    if let Some(payload) = obj.get("payload").and_then(Value::as_object)
        && !payload.is_empty()
    {
        let mut parts = Vec::with_capacity(payload.len());
        for (key, val) in payload {
            let formatted = format_compact_payload_value(val);
            parts.push(format!("{key}={formatted}"));
        }
        if !parts.is_empty() {
            summary.push_str(" · ");
            summary.push_str(&parts.join(", "));
        }
    }
    Some(summary)
}

/// Format a legacy TUI JSON preview interaction string (with optional `!nudge ` prefix)
/// into the same concise summary used for native `preview_interaction` payloads.
pub fn format_preview_interaction_summary_str(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let json_part = trimmed.strip_prefix("!nudge ").unwrap_or(trimmed).trim();
    if !json_part.starts_with('{') || !json_part.contains("\"preview_interaction\"") {
        return None;
    }
    let parsed: Value = serde_json::from_str(json_part).ok()?;
    format_preview_interaction_summary(&parsed)
}

fn format_compact_payload_value(val: &Value) -> String {
    match val {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let single: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut chars = single.chars();
            let head: String = chars.by_ref().take(32).collect();
            if chars.next().is_some() {
                format!("{head}…")
            } else {
                head
            }
        }
        Value::Array(arr) => arr
            .iter()
            .map(format_compact_payload_value)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "{…}".into(),
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;

    #[test]
    fn capability_token_and_schema_validation_enforce_scope_and_bounds() {
        let sid = uuid::Uuid::now_v7();
        let iid = uuid::Uuid::now_v7();
        let tok = issue_preview_interaction_token("gen-1", sid, iid, "proj", "top", "blk_1");
        assert!(
            verify_preview_interaction_token(&tok, "gen-1", sid, iid, "proj", "top", "blk_1")
                .is_ok()
        );
        // Wrong block_id or wrong flow must fail verification.
        assert!(
            verify_preview_interaction_token(&tok, "gen-1", sid, iid, "proj", "top", "blk_2")
                .is_err()
        );
        assert!(
            verify_preview_interaction_token(
                &tok,
                "gen-1",
                uuid::Uuid::now_v7(),
                iid,
                "proj",
                "top",
                "blk_1"
            )
            .is_err()
        );

        let controls = parse_preview_controls(&serde_json::json!([
            {
                "action": "apply_physics",
                "label": "Apply physics",
                "delivery": "next_turn",
                "fields": [
                    { "name": "stiffness", "kind": "number", "min": 50.0, "max": 800.0 },
                    { "name": "target", "kind": "single_select", "options": ["web", "mobile"] }
                ]
            }
        ]))
        .unwrap();

        assert_eq!(
            validate_preview_interaction(
                &controls,
                "apply_physics",
                &serde_json::json!({ "stiffness": 280.0, "target": "web" })
            )
            .unwrap(),
            PreviewInteractionDelivery::NextTurn
        );
        // Undeclared action rejected:
        assert!(
            validate_preview_interaction(&controls, "exec_shell", &serde_json::json!({})).is_err()
        );
        // Out-of-range number rejected:
        assert!(
            validate_preview_interaction(
                &controls,
                "apply_physics",
                &serde_json::json!({ "stiffness": 9999.0, "target": "web" })
            )
            .is_err()
        );

        // Optional fields can be omitted/null and duplicate select options are deduplicated:
        let optional_controls = parse_preview_controls(&serde_json::json!([
            {
                "action": "deploy",
                "label": "Deploy",
                "fields": [
                    { "name": "env", "kind": "single_select", "options": ["staging", "staging", "prod"] },
                    { "name": "note", "kind": "text", "required": false }
                ]
            }
        ]))
        .unwrap();
        match &optional_controls[0].fields[0].kind {
            PreviewFieldKind::SingleSelect { options, .. } => {
                assert_eq!(options, &["staging", "prod"]);
            }
            other => panic!("expected SingleSelect, got {other:?}"),
        }
        assert!(
            validate_preview_interaction(
                &optional_controls,
                "deploy",
                &serde_json::json!({ "env": "staging" })
            )
            .is_ok()
        );
        assert!(
            validate_preview_interaction(
                &optional_controls,
                "deploy",
                &serde_json::json!({ "env": "prod", "note": null })
            )
            .is_ok()
        );

        let widgets = parse_preview_widgets(&serde_json::json!([
            {
                "kind": "kpi",
                "title": "Build",
                "items": [
                    { "label": "Pass", "value": "42/42", "tone": "success" },
                    { "label": "P95", "value": "18ms", "tone": "accent" }
                ]
            },
            { "kind": "progress", "label": "Rollout", "value": 75, "max": 100, "tone": "accent" },
            {
                "kind": "checklist",
                "items": [
                    { "label": "Unit tests", "status": "done" },
                    { "label": "Canary deploy", "status": "running", "note": "us-east" }
                ]
            }
        ]))
        .unwrap();
        assert_eq!(widgets.len(), 3);
        assert!(
            parse_preview_widgets(
                &serde_json::json!([{"kind": "progress", "label": "bad", "value": -1, "max": 10}])
            )
            .is_err()
        );
    }

    #[test]
    fn progress_widget_accepts_title_as_label_alias() {
        let widgets = parse_preview_widgets(&serde_json::json!([
            { "kind": "progress", "title": "Build Pipeline", "value": 40, "max": 100, "tone": "accent" }
        ]))
        .unwrap();
        assert_eq!(widgets.len(), 1);
        match &widgets[0] {
            PreviewWidgetSpec::Progress {
                label, value, max, ..
            } => {
                assert_eq!(label, "Build Pipeline");
                assert_eq!(*value, 40.0);
                assert_eq!(*max, 100.0);
            }
            other => panic!("expected Progress, got {other:?}"),
        }
    }

    #[test]
    fn progress_widget_accepts_both_label_and_title_without_duplicate_field_error() {
        let widgets = parse_preview_widgets(&serde_json::json!([
            { "kind": "progress", "title": "Build", "label": "Compile", "value": 40 },
            { "kind": "progress", "title": "Fallback Title", "label": "   ", "value": 50 },
            { "kind": "progress", "title": "Null Fallback", "label": null, "value": 60 }
        ]))
        .unwrap();
        assert_eq!(widgets.len(), 3);
        match &widgets[0] {
            PreviewWidgetSpec::Progress { label, value, .. } => {
                assert_eq!(label, "Compile");
                assert_eq!(*value, 40.0);
            }
            other => panic!("expected Progress, got {other:?}"),
        }
        match &widgets[1] {
            PreviewWidgetSpec::Progress { label, .. } => assert_eq!(label, "Fallback Title"),
            other => panic!("expected Progress, got {other:?}"),
        }
        match &widgets[2] {
            PreviewWidgetSpec::Progress { label, .. } => assert_eq!(label, "Null Fallback"),
            other => panic!("expected Progress, got {other:?}"),
        }
    }

    #[test]
    fn preview_interaction_helpers_derive_deterministic_id_and_canonical_content() {
        let sid = uuid::Uuid::now_v7();
        let iid = uuid::Uuid::now_v7();
        let req = uuid::Uuid::now_v7();
        let d1 = derive_preview_interaction_request_id(sid, iid, "blk_1", req);
        let d2 = derive_preview_interaction_request_id(sid, iid, "blk_1", req);
        let d3 = derive_preview_interaction_request_id(sid, iid, "blk_2", req);
        assert_eq!(d1, d2);
        assert_ne!(d1, d3);
        assert_eq!(d1.get_version_num(), 5);

        let content = build_preview_interaction_content(
            Some("proj_1"),
            "tuner",
            "Threshold Tuner",
            Some("blk_1"),
            req,
            " tune_threshold ",
            serde_json::json!({ "threshold": 0.75 }),
        );
        assert_eq!(content["kind"], "preview_interaction");
        assert_eq!(content["request_id"], req.to_string());
        assert_eq!(content["project_id"], "proj_1");
        assert_eq!(content["topic_id"], "tuner");
        assert_eq!(content["topic_title"], "Threshold Tuner");
        assert_eq!(content["block_id"], "blk_1");
        assert_eq!(content["action"], "tune_threshold");
        assert_eq!(content["payload"]["threshold"], 0.75);
        assert_eq!(
            format_preview_interaction_summary(&content).as_deref(),
            Some("tune_threshold · Threshold Tuner · threshold=0.75")
        );

        let no_ids = build_preview_interaction_content(
            None,
            "demo",
            "Demo",
            None,
            req,
            "ping",
            serde_json::json!({}),
        );
        assert!(no_ids.get("project_id").is_none());
        assert!(no_ids.get("block_id").is_none());
        assert_eq!(
            format_preview_interaction_summary(&no_ids).as_deref(),
            Some("ping · Demo")
        );

        let blank_title = serde_json::json!({
            "kind": "preview_interaction",
            "topic_title": "   ",
            "topic_id": "tuner",
            "action": "apply",
            "payload": {}
        });
        assert_eq!(
            format_preview_interaction_summary(&blank_title).as_deref(),
            Some("apply · tuner")
        );
    }
}
