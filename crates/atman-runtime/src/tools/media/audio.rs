//! `audio.generate` over an OpenAI-compatible `POST {base_url}/audio/speech`.

use std::sync::Arc;

use reqwest::Method;
use serde::Deserialize;

use crate::error::RuntimeError;
use crate::model_registry::ProviderEntry;
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::value::{Value, ValueJson};

use super::config::{AudioConfig, ConnectionSpec, resolve_connection};
use super::http::{self, Failure, Http};
use super::store::{Ledger, Meter, media_dir, store};
use super::{
    Generated, MAX_PROMPT_CHARS, MediaBackend, MediaRequest, Outcome, Payload, card_text,
    check_text, failed, file_entry, parse_args, prompt_text, spend_text,
};

const NAME: &str = "audio.generate";
const LIMIT_KEY: &str = "media.audio.max_chars_per_session";

pub(super) struct AudioGenerate {
    backend: Arc<dyn MediaBackend>,
    model: String,
    voice: Option<String>,
    format: &'static str,
    max_chars_per_call: usize,
    max_chars_per_session: u64,
    ledger: Arc<Ledger>,
    host: String,
}

/// `(format, MIME type, file extension)`
const FORMATS: [(&str, &str, &str); 5] = [
    ("mp3", "audio/mpeg", "mp3"),
    ("wav", "audio/wav", "wav"),
    ("opus", "audio/ogg", "ogg"),
    ("aac", "audio/aac", "aac"),
    ("flac", "audio/flac", "flac"),
];

fn valid_voice(voice: &str) -> bool {
    (1..=64).contains(&voice.len())
        && voice
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

impl AudioGenerate {
    pub(super) fn build(
        cfg: &AudioConfig,
        providers: &[(String, ProviderEntry)],
        read_env: &impl Fn(&str) -> Option<String>,
        ledger: Arc<Ledger>,
    ) -> Result<Self, String> {
        if cfg.model.trim().is_empty() {
            return Err("`model` is empty".into());
        }
        let &(format, mime, ext) = FORMATS
            .iter()
            .find(|(format, ..)| *format == cfg.format)
            .ok_or("`format` must be mp3, wav, opus, aac or flac")?;
        if cfg
            .voice
            .as_deref()
            .is_some_and(|voice| !valid_voice(voice))
        {
            return Err("`voice` has unsupported characters".into());
        }
        if cfg.max_chars_per_call == 0 {
            return Err("`max_chars_per_call` must be at least 1".into());
        }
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
        let backend = OpenAiSpeech {
            http: Http::new(connection, cfg.timeout_secs),
            model: cfg.model.clone(),
            format,
            mime,
            ext,
            max_bytes: cfg.max_audio_bytes.max(1),
        };
        Ok(Self {
            backend: Arc::new(backend),
            model: cfg.model.clone(),
            voice: cfg.voice.clone(),
            format,
            max_chars_per_call: cfg.max_chars_per_call.min(MAX_PROMPT_CHARS),
            max_chars_per_session: cfg.max_chars_per_session,
            ledger,
            host,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    text: String,
    voice: Option<String>,
}

impl Tool for AudioGenerate {
    fn name(&self) -> &str {
        NAME
    }

    fn tier(&self) -> Tier {
        Tier::Three
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Turn text into spoken audio with the configured speech service. This spends the user's credit. \
             The file is saved in the session's media folder; the result gives its path, MIME type and size. \
             You do not hear the audio.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": self.max_chars_per_call, "description": "The words to speak."},
                "voice": {"type": "string", "description": "Voice name of the service. Default: the configured voice."}
            },
            "required": ["text"],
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
            let text = match args.named("text") {
                Some(Value::Str(text)) => text.as_str(),
                _ => "",
            };
            let voice = match args.named("voice") {
                Some(Value::Str(voice)) => Some(voice.as_str()),
                _ => self.voice.as_deref(),
            };
            Some(format!(
                "{} characters · {} · {} · {}{}",
                text.chars().count(),
                card_text(&self.model),
                spend_text(
                    &self.ledger,
                    ctx,
                    Meter::AudioChars,
                    self.max_chars_per_session,
                    "characters",
                    &self.host
                ),
                voice
                    .map(|voice| format!("{} · ", card_text(voice)))
                    .unwrap_or_default(),
                prompt_text(text)
            ))
        })
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let args: Args = parse_args(NAME, args)?;
            check_text(NAME, "text", &args.text)?;
            let characters = args.text.chars().count();
            if characters > self.max_chars_per_call {
                return Err(failed(
                    NAME,
                    format!(
                        "`text` has {characters} characters; the limit per call is {}",
                        self.max_chars_per_call
                    ),
                ));
            }
            let voice = match args.voice {
                Some(voice) if valid_voice(&voice) => Some(voice),
                Some(_) => return Err(failed(NAME, "`voice` has unsupported characters")),
                None => self.voice.clone(),
            };
            let dir = media_dir(ctx, NAME)?;
            let reservation = self
                .ledger
                .reserve(
                    &dir,
                    Meter::AudioChars,
                    characters as u64,
                    self.max_chars_per_session,
                    LIMIT_KEY,
                )
                .map_err(|reason| failed(NAME, reason))?;
            let request = MediaRequest {
                prompt: args.text,
                count: 1,
                size: None,
                voice,
                seconds: None,
                stage_dir: dir.clone(),
            };
            let (outcome, reservation) =
                super::submit(NAME, &*self.backend, &request, &ctx.cancel, reservation).await?;
            let Outcome::Done(items) = outcome else {
                return Err(failed(NAME, "the service did not return the audio"));
            };
            let mut files = Vec::new();
            for item in items {
                let dir = dir.clone();
                let stored = tokio::task::spawn_blocking(move || store(&dir, item))
                    .await
                    .map_err(|error| failed(NAME, error))?
                    .map_err(|reason| failed(NAME, reason))?;
                files.push(file_entry(&stored));
            }
            reservation.commit(characters as u64);
            Ok(Value::from_json(serde_json::json!({
                "kind": "audio",
                "model": self.model,
                "format": self.format,
                "characters": characters,
                "files": files,
                "note": "Saved. You have not heard the audio. Tell the user the path.",
            })))
        })
    }
}

struct OpenAiSpeech {
    http: Http,
    model: String,
    format: &'static str,
    mime: &'static str,
    ext: &'static str,
    max_bytes: usize,
}

impl MediaBackend for OpenAiSpeech {
    fn submit<'a>(&'a self, request: &'a MediaRequest) -> BoxFut<'a, Result<Outcome, Failure>> {
        Box::pin(async move {
            let mut body = serde_json::json!({
                "model": self.model,
                "input": request.prompt,
                "response_format": self.format,
            });
            if let Some(voice) = &request.voice {
                body["voice"] = voice.clone().into();
            }
            let response = self
                .http
                .request(Method::POST, "/audio/speech")
                .json(&body)
                .send()
                .await
                .map_err(|error| self.http.send_failure(error))?;
            if !response.status().is_success() {
                return Err(http::status_failure(response, self.http.key()).await);
            }
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let bytes = http::read_limited(response, self.max_bytes).await?;
            let text_type = ["application/json", "text/"]
                .iter()
                .any(|prefix| content_type.starts_with(prefix));
            if text_type || !looks_like(self.format, &bytes) {
                return Err(format!(
                    "the service returned data that is not {} audio",
                    self.format
                )
                .into());
            }
            Ok(Outcome::Done(vec![Generated {
                payload: Payload::Bytes(bytes),
                mime: self.mime.into(),
                ext: self.ext,
            }]))
        })
    }

    fn poll<'a>(
        &'a self,
        _job: &'a str,
        _request: &'a MediaRequest,
    ) -> BoxFut<'a, Result<Outcome, String>> {
        Box::pin(async { Err("speech is not generated in the background".into()) })
    }
}

/// A cheap check that the bytes are not a JSON or HTML error page saved under an audio name.
fn looks_like(format: &str, bytes: &[u8]) -> bool {
    match format {
        "wav" => bytes.starts_with(b"RIFF"),
        "opus" => bytes.starts_with(b"OggS"),
        "flac" => bytes.starts_with(b"fLaC"),
        "mp3" => {
            bytes.starts_with(b"ID3")
                || (bytes.len() > 1 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0)
        }
        _ => !bytes.is_empty() && !matches!(bytes[0], b'{' | b'<' | b'['),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MP3: &[u8] = b"ID3\x04\0\0\0\0\0\0frames";

    fn tool(server: &MockServer, extra: &str) -> AudioGenerate {
        let cfg: AudioConfig = toml::from_str(&format!(
            "base_url = \"{}\"\napi_key = \"{KEY}\"\nmodel = \"tts-1\"\nvoice = \"calm\"\n{extra}",
            server.uri()
        ))
        .unwrap();
        AudioGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).unwrap()
    }

    fn speak(text: &str) -> ToolArgs {
        named(&[("text", Value::Str(text.into()))])
    }

    #[tokio::test]
    async fn saves_the_audio_and_sends_model_voice_and_format() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/speech"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "audio/mpeg")
                    .set_body_bytes(MP3),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let result = tool(&server, "")
            .call(speak("hello there"), &ctx)
            .await
            .unwrap();
        let json = result.to_json().unwrap();
        assert_eq!(json["files"][0]["mime"], "audio/mpeg");
        assert_eq!(json["characters"], 11);
        let saved = std::path::PathBuf::from(json["files"][0]["path"].as_str().unwrap());
        assert_eq!(saved.extension().unwrap(), "mp3");
        assert_eq!(std::fs::read(saved).unwrap(), MP3);
        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(body["input"], "hello there");
        assert_eq!(body["voice"], "calm");
        assert_eq!(body["model"], "tts-1");
        assert_eq!(body["response_format"], "mp3");
    }

    #[tokio::test]
    async fn limits_apply_per_call_and_per_session() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(MP3))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(
            &server,
            "max_chars_per_call = 20\nmax_chars_per_session = 30\n",
        );
        let error = tool
            .call(speak(&"a".repeat(21)), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("limit per call is 20"), "{error}");
        tool.call(speak(&"a".repeat(20)), &ctx).await.unwrap();
        let error = tool
            .call(speak(&"b".repeat(11)), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("20 of 30 used, 11 requested")
                && error.contains("max_chars_per_session"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn upstream_errors_never_contain_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string(format!("denied for {KEY}")))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "")
            .call(speak("hi"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("403") && !error.contains(KEY), "{error}");
    }

    #[tokio::test]
    async fn oversize_audio_and_json_masquerading_as_audio_are_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/speech"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(vec![0xFF, 0xFB, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "max_audio_bytes = 8\n")
            .call(speak("hi"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("larger than the 8 byte limit"), "{error}");

        let json_server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_string("{\"error\":\"quota\"}"),
            )
            .mount(&json_server)
            .await;
        let error = tool(&json_server, "")
            .call(speak("hi"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not mp3 audio"), "{error}");
    }

    #[test]
    fn each_format_is_recognised_by_its_first_bytes_and_error_pages_are_not() {
        assert!(looks_like("mp3", b"ID3\x04"));
        assert!(looks_like("mp3", &[0xFF, 0xFB, 0x90]));
        assert!(!looks_like("mp3", &[0xFF, 0x1B]));
        assert!(!looks_like("mp3", b"<html>"));
        assert!(!looks_like("mp3", b""));
        assert!(!looks_like("mp3", &[0xFF]));
        assert!(looks_like("wav", b"RIFF....WAVE"));
        assert!(!looks_like("wav", b"OggS"));
        assert!(looks_like("opus", b"OggS\0"));
        assert!(!looks_like("opus", b"RIFF"));
        assert!(looks_like("flac", b"fLaC"));
        assert!(!looks_like("flac", b"fLaX"));
        assert!(looks_like("aac", &[0xFF, 0xF1]));
        assert!(!looks_like("aac", b"{\"error\":1}"));
        assert!(!looks_like("aac", b"<html>"));
        assert!(!looks_like("aac", b"[1]"));
        assert!(!looks_like("aac", b""));
    }

    #[tokio::test]
    async fn an_error_page_sent_without_a_content_type_is_not_saved_as_audio() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(&b"<html>quota</html>"[..]))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "")
            .call(speak("hi"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not mp3 audio"), "{error}");
        assert!(
            !std::fs::read_dir(dir.path().join("media"))
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".mp3"))
        );
    }

    #[tokio::test]
    async fn the_approval_line_shows_length_host_spend_and_a_cut_text() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_chars_per_session = 500\n");
        let host = server.uri().trim_start_matches("http://").to_string();
        let line = tool
            .preview_call(&speak(&"w".repeat(300)), &ctx)
            .await
            .unwrap();
        assert!(line.starts_with("300 characters · tts-1 · "), "{line}");
        assert!(
            line.contains(&format!("{host} · 0/500 characters used")),
            "{line}"
        );
        assert!(line.contains("calm · "), "{line}");
        assert!(
            line.ends_with(&format!("{}… (300 characters)", "w".repeat(160))),
            "{line}"
        );
    }

    #[tokio::test]
    async fn the_text_limit_cannot_be_raised_past_the_tool_maximum() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(
            &server,
            "max_chars_per_call = 100000\nmax_chars_per_session = 100000\n",
        );
        let error = tool
            .call(speak(&"a".repeat(MAX_PROMPT_CHARS + 1)), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("8000"), "{error}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_an_error_status_gives_the_characters_back() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let used = || {
            let text = std::fs::read_to_string(dir.path().join("media/usage.json")).unwrap();
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["audio_chars"]
                .as_u64()
                .unwrap()
        };
        let refused = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&refused)
            .await;
        let a = tool(&refused, "max_chars_per_session = 10\n");
        assert!(a.call(speak("hello"), &ctx).await.is_err());
        assert_eq!(used(), 0);
        // A 200 with data that is not audio was accepted, so it stays counted.
        let junk = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(&b"<html>"[..]))
            .mount(&junk)
            .await;
        let b = tool(&junk, "max_chars_per_session = 10\n");
        assert!(b.call(speak("hello"), &ctx).await.is_err());
        assert_eq!(used(), 5);
    }

    #[tokio::test]
    async fn a_bad_voice_or_empty_text_is_rejected_before_any_request() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "");
        let bad_voice = named(&[
            ("text", Value::Str("hi".into())),
            ("voice", Value::Str("a b\"}".into())),
        ]);
        assert!(tool.call(bad_voice, &ctx).await.is_err());
        assert!(tool.call(speak(""), &ctx).await.is_err());
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn a_wrong_format_or_voice_in_config_is_not_registered() {
        let build = |extra: &str| {
            let cfg: AudioConfig = toml::from_str(&format!(
                "base_url = \"https://h.example/v1\"\nmodel = \"m\"\n{extra}"
            ))
            .unwrap();
            AudioGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).is_ok()
        };
        assert!(build(""));
        assert!(!build("format = \"midi\"\n"));
        assert!(!build("voice = \"a b\"\n"));
    }
}
