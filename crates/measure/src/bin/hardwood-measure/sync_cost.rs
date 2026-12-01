//! What each way to sync a file costs on macOS.

#[cfg(not(target_os = "macos"))]
pub fn read(
    _: &std::path::Path,
    _: &str,
    _: &hardwood_measure::conditions::Conditions,
) -> Result<hardwood_measure::record::Record, String> {
    Err("sync-cost is a reading of macOS: `F_BARRIERFSYNC` is its call".to_string())
}

#[cfg(target_os = "macos")]
pub use macos::read;

#[cfg(target_os = "macos")]
mod macos {
    use std::fs::{self, File};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt as _;
    use std::path::Path;
    use std::time::Instant;

    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};

    const CLAIM: &str = "os.barrier-fsync-cost.macos";
    const SAYS: &str = "`F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS.";
    /// Each kind of sync is timed in runs of its own, since what a sync costs depends on what the one before
    /// it left in the drive's cache, and a kernel that picks one kind calls it again and again.
    const RUNS: usize = 5;
    /// Rounds kept of each run.
    const KEPT: usize = 40;
    /// Rounds at the head of each run that are not kept: they carry what the run before left behind.
    const SETTLING: usize = 4;
    const BLOCK: usize = 4096;

    #[derive(Clone, Copy)]
    enum Sync {
        Fsync,
        Barrier,
        Full,
    }

    impl Sync {
        const ALL: [Sync; 3] = [Sync::Fsync, Sync::Barrier, Sync::Full];

        fn name(self) -> &'static str {
            match self {
                Sync::Fsync => "`fsync`",
                Sync::Barrier => "`F_BARRIERFSYNC`",
                Sync::Full => "`F_FULLFSYNC`",
            }
        }

        fn sync(self, file: &File) -> io::Result<()> {
            let descriptor = file.as_raw_fd();
            // SAFETY: the descriptor is open for as long as `file` is borrowed, and neither call takes anything
            // else: `fsync` has no other argument, and these two `fcntl` commands ignore theirs.
            let done = unsafe {
                match self {
                    Sync::Fsync => libc::fsync(descriptor),
                    Sync::Barrier => libc::fcntl(descriptor, libc::F_BARRIERFSYNC),
                    Sync::Full => libc::fcntl(descriptor, libc::F_FULLFSYNC),
                }
            };
            if done == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
        }
    }

    /// Where in the file the write before each sync goes.
    #[derive(Clone, Copy)]
    enum Place {
        /// Inside space that was written and synced before anything was timed: what a journal that writes into
        /// segments made ahead of need does.
        Inside,
        /// At the end of the file, so that every sync carries a change of its size: what making a segment late
        /// would cost.
        Extending,
    }

    pub fn read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let dir = repository.join("target").join("measure");
        fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let failed = |error: io::Error| format!("the reading failed: {error}");
        let inside = time(&dir, Place::Inside).map_err(failed)?;
        let extending = time(&dir, Place::Extending).map_err(failed)?;

        let medians: Vec<String> = Sync::ALL
            .iter()
            .zip(&inside)
            .map(|(sync, timing)| format!("{} took {}", sync.name(), say(timing.median())))
            .collect();
        let reading = format!(
            "writing inside space already there, at the median of {}, {}, {} and {}.",
            RUNS * KEPT,
            medians[0],
            medians[1],
            medians[2]
        );
        let mut record = Record::new(
            CLAIM,
            SAYS,
            &reading,
            &format!(
                "The sync call alone, after a {BLOCK}-byte write. Each kind is timed in {RUNS} runs of its own \
                 of {KEPT} rounds, the kinds taking the runs in turn and in a different order each time, and \
                 the first {SETTLING} rounds of every run are not kept, since they carry what the run before \
                 left in the drive's cache. The write goes inside a file that was written to its full size \
                 and synced with `F_FULLFSYNC` before anything was timed; the rows marked as extending the \
                 file write at its end instead, so each sync also carries a change of its size"
            ),
            command,
            conditions,
            "This is what the three calls cost on one machine and one drive. It says nothing of what each \
             guarantees: `fsync` on macOS does not ask the drive to flush, `F_BARRIERFSYNC` asks for ordering \
             and not for durability, and only `F_FULLFSYNC` asks for the write to be on the medium.",
        )
        .with("System", "Volume", &volume(&dir));
        // Each row goes straight after "What was timed", so the last added is the first read.
        for (sync, timing) in Sync::ALL.iter().zip(&extending).rev() {
            record = record.with("What was timed", &format!("{}, extending the file", sync.name()), &timing.phrase());
        }
        for (sync, timing) in Sync::ALL.iter().zip(&inside).rev() {
            record = record.with("What was timed", sync.name(), &timing.phrase());
        }
        Ok(record)
    }

    /// The time each kind of sync took, in runs of its own, after a write at `place`.
    fn time(dir: &Path, place: Place) -> io::Result<Vec<Timing>> {
        let path = dir.join("sync-cost.dat");
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path)?;
        let block = [0x5a_u8; BLOCK];
        let rounds = RUNS * Sync::ALL.len() * (SETTLING + KEPT);
        if let Place::Inside = place {
            for round in 0..rounds {
                file.write_all_at(&[0; BLOCK], (round * BLOCK) as u64)?;
            }
            Sync::Full.sync(&file)?;
        }
        let mut samples: Vec<Vec<_>> = Sync::ALL.iter().map(|_| Vec::new()).collect();
        let mut offset = 0;
        for run in 0..RUNS {
            for turn in 0..Sync::ALL.len() {
                let kind = (run + turn) % Sync::ALL.len();
                for round in 0..SETTLING + KEPT {
                    file.write_all_at(&block, offset)?;
                    offset += BLOCK as u64;
                    let began = Instant::now();
                    Sync::ALL[kind].sync(&file)?;
                    let took = began.elapsed();
                    if round >= SETTLING {
                        samples[kind].push(took);
                    }
                }
            }
        }
        drop(file);
        fs::remove_file(&path)?;
        Ok(samples.into_iter().map(Timing::of).collect())
    }
}
