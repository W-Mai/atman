//! `video.generate`: submit a job, poll it in a background task, download the file and tell the
//! agent through the watcher inbox. The service shape comes from `[media.video]`, not from code.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use reqwest::{Method, Url};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::RuntimeError;
use crate::model_registry::ProviderEntry;
use crate::task_registry::{TaskDisplay, TaskId, TaskKind, TaskRegistry, TaskStatus};
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::value::{Value, ValueJson};
use crate::watch::{WatchEvent, WatchHub, WatchMode, WatchSource, WatcherId};

use super::config::{ConnectionSpec, VideoConfig, resolve_connection};
use super::http::{self, Failure, Http, SMALL_JSON_BYTES, clean, encode_segment};
use super::options::{model_text, options_line};
use super::store::{Ledger, Meter, PART_PREFIX, media_dir, store};
use super::template::{Fill, Template};
use super::{
    Generated, MediaBackend, MediaRequest, Outcome, Payload, card_text, check_text, failed,
    file_entry, parse_args, prompt_text, spend_text,
};

const NAME: &str = "video.generate";
const LIMIT_KEY: &str = "media.video.max_seconds_per_session";
/// Polls in a row that may fail before the job is given up.
const MAX_RETRIES: u32 = 5;

pub(super) struct VideoGenerate {
    backend: Arc<dyn MediaBackend>,
    model: String,
    default_seconds: u32,
    max_seconds_per_call: u32,
    max_seconds_per_session: u64,
    max_concurrent: usize,
    poll_interval: Duration,
    job_timeout: Duration,
    ledger: Arc<Ledger>,
    running: Arc<AtomicUsize>,
    host: String,
    /// Which options the body has a place for. A call may pass only those.
    template: Option<Template>,
    aspect_ratio: Option<String>,
    resolution: Option<String>,
    audio: Option<bool>,
    watermark: Option<bool>,
    header_names: Vec<String>,
}

/// `X:Y` with each side from 1 to 9999, or `adaptive` or `auto`.
fn valid_ratio(text: &str) -> bool {
    if matches!(text, "adaptive" | "auto") {
        return true;
    }
    let side = |side: &str| {
        !side.starts_with('0') && side.len() <= 4 && side.bytes().all(|b| b.is_ascii_digit())
    };
    text.split_once(':')
        .is_some_and(|(x, y)| !x.is_empty() && !y.is_empty() && side(x) && side(y))
}

/// The service's own word for a resolution, such as `720P`, `1080p`, `2K` or `std`.
fn valid_resolution(text: &str) -> bool {
    (1..=12).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

const MAX_HEADERS: usize = 16;
/// Headers the owner may not set: the key, the cookies, and what the request itself decides.
const PROTECTED_HEADERS: [&str; 10] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "upgrade",
];

/// The `headers` table as request headers, or why it is refused. The messages name a header,
/// never a value.
fn check_headers(
    headers: &BTreeMap<String, String>,
) -> Result<Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>, String> {
    if headers.len() > MAX_HEADERS {
        return Err(format!("`headers` has more than {MAX_HEADERS} entries"));
    }
    let mut out = Vec::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        let parsed = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "`headers` has a name that is not a header name".to_string())?;
        if PROTECTED_HEADERS.contains(&lower.as_str()) {
            // The name comes last: a name followed by a colon reads as a header to the masking
            // that every message passes, which then hides the next word.
            return Err(format!(
                "atman sends the key itself, from `api_key_env`, and sets the headers of the request, so `headers` may not set `{name}`"
            ));
        }
        if ["key", "token", "secret", "auth", "password", "credential"]
            .iter()
            .any(|word| lower.contains(word))
        {
            return Err(format!(
                "the header `{name}` looks like a credential. Keys are not stored in `headers`; use `api_key_env`"
            ));
        }
        if value.len() > 256 || !value.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            return Err(format!(
                "the value of the header `{name}` must be printable ASCII of at most 256 bytes"
            ));
        }
        let value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|_| format!("the value of the header `{name}` is not allowed"))?;
        out.push((parsed, value));
    }
    Ok(out)
}

impl VideoGenerate {
    pub(super) fn build(
        cfg: &VideoConfig,
        providers: &[(String, ProviderEntry)],
        read_env: &impl Fn(&str) -> Option<String>,
        ledger: Arc<Ledger>,
    ) -> Result<Self, String> {
        if cfg.model.trim().is_empty() {
            return Err("`model` is empty".into());
        }
        for (name, path) in [
            ("submit_path", Some(&cfg.submit_path)),
            ("status_path", Some(&cfg.status_path)),
            ("download_path", cfg.download_path.as_ref()),
        ] {
            if let Some(path) = path
                && (!path.starts_with('/')
                    || path.starts_with("//")
                    || path.chars().any(char::is_control))
            {
                return Err(format!("`{name}` must start with a single `/`"));
            }
        }
        if !cfg.status_path.contains("{id}")
            || cfg
                .download_path
                .as_ref()
                .is_some_and(|path| !path.contains("{id}"))
        {
            return Err("`status_path` and `download_path` must contain `{id}`".into());
        }
        if cfg.done_values.is_empty() {
            return Err("`done_values` is empty".into());
        }
        if cfg.url_field.is_none() && cfg.download_path.is_none() {
            return Err(
                "set `url_field` or `download_path` so the finished file can be found".into(),
            );
        }
        if cfg.max_seconds_per_call == 0
            || cfg.default_seconds == 0
            || cfg.default_seconds > cfg.max_seconds_per_call
        {
            return Err("`default_seconds` must be between 1 and `max_seconds_per_call`".into());
        }
        if cfg.max_concurrent == 0 {
            return Err("`max_concurrent` must be at least 1".into());
        }
        let template = cfg.body.as_deref().map(Template::parse).transpose()?;
        // An option that is set must have a place in the body: it is never dropped silently.
        for (option, set) in [
            ("aspect_ratio", cfg.aspect_ratio.is_some()),
            ("resolution", cfg.resolution.is_some()),
            ("audio", cfg.audio.is_some()),
            ("watermark", cfg.watermark.is_some()),
        ] {
            if set && !template.as_ref().is_some_and(|body| body.uses(option)) {
                return Err(if template.is_some() {
                    format!("`{option}` is set but `body` has no {{{option}}} to put it in")
                } else {
                    format!("`{option}` is set: set `body` to a template with {{{option}}} in it")
                });
            }
        }
        if cfg
            .aspect_ratio
            .as_deref()
            .is_some_and(|ratio| !valid_ratio(ratio))
        {
            return Err("`aspect_ratio` must look like 16:9, or be `adaptive`".into());
        }
        if cfg
            .resolution
            .as_deref()
            .is_some_and(|tier| !valid_resolution(tier))
        {
            return Err("`resolution` must be the service's word, such as 720P or 1080p".into());
        }
        let headers = check_headers(&cfg.headers)?;
        let connection = resolve_connection(
            ConnectionSpec {
                provider: cfg.provider.as_deref(),
                base_url: cfg.base_url.as_deref(),
                api_key_env: cfg.api_key_env.as_deref(),
                api_key: cfg.api_key.as_ref(),
            },
            providers,
            read_env,
        )?;
        let host = http::host_label(&connection.base_url);
        let backend = GenericVideo {
            http: Http::new(connection, cfg.timeout_secs).with_headers(headers),
            cfg: cfg.clone(),
            template: template.clone(),
        };
        Ok(Self {
            backend: Arc::new(backend),
            model: cfg.model.clone(),
            default_seconds: cfg.default_seconds,
            max_seconds_per_call: cfg.max_seconds_per_call,
            max_seconds_per_session: cfg.max_seconds_per_session,
            max_concurrent: cfg.max_concurrent,
            poll_interval: Duration::from_millis(cfg.poll_interval_ms.max(10)),
            job_timeout: Duration::from_secs(cfg.job_timeout_secs.max(1)),
            ledger,
            running: Arc::new(AtomicUsize::new(0)),
            host,
            template,
            aspect_ratio: cfg.aspect_ratio.clone(),
            resolution: cfg.resolution.clone(),
            audio: cfg.audio,
            watermark: cfg.watermark,
            header_names: cfg.headers.keys().cloned().collect(),
        })
    }

    fn takes(&self, option: &str) -> bool {
        self.template.as_ref().is_some_and(|body| body.uses(option))
    }

    /// Check what a call passes for its own use: the body must have a place for it and the value
    /// must be one the service could take.
    fn check_call(&self, args: &Args) -> Result<(), String> {
        for (option, given) in [
            ("aspect_ratio", args.aspect_ratio.is_some()),
            ("seed", args.seed.is_some()),
            ("negative_prompt", args.negative_prompt.is_some()),
        ] {
            if given && !self.takes(option) {
                return Err(format!(
                    "`{option}` is not used by this service: the section's `body` has no {{{option}}}"
                ));
            }
        }
        if args
            .aspect_ratio
            .as_deref()
            .is_some_and(|ratio| !valid_ratio(ratio))
        {
            return Err("`aspect_ratio` must look like 16:9, or be `adaptive`".into());
        }
        Ok(())
    }

    /// The `options:` line of the approval card.
    fn option_parts(&self, args: &ToolArgs) -> Vec<String> {
        let text = |name: &str| match args.named(name) {
            Some(Value::Str(text)) => Some(text.clone()),
            _ => None,
        };
        let flag = |on: Option<bool>| on.map(|on| if on { "on" } else { "off" });
        let mut parts = Vec::new();
        if let Some(ratio) = text("aspect_ratio").or_else(|| self.aspect_ratio.clone()) {
            parts.push(format!("ratio {}", clean(&ratio, 40, None)));
        }
        if let Some(tier) = &self.resolution {
            parts.push(format!("resolution {tier}"));
        }
        if let Some(audio) = flag(self.audio) {
            parts.push(format!("audio {audio}"));
        }
        if let Some(mark) = flag(self.watermark) {
            parts.push(format!("watermark {mark}"));
        }
        if let Some(Value::Int(seed)) = args.named("seed") {
            parts.push(format!("seed {seed}"));
        }
        if let Some(negative) = text("negative_prompt") {
            parts.push(format!("negative {}", model_text(&negative)));
        }
        if self.template.is_some() {
            parts.push("body template".into());
        }
        if !self.header_names.is_empty() {
            parts.push(format!("headers {}", self.header_names.join(" ")));
        }
        parts
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    prompt: String,
    seconds: Option<u32>,
    aspect_ratio: Option<String>,
    seed: Option<u64>,
    negative_prompt: Option<String>,
}

impl Tool for VideoGenerate {
    fn name(&self) -> &str {
        NAME
    }

    fn tier(&self) -> Tier {
        Tier::Three
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Start generating a video from a text prompt with the configured video service. This spends the user's credit and takes minutes. \
             It returns at once with a task handle. When the file is ready or the job fails, you get a notification with the saved path. \
             Use task.list to check progress and task.kill to cancel. You do not see the video.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        let mut properties = serde_json::json!({
            "prompt": {"type": "string", "description": "What the video shows."},
            "seconds": {"type": "integer", "minimum": 1, "maximum": self.max_seconds_per_call, "description": format!("Length in seconds. Default {}.", self.default_seconds)}
        });
        // Only what the body has a place for is offered to the model.
        if self.takes("aspect_ratio") {
            properties["aspect_ratio"] = serde_json::json!({
                "type": "string",
                "description": "Shape such as 16:9 or 9:16, or adaptive. Which the service takes depends on its model."
            });
        }
        if self.takes("seed") {
            properties["seed"] = serde_json::json!({
                "type": "integer", "minimum": 0,
                "description": "A number for the same video twice."
            });
        }
        if self.takes("negative_prompt") {
            properties["negative_prompt"] = serde_json::json!({
                "type": "string",
                "description": "What the video must not show."
            });
        }
        serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": ["prompt"],
            "additionalProperties": false
        })
    }

    fn invocation_provenance(
        &self,
        _args: &ToolArgs,
        ctx: &ToolCtx,
    ) -> Result<crate::permission::ResourceProvenance, RuntimeError> {
        Ok(crate::permission::ResourceProvenance::for_ctx(ctx).with_network())
    }

    fn preview_call<'a>(
        &'a self,
        args: &'a ToolArgs,
        ctx: &'a ToolCtx,
    ) -> BoxFut<'a, Option<String>> {
        Box::pin(async move {
            let seconds = match args.named("seconds") {
                Some(Value::Int(seconds)) if *seconds >= 1 => *seconds,
                _ => i64::from(self.default_seconds),
            };
            let prompt = match args.named("prompt") {
                Some(Value::Str(prompt)) => prompt.as_str(),
                _ => "",
            };
            let options = options_line(&self.option_parts(args))
                .map(|line| format!("{line} · "))
                .unwrap_or_default();
            Some(format!(
                "{seconds} s video · {} · {} · {options}{}",
                card_text(&self.model),
                spend_text(
                    &self.ledger,
                    ctx,
                    Meter::VideoSeconds,
                    self.max_seconds_per_session,
                    "seconds",
                    &self.host
                ),
                prompt_text(prompt)
            ))
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let args: Args = parse_args(NAME, args)?;
            check_text(NAME, "prompt", &args.prompt)?;
            if let Some(negative) = &args.negative_prompt {
                check_text(NAME, "negative_prompt", negative)?;
            }
            self.check_call(&args)
                .map_err(|reason| failed(NAME, reason))?;
            let seconds = args.seconds.unwrap_or(self.default_seconds);
            if seconds == 0 || seconds > self.max_seconds_per_call {
                return Err(failed(
                    NAME,
                    format!("`seconds` must be 1 to {}", self.max_seconds_per_call),
                ));
            }
            // The result comes back as a notification, so refuse before spending when there is no inbox.
            let (Some(registry), Some(hub)) = (ctx.task_registry.clone(), ctx.watch_hub.clone())
            else {
                return Err(failed(NAME, "background tasks are not available here"));
            };
            let dir = media_dir(ctx, NAME)?;
            let slot = RunningSlot::take(&self.running, self.max_concurrent)
                .map_err(|reason| failed(NAME, reason))?;
            let reservation = self
                .ledger
                .reserve(
                    &dir,
                    Meter::VideoSeconds,
                    u64::from(seconds),
                    self.max_seconds_per_session,
                    LIMIT_KEY,
                )
                .map_err(|reason| failed(NAME, reason))?;
            let request = MediaRequest {
                prompt: args.prompt,
                count: 1,
                size: None,
                voice: None,
                aspect_ratio: args.aspect_ratio.or_else(|| self.aspect_ratio.clone()),
                seed: args.seed,
                negative_prompt: args.negative_prompt,
                seconds: Some(seconds),
                stage_dir: dir.clone(),
                ..Default::default()
            };
            let (outcome, reservation) =
                super::submit(NAME, &*self.backend, &request, &ctx.cancel, reservation).await?;
            let job = match outcome {
                Outcome::Pending(job) => job,
                Outcome::Done(items) => {
                    // A service that answers at once needs no background task.
                    let mut files = Vec::new();
                    for item in items {
                        let dir = dir.clone();
                        let stored = tokio::task::spawn_blocking(move || store(&dir, item))
                            .await
                            .map_err(|error| failed(NAME, error))?
                            .map_err(|reason| failed(NAME, reason))?;
                        files.push(file_entry(&stored));
                    }
                    reservation.commit(u64::from(seconds));
                    return Ok(Value::from_json(serde_json::json!({
                        "kind": "video", "status": "done", "model": self.model, "files": files,
                    })));
                }
                Outcome::Retry(reason) => return Err(failed(NAME, reason)),
            };
            // The service has accepted the job, so its seconds stay counted whatever happens next.
            reservation.commit(u64::from(seconds));
            let handle = format!("media_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            // A child of the Flow's lifetime: closing the Flow or shutting the host down stops the
            // job at once, and `task.kill` cancels only this job.
            let cancel = ctx
                .instance_lifetime
                .as_ref()
                .map_or_else(CancellationToken::new, CancellationToken::child_token);
            let task = registry.register(
                TaskKind::Media,
                TaskDisplay {
                    label: format!("video: {}", clean(&request.prompt, 60, None)),
                    command: None,
                },
                handle.clone(),
                ctx.session_id.clone().unwrap_or_else(|| "anon".into()),
                cancel.clone(),
            );
            // A watcher stands for the running job: `watcher.list` shows it, `wait_for_watcher`
            // can wait on it, and its end is queued on it.
            let watcher = hub.register(
                WatchSource::Media {
                    handle: handle.clone(),
                },
                "media".into(),
                WatchMode::Once,
                self.job_timeout,
            );
            tokio::spawn(run_job(Job {
                backend: self.backend.clone(),
                watcher,
                request,
                id: job,
                handle: handle.clone(),
                registry,
                task: task.clone(),
                hub,
                cancel,
                interval: self.poll_interval,
                timeout: self.job_timeout,
                _slot: slot,
            }));
            Ok(Value::from_json(serde_json::json!({
                "kind": "video",
                "status": "running",
                "model": self.model,
                "seconds": seconds,
                "handle": handle,
                "task_id": task.to_string(),
                "note": "Started. You will be notified with the saved path when it is ready or if it fails. Use task.list to check and task.kill to cancel.",
            })))
        })
    }
}

/// One of the concurrent jobs. Dropping it frees the place.
struct RunningSlot(Arc<AtomicUsize>);

impl RunningSlot {
    fn take(running: &Arc<AtomicUsize>, max: usize) -> Result<Self, String> {
        let before = running.fetch_add(1, Ordering::SeqCst);
        if before >= max {
            running.fetch_sub(1, Ordering::SeqCst);
            return Err(format!(
                "{before} videos are already being made; wait for one to finish"
            ));
        }
        Ok(Self(running.clone()))
    }
}

impl Drop for RunningSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Job {
    backend: Arc<dyn MediaBackend>,
    watcher: WatcherId,
    request: MediaRequest,
    id: String,
    handle: String,
    registry: TaskRegistry,
    task: TaskId,
    hub: Arc<WatchHub>,
    cancel: CancellationToken,
    interval: Duration,
    timeout: Duration,
    _slot: RunningSlot,
}

enum Ended {
    Done(Vec<Generated>),
    Failed(String),
    Killed,
}

async fn run_job(job: Job) {
    let deadline = Instant::now() + job.timeout;
    let mut retries = 0;
    let ended = loop {
        tokio::select! {
            () = job.cancel.cancelled() => break Ended::Killed,
            () = tokio::time::sleep(job.interval) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        // The wrapper below also stops a slow poll, but it polls an instantly ready future first.
        if remaining.is_zero() {
            break Ended::Failed(format!("timed out after {} s", job.timeout.as_secs()));
        }
        let polled = tokio::select! {
            () = job.cancel.cancelled() => break Ended::Killed,
            polled = tokio::time::timeout(remaining, job.backend.poll(&job.id, &job.request)) => polled,
        };
        match polled {
            Err(_) => break Ended::Failed(format!("timed out after {} s", job.timeout.as_secs())),
            Ok(Ok(Outcome::Pending(_))) => retries = 0,
            Ok(Ok(Outcome::Retry(reason))) => {
                retries += 1;
                if retries >= MAX_RETRIES {
                    break Ended::Failed(reason);
                }
            }
            Ok(Ok(Outcome::Done(items))) => break Ended::Done(items),
            Ok(Err(reason)) => break Ended::Failed(reason),
        }
    };
    let (status, notice) = match ended {
        Ended::Killed => (TaskStatus::Killed, None),
        Ended::Failed(reason) => (
            TaskStatus::Err,
            Some(format!(
                "Video {} failed: {}",
                job.handle,
                clean(&reason, 300, None)
            )),
        ),
        Ended::Done(items) => {
            let dir = job.request.stage_dir.clone();
            let mut lines = Vec::new();
            let mut error = None;
            for item in items {
                let dir = dir.clone();
                match tokio::task::spawn_blocking(move || store(&dir, item)).await {
                    Ok(Ok(file)) => lines.push(format!(
                        "{} ({}, {} bytes)",
                        file.path.display(),
                        file.mime,
                        file.bytes
                    )),
                    Ok(Err(reason)) => error = Some(reason),
                    Err(join) => error = Some(join.to_string()),
                }
            }
            match error {
                Some(reason) => (
                    TaskStatus::Err,
                    Some(format!(
                        "Video {} failed: {}",
                        job.handle,
                        clean(&reason, 300, None)
                    )),
                ),
                None => (
                    TaskStatus::Ok,
                    Some(format!(
                        "Video {} is ready: {}. You have not seen it; tell the user where it is.",
                        job.handle,
                        lines.join(", ")
                    )),
                ),
            }
        }
    };
    job.registry.finish(&job.task, status);
    match notice {
        Some(text) => {
            // A `Once` watcher leaves the hub as its event is queued.
            job.hub.enqueue_event(WatchEvent {
                watcher_id: job.watcher,
                source: WatchSource::Media { handle: job.handle },
                pattern: "media".into(),
                row: None,
                col: None,
                text,
                timestamp: chrono::Utc::now(),
                timed_out: false,
                exited: false,
                timeout: job.timeout,
            });
        }
        None => {
            job.hub.unregister(&job.watcher);
        }
    }
}

struct GenericVideo {
    http: Http,
    cfg: VideoConfig,
    template: Option<Template>,
}

fn dot<'a>(json: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    json.pointer(&format!("/{}", path.replace('.', "/")))
}

fn text_of(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// `.` and `..` stay dot segments even when percent-encoded, so they would climb a level in the
/// status path.
fn valid_job_id(id: &str) -> bool {
    (1..=200).contains(&id.len()) && !id.chars().any(char::is_control) && !matches!(id, "." | "..")
}

impl GenericVideo {
    /// The request body. Without a template it is `{model, prompt, seconds}`.
    fn body(&self, request: &MediaRequest) -> serde_json::Value {
        let seconds = request.seconds.unwrap_or(self.cfg.default_seconds);
        match &self.template {
            None => serde_json::json!({
                "model": self.cfg.model,
                "prompt": request.prompt,
                "seconds": seconds,
            }),
            Some(template) => template.render(&Fill {
                model: &self.cfg.model,
                prompt: &request.prompt,
                duration: seconds,
                aspect_ratio: request.aspect_ratio.as_deref(),
                resolution: self.cfg.resolution.as_deref(),
                seed: request.seed,
                negative_prompt: request.negative_prompt.as_deref(),
                audio: self.cfg.audio,
                watermark: self.cfg.watermark,
            }),
        }
    }

    fn path(&self, template: &str, job: &str) -> String {
        template.replace("{id}", &encode_segment(job))
    }

    async fn download(
        &self,
        request: reqwest::RequestBuilder,
        stage_dir: &std::path::Path,
    ) -> Result<Outcome, String> {
        let mut response = request
            .send()
            .await
            .map_err(|error| self.http.send_error(error))?;
        if !response.status().is_success() {
            return Err(http::status_error(response, self.http.key()).await);
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let max = self.cfg.max_video_bytes;
        if response.content_length().is_some_and(|length| length > max) {
            return Err(format!("the video is larger than the {max} byte limit"));
        }
        tokio::fs::create_dir_all(stage_dir)
            .await
            .map_err(|error| format!("saving the file failed: {error}"))?;
        let path = stage_dir.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4()));
        // Removes the file when this future ends any way but success, including when it is
        // dropped by a kill, a timeout or a closing Flow.
        let mut part = PartFile(Some(path.clone()));
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(&path)
            .await
            .map_err(|error| format!("saving the file failed: {error}"))?;
        let result = async {
            let mut hasher = blake3::Hasher::new();
            let mut head = Vec::new();
            let mut bytes = 0u64;
            while let Some(chunk) = response.chunk().await.map_err(|error| {
                format!(
                    "reading the video failed: {}",
                    clean(&error.without_url().to_string(), 120, None)
                )
            })? {
                bytes += chunk.len() as u64;
                if bytes > max {
                    return Err(format!("the video is larger than the {max} byte limit"));
                }
                if head.len() < 16 {
                    head.extend_from_slice(&chunk[..chunk.len().min(16 - head.len())]);
                }
                hasher.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .map_err(|error| format!("saving the file failed: {error}"))?;
            }
            file.flush()
                .await
                .map_err(|error| format!("saving the file failed: {error}"))?;
            let (mime, ext) = sniff(&head, &content_type)
                .ok_or("the service returned a file that is not a video")?;
            Ok::<_, String>(Generated {
                payload: Payload::Staged {
                    path: path.clone(),
                    blake3: hasher.finalize().to_hex().to_string(),
                    bytes,
                },
                mime: mime.into(),
                ext,
                revised_prompt: None,
            })
        }
        .await;
        drop(file);
        let item = result?;
        part.0 = None;
        Ok(Outcome::Done(vec![item]))
    }
}

/// A download being written. Dropping it deletes the file unless the path was taken out.
struct PartFile(Option<std::path::PathBuf>);

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl MediaBackend for GenericVideo {
    fn submit<'a>(&'a self, request: &'a MediaRequest) -> BoxFut<'a, Result<Outcome, Failure>> {
        Box::pin(async move {
            let body = self.body(request);
            let response = self
                .http
                .request(Method::POST, &self.cfg.submit_path)
                .json(&body)
                .send()
                .await
                .map_err(|error| self.http.send_failure(error))?;
            if !response.status().is_success() {
                return Err(http::status_failure(response, self.http.key()).await);
            }
            let json = http::read_json(response, SMALL_JSON_BYTES).await?;
            let id = dot(&json, &self.cfg.id_field)
                .and_then(text_of)
                .filter(|id| valid_job_id(id))
                .ok_or_else(|| {
                    format!(
                        "the service did not return a job id in `{}`",
                        self.cfg.id_field
                    )
                })?;
            Ok(Outcome::Pending(id))
        })
    }

    fn poll<'a>(
        &'a self,
        job: &'a str,
        request: &'a MediaRequest,
    ) -> BoxFut<'a, Result<Outcome, String>> {
        Box::pin(async move {
            let response = match self
                .http
                .request(Method::GET, &self.path(&self.cfg.status_path, job))
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => return Ok(Outcome::Retry(self.http.send_error(error))),
            };
            let status = response.status();
            if status.is_server_error() || status.as_u16() == 429 {
                return Ok(Outcome::Retry(
                    http::status_error(response, self.http.key()).await,
                ));
            }
            if !status.is_success() {
                return Err(http::status_error(response, self.http.key()).await);
            }
            let json = http::read_json(response, SMALL_JSON_BYTES).await?;
            let state = dot(&json, &self.cfg.status_field)
                .and_then(text_of)
                .ok_or_else(|| format!("the status response has no `{}`", self.cfg.status_field))?;
            let is = |values: &[String]| {
                values
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(&state))
            };
            if is(&self.cfg.failed_values) {
                let reason = dot(&json, &self.cfg.error_field)
                    .and_then(|error| {
                        text_of(error).or_else(|| error.get("message").and_then(text_of))
                    })
                    .unwrap_or_else(|| format!("the job ended as `{}`", clean(&state, 40, None)));
                return Err(clean(&reason, 300, self.http.key()));
            }
            if !is(&self.cfg.done_values) {
                return Ok(Outcome::Pending(job.to_string()));
            }
            let located = self
                .cfg
                .url_field
                .as_deref()
                .and_then(|field| dot(&json, field))
                .and_then(text_of);
            let download = match located {
                Some(location) if location.starts_with('/') => {
                    self.http.request(Method::GET, &location)
                }
                Some(location) => {
                    let url = Url::parse(&location)
                        .map_err(|_| "the download URL is invalid".to_string())?;
                    self.http.download(&url, &self.cfg.download_hosts)?
                }
                None => match &self.cfg.download_path {
                    Some(path) => self.http.request(Method::GET, &self.path(path, job)),
                    None => {
                        return Err("the job finished but the response has no download URL".into());
                    }
                },
            };
            self.download(download, &request.stage_dir).await
        })
    }
}

/// `(MIME type, extension)` from the first bytes, else from a `video/*` content type.
fn sniff(head: &[u8], content_type: &str) -> Option<(&'static str, &'static str)> {
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(if &head[8..12] == b"qt  " {
            ("video/quicktime", "mov")
        } else {
            ("video/mp4", "mp4")
        });
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(("video/webm", "webm"));
    }
    match content_type.split(';').next().unwrap_or_default().trim() {
        "video/mp4" => Some(("video/mp4", "mp4")),
        "video/webm" => Some(("video/webm", "webm")),
        "video/quicktime" => Some(("video/quicktime", "mov")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MP4: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isomvideo-bytes";

    struct Fixture {
        server: MockServer,
        dir: tempfile::TempDir,
        ctx: ToolCtx,
        hub: Arc<WatchHub>,
        registry: TaskRegistry,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let hub = Arc::new(WatchHub::new());
        let registry = TaskRegistry::new();
        let mut ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        ctx.watch_hub = Some(hub.clone());
        ctx.task_registry = Some(registry.clone());
        Fixture {
            server: MockServer::start().await,
            dir,
            ctx,
            hub,
            registry,
        }
    }

    fn tool(fixture: &Fixture, extra: &str) -> VideoGenerate {
        let cfg: VideoConfig = toml::from_str(&format!(
            "base_url = \"{}\"\napi_key = \"{KEY}\"\nmodel = \"vid-1\"\nurl_field = \"result.url\"\npoll_interval_ms = 20\n{extra}",
            fixture.server.uri()
        ))
        .unwrap();
        VideoGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).unwrap()
    }

    fn prompt(text: &str, seconds: Option<i64>) -> ToolArgs {
        let mut fields = vec![("prompt", Value::Str(text.into()))];
        if let Some(seconds) = seconds {
            fields.push(("seconds", Value::Int(seconds)));
        }
        named(&fields)
    }

    async fn submit_ok(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/videos"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .and(body_partial_json(
                serde_json::json!({"model": "vid-1", "prompt": "a boat", "seconds": 5}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "job1"})),
            )
            .mount(server)
            .await;
    }

    async fn status(server: &MockServer, body: serde_json::Value, times: Option<u64>) {
        let mock = Mock::given(method("GET"))
            .and(path("/videos/job1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body));
        match times {
            Some(times) => mock.up_to_n_times(times).mount(server).await,
            None => mock.mount(server).await,
        }
    }

    /// The batch the agent would receive for the next model call.
    async fn event_text(fixture: &Fixture) -> String {
        tokio::time::timeout(Duration::from_secs(10), fixture.hub.wait_for_pending())
            .await
            .expect("a completion notice");
        fixture.hub.take_pending_prompt().unwrap()
    }

    #[tokio::test]
    async fn runs_in_the_background_downloads_and_notifies_the_agent() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(&f.server, serde_json::json!({"status": "running"}), Some(2)).await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": "/files/job1.mp4"}}),
            None,
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/files/job1.mp4"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/octet-stream")
                    .set_body_bytes(MP4),
            )
            .expect(1)
            .mount(&f.server)
            .await;
        let started = tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(started["status"], "running");
        let handle = started["handle"].as_str().unwrap().to_string();
        let snapshot = f.registry.lookup_by_handle(&handle).unwrap();
        assert_eq!(snapshot.kind, TaskKind::Media);
        assert_eq!(snapshot.status, TaskStatus::Running);

        let text = event_text(&f).await;
        assert!(
            text.contains(&handle) && text.contains("is ready") && text.contains("video/mp4"),
            "{text}"
        );
        let saved: Vec<_> = std::fs::read_dir(f.dir.path().join("media"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "mp4"))
            .collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(std::fs::read(&saved[0]).unwrap(), MP4);
        assert!(text.contains(&saved[0].display().to_string()));
        assert_eq!(
            f.registry.lookup_by_handle(&handle).unwrap().status,
            TaskStatus::Ok
        );
    }

    #[tokio::test]
    async fn the_notice_reaches_the_agent_as_a_watcher_batch() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": "/v.mp4"}}),
            None,
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/v.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(MP4))
            .mount(&f.server)
            .await;
        let started = tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        f.hub.wait_for_pending().await;
        let prompt = f.hub.take_pending_prompt().unwrap();
        let handle = started["handle"].as_str().unwrap();
        assert!(
            prompt.contains(&format!("[media {handle}] Video {handle} is ready")),
            "{prompt}"
        );
        assert!(prompt.contains("not a new user request"));
    }

    #[tokio::test]
    async fn the_download_path_is_used_when_the_status_has_no_url() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(&f.server, serde_json::json!({"status": "COMPLETED"}), None).await;
        Mock::given(method("GET"))
            .and(path("/videos/job1/content"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "video/mp4")
                    .set_body_bytes(MP4),
            )
            .mount(&f.server)
            .await;
        tool(&f, "download_path = \"/videos/{id}/content\"\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("is ready"));
    }

    #[tokio::test]
    async fn a_failed_job_is_reported_without_the_key() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(
            &f.server,
            serde_json::json!({"status": "failed", "error": format!("rejected {KEY}\nby policy")}),
            None,
        )
        .await;
        let started = tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        let text = event_text(&f).await;
        assert!(
            text.contains("failed") && text.contains("rejected [redacted] by policy"),
            "{text}"
        );
        assert!(!text.contains(KEY));
        let handle = started["handle"].as_str().unwrap();
        assert_eq!(
            f.registry.lookup_by_handle(handle).unwrap().status,
            TaskStatus::Err
        );
    }

    #[tokio::test]
    async fn seconds_over_the_session_limit_are_refused_before_submitting() {
        let f = fixture().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "job1"})),
            )
            .expect(1)
            .mount(&f.server)
            .await;
        status(&f.server, serde_json::json!({"status": "running"}), None).await;
        let tool = tool(
            &f,
            "max_seconds_per_session = 10\nmax_seconds_per_call = 8\n",
        );
        tool.call(prompt("a boat", Some(6)), &f.ctx).await.unwrap();
        let error = tool
            .call(prompt("a boat", Some(5)), &f.ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("6 of 10 used, 5 requested")
                && error.contains("max_seconds_per_session"),
            "{error}"
        );
        let error = tool
            .call(prompt("a boat", Some(9)), &f.ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("1 to 8"), "{error}");
    }

    #[tokio::test]
    async fn a_refused_submission_gives_its_seconds_back_and_starts_no_task() {
        let f = fixture().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(402)
                    .set_body_json(serde_json::json!({"error": {"message": "no credit"}})),
            )
            .mount(&f.server)
            .await;
        let tool = tool(&f, "max_seconds_per_session = 5\n");
        for _ in 0..2 {
            let error = tool
                .call(prompt("a boat", Some(5)), &f.ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("402") && error.contains("no credit"),
                "{error}"
            );
        }
        assert!(
            f.registry
                .list(&crate::task_registry::TaskFilter::all())
                .is_empty()
        );
    }

    #[tokio::test]
    async fn an_ok_answer_without_a_job_id_keeps_the_seconds_counted() {
        let f = fixture().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&f.server)
            .await;
        let tool = tool(&f, "max_seconds_per_session = 5\n");
        let first = tool.call(prompt("a boat", Some(5)), &f.ctx).await;
        assert!(first.unwrap_err().to_string().contains("job id"));
        let second = tool.call(prompt("a boat", Some(5)), &f.ctx).await;
        assert!(second.unwrap_err().to_string().contains("session limit"));
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_oversize_download_fails_the_job_and_leaves_no_file() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": "/big.mp4"}}),
            None,
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/big.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(MP4))
            .mount(&f.server)
            .await;
        tool(&f, "max_video_bytes = 8\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        let text = event_text(&f).await;
        assert!(
            text.contains("failed") && text.contains("larger than the 8 byte limit"),
            "{text}"
        );
        let leftovers: Vec<_> = std::fs::read_dir(f.dir.path().join("media"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "usage.json")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[tokio::test]
    async fn a_file_that_is_not_a_video_is_refused() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": "/page"}}),
            None,
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/html")
                    .set_body_string("<html>sign in</html>"),
            )
            .mount(&f.server)
            .await;
        tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("not a video"));
    }

    #[tokio::test]
    async fn a_download_host_must_be_the_configured_one_or_listed() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": "http://169.254.169.254/latest/x.mp4"}}),
            None,
        )
        .await;
        tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("download_hosts"));
    }

    #[tokio::test]
    async fn a_job_that_never_finishes_times_out() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(&f.server, serde_json::json!({"status": "running"}), None).await;
        tool(&f, "job_timeout_secs = 1\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("timed out after 1 s"));
    }

    #[tokio::test]
    async fn a_busy_service_is_retried_but_not_forever() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        Mock::given(method("GET"))
            .and(path("/videos/job1"))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .up_to_n_times(2)
            .mount(&f.server)
            .await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": "/ok.mp4"}}),
            None,
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/ok.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(MP4))
            .mount(&f.server)
            .await;
        tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("is ready"));

        let g = fixture().await;
        submit_ok(&g.server).await;
        Mock::given(method("GET"))
            .and(path("/videos/job1"))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .mount(&g.server)
            .await;
        tool(&g, "")
            .call(prompt("a boat", None), &g.ctx)
            .await
            .unwrap();
        let text = event_text(&g).await;
        assert!(text.contains("failed") && text.contains("503"), "{text}");
    }

    #[tokio::test]
    async fn a_job_id_cannot_add_path_segments_or_a_query_to_the_status_request() {
        let f = fixture().await;
        Mock::given(method("POST"))
            .and(path("/videos"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "a/../b?x=1"})),
            )
            .mount(&f.server)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"status": "running"})),
            )
            .mount(&f.server)
            .await;
        tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        let polled = loop {
            let requests = f.server.received_requests().await.unwrap();
            if let Some(request) = requests
                .iter()
                .find(|request| request.method.as_str() == "GET")
            {
                break request.url.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(polled.path(), "/videos/a%2F%2E%2E%2Fb%3Fx%3D1");
        assert_eq!(polled.query(), None);
    }

    #[tokio::test]
    async fn killing_the_task_stops_polling_and_sends_no_notice() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(&f.server, serde_json::json!({"status": "running"}), None).await;
        let started = tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        let snapshot = f
            .registry
            .lookup_by_handle(started["handle"].as_str().unwrap())
            .unwrap();
        f.registry.kill_from_operator(&snapshot.id);
        for _ in 0..100 {
            if f.registry.lookup(&snapshot.id).unwrap().status == TaskStatus::Killed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            f.registry.lookup(&snapshot.id).unwrap().status,
            TaskStatus::Killed
        );
        // The watcher that stood for the job is gone too, and nothing was queued.
        for _ in 0..100 {
            if !f.hub.has_active_watchers() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!f.hub.has_active_watchers());
        assert!(!f.hub.has_pending_events());
    }

    /// A server for the file download. It records each raw request and sends the first 16 bytes
    /// of `MP4` as a chunked body; then it either stalls for good or sends the rest.
    async fn raw_video_server(
        stall: bool,
    ) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    log.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buffer[..read]).into_owned());
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: video/mp4\r\ntransfer-encoding: chunked\r\n\r\n10\r\n",
                        )
                        .await;
                    let _ = socket.write_all(&MP4[..16]).await;
                    let _ = socket.write_all(b"\r\n").await;
                    if stall {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                        return;
                    }
                    let rest = &MP4[16..];
                    let _ = socket
                        .write_all(format!("{:x}\r\n", rest.len()).as_bytes())
                        .await;
                    let _ = socket.write_all(rest).await;
                    let _ = socket.write_all(b"\r\n0\r\n\r\n").await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (address, seen)
    }

    fn part_files(f: &Fixture) -> Vec<String> {
        std::fs::read_dir(f.dir.path().join("media"))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with(".part-"))
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn wait_for(mut done: impl FnMut() -> bool) {
        for _ in 0..250 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the condition was not reached in time");
    }

    async fn serve_done_with_url(f: &Fixture, url: String) {
        submit_ok(&f.server).await;
        status(
            &f.server,
            serde_json::json!({"status": "completed", "result": {"url": url}}),
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn a_killed_download_leaves_no_part_file() {
        let f = fixture().await;
        let (address, _) = raw_video_server(true).await;
        serve_done_with_url(&f, format!("http://{address}/v.mp4")).await;
        let started = tool(&f, "download_hosts = [\"127.0.0.1\"]\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap()
            .to_json()
            .unwrap();
        wait_for(|| !part_files(&f).is_empty()).await;
        let task = f
            .registry
            .lookup_by_handle(started["handle"].as_str().unwrap())
            .unwrap();
        f.registry.kill_from_operator(&task.id);
        wait_for(|| f.registry.lookup(&task.id).unwrap().status == TaskStatus::Killed).await;
        assert_eq!(part_files(&f), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_job_that_times_out_mid_download_leaves_no_part_file() {
        let f = fixture().await;
        let (address, _) = raw_video_server(true).await;
        serve_done_with_url(&f, format!("http://{address}/v.mp4")).await;
        tool(
            &f,
            "download_hosts = [\"127.0.0.1\"]\njob_timeout_secs = 1\n",
        )
        .call(prompt("a boat", None), &f.ctx)
        .await
        .unwrap();
        assert!(event_text(&f).await.contains("timed out"));
        assert_eq!(part_files(&f), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_listed_download_host_is_used_and_never_gets_the_key() {
        let f = fixture().await;
        let (address, seen) = raw_video_server(false).await;
        serve_done_with_url(&f, format!("http://{address}/v.mp4")).await;
        tool(&f, "download_hosts = [\"127.0.0.1\"]\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("is ready"));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /v.mp4 "), "{}", requests[0]);
        assert!(
            !requests[0].to_ascii_lowercase().contains("authorization")
                && !requests[0].contains(KEY),
            "{}",
            requests[0]
        );
        // The key does go to the configured host.
        let submit = f.server.received_requests().await.unwrap();
        assert!(submit[0].headers.contains_key("authorization"));
    }

    #[tokio::test]
    async fn a_host_that_is_not_listed_is_refused_even_on_the_configured_port() {
        let f = fixture().await;
        // Same scheme and port as the configured server, other host name: not the same origin.
        let port = f.server.address().port();
        serve_done_with_url(&f, format!("http://localhost:{port}/v.mp4")).await;
        tool(&f, "download_hosts = [\"cdn.example\"]\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("download_hosts"));
        let paths: Vec<_> = f
            .server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.url.path().to_string())
            .collect();
        assert!(!paths.contains(&"/v.mp4".to_string()), "{paths:?}");
    }

    #[tokio::test]
    async fn a_chunked_video_over_the_limit_fails_the_job_and_the_limit_itself_is_kept() {
        let f = fixture().await;
        let (address, _) = raw_video_server(false).await;
        serve_done_with_url(&f, format!("http://{address}/v.mp4")).await;
        let hosts = "download_hosts = [\"127.0.0.1\"]\n";
        // The raw server sends no Content-Length, so only the running count can stop it.
        tool(&f, &format!("{hosts}max_video_bytes = {}\n", MP4.len() - 1))
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        let text = event_text(&f).await;
        assert!(text.contains("larger than the"), "{text}");
        assert_eq!(part_files(&f), Vec::<String>::new());
        let published = |f: &Fixture| {
            std::fs::read_dir(f.dir.path().join("media"))
                .unwrap()
                .filter(|entry| {
                    entry
                        .as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".mp4")
                })
                .count()
        };
        assert_eq!(published(&f), 0);
        tool(&f, &format!("{hosts}max_video_bytes = {}\n", MP4.len()))
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("is ready"));
        assert_eq!(published(&f), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_saved_video_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture().await;
        let (address, _) = raw_video_server(false).await;
        serve_done_with_url(&f, format!("http://{address}/v.mp4")).await;
        tool(&f, "download_hosts = [\"127.0.0.1\"]\n")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        assert!(event_text(&f).await.contains("is ready"));
        let saved = std::fs::read_dir(f.dir.path().join("media"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "mp4"))
            .unwrap();
        let mode = std::fs::metadata(saved).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[tokio::test]
    async fn the_approval_line_shows_seconds_host_spend_and_a_cut_prompt() {
        let f = fixture().await;
        let tool = tool(&f, "max_seconds_per_session = 60\n");
        let host = f.server.uri().trim_start_matches("http://").to_string();
        let line = tool
            .preview_call(&prompt(&"v".repeat(200), Some(8)), &f.ctx)
            .await
            .unwrap();
        assert!(line.starts_with("8 s video · vid-1 · "), "{line}");
        assert!(
            line.contains(&format!("{host} · 0/60 seconds used")),
            "{line}"
        );
        assert!(
            line.ends_with(&format!("{}… (200 characters)", "v".repeat(160))),
            "{line}"
        );
    }

    #[test]
    fn a_job_id_must_be_short_printable_and_not_a_dot_segment() {
        assert!(valid_job_id("job_1-a.b"));
        assert!(valid_job_id("..."));
        assert!(valid_job_id(&"a".repeat(200)));
        assert!(!valid_job_id(""));
        assert!(!valid_job_id(&"a".repeat(201)));
        assert!(!valid_job_id("a\nb"));
        assert!(!valid_job_id("a\u{7}"));
        assert!(!valid_job_id("."));
        assert!(!valid_job_id(".."));
    }

    #[tokio::test]
    async fn a_service_that_names_the_job_dot_dot_is_refused_before_any_poll() {
        let f = fixture().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": ".."})))
            .mount(&f.server)
            .await;
        let error = tool(&f, "")
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("job id"), "{error}");
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn only_max_concurrent_jobs_run_at_once() {
        let f = fixture().await;
        submit_ok(&f.server).await;
        status(&f.server, serde_json::json!({"status": "running"}), None).await;
        let tool = tool(&f, "max_concurrent = 1\n");
        tool.call(prompt("a boat", None), &f.ctx).await.unwrap();
        let error = tool
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("already being made"), "{error}");
    }

    #[tokio::test]
    async fn without_a_task_registry_and_inbox_nothing_is_spent() {
        let f = fixture().await;
        let bare = ToolCtx::new().with_session_dir(f.dir.path().to_path_buf());
        let error = tool(&f, "")
            .call(prompt("a boat", None), &bare)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("background tasks are not available"),
            "{error}"
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn a_config_that_cannot_find_the_file_or_has_bad_paths_is_rejected() {
        let build = |extra: &str| {
            let cfg: VideoConfig = toml::from_str(&format!(
                "base_url = \"https://h.example\"\nmodel = \"m\"\n{extra}"
            ))
            .unwrap();
            VideoGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).is_ok()
        };
        assert!(build("url_field = \"url\"\n"));
        assert!(!build(""), "no way to find the file");
        assert!(
            !build("url_field = \"url\"\nstatus_path = \"/videos\"\n"),
            "no id placeholder"
        );
        assert!(!build(
            "url_field = \"url\"\nsubmit_path = \"//evil.example/x\"\n"
        ));
        assert!(!build("url_field = \"url\"\ndefault_seconds = 50\n"));
    }

    #[test]
    fn job_ids_are_text_or_numbers_and_sniffing_knows_mp4_webm_mov() {
        assert_eq!(text_of(&serde_json::json!(42)).as_deref(), Some("42"));
        assert!(text_of(&serde_json::json!({"a": 1})).is_none());
        assert_eq!(
            dot(&serde_json::json!({"a": {"b": ["x"]}}), "a.b.0"),
            Some(&serde_json::json!("x"))
        );
        assert_eq!(sniff(MP4, "").unwrap().1, "mp4");
        assert_eq!(sniff(b"\0\0\0\x14ftypqt  ....", "").unwrap().1, "mov");
        assert_eq!(sniff(&[0x1A, 0x45, 0xDF, 0xA3, 0], "").unwrap().1, "webm");
        assert_eq!(sniff(b"zzzz", "video/webm; codecs=vp9").unwrap().1, "webm");
        assert!(sniff(b"<html>", "text/html").is_none());
    }

    // The body template, the headers and the typed options.

    const MINIMAX_BODY: &str = r#"{"model": "{model}", "content": [{"type": "text", "text": "{prompt}"}], "duration": "{duration}", "resolution": "{resolution}", "ratio": "{aspect_ratio}", "generate_audio": "{audio}", "seed": "{seed}", "negative": "{negative_prompt}", "watermark": "{watermark}"}"#;

    /// A section extra with the template as a TOML literal string.
    fn with_body(body: &str, more: &str) -> String {
        format!("body = '''{body}'''\n{more}")
    }

    fn refused_at_save(extra: &str) -> String {
        let cfg: VideoConfig = toml::from_str(&format!(
            "base_url = \"https://h.example/v1\"\napi_key = \"{KEY}\"\nmodel = \"vid-1\"\nurl_field = \"result.url\"\n{extra}"
        ))
        .unwrap();
        match VideoGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())) {
            Ok(_) => panic!("was saved: {extra}"),
            Err(reason) => reason,
        }
    }

    fn saved(extra: &str) {
        let cfg: VideoConfig = toml::from_str(&format!(
            "base_url = \"https://h.example/v1\"\napi_key = \"{KEY}\"\nmodel = \"vid-1\"\nurl_field = \"result.url\"\n{extra}"
        ))
        .unwrap();
        if let Err(reason) = VideoGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default()))
        {
            panic!("refused: {reason}: {extra}");
        }
    }

    async fn body_sent(server: &MockServer) -> serde_json::Value {
        let requests = server.received_requests().await.unwrap();
        let post = requests
            .iter()
            .rfind(|request| request.method.as_str() == "POST")
            .expect("a submit");
        serde_json::from_slice(&post.body).unwrap()
    }

    async fn accept_any(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/videos"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "job1"})),
            )
            .mount(server)
            .await;
        status(server, serde_json::json!({"status": "running"}), None).await;
    }

    #[tokio::test]
    async fn the_body_template_is_filled_with_the_typed_options_and_what_is_not_set_is_not_sent() {
        let f = fixture().await;
        accept_any(&f.server).await;
        let extra = with_body(
            MINIMAX_BODY,
            "aspect_ratio = \"16:9\"\nresolution = \"768P\"\naudio = false\n",
        );
        let started = tool(&f, &extra)
            .call(
                named(&[
                    ("prompt", Value::Str("a boat".into())),
                    ("seconds", Value::Int(6)),
                    ("seed", Value::Int(0)),
                ]),
                &f.ctx,
            )
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(started["status"], "running");
        assert_eq!(
            body_sent(&f.server).await,
            serde_json::json!({
                "model": "vid-1",
                "content": [{"type": "text", "text": "a boat"}],
                "duration": 6,
                "resolution": "768P",
                "ratio": "16:9",
                "generate_audio": false,
                "seed": 0,
            })
        );
        // The model's ratio wins over the section's, and nothing else is added.
        let more = tool(&f, &with_body(MINIMAX_BODY, ""));
        more.call(
            named(&[
                ("prompt", Value::Str("x".into())),
                ("aspect_ratio", Value::Str("9:16".into())),
                ("negative_prompt", Value::Str("blur".into())),
            ]),
            &f.ctx,
        )
        .await
        .unwrap();
        assert_eq!(
            body_sent(&f.server).await,
            serde_json::json!({
                "model": "vid-1",
                "content": [{"type": "text", "text": "x"}],
                "duration": 5,
                "ratio": "9:16",
                "negative": "blur",
            })
        );
    }

    #[tokio::test]
    async fn without_a_body_the_request_is_the_old_flat_one() {
        let f = fixture().await;
        accept_any(&f.server).await;
        tool(&f, "")
            .call(prompt("a boat", Some(7)), &f.ctx)
            .await
            .unwrap();
        assert_eq!(
            body_sent(&f.server).await,
            serde_json::json!({"model": "vid-1", "prompt": "a boat", "seconds": 7})
        );
    }

    #[test]
    fn an_option_that_is_set_needs_a_place_in_the_body_and_the_body_needs_the_prompt_and_the_length()
     {
        for (option, line) in [
            ("aspect_ratio", "aspect_ratio = \"16:9\"\n"),
            ("resolution", "resolution = \"720P\"\n"),
            ("audio", "audio = true\n"),
            ("watermark", "watermark = false\n"),
        ] {
            let reason = refused_at_save(line);
            assert!(
                reason.contains("set `body`") && reason.contains(&format!("{{{option}}}")),
                "{reason}"
            );
            let flat = r#"{"p": "{prompt}", "d": "{duration}"}"#;
            let reason = refused_at_save(&with_body(flat, line));
            assert!(
                reason.contains(&format!("`{option}` is set but `body` has no {{{option}}}")),
                "{reason}"
            );
            saved(&with_body(MINIMAX_BODY, line));
        }
        assert!(refused_at_save(&with_body(r#"{"p": "{prompt}"}"#, "")).contains("{duration}"));
        assert!(refused_at_save(&with_body(r#"{"d": "{duration}"}"#, "")).contains("{prompt}"));
        assert!(refused_at_save(&with_body("not json", "")).contains("not valid JSON"));
        assert!(refused_at_save("aspect_ratio = \"16-9\"\nbody = '''{\"p\": \"{prompt}\", \"d\": \"{duration}\", \"r\": \"{aspect_ratio}\"}'''\n").contains("16:9"));
        let reason = refused_at_save(&with_body(MINIMAX_BODY, "resolution = \"bad value!\"\n"));
        assert!(reason.contains("720P"), "{reason}");
        saved(&with_body(
            MINIMAX_BODY,
            "aspect_ratio = \"adaptive\"\nresolution = \"2K\"\n",
        ));
    }

    #[tokio::test]
    async fn a_call_may_pass_only_what_the_body_has_a_place_for() {
        let f = fixture().await;
        accept_any(&f.server).await;
        let flat = tool(&f, "");
        for (name, value) in [
            ("aspect_ratio", Value::Str("16:9".into())),
            ("seed", Value::Int(1)),
            ("negative_prompt", Value::Str("blur".into())),
        ] {
            let message = flat
                .call(
                    named(&[("prompt", Value::Str("x".into())), (name, value)]),
                    &f.ctx,
                )
                .await
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(&format!("`{name}` is not used"))
                    && message.contains(&format!("{{{name}}}")),
                "{message}"
            );
        }
        let with = tool(&f, &with_body(MINIMAX_BODY, ""));
        for (name, value, word) in [
            ("aspect_ratio", Value::Str("wide".into()), "16:9"),
            ("aspect_ratio", Value::Str("16:".into()), "16:9"),
            ("negative_prompt", Value::Str("  ".into()), "is empty"),
        ] {
            let message = with
                .call(
                    named(&[("prompt", Value::Str("x".into())), (name, value)]),
                    &f.ctx,
                )
                .await
                .unwrap_err()
                .to_string();
            assert!(message.contains(word), "{name}: {message}");
        }
        assert!(f.server.received_requests().await.unwrap().is_empty());
        // Nothing was counted for the refused calls.
        let counted = media_dir(&f.ctx, "")
            .ok()
            .and_then(|dir| flat.ledger.used(&dir, Meter::VideoSeconds));
        assert_eq!(counted.unwrap_or(0), 0);
    }

    #[tokio::test]
    async fn headers_go_with_the_requests_to_the_service_and_not_to_another_host() {
        let f = fixture().await;
        Mock::given(method("POST"))
            .and(path("/videos"))
            .and(header("x-dashscope-async", "enable"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "job1"})),
            )
            .expect(1)
            .mount(&f.server)
            .await;
        // The file is on another origin of the same host, listed in `download_hosts`.
        let cdn = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/job1.mp4"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(MP4))
            .mount(&cdn)
            .await;
        Mock::given(method("GET"))
            .and(path("/videos/job1"))
            .and(header("x-dashscope-async", "enable"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "completed",
                "result": {"url": format!("{}/job1.mp4", cdn.uri())}
            })))
            .mount(&f.server)
            .await;
        let extra = "download_hosts = [\"127.0.0.1\"]\n[headers]\nX-DashScope-Async = \"enable\"\n";
        tool(&f, extra)
            .call(prompt("a boat", None), &f.ctx)
            .await
            .unwrap();
        let text = event_text(&f).await;
        assert!(text.contains("is ready"), "{text}");
        let fetched = cdn.received_requests().await.unwrap();
        assert_eq!(fetched.len(), 1);
        assert!(
            fetched[0].headers.get("x-dashscope-async").is_none()
                && fetched[0].headers.get("authorization").is_none(),
            "{:?}",
            fetched[0].headers
        );
    }

    #[test]
    fn headers_are_checked_and_never_carry_a_key() {
        saved("[headers]\nX-DashScope-Async = \"enable\"\nAccept-Language = \"en\"\n");
        for (line, word) in [
            ("Authorization = \"Bearer x\"", "may not set"),
            ("authorization = \"x\"", "may not set"),
            ("Content-Type = \"text/plain\"", "may not set"),
            ("Host = \"x\"", "may not set"),
            ("Cookie = \"a=b\"", "may not set"),
            ("X-Api-Key = \"x\"", "looks like a credential"),
            ("X-Auth-Token = \"x\"", "looks like a credential"),
            ("\"Bad Name\" = \"x\"", "not a header name"),
            ("X-A = \"line\\nbreak\"", "printable ASCII"),
            ("X-A = \"é\"", "printable ASCII"),
        ] {
            let reason = refused_at_save(&format!("[headers]\n{line}\n"));
            assert!(reason.contains(word), "{line}: {reason}");
            assert!(
                !reason.contains("Bearer x") && !reason.contains("a=b"),
                "{reason}"
            );
        }
        let long = "x".repeat(257);
        assert!(refused_at_save(&format!("[headers]\nX-A = \"{long}\"\n")).contains("256"));
        saved(&format!("[headers]\nX-A = \"{}\"\n", "x".repeat(256)));
        let many: String = (0..17).map(|i| format!("X-H{i} = \"v\"\n")).collect();
        assert!(refused_at_save(&format!("[headers]\n{many}")).contains("more than 16"));
        let sixteen: String = (0..16).map(|i| format!("X-H{i} = \"v\"\n")).collect();
        saved(&format!("[headers]\n{sixteen}"));
    }

    #[test]
    fn a_ratio_has_two_sides_of_one_to_four_digits_or_is_adaptive_or_auto() {
        let body = "body = '''{\"p\": \"{prompt}\", \"d\": \"{duration}\", \"r\": \"{aspect_ratio}\"}'''\n";
        for ok in ["1:1", "9999:9999", "1:9999", "adaptive", "auto"] {
            saved(&format!("aspect_ratio = \"{ok}\"\n{body}"));
        }
        for bad in [
            "10000:1", "1:10000", "0:1", "1:0", "01:1", "1:", ":1", "1", "a:b", "1:1:1", "-1:1",
        ] {
            let reason = refused_at_save(&format!("aspect_ratio = \"{bad}\"\n{body}"));
            assert!(reason.contains("16:9"), "{bad}: {reason}");
        }
    }

    #[test]
    fn every_protected_header_and_every_credential_word_is_refused_on_its_own() {
        for name in [
            "Authorization",
            "Proxy-Authorization",
            "Cookie",
            "Set-Cookie",
            "Host",
            "Content-Length",
            "Content-Type",
            "Transfer-Encoding",
            "Connection",
            "Upgrade",
        ] {
            let reason = refused_at_save(&format!("[headers]\n\"{name}\" = \"x\"\n"));
            assert!(reason.contains("may not set"), "{name}: {reason}");
        }
        // Each word alone, so that dropping one from the list lets its header through.
        for name in [
            "X-Key",
            "X-Token",
            "X-Secret",
            "X-Auth",
            "X-Password",
            "X-Credential",
        ] {
            let reason = refused_at_save(&format!("[headers]\n\"{name}\" = \"x\"\n"));
            assert!(
                reason.contains("looks like a credential"),
                "{name}: {reason}"
            );
        }
    }

    #[tokio::test]
    async fn the_approval_card_has_one_options_line_and_the_schema_offers_only_what_the_body_takes()
    {
        let f = fixture().await;
        let ctx = ToolCtx::new();
        let plain = tool(&f, "");
        let card = plain
            .preview_call(&prompt("a boat", None), &ctx)
            .await
            .unwrap();
        assert!(!card.contains("options:"), "{card}");
        let names = |schema: serde_json::Value| -> Vec<String> {
            schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect()
        };
        assert_eq!(names(plain.input_schema()), ["prompt", "seconds"]);
        let rich = tool(
            &f,
            &with_body(
                MINIMAX_BODY,
                "aspect_ratio = \"16:9\"\nresolution = \"2K\"\naudio = true\nwatermark = false\n[headers]\nX-Async = \"1\"\n",
            ),
        );
        let card = rich
            .preview_call(
                &named(&[
                    ("prompt", Value::Str("a boat".into())),
                    ("seed", Value::Int(7)),
                    ("negative_prompt", Value::Str("blur".into())),
                ]),
                &ctx,
            )
            .await
            .unwrap();
        assert!(
            card.contains(" · options: ratio 16:9, resolution 2K, audio on, watermark off, seed 7, negative \"blur\", body template, headers X-Async · a boat"),
            "{card}"
        );
        assert!(!card.contains('\n'), "{card}");
        let mut offered = names(rich.input_schema());
        offered.sort();
        assert_eq!(
            offered,
            [
                "aspect_ratio",
                "negative_prompt",
                "prompt",
                "seconds",
                "seed"
            ]
        );
    }
}
