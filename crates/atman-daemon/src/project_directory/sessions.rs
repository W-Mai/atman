//! Lightweight paging for registered Projects and recorded Session sources.

use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use atman_proto::{JsonRpcError, SessionId, projects::*};
use atman_runtime::project_catalog::{
    ProjectCatalogStore,
    sessions::{DirectorySession, DirectorySessionKind, SessionDirectoryCache},
};
use futures::StreamExt;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::DaemonState;

use super::{PAGE_ROW_BYTES, PAGE_ROWS, describe, validate_page};

const SNAPSHOT_REUSE: Duration = Duration::from_secs(2);
const PROJECT_PREVIEW: usize = 5;
const TITLE_CHARS: usize = 512;
const GOAL_CHARS: usize = 512;
/// Time one directory request spends asking loaded Sessions for their goal.
const GOAL_BUDGET: Duration = Duration::from_millis(400);
const GOAL_PARALLEL: usize = 4;

/// Characters of the latest output a Session row shows.
const PREVIEW_CHARS: usize = 512;
/// Time one directory request spends reading previews that are not known yet. What is not read in
/// time is read by a later request, so a cold start fills in over a few requests.
const PREVIEW_BUDGET: Duration = Duration::from_millis(400);
const PREVIEW_PARALLEL: usize = 4;
const PREVIEW_CACHE: usize = 1024;

/// A Session and the time its activity was last recorded: a new commit changes the key.
type PreviewKey = (Uuid, Option<chrono::DateTime<chrono::Utc>>);

pub(crate) struct SessionDirectory {
    storage: SessionDirectoryCache,
    published: Mutex<Option<Published>>,
    refresh: tokio::sync::Mutex<()>,
    previews: Mutex<HashMap<PreviewKey, Option<String>>>,
}

struct Published {
    checked: Instant,
    snapshot: Arc<Snapshot>,
}

struct Snapshot {
    edition: Uuid,
    catalog_revision: String,
    groups: BTreeMap<Option<String>, Group>,
}

#[derive(PartialEq, Eq)]
struct Group {
    label: String,
    record: Option<ProjectListEntry>,
    sessions: Vec<ProjectSessionEntry>,
}

impl SessionDirectory {
    pub(crate) fn new(data: PathBuf) -> Self {
        Self {
            storage: SessionDirectoryCache::new(data),
            published: Default::default(),
            refresh: Default::default(),
            previews: Default::default(),
        }
    }

    /// Fills `preview` of every available native Session from what is already known, and returns the
    /// rows (index and key) that still have to be read.
    fn known_previews(&self, rows: &mut [&mut ProjectSessionEntry]) -> Vec<(usize, PreviewKey)> {
        let known = self.previews.lock().unwrap();
        let mut missing = Vec::new();
        for (index, row) in rows.iter_mut().enumerate() {
            if row.kind != ProjectSessionKind::Native || !row.available {
                continue;
            }
            let key = (row.id.0, row.updated_at);
            match known.get(&key) {
                Some(preview) => row.preview.clone_from(preview),
                None => missing.push((index, key)),
            }
        }
        missing
    }

    /// Reads the previews that are not known, a few at a time, for at most `PREVIEW_BUDGET`.
    async fn read_previews(&self, state: &DaemonState, rows: &mut [&mut ProjectSessionEntry]) {
        let missing = self.known_previews(rows);
        if missing.is_empty() {
            return;
        }
        let catalog = crate::flow_service::overview::catalog(state);
        let deadline = tokio::time::Instant::now() + PREVIEW_BUDGET;
        let mut reads = futures::stream::iter(missing)
            .map(|(index, key)| {
                let catalog = &catalog;
                async move { (index, key, read_preview(catalog, key.0).await) }
            })
            .buffer_unordered(PREVIEW_PARALLEL);
        while let Ok(Some((index, key, read))) =
            tokio::time::timeout_at(deadline, reads.next()).await
        {
            // A session that cannot be read now is tried again by the next request.
            let Ok(preview) = read else { continue };
            let mut known = self.previews.lock().unwrap();
            if known.len() >= PREVIEW_CACHE {
                known.clear();
            }
            known.insert(key, preview.clone());
            rows[index].preview = preview;
        }
    }

    fn cached(&self, check: impl FnOnce(Instant) -> bool) -> Option<Arc<Snapshot>> {
        self.published
            .lock()
            .unwrap()
            .as_ref()
            .filter(|entry| check(entry.checked))
            .map(|entry| entry.snapshot.clone())
    }

    async fn snapshot(
        &self,
        state: &DaemonState,
        request: &ReadProjectDirectoryRequest,
    ) -> io::Result<Arc<Snapshot>> {
        let started = Instant::now();
        let accepts = |checked: Instant| {
            checked >= started || (!request.refresh && checked.elapsed() < SNAPSHOT_REUSE)
        };
        if let Some(snapshot) = self.cached(accepts) {
            return Ok(snapshot);
        }
        let _refresh = self.refresh.lock().await;
        if let Some(snapshot) = self.cached(accepts) {
            return Ok(snapshot);
        }
        let catalog = ProjectCatalogStore::new(state.data_dir()).observe().await?;
        let rows = self.storage.observe().await?;
        let projects = describe(state, catalog.catalog.projects).await;
        let groups = group(projects.into_iter(), rows);
        let mut published = self.published.lock().unwrap();
        let snapshot = published
            .as_ref()
            .filter(|last| {
                last.snapshot.catalog_revision == catalog.revision && last.snapshot.groups == groups
            })
            .map(|last| last.snapshot.clone())
            .unwrap_or_else(|| {
                Arc::new(Snapshot {
                    edition: Uuid::now_v7(),
                    catalog_revision: catalog.revision,
                    groups,
                })
            });
        *published = Some(Published {
            checked: Instant::now(),
            snapshot: snapshot.clone(),
        });
        Ok(snapshot)
    }
}

pub(crate) async fn read_directory(
    state: &DaemonState,
    params: Value,
    principal: &str,
) -> Result<ReadProjectDirectoryResponse, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let request: ReadProjectDirectoryRequest = serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid Project Session directory query"))?;
    validate_page(request.limit, request.after.as_ref())?;
    if request.after.is_some() && request.refresh
        || request
            .search
            .as_ref()
            .is_some_and(|text| text.chars().count() > 256)
        || matches!(&request.target, ProjectDirectoryTarget::Sessions { project_root: Some(path) } if path.is_empty() || path.len() > 128 * 1024)
    {
        return Err(JsonRpcError::invalid_params(
            "Invalid Project directory selection or search",
        ));
    }
    let search = request
        .search
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let snapshot = if request.after.is_some() {
        let Some(snapshot) = state.project_sessions.cached(|_| true) else {
            return Ok(ReadProjectDirectoryResponse::Changed);
        };
        snapshot
    } else {
        state
            .project_sessions
            .snapshot(state, &request)
            .await
            .map_err(read_error)?
    };
    let query = serde_json::to_vec(&(snapshot.edition, &request.target, request.sort, &search))
        .map_err(encode_error)?;
    let revision = blake3::hash(&query).to_hex().to_string();
    let offset = match request.after {
        Some(cursor) if cursor.revision == revision => cursor.offset,
        Some(_) => return Ok(ReadProjectDirectoryResponse::Changed),
        None => 0,
    } as usize;
    let limit = request.limit.unwrap_or(PAGE_ROWS) as usize;
    let (rows, total, count) = match request.target {
        ProjectDirectoryTarget::Projects => {
            let mut groups: Vec<_> = snapshot
                .groups
                .iter()
                .filter_map(|(root, group)| {
                    let rows = group.matching(root.as_deref(), &search);
                    (matches_group(root.as_deref(), group, &search) || !rows.is_empty())
                        .then_some((root, group, rows))
                })
                .collect();
            groups.sort_by(|(left_root, left, _), (right_root, right, _)| {
                pinned(right)
                    .cmp(&pinned(left))
                    .then_with(|| left_root.is_none().cmp(&right_root.is_none()))
                    .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
                    .then_with(|| left_root.cmp(right_root))
            });
            let total = groups.len();
            check_offset(offset, total)?;
            let mut projects: Vec<_> = groups
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|(root, group, mut rows)| {
                    sort(&mut rows, request.sort);
                    ProjectDirectoryGroup {
                        project_root: root.clone(),
                        label: group.label.clone(),
                        record: group.record.clone(),
                        session_count: rows.len() as u32,
                        preview: rows.into_iter().take(PROJECT_PREVIEW).cloned().collect(),
                    }
                })
                .collect();
            // Only the Sessions a project row lists get a preview, and only from what is read now
            // or was read before: the snapshot itself never holds one.
            let mut listed: Vec<_> = projects
                .iter_mut()
                .flat_map(|group| group.preview.iter_mut())
                .collect();
            state
                .project_sessions
                .read_previews(state, &mut listed)
                .await;
            read_goals(state, &mut listed).await;
            let projects = pack(projects.into_iter())?;
            let count = projects.len();
            (ProjectDirectoryRows::Projects { projects }, total, count)
        }
        ProjectDirectoryTarget::Sessions { project_root } => {
            let Some(group) = snapshot.groups.get(&project_root) else {
                return Ok(ReadProjectDirectoryResponse::UnknownProject);
            };
            let mut rows = group.matching(project_root.as_deref(), &search);
            sort(&mut rows, request.sort);
            let total = rows.len();
            check_offset(offset, total)?;
            let mut page: Vec<_> = rows.into_iter().skip(offset).take(limit).cloned().collect();
            read_goals(state, &mut page.iter_mut().collect::<Vec<_>>()).await;
            let sessions = pack(page.into_iter())?;
            let count = sessions.len();
            (
                ProjectDirectoryRows::Sessions {
                    project_root,
                    sessions,
                },
                total,
                count,
            )
        }
    };
    let next = offset + count;
    Ok(ReadProjectDirectoryResponse::Ready {
        page: ProjectDirectoryPage {
            catalog_revision: snapshot.catalog_revision.clone(),
            sort: request.sort,
            total: total as u32,
            rows,
            after: (next < total).then(|| ProjectListCursor {
                revision: revision.clone(),
                offset: next as u32,
            }),
            revision,
        },
    })
}

/// The latest output of a Session's default Flow, read without opening an execution owner.
/// `Ok(None)` means the Session has none yet.
async fn read_preview(
    catalog: &atman_runtime::flow_runtime::catalog::SessionCatalog,
    id: Uuid,
) -> io::Result<Option<String>> {
    let overview = catalog.overview(id).await?;
    let Some(instance_id) = overview.summary.default_flow else {
        return Ok(None);
    };
    let flow = atman_runtime::flow_store::FlowRef {
        session_id: id.into(),
        instance_id,
    };
    let observed = catalog.describe_flow(&flow, |_| Ok(())).await?;
    Ok(observed
        .preview
        .map(|text| shown_preview(&text))
        .filter(|text| !text.is_empty()))
}

/// Model output is text a person did not write: masked by shape and by the built-in value
/// patterns, then the last `PREVIEW_CHARS` characters, which is where the latest words are.
///
/// shortcut: only the built-in patterns. These Sessions are closed, so there is no loaded Flow to
/// take a configured redactor from (see `overview::flow_redactor`); upgrade with a per-Session
/// redactor cache if configured patterns must cover the sidebar tail.
fn shown_preview(text: &str) -> String {
    static BUILTIN: std::sync::OnceLock<atman_runtime::redact::Redactor> =
        std::sync::OnceLock::new();
    let redactor = BUILTIN.get_or_init(atman_runtime::redact::Redactor::builtin);
    // The recorded preview is already short; the window only bounds work on a longer one.
    let (masked, _) = atman_runtime::presentation::masked_line(text, PREVIEW_CHARS * 8, redactor);
    let skip = masked.chars().count().saturating_sub(PREVIEW_CHARS);
    masked.chars().skip(skip).collect()
}

/// Fills `goal` of the rows whose Session an owner has loaded, the same Sessions for which the
/// terminal's Project panel has a goal (`tui_projects.rs`). It reads memory only: a Session nobody
/// has loaded keeps no goal, and no journal or goal file is opened for it.
///
/// The reads go through each Flow's worker, so they are bounded like `read_previews`: a few at a
/// time, for at most `GOAL_BUDGET`. A Session that has not answered by then has no goal in this
/// answer, and one stuck worker cannot hold the whole directory.
async fn read_goals(state: &DaemonState, rows: &mut [&mut ProjectSessionEntry]) {
    let catalog = crate::flow_service::overview::catalog(state);
    let wanted: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.kind == ProjectSessionKind::Native && row.available)
        .map(|(index, row)| (index, row.id.0))
        .collect();
    let observed = read_within(wanted, GOAL_BUDGET, GOAL_PARALLEL, |id| {
        let catalog = &catalog;
        async move { catalog.attached_overview(id).await }
    })
    .await;
    for (index, read) in observed {
        let row = &mut rows[index];
        // A Session that cannot be observed right now simply has no goal in this answer.
        let Ok(Some(view)) = read else { continue };
        let (Some(goal), Some(flow)) = (view.default_goal, view.summary.default_flow) else {
            continue;
        };
        let redactor = crate::flow_service::overview::flow_redactor(
            state,
            &atman_proto::flows::FlowAddress {
                session_id: SessionId(row.id.0),
                instance_id: flow.0.0,
            },
        );
        row.goal = Some(shown_goal(&goal, &redactor)).filter(|text| !text.is_empty());
    }
}

/// Runs `read` for each `(index, id)`, `parallel` at a time, and returns the answers that arrived
/// within `budget` in the order they finished. A read still running at the deadline is dropped.
async fn read_within<T, F, Fut>(
    wanted: Vec<(usize, Uuid)>,
    budget: Duration,
    parallel: usize,
    read: F,
) -> Vec<(usize, T)>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let deadline = tokio::time::Instant::now() + budget;
    let mut reads = futures::stream::iter(wanted)
        .map(|(index, id)| {
            let answer = read(id);
            async move { (index, answer.await) }
        })
        .buffer_unordered(parallel);
    let mut answers = Vec::new();
    while let Ok(Some(answer)) = tokio::time::timeout_at(deadline, reads.next()).await {
        answers.push(answer);
    }
    answers
}

/// A goal is what a person or a model wrote: cut to a window first, masked by shape and by the
/// Flow's value patterns, then the first `GOAL_CHARS` characters.
fn shown_goal(text: &str, redactor: &atman_runtime::redact::Redactor) -> String {
    let (masked, _) = atman_runtime::presentation::masked_line(text, GOAL_CHARS * 4, redactor);
    masked.chars().take(GOAL_CHARS).collect()
}

fn group(
    projects: impl Iterator<Item = ProjectListEntry>,
    rows: Vec<DirectorySession>,
) -> BTreeMap<Option<String>, Group> {
    let mut fingerprints = HashMap::new();
    let mut groups = BTreeMap::new();
    for project in projects {
        fingerprints.insert(project.fingerprint.clone(), project.project_root.clone());
        groups.insert(
            Some(project.project_root.clone()),
            Group {
                label: project.display_name.clone(),
                record: Some(project),
                sessions: Vec::new(),
            },
        );
    }
    for row in rows {
        let root = row
            .project_fingerprint
            .as_ref()
            .and_then(|id| fingerprints.get(id))
            .cloned()
            .or_else(|| {
                row.project_root
                    .map(|path| path.to_string_lossy().into_owned())
            })
            .filter(|path| !path.is_empty());
        let group = groups.entry(root.clone()).or_insert_with(|| Group {
            label: root
                .as_ref()
                .and_then(|root| root.split(['/', '\\']).rfind(|part| !part.is_empty()))
                .unwrap_or_else(|| root.as_deref().unwrap_or("No project"))
                .to_owned(),
            record: None,
            sessions: Vec::new(),
        });
        group.sessions.push(ProjectSessionEntry {
            id: SessionId(row.id),
            title: row.title.chars().take(TITLE_CHARS).collect(),
            kind: match row.kind {
                DirectorySessionKind::Native => ProjectSessionKind::Native,
                DirectorySessionKind::Legacy => ProjectSessionKind::Legacy,
            },
            updated_at: row.updated_at,
            available: row.available,
            cleanup_pending: row.cleanup_pending,
            preview: None,
            goal: None,
        });
    }
    groups
}

fn matches_group(root: Option<&str>, group: &Group, search: &str) -> bool {
    search.is_empty()
        || group.label.to_lowercase().contains(search)
        || root.is_some_and(|root| root.to_lowercase().contains(search))
}

impl Group {
    fn matching(&self, root: Option<&str>, search: &str) -> Vec<&ProjectSessionEntry> {
        let all = matches_group(root, self, search);
        self.sessions
            .iter()
            .filter(|row| {
                all || row.title.to_lowercase().contains(search)
                    || row.id.to_string().contains(search)
            })
            .collect()
    }
}

fn pinned(group: &Group) -> bool {
    group.record.as_ref().is_some_and(|record| record.pinned)
}

fn sort(rows: &mut [&ProjectSessionEntry], mode: ProjectSessionSort) {
    rows.sort_unstable_by(|left, right| {
        let order = match mode {
            ProjectSessionSort::NewestFirst => right.updated_at.cmp(&left.updated_at),
            ProjectSessionSort::OldestFirst => match (left.updated_at, right.updated_at) {
                (Some(left), Some(right)) => left.cmp(&right),
                _ => right.updated_at.is_some().cmp(&left.updated_at.is_some()),
            },
            ProjectSessionSort::NameAscending => {
                left.title.to_lowercase().cmp(&right.title.to_lowercase())
            }
        };
        order
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.id.0.cmp(&right.id.0))
            .then_with(|| {
                (left.kind == ProjectSessionKind::Legacy)
                    .cmp(&(right.kind == ProjectSessionKind::Legacy))
            })
    });
}

fn check_offset(offset: usize, total: usize) -> Result<(), JsonRpcError> {
    if offset != 0 && offset >= total {
        return Err(JsonRpcError::invalid_params(
            "Session directory cursor is outside the snapshot",
        ));
    }
    Ok(())
}

fn pack<T: Serialize>(entries: impl Iterator<Item = T>) -> Result<Vec<T>, JsonRpcError> {
    let mut available = PAGE_ROW_BYTES;
    let mut page = Vec::new();
    for entry in entries {
        let bytes = serde_json::to_vec(&entry).map_err(encode_error)?.len() + 1;
        if bytes > available {
            if page.is_empty() {
                return Err(JsonRpcError::application(
                    "Directory entry exceeds its page byte budget",
                ));
            }
            break;
        }
        available -= bytes;
        page.push(entry);
    }
    Ok(page)
}

fn encode_error(_: serde_json::Error) -> JsonRpcError {
    JsonRpcError::internal("Session directory could not be encoded")
}

fn read_error(error: io::Error) -> JsonRpcError {
    JsonRpcError::application(match error.kind() {
        io::ErrorKind::WouldBlock => "Session directory reader is busy; retry",
        io::ErrorKind::InvalidData => {
            "Session directory exceeds its budget or uses an unsupported format"
        }
        _ => "Session directory is unavailable",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn entry(
        id: u128,
        kind: ProjectSessionKind,
        available: bool,
        seconds: i64,
    ) -> ProjectSessionEntry {
        ProjectSessionEntry {
            id: SessionId(Uuid::from_u128(id)),
            kind,
            title: format!("s{id}"),
            updated_at: chrono::Utc.timestamp_opt(seconds, 0).single(),
            available,
            cleanup_pending: false,
            preview: None,
            goal: None,
        }
    }

    #[test]
    fn a_preview_is_masked_and_keeps_the_end_of_the_text() {
        let text = format!(
            "{} deploy with API_KEY=abc123 and sk-abcdefghijklmnop1234567890 now",
            "word ".repeat(400)
        );
        let shown = shown_preview(&text);
        assert!(shown.chars().count() <= PREVIEW_CHARS);
        assert!(shown.ends_with(" now"), "{shown}");
        for secret in ["abc123", "abcdefghijklmnop"] {
            assert!(!shown.contains(secret), "{secret} in {shown}");
        }
        assert!(shown.contains(&format!("API_KEY={}", atman_runtime::presentation::HIDDEN)));
        assert_eq!(shown_preview("  short   text "), "short text");
    }

    #[test]
    fn known_previews_fill_native_available_rows_and_report_the_rest() {
        let directory = SessionDirectory::new(std::env::temp_dir());
        let mut rows = vec![
            entry(1, ProjectSessionKind::Native, true, 100),
            entry(2, ProjectSessionKind::Native, true, 100),
            entry(3, ProjectSessionKind::Legacy, true, 100),
            entry(4, ProjectSessionKind::Native, false, 100),
            entry(5, ProjectSessionKind::Native, true, 100),
        ];
        {
            let mut known = directory.previews.lock().unwrap();
            known.insert((rows[0].id.0, rows[0].updated_at), Some("tail one".into()));
            // Known to have no output yet: nothing to read, nothing to show.
            known.insert((rows[1].id.0, rows[1].updated_at), None);
            // The same Session with another activity time is another key.
            known.insert(
                (rows[4].id.0, chrono::Utc.timestamp_opt(99, 0).single()),
                Some("old".into()),
            );
        }
        let mut listed: Vec<_> = rows.iter_mut().collect();
        let missing = directory.known_previews(&mut listed);
        assert_eq!(
            missing.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            vec![4]
        );
        assert_eq!(rows[0].preview.as_deref(), Some("tail one"));
        assert!(rows[1..].iter().all(|row| row.preview.is_none()));
    }

    #[tokio::test]
    async fn a_read_that_misses_the_deadline_is_dropped_and_the_rest_are_kept() {
        let stuck = Uuid::from_u128(2);
        let wanted = (1..=6)
            .map(|id| (id as usize, Uuid::from_u128(id)))
            .collect();
        // The outer timeout turns "waits for the stuck read forever" into a failure, not a hang.
        let started = Instant::now();
        let answers = tokio::time::timeout(
            Duration::from_secs(5),
            read_within(wanted, Duration::from_millis(100), 4, |id| async move {
                if id == stuck {
                    std::future::pending::<()>().await;
                }
                id.as_u128()
            }),
        )
        .await
        .expect("a stuck read must not hold the answer");
        assert!(started.elapsed() < Duration::from_secs(2));
        let mut done: Vec<_> = answers.into_iter().collect();
        done.sort();
        assert_eq!(
            done,
            vec![(1, 1), (3, 3), (4, 4), (5, 5), (6, 6)],
            "every Session but the stuck one answers"
        );
    }

    #[test]
    fn a_row_without_a_preview_has_no_preview_field() {
        let wire = serde_json::to_value(entry(1, ProjectSessionKind::Native, true, 1)).unwrap();
        assert!(wire.get("preview").is_none());
    }
}
