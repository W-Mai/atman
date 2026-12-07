//! `audio.generate` over an OpenAI-compatible `POST {base_url}/audio/speech`, or, with
//! `api = "minimax"`, over MiniMax `POST {base_url}/t2a_v2`.

use std::sync::Arc;

use reqwest::Method;
use serde::Deserialize;

use crate::error::RuntimeError;
use crate::model_registry::ProviderEntry;
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::value::{Value, ValueJson};

use super::config::{AudioApi, AudioConfig, ConnectionSpec, resolve_connection};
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
        if cfg.api == AudioApi::MiniMax && !matches!(format, "mp3" | "wav" | "flac") {
            return Err("`format` must be mp3, wav or flac when `api` is minimax".into());
        }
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
        let http = Http::new(connection, cfg.timeout_secs);
        let model = cfg.model.clone();
        let max_bytes = cfg.max_audio_bytes.max(1);
        let backend: Arc<dyn MediaBackend> = match cfg.api {
            AudioApi::OpenAi => Arc::new(OpenAiSpeech {
                http,
                model,
                format,
                mime,
                ext,
                max_bytes,
            }),
            AudioApi::MiniMax => Arc::new(MiniMaxSpeech {
                http,
                model,
                format,
                mime,
                ext,
                max_bytes,
            }),
        };
        Ok(Self {
            backend,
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
                ..Default::default()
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
                revised_prompt: None,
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

/// The longest text the MiniMax speech service takes in one request, in characters.
const MINIMAX_MAX_CHARS: usize = 10_000;
const MINIMAX_SAMPLE_RATE: u32 = 32_000;

/// MiniMax `POST {base_url}/t2a_v2`: the audio comes as a hex string inside a JSON answer, and a
/// refusal can come with HTTP 200 and a non-zero `base_resp.status_code`.
struct MiniMaxSpeech {
    http: Http,
    model: String,
    format: &'static str,
    mime: &'static str,
    ext: &'static str,
    max_bytes: usize,
}

impl MediaBackend for MiniMaxSpeech {
    fn submit<'a>(&'a self, request: &'a MediaRequest) -> BoxFut<'a, Result<Outcome, Failure>> {
        Box::pin(async move {
            // Nothing is sent for these two, so the amount is given back.
            let unsent = |reason: String| Failure {
                reason,
                refund: true,
            };
            let characters = request.prompt.chars().count();
            if characters > MINIMAX_MAX_CHARS {
                return Err(unsent(format!(
                    "the text has {characters} characters; MiniMax speech takes at most {MINIMAX_MAX_CHARS}"
                )));
            }
            let Some(voice) = &request.voice else {
                return Err(unsent(
                    "MiniMax speech needs a voice id: set `voice` in the audio section".into(),
                ));
            };
            let body = serde_json::json!({
                "model": self.model,
                "text": request.prompt,
                "stream": false,
                "output_format": "hex",
                "voice_setting": {"voice_id": voice},
                "audio_setting": {
                    "format": self.format,
                    "sample_rate": MINIMAX_SAMPLE_RATE,
                    "channel": 1,
                },
            });
            let response = self
                .http
                .request(Method::POST, "/t2a_v2")
                .json(&body)
                .send()
                .await
                .map_err(|error| self.http.send_failure(error))?;
            if !response.status().is_success() {
                return Err(http::status_failure(response, self.http.key()).await);
            }
            // Hex is twice the size of the bytes it carries.
            let json =
                http::read_json(response, self.max_bytes.saturating_mul(2) + 64 * 1024).await?;
            match json
                .pointer("/base_resp/status_code")
                .and_then(serde_json::Value::as_i64)
            {
                Some(0) => {}
                Some(code) => {
                    let message = json
                        .pointer("/base_resp/status_msg")
                        .and_then(serde_json::Value::as_str)
                        .map(|message| http::clean(message, 300, self.http.key()))
                        .unwrap_or_default();
                    // The service said no, whatever the HTTP status: no audio was made.
                    return Err(Failure {
                        reason: if message.is_empty() {
                            format!("the service refused the request (code {code})")
                        } else {
                            format!("the service refused the request (code {code}): {message}")
                        },
                        refund: true,
                    });
                }
                None => return Err("the answer has no `base_resp.status_code`".into()),
            }
            let hex = json
                .pointer("/data/audio")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|hex| !hex.is_empty())
                .ok_or("the service returned no audio")?;
            if hex.len() / 2 > self.max_bytes {
                return Err(format!(
                    "the response is larger than the {} byte limit",
                    self.max_bytes
                )
                .into());
            }
            let bytes = decode_hex(hex).ok_or("the audio in the answer is not valid hex")?;
            if !looks_like(self.format, &bytes) {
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
                revised_prompt: None,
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

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    let nibble = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    text.as_bytes()
        .chunks(2)
        .map(|pair| Some(nibble(pair[0])? << 4 | nibble(pair[1])?))
        .collect()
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

    fn minimax_tool(server: &MockServer, extra: &str) -> AudioGenerate {
        let cfg: AudioConfig = toml::from_str(&format!(
            "api = \"minimax\"\nbase_url = \"{}\"\napi_key = \"{KEY}\"\nmodel = \"speech-2.8-hd\"\nvoice = \"calm\"\n{extra}",
            server.uri()
        ))
        .unwrap();
        AudioGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).unwrap()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn used(dir: &std::path::Path) -> u64 {
        let text = std::fs::read_to_string(dir.join("media/usage.json")).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["audio_chars"]
            .as_u64()
            .unwrap()
    }

    #[tokio::test]
    async fn minimax_posts_t2a_v2_and_saves_the_decoded_hex_audio() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/t2a_v2"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {"audio": hex(MP3), "status": 2},
                "base_resp": {"status_code": 0, "status_msg": "success"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let result = minimax_tool(&server, "")
            .call(speak("hello there"), &ctx)
            .await
            .unwrap();
        let json = result.to_json().unwrap();
        assert_eq!(json["files"][0]["mime"], "audio/mpeg");
        let saved = std::path::PathBuf::from(json["files"][0]["path"].as_str().unwrap());
        assert_eq!(std::fs::read(saved).unwrap(), MP3);
        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "model": "speech-2.8-hd",
                "text": "hello there",
                "stream": false,
                "output_format": "hex",
                "voice_setting": {"voice_id": "calm"},
                "audio_setting": {"format": "mp3", "sample_rate": 32000, "channel": 1},
            })
        );
        assert_eq!(used(dir.path()), 11);
    }

    #[tokio::test]
    async fn minimax_refusal_with_http_200_is_an_error_that_gives_the_characters_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "base_resp": {"status_code": 2067, "status_msg": format!("limit reached for {KEY}")}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = minimax_tool(&server, "")
            .call(speak("hello"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("refused the request (code 2067): limit reached for [redacted]")
                && !error.contains(KEY),
            "{error}"
        );
        assert_eq!(used(dir.path()), 0);
    }

    #[tokio::test]
    async fn minimax_refusal_without_text_or_with_an_odd_code_is_still_a_refusal() {
        for (base_resp, expected, refunded) in [
            (
                serde_json::json!({"status_code": 5}),
                "refused the request (code 5)",
                true,
            ),
            (
                serde_json::json!({"status_code": 5, "status_msg": ""}),
                "refused the request (code 5)",
                true,
            ),
            (
                serde_json::json!({"status_code": -1, "status_msg": "unknown"}),
                "refused the request (code -1): unknown",
                true,
            ),
            // A code that is not an integer is not a refusal we can read: the amount stays.
            (
                serde_json::json!({"status_code": "2067"}),
                "no `base_resp.status_code`",
                false,
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"base_resp": base_resp})),
                )
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
            let error = minimax_tool(&server, "")
                .call(speak("hello"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.ends_with(expected), "{expected}: {error}");
            assert_eq!(used(dir.path()), if refunded { 0 } else { 5 }, "{expected}");
        }
    }

    #[tokio::test]
    async fn minimax_404_gives_the_characters_back_and_hides_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string(format!("no route {KEY}")))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = minimax_tool(&server, "")
            .call(speak("hello"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("404") && !error.contains(KEY), "{error}");
        assert_eq!(used(dir.path()), 0);
    }

    #[tokio::test]
    async fn minimax_http_errors_show_the_service_text_cleaned_capped_and_without_the_key() {
        let long = format!("long {}", "w".repeat(400));
        for (status, body, expected) in [
            (
                401,
                serde_json::json!({"base_resp": {"status_code": 1004, "status_msg": "invalid api key"}}),
                "401 Unauthorized: invalid api key",
            ),
            (
                500,
                serde_json::json!({"base_resp": {"status_msg": format!("bad {KEY}\nnext")}}),
                "500 Internal Server Error: bad [redacted] next",
            ),
            // An `error` that is not text must not hide the MiniMax message.
            (
                429,
                serde_json::json!({"error": {"code": 1}, "base_resp": {"status_msg": "slow down"}}),
                "429 Too Many Requests: slow down",
            ),
            (
                403,
                serde_json::json!({"error": "no access", "base_resp": {"status_msg": "other"}}),
                "403 Forbidden: no access",
            ),
            (
                400,
                serde_json::json!({"base_resp": {"status_msg": long}}),
                "…",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
            let error = minimax_tool(&server, "")
                .call(speak("hello"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(expected) && !error.contains(KEY),
                "{status}: {error}"
            );
            // The refund rule is unchanged: an HTTP error status gives the characters back.
            assert_eq!(used(dir.path()), 0, "{status}");
            if status == 400 {
                assert!(error.chars().count() < 400, "{error}");
            }
        }
    }

    #[tokio::test]
    async fn minimax_answers_that_are_not_audio_are_errors_and_stay_counted() {
        let ok = |audio: serde_json::Value| serde_json::json!({"data": {"audio": audio}, "base_resp": {"status_code": 0}});
        let long = "ab".repeat(10);
        for (answer, expected) in [
            (ok("zz11".into()), "not valid hex"),
            (ok("abc".into()), "not valid hex"),
            (ok("".into()), "no audio"),
            (ok(hex(b"<html>").into()), "not mp3 audio"),
            (ok(long.as_str().into()), "larger than the 8 byte limit"),
            (
                serde_json::json!({"data": {"audio": "00"}}),
                "no `base_resp",
            ),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
            let error = minimax_tool(&server, "max_audio_bytes = 8\n")
                .call(speak("hello"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{expected}: {error}");
            // The service accepted the request, so the amount stays counted.
            assert_eq!(used(dir.path()), 5, "{expected}");
        }
    }

    /// The JSON answer may be twice the audio limit (hex) plus 64 KiB of other fields, and no more.
    #[tokio::test]
    async fn minimax_json_answer_is_cut_at_twice_the_audio_limit_plus_64_kib() {
        // With `max_audio_bytes = 1000` the cap is 2000 + 65536 = 67536 bytes. Without the factor
        // of two it would be 66536, so a body of 67500 tells the two apart.
        let body_of = |total: usize| {
            let mut json = serde_json::json!({
                "data": {"audio": hex(MP3)},
                "base_resp": {"status_code": 0},
                "pad": "",
            });
            let empty = serde_json::to_vec(&json).unwrap().len();
            json["pad"] = "x".repeat(total - empty).into();
            let bytes = serde_json::to_vec(&json).unwrap();
            assert_eq!(bytes.len(), total);
            bytes
        };
        for (total, fits) in [
            (67_500, true),
            (67_536, true),
            (67_537, false),
            (200_000, false),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_raw(body_of(total), "application/json"),
                )
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
            let result = minimax_tool(&server, "max_audio_bytes = 1000\n")
                .call(speak("hello"), &ctx)
                .await;
            if fits {
                result.unwrap_or_else(|error| panic!("{total}: {error}"));
            } else {
                let error = result.unwrap_err().to_string();
                assert!(
                    error.contains("larger than the 67536 byte limit"),
                    "{total}: {error}"
                );
                // A 200 answer was accepted by the service, so the amount stays counted.
                assert_eq!(used(dir.path()), 5, "{total}");
            }
        }
    }

    /// Saving a MiniMax section without a voice is allowed on purpose: the caller can give a voice
    /// per call. A call with neither is refused before any request and the amount is given back.
    #[tokio::test]
    async fn minimax_without_a_configured_voice_works_with_a_voice_per_call() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {"audio": hex(MP3)}, "base_resp": {"status_code": 0}
            })))
            .mount(&server)
            .await;
        let cfg: AudioConfig = toml::from_str(&format!(
            "api = \"minimax\"\nbase_url = \"{}\"\napi_key = \"{KEY}\"\nmodel = \"speech-2.8-hd\"\n",
            server.uri()
        ))
        .unwrap();
        let tool = AudioGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default()))
            .expect("a MiniMax section without a voice still registers");
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool
            .call(speak("hello"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("needs a voice"), "{error}");
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(used(dir.path()), 0);
        let with_voice = named(&[
            ("text", Value::Str("hello".into())),
            ("voice", Value::Str("calm".into())),
        ]);
        tool.call(with_voice, &ctx).await.unwrap();
        assert_eq!(used(dir.path()), 5);
    }

    #[tokio::test]
    async fn minimax_text_over_its_limit_is_refused_before_any_request() {
        let server = MockServer::start().await;
        let tool = minimax_tool(&server, "");
        let request = |text: String, voice: Option<&str>| MediaRequest {
            prompt: text,
            count: 1,
            size: None,
            voice: voice.map(str::to_string),
            seconds: None,
            stage_dir: std::env::temp_dir(),
            ..Default::default()
        };
        let failure = tool
            .backend
            .submit(&request("a".repeat(10_001), Some("calm")))
            .await
            .err()
            .unwrap();
        assert!(
            failure.refund && failure.reason.contains("at most 10000"),
            "{}",
            failure.reason
        );
        let failure = tool
            .backend
            .submit(&request("hi".into(), None))
            .await
            .err()
            .unwrap();
        assert!(
            failure.refund && failure.reason.contains("needs a voice"),
            "{}",
            failure.reason
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn the_default_api_is_openai_and_minimax_takes_only_formats_it_has() {
        let parse = |extra: &str| {
            toml::from_str::<AudioConfig>(&format!(
                "base_url = \"https://h.example/v1\"\nmodel = \"m\"\n{extra}"
            ))
        };
        assert_eq!(parse("").unwrap().api, AudioApi::OpenAi);
        assert_eq!(parse("api = \"minimax\"").unwrap().api, AudioApi::MiniMax);
        assert!(parse("api = \"other\"").is_err());
        let build = |extra: &str| {
            AudioGenerate::build(
                &parse(extra).unwrap(),
                &[],
                &|_| None,
                Arc::new(Ledger::default()),
            )
        };
        assert!(build("api = \"minimax\"\nformat = \"wav\"").is_ok());
        assert!(build("format = \"opus\"").is_ok());
        let error = build("api = \"minimax\"\nformat = \"opus\"").err().unwrap();
        assert!(error.contains("mp3, wav or flac"), "{error}");
    }

    #[test]
    fn hex_decoding_is_strict() {
        assert_eq!(decode_hex("00ffAb"), Some(vec![0, 255, 171]));
        assert_eq!(decode_hex(""), Some(vec![]));
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("0g"), None);
        assert_eq!(decode_hex("é0"), None);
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
