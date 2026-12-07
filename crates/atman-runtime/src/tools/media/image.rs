//! `image.generate` over an OpenAI-compatible `POST {base_url}/images/generations`.

use std::sync::Arc;

use base64::Engine;
use reqwest::{Method, Url};
use serde::Deserialize;

use crate::error::RuntimeError;
use crate::message::{Message, MessageOrigin, MessagePart, MessageRole};
use crate::model_registry::ProviderEntry;
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::value::{Value, ValueJson};

use super::config::{ConnectionSpec, ImageConfig, resolve_connection};
use super::http::{self, Failure, Http};
use super::store::{Ledger, Meter, media_dir, store};
use super::{
    Generated, MediaBackend, MediaRequest, Outcome, Payload, card_text, check_text, failed,
    file_entry, parse_args, prompt_text, spend_text,
};

const NAME: &str = "image.generate";
/// More than this many images in one request is never useful for an agent and bounds the response.
const MAX_PER_CALL: u32 = 10;
const LIMIT_KEY: &str = "media.image.max_images_per_session";

pub(super) struct ImageGenerate {
    backend: Arc<dyn MediaBackend>,
    model: String,
    default_size: String,
    max_per_call: u32,
    max_per_session: u64,
    ledger: Arc<Ledger>,
    host: String,
}

impl ImageGenerate {
    pub(super) fn build(
        cfg: &ImageConfig,
        providers: &[(String, ProviderEntry)],
        read_env: &impl Fn(&str) -> Option<String>,
        ledger: Arc<Ledger>,
    ) -> Result<Self, String> {
        if cfg.model.trim().is_empty() {
            return Err("`model` is empty".into());
        }
        if !valid_size(&cfg.default_size()) {
            return Err("`size` must look like 1024x1024 or be `auto`".into());
        }
        if !matches!(
            cfg.response_format.as_deref(),
            None | Some("b64_json" | "url")
        ) {
            return Err("`response_format` must be b64_json or url".into());
        }
        if cfg.max_images_per_call == 0 || cfg.max_images_per_call > MAX_PER_CALL {
            return Err(format!("`max_images_per_call` must be 1 to {MAX_PER_CALL}"));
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
        let max_bytes = cfg
            .max_image_bytes
            .clamp(1, crate::attachment_store::MAX_IMAGE_BYTES);
        let host = http::host_label(&connection.base_url);
        let backend = OpenAiImages {
            http: Http::new(connection, cfg.timeout_secs),
            model: cfg.model.clone(),
            response_format: cfg.response_format.clone(),
            max_bytes,
        };
        Ok(Self {
            backend: Arc::new(backend),
            model: cfg.model.clone(),
            default_size: cfg.default_size(),
            max_per_call: cfg.max_images_per_call,
            max_per_session: u64::from(cfg.max_images_per_session),
            ledger,
            host,
        })
    }

    fn count(&self, requested: Option<u32>) -> Result<u32, RuntimeError> {
        let count = requested.unwrap_or(1);
        if count == 0 || count > self.max_per_call {
            return Err(failed(
                NAME,
                format!("`n` must be 1 to {}", self.max_per_call),
            ));
        }
        Ok(count)
    }

    fn size(&self, requested: Option<&str>) -> Result<String, RuntimeError> {
        match requested {
            None => Ok(self.default_size.clone()),
            Some(size) if valid_size(size) => Ok(size.to_string()),
            Some(_) => Err(failed(NAME, "`size` must look like 1024x1024 or be `auto`")),
        }
    }
}

impl ImageConfig {
    fn default_size(&self) -> String {
        self.size.trim().to_string()
    }
}

fn valid_size(size: &str) -> bool {
    size == "auto"
        || size.split_once('x').is_some_and(|(width, height)| {
            [width, height].iter().all(|side| {
                (2..=5).contains(&side.len()) && side.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    prompt: String,
    n: Option<u32>,
    size: Option<String>,
    /// Attach the images to the next model call. Off by default: every call after would pay for them.
    #[serde(default)]
    show: bool,
}

impl Tool for ImageGenerate {
    fn name(&self) -> &str {
        NAME
    }

    fn tier(&self) -> Tier {
        Tier::Three
    }

    fn description(&self) -> Option<&str> {
        Some(
            "Generate images from a text prompt with the configured image service. This spends the user's credit. \
             The files are saved in the session's media folder; the result lists each path, MIME type and size. \
             You do not see the images unless you pass show=true or read a path with image.read.",
        )
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "What to draw."},
                "n": {"type": "integer", "minimum": 1, "maximum": self.max_per_call, "description": "Number of images. Default 1."},
                "size": {"type": "string", "description": format!("Width x height such as 1024x1024, or auto. Default {}.", self.default_size)},
                "show": {"type": "boolean", "description": "Also attach the images to your next model call. Default false."}
            },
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
            let text = |name: &str| match args.named(name) {
                Some(Value::Str(value)) => Some(value.clone()),
                _ => None,
            };
            let count = match args.named("n") {
                Some(Value::Int(n)) if *n >= 1 => *n,
                _ => 1,
            };
            let size = text("size").unwrap_or_else(|| self.default_size.clone());
            Some(format!(
                "{count} image(s) · {} · {} · {} · {}",
                card_text(&self.model),
                card_text(&size),
                spend_text(
                    &self.ledger,
                    ctx,
                    Meter::Images,
                    self.max_per_session,
                    "images",
                    &self.host
                ),
                prompt_text(&text("prompt").unwrap_or_default())
            ))
        })
    }

    fn model_followups(&self, result: &Value, ctx: &ToolCtx) -> Vec<Message> {
        let Ok(json) = result.to_json() else {
            return Vec::new();
        };
        if json.get("shown_to_model") != Some(&serde_json::Value::Bool(true)) {
            return Vec::new();
        }
        let store = crate::attachment_store::AttachmentStore::at(
            ctx.session_dir
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new("")),
        );
        let mut parts = vec![MessagePart::Text {
            text: "Generated images, attached as visual input for the next model call.".into(),
        }];
        for path in json["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file["path"].as_str())
        {
            if let Ok(source) = store.import_path(path) {
                parts.push(MessagePart::Image { source });
            }
        }
        if parts.len() == 1 {
            return Vec::new();
        }
        vec![Message {
            role: MessageRole::User,
            parts,
            turn_id: ctx
                .turn_id
                .clone()
                .unwrap_or_else(crate::event::TurnId::now),
            origin: MessageOrigin::Internal,
        }]
    }

    fn call<'a>(&'a self, args: ToolArgs, ctx: &'a ToolCtx) -> BoxFut<'a, ToolResult> {
        Box::pin(async move {
            let args: Args = parse_args(NAME, args)?;
            check_text(NAME, "prompt", &args.prompt)?;
            let count = self.count(args.n)?;
            let size = self.size(args.size.as_deref())?;
            let dir = media_dir(ctx, NAME)?;
            let reservation = self
                .ledger
                .reserve(
                    &dir,
                    Meter::Images,
                    u64::from(count),
                    self.max_per_session,
                    LIMIT_KEY,
                )
                .map_err(|reason| failed(NAME, reason))?;
            let request = MediaRequest {
                prompt: args.prompt,
                count,
                size: Some(size),
                voice: None,
                seconds: None,
                stage_dir: dir.clone(),
            };
            let (outcome, reservation) =
                super::submit(NAME, &*self.backend, &request, &ctx.cancel, reservation).await?;
            let Outcome::Done(items) = outcome else {
                return Err(failed(NAME, "the service did not return the images"));
            };
            let mut files = Vec::new();
            for item in items {
                let dir = dir.clone();
                let stored = tokio::task::spawn_blocking(move || store(&dir, item))
                    .await
                    .map_err(|error| failed(NAME, error))?
                    .map_err(|reason| failed(NAME, reason))?;
                files.push(stored);
            }
            reservation.commit(files.len() as u64);
            let entries: Vec<_> = files.iter().map(file_entry).collect();
            Ok(Value::from_json(serde_json::json!({
                "kind": "image",
                "model": self.model,
                "files": entries,
                "shown_to_model": args.show,
                "note": if args.show {
                    "Saved. The images are attached to your next model call."
                } else {
                    "Saved. You have not seen the images. Call image.read with a path to look at one."
                },
            })))
        })
    }
}

struct OpenAiImages {
    http: Http,
    model: String,
    response_format: Option<String>,
    max_bytes: usize,
}

impl OpenAiImages {
    /// One request for `count` images.
    async fn generate(
        &self,
        request: &MediaRequest,
        count: u32,
    ) -> Result<Vec<Generated>, Failure> {
        let mut body = serde_json::json!({
            "model": self.model,
            "prompt": request.prompt,
            "n": count,
        });
        if let Some(size) = &request.size {
            body["size"] = size.clone().into();
        }
        if let Some(format) = &self.response_format {
            body["response_format"] = format.clone().into();
        }
        let response = self
            .http
            .request(Method::POST, "/images/generations")
            .json(&body)
            .send()
            .await
            .map_err(|error| self.http.send_failure(error))?;
        if !response.status().is_success() {
            return Err(http::status_failure(response, self.http.key()).await);
        }
        let cap = response_cap(self.max_bytes, count);
        let json = http::read_json(response, cap).await?;
        let data = json
            .get("data")
            .and_then(|data| data.as_array())
            .filter(|data| !data.is_empty())
            .ok_or("the service returned no images")?;
        let mut out = Vec::new();
        for item in data.iter().take(count as usize) {
            let bytes = if let Some(encoded) = item.get("b64_json").and_then(|v| v.as_str()) {
                if encoded.len() / 4 * 3 > self.max_bytes + 3 {
                    return Err(format!(
                        "an image is larger than the {} byte limit",
                        self.max_bytes
                    )
                    .into());
                }
                base64::engine::general_purpose::STANDARD
                    .decode(encoded.trim())
                    .map_err(|_| "an image is not valid base64".to_string())?
            } else if let Some(url) = item.get("url").and_then(|v| v.as_str()) {
                let url = Url::parse(url).map_err(|_| "the image URL is invalid".to_string())?;
                let response = self
                    .http
                    .download(&url, &[])?
                    .send()
                    .await
                    .map_err(|error| self.http.send_error(error))?;
                if !response.status().is_success() {
                    return Err(http::status_error(response, self.http.key()).await.into());
                }
                http::read_limited(response, self.max_bytes).await?
            } else if let Some(error) = item.get("error").filter(|error| !error.is_null()) {
                // A batch that fails in part still answers 200, with an `error` item in `data`.
                let message = error
                    .pointer("/message")
                    .or(Some(error))
                    .and_then(|message| message.as_str())
                    .unwrap_or_default();
                let message = http::clean(message, 300, self.http.key());
                // An error with only a code still tells the user which one.
                let code = error
                    .get("code")
                    .and_then(|code| match code {
                        serde_json::Value::Number(number) => Some(number.to_string()),
                        serde_json::Value::String(text) => {
                            Some(http::clean(text, 40, self.http.key()))
                        }
                        _ => None,
                    })
                    .filter(|code| !code.is_empty());
                return Err(if !message.is_empty() {
                    format!("the service could not make an image: {message}")
                } else if let Some(code) = code {
                    format!("the service could not make an image (code {code})")
                } else {
                    "the service could not make an image".to_string()
                }
                .into());
            } else {
                return Err("an image has neither `b64_json` nor `url`".into());
            };
            if bytes.len() > self.max_bytes {
                return Err(
                    format!("an image is larger than the {} byte limit", self.max_bytes).into(),
                );
            }
            let (mime, ext) = sniff(&bytes)
                .ok_or("the service returned data that is not PNG, JPEG, GIF or WebP")?;
            out.push(Generated {
                payload: Payload::Bytes(bytes),
                mime: mime.into(),
                ext,
            });
        }
        Ok(out)
    }
}

impl MediaBackend for OpenAiImages {
    fn submit<'a>(&'a self, request: &'a MediaRequest) -> BoxFut<'a, Result<Outcome, Failure>> {
        Box::pin(async move {
            let batch = batch_size(self.max_bytes, request.count);
            let mut out = Vec::new();
            let mut left = request.count;
            while left > 0 {
                let count = left.min(batch);
                match self.generate(request, count).await {
                    Ok(items) => out.extend(items),
                    // An earlier request was accepted, so the service may have charged for it.
                    Err(failure) if left != request.count => {
                        return Err(Failure {
                            refund: false,
                            ..failure
                        });
                    }
                    Err(failure) => return Err(failure),
                }
                left -= count;
            }
            Ok(Outcome::Done(out))
        })
    }

    fn poll<'a>(
        &'a self,
        _job: &'a str,
        _request: &'a MediaRequest,
    ) -> BoxFut<'a, Result<Outcome, String>> {
        Box::pin(async { Err("images are not generated in the background".into()) })
    }
}

/// The most JSON one image response may carry. Base64 images are decoded from it in memory.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const RESPONSE_SLACK: usize = 64 * 1024;

/// Base64 is a third larger than the bytes it carries.
fn response_cap(max_bytes: usize, count: u32) -> usize {
    (max_bytes / 3 + 1) * 4 * count as usize + RESPONSE_SLACK
}

/// Images per request: all of them when the answer fits the cap, else one request per image.
fn batch_size(max_bytes: usize, count: u32) -> u32 {
    if response_cap(max_bytes, count) <= MAX_RESPONSE_BYTES {
        count
    } else {
        1
    }
}

fn sniff(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some(("image/jpeg", "jpg"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("image/gif", "gif"))
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use std::time::Duration;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR....";

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn tool(server: &MockServer, extra: &str) -> ImageGenerate {
        let cfg: ImageConfig = toml::from_str(&format!(
            "base_url = \"{}\"\napi_key = \"{KEY}\"\nmodel = \"img-1\"\n{extra}",
            server.uri()
        ))
        .unwrap();
        ImageGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).unwrap()
    }

    fn generate(prompt: &str) -> ToolArgs {
        named(&[("prompt", Value::Str(prompt.into()))])
    }

    #[tokio::test]
    async fn saves_the_image_and_reports_path_mime_and_size() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/images/generations"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"b64_json": b64(PNG)}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let result = tool(&server, "")
            .call(generate("a red fox"), &ctx)
            .await
            .unwrap();
        let json = result.to_json().unwrap();
        let file = &json["files"][0];
        assert_eq!(file["mime"], "image/png");
        assert_eq!(file["bytes"], PNG.len());
        let saved = std::path::PathBuf::from(file["path"].as_str().unwrap());
        assert_eq!(saved.parent().unwrap(), dir.path().join("media"));
        assert_eq!(std::fs::read(saved).unwrap(), PNG);
        assert_eq!(json["shown_to_model"], false);
        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(body["model"], "img-1");
        assert_eq!(body["prompt"], "a red fox");
        assert_eq!(body["size"], "1024x1024");
    }

    #[tokio::test]
    async fn show_attaches_an_internal_image_message_and_default_does_not() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"b64_json": b64(PNG)}]})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "");
        let plain = tool.call(generate("x"), &ctx).await.unwrap();
        assert!(tool.model_followups(&plain, &ctx).is_empty());
        let shown = tool
            .call(
                named(&[
                    ("prompt", Value::Str("x".into())),
                    ("show", Value::Bool(true)),
                ]),
                &ctx,
            )
            .await
            .unwrap();
        let followups = tool.model_followups(&shown, &ctx);
        assert_eq!(followups.len(), 1);
        assert_eq!(followups[0].origin, MessageOrigin::Internal);
        assert!(
            followups[0]
                .parts
                .iter()
                .any(|part| matches!(part, MessagePart::Image { .. }))
        );
    }

    #[tokio::test]
    async fn refuses_past_the_session_limit_without_calling_the_service() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"data": [{"b64_json": b64(PNG)}, {"b64_json": b64(PNG)}]}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_images_per_session = 2\n");
        tool.call(
            named(&[("prompt", Value::Str("a".into())), ("n", Value::Int(2))]),
            &ctx,
        )
        .await
        .unwrap();
        let error = tool
            .call(generate("b"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("session limit") && error.contains("2 of 2 used"),
            "{error}"
        );
        assert!(error.contains("max_images_per_session"), "{error}");
    }

    #[tokio::test]
    async fn an_error_item_in_the_answer_shows_the_service_message_without_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        for (error, shown) in [
            (
                serde_json::json!({"code": 1026, "message": format!("prompt refused, key {KEY}")}),
                "prompt refused, key [redacted]",
            ),
            (serde_json::json!("plain text reason"), "plain text reason"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"data": [{"error": error}]})),
                )
                .mount(&server)
                .await;
            let message = tool(&server, "")
                .call(generate("x"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                message.contains(&format!("the service could not make an image: {shown}"))
                    && !message.contains(KEY)
                    && !message.contains("neither"),
                "{message}"
            );
        }
    }

    #[tokio::test]
    async fn an_error_item_with_only_a_code_shows_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let base = "the service could not make an image";
        for (error, expected) in [
            (
                serde_json::json!({"code": 1026}),
                format!("{base} (code 1026)"),
            ),
            (
                serde_json::json!({"code": "bad_prompt"}),
                format!("{base} (code bad_prompt)"),
            ),
            (
                serde_json::json!({"code": format!("k-{KEY}")}),
                format!("{base} (code k-[redacted])"),
            ),
            // The message wins when there is one; no code means the plain text.
            (
                serde_json::json!({"code": 7, "message": "refused"}),
                format!("{base}: refused"),
            ),
            (serde_json::json!({"code": ""}), base.to_string()),
            (serde_json::json!({"code": null}), base.to_string()),
            (serde_json::json!({"code": {"n": 1}}), base.to_string()),
            (serde_json::json!({}), base.to_string()),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"data": [{"error": error}]})),
                )
                .mount(&server)
                .await;
            let message = tool(&server, "")
                .call(generate("x"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                message.ends_with(&expected) && !message.contains(KEY),
                "{expected}: {message}"
            );
        }
    }

    #[tokio::test]
    async fn an_error_item_is_ignored_when_null_or_when_the_item_has_an_image_and_is_cut_at_300() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let respond = |item: serde_json::Value| {
            let ctx = &ctx;
            async move {
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .set_body_json(serde_json::json!({"data": [item]})),
                    )
                    .mount(&server)
                    .await;
                tool(&server, "").call(generate("x"), ctx).await
            }
        };
        // A null `error` is no error: the item has nothing, so the old text stays.
        let message = respond(serde_json::json!({"error": null}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("neither `b64_json` nor `url`"),
            "{message}"
        );
        // The picture wins over an `error` next to it.
        respond(serde_json::json!({"b64_json": b64(PNG), "error": {"message": "late"}}))
            .await
            .unwrap();
        // A long message is cut at 300 characters.
        let long = format!("a {}", "z".repeat(500));
        let message = respond(serde_json::json!({"error": {"message": long}}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            message.contains('…') && !message.contains(&"z".repeat(300)),
            "{message}"
        );
    }

    #[tokio::test]
    async fn a_failed_call_gives_its_images_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("down"))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_images_per_session = 1\n");
        for _ in 0..2 {
            let error = tool
                .call(generate("a"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("500"), "{error}");
        }
    }

    fn used(dir: &std::path::Path) -> u64 {
        let text = std::fs::read_to_string(dir.join("media/usage.json")).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["images"]
            .as_u64()
            .unwrap()
    }

    #[tokio::test]
    async fn a_service_that_answered_ok_keeps_the_amount_counted_whatever_it_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"data": [{"b64_json": b64(b"<html>no</html>")}]}),
            ))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_images_per_session = 2\n");
        for _ in 0..6 {
            let _ = tool.call(generate("a"), &ctx).await;
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        assert_eq!(used(dir.path()), 2);
    }

    #[tokio::test]
    async fn an_http_error_status_gives_the_amount_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_images_per_session = 1\n");
        for _ in 0..3 {
            let error = tool
                .call(generate("a"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("429"), "{error}");
        }
        assert_eq!(used(dir.path()), 0);
    }

    #[tokio::test]
    async fn a_connect_error_gives_the_amount_back() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let cfg: ImageConfig = toml::from_str(&format!(
            "base_url = \"http://{closed}\"\nmodel = \"m\"\nmax_images_per_session = 1\n"
        ))
        .unwrap();
        let tool = ImageGenerate::build(&cfg, &[], &|_| None, Arc::new(Ledger::default())).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        for _ in 0..2 {
            let error = tool
                .call(generate("a"), &ctx)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains("could not connect"), "{error}");
        }
        assert_eq!(used(dir.path()), 0);
    }

    #[tokio::test]
    async fn a_timeout_or_a_cancel_after_sending_keeps_the_amount_counted() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "timeout_secs = 1\nmax_images_per_session = 2\n");
        let error = tool
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("timed out"), "{error}");
        assert_eq!(used(dir.path()), 1);
        let stop = ctx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            stop.cancel();
        });
        let error = tool
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("cancelled"), "{error}");
        assert_eq!(used(dir.path()), 2);
    }

    #[tokio::test]
    async fn upstream_errors_are_bounded_and_never_contain_the_key() {
        let server = MockServer::start().await;
        let echo = format!("invalid key {KEY}\n{}", "x".repeat(5000));
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_json(serde_json::json!({"error": {"message": echo}})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "")
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("401") && error.contains("[redacted]"),
            "{error}"
        );
        assert!(!error.contains(KEY), "{error}");
        assert!(error.chars().count() < 450, "{error}");
    }

    #[tokio::test]
    async fn oversize_responses_and_images_are_refused() {
        let server = MockServer::start().await;
        let huge = serde_json::json!({"data": [{"b64_json": "A".repeat(200_000)}]});
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(huge))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        // The whole body is over the cap derived from max_image_bytes.
        let error = tool(&server, "max_image_bytes = 1024\n")
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("larger than"), "{error}");
        let saved: Vec<String> = std::fs::read_dir(dir.path().join("media"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(saved, ["usage.json"]);
    }

    #[tokio::test]
    async fn a_decoded_image_over_the_limit_is_refused() {
        let server = MockServer::start().await;
        let mut big = PNG.to_vec();
        big.resize(2000, 0);
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"b64_json": b64(&big)}]})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "max_image_bytes = 1024\n")
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("larger than"), "{error}");
    }

    #[tokio::test]
    async fn one_byte_over_the_limit_is_refused_and_the_limit_itself_is_kept() {
        let server = MockServer::start().await;
        let image = |length: usize| {
            let mut bytes = PNG.to_vec();
            bytes.resize(length, 0);
            serde_json::json!({"data": [{"b64_json": b64(&bytes)}]})
        };
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(image(1025)))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(image(1024)))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_image_bytes = 1024\n");
        let error = tool
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("larger than the 1024 byte limit"), "{error}");
        tool.call(generate("a"), &ctx).await.unwrap();
    }

    #[tokio::test]
    async fn data_that_is_not_an_image_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"data": [{"b64_json": b64(b"<html>hi</html>")}]}),
            ))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "")
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not PNG, JPEG, GIF or WebP"), "{error}");
    }

    #[tokio::test]
    async fn a_url_on_another_host_is_not_fetched() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"data": [{"url": "http://169.254.169.254/latest"}]}),
            ))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "")
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("download_hosts"), "{error}");
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_so_the_key_stays_on_its_own_host() {
        let elsewhere = MockServer::start().await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/taken", elsewhere.uri()).as_str()),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let error = tool(&server, "")
            .call(generate("a"), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("307"), "{error}");
        assert!(elsewhere.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn bad_arguments_are_rejected_before_any_request() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "");
        for args in [
            generate("  "),
            named(&[("prompt", Value::Str("a".into())), ("n", Value::Int(99))]),
            named(&[
                ("prompt", Value::Str("a".into())),
                ("size", Value::Str("big".into())),
            ]),
            named(&[
                ("prompt", Value::Str("a".into())),
                ("model", Value::Str("other".into())),
            ]),
        ] {
            assert!(tool.call(args, &ctx).await.is_err());
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn approval_text_is_one_bounded_line() {
        let server = MockServer::start().await;
        let tool = tool(&server, "");
        let args = generate(&format!("line one\nline two {}", "z".repeat(1000)));
        let text = tool.preview_call(&args, &ToolCtx::new()).await.unwrap();
        assert!(!text.contains('\n'));
        assert!(text.chars().count() < 260, "{text}");
        assert!(text.contains("img-1") && text.contains("1024x1024"));
        let provenance = tool.invocation_provenance(&args, &ToolCtx::new()).unwrap();
        assert!(provenance.network);
    }

    #[test]
    fn no_response_is_allowed_to_pass_the_cap_whatever_the_count_and_image_size() {
        let largest = crate::attachment_store::MAX_IMAGE_BYTES;
        for max_bytes in [1, 1024, 1 << 20, largest / 2, largest] {
            for count in 1..=MAX_PER_CALL {
                let batch = batch_size(max_bytes, count);
                assert!((1..=count).contains(&batch));
                assert!(
                    response_cap(max_bytes, batch) <= MAX_RESPONSE_BYTES,
                    "{max_bytes} x {count}"
                );
            }
        }
        // Small images still go in one request; the largest are asked for one by one.
        assert_eq!(batch_size(1024, 10), 10);
        assert_eq!(batch_size(largest, 2), 2);
        assert_eq!(batch_size(largest, 3), 1);
        assert_eq!(batch_size(largest, 10), 1);
    }

    #[tokio::test]
    async fn large_images_are_asked_for_one_per_request_and_small_ones_together() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"b64_json": b64(PNG)}]})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let four = || named(&[("prompt", Value::Str("a".into())), ("n", Value::Int(4))]);
        let result = tool(&server, "").call(four(), &ctx).await.unwrap();
        assert_eq!(
            result.to_json().unwrap()["files"].as_array().unwrap().len(),
            4
        );
        let bodies: Vec<serde_json::Value> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect();
        assert_eq!(bodies.len(), 4);
        assert!(bodies.iter().all(|body| body["n"] == 1), "{bodies:?}");
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"b64_json": b64(PNG)}, {"b64_json": b64(PNG)}, {"b64_json": b64(PNG)}, {"b64_json": b64(PNG)}]
            })))
            .mount(&server)
            .await;
        tool(&server, "max_image_bytes = 1024\n")
            .call(four(), &ctx)
            .await
            .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["n"], 4);
    }

    #[tokio::test]
    async fn a_failure_after_the_first_request_keeps_the_amount_counted() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"b64_json": b64(PNG)}]})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let args = named(&[("prompt", Value::Str("a".into())), ("n", Value::Int(3))]);
        assert!(tool(&server, "").call(args, &ctx).await.is_err());
        assert_eq!(used(dir.path()), 3);
    }

    #[tokio::test]
    async fn the_approval_line_names_the_host_the_spend_and_a_cut_prompt() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"b64_json": b64(PNG)}]})),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolCtx::new().with_session_dir(dir.path().to_path_buf());
        let tool = tool(&server, "max_images_per_session = 7\n");
        let host = server.uri().trim_start_matches("http://").to_string();
        let args = generate("short prompt");
        let before = tool.preview_call(&args, &ctx).await.unwrap();
        assert!(
            before.contains(&format!("{host} · 0/7 images used")),
            "{before}"
        );
        assert!(before.ends_with("short prompt"), "{before}");
        tool.call(generate("a"), &ctx).await.unwrap();
        let after = tool.preview_call(&args, &ctx).await.unwrap();
        assert!(after.contains("1/7 images used"), "{after}");
        // Without a session folder the limit is still shown.
        let bare = tool.preview_call(&args, &ToolCtx::new()).await.unwrap();
        assert!(bare.contains(&format!("{host} · limit 7 images")), "{bare}");
        // A long prompt shows its start, an ellipsis and its length; direction marks are gone.
        let long = format!("\u{202E}{}", "z".repeat(1000));
        let cut = tool.preview_call(&generate(&long), &ctx).await.unwrap();
        assert!(
            cut.contains(&format!("{}… (1001 characters)", "z".repeat(160))),
            "{cut}"
        );
        assert!(!cut.contains('\u{202E}'), "{cut}");
        let exact = tool
            .preview_call(&generate(&"y".repeat(160)), &ctx)
            .await
            .unwrap();
        assert!(exact.ends_with(&"y".repeat(160)), "{exact}");
    }

    #[test]
    fn sniffs_the_four_formats() {
        assert_eq!(sniff(PNG).unwrap().1, "png");
        assert_eq!(sniff(b"\xff\xd8\xff\xe0").unwrap().1, "jpg");
        assert_eq!(sniff(b"GIF89a..").unwrap().1, "gif");
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 ").unwrap().1, "webp");
        assert!(sniff(b"RIFF\0\0\0\0WAVE").is_none());
    }
}
