//! Document-stream inline interactive widget state, action encoding, and tracked submission.

use std::cell::RefCell;
use std::collections::HashMap;

use atman_runtime::preview_store::{
    PreviewControlField, PreviewControlSpec, PreviewFieldKind, PreviewWidgetSpec,
    validate_preview_interaction,
};
use serde_json::{Map, Value};

use crate::control::ControlTicket;

pub const INLINE_WIDGET_REGION_PREFIX: &str = "__inline_widget__:";
pub const QUICK_SUBMIT_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(450);

#[derive(Default)]
struct RenderSnapshot {
    store: InlineWidgetStore,
    focused: Option<(usize, String)>,
}

thread_local! {
    static ACTIVE_RENDER_SNAPSHOT: RefCell<Option<RenderSnapshot>> = const { RefCell::new(None) };
}

struct RenderScopeGuard {
    previous: Option<RenderSnapshot>,
}

impl Drop for RenderScopeGuard {
    fn drop(&mut self) {
        ACTIVE_RENDER_SNAPSHOT.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

/// Bind the current `InlineWidgetStore` and focused control for synchronous document rendering,
/// mirroring `Theme::with` without altering `RenderCtx` across external callers.
pub(crate) fn with_render_state<T>(
    store: &InlineWidgetStore,
    focused: Option<&(usize, String)>,
    render: impl FnOnce() -> T,
) -> T {
    let snapshot = RenderSnapshot {
        store: store.clone(),
        focused: focused.cloned(),
    };
    let previous = ACTIVE_RENDER_SNAPSHOT.with(|slot| slot.borrow_mut().replace(snapshot));
    let _guard = RenderScopeGuard { previous };
    render()
}

pub(crate) fn with_active_render_state<T>(
    f: impl FnOnce(&InlineWidgetStore, Option<&(usize, String)>) -> T,
) -> T {
    ACTIVE_RENDER_SNAPSHOT.with(|slot| {
        let borrowed = slot.borrow();
        if let Some(snap) = borrowed.as_ref() {
            f(&snap.store, snap.focused.as_ref())
        } else {
            let empty = InlineWidgetStore::default();
            f(&empty, None)
        }
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct InteractiveCardSpec {
    pub project_id: Option<String>,
    pub topic_id: String,
    pub block_id: Option<String>,
    pub call_id: Option<String>,
    pub title: String,
    pub kind: String,
    pub widgets: Vec<PreviewWidgetSpec>,
    pub controls: Vec<PreviewControlSpec>,
}

impl InteractiveCardSpec {
    pub fn card_key(&self) -> String {
        if let (Some(pid), Some(bid)) = (self.project_id.as_deref(), self.block_id.as_deref()) {
            return format!("{pid}:{}:{bid}", self.topic_id);
        }
        if let Some(call_id) = self.call_id.as_deref() {
            return format!("call:{call_id}");
        }
        format!("topic:{}:{}", self.topic_id, self.title)
    }

    pub fn quick_control_indices(&self) -> Vec<usize> {
        self.controls
            .iter()
            .enumerate()
            .filter_map(|(idx, ctrl)| {
                let is_mermaid_click = self.kind == "mermaid" && ctrl.action == "node_click";
                (ctrl.fields.is_empty() && !is_mermaid_click).then_some(idx)
            })
            .collect()
    }

    pub fn form_control_indices(&self) -> Vec<usize> {
        self.controls
            .iter()
            .enumerate()
            .filter_map(|(idx, ctrl)| (!ctrl.fields.is_empty()).then_some(idx))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineControlAction {
    OpenForm,
    QuickSubmit {
        ctrl_idx: usize,
    },
    SelectTab {
        ctrl_idx: usize,
    },
    ToggleConfirm {
        ctrl_idx: usize,
        field_idx: usize,
    },
    SelectSingle {
        ctrl_idx: usize,
        field_idx: usize,
        opt_idx: usize,
    },
    ToggleMulti {
        ctrl_idx: usize,
        field_idx: usize,
        opt_idx: usize,
    },
    StepNumber {
        ctrl_idx: usize,
        field_idx: usize,
        delta_sign: i8,
    },
    SetNumber {
        ctrl_idx: usize,
        field_idx: usize,
        step_idx: usize,
    },
    EditText {
        ctrl_idx: usize,
        field_idx: usize,
    },
    SubmitForm {
        ctrl_idx: usize,
    },
}

impl InlineControlAction {
    pub fn to_region_key(&self) -> String {
        match *self {
            Self::OpenForm => format!("{INLINE_WIDGET_REGION_PREFIX}form"),
            Self::QuickSubmit { ctrl_idx } => format!("{INLINE_WIDGET_REGION_PREFIX}q:{ctrl_idx}"),
            Self::SelectTab { ctrl_idx } => format!("{INLINE_WIDGET_REGION_PREFIX}t:{ctrl_idx}"),
            Self::ToggleConfirm {
                ctrl_idx,
                field_idx,
            } => format!("{INLINE_WIDGET_REGION_PREFIX}c:{ctrl_idx}:{field_idx}"),
            Self::SelectSingle {
                ctrl_idx,
                field_idx,
                opt_idx,
            } => format!("{INLINE_WIDGET_REGION_PREFIX}s:{ctrl_idx}:{field_idx}:{opt_idx}"),
            Self::ToggleMulti {
                ctrl_idx,
                field_idx,
                opt_idx,
            } => format!("{INLINE_WIDGET_REGION_PREFIX}m:{ctrl_idx}:{field_idx}:{opt_idx}"),
            Self::StepNumber {
                ctrl_idx,
                field_idx,
                delta_sign,
            } => {
                let dir = if delta_sign < 0 { "dec" } else { "inc" };
                format!("{INLINE_WIDGET_REGION_PREFIX}n:{ctrl_idx}:{field_idx}:{dir}")
            }
            Self::SetNumber {
                ctrl_idx,
                field_idx,
                step_idx,
            } => format!("{INLINE_WIDGET_REGION_PREFIX}p:{ctrl_idx}:{field_idx}:{step_idx}"),
            Self::EditText {
                ctrl_idx,
                field_idx,
            } => format!("{INLINE_WIDGET_REGION_PREFIX}x:{ctrl_idx}:{field_idx}"),
            Self::SubmitForm { ctrl_idx } => format!("{INLINE_WIDGET_REGION_PREFIX}sub:{ctrl_idx}"),
        }
    }

    pub fn parse(path_key: &str) -> Option<Self> {
        let rest = path_key.strip_prefix(INLINE_WIDGET_REGION_PREFIX)?;
        if rest == "form" {
            return Some(Self::OpenForm);
        }
        let mut parts = rest.split(':');
        let tag = parts.next()?;
        let ctrl_idx = parts.next()?.parse::<usize>().ok()?;
        match tag {
            "q" => Some(Self::QuickSubmit { ctrl_idx }),
            "t" => Some(Self::SelectTab { ctrl_idx }),
            "sub" => Some(Self::SubmitForm { ctrl_idx }),
            "c" => {
                let field_idx = parts.next()?.parse::<usize>().ok()?;
                Some(Self::ToggleConfirm {
                    ctrl_idx,
                    field_idx,
                })
            }
            "x" => {
                let field_idx = parts.next()?.parse::<usize>().ok()?;
                Some(Self::EditText {
                    ctrl_idx,
                    field_idx,
                })
            }
            "s" => {
                let field_idx = parts.next()?.parse::<usize>().ok()?;
                let opt_idx = parts.next()?.parse::<usize>().ok()?;
                Some(Self::SelectSingle {
                    ctrl_idx,
                    field_idx,
                    opt_idx,
                })
            }
            "m" => {
                let field_idx = parts.next()?.parse::<usize>().ok()?;
                let opt_idx = parts.next()?.parse::<usize>().ok()?;
                Some(Self::ToggleMulti {
                    ctrl_idx,
                    field_idx,
                    opt_idx,
                })
            }
            "n" => {
                let field_idx = parts.next()?.parse::<usize>().ok()?;
                let dir = parts.next()?;
                let delta_sign = match dir {
                    "dec" => -1,
                    "inc" => 1,
                    _ => return None,
                };
                Some(Self::StepNumber {
                    ctrl_idx,
                    field_idx,
                    delta_sign,
                })
            }
            "p" => {
                let field_idx = parts.next()?.parse::<usize>().ok()?;
                let step_idx = parts.next()?.parse::<usize>().ok()?;
                Some(Self::SetNumber {
                    ctrl_idx,
                    field_idx,
                    step_idx,
                })
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSubmitStatus {
    Sending { action: String },
    Sent { action: String },
    Failed { action: String, error: String },
}

#[derive(Debug, Clone, Default)]
pub struct InlineCardState {
    pub active_form_ctrl: Option<usize>,
    pub values: HashMap<(usize, String), Value>,
    pub control_statuses: HashMap<usize, InlineSubmitStatus>,
    pub last_submitted_at: HashMap<usize, std::time::Instant>,
}

impl InlineCardState {
    fn clear_failed(&mut self, ctrl_idx: usize) {
        if matches!(
            self.control_statuses.get(&ctrl_idx),
            Some(InlineSubmitStatus::Failed { .. })
        ) {
            self.control_statuses.remove(&ctrl_idx);
        }
    }
}

#[derive(Debug, Clone)]
struct PendingInlineTicket {
    ticket: ControlTicket,
    card_key: Option<String>,
    ctrl_idx: usize,
    action: String,
}

#[derive(Debug, Clone, Default)]
pub struct InlineWidgetStore {
    cards: HashMap<String, InlineCardState>,
    pending_tickets: Vec<PendingInlineTicket>,
}

impl InlineWidgetStore {
    pub fn clear(&mut self) {
        self.cards.clear();
        self.pending_tickets.clear();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending_tickets.is_empty()
    }

    pub fn card_state(&self, card_key: &str) -> Option<&InlineCardState> {
        self.cards.get(card_key)
    }

    pub fn control_status(&self, card_key: &str, ctrl_idx: usize) -> Option<&InlineSubmitStatus> {
        self.cards
            .get(card_key)
            .and_then(|c| c.control_statuses.get(&ctrl_idx))
    }

    pub fn is_debounced(&self, card_key: &str, ctrl_idx: usize) -> bool {
        self.cards
            .get(card_key)
            .and_then(|c| c.last_submitted_at.get(&ctrl_idx))
            .is_some_and(|at| at.elapsed() < QUICK_SUBMIT_DEBOUNCE)
    }

    pub fn active_form_ctrl(&self, spec: &InteractiveCardSpec) -> Option<usize> {
        let form_indices = spec.form_control_indices();
        if form_indices.is_empty() {
            return None;
        }
        let key = spec.card_key();
        if let Some(saved) = self.cards.get(&key).and_then(|c| c.active_form_ctrl)
            && form_indices.contains(&saved)
        {
            return Some(saved);
        }
        form_indices.first().copied()
    }

    pub fn field_value(
        &self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
        field: &PreviewControlField,
    ) -> Value {
        let card_key = spec.card_key();
        if let Some(val) = self
            .cards
            .get(&card_key)
            .and_then(|c| c.values.get(&(ctrl_idx, field.name.clone())))
        {
            return val.clone();
        }
        default_field_value(field)
    }

    pub fn select_tab(&mut self, spec: &InteractiveCardSpec, ctrl_idx: usize) {
        let entry = self.cards.entry(spec.card_key()).or_default();
        entry.active_form_ctrl = Some(ctrl_idx);
        entry.clear_failed(ctrl_idx);
    }

    pub fn toggle_confirm(
        &mut self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
        field_idx: usize,
    ) -> bool {
        let Some(field) = spec
            .controls
            .get(ctrl_idx)
            .and_then(|c| c.fields.get(field_idx))
        else {
            return false;
        };
        let current = self
            .field_value(spec, ctrl_idx, field)
            .as_bool()
            .unwrap_or(false);
        let entry = self.cards.entry(spec.card_key()).or_default();
        entry
            .values
            .insert((ctrl_idx, field.name.clone()), Value::Bool(!current));
        entry.clear_failed(ctrl_idx);
        true
    }

    pub fn select_single(
        &mut self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
        field_idx: usize,
        opt_idx: usize,
    ) -> bool {
        let Some(field) = spec
            .controls
            .get(ctrl_idx)
            .and_then(|c| c.fields.get(field_idx))
        else {
            return false;
        };
        let PreviewFieldKind::SingleSelect { options, .. } = &field.kind else {
            return false;
        };
        let Some(chosen) = options.get(opt_idx) else {
            return false;
        };
        let entry = self.cards.entry(spec.card_key()).or_default();
        entry.values.insert(
            (ctrl_idx, field.name.clone()),
            Value::String(chosen.clone()),
        );
        entry.clear_failed(ctrl_idx);
        true
    }

    pub fn toggle_multi(
        &mut self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
        field_idx: usize,
        opt_idx: usize,
    ) -> bool {
        let Some(field) = spec
            .controls
            .get(ctrl_idx)
            .and_then(|c| c.fields.get(field_idx))
        else {
            return false;
        };
        let PreviewFieldKind::MultiSelect { options, max, .. } = &field.kind else {
            return false;
        };
        let Some(chosen) = options.get(opt_idx) else {
            return false;
        };
        let mut selected: Vec<String> = self
            .field_value(spec, ctrl_idx, field)
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let entry = self.cards.entry(spec.card_key()).or_default();
        if let Some(pos) = selected.iter().position(|s| s == chosen) {
            selected.remove(pos);
            entry.clear_failed(ctrl_idx);
        } else {
            if let Some(hi) = *max
                && selected.len() >= hi
            {
                let action = spec
                    .controls
                    .get(ctrl_idx)
                    .map(|c| c.action.clone())
                    .unwrap_or_default();
                entry.control_statuses.insert(
                    ctrl_idx,
                    InlineSubmitStatus::Failed {
                        action,
                        error: format!(
                            "{} allows at most {hi} selection(s)",
                            field.prompt.as_deref().unwrap_or(&field.name)
                        ),
                    },
                );
                return true;
            }
            selected.push(chosen.clone());
            entry.clear_failed(ctrl_idx);
        }
        entry.values.insert(
            (ctrl_idx, field.name.clone()),
            Value::Array(selected.into_iter().map(Value::String).collect()),
        );
        true
    }

    pub fn step_number(
        &mut self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
        field_idx: usize,
        delta_sign: i8,
    ) -> bool {
        let Some(field) = spec
            .controls
            .get(ctrl_idx)
            .and_then(|c| c.fields.get(field_idx))
        else {
            return false;
        };
        let PreviewFieldKind::Number { min, max, .. } = &field.kind else {
            return false;
        };
        let current = self
            .field_value(spec, ctrl_idx, field)
            .as_f64()
            .unwrap_or_else(|| min.unwrap_or(0.0));
        let step = smart_number_step(*min, *max);
        let mut next = current + if delta_sign < 0 { -step } else { step };
        // Clean floating point drift (e.g., 0.7 + 0.1 = 0.7999999999999999 -> 0.8).
        next = (next * 10_000.0).round() / 10_000.0;
        if let Some(lo) = *min {
            next = next.max(lo);
        }
        if let Some(hi) = *max {
            next = next.min(hi);
        }
        let num =
            if discrete_integer_scale(*min, *max).is_some() && (next - next.round()).abs() < 1e-9 {
                serde_json::Number::from(next.round() as i64)
            } else {
                let Some(num) = serde_json::Number::from_f64(next) else {
                    return false;
                };
                num
            };
        let entry = self.cards.entry(spec.card_key()).or_default();
        entry
            .values
            .insert((ctrl_idx, field.name.clone()), Value::Number(num));
        entry.clear_failed(ctrl_idx);
        true
    }

    pub fn set_number_step(
        &mut self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
        field_idx: usize,
        step_idx: usize,
    ) -> bool {
        let Some(field) = spec
            .controls
            .get(ctrl_idx)
            .and_then(|c| c.fields.get(field_idx))
        else {
            return false;
        };
        let PreviewFieldKind::Number { min, max, .. } = &field.kind else {
            return false;
        };
        let Some((lo, count)) = discrete_integer_scale(*min, *max) else {
            return false;
        };
        if step_idx >= count {
            return false;
        }
        let target = lo + step_idx as i64;
        let entry = self.cards.entry(spec.card_key()).or_default();
        entry.values.insert(
            (ctrl_idx, field.name.clone()),
            Value::Number(serde_json::Number::from(target)),
        );
        entry.clear_failed(ctrl_idx);
        true
    }

    pub fn set_text(&mut self, card_key: &str, ctrl_idx: usize, field_name: &str, text: String) {
        let entry = self.cards.entry(card_key.to_owned()).or_default();
        entry
            .values
            .insert((ctrl_idx, field_name.to_owned()), Value::String(text));
        entry.clear_failed(ctrl_idx);
    }

    pub fn build_payload(
        &self,
        spec: &InteractiveCardSpec,
        ctrl_idx: usize,
    ) -> Result<Value, String> {
        let ctrl = spec
            .controls
            .get(ctrl_idx)
            .ok_or_else(|| "Control not found".to_owned())?;
        let mut map = Map::new();
        for field in &ctrl.fields {
            let value = self.field_value(spec, ctrl_idx, field);
            if !field.required {
                match &value {
                    Value::String(s) if s.is_empty() => continue,
                    Value::Array(a) if a.is_empty() => continue,
                    Value::Null => continue,
                    _ => {}
                }
            }
            map.insert(field.name.clone(), value);
        }
        let payload = Value::Object(map);
        validate_preview_interaction(&spec.controls, &ctrl.action, &payload)
            .map_err(|e| e.to_string())?;
        Ok(payload)
    }

    pub fn mark_sending(
        &mut self,
        card_key: String,
        ctrl_idx: usize,
        action: String,
        ticket: ControlTicket,
    ) {
        let entry = self.cards.entry(card_key.clone()).or_default();
        entry.control_statuses.insert(
            ctrl_idx,
            InlineSubmitStatus::Sending {
                action: action.clone(),
            },
        );
        entry
            .last_submitted_at
            .insert(ctrl_idx, std::time::Instant::now());
        self.pending_tickets.push(PendingInlineTicket {
            ticket,
            card_key: Some(card_key),
            ctrl_idx,
            action,
        });
    }

    pub fn track_modal_ticket(&mut self, action: String, ticket: ControlTicket) {
        self.pending_tickets.push(PendingInlineTicket {
            ticket,
            card_key: None,
            ctrl_idx: 0,
            action,
        });
    }

    pub fn mark_sent(&mut self, card_key: String, ctrl_idx: usize, action: String) {
        let entry = self.cards.entry(card_key).or_default();
        entry
            .control_statuses
            .insert(ctrl_idx, InlineSubmitStatus::Sent { action });
        entry
            .last_submitted_at
            .insert(ctrl_idx, std::time::Instant::now());
    }

    pub fn mark_failed(
        &mut self,
        card_key: String,
        ctrl_idx: usize,
        action: String,
        error: String,
    ) {
        let entry = self.cards.entry(card_key).or_default();
        entry
            .control_statuses
            .insert(ctrl_idx, InlineSubmitStatus::Failed { action, error });
        entry.last_submitted_at.remove(&ctrl_idx);
    }

    /// Consumes a tracked `TuiCommand::SubmissionResult` if it belongs to an inline widget or
    /// preview-controls modal. Returns `Some(card_key)` when matched (`Some(Some(key))` for an
    /// attached card, `Some(None)` for a detached modal interaction) so the caller updates the
    /// card or surfaces an error toast without touching the composer.
    pub fn handle_submission_result(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: &Result<(), String>,
    ) -> Option<Option<String>> {
        let ticket = ticket?;
        let pos = self
            .pending_tickets
            .iter()
            .position(|pending| &pending.ticket == ticket)?;
        let pending = self.pending_tickets.remove(pos);
        if let Some(card_key) = pending.card_key {
            let entry = self.cards.entry(card_key.clone()).or_default();
            match result {
                Ok(()) => {
                    entry.control_statuses.insert(
                        pending.ctrl_idx,
                        InlineSubmitStatus::Sent {
                            action: pending.action,
                        },
                    );
                }
                Err(error) => {
                    entry.control_statuses.insert(
                        pending.ctrl_idx,
                        InlineSubmitStatus::Failed {
                            action: pending.action,
                            error: error.clone(),
                        },
                    );
                    entry.last_submitted_at.remove(&pending.ctrl_idx);
                }
            }
            Some(Some(card_key))
        } else {
            Some(None)
        }
    }
}

pub fn default_field_value(field: &PreviewControlField) -> Value {
    match &field.kind {
        PreviewFieldKind::Confirm { default } => Value::Bool(*default),
        PreviewFieldKind::SingleSelect { options, default } => Value::String(
            default
                .clone()
                .or_else(|| {
                    if field.required {
                        options.first().cloned()
                    } else {
                        None
                    }
                })
                .unwrap_or_default(),
        ),
        PreviewFieldKind::MultiSelect { .. } => Value::Array(Vec::new()),
        PreviewFieldKind::Text { default, .. } => {
            Value::String(default.clone().unwrap_or_default())
        }
        PreviewFieldKind::Number { min, max, default } => {
            let mut val = default.or(*min).unwrap_or(0.0);
            if let Some(lo) = *min {
                val = val.max(lo);
            }
            if let Some(hi) = *max {
                val = val.min(hi);
            }
            if discrete_integer_scale(*min, *max).is_some() && val.is_finite() {
                Value::Number(serde_json::Number::from(val.round() as i64))
            } else {
                serde_json::Number::from_f64(val)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            }
        }
    }
}

pub fn discrete_integer_scale(min: Option<f64>, max: Option<f64>) -> Option<(i64, usize)> {
    let (Some(lo), Some(hi)) = (min, max) else {
        return None;
    };
    if !lo.is_finite() || !hi.is_finite() || lo < 0.0 {
        return None;
    }
    if lo.fract().abs() >= 1e-9 || hi.fract().abs() >= 1e-9 {
        return None;
    }
    if (smart_number_step(min, max) - 1.0).abs() >= 1e-9 {
        return None;
    }
    // Keep integer representation exact inside IEEE-754 f64 significand.
    if lo.abs() > 9_007_199_254_740_991.0 || hi.abs() > 9_007_199_254_740_991.0 {
        return None;
    }
    let lo_i = lo.round() as i64;
    let hi_i = hi.round() as i64;
    if lo_i < 0 {
        return None;
    }
    let count = hi_i.checked_sub(lo_i)?.checked_add(1)?;
    if (2..=10).contains(&count) {
        Some((lo_i, count as usize))
    } else {
        None
    }
}

pub fn smart_number_step(min: Option<f64>, max: Option<f64>) -> f64 {
    if let (Some(lo), Some(hi)) = (min, max)
        && lo.is_finite()
        && hi.is_finite()
    {
        let span = (hi - lo).abs();
        if span <= 2.0 {
            return 0.1;
        }
        if span <= 20.0 {
            if lo.fract().abs() < 1e-9 && hi.fract().abs() < 1e-9 {
                return 1.0;
            }
            return 0.5;
        }
        if span <= 100.0 {
            return 1.0;
        }
        if span <= 1000.0 {
            return 10.0;
        }
        return (span / 20.0).round().max(1.0);
    }
    1.0
}

pub fn format_number_display(value: f64) -> String {
    if (value - value.round()).abs() < 1e-6 {
        format!("{}", value.round() as i64)
    } else {
        let s = format!("{value:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atman_runtime::preview_store::{PreviewInteractionDelivery, parse_preview_controls};

    fn sample_spec() -> InteractiveCardSpec {
        let controls = parse_preview_controls(&serde_json::json!([
            { "action": "approve", "label": "Approve" },
            {
                "action": "tune",
                "label": "Apply Tuning",
                "delivery": "at_boundary",
                "fields": [
                    { "name": "dry_run", "kind": "confirm", "default": false },
                    { "name": "mode", "kind": "single_select", "options": ["fast", "deep"], "default": "fast" },
                    { "name": "tags", "kind": "multi_select", "options": ["gpu", "mac", "linux"], "max": 2 },
                    { "name": "temp", "kind": "number", "min": 0.0, "max": 2.0, "default": 0.7 },
                    { "name": "note", "kind": "text", "required": false, "placeholder": "Optional note" }
                ]
            }
        ]))
        .unwrap();
        InteractiveCardSpec {
            project_id: Some("proj".into()),
            topic_id: "tuning".into(),
            block_id: Some("blk_1".into()),
            call_id: None,
            title: "Tuning Panel".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls,
        }
    }

    #[test]
    fn region_key_round_trips_every_inline_action() {
        let cases = [
            InlineControlAction::OpenForm,
            InlineControlAction::QuickSubmit { ctrl_idx: 0 },
            InlineControlAction::SelectTab { ctrl_idx: 1 },
            InlineControlAction::ToggleConfirm {
                ctrl_idx: 1,
                field_idx: 0,
            },
            InlineControlAction::SelectSingle {
                ctrl_idx: 1,
                field_idx: 1,
                opt_idx: 2,
            },
            InlineControlAction::ToggleMulti {
                ctrl_idx: 1,
                field_idx: 2,
                opt_idx: 1,
            },
            InlineControlAction::StepNumber {
                ctrl_idx: 1,
                field_idx: 3,
                delta_sign: -1,
            },
            InlineControlAction::StepNumber {
                ctrl_idx: 1,
                field_idx: 3,
                delta_sign: 1,
            },
            InlineControlAction::SetNumber {
                ctrl_idx: 1,
                field_idx: 3,
                step_idx: 4,
            },
            InlineControlAction::EditText {
                ctrl_idx: 1,
                field_idx: 4,
            },
            InlineControlAction::SubmitForm { ctrl_idx: 1 },
        ];
        for action in cases {
            let encoded = action.to_region_key();
            assert_eq!(InlineControlAction::parse(&encoded), Some(action));
        }
    }

    #[test]
    fn store_mutates_controls_enforces_bounds_and_tracks_submission_receipts() {
        let spec = sample_spec();
        let mut store = InlineWidgetStore::default();
        assert_eq!(store.active_form_ctrl(&spec), Some(1));

        assert!(store.toggle_confirm(&spec, 1, 0));
        assert!(store.select_single(&spec, 1, 1, 1));
        assert!(store.toggle_multi(&spec, 1, 2, 0));
        assert!(store.toggle_multi(&spec, 1, 2, 1));
        // Exceeding max=2 surfaces validation error without mutating selection past max:
        assert!(store.toggle_multi(&spec, 1, 2, 2));
        assert!(matches!(
            store.control_status(&spec.card_key(), 1),
            Some(InlineSubmitStatus::Failed { .. })
        ));
        // Control 0 remains unaffected by control 1's validation failure.
        assert!(store.control_status(&spec.card_key(), 0).is_none());
        assert!(store.step_number(&spec, 1, 3, 1));
        assert_eq!(
            spec.controls[1].delivery,
            PreviewInteractionDelivery::AtBoundary
        );

        let payload = store.build_payload(&spec, 1).unwrap();
        assert_eq!(payload["dry_run"], Value::Bool(true));
        assert_eq!(payload["mode"], Value::String("deep".into()));
        assert_eq!(payload["tags"], serde_json::json!(["gpu", "mac"]));
        assert_eq!(payload["temp"], serde_json::json!(0.8));
        assert!(payload.get("note").is_none());

        let ticket0 = ControlTicket {
            binding: crate::control::ViewBinding {
                view_id: uuid::Uuid::now_v7(),
                revision: 1,
                flow: crate::control::ViewAddress::Directory {
                    host: std::sync::Arc::from("local"),
                },
            },
            request_id: uuid::Uuid::now_v7(),
            history_head: None,
        };
        let ticket1 = ControlTicket {
            binding: ticket0.binding.clone(),
            request_id: uuid::Uuid::now_v7(),
            history_head: None,
        };
        store.mark_sending(spec.card_key(), 0, "approve".into(), ticket0.clone());
        store.mark_sending(spec.card_key(), 1, "tune".into(), ticket1.clone());
        assert!(store.has_pending());
        assert!(store.is_debounced(&spec.card_key(), 0));
        assert!(store.is_debounced(&spec.card_key(), 1));

        // Resolving control 1 leaves control 0 Sending cleanly isolated.
        let matched = store.handle_submission_result(Some(&ticket1), &Ok(()));
        assert_eq!(matched, Some(Some("proj:tuning:blk_1".to_owned())));
        assert!(store.has_pending());
        assert_eq!(
            store.control_status(&spec.card_key(), 1),
            Some(&InlineSubmitStatus::Sent {
                action: "tune".into()
            })
        );
        assert_eq!(
            store.control_status(&spec.card_key(), 0),
            Some(&InlineSubmitStatus::Sending {
                action: "approve".into()
            })
        );

        // Resolving control 0 with an error clears its debounce so immediate retry is possible.
        let matched0 = store.handle_submission_result(Some(&ticket0), &Err("denied".into()));
        assert_eq!(matched0, Some(Some("proj:tuning:blk_1".to_owned())));
        assert!(!store.has_pending());
        assert!(!store.is_debounced(&spec.card_key(), 0));
        assert_eq!(
            store.control_status(&spec.card_key(), 0),
            Some(&InlineSubmitStatus::Failed {
                action: "approve".into(),
                error: "denied".into(),
            })
        );
        // Control 1 still displays its own Sent receipt.
        assert_eq!(
            store.control_status(&spec.card_key(), 1),
            Some(&InlineSubmitStatus::Sent {
                action: "tune".into()
            })
        );
    }

    #[test]
    fn smart_number_step_and_discrete_integer_scale_handle_integer_and_continuous_ranges() {
        // Continuous / tiny spans stay 0.1 and do NOT become discrete pip scales.
        assert_eq!(smart_number_step(Some(0.0), Some(1.0)), 0.1);
        assert_eq!(smart_number_step(Some(0.0), Some(2.0)), 0.1);
        assert_eq!(discrete_integer_scale(Some(0.0), Some(1.0)), None);
        assert_eq!(discrete_integer_scale(Some(0.0), Some(2.0)), None);

        // Whole-integer ranges in (2, 20] step cleanly by 1.0.
        assert_eq!(smart_number_step(Some(1.0), Some(5.0)), 1.0);
        assert_eq!(smart_number_step(Some(0.0), Some(10.0)), 1.0);
        assert_eq!(discrete_integer_scale(Some(1.0), Some(5.0)), Some((1, 5)));
        assert_eq!(discrete_integer_scale(Some(1.0), Some(10.0)), Some((1, 10)));
        assert_eq!(discrete_integer_scale(Some(0.0), Some(9.0)), Some((0, 10)));
        // 0..=10 has 11 discrete points (> 10), so it uses the continuous hairline gauge.
        assert_eq!(discrete_integer_scale(Some(0.0), Some(10.0)), None);

        // Fractional bounds in (2, 20] stay 0.5 and do not become discrete pips.
        assert_eq!(smart_number_step(Some(0.5), Some(5.5)), 0.5);
        assert_eq!(discrete_integer_scale(Some(0.5), Some(5.5)), None);

        // Larger spans keep 1.0 / 10.0 / scaled step.
        assert_eq!(smart_number_step(Some(0.0), Some(100.0)), 1.0);
        assert_eq!(smart_number_step(Some(0.0), Some(1000.0)), 10.0);
        assert_eq!(discrete_integer_scale(Some(0.0), Some(100.0)), None);
        assert_eq!(discrete_integer_scale(None, Some(5.0)), None);

        // Negative bounds use stepper + hairline gauge instead of discrete pips.
        assert_eq!(discrete_integer_scale(Some(-3.0), Some(3.0)), None);
        assert_eq!(smart_number_step(Some(-3.0), Some(3.0)), 1.0);
        // Positive offset scales (5..=10) remain discrete pip scales.
        assert_eq!(discrete_integer_scale(Some(5.0), Some(10.0)), Some((5, 6)));
    }

    #[test]
    fn untouched_discrete_integer_default_serializes_as_exact_json_integer() {
        let controls = parse_preview_controls(&serde_json::json!([
            {
                "action": "rate",
                "label": "Submit Rating",
                "fields": [
                    { "name": "score", "kind": "number", "min": 1, "max": 5, "default": 3 },
                    { "name": "offset_tier", "kind": "number", "min": 5, "max": 10 }
                ]
            }
        ]))
        .unwrap();
        let spec = InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "rating".into(),
            block_id: Some("b_int".into()),
            call_id: None,
            title: "Rate".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls,
        };
        let store = InlineWidgetStore::default();
        let payload = store.build_payload(&spec, 0).unwrap();
        assert_eq!(payload["score"].as_i64(), Some(3));
        assert_eq!(serde_json::to_string(&payload["score"]).unwrap(), "3");
        assert_eq!(payload["offset_tier"].as_i64(), Some(5));
        assert_eq!(serde_json::to_string(&payload["offset_tier"]).unwrap(), "5");
    }

    #[test]
    fn set_number_step_sets_exact_integer_and_clears_control_failure() {
        let controls = parse_preview_controls(&serde_json::json!([
            {
                "action": "rate",
                "label": "Submit Rating",
                "fields": [
                    { "name": "score", "kind": "number", "min": 1, "max": 5, "default": 1 }
                ]
            }
        ]))
        .unwrap();
        let spec = InteractiveCardSpec {
            project_id: Some("p".into()),
            topic_id: "rating".into(),
            block_id: Some("b1".into()),
            call_id: None,
            title: "Rate".into(),
            kind: "markdown".into(),
            widgets: Vec::new(),
            controls,
        };
        let mut store = InlineWidgetStore::default();
        store.mark_failed(spec.card_key(), 0, "rate".into(), "validation".into());

        // Out-of-bounds step is rejected.
        assert!(!store.set_number_step(&spec, 0, 0, 5));
        assert!(matches!(
            store.control_status(&spec.card_key(), 0),
            Some(InlineSubmitStatus::Failed { .. })
        ));

        // Clicking pip index 3 sets score directly to 1 + 3 = 4 and clears the failure.
        assert!(store.set_number_step(&spec, 0, 0, 3));
        assert!(store.control_status(&spec.card_key(), 0).is_none());
        let payload = store.build_payload(&spec, 0).unwrap();
        assert_eq!(payload["score"], serde_json::json!(4));

        // Stepping +1 from 4 reaches 5 cleanly (no 0.5 drift).
        assert!(store.step_number(&spec, 0, 0, 1));
        let payload = store.build_payload(&spec, 0).unwrap();
        assert_eq!(payload["score"], serde_json::json!(5));
    }

    #[test]
    fn debounce_guard_expires_after_window() {
        let mut store = InlineWidgetStore::default();
        let card_key = "p:t:b".to_owned();
        store.mark_sent(card_key.clone(), 0, "ping".into());
        assert!(store.is_debounced(&card_key, 0));
        assert!(!store.is_debounced(&card_key, 1));

        // Simulate elapsed time past the 450ms anti-bounce window.
        store
            .cards
            .get_mut(&card_key)
            .unwrap()
            .last_submitted_at
            .insert(
                0,
                std::time::Instant::now()
                    .checked_sub(QUICK_SUBMIT_DEBOUNCE + std::time::Duration::from_millis(50))
                    .unwrap(),
            );
        assert!(!store.is_debounced(&card_key, 0));
    }
}
