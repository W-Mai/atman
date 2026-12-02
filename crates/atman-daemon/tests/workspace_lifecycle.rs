use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use atman_daemon::{DaemonState, dispatch, run::RunLauncher};
use atman_proto::{JsonRpcRequest, SessionStatus, methods};
use atman_runtime::git_workspace::{WorkspaceManager, WorkspaceState};
use serde_json::{Value, json};

const DAEMON_GENERATION: &str = "daemon-s7-generation";

#[tokio::test(flavor = "multi_thread")]
async fn launcher_runs_child_flow_in_dirty_managed_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let project_root = tmp.path().join("project");
    let config_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "[trust]\nmode = \"reckless\"\n",
    )
    .unwrap();
    init_repo(&project_root);

    let child_path = project_root.join("child.at");
    std::fs::write(
        &child_path,
        r#"flow child() -> string {
    fs.write(path: "child.txt", content: "written in managed workspace\n")
    return "done"
}
"#,
    )
    .unwrap();
    let child_ref = format!("{}@child", child_path.display());
    let root_path = project_root.join("root.at");
    std::fs::write(
        &root_path,
        format!(
            r#"flow root() -> string {{
    inventory = flow.instances()
    return flow.spawn(flow: {child_ref:?}, spawn_token: inventory.spawn_token, async: false, workspace: "auto")
}}
"#
        ),
    )
    .unwrap();

    let state = Arc::new(DaemonState::new_with_generation(
        data_dir.clone(),
        DAEMON_GENERATION.into(),
    ));
    let launcher = RunLauncher::new(project_root.clone(), Some(config_dir), None).unwrap();
    let spawned = launcher
        .spawn(state.clone(), root_path.to_str().unwrap(), Vec::new())
        .await
        .unwrap();

    let flow = json!({"session_id": spawned.session_id, "instance_id": spawned.instance_id});
    let completed = wait_completion(&state, &flow, None).await;
    assert_eq!(
        completed["last_completion"]["result"]["value"]["value"],
        "done"
    );
    let listed = state.list_sessions().await.unwrap();
    assert_eq!(
        listed
            .iter()
            .find(|s| s.id == spawned.session_id)
            .unwrap()
            .status,
        SessionStatus::Idle
    );

    assert!(
        !project_root.join("child.txt").exists(),
        "relative child write escaped into the main checkout"
    );
    let records = WorkspaceManager::at(&project_root, None)
        .unwrap()
        .list()
        .unwrap();
    assert_eq!(records.len(), 1, "expected exactly one child workspace");
    let record = &records[0];
    assert_eq!(
        record.owner_session.as_deref(),
        Some(spawned.session_id.to_string().as_str())
    );
    let child_instance_id = record.owner_flow.as_deref().expect("workspace owner flow");
    uuid::Uuid::parse_str(child_instance_id)
        .expect("owner flow is a runtime-generated FlowInstanceId");
    assert_ne!(child_instance_id, spawned.instance_id.to_string());
    assert_eq!(record.lifecycle_state(), WorkspaceState::Bound);
    assert!(record.is_instance_bound());
    assert!(
        record.lease.is_none(),
        "persistent workspace must not depend on a process lease"
    );
    assert!(record.worktree_path.exists(), "dirty worktree was removed");
    assert_eq!(
        std::fs::read_to_string(record.worktree_path.join("child.txt")).unwrap(),
        "written in managed workspace\n"
    );

    let child = json!({"session_id": spawned.session_id, "instance_id": child_instance_id});
    let child_before = wait_completion(&state, &child, None).await;
    assert_eq!(
        child_before["last_completion"]["result"]["value"]["value"],
        "done"
    );
    assert!(
        !state
            .sessions_root()
            .join(spawned.session_id.to_string())
            .join("events.jsonl")
            .exists()
    );
    let original = rpc(
        &state,
        methods::FLOW_EVENTS,
        json!({"flow": child, "limit": 100}),
    )
    .await;
    state.shutdown().await.unwrap();
    assert!(record.worktree_path.exists());
    std::fs::remove_file(&child_path).unwrap();
    std::fs::remove_file(&root_path).unwrap();
    let reopened = Arc::new(DaemonState::new(data_dir));
    rpc(
        &reopened,
        methods::SESSION_OPEN,
        json!({"session_id": spawned.session_id}),
    )
    .await;
    assert_eq!(
        rpc(
            &reopened,
            methods::FLOW_EVENTS,
            json!({"flow": child, "limit": 100})
        )
        .await,
        original
    );
    rpc(&reopened, methods::FLOW_BIND, json!({"flow": child})).await;
    rpc(&reopened, methods::FLOW_INVOKE, json!({"flow": child, "request_id": uuid::Uuid::now_v7(), "arguments": {}, "invocation": {}})).await;
    let second = wait_completion(
        &reopened,
        &child,
        Some(&child_before["last_completion"]["lease"]["turn"]),
    )
    .await;
    assert_eq!(
        second["last_completion"]["result"]["value"]["value"],
        "done"
    );
    assert_ne!(
        second["last_completion"]["lease"]["run"],
        child_before["last_completion"]["lease"]["run"]
    );
    assert_eq!(
        WorkspaceManager::at(&project_root, None)
            .unwrap()
            .get(&record.id)
            .unwrap(),
        *record
    );
    assert!(!project_root.join("child.txt").exists());
    reopened.shutdown().await.unwrap();
}

async fn rpc(state: &Arc<DaemonState>, method: &str, params: Value) -> Value {
    let response = dispatch(state.clone(), JsonRpcRequest::new(1, method, params)).await;
    assert!(response.error.is_none(), "{method}: {:?}", response.error);
    response.result.unwrap()
}

async fn wait_completion(
    state: &Arc<DaemonState>,
    flow: &Value,
    previous: Option<&Value>,
) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let view = rpc(state, methods::FLOW_GET, json!({"flow": flow})).await;
            let completion = &view["last_completion"];
            if !completion.is_null() && previous != Some(&completion["lease"]["turn"]) {
                assert_eq!(completion["result"]["kind"], "returned", "{view}");
                return view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("persistent entry should complete")
}

fn init_repo(path: &Path) {
    git(path, &["init", "-q"]);
    git(path, &["config", "user.name", "Atman Test"]);
    git(path, &["config", "user.email", "atman@example.invalid"]);
    git(path, &["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "committed\n").unwrap();
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-q", "-m", "initial"]);
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn worktree_panel_refuses_stale_removal_and_applies_observed_retention() {
    worktree_registry_review(false).await;
}

#[tokio::test]
async fn worktree_panel_uses_configured_bare_storage_for_project_and_session() {
    worktree_registry_review(true).await;
}

async fn worktree_registry_review(bare: bool) {
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().canonicalize().unwrap();
    let checkout = fixture.join("repository");
    std::fs::create_dir(&checkout).unwrap();
    init_repo(&checkout);
    let data = fixture.join("data");
    let config = fixture.join("config");
    std::fs::create_dir(&config).unwrap();
    let (root, external) = if bare {
        let root = fixture.join("repository.git");
        git(
            &fixture,
            &["clone", "--bare", "repository", "repository.git"],
        );
        let external = fixture.join("managed");
        std::fs::create_dir(&external).unwrap();
        std::fs::write(
            config.join("config.toml"),
            format!(
                "[workspace.bare_roots]\n{} = {}\n",
                serde_json::to_string(&root).unwrap(),
                serde_json::to_string(&external).unwrap(),
            ),
        )
        .unwrap();
        (root, Some(external))
    } else {
        (checkout, None)
    };
    let storage = external.as_deref().unwrap_or(&root);
    let projects = atman_runtime::project_catalog::ProjectCatalogStore::new(&data);
    let project = projects.register(&root, chrono::Utc::now()).unwrap();
    let workspace = WorkspaceManager::at(&root, external.as_deref())
        .unwrap()
        .create(
            "web-review",
            Some("web-review"),
            Some("HEAD"),
            true,
            None,
            None,
        )
        .unwrap();
    let session_root = if bare {
        &workspace.worktree_path
    } else {
        &root
    };
    let linked_project = bare.then(|| projects.register(session_root, chrono::Utc::now()).unwrap());
    let state = Arc::new(DaemonState::new(data));
    state.set_launcher(Arc::new(
        RunLauncher::new(root.clone(), Some(config), None).unwrap(),
    ));
    let session = uuid::Uuid::now_v7();
    let opened = rpc(
        &state,
        methods::SESSION_CREATE,
        json!({
            "session_id": session, "project_root": session_root, "title": "Worktree review",
        }),
    )
    .await;
    let flow = rpc(
        &state,
        methods::SESSION_BOOTSTRAP,
        json!({
            "session_id": session, "expected_catalog": opened["catalog"],
        }),
    )
    .await["flow"]
        .clone();
    let source = json!({"kind": "project", "fingerprint": project.fingerprint});
    let session_source = json!({"kind":"session", "session_id": session});
    let directory = rpc(&state, methods::WORKTREE_DIRECTORY, json!({"flow": flow})).await;
    assert!(
        directory["errors"].as_array().unwrap().is_empty(),
        "{directory}"
    );
    let linked_source =
        linked_project.map(|project| json!({"kind":"project", "fingerprint": project.fingerprint}));
    for target in [&source, &session_source]
        .into_iter()
        .chain(linked_source.iter())
    {
        let location = directory["locations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|location| &location["source"] == target)
            .unwrap();
        assert_eq!(location["repository"], root.display().to_string());
        assert_eq!(location["storage"], storage.display().to_string());
    }
    let request = json!({"flow": flow, "source": source});
    let page = rpc(&state, methods::WORKTREE_REGISTRY, request.clone()).await;
    assert_eq!(page["entries"][0]["id"], workspace.id);
    let session_page = rpc(
        &state,
        methods::WORKTREE_REGISTRY,
        json!({"flow":flow, "source":session_source}),
    )
    .await;
    assert_eq!(page["entries"], session_page["entries"]);
    if let Some(source) = linked_source {
        let linked = rpc(
            &state,
            methods::WORKTREE_REGISTRY,
            json!({"flow":flow, "source":source}),
        )
        .await;
        assert_eq!(page["entries"], linked["entries"]);
    }
    let observation = &session_page["entries"][0]["observed"];
    let marked = rpc(
        &state,
        methods::WORKTREE_CHANGE,
        json!({
            "flow": flow, "source": session_source, "id": workspace.id, "observed": observation,
            "change": {"kind":"retain", "retained":true}
        }),
    )
    .await;
    assert_eq!(marked["retained"], true);
    let page = rpc(&state, methods::WORKTREE_REGISTRY, request).await;
    std::fs::write(workspace.worktree_path.join("uncommitted.txt"), "keep").unwrap();
    let remove = dispatch(state.clone(), JsonRpcRequest::new(1, methods::WORKTREE_CHANGE, json!({
        "flow": flow, "source": source, "id": workspace.id, "observed": page["entries"][0]["observed"],
        "change": {"kind":"release", "force":true}
    }))).await;
    assert!(remove.error.is_some());
    assert_eq!(
        std::fs::read_to_string(workspace.worktree_path.join("uncommitted.txt")).unwrap(),
        "keep"
    );
    #[cfg(unix)]
    if bare {
        let registry = storage.join(".atman/workspaces.json");
        let redirected = fixture.join("redirected.json");
        std::fs::rename(&registry, &redirected).unwrap();
        std::os::unix::fs::symlink(&redirected, &registry).unwrap();
        let read = dispatch(
            state.clone(),
            JsonRpcRequest::new(
                1,
                methods::WORKTREE_REGISTRY,
                json!({
                    "flow": flow, "source":source,
                }),
            ),
        )
        .await;
        assert!(
            read.error
                .is_some_and(|error| error.message.contains("redirected path"))
        );
        std::fs::remove_file(&registry).unwrap();
        std::fs::rename(&redirected, &registry).unwrap();
    }
    state.shutdown().await.unwrap();
}
