//! Generated files live in `<session dir>/media/`, named by content, and per-session usage is
//! counted in `usage.json` next to them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;
use crate::tool::ToolCtx;

use super::{Generated, Payload};

pub(super) const MEDIA_DIR: &str = "media";
const USAGE_FILE: &str = "usage.json";

pub(super) fn media_dir(ctx: &ToolCtx, tool: &str) -> Result<PathBuf, RuntimeError> {
    ctx.session_dir
        .as_deref()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(MEDIA_DIR))
        .ok_or_else(|| RuntimeError::ToolFailed(format!("{tool}: this session has no directory")))
}

/// A published file. `path` is absolute when the session directory is.
pub(super) struct Stored {
    pub path: PathBuf,
    pub mime: String,
    pub bytes: u64,
}

pub(super) fn store(dir: &Path, item: Generated) -> Result<Stored, String> {
    let Generated { payload, mime, ext } = item;
    let io = |error: std::io::Error| format!("saving the file failed: {error}");
    let (name, bytes) = match payload {
        Payload::Bytes(bytes) => {
            let name = format!("{}.{ext}", &blake3::hash(&bytes).to_hex()[..32]);
            crate::retained_file::publish(&dir.join(&name), &bytes).map_err(io)?;
            (name, bytes.len() as u64)
        }
        Payload::Staged {
            path,
            blake3,
            bytes,
        } => {
            let name = format!("{}.{ext}", &blake3[..32]);
            let destination = dir.join(&name);
            if destination.exists() {
                let _ = std::fs::remove_file(&path);
            } else if let Err(error) = std::fs::rename(&path, &destination) {
                let _ = std::fs::remove_file(&path);
                return Err(io(error));
            }
            (name, bytes)
        }
    };
    Ok(Stored {
        path: dir.join(name),
        mime,
        bytes,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Meter {
    Images,
    AudioChars,
    VideoSeconds,
}

#[derive(Default, Serialize, Deserialize)]
struct Usage {
    #[serde(default)]
    images: u64,
    #[serde(default)]
    audio_chars: u64,
    #[serde(default)]
    video_seconds: u64,
}

impl Usage {
    fn slot(&mut self, meter: Meter) -> &mut u64 {
        match meter {
            Meter::Images => &mut self.images,
            Meter::AudioChars => &mut self.audio_chars,
            Meter::VideoSeconds => &mut self.video_seconds,
        }
    }
}

/// Per-session counters. A reservation counts at once, so parallel calls cannot pass the limit
/// together. It stays counted unless it is explicitly refunded, because a call that failed after
/// the service may have started the work can still be billed.
#[derive(Default)]
pub(super) struct Ledger {
    sessions: Mutex<HashMap<PathBuf, Usage>>,
}

#[must_use = "a reservation stays counted; refund or commit it on purpose"]
pub(super) struct Reservation<'a> {
    ledger: &'a Ledger,
    dir: PathBuf,
    meter: Meter,
    amount: u64,
}

impl Ledger {
    /// `used + amount` must not pass `limit`. The message names the numbers and the config key.
    pub(super) fn reserve<'a>(
        &'a self,
        dir: &Path,
        meter: Meter,
        amount: u64,
        limit: u64,
        key: &str,
    ) -> Result<Reservation<'a>, String> {
        let mut sessions = self.sessions.lock().unwrap();
        let usage = match sessions.entry(dir.to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(load(dir)?),
        };
        let used = *usage.slot(meter);
        if used.saturating_add(amount) > limit {
            return Err(format!(
                "the session limit is reached: {used} of {limit} used, {amount} requested. \
                 Raise `{key}` in config.toml to allow more"
            ));
        }
        *usage.slot(meter) = used + amount;
        if let Err(error) = save(dir, usage) {
            *usage.slot(meter) = used;
            return Err(error);
        }
        Ok(Reservation {
            ledger: self,
            dir: dir.to_path_buf(),
            meter,
            amount,
        })
    }

    fn adjust(&self, dir: &Path, meter: Meter, give_back: u64) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(usage) = sessions.get_mut(dir) {
            let slot = usage.slot(meter);
            *slot = slot.saturating_sub(give_back);
            let _ = save(dir, usage);
        }
    }
}

impl Reservation<'_> {
    /// Keep `used` of the reserved amount and give the rest back.
    pub(super) fn commit(self, used: u64) {
        let rest = self.amount.saturating_sub(used);
        if rest > 0 {
            self.ledger.adjust(&self.dir, self.meter, rest);
        }
    }

    /// The service clearly did not accept the work: give everything back.
    pub(super) fn refund(self) {
        self.ledger.adjust(&self.dir, self.meter, self.amount);
    }
}

fn load(dir: &Path) -> Result<Usage, String> {
    match std::fs::read(dir.join(USAGE_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| "the usage record of this session is unreadable".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Usage::default()),
        Err(error) => Err(format!("reading the usage record failed: {error}")),
    }
}

fn save(dir: &Path, usage: &Usage) -> Result<(), String> {
    let bytes = serde_json::to_vec(usage).expect("usage serializes");
    std::fs::create_dir_all(dir)
        .and_then(|()| {
            let temporary = dir.join(format!(".usage-{}.tmp", uuid::Uuid::new_v4()));
            std::fs::write(&temporary, &bytes)?;
            std::fs::rename(&temporary, dir.join(USAGE_FILE))
        })
        .map_err(|error| format!("recording usage failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_count_at_once_and_return_unless_committed() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::default();
        let first = ledger
            .reserve(dir.path(), Meter::Images, 3, 4, "k")
            .unwrap();
        let error = ledger
            .reserve(dir.path(), Meter::Images, 2, 4, "limits.images")
            .err()
            .unwrap();
        assert!(error.contains("3 of 4 used, 2 requested"), "{error}");
        assert!(error.contains("limits.images"));
        first.refund();
        let kept = ledger
            .reserve(dir.path(), Meter::Images, 4, 4, "k")
            .unwrap();
        kept.commit(1);
        // 1 is used. Only 3 more fit, and a new ledger reads the same state from disk.
        let reloaded = Ledger::default();
        assert!(
            reloaded
                .reserve(dir.path(), Meter::Images, 4, 4, "k")
                .is_err()
        );
        assert!(
            reloaded
                .reserve(dir.path(), Meter::Images, 3, 4, "k")
                .is_ok()
        );
    }

    #[test]
    fn identical_content_is_stored_once() {
        let dir = tempfile::tempdir().unwrap();
        let item = || Generated {
            payload: Payload::Bytes(b"same".to_vec()),
            mime: "audio/mpeg".into(),
            ext: "mp3",
        };
        let a = store(dir.path(), item()).unwrap();
        let b = store(dir.path(), item()).unwrap();
        assert_eq!(a.path, b.path);
        assert_eq!(std::fs::read(&a.path).unwrap(), b"same");
        assert_eq!(a.bytes, 4);
    }
}
