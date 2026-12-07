//! `image.generate` over `POST {base_url}/images/generations`, with the OpenAI body or, with
//! `api = "minimax"`, the MiniMax body.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine;
use reqwest::{Method, Url};
use serde::Deserialize;

use crate::error::RuntimeError;
use crate::message::{Message, MessageOrigin, MessagePart, MessageRole};
use crate::model_registry::ProviderEntry;
use crate::tool::{BoxFut, Tier, Tool, ToolArgs, ToolCtx, ToolResult};
use crate::value::{Value, ValueJson};

use super::config::{ConnectionSpec, ImageApi, ImageConfig, resolve_connection};
use super::http::{self, Failure, Http};
use super::options::{self, apply_extra, check_extra, check_supported, extra_text};
use super::store::{Ledger, Meter, media_dir, store};
use super::{
    Generated, MediaBackend, MediaKind, MediaRequest, Outcome, Payload, card_text, check_text,
    failed, file_entry, parse_args, prompt_text, spend_text,
};

const NAME: &str = "image.generate";
/// More than this many images in one request is never useful for an agent and bounds the response.
const MAX_PER_CALL: u32 = 10;
const LIMIT_KEY: &str = "media.image.max_images_per_session";
/// Asked for when nothing else says how large the image is.
const DEFAULT_SIZE: &str = "1024x1024";
/// The largest of the sizes that OpenAI lists (1536x1024), which is what `auto` can become there.
const OPENAI_AUTO_PIXELS: u64 = 1_572_864;
/// MiniMax answers `auto` with a 4K area when no `area` is given: 4096 x 4096.
const MINIMAX_AUTO_PIXELS: u64 = 16_777_216;
/// MiniMax waits up to this long for a large image, so a shorter limit can lose a paid image.
const MINIMAX_TIMEOUT_SECS: u64 = 600;
const OPENAI_TIMEOUT_SECS: u64 = 120;
const TIERS: [&str; 3] = ["1K", "2K", "4K"];
const FORMATS: [&str; 3] = ["png", "jpeg", "webp"];

pub(super) struct ImageGenerate {
    backend: Arc<Images>,
    api: ImageApi,
    model: String,
    /// As written in the section. `None` is not set.
    size: Option<String>,
    aspect_ratio: Option<String>,
    resolution: Option<String>,
    output_format: Option<String>,
    output_compression: Option<u32>,
    prompt_rewrite: Option<bool>,
    max_pixels: u64,
    extra: BTreeMap<String, serde_json::Value>,
    max_per_call: u32,
    max_per_session: u64,
    ledger: Arc<Ledger>,
    host: String,
}

/// What one request asks for in size terms, after every check.
#[derive(Debug, PartialEq, Eq)]
struct Shape {
    size: String,
    aspect_ratio: Option<String>,
    resolution: Option<String>,
}

fn timeout_secs(api: ImageApi, set: Option<u64>) -> u64 {
    set.unwrap_or(match api {
        ImageApi::OpenAi => OPENAI_TIMEOUT_SECS,
        ImageApi::MiniMax => MINIMAX_TIMEOUT_SECS,
    })
}

fn valid_size(size: &str) -> bool {
    size == "auto" || pixels_of(size).is_some()
}

/// Width times height of `WxH`.
fn pixels_of(size: &str) -> Option<u64> {
    let (width, height) = size.split_once('x')?;
    let side = |side: &str| {
        (2..=5)
            .contains(&side.len())
            .then(|| side.bytes().all(|b| b.is_ascii_digit()))
            .filter(|digits| *digits)
            .and_then(|_| side.parse::<u64>().ok())
    };
    Some(side(width)? * side(height)?)
}

/// `auto`, or `X:Y` with X and Y from 1 to 300 and a ratio from 1:3 to 3:1.
fn valid_ratio(text: &str) -> bool {
    if text == "auto" {
        return true;
    }
    let side = |side: &str| {
        (!side.starts_with('0') && side.len() <= 3 && side.bytes().all(|b| b.is_ascii_digit()))
            .then(|| side.parse::<u32>().ok())
            .flatten()
            .filter(|number| (1..=300).contains(number))
    };
    match text.split_once(':').map(|(x, y)| (side(x), side(y))) {
        Some((Some(x), Some(y))) => x.max(y) <= 3 * x.min(y),
        _ => false,
    }
}

fn tier_pixels(tier: &str) -> u64 {
    match tier {
        "1K" => 1_048_576,
        "2K" => 4_194_304,
        _ => 16_777_216,
    }
}

/// Decide the size, ratio and tier of one request from what the section and the call give, or
/// say why they cannot be sent together. `rewrite` is the section's `prompt_rewrite`.
///
/// MiniMax takes either a size `WxH` or `auto` with a ratio and a tier. They are never turned
/// into one another: a size that is not set becomes `auto` only when a ratio or a tier asks for
/// it.
fn shape(
    api: ImageApi,
    size: Option<&str>,
    ratio: Option<&str>,
    tier: Option<&str>,
    rewrite: Option<bool>,
    max_pixels: u64,
) -> Result<Shape, String> {
    let (size, pixels) = match api {
        ImageApi::OpenAi => {
            let size = size.unwrap_or(DEFAULT_SIZE);
            (size, pixels_of(size).unwrap_or(OPENAI_AUTO_PIXELS))
        }
        ImageApi::MiniMax => {
            if size.is_some_and(|size| size != "auto") && (ratio.is_some() || tier.is_some()) {
                return Err(
                    "a `size` such as 1024x1024 cannot be sent with `aspect_ratio` or `resolution`: MiniMax takes either a size, or `auto` with a ratio and a resolution"
                        .into(),
                );
            }
            let size = match (size, ratio, tier) {
                (Some(size), ..) => size,
                (None, None, None) => DEFAULT_SIZE,
                (None, ..) => "auto",
            };
            if rewrite == Some(false)
                && size == "auto"
                && !ratio.is_some_and(|ratio| ratio != "auto")
            {
                return Err(
                    "`prompt_rewrite = false` needs a size such as 1024x1024 or an `aspect_ratio` such as 16:9"
                        .into(),
                );
            }
            let pixels = match (pixels_of(size), tier) {
                (Some(pixels), _) => pixels,
                (None, Some(tier)) => tier_pixels(tier),
                (None, None) => MINIMAX_AUTO_PIXELS,
            };
            (size, pixels)
        }
    };
    if pixels > max_pixels {
        let what = match (pixels_of(size), tier) {
            (Some(_), _) => format!("size {size}"),
            (None, Some(tier)) => format!("resolution {tier}"),
            (None, None) => "size auto".to_owned(),
        };
        return Err(format!(
            "{what} counts as {pixels} pixels and the limit `max_pixels` is {max_pixels}. Ask for less, or raise `max_pixels` in the image section"
        ));
    }
    Ok(Shape {
        size: size.to_owned(),
        aspect_ratio: ratio.map(str::to_owned),
        resolution: tier.map(str::to_owned),
    })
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
        let api = cfg.api;
        for (option, set) in [
            ("aspect_ratio", cfg.aspect_ratio.is_some()),
            ("resolution", cfg.resolution.is_some()),
            ("output_format", cfg.output_format.is_some()),
            ("output_compression", cfg.output_compression.is_some()),
            ("prompt_rewrite", cfg.prompt_rewrite.is_some()),
            ("seed", cfg.seed.is_some()),
        ] {
            if set {
                check_supported(MediaKind::Image, api.name(), option)?;
            }
        }
        let size = cfg
            .size
            .as_deref()
            .map(str::trim)
            .filter(|size| !size.is_empty());
        if size.is_some_and(|size| !valid_size(size)) {
            return Err("`size` must look like 1024x1024 or be `auto`".into());
        }
        if cfg
            .aspect_ratio
            .as_deref()
            .is_some_and(|ratio| !valid_ratio(ratio))
        {
            return Err(
                "`aspect_ratio` must be `auto` or look like 16:9 (1 to 300 each, between 1:3 and 3:1)"
                    .into(),
            );
        }
        if cfg
            .resolution
            .as_deref()
            .is_some_and(|tier| !TIERS.contains(&tier))
        {
            return Err("`resolution` must be 1K, 2K or 4K".into());
        }
        if cfg
            .output_format
            .as_deref()
            .is_some_and(|format| !FORMATS.contains(&format))
        {
            return Err("`output_format` must be png, jpeg or webp".into());
        }
        if let Some(quality) = cfg.output_compression {
            if quality > 100 {
                return Err("`output_compression` must be 0 to 100".into());
            }
            // Both services ignore it for png. MiniMax writes jpeg when no format is set.
            let lossy = match cfg.output_format.as_deref() {
                Some(format) => format != "png",
                None => api == ImageApi::MiniMax,
            };
            if !lossy {
                return Err("`output_compression` applies to jpeg and webp: set `output_format` to one of them".into());
            }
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
        if cfg.max_pixels == 0 {
            return Err("`max_pixels` must be at least 1".into());
        }
        shape(
            api,
            size,
            cfg.aspect_ratio.as_deref(),
            cfg.resolution.as_deref(),
            cfg.prompt_rewrite,
            cfg.max_pixels,
        )?;
        check_extra(MediaKind::Image, api.name(), &cfg.extra)?;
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
        let backend = Images {
            http: Http::new(connection, timeout_secs(api, cfg.timeout_secs)),
            api,
            model: cfg.model.clone(),
            response_format: cfg.response_format.clone(),
            output_format: cfg.output_format.clone(),
            output_compression: cfg.output_compression,
            prompt_rewrite: cfg.prompt_rewrite,
            extra: cfg.extra.clone(),
            max_bytes,
        };
        Ok(Self {
            backend: Arc::new(backend),
            api,
            model: cfg.model.clone(),
            size: size.map(str::to_owned),
            aspect_ratio: cfg.aspect_ratio.clone(),
            resolution: cfg.resolution.clone(),
            output_format: cfg.output_format.clone(),
            output_compression: cfg.output_compression,
            prompt_rewrite: cfg.prompt_rewrite,
            max_pixels: cfg.max_pixels,
            extra: cfg.extra.clone(),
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

    /// The size, ratio and tier of a call: its own values, else the section's.
    fn resolve(
        &self,
        size: Option<&str>,
        ratio: Option<&str>,
        tier: Option<&str>,
    ) -> Result<Shape, String> {
        if size.is_some_and(|size| !valid_size(size)) {
            return Err("`size` must look like 1024x1024 or be `auto`".into());
        }
        for (option, given) in [("aspect_ratio", ratio), ("resolution", tier)] {
            if given.is_some() {
                check_supported(MediaKind::Image, self.api.name(), option)?;
            }
        }
        if ratio.is_some_and(|ratio| !valid_ratio(ratio)) {
            return Err("`aspect_ratio` must be `auto` or look like 16:9".into());
        }
        if tier.is_some_and(|tier| !TIERS.contains(&tier)) {
            return Err("`resolution` must be 1K, 2K or 4K".into());
        }
        shape(
            self.api,
            size.or(self.size.as_deref()),
            ratio.or(self.aspect_ratio.as_deref()),
            tier.or(self.resolution.as_deref()),
            self.prompt_rewrite,
            self.max_pixels,
        )
    }

    /// The default size as the schema tells the model.
    fn default_size_text(&self) -> String {
        match (&self.size, self.api) {
            (Some(size), _) => size.clone(),
            (None, ImageApi::MiniMax)
                if self.aspect_ratio.is_some() || self.resolution.is_some() =>
            {
                "auto".into()
            }
            (None, _) => DEFAULT_SIZE.into(),
        }
    }

    /// The `options:` line of the approval card.
    fn option_parts(&self, args: &ToolArgs) -> Vec<String> {
        let given = |name: &str| match args.named(name) {
            Some(Value::Str(text)) => Some(http::clean(text, 40, None)),
            _ => None,
        };
        let mut parts = Vec::new();
        if let Some(ratio) = given("aspect_ratio").or_else(|| self.aspect_ratio.clone()) {
            parts.push(format!("ratio {ratio}"));
        }
        if let Some(tier) = given("resolution").or_else(|| self.resolution.clone()) {
            parts.push(format!("resolution {tier}"));
        }
        match (&self.output_format, self.output_compression) {
            (Some(format), Some(quality)) => parts.push(format!("{format} q{quality}")),
            (Some(format), None) => parts.push(format.clone()),
            (None, Some(quality)) => parts.push(format!("q{quality}")),
            (None, None) => {}
        }
        if let Some(rewrite) = self.prompt_rewrite {
            parts.push(format!("rewrite {}", if rewrite { "on" } else { "off" }));
        }
        if let Some(Value::Int(seed)) = args.named("seed") {
            parts.push(format!("seed {seed}"));
        }
        if !self.extra.is_empty() {
            parts.push(extra_text(&self.extra));
        }
        parts
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    prompt: String,
    n: Option<u32>,
    size: Option<String>,
    aspect_ratio: Option<String>,
    resolution: Option<String>,
    seed: Option<u64>,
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
        let mut properties = serde_json::json!({
            "prompt": {"type": "string", "description": "What to draw."},
            "n": {"type": "integer", "minimum": 1, "maximum": self.max_per_call, "description": "Number of images. Default 1."},
            "size": {"type": "string", "description": format!("Width x height such as 1024x1024, or auto. Default {}.", self.default_size_text())},
            "show": {"type": "boolean", "description": "Also attach the images to your next model call. Default false."}
        });
        // Only what the service type takes is offered to the model.
        let offered = |option: &str| {
            options::vendor_field(MediaKind::Image, self.api.name(), option).is_some()
        };
        if offered("aspect_ratio") {
            properties["aspect_ratio"] = serde_json::json!({
                "type": "string",
                "description": "Shape such as 16:9, or auto. Only with size auto (leave size out)."
            });
        }
        if offered("resolution") {
            properties["resolution"] = serde_json::json!({
                "type": "string",
                "enum": TIERS,
                "description": "Pixel budget: 1K is about 1024x1024, 2K about 2048x2048, 4K about 4096x4096. Only with size auto (leave size out)."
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
            let text = |name: &str| match args.named(name) {
                Some(Value::Str(value)) => Some(value.clone()),
                _ => None,
            };
            let count = match args.named("n") {
                Some(Value::Int(n)) if *n >= 1 => *n,
                _ => 1,
            };
            // The size that would be sent. A call that would be refused shows what was asked.
            let size = self
                .resolve(
                    text("size").as_deref(),
                    text("aspect_ratio").as_deref(),
                    text("resolution").as_deref(),
                )
                .map(|shape| shape.size)
                .unwrap_or_else(|_| text("size").unwrap_or_else(|| self.default_size_text()));
            let options = options::options_line(&self.option_parts(args))
                .map(|line| format!("{line} · "))
                .unwrap_or_default();
            Some(format!(
                "{count} image(s) · {} · {} · {} · {options}{}",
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
            if args.seed.is_some() {
                check_supported(MediaKind::Image, self.api.name(), "seed")
                    .map_err(|reason| failed(NAME, reason))?;
            }
            let shape = self
                .resolve(
                    args.size.as_deref(),
                    args.aspect_ratio.as_deref(),
                    args.resolution.as_deref(),
                )
                .map_err(|reason| failed(NAME, reason))?;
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
                size: Some(shape.size),
                aspect_ratio: shape.aspect_ratio,
                resolution: shape.resolution,
                stage_dir: dir.clone(),
                ..Default::default()
            };
            let (outcome, reservation) =
                super::submit(NAME, &*self.backend, &request, &ctx.cancel, reservation).await?;
            let Outcome::Done(items) = outcome else {
                return Err(failed(NAME, "the service did not return the images"));
            };
            let mut files = Vec::new();
            let mut revised = Vec::new();
            for mut item in items {
                revised.extend(item.revised_prompt.take());
                let dir = dir.clone();
                let stored = tokio::task::spawn_blocking(move || store(&dir, item))
                    .await
                    .map_err(|error| failed(NAME, error))?
                    .map_err(|reason| failed(NAME, reason))?;
                files.push(stored);
            }
            reservation.commit(files.len() as u64);
            let entries: Vec<_> = files.iter().map(file_entry).collect();
            let mut result = serde_json::json!({
                "kind": "image",
                "model": self.model,
                "files": entries,
                "shown_to_model": args.show,
                "note": if args.show {
                    "Saved. The images are attached to your next model call."
                } else {
                    "Saved. You have not seen the images. Call image.read with a path to look at one."
                },
            });
            if !revised.is_empty() {
                result["revised_prompts"] = revised.into();
            }
            Ok(Value::from_json(result))
        })
    }
}

struct Images {
    http: Http,
    api: ImageApi,
    model: String,
    response_format: Option<String>,
    output_format: Option<String>,
    output_compression: Option<u32>,
    prompt_rewrite: Option<bool>,
    extra: BTreeMap<String, serde_json::Value>,
    max_bytes: usize,
}

impl Images {
    /// The request body for `count` images. An option that is not set is not in it.
    fn body(&self, request: &MediaRequest, count: u32) -> Result<serde_json::Value, String> {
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
        let api = self.api.name();
        let mut put = |option: &str, value: serde_json::Value| {
            if let Some(path) = options::vendor_field(MediaKind::Image, api, option) {
                options::set_option(&mut body, path, value);
            }
        };
        if let Some(ratio) = &request.aspect_ratio {
            put("aspect_ratio", ratio.clone().into());
        }
        if let Some(tier) = &request.resolution {
            put("resolution", tier.clone().into());
        }
        if let Some(format) = &self.output_format {
            put("output_format", format.clone().into());
        }
        if let Some(quality) = self.output_compression {
            put("output_compression", quality.into());
        }
        if let Some(rewrite) = self.prompt_rewrite {
            // MiniMax names the switch the other way round.
            put("prompt_rewrite", (!rewrite).into());
        }
        apply_extra(&mut body, &self.extra)?;
        Ok(body)
    }

    /// One request for `count` images.
    async fn generate(
        &self,
        request: &MediaRequest,
        count: u32,
    ) -> Result<Vec<Generated>, Failure> {
        // Nothing is sent when the body cannot be made, so the amount is given back.
        let body = self.body(request, count).map_err(|reason| Failure {
            reason,
            refund: true,
        })?;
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
        // MiniMax can refuse with HTTP 200 and a non-zero `base_resp.status_code`, as its speech
        // endpoint does. The service said no, so no image was made and the amount is given back.
        if self.api == ImageApi::MiniMax
            && let Some(code) = json
                .pointer("/base_resp/status_code")
                .and_then(serde_json::Value::as_i64)
                .filter(|code| *code != 0)
        {
            let message = json
                .pointer("/base_resp/status_msg")
                .and_then(serde_json::Value::as_str)
                .map(|message| http::clean(message, 300, self.http.key()))
                .unwrap_or_default();
            return Err(Failure {
                reason: if message.is_empty() {
                    format!("the service refused the request (code {code})")
                } else {
                    format!("the service refused the request (code {code}): {message}")
                },
                refund: true,
            });
        }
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
            // The prompt the service drew from, when it rewrote the one it was given.
            let revised_prompt = item
                .get("revised_prompt")
                .and_then(|text| text.as_str())
                .map(|text| http::clean(text, 1000, self.http.key()))
                .filter(|text| !text.is_empty());
            out.push(Generated {
                payload: Payload::Bytes(bytes),
                mime: mime.into(),
                ext,
                revised_prompt,
            });
        }
        Ok(out)
    }
}

impl MediaBackend for Images {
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

#[cfg(test)]
mod option_tests {
    use super::super::test_support::*;
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR....";

    fn config(base: &str, extra: &str) -> ImageConfig {
        toml::from_str(&format!(
            "base_url = \"{base}\"\napi_key = \"{KEY}\"\nmodel = \"img-1\"\n{extra}"
        ))
        .unwrap()
    }

    fn tool(server: &MockServer, extra: &str) -> ImageGenerate {
        ImageGenerate::build(
            &config(&server.uri(), extra),
            &[],
            &|_| None,
            Arc::new(Ledger::default()),
        )
        .map_err(|reason| format!("not built: {reason}"))
        .unwrap()
    }

    /// The reason a section is refused at save.
    fn refused_at_save(extra: &str) -> String {
        match ImageGenerate::build(
            &config("https://h.example/v1", extra),
            &[],
            &|_| None,
            Arc::new(Ledger::default()),
        ) {
            Ok(_) => panic!("was saved: {extra}"),
            Err(reason) => reason,
        }
    }

    fn saved(extra: &str) {
        ImageGenerate::build(
            &config("https://h.example/v1", extra),
            &[],
            &|_| None,
            Arc::new(Ledger::default()),
        )
        .map(drop)
        .unwrap_or_else(|reason| panic!("refused: {reason}: {extra}"));
    }

    async fn server() -> MockServer {
        let server = MockServer::start().await;
        let encoded = base64::engine::general_purpose::STANDARD.encode(PNG);
        Mock::given(method("POST"))
            .and(path("/images/generations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"data": [{"b64_json": encoded, "revised_prompt": "a red fox, in detail"}]}),
            ))
            .mount(&server)
            .await;
        server
    }

    fn ctx(dir: &tempfile::TempDir) -> ToolCtx {
        ToolCtx::new().with_session_dir(dir.path().to_path_buf())
    }

    fn with(fields: &[(&str, Value)]) -> ToolArgs {
        let mut all = vec![("prompt", Value::Str("a red fox".into()))];
        all.extend(fields.iter().cloned());
        named(&all)
    }

    async fn body_sent(server: &MockServer) -> serde_json::Value {
        let requests = server.received_requests().await.unwrap();
        serde_json::from_slice(&requests.last().expect("a request").body).unwrap()
    }

    /// The call is refused, nothing is sent and nothing is counted.
    async fn refused_call(tool: &ImageGenerate, server: &MockServer, args: ToolArgs) -> String {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let message = tool.call(args, &ctx).await.unwrap_err().to_string();
        assert!(server.received_requests().await.unwrap().is_empty());
        let counted = media_dir(&ctx, "")
            .ok()
            .and_then(|dir| tool.ledger.used(&dir, Meter::Images));
        assert_eq!(counted.unwrap_or(0), 0, "{message}");
        message
    }

    #[tokio::test]
    async fn a_minimax_refusal_with_http_200_is_an_error_and_the_amount_is_given_back() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "base_resp": {"status_code": 1004, "status_msg": format!("limit for {KEY}")}
            })))
            .expect(2)
            .mount(&server)
            .await;
        for (extra, shown) in [
            ("api = \"minimax\"\n", true),
            // Another service type has no `base_resp`: the answer is read as it always was.
            ("", false),
        ] {
            let tool = tool(&server, extra);
            let dir = tempfile::tempdir().unwrap();
            let ctx = ctx(&dir);
            let message = tool.call(with(&[]), &ctx).await.unwrap_err().to_string();
            assert!(!message.contains(KEY), "{message}");
            assert_eq!(
                message.contains("refused the request (code 1004): limit for [redacted]"),
                shown,
                "{message}"
            );
            let counted = tool
                .ledger
                .used(&media_dir(&ctx, "").unwrap(), Meter::Images);
            // MiniMax said no, so nothing is counted. Otherwise the answer had no images.
            assert_eq!(counted.unwrap_or(0), u64::from(!shown), "{message}");
        }
    }

    #[test]
    fn an_old_section_with_a_large_size_needs_max_pixels_raised() {
        for size in ["4096x4096", "3840x2160"] {
            let old = format!("size = \"{size}\"\n");
            let reason = refused_at_save(&old);
            assert!(reason.contains("max_pixels"), "{size}: {reason}");
            let raised = config(
                "https://h.example/v1",
                &format!("{old}max_pixels = 16777216\n"),
            );
            ImageGenerate::build(&raised, &[], &|_| None, Arc::new(Ledger::default()))
                .map_err(|reason| format!("not built: {reason}"))
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_minimax_answer_with_status_zero_is_read_as_before() {
        let server = MockServer::start().await;
        let encoded = base64::engine::general_purpose::STANDARD.encode(PNG);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"b64_json": encoded}],
                "base_resp": {"status_code": 0, "status_msg": "success"}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        tool(&server, "api = \"minimax\"\n")
            .call(with(&[]), &ctx(&dir))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_option_that_is_not_set_is_not_sent() {
        for extra in ["", "api = \"minimax\"\n"] {
            let server = server().await;
            let dir = tempfile::tempdir().unwrap();
            tool(&server, extra)
                .call(with(&[]), &ctx(&dir))
                .await
                .unwrap();
            let body = body_sent(&server).await;
            let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["model", "n", "prompt", "size"], "{extra}");
            assert_eq!(body["size"], "1024x1024");
        }
    }

    #[tokio::test]
    async fn openai_sends_the_file_type_and_the_quality_when_they_are_set() {
        let server = server().await;
        let dir = tempfile::tempdir().unwrap();
        tool(
            &server,
            "output_format = \"webp\"\noutput_compression = 80\n",
        )
        .call(with(&[]), &ctx(&dir))
        .await
        .unwrap();
        let body = body_sent(&server).await;
        assert_eq!(body["output_format"], "webp");
        assert_eq!(body["output_compression"], 80);
        assert_eq!(body["size"], "1024x1024");
        assert!(body.get("aspect_ratio").is_none() && body.get("area").is_none());
    }

    #[tokio::test]
    async fn minimax_gets_its_own_names_and_the_switch_the_other_way_round() {
        for (rewrite, disable) in [(false, true), (true, false)] {
            let server = server().await;
            let dir = tempfile::tempdir().unwrap();
            tool(
                &server,
                &format!(
                    "api = \"minimax\"\naspect_ratio = \"16:9\"\nresolution = \"2K\"\noutput_format = \"jpeg\"\noutput_compression = 100\nprompt_rewrite = {rewrite}\n"
                ),
            )
            .call(with(&[]), &ctx(&dir))
            .await
            .unwrap();
            let body = body_sent(&server).await;
            assert_eq!(body["size"], "auto");
            assert_eq!(body["aspect_ratio"], "16:9");
            assert_eq!(body["area"], "2K");
            assert_eq!(body["output_format"], "jpeg");
            assert_eq!(body["output_compression"], 100);
            assert_eq!(body["disable_prompt_enhanced"], disable);
            assert!(body.get("resolution").is_none() && body.get("prompt_rewrite").is_none());
        }
    }

    #[tokio::test]
    async fn a_size_with_pixels_goes_without_ratio_or_area_and_a_ratio_alone_makes_it_auto() {
        let server = server().await;
        let dir = tempfile::tempdir().unwrap();
        let sized = tool(&server, "api = \"minimax\"\nsize = \"2048x2048\"\n");
        sized.call(with(&[]), &ctx(&dir)).await.unwrap();
        let body = body_sent(&server).await;
        assert_eq!(body["size"], "2048x2048");
        assert!(body.get("aspect_ratio").is_none() && body.get("area").is_none());
        let by_tier = tool(&server, "api = \"minimax\"\nresolution = \"1K\"\n");
        by_tier.call(with(&[]), &ctx(&dir)).await.unwrap();
        let body = body_sent(&server).await;
        assert_eq!(body["size"], "auto");
        assert_eq!(body["area"], "1K");
        assert!(body.get("aspect_ratio").is_none());
        // The model's own ratio makes an unset size auto too.
        let plain = tool(&server, "api = \"minimax\"\nresolution = \"1K\"\n");
        plain
            .call(
                with(&[("aspect_ratio", Value::Str("3:4".into()))]),
                &ctx(&dir),
            )
            .await
            .unwrap();
        let body = body_sent(&server).await;
        assert_eq!(
            (body["size"].as_str(), body["aspect_ratio"].as_str()),
            (Some("auto"), Some("3:4"))
        );
    }

    #[test]
    fn a_size_with_pixels_cannot_be_saved_with_a_ratio_or_a_resolution() {
        for extra in [
            "api = \"minimax\"\nsize = \"1024x1024\"\naspect_ratio = \"1:1\"\n",
            "api = \"minimax\"\nsize = \"1024x1024\"\nresolution = \"1K\"\n",
        ] {
            let reason = refused_at_save(extra);
            assert!(reason.contains("cannot be sent with"), "{reason}");
        }
        saved("api = \"minimax\"\nsize = \"auto\"\naspect_ratio = \"1:1\"\nresolution = \"1K\"\n");
    }

    #[tokio::test]
    async fn a_call_that_mixes_a_size_with_a_ratio_is_refused_before_anything_is_sent() {
        let server = server().await;
        let ratio = tool(
            &server,
            "api = \"minimax\"\naspect_ratio = \"16:9\"\nresolution = \"2K\"\n",
        );
        let message = refused_call(
            &ratio,
            &server,
            with(&[("size", Value::Str("1024x1024".into()))]),
        )
        .await;
        assert!(message.contains("cannot be sent with"), "{message}");
        let sized = tool(&server, "api = \"minimax\"\nsize = \"1024x1024\"\n");
        let message = refused_call(
            &sized,
            &server,
            with(&[("resolution", Value::Str("1K".into()))]),
        )
        .await;
        assert!(message.contains("cannot be sent with"), "{message}");
    }

    #[test]
    fn an_option_the_service_type_lacks_cannot_be_saved_and_the_message_names_who_has_it() {
        for extra in [
            "aspect_ratio = \"16:9\"\n",
            "resolution = \"2K\"\n",
            "prompt_rewrite = false\n",
        ] {
            let reason = refused_at_save(extra);
            assert!(
                reason.contains("api = \"openai\"")
                    && reason.contains("supported by api = \"minimax\""),
                "{extra}: {reason}"
            );
        }
        for extra in ["seed = 7\n", "api = \"minimax\"\nseed = 7\n"] {
            let reason = refused_at_save(extra);
            assert!(
                reason.contains("no image service type supports it yet"),
                "{reason}"
            );
        }
    }

    #[tokio::test]
    async fn a_call_with_an_option_the_service_type_lacks_is_refused_before_anything_is_sent() {
        let server = server().await;
        let openai = tool(&server, "");
        for (name, value) in [
            ("aspect_ratio", Value::Str("16:9".into())),
            ("resolution", Value::Str("2K".into())),
            ("seed", Value::Int(7)),
        ] {
            let message = refused_call(&openai, &server, with(&[(name, value)])).await;
            assert!(
                message.contains("is not supported by api = \"openai\""),
                "{message}"
            );
        }
        let minimax = tool(&server, "api = \"minimax\"\n");
        let message = refused_call(&minimax, &server, with(&[("seed", Value::Int(7))])).await;
        assert!(message.contains("no image service type"), "{message}");
        // A value the service would not take is refused here, with the reason.
        for (name, bad) in [
            ("aspect_ratio", "4:1"),
            ("aspect_ratio", "wide"),
            ("aspect_ratio", "0:1"),
            ("resolution", "8K"),
            ("resolution", "2k"),
        ] {
            let message =
                refused_call(&minimax, &server, with(&[(name, Value::Str(bad.into()))])).await;
            assert!(message.contains(name), "{bad}: {message}");
        }
    }

    #[test]
    fn the_ratio_and_the_size_have_the_shapes_the_services_document() {
        for ok in ["auto", "16:9", "1:3", "3:1", "300:100", "1:1", "21:9"] {
            assert!(valid_ratio(ok), "{ok}");
        }
        for bad in [
            "", "16", "16:", ":9", "1:4", "4:1", "0:1", "01:1", "301:1", "a:b", "16:9:1", "16.0:9",
            "-1:1", " 1:1",
        ] {
            assert!(!valid_ratio(bad), "{bad}");
        }
        assert_eq!(pixels_of("2048x2048"), Some(4_194_304));
        assert_eq!(pixels_of("auto"), None);
        assert!(
            valid_size("auto")
                && valid_size("64x64")
                && !valid_size("1x1")
                && !valid_size("100000x1")
        );
    }

    #[test]
    fn a_compression_quality_needs_a_lossy_file_type() {
        refused_at_save("output_compression = 90\n");
        refused_at_save("output_compression = 90\noutput_format = \"png\"\n");
        saved("output_compression = 90\noutput_format = \"jpeg\"\n");
        saved("output_compression = 0\noutput_format = \"webp\"\n");
        // MiniMax writes jpeg when no type is set.
        saved("api = \"minimax\"\noutput_compression = 90\n");
        refused_at_save("api = \"minimax\"\noutput_compression = 90\noutput_format = \"png\"\n");
        let reason = refused_at_save("output_compression = 101\noutput_format = \"jpeg\"\n");
        assert!(reason.contains("0 to 100"), "{reason}");
        saved("output_compression = 100\noutput_format = \"jpeg\"\n");
        assert!(refused_at_save("output_format = \"gif\"\n").contains("png, jpeg or webp"));
        assert!(
            refused_at_save("api = \"minimax\"\nresolution = \"8K\"\n").contains("1K, 2K or 4K")
        );
        assert!(
            refused_at_save("api = \"minimax\"\naspect_ratio = \"9:1\"\n").contains("aspect_ratio")
        );
    }

    #[test]
    fn the_pixel_limit_counts_auto_and_the_tiers_and_is_kept_to_the_pixel() {
        // 2048x2048 is the default limit exactly.
        saved("size = \"2048x2048\"\n");
        let reason = refused_at_save("size = \"2049x2048\"\n");
        assert!(
            reason.contains("max_pixels") && reason.contains("4194304"),
            "{reason}"
        );
        saved("size = \"2049x2048\"\nmax_pixels = 4196352\n");
        refused_at_save("size = \"2049x2048\"\nmax_pixels = 4196351\n");
        // OpenAI auto is the largest listed size and fits the default.
        saved("size = \"auto\"\n");
        // MiniMax auto without a resolution is 4K.
        let reason = refused_at_save("api = \"minimax\"\nsize = \"auto\"\n");
        assert!(reason.contains("16777216"), "{reason}");
        let reason = refused_at_save("api = \"minimax\"\naspect_ratio = \"16:9\"\n");
        assert!(reason.contains("size auto"), "{reason}");
        saved("api = \"minimax\"\naspect_ratio = \"16:9\"\nresolution = \"2K\"\n");
        saved("api = \"minimax\"\nresolution = \"1K\"\n");
        let reason = refused_at_save("api = \"minimax\"\nresolution = \"4K\"\n");
        assert!(reason.contains("resolution 4K"), "{reason}");
        saved("api = \"minimax\"\nresolution = \"4K\"\nmax_pixels = 16777216\n");
        assert!(refused_at_save("max_pixels = 0\n").contains("at least 1"));
    }

    #[test]
    fn each_tier_and_each_auto_counts_as_its_exact_number_of_pixels() {
        for (extra, pixels) in [
            ("api = \"minimax\"\nresolution = \"1K\"\n", 1_048_576_u64),
            ("api = \"minimax\"\nresolution = \"2K\"\n", 4_194_304),
            ("api = \"minimax\"\nresolution = \"4K\"\n", 16_777_216),
            ("api = \"minimax\"\nsize = \"auto\"\n", 16_777_216),
            ("size = \"auto\"\n", 1_572_864),
        ] {
            saved(&format!("{extra}max_pixels = {pixels}\n"));
            let reason = refused_at_save(&format!("{extra}max_pixels = {}\n", pixels - 1));
            assert!(
                reason.contains(&format!("counts as {pixels} pixels")),
                "{extra}: {reason}"
            );
        }
    }

    #[tokio::test]
    async fn a_call_over_the_pixel_limit_is_refused_before_anything_is_sent() {
        let server = server().await;
        let openai = tool(&server, "");
        let message = refused_call(
            &openai,
            &server,
            with(&[("size", Value::Str("4096x4096".into()))]),
        )
        .await;
        assert!(message.contains("max_pixels"), "{message}");
        let minimax = tool(&server, "api = \"minimax\"\n");
        let message = refused_call(
            &minimax,
            &server,
            with(&[("resolution", Value::Str("4K".into()))]),
        )
        .await;
        assert!(message.contains("resolution 4K"), "{message}");
        let message = refused_call(
            &minimax,
            &server,
            with(&[("size", Value::Str("auto".into()))]),
        )
        .await;
        assert!(message.contains("size auto"), "{message}");
        // The owner can raise the limit.
        let wide = tool(&server, "api = \"minimax\"\nmax_pixels = 16777216\n");
        let dir = tempfile::tempdir().unwrap();
        wide.call(with(&[("size", Value::Str("auto".into()))]), &ctx(&dir))
            .await
            .unwrap();
        assert_eq!(body_sent(&server).await["size"], "auto");
    }

    #[test]
    fn prompt_rewrite_off_needs_a_size_with_pixels_or_a_ratio_for_minimax() {
        let reason =
            refused_at_save("api = \"minimax\"\nresolution = \"2K\"\nprompt_rewrite = false\n");
        assert!(reason.contains("prompt_rewrite = false"), "{reason}");
        let reason = refused_at_save(
            "api = \"minimax\"\nresolution = \"2K\"\naspect_ratio = \"auto\"\nprompt_rewrite = false\n",
        );
        assert!(reason.contains("prompt_rewrite = false"), "{reason}");
        saved(
            "api = \"minimax\"\nresolution = \"2K\"\naspect_ratio = \"1:1\"\nprompt_rewrite = false\n",
        );
        saved("api = \"minimax\"\nprompt_rewrite = false\n");
        saved("api = \"minimax\"\nresolution = \"2K\"\nprompt_rewrite = true\n");
    }

    #[test]
    fn the_timeout_depends_on_the_service_type_unless_it_is_set() {
        assert_eq!(timeout_secs(ImageApi::OpenAi, None), 120);
        assert_eq!(timeout_secs(ImageApi::MiniMax, None), 600);
        assert_eq!(timeout_secs(ImageApi::OpenAi, Some(7)), 7);
        assert_eq!(timeout_secs(ImageApi::MiniMax, Some(7)), 7);
    }

    #[tokio::test]
    async fn the_timeout_of_the_request_is_the_one_of_the_service_type() {
        let server = MockServer::start().await;
        for (extra, secs) in [
            ("", 120),
            ("api = \"minimax\"\n", 600),
            ("api = \"minimax\"\ntimeout_secs = 30\n", 30),
        ] {
            assert_eq!(
                tool(&server, extra).backend.http.timeout().as_secs(),
                secs,
                "{extra}"
            );
        }
    }

    #[tokio::test]
    async fn the_prompt_the_service_used_comes_back_in_the_result_and_only_when_there_is_one() {
        let server = server().await;
        let dir = tempfile::tempdir().unwrap();
        let result = tool(&server, "api = \"minimax\"\n")
            .call(with(&[]), &ctx(&dir))
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert_eq!(
            result["revised_prompts"],
            serde_json::json!(["a red fox, in detail"])
        );
        let plain = MockServer::start().await;
        let encoded = base64::engine::general_purpose::STANDARD.encode(PNG);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"b64_json": encoded, "revised_prompt": format!("a\nfox {KEY}\u{202e}")}, {"b64_json": encoded}]
            })))
            .mount(&plain)
            .await;
        let result = tool(&plain, "")
            .call(with(&[("n", Value::Int(2))]), &ctx(&dir))
            .await
            .unwrap()
            .to_json()
            .unwrap();
        // One of the two had a revised prompt, with the line break, the key and the direction mark gone.
        assert_eq!(
            result["revised_prompts"],
            serde_json::json!(["a fox [redacted]"])
        );
        let none = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"b64_json": encoded}]})),
            )
            .mount(&none)
            .await;
        let result = tool(&none, "")
            .call(with(&[]), &ctx(&dir))
            .await
            .unwrap()
            .to_json()
            .unwrap();
        assert!(result.get("revised_prompts").is_none());
    }

    #[tokio::test]
    async fn the_approval_card_has_one_options_line_with_what_is_set() {
        let server = MockServer::start().await;
        let ctx = ToolCtx::new();
        let plain = tool(&server, "");
        let card = plain.preview_call(&with(&[]), &ctx).await.unwrap();
        assert!(!card.contains("options:"), "{card}");
        let rich = tool(
            &server,
            "api = \"minimax\"\naspect_ratio = \"16:9\"\nresolution = \"2K\"\noutput_format = \"jpeg\"\noutput_compression = 100\nprompt_rewrite = false\n[extra]\nsteps = 30\n",
        );
        let card = rich.preview_call(&with(&[]), &ctx).await.unwrap();
        assert!(
            card.contains(" · options: ratio 16:9, resolution 2K, jpeg q100, rewrite off, extra 1 key: steps=30 · a red fox"),
            "{card}"
        );
        assert!(card.contains("· auto ·"), "{card}");
        assert!(!card.contains('\n') && card.chars().count() < 460, "{card}");
        // The model's own values show instead of the section's, cut and clean.
        let card = rich
            .preview_call(
                &with(&[(
                    "aspect_ratio",
                    Value::Str(format!("3:4\n{}", "9".repeat(100))),
                )]),
                &ctx,
            )
            .await
            .unwrap();
        assert!(card.contains("ratio 3:4 99"), "{card}");
        assert!(!card.contains(&"9".repeat(60)), "{card}");
        let seeded = plain
            .preview_call(&with(&[("seed", Value::Int(7))]), &ctx)
            .await
            .unwrap();
        assert!(seeded.contains("options: seed 7"), "{seeded}");
    }

    #[tokio::test]
    async fn the_extra_table_is_sent_and_checked_with_the_rules_of_the_table() {
        let server = server().await;
        let dir = tempfile::tempdir().unwrap();
        tool(
            &server,
            "[extra]\nquality = \"hd\"\n\"nested.field\" = 3\nflags = [true, false]\n# another service type's own option is free here\naspect_ratio = \"2:3\"\n",
        )
        .call(with(&[]), &ctx(&dir))
        .await
        .unwrap();
        let body = body_sent(&server).await;
        assert_eq!(body["quality"], "hd");
        assert_eq!(body["nested"]["field"], 3);
        assert_eq!(body["flags"], serde_json::json!([true, false]));
        assert_eq!(body["aspect_ratio"], "2:3");
        for (extra, word) in [
            ("[extra]\nmodel = \"x\"\n", "not allowed"),
            (
                "[extra]\nimage_url = \"https://x.example/a.png\"\n",
                "not allowed",
            ),
            ("[extra]\napi_key = \"x\"\n", "credential"),
            ("[extra]\nsize = \"1x1\"\n", "set by atman"),
            ("[extra]\noutput_format = \"png\"\n", "use that option"),
            ("[extra]\nnested = { a = 1 }\n", "needs a text"),
        ] {
            let reason = refused_at_save(extra);
            assert!(reason.contains(word), "{extra}: {reason}");
        }
        let reason = refused_at_save("api = \"minimax\"\n[extra]\narea = \"2K\"\n");
        assert!(
            reason.contains("set by the option `resolution`"),
            "{reason}"
        );
    }

    #[tokio::test]
    async fn the_model_is_offered_only_what_the_service_type_takes() {
        let server = MockServer::start().await;
        let openai = tool(&server, "").input_schema();
        let names: Vec<_> = openai["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert!(
            !names
                .iter()
                .any(|n| matches!(n.as_str(), "aspect_ratio" | "resolution" | "seed")),
            "{names:?}"
        );
        let minimax = tool(&server, "api = \"minimax\"\nresolution = \"2K\"\n").input_schema();
        let props = minimax["properties"].as_object().unwrap();
        assert!(props.contains_key("aspect_ratio") && props.contains_key("resolution"));
        assert!(!props.contains_key("seed"));
        assert_eq!(
            props["resolution"]["enum"],
            serde_json::json!(["1K", "2K", "4K"])
        );
        assert!(
            props["size"]["description"]
                .as_str()
                .unwrap()
                .contains("Default auto")
        );
        assert!(
            openai["properties"]["size"]["description"]
                .as_str()
                .unwrap()
                .contains("Default 1024x1024")
        );
    }
}
