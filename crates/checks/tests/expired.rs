//! A process expired by another's recovery sets nothing of the session it no longer belongs to. Its read is refused
//! before it marks a slot, adds itself to the membership, or reads a page of the new session's root (`begin_read`'s
//! early look at the generation). The answer alone, Expired, is held again at the end of every begun read, by the
//! reader's own check, so a case of the answer cannot tell the early look from its absence: this one watches what
//! the refused read does.

use crate::watched;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::readers::SLOTS;
use hardwood_sim::machine::Machine;

use watched::{Call, Watched, Watcher};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Every call that sets a shared word, a store, a swap or an add alike, and every read of a page, once watching.
#[derive(Default)]
struct Sets {
    watching: Cell<bool>,
    calls: RefCell<Vec<Call>>,
}

impl Watcher for Sets {
    fn after(&self, call: Call) {
        if self.watching.get() && matches!(call, Call::Store(_) | Call::Swap(_) | Call::Add(_) | Call::Read) {
            self.calls.borrow_mut().push(call);
        }
    }
}

/// An attached process, expired by another's recovery, is refused a read and a kept read, and neither sets a word of
/// the session nor reads a page, its first block of slots full so that a read begun would add it to the membership.
// holds: poison.expired-sets-nothing
#[test]
fn a_process_expired_by_a_recovery_sets_nothing_of_the_session_as_its_read_is_refused() {
    let machine = Machine::new();
    let sets = Rc::new(Sets::default());
    let watched = Watched { inner: machine.process(), by: Rc::clone(&sets) as Rc<dyn Watcher> };
    let mut expired = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0u32..40 {
        expired.transact(|db| db.put(b"t", &n.to_be_bytes(), &[7; 100]).map(|_| ())).expect("it is committed");
    }
    // It has read under its attachment, so its reading store is there to be used again; and it holds a read in every
    // slot of its first block, so a read begun now would map a second and add the process to the membership.
    let reader = expired.read().expect("it reads");
    drop(reader);
    let held: Vec<_> = (0..SLOTS).map(|_| expired.read_kept().expect("it reads")).collect();
    let mut recovering = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    recovering.lock_file().poison();
    recovering.recover().expect("it recovers, the other process attached");
    sets.watching.set(true);
    assert_eq!(expired.read().map(drop), Err(Error::Expired));
    assert_eq!(expired.read_kept().map(drop), Err(Error::Expired), "a kept read too");
    sets.watching.set(false);
    assert_eq!(*sets.calls.borrow(), [], "what a refused read of an expired process set or read");
    drop(held);
    // The session it was refused is the recovering process's, which reads and writes on.
    recovering.transact(|db| db.put(b"t", b"after", b"it").map(|_| ())).expect("it commits");
    assert!(recovering.read().is_ok());
}
