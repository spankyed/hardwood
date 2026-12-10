//! What a thread holds on the heap, counted as it is given out and given back: an allocator for a test binary to
//! install as its global one, so that what a structure says it holds can be held to what it was given.
//!
//! It counts the bytes each call asked for, as the call's layout says, and not what the system rounded them up to:
//! the figure a structure can know of itself. And it counts them for the thread that made the call: a test harness's
//! other threads, and its capture of what a test prints, allocate while a test runs, and a count for the whole
//! process would take those in on a day they fell between two readings. What one thread allocates and another frees
//! moves both counts, so a figure is read on the thread that owns what it measures.
//!
//! A thread that is exiting can call the allocator after its count is gone: those calls are counted nowhere.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

std::thread_local! {
    /// The bytes this thread has been given and not given back, wrapping: a thread may give back what another was
    /// given, and a difference of two readings is still right.
    static LIVE: Cell<usize> = const { Cell::new(0) };
}

/// Move this thread's count, if it still has one.
fn count(given: usize, back: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get().wrapping_add(given).wrapping_sub(back)));
}

/// The system's allocator, counting for each thread the bytes it has given it and not been given back.
#[derive(Debug, Default)]
pub struct Counting;

impl Counting {
    /// How many bytes this thread has been given and not given back, wrapping: read two and take the difference with
    /// [`usize::wrapping_sub`].
    #[must_use]
    pub fn live(&self) -> usize {
        LIVE.try_with(Cell::get).unwrap_or(0)
    }
}

// SAFETY: every call goes to the system's allocator with the arguments it came with, and its answer is returned as it
// is, so the system's allocator upholds `GlobalAlloc`'s contract for this one; the count beside it is a thread's own
// cell, initialised by a constant, which allocates nothing and cannot unwind.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract, which is the system's.
        let given = unsafe { System.alloc(layout) };
        if !given.is_null() {
            count(layout.size(), 0);
        }
        given
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract, which is the system's.
        let given = unsafe { System.alloc_zeroed(layout) };
        if !given.is_null() {
            count(layout.size(), 0);
        }
        given
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract: `at` was given by this allocator, so by the system's, with
        // `layout`.
        unsafe { System.dealloc(at, layout) };
        count(0, layout.size());
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `realloc`'s contract: `at` was given by this allocator, so by the system's, with
        // `layout`, and `new_size` is one the system may be asked for.
        let given = unsafe { System.realloc(at, layout, new_size) };
        if !given.is_null() {
            count(new_size, layout.size());
        }
        given
    }
}

#[cfg(test)]
mod tests {
    //! Each call, made of the allocator directly with a size known beforehand, moves this thread's count by it. These
    //! binaries do not install it, so nothing else moves the count.

    use super::*;

    /// What `f` moved this thread's count by.
    fn moved(f: impl FnOnce()) -> isize {
        let before = Counting.live();
        f();
        Counting.live().wrapping_sub(before).cast_signed()
    }

    #[test]
    fn alloc_counts_what_it_was_asked_and_dealloc_gives_it_back() {
        let layout = Layout::from_size_align(100, 8).expect("a layout");
        let mut at = std::ptr::null_mut();
        // SAFETY: the layout is of a size above zero.
        assert_eq!(moved(|| at = unsafe { Counting.alloc(layout) }), 100);
        assert!(!at.is_null());
        // SAFETY: `at` was given by this allocator with `layout`.
        assert_eq!(moved(|| unsafe { Counting.dealloc(at, layout) }), -100);
    }

    #[test]
    fn alloc_zeroed_counts_what_it_was_asked() {
        let layout = Layout::from_size_align(64, 8).expect("a layout");
        let mut at = std::ptr::null_mut();
        // SAFETY: the layout is of a size above zero.
        assert_eq!(moved(|| at = unsafe { Counting.alloc_zeroed(layout) }), 64);
        // SAFETY: `at` was given with `layout`, and is 64 bytes it zeroed.
        assert!(unsafe { std::slice::from_raw_parts(at, 64) }.iter().all(|byte| *byte == 0));
        // SAFETY: `at` was given by this allocator with `layout`.
        assert_eq!(moved(|| unsafe { Counting.dealloc(at, layout) }), -64);
    }

    #[test]
    fn realloc_counts_the_difference_grown_or_shrunk() {
        let layout = Layout::from_size_align(100, 8).expect("a layout");
        // SAFETY: the layout is of a size above zero.
        let at = unsafe { Counting.alloc(layout) };
        let mut grown = std::ptr::null_mut();
        // SAFETY: `at` was given with `layout`, and 300 is a size above zero.
        assert_eq!(moved(|| grown = unsafe { Counting.realloc(at, layout, 300) }), 200);
        let bigger = Layout::from_size_align(300, 8).expect("a layout");
        let mut shrunk = std::ptr::null_mut();
        // SAFETY: `grown` was given with `bigger`, and 40 is a size above zero.
        assert_eq!(moved(|| shrunk = unsafe { Counting.realloc(grown, bigger, 40) }), -260);
        let smaller = Layout::from_size_align(40, 8).expect("a layout");
        // SAFETY: `shrunk` was given by this allocator with `smaller`.
        assert_eq!(moved(|| unsafe { Counting.dealloc(shrunk, smaller) }), -40);
    }

    #[test]
    fn another_thread_s_calls_move_its_count_and_not_this_one() {
        let layout = Layout::from_size_align(1_000, 8).expect("a layout");
        let moved_here = moved(|| {
            let there = std::thread::spawn(move || {
                let mut at = std::ptr::null_mut();
                // SAFETY: the layout is of a size above zero.
                let given = moved(|| at = unsafe { Counting.alloc(layout) });
                // SAFETY: `at` was given by this allocator with `layout`.
                let back = moved(|| unsafe { Counting.dealloc(at, layout) });
                (given, back)
            });
            assert_eq!(there.join().expect("it ends"), (1_000, -1_000), "counted on the thread that called");
        });
        assert_eq!(moved_here, 0);
    }
}
