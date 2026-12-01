//! Shared display projection for original legacy logs and imported immutable archives.

use std::{collections::BTreeMap, fs::File, io, path::Path};

use uuid::Uuid;

use super::{FlowRecord, FlowTranscript};
use crate::{
    TranscriptEntry,
    event::{Event, EventEnvelope},
    event_log::{
        legacy::{self, LegacyFlowKey, LegacyInspection, LegacySource},
        reader::ReplayRecord,
        replay::FlowOwnership,
    },
    flow_store::{history::LegacyHistoryRecord, view::FlowContentSummary},
    projection::message_window::{MessageProjection, project_transcript_records},
};

pub struct HistorySeed {
    pub source: crate::flow_store::history::LegacyArchive,
    pub transcript: ArchiveTranscript,
    pub verify_source: bool,
}

impl HistorySeed {
    pub fn prepare(
        &self,
    ) -> anyhow::Result<(
        tempfile::TempDir,
        Vec<crate::tools::tool_output::OutputSource>,
    )> {
        let staging = tempfile::Builder::new()
            .prefix("atman-history-outputs-")
            .tempdir()?;
        let outputs = self
            .transcript
            .outputs
            .capture_archived_references(&self.transcript.context, staging.path())?;
        // A source edit during asset capture cannot silently change the selected history.
        if self.verify_source {
            self.source.source.verify()?;
        }
        Ok((staging, outputs))
    }
}

pub struct ArchiveTranscript {
    pub entries: Vec<TranscriptEntry>,
    /// The retained model window, including committed compaction and attachment degradation.
    pub context: Vec<crate::message::Message>,
    pub outputs: crate::tools::tool_output::OutputStore,
    /// Records which cannot participate in typed replay, retained for inspection by source line.
    pub unparsed: Vec<LegacyHistoryRecord>,
}

/// A validated directory of the original legacy log. Discovery and reading never migrate data or acquire execution ownership.
pub struct LegacyHistory {
    inspection: LegacyInspection,
}

/// Immutable display snapshot with a source identity, not an executable instance address or journal cursor.
pub struct LegacyFlowView {
    session_id: Uuid,
    source: LegacySource,
    owner: LegacyFlowKey,
    records: u64,
    transcript: ArchiveTranscript,
}

impl LegacyHistory {
    pub fn inspect(path: &Path, session_id: Uuid) -> io::Result<Self> {
        Ok(Self {
            inspection: legacy::inspect(path, session_id)?,
        })
    }

    pub fn inspection(&self) -> &LegacyInspection {
        &self.inspection
    }

    pub fn flows(&self) -> Vec<LegacyFlowKey> {
        self.inspection.grouped().into_keys().collect()
    }

    /// Read one ownership partition. A changed source invalidates the directory; callers must explicitly inspect again before publishing a new snapshot.
    pub fn read_flow(&self, owner: &LegacyFlowKey) -> io::Result<LegacyFlowView> {
        let groups = self.inspection.grouped();
        let records = groups.get(owner).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "legacy flow is not in this source")
        })?;
        self.inspection.source.verify()?;
        let mut file = File::open(&self.inspection.source.path)?;
        let mut transcript = project_records(records.iter().map(|record| {
            Ok(LegacyHistoryRecord::new(
                (*record).clone(),
                &record.read(&mut file, self.inspection.source.bytes)?,
            ))
        }))?;
        self.inspection.source.verify()?;
        transcript.outputs = crate::tools::tool_output::OutputStore::at(
            self.inspection
                .source
                .path
                .parent()
                .ok_or_else(|| io::Error::other("legacy source has no directory"))?,
        );
        Ok(LegacyFlowView {
            session_id: self.inspection.session_id,
            source: self.inspection.source.clone(),
            owner: owner.clone(),
            records: records.len() as u64,
            transcript,
        })
    }
}

impl LegacyFlowView {
    pub fn into_transcript(self) -> ArchiveTranscript {
        self.transcript
    }
    pub fn continuation_source(&self) -> crate::flow_store::history::LegacyArchive {
        crate::flow_store::history::LegacyArchive {
            session_id: self.session_id,
            source: self.source.clone(),
            owner: self.owner.clone(),
            records: self.records,
        }
    }
    pub fn session_id(&self) -> Uuid {
        self.session_id
    }
    pub fn source(&self) -> &LegacySource {
        &self.source
    }
    pub fn owner(&self) -> &LegacyFlowKey {
        &self.owner
    }
    pub fn transcript(&self) -> &ArchiveTranscript {
        &self.transcript
    }
}

impl FlowTranscript {
    /// Reuse legacy presentation semantics after durable ownership partitioning. Spawned runs in this archive belong to this view; they are not hidden again as nested agents. Missing timestamps stay absent, and unknown records are retained separately.
    pub fn archived_transcript(&self) -> io::Result<ArchiveTranscript> {
        let Some(FlowContentSummary::History(archive)) = self.content() else {
            return Err(io::Error::other("transcript is not an archive"));
        };
        if self.entries().len() as u64 != archive.records {
            return Err(io::Error::other("archive is incomplete"));
        }
        project_records(self.entries().iter().map(|entry| {
            let FlowRecord::Legacy(record) = &entry.record else {
                return Err(io::Error::other("archive contains execution records"));
            };
            Ok((**record).clone())
        }))
    }
}

fn project_records(
    records: impl IntoIterator<Item = io::Result<LegacyHistoryRecord>>,
) -> io::Result<ArchiveTranscript> {
    let mut projected = Vec::new();
    let mut unparsed = Vec::new();
    let mut ownership = FlowOwnership::default();
    let mut outputs = BTreeMap::new();
    for record in records {
        let record = record?;
        let source = &record.source;
        let parsed = source.sequence.zip(record.project_event()?);
        for (id, content) in &record.outputs {
            if outputs
                .insert(id.clone(), content.clone())
                .is_some_and(|previous| previous != *content)
            {
                return Err(io::Error::other("conflicting retained output contents"));
            }
        }
        let Some((seq, mut event)) = parsed else {
            unparsed.push(record);
            continue;
        };
        if let Event::FlowStart {
            run_id, spawned, ..
        } = &mut event
        {
            ownership.known.insert(run_id.clone());
            // Raw lineage remains unchanged in the retained record.
            *spawned = false;
        }
        projected.push(ReplayRecord {
            envelope: EventEnvelope {
                seq,
                // The display reducer reads persisted_ts, never this required wire field.
                ts: source.timestamp.unwrap_or(chrono::DateTime::UNIX_EPOCH),
                event,
            },
            persisted_ts: source.timestamp,
        });
    }
    let entries = project_transcript_records(&projected, &ownership);
    let envelopes = projected
        .into_iter()
        .map(|record| record.envelope)
        .collect::<Vec<_>>();
    Ok(ArchiveTranscript {
        entries,
        context: envelopes.as_slice().to_messages(),
        outputs: crate::tools::tool_output::OutputStore::retained(outputs)
            .map_err(io::Error::other)?,
        unparsed,
    })
}

/// The original log and a previously retained archive use the same continuation seed.
pub enum HistoricalSource {
    Original(Uuid, Option<LegacyFlowKey>),
    Archive(Uuid, Option<crate::flow_store::FlowInstanceId>),
}

pub enum HistoricalProject {
    Original(Option<std::path::PathBuf>),
    Retained(Option<crate::storage::ProjectContext>),
}

impl HistoricalProject {
    pub fn resolve(
        self,
        config: &crate::config_hub::ConfigHub,
        data: &Path,
    ) -> anyhow::Result<Option<crate::storage::ProjectContext>> {
        match self {
            Self::Original(path) => path
                .as_deref()
                .map(|path| crate::storage::ProjectContext::resolve(config, path, data))
                .transpose(),
            Self::Retained(project) => Ok(project),
        }
    }
}

pub struct HistoricalSelection {
    pub title: String,
    pub project: HistoricalProject,
    pub partitions: Vec<(LegacyFlowKey, u64)>,
    pub seed: HistorySeed,
}

impl HistoricalSelection {
    /// Select and project on the shared storage readers. Retire unread results there if navigation changes.
    pub async fn read<T: Send + 'static>(
        data: std::path::PathBuf,
        source: HistoricalSource,
        project: impl FnOnce(Self) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        crate::read_work::capture(move || project(Self::select(&data, source)?))
            .await
            .map_err(anyhow::Error::msg)?
    }

    fn select(data: &Path, source: HistoricalSource) -> anyhow::Result<Self> {
        use anyhow::Context;
        match source {
            HistoricalSource::Original(session, owner) => {
                let directory = data.join("sessions").join(session.to_string());
                let history = LegacyHistory::inspect(&directory.join("events.jsonl"), session)?;
                let groups = history.inspection().grouped();
                let owner = owner.unwrap_or_else(|| {
                    groups
                        .iter()
                        .find(|(_, records)| !records.is_empty())
                        .map(|(key, _)| key.clone())
                        .unwrap_or(LegacyFlowKey::Default)
                });
                let partitions = groups
                    .into_iter()
                    .map(|(key, records)| (key, records.len() as u64))
                    .collect();
                let view = history.read_flow(&owner)?;
                let meta = crate::session_meta::SessionMeta::load(&directory);
                let title = meta
                    .as_ref()
                    .and_then(|m| m.title.clone())
                    .unwrap_or_else(|| "Historical session".into());
                let project = HistoricalProject::Original(meta.and_then(|m| m.project_root));
                Ok(Self {
                    title,
                    project,
                    partitions,
                    seed: HistorySeed {
                        source: view.continuation_source(),
                        transcript: view.into_transcript(),
                        verify_source: true,
                    },
                })
            }
            HistoricalSource::Archive(session, instance) => {
                let read = crate::flow_store::RuntimeStore::inspect_session(data, session)?;
                let instance = instance
                    .or_else(|| read.projection.default_flow.clone())
                    .context("Archive has no default partition")?;
                let row = read
                    .projection
                    .flows
                    .iter()
                    .find(|row| row.id == instance)
                    .context("Archive partition is missing")?;
                let view = read
                    .archived_view(&instance)?
                    .context("This Flow is not an immutable history archive")?;
                let transcript = view.transcript();
                let Some(crate::flow_store::view::FlowContentSummary::History(source)) =
                    transcript.content()
                else {
                    anyhow::bail!("History source is unavailable")
                };
                Ok(Self {
                    title: read
                        .projection
                        .title
                        .unwrap_or_else(|| "Historical session".into()),
                    project: HistoricalProject::Retained(row.project.clone()),
                    partitions: vec![(source.owner.clone(), source.records)],
                    seed: HistorySeed {
                        source: source.clone(),
                        transcript: transcript.archived_transcript()?,
                        verify_source: false,
                    },
                })
            }
        }
    }
}
