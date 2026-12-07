//! Options that more than one media service has, and the rules that keep them honest.
//!
//! A typed option is sent only when it is set, and only to a service type that supports it. The
//! table below says which one does and what the service calls the field. The same table decides
//! three things: whether a section may be saved, whether a call may be made, and which keys the
//! free `extra` table may not touch. Nothing here converts between size, ratio and tier, rounds a
//! value or drops an option without saying so.

use std::collections::BTreeMap;

use serde_json::Value;

use super::settings::MediaKind;

/// `(kind, service type, typed option, the service's field path)`. A path with a dot is a field
/// inside an object of the request body.
///
/// shortcut: the table lists the two service types of each kind that exist. Another service type
/// is one more set of rows here and one more body builder in the tool.
const SUPPORT: &[(MediaKind, &str, &str, &str)] = &[
    (MediaKind::Image, "openai", "output_format", "output_format"),
    (
        MediaKind::Image,
        "openai",
        "output_compression",
        "output_compression",
    ),
    (MediaKind::Image, "minimax", "aspect_ratio", "aspect_ratio"),
    (MediaKind::Image, "minimax", "resolution", "area"),
    (
        MediaKind::Image,
        "minimax",
        "output_format",
        "output_format",
    ),
    (
        MediaKind::Image,
        "minimax",
        "output_compression",
        "output_compression",
    ),
    (
        MediaKind::Image,
        "minimax",
        "prompt_rewrite",
        "disable_prompt_enhanced",
    ),
    (MediaKind::Audio, "openai", "speed", "speed"),
    (MediaKind::Audio, "openai", "style", "instructions"),
    (MediaKind::Audio, "minimax", "speed", "voice_setting.speed"),
    (MediaKind::Audio, "minimax", "pitch", "voice_setting.pitch"),
    (
        MediaKind::Audio,
        "minimax",
        "sample_rate",
        "audio_setting.sample_rate",
    ),
    (
        MediaKind::Audio,
        "minimax",
        "bitrate",
        "audio_setting.bitrate",
    ),
    (MediaKind::Audio, "minimax", "language", "language_boost"),
    (
        MediaKind::Audio,
        "minimax",
        "style",
        "voice_setting.emotion",
    ),
];

/// Request fields that atman always writes itself, per kind and service type. `*` is every
/// service type.
const FIXED: &[(MediaKind, &str, &str)] = &[
    (MediaKind::Image, "*", "size"),
    (MediaKind::Audio, "openai", "voice"),
    (MediaKind::Audio, "minimax", "audio_setting.format"),
    (MediaKind::Audio, "minimax", "audio_setting.channel"),
    (MediaKind::Audio, "minimax", "output_format"),
];

/// Request fields the owner may never set, for any kind: what the tool reads or sends itself,
/// and where data could go to a host the owner did not name.
const PROTECTED: &[&str] = &[
    "model",
    "prompt",
    "input",
    "text",
    "content",
    "n",
    "stream",
    "response_format",
    "voice_setting.voice_id",
    "user",
    "safety_identifier",
    "callback_url",
    "webhook_url",
    "webhook_secret",
];

/// Whole words that name a credential.
const CREDENTIAL_WORDS: &[&str] = &[
    "auth",
    "authorization",
    "bearer",
    "credential",
    "credentials",
];

/// Endings that name a credential, once case, `-` and `_` are gone from the segment.
const CREDENTIAL_ENDINGS: &[&str] = &["key", "token", "secret", "password"];

/// Ordinary words that happen to end in a credential ending.
const NOT_CREDENTIALS: &[&str] = &["monkey", "donkey", "turkey", "hockey", "jockey", "whiskey"];

pub(super) const MAX_EXTRA_KEYS: usize = 32;
pub(super) const MAX_EXTRA_VALUE_BYTES: usize = 256;
const MAX_EXTRA_KEY_BYTES: usize = 64;
const MAX_EXTRA_DEPTH: usize = 3;

/// The service's field for a typed option, or `None` when the service type does not support it.
pub(super) fn vendor_field(kind: MediaKind, api: &str, option: &str) -> Option<&'static str> {
    SUPPORT
        .iter()
        .find(|(k, a, o, _)| *k == kind && *a == api && *o == option)
        .map(|(.., vendor)| *vendor)
}

/// Why `option` may not be used with `api`, or `Ok`. The message names the service types that do
/// support it.
pub(super) fn check_supported(kind: MediaKind, api: &str, option: &str) -> Result<(), String> {
    if vendor_field(kind, api, option).is_some() {
        return Ok(());
    }
    let mut others: Vec<&str> = SUPPORT
        .iter()
        .filter(|(k, _, o, _)| *k == kind && *o == option)
        .map(|(_, a, ..)| *a)
        .collect();
    others.dedup();
    Err(if others.is_empty() {
        format!(
            "`{option}` is not supported by api = \"{api}\"; no {} service type supports it yet",
            kind.key()
        )
    } else {
        format!(
            "`{option}` is not supported by api = \"{api}\"; it is supported by {}",
            others
                .iter()
                .map(|other| format!("api = \"{other}\""))
                .collect::<Vec<_>>()
                .join(" and ")
        )
    })
}

/// A path segment in one spelling: lower case, without `-` and `_`, so `accessKey`, `access-key`
/// and `access_key` are the same word.
fn spelled(segment: &str) -> String {
    segment
        .chars()
        .filter(|c| !matches!(c, '-' | '_'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_credential(segment: &str) -> bool {
    let segment = spelled(segment);
    CREDENTIAL_WORDS.contains(&segment.as_str())
        || (!NOT_CREDENTIALS.contains(&segment.as_str())
            && CREDENTIAL_ENDINGS
                .iter()
                .any(|ending| segment.ends_with(ending)))
}

fn is_address(segment: &str) -> bool {
    let segment = spelled(segment);
    segment.ends_with("url") || segment.ends_with("uri")
}

/// `path` is `prefix`, inside it, or holds it.
fn overlaps(path: &str, other: &str) -> bool {
    path == other
        || path
            .strip_prefix(other)
            .is_some_and(|rest| rest.starts_with('.'))
        || other
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn plain_scalar(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.chars().any(char::is_control),
        Value::Number(number) => number.as_f64().is_some_and(f64::is_finite),
        Value::Bool(_) => true,
        _ => false,
    }
}

/// The checks of one `extra` table. The messages name keys, never values.
pub(super) fn check_extra(
    kind: MediaKind,
    api: &str,
    extra: &BTreeMap<String, Value>,
) -> Result<(), String> {
    if extra.len() > MAX_EXTRA_KEYS {
        return Err(format!("`extra` has more than {MAX_EXTRA_KEYS} keys"));
    }
    for (path, value) in extra {
        let named = |reason: &str| format!("`extra` key `{path}` {reason}");
        let segments: Vec<&str> = path.split('.').collect();
        if path.len() > MAX_EXTRA_KEY_BYTES
            || segments.len() > MAX_EXTRA_DEPTH
            || segments.iter().any(|segment| {
                segment.is_empty()
                    || !segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
        {
            return Err(format!(
                "`extra` has a key that is not a field path: use letters, digits, _ and - in at most {MAX_EXTRA_DEPTH} parts joined by dots, at most {MAX_EXTRA_KEY_BYTES} characters"
            ));
        }
        let lower = path.to_ascii_lowercase();
        if let Some(protected) = PROTECTED.iter().find(|p| overlaps(&lower, p)) {
            return Err(named(&format!(
                "is not allowed: atman sets `{protected}` itself or it names where data goes"
            )));
        }
        if is_address(segments[segments.len() - 1]) {
            return Err(named(
                "is not allowed: an address could send data to a host that is not configured",
            ));
        }
        if segments.iter().any(|segment| is_credential(segment)) {
            return Err(named(
                "looks like a credential. Keys are not stored in `extra`; use `api_key_env`",
            ));
        }
        for (typed, vendor) in SUPPORT
            .iter()
            .filter(|(k, a, ..)| *k == kind && *a == api)
            .map(|(_, _, option, vendor)| (*option, *vendor))
        {
            if overlaps(path, vendor) {
                return Err(named(&format!(
                    "is set by the option `{typed}`; use that option"
                )));
            }
        }
        if FIXED
            .iter()
            .any(|(k, a, fixed)| *k == kind && (*a == "*" || *a == api) && overlaps(path, fixed))
        {
            return Err(named("is set by atman itself"));
        }
        let scalar_or_list = match value {
            Value::Array(items) => items.iter().all(plain_scalar),
            other => plain_scalar(other),
        };
        if !scalar_or_list {
            return Err(named(
                "needs a text, a number, true or false, or a list of those",
            ));
        }
        if value.to_string().len() > MAX_EXTRA_VALUE_BYTES {
            return Err(named(&format!(
                "has a value longer than {MAX_EXTRA_VALUE_BYTES} bytes"
            )));
        }
    }
    // Two keys where one holds the other would fail at call time: a value is not an object.
    let keys: Vec<&String> = extra.keys().collect();
    for (at, first) in keys.iter().enumerate() {
        if let Some(second) = keys[at + 1..].iter().find(|second| overlaps(first, second)) {
            return Err(format!(
                "`extra` keys `{first}` and `{second}` overlap: one is inside the other"
            ));
        }
    }
    Ok(())
}

/// Write `value` at a dotted path of a JSON object. A request field that is already there is
/// never replaced.
pub(super) fn set_path(body: &mut Value, path: &str, value: Value) -> Result<(), String> {
    let mut at = body;
    let mut segments = path.split('.').peekable();
    while let Some(segment) = segments.next() {
        let Some(object) = at.as_object_mut() else {
            return Err(format!("`{path}` is inside a field that is not an object"));
        };
        if segments.peek().is_none() {
            if object.contains_key(segment) {
                return Err(format!("`{path}` is already set by atman"));
            }
            object.insert(segment.to_owned(), value);
            return Ok(());
        }
        at = object
            .entry(segment.to_owned())
            .or_insert_with(|| Value::Object(Default::default()));
    }
    Ok(())
}

/// Add every `extra` key to the request body.
pub(super) fn apply_extra(body: &mut Value, extra: &BTreeMap<String, Value>) -> Result<(), String> {
    for (path, value) in extra {
        set_path(body, path, value.clone())?;
    }
    Ok(())
}

/// A request field set by a typed option, written the same way. The path is the service's.
pub(super) fn set_option(body: &mut Value, path: &str, value: impl Into<Value>) {
    // The paths come from the table above, which has no two options on one path.
    set_path(body, path, value.into()).expect("two options never share a request field");
}

/// `extra` as `key=value` for the approval line.
pub(super) fn extra_text(extra: &BTreeMap<String, Value>) -> String {
    let pairs: Vec<String> = extra
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    format!(
        "extra {} key{}: {}",
        extra.len(),
        if extra.len() == 1 { "" } else { "s" },
        pairs.join(", ")
    )
}

/// A text the model chose, for the approval line: the first 40 characters and the length.
pub(super) fn model_text(text: &str) -> String {
    let shown = super::http::clean(text, 40, None);
    let length = text.chars().count();
    if length > 40 {
        format!("\"{shown}\" ({length} characters)")
    } else {
        format!("\"{shown}\"")
    }
}

/// The one `options:` line of an approval card, or nothing when no option is set. It is bounded
/// like every other line of the card.
pub(super) fn options_line(parts: &[String]) -> Option<String> {
    (!parts.is_empty()).then(|| super::card_text(&format!("options: {}", parts.join(", "))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn extra(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    fn refused(kind: MediaKind, api: &str, pairs: &[(&str, Value)]) -> String {
        check_extra(kind, api, &extra(pairs)).unwrap_err()
    }

    #[test]
    fn an_unsupported_option_names_the_service_types_that_have_it() {
        assert!(check_supported(MediaKind::Image, "minimax", "aspect_ratio").is_ok());
        let message = check_supported(MediaKind::Image, "openai", "aspect_ratio").unwrap_err();
        assert_eq!(
            message,
            "`aspect_ratio` is not supported by api = \"openai\"; it is supported by api = \"minimax\""
        );
        // An option every service type of the kind lacks says so.
        let message = check_supported(MediaKind::Image, "openai", "seed").unwrap_err();
        assert!(
            message.contains("no image service type supports it yet"),
            "{message}"
        );
        check_supported(MediaKind::Audio, "openai", "style").unwrap();
        check_supported(MediaKind::Audio, "minimax", "style").unwrap();
        let both = check_supported(MediaKind::Image, "other", "output_format").unwrap_err();
        assert!(
            both.contains("api = \"openai\" and api = \"minimax\""),
            "{both}"
        );
    }

    #[test]
    fn a_plain_extra_table_passes_and_a_vendor_field_of_another_type_is_free() {
        let table = extra(&[
            ("quality", json!("hd")),
            ("steps", json!(30)),
            ("guidance", json!(7.5)),
            ("tiled", json!(true)),
            ("ids", json!([1, 2, 3])),
            ("nested.field", json!("value")),
            ("a.b.c", json!(1)),
            // A typed option of another service type is the escape hatch of this one.
            ("aspect_ratio", json!("16:9")),
        ]);
        check_extra(MediaKind::Image, "openai", &table).unwrap();
        // The same key is refused where a typed option writes it.
        let message = refused(
            MediaKind::Image,
            "minimax",
            &[("aspect_ratio", json!("1:1"))],
        );
        assert!(
            message.contains("set by the option `aspect_ratio`"),
            "{message}"
        );
    }

    #[test]
    fn protected_keys_and_the_keys_inside_them_are_refused() {
        for key in [
            "model",
            "prompt",
            "input",
            "text",
            "content",
            "n",
            "stream",
            "response_format",
            "voice_setting.voice_id",
            "user",
            "safety_identifier",
            "callback_url",
            "webhook_url",
            "webhook_secret",
            "input.prompt",
            "content.type",
        ] {
            let message = refused(MediaKind::Audio, "openai", &[(key, json!("x"))]);
            assert!(
                message.contains(key) && message.contains("not allowed"),
                "{key}: {message}"
            );
        }
    }

    #[test]
    fn addresses_and_credential_looking_keys_are_refused() {
        for key in [
            "image_url",
            "reference_uri",
            "url",
            "nested.logo_url",
            "api_key",
            "apiKey",
            "key",
            "token",
            "authorization",
            "secret",
            "client_secret",
            "access_token",
            "password",
            "auth.value",
        ] {
            let message = refused(MediaKind::Image, "openai", &[(key, json!("x"))]);
            assert!(
                message.contains("not allowed") || message.contains("credential"),
                "{key}: {message}"
            );
        }
        // Words that only contain a credential word are fine.
        check_extra(
            MediaKind::Image,
            "openai",
            &extra(&[
                ("keyframes", json!(2)),
                ("monkey", json!(1)),
                ("seed", json!(7)),
            ]),
        )
        .unwrap();
    }

    #[test]
    fn camel_case_and_hyphen_forms_of_addresses_and_credentials_are_refused() {
        for key in [
            "callbackUrl",
            "webhookUrl",
            "imageURL",
            "image-url",
            "ref.imageUri",
            "x-api-key",
            "access-key",
            "accessKey",
            "ACCESS_TOKEN",
            "clientSecret",
            "db-password",
            "Authorization",
            "Bearer",
            "credential",
            "Credentials",
            "auth-token",
            "uri",
            "Url",
            "db_password",
            "client_secret",
        ] {
            let message = refused(MediaKind::Image, "openai", &[(key, json!("x"))]);
            assert!(
                message.contains("not allowed") || message.contains("credential"),
                "{key}: {message}"
            );
        }
        // Words that only look like one stay free.
        check_extra(
            MediaKind::Image,
            "openai",
            &extra(&[
                ("keyframes", json!(2)),
                ("monkey", json!(1)),
                ("donkey-kong", json!(1)),
                ("max_tokens", json!(5)),
                ("author", json!("a")),
                ("hurlStyle", json!(1)),
            ]),
        )
        .unwrap();
    }

    #[test]
    fn protected_keys_match_whatever_the_case() {
        for key in ["Model", "PROMPT", "Voice_Setting.Voice_Id", "Input.prompt"] {
            let message = refused(MediaKind::Audio, "openai", &[(key, json!("x"))]);
            assert!(message.contains("not allowed"), "{key}: {message}");
        }
    }

    #[test]
    fn two_keys_where_one_is_a_dotted_prefix_of_the_other_are_refused() {
        for pair in [
            ["a", "a.b"],
            ["a.b", "a.b.c"],
            ["a", "a.b.c"],
            ["x.y", "x.y.z"],
        ] {
            let message = refused(
                MediaKind::Image,
                "openai",
                &[(pair[0], json!(1)), (pair[1], json!(2))],
            );
            assert!(
                message.contains(pair[0]) && message.contains(pair[1]),
                "{pair:?}: {message}"
            );
        }
        // Names that only start alike, or share a parent, do not overlap.
        let table = extra(&[
            ("a", json!(1)),
            ("ab", json!(2)),
            ("b.c", json!(3)),
            ("b.d", json!(4)),
            ("a-b.c", json!(5)),
        ]);
        check_extra(MediaKind::Image, "openai", &table).unwrap();
        // A table that passes the check always builds a body.
        apply_extra(&mut json!({}), &table).unwrap();
    }

    #[test]
    fn the_size_rules_of_the_table_hold() {
        let many: BTreeMap<String, Value> = (0..=MAX_EXTRA_KEYS)
            .map(|i| (format!("k{i}"), json!(1)))
            .collect();
        assert!(
            check_extra(MediaKind::Image, "openai", &many)
                .unwrap_err()
                .contains("more than 32")
        );
        let mut exact = many;
        exact.pop_last();
        check_extra(MediaKind::Image, "openai", &exact).unwrap();
        let long = "x".repeat(MAX_EXTRA_VALUE_BYTES);
        let message = refused(MediaKind::Image, "openai", &[("big", json!(long))]);
        assert!(message.contains("longer than 256"), "{message}");
        // 254 characters and the two quotes make exactly 256 bytes.
        check_extra(
            MediaKind::Image,
            "openai",
            &extra(&[("edge", json!("x".repeat(MAX_EXTRA_VALUE_BYTES - 2)))]),
        )
        .unwrap();
        check_extra(MediaKind::Image, "openai", &extra(&[("a.b.c", json!(1))])).unwrap();
        let too_long = "k".repeat(65);
        for key in [
            "a.b.c.d",
            "",
            "a..b",
            ".a",
            "a.",
            "has space",
            "é",
            &too_long,
        ] {
            let message = refused(MediaKind::Image, "openai", &[(key, json!(1))]);
            assert!(message.contains("not a field path"), "{key}: {message}");
        }
    }

    #[test]
    fn only_text_numbers_flags_and_lists_of_them_are_values() {
        for (value, ok) in [
            (json!("t"), true),
            (json!(1), true),
            (json!(-1.5), true),
            (json!(false), true),
            (json!([1, "a", true]), true),
            (json!([]), true),
            (json!(null), false),
            (json!({"a": 1}), false),
            (json!([[1]]), false),
            (json!([{"a": 1}]), false),
            (json!("a\nb"), false),
            (json!(["a\u{7}"]), false),
        ] {
            let result = check_extra(MediaKind::Image, "openai", &extra(&[("v", value.clone())]));
            assert_eq!(result.is_ok(), ok, "{value}");
        }
    }

    #[test]
    fn a_key_that_a_typed_option_or_atman_writes_is_refused_and_a_neighbour_is_not() {
        for (kind, api, key) in [
            (MediaKind::Audio, "minimax", "voice_setting.speed"),
            (MediaKind::Audio, "minimax", "voice_setting.emotion"),
            (MediaKind::Audio, "minimax", "language_boost"),
            (MediaKind::Audio, "minimax", "audio_setting"),
            (MediaKind::Audio, "minimax", "audio_setting.format"),
            (MediaKind::Audio, "minimax", "audio_setting.channel"),
            (MediaKind::Audio, "minimax", "output_format"),
            (MediaKind::Audio, "openai", "speed"),
            (MediaKind::Audio, "openai", "instructions"),
            (MediaKind::Image, "openai", "size"),
            (MediaKind::Image, "minimax", "area"),
            (MediaKind::Image, "minimax", "disable_prompt_enhanced"),
        ] {
            let message = refused(kind, api, &[(key, json!(1))]);
            assert!(message.contains("set by"), "{key}: {message}");
        }
        for (kind, api, key) in [
            (MediaKind::Audio, "minimax", "voice_setting.vol"),
            (MediaKind::Audio, "minimax", "audio_setting.bitrate_extra"),
            (MediaKind::Audio, "openai", "pitch"),
            (MediaKind::Image, "minimax", "quality"),
        ] {
            check_extra(kind, api, &extra(&[(key, json!(1))])).unwrap();
        }
    }

    #[test]
    fn extra_keys_merge_into_the_body_and_never_replace_a_field() {
        let mut body = json!({"voice_setting": {"voice_id": "v"}, "model": "m"});
        apply_extra(
            &mut body,
            &extra(&[
                ("voice_setting.vol", json!(2)),
                ("top", json!("x")),
                ("a.b.c", json!(true)),
            ]),
        )
        .unwrap();
        assert_eq!(body["voice_setting"], json!({"voice_id": "v", "vol": 2}));
        assert_eq!(body["top"], "x");
        assert_eq!(body["a"]["b"]["c"], true);
        let before = body.clone();
        for key in [
            "model",
            "voice_setting.voice_id",
            "model.deeper",
            "voice_setting",
        ] {
            let message = apply_extra(&mut body, &extra(&[(key, json!(1))])).unwrap_err();
            assert!(message.contains(key), "{message}");
            assert_eq!(body["model"], "m", "{key}");
        }
        assert_eq!(
            body["voice_setting"]["voice_id"],
            before["voice_setting"]["voice_id"]
        );
    }

    #[test]
    fn the_approval_pieces_are_bounded_and_say_how_long_a_cut_text_was() {
        assert_eq!(options_line(&[]), None);
        assert_eq!(
            options_line(&["ratio 16:9".into(), "tier 2K".into()]).unwrap(),
            "options: ratio 16:9, tier 2K"
        );
        let long = options_line(&["x".repeat(500)]).unwrap();
        assert!(long.chars().count() <= 162, "{}", long.chars().count());
        assert_eq!(model_text("hd"), "\"hd\"");
        let cut = model_text(&"a".repeat(100));
        assert!(cut.contains("(100 characters)") && cut.len() < 80, "{cut}");
        assert!(!model_text("a\nb\u{202e}c").contains(['\n', '\u{202e}']));
        let text = extra_text(&extra(&[("a", json!(1)), ("b", json!("x"))]));
        assert_eq!(text, "extra 2 keys: a=1, b=\"x\"");
        assert!(extra_text(&extra(&[("a", json!(1))])).starts_with("extra 1 key: "));
    }
}
