//! Work-fold state shared by every flow document view.

use super::FlowViewModel;
use crate::app::OutputItem;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub(crate) struct WorkFoldState {
    pub(crate) start_id: u64,
    pub(crate) end_id: u64,
    pub(crate) member_count: usize,
    pub(crate) completed_steps: usize,
    pub(crate) total_steps: usize,
    pub(crate) title: String,
    pub(crate) stats: String,
    pub(crate) from_visible: f32,
    pub(crate) target_visible: f32,
    pub(crate) started_at: Instant,
    pub(crate) duration: Duration,
}

impl WorkFoldState {
    fn animation_duration(member_count: usize) -> Duration {
        Duration::from_millis((400 + member_count as u64 * 40).clamp(400, 700))
    }

    pub(crate) fn visibility(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.target_visible;
        }
        let progress = (now.saturating_duration_since(self.started_at).as_secs_f32()
            / self.duration.as_secs_f32())
        .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        (self.from_visible + (self.target_visible - self.from_visible) * eased)
            .clamp(0.0, self.member_count as f32)
    }

    pub(crate) fn is_expanded(&self) -> bool {
        self.target_visible > 0.0
    }

    pub(crate) fn is_animating(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started_at) < self.duration
            && (self.from_visible - self.target_visible).abs() > f32::EPSILON
    }

    pub(crate) fn toggle(&mut self, now: Instant) {
        let current = self.visibility(now);
        self.from_visible = current;
        self.target_visible = if self.is_expanded() {
            0.0
        } else {
            self.member_count as f32
        };
        self.started_at = now;
        self.duration = Self::animation_duration(self.member_count);
    }
}

impl FlowViewModel {
    pub(crate) fn work_fold_animates(&self) -> bool {
        let now = Instant::now();
        self.work_folds.iter().any(|fold| fold.is_animating(now))
    }

    #[cfg(test)]
    pub(crate) fn restore_messages(
        &mut self,
        revision: crate::app::OutputRevision,
        messages: &[atman_runtime::message::Message],
        output_store: Option<&atman_runtime::tools::tool_output::OutputStore>,
    ) {
        if self.document.source_revision
            != Some(super::MessageVersion::Revision(
                revision.id,
                revision.semantic,
            ))
        {
            self.restore_prepared_messages(crate::history::PreparedMessages::capture(
                revision,
                messages,
                output_store,
            ));
        }
    }

    pub(crate) fn restore_prepared_messages(
        &mut self,
        prepared: crate::history::PreparedMessages,
    ) -> (Vec<OutputItem>, Vec<std::sync::Arc<OutputItem>>) {
        let crate::history::PreparedMessages {
            revision,
            source,
            items,
            final_keys,
        } = prepared;
        debug_assert!(match &source {
            super::MessageVersion::Revision(id, semantic) =>
                *id == revision.id && *semantic == revision.semantic,
            super::MessageVersion::Shared(id, _) => *id == revision.id,
        });
        if self.document.source_revision.as_ref() == Some(&source) {
            return (items, Vec::new());
        }
        let fold_states = self
            .work_folds
            .iter()
            .map(|fold| (fold.start_id, fold.is_expanded()))
            .collect::<HashMap<_, _>>();
        let expanded = self
            .legacy_fold_bindings
            .iter()
            .filter_map(|(key, id)| fold_states.get(id).map(|expanded| (key.clone(), *expanded)))
            .collect::<HashMap<_, _>>();
        let retired = self.document.restore_items(source, items);
        self.work_folds.clear();
        self.legacy_fold_bindings.clear();
        let mut keys = final_keys.into_iter();
        let mut start = 0;
        let mut markers = Vec::new();
        for (index, item) in self.document.iter().enumerate() {
            match item {
                OutputItem::UserTurn { .. } => start = index + 1,
                OutputItem::WorkFoldMarker {
                    start_index,
                    summary,
                } => {
                    if let Some(key) = keys.next() {
                        markers.push((key, start_index.unwrap_or(start), index, summary.clone()));
                    }
                    start = index + 2;
                }
                _ => {}
            }
        }
        for (key, start, end, summary) in markers {
            if let Some(id) = self.upsert_work_fold(start..end, summary.as_deref(), true) {
                if expanded.get(&key) == Some(&true)
                    && let Some(fold) = self.work_folds.last_mut()
                {
                    fold.toggle(Instant::now());
                }
                self.legacy_fold_bindings.insert(key, id);
            }
        }
        retired
    }

    pub(crate) fn upsert_work_fold(
        &mut self,
        work: std::ops::Range<usize>,
        summary: Option<&str>,
        restored: bool,
    ) -> Option<u64> {
        if work.start >= work.end {
            return None;
        }
        // Split around pinned inline interactive cards so they stay visible and clickable
        // directly in the document stream instead of being hidden inside a collapsed WorkFold.
        let mut first_id = None;
        let mut seg_start: Option<usize> = None;
        let end = work.end.min(self.document.len());
        for idx in work.start..end {
            let pinned = self
                .document
                .get(idx)
                .is_some_and(OutputItem::is_pinned_inline);
            if pinned {
                if let Some(start) = seg_start.take() {
                    if let Some(id) = self.upsert_work_fold_segment(start..idx, summary, restored)
                        && first_id.is_none()
                    {
                        first_id = Some(id);
                    }
                }
            } else if seg_start.is_none() {
                seg_start = Some(idx);
            }
        }
        if let Some(start) = seg_start {
            if let Some(id) = self.upsert_work_fold_segment(start..end, summary, restored)
                && first_id.is_none()
            {
                first_id = Some(id);
            }
        }
        first_id
    }

    fn upsert_work_fold_segment(
        &mut self,
        work: std::ops::Range<usize>,
        summary: Option<&str>,
        restored: bool,
    ) -> Option<u64> {
        let start_index = work.start;
        let end_index = work.end.checked_sub(1)?;
        if start_index > end_index {
            return None;
        }
        let start_id = self.document.revisions().get(start_index)?.id;
        let end_id = self.document.revisions().get(end_index)?.id;
        let member_count = end_index - start_index + 1;
        let (completed_steps, total_steps, title, stats) =
            self.work_fold_metadata(start_index, end_index, summary);
        if let Some(fold) = self
            .work_folds
            .iter_mut()
            .find(|fold| fold.start_id == start_id)
        {
            // Publication can replace preview rows with a different member count.
            // Preserve the transition's progress and deadline across that handoff.
            let scale = member_count as f32 / fold.member_count as f32;
            fold.from_visible *= scale;
            fold.target_visible *= scale;
            fold.end_id = end_id;
            fold.member_count = member_count;
            fold.completed_steps = completed_steps;
            fold.total_steps = total_steps;
            fold.title = title;
            fold.stats = stats;
            return Some(start_id);
        }
        self.work_folds.push(WorkFoldState {
            start_id,
            end_id,
            member_count,
            completed_steps,
            total_steps,
            title,
            stats,
            from_visible: if restored { 0.0 } else { member_count as f32 },
            target_visible: 0.0,
            started_at: Instant::now(),
            duration: if restored {
                Duration::ZERO
            } else {
                WorkFoldState::animation_duration(member_count)
            },
        });
        Some(start_id)
    }

    fn work_fold_metadata(
        &self,
        start_index: usize,
        end_index: usize,
        summary: Option<&str>,
    ) -> (usize, usize, String, String) {
        let mut call_ids = HashSet::new();
        let mut intents = Vec::new();
        let mut files = HashSet::new();
        let mut insertions = 0usize;
        let mut deletions = 0usize;
        for (offset, item) in self
            .document
            .iter()
            .skip(start_index)
            .take(end_index - start_index + 1)
            .enumerate()
        {
            let OutputItem::ToolDispatch { calls } = item else {
                continue;
            };
            for call in calls {
                call_ids.insert((offset, call.id.clone()));
                if !call.intent.trim().is_empty()
                    && call.intent != call.tool
                    && !intents.iter().any(|intent| intent == &call.intent)
                    && intents.len() < 3
                {
                    intents.push(call.intent.clone());
                }
                if let Some((path, metrics)) = &call.applied_edit {
                    files.insert(path.clone());
                    insertions = insertions.saturating_add(metrics.insertions);
                    deletions = deletions.saturating_add(metrics.deletions);
                }
            }
        }
        let title = atman_runtime::message::ToolCallIntent::new(summary.unwrap_or_default())
            .map(|summary| summary.as_str().to_owned())
            .unwrap_or_else(|| {
                if intents.is_empty() {
                    "Completed internal work.".to_owned()
                } else {
                    intents.join(" · ")
                }
            });
        let total_steps = call_ids.len().max(1);
        let file_count = files.len();
        let mut stats = Vec::new();
        if file_count > 0 {
            stats.push(format!("{file_count} files"));
        }
        if insertions > 0 || deletions > 0 {
            stats.push(format!("+{insertions} −{deletions}"));
        }
        (total_steps, total_steps, title, stats.join(" · "))
    }

    pub fn toggle_work_fold(&mut self, group_key: &str) -> bool {
        let Some(id) = group_key
            .strip_prefix(crate::output::WORK_FOLD_REGION_PREFIX)
            .and_then(|value| value.parse::<u64>().ok())
        else {
            return false;
        };
        let Some(fold) = self.work_folds.iter_mut().find(|fold| fold.start_id == id) else {
            return false;
        };
        fold.toggle(Instant::now());
        self.work_disclosures
            .insert(fold.start_id, fold.is_expanded());
        true
    }

    pub fn toggle_latest_work_fold(&mut self) -> bool {
        let Some(fold) = self.work_folds.last_mut() else {
            return false;
        };
        fold.toggle(Instant::now());
        self.work_disclosures
            .insert(fold.start_id, fold.is_expanded());
        true
    }

    pub(crate) fn collapse_work_fold(&mut self, start_id: Option<u64>) -> bool {
        let Some(start_id) = start_id else {
            return false;
        };
        let Some(fold) = self
            .work_folds
            .iter_mut()
            .find(|fold| fold.start_id == start_id)
        else {
            return false;
        };
        if !fold.is_expanded() {
            return false;
        }
        fold.toggle(Instant::now());
        if let Some(expanded) = self.work_disclosures.get_mut(&fold.start_id) {
            *expanded = fold.is_expanded();
        }
        true
    }

    pub(crate) fn work_fold_projections(
        &self,
        hovered: Option<&str>,
    ) -> Vec<crate::output::WorkFoldProjection> {
        self.work_fold_projections_at(hovered, Instant::now())
    }

    fn work_fold_projections_at(
        &self,
        hovered: Option<&str>,
        now: Instant,
    ) -> Vec<crate::output::WorkFoldProjection> {
        self.work_folds
            .iter()
            .filter_map(|fold| {
                let start_index = self.document.index_by_id(fold.start_id)?;
                let end_index = self.document.index_by_id(fold.end_id)?;
                let visibility = fold.visibility(now);
                let visible_members = visibility.ceil() as usize;
                let fraction = visibility.fract();
                Some(crate::output::WorkFoldProjection {
                    key: fold.start_id,
                    start_index,
                    end_index,
                    visible_members,
                    total_members: fold.member_count,
                    // Every nonzero remainder must stay clipped, including the
                    // final float step before zero. An epsilon gap restores the full body.
                    boundary_member: (fraction > 0.0).then(|| visible_members.saturating_sub(1)),
                    boundary_fraction: (fraction * f32::from(u16::MAX)).ceil() as u16,
                    boundary_level: (fraction * 3.0).ceil().clamp(1.0, 3.0) as u8,
                    completed_steps: fold.completed_steps,
                    total_steps: fold.total_steps,
                    expanded: fold.is_expanded(),
                    animating: fold.is_animating(now),
                    hovered: hovered.is_some_and(|key| {
                        key == format!(
                            "{}{}",
                            crate::output::WORK_FOLD_REGION_PREFIX,
                            fold.start_id
                        )
                    }),
                    title: fold.title.clone(),
                    stats: fold.stats.clone(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_fold_projection_keeps_the_last_nonzero_step_clipped() {
        let mut model = FlowViewModel::default();
        model.document.push(OutputItem::AssistantMd {
            md: "Tall body\n".repeat(40),
            streaming: false,
            retried: false,
        });
        model.upsert_work_fold(0..1, None, false).unwrap();
        let start = model.work_folds[0].started_at;
        let duration = model.work_folds[0].duration;
        let mut saw_epsilon = false;
        for micros in (0..=duration.as_micros() as u64).step_by(25) {
            let now = start + Duration::from_micros(micros);
            let visibility = model.work_folds[0].visibility(now);
            let projection = &model.work_fold_projections_at(None, now)[0];
            if visibility > 0.0 && visibility < 1.0 {
                assert_eq!(projection.visible_members, 1);
                assert_eq!(projection.boundary_member, Some(0));
                assert!(projection.boundary_fraction > 0);
                saw_epsilon |= visibility <= f32::EPSILON;
            }
        }
        assert!(saw_epsilon, "exercise the final float step before zero");
        let projection = &model.work_fold_projections_at(None, start + duration)[0];
        assert_eq!(projection.visible_members, 0);
        assert_eq!(projection.boundary_member, None);
    }

    #[test]
    fn work_fold_splits_around_pinned_interactive_card() {
        let mut model = FlowViewModel::default();
        model.document.push(OutputItem::AssistantMd {
            md: "Step 1".into(),
            streaming: false,
            retried: false,
        });
        model
            .document
            .push(OutputItem::InteractiveCard(std::sync::Arc::new(
                crate::inline_widget::InteractiveCardSpec {
                    project_id: Some("p".into()),
                    topic_id: "t".into(),
                    block_id: Some("b".into()),
                    call_id: None,
                    title: "Control".into(),
                    kind: "markdown".into(),
                    widgets: Vec::new(),
                    controls: Vec::new(),
                },
            )));
        model.document.push(OutputItem::AssistantMd {
            md: "Step 2".into(),
            streaming: false,
            retried: false,
        });
        model.upsert_work_fold(0..3, Some("Work"), true).unwrap();
        let projections = model.work_fold_projections(None);
        assert_eq!(projections.len(), 2);
        assert_eq!(
            (projections[0].start_index, projections[0].end_index),
            (0, 0)
        );
        assert_eq!(
            (projections[1].start_index, projections[1].end_index),
            (2, 2)
        );
    }
}
