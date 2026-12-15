use std::process::Command;

fn atman_binary() -> String {
    env!("CARGO_BIN_EXE_atman").to_string()
}

fn atman_command() -> Command {
    thread_local! {
        static CONFIG: tempfile::TempDir = tempfile::tempdir().unwrap();
    }
    let mut command = Command::new(atman_binary());
    CONFIG.with(|config| {
        command
            .env("ATMAN_CONFIG_DIR", config.path())
            .env("ATMAN_DATA_DIR", config.path().join("data"));
    });
    command.env("ATMAN_DISABLE_MIGRATION", "1");
    command
}

#[test]
fn version_subcommand_prints_semver() {
    let out = atman_command()
        .arg("version")
        .output()
        .expect("run atman version");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("atman v"));
}

#[test]
fn managed_run_waits_for_child_results_after_its_final_answer() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), "[trust]\nmode = \"reckless\"\n").unwrap();
    std::fs::write(dir.path().join("child.at"), r#"flow child(prompt: string) -> string {
        contract { invocation { goal: true, user_message: prompt } }
        sleep(ms: 150)
        memory.goal.set(text: "deliver the delayed result")
        goal = memory.goal.get()
        memory.goal.pause(goal_id: goal.goal.id, expected_revision: goal.goal.revision, reason: "completed", summary: "Delivered")
        return final.answer(message: "delayed child delivery")
    }"#).unwrap();
    std::fs::write(dir.path().join("branch.at"), r#"flow branch(prompt: string) -> string {
        contract { invocation { goal: true, user_message: prompt } }
        when prompt == "work" {
            inventory = flow.instances()
            flow.spawn(flow: "child.at", spawn_token: inventory.spawn_token, arguments: {prompt: "leaf"})
            memory.goal.set(text: "forward child results")
            goal = memory.goal.get()
            memory.goal.pause(goal_id: goal.goal.id, expected_revision: goal.goal.revision, reason: "completed", summary: "Turn delivered")
            return final.answer(message: "branch waiting")
        }
        return final.answer(message: "branch processed: " + prompt)
    }"#).unwrap();
    std::fs::write(dir.path().join("main.at"), r#"flow main(prompt: string) -> string {
        contract { invocation { goal: true, user_message: prompt } }
        when prompt == "start" {
            inventory = flow.instances()
            flow.spawn(flow: "branch.at", spawn_token: inventory.spawn_token, arguments: {prompt: "work"})
        }
        goal = memory.goal.get()
        when goal.goal {
            memory.goal.pause(goal_id: goal.goal.id, expected_revision: goal.goal.revision, reason: "completed", summary: "Turn delivered")
        }
        return final.answer(message: prompt)
    }"#).unwrap();
    let mut child = atman_command()
        .current_dir(dir.path())
        .env("ATMAN_CONFIG_DIR", &config)
        .env("ATMAN_DATA_DIR", dir.path().join("data"))
        .args(["run", "main.at", "prompt=start"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "managed run did not exit: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("delayed child delivery"), "{stdout}");
    assert!(stdout.contains("branch processed:"), "{stdout}");
}

#[test]
fn run_executes_pure_flow_and_prints_return_value() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let data = dir.path().join("data");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(config.join("hooks.at"), r#"
        on session.start { memory.todo.set(where: "startup", why: "container", how: "hook", expected_result: "once") }
        on session.end { memory.todo.set(where: "unexpected shutdown", why: "container", how: "hook", expected_result: "never") }
    "#).unwrap();
    let flow_path = dir.path().join("hello.at");
    std::fs::write(
        &flow_path,
        r#"flow greet(who: string) -> string {
    return "hi " + who
}
"#,
    )
    .unwrap();
    let out = atman_command()
        .env("ATMAN_CONFIG_DIR", &config)
        .env("ATMAN_DATA_DIR", &data)
        .arg("run")
        .arg(&flow_path)
        .arg("who=atman")
        .output()
        .expect("run atman run");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi atman");
    let root = atman_runtime::flow_store::RuntimeStore::open(&data).unwrap();
    let id = atman_runtime::flow_store::RuntimeStore::session_ids(&data).unwrap()[0];
    assert!(String::from_utf8_lossy(&out.stderr).contains(&format!("atman --continue {id}")));
    let rejected = atman_command()
        .env("ATMAN_CONFIG_DIR", &config)
        .env("ATMAN_DATA_DIR", &data)
        .arg("run")
        .arg(&flow_path)
        .args(["--continue", &id.to_string(), "who=atman"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert_eq!(
        atman_runtime::flow_store::RuntimeStore::session_ids(&data).unwrap(),
        vec![id]
    );
    let session = root.open_session(id).unwrap();
    let instance = session.projection().default_flow.clone().unwrap();
    let flow = session.open_flow(&instance).unwrap();
    assert_eq!(flow.planning().todos.len(), 1);
    assert_eq!(flow.planning().todos[0].where_, "startup");
}

#[test]
fn run_preserves_path_arguments_and_explicit_invocation_settings_without_retaining_ephemeral_history()
 {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("typed.at");
    std::fs::write(&source, "flow main(p: path, paths: [path], meta: {root: path}) -> string { return env(\"effort\") + \":\" + p + \":\" + paths[0] + \":\" + meta.root }\n").unwrap();
    let data = dir.path().join("data");
    let output = atman_command()
        .env("ATMAN_DATA_DIR", &data)
        .args(["run", "--ephemeral", "--reasoning", "high"])
        .arg(&source)
        .args([
            "p=src/main.rs",
            "paths=[\"src/lib.rs\"]",
            "meta={\"root\":\"src\"}",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "high:src/main.rs:src/lib.rs:src"
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("atman --continue"));
    assert!(
        atman_runtime::flow_store::RuntimeStore::session_ids(&data)
            .unwrap()
            .is_empty()
    );
    assert!(!data.join("sessions").exists());
}

#[test]
fn run_persists_events_and_logs_tail_reads_them() {
    let data = tempfile::tempdir().unwrap();
    let flow_dir = tempfile::tempdir().unwrap();
    let flow_path = flow_dir.path().join("hello.at");
    std::fs::write(
        &flow_path,
        r#"flow hello() -> string {
    return "hi persist"
}
"#,
    )
    .unwrap();

    let run = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .arg("run")
        .arg(&flow_path)
        .output()
        .expect("run");
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "hi persist");

    let sessions = data.path().join("runtime-v1/sessions");
    let dirs: Vec<_> = std::fs::read_dir(&sessions)
        .expect("sessions dir")
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(dirs.len(), 1);
    let sid = dirs[0].file_name().into_string().unwrap();

    let tail = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .args(["logs", "tail", &sid])
        .output()
        .expect("logs tail");
    assert!(
        tail.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&tail.stderr)
    );
    let stdout = String::from_utf8_lossy(&tail.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    let updates: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for expected in [
        "activated",
        "input_committed",
        "execution_events",
        "turn_completed",
    ] {
        assert!(
            updates
                .iter()
                .any(|update| update["update"]["type"] == expected),
            "missing {expected}: {stdout}"
        );
    }
    assert!(
        !data.path().join("sessions").exists(),
        "new runs must not create a legacy session writer"
    );
    for args in [
        vec!["logs", "tail"],
        vec!["cost", &sid],
        vec!["cost"],
        vec!["cost", "--all"],
    ] {
        let output = atman_command()
            .env("ATMAN_DATA_DIR", data.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn session_list_prints_persistent_rows_sorted_by_mtime() {
    let data = tempfile::tempdir().unwrap();
    let flow_dir = tempfile::tempdir().unwrap();
    let flow_path = flow_dir.path().join("s.at");
    std::fs::write(&flow_path, "flow s() -> Int { return 1 }\n").unwrap();

    for _ in 0..2 {
        atman_command()
            .current_dir(flow_dir.path())
            .env("ATMAN_DATA_DIR", data.path())
            .arg("run")
            .arg(&flow_path)
            .output()
            .unwrap();
    }

    let out = atman_command()
        .current_dir(flow_dir.path())
        .env("ATMAN_DATA_DIR", data.path())
        .args(["session", "list"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("Persistent sessions"));
    assert!(lines[1].contains("session_id"));
    assert!(lines[2].split_whitespace().next() > lines[3].split_whitespace().next());
}

#[test]
fn session_show_prints_the_persistent_flow_binding() {
    let data = tempfile::tempdir().unwrap();
    let flow_dir = tempfile::tempdir().unwrap();
    let flow_path = flow_dir.path().join("s.at");
    std::fs::write(&flow_path, "flow s() -> Int { return 1 }\n").unwrap();
    atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .arg("run")
        .arg(&flow_path)
        .output()
        .unwrap();

    let sid = std::fs::read_dir(data.path().join("runtime-v1/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name()
        .into_string()
        .unwrap();

    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .args(["session", "show", &sid])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("layout:     persistent"), "{stdout}");
    assert!(stdout.contains("flows:      1"), "{stdout}");
    assert!(stdout.contains("default:"), "{stdout}");
}

#[test]
fn cost_aggregates_llm_calls_from_session() {
    let data = tempfile::tempdir().unwrap();
    let flow_dir = tempfile::tempdir().unwrap();
    let flow_path = flow_dir.path().join("c.at");
    std::fs::write(
        &flow_path,
        r#"flow c(q: string) -> string {
    return llm.call(model: "mock", prompt: q)
}
"#,
    )
    .unwrap();

    atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .arg("run")
        .arg("--mock")
        .arg(&flow_path)
        .arg("q=hi")
        .output()
        .unwrap();

    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .arg("cost")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("total llm_calls: 1"));
    assert!(stdout.contains("mock"));
}

#[test]
fn repl_runs_boot_flow_at_startup() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("on_session_start.at"),
        r#"flow boot() -> string {
    return final.answer(message: "boot ok")
}
"#,
    )
    .unwrap();

    let child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("boot ok"), "stdout: {stdout}");
}

#[test]
fn repl_fires_dsl_on_session_start_body_at_startup() {
    use atman_runtime::flow_store::RuntimeStore;
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(cfg.path().join("lifecycle.at"), r#"on session.start {
        memory.todo.set(where: "boot", why: "dsl lifecycle", how: "on session.start", expected_result: "todo persisted")
    }"#).unwrap();
    std::fs::write(
        cfg.path().join("on_session_start.at"),
        "flow start() -> string { return final.answer(message: \"boot ready\") }",
    )
    .unwrap();
    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("boot ready"));
    let store = RuntimeStore::open(data.path()).unwrap();
    let id = RuntimeStore::session_ids(data.path()).unwrap()[0];
    let session = store.open_session(id).unwrap();
    let flow = session
        .open_flow(session.projection().default_flow.as_ref().unwrap())
        .unwrap();
    assert_eq!(flow.planning().todos.len(), 1);
    assert_eq!(flow.planning().todos[0].where_, "boot");
    assert_eq!(flow.planning().todos[0].why, "dsl lifecycle");
    drop(flow);
    drop(session);
    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .args(["--continue", &id.to_string()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b":todo list\n:todo done 0\n:todo list\n:exit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("boot"), "{text}");
    let session = store.open_session(id).unwrap();
    let flow = session
        .open_flow(session.projection().default_flow.as_ref().unwrap())
        .unwrap();
    assert_eq!(flow.planning().todos.len(), 1);
    assert_eq!(
        flow.planning().todos[0].status,
        atman_runtime::memory::todo::TodoStatus::Done
    );
    assert!(!data.path().join("sessions").exists());
}

#[test]
fn repl_route_dsl_dispatches_by_prefix() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let cmd_dir = cfg.path().join("commands");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("greet.at"),
        r#"flow greet(who: string) -> string {
    return final.answer(message: "hi " + who)
}
"#,
    )
    .unwrap();
    std::fs::write(
        cfg.path().join("routes.at"),
        r#"route "hello" { flow: greet }
flow greet(who: string) -> string {
    return final.answer(message: "hi " + who)
}
"#,
    )
    .unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"hello atman\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("hi atman"),
        "expected 'hi atman' in stdout. stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn repl_route_dsl_dispatches_default_route() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let cmd_dir = cfg.path().join("commands");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("fallback.at"),
        r#"flow fallback(message: string) -> string {
    return final.answer(message: "default: " + message)
}
"#,
    )
    .unwrap();
    std::fs::write(
        cfg.path().join("routes.at"),
        "default_route { flow: fallback }\n",
    )
    .unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"plain question\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("default: plain question"),
        "stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn repl_slash_command_runs_flow_from_config_dir() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let cmd_dir = cfg.path().join("commands");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("greet.at"),
        r#"flow greet(who: string) -> string {
    return final.answer(message: "hi " + who)
}
"#,
    )
    .unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"/greet atman\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stdout.matches("hi atman").count(), 1, "stdout: {stdout}");
    assert!(!stdout.contains("[atman] hi atman"), "stdout: {stdout}");
}

#[test]
fn repl_slash_command_unknown_reports_error() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"/missing\n:exit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(output.contains("no such command"), "output: {output}");
}

#[test]
fn repl_help_and_exit_via_stdin() {
    let data = tempfile::tempdir().unwrap();
    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let stdin = child.stdin.as_mut().unwrap();
    stdin.write_all(b":help\n:session\n:exit\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(":help"));
    assert!(stdout.contains("Session "));
}

#[test]
fn doctor_reports_paths_and_provider_marks() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .arg("doctor")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("atman v"));
    assert!(stdout.contains("data_dir:"));
    assert!(stdout.contains("providers:"));
}

#[test]
fn session_gc_removes_only_empty_sessions() {
    let data = tempfile::tempdir().unwrap();
    let sessions = data.path().join("sessions");
    let empty = sessions.join("019f0000-empty");
    let full = sessions.join("019f0000-full");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&full).unwrap();
    std::fs::write(empty.join("events.jsonl"), "").unwrap();
    std::fs::write(full.join("events.jsonl"), "{\"type\":\"flow_start\"}\n").unwrap();

    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .args(["session", "gc"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("removed 1"));
    assert!(!empty.exists());
    assert!(full.exists());
}

#[test]
fn logs_tail_without_session_id_uses_latest() {
    let data = tempfile::tempdir().unwrap();
    let flow_dir = tempfile::tempdir().unwrap();
    let flow_path = flow_dir.path().join("hi.at");
    std::fs::write(&flow_path, "flow hi() -> Int { return 1 }\n").unwrap();

    atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .arg("run")
        .arg(&flow_path)
        .output()
        .expect("run");

    let tail = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .args(["logs", "tail"])
        .output()
        .expect("logs tail");
    assert!(tail.status.success());
    let stdout = String::from_utf8_lossy(&tail.stdout);
    assert!(stdout.contains("\"type\":\"flow_start\""));
}

#[test]
fn run_reports_error_and_exits_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let flow_path = dir.path().join("bad.at");
    std::fs::write(
        &flow_path,
        r#"flow oops() -> Int {
    return missing
}
"#,
    )
    .unwrap();
    let out = atman_command()
        .arg("run")
        .arg(&flow_path)
        .output()
        .expect("run atman run");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("missing"));
}

#[test]
fn repl_attach_list_shows_pending_paths() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let img = data.path().join("a.png");
    std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let script = format!(":attach {}\n:attach list\n:exit\n", img.display());
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("a.png"), "stdout: {stdout}");
}

#[test]
fn monitor_serves_sessions_and_events_over_http() {
    let data = tempfile::tempdir().unwrap();
    let sessions = data.path().join("sessions");
    let sid = "019f2800-0000-7000-8000-000000000001";
    let dir = sessions.join(sid);
    std::fs::create_dir_all(&dir).unwrap();
    let ev = "{\"type\":\"flow_start\",\"run_id\":\"r1\",\"flow_name\":\"demo\",\"ts\":\"2026-07-03T00:00:00Z\"}\n{\"type\":\"flow_end\",\"run_id\":\"r1\",\"flow_name\":\"demo\",\"status\":{\"kind\":\"ok\"},\"ts\":\"2026-07-03T00:00:01Z\"}\n";
    std::fs::write(dir.join("events.jsonl"), ev).unwrap();
    let source = data.path().join("monitor.at");
    std::fs::write(&source, "flow main() -> string { return \"recorded\" }").unwrap();
    let run = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .arg("run")
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let persistent = atman_runtime::flow_store::RuntimeStore::session_ids(data.path()).unwrap()[0];

    let port = 65_000 + (std::process::id() % 500) as u16;
    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .args(["monitor", "--port", &port.to_string()])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    let base = format!("http://127.0.0.1:{port}");
    let sessions_url = format!("{base}/api/sessions");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let sessions_resp = loop {
        let response = std::process::Command::new("curl")
            .args(["-s", &sessions_url])
            .output()
            .expect("curl sessions");
        if response.status.success() {
            break response;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "monitor did not become ready before timeout"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let events_resp = std::process::Command::new("curl")
        .args(["-s", &format!("{base}/api/sessions/{sid}/events")])
        .output()
        .expect("curl events");
    let index_resp = std::process::Command::new("curl")
        .args(["-s", &format!("{base}/")])
        .output()
        .expect("curl index");
    let persistent_events = Command::new("curl")
        .args(["-s", &format!("{base}/api/sessions/{persistent}/events")])
        .output()
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();

    let sessions_body = String::from_utf8_lossy(&sessions_resp.stdout);
    assert!(
        sessions_body.contains(&persistent.to_string()),
        "{sessions_body}"
    );
    assert!(String::from_utf8_lossy(&persistent_events.stdout).contains("input_committed"));
    assert!(
        sessions_body.contains(sid),
        "sessions body: {sessions_body}"
    );
    assert!(
        sessions_body.contains("\"event_count\":2"),
        "sessions body: {sessions_body}"
    );

    let events_body = String::from_utf8_lossy(&events_resp.stdout);
    assert!(
        events_body.contains("flow_start"),
        "events body: {events_body}"
    );
    assert!(
        events_body.contains("flow_end"),
        "events body: {events_body}"
    );

    let index_body = String::from_utf8_lossy(&index_resp.stdout);
    assert!(
        index_body.contains("atman monitor"),
        "index body must contain title: {index_body}"
    );
}

#[test]
fn doctor_lists_migrated_rules_from_fake_home() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let home_agents = home.path().join(".config/opencode/AGENTS.md");
    std::fs::create_dir_all(home_agents.parent().unwrap()).unwrap();
    std::fs::write(&home_agents, "# global-rules\ncontent\n").unwrap();
    std::fs::write(
        project.path().join("AGENTS.md"),
        "# project-rules\ncontent\n",
    )
    .unwrap();

    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("HOME", home.path())
        .current_dir(project.path())
        .arg("doctor")
        .output()
        .expect("doctor");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("migrated rules:"), "stdout: {stdout}");
    assert!(stdout.contains("project-rules"), "stdout: {stdout}");
    assert!(stdout.contains("global-rules"), "stdout: {stdout}");
}

#[test]
fn doctor_reports_no_mcp_servers_when_config_missing() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .arg("doctor")
        .output()
        .expect("doctor");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("mcp:"), "stdout: {stdout}");
    assert!(stdout.contains("none configured"), "stdout: {stdout}");
}

#[test]
fn doctor_reports_mcp_boot_failure_when_command_missing() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.toml"),
        "[[mcp]]\nname = \"broken\"\ncommand = \"/no/such/binary/here\"\ntimeout_ms = 200\n",
    )
    .unwrap();
    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .arg("doctor")
        .output()
        .expect("doctor");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("broken"), "stdout: {stdout}");
    assert!(stdout.contains("[✗]"), "stdout: {stdout}");
}

#[test]
fn doctor_reports_preview_unavailable_when_server_absent() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.toml"),
        "[preview]\nbase_url = \"http://127.0.0.1:1\"\ntimeout_ms = 200\n",
    )
    .unwrap();
    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .arg("doctor")
        .output()
        .expect("doctor");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("preview:"), "stdout: {stdout}");
    assert!(stdout.contains("http://127.0.0.1:1"), "stdout: {stdout}");
    assert!(
        stdout.contains("server not running") || stdout.contains("✗"),
        "stdout: {stdout}"
    );
}

#[test]
fn repl_at_path_inline_becomes_image_part_in_user_msg_event() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let cmd_dir = cfg.path().join("commands");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("noop.at"),
        r#"flow noop() -> string {
    return "done"
}
"#,
    )
    .unwrap();
    let img = data.path().join("pic.png");
    std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let script = format!("/noop @{}\n", img.display());
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "atman crashed: {:?}", out);

    use atman_runtime::flow_store::{
        RuntimeStore,
        view::{AcceptedInput, FlowUpdate},
    };
    let id = RuntimeStore::session_ids(data.path()).unwrap()[0];
    let session = RuntimeStore::inspect_session(data.path(), id).unwrap();
    let mut images = Vec::new();
    session
        .inspect_flow_updates(
            session.projection.default_flow.as_ref().unwrap(),
            |_, updates| {
                for update in updates {
                    if let FlowUpdate::InputAccepted(input) = update
                        && let AcceptedInput::Command {
                            user: Some(user), ..
                        } = *input
                    {
                        images.extend(user.images);
                    }
                }
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(images.len(), 1);
    let atman_runtime::message::ImageData::Artifact { path, .. } = &images[0].data else {
        panic!("accepted command image is not an artifact");
    };
    assert!(path.is_file());
    std::fs::remove_file(img).unwrap();
    assert_eq!(
        atman_runtime::attachment_store::image_bytes(&images[0]).unwrap(),
        b"\x89PNG\r\n\x1a\n"
    );
}

#[test]
fn repl_attach_clear_empties_pending() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let img = data.path().join("b.png");
    std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let script = format!(
        ":attach {}\n:attach clear\n:attach list\n:exit\n",
        img.display()
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("cleared"), "stdout: {stdout}");
    assert!(
        stdout.contains("No pending attachments"),
        "stdout: {stdout}"
    );
}

#[test]
fn repl_attach_command_accepts_existing_file() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let img = data.path().join("pic.png");
    std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let cmd = format!(":attach {}\n:exit\n", img.display());
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(cmd.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Attached image"), "stdout: {stdout}");
    assert!(stdout.contains("1 pending"), "stdout: {stdout}");
}

#[test]
fn repl_attach_command_rejects_missing_file() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b":attach /nope/nope.png\n:exit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        output.contains("cannot read /nope/nope.png"),
        "output: {output}"
    );
}

#[test]
fn rebuild_index_walks_matching_project_sessions_and_reports_totals() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".atman")).unwrap();
    let fp_hex = atman_runtime::session_meta::fingerprint_from_root(project.path());
    let sessions = data.path().join("sessions");
    let sid_a = "019f2900-0000-7000-8000-00000000000a";
    let sid_b = "019f2900-0000-7000-8000-00000000000b";
    let dir_a = sessions.join(sid_a);
    let dir_b = sessions.join(sid_b);
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let meta = serde_json::json!({
        "project_root": project.path().canonicalize().unwrap(),
        "project_fingerprint": fp_hex,
    });
    std::fs::write(dir_a.join("meta.json"), meta.to_string()).unwrap();
    std::fs::write(dir_b.join("meta.json"), meta.to_string()).unwrap();
    std::fs::write(
        dir_a.join("events.jsonl"),
        concat!(
            r#"{"type":"flow_start","seq":1,"ts":"2026-07-05T00:00:00Z","run_id":"019f2900-0000-7000-8000-0000000000aa","flow_name":"test","parent_run_id":null,"parent_node_id":null}"#,
            "\n",
            r#"{"type":"user_msg","seq":2,"ts":"2026-07-05T00:00:01Z","turn_id":"019f2900-0000-7000-8000-0000000000ab","message":{"role":"user","parts":[{"type":"text","text":"query token unique_xyzzy"}],"turn_id":"019f2900-0000-7000-8000-0000000000ab"}}"#,
            "\n",
        ),
    )
    .unwrap();
    std::fs::write(
        dir_b.join("events.jsonl"),
        r#"{"type":"flow_start","seq":1,"ts":"2026-07-05T00:00:00Z","run_id":"019f2900-0000-7000-8000-0000000000ba","flow_name":"test","parent_run_id":null,"parent_node_id":null}"#.to_string()
            + "\n",
    )
    .unwrap();

    let out = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .current_dir(project.path())
        .arg("rebuild-index")
        .output()
        .expect("run rebuild-index");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("rebuilt: 3 events"), "stdout: {stdout}");

    let scope_db = data.path().join("projects").join(&fp_hex).join("index.db");
    assert!(scope_db.exists(), "expected {}", scope_db.display());
}

#[test]
fn daemon_rotate_token_replaces_token_when_daemon_not_running() {
    let cfg_dir = tempfile::tempdir().unwrap();
    let pid_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("daemon.toml");
    let pid_path = pid_dir.path().join("atman-daemon.pid");

    std::fs::write(&cfg_path, "auth_token = \"old-token-000\"\n").unwrap();

    let out = atman_command()
        .env("ATMAN_DAEMON_CONFIG_PATH", &cfg_path)
        .env("ATMAN_DAEMON_PID_PATH", &pid_path)
        .args(["daemon", "rotate-token"])
        .output()
        .expect("run rotate-token");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let new_token = stdout.trim();
    assert_eq!(new_token.len(), 64, "stdout: {stdout}");
    assert!(new_token.chars().all(|c| c.is_ascii_hexdigit()));

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("restart daemon"), "stderr: {stderr}");

    let re_read = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(re_read.contains(new_token));
    assert!(!re_read.contains("old-token-000"));
}

#[test]
fn daemon_rotate_token_refuses_when_daemon_running() {
    let cfg_dir = tempfile::tempdir().unwrap();
    let pid_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("daemon.toml");
    let pid_path = pid_dir.path().join("atman-daemon.pid");

    std::fs::write(&cfg_path, "auth_token = \"keep-me\"\n").unwrap();
    std::fs::write(&pid_path, std::process::id().to_string()).unwrap();

    let out = atman_command()
        .env("ATMAN_DAEMON_CONFIG_PATH", &cfg_path)
        .env("ATMAN_DAEMON_PID_PATH", &pid_path)
        .args(["daemon", "rotate-token"])
        .output()
        .expect("run rotate-token");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("running"), "stderr: {stderr}");
    assert!(stderr.contains("atman daemon stop"), "stderr: {stderr}");

    let re_read = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(re_read.contains("keep-me"), "token should be unchanged");
}

#[test]
fn repl_unrouted_input_hints_at_routes_at() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("routes.at"),
        "route \"hello\" { flow: greet }",
    )
    .unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"bare input\n:exit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("routes.at"), "stdout: {stdout}");
    assert!(!stdout.contains("routes.toml"), "stdout: {stdout}");
}

#[test]
fn repl_invalid_routes_at_surfaces_parse_error() {
    let data = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(cfg.path().join("routes.at"), "route invalid").unwrap();

    let mut child = atman_command()
        .env("ATMAN_DATA_DIR", data.path())
        .env("ATMAN_CONFIG_DIR", cfg.path())
        .env("ATMAN_REPL_NON_INTERACTIVE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"bare input\n:exit\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("parse routes.at") || stderr.contains("parse routes.at"),
        "stdout: {stdout} stderr: {stderr}"
    );
    assert!(
        !stdout.contains("no route matched") && !stderr.contains("no route matched"),
        "stdout: {stdout} stderr: {stderr}"
    );
}
