//! Take a reading and, when asked and the machine is quiet, write its record.
//!
//! `hardwood-measure <reading> [--record] [--loaded]`
//!
//! Without `--record` the reading is printed and nothing is kept. With it, the record is written into `records/`
//! unless the machine is loaded, since a reading taken then is not worth keeping. `--loaded` writes it anyway; the
//! record says what the load was either way. A record is never written from a repository with changes that are
//! not committed: commit the program, take the reading, then commit the record.
//!
//! Readings: `sync-cost` (macOS), what each of the three ways to sync a file costs after a small append.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use hardwood_measure::conditions::Conditions;

const USAGE: &str = "hardwood-measure <reading> [--record] [--loaded]\n\n  sync-cost   macOS: fsync, F_BARRIERFSYNC and F_FULLFSYNC after a 4 KiB append";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (flags, readings): (Vec<&str>, Vec<&str>) =
        args.iter().map(String::as_str).partition(|arg| arg.starts_with("--"));
    let (record, loaded) = (flags.contains(&"--record"), flags.contains(&"--loaded"));
    let [reading] = readings.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if flags.iter().any(|flag| !["--record", "--loaded"].contains(flag)) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }

    let repository = repository();
    let conditions = Conditions::read(&repository);
    eprintln!(
        "machine  {}\nsystem   {}\nload     {}\ncommit   {}",
        conditions.machine,
        conditions.system,
        conditions.load_said(),
        conditions.commit
    );
    if record && conditions.changed {
        eprintln!(
            "\nthe repository has changes that are not committed: the reading would be of a program no commit holds. Nothing was read."
        );
        return ExitCode::FAILURE;
    }
    if record && !loaded && !conditions.quiet() {
        eprintln!("\nthe machine is loaded: a reading taken now is not worth keeping. Nothing was read.");
        return ExitCode::FAILURE;
    }

    let command = format!("cargo run --release -p hardwood-measure -- {}", args.join(" "));
    let taken = match *reading {
        "sync-cost" => sync_cost::read(&repository, &command, &conditions),
        _ => Err(USAGE.to_string()),
    };
    let taken = match taken {
        Ok(taken) => taken,
        Err(problem) => {
            eprintln!("\n{problem}");
            return ExitCode::FAILURE;
        }
    };
    println!("\n{}", taken.markdown());
    if record {
        match taken.write(&repository) {
            Ok(path) => eprintln!("written to {}", path.display()),
            Err(error) => {
                eprintln!("the record was not written: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

/// The repository: two directories above this crate.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the crate sits in the repository")
}

/// What each way to sync a file costs on macOS.
mod sync_cost {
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
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::FileExt as _;
        use std::path::Path;
        use std::time::Instant;
        use std::{io, iter};

        use hardwood_measure::conditions::{Conditions, volume};
        use hardwood_measure::record::Record;
        use hardwood_measure::timing::{Timing, say};

        const CLAIM: &str = "os.barrier-fsync-cost.macos";
        const SAYS: &str = "`F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS.";
        /// Rounds kept, after the ones thrown away while the file and the device settle.
        const ROUNDS: usize = 200;
        const WARMING: usize = 20;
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

        pub fn read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
            let dir = repository.join("target").join("measure");
            fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
            let timings = time(&dir).map_err(|error| format!("the reading failed: {error}"))?;

            let medians: Vec<String> = Sync::ALL
                .iter()
                .zip(&timings)
                .map(|(sync, timing)| format!("{} took {}", sync.name(), say(timing.median())))
                .collect();
            let reading = format!("at the median of {ROUNDS}, {}, {} and {}.", medians[0], medians[1], medians[2]);
            let mut record = Record::new(
                CLAIM,
                SAYS,
                &reading,
                &format!(
                    "The sync call alone, after a {BLOCK}-byte write at the end of one file. The three kinds take turns, \
                     one of each a round, so that drift falls on all of them alike. The first {WARMING} rounds are not kept"
                ),
                command,
                conditions,
                "This is what the three calls cost on one machine and one drive. It says nothing of what each \
                 guarantees: `fsync` on macOS does not ask the drive to flush, `F_BARRIERFSYNC` asks for ordering \
                 and not for durability, and only `F_FULLFSYNC` asks for the write to be on the medium.",
            )
            .with("System", "Volume", &volume(&dir));
            // Each goes straight after "What was timed", so the last added is the first read.
            for (sync, timing) in Sync::ALL.iter().zip(&timings).rev() {
                record = record.with("What was timed", sync.name(), &timing.phrase());
            }
            Ok(record)
        }

        /// The time each kind of sync took, a round of each at a time.
        fn time(dir: &Path) -> io::Result<Vec<Timing>> {
            let path = dir.join("sync-cost.dat");
            let file = File::options().read(true).write(true).create(true).truncate(true).open(&path)?;
            let block = [0x5a_u8; BLOCK];
            let mut samples: Vec<Vec<_>> = iter::repeat_with(Vec::new).take(Sync::ALL.len()).collect();
            let mut offset = 0;
            for round in 0..WARMING + ROUNDS {
                for (kind, sync) in Sync::ALL.into_iter().enumerate() {
                    file.write_all_at(&block, offset)?;
                    offset += BLOCK as u64;
                    let began = Instant::now();
                    sync.sync(&file)?;
                    let took = began.elapsed();
                    if round >= WARMING {
                        samples[kind].push(took);
                    }
                }
            }
            drop(file);
            fs::remove_file(&path)?;
            Ok(samples.into_iter().map(Timing::of).collect())
        }
    }
}
