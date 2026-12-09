//! Managed SSH port-forwarding tunnels for `ssh://` remote Hosts.
//!
//! Delegates transport and authentication to the system `ssh` client so existing
//! `~/.ssh/config` aliases, `ProxyJump`, `IdentityFile`, and `ssh-agent` keys work
//! automatically without storing passwords or private keys in Atman.

use std::{
    collections::HashMap,
    net::{Ipv6Addr, TcpListener},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use tokio::{
    io::AsyncReadExt,
    net::TcpStream,
    process::{Child, Command},
    sync::Mutex as AsyncMutex,
};

pub const DEFAULT_REMOTE_DAEMON_PORT: u16 = 65099;
const MAX_STDERR_BYTES: usize = 4096;
const TUNNEL_READY_TIMEOUT: Duration = Duration::from_secs(12);
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(20);

/// Parsed `ssh://[user@]host[:ssh_port][/remote_daemon_port]` endpoint.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SshEndpoint {
    pub user: Option<String>,
    pub host: String,
    pub ssh_port: Option<u16>,
    pub remote_port: Option<u16>,
}

impl SshEndpoint {
    /// Returns true if `raw` uses the `ssh://` scheme.
    pub fn is_ssh_url(raw: &str) -> bool {
        raw.trim().starts_with("ssh://")
    }

    /// Strictly parses and validates an `ssh://` Host endpoint.
    ///
    /// Preserves host casing so case-sensitive `~/.ssh/config` aliases match reliably,
    /// and rejects option-injection characters, embedded passwords, queries, and fragments.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("ssh://")
            .context("SSH endpoint must start with ssh://")?;
        ensure!(
            !rest.is_empty(),
            "SSH endpoint is missing a host (expected ssh://[user@]host[:port])"
        );
        ensure!(
            !rest.contains('?') && !rest.contains('#'),
            "SSH endpoint cannot contain a query or fragment"
        );
        ensure!(
            !rest
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
            "SSH endpoint cannot contain whitespace or control characters"
        );

        let (authority, remote_port) = match rest.split_once('/') {
            None => (rest, None),
            Some((auth, path)) => {
                let path = path.trim_end_matches('/');
                if path.is_empty() {
                    (auth, None)
                } else {
                    ensure!(
                        !path.contains('/') && path.bytes().all(|b| b.is_ascii_digit()),
                        "SSH endpoint path may only be an optional remote daemon port (e.g. ssh://host/65099)"
                    );
                    let port: u16 = path
                        .parse()
                        .context("SSH endpoint remote daemon port is invalid")?;
                    ensure!(
                        port != 0,
                        "SSH endpoint remote daemon port must be non-zero"
                    );
                    (auth, Some(port))
                }
            }
        };

        ensure!(!authority.is_empty(), "SSH endpoint is missing a host");

        let (user, host_port) = match authority.split_once('@') {
            None => (None, authority),
            Some((user, hp)) => {
                ensure!(
                    !hp.contains('@'),
                    "SSH endpoint contains multiple '@' separators"
                );
                ensure!(
                    !user.contains(':'),
                    "SSH endpoint cannot contain an embedded password"
                );
                ensure!(
                    !user.is_empty()
                        && !user.starts_with('-')
                        && user
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
                    "SSH endpoint has an invalid username"
                );
                (Some(user.to_owned()), hp)
            }
        };

        let (host, ssh_port) = if let Some(bracketed) = host_port.strip_prefix('[') {
            let (addr, after) = bracketed
                .split_once(']')
                .context("SSH endpoint has an unclosed IPv6 bracket")?;
            addr.parse::<Ipv6Addr>()
                .context("SSH endpoint has an invalid IPv6 address")?;
            let port = if after.is_empty() {
                None
            } else if let Some(port_str) = after.strip_prefix(':') {
                let port: u16 = port_str.parse().context("SSH endpoint port is invalid")?;
                ensure!(port != 0, "SSH endpoint port must be non-zero");
                Some(port)
            } else {
                bail!("SSH endpoint has unexpected characters after IPv6 address");
            };
            (addr.to_owned(), port)
        } else {
            match host_port.split_once(':') {
                None => (host_port.to_owned(), None),
                Some((h, port_str)) => {
                    ensure!(
                        !port_str.contains(':'),
                        "IPv6 SSH endpoints must be enclosed in brackets (e.g. ssh://[::1])"
                    );
                    let port: u16 = port_str.parse().context("SSH endpoint port is invalid")?;
                    ensure!(port != 0, "SSH endpoint port must be non-zero");
                    (h.to_owned(), Some(port))
                }
            }
        };

        ensure!(
            !host.is_empty()
                && host.len() <= 253
                && !host.starts_with('-')
                && host.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':')
                }),
            "SSH endpoint has an invalid hostname or alias"
        );

        Ok(Self {
            user,
            host,
            ssh_port,
            remote_port,
        })
    }

    /// Formats the OpenSSH destination argument (`user@host` or `host`).
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

/// Complete specification identifying one managed SSH tunnel.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SshTunnelSpec {
    pub endpoint: SshEndpoint,
    pub remote_port: u16,
    pub auto_start: bool,
    pub remote_atman: Option<String>,
}

impl SshTunnelSpec {
    pub fn new(
        endpoint: SshEndpoint,
        remote_port_override: Option<u16>,
        auto_start: Option<bool>,
        remote_atman: Option<String>,
    ) -> Result<Self> {
        let remote_port = remote_port_override
            .or(endpoint.remote_port)
            .unwrap_or(DEFAULT_REMOTE_DAEMON_PORT);
        ensure!(remote_port != 0, "remote_port must be non-zero");
        if let Some(bin) = &remote_atman {
            ensure!(
                !bin.is_empty() && !bin.bytes().any(|b| b.is_ascii_control()),
                "remote_atman path cannot be empty or contain control characters"
            );
        }
        Ok(Self {
            endpoint,
            remote_port,
            auto_start: auto_start.unwrap_or(true),
            remote_atman,
        })
    }
}

/// Active loopback endpoint and optional auto-fetched operator token for an SSH Host.
#[derive(Clone, Debug)]
pub struct ResolvedSshTunnel {
    pub local_port: u16,
    pub local_url: reqwest::Url,
    pub token: Option<String>,
}

struct ActiveTunnel {
    local_port: u16,
    token: Option<String>,
    child: Child,
}

impl ActiveTunnel {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn terminate(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl Drop for ActiveTunnel {
    fn drop(&mut self) {
        self.terminate();
    }
}

type Slot = Arc<AsyncMutex<Option<ActiveTunnel>>>;

/// Manages deduplicated, auto-reconnecting SSH port-forwarding processes.
pub struct SshTunnelManager {
    ssh_binary: String,
    slots: StdMutex<HashMap<SshTunnelSpec, Slot>>,
}

static GLOBAL_SSH_TUNNELS: OnceLock<SshTunnelManager> = OnceLock::new();

/// Process-wide SSH tunnel manager shared across TUI/CLI or local daemon requests.
pub fn global_ssh_tunnels() -> &'static SshTunnelManager {
    GLOBAL_SSH_TUNNELS.get_or_init(|| SshTunnelManager::new("ssh"))
}

impl SshTunnelManager {
    pub fn new(ssh_binary: impl Into<String>) -> Self {
        Self {
            ssh_binary: ssh_binary.into(),
            slots: StdMutex::new(HashMap::new()),
        }
    }

    fn slot_for(&self, spec: &SshTunnelSpec) -> Slot {
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(spec.clone())
            .or_insert_with(|| Arc::new(AsyncMutex::new(None)))
            .clone()
    }

    /// Ensures a live SSH tunnel exists for `spec`, optionally bootstrapping the remote daemon
    /// and fetching its operator bearer token into memory.
    pub async fn ensure(
        &self,
        spec: &SshTunnelSpec,
        need_token: bool,
    ) -> Result<ResolvedSshTunnel> {
        let slot = self.slot_for(spec);
        let mut guard = slot.lock().await;

        if let Some(active) = guard.as_mut() {
            if active.is_alive() && (!need_token || active.token.is_some()) {
                let local_url =
                    reqwest::Url::parse(&format!("http://127.0.0.1:{}/", active.local_port))?;
                return Ok(ResolvedSshTunnel {
                    local_port: active.local_port,
                    local_url,
                    token: active.token.clone(),
                });
            }
            active.terminate();
            *guard = None;
        }

        let fetched_token = if need_token || spec.auto_start {
            self.bootstrap_remote(spec, need_token).await?
        } else {
            None
        };

        let (local_port, child) = self.spawn_ready_tunnel(spec).await?;
        let local_url = reqwest::Url::parse(&format!("http://127.0.0.1:{local_port}/"))?;
        let resolved = ResolvedSshTunnel {
            local_port,
            local_url,
            token: fetched_token.clone(),
        };
        *guard = Some(ActiveTunnel {
            local_port,
            token: fetched_token,
            child,
        });
        Ok(resolved)
    }

    /// Terminates and clears the active tunnel for `spec` so the next `ensure()` rebuilds it.
    pub fn invalidate(&self, spec: &SshTunnelSpec) {
        let slot = {
            let mut guard = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(spec)
        };
        if let Some(slot) = slot
            && let Ok(mut active) = slot.try_lock()
            && let Some(mut tunnel) = active.take()
        {
            tunnel.terminate();
        }
    }

    /// Terminates all active SSH tunnel child processes (call during graceful shutdown).
    pub fn shutdown_all(&self) {
        let slots: Vec<Slot> = {
            let mut guard = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, slot)| slot).collect()
        };
        for slot in slots {
            if let Ok(mut active) = slot.try_lock()
                && let Some(mut tunnel) = active.take()
            {
                tunnel.terminate();
            }
        }
    }

    async fn bootstrap_remote(
        &self,
        spec: &SshTunnelSpec,
        need_token: bool,
    ) -> Result<Option<String>> {
        let script =
            remote_bootstrap_script(spec.remote_atman.as_deref(), spec.auto_start, need_token);
        let dest = spec.endpoint.destination();
        let mut command = Command::new(&self.ssh_binary);
        command
            .arg("-T")
            .args(["-o", "BatchMode=yes"])
            .args(["-o", "ConnectTimeout=10"])
            .args(["-o", "StrictHostKeyChecking=accept-new"]);
        if let Some(port) = spec.endpoint.ssh_port {
            command.args(["-p", &port.to_string()]);
        }
        command
            .arg("--")
            .arg(&dest)
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child =
            crate::platform::with_process_creation(|| command.spawn()).with_context(|| {
                format!("Failed to spawn '{}' for SSH Host {dest}", self.ssh_binary)
            })?;

        let output = tokio::time::timeout(BOOTSTRAP_TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| anyhow::anyhow!("Timed out running SSH bootstrap on {dest}"))?
            .with_context(|| format!("SSH bootstrap failed on {dest}"))?;

        if !output.status.success() {
            let stderr = sanitize_stderr(&output.stderr);
            if stderr.is_empty() {
                bail!("SSH command on {dest} failed ({})", output.status);
            } else {
                bail!("SSH command on {dest} failed: {stderr}");
            }
        }

        if !need_token {
            return Ok(None);
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let token = stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned();
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "Remote Host {dest} did not return a valid operator token from `atman daemon token`"
        );
        Ok(Some(token))
    }

    async fn spawn_ready_tunnel(&self, spec: &SshTunnelSpec) -> Result<(u16, Child)> {
        let mut last_err = None;
        for attempt in 0..2 {
            let local_port = reserve_ephemeral_port()?;
            match self.spawn_tunnel_once(spec, local_port).await {
                Ok(child) => return Ok((local_port, child)),
                Err(error) => {
                    let text = format!("{error:#}");
                    let port_race = text.contains("Address already in use")
                        || text.contains("Could not request local forwarding");
                    last_err = Some(error);
                    if !port_race || attempt == 1 {
                        break;
                    }
                }
            }
        }
        Err(last_err.expect("at least one attempt ran"))
    }

    async fn spawn_tunnel_once(&self, spec: &SshTunnelSpec, local_port: u16) -> Result<Child> {
        let dest = spec.endpoint.destination();
        let forward = format!("127.0.0.1:{local_port}:127.0.0.1:{}", spec.remote_port);
        let mut command = Command::new(&self.ssh_binary);
        command
            .arg("-N")
            .arg("-T")
            .args(["-L", &forward])
            .args(["-o", "ExitOnForwardFailure=yes"])
            .args(["-o", "ServerAliveInterval=15"])
            .args(["-o", "ServerAliveCountMax=3"])
            .args(["-o", "ConnectTimeout=10"])
            .args(["-o", "BatchMode=yes"])
            .args(["-o", "StrictHostKeyChecking=accept-new"])
            .args(["-o", "ControlMaster=no"])
            .args(["-o", "ControlPath=none"]);
        if let Some(port) = spec.endpoint.ssh_port {
            command.args(["-p", &port.to_string()]);
        }
        command
            .arg("--")
            .arg(&dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child =
            crate::platform::with_process_creation(|| command.spawn()).with_context(|| {
                format!(
                    "Failed to spawn '{}' for SSH tunnel to {dest}",
                    self.ssh_binary
                )
            })?;

        let stderr_buf = Arc::new(StdMutex::new(Vec::<u8>::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let sink = stderr_buf.clone();
            tokio::spawn(async move {
                let mut chunk = [0u8; 512];
                loop {
                    match stderr.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut guard = sink
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let remaining = MAX_STDERR_BYTES.saturating_sub(guard.len());
                            if remaining > 0 {
                                guard.extend_from_slice(&chunk[..n.min(remaining)]);
                            }
                        }
                    }
                }
            });
        }

        let deadline = Instant::now() + TUNNEL_READY_TIMEOUT;
        loop {
            if let Some(status) = child.try_wait()? {
                // Give the stderr drainer a moment to flush final lines.
                tokio::time::sleep(Duration::from_millis(25)).await;
                let stderr = sanitize_stderr(
                    &stderr_buf
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                if stderr.is_empty() {
                    bail!("SSH tunnel to {dest} exited ({status})");
                } else {
                    bail!("SSH tunnel to {dest} failed: {stderr}");
                }
            }
            if TcpStream::connect(("127.0.0.1", local_port)).await.is_ok() {
                if child.try_wait()?.is_none() {
                    return Ok(child);
                }
                continue;
            }
            if Instant::now() >= deadline {
                let _ = child.start_kill();
                let stderr = sanitize_stderr(
                    &stderr_buf
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                if stderr.is_empty() {
                    bail!("Timed out waiting for SSH tunnel to {dest} on 127.0.0.1:{local_port}");
                } else {
                    bail!("Timed out waiting for SSH tunnel to {dest}: {stderr}");
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn reserve_ephemeral_port() -> Result<u16> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).context("Bind ephemeral local port for SSH tunnel")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

fn posix_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn remote_bootstrap_script(
    remote_atman: Option<&str>,
    auto_start: bool,
    need_token: bool,
) -> String {
    // Keep inner script free of single quotes and invoke via `sh -c '...'` so it works
    // identically even when the remote login shell is fish, csh, or tcsh.
    let locate = match remote_atman {
        Some(_) => "ATMAN=\"$1\"".to_owned(),
        None => concat!(
            "ATMAN=$(command -v atman 2>/dev/null || true); ",
            "for p in \"$HOME/.local/bin/atman\" \"$HOME/.cargo/bin/atman\" \"/usr/local/bin/atman\" \"/opt/homebrew/bin/atman\"; do ",
            "if [ -z \"$ATMAN\" ] && [ -x \"$p\" ]; then ATMAN=\"$p\"; fi; ",
            "done; ",
            "if [ -z \"$ATMAN\" ]; then echo \"atman binary not found on remote host (set remote_atman in hosts.toml)\" >&2; exit 127; fi"
        )
        .to_owned(),
    };
    let mut parts = vec![locate];
    if auto_start {
        parts.push(
            "if ! \"$ATMAN\" daemon status >/dev/null 2>&1; then \"$ATMAN\" daemon start >&2; fi"
                .to_owned(),
        );
    }
    if need_token {
        parts.push("\"$ATMAN\" daemon token".to_owned());
    }
    let inner = parts.join("; ");
    match remote_atman {
        Some(path) => format!("sh -c {} _ {}", posix_quote(&inner), posix_quote(path)),
        None => format!("sh -c {}", posix_quote(&inner)),
    }
}

fn sanitize_stderr(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(400).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_endpoint_parse_handles_aliases_ports_ipv6_and_rejects_injection() {
        let alias = SshEndpoint::parse("ssh://MyGpuBox").unwrap();
        assert_eq!(alias.host, "MyGpuBox");
        assert_eq!(alias.user, None);
        assert_eq!(alias.ssh_port, None);
        assert_eq!(alias.remote_port, None);
        assert_eq!(alias.destination(), "MyGpuBox");

        let full = SshEndpoint::parse("ssh://alice@build.example.com:2222/65100").unwrap();
        assert_eq!(full.user.as_deref(), Some("alice"));
        assert_eq!(full.host, "build.example.com");
        assert_eq!(full.ssh_port, Some(2222));
        assert_eq!(full.remote_port, Some(65100));
        assert_eq!(full.destination(), "alice@build.example.com");

        let ipv6 = SshEndpoint::parse("ssh://ops@[::1]:2200/65099").unwrap();
        assert_eq!(ipv6.user.as_deref(), Some("ops"));
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.ssh_port, Some(2200));
        assert_eq!(ipv6.remote_port, Some(65099));

        // Option injection, embedded passwords, queries, and invalid ports must fail.
        for bad in [
            "ssh://-oProxyCommand=id",
            "ssh://-evil@host",
            "ssh://alice:secret@host",
            "ssh://host?foo=bar",
            "ssh://host#frag",
            "ssh://host/notaport",
            "ssh://host/0",
            "ssh://host:0",
            "ssh://host/65099/extra",
            "ssh://",
            "https://build.example.com",
        ] {
            assert!(
                SshEndpoint::parse(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ssh_tunnel_manager_bootstraps_token_dedups_and_recovers_after_exit() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_ssh = dir.path().join("fake-ssh");
        // Fake ssh binary:
        // - If invoked with -N -L 127.0.0.1:<local>:..., open a TCP listener on <local> using python3/nc or a tiny helper.
        // - Otherwise (bootstrap call), print a deterministic token on stdout.
        let script = r#"#!/usr/bin/env python3
import socket, sys, time

args = sys.argv[1:]
if "-N" in args:
    idx = args.index("-L")
    spec = args[idx + 1]
    local_port = int(spec.split(":")[1])
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", local_port))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        conn.close()
else:
    print("fake-remote-token-123456")
"#;
        std::fs::write(&fake_ssh, script).unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let manager = SshTunnelManager::new(fake_ssh.to_string_lossy().into_owned());
        let spec = SshTunnelSpec::new(
            SshEndpoint::parse("ssh://build-box").unwrap(),
            None,
            Some(true),
            None,
        )
        .unwrap();

        let (a, b) = tokio::join!(manager.ensure(&spec, true), manager.ensure(&spec, true));
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(
            a.local_port, b.local_port,
            "concurrent ensure must share one tunnel"
        );
        assert_eq!(a.token.as_deref(), Some("fake-remote-token-123456"));
        assert!(a.local_url.as_str().starts_with("http://127.0.0.1:"));

        // Invalidate tears down the tunnel and rebuilds cleanly on next ensure.
        manager.invalidate(&spec);
        let c = manager.ensure(&spec, true).await.unwrap();
        assert_eq!(c.token.as_deref(), Some("fake-remote-token-123456"));

        manager.shutdown_all();
    }

    #[test]
    fn remote_bootstrap_script_wraps_posix_sh_for_fish_and_tcsh_compatibility() {
        let default_cmd = remote_bootstrap_script(None, true, true);
        assert!(default_cmd.starts_with("sh -c '"));
        assert!(!default_cmd.contains("'\\''"));
        assert!(default_cmd.contains("daemon start"));
        assert!(default_cmd.contains("daemon token"));

        let custom_cmd = remote_bootstrap_script(Some("/opt/my bin/atman"), false, true);
        assert!(custom_cmd.starts_with("sh -c 'ATMAN=\"$1\";"));
        assert!(custom_cmd.ends_with(" _ '/opt/my bin/atman'"));
    }
}
