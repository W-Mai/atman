use crate::value::AtmanPayload;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::RuntimeError;
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::value::{Value, ValueJson};

#[derive(Debug, Clone)]
pub struct PreviewConfig {
    pub base_url: String,
    pub timeout_ms: u64,
    pub project_abs_path: String,
    pub project_hint_slug: Option<String>,
    pub max_body_bytes: usize,
}

impl Default for PreviewConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:65097".into(),
            timeout_ms: 3000,
            project_abs_path: std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            project_hint_slug: None,
            max_body_bytes: 1_000_000,
        }
    }
}

pub struct PreviewPush {
    config: Arc<PreviewConfig>,
    client: reqwest::Client,
    project_id: Mutex<Option<String>>,
    startup_lock: tokio::sync::Mutex<()>,
}

impl PreviewPush {
    pub fn new(config: PreviewConfig) -> Self {
        let client = crate::tls::client_builder()
            .timeout(Duration::from_millis(config.timeout_ms))
            .build()
            .expect("build reqwest client");
        Self {
            config: Arc::new(config),
            client,
            project_id: Mutex::new(None),
            startup_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn is_default_local_url(&self) -> bool {
        self.config.base_url == "http://127.0.0.1:65097"
            || self.config.base_url == "http://localhost:65097"
    }

    fn resolve_project_path(&self, ctx: &ToolCtx) -> std::path::PathBuf {
        if let Some(project) = ctx.project() {
            return project.root().to_path_buf();
        }
        if let Some(workspace) = &ctx.fs_access.workspace {
            return workspace.clone();
        }
        std::path::PathBuf::from(&self.config.project_abs_path)
    }

    fn resolve_data_dir(&self, ctx: &ToolCtx) -> Result<std::path::PathBuf, RuntimeError> {
        match ctx.runtime_data_dir.as_ref().or(ctx.data_root.as_ref()) {
            Some(root) => Ok(root.clone()),
            None => crate::storage::data_dir()
                .map_err(|e| RuntimeError::ToolFailed(format!("preview.push data_dir: {e}"))),
        }
    }

    fn resolve_store(
        &self,
        ctx: &ToolCtx,
    ) -> Result<(std::path::PathBuf, crate::preview_store::PreviewStore), RuntimeError> {
        let data_dir = self.resolve_data_dir(ctx)?;
        let store = crate::preview_store::PreviewStore::from_data_dir(data_dir.clone());
        Ok((data_dir, store))
    }

    async fn ensure_project(&self, project_path: &str) -> ResolveOutcome<String> {
        if let Some(pid) = self.project_id.lock().unwrap().clone() {
            return ResolveOutcome::Ok(pid);
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "abs_path".into(),
            serde_json::Value::String(project_path.to_string()),
        );
        if let Some(slug) = &self.config.project_hint_slug {
            body.insert("hint_slug".into(), serde_json::Value::String(slug.clone()));
        }
        let url = format!("{}/api/projects", self.config.base_url);
        match self.post_json(&url, &serde_json::Value::Object(body)).await {
            ResolveOutcome::Ok(r) if r.status().is_success() => {
                let json: serde_json::Value = match r.json().await {
                    Ok(v) => v,
                    Err(e) => return ResolveOutcome::Fail(format!("decode projects: {e}")),
                };
                let pid = json
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if pid.is_empty() {
                    return ResolveOutcome::Fail("register response missing id".into());
                }
                *self.project_id.lock().unwrap() = Some(pid.clone());
                ResolveOutcome::Ok(pid)
            }
            ResolveOutcome::Ok(r) => ResolveOutcome::Fail(format!(
                "register project http {}: {}",
                r.status(),
                r.text().await.unwrap_or_default()
            )),
            ResolveOutcome::Unavailable => ResolveOutcome::Unavailable,
            ResolveOutcome::Fail(message) => {
                ResolveOutcome::Fail(format!("register project {message}"))
            }
        }
    }

    async fn post_json(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> ResolveOutcome<reqwest::Response> {
        let mut response = self.client.post(url).json(body).send().await;
        if response.as_ref().err().is_some_and(is_connection_refused) {
            match self.ensure_local_server().await {
                Ok(true) => response = self.client.post(url).json(body).send().await,
                Ok(false) => {}
                Err(message) => return ResolveOutcome::Fail(message),
            }
        }
        match response {
            Ok(response) => ResolveOutcome::Ok(response),
            Err(error) if is_connection_refused(&error) => ResolveOutcome::Unavailable,
            Err(error) => ResolveOutcome::Fail(format!("net: {error}")),
        }
    }

    async fn ensure_local_server(&self) -> Result<bool, String> {
        if self.config.base_url != "http://127.0.0.1:65097"
            && self.config.base_url != "http://localhost:65097"
        {
            return Ok(false);
        }
        let _guard = self.startup_lock.lock().await;
        if matches!(ping(&self.config.base_url, 300).await, PingResult::Ok) {
            return Ok(true);
        }
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let name = executable
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let mut command = std::process::Command::new(&executable);
        match name {
            "atman" => {
                command.args(["preview", "serve", "--port", "65097"]);
            }
            "atman-daemon" => {
                command.arg("--preview-serve");
            }
            _ => return Ok(false),
        }
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        crate::platform::with_process_creation(|| command.spawn())
            .map_err(|error| format!("start preview server: {error}"))?;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if matches!(ping(&self.config.base_url, 150).await, PingResult::Ok) {
                return Ok(true);
            }
        }
        Err("preview server did not become healthy after startup".into())
    }

    async fn ensure_topic(&self, pid: &str, topic_id: &str, title: &str) -> Result<(), String> {
        let url = format!("{}/api/projects/{pid}/topics", self.config.base_url);
        let body = serde_json::json!({
            "id": topic_id,
            "title": title,
        });
        let resp = match self.post_json(&url, &body).await {
            ResolveOutcome::Ok(response) => response,
            ResolveOutcome::Unavailable => return Err("topic server unavailable".into()),
            ResolveOutcome::Fail(message) => return Err(format!("topic {message}")),
        };
        let status = resp.status();
        if status.is_success() || status.as_u16() == 409 {
            return Ok(());
        }
        Err(format!(
            "topic http {status}: {}",
            resp.text().await.unwrap_or_default()
        ))
    }
}

impl Tool for PreviewPush {
    fn name(&self) -> &str {
        "preview.push"
    }

    fn tier(&self) -> Tier {
        Tier::One
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Publish markdown, mermaid, HTML micro-app, image, or diff artifacts directly into the conversation preview stream. Artifacts render inline in Atman Web UI / Mobile, and interactive controls also work in native TUI via `:interact`. For interactive HTML micro-apps, every `action` passed to `window.atman.send(action, payload)` MUST be declared in `controls`. Never direct users to legacy port 65097 or spawn `atman preview serve` for interactive previews.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        let controls_schema = serde_json::json!({
            "type": "array",
            "description": "Optional declarative interactive controls enabling bidirectional events back into this Flow's durable inbox (inline clickable/keyboard cards in native TUI and Web/Mobile, plus `:interact`). For kind=html, every `action` passed to `window.atman.send(action, payload)` MUST be listed here; `payload` must be a plain object containing all declared `fields` (extra keys are permitted), and `window.atman.send` returns a Promise resolving to `{ accepted, delivery, message_id, request_id }`. For kind=mermaid, declare action `node_click` to enable node clicks.",
            "items": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "description": "Action identifier (letters, digits, _, -, .). Use `node_click` on kind=mermaid to enable interactive diagram node clicks."},
                    "label": {"type": "string", "description": "Human-readable action button title."},
                    "delivery": {"type": "string", "enum": ["next_turn", "at_boundary"], "default": "next_turn"},
                    "fields": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "prompt": {"type": "string"},
                                "required": {"type": "boolean", "default": true},
                                "kind": {"type": "string", "enum": ["confirm", "single_select", "multi_select", "text", "number"]},
                                "options": {"type": "array", "items": {"type": "string"}},
                                "min": {"type": "number"},
                                "max": {"type": "number"},
                                "placeholder": {"type": "string"},
                                "multiline": {"type": "boolean"}
                            },
                            "required": ["name", "kind"]
                        }
                    }
                },
                "required": ["action", "label"]
            }
        });
        let widgets_schema = serde_json::json!({
            "type": "array",
            "description": "Optional declarative inline widgets rendered natively inside the TUI and Web UI document stream. When widgets or controls are provided with kind='markdown', content may be omitted. Fields by kind: `kpi` uses optional `title` and required `items` ([{ label, value, tone?, note? }]); `progress` uses required `label` (alias `title`), required `value`, optional `max` (default 100), optional `tone`, and optional `note`; `checklist` uses optional `title` and required `items` ([{ label, status?, note? }]).",
            "items": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["kpi", "progress", "checklist"]},
                    "title": {"type": "string", "description": "Optional heading for kpi/checklist; also accepted as an alias for `label` on progress."},
                    "label": {"type": "string", "description": "Required label for kind=progress (alias: `title`)."},
                    "value": {"type": "number", "description": "Required finite value (>= 0) for kind=progress."},
                    "max": {"type": "number", "description": "Optional maximum value (> 0, default 100) for kind=progress."},
                    "tone": {"type": "string", "enum": ["neutral", "accent", "success", "warn", "error"]},
                    "note": {"type": "string", "description": "Optional trailing note for kind=progress."},
                    "items": {
                        "type": "array",
                        "description": "Required non-empty list of entries for kind=kpi ({ label, value, tone?, note? }) or kind=checklist ({ label, status?, note? }).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": {"type": "string"},
                                "value": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "running", "done", "warn", "error"]},
                                "tone": {"type": "string", "enum": ["neutral", "accent", "success", "warn", "error"]},
                                "note": {"type": "string"}
                            },
                            "required": ["label"]
                        }
                    }
                },
                "required": ["kind"]
            }
        });
        serde_json::json!({
            "type": "object",
            "properties": {
                "topic": {"type": "string", "description": "Preview topic id to group related blocks."},
                "title": {"type": "string", "description": "Human-readable topic title."},
                "kind": {"type": "string", "enum": ["markdown", "mermaid", "html", "image", "diff"], "default": "markdown", "description": "Block type to render."},
                "content": {"type": "string", "description": "Block content. Required for mermaid and HTML; optional for markdown when widgets/controls are supplied, and optional for image/diff when their specific fields are supplied."},
                "image_base64": {"type": "string", "description": "Base64 image data for kind=image."},
                "image_path": {"type": "string", "description": "Local image path for kind=image."},
                "media_type": {"type": "string", "description": "Optional MIME type for image_base64, such as image/png."},
                "raw_diff": {"type": "string", "description": "Raw patch text for kind=diff."},
                "commit_sha": {"type": "string", "description": "Commit SHA for kind=diff commit mode. Requires repo_path."},
                "repo_path": {"type": "string", "description": "Repository path for kind=diff commit mode. Requires commit_sha."},
                "controls": controls_schema,
                "widgets": widgets_schema
            },
            "required": ["topic", "title"]
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let topic = extract_string(&args, "topic", 0)?;
            let title = extract_string(&args, "title", 1)?;
            let kind = extract_optional_string(&args, "kind").unwrap_or_else(|| "markdown".into());
            let has_inline_components =
                args.named("controls").is_some() || args.named("widgets").is_some();
            let content = match kind.as_str() {
                "image" | "diff" => extract_optional_string(&args, "content").unwrap_or_default(),
                "markdown" if has_inline_components => {
                    extract_optional_string(&args, "content").unwrap_or_default()
                }
                _ => extract_string(&args, "content", 2)?,
            };

            if content.len() > self.config.max_body_bytes {
                return Err(RuntimeError::ToolFailed(format!(
                    "preview.push: content {} bytes exceeds max {}",
                    content.len(),
                    self.config.max_body_bytes
                )));
            }

            let block = build_block(&kind, &content, &args, self.config.max_body_bytes)?;
            let parsed_controls = crate::preview_store::extract_block_controls(&block);
            let parsed_widgets = crate::preview_store::extract_block_widgets(&block);
            let declared_actions: Vec<String> =
                parsed_controls.iter().map(|c| c.action.clone()).collect();
            let actions: Vec<Value> = declared_actions.iter().cloned().map(Value::Str).collect();
            let interactive = !actions.is_empty();
            let has_widgets = !parsed_widgets.is_empty();
            let html_warnings = if kind == "html" {
                find_undeclared_html_actions(&content, &declared_actions)
            } else {
                Vec::new()
            };
            let project_path = self.resolve_project_path(ctx);

            // For the default local preview endpoint, write directly to the shared on-disk
            // PreviewStore so artifacts render immediately inline in Web UI / Mobile and via
            // `:interact` in native TUI without spawning the legacy read-only `:65097` sidecar.
            if self.is_default_local_url() {
                let (data_dir, store) = self.resolve_store(ctx)?;
                let hint_slug = self.config.project_hint_slug.as_deref();
                let (project, saved_topic, saved_block, _pos) = store
                    .push_local_artifact(&project_path, hint_slug, &topic, &title, block)
                    .map_err(|error| RuntimeError::ToolFailed(format!("preview.push: {error}")))?;
                let web_ui_url = discover_live_web_ui_url(&data_dir, ctx.session_id.as_deref());
                let preview_url = web_ui_url.clone().unwrap_or_else(|| {
                    format!(
                        "atman://preview/{}/{}/{}",
                        project.id, saved_topic.id, saved_block.id
                    )
                });
                let hint = if interactive {
                    if web_ui_url.is_some() {
                        "Rendered inline as an interactive card in both native TUI (click or Alt+I / :interact) and Atman Web UI/Mobile (open web_ui_url). Do not use legacy port 65097."
                    } else {
                        "Rendered inline as an interactive card in native TUI (click or Alt+I / :interact) and Atman Web UI/Mobile. Do not use legacy port 65097."
                    }
                } else if has_widgets {
                    "Rendered inline as a widget card in native TUI and Atman Web UI/Mobile."
                } else {
                    "Rendered inline in Atman Web UI/Mobile and stored in PreviewStore."
                };
                let mut fields = vec![
                    ("status".into(), Value::Str("ok".into())),
                    ("project_id".into(), Value::Str(project.id)),
                    ("topic_id".into(), Value::Str(saved_topic.id)),
                    ("block_id".into(), Value::Str(saved_block.id)),
                    ("title".into(), Value::Str(saved_topic.title)),
                    ("kind".into(), Value::Str(saved_block.kind)),
                    ("render_surface".into(), Value::Str("inline".into())),
                    ("url".into(), Value::Str(preview_url)),
                    ("interactive".into(), Value::Bool(interactive)),
                    ("actions".into(), Value::List(actions)),
                ];
                if !parsed_controls.is_empty()
                    && let Ok(val) = serde_json::to_value(&parsed_controls)
                    && serde_json::to_string(&val).is_ok_and(|s| s.len() <= 4096)
                {
                    fields.push(("controls".into(), Value::from_json(val)));
                }
                if !parsed_widgets.is_empty()
                    && let Ok(val) = serde_json::to_value(&parsed_widgets)
                    && serde_json::to_string(&val).is_ok_and(|s| s.len() <= 4096)
                {
                    fields.push(("widgets".into(), Value::from_json(val)));
                }
                if let Some(web_url) = web_ui_url {
                    fields.push(("web_ui_url".into(), Value::Str(web_url)));
                }
                if interactive {
                    fields.push(("tui_command".into(), Value::Str(":interact".into())));
                }
                if !html_warnings.is_empty() {
                    fields.push((
                        "warnings".into(),
                        Value::List(html_warnings.into_iter().map(Value::Str).collect()),
                    ));
                }
                fields.push(("hint".into(), Value::Str(hint.into())));
                return Ok(Value::Struct(fields));
            }

            let project_path_str = project_path.display().to_string();
            let pid = match self.ensure_project(&project_path_str).await {
                ResolveOutcome::Ok(id) => id,
                ResolveOutcome::Unavailable => return Ok(unavailable()),
                ResolveOutcome::Fail(msg) => {
                    return Err(RuntimeError::ToolFailed(format!("preview.push: {msg}")));
                }
            };

            self.ensure_topic(&pid, &topic, &title)
                .await
                .map_err(|e| RuntimeError::ToolFailed(format!("preview.push: {e}")))?;

            let url = format!(
                "{}/api/projects/{pid}/topics/{topic}/blocks",
                self.config.base_url
            );
            let resp = self.post_json(&url, &block).await;
            match resp {
                ResolveOutcome::Ok(r) if r.status().is_success() => {
                    let json: serde_json::Value = r.json().await.map_err(|e| {
                        RuntimeError::ToolFailed(format!("preview.push decode: {e}"))
                    })?;
                    let block_id = json
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let preview_url = json
                        .get("rendered_html_preview_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    Ok(Value::Struct(vec![
                        ("status".into(), Value::Str("ok".into())),
                        ("project_id".into(), Value::Str(pid)),
                        ("topic_id".into(), Value::Str(topic)),
                        ("block_id".into(), Value::Str(block_id)),
                        ("title".into(), Value::Str(title)),
                        ("kind".into(), Value::Str(kind)),
                        ("url".into(), Value::Str(preview_url)),
                    ]))
                }
                ResolveOutcome::Ok(r) => Err(RuntimeError::ToolFailed(format!(
                    "preview.push http {}: {}",
                    r.status(),
                    r.text().await.unwrap_or_default()
                ))),
                ResolveOutcome::Unavailable => Ok(unavailable()),
                ResolveOutcome::Fail(message) => {
                    Err(RuntimeError::ToolFailed(format!("preview.push {message}")))
                }
            }
        })
    }
}

pub async fn ping(base_url: &str, timeout_ms: u64) -> PingResult {
    let client = match crate::tls::client_builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
    {
        Ok(c) => c,
        Err(e) => return PingResult::Fail(format!("build client: {e}")),
    };
    match client.get(format!("{base_url}/api/health")).send().await {
        Ok(r) if r.status().is_success() => PingResult::Ok,
        Ok(r) => PingResult::Fail(format!("http {}", r.status())),
        Err(e) if is_connection_refused(&e) => PingResult::Unavailable,
        Err(e) => PingResult::Fail(format!("net: {e}")),
    }
}

#[derive(Debug)]
pub enum PingResult {
    Ok,
    Unavailable,
    Fail(String),
}

enum ResolveOutcome<T> {
    Ok(T),
    Unavailable,
    Fail(String),
}

fn unavailable() -> Value {
    Value::Struct(vec![
        ("status".into(), Value::Str("unavailable".into())),
        (
            "hint".into(),
            Value::Str("preview server not reachable on configured base_url".into()),
        ),
    ])
}

fn is_connection_refused(e: &reqwest::Error) -> bool {
    let msg = format!("{e}");
    msg.contains("Connection refused")
        || msg.contains("connection refused")
        || msg.contains("tcp connect error")
        || e.is_connect()
}

#[derive(serde::Deserialize)]
struct LiveHostRecord {
    generation: uuid::Uuid,
    process_id: u32,
    #[serde(default)]
    role: String,
    endpoint: std::net::SocketAddr,
    #[serde(default)]
    sessions: Vec<uuid::Uuid>,
}

fn host_lease_is_held(lock_path: &std::path::Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
    else {
        return false;
    };
    matches!(
        crate::platform::ExclusiveFileLease::try_acquire(file),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock
    )
}

/// Discover a live local Atman Web UI endpoint from `<data_dir>/run/hosts/*.json` whose lease
/// is currently held. Prefers the host owning `session_id`, then a running daemon, then the
/// newest live host.
fn discover_live_web_ui_url(
    data_dir: &std::path::Path,
    session_id: Option<&str>,
) -> Option<String> {
    let root = data_dir.join("run").join("hosts");
    let entries = std::fs::read_dir(&root).ok()?;
    let target_session = session_id.and_then(|raw| uuid::Uuid::parse_str(raw.trim()).ok());
    let mut candidates: Vec<(u8, uuid::Uuid, std::net::SocketAddr)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "lock") {
            continue;
        }
        let Some(generation) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        else {
            continue;
        };
        if !host_lease_is_held(&path) {
            continue;
        }
        let json_path = root.join(format!("{generation}.json"));
        let Ok(bytes) = std::fs::read(&json_path) else {
            continue;
        };
        if bytes.len() > 1024 * 1024 {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<LiveHostRecord>(&bytes) else {
            continue;
        };
        if record.generation != generation
            || record.process_id == 0
            || !record.endpoint.ip().is_loopback()
            || record.endpoint.port() == 0
        {
            continue;
        }
        let priority = if target_session.is_some_and(|sid| record.sessions.contains(&sid)) {
            3
        } else if record.role == "daemon" {
            2
        } else {
            1
        };
        candidates.push((priority, record.generation, record.endpoint));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let (_, _, endpoint) = candidates.into_iter().next()?;
    let base = format!("http://{endpoint}/");
    Some(match target_session {
        Some(sid) => format!("{base}?session={sid}"),
        None => base,
    })
}

/// Detect literal `window.atman.send('action', ...)` calls in an HTML fragment that are not
/// declared in `controls`, so the model immediately sees and fixes mismatched action names.
fn find_undeclared_html_actions(html: &str, declared: &[String]) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let needle = "atman.send(";
    let mut rest = html;
    while let Some(pos) = rest.find(needle) {
        rest = &rest[pos + needle.len()..];
        let trimmed = rest.trim_start();
        let Some(quote) = trimmed.bytes().next().filter(|b| *b == b'\'' || *b == b'"') else {
            continue;
        };
        let after_quote = &trimmed[1..];
        let Some(end) = after_quote.bytes().position(|b| b == quote) else {
            continue;
        };
        let action = after_quote[..end].trim();
        if action.is_empty() || action.len() > 64 {
            continue;
        }
        if !declared.iter().any(|d| d == action) && seen.insert(action.to_owned()) {
            let allowed = if declared.is_empty() {
                "none declared".to_owned()
            } else {
                declared.join(", ")
            };
            warnings.push(format!(
                "HTML calls window.atman.send('{action}', ...) but '{action}' is not in controls (declared: {allowed}); add it to controls or clicks will be rejected."
            ));
        }
    }
    warnings
}

fn build_block(
    kind: &str,
    content: &str,
    args: &ToolArgs,
    max_body_bytes: usize,
) -> Result<serde_json::Value, RuntimeError> {
    let mut block = match kind {
        "markdown" => serde_json::json!({ "kind": "markdown", "content": content }),
        "mermaid" => serde_json::json!({ "kind": "mermaid", "source": content }),
        "html" => serde_json::json!({ "kind": "html", "fragment": content }),
        "image" => build_image_block(args, max_body_bytes)?,
        "diff" => build_diff_block(content, args)?,
        other => {
            return Err(RuntimeError::ToolFailed(format!(
                "preview.push: unsupported kind `{other}` (want markdown | mermaid | html | image | diff)"
            )));
        }
    };
    if let Some(raw_controls) = args.named("controls") {
        let json_controls = raw_controls
            .to_json()
            .map_err(|e| RuntimeError::ToolFailed(format!("preview.push controls: {e}")))?;
        if !json_controls.is_null() {
            let parsed = crate::preview_store::parse_preview_controls(&json_controls)
                .map_err(|e| RuntimeError::ToolFailed(format!("preview.push controls: {e}")))?;
            if !parsed.is_empty()
                && let Some(obj) = block.as_object_mut()
            {
                obj.insert(
                    "controls".into(),
                    serde_json::to_value(&parsed).map_err(|e| {
                        RuntimeError::ToolFailed(format!("preview.push controls: {e}"))
                    })?,
                );
            }
        }
    }
    if let Some(raw_widgets) = args.named("widgets") {
        let json_widgets = raw_widgets
            .to_json()
            .map_err(|e| RuntimeError::ToolFailed(format!("preview.push widgets: {e}")))?;
        if !json_widgets.is_null() {
            let parsed = crate::preview_store::parse_preview_widgets(&json_widgets)
                .map_err(|e| RuntimeError::ToolFailed(format!("preview.push widgets: {e}")))?;
            if !parsed.is_empty()
                && let Some(obj) = block.as_object_mut()
            {
                obj.insert(
                    "widgets".into(),
                    serde_json::to_value(&parsed).map_err(|e| {
                        RuntimeError::ToolFailed(format!("preview.push widgets: {e}"))
                    })?,
                );
            }
        }
    }
    Ok(block)
}

fn build_image_block(
    args: &ToolArgs,
    max_body_bytes: usize,
) -> Result<serde_json::Value, RuntimeError> {
    let base64 = extract_optional_string(args, "image_base64");
    let path = extract_optional_string(args, "image_path");
    let (b64, media_type) = match (base64, path) {
        (Some(b), _) => (b, extract_optional_string(args, "media_type")),
        (None, Some(p)) => {
            let bytes = std::fs::read(&p).map_err(|e| {
                RuntimeError::ToolFailed(format!("preview.push image_path {p}: {e}"))
            })?;
            if bytes.len() > max_body_bytes {
                return Err(RuntimeError::ToolFailed(format!(
                    "preview.push: image_path {} bytes exceeds max_body_bytes {max_body_bytes}; upload endpoint not implemented",
                    bytes.len()
                )));
            }
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let media = guess_media_type(&p);
            (encoded, Some(media))
        }
        _ => {
            return Err(RuntimeError::ToolFailed(
                "preview.push image: expect one of image_base64 or image_path".into(),
            ));
        }
    };
    if b64.len() > max_body_bytes {
        return Err(RuntimeError::ToolFailed(format!(
            "preview.push image: base64 {} bytes exceeds max_body_bytes {max_body_bytes}",
            b64.len()
        )));
    }
    let mut block = serde_json::json!({ "kind": "image", "image_base64": b64 });
    if let Some(m) = media_type
        && let Some(obj) = block.as_object_mut()
    {
        obj.insert("media_type".to_string(), serde_json::Value::String(m));
    }
    Ok(block)
}

fn build_diff_block(content: &str, args: &ToolArgs) -> Result<serde_json::Value, RuntimeError> {
    let raw_diff = extract_optional_string(args, "raw_diff");
    let commit_sha = extract_optional_string(args, "commit_sha");
    let repo_path = extract_optional_string(args, "repo_path");
    if let (Some(sha), Some(repo)) = (commit_sha.as_ref(), repo_path.as_ref()) {
        return Ok(serde_json::json!({
            "kind": "diff",
            "mode": "commit_diff",
            "commit_sha": sha,
            "repo_path": repo,
        }));
    }
    let patch = raw_diff.or_else(|| {
        if content.is_empty() {
            None
        } else {
            Some(content.to_string())
        }
    });
    let Some(patch) = patch else {
        return Err(RuntimeError::ToolFailed(
            "preview.push diff: expect either (commit_sha + repo_path) or raw_diff / content"
                .into(),
        ));
    };
    Ok(serde_json::json!({
        "kind": "diff",
        "mode": "raw_diff",
        "patch_text": patch,
    }))
}

fn guess_media_type(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png".into()
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg".into()
    } else if lower.ends_with(".gif") {
        "image/gif".into()
    } else if lower.ends_with(".webp") {
        "image/webp".into()
    } else {
        "application/octet-stream".into()
    }
}

fn extract_string(args: &ToolArgs, name: &str, pos: usize) -> Result<String, RuntimeError> {
    let value = match args.named(name) {
        Some(v) => v,
        None => args.positional(pos)?,
    };
    match value {
        Value::Str(s) => Ok(s.clone()),
        Value::Host(AtmanPayload::Path(p)) => Ok(p.display().to_string()),
        other => Err(RuntimeError::TypeMismatch {
            expected: "string or path".into(),
            actual: other.kind_name().into(),
        }),
    }
}

fn extract_optional_string(args: &ToolArgs, name: &str) -> Option<String> {
    match args.named(name)? {
        Value::Str(s) => Some(s.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn cfg(base: String) -> PreviewConfig {
        PreviewConfig {
            base_url: base,
            timeout_ms: 500,
            project_abs_path: "/tmp/atman-test".into(),
            project_hint_slug: Some("atman-test".into()),
            max_body_bytes: 1_000_000,
        }
    }

    #[tokio::test]
    async fn push_markdown_block_registers_project_then_topic_then_block() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/projects"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "atman-test-abc",
                "slug": "atman-test",
                "id_source": "fallback_random",
                "project_paths": [],
                "agents_md_was_injected": false,
                "url": "http://x",
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/projects/atman-test-abc/topics"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "review-2026-07-03",
                "url": "http://x",
                "blocks_endpoint": "http://x",
                "assets_endpoint": "http://x",
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(
                "/api/projects/atman-test-abc/topics/review-2026-07-03/blocks",
            ))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "kind": "markdown",
                "content": "# hello",
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "blk_1",
                "position": 0,
                "rendered_html_preview_url": "http://x/blk1",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![
                Value::Str("review-2026-07-03".into()),
                Value::Str("Review".into()),
                Value::Str("# hello".into()),
            ],
            named: vec![],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "ok"
        ));
    }

    #[tokio::test]
    async fn push_returns_unavailable_on_connection_refused() {
        let tool = PreviewPush::new(cfg("http://127.0.0.1:1".into()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![
                Value::Str("t".into()),
                Value::Str("T".into()),
                Value::Str("c".into()),
            ],
            named: vec![],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "unavailable"
        ));
    }

    #[tokio::test]
    async fn push_treats_409_on_topic_as_idempotent_success() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/projects"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "p1",
                "slug": "p",
                "id_source": "fallback_random",
                "project_paths": [],
                "agents_md_was_injected": false,
                "url": "http://x",
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/projects/p1/topics"))
            .respond_with(ResponseTemplate::new(409).set_body_string("duplicate"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/projects/p1/topics/t/blocks"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "b1",
                "position": 1,
                "rendered_html_preview_url": "http://x",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![
                Value::Str("t".into()),
                Value::Str("T".into()),
                Value::Str("c".into()),
            ],
            named: vec![],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "ok"
        ));
    }

    #[tokio::test]
    async fn push_rejects_unknown_block_kind() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/projects"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "p",
                "slug": "p",
                "id_source": "fallback_random",
                "project_paths": [],
                "agents_md_was_injected": false,
                "url": "http://x",
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/projects/p/topics"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "t",
                "url": "",
                "blocks_endpoint": "",
                "assets_endpoint": ""
            })))
            .mount(&server)
            .await;
        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![
                Value::Str("t".into()),
                Value::Str("T".into()),
                Value::Str("c".into()),
            ],
            named: vec![("kind".into(), Value::Str("video".into()))],
        };
        let err = tool.call(args, &ctx).await.unwrap_err();
        assert!(format!("{err}").contains("unsupported kind"));
    }

    async fn mount_project_and_topic(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/projects"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "p",
                "slug": "p",
                "id_source": "fallback_random",
                "project_paths": [],
                "agents_md_was_injected": false,
                "url": "http://x",
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/projects/p/topics"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "t",
                "url": "",
                "blocks_endpoint": "",
                "assets_endpoint": ""
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn push_image_base64_lands_as_image_block_with_media_type() {
        let server = MockServer::start().await;
        mount_project_and_topic(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/projects/p/topics/t/blocks"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "kind": "image",
                "image_base64": "iVBOR",
                "media_type": "image/png",
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "b_img",
                "position": 0,
                "rendered_html_preview_url": "http://x/b_img",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Str("t".into()), Value::Str("T".into())],
            named: vec![
                ("kind".into(), Value::Str("image".into())),
                ("image_base64".into(), Value::Str("iVBOR".into())),
                ("media_type".into(), Value::Str("image/png".into())),
            ],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "ok"
        ));
    }

    #[tokio::test]
    async fn push_image_path_reads_bytes_and_encodes_base64() {
        let server = MockServer::start().await;
        mount_project_and_topic(&server).await;
        let tmp = tempfile::NamedTempFile::with_suffix(".png").unwrap();
        std::fs::write(tmp.path(), b"fake-png-bytes").unwrap();
        Mock::given(method("POST"))
            .and(path("/api/projects/p/topics/t/blocks"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "kind": "image",
                "media_type": "image/png",
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "b_img_path",
                "position": 0,
                "rendered_html_preview_url": "http://x",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Str("t".into()), Value::Str("T".into())],
            named: vec![
                ("kind".into(), Value::Str("image".into())),
                (
                    "image_path".into(),
                    Value::Str(tmp.path().display().to_string()),
                ),
            ],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "ok"
        ));
    }

    #[tokio::test]
    async fn push_diff_raw_diff_carries_patch_text() {
        let server = MockServer::start().await;
        mount_project_and_topic(&server).await;
        let patch = "--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-old\n+new\n";
        Mock::given(method("POST"))
            .and(path("/api/projects/p/topics/t/blocks"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "kind": "diff",
                "mode": "raw_diff",
                "patch_text": patch,
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "b_diff",
                "position": 0,
                "rendered_html_preview_url": "http://x/diff",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Str("t".into()), Value::Str("T".into())],
            named: vec![
                ("kind".into(), Value::Str("diff".into())),
                ("raw_diff".into(), Value::Str(patch.into())),
            ],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "ok"
        ));
    }

    #[tokio::test]
    async fn push_diff_commit_sha_switches_mode() {
        let server = MockServer::start().await;
        mount_project_and_topic(&server).await;
        Mock::given(method("POST"))
            .and(path("/api/projects/p/topics/t/blocks"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "kind": "diff",
                "mode": "commit_diff",
                "commit_sha": "abc123",
                "repo_path": "/repo",
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": "b_diff_sha",
                "position": 0,
                "rendered_html_preview_url": "http://x/diff_sha",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let tool = PreviewPush::new(cfg(server.uri()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Str("t".into()), Value::Str("T".into())],
            named: vec![
                ("kind".into(), Value::Str("diff".into())),
                ("commit_sha".into(), Value::Str("abc123".into())),
                ("repo_path".into(), Value::Str("/repo".into())),
            ],
        };
        let v = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = v else {
            panic!("expected struct");
        };
        assert!(matches!(
            &fields.iter().find(|(k, _)| k == "status").unwrap().1,
            Value::Str(s) if s == "ok"
        ));
    }

    #[tokio::test]
    async fn push_image_without_data_returns_error() {
        let tool = PreviewPush::new(cfg("http://127.0.0.1:1".into()));
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![Value::Str("t".into()), Value::Str("T".into())],
            named: vec![("kind".into(), Value::Str("image".into()))],
        };
        let err = tool.call(args, &ctx).await;
        match err {
            Err(RuntimeError::ToolFailed(msg)) => {
                assert!(
                    msg.contains("image_base64") || msg.contains("image_path"),
                    "err: {msg}"
                );
            }
            Ok(Value::Struct(fields))
                if matches!(
                    &fields.iter().find(|(k, _)| k == "status").unwrap().1,
                    Value::Str(s) if s == "unavailable"
                ) => {}
            other => panic!("expected image data error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn push_rejects_content_over_max_bytes() {
        let mut c = cfg("http://127.0.0.1:1".into());
        c.max_body_bytes = 10;
        let tool = PreviewPush::new(c);
        let ctx = ToolCtx::new();
        let args = ToolArgs {
            positional: vec![
                Value::Str("t".into()),
                Value::Str("T".into()),
                Value::Str("x".repeat(100)),
            ],
            named: vec![],
        };
        let err = tool.call(args, &ctx).await.unwrap_err();
        assert!(format!("{err}").contains("exceeds max"));
    }

    #[tokio::test]
    async fn ping_returns_ok_on_healthy_server() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/health"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
        assert!(matches!(ping(&server.uri(), 500).await, PingResult::Ok));
    }

    #[tokio::test]
    async fn ping_returns_unavailable_on_connection_refused() {
        assert!(matches!(
            ping("http://127.0.0.1:1", 200).await,
            PingResult::Unavailable
        ));
    }

    #[tokio::test]
    async fn default_local_push_writes_directly_to_preview_store_without_http_server() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let tool = PreviewPush::new(PreviewConfig::default());
        let mut ctx = ToolCtx::new();
        ctx.runtime_data_dir = Some(data_dir.path().to_path_buf());
        ctx.fs_access.workspace = Some(workspace.path().to_path_buf());

        let args = ToolArgs {
            positional: vec![
                Value::Str("inline-arch".into()),
                Value::Str("Architecture Overview".into()),
                Value::Str("graph TD; A-->B".into()),
            ],
            named: vec![("kind".into(), Value::Str("mermaid".into()))],
        };
        let result = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = result else {
            panic!("expected struct");
        };
        let get = |name: &str| match &fields.iter().find(|(k, _)| k == name).unwrap().1 {
            Value::Str(s) => s.clone(),
            other => panic!("expected string for {name}, got {other:?}"),
        };
        assert_eq!(get("status"), "ok");
        assert_eq!(get("topic_id"), "inline-arch");
        assert_eq!(get("title"), "Architecture Overview");
        assert_eq!(get("kind"), "mermaid");
        assert_eq!(get("render_surface"), "inline");
        assert!(
            get("url").starts_with("atman://preview/"),
            "without a live host, url should not point to dead :65097; got {}",
            get("url")
        );

        let store = crate::preview_store::PreviewStore::from_data_dir(data_dir.path());
        let (topic, block) = store
            .read_block(&get("project_id"), "inline-arch", &get("block_id"))
            .unwrap()
            .expect("block written directly to PreviewStore");
        assert_eq!(topic.title, "Architecture Overview");
        assert_eq!(block.kind, "mermaid");
        assert_eq!(block.payload["source"], "graph TD; A-->B");
    }

    #[tokio::test]
    async fn default_local_push_discovers_live_web_ui_url_and_warns_on_undeclared_html_action() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let hosts_dir = data_dir.path().join("run").join("hosts");
        std::fs::create_dir_all(&hosts_dir).unwrap();
        let session_id = uuid::Uuid::now_v7();
        let generation = uuid::Uuid::now_v7();
        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(hosts_dir.join(format!("{generation}.lock")))
            .unwrap();
        let _lease = crate::platform::ExclusiveFileLease::try_acquire(lock_file).unwrap();
        std::fs::write(
            hosts_dir.join(format!("{generation}.json")),
            serde_json::json!({
                "generation": generation,
                "process_id": std::process::id(),
                "role": "tui",
                "presentation": "attached",
                "endpoint": "127.0.0.1:49672",
                "sessions": [session_id],
            })
            .to_string(),
        )
        .unwrap();

        let tool = PreviewPush::new(PreviewConfig::default());
        let mut ctx = ToolCtx::new();
        ctx.runtime_data_dir = Some(data_dir.path().to_path_buf());
        ctx.fs_access.workspace = Some(workspace.path().to_path_buf());
        ctx.session_id = Some(session_id.to_string());

        let args = ToolArgs {
            positional: vec![
                Value::Str("microapp".into()),
                Value::Str("Microapp Demo".into()),
                Value::Str(
                    r#"<button onclick="window.atman.send('undeclared_ping', {})">Ping</button>"#
                        .into(),
                ),
            ],
            named: vec![
                ("kind".into(), Value::Str("html".into())),
                (
                    "controls".into(),
                    Value::List(vec![Value::Struct(vec![
                        ("action".into(), Value::Str("declared_ping".into())),
                        ("label".into(), Value::Str("Ping".into())),
                    ])]),
                ),
            ],
        };
        let result = tool.call(args, &ctx).await.unwrap();
        let Value::Struct(fields) = result else {
            panic!("expected struct");
        };
        let get = |name: &str| match &fields.iter().find(|(k, _)| k == name).unwrap().1 {
            Value::Str(s) => s.clone(),
            other => panic!("expected string for {name}, got {other:?}"),
        };
        let expected_url = format!("http://127.0.0.1:49672/?session={session_id}");
        assert_eq!(get("url"), expected_url);
        assert_eq!(get("web_ui_url"), expected_url);
        assert_eq!(get("tui_command"), ":interact");
        let warnings = match &fields.iter().find(|(k, _)| k == "warnings").unwrap().1 {
            Value::List(items) => items.clone(),
            other => panic!("expected warnings list, got {other:?}"),
        };
        assert_eq!(warnings.len(), 1);
        assert!(matches!(&warnings[0], Value::Str(s) if s.contains("undeclared_ping")));
    }

    #[tokio::test]
    async fn local_push_with_widgets_and_controls_allows_empty_markdown_and_echoes_inline_specs() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let tool = PreviewPush::new(PreviewConfig::default());
        let mut ctx = ToolCtx::new();
        ctx.runtime_data_dir = Some(data_dir.path().to_path_buf());
        ctx.fs_access.workspace = Some(workspace.path().to_path_buf());

        let args = ToolArgs {
            positional: vec![
                Value::Str("status".into()),
                Value::Str("Build Status".into()),
            ],
            named: vec![
                (
                    "widgets".into(),
                    Value::from_json(serde_json::json!([
                        {
                            "kind": "kpi",
                            "items": [{ "label": "Pass", "value": "10/10", "tone": "success" }]
                        },
                        { "kind": "progress", "label": "Rollout", "value": 50, "max": 100 }
                    ])),
                ),
                (
                    "controls".into(),
                    Value::from_json(serde_json::json!([
                        { "action": "promote", "label": "Promote" }
                    ])),
                ),
            ],
        };
        let result = tool.call(args, &ctx).await.unwrap();
        let json = result.to_json().unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["controls"][0]["action"], "promote");
        assert_eq!(json["widgets"][0]["kind"], "kpi");
        assert_eq!(json["widgets"][1]["kind"], "progress");
    }
}
