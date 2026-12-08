use std::{sync::Arc, time::Duration};

use atman_daemon::{DaemonState, dispatch, dispatch_as, run::RunLauncher};
use atman_proto::{JsonRpcRequest, methods};
use serde_json::{Value, json};
use uuid::Uuid;

async fn rpc(state: &Arc<DaemonState>, method: &str, params: Value) -> Value {
    // The shared read pool answers "busy; retry" while another test in this process uses it.
    for _ in 0..50 {
        let response = dispatch(
            state.clone(),
            JsonRpcRequest::new(1, method, params.clone()),
        )
        .await;
        match response.error {
            Some(error) if error.message.contains("busy") => {
                tokio::time::sleep(Duration::from_millis(20)).await
            }
            Some(error) => panic!("{method}: {error:?}"),
            None => return response.result.unwrap(),
        }
    }
    panic!("{method}: still busy")
}

/// A Session in `dir` whose only Flow has finished one turn, so the host holds it loaded with `goal`.
async fn finished_session(dir: &tempfile::TempDir, goal: &str) -> (Arc<DaemonState>, Uuid) {
    finished_session_with(dir, goal, "").await
}

/// The same, with `extra` appended to the Session's `config.toml`.
async fn finished_session_with(
    dir: &tempfile::TempDir,
    goal: &str,
    extra: &str,
) -> (Arc<DaemonState>, Uuid) {
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        format!("[trust]\nmode = \"reckless\"\n{extra}"),
    )
    .unwrap();
    let state = Arc::new(DaemonState::new(dir.path().join("data")));
    state.set_launcher(Arc::new(
        RunLauncher::new(dir.path().to_path_buf(), Some(config), None).unwrap(),
    ));
    let id = Uuid::now_v7();
    let session = rpc(
        &state,
        methods::SESSION_CREATE,
        json!({"session_id": id, "title": "Goal session", "project_root": dir.path()}),
    )
    .await;
    let path = dir.path().join("main.at");
    std::fs::write(
        &path,
        "flow main(label: string) -> string { return final.answer(message: label) }",
    )
    .unwrap();
    let flow = json!({"session_id": id, "instance_id": Uuid::now_v7()});
    rpc(
        &state,
        methods::FLOW_LAUNCH,
        json!({"flow": flow, "request_id": Uuid::now_v7(), "expected_catalog_sequence": session["catalog"]["sequence"],
            "path": path, "entry": "main", "arguments": {"label": "first"}, "invocation": {"effort": "high"},
            "initial_goal": goal}),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let view = rpc(&state, methods::FLOW_GET, json!({"flow": flow})).await;
            if !view["last_completion"].is_null() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the entry should complete");
    (state, id)
}

/// Both reads of the directory that can carry a Session's goal: the Sessions a project row lists,
/// and a page of that project's Sessions.
async fn goals(state: &Arc<DaemonState>, root: &std::path::Path, id: Uuid) -> (Value, Value) {
    let projects = rpc(
        state,
        methods::PROJECT_DIRECTORY,
        json!({"target": {"kind": "projects"}, "refresh": true}),
    )
    .await;
    let group = projects["page"]["rows"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["project_root"] == json!(root))
        .expect("the project of the Session is listed");
    let listed = group["preview"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(id))
        .unwrap()
        .clone();
    let page = rpc(
        state,
        methods::PROJECT_DIRECTORY,
        json!({"target": {"kind": "sessions", "project_root": root}}),
    )
    .await;
    let row = page["page"]["rows"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(id))
        .unwrap()
        .clone();
    (listed["goal"].clone(), row["goal"].clone())
}

#[tokio::test]
async fn a_loaded_session_shows_its_goal_masked_and_bounded_and_a_closed_one_shows_none() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let secret = "sk-abcdefghijklmnop1234567890";
    let goal = format!(
        "Ship the release with API_KEY=abc123 and {secret}. {} END",
        "word ".repeat(400)
    );
    let (state, id) = finished_session(&dir, &goal).await;

    let (listed, paged) = goals(&state, &root, id).await;
    assert_eq!(listed, paged);
    let shown = listed.as_str().expect("a loaded Session has its goal");
    assert!(
        shown.starts_with("Ship the release with API_KEY="),
        "{shown}"
    );
    assert!(shown.chars().count() <= 512, "{}", shown.chars().count());
    assert!(!shown.contains("END"), "the head of the goal is kept");
    for hidden in ["abc123", "abcdefghijklmnop"] {
        assert!(!shown.contains(hidden), "{hidden} in {shown}");
    }
    assert!(
        shown.contains(atman_runtime::presentation::HIDDEN),
        "{shown}"
    );

    // Nobody loads the Session after a restart: the host does not open its journal to find a goal.
    state.shutdown().await.unwrap();
    let restarted = Arc::new(DaemonState::new(dir.path().join("data")));
    let (listed, paged) = goals(&restarted, &root, id).await;
    assert!(listed.is_null() && paged.is_null(), "{listed} {paged}");
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_paired_device_reads_no_goal() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _) = finished_session(&dir, "A private goal").await;
    for principal in ["paired-device", "unknown"] {
        let reply = dispatch_as(
            state.clone(),
            JsonRpcRequest::new(
                1,
                methods::PROJECT_DIRECTORY,
                json!({"target": {"kind": "projects"}}),
            ),
            principal,
        )
        .await;
        assert!(reply.result.is_none(), "{principal}");
        assert!(reply.error.unwrap().message.contains("permission denied"));
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_pattern_from_the_session_config_masks_the_goal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // Only the Flow's own redactor knows this shape: the built-in patterns leave it as it is.
    let (state, id) = finished_session_with(
        &dir,
        "Rotate TOKEN-8675309 before Friday",
        "[redact]\nenabled = true\ncustom_patterns = [{ kind = 'sample', regex = 'TOKEN-[0-9]+' }]\n",
    )
    .await;
    let (listed, paged) = goals(&state, &root, id).await;
    for shown in [&listed, &paged] {
        let shown = shown.as_str().expect("a loaded Session has its goal");
        assert!(!shown.contains("8675309"), "{shown}");
        assert!(shown.contains("<REDACTED:sample>"), "{shown}");
        assert!(shown.starts_with("Rotate "), "{shown}");
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_secret_across_the_cut_leaves_no_part_of_it_in_the_goal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    // The secret starts at character 505 and ends after the 512 the answer keeps: cutting before
    // masking would show its first characters.
    let goal = format!("{}sk-abcdefghijklmnop1234567890 end", "word ".repeat(101));
    assert_eq!(goal.find("sk-"), Some(505));
    let (state, id) = finished_session(&dir, &goal).await;
    let (listed, paged) = goals(&state, &root, id).await;
    for shown in [&listed, &paged] {
        let shown = shown.as_str().expect("a loaded Session has its goal");
        assert!(shown.chars().count() <= 512, "{}", shown.chars().count());
        assert!(shown.starts_with("word word"), "{shown}");
        assert!(shown.contains("<REDACT"), "{shown}");
        for part in ["sk-", "abcd"] {
            assert!(!shown.contains(part), "{part} in {shown}");
        }
    }
    state.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_goal_with_nothing_left_after_cleaning_shows_none() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (state, id) = finished_session(&dir, "\u{1b}[31m\u{1b}[0m\u{7}").await;
    let (listed, paged) = goals(&state, &root, id).await;
    assert!(listed.is_null() && paged.is_null(), "{listed} {paged}");
    state.shutdown().await.unwrap();
}
