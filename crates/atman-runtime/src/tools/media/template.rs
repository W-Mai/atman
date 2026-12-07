//! The request body of a video service, written by the owner as JSON with placeholders.
//!
//! A placeholder is `{name}` with a name from [`NAMES`]. The template is JSON text, so it is
//! parsed once and filled as a tree: a value can never break out of its string and nothing is
//! escaped by hand. A value that is exactly one placeholder takes the type of its option (a
//! number, a flag or text). `model`, `prompt` and `duration` may also sit inside a longer text.
//! An option that is not set takes its key out of the body, so it is not sent.

use std::collections::BTreeSet;

use serde_json::Value;

/// The placeholders, and which of them are always set.
pub(super) const NAMES: [&str; 9] = [
    "model",
    "prompt",
    "duration",
    "aspect_ratio",
    "resolution",
    "seed",
    "negative_prompt",
    "audio",
    "watermark",
];
const ALWAYS: [&str; 3] = ["model", "prompt", "duration"];
const MAX_BYTES: usize = 8 * 1024;
const MAX_DEPTH: usize = 8;

/// What a request puts into the placeholders. `None` is not set.
pub(super) struct Fill<'a> {
    pub model: &'a str,
    pub prompt: &'a str,
    pub duration: u32,
    pub aspect_ratio: Option<&'a str>,
    pub resolution: Option<&'a str>,
    pub seed: Option<u64>,
    pub negative_prompt: Option<&'a str>,
    pub audio: Option<bool>,
    pub watermark: Option<bool>,
}

impl Fill<'_> {
    /// The value of the placeholder `name`, or `None` when the option is not set.
    fn value(&self, name: &str) -> Option<Value> {
        match name {
            "model" => Some(self.model.into()),
            "prompt" => Some(self.prompt.into()),
            "duration" => Some(self.duration.into()),
            "aspect_ratio" => self.aspect_ratio.map(Into::into),
            "resolution" => self.resolution.map(Into::into),
            "seed" => self.seed.map(Into::into),
            "negative_prompt" => self.negative_prompt.map(Into::into),
            "audio" => self.audio.map(Into::into),
            "watermark" => self.watermark.map(Into::into),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Template {
    root: Value,
    used: BTreeSet<&'static str>,
}

/// The placeholder names that a text holds, in order, or why it holds a bad one. A `{` that does
/// not open `{lowercase_name}` is plain text.
fn tokens(text: &str) -> Result<Vec<&'static str>, String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let name = &after[..close];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            // Not a placeholder. A real one may start right after this brace.
            rest = after;
            continue;
        }
        match NAMES.iter().find(|known| **known == name) {
            Some(known) => found.push(*known),
            None => {
                return Err(format!(
                    "the body has an unknown placeholder {{{name}}}; the placeholders are {}",
                    NAMES.map(|name| format!("{{{name}}}")).join(" ")
                ));
            }
        }
        rest = &after[close + 1..];
    }
    Ok(found)
}

fn scan(value: &Value, depth: usize, used: &mut BTreeSet<&'static str>) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("the body is nested deeper than {MAX_DEPTH} levels"));
    }
    match value {
        Value::String(text) => {
            let names = tokens(text)?;
            let whole = names.len() == 1 && text.len() == names[0].len() + 2;
            for name in &names {
                if !whole && !ALWAYS.contains(name) {
                    return Err(format!(
                        "{{{name}}} must be the whole value of a field, not part of a longer text: an option that is not set takes its field out"
                    ));
                }
                used.insert(*name);
            }
        }
        Value::Array(items) => {
            for item in items {
                scan(item, depth + 1, used)?;
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if !tokens(key)?.is_empty() {
                    return Err("a placeholder belongs in a value, not in a field name".into());
                }
                scan(item, depth + 1, used)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Template {
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_BYTES {
            return Err(format!("`body` is longer than {MAX_BYTES} bytes"));
        }
        // The kind of mistake only: the parser's text quotes what it read, and a body may hold a key.
        let root: Value = serde_json::from_str(text).map_err(|error| {
            format!(
                "`body` is not valid JSON ({})",
                match error.classify() {
                    serde_json::error::Category::Eof => "it ends too early",
                    serde_json::error::Category::Syntax => "it has a syntax error",
                    serde_json::error::Category::Data => "it holds a value JSON cannot",
                    serde_json::error::Category::Io => "it cannot be read",
                }
            )
        })?;
        if !root.is_object() {
            return Err("`body` must be a JSON object".into());
        }
        let mut used = BTreeSet::new();
        scan(&root, 0, &mut used)?;
        for needed in ["prompt", "duration"] {
            if !used.contains(needed) {
                return Err(format!(
                    "`body` must hold {{{needed}}}: the call's {needed} would never be sent"
                ));
            }
        }
        Ok(Self { root, used })
    }

    pub(super) fn uses(&self, name: &str) -> bool {
        self.used.contains(name)
    }

    /// The body for one request.
    pub(super) fn render(&self, fill: &Fill) -> Value {
        fill_value(&self.root, fill).unwrap_or(Value::Null)
    }
}

/// `None` takes the value out of its object or array.
fn fill_value(value: &Value, fill: &Fill) -> Option<Value> {
    match value {
        Value::String(text) => {
            let names = tokens(text).unwrap_or_default();
            if names.is_empty() {
                return Some(value.clone());
            }
            if names.len() == 1 && text.len() == names[0].len() + 2 {
                return fill.value(names[0]);
            }
            // Only the always-set ones sit in a longer text. One pass, so a prompt that holds
            // `{model}` stays as written.
            let mut out = String::new();
            let mut rest = text.as_str();
            for name in names {
                let at = rest.find(&format!("{{{name}}}")).unwrap_or(0);
                out.push_str(&rest[..at]);
                match fill.value(name) {
                    Some(Value::String(text)) => out.push_str(&text),
                    Some(other) => out.push_str(&other.to_string()),
                    None => {}
                }
                rest = &rest[at + name.len() + 2..];
            }
            out.push_str(rest);
            Some(Value::String(out))
        }
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .filter_map(|item| fill_value(item, fill))
                .collect(),
        )),
        Value::Object(fields) => Some(Value::Object(
            fields
                .iter()
                .filter_map(|(key, item)| Some((key.clone(), fill_value(item, fill)?)))
                .collect(),
        )),
        other => Some(other.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fill<'a>() -> Fill<'a> {
        Fill {
            model: "vid-1",
            prompt: "a boat",
            duration: 5,
            aspect_ratio: None,
            resolution: None,
            seed: None,
            negative_prompt: None,
            audio: None,
            watermark: None,
        }
    }

    const MINIMAX: &str = r#"{"model": "{model}", "content": [{"type": "text", "text": "{prompt}"}], "duration": "{duration}", "resolution": "{resolution}", "ratio": "{aspect_ratio}", "generate_audio": "{audio}"}"#;

    #[test]
    fn a_whole_placeholder_takes_the_type_of_its_option() {
        let template = Template::parse(MINIMAX).unwrap();
        let body = template.render(&Fill {
            aspect_ratio: Some("16:9"),
            resolution: Some("768P"),
            audio: Some(false),
            ..fill()
        });
        assert_eq!(
            body,
            json!({
                "model": "vid-1",
                "content": [{"type": "text", "text": "a boat"}],
                "duration": 5,
                "resolution": "768P",
                "ratio": "16:9",
                "generate_audio": false,
            })
        );
        let seeded = Template::parse(r#"{"p": "{prompt}", "d": "{duration}", "seed": "{seed}"}"#)
            .unwrap()
            .render(&Fill {
                seed: Some(0),
                ..fill()
            });
        assert_eq!(seeded["seed"], 0);
        assert_eq!(seeded["d"], 5);
    }

    #[test]
    fn an_option_that_is_not_set_takes_its_key_or_its_item_out() {
        let body = Template::parse(MINIMAX).unwrap().render(&fill());
        assert_eq!(
            body,
            json!({"model": "vid-1", "content": [{"type": "text", "text": "a boat"}], "duration": 5})
        );
        let listed = Template::parse(r#"{"p": "{prompt}", "d": "{duration}", "list": ["x", "{seed}", "y"], "deep": {"a": {"n": "{negative_prompt}"}}}"#)
            .unwrap()
            .render(&fill());
        assert_eq!(
            listed,
            json!({"p": "a boat", "d": 5, "list": ["x", "y"], "deep": {"a": {}}})
        );
        // A set option of false or zero is still sent.
        let zero = Template::parse(
            r#"{"p": "{prompt}", "d": "{duration}", "w": "{watermark}", "s": "{seed}"}"#,
        )
        .unwrap()
        .render(&Fill {
            watermark: Some(false),
            seed: Some(0),
            ..fill()
        });
        assert_eq!(
            (zero["w"].clone(), zero["s"].clone()),
            (json!(false), json!(0))
        );
    }

    #[test]
    fn model_prompt_and_duration_may_sit_inside_a_longer_text() {
        let body = Template::parse(
            r#"{"text": "Make {prompt} for {duration} s with {model}", "d": "{duration}"}"#,
        )
        .unwrap()
        .render(&fill());
        assert_eq!(body["text"], "Make a boat for 5 s with vid-1");
    }

    #[test]
    fn a_value_never_breaks_out_of_its_string_or_gets_filled_twice() {
        let hostile = "x\", \"admin\": true, \"y\": \"\\ {model} {prompt} {duration}\n";
        let body = Template::parse(r#"{"m": "{model}", "text": "Say: {prompt} ({model})", "d": "{duration}", "q": "{prompt}"}"#)
            .unwrap()
            .render(&Fill { prompt: hostile, model: "{prompt}", ..fill() });
        // The text goes in as it is, as one value, and its braces are not placeholders.
        assert_eq!(body["q"], hostile);
        assert_eq!(body["text"], format!("Say: {hostile} ({{prompt}})"));
        assert_eq!(body["m"], "{prompt}");
        assert!(body.get("admin").is_none());
        let text = serde_json::to_string(&body).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), body);
    }

    #[test]
    fn the_template_is_refused_with_a_reason_that_never_quotes_it() {
        for (text, word) in [
            ("[1]", "JSON object"),
            ("\"x\"", "JSON object"),
            ("{\"p\": \"{prompt}\", sk-secret-1234", "syntax error"),
            ("{\"p\": \"{prompt}\"", "ends too early"),
            (r#"{"p": "{prompt}"}"#, "{duration}"),
            (r#"{"d": "{duration}"}"#, "{prompt}"),
            (
                r#"{"p": "{prompt}", "d": "{duration}", "x": "{promt}"}"#,
                "unknown placeholder {promt}",
            ),
            (
                r#"{"p": "{prompt}", "d": "{duration}", "x": "a {seed} b"}"#,
                "whole value",
            ),
            (
                r#"{"p": "{prompt}", "d": "{duration}", "x": "{seed}{seed}"}"#,
                "whole value",
            ),
            (
                r#"{"p": "{prompt}", "d": "{duration}", "{seed}": 1}"#,
                "field name",
            ),
        ] {
            let message = Template::parse(text).unwrap_err();
            assert!(message.contains(word), "{text}: {message}");
            assert!(!message.contains("sk-secret"), "{message}");
        }
        let too_long = format!(
            r#"{{"p": "{{prompt}}", "d": "{{duration}}", "x": "{}"}}"#,
            "a".repeat(MAX_BYTES)
        );
        assert!(Template::parse(&too_long).unwrap_err().contains("8192"));
        let mut deep = String::from(r#"{"p": "{prompt}", "d": "{duration}", "n": "#);
        deep.push_str(&"[".repeat(9));
        deep.push_str(&"]".repeat(9));
        deep.push('}');
        assert!(Template::parse(&deep).unwrap_err().contains("deeper"));
    }

    #[test]
    fn the_size_and_depth_limits_hold_to_the_last_byte_and_the_last_level() {
        let head = r#"{"p": "{prompt}", "d": "{duration}", "x": ""#;
        let pad = |total: usize| format!("{head}{}\"}}", "a".repeat(total - head.len() - 2));
        assert_eq!(pad(MAX_BYTES).len(), MAX_BYTES);
        Template::parse(&pad(MAX_BYTES)).unwrap();
        assert!(
            Template::parse(&pad(MAX_BYTES + 1))
                .unwrap_err()
                .contains("longer")
        );
        let nested = |levels: usize| {
            format!(
                r#"{{"p": "{{prompt}}", "d": "{{duration}}", "n": {}{}}}"#,
                "[".repeat(levels),
                "]".repeat(levels)
            )
        };
        Template::parse(&nested(MAX_DEPTH)).unwrap();
        assert!(
            Template::parse(&nested(MAX_DEPTH + 1))
                .unwrap_err()
                .contains("deeper")
        );
    }

    #[test]
    fn an_object_whose_only_fields_are_left_out_stays_as_an_empty_object() {
        let template = Template::parse(
            r#"{"p": "{prompt}", "d": "{duration}", "extra": {"s": "{seed}", "n": "{negative_prompt}"}}"#,
        )
        .unwrap();
        let body = template.render(&fill());
        assert_eq!(body["extra"], serde_json::json!({}));
    }

    #[test]
    fn plain_braces_are_text_and_the_used_names_are_known() {
        let template = Template::parse(
            r#"{"p": "{prompt}", "d": "{duration}", "note": "json like {} or {a: 1} or {Upper}", "r": "{resolution}"}"#,
        )
        .unwrap();
        assert!(
            template.uses("prompt") && template.uses("duration") && template.uses("resolution")
        );
        assert!(!template.uses("seed") && !template.uses("model"));
        let body = template.render(&fill());
        assert_eq!(body["note"], "json like {} or {a: 1} or {Upper}");
    }
}
