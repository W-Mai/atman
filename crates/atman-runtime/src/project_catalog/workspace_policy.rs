//! Shared policy for read-only host workspace discovery.

use std::{
    collections::BTreeMap,
    path::{Component, PathBuf},
};

use serde::Deserialize;

pub(super) const POLICY_BYTES: u64 = 32 * 1024;
const MAX_ROOTS: usize = 16;
pub(super) const MAX_SCANNED: usize = 4096;
pub(super) static DIRECTORY_READER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Debug)]
pub enum BrowseError {
    Busy,
    InvalidPolicy,
    UnknownRoot,
    Unavailable,
    Changed,
    TooLarge,
    Unsupported,
    ReadOnlyRoot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    #[serde(default)]
    pub(super) roots: BTreeMap<String, Root>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Root {
    pub(super) path: PathBuf,
    pub(super) label: String,
    #[serde(default)]
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) allow_open: bool,
}

pub(super) fn parse(bytes: &str) -> Result<Config, BrowseError> {
    let config: Config = toml::from_str(bytes).map_err(|_| BrowseError::InvalidPolicy)?;
    if config.roots.len() > MAX_ROOTS
        || config.roots.iter().any(|(id, root)| {
            !root_id(id)
                || root.label.trim().is_empty()
                || root.label.len() > 128
                || root.label.chars().any(char::is_control)
                || !root.path.is_absolute()
                || root.path.parent().is_none()
                || root.path.as_os_str().len() > 4096
                || root
                    .path
                    .components()
                    .any(|part| part == Component::ParentDir)
        })
    {
        return Err(BrowseError::InvalidPolicy);
    }
    Ok(config)
}

pub fn root_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub fn valid_path(parts: &[String]) -> bool {
    parts.len() <= 32
        && parts.iter().all(|part| valid_name(part))
        && parts.iter().map(|name| name.len() + 1).sum::<usize>() <= 4096
}

pub(super) fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.starts_with('.')
        || name == "~"
        || name.ends_with([' ', '.'])
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

pub(super) fn image_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        )
    })
}
