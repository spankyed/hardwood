//! Another process's step between two of a process's calls, at a call a check chooses: at every one of them, a check
//! that tries each in turn.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use hardwood_sim::machine::{Machine, Process, Turns};

type Step = Box<dyn FnMut()>;

thread_local! {
    static CALLS: Cell<u64> = const { Cell::new(0) };
    static STEP: RefCell<Option<(u64, u64, Step)>> = const { RefCell::new(None) };
}

struct Between;

impl Turns for Between {
    fn turn(&self, _machine: &Machine, process: u64) {
        let due = STEP.with(|step| {
            let mut step = step.borrow_mut();
            let (of, at, _) = step.as_ref()?;
            if *of != process {
                return None;
            }
            let call = CALLS.get();
            CALLS.set(call + 1);
            if call == *at { step.take() } else { None }
        });
        if let Some((_, _, mut step)) = due {
            step();
        }
    }

    fn sleep(&self, machine: &Machine, process: u64, ready: &dyn Fn(&Machine) -> bool) {
        assert!(ready(machine), "process {process} sleeps, and nothing else runs");
    }
}

/// A process of `machine` whose calls `between` counts.
pub fn process(machine: &Machine) -> Process {
    machine.with_turns(Arc::new(Between)).process()
}

/// Run `run`, and `step` before the call numbered `at`, from zero, that the process numbered `of` makes in it: whether
/// it made that many.
pub fn between(of: u64, at: u64, step: impl FnMut() + 'static, run: impl FnOnce()) -> bool {
    CALLS.set(0);
    STEP.with(|held| *held.borrow_mut() = Some((of, at, Box::new(step))));
    run();
    STEP.with(|held| held.borrow_mut().take()).is_none()
}
