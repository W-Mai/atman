//! A typed, secret-safe view of the `[media.*]` sections and validated edits of them.
//!
//! The settings pages of every client are built from [`MediaKind::fields`], so a key can only be
//! written under a name that the parser knows. A plain `api_key` is never read into a view and
//! never offered for editing; the view only says whether one is set.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table, Value};

use super::store::Ledger;
use super::{MediaConfig, audio, image, video};
use crate::model_registry::ProviderEntry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Audio,
    Video,
}

impl MediaKind {
    pub const ALL: [Self; 3] = [Self::Image, Self::Audio, Self::Video];

    /// The table name under `[media]`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }

    /// The fields a section of this kind accepts, in the order a form shows them.
    pub fn fields(self) -> Vec<FieldSpec> {
        let own: &[FieldSpec] = match self {
            Self::Image => &IMAGE,
            Self::Audio => &AUDIO,
            Self::Video => &VIDEO,
        };
        CONNECTION.iter().chain(own).copied().collect()
    }
}

/// One value of a setting. The numbers are three kinds so that a page can tell a count (`Number`)
/// from a signed step (`Int`, such as a pitch) and a fraction (`Float`, such as a speed). A
/// `Map` field travels as a `List` of `key=value` lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MediaValue {
    Number(u64),
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    List(Vec<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    Text,
    Number,
    /// A signed whole number.
    Int,
    /// A number with a fraction.
    Float,
    /// On or off. Empty means the service decides.
    Bool,
    List,
    /// `key=value` lines. Each value is a TOML value (number, true or false, text in quotes, a
    /// list in brackets) or bare text. Stored as a TOML table.
    Map,
    /// `Name=value` lines. Every value is text. Stored as a TOML table.
    TextMap,
    Choice(&'static [&'static str]),
}

#[derive(Clone, Copy, Debug)]
pub struct FieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    pub field: FieldType,
    pub required: bool,
    /// What the tool uses when the key is absent.
    pub default: Option<&'static str>,
    /// The smallest and largest value of a number field. Pages check it before they send.
    pub range: Option<(f64, f64)>,
    pub help: &'static str,
}

const fn text(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    default: Option<&'static str>,
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        group,
        field: FieldType::Text,
        required: false,
        default,
        range: None,
        help,
    }
}

const fn number(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    default: &'static str,
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        group,
        field: FieldType::Number,
        required: false,
        default: Some(default),
        range: None,
        help,
    }
}

const fn list(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    default: Option<&'static str>,
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        group,
        field: FieldType::List,
        required: false,
        default,
        range: None,
        help,
    }
}

const MODEL: FieldSpec = FieldSpec {
    key: "model",
    label: "Model",
    group: "Model",
    field: FieldType::Text,
    required: true,
    default: None,
    range: None,
    help: "The model name the service expects.",
};

const CONNECTION: [FieldSpec; 3] = [
    text(
        "provider",
        "Provider",
        "Connection",
        None,
        "Name of a configured OpenAI-compatible provider whose key and base URL are reused. An own base URL or key wins.",
    ),
    text(
        "base_url",
        "Base URL",
        "Connection",
        None,
        "https only. Plain http is accepted for this computer (localhost or 127.0.0.1).",
    ),
    text(
        "api_key_env",
        "API key variable",
        "Connection",
        None,
        "The NAME of the environment variable that holds the key, not the key itself. A-Z, 0-9 and _ only.",
    ),
];

const fn flag(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        group,
        field: FieldType::Bool,
        required: false,
        default: None,
        range: None,
        help,
    }
}

const fn pairs(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    field: FieldType,
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        group,
        field,
        required: false,
        default: None,
        range: None,
        help,
    }
}

const fn choice(
    key: &'static str,
    label: &'static str,
    group: &'static str,
    choices: &'static [&'static str],
    help: &'static str,
) -> FieldSpec {
    FieldSpec {
        key,
        label,
        group,
        field: FieldType::Choice(choices),
        required: false,
        default: None,
        range: None,
        help,
    }
}

const IMAGE: [FieldSpec; 15] = [
    FieldSpec {
        key: "api",
        label: "Service type",
        group: "Connection",
        field: FieldType::Choice(&["openai", "minimax"]),
        required: false,
        default: Some("openai"),
        range: None,
        help: "openai sends the OpenAI body. minimax sends the MiniMax body, which has aspect_ratio, area and prompt enhancement, and waits up to 600 seconds for an image.",
    },
    MODEL,
    text(
        "size",
        "Size",
        "Defaults",
        Some("1024x1024"),
        "WxH such as 1024x1024, or auto. With minimax, a ratio or a resolution below makes it auto when this is empty, and WxH cannot be combined with them.",
    ),
    text(
        "aspect_ratio",
        "Aspect ratio",
        "Defaults",
        None,
        "X:Y such as 16:9 (1:3 to 3:1), or auto. minimax only. Needs size auto or empty. The model may pass its own.",
    ),
    choice(
        "resolution",
        "Resolution",
        "Defaults",
        &["1K", "2K", "4K"],
        "A pixel budget for size auto: 1K is about 1024x1024, 2K about 2048x2048, 4K about 4096x4096. minimax only. A larger image costs more, about four times for each step. The model may pass its own.",
    ),
    choice(
        "output_format",
        "File type",
        "Quality",
        &["png", "jpeg", "webp"],
        "Empty: the service decides (MiniMax jpeg, OpenAI png). png is lossless and the file is larger.",
    ),
    FieldSpec {
        default: None,
        range: Some((0.0, 100.0)),
        ..number(
            "output_compression",
            "Compression quality",
            "Quality",
            "",
            "0 to 100 for jpeg and webp. Higher is better and larger. Empty: the service decides (MiniMax 95).",
        )
    },
    flag(
        "prompt_rewrite",
        "Rewrite the prompt",
        "Quality",
        "On lets the service improve the prompt, off sends it as written. Empty: the service decides (MiniMax rewrites). minimax only. The rewritten prompt is shown in the result.",
    ),
    // `seed` is not a field of the pages: no image service type supports it yet, so a form row
    // could only end in a refusal. The config file still parses it and refuses it with a reason.
    FieldSpec {
        key: "response_format",
        label: "Response format",
        group: "Defaults",
        field: FieldType::Choice(&["b64_json", "url"]),
        required: false,
        default: None,
        range: None,
        help: "Sent only when set. Leave empty unless the service needs the field.",
    },
    number(
        "max_images_per_call",
        "Images per call",
        "Limits",
        "4",
        "At most 10.",
    ),
    number(
        "max_images_per_session",
        "Images per session",
        "Limits",
        "20",
        "Counted per Flow. A call that would pass it is refused before anything is sent.",
    ),
    number(
        "max_image_bytes",
        "Largest image (bytes)",
        "Limits",
        "20971520",
        "At most 20 MiB.",
    ),
    FieldSpec {
        range: Some((1.0, 1_000_000_000.0)),
        ..number(
            "max_pixels",
            "Most pixels per image",
            "Limits",
            "4194304",
            "Width times height. 4194304 is 2048x2048. A call that asks for more is refused before anything is sent. With minimax, size auto counts as 16777216 and resolution 1K, 2K, 4K as 1048576, 4194304, 16777216.",
        )
    },
    number(
        "timeout_secs",
        "Timeout (seconds)",
        "Limits",
        "120",
        "Time allowed for one request. 120 for openai, 600 for minimax, which waits that long. A request that times out may still be charged.",
    ),
    pairs(
        "extra",
        "Extra request fields",
        "Advanced",
        FieldType::Map,
        "key=value lines (separated by ; in the terminal page, where a ; inside a value is written \\;) for service fields that have no setting above. Values: text, a number, true or false, or a list in brackets. A key may be a path such as options.quality. Not for keys, addresses or the fields that atman sets itself. At most 32.",
    ),
];

const AUDIO: [FieldSpec; 15] = [
    FieldSpec {
        key: "api",
        label: "Service type",
        group: "Connection",
        field: FieldType::Choice(&["openai", "minimax"]),
        required: false,
        default: Some("openai"),
        range: None,
        help: "openai posts to {base URL}/audio/speech. minimax posts to {base URL}/t2a_v2 (MiniMax speech; it needs a voice id and the format mp3, wav or flac).",
    },
    MODEL,
    text(
        "voice",
        "Voice",
        "Defaults",
        None,
        "Voice name of the service. Letters, digits and _ - . : only. MiniMax needs a voice id: set it here, or the caller gives one in each call. Saving without one is allowed; a call with neither is refused before anything is sent and nothing is counted.",
    ),
    FieldSpec {
        key: "format",
        label: "Format",
        group: "Defaults",
        field: FieldType::Choice(&["mp3", "wav", "opus", "aac", "flac"]),
        required: false,
        default: Some("mp3"),
        range: None,
        help: "The audio file type.",
    },
    FieldSpec {
        field: FieldType::Float,
        default: None,
        range: Some((0.5, 2.0)),
        ..text(
            "speed",
            "Speed",
            "Defaults",
            None,
            "How fast to speak, 0.5 to 2. 1 is normal. Empty: the service decides. The model may pass its own.",
        )
    },
    FieldSpec {
        field: FieldType::Int,
        default: None,
        range: Some((-12.0, 12.0)),
        ..text(
            "pitch",
            "Pitch (semitones)",
            "Defaults",
            None,
            "-12 to 12, in whole semitones. minimax only. Empty: the voice's own. The model may pass its own.",
        )
    },
    text(
        "language",
        "Language",
        "Defaults",
        None,
        "The language of the text by the name MiniMax uses, such as English, Chinese or auto (not a tag like en-US). minimax only. The model may pass its own.",
    ),
    text(
        "style",
        "Style",
        "Defaults",
        None,
        "How to speak. minimax: one of happy, sad, angry, fearful, disgusted, surprised, calm, fluent, whisper. openai: a line of text such as calm and slow (some models ignore it). The model may pass its own.",
    ),
    FieldSpec {
        default: None,
        range: Some((8000.0, 44100.0)),
        ..number(
            "sample_rate",
            "Sample rate (Hz)",
            "Quality",
            "",
            "8000, 16000, 22050, 24000, 32000 or 44100. minimax only. Empty: 32000.",
        )
    },
    FieldSpec {
        default: None,
        range: Some((32.0, 256.0)),
        ..number(
            "bitrate",
            "Bitrate (kbit/s)",
            "Quality",
            "",
            "32, 64, 128 or 256, for the format mp3. minimax only. Empty: the service decides.",
        )
    },
    number(
        "max_chars_per_call",
        "Characters per call",
        "Limits",
        "4096",
        "At most 8000.",
    ),
    number(
        "max_chars_per_session",
        "Characters per session",
        "Limits",
        "20000",
        "Counted per Flow.",
    ),
    number(
        "max_audio_bytes",
        "Largest file (bytes)",
        "Limits",
        "16777216",
        "Larger replies are an error, never a cut file.",
    ),
    number(
        "timeout_secs",
        "Timeout (seconds)",
        "Limits",
        "120",
        "Time allowed for one request.",
    ),
    pairs(
        "extra",
        "Extra request fields",
        "Advanced",
        FieldType::Map,
        "key=value lines (separated by ; in the terminal page, where a ; inside a value is written \\;) for service fields that have no setting above, such as voice_setting.vol for MiniMax. Values: text, a number, true or false, or a list in brackets. Not for keys, addresses or the fields that atman sets itself. At most 32.",
    ),
];

const VIDEO: [FieldSpec; 25] = [
    MODEL,
    text(
        "body",
        "Request body",
        "Request",
        None,
        "A JSON object with placeholders: {model} {prompt} {duration} {aspect_ratio} {resolution} {seed} {negative_prompt} {audio} {watermark}. {prompt} and {duration} are needed. An option that is not set takes its field out. Empty: {model, prompt, seconds}.",
    ),
    pairs(
        "headers",
        "Headers",
        "Request",
        FieldType::TextMap,
        "Name=value lines (separated by ; in the terminal page, where a ; inside a value is written \\;) sent with each request besides the key, such as X-DashScope-Async=enable. Not for keys: use the API key variable. At most 16.",
    ),
    text(
        "aspect_ratio",
        "Aspect ratio",
        "Defaults",
        None,
        "X:Y such as 16:9, or adaptive. Needs {aspect_ratio} in the body. The model may pass its own.",
    ),
    text(
        "resolution",
        "Resolution",
        "Defaults",
        None,
        "The service's own word, such as 720P, 1080p or 2K. Needs {resolution} in the body.",
    ),
    flag(
        "audio",
        "Sound",
        "Defaults",
        "On or off. Empty: the service decides. Needs {audio} in the body.",
    ),
    flag(
        "watermark",
        "Watermark",
        "Defaults",
        "On or off. Empty: the service decides. Needs {watermark} in the body.",
    ),
    text(
        "submit_path",
        "Submit path",
        "Paths",
        Some("/videos"),
        "POST here with {model, prompt, seconds}. Starts with a single /. Appended to the base URL.",
    ),
    text(
        "status_path",
        "Status path",
        "Paths",
        Some("/videos/{id}"),
        "GET here to poll. Must contain {id}, which stands for the job id.",
    ),
    text(
        "download_path",
        "Download path",
        "Paths",
        None,
        "Used when the status reply has no file URL. Must contain {id}. Set this or the URL field.",
    ),
    text(
        "id_field",
        "Job id field",
        "Response fields",
        Some("id"),
        "Dot path to the job id in the submit reply, such as data.id.",
    ),
    text(
        "status_field",
        "Status field",
        "Response fields",
        Some("status"),
        "Dot path to the state in the status reply.",
    ),
    list(
        "done_values",
        "Done values",
        "Response fields",
        Some("completed"),
        "Comma separated states that mean the file is ready.",
    ),
    list(
        "failed_values",
        "Failed values",
        "Response fields",
        Some("failed, error, cancelled"),
        "Comma separated states that mean the job failed.",
    ),
    text(
        "error_field",
        "Error field",
        "Response fields",
        Some("error"),
        "Dot path to the failure reason in the status reply.",
    ),
    text(
        "url_field",
        "File URL field",
        "Response fields",
        None,
        "Dot path to the file URL in the status reply, such as result.url. Set this or the download path.",
    ),
    list(
        "download_hosts",
        "Extra download hosts",
        "Response fields",
        None,
        "Comma separated hosts a file URL may point at besides the base URL host. The key is never sent to them.",
    ),
    number(
        "poll_interval_ms",
        "Poll interval (ms)",
        "Timing",
        "5000",
        "Time between status requests.",
    ),
    number(
        "job_timeout_secs",
        "Job timeout (seconds)",
        "Timing",
        "900",
        "Time allowed from submission to the finished download.",
    ),
    number(
        "timeout_secs",
        "Request timeout (seconds)",
        "Timing",
        "120",
        "Time allowed for one request.",
    ),
    number(
        "default_seconds",
        "Default length (seconds)",
        "Defaults",
        "5",
        "Between 1 and the per call maximum.",
    ),
    number(
        "max_seconds_per_call",
        "Seconds per call",
        "Limits",
        "30",
        "The longest video one call may ask for.",
    ),
    number(
        "max_seconds_per_session",
        "Seconds per session",
        "Limits",
        "60",
        "Counted per Flow.",
    ),
    number(
        "max_concurrent",
        "Jobs at once",
        "Limits",
        "2",
        "At least 1.",
    ),
    number(
        "max_video_bytes",
        "Largest file (bytes)",
        "Limits",
        "268435456",
        "Larger downloads are an error, never a cut file.",
    ),
];

/// The example of `docs/media-generation.md`, to start a video section from.
pub fn video_example() -> BTreeMap<String, MediaValue> {
    let text = |value: &str| MediaValue::Text(value.into());
    let list = |values: &[&str]| MediaValue::List(values.iter().map(|v| (*v).to_owned()).collect());
    BTreeMap::from([
        ("base_url".into(), text("https://video.example/v1")),
        ("api_key_env".into(), text("VIDEO_API_KEY")),
        ("model".into(), text("video-model")),
        ("submit_path".into(), text("/videos")),
        ("status_path".into(), text("/videos/{id}")),
        ("id_field".into(), text("id")),
        ("status_field".into(), text("status")),
        ("done_values".into(), list(&["completed"])),
        (
            "failed_values".into(),
            list(&["failed", "error", "cancelled"]),
        ),
        ("error_field".into(), text("error")),
        ("url_field".into(), text("result.url")),
        ("poll_interval_ms".into(), MediaValue::Number(5000)),
        ("job_timeout_secs".into(), MediaValue::Number(900)),
        ("default_seconds".into(), MediaValue::Number(5)),
        ("max_seconds_per_call".into(), MediaValue::Number(30)),
        ("max_seconds_per_session".into(), MediaValue::Number(60)),
        ("max_concurrent".into(), MediaValue::Number(2)),
        ("max_video_bytes".into(), MediaValue::Number(268_435_456)),
    ])
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSection {
    pub values: BTreeMap<String, MediaValue>,
    /// A plain `api_key` is stored in the section. Its value never leaves the config file.
    pub has_api_key: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaChange {
    Save {
        kind: MediaKind,
        values: BTreeMap<String, MediaValue>,
        /// Remove a stored plain `api_key`. Without it the stored key is kept.
        clear_api_key: bool,
    },
    Remove {
        kind: MediaKind,
    },
}

/// What the file says. `problems` never quotes a value.
pub(crate) fn read_sections(doc: &DocumentMut) -> (BTreeMap<MediaKind, MediaSection>, Vec<String>) {
    let mut sections = BTreeMap::new();
    let mut problems = Vec::new();
    let Some(media) = doc.get("media").and_then(Item::as_table_like) else {
        return (sections, problems);
    };
    for (name, _) in media.iter() {
        if !MediaKind::ALL.iter().any(|kind| kind.key() == name) {
            problems.push(format!("[media.{name}] is not a media kind"));
        }
    }
    for kind in MediaKind::ALL {
        let Some(table) = media.get(kind.key()).and_then(Item::as_table_like) else {
            continue;
        };
        let fields = kind.fields();
        let mut section = MediaSection::default();
        for (key, item) in table.iter() {
            if key == "api_key" {
                section.has_api_key = item.as_str().is_some_and(|key| !key.trim().is_empty());
                continue;
            }
            let Some(spec) = fields.iter().find(|spec| spec.key == key) else {
                problems.push(format!(
                    "[media.{}] has an unknown key `{key}`. Saving the section removes it.",
                    kind.key()
                ));
                continue;
            };
            match item_value(item, spec) {
                Some(MediaValue::Text(url)) if key == "base_url" && hides_a_secret(&url) => {
                    section
                        .values
                        .insert(key.to_owned(), MediaValue::Text(String::new()));
                    problems.push(format!(
                        "[media.{}] `base_url` holds credentials or a query, so it is not shown. Saving the section replaces it.",
                        kind.key()
                    ));
                }
                Some(value) => {
                    section.values.insert(key.to_owned(), value);
                }
                None => problems.push(format!(
                    "[media.{}] `{key}` has the wrong type. Saving the section replaces it.",
                    kind.key()
                )),
            }
        }
        sections.insert(kind, section);
    }
    (sections, problems)
}

/// Registration refuses such an address, but a page must not show the user name, password or
/// token that it carries.
fn hides_a_secret(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).is_ok_and(|url| {
        !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
    })
}

fn item_value(item: &Item, spec: &FieldSpec) -> Option<MediaValue> {
    match spec.field {
        FieldType::Text | FieldType::Choice(_) => {
            item.as_str().map(|value| MediaValue::Text(value.into()))
        }
        FieldType::Number => item
            .as_integer()
            .and_then(|value| u64::try_from(value).ok())
            .map(MediaValue::Number),
        FieldType::Int => item.as_integer().map(MediaValue::Int),
        FieldType::Float => item
            .as_float()
            .or_else(|| item.as_integer().map(|value| value as f64))
            .map(MediaValue::Float),
        FieldType::Bool => item.as_bool().map(MediaValue::Bool),
        FieldType::Map | FieldType::TextMap => {
            let table = item.as_table_like()?;
            let text_only = spec.field == FieldType::TextMap;
            table
                .iter()
                .map(|(key, value)| {
                    let value = value.as_value()?;
                    if text_only {
                        Some(format!("{key}={}", value.as_str()?))
                    } else {
                        pair_text(key, value)
                    }
                })
                .collect::<Option<Vec<_>>>()
                .map(MediaValue::List)
        }
        FieldType::List => item
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .map(MediaValue::List),
    }
}

/// The `[media]` text that a revision covers.
pub(crate) fn media_text(doc: &DocumentMut) -> String {
    let mut media = DocumentMut::new();
    if let Some(item) = doc.get("media") {
        media.insert("media", item.clone());
    }
    media.to_string()
}

/// The usual shape of an environment variable name. Real keys (Groq, Mistral, hex) are mostly
/// letters, digits and `_` too, so mixed case and long values must not pass as names.
fn is_variable_name(text: &str) -> bool {
    text.len() <= 64
        && !text.starts_with(|c: char| c.is_ascii_digit())
        && text
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn in_range(spec: &FieldSpec, number: f64) -> Result<(), String> {
    match spec.range {
        Some((min, max)) if number < min || number > max => {
            Err(format!("`{}` must be between {min} and {max}", spec.key))
        }
        _ => Ok(()),
    }
}

/// A TOML value that a `Map` may hold: text, a number, a flag, or a list of those.
fn is_plain(value: &Value) -> bool {
    match value {
        Value::String(_) | Value::Integer(_) | Value::Boolean(_) => true,
        Value::Float(float) => float.value().is_finite(),
        Value::Array(items) => items
            .iter()
            .all(|item| !matches!(item, Value::Array(_)) && is_plain(item)),
        Value::Datetime(_) | Value::InlineTable(_) => false,
    }
}

/// `key=value` of a stored table, the value shown the way it is written in the file.
fn pair_text(key: &str, value: &Value) -> Option<String> {
    if !is_plain(value) {
        return None;
    }
    let mut value = value.clone();
    *value.decor_mut() = toml_edit::Decor::default();
    Some(format!("{key}={value}"))
}

/// One `key=value` line. A bare value that is not valid TOML is text (`hd`, `2K`, `1:1`). A
/// value that starts like TOML text, a list or a table and is not valid is refused, so a typo in
/// a list cannot become a string. The reasons never quote the value.
fn parse_pair(line: &str, text_only: bool) -> Result<(String, Value), String> {
    let (key, text) = line.split_once('=').ok_or("write each line as key=value")?;
    let (key, text) = (key.trim(), text.trim());
    if key.is_empty() {
        return Err("a line has no key before the =".into());
    }
    if text.is_empty() {
        return Err(format!("`{key}` has no value after the ="));
    }
    if text_only {
        return Ok((key.to_owned(), Value::from(text)));
    }
    let value = match text.parse::<Value>() {
        Ok(Value::Datetime(_)) => Value::from(text),
        Ok(value) if is_plain(&value) => value,
        Ok(_) => {
            return Err(format!(
                "`{key}` must be text, a number, true or false, or a list"
            ));
        }
        Err(_) if text.starts_with(['"', '\'', '[', '{']) => {
            return Err(format!(
                "the value of `{key}` is not valid. Use text in quotes, a number, true or false, or a list in brackets"
            ));
        }
        Err(_) => Value::from(text),
    };
    Ok((key.to_owned(), value))
}

fn toml_value(spec: &FieldSpec, value: &MediaValue) -> Result<Option<Value>, String> {
    let wrong = || format!("`{}` has the wrong kind of value", spec.key);
    let clean = |text: &str| -> Result<String, String> {
        let text = text.trim();
        if text.chars().any(char::is_control) || text.len() > 2048 {
            return Err(format!("`{}` has unsupported characters", spec.key));
        }
        Ok(text.to_owned())
    };
    match (spec.field, value) {
        (FieldType::Text, MediaValue::Text(text)) => {
            let text = clean(text)?;
            if spec.key == "api_key_env" && !text.is_empty() && !is_variable_name(&text) {
                return Err(
                    "`api_key_env` is the name of an environment variable, not the key itself. \
                     Use A-Z, 0-9 and _ only, not starting with a digit, at most 64 characters"
                        .into(),
                );
            }
            Ok((!text.is_empty()).then(|| Value::from(text)))
        }
        (FieldType::Choice(choices), MediaValue::Text(text)) => {
            let text = clean(text)?;
            if text.is_empty() {
                return Ok(None);
            }
            if !choices.contains(&text.as_str()) {
                return Err(format!("`{}` must be {}", spec.key, choices.join(", ")));
            }
            Ok(Some(Value::from(text)))
        }
        (FieldType::Number, MediaValue::Number(number)) => {
            let number =
                i64::try_from(*number).map_err(|_| format!("`{}` is too large", spec.key))?;
            in_range(spec, number as f64)?;
            Ok(Some(Value::from(number)))
        }
        (FieldType::Int, MediaValue::Number(_) | MediaValue::Int(_)) => {
            let number = match value {
                MediaValue::Number(number) => {
                    i64::try_from(*number).map_err(|_| format!("`{}` is too large", spec.key))?
                }
                MediaValue::Int(number) => *number,
                _ => return Err(wrong()),
            };
            in_range(spec, number as f64)?;
            Ok(Some(Value::from(number)))
        }
        (FieldType::Float, MediaValue::Number(_) | MediaValue::Int(_) | MediaValue::Float(_)) => {
            let number = match value {
                MediaValue::Number(number) => *number as f64,
                MediaValue::Int(number) => *number as f64,
                MediaValue::Float(number) => *number,
                _ => return Err(wrong()),
            };
            if !number.is_finite() {
                return Err(wrong());
            }
            in_range(spec, number)?;
            Ok(Some(Value::from(number)))
        }
        (FieldType::Bool, MediaValue::Bool(flag)) => Ok(Some(Value::from(*flag))),
        (FieldType::Map | FieldType::TextMap, MediaValue::List(lines)) => {
            let text_only = spec.field == FieldType::TextMap;
            let mut table = toml_edit::InlineTable::new();
            let lines = lines
                .iter()
                .map(|line| clean(line))
                .collect::<Result<Vec<_>, _>>()?;
            for line in lines.iter().filter(|line| !line.is_empty()) {
                let (key, value) = parse_pair(line, text_only)
                    .map_err(|reason| format!("`{}`: {reason}", spec.key))?;
                if table.contains_key(&key) {
                    return Err(format!("`{}` has `{key}` twice", spec.key));
                }
                table.insert(&key, value);
            }
            Ok((!table.is_empty()).then(|| Value::InlineTable(table)))
        }
        (FieldType::List, MediaValue::List(items)) => {
            let items = items
                .iter()
                .map(|item| clean(item))
                .collect::<Result<Vec<_>, _>>()?;
            let items: Vec<_> = items.into_iter().filter(|item| !item.is_empty()).collect();
            Ok((!items.is_empty()).then(|| items.into_iter().collect::<toml_edit::Array>().into()))
        }
        _ => Err(wrong()),
    }
}

/// Replace a value and keep the comment that sits next to it.
fn set_value(table: &mut Table, key: &str, mut value: Value) {
    if let Some(existing) = table.get(key).and_then(Item::as_value) {
        *value.decor_mut() = existing.decor().clone();
    }
    table.insert(key, Item::Value(value));
}

/// Apply one change to the document. Keys that are not fields of the kind are dropped, so saving
/// a section also repairs a misspelled key.
pub(crate) fn apply(doc: &mut DocumentMut, change: &MediaChange) -> Result<(), String> {
    match change {
        MediaChange::Remove { kind } => {
            let media = doc
                .get_mut("media")
                .and_then(Item::as_table_like_mut)
                .ok_or("Nothing to remove")?;
            media
                .remove(kind.key())
                .ok_or("Nothing to remove")
                .map(|_| ())?;
            if media.iter().next().is_none() {
                doc.remove("media");
            }
            Ok(())
        }
        MediaChange::Save {
            kind,
            values,
            clear_api_key,
        } => {
            let fields = kind.fields();
            if let Some(unknown) = values
                .keys()
                .find(|key| !fields.iter().any(|f| f.key == *key))
            {
                return Err(format!("`{unknown}` is not a {} setting", kind.key()));
            }
            let mut next = Vec::new();
            for spec in &fields {
                let value = values.get(spec.key);
                let converted = value.map(|v| toml_value(spec, v)).transpose()?.flatten();
                if spec.required && converted.is_none() {
                    return Err(format!("Enter {}", spec.label.to_lowercase()));
                }
                if let Some(converted) = converted {
                    next.push((spec.key, converted));
                }
            }
            if doc.get("media").is_none() {
                let mut media = Table::new();
                media.set_implicit(true);
                doc.insert("media", Item::Table(media));
            }
            let media = doc
                .get_mut("media")
                .and_then(Item::as_table_mut)
                .ok_or("[media] is not a table")?;
            if media.get(kind.key()).is_none() {
                media.insert(kind.key(), Item::Table(Table::new()));
            }
            let table = media
                .get_mut(kind.key())
                .and_then(Item::as_table_mut)
                .ok_or_else(|| format!("[media.{}] is not a table", kind.key()))?;
            let stale: Vec<String> = table
                .iter()
                .map(|(key, _)| key.to_owned())
                .filter(|key| {
                    (key == "api_key" && *clear_api_key)
                        || (key != "api_key" && !next.iter().any(|(name, _)| name == key))
                })
                .collect();
            for key in stale {
                table.remove(&key);
            }
            for (key, value) in next {
                set_value(table, key, value);
            }
            Ok(())
        }
    }
}

#[derive(Deserialize, Default, Debug)]
struct MediaFile {
    #[serde(default)]
    media: MediaConfig,
}

impl MediaConfig {
    /// The same parser the daemon uses at start. Only the parser's message is kept, because its
    /// full text quotes the offending line and that line may hold a key.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        toml::from_str::<MediaFile>(text)
            .map(|file| file.media)
            .map_err(|error| cut_at_quote(error.message()))
    }
}

/// The parser quotes what it could not read: `invalid type: integer `123`, expected a string`.
/// That may be a key, so the message ends before the first quote or backtick.
fn cut_at_quote(message: &str) -> String {
    match message.find(['"', '`', '\'']) {
        Some(at) => format!("{} …", message[..at].trim_end()),
        None => message.to_owned(),
    }
}

/// The checks that decide whether the tool of one kind registers, except that a variable named by
/// `api_key_env` need not be set in this process.
pub(crate) fn check(
    config: &MediaConfig,
    kind: MediaKind,
    providers: &[(String, ProviderEntry)],
) -> Result<(), String> {
    // Every key variable reads as set. A base URL variable reads as unset, so a provider without
    // its own address resolves to the default service address, never to the stand-in text.
    let env = |name: &str| {
        (!matches!(name, "OPENAI_BASE_URL" | "ANTHROPIC_BASE_URL"))
            .then(|| "placeholder".to_owned())
    };
    check_with(config, kind, providers, &env)
}

/// The same checks against a given environment. With the real one, an error means the tool is
/// left out at the next start.
pub(crate) fn check_with(
    config: &MediaConfig,
    kind: MediaKind,
    providers: &[(String, ProviderEntry)],
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let ledger = std::sync::Arc::new(Ledger::default());
    match kind {
        MediaKind::Image => config
            .image
            .as_ref()
            .map(|cfg| image::ImageGenerate::build(cfg, providers, &env, ledger).map(drop)),
        MediaKind::Audio => config
            .audio
            .as_ref()
            .map(|cfg| audio::AudioGenerate::build(cfg, providers, &env, ledger).map(drop)),
        MediaKind::Video => config
            .video
            .as_ref()
            .map(|cfg| video::VideoGenerate::build(cfg, providers, &env, ledger).map(drop)),
    }
    .unwrap_or(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> DocumentMut {
        text.parse().unwrap()
    }

    fn values(pairs: &[(&str, MediaValue)]) -> BTreeMap<String, MediaValue> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    fn text(value: &str) -> MediaValue {
        MediaValue::Text(value.into())
    }

    #[test]
    fn the_image_page_does_not_offer_a_seed_that_no_service_type_takes() {
        assert!(MediaKind::Image.fields().iter().all(|f| f.key != "seed"));
        // The file still parses it, so the refusal stays clear.
        toml::from_str::<MediaFile>("[media.image]\nmodel = \"m\"\nseed = 7\n").unwrap();
    }

    #[test]
    fn every_field_is_a_key_the_parser_accepts_and_none_is_missing() {
        for kind in MediaKind::ALL {
            let fields = kind.fields();
            // The parser lists the keys it knows in its error message.
            let probe = toml::from_str::<MediaFile>(&format!("[media.{}]\nzzz = 1\n", kind.key()));
            let message = probe.unwrap_err().message().to_owned();
            let mut known: Vec<&str> = message.split('`').skip(3).step_by(2).collect();
            let mut ours: Vec<&str> = fields.iter().map(|f| f.key).collect();
            // `api_key` is not a field of a page, and the image `seed` is hidden until a service
            // type supports it.
            known.retain(|key| !matches!(*key, "api_key" | "seed"));
            known.sort_unstable();
            ours.sort_unstable();
            assert_eq!(known, ours, "{kind:?}");
        }
    }

    fn provider_without_base_url() -> Vec<(String, ProviderEntry)> {
        vec![(
            "p".into(),
            ProviderEntry {
                name: "p".into(),
                kind: "openai".into(),
                ..Default::default()
            },
        )]
    }

    #[test]
    fn a_provider_without_a_base_url_saves_with_the_default_service_address() {
        let config =
            MediaConfig::from_toml("[media.image]\nprovider = \"p\"\nmodel = \"m\"\n").unwrap();
        check(&config, MediaKind::Image, &provider_without_base_url()).unwrap();
    }

    #[test]
    fn video_example_is_valid_and_complete_enough_to_register() {
        let mut document = doc("");
        apply(
            &mut document,
            &MediaChange::Save {
                kind: MediaKind::Video,
                values: video_example(),
                clear_api_key: false,
            },
        )
        .unwrap();
        let config = MediaConfig::from_toml(&document.to_string()).unwrap();
        check(&config, MediaKind::Video, &[]).unwrap();
    }

    #[test]
    fn saving_keeps_other_sections_comments_and_the_stored_key() {
        let mut document = doc(
            "# top\n[web]\nmax_bytes = 10 # keep\n\n[media.image]\nmodel = \"old\" # note\napi_key = \"sk-secret\"\nmodle = \"typo\"\n\n[media.audio]\nmodel = \"voice\"\n",
        );
        apply(
            &mut document,
            &MediaChange::Save {
                kind: MediaKind::Image,
                values: values(&[
                    ("model", text("new")),
                    ("base_url", text("https://h.example/v1")),
                ]),
                clear_api_key: false,
            },
        )
        .unwrap();
        let out = document.to_string();
        assert!(out.contains("# top") && out.contains("max_bytes = 10 # keep"));
        assert!(out.contains("model = \"new\" # note"), "{out}");
        assert!(out.contains("api_key = \"sk-secret\""));
        assert!(!out.contains("modle"));
        assert!(out.contains("[media.audio]\nmodel = \"voice\""));
        let (sections, problems) = read_sections(&document);
        assert!(problems.is_empty());
        assert!(sections[&MediaKind::Image].has_api_key);
    }

    #[test]
    fn the_view_never_holds_the_stored_key() {
        let document = doc("[media.image]\nmodel = \"m\"\napi_key = \"sk-secret\"\n");
        let (sections, problems) = read_sections(&document);
        let shown = format!("{sections:?}{problems:?}");
        assert!(!shown.contains("sk-secret"));
        assert!(sections[&MediaKind::Image].has_api_key);
        let mut document = document;
        apply(
            &mut document,
            &MediaChange::Save {
                kind: MediaKind::Image,
                values: values(&[("model", text("m"))]),
                clear_api_key: true,
            },
        )
        .unwrap();
        assert!(!document.to_string().contains("api_key"));
    }

    #[test]
    fn bad_input_is_refused_with_a_plain_reason() {
        let save = |pairs: &[(&str, MediaValue)]| {
            apply(
                &mut doc(""),
                &MediaChange::Save {
                    kind: MediaKind::Audio,
                    values: values(pairs),
                    clear_api_key: false,
                },
            )
            .unwrap_err()
        };
        assert!(save(&[("model", text(""))]).contains("Enter model"));
        assert!(save(&[("model", text("m")), ("modle", text("x"))]).contains("not a audio"));
        assert!(save(&[("model", text("m")), ("format", text("ogg"))]).contains("mp3"));
        assert!(save(&[("model", text("m")), ("max_audio_bytes", text("big"))]).contains("wrong"));
        assert!(
            save(&[("model", text("m")), ("api_key_env", text("sk-live-1234"))])
                .contains("name of an environment variable")
        );
    }

    #[test]
    fn text_with_a_control_character_or_over_2048_bytes_is_refused_and_an_empty_key_is_not_a_key() {
        let save = |pairs: &[(&str, MediaValue)]| {
            apply(
                &mut doc(""),
                &MediaChange::Save {
                    kind: MediaKind::Audio,
                    values: values(pairs),
                    clear_api_key: false,
                },
            )
        };
        assert!(
            save(&[("model", text("a\nb"))])
                .unwrap_err()
                .contains("unsupported")
        );
        assert!(
            save(&[("model", text(&"m".repeat(2049)))])
                .unwrap_err()
                .contains("unsupported")
        );
        save(&[("model", text(&"m".repeat(2048)))]).unwrap();
        let list = MediaValue::List(vec!["ok".into(), "a\tb".into()]);
        assert!(
            apply(
                &mut doc(""),
                &MediaChange::Save {
                    kind: MediaKind::Video,
                    values: values(&[("model", text("m")), ("done_values", list)]),
                    clear_api_key: false,
                },
            )
            .unwrap_err()
            .contains("unsupported")
        );
        for empty in ["\"\"", "\"  \""] {
            let document = doc(&format!(
                "[media.image]\nmodel = \"m\"\napi_key = {empty}\n"
            ));
            assert!(!read_sections(&document).0[&MediaKind::Image].has_api_key);
        }
    }

    #[test]
    fn a_stored_base_url_with_credentials_or_a_query_is_not_sent_to_a_page() {
        for url in [
            "https://user:hunter2pass@h.example/v1",
            "https://tokenvalue9@h.example/v1",
            "https://h.example/v1?key=sk-abcdef123456",
            "https://h.example/v1#sk-abcdef123456",
        ] {
            let document = doc(&format!(
                "[media.image]\nmodel = \"m\"\nbase_url = \"{url}\"\n"
            ));
            let (sections, problems) = read_sections(&document);
            let shown = format!("{sections:?}{problems:?}");
            for leak in ["hunter2", "tokenvalue9", "abcdef123456"] {
                assert!(!shown.contains(leak), "{url}: {shown}");
            }
            assert_eq!(sections[&MediaKind::Image].values["base_url"], text(""));
            assert!(problems.iter().any(|p| p.contains("base_url")), "{url}");
        }
        let clean = doc("[media.image]\nmodel = \"m\"\nbase_url = \"https://h.example/v1\"\n");
        let (sections, problems) = read_sections(&clean);
        assert_eq!(
            sections[&MediaKind::Image].values["base_url"],
            text("https://h.example/v1")
        );
        assert!(problems.is_empty());
    }

    #[test]
    fn a_parser_message_never_quotes_a_value() {
        for text in [
            "[media.image]\nmodel = \"m\"\napi_key = 123456789012345\n",
            "[media.image]\nmodel = 12345678901234\n",
            "[media.image]\nmodel = \"m\"\nsk_leaky_key_0123456789 = 1\n",
            "[media.image]\nmodel = \"m\"\nmax_images_per_call = \"sk-leaky-0123456789\"\n",
        ] {
            let message = MediaConfig::from_toml(text).unwrap_err();
            for leak in ["123456789", "leaky", "\"", "`", "'"] {
                assert!(!message.contains(leak), "{leak} in {message}");
            }
        }
    }

    #[test]
    fn api_key_env_takes_only_the_shape_of_a_variable_name() {
        let save = |name: &str| {
            apply(
                &mut doc(""),
                &MediaChange::Save {
                    kind: MediaKind::Audio,
                    values: values(&[("model", text("m")), ("api_key_env", text(name))]),
                    clear_api_key: false,
                },
            )
        };
        let long = "A".repeat(65);
        // A Groq key, a mixed case key, a hex key and a 65 character name are not names.
        for pasted in [
            "gsk_AbCdEf0123456789AbCdEf",
            "MixedCase_Key",
            "a1b2c3d4e5f60718293a4b5c6d7e8f90",
            "ABCDEF0123456789abcdef",
            "9LIVES",
            "MY-KEY",
            long.as_str(),
        ] {
            let message = save(pasted).unwrap_err();
            assert!(
                message.contains("name of an environment variable"),
                "{pasted}"
            );
            assert!(
                message.contains("A-Z"),
                "the rule is in the message: {message}"
            );
            assert!(
                !message.contains(pasted),
                "the value is never echoed: {message}"
            );
        }
        for name in ["OPENAI_API_KEY", "MEDIA_KEY_2", "_X", &"A".repeat(64)] {
            save(name).unwrap();
        }
    }

    fn kind_spec(field: FieldType, range: Option<(f64, f64)>) -> FieldSpec {
        FieldSpec {
            key: "k",
            label: "K",
            group: "G",
            field,
            required: false,
            default: None,
            range,
            help: "",
        }
    }

    fn lines(items: &[&str]) -> MediaValue {
        MediaValue::List(items.iter().map(|item| (*item).to_owned()).collect())
    }

    #[test]
    fn a_float_an_int_and_a_number_are_checked_against_the_range() {
        let float = kind_spec(FieldType::Float, Some((0.5, 2.0)));
        for ok in [
            MediaValue::Float(0.5),
            MediaValue::Float(2.0),
            MediaValue::Number(1),
            MediaValue::Int(2),
        ] {
            assert!(toml_value(&float, &ok).unwrap().is_some(), "{ok:?}");
        }
        for bad in [
            MediaValue::Float(0.49),
            MediaValue::Float(2.01),
            MediaValue::Float(f64::NAN),
            MediaValue::Float(f64::INFINITY),
            MediaValue::Number(3),
        ] {
            assert!(toml_value(&float, &bad).is_err(), "{bad:?}");
        }
        assert!(
            toml_value(&float, &MediaValue::Float(9.0))
                .unwrap_err()
                .contains("between 0.5 and 2")
        );
        let int = kind_spec(FieldType::Int, Some((-12.0, 12.0)));
        for ok in [-12, 0, 12] {
            assert!(toml_value(&int, &MediaValue::Int(ok)).unwrap().is_some());
        }
        assert!(toml_value(&int, &MediaValue::Int(-13)).is_err());
        assert!(toml_value(&int, &MediaValue::Number(13)).is_err());
        assert!(toml_value(&int, &MediaValue::Float(1.5)).is_err());
        let number = kind_spec(FieldType::Number, Some((0.0, 100.0)));
        assert!(toml_value(&number, &MediaValue::Number(100)).is_ok());
        assert!(toml_value(&number, &MediaValue::Number(101)).is_err());
    }

    #[test]
    fn a_flag_takes_only_a_flag_and_stored_values_read_back_in_their_kind() {
        let flag = kind_spec(FieldType::Bool, None);
        assert!(
            toml_value(&flag, &MediaValue::Bool(false))
                .unwrap()
                .is_some()
        );
        assert!(toml_value(&flag, &text("true")).is_err());
        let document = doc("a = false\nb = -3\nc = 1.5\nd = 2\n");
        let read =
            |key: &str, field: FieldType| item_value(&document[key], &kind_spec(field, None));
        assert_eq!(read("a", FieldType::Bool), Some(MediaValue::Bool(false)));
        assert_eq!(read("b", FieldType::Int), Some(MediaValue::Int(-3)));
        assert_eq!(read("c", FieldType::Float), Some(MediaValue::Float(1.5)));
        // A whole number is a fine float.
        assert_eq!(read("d", FieldType::Float), Some(MediaValue::Float(2.0)));
        assert_eq!(read("b", FieldType::Number), None);
        assert_eq!(read("a", FieldType::Int), None);
    }

    #[test]
    fn key_value_lines_become_a_table_and_read_back_as_the_same_lines() {
        let map = kind_spec(FieldType::Map, None);
        let value = toml_value(
            &map,
            &lines(&[
                "count=3",
                "ratio=1.5",
                "on=true",
                "label=\"two words\"",
                "tier=2K",
                "ids=[1, 2]",
                "nested.field=hd",
                "",
            ]),
        )
        .unwrap()
        .unwrap();
        let mut document = doc("");
        document.insert("m", Item::Value(value));
        let Some(MediaValue::List(back)) = item_value(&document["m"], &map) else {
            panic!("not a list");
        };
        assert_eq!(
            back,
            [
                "count=3",
                "ratio=1.5",
                "on=true",
                "label=\"two words\"",
                "tier=\"2K\"",
                "ids=[1, 2]",
                "nested.field=\"hd\"",
            ]
        );
        // The table form is plain TOML that the config parser reads as JSON values.
        let json: serde_json::Value =
            toml::from_str::<serde_json::Value>(&document.to_string()).unwrap()["m"].clone();
        assert_eq!(json["count"], 3);
        assert_eq!(json["nested.field"], "hd");
        assert_eq!(json["ids"], serde_json::json!([1, 2]));
    }

    #[test]
    fn a_bad_key_value_line_is_refused_without_quoting_its_value() {
        let map = kind_spec(FieldType::Map, None);
        for bad in [
            "no equals sign ZZ9",
            "=ZZ9",
            "k=",
            "k=[ZZ9, 2",
            "k=\"ZZ9",
            "k={ZZ9 = 1}",
            "k=inf",
            "k=[[ZZ9], [2]]",
        ] {
            let message = toml_value(&map, &lines(&["ok=1", bad])).unwrap_err();
            assert!(!message.contains("ZZ9"), "{bad}: {message}");
        }
        assert!(
            toml_value(&map, &lines(&["a=1", "a=2"]))
                .unwrap_err()
                .contains("twice")
        );
        assert!(toml_value(&map, &lines(&["a=\u{7}1"])).is_err());
        assert!(toml_value(&map, &lines(&[])).unwrap().is_none());
    }

    #[test]
    fn a_text_map_keeps_every_value_as_text() {
        let headers = kind_spec(FieldType::TextMap, None);
        let value = toml_value(
            &headers,
            &lines(&["X-Async=enable", "X-Count=3", "X-Q=\"a\""]),
        )
        .unwrap()
        .unwrap();
        let mut document = doc("");
        document.insert("h", Item::Value(value));
        let json = toml::from_str::<serde_json::Value>(&document.to_string()).unwrap();
        assert_eq!(json["h"]["X-Count"], "3");
        assert_eq!(json["h"]["X-Q"], "\"a\"");
        assert_eq!(
            item_value(&document["h"], &headers),
            Some(lines(&["X-Async=enable", "X-Count=3", "X-Q=\"a\""]))
        );
    }

    #[test]
    fn removing_the_last_section_removes_the_media_table() {
        let mut document = doc("[web]\nmax_bytes = 1\n[media.image]\nmodel = \"m\"\n");
        apply(
            &mut document,
            &MediaChange::Remove {
                kind: MediaKind::Image,
            },
        )
        .unwrap();
        assert_eq!(document.to_string(), "[web]\nmax_bytes = 1\n");
        assert!(
            apply(
                &mut document,
                &MediaChange::Remove {
                    kind: MediaKind::Image
                }
            )
            .is_err()
        );
    }
}
