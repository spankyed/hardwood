//! What a page of 4, 8 and 16 KiB costs a file shaped like apack's, on a system whose own pages are 16 KiB.
//!
//! Two kinds of thing are read. What a page size does to the tree is counted, from the trace and the layout
//! `journal-volume` counts with: how deep the tree is, how large the file, how many bytes a commit writes. What
//! those bytes cost is timed: that many pages written into a file, and a hundred commits' worth of them synced, as
//! a checkpoint syncs them.
//!
//! The timed part is taken two ways, because where a commit's pages go decides it. On a system of 16 KiB pages a
//! write of a 4 KiB page makes the whole 16 KiB one to be written back. Scattered, each of a commit's pages
//! dirties a system page of its own; in one run, four of them share one. A copy-on-write tree takes a commit's
//! pages from free extents, so the truth is between the two and nearer the second, and the allocator decides
//! which.

/// The page sizes read.
#[cfg(unix)]
const PAGES: [usize; 3] = [4096, 8192, 16384];

#[cfg(not(unix))]
pub fn read(
    _: &std::path::Path,
    _: &str,
    _: &hardwood_measure::conditions::Conditions,
) -> Result<hardwood_measure::record::Record, String> {
    Err(format!("{}page-size is taken on Apple Silicon, whose own pages are 16 KiB", crate::NOT_HERE))
}

#[cfg(unix)]
pub use unix::read;

#[cfg(unix)]
mod unix {
    use std::fs::{self, File};
    use std::io;
    use std::os::unix::fs::FileExt as _;
    use std::path::Path;
    use std::time::Instant;

    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::layout::{Format, Layout};
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};
    use hardwood_measure::trace::{Contents, Op, Rng, Shape, Trace, Tree};

    use super::PAGES;
    use crate::journal_volume::{Volume, counted};

    const CLAIM: &str = "page.size";
    const SAYS: &str = "The page size is chosen from readings at 4, 8 and 16 KiB on Apple Silicon.";
    const STEPS: usize = 1000;
    const REPLIES: usize = 20;
    /// The file the timed pages are written into: larger than the trees of the trace, smaller than memory.
    const FILE: u64 = 256 << 20;
    /// Steps between one sync and the next, as commits are between checkpoints.
    const BETWEEN_SYNCS: usize = 100;

    /// The trace's file laid out at one page size: the pages of its trees, and of its large values.
    fn laid_out(shape: Shape, page: usize) -> (usize, usize) {
        let load = Trace::new(shape).load();
        let mut layout = Layout::new(page, Format::CAUTIOUS);
        layout.load(&load);
        let mut contents = Contents::new();
        let mut of_values = 0;
        for op in load.iter().flat_map(|commit| commit.ops()) {
            contents.apply(op).expect("a load puts and nothing else");
            if let Op::Put { tree: Tree::Large, value, .. } = op {
                of_values += (value.len as usize).div_ceil(page);
            }
        }
        (layout.pages(), of_values)
    }

    /// Where a step's pages go in the file.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Placed {
        /// Each at a place of its own, chosen at random.
        Scattered,
        /// One after another, from a place chosen at random.
        InARun,
    }

    /// Write a step's pages `STEPS` times into a file, and sync every `BETWEEN_SYNCS` steps: how long a step's
    /// writes took, and how long each sync.
    fn timed(dir: &Path, page: usize, pages_a_step: usize, placed: Placed) -> io::Result<(Timing, Timing)> {
        let path = dir.join(format!("pages-{page}.dat"));
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path)?;
        // The file is written whole and synced first, so that no write of a page has to make room for it.
        let filler = vec![0x5a_u8; 1 << 20];
        for megabyte in 0..FILE >> 20 {
            file.write_all_at(&filler, megabyte << 20)?;
        }
        file.sync_all()?;

        let block = vec![0xa5_u8; page];
        let mut rng = Rng::new(page as u64);
        let (mut writes, mut syncs) = (Vec::with_capacity(STEPS), Vec::new());
        for step in 0..STEPS {
            let began = Instant::now();
            // A run begins where all of it fits.
            let run = rng.below(FILE / page as u64 - pages_a_step as u64) * page as u64;
            for at in 0..pages_a_step {
                let offset = match placed {
                    Placed::Scattered => rng.below(FILE / page as u64) * page as u64,
                    Placed::InARun => run + (at * page) as u64,
                };
                file.write_all_at(&block, offset)?;
            }
            writes.push(began.elapsed());
            if (step + 1) % BETWEEN_SYNCS == 0 {
                let began = Instant::now();
                // On macOS this is `F_FULLFSYNC`.
                file.sync_all()?;
                syncs.push(began.elapsed());
            }
        }
        drop(file);
        fs::remove_file(&path)?;
        Ok((Timing::of(writes), Timing::of(syncs)))
    }

    fn kib(bytes: f64) -> String {
        format!("{:.0} KiB", bytes / 1024.0)
    }

    pub fn read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let failed = |error: io::Error| format!("the reading failed: {error}");
        let shape = Shape::APACK;
        let Volume { steps, appends, rows, .. } = counted(shape, STEPS, REPLIES);
        let dir = repository.join("target").join("measure").join("page-size");
        fs::create_dir_all(&dir).map_err(failed)?;

        let mut rows_said = Vec::new();
        let mut in_brief = Vec::new();
        for (at, page) in PAGES.into_iter().enumerate() {
            let (of_trees, of_values) = laid_out(shape, page);
            let megabytes = ((of_trees + of_values) * page) as f64 / f64::from(1 << 20);
            let pages_a_step = (steps.pages[at] / page as f64).round() as usize;
            let (writes, syncs) = timed(&dir, page, pages_a_step, Placed::Scattered).map_err(failed)?;
            let (run_writes, run_syncs) = timed(&dir, page, pages_a_step, Placed::InARun).map_err(failed)?;
            in_brief.push(format!(
                "{} written a step, in {} scattered and {} in a run, and a hundred steps of them synced in {} and {}",
                kib(steps.pages[at]),
                say(writes.median()),
                say(run_writes.median()),
                say(syncs.median()),
                say(run_syncs.median())
            ));
            rows_said.push((
                format!("At {} KiB", page / 1024),
                format!(
                    "Counted: the tree of rows is {} leaves under {} levels of branch; the file is {megabytes:.0} MiB, \
                     {of_trees} pages of trees and {of_values} of large values; a step writes {} in {pages_a_step} \
                     pages, and a flush that appends to a reply {}. Timed, scattered: a step's {pages_a_step} pages \
                     written, {}; {BETWEEN_SYNCS} steps of them synced, {}. Timed, in a run: written, {}; synced, {}",
                    rows[at].0,
                    rows[at].1,
                    kib(steps.pages[at]),
                    kib(appends.pages[at]),
                    writes.phrase(),
                    syncs.phrase(),
                    run_writes.phrase(),
                    run_syncs.phrase(),
                ),
            ));
        }
        fs::remove_dir(&dir).map_err(failed)?;

        let mut record = Record::new(
            CLAIM,
            SAYS,
            &format!(
                "at 4 KiB, {}; at 8 KiB, {}; at 16 KiB, {}. The tree of rows is {} levels of branch deep at all \
                 three.",
                in_brief[0], in_brief[1], in_brief[2], rows[0].1
            ),
            &format!(
                "Two things. Counted, from `Shape::APACK` loaded and then {STEPS} steps and {REPLIES} streamed \
                 replies, as `journal-volume` counts: where the keys lie in pages of each size, and so how deep \
                 the tree is, how large the file, and how many pages a commit writes. Timed: that many pages of \
                 that size written with `pwrite` into a file of {} MiB that was written whole and synced first, \
                 once for each of {STEPS} steps, with the file synced every {BETWEEN_SYNCS} steps as a checkpoint \
                 syncs the data file. Twice over: each page at a place of its own chosen at random, and a step's \
                 pages one after another from a place chosen at random. A step's time is of its writes alone",
                FILE >> 20
            ),
            command,
            conditions,
            "A commit writes its pages and syncs only the journal; the pages are synced at a checkpoint. So the \
             first time is what a page size adds to every commit and the second what it adds to every checkpoint. \
             Neither is a reading of the kernel, which is not built: the pages are the count's and the bytes in \
             them are filler. Where a commit's pages go is the allocator's doing. A copy-on-write tree takes them \
             from free extents one after another, so the kernel is between the two placements and nearer the run; \
             if a small page does well in a run and badly scattered, what that shows is a rule for the allocator \
             and not a page size. The pages are written with `pwrite` here. Written through the map, as the design \
             has it on Windows, a store into part of a system page makes the same page to be written back and \
             saves the call. What this cannot show is a read. The tree is as deep at each size, so a point read \
             touches as many pages at each, and on a system whose own pages are 16 KiB a page of 4 KiB is read \
             with its three neighbours whether it wants them or not. Whether a write of a quarter of the system's \
             page costs a read of the rest is in the first time, with the file in memory, and not with it cold. \
             And a write of a quarter of the system's page makes the whole of that page one to be written back, \
             which is in the second.",
        );
        for (name, said) in rows_said.into_iter().rev() {
            record = record.with("What was timed", &name, &said);
        }
        Ok(record.with("System", "Volume", &volume(&repository.join("target"))))
    }
}
