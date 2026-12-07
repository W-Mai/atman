//! The `[media.*]` configuration and the resolution of its connection settings.

use serde::Deserialize;

use crate::model_registry::ProviderEntry;

/// A credential that never prints itself.
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub(super) fn new(value: String) -> Self {
        Self(value)
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

/// Media backends. A kind with no section is not registered.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaConfig {
    #[serde(default)]
    pub image: Option<ImageConfig>,
    #[serde(default)]
    pub audio: Option<AudioConfig>,
    #[serde(default)]
    pub video: Option<VideoConfig>,
}

/// The HTTP shape of the image service.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageApi {
    /// `POST {base_url}/images/generations` with the OpenAI body.
    #[default]
    OpenAi,
    /// The same path with the MiniMax body: `area`, `aspect_ratio`, `disable_prompt_enhanced`.
    MiniMax,
}

impl ImageApi {
    /// The value of `api` in the file.
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::MiniMax => "minimax",
        }
    }
}

/// `POST {base_url}/images/generations`; see [`ImageApi`] for the two bodies.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageConfig {
    /// `openai` (default) or `minimax`.
    #[serde(default)]
    pub api: ImageApi,
    /// Name of a configured `[providers.*]` entry whose key and base URL are reused.
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key: Option<Secret>,
    pub model: String,
    /// `WxH` or `auto`. Not set: 1024x1024, or `auto` when `aspect_ratio` or `resolution` is set.
    pub size: Option<String>,
    /// `X:Y` or `auto`. Only with a service type that supports it.
    pub aspect_ratio: Option<String>,
    /// A pixel budget: `1K`, `2K` or `4K`.
    pub resolution: Option<String>,
    /// `png`, `jpeg` or `webp`.
    pub output_format: Option<String>,
    /// 0 to 100, for `jpeg` and `webp`.
    pub output_compression: Option<u32>,
    /// Let the service rewrite the prompt. Not set: the service decides.
    pub prompt_rewrite: Option<bool>,
    pub seed: Option<u64>,
    /// The most pixels one image may have. `auto` counts as the largest size it can become.
    #[serde(default = "default_max_pixels")]
    pub max_pixels: u64,
    /// Sent as `response_format` when set. Some models reject the field.
    pub response_format: Option<String>,
    #[serde(default = "default_max_images_per_call")]
    pub max_images_per_call: u32,
    #[serde(default = "default_max_images_per_session")]
    pub max_images_per_session: u32,
    #[serde(default = "default_max_image_bytes")]
    pub max_image_bytes: usize,
    /// Not set: 120, and 600 for `minimax`, which waits that long for a large image.
    pub timeout_secs: Option<u64>,
    /// Request fields that have no option of their own. See `docs/media-generation.md`.
    #[serde(default)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

/// The HTTP shape of the speech service.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioApi {
    /// `POST {base_url}/audio/speech`, raw audio bytes in the answer.
    #[default]
    OpenAi,
    /// `POST {base_url}/t2a_v2`, hex audio inside a JSON answer.
    MiniMax,
}

impl AudioApi {
    /// The value of `api` in the file.
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::MiniMax => "minimax",
        }
    }
}

/// `POST {base_url}/audio/speech` by default; see [`AudioApi`] for the other shape.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioConfig {
    /// `openai` (default) or `minimax`.
    #[serde(default)]
    pub api: AudioApi,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key: Option<Secret>,
    pub model: String,
    pub voice: Option<String>,
    /// One of mp3, wav, opus, aac, flac.
    #[serde(default = "default_audio_format")]
    pub format: String,
    /// How fast to speak, 0.5 to 2. 1 is normal.
    pub speed: Option<f64>,
    /// Semitones, -12 to 12. minimax only.
    pub pitch: Option<i64>,
    /// Hz. minimax only. Not set: 32000.
    pub sample_rate: Option<u32>,
    /// kbit/s, for mp3. minimax only.
    pub bitrate: Option<u32>,
    /// The language of the text, by the name the service uses. minimax only.
    pub language: Option<String>,
    /// How to speak: an emotion for minimax, free text for openai.
    pub style: Option<String>,
    #[serde(default = "default_max_chars_per_call")]
    pub max_chars_per_call: usize,
    #[serde(default = "default_max_chars_per_session")]
    pub max_chars_per_session: u64,
    #[serde(default = "default_max_audio_bytes")]
    pub max_audio_bytes: usize,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// Request fields that have no option of their own. See `docs/media-generation.md`.
    #[serde(default)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

/// A generic submit, poll and download backend. Paths are appended to the base URL and `{id}`
/// stands for the job id. Field names are dot paths into the JSON responses.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoConfig {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key: Option<Secret>,
    pub model: String,
    /// The request body as JSON with placeholders such as `{prompt}` and `{duration}`. Not set:
    /// `{"model", "prompt", "seconds"}`.
    pub body: Option<String>,
    /// Headers sent with each request to the service, besides the key. Not for keys.
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    /// `X:Y` or `adaptive`. Needs `{aspect_ratio}` in `body`.
    pub aspect_ratio: Option<String>,
    /// The service's own word, such as 720P or 1080p. Needs `{resolution}` in `body`.
    pub resolution: Option<String>,
    /// Sound on or off. Needs `{audio}` in `body`.
    pub audio: Option<bool>,
    /// A mark on the video. Needs `{watermark}` in `body`.
    pub watermark: Option<bool>,
    #[serde(default = "default_submit_path")]
    pub submit_path: String,
    #[serde(default = "default_status_path")]
    pub status_path: String,
    /// Used when the status response carries no download URL.
    pub download_path: Option<String>,
    #[serde(default = "default_id_field")]
    pub id_field: String,
    #[serde(default = "default_status_field")]
    pub status_field: String,
    #[serde(default = "default_done_values")]
    pub done_values: Vec<String>,
    #[serde(default = "default_failed_values")]
    pub failed_values: Vec<String>,
    /// Dot path to a download URL in the status response.
    pub url_field: Option<String>,
    #[serde(default = "default_error_field")]
    pub error_field: String,
    /// Extra hosts a download URL may point at. The key is never sent to them.
    #[serde(default)]
    pub download_hosts: Vec<String>,
    #[serde(default = "default_poll_interval_ms")]
    pub poll_interval_ms: u64,
    /// Time allowed from submission to the finished download.
    #[serde(default = "default_job_timeout_secs")]
    pub job_timeout_secs: u64,
    /// Time allowed for each single request.
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_seconds")]
    pub default_seconds: u32,
    #[serde(default = "default_max_seconds_per_call")]
    pub max_seconds_per_call: u32,
    #[serde(default = "default_max_seconds_per_session")]
    pub max_seconds_per_session: u64,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    #[serde(default = "default_max_video_bytes")]
    pub max_video_bytes: u64,
}

fn default_max_pixels() -> u64 {
    4_194_304
}
fn default_max_images_per_call() -> u32 {
    4
}
fn default_max_images_per_session() -> u32 {
    20
}
fn default_max_image_bytes() -> usize {
    crate::attachment_store::MAX_IMAGE_BYTES
}
fn default_timeout_secs() -> u64 {
    120
}
fn default_audio_format() -> String {
    "mp3".into()
}
fn default_max_chars_per_call() -> usize {
    4096
}
fn default_max_chars_per_session() -> u64 {
    20_000
}
fn default_max_audio_bytes() -> usize {
    16 * 1024 * 1024
}
fn default_submit_path() -> String {
    "/videos".into()
}
fn default_status_path() -> String {
    "/videos/{id}".into()
}
fn default_id_field() -> String {
    "id".into()
}
fn default_status_field() -> String {
    "status".into()
}
fn default_done_values() -> Vec<String> {
    vec!["completed".into()]
}
fn default_failed_values() -> Vec<String> {
    vec!["failed".into(), "error".into(), "cancelled".into()]
}
fn default_error_field() -> String {
    "error".into()
}
fn default_poll_interval_ms() -> u64 {
    5_000
}
fn default_job_timeout_secs() -> u64 {
    900
}
fn default_seconds() -> u32 {
    5
}
fn default_max_seconds_per_call() -> u32 {
    30
}
fn default_max_seconds_per_session() -> u64 {
    60
}
fn default_max_concurrent() -> usize {
    2
}
fn default_max_video_bytes() -> u64 {
    256 * 1024 * 1024
}

/// Where requests go and how they authenticate.
#[derive(Clone)]
pub(super) struct Connection {
    /// Without a trailing slash.
    pub base_url: String,
    pub key: Option<Secret>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("base_url", &self.base_url)
            .field("key", &self.key)
            .finish()
    }
}

pub(super) struct ConnectionSpec<'a> {
    pub provider: Option<&'a str>,
    pub base_url: Option<&'a str>,
    pub api_key_env: Option<&'a str>,
    pub api_key: Option<&'a Secret>,
}

/// An own `base_url` wins over the provider's. Keys come from `api_key_env`, then `api_key`, then
/// the provider. A provider must be an OpenAI-style entry that is not disabled.
pub(super) fn resolve_connection(
    spec: ConnectionSpec<'_>,
    providers: &[(String, ProviderEntry)],
    read_env: &impl Fn(&str) -> Option<String>,
) -> Result<Connection, String> {
    let entry = match spec.provider {
        None => None,
        Some(name) => {
            let entry = providers
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, entry)| entry)
                .ok_or_else(|| format!("provider `{name}` is not configured"))?;
            if entry.enabled == Some(false) {
                return Err(format!("provider `{name}` is disabled"));
            }
            if !entry.supports_api_selection() {
                return Err(format!(
                    "provider `{name}` is not an OpenAI-compatible provider"
                ));
            }
            Some(entry)
        }
    };
    let own_base = spec.base_url.filter(|value| !value.trim().is_empty());
    let base_url = match (own_base, entry) {
        (Some(url), _) => url.to_string(),
        (None, Some(entry)) => crate::config_provider::resolve_base_url(entry, read_env)
            .unwrap_or_else(|| "https://api.openai.com/v1".into()),
        (None, None) => return Err("set `base_url` or `provider`".into()),
    };
    super::http::validate_base_url(&base_url)?;
    let own_key = match spec.api_key_env {
        Some(variable) => Some(
            read_env(variable)
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("environment variable `{variable}` is not set"))?,
        ),
        None => spec
            .api_key
            .map(|secret| secret.expose().to_string())
            .filter(|value| !value.trim().is_empty()),
    };
    let key = match (own_key, entry) {
        (Some(key), _) => Some(key),
        (None, Some(entry)) => Some(
            crate::config_provider::resolve_api_key(entry, read_env)
                .ok_or_else(|| "provider has no API key".to_string())?,
        ),
        (None, None) => None,
    };
    Ok(Connection {
        base_url: base_url.trim_end_matches('/').to_string(),
        key: key.map(Secret::new),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(kind: &str, key: Option<&str>, base: Option<&str>) -> (String, ProviderEntry) {
        (
            "gateway".into(),
            ProviderEntry {
                name: "gateway".into(),
                kind: kind.into(),
                api_key: key.map(Into::into),
                base_url: base.map(Into::into),
                ..Default::default()
            },
        )
    }

    fn spec(provider: Option<&str>) -> ConnectionSpec<'_> {
        ConnectionSpec {
            provider,
            base_url: None,
            api_key_env: None,
            api_key: None,
        }
    }

    #[test]
    fn provider_supplies_key_and_base_url() {
        let providers = [provider(
            "openai-compat",
            Some("k"),
            Some("https://h.example/v1/"),
        )];
        let connection = resolve_connection(spec(Some("gateway")), &providers, &|_| None).unwrap();
        assert_eq!(connection.base_url, "https://h.example/v1");
        assert_eq!(connection.key.unwrap().expose(), "k");
    }

    #[test]
    fn anthropic_and_unknown_providers_are_rejected() {
        let providers = [provider("anthropic", Some("k"), None)];
        assert!(resolve_connection(spec(Some("gateway")), &providers, &|_| None).is_err());
        assert!(resolve_connection(spec(Some("other")), &providers, &|_| None).is_err());
    }

    #[test]
    fn missing_key_variable_is_an_error_not_a_keyless_call() {
        let mut own = spec(None);
        own.base_url = Some("https://h.example/v1");
        own.api_key_env = Some("MEDIA_KEY");
        assert!(resolve_connection(own, &[], &|_| None).is_err());
    }

    #[test]
    fn keyless_local_backend_is_allowed_with_an_explicit_base_url() {
        let mut own = spec(None);
        own.base_url = Some("http://127.0.0.1:9000/v1");
        let connection = resolve_connection(own, &[], &|_| None).unwrap();
        assert!(connection.key.is_none());
    }

    #[test]
    fn debug_output_hides_the_key() {
        let secret = Secret::new("sk-live-123".into());
        assert!(!format!("{secret:?}").contains("sk-live-123"));
        let connection = Connection {
            base_url: "http://h".into(),
            key: Some(secret),
        };
        assert!(!format!("{connection:?}").contains("sk-live-123"));
        let parsed: MediaConfig =
            toml::from_str("[image]\nmodel = \"m\"\napi_key = \"sk-live-123\"\n").unwrap();
        assert!(!format!("{parsed:?}").contains("sk-live-123"));
    }
}
