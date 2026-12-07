//! Generated files live in `<session dir>/media/`, named by content, and per-session usage is
//! counted in `usage.json` next to them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::RuntimeError;
use crate::tool::ToolCtx;

use super::{Generated, Payload};

pub(super) const MEDIA_DIR: &str = "media";
const USAGE_FILE: &str = "usage.json";
const USAGE_TMP_PREFIX: &str = ".usage-";
/// Prefix of a download being written.
pub(super) const PART_PREFIX: &str = ".part-";
const USAGE_TMP_AGE: Duration = Duration::from_secs(60);
const PART_AGE: Duration = Duration::from_secs(60 * 60);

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
    let Generated {
        payload, mime, ext, ..
    } = item;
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
            let result = publish_staged(&path, &destination, &blake3, bytes);
            let _ = std::fs::remove_file(&path);
            result.map_err(io)?;
            (name, bytes)
        }
    };
    Ok(Stored {
        path: dir.join(name),
        mime,
        bytes,
    })
}

/// Publish a finished download the way `retained_file::publish` publishes bytes: flush it, link
/// it into place without replacing anything, and check what is at the destination, which may
/// be an older file of the same name. The caller removes the staged file.
fn publish_staged(
    staged: &Path,
    destination: &Path,
    blake3: &str,
    bytes: u64,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    std::fs::OpenOptions::new()
        .write(true)
        .open(staged)?
        .sync_all()?;
    match std::fs::hard_link(staged, destination) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let differs = || Error::other("stored resource differs from expected contents");
    if !std::fs::symlink_metadata(destination)?.is_file() {
        return Err(Error::other("resource destination is not a regular file"));
    }
    let file = std::fs::File::open(destination)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() != bytes {
        return Err(differs());
    }
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut std::io::Read::take(&file, bytes + 1), &mut hasher)?;
    if hasher.finalize().to_hex().as_str() != blake3 {
        return Err(differs());
    }
    crate::event_log::journal::sync_parent(destination)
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
        sweep(dir);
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

    /// A refund that cannot be written is not given: the counters on disk and in memory stay
    /// at the higher value, so a failure never lowers what was spent.
    /// What this Flow has used so far, for the approval line. `None` when it cannot be read.
    pub(super) fn used(&self, dir: &Path, meter: Meter) -> Option<u64> {
        let mut sessions = self.sessions.lock().unwrap();
        let usage = match sessions.entry(dir.to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => entry.insert(load(dir).ok()?),
        };
        Some(*usage.slot(meter))
    }

    fn adjust(&self, dir: &Path, meter: Meter, give_back: u64) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(usage) = sessions.get_mut(dir) {
            let before = *usage.slot(meter);
            *usage.slot(meter) = before.saturating_sub(give_back);
            if let Err(error) = save(dir, usage) {
                *usage.slot(meter) = before;
                crate::notify!(warn, "media usage was not given back: {error}");
            }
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

/// Write the counters so a crash after this returns cannot lose them: the data is flushed to disk
/// before the rename, and the directory entry is flushed after it. A failure leaves no temporary
/// file behind.
fn save(dir: &Path, usage: &Usage) -> Result<(), String> {
    let bytes = serde_json::to_vec(usage).expect("usage serializes");
    let temporary = dir.join(format!("{USAGE_TMP_PREFIX}{}.tmp", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let mut file = std::fs::File::create(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, dir.join(USAGE_FILE))?;
        // shortcut: the directory flush is Unix only; Windows cannot open a directory this way.
        #[cfg(unix)]
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    };
    write().map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("recording usage failed: {error}")
    })
}

/// Remove files an interrupted call left in the media folder. A usage temporary lives for
/// milliseconds and a download is written continually, so an old modification time means the
/// owner is gone.
pub(super) fn sweep(dir: &Path) {
    sweep_older_than(dir, USAGE_TMP_AGE, PART_AGE);
}

fn sweep_older_than(dir: &Path, usage_age: Duration, part_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let age = if name.starts_with(USAGE_TMP_PREFIX) && name.ends_with(".tmp") {
            usage_age
        } else if name.starts_with(PART_PREFIX) {
            part_age
        } else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        let idle = meta
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok());
        if meta.is_file() && idle.is_some_and(|idle| idle >= age) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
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

    fn backdate(path: &Path, age: Duration) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    }

    #[test]
    fn an_unreadable_usage_file_refuses_the_call_instead_of_starting_at_zero() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(USAGE_FILE), b"not json").unwrap();
        let error = Ledger::default()
            .reserve(dir.path(), Meter::Images, 1, 10, "k")
            .err()
            .unwrap();
        assert!(error.contains("unreadable"), "{error}");
        // The file is kept for the user to look at.
        assert_eq!(
            std::fs::read(dir.path().join(USAGE_FILE)).unwrap(),
            b"not json"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_usage_file_that_cannot_be_written_refuses_the_call_and_never_lowers_the_count() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::default();
        let kept = ledger
            .reserve(dir.path(), Meter::Images, 2, 5, "k")
            .unwrap();
        let read_only = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(dir.path(), read_only).unwrap();
        if std::fs::File::create(dir.path().join("probe")).is_ok() {
            return; // running as a user that ignores permissions
        }
        let error = ledger
            .reserve(dir.path(), Meter::Images, 1, 5, "k")
            .err()
            .unwrap();
        assert!(error.contains("recording usage failed"), "{error}");
        // The refund cannot be written either, so the two counted images stay counted.
        kept.refund();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = ledger
            .reserve(dir.path(), Meter::Images, 4, 5, "k")
            .err()
            .unwrap();
        assert!(error.contains("2 of 5 used"), "{error}");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [USAGE_FILE], "no temporary file is left");
    }

    #[test]
    fn a_failed_rename_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::default();
        ledger
            .reserve(dir.path(), Meter::Images, 1, 5, "k")
            .unwrap()
            .commit(1);
        std::fs::remove_file(dir.path().join(USAGE_FILE)).unwrap();
        std::fs::create_dir(dir.path().join(USAGE_FILE)).unwrap();
        let error = ledger
            .reserve(dir.path(), Meter::Images, 1, 5, "k")
            .err()
            .unwrap();
        assert!(error.contains("recording usage failed"), "{error}");
        let temporaries = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().ends_with(".tmp")
            })
            .count();
        assert_eq!(temporaries, 0);
    }

    #[test]
    fn a_call_sweeps_stale_temporaries_and_downloads_but_not_live_ones() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, age: Duration| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            backdate(&path, age);
            path
        };
        let hour = Duration::from_secs(3600);
        let old_part = make(".part-old", hour * 2);
        let old_tmp = make(".usage-old.tmp", hour);
        let live_part = make(".part-live", Duration::from_secs(30));
        let live_tmp = make(".usage-live.tmp", Duration::from_secs(1));
        let media = make(&format!("{}.png", "a".repeat(32)), hour * 9);
        let other = make("notes.tmp", hour * 9);
        Ledger::default()
            .reserve(dir.path(), Meter::Images, 1, 5, "k")
            .unwrap()
            .commit(1);
        assert!(!old_part.exists() && !old_tmp.exists());
        assert!(live_part.exists() && live_tmp.exists());
        assert!(media.exists() && other.exists());
    }

    /// A staged file holding `content`, and the item that stands for it.
    fn staged(dir: &Path, content: &[u8]) -> (PathBuf, Generated, PathBuf) {
        let hash = blake3::hash(content).to_hex().to_string();
        let path = dir.join(".part-test");
        std::fs::write(&path, content).unwrap();
        let destination = dir.join(format!("{}.mp4", &hash[..32]));
        let item = Generated {
            payload: Payload::Staged {
                path: path.clone(),
                blake3: hash,
                bytes: content.len() as u64,
            },
            mime: "video/mp4".into(),
            ext: "mp4",
            revised_prompt: None,
        };
        (path, item, destination)
    }

    #[test]
    fn a_staged_download_is_published_and_the_staged_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (path, item, destination) = staged(dir.path(), b"video bytes");
        let stored = store(dir.path(), item).unwrap();
        assert_eq!(stored.path, destination);
        assert_eq!(stored.bytes, 11);
        assert_eq!(std::fs::read(&destination).unwrap(), b"video bytes");
        assert!(!path.exists());
        // The same video again finds its own file and checks it.
        let (path, item, _) = staged(dir.path(), b"video bytes");
        store(dir.path(), item).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_staged_download_is_refused_when_the_destination_holds_something_else() {
        for planted in [&b"other bytes"[..], b"video byte", b""] {
            let dir = tempfile::tempdir().unwrap();
            let (path, item, destination) = staged(dir.path(), b"video bytes");
            std::fs::write(&destination, planted).unwrap();
            let error = store(dir.path(), item).err().unwrap();
            assert!(error.contains("differs"), "{error}");
            assert_eq!(std::fs::read(&destination).unwrap(), planted);
            assert!(!path.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_download_is_refused_when_the_destination_is_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("secret");
        std::fs::write(&target, b"video bytes").unwrap();
        let (_, item, destination) = staged(dir.path(), b"video bytes");
        std::os::unix::fs::symlink(&target, &destination).unwrap();
        let error = store(dir.path(), item).err().unwrap();
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn identical_content_is_stored_once() {
        let dir = tempfile::tempdir().unwrap();
        let item = || Generated {
            payload: Payload::Bytes(b"same".to_vec()),
            mime: "audio/mpeg".into(),
            ext: "mp3",
            revised_prompt: None,
        };
        let a = store(dir.path(), item()).unwrap();
        let b = store(dir.path(), item()).unwrap();
        assert_eq!(a.path, b.path);
        assert_eq!(std::fs::read(&a.path).unwrap(), b"same");
        assert_eq!(a.bytes, 4);
    }
}
