use anyhow::{Context, Result, bail};
use atman_rt::Value as CoreValue;
use atman_rt::ast::FlowDecl;
#[cfg(test)]
use atman_rt::parse_file;
use atman_runtime::source_program::{LinkedProgram, SourceRoots, load_program};
use atman_runtime::{Executor, Session, ValueJson};

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

type Value = CoreValue<atman_runtime::AtmanPayload, atman_runtime::RuntimeError>;

mod acp;
mod batch_run;
mod exit_summary;
mod history_migration;
mod host_catalog;
mod host_process;
mod init;
mod mcp_templates;
mod migrate_source;
mod oauth_login;
mod peer_repl;
mod remote_tui;
mod repl_completer;
mod session_catalog;
use atman_runtime::suggest;
mod sync;
mod tui_panels;
mod tui_projects;
mod upgrade;

#[derive(Parser, Debug)]
#[command(
    name = "atman",
    version,
    about = "atman witnesses; code exists",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Reopen a recorded session in the terminal.
    #[arg(long, value_name = "SID")]
    r#continue: Option<String>,
    /// Start the terminal focused on a Host registered in hosts.toml.
    #[arg(long, value_name = "HOST")]
    host: Option<String>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Serve Agent Client Protocol over stdio.
    Acp {
        /// Run the ACP agent on this SSH destination.
        #[arg(long, value_name = "HOST")]
        ssh: Option<String>,
        /// Attach through a Host registered in hosts.toml.
        #[arg(long, requires = "attach", conflicts_with = "ssh", value_name = "HOST")]
        host: Option<String>,
        /// Absolute path to Atman on a POSIX remote host.
        #[arg(long, requires = "ssh", value_name = "PATH")]
        remote_atman: Option<String>,
        /// Attach to this Session on its existing TUI or daemon host.
        #[arg(long, value_name = "SESSION")]
        attach: Option<uuid::Uuid>,
        /// Select a specific Flow within the attached Session.
        #[arg(long, requires = "attach", value_name = "FLOW")]
        flow: Option<uuid::Uuid>,
    },
    Run {
        file: PathBuf,
        #[arg(long)]
        flow: Option<String>,
        #[arg(long)]
        mock: bool,
        #[arg(long)]
        ephemeral: bool,
        #[arg(long, value_name = "LEVEL")]
        reasoning: Option<String>,
        #[arg(long = "image", value_name = "PATH")]
        images: Vec<PathBuf>,
        args: Vec<String>,
    },
    Logs {
        #[command(subcommand)]
        action: LogsAction,
    },
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    Cost {
        session_id: Option<String>,
        #[arg(long, conflicts_with = "session_id")]
        all: bool,
    },
    Doctor {
        #[arg(long)]
        fix: bool,
    },
    Init {
        #[arg(long, value_name = "MODE")]
        sandbox: Option<String>,
    },
    RebuildIndex,
    TuiPreview {
        scene: Option<String>,
    },
    Version,
    /// Update atman with the official installer from atman.run.
    Upgrade {
        /// Skip confirmation when the current executable is not the installer target.
        #[arg(long)]
        yes: bool,
        /// Pass verbose output through to the official installer.
        #[arg(long)]
        verbose: bool,
        /// Prevent the installer from editing shell profile PATH entries.
        #[arg(long)]
        no_modify_path: bool,
    },
    Monitor {
        #[arg(long, default_value_t = 65098)]
        port: u16,
    },
    Preview {
        #[command(subcommand)]
        action: PreviewAction,
    },
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    Flow {
        #[command(subcommand)]
        action: FlowAction,
    },
    Sync {
        #[command(subcommand)]
        action: SyncAction,
    },
    Migrate {
        #[command(subcommand)]
        action: MigrateAction,
    },
    /// Manage MCP (Model Context Protocol) servers.
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Inspect and test configured remote Hosts (hosts.toml).
    Host {
        #[command(subcommand)]
        action: HostAction,
    },
}

#[derive(Subcommand, Debug)]
enum HostAction {
    /// List remote Hosts configured in hosts.toml.
    List,
    /// Test connectivity and capabilities for one or all configured remote Hosts.
    Test {
        /// Optional Host alias to test (tests all configured Hosts if omitted).
        alias: Option<String>,
    },
    /// Add or update a remote Host registration in hosts.toml.
    Add {
        /// Short alias used with --host <alias> (letters, digits, '-', '_').
        alias: String,
        /// Remote daemon endpoint URL (https://..., ssh://[user@]host[:port], or loopback http://...).
        endpoint: String,
        /// Environment variable name holding the remote daemon bearer token (optional for ssh://).
        token_env: Option<String>,
        /// Optional remote daemon loopback port for ssh:// hosts (defaults to 65099).
        #[arg(long, value_name = "PORT")]
        remote_port: Option<u16>,
        /// Disable auto-starting the remote daemon over SSH when stopped.
        #[arg(long)]
        no_auto_start: bool,
        /// Custom path to the `atman` binary on the remote SSH host.
        #[arg(long, value_name = "PATH")]
        remote_atman: Option<String>,
        /// Overwrite an existing Host entry with the same alias.
        #[arg(long)]
        force: bool,
    },
    /// Remove a remote Host registration from hosts.toml.
    Remove {
        /// Alias of the remote Host to remove.
        alias: String,
    },
    /// Scan ~/.ssh/config for concrete SSH hosts and optionally import them into hosts.toml.
    ScanSsh {
        /// Specific SSH host alias(es) from ~/.ssh/config to import into hosts.toml.
        #[arg(long = "add", value_name = "ALIAS")]
        add: Vec<String>,
        /// Import all unregistered SSH hosts discovered in ~/.ssh/config.
        #[arg(long)]
        all: bool,
        /// Overwrite existing Host entries with the same alias when importing.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
enum MigrateAction {
    /// Inspect legacy Atman history ownership without modifying or activating it.
    Inspect { session_id: String },
    /// Retain legacy Atman history in independent, read-only flow journals.
    Archive {
        session_id: String,
        /// Confirm the old session executor has stopped before taking the snapshot.
        #[arg(long, required = true)]
        confirm_stopped: bool,
        /// Choose a distinct destination for an intentional branch; retries use a stable ID by default.
        #[arg(long)]
        into: Option<uuid::Uuid>,
    },
    List {
        #[arg(long, default_value = "opencode")]
        from: String,
        #[arg(long)]
        storage: Option<PathBuf>,
    },
    Import {
        session_id: Option<String>,
        #[arg(long, default_value = "opencode")]
        from: String,
        #[arg(long)]
        storage: Option<PathBuf>,
        #[arg(long, conflicts_with = "into")]
        out: Option<PathBuf>,
        #[arg(long, conflicts_with = "out", value_parser = ["new"])]
        into: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum McpAction {
    /// List all configured MCP servers.
    List,
    /// Add a new MCP server interactively.
    Add {
        #[arg(long)]
        template: Option<String>,
    },
    /// Remove an MCP server.
    Remove { name: String },
    /// Test connection to an MCP server.
    Test { name: String },
    /// List tools provided by an MCP server.
    Tools { name: String },
    /// List resources provided by an MCP server.
    Resources { name: String },
    /// List prompts provided by an MCP server.
    Prompts { name: String },
    /// Call an MCP tool directly.
    Call {
        name: String,
        tool: String,
        #[arg(default_value = "{}")]
        input: String,
        #[arg(long)]
        allow_write: bool,
    },
    /// Import MCP servers from a JSON file (Claude Desktop / Cursor / Cline format).
    Import { file: PathBuf },
}

#[derive(Subcommand, Debug)]
enum SyncAction {
    Init {
        url: String,
        #[arg(long)]
        branch: Option<String>,
    },
    Push {
        #[arg(long)]
        message: Option<String>,
    },
    Pull,
    Status,
}

#[derive(Subcommand, Debug)]
enum FlowAction {
    Run {
        flow_name: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        mock: bool,
        #[arg(long)]
        ephemeral: bool,
        #[arg(long, value_name = "LEVEL")]
        reasoning: Option<String>,
        #[arg(long = "image", value_name = "PATH")]
        images: Vec<PathBuf>,
        args: Vec<String>,
    },
    Snapshot {
        path: PathBuf,
        #[arg(long)]
        author: Option<String>,
    },
    Versions {
        flow_name: String,
    },
    Diff {
        flow_name: String,
        from: String,
        to: String,
    },
    Rollback {
        flow_name: String,
        version: String,
        #[arg(long)]
        to: Option<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
    Lint {
        path: PathBuf,
    },
    Test {
        path: PathBuf,
        #[arg(long)]
        bless: bool,
    },
}

#[derive(Subcommand, Debug)]
enum DaemonAction {
    Start,
    /// Run the daemon in the foreground.
    Serve,
    Stop,
    Status,
    /// Show daemon endpoints, config paths, and remote HTTPS listener status.
    Info,
    /// Print the operator bearer token from daemon.toml.
    Token,
    RotateToken,
    Run {
        file: PathBuf,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value_t = 65099)]
        port: u16,
        #[arg(long, value_name = "LEVEL")]
        reasoning: Option<String>,
        #[arg(long = "image", value_name = "PATH")]
        images: Vec<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum PreviewAction {
    Serve {
        #[arg(long, default_value_t = 65097)]
        port: u16,
    },
}

#[derive(Subcommand, Debug)]
enum LogsAction {
    Tail {
        session_id: Option<String>,
        #[arg(long, default_value_t = 40)]
        n: usize,
        #[arg(long)]
        follow: bool,
    },
    Stream {
        session_id: Option<String>,
        #[arg(long, default_value_t = 65099)]
        port: u16,
        #[arg(long)]
        since_seq: Option<u64>,
        #[arg(
            long,
            requires = "session_id",
            conflicts_with = "since_seq",
            help = "Read committed updates for this persistent flow instance"
        )]
        instance: Option<uuid::Uuid>,
        #[arg(
            long,
            requires = "instance",
            help = "Resume after a flow cursor: journal UUID:sequence:digest"
        )]
        after: Option<atman_proto::flows::FlowCursor>,
    },
}

#[derive(Subcommand, Debug)]
enum SessionAction {
    List {
        #[arg(
            long,
            help = "Show sessions from every project (default: only current project)"
        )]
        all: bool,
        #[arg(long, help = "Filter by an explicit project root path")]
        project: Option<PathBuf>,
    },
    Show {
        session_id: String,
    },
    Search {
        query: String,
        #[arg(long, help = "Restrict search to a single session id")]
        session: Option<String>,
        #[arg(
            long,
            help = "Search sessions from every project (default: current project)"
        )]
        all: bool,
        #[arg(long, help = "Search sessions under an explicit project root")]
        project: Option<PathBuf>,
        #[arg(long, default_value_t = 20, help = "Maximum results returned")]
        limit: usize,
    },
    New,
    Move {
        session_id: String,
        /// New project association; existing persistent flows retain their working directories.
        cwd: PathBuf,
        #[arg(
            long,
            value_enum,
            help = "Select storage when persistent and legacy session IDs overlap"
        )]
        source: Option<session_catalog::SessionSource>,
    },
    Gc,
    Sanitize {
        session_id: String,
        #[arg(long)]
        dry_run: bool,
    },
    RepairContinuations {
        session_id: String,
        #[arg(long)]
        dry_run: bool,
    },
}

// Any failure is logged to stderr and startup continues — a broken
// migration must never block launching atman.
fn run_startup_config_migration() {
    let (Ok(cfg), Ok(data)) = (config_dir(), data_dir()) else {
        return;
    };
    match atman_runtime::config_migration::migrate_legacy_config_if_needed(&cfg, &data) {
        Ok(Some(rep)) => {
            atman_runtime::notify!(
                info,
                "moved {} config item(s) from {} to {}",
                rep.moved.len(),
                rep.from.display(),
                rep.to.display()
            );
            for name in &rep.moved {
                atman_runtime::notify!(info, "  moved: {name}");
            }
            for name in &rep.skipped_conflicts {
                atman_runtime::notify!(info, "  skipped (already at destination): {name}");
            }
            for item in &rep.artifacts {
                if matches!(
                    item.kind,
                    atman_runtime::config_migration::ArtifactOutcomeKind::RejectedFileType
                        | atman_runtime::config_migration::ArtifactOutcomeKind::FailedBeforePublish
                        | atman_runtime::config_migration::ArtifactOutcomeKind::CommittedSourceRetained
                ) {
                    atman_runtime::notify!(
                        warn,
                        "  legacy config {}: {:?}{}",
                        item.path,
                        item.kind,
                        item.error
                            .as_deref()
                            .map(|error| format!(": {error}"))
                            .unwrap_or_default()
                    );
                }
            }
        }
        Ok(None) => {}
        Err(e) => atman_runtime::notify!(error, "config migration skipped: {e:#}"),
    }
}

fn main() -> Result<()> {
    if let Some(code) = host_process::launch(&Cli::parse())? {
        std::process::exit(code);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(atman_runtime::operator_work::VM_STACK_BYTES)
        .build()?;
    // Construct and poll the entry future on a thread with the configured stack budget.
    // The Windows process main thread has a smaller platform-default stack.
    let entry = runtime.spawn_blocking(|| tokio::runtime::Handle::current().block_on(async_main()));
    let result = runtime.block_on(entry)?;
    atman_runtime::ssh_tunnel::global_ssh_tunnels().shutdown_all();
    result
}

async fn async_main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Cmd::Acp {
        ssh,
        host,
        remote_atman,
        attach,
        flow,
    }) = &cli.cmd
    {
        let selected = attach.map(|session| acp::AttachTarget {
            session,
            flow: *flow,
        });
        if let Some((host, target)) = host.as_deref().zip(selected)
            && host != host_catalog::LOCAL
        {
            return acp::takeover::connect_configured(host, target).await;
        }
        return match ssh {
            Some(destination) => acp::run_over_ssh(destination, remote_atman.as_deref(), selected),
            None => match selected {
                Some(target) => acp::connect_native(&data_dir()?, target).await,
                None => acp::run(&data_dir()?).await,
            },
        };
    }
    if matches!(
        cli.cmd,
        Some(Cmd::Daemon {
            action: DaemonAction::Serve,
        })
    ) {
        return atman_daemon::serve_standalone_with_routes(
            peer_repl::acp_host::takeover::daemon_routes,
        )
        .await;
    }
    // History operations must not trigger unrelated config migration or notifier writes.
    match &cli.cmd {
        Some(Cmd::Session {
            action: SessionAction::List { all, project },
        }) => {
            return cmd_session_list(*all, project.clone()).await;
        }
        Some(Cmd::Session {
            action: SessionAction::Show { session_id },
        }) => {
            return cmd_session_show(session_id.clone()).await;
        }
        Some(Cmd::Session {
            action:
                SessionAction::RepairContinuations {
                    session_id,
                    dry_run: true,
                },
        }) => {
            return cmd_session_repair_continuations(session_id.clone(), true).await;
        }
        _ => {}
    }
    if let Some(Cmd::Migrate { action }) = &cli.cmd {
        return cmd_migrate(action.clone()).await;
    }
    if let Some(Cmd::Upgrade {
        yes,
        verbose,
        no_modify_path,
    }) = &cli.cmd
    {
        return upgrade::run(upgrade::UpgradeOptions {
            yes: *yes,
            verbose: *verbose,
            no_modify_path: *no_modify_path,
        })
        .await;
    }
    run_startup_config_migration();
    // Install default notifier (TUI replaces with its own sink on boot).
    atman_runtime::notify::install(std::sync::Arc::new(atman_runtime::notify::CliSink));
    if let Ok(dd) = data_dir() {
        atman_runtime::notify::install_log(std::sync::Arc::new(
            atman_runtime::notify::LogSink::new(dd),
        ));
    }
    // Probe theme before raw mode so OSC 11 reply can't leak into KeyEvents.
    let _ = atman_tui::theme::theme();
    match cli.cmd {
        None => match cli.host.as_deref() {
            None | Some(host_catalog::LOCAL) => cmd_repl(cli.r#continue).await,
            Some(host) => {
                peer_repl::run_remote(&data_dir()?, host, cli.r#continue.as_deref()).await
            }
        },
        Some(Cmd::Acp { .. }) => unreachable!("ACP is dispatched before terminal initialization"),
        Some(Cmd::Version) => {
            println!("atman v{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(Cmd::Upgrade { .. }) => {
            unreachable!("upgrade is dispatched before notifier and theme initialization")
        }
        Some(Cmd::Run {
            file,
            flow,
            mock,
            ephemeral,
            reasoning,
            images,
            args,
        }) => cmd_run(file, flow, mock, ephemeral, reasoning, images, args).await,
        Some(Cmd::Logs {
            action:
                LogsAction::Tail {
                    session_id,
                    n,
                    follow,
                },
        }) => cmd_logs_tail(session_id, n, follow).await,
        Some(Cmd::Logs {
            action:
                LogsAction::Stream {
                    session_id,
                    port,
                    since_seq,
                    instance,
                    after,
                },
        }) => cmd_logs_stream(session_id, port, since_seq, instance, after).await,
        Some(Cmd::Session {
            action: SessionAction::List { all, project },
        }) => cmd_session_list(all, project).await,
        Some(Cmd::Session {
            action: SessionAction::Show { session_id },
        }) => cmd_session_show(session_id).await,
        Some(Cmd::Session {
            action:
                SessionAction::Search {
                    query,
                    session,
                    all,
                    project,
                    limit,
                },
        }) => cmd_session_search(query, session, all, project, limit).await,
        Some(Cmd::Session {
            action: SessionAction::New,
        }) => cmd_session_new().await,
        Some(Cmd::Session {
            action:
                SessionAction::Move {
                    session_id,
                    cwd,
                    source,
                },
        }) => session_catalog::move_project(&data_dir()?, &session_id, &cwd, source).await,
        Some(Cmd::Session {
            action: SessionAction::Gc,
        }) => cmd_session_gc().await,
        Some(Cmd::Session {
            action:
                SessionAction::Sanitize {
                    session_id,
                    dry_run,
                },
        }) => cmd_session_sanitize(session_id, dry_run).await,
        Some(Cmd::Session {
            action:
                SessionAction::RepairContinuations {
                    session_id,
                    dry_run,
                },
        }) => cmd_session_repair_continuations(session_id, dry_run).await,
        Some(Cmd::Cost { session_id, all }) => cmd_cost(session_id, all).await,
        Some(Cmd::Doctor { fix }) => cmd_doctor(fix).await,
        Some(Cmd::Init { sandbox }) => cmd_init(sandbox).await,
        Some(Cmd::RebuildIndex) => cmd_rebuild_index().await,
        Some(Cmd::TuiPreview { scene }) => cmd_tui_preview(scene).await,
        Some(Cmd::Monitor { port }) => cmd_monitor(port).await,
        Some(Cmd::Preview {
            action: PreviewAction::Serve { port },
        }) => atman_daemon::preview_server::serve(port).await,
        Some(Cmd::Daemon {
            action: DaemonAction::Start,
        }) => cmd_daemon_start().await,
        Some(Cmd::Daemon {
            action: DaemonAction::Serve,
        }) => unreachable!("daemon serving is dispatched before terminal initialization"),
        Some(Cmd::Daemon {
            action: DaemonAction::Stop,
        }) => cmd_daemon_stop().await,
        Some(Cmd::Daemon {
            action: DaemonAction::Status,
        }) => cmd_daemon_status().await,
        Some(Cmd::Daemon {
            action: DaemonAction::Info,
        }) => cmd_daemon_info().await,
        Some(Cmd::Daemon {
            action: DaemonAction::Token,
        }) => cmd_daemon_token().await,
        Some(Cmd::Daemon {
            action: DaemonAction::RotateToken,
        }) => cmd_daemon_rotate_token().await,
        Some(Cmd::Host { action }) => cmd_host(action).await,
        Some(Cmd::Flow { action }) => cmd_flow(action).await,
        Some(Cmd::Sync { action }) => cmd_sync(action).await,
        Some(Cmd::Migrate { action }) => cmd_migrate(action).await,
        Some(Cmd::Mcp { action }) => cmd_mcp(action).await,
        Some(Cmd::Daemon {
            action:
                DaemonAction::Run {
                    file,
                    follow,
                    port,
                    reasoning,
                    images,
                },
        }) => cmd_daemon_run(file, follow, port, reasoning, images).await,
    }
}

async fn cmd_daemon_run(
    file: PathBuf,
    follow: bool,
    port: u16,
    reasoning: Option<String>,
    images: Vec<PathBuf>,
) -> Result<()> {
    let cfg_path = atman_daemon::config::default_config_path()?;
    let cfg = atman_runtime::config_hub::ConfigHub::from_daemon_config_path(&cfg_path)
        .load_or_init_daemon_config()?;
    let base = format!("http://127.0.0.1:{port}");
    let client = atman_runtime::tls::client();

    let abs = if file.is_absolute() {
        file.clone()
    } else {
        std::env::current_dir()?.join(&file)
    };

    let images = images
        .into_iter()
        .map(|path| {
            let source = atman_runtime::attachment_store::AttachmentStore::at("")
                .import_path(&path)
                .with_context(|| format!("reading image {}", path.display()))?;
            Ok(serde_json::json!({
                "data_base64": atman_runtime::attachment_store::image_base64(&source)?,
                "name": path.file_name().and_then(|name| name.to_str()),
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "run_flow",
        "params": {
            "flow_path": abs.to_string_lossy(),
            "reasoning": reasoning,
            "images": images,
        }
    });
    let resp = client
        .post(format!("{base}/rpc"))
        .bearer_auth(&cfg.auth_token)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {base}/rpc (is atman-daemon running?)"))?;
    if !resp.status().is_success() {
        bail!("daemon returned HTTP {}", resp.status());
    }
    let out: serde_json::Value = resp.json().await?;
    if let Some(err) = out.get("error") {
        bail!("daemon rpc error: {err}");
    }
    let sid = out["result"]["session_id"]
        .as_str()
        .context("no session_id in response")?
        .to_string();
    let rid = out["result"]["run_id"].as_str().unwrap_or("");
    println!("session_id: {sid}");
    println!("run_id:     {rid}");

    if !follow {
        return Ok(());
    }
    stream_daemon_events(
        &client,
        &base,
        &cfg.auth_token,
        &sid,
        DaemonEventSource::Session {
            since_seq: None,
            stop_on_flow_end: true,
        },
    )
    .await?;
    Ok(())
}

enum DaemonEventSource {
    Session {
        since_seq: Option<u64>,
        stop_on_flow_end: bool,
    },
    Flow {
        instance_id: uuid::Uuid,
        after: Option<atman_proto::flows::FlowCursor>,
    },
}

async fn stream_daemon_events(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    sid: &str,
    source: DaemonEventSource,
) -> Result<()> {
    let stop_on_flow_end = matches!(
        &source,
        DaemonEventSource::Session {
            stop_on_flow_end: true,
            ..
        }
    );
    let mut url = reqwest::Url::parse(&format!("{base}/events"))?;
    url.query_pairs_mut().append_pair("session_id", sid);
    match source {
        DaemonEventSource::Session { since_seq, .. } => {
            if let Some(seq) = since_seq {
                url.query_pairs_mut()
                    .append_pair("since_seq", &seq.to_string());
            }
        }
        DaemonEventSource::Flow { instance_id, after } => {
            url.query_pairs_mut()
                .append_pair("instance_id", &instance_id.to_string());
            if let Some(after) = after {
                url.query_pairs_mut()
                    .append_pair("after", &after.to_string());
            }
        }
    }
    let sse = client
        .get(url.clone())
        .bearer_auth(token)
        .send()
        .await
        .with_context(|| format!("GET {url} (is atman-daemon running?)"))?;
    if !sse.status().is_success() {
        let status = sse.status();
        let reason = sse.text().await?;
        bail!("daemon SSE returned HTTP {status}: {reason}");
    }
    use eventsource_stream::Eventsource;
    use futures::StreamExt;
    let mut stream = sse.bytes_stream().eventsource();
    while let Some(chunk) = stream.next().await {
        let event = chunk?;
        println!("{}", event.data);
        if stop_on_flow_end
            && serde_json::from_str::<serde_json::Value>(&event.data)
                .is_ok_and(|value| value["type"] == "flow_end")
        {
            return Ok(());
        }
    }
    Ok(())
}

fn discover_daemon_endpoint(pid: u32) -> Option<std::net::SocketAddr> {
    let data = data_dir().ok()?;
    let records = atman_daemon::host_directory::discover(&data).ok()?;
    records
        .into_iter()
        .find(|record| {
            record.process_id == pid
                && record.role == atman_daemon::host_directory::HostRole::Daemon
        })
        .map(|record| record.endpoint)
}

async fn cmd_daemon_start() -> Result<()> {
    let pid_path = atman_daemon::pidfile::default_pid_path()?;
    if let Some(pid) = atman_daemon::pidfile::read_pid(&pid_path)?
        && atman_daemon::pidfile::is_alive(pid)
    {
        println!("atman-daemon already running (pid={pid})");
        return Ok(());
    }
    let bin = std::env::current_exe().context("locating the atman executable")?;
    let log_dir = data_dir()?.join("run");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join("daemon-startup.log");
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
        .with_context(|| format!("opening daemon startup log {}", log_path.display()))?;
    let stderr_file = log_file.try_clone()?;
    let mut child = atman_runtime::platform::with_process_creation(|| {
        std::process::Command::new(&bin)
            .args(["daemon", "serve"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(log_file))
            .stderr(std::process::Stdio::from(stderr_file))
            .spawn()
    })
    .with_context(|| format!("starting daemon with {}", bin.display()))?;
    let pid = child.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            let output = std::fs::read_to_string(&log_path).unwrap_or_default();
            let detail = output.trim();
            if detail.is_empty() {
                anyhow::bail!("atman-daemon exited immediately with status {status}");
            }
            anyhow::bail!("atman-daemon failed to start ({status}):\n{detail}");
        }
        if let Some(endpoint) = discover_daemon_endpoint(pid) {
            println!("atman-daemon started (pid={pid})");
            println!("http:     http://{endpoint}");
            println!("pid file: {}", pid_path.display());
            println!("log file: {}", log_path.display());
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    println!("atman-daemon spawned (pid={pid})");
    println!("pid file: {}", pid_path.display());
    println!("log file: {}", log_path.display());
    Ok(())
}

async fn cmd_daemon_stop() -> Result<()> {
    let pid_path = atman_daemon::pidfile::default_pid_path()?;
    let Some(pid) = atman_daemon::pidfile::read_pid(&pid_path)? else {
        println!(
            "no atman-daemon running (no pid file at {})",
            pid_path.display()
        );
        return Ok(());
    };
    if !atman_daemon::pidfile::is_alive(pid) {
        println!("stale pid file (pid={pid} not alive), removing");
        atman_daemon::pidfile::remove_pid(&pid_path);
        return Ok(());
    }
    let endpoint = std::env::var("ATMAN_DAEMON_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .map(|port| format!("127.0.0.1:{port}"))
        .or_else(|| discover_daemon_endpoint(pid).map(|addr| addr.to_string()))
        .unwrap_or_else(|| "127.0.0.1:65099".to_owned());
    let cfg_path = atman_daemon::config::default_config_path()?;
    let cfg = atman_runtime::config_hub::ConfigHub::from_daemon_config_path(&cfg_path)
        .load_or_init_daemon_config()?;
    let client = atman_runtime::tls::client_builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let request = atman_proto::JsonRpcRequest::new(
        1,
        atman_proto::methods::DAEMON_SHUTDOWN,
        serde_json::json!({}),
    );
    let shutdown = match client
        .post(format!("http://{endpoint}/rpc"))
        .bearer_auth(&cfg.auth_token)
        .json(&request)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            match response.json::<atman_proto::JsonRpcResponse>().await {
                Ok(reply) if reply.error.is_none() => Ok(()),
                Ok(reply) => Err(anyhow::anyhow!(
                    "daemon shutdown RPC failed: {}",
                    reply.error.map(|error| error.message).unwrap_or_default()
                )),
                Err(error) => Err(anyhow::anyhow!("invalid daemon shutdown response: {error}")),
            }
        }
        Ok(response) => Err(anyhow::anyhow!(
            "daemon shutdown HTTP returned {}",
            response.status()
        )),
        Err(error) => Err(anyhow::anyhow!("daemon shutdown request failed: {error}")),
    };
    if let Err(error) = shutdown {
        #[cfg(unix)]
        {
            atman_daemon::pidfile::request_process_stop(pid).with_context(|| {
                format!("requesting daemon shutdown after HTTP failure: {error}")
            })?;
        }
        #[cfg(windows)]
        {
            anyhow::bail!("daemon shutdown request failed: {error}");
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while atman_daemon::pidfile::is_alive(pid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if atman_daemon::pidfile::is_alive(pid) {
        #[cfg(unix)]
        {
            atman_daemon::pidfile::request_process_stop(pid)?;
            anyhow::bail!("daemon did not stop after graceful shutdown request (pid={pid})");
        }
        #[cfg(windows)]
        {
            anyhow::bail!("daemon did not stop after graceful shutdown request (pid={pid})");
        }
    }
    atman_daemon::pidfile::remove_pid(&pid_path);
    println!("atman-daemon stopped (pid={pid})");
    Ok(())
}

async fn cmd_daemon_status() -> Result<()> {
    let pid_path = atman_daemon::pidfile::default_pid_path()?;
    match atman_daemon::pidfile::read_pid(&pid_path)? {
        Some(pid) if atman_daemon::pidfile::is_alive(pid) => {
            if let Some(endpoint) = discover_daemon_endpoint(pid) {
                println!("atman-daemon running (pid={pid}, http://{})", endpoint);
            } else {
                println!("atman-daemon running (pid={pid})");
            }
        }
        Some(pid) => {
            println!("atman-daemon pid file stale (pid={pid} not alive)");
        }
        None => {
            println!("atman-daemon not running");
        }
    }
    Ok(())
}

async fn cmd_daemon_info() -> Result<()> {
    let pid_path = atman_daemon::pidfile::default_pid_path()?;
    let cfg_path = atman_daemon::config::default_config_path()?;
    let remote_path = cfg_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("remote.toml");
    let operator_tls_path = cfg_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("operator_remote.toml");
    let hosts_path = config_dir()?.join("hosts.toml");
    match atman_daemon::pidfile::read_pid(&pid_path)? {
        Some(pid) if atman_daemon::pidfile::is_alive(pid) => {
            println!("status:               running (pid={pid})");
            if let Some(endpoint) = discover_daemon_endpoint(pid) {
                println!("http:                 http://{endpoint}");
            }
        }
        Some(pid) => println!("status:               stale pid file (pid={pid} not alive)"),
        None => println!("status:               not running"),
    }
    println!("pid_file:             {}", pid_path.display());
    println!("daemon.toml:          {}", cfg_path.display());
    println!(
        "operator_remote.toml: {} ({})",
        operator_tls_path.display(),
        if operator_tls_path.exists() {
            "present"
        } else {
            "not configured"
        }
    );
    println!(
        "remote.toml:          {} ({})",
        remote_path.display(),
        if remote_path.exists() {
            "present"
        } else {
            "not configured"
        }
    );
    println!(
        "hosts.toml:           {} ({})",
        hosts_path.display(),
        if hosts_path.exists() {
            "present"
        } else {
            "not configured"
        }
    );
    Ok(())
}

async fn cmd_daemon_token() -> Result<()> {
    let cfg_path = atman_daemon::config::default_config_path()?;
    let cfg = atman_runtime::config_hub::ConfigHub::from_daemon_config_path(&cfg_path)
        .load_or_init_daemon_config()?;
    println!("{}", cfg.auth_token);
    Ok(())
}

async fn cmd_host(action: HostAction) -> Result<()> {
    let path = config_dir()?.join("hosts.toml");
    let catalog = host_catalog::HostCatalog::load()?;
    match action {
        HostAction::List => {
            println!("hosts.toml: {}", path.display());
            let registrations = catalog.registrations();
            if registrations.is_empty() && catalog.errors().is_empty() {
                println!("  (no remote Hosts configured)");
                return Ok(());
            }
            for reg in registrations {
                let is_ssh = atman_runtime::ssh_tunnel::SshEndpoint::is_ssh_url(&reg.endpoint);
                if is_ssh && reg.token_env.is_empty() {
                    println!(
                        "  [✓] {:<16} {}  (SSH auto-tunnel · auto token)",
                        reg.alias, reg.endpoint
                    );
                } else {
                    let env_ok = std::env::var(&reg.token_env).is_ok_and(|value| {
                        !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic())
                    });
                    let mark = if env_ok { "✓" } else { "✗" };
                    println!(
                        "  [{mark}] {:<16} {}  ({}token_env={}{})",
                        reg.alias,
                        reg.endpoint,
                        if is_ssh { "SSH auto-tunnel · " } else { "" },
                        reg.token_env,
                        if env_ok { "" } else { " — NOT SET" }
                    );
                }
            }
            for (alias, error) in catalog.errors() {
                println!("  [!] {:<16} {error}", alias);
            }
            Ok(())
        }
        HostAction::Test { alias } => {
            let targets: Vec<String> = match alias {
                Some(name) => vec![name],
                None => catalog.aliases().map(str::to_owned).collect(),
            };
            if targets.is_empty() {
                println!("No remote Hosts configured in {}", path.display());
                return Ok(());
            }
            let mut failed = 0usize;
            for name in targets {
                let started = std::time::Instant::now();
                let configured_endpoint = catalog
                    .registration(&name)
                    .map(|reg| reg.endpoint)
                    .unwrap_or_default();
                match catalog.connect(&name).await {
                    Err(error) => {
                        failed += 1;
                        println!("  [✗] {:<16} {error:#}", name);
                    }
                    Ok(conn) => {
                        let probe = async {
                            let (client, desc) = conn.rpc.bind_host().await?;
                            let caps = client
                                .capabilities(
                                    atman_proto::capabilities::CapabilitiesRequest::default(),
                                )
                                .await?;
                            Ok::<_, anyhow::Error>((desc, caps))
                        }
                        .await;
                        let ms = started.elapsed().as_millis();
                        let display_endpoint = if atman_runtime::ssh_tunnel::SshEndpoint::is_ssh_url(
                            &configured_endpoint,
                        ) {
                            format!("{configured_endpoint} via {}", conn.endpoint)
                        } else {
                            conn.endpoint.to_string()
                        };
                        match probe {
                            Ok((desc, caps)) => {
                                println!(
                                    "  [✓] {:<16} {} ({ms}ms, protocol={}, schema={}, {} sessions)",
                                    name,
                                    display_endpoint,
                                    caps.protocol_revision,
                                    caps.schema_revision,
                                    desc.sessions.len()
                                );
                            }
                            Err(error) => {
                                failed += 1;
                                println!(
                                    "  [✗] {:<16} {} ({ms}ms): {error:#}",
                                    name, display_endpoint
                                );
                            }
                        }
                    }
                }
            }
            if failed > 0 {
                anyhow::bail!("{failed} Host check(s) failed");
            }
            Ok(())
        }
        HostAction::Add {
            alias,
            endpoint,
            token_env,
            remote_port,
            no_auto_start,
            remote_atman,
            force,
        } => {
            let is_ssh = atman_runtime::ssh_tunnel::SshEndpoint::is_ssh_url(&endpoint);
            let token_env = token_env.unwrap_or_default();
            if !is_ssh && token_env.trim().is_empty() {
                anyhow::bail!(
                    "token_env is required for HTTP/HTTPS endpoints (it is optional only for ssh:// endpoints)"
                );
            }
            let expected = catalog.registration(&alias);
            if expected.is_some() && !force {
                anyhow::bail!(
                    "Host '{alias}' already exists in {} (pass --force to overwrite)",
                    path.display()
                );
            }
            let entry = atman_tui::host_registration::HostRegistration {
                alias: alias.clone(),
                endpoint: endpoint.clone(),
                token_env: token_env.clone(),
            };
            let auto_start = no_auto_start.then_some(false);
            host_catalog::HostCatalog::save_with_ssh_options(
                atman_tui::host_registration::HostRegistrationChange::Save { expected, entry },
                remote_port,
                auto_start,
                remote_atman,
            )?;
            if is_ssh && token_env.is_empty() {
                println!(
                    "Saved SSH Host '{alias}' -> {endpoint} (auto tunnel + auto remote token) in {}",
                    path.display()
                );
            } else {
                println!(
                    "Saved Host '{alias}' -> {endpoint} (token_env={token_env}) in {}",
                    path.display()
                );
                let env_ok = std::env::var(&token_env).is_ok_and(|value| {
                    !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic())
                });
                if !env_ok {
                    println!(
                        "Note: {token_env} is not set in this shell. Export it before connecting (e.g. export {token_env}=<token>)."
                    );
                }
            }
            Ok(())
        }
        HostAction::Remove { alias } => {
            let Some(existing) = catalog.registration(&alias) else {
                anyhow::bail!("Unknown Host '{alias}' in {}", path.display());
            };
            host_catalog::HostCatalog::save(
                atman_tui::host_registration::HostRegistrationChange::Remove(existing),
            )?;
            println!("Removed Host '{alias}' from {}", path.display());
            Ok(())
        }
        HostAction::ScanSsh { add, all, force } => {
            let inventory = atman_runtime::ssh_config::load_remote_host_inventory(None);
            if inventory.ssh_config_hosts.is_empty() {
                println!("No concrete SSH hosts found in ~/.ssh/config");
                return Ok(());
            }
            if add.is_empty() && !all {
                println!(
                    "SSH hosts in ~/.ssh/config ({} found):",
                    inventory.ssh_config_hosts.len()
                );
                for entry in &inventory.ssh_config_hosts {
                    let target = atman_runtime::ssh_config::SshConfigHost {
                        alias: entry.alias.clone(),
                        hostname: entry.hostname.clone(),
                        user: entry.user.clone(),
                        port: entry.port,
                        proxy_jump: entry.proxy_jump.clone(),
                        source: entry.source.clone(),
                    }
                    .display_target();
                    let status = match &entry.registered_as {
                        Some(name) => format!("[registered as {name}]"),
                        None if entry.suggested_alias != entry.alias => {
                            format!("[available -> {}]", entry.suggested_alias)
                        }
                        None => "[available]".into(),
                    };
                    println!(
                        "  {:<20} {:<32} {}  ({})",
                        entry.alias, target, status, entry.source
                    );
                }
                println!(
                    "\nImport one:  atman host scan-ssh --add <alias>\nImport all:  atman host scan-ssh --all"
                );
                return Ok(());
            }

            let selected: Vec<&atman_runtime::ssh_config::ScannedSshHostEntry> = if all {
                inventory
                    .ssh_config_hosts
                    .iter()
                    .filter(|entry| force || entry.registered_as.is_none())
                    .collect()
            } else {
                let mut picked = Vec::new();
                for name in &add {
                    let found = inventory
                        .ssh_config_hosts
                        .iter()
                        .find(|entry| entry.alias == *name || entry.suggested_alias == *name);
                    let Some(entry) = found else {
                        anyhow::bail!("SSH host '{name}' was not found in ~/.ssh/config");
                    };
                    picked.push(entry);
                }
                picked
            };

            if selected.is_empty() {
                println!(
                    "All discovered SSH hosts are already registered in {}",
                    path.display()
                );
                return Ok(());
            }

            let mut imported = 0usize;
            for entry in selected {
                let catalog = host_catalog::HostCatalog::load()?;
                let expected = catalog.registration(&entry.suggested_alias);
                if expected.is_some() && !force {
                    println!(
                        "  [-] {:<16} already exists in hosts.toml (skipped; pass --force to overwrite)",
                        entry.suggested_alias
                    );
                    continue;
                }
                let reg = atman_tui::host_registration::HostRegistration {
                    alias: entry.suggested_alias.clone(),
                    endpoint: entry.endpoint.clone(),
                    token_env: String::new(),
                };
                host_catalog::HostCatalog::save(
                    atman_tui::host_registration::HostRegistrationChange::Save {
                        expected,
                        entry: reg,
                    },
                )?;
                imported += 1;
                println!(
                    "  [✓] {:<16} -> {} (SSH auto-tunnel · auto token)",
                    entry.suggested_alias, entry.endpoint
                );
            }
            println!(
                "Imported {imported} SSH host(s) into {}. Test with `atman host test`.",
                path.display()
            );
            Ok(())
        }
    }
}

async fn cmd_daemon_rotate_token() -> Result<()> {
    let pid_path = atman_daemon::pidfile::default_pid_path()?;
    if let Some(pid) = atman_daemon::pidfile::read_pid(&pid_path)?
        && atman_daemon::pidfile::is_alive(pid)
    {
        anyhow::bail!("atman-daemon is running (pid={pid}). Stop it first: `atman daemon stop`");
    }
    let cfg_path = atman_daemon::config::default_config_path()?;
    let cfg = atman_runtime::config_hub::ConfigHub::from_daemon_config_path(&cfg_path)
        .rotate_daemon_config()?;
    println!("{}", cfg.auth_token);
    atman_runtime::notify!(
        success,
        location = Log,
        "new token written to {}. restart daemon with `atman daemon start`.",
        cfg_path.display()
    );
    Ok(())
}

async fn cmd_run(
    file: PathBuf,
    flow_name: Option<String>,
    mock: bool,
    ephemeral: bool,
    reasoning: Option<String>,
    images: Vec<PathBuf>,
    raw_args: Vec<String>,
) -> Result<()> {
    let program = load_program(&file, &current_source_roots())?;
    cmd_run_loaded(
        &file, &program, flow_name, mock, ephemeral, reasoning, images, raw_args, true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn cmd_run_loaded(
    file: &Path,
    program: &LinkedProgram,
    flow_name: Option<String>,
    mock: bool,
    ephemeral: bool,
    reasoning: Option<String>,
    images: Vec<PathBuf>,
    raw_args: Vec<String>,
    snapshot_live: bool,
) -> Result<()> {
    batch_run::run(
        file,
        program,
        batch_run::Options {
            flow_name,
            mock,
            ephemeral,
            reasoning,
            images,
            raw_args,
            snapshot_live,
        },
    )
    .await
}

async fn cmd_session_list(all: bool, project: Option<PathBuf>) -> Result<()> {
    let root = data_dir()?;
    let sessions = root.join("sessions");
    let filter = resolve_session_list_filter(all, project.as_deref())?;
    let persistent = session_catalog::list(
        &root,
        match &filter {
            SessionListFilter::All => None,
            SessionListFilter::Project { canonical_root, .. } => Some(canonical_root),
        },
    )?;
    let query = match &filter {
        SessionListFilter::All => {
            atman_runtime::session_meta::SessionDiscoveryQuery::all_projects().with_legacy(true)
        }
        SessionListFilter::Project { canonical_root, .. } => {
            atman_runtime::session_meta::SessionDiscoveryQuery::current_project(canonical_root)
                .with_legacy(false)
        }
    };
    let mut rows: Vec<(std::time::SystemTime, String, u64, usize, String)> = Vec::new();
    let legacy = match std::fs::read_dir(&sessions) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    for entry in legacy.into_iter().flatten() {
        let entry = entry?;
        if !entry.path().is_dir() {
            continue;
        }
        let sid = entry.file_name().to_string_lossy().to_string();
        let meta = atman_runtime::session_meta::SessionMeta::load(&entry.path());
        if !query.matches_meta(meta.as_ref()) {
            continue;
        }
        let where_label = meta
            .as_ref()
            .and_then(|m| m.start_path.as_deref().or(m.project_root.as_deref()))
            .map(short_project_path)
            .unwrap_or_else(|| "-".into());
        let events_path = entry.path().join("events.jsonl");
        let bytes = std::fs::metadata(&events_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        let events = atman_runtime::session_meta::SessionStats::load_or_rebuild(&entry.path())
            .map(|stats| stats.event_count as usize)
            .unwrap_or(0);
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        rows.push((modified, sid, bytes, events, where_label));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    match &filter {
        SessionListFilter::All => {}
        SessionListFilter::Project { .. } if rows.is_empty() && persistent == 0 => {
            println!("no sessions match this project. Use --all to list every session.");
            return Ok(());
        }
        SessionListFilter::Project { .. } => {}
    }
    if rows.is_empty() {
        return Ok(());
    }
    if persistent != 0 {
        println!("\nLegacy sessions");
    }
    let header_sid = "session_id";
    let header_events = "events";
    let header_bytes = "bytes";
    let header_where = "where";
    println!("{header_sid:<38} {header_events:>8} {header_bytes:>10} {header_where}");
    for (_, sid, bytes, events, where_label) in rows {
        println!("{sid:<38} {events:>8} {bytes:>10} {where_label}");
    }
    Ok(())
}

enum SessionListFilter {
    All,
    Project {
        fingerprint: String,
        canonical_root: PathBuf,
    },
}

fn resolve_session_list_filter(all: bool, project: Option<&Path>) -> Result<SessionListFilter> {
    if all {
        return Ok(SessionListFilter::All);
    }
    if let Some(path) = project {
        let path = atman_runtime::fs_access::canonicalize_stable(&std::path::absolute(path)?);
        return Ok(SessionListFilter::Project {
            fingerprint: atman_runtime::session_meta::fingerprint_from_root(&path),
            canonical_root: path,
        });
    }
    let cwd = std::env::current_dir().context("reading cwd")?;
    Ok(SessionListFilter::Project {
        fingerprint: atman_runtime::session_meta::fingerprint_from_root(&cwd),
        canonical_root: atman_runtime::session_meta::canonical_root(&cwd),
    })
}

fn short_project_path(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(home) = atman_runtime::platform::user_home_dir() {
        let home = home.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix(&home) {
            return format!("~{rest}");
        }
    }
    s
}

async fn cmd_session_show(sid: String) -> Result<()> {
    let root = data_dir()?;
    let persistent = session_catalog::show(&root, &sid)?;
    let dir = root.join("sessions").join(&sid);
    if !dir.is_dir() {
        if persistent {
            return Ok(());
        }
        bail!("session not found: {}", dir.display());
    }
    if persistent {
        println!("\nLegacy session with the same ID");
    }
    let events_path = dir.join("events.jsonl");
    let mut flow_start = 0usize;
    let mut flow_end = 0usize;
    let mut llm_call = 0usize;
    if events_path.exists() {
        let contents = tokio::fs::read_to_string(&events_path).await?;
        for line in contents.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                match v["type"].as_str() {
                    Some("flow_start") => flow_start += 1,
                    Some("flow_end") => flow_end += 1,
                    Some("llm_call") => llm_call += 1,
                    _ => {}
                }
            }
        }
    }
    let size = std::fs::metadata(&events_path)
        .map(|m| m.len())
        .unwrap_or(0);
    println!("session_id: {sid}");
    println!("dir:        {}", dir.display());
    println!("events:     {} bytes", size);
    println!("flow_start: {flow_start}");
    println!("flow_end:   {flow_end}");
    println!("llm_call:   {llm_call}");
    Ok(())
}

async fn cmd_session_new() -> Result<()> {
    let root = data_dir()?;
    println!("{}", peer_repl::create(&root).await?);
    Ok(())
}

async fn cmd_session_search(
    query: String,
    session: Option<String>,
    all: bool,
    project: Option<PathBuf>,
    limit: usize,
) -> Result<()> {
    if query.trim().is_empty() {
        bail!("empty search query");
    }
    if limit == 0 {
        bail!("--limit must be >= 1");
    }
    let root = data_dir()?;
    let sessions_root = root.join("sessions");
    if !sessions_root.exists() {
        return Ok(());
    }
    let filter = if session.is_some() {
        SessionListFilter::All
    } else {
        resolve_session_list_filter(all, project.as_deref())?
    };
    let mut project_dirs: Vec<PathBuf> = Vec::new();
    let mut session_filter: Option<String> = None;
    if let Some(sid) = session {
        let dir = sessions_root.join(&sid);
        if !dir.is_dir() {
            bail!("session not found: {}", dir.display());
        }
        let meta = atman_runtime::session_meta::SessionMeta::load(&dir);
        let project_root = meta.as_ref().and_then(|m| m.project_root.clone());
        let scope = match project_root {
            Some(pr) => atman_runtime::storage::resolve_project_scope_for(&pr)
                .with_context(|| format!("resolve scope for {}", pr.display()))?,
            None => atman_runtime::storage::resolve_current_project_scope()?,
        };
        project_dirs.push(scope);
        session_filter = Some(sid);
    } else {
        match &filter {
            SessionListFilter::Project { fingerprint, .. } => {
                let scope = root.join("projects").join(fingerprint);
                if scope.is_dir() {
                    project_dirs.push(scope);
                }
            }
            SessionListFilter::All => {
                let projects_root = root.join("projects");
                if projects_root.is_dir() {
                    for entry in std::fs::read_dir(&projects_root)? {
                        let path = entry?.path();
                        if path.is_dir() {
                            project_dirs.push(path);
                        }
                    }
                } else {
                    project_dirs.push(atman_runtime::storage::resolve_current_project_scope()?);
                }
            }
        }
    }
    let mut hits: Vec<(String, String, u64, String, String)> = Vec::new();
    for scope in project_dirs {
        let idx = match atman_runtime::index::AnchorIndex::open_project(&scope) {
            Ok(i) => i,
            Err(_) => continue,
        };
        let rows = match idx.fts_search_project_events(&query, session_filter.as_deref(), limit) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for row in rows {
            let snippet = extract_snippet(&row.payload, &query);
            hits.push((row.ts, row.session_id, row.seq, row.kind, snippet));
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.truncate(limit);
    if hits.is_empty() {
        println!("(no matches)");
        return Ok(());
    }
    let hdr_sid = "session";
    let hdr_seq = "seq";
    let hdr_kind = "kind";
    let hdr_ts = "ts";
    println!("{hdr_sid:<12} {hdr_seq:>6} {hdr_kind:<20} {hdr_ts:<20} snippet");
    for (ts, sid, seq, kind, snippet) in hits {
        let short_sid: String = sid.chars().take(8).collect();
        let short_ts = chrono::DateTime::parse_from_rfc3339(&ts)
            .ok()
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| ts.chars().take(19).collect::<String>());
        let short_kind: String = kind.chars().take(20).collect();
        println!("{short_sid:<12} {seq:>6} {short_kind:<20} {short_ts:<20} {snippet}");
    }
    Ok(())
}

fn extract_snippet(payload: &str, query: &str) -> String {
    let needle_lower = query.trim_matches('"').to_lowercase();
    let payload_lower = payload.to_lowercase();
    let idx = payload_lower.find(&needle_lower).unwrap_or(0);
    let start = payload
        .char_indices()
        .rev()
        .find(|(i, _)| *i <= idx.saturating_sub(40))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let end = (idx + 160).min(payload.len());
    let chunk: String = payload
        .chars()
        .skip(start)
        .take(200)
        .collect::<String>()
        .replace('\n', " ");
    let _ = end;
    chunk
}

async fn cmd_session_gc() -> Result<()> {
    let root = data_dir()?;
    let sessions = root.join("sessions");
    if !sessions.exists() {
        return Ok(());
    }
    let mut removed = 0usize;
    for entry in std::fs::read_dir(&sessions)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let events_path = path.join("events.jsonl");
        let empty = match std::fs::metadata(&events_path) {
            Ok(m) => m.len() == 0,
            Err(_) => true,
        };
        if empty {
            std::fs::remove_dir_all(&path).with_context(|| format!("rm -r {}", path.display()))?;
            removed += 1;
        }
    }
    println!("gc removed {} empty session(s)", removed);
    Ok(())
}

async fn cmd_session_sanitize(sid: String, dry_run: bool) -> Result<()> {
    use atman_runtime::message::MessagePart;

    let root = data_dir()?;
    let dir = root.join("sessions").join(&sid);
    if !dir.is_dir() {
        bail!("session not found: {}", dir.display());
    }
    let events_path = dir.join("events.jsonl");
    if !events_path.exists() {
        println!("no events.jsonl in session");
        return Ok(());
    }

    let text = tokio::fs::read_to_string(&events_path).await?;
    let mut already_degraded: std::collections::HashSet<(u64, usize)> =
        std::collections::HashSet::new();
    let mut findings: Vec<(u64, usize, String, String)> = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["type"].as_str() == Some("attachment_degraded") {
            if let (Some(seq), Some(idx)) = (v["message_seq"].as_u64(), v["part_index"].as_u64()) {
                already_degraded.insert((seq, idx as usize));
            }
            continue;
        }
        if v["type"].as_str() != Some("user_msg") {
            continue;
        }
        let Some(seq) = v["seq"].as_u64() else {
            continue;
        };
        let Some(m) = v.get("message") else { continue };
        let Ok(msg) = serde_json::from_value::<atman_runtime::message::Message>(m.clone()) else {
            continue;
        };
        for (idx, part) in msg.parts.iter().enumerate() {
            let MessagePart::Image { source } = part else {
                continue;
            };
            if already_degraded.contains(&(seq, idx)) {
                continue;
            }
            if let Err(error) = atman_runtime::attachment_store::image_bytes(source) {
                findings.push((
                    seq,
                    idx,
                    atman_runtime::attachment_store::display_name(source),
                    format!("sanitize:{error}"),
                ));
            }
        }
    }

    if findings.is_empty() {
        println!("sanitize: no attachment problems found");
        return Ok(());
    }
    println!("sanitize: found {} attachment issue(s)", findings.len());
    for (seq, idx, basename, reason) in &findings {
        println!("  msg_seq={seq} part_index={idx} {basename} → {reason}");
    }
    if dry_run {
        println!("sanitize: dry-run, no events written");
        return Ok(());
    }

    let session =
        atman_runtime::Session::open_existing_with_trust(&root, &sid, load_global_trust_config()?)
            .with_context(|| format!("open session {sid}"))?;
    let session = std::sync::Arc::new(session);
    for (seq, idx, basename, reason) in &findings {
        session.emit_attachment_degrade(*seq, *idx, basename.clone(), reason.clone());
    }
    match std::sync::Arc::try_unwrap(session) {
        Ok(s) => s.shutdown().await,
        Err(_) => atman_runtime::notify!(
            warn,
            location = Log,
            stack = dedupe("sanitize.refs_at_shutdown", 60_000),
            "sanitize: session still had refs at shutdown"
        ),
    }
    println!("sanitize: wrote {} degrade event(s)", findings.len());
    Ok(())
}

async fn cmd_session_repair_continuations(sid: String, dry_run: bool) -> Result<()> {
    let session_id: uuid::Uuid = sid.parse().context("invalid session id")?;
    let root = data_dir()?;
    let repaired = tokio::task::spawn_blocking(move || -> Result<usize> {
        if dry_run {
            let session =
                atman_runtime::flow_store::RuntimeStore::inspect_session(&root, session_id)?;
            let mut total = 0usize;
            for flow in &session.projection.flows {
                let count = session.continuation_repair_candidates(&flow.id)?.len();
                if count != 0 {
                    println!("flow {}: {} invalid continuation(s)", flow.id, count);
                }
                total += count;
            }
            return Ok(total);
        }
        let runtime = atman_runtime::flow_store::RuntimeStore::open(&root)?;
        let session = runtime.open_session(session_id)?;
        let flows: Vec<_> = session
            .projection()
            .flows
            .iter()
            .map(|flow| flow.id.clone())
            .collect();
        let mut total = 0usize;
        for flow_id in flows {
            let candidates = session.continuation_repair_candidates(&flow_id)?;
            if candidates.is_empty() {
                continue;
            }
            println!(
                "flow {}: {} invalid continuation(s)",
                flow_id,
                candidates.len()
            );
            total += session.repair_continuations(&flow_id)?.len();
        }
        Ok(total)
    })
    .await??;
    if dry_run {
        println!("repair-continuations: dry-run found {repaired} candidate(s)");
    } else {
        println!("repair-continuations: cancelled {repaired} continuation(s)");
    }
    Ok(())
}

async fn cmd_repl(resume_sid: Option<String>) -> Result<()> {
    let root = data_dir()?;
    let id = resume_sid
        .map(|sid| {
            let sid = resolve_session_prefix(&root, &sid)?;
            uuid::Uuid::parse_str(&sid).context("invalid session identity")
        })
        .transpose()?;
    match peer_repl::run(&root, id).await {
        Ok(()) => Ok(()),
        Err(error) => {
            if is_continuation_replay_error(&error)
                && let Some(session_id) = id
            {
                let count = continuation_repair_candidate_count(&root, session_id).await;
                return Err(anyhow::anyhow!(
                    "{error:#}\n\n{}",
                    continuation_repair_hint(session_id, count)
                ));
            }
            Err(error)
        }
    }
}

fn is_continuation_replay_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string();
        message.contains("continuation requires")
            || message.contains("goal continuation envelope")
            || message.contains("continuation source input")
    })
}

async fn continuation_repair_candidate_count(root: &Path, session_id: uuid::Uuid) -> Option<usize> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || -> Result<usize> {
        let session = atman_runtime::flow_store::RuntimeStore::inspect_session(&root, session_id)?;
        session
            .projection
            .flows
            .iter()
            .try_fold(0usize, |total, flow| {
                Ok(total + session.continuation_repair_candidates(&flow.id)?.len())
            })
    })
    .await
    .ok()
    .and_then(Result::ok)
}

fn continuation_repair_hint(session_id: uuid::Uuid, count: Option<usize>) -> String {
    let summary = match count {
        Some(1) => "1 repairable historical continuation found. ".to_owned(),
        Some(count) if count > 1 => {
            format!("{count} repairable historical continuations found. ")
        }
        _ => String::new(),
    };
    format!(
        "{summary}Inspect repair candidates with:\n  atman session repair-continuations {session_id} --dry-run\n\nIf candidates are reported, apply the append-only repair with:\n  atman session repair-continuations {session_id}"
    )
}

async fn loaded_rule_views(executor: &Executor) -> Result<Vec<atman_tui::RuleView>> {
    use atman_runtime::tool::{ToolArgs, ToolCtx};
    let Some(tool) = executor.tools.get("rule.fetch") else {
        return Ok(Vec::new());
    };
    let ctx = ToolCtx::new();
    let index = tool
        .call(
            ToolArgs {
                positional: Vec::new(),
                named: Vec::new(),
            },
            &ctx,
        )
        .await?;
    let Value::List(entries) = index else {
        bail!("rule.fetch returned an invalid index");
    };
    let mut result = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut rule: atman_tui::RuleView = serde_json::from_value(entry.to_json()?)?;
        let content = tool
            .call(
                ToolArgs {
                    positional: Vec::new(),
                    named: vec![("name".into(), Value::Str(rule.name.clone()))],
                },
                &ctx,
            )
            .await?;
        if let Value::Str(text) = content {
            rule.content = text;
        }
        result.push(rule);
    }
    Ok(result)
}

#[cfg(test)]
mod knowledge_panel_tests {
    use super::*;

    #[tokio::test]
    async fn loaded_rule_views_reads_active_tool_snapshot() {
        let executor = Executor::new();
        let fetch = atman_runtime::tools::memory_stubs::RuleFetch::new();
        fetch
            .set_migrated(vec![atman_runtime::migration::MigratedRule {
                name: "project-rule".into(),
                source_tool: "file".into(),
                source_path: PathBuf::from("/project/AGENTS.md"),
                scope: atman_runtime::migration::RuleScope::Project,
                content: "Keep changes small".into(),
                description: Some("style".into()),
            }])
            .await;
        executor.tools.register(Arc::new(fetch));
        let rules = loaded_rule_views(&executor).await.unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].content, "Keep changes small");
        assert_eq!(rules[0].scope, "project");
    }
}

fn spawn_provider_mutation_task<F>(
    tasks: &mut tokio::task::JoinSet<(
        atman_tui::ProviderMutationRequest,
        Result<atman_tui::ProviderMutationSuccess, String>,
    )>,
    request: atman_tui::ProviderMutationRequest,
    future: F,
) where
    F: std::future::Future<Output = Result<atman_tui::ProviderMutationSuccess>> + Send + 'static,
{
    tasks.spawn(crate::tui_panels::background(async move {
        let result = future.await.map_err(|error| format!("{error:#}"));
        (request, result)
    }));
}

async fn consume_provider_catalog_refresh_plan<F, Fut>(plan: Vec<String>, mut refresh_provider: F)
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<
            Output = Result<
                atman_runtime::provider_lifecycle::ProviderCatalogRefreshOutcome,
                atman_runtime::ProviderLifecycleError,
            >,
        >,
{
    for provider_id in plan {
        match refresh_provider(provider_id.clone()).await {
            Ok(
                atman_runtime::provider_lifecycle::ProviderCatalogRefreshOutcome::NotNeeded
                | atman_runtime::provider_lifecycle::ProviderCatalogRefreshOutcome::AlreadyInFlight,
            ) => {}
            Ok(
                atman_runtime::provider_lifecycle::ProviderCatalogRefreshOutcome::CatalogUpdated(
                    delta,
                ),
            ) => atman_runtime::notify!(
                info,
                location = Log,
                "provider catalog `{provider_id}` refreshed: +{} ~{} -{} ({} total)",
                delta.added,
                delta.updated,
                delta.removed,
                delta.total
            ),
            Ok(_) => {}
            Err(
                atman_runtime::ProviderLifecycleError::ProviderNotFound { .. }
                | atman_runtime::ProviderLifecycleError::ProviderDisabled { .. }
                | atman_runtime::ProviderLifecycleError::Stale { .. },
            ) => {}
            Err(error) => atman_runtime::notify!(
                warn,
                location = Log,
                "provider catalog `{provider_id}` refresh failed: {error}"
            ),
        }
    }
}

async fn execute_provider_mutation(
    lifecycle: &atman_runtime::provider_lifecycle::ProviderLifecycle,
    action: atman_tui::ProviderMutation,
) -> Result<atman_tui::ProviderMutationSuccess> {
    match action {
        atman_tui::ProviderMutation::Login { kind, name } => {
            if kind != atman_runtime::auth_store::ProviderKind::Codex {
                bail!("OAuth login for {kind:?} is not supported");
            }
            let (provider, delta) = crate::oauth_login::oauth_login::<
                atman_runtime::providers::codex::CodexProvider,
            >(lifecycle, &name)
            .await?;
            Ok(atman_tui::ProviderMutationSuccess::Installed {
                provider_id: provider.id,
                name: provider.name,
                kind: provider.kind,
                delta,
            })
        }
        atman_tui::ProviderMutation::SetEnabled {
            provider_id,
            enabled,
        } => {
            if !enabled {
                let change = lifecycle.disable_provider(&provider_id)?;
                return Ok(atman_tui::ProviderMutationSuccess::StateChanged {
                    provider_id,
                    enabled: Some(false),
                    change,
                    catalog: None,
                });
            }

            let provider = lifecycle
                .config_hub()
                .load_auth()?
                .providers
                .into_iter()
                .find(|provider| provider.id == provider_id)
                .with_context(|| format!("auth provider `{provider_id}` does not exist"))?;
            let expected_kind = provider.kind.clone();
            let live = atman_runtime::oauth::create_supported_managed_oauth_provider(
                &provider,
                lifecycle.config_hub().clone(),
            )?;
            let outcome = lifecycle
                .enable_provider(&provider_id, expected_kind, live)
                .await?;
            Ok(atman_tui::ProviderMutationSuccess::StateChanged {
                provider_id,
                enabled: Some(true),
                change: outcome.state,
                catalog: outcome.catalog,
            })
        }
        atman_tui::ProviderMutation::Remove { provider_id } => {
            let change = lifecycle.remove_provider(&provider_id)?;
            Ok(atman_tui::ProviderMutationSuccess::StateChanged {
                provider_id,
                enabled: None,
                change,
                catalog: None,
            })
        }
        atman_tui::ProviderMutation::RemoveConfig { name } => {
            lifecycle.remove_config_provider(&name)?;
            Ok(atman_tui::ProviderMutationSuccess::ConfigRemoved { name })
        }
        atman_tui::ProviderMutation::Refresh { provider_id } => {
            let delta = lifecycle.refresh_models(&provider_id).await?;
            Ok(atman_tui::ProviderMutationSuccess::Refreshed { provider_id, delta })
        }
        atman_tui::ProviderMutation::UpsertConfig {
            name,
            kind,
            api_key,
            api_key_env,
            base_url,
            max_tokens,
            api,
            max_tools,
            reasoning_format,
            enabled,
            create,
        } => {
            if !atman_runtime::model_registry::config_provider_types().contains(&kind.as_str()) {
                bail!("config provider kind `{kind}` is not supported");
            }
            let reasoning_format = if reasoning_format.trim().is_empty() {
                None
            } else {
                Some(
                    reasoning_format
                        .parse()
                        .map_err(|error: String| anyhow::anyhow!(error))?,
                )
            };
            let update = atman_runtime::config_hub::ProviderConfigUpdate {
                name: &name,
                kind: &kind,
                api_key: (!api_key.is_empty()).then_some(api_key.as_str()),
                api_key_env: (!api_key_env.is_empty()).then_some(api_key_env.as_str()),
                base_url: (!base_url.is_empty()).then_some(base_url.as_str()),
                max_tokens,
                api,
                max_tools,
                reasoning_format,
                prompt_cache_key: None,
                enabled,
            };
            if create {
                lifecycle.create_config_provider(update)?
            } else {
                lifecycle.update_config_provider(update)?
            }
            Ok(atman_tui::ProviderMutationSuccess::ConfigSaved {
                name,
                created: create,
            })
        }
        _ => bail!("provider mutation is not supported by this host"),
    }
}

fn execute_model_mutation(
    hub: &atman_runtime::config_hub::ConfigHub,
    action: &atman_tui::ModelMutation,
) -> Result<atman_tui::ModelMutationSuccess> {
    match action {
        atman_tui::ModelMutation::Upsert {
            old_name,
            name,
            model,
            provider,
            context_budget,
            reasoning,
            max_tokens,
            api,
            enabled,
        } => {
            hub.upsert_model(atman_runtime::model_registry::ModelConfigUpdate {
                old_name: old_name.as_deref(),
                name,
                model,
                provider: provider.as_deref(),
                context_budget: *context_budget,
                reasoning: reasoning.clone(),
                capabilities: None,
                image_detail: None,
                max_tokens: *max_tokens,
                api: *api,
                enabled: *enabled,
            })?;
            Ok(atman_tui::ModelMutationSuccess::Saved { name: name.clone() })
        }
        atman_tui::ModelMutation::Remove { name } => {
            hub.remove_model(name)?;
            Ok(atman_tui::ModelMutationSuccess::Removed { name: name.clone() })
        }
    }
}

fn storage_scope_name(scope: atman_runtime::storage::StorageScope) -> &'static str {
    match scope {
        atman_runtime::storage::StorageScope::Global => "global",
        atman_runtime::storage::StorageScope::Local => "local",
    }
}

fn apply_form_settings(
    session: &atman_runtime::Session,
    form_id: &str,
    submission: &atman_runtime::form::FormSubmission,
) -> Result<Option<atman_tui::TuiCommand>> {
    match form_id {
        "session_move_path" => {
            if let atman_runtime::form::FormSubmission::Submitted { answers } = submission {
                let Some(atman_runtime::form::FormAnswer::TextEntered { text }) = answers.first()
                else {
                    anyhow::bail!("working directory is missing");
                };
                let mut meta = atman_runtime::session_meta::SessionMeta::load(session.dir())
                    .context("session metadata is unavailable")?;
                meta.rebase(&PathBuf::from(text));
                meta.save(session.dir())?;
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn submit_form_to_tui(
    session: std::sync::Arc<atman_runtime::Session>,
    request_id: u64,
    form_id: String,
    submission: atman_runtime::form::FormSubmission,
    commands: tokio::sync::mpsc::UnboundedSender<atman_tui::TuiCommand>,
) {
    tokio::spawn(async move {
        let result = async {
            if let Some(command) = apply_form_settings(&session, &form_id, &submission)? {
                let _ = commands.send(command);
            }
            Ok::<_, anyhow::Error>(session.forms().submit(&form_id, submission).await?)
        }
        .await
        .map_err(|error| error.to_string());
        let _ = commands.send(atman_tui::TuiCommand::FormSubmissionResult {
            request_id,
            form_id,
            result,
        });
    });
}

fn execute_project_mutation(
    data_root: &Path,
    active_project_fingerprint: Option<&str>,
    mutation: &atman_tui::ProjectMutation,
) -> Result<(Vec<atman_runtime::project_catalog::ProjectRecord>, String)> {
    let store = atman_runtime::project_catalog::ProjectCatalogStore::new(data_root);
    let (projects, message) = match mutation {
        atman_tui::ProjectMutation::SetPinned {
            fingerprint,
            pinned,
        } => {
            anyhow::ensure!(
                store.set_pinned(fingerprint, *pinned)?,
                "project is not registered"
            );
            (
                store.load()?.projects,
                if *pinned {
                    "Project pinned"
                } else {
                    "Project unpinned"
                },
            )
        }
        atman_tui::ProjectMutation::SetArchived {
            fingerprint,
            archived,
        } => {
            anyhow::ensure!(
                store.set_archived(fingerprint, *archived)?,
                "project is not registered"
            );
            (
                store.load()?.projects,
                if *archived {
                    "Project archived"
                } else {
                    "Project restored"
                },
            )
        }
        atman_tui::ProjectMutation::Delete { fingerprint } => (
            store
                .delete_archived(fingerprint, active_project_fingerprint)?
                .projects,
            "Project data deleted",
        ),
    };
    Ok((projects, message.into()))
}

fn switch_smart_model(
    hub: &atman_runtime::config_hub::ConfigHub,
    providers: &atman_runtime::provider::ProviderRegistry,
    session: &atman_runtime::Session,
    requested_model: &str,
) -> Result<String, String> {
    let active_model = resolve_smart_model(hub, providers, session, requested_model)?;
    hub.update_alias(Some("smart"), "smart", &active_model)
        .map_err(|error| error.to_string())?;
    session.set_current_model(active_model.clone());
    Ok(active_model)
}

fn resolve_smart_model(
    hub: &atman_runtime::config_hub::ConfigHub,
    providers: &atman_runtime::provider::ProviderRegistry,
    session: &atman_runtime::Session,
    requested_model: &str,
) -> Result<String, String> {
    if !std::sync::Arc::ptr_eq(hub.models(), providers.models()) {
        return Err(
            "configuration and provider connections belong to different model scopes".into(),
        );
    }
    session
        .bind_model_registry(providers.models().clone())
        .map_err(|error| error.to_string())?;
    use atman_runtime::user_input::preference_authority::{
        PreferenceRejection, resolve_input_model,
    };
    let settings = session.input_preferences();
    resolve_input_model(
        &providers.models().snapshot(),
        providers,
        requested_model,
        settings
            .as_ref()
            .and_then(|settings| settings.model.as_deref()),
    )
    .map_err(|reason| match reason {
        PreferenceRejection::InvalidSelection => "model or provider is disabled".into(),
        _ => "provider is not available in this process".into(),
    })
}

fn tui_mode_requested() -> bool {
    if let Ok(v) = std::env::var("ATMAN_NO_TUI")
        && matches!(v.as_str(), "1" | "true" | "yes" | "on")
    {
        return false;
    }
    if let Ok(v) = std::env::var("ATMAN_TUI")
        && matches!(v.as_str(), "0" | "false" | "no" | "off")
    {
        return false;
    }
    std::env::var("ATMAN_REPL_NON_INTERACTIVE").is_err()
}

type ExternalPrinter = Box<dyn rustyline::ExternalPrinter + Send>;

fn spawn_stdin_reader(
    tx: tokio::sync::mpsc::UnboundedSender<String>,
    printer_tx: tokio::sync::oneshot::Sender<Option<ExternalPrinter>>,
) {
    let non_interactive = std::env::var("ATMAN_REPL_NON_INTERACTIVE").is_ok();
    std::thread::spawn(move || {
        if non_interactive {
            let _ = printer_tx.send(None);
            use std::io::BufRead;
            let stdin = std::io::stdin();
            let locked = stdin.lock();
            for line in locked.lines() {
                let Ok(l) = line else { break };
                if tx.send(l).is_err() {
                    break;
                }
            }
        } else {
            use rustyline::error::ReadlineError;
            use rustyline::history::DefaultHistory;
            use rustyline::{Config, Editor};
            let config = Config::builder().auto_add_history(true).build();
            let completer = repl_completer::AtmanCompleter::new(config_dir().ok());
            let mut editor: Editor<repl_completer::AtmanCompleter, DefaultHistory> =
                match Editor::with_config(config) {
                    Ok(e) => e,
                    Err(e) => {
                        atman_runtime::notify!(error, "rustyline init failed: {e}");
                        let _ = printer_tx.send(None);
                        return;
                    }
                };
            editor.set_helper(Some(completer));
            let printer: Option<ExternalPrinter> = match editor.create_external_printer() {
                Ok(p) => Some(Box::new(p)),
                Err(e) => {
                    atman_runtime::notify!(warn, "external printer unavailable: {e}");
                    None
                }
            };
            let _ = printer_tx.send(printer);
            loop {
                match editor.readline("atman> ") {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(ReadlineError::Eof) | Err(ReadlineError::Interrupted) => break,
                    Err(e) => {
                        atman_runtime::notify!(error, "readline error: {e}");
                        break;
                    }
                }
            }
        }
    });
}

fn render_note(printer: &mut Option<ExternalPrinter>, s: String) {
    emit(printer, format!("[atman] {s}\n"));
}

fn emit(printer: &mut Option<ExternalPrinter>, s: String) {
    match printer.as_mut() {
        Some(p) => {
            let _ = p.print(s);
        }
        None => {
            print!("{s}");
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
    }
}

struct SessionRow {
    sid: String,
    mtime: std::time::SystemTime,
    goal: Option<String>,
    project: Option<String>,
}

fn legacy_startup_entry(
    root: &Path,
    row: SessionRow,
    now: std::time::SystemTime,
) -> atman_tui::app::StartupSessionEntry {
    let age_secs = now
        .duration_since(row.mtime)
        .map(|age| age.as_secs())
        .unwrap_or(0);
    let event_count =
        atman_runtime::session_meta::SessionStats::inspect(&root.join("sessions").join(&row.sid))
            .map(|stats| stats.event_count)
            .unwrap_or(0);
    atman_tui::app::StartupSessionEntry {
        short_id: row.sid.chars().take(8).collect(),
        target: atman_tui::app::StartupSessionTarget::Legacy(row.sid),
        goal: row.goal,
        project: row.project,
        activity: format!("{}  ·  {event_count} events", format_age(age_secs)),
    }
}

fn list_recent_sessions(
    root: &Path,
    cap: usize,
    query: Option<&atman_runtime::session_meta::SessionDiscoveryQuery>,
) -> Result<Vec<SessionRow>> {
    let sessions_dir = root.join("sessions");
    if !sessions_dir.exists() {
        return Ok(Vec::new());
    }
    let mut rows: Vec<SessionRow> = Vec::new();
    for entry in std::fs::read_dir(&sessions_dir)? {
        let e = entry?;
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        let meta = atman_runtime::session_meta::SessionMeta::load(&path);
        if query.is_some_and(|query| !query.matches_meta(meta.as_ref())) {
            continue;
        }
        let sid = e.file_name().to_string_lossy().to_string();
        let events = path.join("events.jsonl");
        let mtime = match events.metadata() {
            Ok(m) => m.modified().unwrap_or(std::time::UNIX_EPOCH),
            Err(_) => continue,
        };
        let goal_path = path.join("goal.txt");
        let goal = std::fs::read_to_string(&goal_path)
            .ok()
            .map(|s| s.trim_end().to_string())
            .filter(|s| !s.is_empty());
        let project = meta
            .and_then(|m| m.project_root)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
        rows.push(SessionRow {
            sid,
            mtime,
            goal,
            project,
        });
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.mtime));
    rows.truncate(cap);
    Ok(rows)
}

fn format_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

fn resolve_todo_id(
    s: &str,
    list: &[atman_runtime::memory::todo::Todo],
) -> Result<atman_runtime::memory::MemoryId, String> {
    if let Ok(id) = atman_runtime::memory::MemoryId::parse(s) {
        return Ok(id);
    }
    if let Ok(idx) = s.parse::<usize>() {
        if let Some(t) = list.get(idx) {
            return Ok(t.id.clone());
        }
        return Err(format!("index {idx} out of range"));
    }
    Err(format!("bad todo id `{s}` (use uuid or list index)"))
}

fn todo_rows(todos: &[atman_runtime::memory::todo::Todo]) -> Vec<String> {
    use atman_runtime::memory::todo::TodoStatus;
    if todos.is_empty() {
        return vec!["No todos yet".into()];
    }
    todos
        .iter()
        .enumerate()
        .map(|(i, todo)| {
            let glyph = match todo.status {
                TodoStatus::Pending => "○",
                TodoStatus::InProgress => "⚡",
                TodoStatus::Done => "✓",
                TodoStatus::Cancelled => "✗",
            };
            format!("  {i:>2}  {glyph} {}  ({})", todo.where_, todo.id)
        })
        .collect()
}

async fn compact_context(
    session: &Session,
    providers: &atman_runtime::provider::ProviderRegistry,
) -> Result<String> {
    use atman_runtime::compaction::{CompactOutcome, compact_now};
    let model = session.last_model();
    let model = if model.is_empty() { "smart" } else { &model };
    Ok(match compact_now(session, model, providers).await? {
        CompactOutcome::Applied(result) => format!(
            "Compacted context: {} → {} tokens",
            result.before_tokens, result.after_tokens
        ),
        CompactOutcome::Unchanged => "Context unchanged: no smaller window available".into(),
        CompactOutcome::Rejected => "Compaction rejected; context unchanged".into(),
    })
}

fn sidebar_mode(argument: &str) -> Result<Option<atman_tui::sidebar::SidebarMode>> {
    atman_tui::sidebar::SidebarMode::parse_command(argument).map_err(anyhow::Error::msg)
}

fn copy_payload(
    argument: &str,
    messages: &[atman_runtime::message::Message],
) -> Result<Option<String>> {
    use atman_runtime::message::{MessagePart, MessageRole};
    match argument.trim() {
        "" | "last" | "last-message" => Ok(messages
            .iter()
            .rev()
            .find(|message| message.role == MessageRole::Assistant)
            .map(|message| {
                message
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        MessagePart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            })
            .filter(|text| !text.is_empty())),
        "last-tool" => Ok(messages.iter().rev().find_map(|message| {
            message.parts.iter().rev().find_map(|part| match part {
                MessagePart::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
        })),
        value => anyhow::bail!("unknown copy target `{value}`; use last-message | last-tool"),
    }
}

fn write_osc52(payload: &str) {
    use base64::Engine;
    use std::io::Write;
    let encoded = base64::engine::general_purpose::STANDARD.encode(payload.as_bytes());
    let seq = format!("\x1b]52;c;{encoded}\x07");
    let _ = std::io::stderr().write_all(seq.as_bytes());
    let _ = std::io::stderr().flush();
}

pub fn load_model_config_from_disk() {
    let Ok(hub) = atman_runtime::config_hub::ConfigHub::global() else {
        return;
    };
    match hub.migrate_and_reload_models() {
        Ok(atman_runtime::model_registry::ModelMigrationOutcome::Migrated { backup }) => {
            atman_runtime::notify!(
                info,
                "config.toml migrated to v2 format (backup at {})",
                backup.display()
            );
        }
        Ok(atman_runtime::model_registry::ModelMigrationOutcome::NotNeeded) => {}
        Err(error) => atman_runtime::notify!(
            error,
            "config.toml migration/reload failed; disk migration may already be committed: {error}"
        ),
    }
}

fn load_auto_snapshot() -> bool {
    let env_value = std::env::var("ATMAN_AUTO_SNAPSHOT").ok();
    if select_auto_snapshot(env_value.as_deref(), None) {
        return true;
    }
    atman_runtime::config_hub::ConfigHub::global()
        .and_then(|hub| hub.auto_snapshot())
        .ok()
        .flatten()
        .unwrap_or(false)
}

fn select_auto_snapshot(env_value: Option<&str>, config_value: Option<bool>) -> bool {
    env_value.is_some_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"))
        || config_value.unwrap_or(false)
}

fn auto_snapshot_flows(source_path: &Path, program: &LinkedProgram) {
    let project_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let registry = match atman_runtime::flow_registry::FlowRegistry::open(&project_root) {
        Ok(r) => r,
        Err(e) => {
            atman_runtime::notify!(error, "auto_snapshot: open registry failed: {e}");
            return;
        }
    };
    let meta = match atman_runtime::flow_meta::FlowMeta::from_source(
        source_path,
        program.entry_source(),
    ) {
        Ok(m) => m,
        Err(e) => {
            atman_runtime::notify!(error, "auto_snapshot: read meta failed: {e}");
            return;
        }
    };
    for flow in &program.entry_file().flows {
        let name = &flow.name.name;
        match registry.snapshot_program(name, program, &meta) {
            Ok(atman_runtime::flow_registry::SnapshotOutcome::Inserted(rev)) => {
                atman_runtime::notify!(
                    debug,
                    "auto_snapshot: {name} @ {} (id={})",
                    rev.version,
                    rev.id
                )
            }
            Ok(atman_runtime::flow_registry::SnapshotOutcome::UnchangedFromLatest(_)) => {}
            Err(e) => atman_runtime::notify!(error, "auto_snapshot: {name}: {e}"),
        }
    }
}

async fn cmd_cost(session_id: Option<String>, all: bool) -> Result<()> {
    let root = data_dir()?;
    if all {
        return cmd_cost_all(&root).await;
    }
    let sid = match session_id {
        Some(s) => s,
        None => latest_session(&root)?
            .with_context(|| format!("no sessions found under {}", root.display()))?,
    };
    if let Some(summary) = session_catalog::cost(&root, &sid)? {
        print_cost_summary(&format!("session {sid}"), &summary);
        return Ok(());
    }
    let path = root.join("sessions").join(&sid).join("events.jsonl");
    if !path.exists() {
        bail!("events file not found: {}", path.display());
    }
    let contents = tokio::fs::read_to_string(&path).await?;
    let summary = aggregate_cost(&contents);
    print_cost_summary(&format!("session {sid}"), &summary);
    Ok(())
}

async fn cmd_cost_all(root: &Path) -> Result<()> {
    let sessions_dir = root.join("sessions");
    let mut per_session: Vec<(String, CostSummary)> = Vec::new();
    let mut combined = CostSummary::default();
    let mut sessions_walked = 0u64;
    let mut entries: Vec<std::fs::DirEntry> = if sessions_dir.exists() {
        std::fs::read_dir(&sessions_dir)
            .with_context(|| format!("read_dir {}", sessions_dir.display()))?
            .collect::<std::io::Result<_>>()?
    } else {
        Vec::new()
    };
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let sid = entry.file_name().to_string_lossy().to_string();
        let events = entry.path().join("events.jsonl");
        if !events.exists() {
            continue;
        }
        let contents = match tokio::fs::read_to_string(&events).await {
            Ok(c) => c,
            Err(_) => continue,
        };
        let summary = aggregate_cost(&contents);
        if summary.total_calls == 0 {
            continue;
        }
        sessions_walked += 1;
        combined.merge(&summary);
        per_session.push((sid, summary));
    }
    for id in atman_runtime::flow_store::RuntimeStore::session_ids(root)? {
        let summary = session_catalog::cost(root, &id.to_string())?
            .context("persistent session disappeared")?;
        if summary.total_calls != 0 {
            sessions_walked += 1;
            combined.merge(&summary);
            per_session.push((id.to_string(), summary));
        }
    }
    if per_session.is_empty() {
        println!(
            "[atman] cost --all: no llm_call events found under {}",
            sessions_dir.display()
        );
        return Ok(());
    }
    println!("[atman] cost across {sessions_walked} session(s)");
    println!();
    print_cost_summary("all sessions", &combined);
    println!();
    println!("per-session totals (calls | in | cached | cache_wr | out | reasoning | wall_ms):");
    for (sid, summary) in &per_session {
        let (calls, input, cached, cache_write, output, reasoning, wall) = summary.grand_totals();
        println!(
            "  {sid:<40} {calls:>6} {input:>10} {cached:>10} {cache_write:>10} {output:>10} {reasoning:>10} {wall:>10}"
        );
    }
    Ok(())
}

#[derive(Default)]
struct CostSummary {
    by_model: std::collections::BTreeMap<String, ModelTotals>,
    total_calls: u64,
}

#[derive(Default, Clone, Copy)]
struct ModelTotals {
    calls: u64,
    input: u64,
    cached: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
    wall_ms: u64,
}

impl CostSummary {
    fn record(&mut self, model: String, usage: atman_runtime::provider::TokenUsage, wall_ms: u64) {
        let entry = self.by_model.entry(model).or_default();
        entry.calls += 1;
        entry.input += usage.input;
        entry.cached += usage.cached_input;
        entry.cache_write += usage.cache_write;
        entry.output += usage.output;
        entry.reasoning += usage.reasoning_tokens;
        entry.wall_ms += wall_ms;
        self.total_calls += 1;
    }

    fn merge(&mut self, other: &CostSummary) {
        for (model, m) in &other.by_model {
            let entry = self.by_model.entry(model.clone()).or_default();
            entry.calls += m.calls;
            entry.input += m.input;
            entry.cached += m.cached;
            entry.cache_write += m.cache_write;
            entry.output += m.output;
            entry.reasoning += m.reasoning;
            entry.wall_ms += m.wall_ms;
        }
        self.total_calls += other.total_calls;
    }

    fn grand_totals(&self) -> (u64, u64, u64, u64, u64, u64, u64) {
        let mut acc = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
        for m in self.by_model.values() {
            acc.0 += m.calls;
            acc.1 += m.input;
            acc.2 += m.cached;
            acc.3 += m.cache_write;
            acc.4 += m.output;
            acc.5 += m.reasoning;
            acc.6 += m.wall_ms;
        }
        acc
    }
}

fn aggregate_cost(events_jsonl: &str) -> CostSummary {
    let mut summary = CostSummary::default();
    for line in events_jsonl.lines() {
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v["type"] != "llm_call" {
            continue;
        }
        let model = v["model"].as_str().unwrap_or("<unknown>").to_string();
        let usage = atman_runtime::provider::TokenUsage {
            input: v["usage"]["input"].as_u64().unwrap_or(0),
            cached_input: v["usage"]["cached_input"].as_u64().unwrap_or(0),
            cache_write: v["usage"]["cache_write"].as_u64().unwrap_or(0),
            output: v["usage"]["output"].as_u64().unwrap_or(0),
            reasoning_tokens: v["usage"]["reasoning_tokens"].as_u64().unwrap_or(0),
        };
        let wall = v["wallclock_ms"].as_u64().unwrap_or(0);
        summary.record(model, usage, wall);
    }
    summary
}

fn print_cost_summary(header: &str, summary: &CostSummary) {
    println!("{header}");
    println!("total llm_calls: {}", summary.total_calls);
    println!();
    println!(
        "{:<32} {:>6} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "model", "calls", "in", "cached", "cache_wr", "out", "reasoning", "wall_ms"
    );
    for (model, m) in &summary.by_model {
        println!(
            "{:<32} {:>6} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
            model, m.calls, m.input, m.cached, m.cache_write, m.output, m.reasoning, m.wall_ms
        );
    }
}

const MONITOR_HTML: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="dark light"><title>atman monitor</title>
<style>
/* Terminal theme tokens. tb/tf page; wb band; wd selected band; wo code well; wh hover; wt soft text; wa strong text; wm muted; wl line; ti bright; mf faint; nwb/neb warn/error band. */
:root{--tb:#0c0c0c;--tf:#ccc;--wb:#101318;--wd:#171a20;--wo:#14171c;--wh:#222730;--wt:#8a909a;--wa:#d4d8e0;--wm:#6a707a;--wl:#3a404a;--ti:#e5e5e5;--mf:#7f7f7f;--ac:#00cdcd;--ok:#00cd00;--wn:#cdcd00;--er:#cd0000;--nwb:#261e10;--neb:#281416}
@media (prefers-color-scheme:light){:root{--tb:#fafafa;--tf:#202020;--wb:#f1f3f5;--wd:#e1e3e7;--wo:#f0f1f2;--wh:#d9e2e7;--wt:#4e545e;--wa:#1c1e22;--wm:#707680;--wl:#aeb4be;--ti:#1e1e1e;--mf:#8c8c8c;--ac:#0078a0;--ok:#008000;--wn:#b48200;--er:#b40000;--nwb:#f8ecd2;--neb:#fadcdc}}
*{box-sizing:border-box;border-radius:0;box-shadow:none}
html,body{margin:0;height:100%}
body{font:13px/20px ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;background:var(--tb);color:var(--tf)}
button{font:inherit;color:inherit;background:transparent;border:0;padding:0;cursor:pointer;text-align:left}
:focus-visible{outline:1px solid var(--ac);outline-offset:-1px}
sup{font-size:10px;line-height:0;color:var(--wn);margin-left:2px}
.mf,dt,.m{color:var(--mf);font-weight:400}
.app{display:flex;flex-direction:column;height:100vh;height:100dvh;overflow:hidden;background:var(--tb);color:var(--tf)}
.top{display:flex;align-items:center;gap:2ch;padding:0 1ch;height:40px;flex:none;background:var(--wb)}
.tt{color:var(--wt)}
.st{margin-left:auto;font-weight:700;white-space:nowrap}
.st.live{color:var(--ok)}.st.retry,.st.connecting{color:var(--wn)}.st.closed{color:var(--er)}.st.file{color:var(--wt)}
@media(prefers-reduced-motion:reduce){*{animation:none!important;transition:none!important;scroll-behavior:auto!important}}
.bn{display:flex;flex-wrap:wrap;align-items:center;gap:0 2ch;padding:0 1ch;min-height:40px;flex:none;color:var(--wn);background:var(--nwb)}
.bn.err{color:var(--er);background:var(--neb)}
.bn span{color:var(--wm);flex-basis:100%;padding-left:2ch;order:3}
.bn .bt{margin-left:auto;order:2}
.bt{padding:0 1ch;color:var(--ti)}
.bt:hover,.fb:hover,.ss:hover{background:var(--wh)}
.bd{display:flex;flex:1;min-height:0}
.rail{width:26ch;flex:none;padding:20px 1ch 0;overflow:auto}
.sh{display:flex;justify-content:space-between;gap:1ch;color:var(--ac);font-weight:700;white-space:pre}
.sh span:first-child{overflow:hidden}
.ss{display:block;width:100%;min-height:40px;padding:0 1ch;margin:0 0 1px;background:var(--wb);border-left:2px solid transparent}
.ss[aria-current=true]{background:var(--wd);border-left-color:var(--ac)}
.ss b{display:block;font-weight:400;color:var(--wa);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.ss small{display:flex;flex-wrap:wrap;gap:0 1ch;font-size:13px;color:var(--wm)}
.ss .e{color:var(--er);font-weight:700}
.sel{display:none;margin:20px 1ch 0;height:40px;padding:0 1ch;border:1px solid var(--wl);background:var(--wb);color:var(--tf);font:inherit}
.main{flex:1;min-width:0;display:flex;flex-direction:column;gap:20px;padding:20px 1ch 0 2ch}
.sum{flex:none}
.tiles{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:1ch}
.tile{background:var(--wb);padding:0 1ch;min-width:0;color:var(--wm);overflow:hidden;white-space:nowrap;text-overflow:ellipsis}
.tile b{color:var(--ti);margin-right:1ch}
.tile i{font-style:normal;color:var(--er)}
.tile span{display:block}
.g{display:flex;flex-wrap:wrap;gap:0 1ch;align-items:baseline;margin-top:10px;color:var(--wt)}
.bar{color:var(--ac);letter-spacing:0;white-space:nowrap}
.bar s{text-decoration:none;color:var(--wl)}
.g.w .bar,.g.w b{color:var(--wn)}.g.c .bar,.g.c b{color:var(--er)}
.g b{font-weight:400}
.g .bt{margin-left:auto}
.brk{display:flex;flex-wrap:wrap;gap:0 2ch;color:var(--wm)}
.blk{white-space:pre;overflow:hidden;color:var(--wm)}
.k1{color:var(--ac)}.k2{color:var(--ok)}.k3{color:var(--wn)}
.flt{flex:1;min-height:0;display:flex;flex-direction:column}
.fl{display:flex;flex-wrap:wrap;align-items:center}
.fb{padding:0 1ch;color:var(--mf)}
.fb[aria-pressed=true]{color:var(--ti);font-weight:700;text-decoration:underline;text-underline-offset:4px}
.fb.p{color:var(--er)}
.tl{flex:1;min-height:0;overflow:auto;padding:0 1ch;border-left:1px dashed var(--wl)}
.tn{display:flex;align-items:center;gap:1ch;margin:20px 0 0;color:var(--wt);font-weight:700}
.tn:first-child{margin-top:0}
.tn::after{content:"";flex:1;border-top:1px dashed var(--wl)}
.tn.ok,.tn.er{margin:0;font-weight:400}.tn.ok{color:var(--ok)}.tn.er{color:var(--er)}
.tn.ok::after,.tn.er::after{display:none}
.more{display:block;width:100%;min-height:40px;padding:0 1ch;color:var(--wt)}
.more:hover{background:var(--wh)}
.ev{display:grid;grid-template-columns:4ch minmax(0,1fr) auto;gap:0 1ch;width:100%;min-height:40px;padding:0 1ch;margin:0 0 1px;background:var(--wb);align-items:center}
.ev.er{background:var(--neb)}.ev.wn{background:var(--nwb)}
.ev:hover{background:var(--wh)}
.ev[aria-expanded=true]{background:var(--wd)}
.ev.dim .nm{font-weight:400;color:var(--wt)}
.l1,.l2{display:block;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.nm{font-weight:700;color:var(--wa)}
.ar{color:var(--wm);margin-left:1ch}
.l2{color:var(--wt)}.l2.er{color:var(--er)}.l2.wn{color:var(--wn)}
.rt{display:flex;flex-direction:column;align-items:flex-end;color:var(--wm)}
.ic{white-space:pre;font-weight:700;color:var(--mf)}
.ic.ok{color:var(--ok)}.ic.er{color:var(--er)}.ic.so,.ic.wn{color:var(--wn)}.ic.ru{color:var(--ac)}.ic.in{color:var(--wt)}
.b{font-weight:700;color:var(--mf)}
.b.er{color:var(--er)}.b.so{color:var(--wn);text-decoration:underline dashed;text-underline-offset:4px}.b.wn{color:var(--wn)}
.det{width:42ch;flex:none;border-left:1px dashed var(--wl);background:var(--wd);padding:20px 1ch 0;overflow:auto;display:flex;flex-direction:column;gap:20px}
.det[hidden]{display:none}
.dtl{margin:0 0 1px 2ch;padding:0 1ch 20px;background:var(--wd);border-left:1px dashed var(--wl);display:flex;flex-direction:column;gap:10px}
.dh{display:flex;align-items:center;gap:1ch;min-height:20px}
.dh h2{margin:0;font:inherit;font-weight:700;color:var(--wa);flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
dl{display:grid;grid-template-columns:auto minmax(0,1fr);gap:0 2ch;margin:0}
dd{margin:0;overflow-wrap:anywhere;color:var(--wa)}
.nt{color:var(--wn);border-left:1px dashed var(--wn);padding-left:1ch}
.empty{margin:0;padding:0 1ch;color:var(--mf)}
pre{margin:0;padding:10px 1ch;background:var(--wo);font:12px/20px ui-monospace,Menlo,monospace;white-space:pre-wrap;word-break:break-all;max-height:240px;overflow:auto;color:var(--wt)}
code{background:var(--wo);padding:0 1ch}
@media(max-width:760px){
.rail{display:none}.sel{display:block}
.tiles{grid-template-columns:repeat(2,minmax(0,1fr))}
.main{overflow:auto;padding-left:1ch}
.flt{flex:none}
.tl{flex:none;min-height:280px;overflow:visible}
.rt .t,.mx,.tt+.mf,.md{display:none}
.det{display:none}
}
</style></head><body>
<div class="app" id="app">
<header class="top" id="top"></header>
<div id="bn"></div>
<select class="sel" id="sel" aria-label="Session"></select>
<div class="bd">
<nav class="rail" id="rail" aria-label="Sessions"></nav>
<main class="main" id="main">
<section class="sum" id="sum" aria-label="Usage"></section>
<section class="flt"><div id="evh"></div><div class="fl" id="fl" role="group" aria-label="Filter events"></div><div class="tl" id="tl" tabindex="0" aria-label="Events"></div></section>
</main>
<aside class="det" id="det" aria-label="Event details"></aside>
</div>
</div>
<script>
const params=new URLSearchParams(location.search);
const daemonBase=params.get('daemon')||'';
const daemonToken=params.get('token')||'';
const useSse=daemonBase.length>0;
const $=id=>document.getElementById(id);
const NARROW=matchMedia('(max-width: 760px)');
let activeSse=null,selectionVersion=0,rpcId=0,ctxTimer=null,paintQueued=false;
const ST={sessions:[],sessErr:null,sid:null,instance:null,m:newModel(),f:'all',sel:null,bd:false,conn:null,tries:0,ctx:null,limit:400,fk:null,stick:true};
const LAST={};

/* ---------- helpers ---------- */
function esc(s){return String(s==null?'':s).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
const short=(s,n)=>(s=String(s==null?'':s)).length>n?s.slice(0,n-1)+'…':s;
const hms=i=>i?String(i).slice(11,19):'';
const ms=(a,b)=>a&&b?new Date(b)-new Date(a):null;
const fmtMs=n=>n==null||isNaN(n)?'':n<1000?n+' ms':(n/1000).toFixed(n<10000?1:0)+' s';
const fmtN=n=>n>=10000?(n/1000).toFixed(1)+'k':String(n|0);
const sup=n=>`<sup>${n}</sup>`;
const pct=(a,b)=>b>0?Math.round(a/b*100):0;
async function fetchJson(url){const r=await fetch(url);if(!r.ok)throw new Error('HTTP '+r.status);return r.json();}
async function rpc(method,p){
  const r=await fetch(daemonBase+'/rpc',{method:'POST',headers:{'Content-Type':'application/json',...(daemonToken?{'Authorization':'Bearer '+daemonToken}:{})},body:JSON.stringify({jsonrpc:'2.0',id:++rpcId,method,params:p})});
  let o;try{o=await r.json();}catch(_){o={};}
  if(!r.ok||o.error)throw new Error((o.error&&o.error.message)||'HTTP '+r.status);
  return o.result;
}
/* Write html only when it changed, so hover, selects and scroll survive the 5 s session poll. */
function setHtml(id,h){if(LAST[id]===h)return;LAST[id]=h;$(id).innerHTML=h;}

/* ---------- data model ---------- */
function newModel(){return{rows:[],tools:new Map(),turns:[],turn:null,calls:[],seen:new Set(),last:0};}
/* Heuristic (client side): the runtime reports the call as ok, so a failure is guessed from ok:false, is_error or a non-zero exit_code in the result JSON. */
function inferSoft(c){
  let o;try{o=JSON.parse(c);}catch(_){return null;}
  return!o||typeof o!=='object'?null:o.ok===false?'ok:false':o.is_error===true?'is_error:true':o.exit_code?'exit '+o.exit_code:null;
}
function useTurn(m,t){if(t&&t!==m.turn){m.turn=t;if(!m.turns.includes(t))m.turns.push(t);}}
function addRow(m,r){r.id=m.rows.length;r.turn=m.turn;m.rows.push(r);return r;}
function miscRow(m,name,raw,seq,ts){return addRow(m,{kind:'misc',cat:'other',name:String(name||'event'),raw,seq,ts});}
function toolRow(m,id,seq){let t=m.tools.get(id);if(!t){t=addRow(m,{kind:'tool',cat:'tool',tid:id,name:'?',args:'',seq});m.tools.set(id,t);}return t;}
function setResult(m,id,content,isErr,ts){
  const t=toolRow(m,id);
  t.result=typeof content==='string'?content:JSON.stringify(content);
  t.isErr=!!isErr;t.t1=ts||t.t1;t.soft=t.isErr?null:inferSoft(t.result);
}
function toolStatus(t){
  if(t.denied!=null)return'denied';
  if(t.isErr)return'error';
  if(t.result!==undefined)return t.soft?'soft':'ok';
  return t.waiting?'waiting':'running';
}
function messageParts(m,msg,seq,ts){
  const role=msg&&msg.role,kind={user:'user',assistant:'asst',system:'sys'}[role];
  for(const p of(msg&&msg.parts)||[]){
    if((p.type==='text'||p.type==='peer_input')&&kind)addRow(m,{kind,cat:'msg',seq,ts,text:p.text,raw:msg});
    else if(p.type==='tool_use'){const t=toolRow(m,p.id,seq);t.name=p.name;t.input=p.input;t.intent=t.intent||p.intent;}
    else if(p.type==='tool_result')setResult(m,p.tool_use_id,p.content,p.is_error,ts);
  }
}
function handleEvent(m,a,ts,seq){
  const t=a&&a.type;
  if(t==='llm_call'){
    const bad=!!(a.status&&a.status.kind==='errored');
    m.calls.push({usage:a.usage||{},wall:a.wallclock_ms||0,bad});
    addRow(m,{kind:'llm',cat:'llm',ts,seq,bad,a});
  }else if(t==='tool_node'){const r=toolRow(m,a.tool_use_id,seq);Object.assign(r,{name:a.tool_name,args:a.args_preview,t0:ts});if(a.call_intent)r.intent=a.call_intent;}
  else if(t==='tool_result_msg'){messageParts(m,a.message,seq,ts);}
  else if(t==='tool_pending_approval'){const r=toolRow(m,a.tool_use_id,seq);Object.assign(r,{name:a.tool_name,args:a.args_preview,waiting:1,level:a.level,preview:a.preview,t0:r.t0||ts});}
  else if(t==='tool_approved'){const r=toolRow(m,a.tool_use_id,seq);r.waiting=0;r.decidedBy=a.decided_by;}
  else if(t==='tool_denied'){const r=toolRow(m,a.tool_use_id,seq);r.waiting=0;r.denied=a.reason||'';}
  else miscRow(m,t,a,seq,ts);
}
function turnEnd(m,lease,finished,seq,raw){
  useTurn(m,lease&&lease.turn);
  const oc=raw.outcome,how=oc&&typeof oc==='object'?(oc.interrupted||'interrupted'):String(oc||'completed');
  const failed=!!(raw.result&&raw.result.kind==='failed');
  addRow(m,{kind:'end',cat:'turn',ts:finished,seq,bad:how!=='completed'||failed,how:failed&&how==='completed'?'failed':how});
}
function processFact(m,f,seq){
  const d=f&&f.data;
  if(!f||typeof f.type!=='string')return miscRow(m,'event',f,seq);
  if(f.type==='transition'&&d&&d.type==='turn_started')useTurn(m,d.data&&d.data.turn);
  else if(f.type==='input_committed'){
    useTurn(m,d.lease&&d.lease.turn);
    const c=d.content||{};
    if(c.messages&&c.messages.length)for(const mm of c.messages)messageParts(m,mm,seq);
    else miscRow(m,'input_committed',f,seq);
  }else if(f.type==='message_published'){
    useTurn(m,d.lease&&d.lease.turn);messageParts(m,d.message,seq);
  }else if(f.type==='execution_events'){
    for(const e of d){if(e.scope&&e.scope.kind==='invocation'&&e.scope.owner)useTurn(m,e.scope.owner.turn);handleEvent(m,e.event,e.timestamp,seq);}
  }else if(f.type==='turn_completed')turnEnd(m,d.lease,d.finished_at,seq,d);
  else miscRow(m,f.type+(d&&d.type?':'+d.type:''),f,seq);
}
function processLegacy(m,e){
  const t=e.type,ts=e.ts,seq=e.seq;
  if(t==='turn_start')useTurn(m,e.turn_id);
  else if(t==='turn_end'){useTurn(m,e.turn_id);addRow(m,{kind:'end',cat:'turn',ts,seq,bad:false,how:'completed'});}
  else if(t==='user_msg'||t==='assistant_msg'||t==='system_msg'){useTurn(m,e.turn_id);messageParts(m,e.message,seq,ts);}
  else if(t==='error')addRow(m,{kind:'misc',cat:'other',name:'error',raw:e,seq,ts,bad:true});
  else if(/^(llm_call|tool_node|tool_result_msg|tool_pending_approval|tool_approved|tool_denied)$/.test(t)){useTurn(m,e.turn_id);handleEvent(m,e,ts,seq);}
  else miscRow(m,t,e,seq,ts);
}
/* Three input shapes: SSE flow_update batch {receipt,facts}, file-mode line {flow,cursor,update}, and legacy events.jsonl lines. */
function ingest(m,raw){
  if(!raw||typeof raw!=='object')return false;
  let facts=null,seq=0,rc=null;
  if(Array.isArray(raw.facts)&&raw.receipt){
    facts=raw.facts;rc=raw.receipt;
    /* Only SSE batches are deduplicated: a reconnect can replay one. */
    const key=(rc.journal_id||'')+':'+(rc.sequence|0);
    if(m.seen.has(key))return false;
    m.seen.add(key);
  }else if(raw.update&&raw.cursor){
    /* File-tail lines: every update of one commit carries the same cursor, so no dedup (the file is loaded once into a fresh model). */
    facts=[raw.update];rc=raw.cursor;
  }
  if(facts){
    seq=rc.sequence|0;m.last=Math.max(m.last,seq);
    for(const f of facts)processFact(m,f,seq);
  }else processLegacy(m,raw);
  return true;
}
function hasLlm(raw){return JSON.stringify(raw).includes('"llm_call"');}

/* ---------- derived views ---------- */
const sev=r=>r.kind==='tool'?({error:'er',denied:'er',soft:'er',waiting:'wn',noresult:'wn'}[r.st]||''):r.bad?'er':'';
function prepare(m){
  const done=new Set();
  for(const r of m.rows)if(r.kind==='end'&&r.turn)done.add(r.turn);
  for(const r of m.rows)if(r.kind==='tool'){r.st=toolStatus(r);if((r.st==='running'||r.st==='waiting')&&r.input!==undefined&&r.turn&&done.has(r.turn))r.st='noresult';}
}
function usageOf(m){
  const t={calls:0,bad:0,input:0,cached:0,cw:0,out:0,wall:0};
  for(const c of m.calls){
    t.calls++;t.wall+=c.wall||0;
    if(c.bad){t.bad++;continue;}
    const x=c.usage;t.input+=x.input|0;t.cached+=x.cached_input|0;t.cw+=x.cache_write|0;t.out+=x.output|0;
  }
  t.prompt=t.input+t.cached+t.cw;return t;
}
const rowsFor=(m,f)=>m.rows.filter(r=>f==='prob'?!!sev(r):f==='all'?r.cat!=='other':r.cat===f);

/* ---------- html builders ---------- */
const KS={ok:['ok','ok','[x]'],error:['er','error','[ ]'],soft:['so','failed','[ ]'],waiting:['wn','approval','Ⅱ'],running:['ru','running','◐'],denied:['er','denied','[ ]'],noresult:['wn','no result','[ ]']};
const sh=(a,b)=>`<div class="sh"><span>◇  ${esc(a)}</span><span class="m">${esc(b||'')}</span></div>`;
const gl=(c,g,n)=>`<span class="ic ${c}" role="img" aria-label="${esc(n)}">${g}</span>`;
const bdg=k=>k==='ok'||k==='running'?'':`<span class="b ${KS[k][0]}">${KS[k][1]}</span>`;
function softText(r){let o={};try{o=JSON.parse(r.result);}catch(_){}return o.output||o.error||o.message||r.soft;}
function rowHtml(r,nw){
  const sv=sev(r),open=ST.sel===r.id,t=hms(r.ts||r.t0)||'#'+r.seq;
  let ic,l1,l2='',rt='',cls=sv+(r.kind==='llm'||r.kind==='asst'||r.kind==='misc'?' dim':'');
  if(r.kind==='tool'){
    const k=r.st,dur=fmtMs(ms(r.t0,r.t1)),a=r.args||JSON.stringify(r.input||{});
    ic=gl(KS[k][0],KS[k][2],KS[k][1]);
    l1=`<span class="nm">${esc(r.name)}</span><span class="ar">${esc(short(a,200))}</span>`;
    l2=k==='error'?`<span class="l2 er">${esc(short(r.result,300))}</span>`
      :k==='denied'?`<span class="l2 er">${esc(short(r.denied||'denied',300))}</span>`
      :k==='soft'?`<span class="l2 wn">${esc(short(softText(r),300))}</span>`
      :k==='noresult'?`<span class="l2 wn">The turn ended before this call returned a result.</span>`
      :k==='waiting'?`<span class="l2">Waiting for approval${r.preview?' · '+esc(short(r.preview,200)):''}</span>`
      :`<span class="l2">${esc([r.intent,dur].filter(Boolean).join(' · '))}</span>`;
    rt=bdg(k);
  }else if(r.kind==='llm'){
    const x=r.a.usage||{};
    ic=r.bad?gl('er','[ ]','error'):gl('in','◇','LLM call');
    l1=`<span class="nm">LLM call</span><span class="ar">${esc(r.a.model)}</span>`;
    l2=r.bad?`<span class="l2 er">${esc(short(r.a.status.message,300))}</span>`
      :`<span class="l2">in ${fmtN(x.input|0)} · cached ${fmtN(x.cached_input|0)} · out ${fmtN(x.output|0)} · ${esc(fmtMs(r.a.wallclock_ms))}</span>`;
    rt=r.bad?'<span class="b er">error</span>':'';
  }else if(r.kind==='misc'){
    ic=r.bad?gl('er','[ ]','error'):gl('in','·','event');
    l1=`<span class="nm">${esc(r.name)}</span>`;
    if(r.bad)l2=`<span class="l2 er">${esc(short(r.raw&&r.raw.message,300))}</span>`;
  }else{
    ic=r.kind==='user'?gl('in','›','user'):r.kind==='sys'?gl('in','#','system'):gl('in','◆','assistant');
    l1=`<span class="nm">${r.kind==='user'?'You':r.kind==='sys'?'System':'Assistant'}</span><span class="ar">${esc(short(r.text,300))}</span>`;
  }
  const R=`<button class="ev ${cls}" data-r="${r.id}" aria-expanded="${open}">${ic}<span><span class="l1">${l1}</span>${l2}</span><span class="rt">${rt}<span class="t">${esc(t)}</span></span></button>`;
  return R+(open&&nw?`<div class="dtl">${detail(r)}</div>`:'');
}
function detail(r){
  let nm,b='',dl,note='',raw;
  if(r.kind==='tool'){
    const k=r.st,bb=KS[k];nm=r.name;b=`${gl(bb[0],bb[2],bb[1])}<span class="b ${bb[0]}">${bb[1]}</span>`;
    dl=[['Time',(hms(r.t0)||'#'+r.seq)+(r.t1?' → '+hms(r.t1):'')],['Duration',fmtMs(ms(r.t0,r.t1))||'—'],['Call id',r.tid],['Intent',r.intent||'—']];
    if(r.level)dl.push(['Level',r.level]);
    if(r.decidedBy)dl.push(['Approved by',r.decidedBy]);
    if(k==='soft')note=`<div class="nt">The runtime says it finished. The result has <code>${esc(r.soft)}</code>, so this page marks it failed. <span class="mf">(client heuristic)</span></div>`;
    if(k==='waiting')note='<div class="nt">Waiting for a person to approve it.</div>';
    if(k==='noresult')note='<div class="nt">The turn ended before this call returned a result.</div>';
    if(k==='denied')note=`<div class="nt">Denied: ${esc(r.denied||'no reason given')}</div>`;
    let o=r.result;try{o=JSON.parse(o);}catch(_){}
    raw={call:{id:r.tid,name:r.name,args:r.args||r.input,intent:r.intent},result:o};
  }else if(r.kind==='llm'){
    nm='LLM call';b=r.bad?gl('er','[ ]','error')+'<span class="b er">error</span>':gl('ok','[x]','ok');
    const a=r.a;
    dl=[['Time',hms(r.ts)||'#'+r.seq],['Model',a.model],['Wall',fmtMs(a.wallclock_ms)],['First token',a.ttft_ms!=null?a.ttft_ms+' ms':'—']];raw=a;
  }else if(r.kind==='misc'){nm=r.name;dl=[['Time',hms(r.ts)||'#'+r.seq]];raw=r.raw;}
  else{nm=r.kind==='user'?'You':r.kind==='sys'?'System':'Assistant';dl=[['Journal','#'+r.seq]];raw={text:r.text};}
  return `<div class="dh"><h2>⣿  ${esc(nm)}</h2>${b}<button class="bt" data-x aria-label="Close details">[ × ]</button></div><dl>${dl.map(([k,v])=>`<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join('')}</dl>${note}<div class="mf">Raw JSON</div><pre>${esc(short(JSON.stringify(raw,null,2),20000))}</pre>`;
}
function turnLabel(m,t){const i=m.turns.indexOf(t);return t==null||i<0?'Earlier':'Turn '+(i+1);}
function tlHtml(m,nw){
  const all=rowsFor(m,ST.f),rs=all.length>ST.limit?all.slice(all.length-ST.limit):all;
  let h='',last;
  if(rs.length<all.length)h+=`<button class="more" data-more>[ ${all.length-rs.length} earlier rows · show 200 more ]</button>`;
  for(const r of rs){
    if(r.kind==='end'){h+=`<div class="tn ${r.bad?'er':'ok'}">${r.bad?gl('er','[ ]','error'):gl('ok','[x]','ok')} turn ${esc(r.how)}${r.ts?' · '+esc(hms(r.ts)):''}</div>`;continue;}
    if(r.turn!==last){last=r.turn;h+=`<div class="tn">⣿ ${turnLabel(m,r.turn)}</div>`;}
    h+=rowHtml(r,nw);
  }
  if(h)return h;
  if(!m.rows.length)return `<p class="empty">${ST.sid?(ST.conn&&ST.conn.k==='connecting'?'Connecting…':(!useSse&&ST.loaded===false)?'Loading…':useSse?'No events yet.':'Empty session.'):'← Pick a session.'}</p>`;
  return '<p class="empty">Nothing here.</p>';
}
function bar(p,n){const f=Math.max(p>0?1:0,Math.min(n,Math.round(p*n)));return `<span class="bar" aria-hidden="true">${'▰'.repeat(f)}<s>${'▱'.repeat(n-f)}</s></span>`;}
function gauge(nw){
  const c=ST.ctx,bd=`<button class="bt" data-bd aria-expanded="${!!ST.bd}">[ Breakdown ${ST.bd?'▴':'▾'} ]</button>`;
  if(!c)return `<div class="g"><span class="mf" title="${useSse?'The daemon reports no context window for this session.':'Needs a daemon connection (?daemon=…).'}">Context n/a</span>${bd}</div>`;
  const p=c.used/c.budget,k=p>=.95?'c':p>=.8?'w':'',n=Math.round(p*100);
  return `<div class="g ${k}" role="meter" aria-label="Context window" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${n}"><span>Context</span>${bar(Math.min(p,1),nw?12:24)}<b>${n}%</b><span>${k==='w'?'⚠ near limit':k?'⚠ almost full':''}</span><span class="mf mx">${fmtN(c.used)} / ${fmtN(c.budget)}</span>${bd}</div>`;
}
function sumHtml(m,nw){
  const t=usageOf(m);
  const tiles=[['Calls',t.calls,t.bad?`<i>[ ] ${t.bad} failed</i>`:''],['Prompt in',fmtN(t.prompt),fmtN(t.input)+' new'],['Output',fmtN(t.out),fmtMs(t.wall)],['Cache reuse',pct(t.cached,t.prompt)+'%',fmtN(t.cached)+' read']]
    .map(([a,v,x])=>`<div class="tile"><span>${a}</span><b>${v}</b>${x}</div>`).join('');
  const cell=(n,c)=>`<span class="${c}">${'█'.repeat(Math.round(n*36/100))}</span>`;
  const bd=ST.bd?`<div class="brk"><span><span class="k1">█</span> new ${pct(t.input,t.prompt)}%</span><span><span class="k2">█</span> cache read ${pct(t.cached,t.prompt)}%</span><span><span class="k3">█</span> cache write ${pct(t.cw,t.prompt)}%</span><span>cost —</span></div><div class="blk" role="img" aria-label="Prompt split">${cell(pct(t.input,t.prompt),'k1')}${cell(pct(t.cached,t.prompt),'k2')}${cell(pct(t.cw,t.prompt),'k3')}</div>`:'';
  return `${sh('Usage',t.calls+' calls · '+t.bad+' failed')}<div class="tiles">${tiles}</div>${gauge(nw)}${bd}`;
}
function filterHtml(m){
  const np=m.rows.filter(r=>sev(r)==='er').length,nwn=m.rows.filter(r=>sev(r)==='wn').length;
  return [['all','All',rowsFor(m,'all').length],['tool','Tools',rowsFor(m,'tool').length],['llm','LLM',rowsFor(m,'llm').length],['other','Other',rowsFor(m,'other').length],['prob','Problems',np+nwn]]
    .map(([k,l,n],i)=>`${i?'<span class="mf">·</span>':''}<button class="fb${k==='prob'&&np?' p':''}" data-f="${k}" aria-pressed="${ST.f===k}">${l} ${n}</button>`).join('');
}
function sessTitle(s){return typeof s.title==='string'&&s.title?s.title:s.id;}
function railHtml(m){
  if(ST.sessErr)return sh('Sessions','')+`<p class="empty">Cannot load sessions (${esc(ST.sessErr)}).</p>`;
  if(!ST.loadedSessions)return sh('Sessions','')+'<p class="empty">Loading sessions…</p>';
  if(!ST.sessions.length)return sh('Sessions',0)+'<p class="empty">No sessions.</p>';
  const nerr=m.rows.filter(r=>sev(r)==='er').length;
  return sh('Sessions',ST.sessions.length)+ST.sessions.map(s=>{
    const cur=s.id===ST.sid;
    return `<button class="ss" data-s="${esc(s.id)}" aria-current="${cur}"><b title="${esc(s.id)}">${esc(sessTitle(s))}</b><small><span>${esc(String(s.id).slice(0,8))}</span><span>${esc(s.event_count)} events</span><span>${esc(String(s.first_ts||'').slice(11,16))}</span>${s.error?`<span class="e">[ ] error</span>`:cur&&nerr?`<span class="e">[ ] ${nerr}</span>`:''}</small></button>`;
  }).join('');
}
function topHtml(){
  const c=ST.conn,P=useSse?(c?c.k:'idle'):'file';
  const label=!useSse?'○ file tail':P==='live'?'<span data-sp>◐</span> live':P==='connecting'?'<span data-sp>◐</span> connecting':P==='retry'?'<span data-sp>◐</span> reconnecting · try '+c.n:P==='closed'?'⊘ closed':'○ idle';
  return `<b class="tt">⣿  atman monitor</b><span class="mf">${esc(ST.sid?String(ST.sid).slice(0,8):'no session')}</span><span class="mf md">${useSse?'sse via '+esc(daemonBase):'file-tail mode · poll 5s'}</span><span class="st ${P}" role="status">${label}</span>`;
}
function bannerHtml(){
  const c=ST.conn;if(!useSse||!c)return '';
  if(c.k==='retry')return `<div class="bn" role="alert"><b>⚠  Connection lost</b><span>Showing events up to #${ST.m.last}. The browser retries.</span></div>`;
  if(c.k==='closed')return `<div class="bn err" role="alert"><b>⊘  ${esc(c.msg||'The server closed the stream')}</b><button class="bt" data-re>[ Reconnect ]</button><span>${c.msg?'':'The browser gave up and will not retry. '}Showing events up to #${ST.m.last}.</span></div>`;
  return '';
}
function selHtml(){
  return (ST.sid?'':'<option value="">Pick a session</option>')+ST.sessions.map(s=>`<option value="${esc(s.id)}"${s.id===ST.sid?' selected':''}>${esc(String(s.id).slice(0,8))} · ${esc(short(sessTitle(s),26))}</option>`).join('');
}

/* ---------- paint ---------- */
function paint(){
  paintQueued=false;
  const nw=NARROW.matches,m=ST.m;prepare(m);
  const tl=$('tl'),sc=nw?$('main'):tl;
  const stick=ST.stick;
  const act=document.activeElement,key=ST.fk||(act&&act.dataset&&(act.dataset.r!=null?'[data-r="'+act.dataset.r+'"]':act.dataset.f?'[data-f="'+act.dataset.f+'"]':act.dataset.s?'[data-s="'+CSS.escape(act.dataset.s)+'"]':act.hasAttribute('data-bd')?'[data-bd]':act.hasAttribute('data-more')?'[data-more]':null));
  const sel=ST.sel!=null?m.rows[ST.sel]:null;
  const ytl=tl.scrollTop,ymain=$('main').scrollTop,yrail=$('rail').scrollTop;
  setHtml('top',topHtml());setHtml('bn',bannerHtml());setHtml('rail',railHtml(m));setHtml('sel',selHtml());
  setHtml('sum',sumHtml(m,nw));
  setHtml('evh',sh('Events',rowsFor(m,ST.f).length+' rows'));setHtml('fl',filterHtml(m));
  setHtml('tl',tlHtml(m,nw));
  setHtml('det',sel&&!nw?sh('Details','#'+sel.seq)+detail(sel):'');
  $('det').style.display=sel&&!nw?'':'none';
  $('rail').scrollTop=yrail;
  if(stick){sc.scrollTop=sc.scrollHeight;}else{tl.scrollTop=ytl;$('main').scrollTop=ymain;}
  if(key){const n=document.querySelector(key);if(n&&n!==document.activeElement)n.focus({preventScroll:true});}
  if(ST.fk){ST.fk=null;const d=document.querySelector('.dtl');if(d)d.scrollIntoView({block:'nearest'});}
}
function schedule(){if(paintQueued)return;paintQueued=true;requestAnimationFrame(paint);}
NARROW.addEventListener('change',()=>{for(const k in LAST)delete LAST[k];schedule();});

/* ---------- connection ---------- */
function resetSession(sid,instance){
  ST.sid=sid;ST.instance=instance||null;ST.m=newModel();ST.sel=null;ST.f='all';ST.bd=false;ST.conn=null;ST.tries=0;ST.ctx=null;ST.limit=400;ST.stick=true;ST.loaded=false;
}
function refreshCtx(sid,instance,selection){
  clearTimeout(ctxTimer);
  ctxTimer=setTimeout(async()=>{
    try{
      const r=await rpc('flow.overview_resources',{flow:{session_id:sid,instance_id:instance}});
      if(selection!==selectionVersion)return;
      const c=r&&r.context;
      ST.ctx=c&&c.window_budget?{used:c.window_tokens||0,budget:c.window_budget}:null;
    }catch(_){if(selection!==selectionVersion)return;ST.ctx=null;}
    schedule();
  },800);
}
async function loadSessions(){
  try{
    const list=await fetchJson('/api/sessions');
    ST.sessions=list;ST.sessErr=null;
  }catch(e){ST.sessErr=e.message;}
  ST.loadedSessions=true;schedule();
}
async function loadEvents(sid){
  const selection=++selectionVersion;
  if(activeSse){activeSse.close();activeSse=null;}
  const info=ST.sessions.find(s=>s.id===sid);
  const instance=info&&info.instance_id;
  resetSession(sid,instance);schedule();
  if(useSse){
    if(instance){
      ST.conn={k:'connecting'};schedule();
      try{await rpc('session.open',{session_id:sid});}
      catch(e){if(selection!==selectionVersion)return;ST.conn={k:'closed',msg:'Cannot open session: '+e.message};schedule();return;}
      if(selection!==selectionVersion)return;
    }
    connect(sid,instance,selection);
  }else{
    try{
      const ev=await fetchJson('/api/sessions/'+encodeURIComponent(sid)+'/events');
      if(selection!==selectionVersion)return;
      for(const e of ev)ingest(ST.m,e);
    }catch(e){if(selection!==selectionVersion)return;ingest(ST.m,{type:'error',message:'Cannot load events: '+e.message});}
    ST.loaded=true;schedule();
  }
}
function connect(sid,instance,selection){
  const url=daemonBase+'/events?session_id='+encodeURIComponent(sid)+(instance?'&instance_id='+encodeURIComponent(instance):'')+(daemonToken?'&token='+encodeURIComponent(daemonToken):'');
  ST.conn={k:'connecting'};schedule();
  const es=new EventSource(url);activeSse=es;
  es.onopen=()=>{if(activeSse!==es)return;ST.conn={k:'live'};ST.tries=0;schedule();};
  es.addEventListener(instance?'flow_update':'event',ev=>{
    if(activeSse!==es)return;
    let e;try{e=JSON.parse(ev.data);}catch(_){return;}
    if(ingest(ST.m,e)&&instance&&hasLlm(e))refreshCtx(sid,instance,selection);
    schedule();
  });
  /* EventSource retries by itself (readyState CONNECTING). CLOSED means the server refused or ended it for good. */
  es.onerror=()=>{
    if(activeSse!==es)return;
    if(es.readyState===EventSource.CLOSED)ST.conn={k:'closed'};
    else{ST.tries++;ST.conn={k:'retry',n:ST.tries};}
    schedule();
  };
  if(instance)refreshCtx(sid,instance,selection);
}

/* ---------- input ---------- */
const closeDetail=()=>{ST.fk='[data-r="'+ST.sel+'"]';ST.sel=null;schedule();};
document.addEventListener('click',e=>{
  const t=e.target,r=t.closest('[data-r]'),f=t.closest('[data-f]'),s=t.closest('[data-s]');
  if(r){const i=+r.dataset.r;ST.stick=false;ST.sel=ST.sel===i?null:i;ST.fk='[data-r="'+i+'"]';schedule();}
  else if(f){ST.f=f.dataset.f;ST.sel=null;ST.limit=400;ST.stick=true;ST.fk='[data-f="'+ST.f+'"]';schedule();}
  else if(t.closest('[data-bd]')){ST.bd=!ST.bd;ST.fk='[data-bd]';schedule();}
  else if(t.closest('[data-x]'))closeDetail();
  else if(t.closest('[data-more]')){ST.limit+=200;ST.stick=false;ST.fk='[data-more]';schedule();}
  else if(t.closest('[data-re]')){if(ST.sid)loadEvents(ST.sid);}
  else if(s)loadEvents(s.dataset.s);
});
$('sel').addEventListener('change',e=>{if(e.target.value)loadEvents(e.target.value);});
document.addEventListener('keydown',e=>{if(e.key==='Escape'&&ST.sel!=null){e.preventDefault();closeDetail();}});
for(const id of['tl','main'])$(id).addEventListener('scroll',()=>{const t=NARROW.matches?$('main'):$('tl');ST.stick=t.scrollHeight-t.scrollTop-t.clientHeight<40;});
if(!matchMedia('(prefers-reduced-motion: reduce)').matches){let q=0;setInterval(()=>{q=(q+1)%4;document.querySelectorAll('[data-sp]').forEach(n=>n.textContent='◐◓◑◒'[q]);},400);}
paint();
loadSessions();
setInterval(loadSessions,5000);
</script></body></html>
"##;

async fn cmd_monitor(port: u16) -> Result<()> {
    use axum::Router;
    use axum::extract::Path;
    use axum::response::{Html, IntoResponse, Json};
    use axum::routing::get;
    use std::net::SocketAddr;

    let data = data_dir()?;
    let state = Arc::new(data);

    let app = Router::new()
        .route("/", get(|| async { Html(MONITOR_HTML) }))
        .route(
            "/api/sessions",
            get({
                let state = state.clone();
                move || {
                    let state = state.clone();
                    async move { Json(list_sessions_summary(&state).await) }
                }
            }),
        )
        .route(
            "/api/sessions/{sid}/events",
            get({
                let state = state.clone();
                move |Path(sid): Path<String>| {
                    let state = state.clone();
                    async move { Json(read_session_events(&state, &sid).await).into_response() }
                }
            }),
        )
        .with_state(());

    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    println!("[atman] monitor listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn list_sessions_summary(data: &std::path::Path) -> Vec<serde_json::Value> {
    let mut out: Vec<(String, serde_json::Value)> = Vec::new();
    for entry in std::fs::read_dir(data.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let id = entry.file_name().to_string_lossy().to_string();
        let stats = atman_runtime::session_meta::SessionStats::load_or_rebuild(&entry.path())
            .unwrap_or_default();
        out.push((
            id.clone(),
            serde_json::json!({
                "id": id,
                "event_count": stats.event_count,
                "first_ts": stats.first_ts,
            }),
        ));
    }
    for id in atman_runtime::flow_store::RuntimeStore::session_ids(data).unwrap_or_default() {
        match session_catalog::inspect(data, &id.to_string()) {
            Ok(Some(read)) => {
                let events = session_catalog::events(data, &id.to_string(), usize::MAX);
                let (count, error) = match events {
                    Ok(Some(events)) => (events.len(), None),
                    Ok(None) => (0, None),
                    Err(error) => (0, Some(error.to_string())),
                };
                out.push((
                    id.to_string(),
                    serde_json::json!({
                        "id": id, "event_count": count, "first_ts": null, "error": error,
                        "instance_id": read.projection.default_flow, "title": read.projection.title,
                    }),
                ));
            }
            Err(error) => out.push((
                id.to_string(),
                serde_json::json!({"id": id, "event_count": 0, "error": error.to_string()}),
            )),
            Ok(None) => {}
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, v)| v).collect()
}

async fn read_session_events(data: &std::path::Path, sid: &str) -> Vec<serde_json::Value> {
    if uuid::Uuid::parse_str(sid).is_err() {
        return Vec::new();
    }
    match session_catalog::events(data, sid, usize::MAX) {
        Ok(Some(events)) => return events,
        Err(error) => {
            return vec![serde_json::json!({"type": "error", "message": error.to_string()})];
        }
        Ok(None) => {}
    }
    let path = data.join("sessions").join(sid).join("events.jsonl");
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    contents
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect()
}

async fn cmd_rebuild_index() -> Result<()> {
    let data = data_dir()?;
    let sessions_root = data.join("sessions");
    if !sessions_root.exists() {
        println!("no sessions directory at {}", sessions_root.display());
        return Ok(());
    }
    let cwd = std::env::current_dir()?;
    let project_root =
        atman_runtime::session_meta::find_project_root(&cwd).unwrap_or_else(|| cwd.clone());
    let scope = atman_runtime::storage::resolve_project_scope_for(&project_root)
        .with_context(|| format!("resolve scope for {}", project_root.display()))?;
    let fingerprint = atman_runtime::session_meta::fingerprint_from_root(&project_root);
    let idx = atman_runtime::index::AnchorIndex::open_project(&scope)
        .with_context(|| format!("open project index at {}", scope.display()))?;
    let stats = idx
        .rebuild_events_from_sessions(&sessions_root, &fingerprint)
        .with_context(|| format!("rebuild events for fingerprint {fingerprint}"))?;
    println!(
        "project {} fingerprint={fingerprint}\n  scope: {}\n  rebuilt: {} events (skipped {})",
        project_root.display(),
        scope.display(),
        stats.rebuilt,
        stats.skipped
    );
    Ok(())
}

enum ProviderHealth {
    Reachable(u16),
    Unreachable(String),
}

async fn probe_provider(base_url: &str, timeout_ms: u64) -> ProviderHealth {
    let client = match atman_runtime::tls::client_builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .build()
    {
        Ok(c) => c,
        Err(e) => return ProviderHealth::Unreachable(format!("client init: {e}")),
    };
    match client.get(base_url).send().await {
        Ok(resp) => ProviderHealth::Reachable(resp.status().as_u16()),
        Err(e) => {
            let msg = if e.is_timeout() {
                format!("timeout after {timeout_ms}ms")
            } else if e.is_connect() {
                format!("connect: {e}")
            } else {
                e.to_string()
            };
            ProviderHealth::Unreachable(msg)
        }
    }
}

async fn cmd_init(sandbox: Option<String>) -> Result<()> {
    use std::str::FromStr;
    let cfg = config_dir()?;
    let fs_access = match sandbox.as_deref() {
        Some(raw) => Some(
            atman_runtime::fs_access::FsAccessMode::from_str(raw)
                .map_err(|e| anyhow::anyhow!("invalid --sandbox value: {e}"))?,
        ),
        None => None,
    };
    let rep = init::init_config_dir_with_mode(&cfg, fs_access)?;
    if rep.written.is_empty() && rep.skipped.len() == 4 {
        println!(
            "[atman] init: {} already fully populated ({} file(s) preserved)",
            rep.config_dir.display(),
            rep.skipped.len()
        );
    } else {
        println!(
            "[atman] init: wrote {} template(s) under {}",
            rep.written.len(),
            rep.config_dir.display()
        );
        for p in &rep.written {
            if let Ok(rel) = p.strip_prefix(&rep.config_dir) {
                let tag = if rep.managed.contains(p) {
                    "  *"
                } else {
                    "  +"
                };
                println!("{tag} {}", rel.display());
            } else {
                println!("  + {}", p.display());
            }
        }
        if !rep.skipped.is_empty() {
            println!(
                "  {} file(s) already existed, left untouched",
                rep.skipped.len()
            );
        }
    }
    println!(
        "Note: commands/agent.at and commands/spec.at are managed by atman and refreshed when bundled content changes. Do not edit them."
    );
    println!("To customize behavior, create your own .at file and route to it from routes.at.");
    println!();
    println!("next steps:");
    let cfg_dir = config_dir().ok();
    let cfg_file = cfg_dir
        .as_ref()
        .map(|d| d.join("config.toml").display().to_string())
        .unwrap_or_else(|| "<config_dir>/config.toml".to_string());
    println!("  1. set an api key:     export ANTHROPIC_API_KEY=...");
    println!("     (or put api_key = \"sk-...\" in {})", cfg_file);
    println!("  2. verify setup:       atman doctor");
    println!("  3. launch:             atman");
    println!();
    println!("config: {}", cfg_file);
    println!("docs:   https://atman.run");
    if fs_access.is_none() {
        println!();
        println!("fs access: workspace-write (default). override with ATMAN_FS_ACCESS.");
    }
    Ok(())
}

const TUI_PREVIEW_SCENES: &[(&str, &str)] = &[
    ("chat", "streaming markdown + tool call round-trip"),
    ("approval-single", "one pending approval"),
    ("approval-multi", "several pending approvals stacked"),
    ("form-confirm", "yes/no confirm modal"),
    ("form-text", "single-line text input"),
    ("form-multiline", "multi-line text input"),
    ("form-single-select", "radio-style single select"),
    ("form-multi-select", "checkbox-style multi select"),
    ("form-sequence", "three forms chained one after another"),
    ("notes", "info / warn / error system notes"),
    ("notify", "all 5 levels: inline + toast + status demo"),
    ("workflow-running", "long-lived workflow with nested nodes"),
    ("workflow-cancelled", "workflow ended with Err cascade"),
    ("compact-review", "post-compaction summary review modal"),
    (
        "floating-panel",
        "floating panels: bash + terminal + history",
    ),
];

async fn cmd_tui_preview(scene: Option<String>) -> Result<()> {
    let scene = scene.unwrap_or_else(|| "chat".into());
    if scene == "list" || scene == "help" || scene == "?" {
        println!("available scenes:");
        for (name, desc) in TUI_PREVIEW_SCENES {
            println!("  {name:<22} {desc}");
        }
        return Ok(());
    }
    let session = std::sync::Arc::new(Session::open_ephemeral());
    let (ctrl_tx, mut ctrl_rx) = atman_tui::ControlSender::channel();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<atman_tui::TuiCommand>();
    let mut handle = atman_tui::TuiHandle::from_session(session.clone());
    handle.control_tx = Some(ctrl_tx);
    handle.cmd_rx = Some(cmd_rx);
    let ctrl_session = session.clone();
    let ctrl_task = tokio::spawn(async move {
        while let Some(msg) = ctrl_rx.recv().await {
            match msg {
                atman_tui::TuiControl::EditQueuedSubmission {
                    id,
                    expected_revision,
                    text,
                } => {
                    let _ = ctrl_session.edit_queued_submission(&id, expected_revision, text);
                }
                atman_tui::TuiControl::MoveQueuedSubmission {
                    id,
                    expected_revision,
                    direction,
                } => {
                    let _ = ctrl_session.move_queued_submission(&id, expected_revision, direction);
                }
                atman_tui::TuiControl::DeleteQueuedSubmission {
                    id,
                    expected_revision,
                } => {
                    let _ = ctrl_session.delete_queued_submission(&id, expected_revision);
                }
                atman_tui::TuiControl::InsertQueuedSubmission {
                    id,
                    expected_revision,
                } => {
                    let _ = ctrl_session.insert_queued_submission_l1(&id, expected_revision);
                }
                atman_tui::TuiControl::InterveneQueuedSubmission {
                    id,
                    expected_revision,
                } => {
                    let _ = ctrl_session.intervene_queued_submission(&id, expected_revision);
                }
                atman_tui::TuiControl::ResolvePermission(request) => {
                    let _ = cmd_tx.send(tui_panels::resolve_permission(
                        &ctrl_session,
                        request,
                        Some("local-tui-preview".into()),
                    ));
                }
                atman_tui::TuiControl::FormSubmit {
                    request_id,
                    form_id,
                    submission,
                } => {
                    submit_form_to_tui(
                        ctrl_session.clone(),
                        request_id,
                        form_id,
                        submission,
                        cmd_tx.clone(),
                    );
                }
                atman_tui::TuiControl::MutateProvider(request) => {
                    let _ = cmd_tx.send(atman_tui::TuiCommand::ProviderMutationResult {
                        request,
                        result: Err("provider mutation is unavailable in TUI preview".into()),
                    });
                }
                atman_tui::TuiControl::SwitchModel { request_id, model } => {
                    let _ = cmd_tx.send(atman_tui::TuiCommand::ModelSwitchResult {
                        request_id,
                        model,
                        result: Err("model switching is unavailable in TUI preview".into()),
                    });
                }
                atman_tui::TuiControl::CompactReviewAccept { review_id, edited } => {
                    let decision = match edited {
                        Some(summary) => {
                            atman_runtime::CompactReviewDecision::AcceptEdited { summary }
                        }
                        None => atman_runtime::CompactReviewDecision::AcceptAsIs,
                    };
                    ctrl_session.compact_reviews().decide(&review_id, decision);
                }
                atman_tui::TuiControl::CompactReviewReject { review_id } => {
                    ctrl_session
                        .compact_reviews()
                        .decide(&review_id, atman_runtime::CompactReviewDecision::Reject);
                }
                _ => {}
            }
        }
    });
    let feeder = spawn_preview_scene(&scene, session.clone())?;
    let result = atman_tui::run_tui(handle).await;
    feeder.abort();
    ctrl_task.abort();
    result
}

fn spawn_preview_scene(
    scene: &str,
    session: std::sync::Arc<Session>,
) -> Result<tokio::task::JoinHandle<()>> {
    let scene = scene.to_string();
    Ok(tokio::spawn(async move {
        let ok = match scene.as_str() {
            "chat" => {
                preview_scene_chat(session).await;
                true
            }
            "approval-single" => {
                preview_scene_approval(session, 1).await;
                true
            }
            "approval-multi" => {
                preview_scene_approval(session, 4).await;
                true
            }
            "form-confirm" => {
                preview_scene_form(
                    session,
                    atman_runtime::form::FormKind::Confirm {
                        prompt: "Delete `~/tmp/scratch`? This cannot be undone.".into(),
                    },
                )
                .await;
                true
            }
            "form-text" => {
                preview_scene_form(
                    session,
                    atman_runtime::form::FormKind::Text {
                        prompt: "New branch name".into(),
                        placeholder: Some("feature/…".into()),
                        multiline: false,
                    },
                )
                .await;
                true
            }
            "form-multiline" => {
                preview_scene_form(
                    session,
                    atman_runtime::form::FormKind::Text {
                        prompt: "Commit message".into(),
                        placeholder: Some("Describe the change…".into()),
                        multiline: true,
                    },
                )
                .await;
                true
            }
            "form-single-select" => {
                preview_scene_form(
                    session,
                    atman_runtime::form::FormKind::SingleSelect {
                        prompt: "Which model should reply?".into(),
                        options: vec![
                            "claude-opus-4".into(),
                            "claude-sonnet-4".into(),
                            "gpt-4o".into(),
                            "deepseek-v3".into(),
                        ],
                    },
                )
                .await;
                true
            }
            "form-multi-select" => {
                preview_scene_form(
                    session,
                    atman_runtime::form::FormKind::MultiSelect {
                        prompt: "Which files should the agent read?".into(),
                        options: vec![
                            "src/lib.rs".into(),
                            "src/app.rs".into(),
                            "src/output.rs".into(),
                            "src/input.rs".into(),
                        ],
                        min: Some(1),
                        max: None,
                    },
                )
                .await;
                true
            }
            "form-sequence" => {
                preview_scene_form_sequence(session).await;
                true
            }
            "notes" => {
                preview_scene_notes(session).await;
                true
            }
            "notify" => {
                preview_scene_notify(session).await;
                true
            }
            "workflow-running" => {
                preview_scene_workflow(session, false).await;
                true
            }
            "workflow-cancelled" => {
                preview_scene_workflow(session, true).await;
                true
            }
            "compact-review" => {
                preview_scene_compact_review(session).await;
                true
            }
            "floating-panel" => {
                preview_scene_floating_panel(session).await;
                true
            }
            _ => false,
        };
        if !ok {
            atman_runtime::notify!(
                warn,
                "unknown tui-preview scene: {scene}. try `atman tui-preview list`."
            );
        }
    }))
}

async fn preview_scene_chat(session: std::sync::Arc<Session>) {
    use atman_runtime::stream::StreamFrame;
    let tx = session.stream_tx();
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let _ = tx.send(StreamFrame::LlmChunk {
        text: "# Hello from atman\n\n".into(),
        model: "demo".into(),
        run_id: None,
    });
    for word in [
        "atman ",
        "is ",
        "a ",
        "Rust ",
        "code-agent ",
        "runtime.\n\n",
    ] {
        let _ = tx.send(StreamFrame::LlmChunk {
            text: word.into(),
            model: "demo".into(),
            run_id: None,
        });
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }
    let demo_id = "demo_tool_1".to_string();
    let _ = tx.send(StreamFrame::ToolUseStart {
        tool: "fs.list".into(),
        args_preview: "path=\"examples\"".into(),
        id: demo_id.clone(),
    });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let _ = tx.send(StreamFrame::ToolUseDone {
        tool: "fs.list".into(),
        ok: true,
        preview: "9 entries".into(),
        id: demo_id,
    });
    for word in ["Found ", "`agent.at`, ", "`hello.at`, ", "and ", "more.\n"] {
        let _ = tx.send(StreamFrame::LlmChunk {
            text: word.into(),
            model: "demo".into(),
            run_id: None,
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let _ = tx.send(StreamFrame::LlmDone {
        total_tokens: 48,
        run_id: None,
    });
}

async fn preview_scene_approval(session: std::sync::Arc<Session>, count: usize) {
    type FlowRunId = atman_rt::RunId<atman_runtime::event::AtmanUuid>;
    use atman_runtime::nodegraph::NodeKind;
    use atman_runtime::permission::PermissionRequestId;
    use atman_runtime::permission_audit::{
        PermissionAuditTarget, PermissionPolicyReference, PermissionProvenanceSummary,
        PermissionRequestAudit,
    };
    use atman_runtime::stream::StreamFrame;
    use atman_runtime::tool::Tier;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let tx = session.stream_tx();
    let run_id = FlowRunId::now().0.to_string();
    let _ = tx.send(StreamFrame::FlowStart {
        run_id: run_id.clone(),
        flow_name: "demo".into(),
        parent_run_id: None,
        parent_node_id: None,
    });
    let demos: &[(&str, &str, &str)] = &[
        (
            "bash",
            "cmd=\"rm -rf ./target\"",
            "will remove build artifacts (~2.4 GB)",
        ),
        (
            "fs.write",
            "path=\"/etc/hosts\"",
            "root-owned file, requires sudo",
        ),
        (
            "http.request",
            "url=\"https://example.com/api/users\", method=\"DELETE\"",
            "external network call",
        ),
        (
            "shell",
            "cmd=\"git push --force origin main\"",
            "force push to protected branch",
        ),
    ];
    for (i, (tool, args, preview)) in demos.iter().take(count).enumerate() {
        let node_id = format!("stmt_{i}");
        let tool_use_id = format!("preview_tool_{i}");
        let _ = tx.send(StreamFrame::FlowNodeStart {
            run_id: run_id.clone(),
            node_id: node_id.clone(),
            kind: NodeKind::ToolCall {
                path: (*tool).into(),
            },
            label: (*tool).into(),
            parent_node_id: None,
        });
        let _ = tx.send(StreamFrame::ToolNode {
            run_id: run_id.clone(),
            parent_node_id: node_id.clone(),
            tool_use_id: tool_use_id.clone(),
            tool: (*tool).into(),
            args_preview: (*args).into(),
            call_intent: None,
        });
        let flow_run_id = FlowRunId::new(uuid::Uuid::parse_str(&run_id).unwrap().into());
        let _ = tx.send(StreamFrame::PermissionRequestCreated {
            run_id: run_id.clone(),
            payload: PermissionRequestAudit {
                request_id: Some(PermissionRequestId::now()),
                revision: 1,
                session_id: session.id().to_string(),
                requesting_run_id: flow_run_id.clone(),
                parent_run_id: None,
                root_run_id: flow_run_id,
                tool_use_id,
                tool: (*tool).into(),
                call_intent: None,
                tier: Tier::Four,
                execution_boundary: Default::default(),
                provenance: PermissionProvenanceSummary {
                    targets: vec![(*args).into()],
                    ..PermissionProvenanceSummary::default()
                },
                target: PermissionAuditTarget::User,
                group_ids: Vec::new(),
                policy: PermissionPolicyReference {
                    snapshot_id: "preview".into(),
                    rule_id: "preview".into(),
                },
                escalation_path: Vec::new(),
                decision_id: None,
                user_approval: None,
                actor: None,
                scope: None,
                reason: Some((*preview).into()),
                at: chrono::Utc::now(),
            },
        });
    }
}

async fn preview_scene_form(session: std::sync::Arc<Session>, kind: atman_runtime::form::FormKind) {
    type FlowRunId = atman_rt::RunId<atman_runtime::event::AtmanUuid>;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let form = atman_runtime::form::CompositeForm {
        questions: vec![atman_runtime::form::FormQuestion {
            id: "question".into(),
            kind: kind.clone(),
        }],
    };
    let _rx = session.forms().request(atman_runtime::form::PendingForm {
        form_id: "preview_form".into(),
        run_id: FlowRunId::now(),
        tool_use_id: "preview_form_tool".into(),
        form,
        kind,
        emitted_at: chrono::Utc::now(),
    });
    std::mem::forget(_rx);
}

async fn preview_scene_form_sequence(session: std::sync::Arc<Session>) {
    type FlowRunId = atman_rt::RunId<atman_runtime::event::AtmanUuid>;
    use atman_runtime::form::{FormKind, PendingForm};
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let forms = session.forms();
    let steps: Vec<(&str, FormKind)> = vec![
        (
            "step-1",
            FormKind::Confirm {
                prompt: "Ready to configure your agent?".into(),
            },
        ),
        (
            "step-2",
            FormKind::SingleSelect {
                prompt: "Which model?".into(),
                options: vec![
                    "claude-opus-4".into(),
                    "claude-sonnet-4".into(),
                    "gpt-4o".into(),
                ],
            },
        ),
        (
            "step-3",
            FormKind::Text {
                prompt: "Give this agent a name.".into(),
                placeholder: Some("e.g. release-buddy".into()),
                multiline: false,
            },
        ),
    ];
    let receivers: Vec<_> = steps
        .into_iter()
        .map(|(id, kind)| {
            forms.request(PendingForm {
                form_id: id.into(),
                run_id: FlowRunId::now(),
                tool_use_id: format!("preview_seq_{id}"),
                form: atman_runtime::form::CompositeForm {
                    questions: vec![atman_runtime::form::FormQuestion {
                        id: "question".into(),
                        kind: kind.clone(),
                    }],
                },
                kind,
                emitted_at: chrono::Utc::now(),
            })
        })
        .collect();
    for rx in receivers {
        if rx.await.is_err() {
            break;
        }
    }
}

async fn preview_scene_notes(session: std::sync::Arc<Session>) {
    use atman_runtime::stream::StreamFrame;
    let tx = session.stream_tx();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let _ = tx.send(StreamFrame::Note("connected to demo provider".into()));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let _ = tx.send(StreamFrame::Note(
        "rate limit approaching (48/50 rpm)".into(),
    ));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let _ = tx.send(StreamFrame::Note("provider returned 500 — retrying".into()));
}

async fn preview_scene_notify(session: std::sync::Arc<Session>) {
    use atman_runtime::notify::{NotifyLevel, NotifyLifecycle, NotifyLocation};
    use atman_runtime::stream::{NotificationFrame, StreamFrame};
    let tx = session.stream_tx();

    let send = |level, location, message: &str| {
        let _ = tx.send(StreamFrame::Notification(NotificationFrame {
            level,
            location,
            lifecycle: NotifyLifecycle::Persistent,
            stack: atman_runtime::notify::NotifyStack::Append,
            message: message.into(),
        }));
    };

    // Inline notes — all 5 levels
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    send(
        NotifyLevel::Error,
        NotifyLocation::Inline,
        "connection to provider lost — retrying in 3s…",
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    send(
        NotifyLevel::Warn,
        NotifyLocation::Inline,
        "project index unavailable — history search disabled",
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    send(
        NotifyLevel::Info,
        NotifyLocation::Inline,
        "requested transcript compaction (847 → 142 messages)",
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    send(
        NotifyLevel::Success,
        NotifyLocation::Inline,
        "copied 247 chars to clipboard",
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    send(
        NotifyLevel::Debug,
        NotifyLocation::Inline,
        "auto_snapshot: agent @ 1.2.0 (id=a3f8b1c2)",
    );

    // Toast notifications
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let _ = tx.send(StreamFrame::Notification(NotificationFrame {
        level: NotifyLevel::Success,
        location: NotifyLocation::Toast,
        lifecycle: NotifyLifecycle::Ttl(std::time::Duration::from_secs(3)),
        stack: atman_runtime::notify::NotifyStack::Append,
        message: "todo marked done: add notify module".into(),
    }));
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let _ = tx.send(StreamFrame::Notification(NotificationFrame {
        level: NotifyLevel::Info,
        location: NotifyLocation::Toast,
        lifecycle: NotifyLifecycle::Ttl(std::time::Duration::from_secs(3)),
        stack: atman_runtime::notify::NotifyStack::Append,
        message: "checkpoint saved at seq 1842".into(),
    }));
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let _ = tx.send(StreamFrame::Notification(NotificationFrame {
        level: NotifyLevel::Warn,
        location: NotifyLocation::Toast,
        lifecycle: NotifyLifecycle::Ttl(std::time::Duration::from_secs(5)),
        stack: atman_runtime::notify::NotifyStack::Dedupe {
            key: "rate-limit".into(),
            window: std::time::Duration::from_secs(30),
        },
        message: "rate limit approaching (48/50 rpm)".into(),
    }));

    // Status bar notes — appear in bottom bar
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let _ = tx.send(StreamFrame::Notification(NotificationFrame {
        level: NotifyLevel::Info,
        location: NotifyLocation::Status,
        lifecycle: NotifyLifecycle::UntilReplaced,
        stack: atman_runtime::notify::NotifyStack::Replace {
            key: "daemon".into(),
        },
        message: "daemon connected".into(),
    }));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let _ = tx.send(StreamFrame::Notification(NotificationFrame {
        level: NotifyLevel::Warn,
        location: NotifyLocation::Status,
        lifecycle: NotifyLifecycle::UntilReplaced,
        stack: atman_runtime::notify::NotifyStack::Replace {
            key: "compact".into(),
        },
        message: "compacting… 847 → 142 messages".into(),
    }));

    // Modal — critical error inline
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let _ = tx.send(StreamFrame::Notification(NotificationFrame {
        level: NotifyLevel::Error,
        location: NotifyLocation::Modal,
        lifecycle: NotifyLifecycle::Persistent,
        stack: atman_runtime::notify::NotifyStack::Append,
        message: "authentication failed — Codex token expired".into(),
    }));
}

async fn preview_scene_workflow(session: std::sync::Arc<Session>, cancel_midway: bool) {
    use atman_runtime::event::FlowNodeStatus;
    type FlowRunId = atman_rt::RunId<atman_runtime::event::AtmanUuid>;
    use atman_runtime::nodegraph::NodeKind;
    use atman_runtime::stream::StreamFrame;
    let tx = session.stream_tx();
    let run_id = FlowRunId::now().0.to_string();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let _ = tx.send(StreamFrame::FlowStart {
        run_id: run_id.clone(),
        flow_name: "demo".into(),
        parent_run_id: None,
        parent_node_id: None,
    });
    let steps: &[(&str, NodeKind)] = &[
        (
            "plan",
            NodeKind::Message {
                role: "assistant".into(),
            },
        ),
        (
            "search",
            NodeKind::ToolCall {
                path: "fs.grep".into(),
            },
        ),
        (
            "write patch",
            NodeKind::ToolCall {
                path: "fs.write".into(),
            },
        ),
    ];
    for (i, (label, kind)) in steps.iter().enumerate() {
        let _ = tx.send(StreamFrame::FlowNodeStart {
            run_id: run_id.clone(),
            node_id: format!("stmt_{i}"),
            kind: kind.clone(),
            label: (*label).into(),
            parent_node_id: None,
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if i == 0 {
            let _ = tx.send(StreamFrame::FlowNodeEnd {
                run_id: run_id.clone(),
                node_id: format!("stmt_{i}"),
                status: FlowNodeStatus::Ok,
                output_preview: Some("ready".into()),
                parent_node_id: None,
            });
        } else if cancel_midway && i == 1 {
            break;
        }
    }
    if cancel_midway {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let _ = tx.send(StreamFrame::FlowDone {
            run_id,
            flow_name: "demo".into(),
            ok: false,
            cancelled: false,
            suicide: false,
        });
    }
}

async fn preview_scene_compact_review(session: std::sync::Arc<Session>) {
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let _rx = session
        .compact_reviews()
        .request(atman_runtime::session::PendingCompactReview {
            review_id: "preview_review".into(),
            summary: "The user asked for a Rust CLI that lists sessions and prints their titles. \
The assistant designed the storage layout, wrote the JSON parsing, added a `session list` \
subcommand, and wired it into the daemon. All tests pass."
                .into(),
            slice_preview: "user: build a session list\nassistant: sure, here's the plan…".into(),
            slice_count: 24,
            range_start: 1,
            range_end: 24,
            tokens_before: 12800,
            emitted_at: chrono::Utc::now(),
        });
    std::mem::forget(_rx);
}

async fn preview_scene_floating_panel(session: std::sync::Arc<Session>) {
    use atman_runtime::event::FlowNodeStatus;
    type FlowRunId = atman_rt::RunId<atman_runtime::event::AtmanUuid>;
    use atman_runtime::nodegraph::NodeKind;
    use atman_runtime::stream::StreamFrame;
    use atman_runtime::tools::term::{TerminalCell, TerminalColor, TerminalScreen};

    let tx = session.stream_tx();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // 1. Bash task with output
    let bash_handle = "bg_s_demo_1".to_string();
    let _ = tx.send(StreamFrame::BashChunk {
        start: Default::default(),
        handle: bash_handle.clone(),
        kind: "stdout".into(),
        line: "$ cargo test --workspace\n".into(),
        call_intent: None,
        tool_use_id: None,
        run_id: None,
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let _ = tx.send(StreamFrame::BashChunk {
        start: Default::default(),
        handle: bash_handle.clone(),
        kind: "stdout".into(),
        line: "    Finished test [unoptimized + debuginfo] target(s) in 0.52s\n".into(),
        call_intent: None,
        tool_use_id: None,
        run_id: None,
    });
    let _ = tx.send(StreamFrame::BashChunk {
        start: Default::default(),
        handle: bash_handle.clone(),
        kind: "stdout".into(),
        line: "     Running unittests src/lib.rs\n".into(),
        call_intent: None,
        tool_use_id: None,
        run_id: None,
    });
    let _ = tx.send(StreamFrame::BashChunk {
        start: Default::default(),
        handle: bash_handle.clone(),
        kind: "stdout".into(),
        line: "running 258 tests\ntest result: ok. 258 passed; 0 failed\n".into(),
        call_intent: None,
        tool_use_id: None,
        run_id: None,
    });

    // 2. Terminal task with screen
    let term_handle = "term_s_demo_1".to_string();
    let cols = 80u16;
    let rows = 24u16;
    let cells: Vec<TerminalCell> = (0..(rows as usize * cols as usize))
        .map(|i| {
            let row = i / cols as usize;
            let col = i % cols as usize;
            let chars = if row == 0 && col < 4 {
                "vim ".to_string()
            } else if (2..22).contains(&row) && col < 1 {
                "~".to_string()
            } else if row == 22 && col < 20 {
                "test.sh - 1 line 1:1".to_string()
            } else {
                " ".to_string()
            };
            TerminalCell {
                chars,
                fg: TerminalColor::Default,
                bg: TerminalColor::Default,
                bold: false,
                italic: false,
                underline: false,
                inverse: false,
                dim: false,
                wide: false,
                wide_continuation: false,
            }
        })
        .collect();
    let screen = TerminalScreen {
        rows,
        cols,
        cells,
        cursor: Some((0, 0)),
        alt_screen: false,
    };
    let _ = tx.send(StreamFrame::TerminalChunk {
        handle: term_handle.clone(),
        bytes: vec![],
        screen: Some(screen),
        state: atman_runtime::tools::term::TermStateSnapshot::Running,
        call_intent: None,
        tool_use_id: None,
        run_id: None,
    });

    // 3. Flow with activity nodes
    let run_id = FlowRunId::now().0.to_string();
    let _ = tx.send(StreamFrame::FlowStart {
        run_id: run_id.clone(),
        flow_name: "agent".into(),
        parent_run_id: None,
        parent_node_id: None,
    });
    let _ = tx.send(StreamFrame::FlowNodeStart {
        run_id: run_id.clone(),
        node_id: "stmt_0".into(),
        kind: NodeKind::Llm {
            model: Some("demo".into()),
        },
        label: "analyze task".into(),
        parent_node_id: None,
    });
    let _ = tx.send(StreamFrame::FlowNodeEnd {
        run_id: run_id.clone(),
        node_id: "stmt_0".into(),
        status: FlowNodeStatus::Ok,
        output_preview: Some("done".into()),
        parent_node_id: None,
    });
    let _ = tx.send(StreamFrame::FlowNodeStart {
        run_id: run_id.clone(),
        node_id: "stmt_1".into(),
        kind: NodeKind::ToolCall {
            path: "fs.read".into(),
        },
        label: "read src/lib.rs".into(),
        parent_node_id: None,
    });

    // 4. System note
    let _ = tx.send(StreamFrame::Note(
        "Click any task in the left panel to open a floating panel. Try dragging, resizing, and the buttons.".into()
    ));

    // keep alive
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

async fn cmd_doctor(fix: bool) -> Result<()> {
    let data = data_dir()?;
    let cfg = config_dir()?;
    let sessions = data.join("sessions");
    let commands = cfg.join("commands");

    let mut fixes_applied = 0usize;
    let mut fixes_hinted = 0usize;

    if !cfg.exists() {
        if fix {
            match std::fs::create_dir_all(&cfg) {
                Ok(()) => {
                    println!("  [fixed] created config dir {}", cfg.display());
                    fixes_applied += 1;
                }
                Err(e) => println!("  [fail]  create {}: {}", cfg.display(), e),
            }
        } else {
            println!(
                "  [hint]  config dir {} missing — run `atman doctor --fix` or `atman init`",
                cfg.display()
            );
            fixes_hinted += 1;
        }
    }

    let cfg_file = cfg.join("config.toml");
    if cfg.exists() && !cfg_file.exists() {
        if fix {
            match std::fs::write(&cfg_file, init::CONFIG_TOML) {
                Ok(()) => {
                    println!("  [fixed] wrote default {}", cfg_file.display());
                    fixes_applied += 1;
                }
                Err(e) => println!("  [fail]  write {}: {}", cfg_file.display(), e),
            }
        } else {
            println!(
                "  [hint]  {} missing — run `atman doctor --fix` or `atman init`",
                cfg_file.display()
            );
            fixes_hinted += 1;
        }
    }

    let session_count = if sessions.exists() {
        std::fs::read_dir(&sessions)
            .map(|it| it.filter_map(|e| e.ok()).count())
            .unwrap_or(0)
    } else {
        0
    };
    let commands_count = if commands.exists() {
        std::fs::read_dir(&commands)
            .map(|it| {
                it.filter_map(|e| e.ok())
                    .filter(|e| {
                        e.path()
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s == "at")
                            .unwrap_or(false)
                    })
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };

    println!("atman v{}", env!("CARGO_PKG_VERSION"));
    println!("data_dir:   {}", data.display());
    println!(
        " sessions:  {} ({} entries)",
        sessions.display(),
        session_count
    );
    println!("config_dir: {}", cfg.display());
    println!(
        " commands:  {} ({} .at files)",
        commands.display(),
        commands_count
    );
    println!();
    println!("project storage:");
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let project_root =
        atman_runtime::session_meta::find_project_root(&cwd).unwrap_or_else(|| cwd.clone());
    let fingerprint = atman_runtime::session_meta::fingerprint_from_root(&project_root);
    match atman_runtime::storage::resolve_project_scope_for(&project_root) {
        Ok(scope) => {
            println!(
                "  root:        {} (fingerprint={fingerprint})",
                project_root.display()
            );
            println!("  scope:       {}", scope.display());
            let probe = scope.join(".doctor-write-probe");
            match std::fs::write(&probe, b"ok").and_then(|_| std::fs::remove_file(&probe)) {
                Ok(()) => println!("  [✓] writable"),
                Err(e) => println!("  [✗] not writable: {e}"),
            }
            match atman_runtime::index::AnchorIndex::open_project(&scope) {
                Ok(idx) => {
                    let conn = idx.conn();
                    let has_events: bool = conn
                        .query_row(
                            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='events'",
                            [],
                            |r| r.get::<_, i64>(0).map(|n| n > 0),
                        )
                        .unwrap_or(false);
                    let has_fts: bool = conn
                        .query_row(
                            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='events_fts'",
                            [],
                            |r| r.get::<_, i64>(0).map(|n| n > 0),
                        )
                        .unwrap_or(false);
                    let event_count: i64 = conn
                        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
                        .unwrap_or(0);
                    let mark = if has_events && has_fts { "✓" } else { "✗" };
                    println!(
                        "  [{mark}] index.db schema (events={has_events} events_fts={has_fts}) — {event_count} row(s)"
                    );
                }
                Err(e) => println!("  [✗] open index.db failed: {e}"),
            }
        }
        Err(e) => println!("  [✗] resolve scope failed: {e}"),
    }
    println!();
    println!("providers:");
    let probes = [
        (
            "anthropic",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            "https://api.anthropic.com",
        ),
        (
            "openai",
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "https://api.openai.com/v1",
        ),
        (
            "glm (anthropic compat)",
            "ATMAN_TEST_GLM_KEY",
            "ATMAN_TEST_GLM_BASE_URL",
            "https://open.bigmodel.cn/api/anthropic",
        ),
    ];
    for (name, env, base_env, default_base) in probes {
        let key_set = std::env::var(env).is_ok();
        let base = std::env::var(base_env).unwrap_or_else(|_| default_base.to_string());
        let key_mark = if key_set { "✓" } else { "✗" };
        if key_set {
            let health = probe_provider(&base, 3000).await;
            let health_mark = match &health {
                ProviderHealth::Reachable(status) => format!("reachable (HTTP {status})"),
                ProviderHealth::Unreachable(reason) => format!("unreachable: {reason}"),
            };
            println!("  [{key_mark}] {name:<28} ${env}  → {base}  [{health_mark}]");
        } else {
            println!("  [{key_mark}] {name:<28} ${env}  → {base}  [skipped: no api key]");
        }
    }
    println!();

    println!("remote hosts:");
    let hosts_file = cfg.join("hosts.toml");
    if !hosts_file.exists() {
        println!("  [i] no hosts.toml configured ({})", hosts_file.display());
    } else {
        match host_catalog::HostCatalog::load() {
            Ok(catalog) => {
                let registrations = catalog.registrations();
                if registrations.is_empty() && catalog.errors().is_empty() {
                    println!("  [i] {} has no hosts", hosts_file.display());
                }
                for reg in registrations {
                    if atman_runtime::ssh_tunnel::SshEndpoint::is_ssh_url(&reg.endpoint)
                        && reg.token_env.is_empty()
                    {
                        println!(
                            "  [✓] {:<16} {}  (SSH auto-tunnel · auto token)",
                            reg.alias, reg.endpoint
                        );
                    } else {
                        let set = std::env::var(&reg.token_env).is_ok_and(|value| {
                            !value.is_empty() && value.bytes().all(|c| c.is_ascii_graphic())
                        });
                        let mark = if set { "✓" } else { "✗" };
                        println!(
                            "  [{mark}] {:<16} {}  ${}{}",
                            reg.alias,
                            reg.endpoint,
                            reg.token_env,
                            if set { "" } else { " (unset)" }
                        );
                    }
                }
                for (alias, error) in catalog.errors() {
                    println!("  [✗] {:<16} {error}", alias);
                }
            }
            Err(error) => println!("  [✗] {error:#}"),
        }
    }
    let ssh_inventory = atman_runtime::ssh_config::load_remote_host_inventory(None);
    let unregistered_ssh = ssh_inventory
        .ssh_config_hosts
        .iter()
        .filter(|entry| entry.registered_as.is_none())
        .count();
    if unregistered_ssh > 0 {
        println!(
            "  [i] ~/.ssh/config: {unregistered_ssh} unregistered SSH host(s) available (run `atman host scan-ssh`)"
        );
    }
    println!();

    let model_config = atman_runtime::config_hub::ConfigHub::global()
        .and_then(|hub| hub.model_config())
        .ok()
        .flatten();
    if let Some(mc) = model_config {
        println!("models:");
        for (name, entry) in &mc.models {
            let budget = entry
                .context_budget
                .map(|b| b.to_string())
                .unwrap_or_else(|| "builtin".into());
            let reasoning = atman_runtime::model_registry::model_info(name)
                .reasoning
                .to_string();
            println!("  {name:<28} budget={budget} reasoning={reasoning}");
        }
        if !mc.aliases.is_empty() {
            println!("aliases:");
            for (name, entry) in &mc.aliases {
                println!("  {name:<28} → {model}", model = entry.model);
            }
        }
        println!();
    }

    let pcfg = load_preview_config();
    let ping = atman_runtime::tools::preview::ping(&pcfg.base_url, pcfg.timeout_ms).await;
    let (mark, note) = match &ping {
        atman_runtime::tools::preview::PingResult::Ok => ("✓", String::new()),
        atman_runtime::tools::preview::PingResult::Unavailable => (
            "✗",
            " (server not running; preview.push will start it on first use)".to_string(),
        ),
        atman_runtime::tools::preview::PingResult::Fail(msg) => ("✗", format!(" ({msg})")),
    };
    println!("preview:");
    println!("  [{mark}] {}{}", pcfg.base_url, note);
    println!();
    println!();
    println!("migrated rules:");
    if let Some(home) = atman_runtime::platform::user_home_dir() {
        let rules = atman_runtime::migration::scan_migrated_rules(&cwd, &home);
        if rules.is_empty() {
            println!("  (none detected in project or user home)");
        } else {
            let skill_count = rules.iter().filter(|r| r.source_tool == "skill").count();
            for r in &rules {
                let scope = match r.scope {
                    atman_runtime::migration::RuleScope::Project => "project",
                    atman_runtime::migration::RuleScope::Global => "global ",
                };
                let desc = r
                    .description
                    .as_deref()
                    .map(|d| format!(" — {d}"))
                    .unwrap_or_default();
                println!(
                    "  [✓] {:<30} [{:<8}] {} — {}{}",
                    r.name,
                    r.source_tool,
                    scope,
                    r.source_path.display(),
                    desc,
                );
            }
            println!("  skills: {skill_count} rule(s) from project and user skill directories");
        }
    } else {
        println!("  (HOME env not set)");
    }
    println!();
    println!("confessions:");
    match atman_runtime::storage::resolve_project_scope_for(&project_root) {
        Ok(scope) => {
            let conf_dir = scope.join("confessions");
            if conf_dir.exists() {
                let count = std::fs::read_dir(&conf_dir)
                    .map(|it| {
                        it.filter_map(|e| e.ok())
                            .filter(|e| {
                                e.path()
                                    .extension()
                                    .and_then(|s| s.to_str())
                                    .map(|s| s == "md")
                                    .unwrap_or(false)
                            })
                            .count()
                    })
                    .unwrap_or(0);
                println!("  [✓] {} — {count} confession(s)", conf_dir.display());
            } else {
                println!("  (none — {} missing)", conf_dir.display());
            }
        }
        Err(e) => println!("  [✗] resolve scope failed: {e}"),
    }
    println!();
    println!("mcp:");
    let mcp_configs = load_mcp_configs();
    if mcp_configs.is_empty() {
        println!("  (none configured — add [[mcp]] blocks to config.toml)");
    } else {
        let probe_registry = atman_runtime::ToolRegistry::new();
        let statuses =
            atman_runtime::mcp::register_from_configs(&probe_registry, &mcp_configs).await;
        for (cfg, status) in mcp_configs.iter().zip(statuses.iter()) {
            let source = match cfg.transport {
                atman_runtime::mcp::TransportKind::Stdio => {
                    format!("stdio: {} {}", cfg.command, cfg.args.join(" "))
                        .trim()
                        .to_string()
                }
                atman_runtime::mcp::TransportKind::Http => {
                    format!("http: {}", cfg.url.as_deref().unwrap_or("<missing url>"))
                }
                atman_runtime::mcp::TransportKind::Sse => {
                    format!("sse: {}", cfg.url.as_deref().unwrap_or("<missing url>"))
                }
            };
            match status {
                Ok(s) => println!("  [✓] {:<20} {} tools · {source}", cfg.name, s.tool_count),
                Err(e) => println!("  [✗] {:<20} {} · {}", cfg.name, e.error, source),
            }
        }
    }
    println!();
    if fix {
        println!(
            "Applied {fixes_applied} fix(es). Re-run `atman doctor` to verify remaining items."
        );
    } else if fixes_hinted > 0 {
        println!("{fixes_hinted} item(s) can be auto-repaired. Run `atman doctor --fix` to apply.");
    }
    Ok(())
}

fn bootstrap_opts_for(
    events: atman_runtime::event::EventSink,
    mock: bool,
    config: atman_runtime::config_hub::ConfigHub,
    project: atman_runtime::storage::ProjectContext,
) -> atman_runtime::AtmanRuntimeOptions {
    static WORKSPACE_GENERATION: OnceLock<String> = OnceLock::new();

    let home_dir = atman_runtime::platform::user_home_dir();
    let workspace_generation = WORKSPACE_GENERATION
        .get_or_init(|| uuid::Uuid::now_v7().to_string())
        .clone();
    atman_runtime::AtmanRuntimeOptions {
        events,
        mock,
        config,
        project: Some(project),
        home_dir,
        workspace_generation,
    }
}

fn load_preview_config() -> atman_runtime::tools::preview::PreviewConfig {
    atman_runtime::atman_runtime::load_preview_config(config_dir().ok().as_deref())
}

fn load_mcp_configs() -> Vec<atman_runtime::mcp::McpServerConfig> {
    atman_runtime::config_hub::ConfigHub::global()
        .map(|hub| hub.load_mcp())
        .unwrap_or_default()
}

async fn cmd_migrate(action: MigrateAction) -> Result<()> {
    match action {
        MigrateAction::Archive {
            session_id,
            confirm_stopped,
            into,
        } => {
            let report = tokio::task::spawn_blocking(move || {
                history_migration::archive(&session_id, into, confirm_stopped)
            })
            .await??;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        MigrateAction::Inspect { session_id } => {
            let root = data_dir()?;
            let session_id = resolve_session_prefix(&root, &session_id)?;
            let id =
                uuid::Uuid::parse_str(&session_id).context("legacy session ID must be a UUID")?;
            let path = root.join("sessions").join(&session_id).join("events.jsonl");
            let report = tokio::task::spawn_blocking(move || {
                atman_runtime::event_log::legacy::inspect(&path, id)
            })
            .await?
            .with_context(|| format!("inspect legacy session {session_id}"))?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        MigrateAction::List { from, storage } => {
            let source = build_migration_source(&from, storage)?;
            let sessions = source.discover_sessions()?;
            if sessions.is_empty() {
                println!(
                    "[atman] migrate --from {from}: no sessions found (storage empty or unreadable)"
                );
                return Ok(());
            }
            println!("[atman] {from} sessions (newest first):");
            for (i, s) in sessions.iter().enumerate() {
                let when = format!("ms={}", s.created_ms);
                println!("  {:>3}. {}  {}  {}", i + 1, s.id, when, s.title);
            }
            Ok(())
        }
        MigrateAction::Import {
            session_id,
            from,
            storage,
            out,
            into,
        } => {
            if out.is_none() && into.is_none() {
                bail!("migrate import: pass either --out <path> or --into new");
            }
            let source = build_migration_source(&from, storage)?;
            let resolved_id = match session_id {
                Some(id) => id,
                None => pick_session_interactively(source.as_ref(), &from)?,
            };
            let messages = source.load_messages(&resolved_id)?;
            if messages.is_empty() {
                bail!("session {resolved_id} loaded 0 messages — nothing to import");
            }
            if let Some(out_path) = out {
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("mkdir {}", parent.display()))?;
                }
                let mut lines = Vec::with_capacity(messages.len());
                for m in &messages {
                    let record = serde_json::json!({
                        "role": m.role.as_str(),
                        "text": m.text,
                        "agent": m.agent,
                        "model": m.model,
                        "created_ms": m.created_ms,
                        "source": source.source_tag(),
                    });
                    lines.push(record.to_string());
                }
                let body = lines.join("\n") + "\n";
                std::fs::write(&out_path, body)
                    .with_context(|| format!("write {}", out_path.display()))?;
                println!(
                    "[atman] migrate: wrote {} messages from {from}/{resolved_id} to {}",
                    messages.len(),
                    out_path.display()
                );
                return Ok(());
            }
            let root = data_dir()?;
            let count = messages.len();
            let source_tag = source.source_tag();
            let external_session = resolved_id.clone();
            let sid = tokio::task::spawn_blocking(move || {
                history_migration::import_messages(&root, source_tag, &external_session, &messages)
            })
            .await??;
            println!(
                "[atman] migrate: archived {count} messages from {from}/{resolved_id} into new session {sid}"
            );
            Ok(())
        }
    }
}

fn pick_session_interactively(
    source: &dyn migrate_source::MigrationSource,
    from: &str,
) -> Result<String> {
    let sessions = source.discover_sessions()?;
    if sessions.is_empty() {
        bail!("migrate import: no sessions in {from} storage — nothing to pick from");
    }
    eprintln!("[atman] {from} sessions (newest first):");
    for (i, s) in sessions.iter().enumerate() {
        eprintln!("  {:>3}. {}  ms={}  {}", i + 1, s.id, s.created_ms, s.title);
    }
    eprint!("[atman] pick number 1-{} (blank cancels): ", sessions.len());
    use std::io::{BufRead, Write};
    let _ = std::io::stderr().flush();
    let stdin = std::io::stdin();
    let mut line = String::new();
    if stdin.lock().read_line(&mut line)? == 0 {
        bail!("migrate import: stdin closed before a pick");
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        bail!("migrate import: no pick given, aborted");
    }
    let idx: usize = trimmed
        .parse()
        .with_context(|| format!("`{trimmed}` is not a number"))?;
    if idx == 0 || idx > sessions.len() {
        bail!(
            "migrate import: pick {idx} out of range 1..={}",
            sessions.len()
        );
    }
    Ok(sessions[idx - 1].id.clone())
}

fn build_migration_source(
    kind: &str,
    storage: Option<PathBuf>,
) -> Result<Box<dyn migrate_source::MigrationSource>> {
    match kind {
        "opencode" => {
            let root = match storage {
                Some(p) => p,
                None => migrate_source::OpencodeSource::default_root()?,
            };
            Ok(Box::new(migrate_source::OpencodeSource::new(root)))
        }
        "kiro-cli" => {
            let root = match storage {
                Some(p) => p,
                None => migrate_source::KiroCliSource::default_root()?,
            };
            Ok(Box::new(migrate_source::KiroCliSource::new(root)))
        }
        other => bail!("unknown migration source `{other}` (want: opencode | kiro-cli)"),
    }
}

async fn cmd_sync(action: SyncAction) -> Result<()> {
    let env = sync::SyncEnv::discover()?;
    match action {
        SyncAction::Init { url, branch } => {
            let report = sync::init(&env, &url, branch.as_deref())?;
            if report.already_initialised {
                println!(
                    "[atman] sync: {} was already a git repo — remote reset to {}, branch {}",
                    env.memory_root.display(),
                    report.remote_url,
                    report.branch
                );
            } else {
                println!(
                    "[atman] sync: initialised {} @ branch {} → {}",
                    env.memory_root.display(),
                    report.branch,
                    report.remote_url
                );
            }
            if report.wrote_gitignore {
                println!("[atman] sync: wrote .gitignore");
            }
            Ok(())
        }
        SyncAction::Push { message } => {
            let report = sync::push(&env, message.as_deref())?;
            if report.committed {
                println!("[atman] sync: committed local changes");
            } else {
                println!("[atman] sync: nothing to commit — pushing existing branch");
            }
            println!("[atman] sync: pushed {} to origin", report.branch);
            if !report.stderr_tail.is_empty() {
                println!("[atman] sync: {}", report.stderr_tail);
            }
            Ok(())
        }
        SyncAction::Pull => {
            let out = sync::pull(&env)?;
            print!("{out}");
            Ok(())
        }
        SyncAction::Status => {
            let report = sync::status(&env)?;
            if !report.initialised {
                println!(
                    "[atman] sync: {} is not a memory repo yet — run `atman sync init <url>`",
                    env.memory_root.display()
                );
                return Ok(());
            }
            if let Some(b) = &report.branch {
                println!("[atman] sync: branch {b}");
            }
            if report.porcelain.trim().is_empty() {
                println!("[atman] sync: working tree clean");
            } else {
                print!("{}", report.porcelain);
            }
            Ok(())
        }
    }
}

async fn cmd_flow(action: FlowAction) -> Result<()> {
    match &action {
        FlowAction::Lint { path } => return cmd_flow_lint(path),
        FlowAction::Test { path, bless } => return cmd_flow_test(path, *bless).await,
        _ => {}
    }
    let project_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let registry = atman_runtime::flow_registry::FlowRegistry::open(&project_root)
        .with_context(|| format!("open flow registry under {}", project_root.display()))?;
    match action {
        FlowAction::Run {
            flow_name,
            revision,
            mock,
            ephemeral,
            reasoning,
            images,
            args,
        } => {
            cmd_flow_run(
                &registry,
                &project_root,
                &flow_name,
                &revision,
                mock,
                ephemeral,
                reasoning,
                images,
                args,
            )
            .await
        }
        FlowAction::Snapshot { path, author } => cmd_flow_snapshot(&registry, &path, author),
        FlowAction::Versions { flow_name } => cmd_flow_versions(&registry, &flow_name),
        FlowAction::Diff {
            flow_name,
            from,
            to,
        } => cmd_flow_diff(&registry, &flow_name, &from, &to),
        FlowAction::Rollback {
            flow_name,
            version,
            to,
            yes,
        } => cmd_flow_rollback(&registry, &flow_name, &version, to.as_deref(), yes),
        FlowAction::Lint { .. } | FlowAction::Test { .. } => {
            unreachable!("handled above")
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn cmd_flow_run(
    registry: &atman_runtime::flow_registry::FlowRegistry,
    project_root: &Path,
    flow_name: &str,
    revision: &str,
    mock: bool,
    ephemeral: bool,
    reasoning: Option<String>,
    images: Vec<PathBuf>,
    args: Vec<String>,
) -> Result<()> {
    let by_id = match revision.parse::<i64>() {
        Ok(id) => registry
            .list_versions(flow_name)?
            .into_iter()
            .find(|candidate| candidate.id == id),
        Err(_) => None,
    };
    let recorded = match by_id {
        Some(recorded) => recorded,
        None => registry
            .find_by_version(flow_name, revision)?
            .with_context(|| format!("no revision matches `{revision}` for `{flow_name}`"))?,
    };
    let bundle = recorded.bundle();
    let roots = current_source_roots();
    let (kind, relative) = bundle
        .entry
        .split_once(':')
        .with_context(|| format!("invalid revision entry `{}`", bundle.entry))?;
    let legacy_origin = if recorded.source_bundle.is_none() {
        recorded
            .origin_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|path| path.is_file())
    } else {
        None
    };
    let entry_path = match kind {
        "project" => roots
            .project_root
            .as_deref()
            .with_context(|| format!("revision {} requires a project root", recorded.id))?
            .join(relative),
        "user" => roots
            .config_dir
            .as_deref()
            .with_context(|| format!("revision {} requires a user config directory", recorded.id))?
            .join(relative),
        "entry" => legacy_origin.unwrap_or_else(|| project_root.join(relative)),
        _ => bail!("invalid revision entry `{}`", bundle.entry),
    };
    let program =
        atman_runtime::source_program::load_program_from_bundle(&bundle, &entry_path, &roots)?;
    if let Some(expected) = recorded.closure_digest.as_deref()
        && program.closure_digest() != expected
    {
        bail!(
            "revision {} source digest mismatch: expected {expected}, got {}",
            recorded.id,
            program.closure_digest()
        );
    }
    cmd_run_loaded(
        &entry_path,
        &program,
        Some(flow_name.to_owned()),
        mock,
        ephemeral,
        reasoning,
        images,
        args,
        false,
    )
    .await
}

async fn cmd_flow_test(path: &Path, bless: bool) -> Result<()> {
    let program = load_program(path, &current_source_roots())?;
    let file = program.entry_file();
    let cases: Vec<&atman_rt::ast::FlowDecl> =
        file.flows.iter().filter(|f| f.params.is_empty()).collect();
    let skipped: Vec<String> = file
        .flows
        .iter()
        .filter(|f| !f.params.is_empty())
        .map(|f| f.name.name.clone())
        .collect();
    if cases.is_empty() {
        println!(
            "[atman] flow test: {} has no 0-param flows; nothing to run",
            path.display()
        );
        if !skipped.is_empty() {
            println!("  skipped flows requiring args: {}", skipped.join(", "));
        }
        return Ok(());
    }

    let ex = atman_runtime::Executor::new();
    atman_runtime::tools::register_tier_zero(&ex.tools);
    ex.providers.register(std::sync::Arc::new(
        atman_runtime::providers::mock::MockProvider::new("mock")
            .with_fallback(Value::Str("[mock reply]".into())),
    ));

    let mut recorded: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    let mut errors: Vec<(String, String)> = Vec::new();
    for flow in &cases {
        match ex
            .run_linked_with_invocation(
                &program,
                flow.name.name.as_str(),
                vec![],
                atman_runtime::RootInvocation::default(),
            )
            .await
        {
            Ok(v) => {
                recorded.insert(flow.name.name.clone(), v.to_json()?);
            }
            Err(e) => errors.push((flow.name.name.clone(), format!("{e}"))),
        }
    }
    if !errors.is_empty() {
        for (name, msg) in &errors {
            atman_runtime::notify!(error, "flow test: {name} raised {msg}");
        }
        bail!("flow test: {} flow(s) errored", errors.len());
    }

    let snap_path = snap_path_for(path);
    let existing = if snap_path.exists() {
        Some(load_snapshot(&snap_path)?)
    } else {
        None
    };
    match (existing, bless) {
        (None, _) => {
            write_snapshot(&snap_path, &recorded)?;
            println!(
                "[atman] flow test: wrote fresh snapshot {} ({} case(s))",
                snap_path.display(),
                recorded.len()
            );
        }
        (Some(_), true) => {
            write_snapshot(&snap_path, &recorded)?;
            println!(
                "[atman] flow test: refreshed snapshot {} ({} case(s))",
                snap_path.display(),
                recorded.len()
            );
        }
        (Some(prev), false) => {
            let mut mismatches: Vec<String> = Vec::new();
            let mut prev_names: std::collections::BTreeSet<&String> = prev.keys().collect();
            for (name, cur) in &recorded {
                match prev.get(name) {
                    Some(old) if old == cur => {
                        prev_names.remove(name);
                    }
                    Some(_) => {
                        prev_names.remove(name);
                        mismatches.push(name.clone());
                    }
                    None => mismatches.push(format!("{name} (new)")),
                }
            }
            for orphan in prev_names {
                mismatches.push(format!("{orphan} (removed)"));
            }
            if mismatches.is_empty() {
                println!(
                    "[atman] flow test: {} case(s) match {}",
                    recorded.len(),
                    snap_path.display()
                );
            } else {
                for name in &mismatches {
                    println!("[atman] flow test drift: {name}");
                }
                bail!(
                    "flow test: {} case(s) drifted — re-run with --bless to accept",
                    mismatches.len()
                );
            }
        }
    }
    if !skipped.is_empty() {
        println!(
            "[atman] flow test: skipped flows requiring args: {}",
            skipped.join(", ")
        );
    }
    Ok(())
}

fn snap_path_for(flow_path: &Path) -> PathBuf {
    let name = flow_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "flow".to_string());
    flow_path.with_file_name(format!("{name}.snap.json"))
}

fn load_snapshot(path: &Path) -> Result<std::collections::BTreeMap<String, serde_json::Value>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let map: std::collections::BTreeMap<String, serde_json::Value> =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    Ok(map)
}

fn write_snapshot(
    path: &Path,
    snap: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<()> {
    let text = serde_json::to_string_pretty(snap)?;
    std::fs::write(path, format!("{text}\n")).with_context(|| format!("write {}", path.display()))
}

fn cmd_flow_lint(path: &Path) -> Result<()> {
    let program = load_program(path, &current_source_roots())?;
    let mut hit_count = 0;
    for (source_path, file) in program.iter_modules() {
        for hit in atman_rt::lint_file(file) {
            println!(
                "{}:{}:{}: {}",
                source_path.unwrap_or(path).display(),
                hit.flow,
                hit.rule.slug(),
                hit.message
            );
            hit_count += 1;
        }
    }
    if hit_count == 0 {
        println!("[atman] flow lint: {} — clean", path.display());
        return Ok(());
    }
    bail!("flow lint: {hit_count} hit(s)");
}

fn cmd_flow_snapshot(
    registry: &atman_runtime::flow_registry::FlowRegistry,
    path: &Path,
    author_override: Option<String>,
) -> Result<()> {
    let program = load_program(path, &current_source_roots())?;
    let mut meta = atman_runtime::flow_meta::FlowMeta::from_source(path, program.entry_source())?;
    if let Some(a) = author_override {
        meta.author = Some(a);
    }
    let name = program
        .entry_file()
        .flows
        .first()
        .map(|flow| flow.name.name.as_str())
        .with_context(|| format!("{} declares no flows", path.display()))?;
    let outcome = registry.snapshot_program(name, &program, &meta)?;
    match outcome {
        atman_runtime::flow_registry::SnapshotOutcome::Inserted(rev) => println!(
            "[atman] snapshot ok: {} @ {} (id={}) — source={}",
            rev.flow_name, rev.version, rev.id, rev.source_tag
        ),
        atman_runtime::flow_registry::SnapshotOutcome::UnchangedFromLatest(rev) => println!(
            "[atman] snapshot skipped: {} unchanged since {} (id={})",
            rev.flow_name, rev.version, rev.id
        ),
    }
    println!("[atman] registry: {}", registry.path().display());
    Ok(())
}

fn cmd_flow_versions(
    registry: &atman_runtime::flow_registry::FlowRegistry,
    flow_name: &str,
) -> Result<()> {
    let versions = registry.list_versions(flow_name)?;
    if versions.is_empty() {
        println!("[atman] no revisions for `{flow_name}` (run `atman flow snapshot <path>` first)");
        return Ok(());
    }
    println!(
        "{:>4}  {:<20}  {:<10}  {:<25}  hash",
        "id", "version", "source", "timestamp"
    );
    for r in versions {
        println!(
            "{:>4}  {:<20}  {:<10}  {:<25}  {}",
            r.id,
            r.version,
            r.source_tag,
            r.ts.to_rfc3339(),
            r.content_hash
        );
    }
    Ok(())
}

fn cmd_flow_diff(
    registry: &atman_runtime::flow_registry::FlowRegistry,
    flow_name: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    let from_rev = registry
        .find_by_version(flow_name, from)?
        .with_context(|| format!("no revision matches `{from}` for `{flow_name}`"))?;
    let to_rev = registry
        .find_by_version(flow_name, to)?
        .with_context(|| format!("no revision matches `{to}` for `{flow_name}`"))?;
    println!(
        "--- {flow_name} @ {} (id={})",
        from_rev.version, from_rev.id
    );
    println!("+++ {flow_name} @ {} (id={})", to_rev.version, to_rev.id);
    let from_bundle = from_rev.bundle();
    let to_bundle = to_rev.bundle();
    let source_ids = from_bundle
        .sources
        .keys()
        .chain(to_bundle.sources.keys())
        .collect::<std::collections::BTreeSet<_>>();
    for source_id in source_ids {
        let before = from_bundle.sources.get(source_id);
        let after = to_bundle.sources.get(source_id);
        if before == after {
            continue;
        }
        println!("@@ {source_id} @@");
        let diff = similar::TextDiff::from_lines(
            before.map(String::as_str).unwrap_or(""),
            after.map(String::as_str).unwrap_or(""),
        );
        for change in diff.iter_all_changes() {
            let sign = match change.tag() {
                similar::ChangeTag::Delete => "-",
                similar::ChangeTag::Insert => "+",
                similar::ChangeTag::Equal => " ",
            };
            print!("{sign}{change}");
        }
    }
    Ok(())
}

fn cmd_flow_rollback(
    registry: &atman_runtime::flow_registry::FlowRegistry,
    flow_name: &str,
    version: &str,
    target: Option<&Path>,
    assume_yes: bool,
) -> Result<()> {
    let rev = registry
        .find_by_version(flow_name, version)?
        .with_context(|| format!("no revision matches `{version}` for `{flow_name}`"))?;
    if rev.has_dependencies() {
        bail!(
            "revision {} for `{flow_name}` contains multiple source files; `flow rollback` cannot restore them together. Use `atman flow diff` to inspect the bundle or `atman flow run {flow_name} --revision {}` to run it without changing files",
            rev.id,
            rev.id
        );
    }
    let (target_buf, target_source) = match target {
        Some(t) => (t.to_path_buf(), "--to"),
        None => {
            let origin = rev.origin_path.as_deref().with_context(|| {
                format!(
                    "no --to given and revision {} for `{flow_name}` has no stored origin path — pass --to <file>",
                    rev.version
                )
            })?;
            println!(
                "[atman] no --to given; using stored origin {} from revision id={}",
                origin, rev.id
            );
            (PathBuf::from(origin), "origin")
        }
    };
    let target_path = target_buf.as_path();
    if target_path.is_dir() {
        bail!(
            "{target_source} {} is a directory (want a file path)",
            target_path.display()
        );
    }
    if let Some(git_root) = git_root_containing(target_path) {
        atman_runtime::notify!(
            info,
            "note: {} lives inside git repo at {}. `git checkout <sha> -- {}` may be a safer rollback path.",
            target_path.display(),
            git_root.display(),
            target_path.display()
        );
        if !assume_yes {
            bail!(
                "rollback aborted — re-run with --yes to overwrite {} anyway",
                target_path.display()
            );
        }
    }
    if target_path.exists() && !assume_yes {
        atman_runtime::notify!(
            error,
            "refusing to overwrite {} without --yes (would replace with {} @ {}, id={})",
            target_path.display(),
            flow_name,
            rev.version,
            rev.id
        );
        bail!("rollback aborted");
    }
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
    }
    std::fs::write(target_path, &rev.content)
        .with_context(|| format!("write {}", target_path.display()))?;
    println!(
        "[atman] rolled back {} to {} (id={}) at {}",
        flow_name,
        rev.version,
        rev.id,
        target_path.display()
    );
    Ok(())
}

fn git_root_containing(target: &Path) -> Option<PathBuf> {
    let probe_dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    atman_runtime::git::discover_toplevel(probe_dir).ok()
}

async fn cmd_logs_stream(
    session_id: Option<String>,
    port: u16,
    since_seq: Option<u64>,
    instance: Option<uuid::Uuid>,
    after: Option<atman_proto::flows::FlowCursor>,
) -> Result<()> {
    let root = data_dir()?;
    let sid = match session_id {
        Some(s) => s,
        None if instance.is_some() => {
            bail!("persistent flow events require an explicit session UUID")
        }
        None => latest_session(&root)?
            .with_context(|| format!("no sessions found under {}", root.display()))?,
    };
    let instance = match instance {
        Some(id) => Some(id),
        None => session_catalog::inspect(&root, &sid)?
            .and_then(|read| read.projection.default_flow.map(|id| id.0.0)),
    };
    if instance.is_some() && since_seq.is_some() {
        bail!("persistent flow events use --after, not --since-seq");
    }
    let cfg_path = atman_daemon::config::default_config_path()?;
    let cfg = atman_runtime::config_hub::ConfigHub::from_daemon_config_path(&cfg_path)
        .load_or_init_daemon_config()?;
    let base = format!("http://127.0.0.1:{port}");
    let client = atman_runtime::tls::client();
    let source = if let Some(instance_id) = instance {
        let session_id = atman_proto::SessionId(uuid::Uuid::parse_str(&sid)?);
        let response = client
            .post(format!("{base}/rpc"))
            .bearer_auth(&cfg.auth_token)
            .json(&atman_proto::JsonRpcRequest::new(
                1,
                atman_proto::methods::SESSION_OPEN,
                serde_json::to_value(atman_proto::flows::SessionRequest { session_id })?,
            ))
            .send()
            .await?
            .error_for_status()?
            .json::<atman_proto::JsonRpcResponse>()
            .await?;
        if let Some(error) = response.error {
            bail!("daemon session open failed: {}", error.message);
        }
        DaemonEventSource::Flow { instance_id, after }
    } else {
        DaemonEventSource::Session {
            since_seq,
            stop_on_flow_end: false,
        }
    };
    eprintln!("[atman] streaming events for session {sid} from {base}/events");
    stream_daemon_events(&client, &base, &cfg.auth_token, &sid, source).await
}

async fn cmd_logs_tail(session_id: Option<String>, n: usize, follow: bool) -> Result<()> {
    let root = data_dir()?;
    let sid = match session_id {
        Some(s) => s,
        None => latest_session(&root)?
            .with_context(|| format!("no sessions found under {}", root.display()))?,
    };
    if session_catalog::tail(&root, &sid, n)? {
        if follow {
            atman_runtime::notify!(
                warn,
                "--follow not yet implemented; use logs stream for live events"
            );
        }
        return Ok(());
    }
    let path = root.join("sessions").join(&sid).join("events.jsonl");
    if !path.exists() {
        bail!("events file not found: {}", path.display());
    }

    let contents = tokio::fs::read_to_string(&path).await?;
    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(n);
    for line in &lines[start..] {
        println!("{line}");
    }

    if follow {
        atman_runtime::notify!(warn, "--follow not yet implemented");
    }
    Ok(())
}

fn data_dir() -> Result<PathBuf> {
    atman_runtime::storage::data_dir()
}

fn config_dir() -> Result<PathBuf> {
    atman_runtime::storage::config_dir()
}

fn current_source_roots() -> SourceRoots {
    SourceRoots {
        project_root: atman_runtime::tools::flow_source::current_project_root(),
        config_dir: config_dir().ok(),
    }
}

fn load_global_trust_config() -> Result<atman_runtime::trust::TrustConfig> {
    atman_runtime::config_hub::ConfigHub::global()?
        .trust_config()
        .context("load global trust config")
}

fn resolve_session_prefix(root: &std::path::Path, sid: &str) -> Result<String> {
    if uuid::Uuid::parse_str(sid).is_ok() {
        return Ok(sid.to_string());
    }
    let sessions = root.join("sessions");
    let mut matches: Vec<String> = atman_runtime::flow_store::RuntimeStore::session_ids(root)?
        .into_iter()
        .map(|id| id.to_string())
        .filter(|id| id.starts_with(sid))
        .collect();
    if sessions.exists()
        && let Ok(entries) = std::fs::read_dir(&sessions)
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(sid) {
                matches.push(name);
            }
        }
    }
    matches.sort();
    matches.dedup();
    match matches.len() {
        0 => bail!("no session found matching prefix `{sid}`"),
        1 => Ok(matches[0].clone()),
        _ => {
            bail!(
                "ambiguous session prefix `{sid}` matches {} sessions: {}",
                matches.len(),
                matches
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

fn latest_session(root: &std::path::Path) -> Result<Option<String>> {
    let sessions = root.join("sessions");
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for id in atman_runtime::flow_store::RuntimeStore::session_ids(root)? {
        let read = atman_runtime::flow_store::RuntimeStore::inspect_session(root, id)?;
        let modified = std::fs::metadata(read.dir)?.modified()?;
        if best.as_ref().is_none_or(|(time, _)| *time < modified) {
            best = Some((modified, id.to_string()));
        }
    }
    let legacy = if sessions.exists() {
        std::fs::read_dir(&sessions)?.collect::<std::io::Result<Vec<_>>>()?
    } else {
        vec![]
    };
    for entry in legacy {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        let name = entry.file_name().to_string_lossy().to_string();
        match &best {
            Some((t, _)) if *t >= modified => {}
            _ => best = Some((modified, name)),
        }
    }
    Ok(best.map(|(_, n)| n))
}

fn parse_args(raw: &[String], flow: &FlowDecl) -> Result<Vec<(String, Value)>> {
    let mut out = Vec::with_capacity(raw.len());
    for arg in raw {
        let (name, value) = arg
            .split_once('=')
            .with_context(|| format!("expected `name=value`, got `{arg}`"))?;
        out.push((name.to_string(), decode_flow_argument(flow, name, value)?));
    }
    Ok(out)
}

fn decode_flow_argument(flow: &FlowDecl, name: &str, raw: &str) -> Result<Value> {
    atman_runtime::user_input::decode_flow_argument(flow, name, raw)
}

fn render_value(v: &Value) -> String {
    match v {
        Value::Str(s) => s.clone(),
        Value::Int(n) => n.to_string(),
        Value::Float(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Unit => String::new(),
        other => format!("{other:?}"),
    }
}

async fn cmd_mcp(action: McpAction) -> anyhow::Result<()> {
    use std::io::Write as _;
    match action {
        McpAction::List => {
            let configs = load_mcp_configs();
            if configs.is_empty() {
                println!("  (no MCP servers configured)");
                println!();
                println!("  Add servers with:");
                println!("    atman mcp add");
                println!("    atman mcp add --template filesystem");
                return Ok(());
            }
            println!(
                "  {:<20} {:<8} {:<30} tier",
                "name", "transport", "command / url"
            );
            println!("  {}", "─".repeat(70));
            for cfg in &configs {
                let transport = match cfg.transport {
                    atman_runtime::mcp::TransportKind::Stdio => "stdio",
                    atman_runtime::mcp::TransportKind::Http => "http",
                    atman_runtime::mcp::TransportKind::Sse => "sse",
                };
                let source = if cfg.command.is_empty() {
                    cfg.url.as_deref().unwrap_or("<missing url>").to_string()
                } else {
                    let mut s = format!("{} {}", cfg.command, cfg.args.join(" "));
                    if !cfg.env.is_empty() {
                        s.push_str(&format!(" (env: {} keys)", cfg.env.len()));
                    }
                    s
                };
                let tier = match cfg.tier {
                    atman_runtime::Tier::Zero => 0,
                    atman_runtime::Tier::One => 1,
                    atman_runtime::Tier::Two => 2,
                    atman_runtime::Tier::Three => 3,
                    atman_runtime::Tier::Four => 4,
                };
                println!(
                    "  {:<20} {:<8} {:<30} {}{}",
                    cfg.name,
                    transport,
                    source.chars().take(30).collect::<String>(),
                    tier,
                    if cfg.disabled { " (disabled)" } else { "" }
                );
            }
        }
        McpAction::Add { template } => {
            if let Some(tmpl_name) = template {
                let Some(tmpl) = mcp_templates::find(&tmpl_name) else {
                    anyhow::bail!(
                        "unknown template '{}'; available: {}",
                        tmpl_name,
                        mcp_templates::TEMPLATES
                            .iter()
                            .map(|t| t.name)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                };
                println!("Template: {} — {}", tmpl.name, tmpl.description);
                let mut args: Vec<String> = tmpl.args.iter().map(|s| s.to_string()).collect();
                if let Some(placeholder) = tmpl.path_placeholder {
                    print!("Path for {}: ", placeholder);
                    std::io::stdout().flush()?;
                    let mut input = String::new();
                    std::io::stdin().read_line(&mut input)?;
                    let path = input.trim();
                    if !path.is_empty() {
                        args.push(path.to_string());
                    }
                }
                let mut env: Vec<(String, String)> = Vec::new();
                for key in tmpl.env_keys {
                    print!("Enter value for {key} (required): ");
                    std::io::stdout().flush()?;
                    let mut input = String::new();
                    std::io::stdin().read_line(&mut input)?;
                    let val = input.trim();
                    if val.is_empty() {
                        anyhow::bail!("{key} is required");
                    }
                    env.push((key.to_string(), val.to_string()));
                }
                let name = tmpl.name.to_string();
                let mut config = atman_runtime::mcp::McpServerConfig::stdio(
                    &name,
                    tmpl.command,
                    args,
                    atman_runtime::Tier::Three,
                    30_000,
                );
                config.env = env;
                atman_runtime::config_hub::ConfigHub::global()?.upsert_mcp(config)?;
                println!("✓ Added MCP server \"{}\" to mcp_servers.json", name);
            } else {
                cmd_mcp_add_interactive()?;
            }
        }
        McpAction::Remove { name } => {
            atman_runtime::config_hub::ConfigHub::global()?.remove_mcp(&name)?;
            println!("✓ Removed MCP server \"{}\"", name);
        }
        McpAction::Test { name } => {
            let configs = load_mcp_configs();
            let Some(cfg) = configs.iter().find(|c| c.name == name) else {
                anyhow::bail!("MCP server \"{}\" not found", name);
            };
            print!("Connecting to {}... ", name);
            std::io::stdout().flush()?;
            let probe_registry = atman_runtime::ToolRegistry::new();
            let statuses = atman_runtime::mcp::register_from_configs(
                &probe_registry,
                std::slice::from_ref(cfg),
            )
            .await;
            match &statuses[0] {
                Ok(s) => {
                    println!("✓ {} tools discovered", s.tool_count);
                    let names = probe_registry.names();
                    for name in &names {
                        println!("  - {}", name);
                    }
                }
                Err(e) => {
                    println!("✗ {}", e.error);
                }
            }
        }
        McpAction::Tools { name } => {
            let configs = load_mcp_configs();
            let Some(cfg) = configs.iter().find(|c| c.name == name) else {
                anyhow::bail!("MCP server \"{}\" not found", name);
            };
            let client = connect_mcp_client(cfg).await?;
            let snapshot = client.tool_snapshot();
            println!("Tools from {} ({}):", name, snapshot.tools.len());
            for t in snapshot.tools.iter() {
                println!(
                    "  - {} — {}",
                    t.name,
                    t.description.as_deref().unwrap_or("(no description)")
                );
            }
        }
        McpAction::Resources { name } => {
            let configs = load_mcp_configs();
            let Some(cfg) = configs.iter().find(|c| c.name == name) else {
                anyhow::bail!("MCP server \"{}\" not found", name);
            };
            let client = connect_mcp_client(cfg).await?;
            match client.list_resources().await {
                Ok(resources) => {
                    println!("Resources from {} ({}):", name, resources.len());
                    for r in &resources {
                        println!("  - {} ({})", r.uri, r.name);
                        if let Some(desc) = &r.description {
                            println!("      {}", desc);
                        }
                    }
                }
                Err(e) => println!("  (resources not supported: {e})"),
            }
        }
        McpAction::Prompts { name } => {
            let configs = load_mcp_configs();
            let Some(cfg) = configs.iter().find(|c| c.name == name) else {
                anyhow::bail!("MCP server \"{}\" not found", name);
            };
            let client = connect_mcp_client(cfg).await?;
            match client.list_prompts().await {
                Ok(prompts) => {
                    println!("Prompts from {} ({}):", name, prompts.len());
                    for p in &prompts {
                        println!(
                            "  - {} — {}",
                            p.name,
                            p.description.as_deref().unwrap_or("(no description)")
                        );
                        for arg in &p.arguments {
                            println!(
                                "      arg: {}{} — {}",
                                arg.name,
                                if arg.required { " (required)" } else { "" },
                                arg.description.as_deref().unwrap_or("")
                            );
                        }
                    }
                }
                Err(e) => println!("  (prompts not supported: {e})"),
            }
        }
        McpAction::Call {
            name,
            tool,
            input,
            allow_write,
        } => {
            let configs = load_mcp_configs();
            let Some(cfg) = configs.iter().find(|config| config.name == name) else {
                anyhow::bail!("MCP server \"{}\" not found", name);
            };
            if cfg.disabled {
                anyhow::bail!("MCP server \"{}\" is disabled", name);
            }
            let client = connect_mcp_client(cfg).await?;
            let snapshot = client.tool_snapshot();
            let schema = snapshot
                .tools
                .iter()
                .find(|candidate| candidate.name == tool)
                .ok_or_else(|| anyhow::anyhow!("MCP tool \"{}.{}\" not found", name, tool))?;
            let read_only = schema
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint)
                == Some(true);
            if !read_only && !allow_write {
                anyhow::bail!(
                    "MCP tool \"{}.{}\" is not declared read-only; pass --allow-write to call it",
                    name,
                    tool
                );
            }
            let arguments: serde_json::Value = serde_json::from_str(&input)
                .with_context(|| "MCP tool input must be a JSON object")?;
            if !arguments.is_object() {
                anyhow::bail!("MCP tool input must be a JSON object");
            }
            let result = client.call_tool(&tool, arguments).await?;
            println!("{}", serde_json::to_string_pretty(&result.to_json()?)?);
        }
        McpAction::Import { file } => {
            let text = std::fs::read_to_string(&file)
                .map_err(|e| anyhow::anyhow!("read {}: {e}", file.display()))?;
            let servers = atman_runtime::mcp_config::parse_mcp_json(&text);
            if servers.is_empty() {
                println!("No MCP servers found in {}", file.display());
                return Ok(());
            }
            let imported = servers.len();
            let hub = atman_runtime::config_hub::ConfigHub::global()?;
            for server in servers {
                println!("✓ Imported \"{}\"", server.name);
                hub.upsert_mcp(server)?;
            }
            println!("Imported {imported} servers");
        }
    }
    Ok(())
}

async fn connect_mcp_client(
    cfg: &atman_runtime::mcp::McpServerConfig,
) -> anyhow::Result<std::sync::Arc<atman_runtime::mcp::McpClient>> {
    atman_runtime::mcp::McpClient::connect_config(cfg)
        .await
        .map(std::sync::Arc::new)
        .map_err(|e| anyhow::anyhow!("{e}"))
}

fn cmd_mcp_add_interactive() -> anyhow::Result<()> {
    use std::io::Write;
    print!("Server name: ");
    std::io::stdout().flush()?;
    let mut name = String::new();
    std::io::stdin().read_line(&mut name)?;
    let name = name.trim().to_string();
    if name.is_empty() {
        anyhow::bail!("name is required");
    }

    print!("Transport (stdio/http/sse) [stdio]: ");
    std::io::stdout().flush()?;
    let mut transport = String::new();
    std::io::stdin().read_line(&mut transport)?;
    let transport = transport.trim();
    let transport = if transport.is_empty() {
        "stdio"
    } else {
        transport
    };

    let server = match transport {
        "stdio" => {
            print!("Command: ");
            std::io::stdout().flush()?;
            let mut command = String::new();
            std::io::stdin().read_line(&mut command)?;
            let command = command.trim().to_string();
            if command.is_empty() {
                anyhow::bail!("command is required");
            }

            print!("Args (space-separated): ");
            std::io::stdout().flush()?;
            let mut args = String::new();
            std::io::stdin().read_line(&mut args)?;

            print!("Env vars (KEY=value, comma-separated, optional): ");
            std::io::stdout().flush()?;
            let mut env_input = String::new();
            std::io::stdin().read_line(&mut env_input)?;
            let env = env_input
                .split(',')
                .filter_map(|pair| pair.trim().split_once('='))
                .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
                .collect();
            let mut config = atman_runtime::mcp::McpServerConfig::stdio(
                &name,
                command,
                args.split_whitespace().map(String::from).collect(),
                atman_runtime::Tier::Three,
                30_000,
            );
            config.env = env;
            config
        }
        "http" | "sse" => {
            print!("URL: ");
            std::io::stdout().flush()?;
            let mut url = String::new();
            std::io::stdin().read_line(&mut url)?;
            let url = url.trim().to_string();
            if url.is_empty() {
                anyhow::bail!("url is required");
            }

            print!("Auth token (optional): ");
            std::io::stdout().flush()?;
            let mut token = String::new();
            std::io::stdin().read_line(&mut token)?;
            let token = (!token.trim().is_empty()).then(|| token.trim().to_string());
            if transport == "http" {
                atman_runtime::mcp::McpServerConfig::http(
                    &name,
                    url,
                    token,
                    atman_runtime::Tier::Three,
                    30_000,
                )
            } else {
                atman_runtime::mcp::McpServerConfig::sse(
                    &name,
                    url,
                    token,
                    atman_runtime::Tier::Three,
                    30_000,
                )
            }
        }
        other => anyhow::bail!("unknown transport '{other}'; use stdio/http/sse"),
    };

    atman_runtime::config_hub::ConfigHub::global()?.upsert_mcp(server)?;
    println!("✓ Added MCP server \"{}\" to mcp_servers.json", name);
    println!("  Restart atman to apply.");
    Ok(())
}

async fn test_model_endpoint(
    registry: &atman_runtime::provider::ProviderRegistry,
    draft: &atman_tui::ModelTestRequest,
) -> Result<String, String> {
    use atman_runtime::provider::model_probe::{self, DraftModelProbe};
    model_probe::test_model_endpoint(
        registry,
        DraftModelProbe {
            identity: draft.identity.as_deref(),
            provider: &draft.provider,
            model: &draft.model,
            api: draft.api,
            max_tokens: draft.max_tokens,
            reasoning: &draft.reasoning,
        },
        &draft.cancel,
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_replay_errors_explain_repair_command() {
        let error =
            anyhow::anyhow!("continuation requires the active turn and current active goal");
        assert!(is_continuation_replay_error(&error));
        let session_id = uuid::Uuid::nil();
        let hint = continuation_repair_hint(session_id, Some(2));
        assert!(hint.contains("2 repairable historical continuations found"));
        assert!(hint.contains(
            "atman session repair-continuations 00000000-0000-0000-0000-000000000000 --dry-run"
        ));
        assert!(
            hint.contains(
                "atman session repair-continuations 00000000-0000-0000-0000-000000000000"
            )
        );
    }

    #[test]
    fn unrelated_continue_errors_do_not_get_a_repair_hint() {
        let error = anyhow::anyhow!("session is already open in another Atman process");
        assert!(!is_continuation_replay_error(&error));
    }

    #[tokio::test]
    async fn form_submission_acknowledges_settings_errors_without_removing_the_form() {
        use atman_runtime::form::{
            CompositeForm, FormAnswer, FormKind, FormQuestion, FormSubmission, PendingForm,
        };
        let session = std::sync::Arc::new(Session::open_ephemeral());
        let forms = session.forms();
        let _view = forms.subscribe();
        let kind = FormKind::SingleSelect {
            prompt: "Storage".into(),
            options: vec!["Global".into()],
        };
        let id = "session_move_path";
        let _answer = forms.request(PendingForm {
            form_id: id.into(),
            run_id: atman_rt::RunId::<atman_runtime::event::AtmanUuid>::now(),
            tool_use_id: id.into(),
            kind: kind.clone(),
            form: CompositeForm {
                questions: vec![FormQuestion {
                    id: "scope".into(),
                    kind,
                }],
            },
            emitted_at: chrono::Utc::now(),
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        submit_form_to_tui(
            session.clone(),
            1,
            id.into(),
            FormSubmission::Submitted {
                answers: vec![FormAnswer::Selected {
                    index: 0,
                    label: "Global".into(),
                }],
            },
            tx.clone(),
        );
        assert!(matches!(
            rx.recv().await.unwrap(),
            atman_tui::TuiCommand::FormSubmissionResult {
                request_id: 1,
                result: Err(_),
                ..
            }
        ));
        assert_eq!(forms.list_pending().len(), 1);
        submit_form_to_tui(session, 2, id.into(), FormSubmission::Rejected, tx);
        assert!(matches!(
            rx.recv().await.unwrap(),
            atman_tui::TuiCommand::FormSubmissionResult {
                request_id: 2,
                result: Ok(true),
                ..
            }
        ));
        assert!(forms.list_pending().is_empty());
    }

    #[tokio::test]
    async fn cancelling_model_test_stops_its_provider_stream() {
        use atman_runtime::provider::{AssistantMessage, LlmRequest, Provider, ProviderRegistry};
        use atman_runtime::tool::BoxFut;
        use tokio_util::sync::CancellationToken;

        struct PendingProvider(CancellationToken);
        impl Provider for PendingProvider {
            fn name(&self) -> &str {
                "test-cancellation"
            }

            fn call<'a>(
                &'a self,
                _request: LlmRequest,
            ) -> BoxFut<'a, Result<AssistantMessage, atman_runtime::RuntimeError>> {
                Box::pin(std::future::pending())
            }

            fn call_streaming(
                &self,
                _request: LlmRequest,
            ) -> atman_runtime::event::Observable<AssistantMessage> {
                atman_runtime::event::Observable {
                    output: Box::pin(std::future::pending()),
                    events: tokio::sync::broadcast::channel(1).1,
                    cancel: self.0.clone(),
                }
            }
        }

        let provider_cancel = CancellationToken::new();
        let registry = ProviderRegistry::new();
        registry.register(std::sync::Arc::new(PendingProvider(
            provider_cancel.clone(),
        )));
        let draft = atman_tui::ModelTestRequest {
            request_id: 1,
            identity: None,
            provider: "test-cancellation".into(),
            model: "vendor/model".into(),
            api: None,
            reasoning: atman_runtime::provider::ReasoningSelection::ProviderDefault,
            max_tokens: None,
            cancel: CancellationToken::new(),
        };
        let mut test = Box::pin(test_model_endpoint(&registry, &draft));
        assert!(futures::poll!(&mut test).is_pending());
        draft.cancel.cancel();
        assert!(test.await.unwrap_err().contains("cancelled"));
        assert!(provider_cancel.is_cancelled());
    }

    #[test]
    fn model_test_uses_live_provider_limit_instead_of_planning_limit() {
        use atman_runtime::model_registry::{ModelEntry, ProviderConfig, ProviderEntry};
        let _lock = atman_runtime::model_registry::MODEL_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                atman_runtime::model_registry::set_provider_config(Default::default());
            }
        }
        let _reset = Reset;
        let provider_entry = ProviderEntry {
            name: "gateway".into(),
            kind: "anthropic".into(),
            api_key: Some("test-key".into()),
            base_url: Some("https://gateway.example".into()),
            max_tokens: Some(16_384),
            ..Default::default()
        };
        atman_runtime::model_registry::set_provider_config(ProviderConfig {
            providers: std::collections::HashMap::from([(
                "gateway".into(),
                provider_entry.clone(),
            )]),
            models: std::collections::HashMap::from([(
                "draft".into(),
                ModelEntry {
                    model: "vendor/model".into(),
                    provider: Some("gateway".into()),
                    max_tokens: Some(32_768),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        });
        let registry = atman_runtime::provider::ProviderRegistry::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            registry.register(
                atman_runtime::config_provider::build_config_provider(
                    "config:gateway",
                    &provider_entry,
                )
                .unwrap(),
            );
            let result = test_model_endpoint(
                &registry,
                &atman_tui::ModelTestRequest {
                    request_id: 1,
                    identity: Some("draft".into()),
                    provider: "gateway".into(),
                    model: "vendor/model".into(),
                    api: None,
                    reasoning: atman_runtime::provider::ReasoningSelection::BudgetTokens {
                        tokens: 20_000,
                    },
                    max_tokens: Some(32_768),
                    cancel: tokio_util::sync::CancellationToken::new(),
                },
            )
            .await
            .unwrap_err();
            assert!(result.contains("max_tokens (16384)"), "{result}");
        });
    }

    #[test]
    fn project_mutations_persist_pin_archive_and_archive_gated_delete() {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let store = atman_runtime::project_catalog::ProjectCatalogStore::new(data.path());
        let record = store.register(project.path(), chrono::Utc::now()).unwrap();

        let (projects, _) = execute_project_mutation(
            data.path(),
            None,
            &atman_tui::ProjectMutation::SetPinned {
                fingerprint: record.fingerprint.clone(),
                pinned: true,
            },
        )
        .unwrap();
        assert!(projects[0].pinned);

        execute_project_mutation(
            data.path(),
            None,
            &atman_tui::ProjectMutation::SetArchived {
                fingerprint: record.fingerprint.clone(),
                archived: true,
            },
        )
        .unwrap();
        let (projects, _) = execute_project_mutation(
            data.path(),
            None,
            &atman_tui::ProjectMutation::Delete {
                fingerprint: record.fingerprint,
            },
        )
        .unwrap();

        assert!(projects.is_empty());
        assert!(project.path().exists());
    }

    #[test]
    fn cost_aggregation_keeps_cache_write_and_reasoning_lanes() {
        let summary = aggregate_cost(
            r#"{"type":"llm_call","model":"m","usage":{"input":1,"cached_input":2,"cache_write":3,"output":4,"reasoning_tokens":5},"wallclock_ms":6}"#,
        );
        let model = summary.by_model.get("m").unwrap();

        assert_eq!(model.cache_write, 3);
        assert_eq!(model.reasoning, 5);
        assert_eq!(summary.grand_totals(), (1, 1, 2, 3, 4, 5, 6));
    }

    struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }

    async fn panic_provider_mutation() -> Result<atman_tui::ProviderMutationSuccess> {
        panic!("provider mutation panic fixture")
    }

    #[tokio::test]
    async fn provider_mutation_panic_remains_fatal() {
        let request = atman_tui::ProviderMutationRequest::new(
            7,
            atman_tui::ProviderMutation::Refresh {
                provider_id: "provider-id".into(),
            },
        );
        let mut tasks = tokio::task::JoinSet::new();

        spawn_provider_mutation_task(&mut tasks, request, panic_provider_mutation());

        let error = tasks.join_next().await.unwrap().unwrap_err();
        assert!(error.is_panic());
    }

    #[tokio::test]
    async fn provider_mutation_shutdown_drops_in_flight_work() {
        let request = atman_tui::ProviderMutationRequest::new(
            8,
            atman_tui::ProviderMutation::Refresh {
                provider_id: "provider-id".into(),
            },
        );
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let mut tasks = tokio::task::JoinSet::new();
        spawn_provider_mutation_task(&mut tasks, request, async move {
            let _drop_signal = DropSignal(Some(dropped_tx));
            let _ = started_tx.send(());
            std::future::pending::<Result<atman_tui::ProviderMutationSuccess>>().await
        });
        started_rx.await.unwrap();

        tasks.shutdown().await;

        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .expect("provider mutation future was not dropped")
            .unwrap();
    }

    #[tokio::test]
    async fn plain_repl_refresh_helper_consumes_entire_plan() {
        use atman_runtime::provider_lifecycle::ProviderCatalogRefreshOutcome;

        let plan = vec!["provider-a".into(), "provider-b".into()];
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_by_refresh = seen.clone();

        consume_provider_catalog_refresh_plan(plan, move |provider_id| {
            seen_by_refresh.lock().unwrap().push(provider_id);
            std::future::ready(Ok::<_, atman_runtime::ProviderLifecycleError>(
                ProviderCatalogRefreshOutcome::NotNeeded,
            ))
        })
        .await;

        assert_eq!(
            *seen.lock().unwrap(),
            vec!["provider-a".to_string(), "provider-b".to_string()]
        );
    }

    #[test]
    fn provider_mutations_fail_explicitly_without_partial_runtime_state() {
        let _registry = atman_runtime::model_registry::MODEL_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = tempfile::tempdir().unwrap();
        let hub = atman_runtime::config_hub::ConfigHub::from_config_dir(config.path());
        let lifecycle = atman_runtime::provider_lifecycle::ProviderLifecycle::new(
            hub.clone(),
            atman_runtime::provider::ProviderRegistry::with_models(hub.models().clone()),
        )
        .unwrap();
        hub.add_auth_provider(atman_runtime::auth_store::StoredProvider {
            id: "unsupported".into(),
            name: "Unsupported".into(),
            kind: atman_runtime::auth_store::ProviderKind::GitHubCopilot,
            access_token: "access".into(),
            refresh_token: None,
            expires_at: i64::MAX,
            account: None,
            enabled: false,
            model_cache: None,
        })
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let login_error = runtime
            .block_on(execute_provider_mutation(
                &lifecycle,
                atman_tui::ProviderMutation::Login {
                    kind: atman_runtime::auth_store::ProviderKind::GitHubCopilot,
                    name: "Unsupported".into(),
                },
            ))
            .unwrap_err();
        assert!(login_error.to_string().contains("not supported"));

        let enable_error = runtime
            .block_on(execute_provider_mutation(
                &lifecycle,
                atman_tui::ProviderMutation::SetEnabled {
                    provider_id: "unsupported".into(),
                    enabled: true,
                },
            ))
            .unwrap_err();
        assert!(enable_error.to_string().contains("not supported"));
        let stored = hub.load_auth().unwrap();
        assert!(!stored.providers[0].enabled);
        assert!(!lifecycle.provider_registry().contains("unsupported"));

        let refresh_error = runtime
            .block_on(execute_provider_mutation(
                &lifecycle,
                atman_tui::ProviderMutation::Refresh {
                    provider_id: "missing".into(),
                },
            ))
            .unwrap_err();
        assert!(refresh_error.to_string().contains("does not exist"));
    }

    #[test]
    fn config_provider_mutation_commits_through_selected_hub_and_reconciles_live_state() {
        struct ConfigReset;

        impl Drop for ConfigReset {
            fn drop(&mut self) {
                atman_runtime::model_registry::set_provider_config(Default::default());
            }
        }

        let _registry = atman_runtime::model_registry::MODEL_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _reset = ConfigReset;
        let config = tempfile::tempdir().unwrap();
        let hub = atman_runtime::config_hub::ConfigHub::from_config_dir(config.path());
        let lifecycle = atman_runtime::provider_lifecycle::ProviderLifecycle::new(
            hub.clone(),
            atman_runtime::provider::ProviderRegistry::with_models(hub.models().clone()),
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let create = atman_tui::ProviderMutation::UpsertConfig {
            name: "gateway".into(),
            kind: "openai-compat".into(),
            api_key: "test-key".into(),
            api_key_env: String::new(),
            base_url: "http://localhost/v1".into(),
            max_tokens: Some(16_384),
            api: None,
            max_tools: None,
            reasoning_format: "reasoning-effort".into(),
            enabled: true,
            create: true,
        };
        assert_eq!(
            runtime
                .block_on(execute_provider_mutation(&lifecycle, create.clone()))
                .unwrap(),
            atman_tui::ProviderMutationSuccess::ConfigSaved {
                name: "gateway".into(),
                created: true,
            }
        );
        assert!(lifecycle.provider_registry().contains("config:gateway"));
        let entry = hub.model_config().unwrap().unwrap().providers["gateway"].clone();
        assert_eq!(entry.max_tokens, Some(16_384));
        assert_eq!(
            entry.reasoning_format,
            Some(atman_runtime::providers::openai::OpenAiReasoningFormat::Official)
        );

        let before_duplicate = hub.read_config_toml().unwrap();
        assert!(
            runtime
                .block_on(execute_provider_mutation(&lifecycle, create))
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );
        assert_eq!(hub.read_config_toml().unwrap(), before_duplicate);

        let disable = atman_tui::ProviderMutation::UpsertConfig {
            name: "gateway".into(),
            kind: "openai-compat".into(),
            api_key: "test-key".into(),
            api_key_env: String::new(),
            base_url: "http://localhost/v1".into(),
            max_tokens: Some(16_384),
            api: None,
            max_tools: None,
            reasoning_format: "reasoning-effort".into(),
            enabled: false,
            create: false,
        };
        runtime
            .block_on(execute_provider_mutation(&lifecycle, disable))
            .unwrap();
        assert!(!lifecycle.provider_registry().contains("config:gateway"));
        assert_eq!(
            hub.model_config().unwrap().unwrap().providers["gateway"].max_tokens,
            Some(16_384)
        );
    }

    #[test]
    fn switch_smart_model_commits_a_concrete_target_before_success() {
        let _registry = atman_runtime::model_registry::MODEL_CONFIG_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let hub = atman_runtime::config_hub::ConfigHub::from_config_dir(dir.path());
        hub.upsert_provider(atman_runtime::config_hub::ProviderConfigUpdate {
            name: "gateway",
            kind: "openai-compat",
            api_key: Some("test-key"),
            api_key_env: None,
            base_url: Some("http://localhost/v1"),
            max_tokens: None,
            api: None,
            max_tools: None,
            reasoning_format: None,
            prompt_cache_key: None,
            enabled: true,
        })
        .unwrap();
        for (name, enabled) in [("old", true), ("new", true), ("disabled", false)] {
            hub.upsert_model(atman_runtime::model_registry::ModelConfigUpdate {
                old_name: None,
                name,
                model: name,
                provider: Some("gateway"),
                context_budget: 128_000,
                reasoning: atman_runtime::provider::ReasoningSelection::ProviderDefault,
                capabilities: None,
                image_detail: None,
                max_tokens: None,
                api: None,
                enabled,
            })
            .unwrap();
        }
        hub.add_alias("smart", "old").unwrap();
        hub.add_alias("cheap", "smart").unwrap();
        let session = Session::open_ephemeral();
        session.set_current_model("old");
        let providers =
            atman_runtime::provider::ProviderRegistry::with_models(hub.models().clone());

        let before = hub.read_config_toml().unwrap();
        assert!(switch_smart_model(&hub, &providers, &session, "new").is_err());
        assert_eq!(hub.read_config_toml().unwrap(), before);
        assert_eq!(session.last_model(), "old");

        providers.register(std::sync::Arc::new(
            atman_runtime::providers::mock::MockProvider::new("config:gateway"),
        ));
        assert_eq!(
            switch_smart_model(&hub, &providers, &session, "cheap").unwrap(),
            "old"
        );
        let config =
            atman_runtime::model_registry::parse_config(&hub.read_config_toml().unwrap()).unwrap();
        assert_eq!(config.aliases["smart"].model, "old");

        assert_eq!(
            switch_smart_model(&hub, &providers, &session, "new").unwrap(),
            "new"
        );
        assert_eq!(hub.models().resolve_alias("smart"), "new");
        assert_eq!(session.last_model(), "new");

        let before = hub.read_config_toml().unwrap();
        assert!(switch_smart_model(&hub, &providers, &session, "disabled").is_err());
        assert_eq!(hub.read_config_toml().unwrap(), before);
        assert_eq!(session.last_model(), "new");

        atman_runtime::model_registry::set_provider_config(Default::default());
    }

    #[test]
    fn flow_arguments_decode_from_declared_types() {
        let file = parse_file(
            r#"flow typed(count: int, ratio: float, ready: bool, label: string, file: path, items: [int], config: { enabled: bool }, payload: value, review: Review) {}"#,
        )
        .unwrap();
        let flow = &file.flows[0];
        let raw = [
            "count=7",
            "ratio=1.5",
            "ready=true",
            "label=007",
            "file=src/main.rs",
            "items=[1,2]",
            r#"config={"enabled":true}"#,
            r#"payload={"id":3}"#,
            "review=plain text",
        ]
        .map(String::from);

        let values = parse_args(&raw, flow).unwrap();
        assert!(matches!(&values[0].1, Value::Int(7)));
        assert!(matches!(&values[1].1, Value::Float(value) if *value == 1.5));
        assert!(matches!(&values[2].1, Value::Bool(true)));
        assert!(matches!(&values[3].1, Value::Str(value) if value == "007"));
        assert!(matches!(
            &values[4].1,
            Value::Host(atman_runtime::AtmanPayload::Path(path))
                if path == Path::new("src/main.rs")
        ));
        assert!(
            matches!(&values[5].1, Value::List(items) if matches!(&items[..], [Value::Int(1), Value::Int(2)]))
        );
        assert!(
            matches!(&values[6].1, Value::Struct(fields) if matches!(&fields[..], [(name, Value::Bool(true))] if name == "enabled"))
        );
        assert!(
            matches!(&values[7].1, Value::Struct(fields) if matches!(&fields[..], [(name, Value::Int(3))] if name == "id"))
        );
        assert!(matches!(&values[8].1, Value::Str(value) if value == "plain text"));
    }

    #[test]
    fn flow_argument_decoder_rejects_invalid_scalars_and_containers() {
        let file = parse_file(
            "flow typed(count: int, items: [int], config: { enabled: bool }, loose_items: list, loose_config: struct) {}",
        )
        .unwrap();
        let flow = &file.flows[0];

        let error = parse_args(&["count=many".into()], flow).unwrap_err();
        assert!(error.to_string().contains("flow argument `count`"));
        let error = parse_args(&["items=not-json".into()], flow).unwrap_err();
        assert!(error.to_string().contains("flow argument `items`"));
        let error = parse_args(&["items={}".into()], flow).unwrap_err();
        assert!(format!("{error:#}").contains("JSON array"));
        let error = parse_args(&["config=[]".into()], flow).unwrap_err();
        assert!(format!("{error:#}").contains("JSON object"));
        let error = parse_args(&["loose_items=plain".into()], flow).unwrap_err();
        assert!(format!("{error:#}").contains("JSON array"));
        let error = parse_args(&["loose_config=plain".into()], flow).unwrap_err();
        assert!(format!("{error:#}").contains("JSON object"));
    }

    #[test]
    fn open_flow_argument_types_preserve_plain_text() {
        let file =
            parse_file("flow typed(payload: value, anything: any, review: Review) {}").unwrap();
        let flow = &file.flows[0];
        let raw = ["payload=plain", "anything=also plain", "review=review text"].map(String::from);

        let values = parse_args(&raw, flow).unwrap();
        assert!(
            values
                .iter()
                .all(|(_, value)| matches!(value, Value::Str(_)))
        );
    }

    #[tokio::test]
    async fn slash_command_runs_a_flow_from_a_used_source() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let project = root.path().join("project");
        let commands = project.join(".atman/commands");
        let library = project.join(".atman/lib");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        std::fs::write(
            library.join("text.at"),
            "pub flow normalize(input: string) -> string { return input }\n",
        )
        .unwrap();
        std::fs::write(
            commands.join("review.at"),
            "use \"project:text.at\"::normalize\nflow review(input: string) -> string { return normalize(input).await }\n",
        )
        .unwrap();

        let (program, flow_name, args, _) = atman_runtime::user_input::resolve_slash_command(
            "/review hello",
            &config,
            Some(&project),
        )
        .unwrap();
        let result = Executor::new()
            .run_linked_with_invocation(
                &program,
                &flow_name,
                args,
                atman_runtime::RootInvocation::default(),
            )
            .await
            .unwrap();
        assert!(matches!(result, Value::Str(value) if value == "hello"));
    }

    #[test]
    fn mcp_call_cli_accepts_json_and_explicit_write_override() {
        let cli = Cli::try_parse_from([
            "atman",
            "mcp",
            "call",
            "jira",
            "search",
            r#"{"query":"open"}"#,
            "--allow-write",
        ])
        .unwrap();

        assert!(matches!(
            cli.cmd,
            Some(Cmd::Mcp {
                action: McpAction::Call {
                    name,
                    tool,
                    input,
                    allow_write: true,
                }
            }) if name == "jira" && tool == "search" && input == r#"{"query":"open"}"#
        ));
    }

    #[test]
    fn auto_snapshot_env_true_overrides_config_false() {
        assert!(select_auto_snapshot(Some(" yes "), Some(false)));
    }

    #[test]
    fn auto_snapshot_false_like_env_does_not_override_config_true() {
        assert!(select_auto_snapshot(Some("false"), Some(true)));
    }

    #[test]
    fn auto_snapshot_defaults_to_false_without_env_or_config() {
        assert!(!select_auto_snapshot(None, None));
    }
}

#[cfg(test)]
mod monitor_page_tests {
    use super::MONITOR_HTML;

    /// Row-building and rendering checks run in node against a stub DOM; skipped when node is absent.
    const HARNESS: &str = r####"// Runs the monitor page script against stub DOM and sample events. argv[2] = script path.
const fs = require('fs'), vm = require('vm'), assert = require('assert');
const script = fs.readFileSync(process.argv[2], 'utf8');
const els = {};
// Like a browser, writing innerHTML resets the scroll offset.
const el = id => els[id] || (els[id] = { id, _h: '', get innerHTML() { return this._h; }, set innerHTML(v) { this._h = v; this.scrollTop = 0; }, style: {}, dataset: {}, scrollTop: 0, scrollHeight: 0, clientHeight: 0, addEventListener() {}, focus() {}, value: '' });
const docL = {};
let raf = [];
const ctx = {
  console, setTimeout, clearTimeout, setInterval: () => 0, URLSearchParams,
  location: { search: process.env.MONITOR_QUERY || '' },
  document: { getElementById: el, activeElement: null, addEventListener(n, f) { (docL[n] = docL[n] || []).push(f); }, querySelector: () => null, querySelectorAll: () => [] },
  matchMedia: q => ({ matches: q.includes('max-width') ? process.env.MONITOR_NARROW === '1' : false, addEventListener() {} }),
  requestAnimationFrame: f => { raf.push(f); return 1; },
  CSS: { escape: s => s },
  EventSource: class { constructor(u) { this.url = u; this.readyState = 0; ctx.__es = this; } addEventListener(n, f) { (this.l = this.l || {})[n] = f; } close() { this.readyState = 2; } },
  fetch: async () => ({ ok: true, json: async () => [] }),
};
ctx.EventSource.CLOSED = 2;
ctx.window = ctx; ctx.globalThis = ctx;
vm.createContext(ctx);
vm.runInContext(script + '\n;globalThis.__t={ST,ingest,paint,newModel,prepare,usageOf,rowsFor,loadEvents,connect,LAST,esc};', ctx);
const T = ctx.__t;
const U = n => '00000000-0000-4000-8000-' + n.toString(16).padStart(12, '0');
const S = U(1), F = U(2), J = U(3);
const lease = n => ({ flow: { session_id: S, instance_id: F }, turn: U(100 + n), run: U(200 + n), epoch: n });
let Q = 0, E = 0;
const batch = (...facts) => ({ receipt: { journal_id: J, sequence: ++Q, digest: 'ab' }, facts });
const msg = (n, role, parts) => ({ role, parts, turn_id: U(100 + n) });
const exe = (n, ts, event) => ({ type: 'execution_events', data: [{ scope: { kind: 'invocation', owner: lease(n) }, sequence: ++E, timestamp: '2026-12-04T' + ts + 'Z', event }] });
const pub = (n, role, parts) => ({ type: 'message_published', data: { id: U(900 + Q), lease: lease(n), run: U(200 + n), context_run: null, message: msg(n, role, parts) } });
const text = t => ({ type: 'text', text: t });
const use = (id, name, input, intent) => ({ type: 'tool_use', id, name, input, intent });
const res = (id, content, e) => ({ type: 'tool_result', tool_use_id: id, content, ...(e && { is_error: true }) });
const usage = (i, c, o, w) => ({ input: i, cached_input: c, output: o, cache_write: w, reasoning_tokens: 0 });
const llm = (n, ts, o) => exe(n, ts, Object.assign({ type: 'llm_call', model: 'vendor/reasoning-model', provider: 'p', usage: usage(0, 0, 0, 0), wallclock_ms: 0, ttft_ms: null, status: { kind: 'ok' } }, o));
const node = (n, ts, id, name, args) => exe(n, ts, { type: 'tool_node', run_id: U(200 + n), parent_node_id: 'x', tool_use_id: id, tool_name: name, args_preview: args });
const PUSH = JSON.stringify({ ok: false, output: 'rejected: non-fast-forward' });
const B = [
  batch({ type: 'transition', data: { type: 'turn_started', data: { turn: U(101), run: U(201) } } }),
  batch({ type: 'input_committed', data: { lease: lease(1), message_ids: [], content: { target: 'invocation_input', command: null, arguments: {}, invocation: {}, messages: [msg(1, 'user', [text('<img src=x onerror=alert(1)> push it')])] } } }),
  batch(llm(1, '14:02:15.210', { usage: usage(2310, 18400, 412, 0), wallclock_ms: 5120 })),
  batch(pub(1, 'assistant', [text('reading'), use('c2', 'fs.read', { path: 'a.rs' }, 'Read test')])),
  batch(node(1, '14:02:15.400', 'c2', 'fs.read', '{"path":"a.rs"}')),
  batch(pub(1, 'tool', [res('c2', 'No such file', 1)])),
  batch(llm(1, '14:02:21.500', { status: { kind: 'errored', message: 'upstream 529' }, wallclock_ms: 2300 })),
  batch(node(1, '14:02:35.900', 'c3', 'git.push', '{}')),
  batch(pub(1, 'tool', [res('c3', PUSH)])),
  batch({ type: 'turn_completed', data: { lease: lease(1), finished_at: '2026-12-04T14:02:43Z', outcome: 'completed', result: { kind: 'returned', value: {} } } }),
  batch({ type: 'transition', data: { type: 'turn_started', data: { turn: U(102), run: U(202) } } }),
  batch(exe(2, '14:05:22.100', { type: 'tool_pending_approval', run_id: U(202), tool_use_id: 'c9', tool_name: 'bash.spawn', args_preview: '{"cmd":"x"}', level: 'exec', preview: 'cargo build' })),
  batch({ type: 'goal_updated', data: { whatever: 1 } }),
];
const m = T.newModel();
for (const b of B) assert(T.ingest(m, b));
assert(!T.ingest(m, B[0]), 'duplicate receipt is dropped');
T.prepare(m);
const tools = m.rows.filter(r => r.kind === 'tool');
assert.strictEqual(tools.length, 3, 'call and result merge into one row each');
assert.strictEqual(tools.map(r => r.st).join(), 'error,soft,waiting');
assert.strictEqual(tools[1].soft, 'ok:false');
assert.strictEqual(m.turns.length, 2);
assert.strictEqual(m.rows.filter(r => r.kind === 'end').length, 1);
assert.strictEqual(T.rowsFor(m, 'prob').length, 4, 'error tool, soft tool, bad llm, waiting');
assert.strictEqual(T.rowsFor(m, 'other').length, 1);
const u = T.usageOf(m);
assert.strictEqual(u.calls, 2); assert.strictEqual(u.bad, 1); assert.strictEqual(u.prompt, 20710); assert.strictEqual(u.out, 412);
// legacy and file-mode shapes
const lm = T.newModel();
T.ingest(lm, { type: 'flow_start', run_id: 'r1', flow_name: 'demo', ts: '2026-07-03T00:00:00Z', seq: 1 });
T.ingest(lm, { type: 'error', message: 'boom' });
T.ingest(lm, { flow: F, cursor: { journal_id: J, sequence: 7, digest: 'x' }, update: { type: 'turn_completed', data: { lease: lease(3), finished_at: '2026-12-04T14:02:43Z', outcome: { interrupted: 'cancelled' }, result: { kind: 'unobserved', value: 'completed' } } } });
assert.strictEqual(lm.rows.length, 3);
assert.strictEqual(lm.rows[2].bad, true); assert.strictEqual(lm.rows[2].how, 'cancelled');
// paint: wide
T.ST.m = m; T.ST.sid = S; T.ST.sessions = [{ id: S, title: 'My <b>title</b>', event_count: 13, first_ts: null, instance_id: F }]; T.ST.loadedSessions = true;
T.ST.ctx = { used: 28200, budget: 32768 }; T.ST.bd = true; T.ST.conn = { k: 'live' };
T.paint();
let html = els.tl.innerHTML;
assert(!/<img/.test(html + els.rail.innerHTML + els.top.innerHTML), 'untrusted text is escaped');
assert(html.includes('&lt;img'));
assert(html.includes('class="b so">failed') && html.includes('data-r='));
assert(els.sum.innerHTML.includes('role="meter"') && els.sum.innerHTML.includes('86%') && els.sum.innerHTML.includes('class="g w"'));
assert(els.sum.innerHTML.includes('Breakdown'));
assert(els.fl.innerHTML.includes('Problems 4'));
assert(els.rail.innerHTML.includes('My &lt;b&gt;title'));
// detail (wide) via selection
T.ST.sel = tools[1].id; T.paint();
if (process.env.MONITOR_NARROW === '1') assert(els.tl.innerHTML.includes('class="dtl"') && els.tl.innerHTML.includes('client heuristic') && els.det.innerHTML === '');
else assert(els.det.innerHTML.includes('client heuristic') && els.det.style.display === '');
// no ctx
T.ST.ctx = null; T.paint(); assert(els.sum.innerHTML.includes('Context n/a'));
// connection states
T.ST.conn = { k: 'retry', n: 3 }; T.paint(); assert(els.bn.innerHTML.includes('Connection lost') && els.top.innerHTML.includes('reconnecting'));
T.ST.conn = { k: 'closed' }; T.paint(); assert(els.bn.innerHTML.includes('data-re') && els.top.innerHTML.includes('closed'));
// empty states
T.ST.m = T.newModel(); T.ST.conn = { k: 'live' }; T.ST.sel = null; T.paint(); assert(els.tl.innerHTML.includes('No events yet') || els.tl.innerHTML.includes('Empty'));
// file-tail mode: every update of one commit carries the same cursor and none may be dropped
const fm = T.newModel(), CUR = { journal_id: J, sequence: 9, digest: 'x' };
const fl = u => ({ flow: F, cursor: CUR, update: u });
assert(T.ingest(fm, fl({ type: 'input_committed', data: { lease: lease(1), message_ids: [], content: { target: 'invocation_input', messages: [msg(1, 'user', [text('hi')])] } } })));
assert(T.ingest(fm, fl(pub(1, 'assistant', [text('hello')]))));
assert(T.ingest(fm, fl({ type: 'turn_completed', data: { lease: lease(1), finished_at: '2026-12-04T14:02:43Z', outcome: 'completed', result: { kind: 'returned', value: {} } } })));
assert.strictEqual(fm.rows.map(r => r.kind).join(), 'user,asst,end', 'three updates sharing one cursor all show');
assert.strictEqual(fm.last, 9);
// an SSE batch replayed after a reconnect is still dropped
const sm = T.newModel(), sb = batch(pub(1, 'assistant', [text('once')]));
assert(T.ingest(sm, sb)); assert(!T.ingest(sm, sb)); assert.strictEqual(sm.rows.length, 1);
// tool_node without call_intent keeps the intent from tool_use; a real one replaces it
const im = T.newModel();
T.ingest(im, batch(pub(1, 'assistant', [use('i1', 'fs.read', {}, 'Read it')])));
T.ingest(im, batch(node(1, '14:00:00.000', 'i1', 'fs.read', '{}')));
assert.strictEqual(im.tools.get('i1').intent, 'Read it');
T.ingest(im, batch(exe(1, '14:00:01.000', { type: 'tool_node', run_id: U(201), parent_node_id: 'x', tool_use_id: 'i1', tool_name: 'fs.read', args_preview: '{}', call_intent: 'Read again' })));
assert.strictEqual(im.tools.get('i1').intent, 'Read again');
// a call without a result is running while its turn is open and "no result" once the turn has ended
const nm = T.newModel();
T.ingest(nm, batch({ type: 'transition', data: { type: 'turn_started', data: { turn: U(101), run: U(201) } } }));
T.ingest(nm, batch(pub(1, 'assistant', [use('n1', 'bash.run', {}), use('n2', 'fs.read', {})])));
T.ingest(nm, batch(pub(1, 'tool', [res('n2', 'fine')])));
T.ingest(nm, batch({ type: 'transition', data: { type: 'turn_started', data: { turn: U(102), run: U(202) } } }));
T.ingest(nm, batch(pub(2, 'assistant', [use('n3', 'fs.read', {})])));
T.prepare(nm);
assert.strictEqual([...nm.tools.values()].map(r => r.st).join(), 'running,ok,running', 'open turns stay running');
T.ingest(nm, batch({ type: 'turn_completed', data: { lease: lease(1), finished_at: '2026-12-04T14:02:43Z', outcome: { interrupted: 'cancelled' }, result: { kind: 'unobserved', value: 'cancelled' } } }));
T.prepare(nm);
assert.strictEqual([...nm.tools.values()].map(r => r.st).join(), 'noresult,ok,running');
T.ST.m = nm; T.ST.f = 'all'; T.ST.sel = null; T.paint();
assert(els.tl.innerHTML.includes('class="b wn">no result'), 'no result badge');
assert(els.fl.innerHTML.includes('Problems 2'), 'no result and the cancelled turn count as problems');
// flow-internal nodes (tool_node without a tool_use) and calls still waiting for approval, in an ended turn
const wm = T.newModel();
T.ingest(wm, batch({ type: 'transition', data: { type: 'turn_started', data: { turn: U(101), run: U(201) } } }));
T.ingest(wm, batch(node(1, '14:00:00.000', 'int1', 'final.answer', '{}')));
T.ingest(wm, batch(pub(1, 'assistant', [use('w1', 'bash.run', {})])));
T.ingest(wm, batch(exe(1, '14:00:01.000', { type: 'tool_pending_approval', run_id: U(201), tool_use_id: 'w1', tool_name: 'bash.run', args_preview: '{}', level: 'ask', preview: 'p' })));
T.prepare(wm);
assert.strictEqual(wm.tools.get('w1').st, 'waiting', 'open turn keeps waiting');
T.ingest(wm, batch({ type: 'turn_completed', data: { lease: lease(1), finished_at: '2026-12-04T14:02:43Z', outcome: 'completed', result: { kind: 'returned', value: {} } } }));
T.prepare(wm);
assert.strictEqual(wm.tools.get('int1').st, 'running', 'internal node is not no result');
assert.strictEqual(wm.tools.get('w1').st, 'noresult', 'approval never answered in an ended turn');
T.ST.m = wm; T.ST.f = 'all'; T.ST.sel = null; T.paint();
assert(els.fl.innerHTML.includes('Problems 1'), 'only the call that came from a tool_use is a problem');
// the rail keeps its scroll offset when its html changes
T.ST.m = m; T.ST.f = 'all'; T.paint();
els.rail.scrollTop = 40;
T.ST.sessions = [{ id: S, title: 'Renamed', event_count: 99, first_ts: null, instance_id: F }];
T.paint();
assert.strictEqual(els.rail.scrollTop, 40, 'rail scroll survives a re-render');
// hostile text in every string field never reaches the page as markup
const H = '"\'><img src=x onerror=alert(1)>';
const hm = T.newModel();
T.ingest(hm, batch({ type: 'transition', data: { type: 'turn_started', data: { turn: U(101), run: U(201) } } }));
T.ingest(hm, batch({ type: 'input_committed', data: { lease: lease(1), message_ids: [], content: { target: 'invocation_input', messages: [msg(1, 'user', [text(H)])] } } }));
T.ingest(hm, batch(pub(1, 'assistant', [text(H), use(H, H, { a: H }, H), use('h2', 'git.push', {}), use('h3', H, {}), use('h4', H, {})])));
T.ingest(hm, batch(node(1, '14:00:00.000', H, H, H)));
T.ingest(hm, batch(pub(1, 'tool', [res(H, H, 1), res('h2', JSON.stringify({ ok: false, output: H }))])));
T.ingest(hm, batch(exe(1, '14:00:01.000', { type: 'tool_pending_approval', run_id: U(201), tool_use_id: 'h3', tool_name: H, args_preview: H, level: H, preview: H })));
T.ingest(hm, batch(exe(1, '14:00:02.000', { type: 'tool_approved', run_id: U(201), tool_use_id: 'h3', decided_by: H })));
T.ingest(hm, batch(exe(1, '14:00:03.000', { type: 'tool_denied', run_id: U(201), tool_use_id: 'h4', reason: H })));
T.ingest(hm, batch(llm(1, '14:00:04.000', { model: H, status: { kind: 'errored', message: H } })));
T.ingest(hm, batch({ type: H, data: { type: H, x: H } }));
T.ingest(hm, { type: H, ts: H, seq: 1 });
T.ingest(hm, { type: 'error', message: H });
T.ingest(hm, batch({ type: 'turn_completed', data: { lease: lease(1), finished_at: H, outcome: { interrupted: H }, result: { kind: 'failed', value: H } } }));
T.ST.m = hm; T.ST.sid = H; T.ST.instance = F;
T.ST.sessions = [{ id: H, title: H, event_count: H, first_ts: H, instance_id: F, error: H }];
T.ST.ctx = { used: 1, budget: 2 }; T.ST.bd = true;
let swept = 0;
for (const conn of [{ k: 'live' }, { k: 'retry', n: 2 }, { k: 'closed' }, { k: 'closed', msg: H }]) {
  T.ST.conn = conn;
  for (const f of ['all', 'tool', 'llm', 'other', 'prob']) {
    T.ST.f = f;
    for (const sel of [null, ...hm.rows.map(r => r.id)]) {
      T.ST.sel = sel; T.paint();
      const out = Object.values(els).map(e => e.innerHTML).join('\n');
      assert(!/<img/.test(out), `raw tag: conn=${conn.k} f=${f} sel=${sel}`);
      assert(!out.includes(H), `unescaped text: conn=${conn.k} f=${f} sel=${sel}`);
      swept++;
    }
  }
}
assert(swept > 100);
T.ST.f = 'all'; T.ST.sel = null; T.ST.conn = { k: 'live' }; T.paint();
assert(els.tl.innerHTML.includes('&lt;img'), 'hostile text is shown as text');
// connection banner wording
T.ST.m = T.newModel(); T.ST.sid = S; T.ST.sessions = []; T.ST.loadedSessions = true;
T.ST.conn = { k: 'closed' }; T.paint();
assert(els.bn.innerHTML.includes('The server closed the stream') && els.bn.innerHTML.includes('The browser gave up and will not retry') && els.bn.innerHTML.includes('[ Reconnect ]'));
assert(!els.bn.innerHTML.includes('Connection lost') && els.top.innerHTML.includes('closed'));
T.ST.conn = { k: 'closed', msg: 'Cannot open session: nope' }; T.paint();
assert(els.bn.innerHTML.includes('Cannot open session: nope') && !els.bn.innerHTML.includes('The browser gave up'));
T.ST.conn = { k: 'retry', n: 2 }; T.paint();
assert(els.bn.innerHTML.includes('Connection lost') && !els.bn.innerHTML.includes('data-re'));
T.ST.conn = { k: 'live' }; T.paint(); assert.strictEqual(els.bn.innerHTML, '');
// Escape closes the detail pane and nothing else does
assert(docL.keydown && docL.keydown.length, 'keydown handler registered');
const key = k => { let pd = false; for (const f of docL.keydown) f({ key: k, preventDefault() { pd = true; } }); return pd; };
T.ST.m = m; T.ST.sel = 0;
assert.strictEqual(key('a'), false); assert.strictEqual(T.ST.sel, 0);
assert.strictEqual(key('Escape'), true); assert.strictEqual(T.ST.sel, null);
assert.strictEqual(key('Escape'), false, 'Escape with no detail open is left to the browser');
console.log('harness ok');
"####;

    fn script() -> &'static str {
        let start = MONITOR_HTML.find("<script>").unwrap() + "<script>".len();
        let end = MONITOR_HTML.rfind("</script>").unwrap();
        &MONITOR_HTML[start..end]
    }

    #[test]
    fn monitor_page_has_key_hooks() {
        for hook in [
            "prefers-color-scheme:light",
            "prefers-reduced-motion",
            "role=\"meter\"",
            "aria-expanded",
            "flow.overview_resources",
            "EventSource.CLOSED",
            "data-re",
            "/api/sessions",
            "'Authorization':'Bearer '",
            "Heuristic (client side)",
        ] {
            assert!(MONITOR_HTML.contains(hook), "missing hook: {hook}");
        }
        assert!(
            !MONITOR_HTML
                .replace("border-radius:0", "")
                .contains("border-radius")
        );
        assert!(
            !MONITOR_HTML
                .replace("box-shadow:none", "")
                .contains("box-shadow")
        );
    }

    #[test]
    fn monitor_page_script_parses_and_builds_rows() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("page.js");
        let harness = dir.path().join("harness.js");
        std::fs::write(&page, script()).unwrap();
        std::fs::write(&harness, HARNESS).unwrap();
        let Ok(check) = std::process::Command::new("node")
            .arg("--check")
            .arg(&page)
            .output()
        else {
            eprintln!("node not found, skipping monitor script checks");
            return;
        };
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        for narrow in ["0", "1"] {
            let run = std::process::Command::new("node")
                .arg(&harness)
                .arg(&page)
                .env("MONITOR_QUERY", "?daemon=http://127.0.0.1:1&token=t")
                .env("MONITOR_NARROW", narrow)
                .output()
                .unwrap();
            assert!(
                run.status.success(),
                "narrow={narrow}: {}",
                String::from_utf8_lossy(&run.stderr)
            );
        }
    }
}
