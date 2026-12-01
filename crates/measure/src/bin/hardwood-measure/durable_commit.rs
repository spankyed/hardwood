//! A small durable commit on LMDB as elmdb v2 makes one, alone and from four processes at once.

/// The first argument of a process this reading starts to commit beside it.
pub const WORKER: &str = "durable-commit-worker";

#[cfg(not(unix))]
pub fn read(
    _: &std::path::Path,
    _: &str,
    _: &hardwood_measure::conditions::Conditions,
) -> Result<hardwood_measure::record::Record, String> {
    Err("durable-commit is a reading of a Unix system: the LMDB baselines are taken on macOS and Linux".to_string())
}

#[cfg(not(unix))]
pub fn work(_: &std::path::Path) -> Result<(), String> {
    Err("durable-commit is a reading of a Unix system".to_string())
}

#[cfg(unix)]
pub use unix::{read, work};

#[cfg(unix)]
mod unix {
    use std::fs::{self, File};
    use std::io::{self, BufRead as _, BufReader, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::FileExt as _;
    use std::path::Path;
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::time::{Duration, Instant};

    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::lmdb::Env;
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};

    use super::WORKER;

    const CLAIM: &str = "baseline.durable-commit";
    const SAYS: &str =
        "LMDB as elmdb v2 uses it is read for a small durable commit, alone and from four processes at once.";
    /// The commit of elmdb whose way of opening LMDB and of making a commit durable this follows.
    const ELMDB: &str = "dbee3136";
    /// Keys in the tree before anything is timed, so that a commit copies a path of an ordinary depth.
    const KEYS: u64 = 100_000;
    const VALUE: usize = 100;
    const ROUNDS: usize = 200;
    /// Rounds at the head of a run that are not kept.
    const SETTLING: usize = 20;
    const PROCESSES: usize = 4;
    /// The slot elmdb v2 writes beside the data to seal a durable commit.
    const SLOT: usize = 4096;

    /// The 20-byte key of row `number` of writer `writer`: a prefix every key shares, as elmdb's keys do.
    fn key(writer: u8, number: u64) -> [u8; 20] {
        let mut key = *b"baseline/rw\0________";
        key[11] = writer;
        key[12..].copy_from_slice(&number.to_be_bytes());
        key
    }

    /// What elmdb v2's durability gate does after a commit to make it durable: under a lock that holds other
    /// processes out, flush LMDB, write the next of two alternating slots beside the data, and sync that file.
    struct Seal {
        lock: File,
        slots: File,
        sealed: u64,
    }

    impl Seal {
        fn open(dir: &Path) -> io::Result<Seal> {
            let open =
                |name: &str| File::options().read(true).write(true).create(true).truncate(false).open(dir.join(name));
            Ok(Seal { lock: open("synced.lock")?, slots: open("synced")?, sealed: 0 })
        }

        fn seal(&mut self, env: &Env) -> io::Result<()> {
            // SAFETY: the descriptor is open for as long as `self.lock` is; `flock` takes nothing else.
            if unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let sealed = (|| {
                env.sync()?;
                self.slots.write_all_at(&[0x5a; SLOT], (self.sealed % 2) * SLOT as u64)?;
                // On macOS this is `F_FULLFSYNC`, as it is for elmdb.
                self.slots.sync_all()
            })();
            self.sealed += 1;
            // The lock is let go by unlocking it: closing is not enough while a process is being started.
            // SAFETY: as above.
            if unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) } != 0 {
                return Err(io::Error::last_os_error());
            }
            sealed
        }
    }

    /// One writer: its environment, its seal, and the rows it has written.
    struct Writer {
        env: Env,
        seal: Seal,
        id: u8,
        written: u64,
    }

    impl Writer {
        fn open(dir: &Path, id: u8) -> io::Result<Writer> {
            Ok(Writer { env: Env::open(dir)?, seal: Seal::open(dir)?, id, written: 0 })
        }

        /// One small durable commit: one row put and committed, then sealed.
        fn commit(&mut self) -> io::Result<()> {
            let key = key(self.id, self.written);
            self.written += 1;
            self.env.commit(&[(&key, &[0xa5; VALUE])])?;
            self.seal.seal(&self.env)
        }

        /// How long each of the kept rounds took.
        fn run(&mut self) -> io::Result<Vec<Duration>> {
            let mut samples = Vec::with_capacity(ROUNDS);
            for round in 0..SETTLING + ROUNDS {
                let began = Instant::now();
                self.commit()?;
                if round >= SETTLING {
                    samples.push(began.elapsed());
                }
            }
            Ok(samples)
        }
    }

    /// A process started to commit beside this one.
    struct Beside {
        process: Child,
        says: BufReader<ChildStdout>,
        hears: ChildStdin,
    }

    impl Beside {
        fn start(dir: &Path, id: u8) -> io::Result<Beside> {
            let mut process = Command::new(std::env::current_exe()?)
                .arg(WORKER)
                .arg(dir)
                .env("HARDWOOD_MEASURE_WRITER", id.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let says = BufReader::new(process.stdout.take().expect("its output is piped"));
            let hears = process.stdin.take().expect("its input is piped");
            let mut beside = Beside { process, says, hears };
            if beside.said()? != "ready" {
                return Err(io::Error::other("a process started to commit beside this one did not get ready"));
            }
            Ok(beside)
        }

        fn said(&mut self) -> io::Result<String> {
            let mut said = String::new();
            self.says.read_line(&mut said)?;
            Ok(said.trim().to_string())
        }

        /// The time each of its rounds took, once it has run them.
        fn samples(mut self) -> io::Result<Vec<Duration>> {
            let mut samples = Vec::new();
            loop {
                let said = self.said()?;
                if said == "done" {
                    break;
                }
                let nanos: u64 = said.parse().map_err(|_| io::Error::other(format!("a writer said `{said}`")))?;
                samples.push(Duration::from_nanos(nanos));
            }
            self.process.wait()?;
            Ok(samples)
        }
    }

    /// What a process started by [`read`] does: open, say it is ready, wait to be told to go, commit, and say how
    /// long each round took. Told anything else, or nothing because its input ended, it ends without committing.
    pub fn work(dir: &Path) -> Result<(), String> {
        let id: u8 = std::env::var("HARDWOOD_MEASURE_WRITER").ok().and_then(|id| id.parse().ok()).unwrap_or(1);
        let worked = (|| -> io::Result<()> {
            let mut writer = Writer::open(dir, id)?;
            let mut out = io::stdout();
            writeln!(out, "ready")?;
            out.flush()?;
            // Only on being told to. If whoever started this is gone, its input ends and nothing is read: commit
            // nothing with nobody listening.
            let mut told = String::new();
            io::stdin().lock().read_line(&mut told)?;
            if told.trim() != "go" {
                return Ok(());
            }
            for sample in writer.run()? {
                writeln!(out, "{}", sample.as_nanos())?;
            }
            writeln!(out, "done")?;
            out.flush()
        })();
        worked.map_err(|error| format!("a writer failed: {error}"))
    }

    pub fn read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let dir = repository.join("target").join("measure").join("durable-commit");
        let failed = |error: io::Error| format!("the reading failed: {error}");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(failed)?;

        let mut writer = Writer::open(&dir, 0).map_err(failed)?;
        let page_size = writer.env.page_size();
        // The tree as it is before anything is timed, made durable once.
        for batch in 0..KEYS / 1000 {
            let keys: Vec<[u8; 20]> = (0..1000).map(|at| key(b'_', batch * 1000 + at)).collect();
            let puts: Vec<(&[u8], &[u8])> = keys.iter().map(|key| (key.as_slice(), [0xa5; VALUE].as_slice())).collect();
            writer.env.commit(&puts).map_err(failed)?;
        }
        writer.seal.seal(&writer.env).map_err(failed)?;

        let alone = Timing::of(writer.run().map_err(failed)?);

        let mut beside = Vec::new();
        for id in 1..PROCESSES {
            beside.push(Beside::start(&dir, id as u8).map_err(failed)?);
        }
        let began = Instant::now();
        for other in &mut beside {
            writeln!(other.hears, "go").and_then(|()| other.hears.flush()).map_err(failed)?;
        }
        let mut together = writer.run().map_err(failed)?;
        for other in beside {
            together.extend(other.samples().map_err(failed)?);
        }
        let took = began.elapsed();
        let together = Timing::of(together);
        let rate = (PROCESSES * (SETTLING + ROUNDS)) as f64 / took.as_secs_f64();
        drop(writer);
        fs::remove_dir_all(&dir).map_err(failed)?;

        let reading = format!(
            "alone, a small durable commit took {} at the median of {ROUNDS}; from {PROCESSES} processes at once it \
             took {} at the median, {rate:.0} commits a second between them.",
            say(alone.median()),
            say(together.median()),
        );
        let record = Record::new(
            CLAIM,
            SAYS,
            &reading,
            &format!(
                "One commit, from beginning its write transaction to the return of the sync that seals it. The \
                 commit puts one row, a {VALUE}-byte value under a 20-byte key, into a tree of {KEYS} such rows, \
                 with LMDB opened `MDB_NOSYNC` as elmdb opens it. It is then made durable the way elmdb's \
                 durability gate does for a strict commit: under a file lock that holds other processes out, \
                 `mdb_env_sync` with force, a {SLOT}-byte slot written to a file beside the data, and that file \
                 synced. The first {SETTLING} rounds of each run are not kept"
            ),
            command,
            conditions,
            "This is LMDB with elmdb's settings and elmdb's two syncs for a durable commit, and nothing of elmdb \
             above them: no rows packed, no indexes kept, no commit log. A commit through elmdb itself costs more. \
             It is the floor a kernel under elmdb is compared with. Two things elmdb's gate does while sealing are \
             left out, each small beside two syncs: it reads the active meta page, and it reads both slots of \
             the file beside the data before it writes one.",
        )
        .with("What was timed", "Alone", &alone.phrase())
        .with("Alone", &format!("From {PROCESSES} processes at once"), &format!(
                "{}; {rate:.0} commits a second between them, which is every commit of all {PROCESSES}, the ones not kept \
                 included, over the time from telling them to go until the last had finished, so fewer than \
                 {PROCESSES} were committing toward the end",
                together.phrase()
            ))
        .with("Program", "LMDB", &format!("`lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of {page_size} bytes, which it takes from the system"))
        .with("LMDB", "Follows", &format!("elmdb at `{ELMDB}`: `crates/elmdb-lmdb/src/env.rs` for how LMDB is opened, `crates/elmdb-storage/src/durability.rs` for how a commit is made durable"))
        .with("System", "Volume", &volume(&repository.join("target")));
        Ok(record)
    }
}
