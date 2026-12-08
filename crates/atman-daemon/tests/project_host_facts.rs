use std::sync::Arc;

use atman_daemon::{DaemonState, dispatch, dispatch_as, run::RunLauncher};
use atman_proto::{
    JsonRpcRequest, methods,
    projects::{EditProjectResponse, ProjectListEntry, ProjectListPage, SetProjectPinnedResponse},
    settings::ProjectStorageScope,
};
use atman_runtime::{
    config_hub::ConfigHub,
    project_catalog::{ProjectCatalogStore, ProjectRecord},
    storage::StorageScope,
};
use serde_json::{Value, json};

struct Fixture {
    _root: tempfile::TempDir,
    state: Arc<DaemonState>,
    available: ProjectRecord,
    local: ProjectRecord,
    gone: ProjectRecord,
    broken: ProjectRecord,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let (data, config) = (base.join("data"), base.join("config"));
    std::fs::create_dir_all(&config).unwrap();
    let state = Arc::new(DaemonState::new(data.clone()));
    // The host's own configuration directory: never the real one of whoever runs the test.
    state.set_launcher(Arc::new(
        RunLauncher::new(config.clone(), Some(config.clone()), None).unwrap(),
    ));
    let store = ProjectCatalogStore::new(&data);
    let hub = ConfigHub::from_config_dir(&config);
    let now = chrono::Utc::now();
    let make = |name: &str| {
        let path = base.join(name);
        std::fs::create_dir(&path).unwrap();
        (store.register(&path, now).unwrap(), path)
    };
    let (available, _) = make("available");
    let (local, local_path) = make("local");
    hub.set_project_storage_scope(&local_path, StorageScope::Local)
        .unwrap();
    let (gone, gone_path) = make("gone");
    std::fs::remove_dir(&gone_path).unwrap();
    let (broken, broken_path) = make("broken");
    std::fs::create_dir(broken_path.join(".atman")).unwrap();
    std::fs::write(broken_path.join(".atman/config.toml"), "scope = [").unwrap();
    Fixture {
        _root: root,
        state,
        available,
        local,
        gone,
        broken,
    }
}

async fn call(state: &Arc<DaemonState>, method: &str, params: Value) -> Value {
    // The shared read pool of this process answers "busy; retry" while another test uses it: that is its contract.
    for _ in 0..50 {
        let reply = dispatch(
            state.clone(),
            JsonRpcRequest::new(1, method, params.clone()),
        )
        .await;
        match reply.error {
            Some(error) if error.message.contains("busy") => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await
            }
            Some(error) => panic!("{method}: {error:?}"),
            None => return reply.result.unwrap(),
        }
    }
    panic!("{method}: still busy")
}

fn facts(entry: &ProjectListEntry) -> (Option<bool>, Option<ProjectStorageScope>) {
    (entry.path_available, entry.storage_scope)
}

fn expected(fixture: &Fixture, fingerprint: &str) -> (Option<bool>, Option<ProjectStorageScope>) {
    if fingerprint == fixture.available.fingerprint {
        (Some(true), Some(ProjectStorageScope::Global))
    } else if fingerprint == fixture.local.fingerprint {
        (Some(true), Some(ProjectStorageScope::Local))
    } else if fingerprint == fixture.gone.fingerprint {
        (Some(false), Some(ProjectStorageScope::Global))
    } else if fingerprint == fixture.broken.fingerprint {
        // A configuration that cannot be read has no scope; the directory is still there.
        (Some(true), None)
    } else {
        panic!("unexpected project {fingerprint}")
    }
}

#[tokio::test]
async fn the_directory_the_list_and_a_pin_receipt_carry_the_path_check_and_the_storage_scope() {
    let fixture = fixture();
    let state = &fixture.state;
    let directory = call(
        state,
        methods::PROJECT_DIRECTORY,
        json!({"target": {"kind": "projects"}}),
    )
    .await;
    let groups = directory["page"]["rows"]["projects"].as_array().unwrap();
    assert_eq!(groups.len(), 4);
    for group in groups {
        let record: ProjectListEntry = serde_json::from_value(group["record"].clone()).unwrap();
        assert_eq!(facts(&record), expected(&fixture, &record.fingerprint));
    }

    let list: ProjectListPage =
        serde_json::from_value(call(state, methods::PROJECT_LIST, json!({})).await).unwrap();
    assert_eq!(list.projects.len(), 4);
    for entry in &list.projects {
        assert_eq!(facts(entry), expected(&fixture, &entry.fingerprint));
    }

    // The receipt of a write replaces the card in the browser, so it must say the same as a read.
    let receipt: SetProjectPinnedResponse = serde_json::from_value(
        call(
            state,
            methods::PROJECT_SET_PINNED,
            json!({"fingerprint": fixture.gone.fingerprint, "expected_revision": list.revision, "pinned": true}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(
        facts(&receipt.project),
        expected(&fixture, &fixture.gone.fingerprint)
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_directory_that_disappears_is_reported_missing_on_the_next_refresh() {
    let fixture = fixture();
    let state = &fixture.state;
    let query = json!({"target": {"kind": "projects"}, "refresh": true});
    let path = |value: &Value, fingerprint: &str| {
        value["page"]["rows"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| group["record"]["fingerprint"] == fingerprint)
            .map(|group| group["record"]["path_available"].clone())
    };
    let before = call(state, methods::PROJECT_DIRECTORY, query.clone()).await;
    assert_eq!(
        path(&before, &fixture.available.fingerprint),
        Some(json!(true))
    );
    std::fs::remove_dir(&fixture.available.root).unwrap();
    let after = call(state, methods::PROJECT_DIRECTORY, query).await;
    assert_eq!(
        path(&after, &fixture.available.fingerprint),
        Some(json!(false))
    );
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_paired_device_or_any_other_principal_reads_none_of_it() {
    let fixture = fixture();
    let state = &fixture.state;
    let fingerprint = &fixture.available.fingerprint;
    let revision = "0".repeat(64);
    for (method, params) in [
        (
            methods::PROJECT_DIRECTORY,
            json!({"target": {"kind": "projects"}}),
        ),
        (methods::PROJECT_LIST, json!({})),
        (
            methods::PROJECT_SET_PINNED,
            json!({"fingerprint": fingerprint, "expected_revision": revision, "pinned": true}),
        ),
        (
            methods::PROJECT_EDIT,
            json!({"fingerprint": fingerprint, "expected_revision": revision, "change": {"kind": "delete"}}),
        ),
    ] {
        for principal in ["paired-device", "unknown"] {
            let reply = dispatch_as(
                state.clone(),
                JsonRpcRequest::new(1, method, params.clone()),
                principal,
            )
            .await;
            assert!(reply.result.is_none(), "{method} for {principal}");
            assert!(
                reply.error.unwrap().message.contains("permission denied"),
                "{method} for {principal}"
            );
        }
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_edit_receipt_carries_the_path_check_and_the_storage_scope() {
    let fixture = fixture();
    let state = &fixture.state;
    let list: ProjectListPage =
        serde_json::from_value(call(state, methods::PROJECT_LIST, json!({})).await).unwrap();
    let mut revision = list.revision;
    // One project whose directory is there with a local scope, one whose directory is gone.
    for project in [&fixture.local, &fixture.gone] {
        let receipt: EditProjectResponse = serde_json::from_value(
            call(
                state,
                methods::PROJECT_EDIT,
                json!({"fingerprint": project.fingerprint, "expected_revision": revision,
                    "change": {"kind": "set_archived", "archived": true}}),
            )
            .await,
        )
        .unwrap();
        let shown = receipt
            .project
            .expect("an archived project is still listed");
        assert!(shown.archived);
        assert_eq!(
            facts(&shown),
            expected(&fixture, &project.fingerprint),
            "{}",
            project.fingerprint
        );
        revision = receipt.revision;
    }
    state.shutdown().await.unwrap();
}
