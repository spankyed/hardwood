//! A restore at elmdb's figures, through the door, over the real system (`docs/track.md`, E1, for elmdb's #204): a
//! hundred trees loaded and planted by one write, the largest of about 300 MB, and what the write holds on the heap
//! while it loads. It holds no claim: it is a reading, taken on a runner, and its table goes on the issue.
//!
//! Every row is made here from a counter. Nothing of any real database is read or written.
//!
//! The figures expected, written before it was run. A load holds 160 to 188 bytes for each leaf it has written
//! (`crates/checks/examples/page_sizes.rs`, the three ways of building), and a leaf of these rows holds about 30 of
//! them, so the largest tree is about 77 thousand leaves and its load holds 12 to 15 MB at its end, growing with
//! the rows given and by nothing else. Beside it the write holds the pages it keeps, which are bounded and do not
//! grow with the tree. So the most the heap holds past what it held before the write is 12 to 20 MB, it is reached
//! at the last row of the largest tree, and the ninety-nine small trees add nothing that stays. No lease is taken,
//! which `crates/hardwood/tests/loads.rs` holds and this does not read.
//!
//! Run by hand: `cargo run --release -p hardwood-measure --example restore`. It writes about 300 MB under the
//! system's temporary directory and removes it.

#[cfg(unix)]
mod reading {
    use std::time::Instant;

    use hardwood::{Db, Error};
    use hardwood_measure::heap::Counting;

    #[global_allocator]
    static HEAP: Counting = Counting;

    /// How many trees the restore plants.
    const TREES: u64 = 100;
    /// How many rows each of the small trees has.
    const SMALL: u64 = 1_000;
    /// How many rows the largest has: at about 130 bytes a row in its leaf, about 300 MB of pages.
    const LARGE: u64 = 2_300_000;
    /// How many bytes a value is.
    const VALUE: usize = 110;
    /// How many rows are given between two readings of the heap.
    const EVERY: u64 = 1_000;

    /// The value of row `n` of tree `tree`: bytes that differ from row to row.
    fn value(tree: u64, n: u64, into: &mut [u8]) {
        let mut x = (tree << 40 ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        for byte in into.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *byte = x.to_le_bytes()[3];
        }
    }

    /// What the heap held, at its most, past `before`.
    #[derive(Default)]
    struct Most {
        bytes: usize,
        tree: u64,
        row: u64,
    }

    impl Most {
        fn read(&mut self, before: usize, tree: u64, row: u64) -> usize {
            let now = HEAP.live().wrapping_sub(before);
            // A count that fell below where it began reads as a very large number: it is no most.
            if now > self.bytes && now < usize::MAX / 2 {
                *self = Most { bytes: now, tree, row };
            }
            now
        }
    }

    /// The most this process has had resident, in bytes.
    fn resident() -> u64 {
        // SAFETY: `usage` is a whole `rusage` for the call to fill, and `RUSAGE_SELF` asks for this process's.
        let usage = unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut usage);
            usage
        };
        // Linux says it in kibibytes and macOS in bytes.
        let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
        usage.ru_maxrss as u64 * unit
    }

    pub fn run() -> Result<(), Error> {
        let dir = std::env::temp_dir().join(format!("hardwood-restore-reading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::open(&dir)?;
        let resident_before = resident();
        let before = HEAP.live();
        let began = Instant::now();
        let mut most = Most::default();
        let mut lines = Vec::new();
        let mut buffer = [0_u8; VALUE];
        db.write(|tx| {
            // The largest is in the middle, so trees are loaded before it and after it.
            for tree in 0..TREES {
                let rows = if tree == TREES / 2 { LARGE } else { SMALL };
                let mut loading = tx.load();
                for n in 0..rows {
                    value(tree, n, &mut buffer);
                    loading.put(format!("row/{n:010}").as_bytes(), &buffer)?;
                    if n % EVERY == 0 {
                        let now = most.read(before, tree, n);
                        if rows == LARGE && n % (LARGE / 10) == 0 {
                            lines.push(format!("| the largest, {n} rows given | {now} |"));
                        }
                    }
                }
                let at_its_end = most.read(before, tree, rows);
                let loaded = loading.seal()?;
                let sealed = most.read(before, tree, rows);
                tx.plant(format!("tree/{tree:03}").as_bytes(), &loaded)?;
                drop(loaded);
                if rows == LARGE || tree == 0 || tree + 1 == TREES {
                    lines.push(format!("| tree {tree}, {rows} rows: all given | {at_its_end} |"));
                    lines.push(format!("| tree {tree}: sealed | {sealed} |"));
                    lines
                        .push(format!("| tree {tree}: planted, its load let go | {} |", most.read(before, tree, rows)));
                }
            }
            Ok::<(), Error>(())
        })?;
        let committed = HEAP.live().wrapping_sub(before);
        let took = began.elapsed();
        let file = std::fs::read_dir(&dir)
            .expect("the database's directory is listed")
            .filter_map(|entry| entry.ok()?.metadata().ok())
            .map(|data| data.len())
            .max()
            .unwrap_or(0);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);

        println!(
            "A restore of {TREES} trees in one write, the largest of {LARGE} rows; {SMALL} rows each of the rest."
        );
        println!("Keys of 14 bytes, values of {VALUE}. The heap is this thread's, counted as it is asked for.");
        println!();
        println!("| When | Heap held past what was held before the write, bytes |");
        println!("| --- | --- |");
        for line in &lines {
            println!("{line}");
        }
        println!("| the write committed | {committed} |");
        println!("| **the most, at tree {} row {}** | **{}** |", most.tree, most.row, most.bytes);
        println!();
        println!("| | |");
        println!("| --- | --- |");
        println!("| The largest file of the database, bytes | {file} |");
        println!("| The most the process had resident, bytes | {} (before the write {resident_before}) |", resident());
        println!("| The write took | {:.1} s |", took.as_secs_f64());
        println!("| The most the heap held, for each byte of that file | {:.4} |", most.bytes as f64 / file as f64);
        Ok(())
    }
}

#[cfg(unix)]
fn main() {
    reading::run().expect("the restore is made");
}

#[cfg(not(unix))]
fn main() {
    println!("the door's readings are taken on Unix");
}
