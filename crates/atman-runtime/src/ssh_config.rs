//! Read-only OpenSSH config scanner (`~/.ssh/config` + `Include`) and combined remote Host inventory.
//!
//! Only extracts connection metadata (`Host`, `HostName`, `User`, `Port`, `ProxyJump`) and never
//! reads private keys, `SetEnv`, `LocalCommand`, or operator token values.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::ssh_tunnel::SshEndpoint;

const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_CONFIG_FILES: usize = 64;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// A concrete (non-wildcard) SSH host alias discovered from `~/.ssh/config`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SshConfigHost {
    pub alias: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    pub source: String,
}

impl SshConfigHost {
    /// Human-readable one-line connection summary (e.g. `alice@10.0.0.5:2222 via bastion`).
    pub fn display_target(&self) -> String {
        let host = self.hostname.as_deref().unwrap_or(self.alias.as_str());
        let mut out = match &self.user {
            Some(user) => format!("{user}@{host}"),
            None => host.to_owned(),
        };
        if let Some(port) = self.port
            && port != 22
        {
            out.push_str(&format!(":{port}"));
        }
        if let Some(jump) = &self.proxy_jump {
            out.push_str(&format!(" via {jump}"));
        }
        out
    }

    /// Endpoint URI used when registering this SSH host in `hosts.toml`.
    pub fn ssh_endpoint_url(&self) -> String {
        format!("ssh://{}", self.alias)
    }
}

/// Converts an OpenSSH alias (which may contain `.` such as `prod.gpu`) into a valid
/// `hosts.toml` alias (`[A-Za-z0-9_-]`, 1–64 chars, not `local`).
pub fn suggest_host_alias(ssh_alias: &str) -> Option<String> {
    let mut alias = String::with_capacity(ssh_alias.len().min(64));
    for ch in ssh_alias.chars() {
        if alias.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            alias.push(ch);
        } else {
            alias.push('-');
        }
    }
    let trimmed = alias.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("local") {
        return Some("ssh-local".into());
    }
    Some(trimmed)
}

/// Summary of one configured remote Host from `hosts.toml` (never contains secret values).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConfiguredHostSummary {
    pub alias: String,
    pub endpoint: String,
    pub transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    pub auth_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_start: Option<bool>,
}

/// One `~/.ssh/config` host annotated with its `hosts.toml` registration status.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScannedSshHostEntry {
    pub alias: String,
    pub suggested_alias: String,
    pub endpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registered_as: Option<String>,
}

/// Combined read-only view of configured Atman remote Hosts and scanned `~/.ssh/config` hosts.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteHostInventory {
    pub configured_hosts: Vec<ConfiguredHostSummary>,
    pub ssh_config_hosts: Vec<ScannedSshHostEntry>,
}

/// Scans the current user's `~/.ssh/config` (including `Include` directives).
pub fn scan_default_ssh_config() -> Vec<SshConfigHost> {
    let Some(home) = crate::platform::user_home_dir() else {
        return Vec::new();
    };
    let ssh_dir = home.join(".ssh");
    let config = ssh_dir.join("config");
    scan_ssh_config_at(&config, &ssh_dir)
}

/// Scans an OpenSSH config file rooted at `config_path` with relative `Include`s resolved under `ssh_dir`.
pub fn scan_ssh_config_at(config_path: &Path, ssh_dir: &Path) -> Vec<SshConfigHost> {
    let mut state = ParseState::default();
    parse_file(config_path, ssh_dir, 0, &mut state);
    state.finish()
}

/// Loads the combined inventory from `hosts.toml` and `~/.ssh/config` with optional case-insensitive filtering.
pub fn load_remote_host_inventory(filter: Option<&str>) -> RemoteHostInventory {
    let configured = load_configured_hosts_from_default();
    let ssh_hosts = scan_default_ssh_config();
    build_inventory(configured, ssh_hosts, filter)
}

pub fn build_inventory(
    configured: Vec<ConfiguredHostSummary>,
    ssh_hosts: Vec<SshConfigHost>,
    filter: Option<&str>,
) -> RemoteHostInventory {
    // Map ssh endpoint destination (and alias) -> registered hosts.toml alias,
    // and track occupied aliases so suggested_alias never collides across entries.
    let mut registered_by_ssh_target: BTreeMap<String, String> = BTreeMap::new();
    let mut used_aliases: HashSet<String> = HashSet::new();
    for host in &configured {
        used_aliases.insert(host.alias.clone());
        if let Ok(parsed) = SshEndpoint::parse(&host.endpoint) {
            registered_by_ssh_target
                .entry(parsed.host.clone())
                .or_insert_with(|| host.alias.clone());
            registered_by_ssh_target
                .entry(parsed.destination())
                .or_insert_with(|| host.alias.clone());
        }
    }

    let needle = filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let configured_hosts = configured
        .into_iter()
        .filter(|host| match &needle {
            None => true,
            Some(q) => {
                host.alias.to_ascii_lowercase().contains(q)
                    || host.endpoint.to_ascii_lowercase().contains(q)
                    || host.transport.to_ascii_lowercase().contains(q)
            }
        })
        .collect();

    let ssh_config_hosts = ssh_hosts
        .into_iter()
        .filter_map(|host| {
            let registered_as = registered_by_ssh_target.get(&host.alias).cloned();
            let suggested_alias = if let Some(existing) = &registered_as {
                existing.clone()
            } else {
                let base = suggest_host_alias(&host.alias)?;
                let mut candidate = base.clone();
                let mut suffix = 2usize;
                while used_aliases.contains(&candidate) {
                    let tail = format!("-{suffix}");
                    let prefix_len = 64usize.saturating_sub(tail.len());
                    candidate = format!("{}{tail}", &base[..base.len().min(prefix_len)]);
                    suffix += 1;
                }
                used_aliases.insert(candidate.clone());
                candidate
            };
            let entry = ScannedSshHostEntry {
                endpoint: host.ssh_endpoint_url(),
                alias: host.alias,
                suggested_alias,
                hostname: host.hostname,
                user: host.user,
                port: host.port,
                proxy_jump: host.proxy_jump,
                source: host.source,
                registered_as,
            };
            if let Some(q) = &needle {
                let matched = entry.alias.to_ascii_lowercase().contains(q)
                    || entry
                        .hostname
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(q))
                    || entry
                        .user
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(q))
                    || entry
                        .proxy_jump
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(q))
                    || entry
                        .registered_as
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(q));
                if !matched {
                    return None;
                }
            }
            Some(entry)
        })
        .collect();

    RemoteHostInventory {
        configured_hosts,
        ssh_config_hosts,
    }
}

fn load_configured_hosts_from_default() -> Vec<ConfiguredHostSummary> {
    let Ok(dir) = crate::storage::config_dir() else {
        return Vec::new();
    };
    load_configured_hosts_from(&dir.join("hosts.toml"))
}

pub fn load_configured_hosts_from(path: &Path) -> Vec<ConfiguredHostSummary> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(root) = toml::from_str::<toml::Table>(&text) else {
        return Vec::new();
    };
    let Some(hosts) = root.get("hosts").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (alias, value) in hosts {
        let Some(table) = value.as_table() else {
            continue;
        };
        let Some(endpoint) = table.get("endpoint").and_then(toml::Value::as_str) else {
            continue;
        };
        let token_env = table
            .get("token_env")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let is_ssh = SshEndpoint::is_ssh_url(endpoint);
        let transport = if is_ssh {
            "ssh"
        } else if endpoint.starts_with("https://") {
            "https"
        } else if endpoint.starts_with("http://") {
            "http"
        } else {
            "unknown"
        };
        let auth_mode = if is_ssh && token_env.is_none() {
            "ssh-auto-token"
        } else {
            "token_env"
        };
        let remote_port = table
            .get("remote_port")
            .and_then(toml::Value::as_integer)
            .and_then(|v| u16::try_from(v).ok());
        let auto_start = table.get("auto_start").and_then(toml::Value::as_bool);
        out.push(ConfiguredHostSummary {
            alias: alias.clone(),
            endpoint: endpoint.to_owned(),
            transport: transport.to_owned(),
            token_env,
            auth_mode: auth_mode.to_owned(),
            remote_port,
            auto_start,
        });
    }
    out
}

#[derive(Default)]
struct BlockOptions {
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    proxy_jump: Option<String>,
}

struct Block {
    patterns: Vec<String>,
    is_match: bool,
    source: String,
    options: BlockOptions,
}

#[derive(Default)]
struct ParseState {
    visited: HashSet<PathBuf>,
    files_read: usize,
    blocks: Vec<Block>,
}

impl ParseState {
    fn finish(self) -> Vec<SshConfigHost> {
        let mut order: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for block in &self.blocks {
            if block.is_match {
                continue;
            }
            for pat in &block.patterns {
                if is_concrete_alias(pat) && seen.insert(pat.clone()) {
                    order.push((pat.clone(), block.source.clone()));
                }
            }
        }

        let mut results = Vec::with_capacity(order.len());
        for (alias, source) in order {
            let mut hostname = None;
            let mut user = None;
            let mut port = None;
            let mut proxy_jump = None;
            for block in &self.blocks {
                if block.is_match || !patterns_match(&block.patterns, &alias) {
                    continue;
                }
                if hostname.is_none() {
                    hostname = block.options.hostname.clone();
                }
                if user.is_none() {
                    user = block.options.user.clone();
                }
                if port.is_none() {
                    port = block.options.port;
                }
                if proxy_jump.is_none() {
                    proxy_jump = block.options.proxy_jump.clone();
                }
            }
            results.push(SshConfigHost {
                alias,
                hostname,
                user,
                port,
                proxy_jump,
                source,
            });
        }
        results
    }
}

fn is_concrete_alias(pattern: &str) -> bool {
    if pattern.is_empty()
        || pattern.contains('*')
        || pattern.contains('?')
        || pattern.starts_with('!')
        || pattern.starts_with('-')
    {
        return false;
    }
    SshEndpoint::parse(&format!("ssh://{pattern}")).is_ok()
}

fn patterns_match(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pattern in patterns {
        if let Some(negated) = pattern.strip_prefix('!') {
            if wildcard_match(negated, alias) {
                return false;
            }
        } else if wildcard_match(pattern, alias) {
            matched = true;
        }
    }
    matched
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn parse_file(path: &Path, ssh_dir: &Path, depth: usize, state: &mut ParseState) {
    if depth > MAX_INCLUDE_DEPTH || state.files_read >= MAX_CONFIG_FILES {
        return;
    }
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return;
    }
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !state.visited.insert(canonical) {
        return;
    }
    state.files_read += 1;
    let Ok(contents) = fs::read_to_string(path) else {
        return;
    };
    let source = display_source(path, ssh_dir);
    let mut current: Option<Block> = None;

    for raw_line in contents.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, rest)) = split_directive(line) else {
            continue;
        };
        if key.eq_ignore_ascii_case("include") {
            if let Some(block) = current.take() {
                state.blocks.push(block);
            }
            for pattern in split_tokens(rest) {
                for included in expand_include(&pattern, ssh_dir) {
                    parse_file(&included, ssh_dir, depth + 1, state);
                }
            }
            continue;
        }
        if key.eq_ignore_ascii_case("host") {
            if let Some(block) = current.take() {
                state.blocks.push(block);
            }
            let patterns = split_tokens(rest);
            if !patterns.is_empty() {
                current = Some(Block {
                    patterns,
                    is_match: false,
                    source: source.clone(),
                    options: BlockOptions::default(),
                });
            }
            continue;
        }
        if key.eq_ignore_ascii_case("match") {
            if let Some(block) = current.take() {
                state.blocks.push(block);
            }
            current = Some(Block {
                patterns: Vec::new(),
                is_match: true,
                source: source.clone(),
                options: BlockOptions::default(),
            });
            continue;
        }
        let Some(block) = current.as_mut() else {
            continue;
        };
        if block.is_match {
            continue;
        }
        let first_val = || split_tokens(rest).into_iter().next();
        if key.eq_ignore_ascii_case("hostname") {
            if block.options.hostname.is_none() {
                block.options.hostname = first_val().filter(|v| !v.is_empty());
            }
        } else if key.eq_ignore_ascii_case("user") {
            if block.options.user.is_none() {
                block.options.user = first_val().filter(|v| !v.is_empty());
            }
        } else if key.eq_ignore_ascii_case("port") {
            if block.options.port.is_none() {
                block.options.port = first_val()
                    .and_then(|v| v.parse::<u16>().ok())
                    .filter(|&p| p != 0);
            }
        } else if key.eq_ignore_ascii_case("proxyjump") && block.options.proxy_jump.is_none() {
            let val = rest.trim().trim_matches('"');
            if !val.is_empty() && !val.eq_ignore_ascii_case("none") {
                block.options.proxy_jump = Some(val.to_owned());
            }
        }
    }

    if let Some(block) = current.take() {
        state.blocks.push(block);
    }
}

fn display_source(path: &Path, ssh_dir: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(ssh_dir) {
        format!("~/.ssh/{}", rel.display())
    } else {
        path.display().to_string()
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let mut split_at = None;
    let mut saw_eq = false;
    for (idx, ch) in line.char_indices() {
        if ch == '=' {
            split_at = Some(idx);
            saw_eq = true;
            break;
        }
        if ch.is_ascii_whitespace() {
            split_at = Some(idx);
            break;
        }
    }
    let idx = split_at?;
    let key = line[..idx].trim();
    let mut rest = line[idx + usize::from(saw_eq)..].trim();
    if !saw_eq && let Some(after_eq) = rest.strip_prefix('=') {
        rest = after_eq.trim();
    }
    if key.is_empty() || rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

fn split_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_ascii_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn expand_include(pattern: &str, ssh_dir: &Path) -> Vec<PathBuf> {
    let resolved = if let Some(rest) = pattern.strip_prefix("~/") {
        match crate::platform::user_home_dir() {
            Some(home) => home.join(rest),
            None => return Vec::new(),
        }
    } else {
        let p = Path::new(pattern);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            ssh_dir.join(p)
        }
    };

    let raw = resolved.to_string_lossy();
    if !raw.contains('*') && !raw.contains('?') {
        return resolved.is_file().then_some(resolved).into_iter().collect();
    }

    let components: Vec<std::path::Component<'_>> = resolved.components().collect();
    let mut current = vec![PathBuf::new()];
    for comp in components {
        let mut next = Vec::new();
        match comp {
            std::path::Component::Normal(os_seg) => {
                let seg = os_seg.to_string_lossy();
                let is_glob = seg.contains('*') || seg.contains('?');
                for base in &current {
                    if !is_glob {
                        next.push(base.join(os_seg));
                    } else if let Ok(entries) = fs::read_dir(base) {
                        let mut matched: Vec<PathBuf> = entries
                            .filter_map(|entry| entry.ok())
                            .map(|entry| entry.path())
                            .filter(|path| {
                                path.file_name()
                                    .and_then(|s| s.to_str())
                                    .is_some_and(|name| wildcard_match(&seg, name))
                            })
                            .collect();
                        matched.sort();
                        for path in matched {
                            next.push(path);
                            if next.len() >= MAX_CONFIG_FILES {
                                break;
                            }
                        }
                    }
                    if next.len() >= MAX_CONFIG_FILES {
                        break;
                    }
                }
            }
            other => {
                for base in &current {
                    next.push(base.join(other.as_os_str()));
                }
            }
        }
        current = next;
        if current.is_empty() {
            break;
        }
    }
    let mut files: Vec<PathBuf> = current.into_iter().filter(|path| path.is_file()).collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_ssh_config_with_includes_defaults_match_exclusion_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let ssh_dir = dir.path().join(".ssh");
        let conf_d = ssh_dir.join("config.d");
        fs::create_dir_all(&conf_d).unwrap();

        fs::write(
            conf_d.join("work.conf"),
            r#"
# Comment line
Host prod.gpu build-1
    HostName 10.20.30.40
    User ops
    Port 2222
    ProxyJump bastion

Host *.internal !ignored
    User fallback-internal
"#,
        )
        .unwrap();

        fs::write(
            ssh_dir.join("config"),
            r#"
Include config.d/*.conf

Host dev-box
    HostName=192.168.1.50

Match host dev-box exec "true"
    User should-not-bleed

Host -oBadInjection
    HostName evil.example.com

Host *
    User default-user
    Port 2200
"#,
        )
        .unwrap();

        let hosts = scan_ssh_config_at(&ssh_dir.join("config"), &ssh_dir);
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, vec!["prod.gpu", "build-1", "dev-box"]);

        assert_eq!(hosts[0].hostname.as_deref(), Some("10.20.30.40"));
        assert_eq!(hosts[0].user.as_deref(), Some("ops"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(hosts[0].proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(hosts[0].source, "~/.ssh/config.d/work.conf");

        // dev-box inherits global Host * defaults while ignoring Match block!
        assert_eq!(hosts[2].hostname.as_deref(), Some("192.168.1.50"));
        assert_eq!(hosts[2].user.as_deref(), Some("default-user"));
        assert_eq!(hosts[2].port, Some(2200));

        // Alias sanitization maps dots to dashes while preserving ssh://prod.gpu
        assert_eq!(suggest_host_alias("prod.gpu").as_deref(), Some("prod-gpu"));
        assert_eq!(suggest_host_alias("local").as_deref(), Some("ssh-local"));
    }

    #[test]
    fn inventory_links_registered_hosts_and_filters() {
        let configured = vec![ConfiguredHostSummary {
            alias: "prod-gpu".into(),
            endpoint: "ssh://prod.gpu".into(),
            transport: "ssh".into(),
            token_env: None,
            auth_mode: "ssh-auto-token".into(),
            remote_port: None,
            auto_start: None,
        }];
        let ssh_hosts = vec![
            SshConfigHost {
                alias: "prod.gpu".into(),
                hostname: Some("10.0.0.5".into()),
                user: Some("alice".into()),
                port: Some(2222),
                proxy_jump: None,
                source: "~/.ssh/config".into(),
            },
            SshConfigHost {
                alias: "staging".into(),
                hostname: Some("10.0.0.9".into()),
                user: Some("ops".into()),
                port: None,
                proxy_jump: Some("bastion".into()),
                source: "~/.ssh/config".into(),
            },
        ];

        let all = build_inventory(configured.clone(), ssh_hosts.clone(), None);
        assert_eq!(all.ssh_config_hosts.len(), 2);
        assert_eq!(
            all.ssh_config_hosts[0].registered_as.as_deref(),
            Some("prod-gpu")
        );
        assert_eq!(all.ssh_config_hosts[1].registered_as, None);

        let filtered = build_inventory(configured, ssh_hosts, Some("bastion"));
        assert!(filtered.configured_hosts.is_empty());
        assert_eq!(filtered.ssh_config_hosts.len(), 1);
        assert_eq!(filtered.ssh_config_hosts[0].alias, "staging");
    }

    #[test]
    fn nested_directory_includes_and_alias_collision_dedup_work() {
        let dir = tempfile::tempdir().unwrap();
        let ssh_dir = dir.path().join(".ssh");
        let env_dir = ssh_dir.join("conf.d").join("prod");
        fs::create_dir_all(&env_dir).unwrap();
        fs::write(
            env_dir.join("gpu.conf"),
            "Host prod.gpu\n  HostName 10.0.0.1\nHost prod-gpu\n  HostName 10.0.0.2\n",
        )
        .unwrap();
        fs::write(ssh_dir.join("config"), "Include conf.d/*/*.conf\n").unwrap();

        let scanned = scan_ssh_config_at(&ssh_dir.join("config"), &ssh_dir);
        assert_eq!(scanned.len(), 2);
        let inv = build_inventory(Vec::new(), scanned, None);
        assert_eq!(inv.ssh_config_hosts[0].suggested_alias, "prod-gpu");
        assert_eq!(inv.ssh_config_hosts[1].suggested_alias, "prod-gpu-2");
    }
}
