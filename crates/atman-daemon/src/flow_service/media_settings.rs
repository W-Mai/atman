//! The `[media.*]` settings of image, audio and video generation. One read and one edit serve the
//! Flow-scoped methods of the web client and the host-scoped methods of the terminal. A stored
//! plain `api_key` never leaves the config file, and every message passes the redactor.
use super::*;
use atman_proto::media_settings as wire;
use atman_runtime::{
    config_hub::{ConfigError, ConfigHub},
    redact::Redactor,
    tools::media::{self as media, FieldType},
};

const MESSAGE_BYTES: usize = 400;

fn kind(kind: media::MediaKind) -> wire::MediaKind {
    match kind {
        media::MediaKind::Image => wire::MediaKind::Image,
        media::MediaKind::Audio => wire::MediaKind::Audio,
        media::MediaKind::Video => wire::MediaKind::Video,
    }
}

fn runtime_kind(kind: wire::MediaKind) -> media::MediaKind {
    match kind {
        wire::MediaKind::Image => media::MediaKind::Image,
        wire::MediaKind::Audio => media::MediaKind::Audio,
        wire::MediaKind::Video => media::MediaKind::Video,
    }
}

fn value(value: media::MediaValue) -> wire::MediaValue {
    match value {
        media::MediaValue::Number(number) => wire::MediaValue::Number(number as f64),
        media::MediaValue::Int(number) => wire::MediaValue::Number(number as f64),
        media::MediaValue::Float(number) => wire::MediaValue::Number(number),
        media::MediaValue::Bool(flag) => wire::MediaValue::Bool(flag),
        media::MediaValue::Text(text) => wire::MediaValue::Text(text),
        media::MediaValue::List(items) => wire::MediaValue::List(items),
    }
}

/// The largest whole number a JSON number holds exactly.
const EXACT: f64 = 9_007_199_254_740_992.0;

/// A whole number is a count (or a step when it is negative); anything else is a fraction.
fn runtime_value(value: wire::MediaValue) -> media::MediaValue {
    match value {
        wire::MediaValue::Number(number)
            if number.fract() == 0.0 && (0.0..=EXACT).contains(&number) =>
        {
            media::MediaValue::Number(number as u64)
        }
        wire::MediaValue::Number(number) if number.fract() == 0.0 && number.abs() <= EXACT => {
            media::MediaValue::Int(number as i64)
        }
        wire::MediaValue::Number(number) => media::MediaValue::Float(number),
        wire::MediaValue::Bool(flag) => media::MediaValue::Bool(flag),
        wire::MediaValue::Text(text) => media::MediaValue::Text(text),
        wire::MediaValue::List(items) => media::MediaValue::List(items),
    }
}

fn values(
    values: impl IntoIterator<Item = (String, media::MediaValue)>,
) -> std::collections::BTreeMap<String, wire::MediaValue> {
    values.into_iter().map(|(k, v)| (k, value(v))).collect()
}

fn field(spec: media::FieldSpec) -> wire::MediaField {
    let (field_type, choices) = match spec.field {
        FieldType::Text => (wire::MediaFieldType::Text, vec![]),
        FieldType::Number => (wire::MediaFieldType::Number, vec![]),
        FieldType::List => (wire::MediaFieldType::List, vec![]),
        FieldType::Int => (wire::MediaFieldType::Int, vec![]),
        FieldType::Float => (wire::MediaFieldType::Float, vec![]),
        FieldType::Bool => (wire::MediaFieldType::Bool, vec![]),
        FieldType::Map | FieldType::TextMap => (wire::MediaFieldType::Map, vec![]),
        FieldType::Choice(choices) => (
            wire::MediaFieldType::Choice,
            choices.iter().map(|c| (*c).to_owned()).collect(),
        ),
    };
    wire::MediaField {
        key: spec.key.into(),
        label: spec.label.into(),
        group: spec.group.into(),
        field_type,
        choices,
        required: spec.required,
        default: spec.default.map(Into::into),
        min: spec.range.map(|(min, _)| min),
        max: spec.range.map(|(_, max)| max),
        help: spec.help.into(),
    }
}

/// One line, bounded, with anything that looks like a credential masked.
fn masked(message: &str) -> String {
    let (mut shown, cut) =
        atman_runtime::presentation::masked_line(message, MESSAGE_BYTES, &Redactor::builtin());
    if cut {
        shown.push('…');
    }
    shown
}

fn config_error(error: ConfigError) -> anyhow::Error {
    match error {
        ConfigError::Parse(_) => anyhow::anyhow!("Invalid config.toml"),
        error => anyhow::anyhow!(masked(&error.to_string())),
    }
}

pub(super) async fn read_catalog(hub: ConfigHub, scope: String) -> Result<wire::MediaCatalog> {
    let settings = tokio::task::spawn_blocking(move || hub.media_settings())
        .await?
        .map_err(config_error)?;
    let sections = media::MediaKind::ALL
        .into_iter()
        .map(|k| {
            let section = settings.sections.get(&k);
            wire::MediaSectionView {
                kind: kind(k),
                fields: k.fields().into_iter().map(field).collect(),
                configured: section.is_some(),
                values: section
                    .map(|s| values(s.values.clone()))
                    .unwrap_or_default(),
                has_api_key: section.is_some_and(|s| s.has_api_key),
            }
        })
        .collect();
    Ok(wire::MediaCatalog {
        scope,
        revision: settings.revision,
        problems: settings.problems.iter().map(|p| masked(p)).collect(),
        providers: settings.providers,
        sections,
        video_example: values(media::video_example()),
    })
}

pub(super) async fn apply_edit(
    hub: ConfigHub,
    revision: String,
    change: wire::MediaChange,
) -> Result<Vec<String>> {
    let change = match change {
        wire::MediaChange::Save {
            kind,
            values,
            clear_api_key,
        } => media::MediaChange::Save {
            kind: runtime_kind(kind),
            values: values
                .into_iter()
                .map(|(key, v)| (key, runtime_value(v)))
                .collect(),
            clear_api_key,
        },
        wire::MediaChange::Remove { kind } => media::MediaChange::Remove {
            kind: runtime_kind(kind),
        },
    };
    let warnings = tokio::task::spawn_blocking(move || hub.edit_media(&revision, &change))
        .await?
        .map_err(config_error)?;
    Ok(warnings.iter().map(|w| masked(w)).collect())
}

pub(super) async fn page(
    service: &SessionService,
    request: wire::MediaSettingsQuery,
) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    let catalog = read_catalog(hub, scope).await?;
    Ok(serde_json::to_value(wire::MediaSettingsPage {
        flow: request.flow,
        catalog,
    })?)
}

pub(super) async fn edit(
    service: &SessionService,
    request: wire::MediaSettingsEdit,
) -> Result<Value> {
    let (hub, scope, _) = config_scope(service, &request.flow).await?;
    anyhow::ensure!(scope == request.scope, "Configuration source changed");
    let kind = request.change.kind();
    let warnings = apply_edit(hub, request.revision, request.change).await?;
    Ok(serde_json::to_value(wire::MediaSettingsReceipt {
        flow: request.flow,
        scope,
        kind,
        warnings,
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reasons_of_the_options_are_not_hidden_by_the_mask() {
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        std::fs::write(hub.config_toml_path(), "").unwrap();
        let revision = hub.media_settings().unwrap().revision;
        let lines = |text: &str| media::MediaValue::List(vec![text.to_owned()]);
        let text = |value: &str| media::MediaValue::Text(value.to_owned());
        for (field, value, shown) in [
            (
                "headers",
                lines("Authorization=x"),
                "may not set `Authorization`",
            ),
            ("headers", lines("X-Api-Key=x"), "looks like a credential"),
            ("extra", lines("api_key=x"), "looks like a credential"),
        ] {
            let mut values = std::collections::BTreeMap::from([
                ("model".to_owned(), text("m")),
                ("base_url".to_owned(), text("https://h.example/v1")),
                (field.to_owned(), value),
            ]);
            let kind = if field == "headers" {
                media::MediaKind::Video
            } else {
                media::MediaKind::Image
            };
            if kind == media::MediaKind::Video {
                values.insert("url_field".to_owned(), text("result.url"));
            }
            let error = hub
                .edit_media(
                    &revision,
                    &media::MediaChange::Save {
                        kind,
                        values,
                        clear_api_key: false,
                    },
                )
                .unwrap_err();
            let shown_text = config_error(error).to_string();
            assert!(
                shown_text.contains(shown) && !shown_text.contains('•'),
                "{shown_text}"
            );
        }
    }

    #[test]
    fn a_field_carries_its_range_and_its_kind_to_the_pages() {
        let find = |kind: media::MediaKind, key: &str| {
            field(
                kind.fields()
                    .into_iter()
                    .find(|spec| spec.key == key)
                    .unwrap(),
            )
        };
        let speed = find(media::MediaKind::Audio, "speed");
        assert_eq!(speed.field_type, wire::MediaFieldType::Float);
        assert_eq!((speed.min, speed.max), (Some(0.5), Some(2.0)));
        let pitch = find(media::MediaKind::Audio, "pitch");
        assert_eq!(pitch.field_type, wire::MediaFieldType::Int);
        assert_eq!((pitch.min, pitch.max), (Some(-12.0), Some(12.0)));
        assert_eq!(
            find(media::MediaKind::Image, "prompt_rewrite").field_type,
            wire::MediaFieldType::Bool
        );
        assert_eq!(
            find(media::MediaKind::Image, "extra").field_type,
            wire::MediaFieldType::Map
        );
        let model = find(media::MediaKind::Image, "model");
        assert_eq!((model.min, model.max), (None, None));
    }

    #[test]
    fn a_wire_number_is_a_count_a_step_or_a_fraction_and_comes_back_the_same() {
        use media::MediaValue as Runtime;
        for (wire_value, runtime) in [
            (wire::MediaValue::Number(5000.0), Runtime::Number(5000)),
            (wire::MediaValue::Number(0.0), Runtime::Number(0)),
            (wire::MediaValue::Number(-3.0), Runtime::Int(-3)),
            (wire::MediaValue::Number(1.25), Runtime::Float(1.25)),
            (wire::MediaValue::Number(-0.5), Runtime::Float(-0.5)),
            (wire::MediaValue::Bool(true), Runtime::Bool(true)),
        ] {
            assert_eq!(runtime_value(wire_value.clone()), runtime);
            assert_eq!(value(runtime), wire_value);
        }
        // A number too large to be exact is not turned into a count.
        assert!(matches!(
            runtime_value(wire::MediaValue::Number(1e300)),
            Runtime::Float(_)
        ));
    }

    #[test]
    fn messages_are_masked_and_bounded() {
        let shown = masked(&format!("bad value sk-{} here", "Zq7Xw9".repeat(8)));
        assert!(!shown.contains("Zq7Xw9Zq7Xw9"), "{shown}");
        assert!(masked(&"x ".repeat(1000)).len() <= MESSAGE_BYTES + 4);
    }

    #[test]
    fn an_error_of_the_config_goes_through_the_mask() {
        let key = format!("sk-{}", "Zq7Xw9".repeat(8));
        let shown = config_error(ConfigError::Invalid(format!("bad {key} here"))).to_string();
        assert!(!shown.contains("Zq7Xw9Zq7Xw9"), "{shown}");
    }

    #[tokio::test]
    async fn problems_go_through_the_mask() {
        let key = format!("sk-{}", "Zq7Xw9".repeat(8));
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        // A key written where a setting name belongs is named in the problem for that line.
        std::fs::write(
            hub.config_toml_path(),
            format!(
                "[media.image]\nmodel = \"m\"\nbase_url = \"https://h.example/v1\"\n{key} = 1\n"
            ),
        )
        .unwrap();
        let catalog = read_catalog(hub.clone(), "scope".into()).await.unwrap();
        assert!(!catalog.problems.is_empty());
        let shown = catalog.problems.join("\n");
        assert!(!shown.contains("Zq7Xw9Zq7Xw9"), "{shown}");
    }

    #[tokio::test]
    async fn the_catalog_never_carries_the_stored_key() {
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        std::fs::write(
            hub.config_toml_path(),
            "[media.image]\nmodel = \"m\"\nbase_url = \"https://h.example/v1\"\napi_key = \"sk-live-secret-0123456789\"\n",
        )
        .unwrap();
        let catalog = read_catalog(hub, "scope".into()).await.unwrap();
        let text = serde_json::to_string(&catalog).unwrap();
        assert!(!text.contains("sk-live-secret"), "{text}");
        let image = &catalog.sections[0];
        assert!(image.has_api_key && image.configured);
        assert_eq!(catalog.sections.len(), 3);
    }
}
