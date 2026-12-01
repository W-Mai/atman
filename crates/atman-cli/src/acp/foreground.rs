//! Project native turn and interaction state into one ACP foreground timeline.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use atman_rt::{RunId, instance::TurnPhase};
use atman_runtime::event::AtmanUuid;
use tokio_util::sync::CancellationToken;

type Run = RunId<AtmanUuid>;
type Reporter = Box<dyn Fn(Activity) + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Activity {
    Running,
    RequiresAction,
}

#[derive(Default)]
pub(super) struct Foreground {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    run: Option<Run>,
    phase: Option<TurnPhase>,
    actions: HashMap<Run, usize>,
    reported: Option<Activity>,
    reporter: Option<Reporter>,
}

impl State {
    fn report(&mut self) {
        let Some(run) = &self.run else { return };
        let activity = match self.phase {
            Some(TurnPhase::Cancelling | TurnPhase::Finishing) => return,
            // Native forms and approvals retain their own waiters without moving the
            // enclosing turn out of Running. Only the current run's waiter can mark it.
            _ if self.actions.contains_key(run) => Activity::RequiresAction,
            _ => Activity::Running,
        };
        if self.reported != Some(activity) {
            self.reported = Some(activity);
            if let Some(reporter) = &self.reporter {
                reporter(activity);
            }
        }
    }
}

impl Foreground {
    pub(super) fn report_to(&self, reporter: impl Fn(Activity) + Send + Sync + 'static) {
        let mut state = self.state.lock().unwrap();
        state.reporter = Some(Box::new(reporter));
        state.reported = None;
        state.report();
    }

    pub(super) fn run(&self) -> Option<Run> {
        self.state.lock().unwrap().run.clone()
    }

    pub(super) fn with_activity<T>(&self, report: impl FnOnce(Option<Activity>) -> T) -> T {
        report(self.state.lock().unwrap().reported)
    }

    pub(super) fn started(&self, run: &Run) {
        let mut state = self.state.lock().unwrap();
        if state.run.as_ref() != Some(run) {
            state.run = Some(run.clone());
            state.phase = None;
            state.reported = None;
        }
        state.report();
    }

    pub(super) fn phase(&self, run: &Run, phase: TurnPhase) {
        let mut state = self.state.lock().unwrap();
        if state.run.as_ref() == Some(run) {
            state.phase = Some(phase);
            state.report();
        }
    }

    pub(super) fn finished(&self, run: &Run) {
        self.finish_with(run, || ());
    }

    pub(super) fn finish_with<T>(&self, run: &Run, report: impl FnOnce() -> T) -> T {
        let mut state = self.state.lock().unwrap();
        state.actions.remove(run);
        if state.run.as_ref() == Some(run) {
            state.run = None;
            state.phase = None;
            state.reported = None;
        }
        report()
    }

    pub(super) fn interaction(self: &Arc<Self>, run: Run, scope: CancellationToken) -> Interaction {
        let mut state = self.state.lock().unwrap();
        *state.actions.entry(run.clone()).or_default() += 1;
        state.report();
        Interaction {
            activity: self.clone(),
            run,
            scope,
        }
    }
}

pub(super) struct Interaction {
    activity: Arc<Foreground>,
    run: Run,
    scope: CancellationToken,
}

impl Drop for Interaction {
    fn drop(&mut self) {
        let mut state = self.activity.state.lock().unwrap();
        if let Some(count) = state.actions.get_mut(&self.run) {
            *count -= 1;
            if *count == 0 {
                state.actions.remove(&self.run);
            }
        }
        if !self.scope.is_cancelled() {
            state.report();
        }
    }
}
