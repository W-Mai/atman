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
    pub status: Option<InlineSubmitStatus>,
}

#[derive(Debug, Clone, Default)]
pub struct InlineWidgetStore {
    cards: HashMap<String, InlineCardState>,
    pending_tickets: Vec<(ControlTicket, String, String)>,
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
        if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
            entry.status = None;
        }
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
        if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
            entry.status = None;
        }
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
        if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
            entry.status = None;
        }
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
            if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
                entry.status = None;
            }
        } else {
            if let Some(hi) = *max
                && selected.len() >= hi
            {
                let action = spec
                    .controls
                    .get(ctrl_idx)
                    .map(|c| c.action.clone())
                    .unwrap_or_default();
                entry.status = Some(InlineSubmitStatus::Failed {
                    action,
                    error: format!(
                        "{} allows at most {hi} selection(s)",
                        field.prompt.as_deref().unwrap_or(&field.name)
                    ),
                });
                return true;
            }
            selected.push(chosen.clone());
            if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
                entry.status = None;
            }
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
        let Some(num) = serde_json::Number::from_f64(next) else {
            return false;
        };
        let entry = self.cards.entry(spec.card_key()).or_default();
        entry
            .values
            .insert((ctrl_idx, field.name.clone()), Value::Number(num));
        if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
            entry.status = None;
        }
        true
    }

    pub fn set_text(&mut self, card_key: &str, ctrl_idx: usize, field_name: &str, text: String) {
        let entry = self.cards.entry(card_key.to_owned()).or_default();
        entry
            .values
            .insert((ctrl_idx, field_name.to_owned()), Value::String(text));
        if matches!(entry.status, Some(InlineSubmitStatus::Failed { .. })) {
            entry.status = None;
        }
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

    pub fn mark_sending(&mut self, card_key: String, action: String, ticket: ControlTicket) {
        let entry = self.cards.entry(card_key.clone()).or_default();
        entry.status = Some(InlineSubmitStatus::Sending {
            action: action.clone(),
        });
        self.pending_tickets.push((ticket, card_key, action));
    }

    pub fn mark_sent(&mut self, card_key: String, action: String) {
        let entry = self.cards.entry(card_key).or_default();
        entry.status = Some(InlineSubmitStatus::Sent { action });
    }

    pub fn mark_failed(&mut self, card_key: String, action: String, error: String) {
        let entry = self.cards.entry(card_key).or_default();
        entry.status = Some(InlineSubmitStatus::Failed { action, error });
    }

    /// Consumes a tracked `TuiCommand::SubmissionResult` if it belongs to an inline widget.
    /// Returns `Some(card_key)` when matched so the caller repaints that card without touching the composer.
    pub fn handle_submission_result(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: &Result<(), String>,
    ) -> Option<String> {
        let ticket = ticket?;
        let pos = self
            .pending_tickets
            .iter()
            .position(|(pending, _, _)| pending == ticket)?;
        let (_, card_key, action) = self.pending_tickets.remove(pos);
        let entry = self.cards.entry(card_key.clone()).or_default();
        entry.status = Some(match result {
            Ok(()) => InlineSubmitStatus::Sent { action },
            Err(error) => InlineSubmitStatus::Failed {
                action,
                error: error.clone(),
            },
        });
        Some(card_key)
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
            serde_json::Number::from_f64(val)
                .map(Value::Number)
                .unwrap_or(Value::Null)
        }
    }
}

pub fn smart_number_step(min: Option<f64>, max: Option<f64>) -> f64 {
    if let (Some(lo), Some(hi)) = (min, max) {
        let span = (hi - lo).abs();
        if span <= 2.0 {
            return 0.1;
        }
        if span <= 20.0 {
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
            store
                .card_state(&spec.card_key())
                .and_then(|c| c.status.as_ref()),
            Some(InlineSubmitStatus::Failed { .. })
        ));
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

        let ticket = ControlTicket {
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
        store.mark_sending(spec.card_key(), "tune".into(), ticket.clone());
        assert!(store.has_pending());
        let matched = store.handle_submission_result(Some(&ticket), &Ok(()));
        assert_eq!(matched.as_deref(), Some("proj:tuning:blk_1"));
        assert!(!store.has_pending());
        assert_eq!(
            store
                .card_state(&spec.card_key())
                .and_then(|c| c.status.as_ref()),
            Some(&InlineSubmitStatus::Sent {
                action: "tune".into()
            })
        );
    }
}
