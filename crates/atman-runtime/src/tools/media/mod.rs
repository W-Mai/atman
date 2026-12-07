//! Image, audio and video generation as agent tools.
//!
//! Each tool is registered only when its `[media.*]` section is configured and resolvable. A
//! private [`MediaBackend`] separates the tool (arguments, limits, files, approval text) from the
//! HTTP shape of one service, so another service is one more backend. Images and speech return in
//! one request; video is submitted, polled and downloaded by a background task.

use std::path::PathBuf;
use std::sync::Arc;

use serde::de::DeserializeOwned;

use crate::error::RuntimeError;
use crate::model_registry::ProviderEntry;
use crate::tool::{BoxFut, ToolArgs, ToolCtx, ToolRegistry};
use crate::value::{Value, ValueJson};

mod audio;
mod config;
mod http;
mod image;
// The tools that use it follow in the next commits.
#[allow(dead_code)]
mod options;
mod settings;
mod store;
mod template;
mod video;

pub use config::{AudioApi, AudioConfig, ImageApi, ImageConfig, MediaConfig, Secret, VideoConfig};
use http::Failure;
pub use settings::{
    FieldSpec, FieldType, MediaChange, MediaKind, MediaSection, MediaValue, video_example,
};
pub(crate) use settings::{
    apply as apply_media_change, check as check_media, check_with as check_media_with, media_text,
    read_sections,
};

/// The longest prompt or text a tool accepts, in characters.
const MAX_PROMPT_CHARS: usize = 8_000;

/// What a service asked for: the prompt and the options its kind understands. An option that is
/// not set is not sent.
#[derive(Default)]
pub(super) struct MediaRequest {
    pub prompt: String,
    pub count: u32,
    pub size: Option<String>,
    pub aspect_ratio: Option<String>,
    pub resolution: Option<String>,
    pub seed: Option<u64>,
    pub negative_prompt: Option<String>,
    pub voice: Option<String>,
    pub speed: Option<f64>,
    pub pitch: Option<i64>,
    pub language: Option<String>,
    pub style: Option<String>,
    pub seconds: Option<u32>,
    /// Where large downloads are staged before they are published.
    pub stage_dir: PathBuf,
}

pub(super) struct Generated {
    pub payload: Payload,
    pub mime: String,
    pub ext: &'static str,
    /// The prompt the service says it used, when it rewrote the one it was given.
    pub revised_prompt: Option<String>,
}

pub(super) enum Payload {
    Bytes(Vec<u8>),
    /// A finished download already on disk, with its content hash and size.
    Staged {
        path: PathBuf,
        blake3: String,
        bytes: u64,
    },
}

pub(super) enum Outcome {
    Done(Vec<Generated>),
    /// The service accepted the job. Poll with this id.
    Pending(String),
    /// A poll failed in a way that may pass, such as a busy service. The reason is already clean.
    Retry(String),
}

/// One media service. Image and speech services finish in `submit`; video returns a job id.
pub(super) trait MediaBackend: Send + Sync {
    fn submit<'a>(&'a self, request: &'a MediaRequest) -> BoxFut<'a, Result<Outcome, Failure>>;
    fn poll<'a>(
        &'a self,
        job: &'a str,
        request: &'a MediaRequest,
    ) -> BoxFut<'a, Result<Outcome, String>>;
}

pub fn register_media(
    reg: &ToolRegistry,
    config: &MediaConfig,
    providers: &[(String, ProviderEntry)],
) {
    register_media_with(reg, config, providers, &|name| std::env::var(name).ok());
}

pub(crate) fn register_media_with(
    reg: &ToolRegistry,
    config: &MediaConfig,
    providers: &[(String, ProviderEntry)],
    read_env: &impl Fn(&str) -> Option<String>,
) {
    let ledger = Arc::new(store::Ledger::default());
    let skipped = |kind: &str, reason: String| {
        crate::notify!(warn, "media.{kind} is not available: {reason}");
    };
    if let Some(cfg) = &config.image {
        match image::ImageGenerate::build(cfg, providers, read_env, ledger.clone()) {
            Ok(tool) => reg.register(Arc::new(tool)),
            Err(reason) => skipped("image", reason),
        }
    }
    if let Some(cfg) = &config.audio {
        match audio::AudioGenerate::build(cfg, providers, read_env, ledger.clone()) {
            Ok(tool) => reg.register(Arc::new(tool)),
            Err(reason) => skipped("audio", reason),
        }
    }
    if let Some(cfg) = &config.video {
        match video::VideoGenerate::build(cfg, providers, read_env, ledger) {
            Ok(tool) => reg.register(Arc::new(tool)),
            Err(reason) => skipped("video", reason),
        }
    }
}

/// Only named arguments, and only the declared ones.
fn parse_args<T: DeserializeOwned>(tool: &str, args: ToolArgs) -> Result<T, RuntimeError> {
    let failed = |reason: String| RuntimeError::ToolFailed(format!("{tool}: {reason}"));
    let mut names = std::collections::HashSet::new();
    if !args.positional.is_empty() || args.named.iter().any(|(name, _)| !names.insert(name)) {
        return Err(failed("use unique named arguments".into()));
    }
    serde_json::from_value(Value::Struct(args.named).to_json()?)
        .map_err(|error| failed(format!("invalid arguments: {error}")))
}

fn check_text(tool: &str, field: &str, text: &str) -> Result<(), RuntimeError> {
    let count = text.chars().count();
    if text.trim().is_empty() {
        return Err(RuntimeError::ToolFailed(format!(
            "{tool}: `{field}` is empty"
        )));
    }
    if count > MAX_PROMPT_CHARS {
        return Err(RuntimeError::ToolFailed(format!(
            "{tool}: `{field}` has {count} characters; the limit is {MAX_PROMPT_CHARS}"
        )));
    }
    Ok(())
}

const CARD_CHARS: usize = 160;

/// Text for the approval card: one line, bounded, control and direction-changing characters
/// removed.
fn card_text(text: &str) -> String {
    http::clean(text, CARD_CHARS, None)
}

/// The prompt for the approval card. A prompt that is cut ends in `…` and says how long it is,
/// so the user knows that the model asked for more than the line shows.
fn prompt_text(text: &str) -> String {
    let shown = card_text(text);
    if shown.chars().count() > CARD_CHARS {
        format!("{shown} ({} characters)", text.chars().count())
    } else {
        shown
    }
}

/// Where the money goes and how much is left: `host · used/limit unit`.
fn spend_text(
    ledger: &store::Ledger,
    ctx: &ToolCtx,
    meter: store::Meter,
    limit: u64,
    unit: &str,
    host: &str,
) -> String {
    let used = store::media_dir(ctx, "")
        .ok()
        .and_then(|dir| ledger.used(&dir, meter));
    match used {
        Some(used) => format!("{} · {used}/{limit} {unit} used", card_text(host)),
        None => format!("{} · limit {limit} {unit}", card_text(host)),
    }
}

/// Ask the service to take the work. The reserved amount stays counted unless the service clearly
/// did not accept the request (see [`Failure`]); a cancel after the send keeps it too.
async fn submit<'r>(
    tool: &str,
    backend: &dyn MediaBackend,
    request: &MediaRequest,
    cancel: &tokio_util::sync::CancellationToken,
    reservation: store::Reservation<'r>,
) -> Result<(Outcome, store::Reservation<'r>), RuntimeError> {
    let outcome = tokio::select! {
        () = cancel.cancelled() => return Err(failed(tool, "cancelled")),
        outcome = backend.submit(request) => outcome,
    };
    match outcome {
        Ok(outcome) => Ok((outcome, reservation)),
        Err(failure) => {
            if failure.refund {
                reservation.refund();
            }
            Err(failed(tool, failure.reason))
        }
    }
}

fn failed(tool: &str, reason: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::ToolFailed(format!("{tool}: {reason}"))
}

fn file_entry(file: &store::Stored) -> serde_json::Value {
    serde_json::json!({
        "path": file.path.display().to_string(),
        "mime": file.mime,
        "bytes": file.bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered(reg: &ToolRegistry) -> Vec<&'static str> {
        ["image.generate", "audio.generate", "video.generate"]
            .into_iter()
            .filter(|name| reg.get(name).is_some())
            .collect()
    }

    fn parse(text: &str) -> MediaConfig {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn nothing_is_registered_without_a_media_section() {
        let reg = ToolRegistry::new();
        register_media_with(&reg, &MediaConfig::default(), &[], &|_| None);
        assert!(registered(&reg).is_empty());
    }

    #[test]
    fn each_configured_kind_registers_only_itself() {
        let config = parse(
            "[image]\nbase_url = \"https://h.example/v1\"\nmodel = \"m\"\n\
             [video]\nbase_url = \"https://h.example/v1\"\nmodel = \"m\"\nurl_field = \"url\"\n",
        );
        let reg = ToolRegistry::new();
        register_media_with(&reg, &config, &[], &|_| None);
        assert_eq!(registered(&reg), ["image.generate", "video.generate"]);
    }

    #[test]
    fn a_key_variable_that_is_not_set_leaves_the_tool_out() {
        let config = parse(
            "[audio]\nbase_url = \"https://h.example/v1\"\nmodel = \"m\"\napi_key_env = \"MEDIA_KEY\"\n",
        );
        let reg = ToolRegistry::new();
        register_media_with(&reg, &config, &[], &|_| None);
        assert!(registered(&reg).is_empty());
        register_media_with(&reg, &config, &[], &|name| {
            (name == "MEDIA_KEY").then(|| "k".to_string())
        });
        assert_eq!(registered(&reg), ["audio.generate"]);
    }

    #[test]
    fn a_provider_reference_reuses_its_connection() {
        let provider = ProviderEntry {
            name: "gateway".into(),
            kind: "openai-compat".into(),
            api_key: Some("k".into()),
            base_url: Some("https://h.example/v1".into()),
            ..Default::default()
        };
        let config = parse("[image]\nprovider = \"gateway\"\nmodel = \"m\"\n");
        let reg = ToolRegistry::new();
        register_media_with(&reg, &config, &[("gateway".into(), provider)], &|_| None);
        assert_eq!(registered(&reg), ["image.generate"]);
        let reg = ToolRegistry::new();
        register_media_with(&reg, &config, &[], &|_| None);
        assert!(
            registered(&reg).is_empty(),
            "an unknown provider is not a default"
        );
    }

    #[test]
    fn every_tool_needs_network_approval() {
        let config = parse(
            "[image]\nbase_url = \"https://h.example/v1\"\nmodel = \"m\"\n\
             [audio]\nbase_url = \"https://h.example/v1\"\nmodel = \"m\"\n\
             [video]\nbase_url = \"https://h.example/v1\"\nmodel = \"m\"\nurl_field = \"url\"\n",
        );
        let reg = ToolRegistry::new();
        register_media_with(&reg, &config, &[], &|_| None);
        let ctx = crate::tool::ToolCtx::new();
        for name in ["image.generate", "audio.generate", "video.generate"] {
            let tool = reg.get(name).unwrap();
            assert!(matches!(tool.tier(), crate::tool::Tier::Three), "{name}");
            let provenance = tool
                .invocation_provenance(&crate::tool::ToolArgs::default(), &ctx)
                .unwrap();
            assert!(provenance.network, "{name}");
        }
    }

    #[test]
    fn a_prompt_is_limited_to_the_tool_maximum_and_may_not_be_blank() {
        assert!(check_text("t", "prompt", &"a".repeat(MAX_PROMPT_CHARS)).is_ok());
        let error = check_text("t", "prompt", &"a".repeat(MAX_PROMPT_CHARS + 1))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("8001 characters") && error.contains("8000"),
            "{error}"
        );
        // Characters, not bytes.
        assert!(check_text("t", "prompt", &"é".repeat(MAX_PROMPT_CHARS)).is_ok());
        assert!(check_text("t", "prompt", " \n\t").is_err());
        assert!(check_text("t", "prompt", "").is_err());
    }

    #[test]
    fn unknown_keys_are_a_config_error_not_a_silent_default() {
        assert!(
            toml::from_str::<MediaConfig>("[image]\nmodel = \"m\"\nmax_imagess = 3\n").is_err()
        );
        assert!(toml::from_str::<MediaConfig>("[movie]\nmodel = \"m\"\n").is_err());
    }
}

#[cfg(test)]
mod test_support {
    use crate::tool::ToolArgs;
    use crate::value::Value;

    pub(super) const KEY: &str = "sk-test-key-0123456789";

    pub(super) fn named(fields: &[(&str, Value)]) -> ToolArgs {
        ToolArgs {
            positional: Vec::new(),
            named: fields
                .iter()
                .map(|(name, value)| ((*name).to_string(), value.clone()))
                .collect(),
        }
    }
}
