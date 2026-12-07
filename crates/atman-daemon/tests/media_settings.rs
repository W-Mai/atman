//! Media settings are for the operator only, never carry a stored key, and refuse bad input.

use std::sync::Arc;

use atman_daemon::{DaemonState, dispatch, dispatch_as, edit_host_media, read_host_settings};
use atman_proto::{
    JsonRpcRequest,
    hosts::{HostSettingsPage, HostSettingsSection, ReadHostSettingsRequest},
    media_settings::{EditHostMediaRequest, MediaChange, MediaKind, MediaValue},
    methods,
};
use atman_runtime::config_hub::ConfigHub;
use serde_json::json;

const STORED_KEY: &str = "sk-live-secret-0123456789";

fn hub(directory: &std::path::Path) -> ConfigHub {
    let hub = ConfigHub::from_config_dir(directory);
    std::fs::write(
        hub.config_toml_path(),
        format!(
            "# mine\n[web]\nmax_bytes = 10\n\n[media.image]\nmodel = \"m\"\nbase_url = \"https://h.example/v1\"\napi_key = \"{STORED_KEY}\"\n"
        ),
    )
    .unwrap();
    hub
}

async fn catalog(hub: &ConfigHub) -> atman_proto::media_settings::MediaCatalog {
    match read_host_settings(
        hub.clone(),
        ReadHostSettingsRequest {
            section: HostSettingsSection::Media,
            query: String::new(),
            offset: 0,
        },
    )
    .await
    .unwrap()
    {
        HostSettingsPage::Media { catalog } => catalog,
        _ => panic!("expected the media page"),
    }
}

fn save(values: &[(&str, &str)]) -> MediaChange {
    MediaChange::Save {
        kind: MediaKind::Audio,
        values: values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), MediaValue::Text((*value).to_owned())))
            .collect(),
        clear_api_key: false,
    }
}

#[tokio::test]
async fn a_paired_device_or_any_other_principal_reaches_no_media_settings_method() {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(DaemonState::new(directory.path().join("unopened")));
    let flow = json!({"session_id": uuid::Uuid::now_v7(), "instance_id": uuid::Uuid::now_v7()});
    let scope = "a".repeat(64);
    for (method, params) in [
        (methods::FLOW_MEDIA_SETTINGS, json!({"flow": flow})),
        (
            methods::FLOW_MEDIA_SETTINGS_EDIT,
            json!({"flow": flow, "scope": scope, "revision": scope,
                   "change": {"action": "remove", "kind": "image"}}),
        ),
        (
            methods::HOST_MEDIA_EDIT,
            json!({"scope": scope, "revision": scope,
                   "change": {"action": "remove", "kind": "image"}}),
        ),
        (
            methods::HOST_SETTINGS,
            json!({"section": "media", "query": "", "offset": 0}),
        ),
    ] {
        let reply = dispatch_as(
            state.clone(),
            JsonRpcRequest::new(1, method, params),
            "paired-device",
        )
        .await;
        let error = reply.error.unwrap_or_else(|| panic!("{method} answered"));
        assert!(
            error.message.contains("permission denied"),
            "{method}: {}",
            error.message
        );
    }
}

#[tokio::test]
async fn the_page_has_every_field_and_never_the_stored_key() {
    let directory = tempfile::tempdir().unwrap();
    let hub = hub(directory.path());
    let catalog = catalog(&hub).await;
    assert!(
        !serde_json::to_string(&catalog)
            .unwrap()
            .contains(STORED_KEY)
    );
    assert_eq!(catalog.sections.len(), 3);
    let image = &catalog.sections[0];
    assert!(image.configured && image.has_api_key);
    assert!(
        image
            .fields
            .iter()
            .any(|field| field.key == "model" && field.required)
    );
    assert!(!image.fields.iter().any(|field| field.key == "api_key"));
    assert!(!catalog.sections[2].configured);
}

#[tokio::test]
async fn an_edit_for_another_configuration_or_with_a_malformed_fence_is_refused_before_it_writes() {
    let directory = tempfile::tempdir().unwrap();
    let hub = hub(directory.path());
    let read = catalog(&hub).await;
    let before = std::fs::read_to_string(hub.config_toml_path()).unwrap();
    let request = |scope: &str, revision: &str| EditHostMediaRequest {
        scope: scope.to_owned(),
        revision: revision.to_owned(),
        change: save(&[("model", "tts"), ("base_url", "https://s.example/v1")]),
    };
    // Another configuration (right length, wrong value), and a scope or revision of the wrong length.
    for (scope, revision, expected) in [
        (
            "a".repeat(64),
            read.revision.clone(),
            "Configuration source changed",
        ),
        (
            read.scope.clone(),
            "r".repeat(63),
            "Invalid media settings revision",
        ),
        (
            "s".repeat(63),
            read.revision.clone(),
            "Invalid media settings revision",
        ),
        (
            String::new(),
            String::new(),
            "Invalid media settings revision",
        ),
    ] {
        let error = edit_host_media(hub.clone(), request(&scope, &revision)).await;
        let message = error.unwrap_err().to_string();
        assert!(message.contains(expected), "{message}");
    }
    assert_eq!(
        std::fs::read_to_string(hub.config_toml_path()).unwrap(),
        before
    );
    // The Flow-scoped edit checks the same fence before it looks for the Flow.
    let state = Arc::new(DaemonState::new(directory.path().join("unopened")));
    let flow = json!({"session_id": uuid::Uuid::now_v7(), "instance_id": uuid::Uuid::now_v7()});
    for (scope, revision) in [
        ("s".repeat(63), "r".repeat(64)),
        ("s".repeat(64), "r".repeat(63)),
    ] {
        let reply = dispatch(
            state.clone(),
            JsonRpcRequest::new(
                1,
                methods::FLOW_MEDIA_SETTINGS_EDIT,
                json!({"flow": flow, "scope": scope, "revision": revision,
                       "change": {"action": "remove", "kind": "image"}}),
            ),
        )
        .await;
        let error = reply.error.expect("a malformed fence is refused");
        assert!(
            error.message.contains("Invalid media settings revision"),
            "{}",
            error.message
        );
    }
}

#[tokio::test]
async fn a_key_variable_that_is_not_set_is_saved_with_a_warning_that_names_it() {
    let directory = tempfile::tempdir().unwrap();
    let hub = hub(directory.path());
    let read = catalog(&hub).await;
    let variable = "ATMAN_MEDIA_TEST_VARIABLE_THAT_IS_NOT_SET";
    assert!(std::env::var_os(variable).is_none());
    let receipt = edit_host_media(
        hub.clone(),
        EditHostMediaRequest {
            scope: read.scope.clone(),
            revision: read.revision.clone(),
            change: save(&[
                ("model", "tts"),
                ("base_url", "https://s.example/v1"),
                ("api_key_env", variable),
            ]),
        },
    )
    .await
    .unwrap();
    assert_eq!(receipt.warnings.len(), 1, "{:?}", receipt.warnings);
    assert!(receipt.warnings[0].contains(variable));
    assert!(receipt.warnings[0].contains("audio tool will not start"));
    // The save happened.
    assert!(hub.media_config().unwrap().audio.is_some());
}

#[tokio::test]
async fn an_edit_is_fenced_validated_and_keeps_other_text() {
    let directory = tempfile::tempdir().unwrap();
    let hub = hub(directory.path());
    let read = catalog(&hub).await;
    let request = |revision: &str, change| EditHostMediaRequest {
        scope: read.scope.clone(),
        revision: revision.to_owned(),
        change,
    };
    let good = save(&[("model", "tts"), ("base_url", "https://s.example/v1")]);
    // A stale revision, a plain-http host and a bad choice write nothing.
    let stale = edit_host_media(hub.clone(), request(&"0".repeat(64), good.clone())).await;
    assert!(stale.unwrap_err().to_string().contains("changed"));
    for bad in [
        save(&[("model", "tts"), ("base_url", "http://s.example/v1")]),
        save(&[
            ("model", "tts"),
            ("base_url", "https://s.example/v1"),
            ("format", "ogg"),
        ]),
        save(&[
            ("model", "tts"),
            ("base_url", "https://s.example/v1"),
            ("api_key_env", STORED_KEY),
        ]),
    ] {
        let error = edit_host_media(hub.clone(), request(&read.revision, bad)).await;
        let message = error.unwrap_err().to_string();
        assert!(!message.contains(STORED_KEY), "{message}");
    }
    let before = std::fs::read_to_string(hub.config_toml_path()).unwrap();
    assert!(!before.contains("tts"));
    let receipt = edit_host_media(hub.clone(), request(&read.revision, good))
        .await
        .unwrap();
    assert_eq!(receipt.kind, MediaKind::Audio);
    assert!(receipt.warnings.is_empty(), "{:?}", receipt.warnings);
    let after = std::fs::read_to_string(hub.config_toml_path()).unwrap();
    assert!(after.starts_with("# mine\n") && after.contains("max_bytes = 10"));
    assert!(
        after.contains(STORED_KEY),
        "the stored key stays in the file"
    );
    assert!(hub.media_config().unwrap().audio.is_some());
}
