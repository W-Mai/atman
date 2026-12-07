//! Read and edit the `[media.*]` sections of config.toml with one shared, validated path.
use super::*;
use crate::tools::media::{
    MediaChange, MediaConfig, MediaKind, MediaSection, apply_media_change, check_media,
    check_media_with, media_text, read_sections,
};
use std::collections::BTreeMap;

/// The sections as they stand, without any credential value.
#[derive(Debug, Clone)]
pub struct MediaSettings {
    pub revision: String,
    pub sections: BTreeMap<MediaKind, MediaSection>,
    /// Why media generation would be off now, and keys a save would repair.
    pub problems: Vec<String>,
    /// OpenAI-compatible providers a section may name.
    pub providers: Vec<String>,
}

fn revision(doc: &toml_edit::DocumentMut) -> String {
    // The text may hold a plain key, so the revision must not be an offline verifier of it.
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    blake3::keyed_hash(&KEY, media_text(doc).as_bytes())
        .to_hex()
        .to_string()
}

type Providers = Vec<(String, crate::model_registry::ProviderEntry)>;

/// Every configured provider, so a section that names a disabled or an unsuitable one is refused
/// with the reason registration gives.
fn all_providers(text: &str, doc: &toml_edit::DocumentMut) -> Result<Providers, ConfigError> {
    Ok(model_definitions::parse(text, doc)?
        .unwrap_or_default()
        .providers
        .into_iter()
        .collect())
}

/// The providers a section may name.
fn providers(text: &str, doc: &toml_edit::DocumentMut) -> Result<Providers, ConfigError> {
    Ok(all_providers(text, doc)?
        .into_iter()
        .filter(|(_, entry)| entry.enabled != Some(false) && entry.supports_api_selection())
        .collect())
}

impl ConfigHub {
    pub fn media_settings(&self) -> Result<MediaSettings, ConfigError> {
        let text = self.read_config_toml()?;
        let doc: toml_edit::DocumentMut = text
            .parse()
            .map_err(|_| ConfigError::Invalid("Invalid config.toml".into()))?;
        let (sections, mut problems) = read_sections(&doc);
        if let Err(message) = MediaConfig::from_toml(&text) {
            problems.push(format!("Media generation is off: {message}"));
        }
        let mut providers: Vec<_> = providers(&text, &doc)?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        providers.sort();
        Ok(MediaSettings {
            revision: revision(&doc),
            sections,
            problems,
            providers,
        })
    }

    /// Fenced by the revision the caller read. The new section must pass the checks that decide
    /// whether its tool registers, or nothing is written.
    ///
    /// The returned warnings say why the saved tool would not start in this environment, such as
    /// a key variable that is not set. They never stop the save, because the daemon that runs the
    /// tool may live in another environment.
    pub fn edit_media(
        &self,
        expected_revision: &str,
        change: &MediaChange,
    ) -> Result<Vec<String>, ConfigError> {
        self.edit_media_with(expected_revision, change, &|name| std::env::var(name).ok())
    }

    fn edit_media_with(
        &self,
        expected_revision: &str,
        change: &MediaChange,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<String>, ConfigError> {
        let invalid = |message: String| ConfigError::Invalid(message);
        self.update_config_toml(|doc| {
            let mut warnings = Vec::new();
            if revision(doc) != expected_revision {
                return Err(invalid(
                    "Media settings changed. Reload the page.".to_owned(),
                ));
            }
            apply_media_change(doc, change).map_err(invalid)?;
            if let MediaChange::Save { kind, .. } = change {
                // Another section that is already wrong must not block this one.
                let mut only = toml_edit::DocumentMut::new();
                let mut media = toml_edit::Table::new();
                media.set_implicit(true);
                media.insert(kind.key(), doc["media"][kind.key()].clone());
                only.insert("media", toml_edit::Item::Table(media));
                let config = MediaConfig::from_toml(&only.to_string())
                    .map_err(|message| invalid(format!("Invalid media settings: {message}")))?;
                let providers = all_providers(&doc.to_string(), doc)?;
                check_media(&config, *kind, &providers).map_err(invalid)?;
                if let Err(reason) = check_media_with(&config, *kind, &providers, env) {
                    warnings.push(format!(
                        "Saved, but the {} tool will not start until this is fixed: {reason}.",
                        kind.key()
                    ));
                }
            }
            Ok(warnings)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::media::MediaValue;

    fn hub(text: &str) -> (tempfile::TempDir, ConfigHub) {
        let dir = tempfile::tempdir().unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        std::fs::write(hub.config_toml_path(), text).unwrap();
        (dir, hub)
    }

    fn save(kind: MediaKind, pairs: &[(&str, MediaValue)]) -> MediaChange {
        MediaChange::Save {
            kind,
            values: pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect(),
            clear_api_key: false,
        }
    }

    fn text(value: &str) -> MediaValue {
        MediaValue::Text(value.into())
    }

    #[test]
    fn the_audio_service_type_is_saved_and_checked_like_the_other_fields() {
        let (_dir, hub) = hub("");
        let minimax = |extra: &[(&str, MediaValue)]| {
            let mut pairs = vec![
                ("api", text("minimax")),
                ("model", text("speech-2.8-hd")),
                ("base_url", text("https://api.minimaxi.com/v1")),
            ];
            pairs.extend_from_slice(extra);
            save(MediaKind::Audio, &pairs)
        };
        let revision = hub.media_settings().unwrap().revision;
        // A value that is not a choice and a format that MiniMax lacks are refused.
        let wrong_api = save(
            MediaKind::Audio,
            &[("api", text("other")), ("model", text("m"))],
        );
        assert!(hub.edit_media(&revision, &wrong_api).is_err());
        let error = hub
            .edit_media(&revision, &minimax(&[("format", text("opus"))]))
            .unwrap_err();
        assert!(error.to_string().contains("mp3, wav or flac"), "{error}");
        assert!(hub.edit_media(&revision, &minimax(&[])).unwrap().is_empty());
        let read = hub.media_settings().unwrap();
        assert_eq!(
            read.sections[&MediaKind::Audio].values["api"],
            text("minimax")
        );
        let file = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        assert_eq!(
            MediaConfig::from_toml(&file).unwrap().audio.unwrap().api,
            crate::tools::media::AudioApi::MiniMax
        );
    }

    #[test]
    fn image_options_are_saved_typed_and_refused_with_the_reason_of_the_table() {
        let (_dir, hub) = hub("");
        let lines =
            |items: &[&str]| MediaValue::List(items.iter().map(|i| (*i).to_owned()).collect());
        let image = |extra: &[(&str, MediaValue)]| {
            let mut pairs = vec![
                ("api", text("minimax")),
                ("model", text("MiniMax-H3-Image")),
                ("base_url", text("https://api.minimax.io/v1")),
            ];
            pairs.extend_from_slice(extra);
            save(MediaKind::Image, &pairs)
        };
        let revision = hub.media_settings().unwrap().revision;
        let good = image(&[
            ("aspect_ratio", text("16:9")),
            ("resolution", text("2K")),
            ("output_format", text("jpeg")),
            ("output_compression", MediaValue::Number(100)),
            ("prompt_rewrite", MediaValue::Bool(false)),
            ("extra", lines(&["quality=\"hd\"", "steps=30"])),
        ]);
        assert!(hub.edit_media(&revision, &good).unwrap().is_empty());
        let file = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        for expected in [
            "api = \"minimax\"",
            "resolution = \"2K\"",
            "output_compression = 100",
            "prompt_rewrite = false",
            "extra = { quality = \"hd\", steps = 30 }",
        ] {
            assert!(file.contains(expected), "{expected}\n{file}");
        }
        let read = hub.media_settings().unwrap();
        let values = &read.sections[&MediaKind::Image].values;
        assert_eq!(values["prompt_rewrite"], MediaValue::Bool(false));
        assert_eq!(values["extra"], lines(&["quality=\"hd\"", "steps=30"]));
        let image_config = MediaConfig::from_toml(&file).unwrap().image.unwrap();
        assert_eq!(image_config.output_compression, Some(100));
        // Each refusal comes from the checks of the tool, and nothing is written.
        let revision = read.revision;
        let before = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        for (change, reason) in [
            (
                save(
                    MediaKind::Image,
                    &[
                        ("model", text("m")),
                        ("base_url", text("https://h.example/v1")),
                        ("aspect_ratio", text("16:9")),
                    ],
                ),
                "supported by api = \"minimax\"",
            ),
            (
                image(&[("size", text("1024x1024")), ("aspect_ratio", text("16:9"))]),
                "cannot be sent with",
            ),
            (
                image(&[("output_compression", MediaValue::Number(101))]),
                "between 0 and 100",
            ),
            (image(&[("extra", lines(&["model=\"x\""]))]), "not allowed"),
            (image(&[("extra", lines(&["a=[1, "]))]), "not valid"),
            (image(&[("max_pixels", MediaValue::Number(0))]), "between 1"),
        ] {
            let error = hub.edit_media(&revision, &change).unwrap_err().to_string();
            assert!(error.contains(reason), "{reason}: {error}");
        }
        assert_eq!(
            std::fs::read_to_string(hub.config_toml_path()).unwrap(),
            before
        );
    }

    #[test]
    fn speech_options_are_saved_as_fractions_and_negative_steps() {
        let (_dir, hub) = hub("");
        let audio = |api: &str, extra: &[(&str, MediaValue)]| {
            let mut pairs = vec![
                ("api", text(api)),
                ("model", text("speech-2.8-hd")),
                ("base_url", text("https://api.minimax.io/v1")),
            ];
            pairs.extend_from_slice(extra);
            save(MediaKind::Audio, &pairs)
        };
        let revision = hub.media_settings().unwrap().revision;
        let good = audio(
            "minimax",
            &[
                ("speed", MediaValue::Float(1.25)),
                ("pitch", MediaValue::Int(-2)),
                ("sample_rate", MediaValue::Number(24000)),
                ("language", text("English")),
                (
                    "extra",
                    MediaValue::List(vec!["voice_setting.vol=2".into()]),
                ),
            ],
        );
        hub.edit_media(&revision, &good).unwrap();
        let file = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        for expected in [
            "speed = 1.25",
            "pitch = -2",
            "sample_rate = 24000",
            "extra = { \"voice_setting.vol\" = 2 }",
        ] {
            assert!(file.contains(expected), "{expected}\n{file}");
        }
        let read = hub.media_settings().unwrap();
        let values = &read.sections[&MediaKind::Audio].values;
        assert_eq!(values["speed"], MediaValue::Float(1.25));
        assert_eq!(values["pitch"], MediaValue::Int(-2));
        let revision = read.revision;
        for (change, reason) in [
            (
                audio("minimax", &[("speed", MediaValue::Float(2.5))]),
                "between 0.5 and 2",
            ),
            (
                audio("minimax", &[("pitch", MediaValue::Int(-13))]),
                "between -12 and 12",
            ),
            (
                audio("minimax", &[("pitch", MediaValue::Float(0.5))]),
                "wrong kind",
            ),
            (
                audio("openai", &[("pitch", MediaValue::Int(1))]),
                "supported by api = \"minimax\"",
            ),
            (
                audio("minimax", &[("language", text("en-US"))]),
                "not a tag like en-US",
            ),
        ] {
            let error = hub.edit_media(&revision, &change).unwrap_err().to_string();
            assert!(error.contains(reason), "{reason}: {error}");
        }
    }

    #[test]
    fn a_video_body_template_and_headers_are_saved_and_checked() {
        let (_dir, hub) = hub("");
        let video = |extra: &[(&str, MediaValue)]| {
            let mut pairs = vec![
                ("model", text("MiniMax-H3-Video")),
                ("base_url", text("https://api.minimax.io/v1")),
                ("url_field", text("result.url")),
            ];
            pairs.extend_from_slice(extra);
            save(MediaKind::Video, &pairs)
        };
        let body = r#"{"model": "{model}", "content": [{"type": "text", "text": "{prompt}"}], "duration": "{duration}", "ratio": "{aspect_ratio}", "generate_audio": "{audio}"}"#;
        let lines = |items: &[&str]| {
            MediaValue::List(items.iter().map(|item| (*item).to_owned()).collect())
        };
        let revision = hub.media_settings().unwrap().revision;
        let good = video(&[
            ("body", text(body)),
            ("headers", lines(&["X-DashScope-Async=enable"])),
            ("aspect_ratio", text("16:9")),
            ("audio", MediaValue::Bool(true)),
        ]);
        hub.edit_media(&revision, &good).unwrap();
        let file = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        assert!(file.contains("audio = true"), "{file}");
        assert!(
            file.contains("headers = { X-DashScope-Async = \"enable\" }"),
            "{file}"
        );
        let read = hub.media_settings().unwrap();
        let values = &read.sections[&MediaKind::Video].values;
        assert_eq!(values["body"], text(body));
        assert_eq!(values["headers"], lines(&["X-DashScope-Async=enable"]));
        assert_eq!(values["audio"], MediaValue::Bool(true));
        let revision = read.revision;
        for (change, reason) in [
            (video(&[("aspect_ratio", text("16:9"))]), "set `body`"),
            (
                video(&[("body", text(body)), ("resolution", text("720P"))]),
                "no {resolution}",
            ),
            (
                video(&[("body", text("{\"p\": \"{prompt}\"}"))]),
                "{duration}",
            ),
            (
                video(&[("headers", lines(&["Authorization=x"]))]),
                "may not set",
            ),
            (
                video(&[("headers", lines(&["X-Api-Key=x"]))]),
                "looks like a credential",
            ),
        ] {
            let error = hub.edit_media(&revision, &change).unwrap_err().to_string();
            assert!(error.contains(reason), "{reason}: {error}");
        }
    }

    #[test]
    fn save_round_trips_and_the_daemon_parser_accepts_the_file() {
        let (_dir, hub) = hub(
            "# mine\n[providers.gateway]\nkind = \"openai-compat\"\napi_key = \"k\"\nbase_url = \"https://h.example/v1\"\n\n[web]\nmax_bytes = 10\n",
        );
        let before = hub.media_settings().unwrap();
        assert!(before.sections.is_empty() && before.problems.is_empty());
        assert_eq!(before.providers, ["gateway"]);
        hub.edit_media(
            &before.revision,
            &save(
                MediaKind::Image,
                &[
                    ("provider", text("gateway")),
                    ("model", text("img")),
                    ("max_images_per_call", MediaValue::Number(2)),
                ],
            ),
        )
        .unwrap();
        let after = hub.media_settings().unwrap();
        let image = &after.sections[&MediaKind::Image];
        assert_eq!(image.values["model"], text("img"));
        assert_eq!(image.values["max_images_per_call"], MediaValue::Number(2));
        let written = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        assert!(written.starts_with("# mine\n") && written.contains("max_bytes = 10"));
        let config = hub.media_config().unwrap();
        assert_eq!(config.image.unwrap().max_images_per_call, 2);
        assert!(hub.media_settings().unwrap().problems.is_empty());
    }

    #[test]
    fn a_stale_revision_and_a_bad_section_write_nothing() {
        let (_dir, hub) = hub("[web]\nmax_bytes = 10\n");
        let first = hub.media_settings().unwrap().revision;
        let good = save(
            MediaKind::Audio,
            &[
                ("model", text("tts")),
                ("base_url", text("https://s.example/v1")),
            ],
        );
        let original = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        let stale = hub.edit_media("0".repeat(64).as_str(), &good).unwrap_err();
        assert!(stale.to_string().contains("changed"));
        for bad in [
            save(MediaKind::Audio, &[("model", text("tts"))]),
            save(
                MediaKind::Audio,
                &[
                    ("model", text("tts")),
                    ("base_url", text("http://h.example")),
                ],
            ),
            save(
                MediaKind::Audio,
                &[
                    ("model", text("tts")),
                    ("base_url", text("https://s.example")),
                    ("max_chars_per_call", MediaValue::Number(0)),
                ],
            ),
        ] {
            assert!(hub.edit_media(&first, &bad).is_err());
        }
        assert_eq!(
            std::fs::read_to_string(hub.config_toml_path()).unwrap(),
            original
        );
        assert!(hub.edit_media(&first, &good).unwrap().is_empty());
        // The old revision is spent once the file changed.
        assert!(hub.edit_media(&first, &good).is_err());
    }

    #[test]
    fn a_save_that_cannot_start_here_is_kept_and_comes_back_with_a_warning() {
        let (_dir, hub) = hub("[providers.p]\nkind = \"openai\"\n");
        let none = |_: &str| None;
        let set = |name: &str| (name == "MEDIA_KEY").then(|| "value".to_owned());
        let read = hub.media_settings().unwrap();
        // The variable is not set in this environment: saved, with a plain warning.
        let own = save(
            MediaKind::Audio,
            &[
                ("model", text("tts")),
                ("base_url", text("https://s.example/v1")),
                ("api_key_env", text("MEDIA_KEY")),
            ],
        );
        let warnings = hub.edit_media_with(&read.revision, &own, &none).unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("`MEDIA_KEY` is not set"),
            "{warnings:?}"
        );
        assert!(
            warnings[0].contains("audio tool will not start"),
            "{warnings:?}"
        );
        assert!(
            hub.media_settings()
                .unwrap()
                .sections
                .contains_key(&MediaKind::Audio)
        );
        // The same section with the variable set has nothing to warn about.
        let read = hub.media_settings().unwrap();
        assert!(
            hub.edit_media_with(&read.revision, &own, &set)
                .unwrap()
                .is_empty()
        );
        // A provider with no key at all: saved, with a warning.
        let read = hub.media_settings().unwrap();
        let by_provider = save(
            MediaKind::Image,
            &[("model", text("img")), ("provider", text("p"))],
        );
        let warnings = hub
            .edit_media_with(&read.revision, &by_provider, &none)
            .unwrap();
        assert!(warnings[0].contains("no API key"), "{warnings:?}");
    }

    #[test]
    fn a_disabled_or_unsuitable_provider_is_refused_with_its_own_reason() {
        let (_dir, hub) = hub(
            "[providers.off]\nkind = \"openai\"\nenabled = false\n\n[providers.claude]\nkind = \"anthropic\"\n",
        );
        let read = hub.media_settings().unwrap();
        assert!(read.providers.is_empty());
        let reason = |provider: &str| {
            hub.edit_media(
                &read.revision,
                &save(
                    MediaKind::Image,
                    &[("model", text("m")), ("provider", text(provider))],
                ),
            )
            .unwrap_err()
            .to_string()
        };
        assert!(reason("off").contains("is disabled"), "{}", reason("off"));
        assert!(reason("claude").contains("not an OpenAI-compatible"));
        assert!(reason("nobody").contains("is not configured"));
    }

    #[test]
    fn the_revision_is_keyed_so_it_cannot_confirm_a_guess_of_a_stored_key() {
        let doc: toml_edit::DocumentMut = "[media.image]\nmodel = \"m\"\napi_key = \"k\"\n"
            .parse()
            .unwrap();
        let plain = blake3::hash(media_text(&doc).as_bytes())
            .to_hex()
            .to_string();
        assert_ne!(revision(&doc), plain);
        assert_eq!(revision(&doc), revision(&doc));
    }

    #[test]
    fn removing_a_section_is_fenced_by_the_revision_too() {
        let (_dir, hub) =
            hub("[media.image]\nmodel = \"m\"\nbase_url = \"https://h.example/v1\"\n");
        let remove = MediaChange::Remove {
            kind: MediaKind::Image,
        };
        let original = std::fs::read_to_string(hub.config_toml_path()).unwrap();
        let stale = hub.edit_media(&"0".repeat(64), &remove).unwrap_err();
        assert!(stale.to_string().contains("changed"));
        assert_eq!(
            std::fs::read_to_string(hub.config_toml_path()).unwrap(),
            original
        );
        let read = hub.media_settings().unwrap();
        hub.edit_media(&read.revision, &remove).unwrap();
        assert!(hub.media_settings().unwrap().sections.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_save_keeps_the_mode_of_a_config_file_that_may_hold_a_key() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, hub) = hub("[media.audio]\nmodel = \"m\"\napi_key = \"stored\"\n");
        let path = hub.config_toml_path();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let read = hub.media_settings().unwrap();
        hub.edit_media(
            &read.revision,
            &save(
                MediaKind::Audio,
                &[
                    ("model", text("n")),
                    ("base_url", text("https://s.example/v1")),
                ],
            ),
        )
        .unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("model = \"n\"")
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn a_misspelled_key_is_reported_without_its_value_and_repaired_by_saving() {
        let (_dir, hub) = hub(
            "[media.image]\nmodel = \"m\"\nbase_url = \"https://h.example/v1\"\nmodle = \"sk-leaky-1234\"\n",
        );
        let read = hub.media_settings().unwrap();
        assert!(read.problems.iter().any(|p| p.contains("modle")));
        assert!(!format!("{read:?}").contains("sk-leaky-1234"));
        assert!(hub.media_config().is_err());
        hub.edit_media(
            &read.revision,
            &save(
                MediaKind::Image,
                &[
                    ("model", text("m")),
                    ("base_url", text("https://h.example/v1")),
                ],
            ),
        )
        .unwrap();
        assert!(hub.media_config().unwrap().image.is_some());
        assert!(hub.media_settings().unwrap().problems.is_empty());
    }

    #[test]
    fn another_section_that_is_already_wrong_does_not_block_a_save() {
        let (_dir, hub) = hub("[media.audio]\nmodle = \"x\"\n");
        let read = hub.media_settings().unwrap();
        hub.edit_media(
            &read.revision,
            &save(
                MediaKind::Image,
                &[
                    ("model", text("m")),
                    ("base_url", text("https://h.example/v1")),
                ],
            ),
        )
        .unwrap();
    }
}
