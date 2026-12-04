use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use crate::render_work::workers;
use futures::executor::ThreadPool;
use ratatui::text::Line;

use super::super::common::WindowTextSource;
use crate::{
    app::{OutputItem, OutputRevision},
    flow_view::OutputCapture,
    output::{DynamicPaint, RenderCtx},
    render_preferences::RenderPreferences,
    theme::Theme,
    wm::WindowId,
};

pub(super) fn discard(value: impl Send + 'static) {
    crate::render_work::discard(value);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Key {
    pub revision: OutputRevision,
    pub window: WindowId,
    pub width: u16,
    pub theme: Theme,
    pub preferences: RenderPreferences,
}

impl Key {
    fn same_source(self, other: Self) -> bool {
        self.window == other.window
            && self.revision.id == other.revision.id
            && self.revision.source_generation == other.revision.source_generation
    }
}

pub(crate) struct Prepared {
    pub key: Key,
    pub lines: Arc<[Line<'static>]>,
    pub text: Option<WindowTextSource>,
    pub paint: DynamicPaint,
    pub regions: Arc<[crate::output::NodeRegion]>,
    pub inspector: Option<Arc<crate::output::Inspector>>,
    animated: bool,
}

impl Prepared {
    fn new(key: Key, item: &OutputItem) -> Self {
        key.theme.with(|| {
            key.preferences.with(|| {
                let context = RenderCtx {
                    panel_width: key.width,
                    animation_frame: crate::output::LAYOUT_ANIMATION_FRAME,
                    ..RenderCtx::empty()
                };
                let lines = crate::output::render_item(item, &context);
                let paint = crate::output::dynamic_paint_for_item(item, &lines, &context);
                let mut copy_lines = lines.clone();
                crate::output::patch_animation_lines(&mut copy_lines, &paint, 0, 0);
                let text =
                    WindowTextSource::new(key.window, "tool-output", key.revision, &copy_lines);
                Self {
                    key,
                    lines: lines.into(),
                    text: Some(text),
                    paint,
                    regions: Arc::from([]),
                    inspector: None,
                    animated: item.has_dynamic_paint(),
                }
            })
        })
    }
}

struct Pending {
    key: Key,
    result: Option<mpsc::Receiver<Result<Prepared, String>>>,
    cancelled: Arc<AtomicBool>,
    pool: ThreadPool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let result = self.result.take();
        self.pool.spawn_ok(async move { drop(result) });
    }
}

pub(crate) struct Preparation {
    scope: Option<crate::flow_view::DocumentIdentity>,
    pending: Option<Pending>,
    pub ready: Option<Prepared>,
    failed: Option<(Key, String)>,
    pool: ThreadPool,
}

impl Default for Preparation {
    fn default() -> Self {
        Self {
            scope: None,
            pending: None,
            ready: None,
            failed: None,
            pool: workers(),
        }
    }
}

impl Preparation {
    #[cfg(test)]
    pub(crate) fn with_pool(pool: ThreadPool) -> Self {
        Self {
            scope: None,
            pool,
            pending: None,
            ready: None,
            failed: None,
        }
    }

    pub(crate) fn bind_scope(&mut self, scope: Option<crate::flow_view::DocumentIdentity>) -> bool {
        if self.scope == scope {
            return false;
        }
        self.clear();
        self.scope = scope;
        true
    }
    pub(crate) fn set_ready_lines(&mut self, key: Key, lines: Arc<[Line<'static>]>) {
        self.pending = None;
        self.failed = None;
        let old = self.ready.replace(Prepared {
            key,
            lines,
            text: None,
            paint: Default::default(),
            regions: Arc::from([]),
            inspector: None,
            animated: false,
        });
        self.pool.spawn_ok(async move { drop(old) });
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn is_animating(&self) -> bool {
        self.is_pending()
            || (self.failed.is_none() && self.ready.as_ref().is_some_and(|ready| ready.animated))
    }

    pub fn error(&self) -> Option<&str> {
        self.failed.as_ref().map(|(_, error)| error.as_str())
    }

    pub fn retry(&mut self) {
        self.failed = None;
    }

    pub fn clear(&mut self) {
        self.pending = None;
        self.failed = None;
        if let Some(ready) = self.ready.take() {
            self.pool.spawn_ok(async move { drop(ready) });
        }
    }

    pub fn update<S: Into<Source>>(&mut self, key: Key, source: impl FnOnce() -> S) {
        self.update_source(key, source, false);
    }

    pub(crate) fn update_retaining<S: Into<Source>>(
        &mut self,
        key: Key,
        source: impl FnOnce() -> S,
    ) {
        self.update_source(key, source, true);
    }

    fn update_source<S: Into<Source>>(
        &mut self,
        key: Key,
        source: impl FnOnce() -> S,
        retain_identity: bool,
    ) {
        if self.ready.as_ref().is_some_and(|ready| {
            if retain_identity {
                ready.key.window != key.window || ready.key.revision.id != key.revision.id
            } else {
                !ready.key.same_source(key)
            }
        }) {
            let ready = self.ready.take();
            self.pool.spawn_ok(async move { drop(ready) });
        }
        if self
            .failed
            .as_ref()
            .is_some_and(|(failed, _)| *failed != key)
        {
            self.failed = None;
        }
        if let Some(pending) = &mut self.pending {
            let result = match pending.result.as_ref().expect("pending result").try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Background rendering stopped".into()))
                }
            };
            if let Some(result) = result {
                let completed = pending.key;
                self.pending = None;
                let compatible_header = retain_identity
                    && completed.window == key.window
                    && completed.revision.id == key.revision.id
                    && completed.revision.interaction == key.revision.interaction
                    && completed.width == key.width
                    && completed.theme == key.theme
                    && completed.preferences == key.preferences;
                if completed == key || compatible_header {
                    match result {
                        Ok(ready) => {
                            let old = self.ready.replace(ready);
                            self.pool.spawn_ok(async move { drop(old) });
                            self.failed = None;
                        }
                        Err(error) => self.failed = Some((key, error)),
                    }
                } else {
                    self.pool.spawn_ok(async move { drop(result) });
                }
            }
        }
        if self.pending.is_some()
            || self.ready.as_ref().is_some_and(|ready| ready.key == key)
            || self.failed.is_some()
        {
            return;
        }
        let source: Source = source().into();
        let (sender, receiver) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        self.pool.spawn_ok(async move {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let result = atman_runtime::capture_blocking_panic(|| source.prepare(key))
                .flatten()
                .ok_or_else(|| "Output preparation failed".to_owned());
            if !stop.load(Ordering::Relaxed) && sender.send(result).is_ok() {
                crate::render_work::notify();
            }
        });
        self.pending = Some(Pending {
            key,
            result: Some(receiver),
            cancelled,
            pool: self.pool.clone(),
        });
    }
}

pub(crate) enum Source {
    Item(OutputCapture),
    Render {
        operation: Box<dyn FnOnce() -> Option<Rendered> + Send>,
        surface: Option<&'static str>,
    },
}

pub(crate) struct Rendered {
    pub lines: Arc<[Line<'static>]>,
    pub paint: DynamicPaint,
    pub regions: Arc<[crate::output::NodeRegion]>,
    pub inspector: Option<Arc<crate::output::Inspector>>,
    pub animated: bool,
}

impl From<OutputCapture> for Source {
    fn from(source: OutputCapture) -> Self {
        Self::Item(source)
    }
}

impl From<Arc<OutputItem>> for Source {
    fn from(source: Arc<OutputItem>) -> Self {
        Self::Item(source.into())
    }
}

impl Source {
    fn prepare(self, key: Key) -> Option<Prepared> {
        match self {
            Self::Item(item) => Some(Prepared::new(key, item.item()?)),
            Self::Render { operation, surface } => key.theme.with(|| {
                key.preferences.with(|| {
                    let rendered = operation()?;
                    let text = surface.map(|surface| {
                        let mut copied = rendered.lines.to_vec();
                        crate::output::patch_animation_lines(&mut copied, &rendered.paint, 0, 0);
                        WindowTextSource::new(key.window, surface, key.revision, &copied)
                    });
                    Some(Prepared {
                        key,
                        lines: rendered.lines,
                        paint: rendered.paint,
                        regions: rendered.regions,
                        inspector: rendered.inspector,
                        animated: rendered.animated,
                        text,
                    })
                })
            }),
        }
    }
}

impl Drop for Preparation {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn key() -> Key {
        Key {
            revision: OutputRevision {
                id: 1,
                layout: 1,
                ..Default::default()
            },
            window: WindowId(1),
            width: 80,
            theme: crate::theme::theme(),
            preferences: RenderPreferences::default(),
        }
    }

    fn item(text: &str) -> Arc<OutputItem> {
        Arc::new(OutputItem::AssistantMd {
            md: text.into(),
            streaming: false,
            retried: false,
        })
    }

    fn settle(state: &mut Preparation, key: Key, source: &Arc<OutputItem>) {
        let until = Instant::now() + Duration::from_secs(3);
        while state.ready.as_ref().is_none_or(|ready| ready.key != key) {
            state.update(key, || source.clone());
            assert!(state.error().is_none());
            assert!(Instant::now() < until, "render worker did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn retained_chrome_coalesces_progress_but_rejects_obsolete_geometry_and_identity() {
        let mut state = Preparation::default();
        let (started, entered) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut request = key();
        let capture = |text: &'static str| Source::Render {
            operation: Box::new(move || {
                Some(Rendered {
                    lines: Arc::from([Line::from(text)]),
                    paint: Default::default(),
                    regions: Arc::from([]),
                    inspector: None,
                    animated: false,
                })
            }),
            surface: None,
        };
        state.update_retaining(request, || Source::Render {
            operation: Box::new(move || {
                started.send(()).unwrap();
                wait.recv().unwrap();
                Some(Rendered {
                    lines: Arc::from([Line::from("original progress")]),
                    paint: Default::default(),
                    regions: Arc::from([]),
                    inspector: None,
                    animated: false,
                })
            }),
            surface: None,
        });
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        request.revision.layout += 1;
        request.revision.source_generation += 1;
        let before = Instant::now();
        state.update_retaining::<Source>(request, || panic!("running capture must coalesce"));
        assert!(before.elapsed() < Duration::from_millis(100));
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while state.ready.is_none() {
            state.update_retaining(request, || capture("latest progress"));
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(state.ready.as_ref().unwrap().key.revision.layout, 1);
        assert!(
            state.is_pending(),
            "latest progress still needs its own receipt"
        );
        request.width = 31;
        while state
            .ready
            .as_ref()
            .is_none_or(|ready| ready.key != request)
        {
            state.update_retaining(request, || capture("resized progress"));
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            state.ready.as_ref().unwrap().lines[0],
            Line::from("resized progress")
        );
        request.revision.id += 1;
        state.update_retaining(request, || capture("replacement"));
        assert!(
            state.ready.is_none(),
            "another source cannot inherit the old chrome"
        );
    }

    #[test]
    fn preparation_stays_pending_without_blocking_and_rejects_stale_display_sources() {
        let pool = ThreadPool::builder().pool_size(2).create().unwrap();
        let mut releases = Vec::new();
        for _ in 0..2 {
            let (started, ready) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            pool.spawn_ok(async move {
                started.send(()).unwrap();
                wait.recv().unwrap();
            });
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            releases.push(release);
        }
        let mut state = Preparation {
            scope: None,
            pool: pool.clone(),
            pending: None,
            ready: None,
            failed: None,
        };
        let mut latest = key();
        state.update(latest, || item("old source"));
        assert!(state.is_pending() && state.is_animating());
        assert!(state.ready.is_none());
        latest.width = 31;
        latest.preferences.math = false;
        latest.theme.accent = crate::theme::ThemeColor::new(ratatui::style::Color::Magenta);
        latest.revision.source_generation = 2;
        state.update::<Arc<OutputItem>>(latest, || {
            panic!("in-flight requests must coalesce before capture")
        });

        // Closing another queued reader does not wait for either busy CPU worker.
        let cancelled_source = item("cancelled reader");
        let weak = Arc::downgrade(&cancelled_source);
        let mut closed = Preparation {
            scope: None,
            pool,
            pending: None,
            ready: None,
            failed: None,
        };
        closed.update(key(), || cancelled_source);
        drop(closed);
        for release in releases {
            release.send(()).unwrap();
        }

        let source = item("new source 汉 e\u{301} 👩‍💻");
        settle(&mut state, latest, &source);
        let ready = state.ready.as_ref().unwrap();
        let text = ready
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("new source") && !text.contains("old source"));
        assert_eq!(ready.key, latest);
        assert!(!state.is_pending() && !state.is_animating());
        for _ in 0..10 {
            state.update::<Arc<OutputItem>>(latest, || panic!("unchanged content was recaptured"));
        }
        let until = Instant::now() + Duration::from_secs(2);
        while weak.upgrade().is_some() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
    }

    #[test]
    fn preparation_failure_is_local_stops_animation_and_retries() {
        let mut state = Preparation::default();
        let source = item("previous content");
        let mut request = key();
        settle(&mut state, request, &source);
        request.width -= 1;
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        state.pending = Some(Pending {
            key: request,
            result: Some(receiver),
            cancelled: Arc::new(AtomicBool::new(false)),
            pool: state.pool.clone(),
        });
        state.update::<Arc<OutputItem>>(request, || panic!("failed requests must wait for retry"));
        assert_eq!(state.error(), Some("Background rendering stopped"));
        assert!(state.ready.is_some() && !state.is_animating());
        state.retry();
        settle(&mut state, request, &source);
        assert!(state.error().is_none());
        let mut replacement = request;
        replacement.revision.id += 1;
        state.update(replacement, || source.clone());
        assert!(
            state.ready.is_none(),
            "another source cannot display the retained body"
        );
    }

    #[test]
    fn prepared_dynamic_rows_use_original_paint_and_copy_no_internal_markers() {
        let source = OutputItem::Bash {
            handle: "task".into(),
            title: None,
            command: Some("echo result".into()),
            output: "result".into(),
            outcome: Default::default(),
            done: false,
            expanded: true,
        };
        let ready = Prepared::new(key(), &source);
        let mut first = ready.lines.to_vec();
        let mut second = first.clone();
        crate::output::patch_animation_lines(&mut first, &ready.paint, 0, 0);
        crate::output::patch_animation_lines(&mut second, &ready.paint, 1, 0);
        assert_ne!(first, second);
        let projection = ready
            .text
            .as_ref()
            .unwrap()
            .visible(ratatui::layout::Rect::new(0, 0, 80, 40), 0);
        assert!(!projection.surfaces[0].source.source.contains('\u{e000}'));
    }

    #[test]
    fn cancelled_window_work_does_not_publish_a_completion_wakeup() {
        let (notifier, mut changes) = tokio::sync::watch::channel(0);
        let pool = ThreadPool::builder()
            .pool_size(1)
            .after_start(move |_| {
                crate::render_work::isolate_worker_notifications(notifier.clone())
            })
            .create()
            .unwrap();
        let mut state = Preparation::with_pool(pool.clone());
        changes.borrow_and_update();
        let (started, entered) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        state.update(key(), || Source::Render {
            surface: None,
            operation: Box::new(move || {
                started.send(()).unwrap();
                let _ = wait.recv();
                Some(Rendered {
                    lines: Arc::from([Line::from("obsolete")]),
                    regions: Arc::from([]),
                    inspector: None,
                    paint: Default::default(),
                    animated: false,
                })
            }),
        });
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        state.clear();
        release.send(()).unwrap();
        let (finished, done) = mpsc::channel();
        pool.spawn_ok(async move {
            finished.send(()).unwrap();
        });
        done.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            !changes.has_changed().unwrap(),
            "cancelled work has no visible result to wake painting"
        );
    }

    #[test]
    fn replacing_document_scope_cancels_equal_key_work_before_publication() {
        let pool = ThreadPool::builder().pool_size(1).create().unwrap();
        let (started, entered) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        pool.spawn_ok(async move {
            started.send(()).unwrap();
            let _ = wait.recv();
        });
        entered.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut state = Preparation::with_pool(pool);
        let first = crate::flow_view::FlowDocument::from(vec![(*item("Original scope")).clone()]);
        let second =
            crate::flow_view::FlowDocument::from(vec![(*item("Replacement scope")).clone()]);
        assert_eq!(first.revisions(), second.revisions());
        state.bind_scope(Some(first.identity()));
        state.update(key(), || item("Original scope"));
        let cancelled = state.pending.as_ref().unwrap().cancelled.clone();
        assert!(state.bind_scope(Some(second.identity())));
        assert!(cancelled.load(Ordering::Relaxed));
        state.update(key(), || item("Replacement scope"));
        release.send(()).unwrap();
        settle(&mut state, key(), &item("Replacement scope"));
        let lines = &state.ready.as_ref().unwrap().lines;
        assert!(
            lines
                .iter()
                .any(|line| line.to_string().contains("Replacement scope"))
        );
        assert!(
            !lines
                .iter()
                .any(|line| line.to_string().contains("Original scope"))
        );
        assert!(!state.bind_scope(Some(second.identity())));
    }

    #[test]
    fn captured_window_lines_prepare_copy_once_without_recopying_the_rendered_body() {
        let pool = ThreadPool::builder().pool_size(2).create().unwrap();
        let mut releases = Vec::new();
        for _ in 0..2 {
            let (started, ready) = mpsc::channel();
            let (release, wait) = mpsc::channel();
            pool.spawn_ok(async move {
                started.send(()).unwrap();
                wait.recv().unwrap();
            });
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            releases.push(release);
        }
        let lines: Arc<[Line<'static>]> = Arc::from(
            (0..1000)
                .map(|index| Line::from(format!("row {index} 汉 e\u{301}")))
                .collect::<Vec<_>>(),
        );
        let mut state = Preparation {
            scope: None,
            pool,
            pending: None,
            ready: None,
            failed: None,
        };
        let request = key();
        let capture = || Source::Render {
            operation: Box::new({
                let lines = lines.clone();
                move || {
                    Some(Rendered {
                        lines,
                        paint: Default::default(),
                        regions: Arc::from([]),
                        inspector: None,
                        animated: false,
                    })
                }
            }),
            surface: Some("working-output"),
        };
        let started = Instant::now();
        state.update(request, capture);
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(state.is_pending() && state.ready.is_none());
        for release in releases {
            release.send(()).unwrap();
        }
        let until = Instant::now() + Duration::from_secs(3);
        while state.ready.is_none() {
            state.update(request, capture);
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(2));
        }
        let ready = state.ready.as_ref().unwrap();
        assert!(
            Arc::ptr_eq(&ready.lines, &lines),
            "copy preparation must retain the original rendered lines"
        );
        let projection = ready
            .text
            .as_ref()
            .unwrap()
            .visible(ratatui::layout::Rect::new(3, 4, 80, 10), 500);
        let source = &projection.surfaces[0].source;
        assert!(source.source.contains("row 999"));
        assert!(
            matches!(&source.isolated[0].domain, crate::selection::SelectionDomain::Window { window_id, surface } if *window_id == request.window && surface == "working-output")
        );
        for _ in 0..10 {
            state.update::<Source>(request, || {
                panic!("unchanged lines must not prepare another copy source")
            });
        }
        assert!(!state.is_pending() && !state.is_animating());
    }
}
