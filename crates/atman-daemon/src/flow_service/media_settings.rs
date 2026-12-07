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
        media::MediaValue::Number(number) => wire::MediaValue::Number(number),
        media::MediaValue::Text(text) => wire::MediaValue::Text(text),
        media::MediaValue::List(items) => wire::MediaValue::List(items),
    }
}

fn runtime_value(value: wire::MediaValue) -> media::MediaValue {
    match value {
        wire::MediaValue::Number(number) => media::MediaValue::Number(number),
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
