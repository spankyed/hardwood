//! The speed claims of stage 5's gate: the door read beside LMDB as elmdb v2 uses it, in one program under one load,
//! for what each of stage 0's baselines read of LMDB alone.
//!
//! Each reading takes both, the two taking turns round by round, and says of each figure whether the door's holds
//! the claim. A record is a claim held (`xtask/src/ledger.rs` counts the file), so a reading in which the door's
//! does not hold is printed and refused as a failure, and no record is written of it.

#[cfg(not(unix))]
mod not_here {
    use hardwood_measure::conditions::Conditions;
    use hardwood_measure::record::Record;
    use std::path::Path;

    fn no() -> Result<Record, String> {
        Err(format!("{}LMDB is read beside the door on macOS and Linux", crate::NOT_HERE))
    }
    pub fn reads(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
    pub fn durable_commit(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
    pub fn step_and_reply_durable(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
    pub fn step_and_reply_unsynced(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
}
#[cfg(not(unix))]
pub use not_here::{durable_commit, reads, step_and_reply_durable, step_and_reply_unsynced};

#[cfg(unix)]
pub use unix::{durable_commit, reads, step_and_reply_durable, step_and_reply_unsynced};

#[cfg(unix)]
mod unix {
    use std::ops::Bound;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use std::{fs, io};

    use hardwood::{Db, Durability};
    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::door::{self, refused};
    use hardwood_measure::elmdb_v2::{ELMDB, ElmdbV2, Plan};
    use hardwood_measure::lmdb::{Database, Env};
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};
    use hardwood_measure::trace::{Commit, Rng, Shape, Trace};

    use crate::durable_commit::{self, PROCESSES, Seal, Store, Taken};

    fn failed(error: io::Error) -> String {
        format!("the reading failed: {error}")
    }

    fn door_failed(error: hardwood::Error) -> String {
        failed(refused(&error))
    }

    /// What went wrong inside a read or a write of the door: what it refused, or what was found.
    enum Wrong {
        Refused(hardwood::Error),
        Found(String),
    }

    impl From<hardwood::Error> for Wrong {
        fn from(error: hardwood::Error) -> Wrong {
            Wrong::Refused(error)
        }
    }

    fn wrong(wrong: Wrong) -> String {
        match wrong {
            Wrong::Refused(error) => door_failed(error),
            Wrong::Found(found) => format!("the reading failed: {found}"),
        }
    }

    /// A directory of its own for each of the two under the build's, emptied first.
    fn places(repository: &Path, reading: &str) -> io::Result<(PathBuf, PathBuf)> {
        let dir = repository.join("target").join("measure").join(reading);
        let _ = fs::remove_dir_all(&dir);
        let (lmdb, door) = (dir.join("lmdb"), dir.join("door"));
        fs::create_dir_all(&lmdb)?;
        fs::create_dir_all(&door)?;
        Ok((lmdb, door))
    }

    /// One figure read of both: LMDB's and the door's, and whether the door's holds the claim.
    struct Beside {
        what: String,
        lmdb: Timing,
        door: Timing,
        holds: bool,
    }

    impl Beside {
        /// The door's holds if its median is no more than LMDB's.
        fn no_slower(what: &str, lmdb: Timing, door: Timing) -> Beside {
            let holds = door.median() <= lmdb.median();
            Beside { what: what.to_string(), lmdb, door, holds }
        }

        /// The door's holds if its median is less than LMDB's.
        fn faster(what: &str, lmdb: Timing, door: Timing) -> Beside {
            let holds = door.median() < lmdb.median();
            Beside { what: what.to_string(), lmdb, door, holds }
        }

        /// The door's holds if its median is no more than `times` LMDB's.
        fn within(what: &str, lmdb: Timing, door: Timing, times: u32) -> Beside {
            let holds = door.median() <= lmdb.median() * times;
            Beside { what: what.to_string(), lmdb, door, holds }
        }

        /// A row of the record for a figure it shows and does not hold to its claim.
        fn shown(&self) -> String {
            format!("The door: {}. LMDB: {}. Not held to this claim.", self.door.phrase(), self.lmdb.phrase())
        }

        /// The two medians and the door's as a share of LMDB's, in a phrase.
        fn said(&self) -> String {
            format!(
                "{} {} on the door against {} on LMDB ({:.2} of LMDB's)",
                self.what,
                say(self.door.median()),
                say(self.lmdb.median()),
                self.door.median().as_secs_f64() / self.lmdb.median().as_secs_f64()
            )
        }

        /// A row of the record: both, each with its spread, and whether the door's holds.
        fn row(&self) -> String {
            format!(
                "The door: {}. LMDB: {}. {}",
                self.door.phrase(),
                self.lmdb.phrase(),
                if self.holds { "It holds." } else { "It does not hold." }
            )
        }
    }

    /// One figure as a record holds it: what it is, its row, and whether the door's holds.
    struct Held {
        what: String,
        row: String,
        holds: bool,
    }

    impl From<&Beside> for Held {
        fn from(figure: &Beside) -> Held {
            Held { what: figure.what.clone(), row: figure.row(), holds: figure.holds }
        }
    }

    /// The record, if every figure holds; if one does not, the record printed and refused, and nothing written.
    fn held(record: Record, figures: &[Beside]) -> Result<Record, String> {
        held_all(record, &figures.iter().map(Held::from).collect::<Vec<_>>())
    }

    /// As [`held`], of figures of any kind.
    fn held_all(record: Record, figures: &[Held]) -> Result<Record, String> {
        let record = figures.iter().fold(record, |record, figure| record.with("", &figure.what, &figure.row));
        let short: Vec<&str> =
            figures.iter().filter(|figure| !figure.holds).map(|figure| figure.what.as_str()).collect();
        if short.is_empty() {
            Ok(record)
        } else {
            Err(format!(
                "the claim does not hold, so no record is written. Not held: {}.\n\n{}",
                short.join("; "),
                record.markdown()
            ))
        }
    }

    /// What every one of these records says of the two programs, after what it says of itself.
    fn about(record: Record, page: Option<usize>, repository: &Path) -> Record {
        let page =
            page.map_or_else(String::new, |page| format!("; pages of {page} bytes, which it takes from the system"));
        record
            .with(
                "Program",
                "The door",
                "`hardwood`, in `crates/hardwood`, opened with no options: every sync it makes is made",
            )
            .with(
                "The door",
                "LMDB",
                &format!("`lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`{page}"),
            )
            .with("System", "Volume", &volume(&repository.join("target")))
    }

    // Reads.

    const READ_KEYS: u64 = 1_000_000;
    const READ_ROUNDS: usize = 200;
    const BATCH: u64 = 1_000;
    const RANGE: u64 = 100_000;
    const READ_VALUE: usize = 100;

    /// A 48-byte key: 36 bytes every key shares, then the row, as `baseline.point-read` has it.
    fn row_key(row: u64) -> [u8; 48] {
        let mut key = *b"elmdb/baseline/Type/point-read/field\0\0\0\0\0\0\0\0\0\0\0\0";
        key[36..44].copy_from_slice(&row.to_be_bytes());
        key
    }

    /// A 32-byte key of an index: 24 bytes every key shares, then the entry, as `baseline.range-count` has it.
    fn index_key(entry: u64) -> [u8; 32] {
        let mut key = *b"elmdb/baseline/index/val\0\0\0\0\0\0\0\0";
        key[24..].copy_from_slice(&entry.to_be_bytes());
        key
    }

    /// `READ_KEYS` rows into LMDB's `database` and the door's `tree`, keys from `key` and every value `value`: on
    /// LMDB in commits of ten thousand, on the door loaded aside and planted, each the quickest way it has.
    fn fill<const N: usize>(
        env: &Env,
        database: Database,
        db: &Db,
        tree: &[u8],
        key: impl Fn(u64) -> [u8; N],
        value: &[u8],
    ) -> Result<(), String> {
        const AT_ONCE: u64 = 10_000;
        for batch in 0..READ_KEYS / AT_ONCE {
            let keys: Vec<[u8; N]> = (0..AT_ONCE).map(|at| key(batch * AT_ONCE + at)).collect();
            let puts: Vec<(&[u8], &[u8])> = keys.iter().map(|key| (key.as_slice(), value)).collect();
            env.commit_into(database, &puts).map_err(failed)?;
        }
        env.sync().map_err(failed)?;
        let mut loading = db.load();
        for at in 0..READ_KEYS {
            loading.put(&key(at), value).map_err(door_failed)?;
        }
        let loaded = loading.seal().map_err(door_failed)?;
        db.write(|tx| tx.plant(tree, &loaded)).map_err(door_failed)?;
        Ok(())
    }

    fn the_rows(db: &Db, [keys, apart]: [&[u64]; 2], into: &mut [Duration; 2]) -> Result<(), String> {
        let read = |snap: &mut hardwood::Snap<'_>, row: u64| -> Result<(), Wrong> {
            // As LMDB's read: the bytes summed where they lie, given by a closure (E3).
            let summed = |value: &[u8]| (value.len(), value.iter().map(|byte| u64::from(*byte)).sum::<u64>());
            match snap.get_with(b"rows", &row_key(row), summed)? {
                Some((READ_VALUE, sum)) => {
                    std::hint::black_box(sum);
                    Ok(())
                }
                other => Err(Wrong::Found(format!("row {row} read as {other:?}"))),
            }
        };
        let began = Instant::now();
        db.read(|snap| keys.iter().try_for_each(|row| read(snap, *row))).map_err(wrong)?;
        into[0] = began.elapsed() / keys.len() as u32;
        let began = Instant::now();
        for row in apart {
            db.read(|snap| read(snap, *row)).map_err(wrong)?;
        }
        into[1] = began.elapsed() / apart.len() as u32;
        Ok(())
    }

    fn lmdb_rows(env: &Env, [keys, apart]: [&[u64]; 2], into: &mut [Duration; 2]) -> Result<(), String> {
        let rows = env.rows();
        let read = |reading: &hardwood_measure::lmdb::Reading<'_>, row: u64| -> io::Result<()> {
            match reading.get(rows, &row_key(row))? {
                Some((READ_VALUE, _)) => Ok(()),
                other => Err(io::Error::other(format!("row {row} read as {other:?}"))),
            }
        };
        let began = Instant::now();
        {
            let reading = env.read().map_err(failed)?;
            keys.iter().try_for_each(|row| read(&reading, *row)).map_err(failed)?;
        }
        into[0] = began.elapsed() / keys.len() as u32;
        let began = Instant::now();
        for row in apart {
            let reading = env.read().map_err(failed)?;
            read(&reading, *row).map_err(failed)?;
        }
        into[1] = began.elapsed() / apart.len() as u32;
        Ok(())
    }

    pub fn reads(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let (lmdb_dir, door_dir) = places(repository, "speed-reads").map_err(failed)?;
        let env = Env::open(&lmdb_dir).map_err(failed)?;
        let db = Db::open(&door_dir).map_err(door_failed)?;
        let index = env.database(c"index").map_err(failed)?;
        fill(&env, env.rows(), &db, b"rows", row_key, &[0xa5; READ_VALUE])?;
        fill(&env, index, &db, b"index", index_key, &[0; 8])?;

        // Every row and every entry is read once on both before anything is timed, so both files are in memory.
        let every: Vec<u64> = (0..READ_KEYS).collect();
        let mut unused = [Duration::ZERO; 2];
        lmdb_rows(&env, [&every, &every], &mut unused)?;
        the_rows(&db, [&every, &every], &mut unused)?;
        let whole = (Bound::Included(index_key(0).to_vec()), Bound::Excluded(index_key(READ_KEYS).to_vec()));
        let (scanned, _) = db.read(|snap| snap.scan(b"index", &whole, false, usize::MAX)).map_err(door_failed)?;
        let walked = env.read().and_then(|reading| reading.count(index, &index_key(0), &index_key(READ_KEYS)));
        if scanned.len() as u64 != READ_KEYS || walked.map_err(failed)? != READ_KEYS {
            return Err("an index does not hold what was put in it".to_string());
        }

        let mut random = Rng::new(1);
        let (mut lmdb, mut door) =
            ([Vec::new(), Vec::new(), Vec::new(), Vec::new()], [Vec::new(), Vec::new(), Vec::new(), Vec::new()]);
        for round in 0..READ_ROUNDS {
            // The reads with a snapshot around each are of keys of their own, so that neither kind reads what the
            // other has just brought into the cache.
            let keys: Vec<u64> = (0..BATCH).map(|_| random.below(READ_KEYS)).collect();
            let apart: Vec<u64> = (0..BATCH).map(|_| random.below(READ_KEYS)).collect();
            let from = random.below(READ_KEYS - RANGE);
            let range = (Bound::Included(index_key(from).to_vec()), Bound::Excluded(index_key(from + RANGE).to_vec()));
            let (mut on_lmdb, mut on_door) = ([Duration::ZERO; 4], [Duration::ZERO; 4]);
            let mut lmdb_round = || -> Result<(), String> {
                let mut points = [Duration::ZERO; 2];
                lmdb_rows(&env, [&keys, &apart], &mut points)?;
                on_lmdb[..2].copy_from_slice(&points);
                let reading = env.read().map_err(failed)?;
                let began = Instant::now();
                let counted = reading.count(index, &index_key(from), &index_key(from + RANGE)).map_err(failed)?;
                on_lmdb[2] = began.elapsed();
                let began = Instant::now();
                let rows = reading
                    .scan(
                        index,
                        (
                            Bound::Included(index_key(from).as_slice()),
                            Bound::Excluded(index_key(from + RANGE).as_slice()),
                        ),
                        false,
                        usize::MAX,
                    )
                    .map_err(failed)?;
                on_lmdb[3] = began.elapsed();
                if counted != RANGE || rows.len() as u64 != RANGE {
                    return Err(format!("LMDB counted a range of {RANGE} as {counted} and scanned {}", rows.len()));
                }
                Ok(())
            };
            let mut door_round = || -> Result<(), String> {
                let mut points = [Duration::ZERO; 2];
                the_rows(&db, [&keys, &apart], &mut points)?;
                on_door[..2].copy_from_slice(&points);
                let ((counted, rows), _) = db
                    .read(|snap| {
                        let began = Instant::now();
                        let counted = snap.count_in(b"index", &range)?;
                        on_door[2] = began.elapsed();
                        let began = Instant::now();
                        let rows = snap.scan(b"index", &range, false, usize::MAX)?;
                        on_door[3] = began.elapsed();
                        Ok::<_, hardwood::Error>((counted, rows.len() as u64))
                    })
                    .map_err(door_failed)?;
                if counted != RANGE || rows != RANGE {
                    return Err(format!("the door counted a range of {RANGE} as {counted} and scanned {rows}"));
                }
                Ok(())
            };
            if round.is_multiple_of(2) {
                lmdb_round()?;
                door_round()?;
            } else {
                door_round()?;
                lmdb_round()?;
            }
            for at in 0..4 {
                lmdb[at].push(on_lmdb[at]);
                door[at].push(on_door[at]);
            }
        }
        let [lmdb_in, lmdb_around, lmdb_count, lmdb_scan] = lmdb.map(Timing::of);
        let [door_in, door_around, door_count, door_scan] = door.map(Timing::of);
        let figures = [
            Beside::no_slower("A point read inside one snapshot", lmdb_in, door_in),
            Beside::no_slower("A point read with a snapshot begun and ended around it", lmdb_around, door_around),
            Beside::no_slower(&format!("A count over {RANGE} keys"), lmdb_count, door_count),
            Beside::no_slower(&format!("A scan of {RANGE} rows"), lmdb_scan, door_scan),
        ];
        let page = env.page_size();
        drop(env);
        drop(db);
        let _ = fs::remove_dir_all(lmdb_dir.parent().expect("it is in a directory of its own"));

        let reading = figures.iter().map(Beside::said).collect::<Vec<_>>().join("; ");
        let record = Record::new(
            "speed.reads-no-slower",
            "A point read and a range scan through the door are no slower than LMDB's baselines.",
            &format!("{reading}."),
            &format!(
                "On each, what `baseline.point-read` and `baseline.range-count` read of LMDB, the two taking turns \
                 round by round. A point read is of a row chosen at random among {READ_KEYS}, each a {READ_VALUE}-byte \
                 value under a 48-byte key whose first 36 bytes every key shares: {BATCH} of them make a round, read \
                 inside one snapshot, and {BATCH} others each with a snapshot of its own, and a round's time is \
                 divided by {BATCH}. LMDB's read sums the bytes it finds where they lie, and so does the door's, which a \
                 closure is given them for. A count and a scan are of a range of {RANGE} keys of an index of \
                 {READ_KEYS} entries, each an 8-byte value under a 32-byte key whose first 24 bytes every key \
                 shares, from a start chosen at random each round: LMDB's count steps a cursor over every key, as \
                 elmdb counts, and the door's is its own; each scan copies every row out. {READ_ROUNDS} rounds are \
                 kept. LMDB is filled in commits of ten thousand and the door by a load planted in one write, and \
                 every row of both is read once before anything is timed, so both files are in memory"
            ),
            command,
            conditions,
            "This is the door's read path against LMDB's on the same keys, the same rounds and the same load. Each \
             figure is held to the claim by its median, the door's no more than LMDB's; the spread is in its row. \
             Both files are in memory, so it is a reading of search and copying, not of the disk.",
        );
        held(about(record, Some(page), repository), &figures)
    }

    // Durable commits.

    pub fn durable_commit(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let dir = repository.join("target").join("measure").join("speed-durable-commit");
        let _ = fs::remove_dir_all(&dir);
        let on_lmdb = durable_commit::taken(&dir.join("lmdb"), Store::Lmdb).map_err(failed)?;
        let on_door = durable_commit::taken(&dir.join("door"), Store::Door).map_err(failed)?;
        let _ = fs::remove_dir_all(&dir);
        let Taken { alone: lmdb_alone, together: lmdb_together, rate: lmdb_rate, page_size } = on_lmdb;
        let Taken { alone: door_alone, together: door_together, rate: door_rate, .. } = on_door;
        let figures = [
            Beside::faster("A small durable commit alone", lmdb_alone, door_alone),
            Beside::faster(
                &format!("A small durable commit from {PROCESSES} processes at once"),
                lmdb_together,
                door_together,
            ),
        ];
        let reading = figures.iter().map(Beside::said).collect::<Vec<_>>().join("; ");
        let record = Record::new(
            "speed.durable-commit-faster",
            "A small durable commit, alone and from four processes, is faster than LMDB's baseline.",
            &format!(
                "{reading}; from {PROCESSES} at once, {door_rate:.0} commits a second between them on the door and \
                 {lmdb_rate:.0} on LMDB."
            ),
            &format!(
                "On each, what `baseline.durable-commit` reads of LMDB: one commit, from beginning its write to the \
                 return of what makes it durable, putting one row, a {}-byte value under a 20-byte key, into a tree \
                 of {} such rows; then the same from {PROCESSES} processes at once. LMDB's is made durable as \
                 elmdb's durability gate makes a strict commit: under a file lock, `mdb_env_sync` with force, a slot \
                 written to a file beside the data, and that file synced. The door's is `Db::write` and then \
                 `Db::wait_durable` of its commit, answered durable. LMDB's run comes first and the door's after, \
                 each in a directory of its own; the first {} rounds of each run are not kept, and {} are",
                durable_commit::VALUE,
                durable_commit::KEYS,
                durable_commit::SETTLING,
                durable_commit::ROUNDS
            ),
            command,
            conditions,
            "This is a commit made durable on each, against the same clock: on LMDB two syncs, the data file and the \
             slot, and on the door what its journal needs. Each figure is held to the claim by its median, the \
             door's less than LMDB's; the spread is in its row. The rates count every commit of all the processes, \
             the ones not kept included, over the time from telling them to go until the last had finished.",
        );
        held(about(record, page_size, repository), &figures)
    }

    // The step and the streamed reply.

    const STEP_ROUNDS: usize = 200;
    const STEP_SETTLING: usize = 20;
    const REPLIES: usize = 5;
    const REPLY_SETTLING: usize = 1;

    /// elmdb v2's lowering, LMDB under it, the door beside it, and what makes each durable: each plan made once and
    /// run on both.
    struct Both<'env> {
        env: &'env Env,
        elmdb: ElmdbV2<'env>,
        seal: Seal,
        db: Db,
    }

    impl Both<'_> {
        fn lmdb(&mut self, plan: &Plan, sealed: bool) -> io::Result<Duration> {
            let began = Instant::now();
            self.elmdb.run(plan)?;
            if sealed {
                self.seal.seal(self.env)?;
            }
            Ok(began.elapsed())
        }

        fn door(&mut self, plan: &Plan, sealed: bool) -> io::Result<Duration> {
            let began = Instant::now();
            let commit = door::run(&self.db, plan)?;
            if sealed {
                match self.db.wait_durable(commit.seq).map_err(|error| refused(&error))? {
                    Durability::Durable => {}
                    other => return Err(io::Error::other(format!("a commit of the door was answered {other:?}"))),
                }
            }
            Ok(began.elapsed())
        }

        /// Run `commit` on both, untimed.
        fn both(&mut self, commit: &Commit) -> io::Result<()> {
            let plan = self.elmdb.plan(commit)?;
            self.elmdb.run(&plan)?;
            door::run(&self.db, &plan).map(|_| ())
        }

        /// Run `commit` on both, the two in the order `round` gives, and say how long each took: LMDB's first.
        fn timed(&mut self, commit: &Commit, sealed: bool, round: usize) -> io::Result<(Duration, Duration)> {
            let plan = self.elmdb.plan(commit)?;
            if round.is_multiple_of(2) {
                let lmdb = self.lmdb(&plan, sealed)?;
                Ok((lmdb, self.door(&plan, sealed)?))
            } else {
                let door = self.door(&plan, sealed)?;
                Ok((self.lmdb(&plan, sealed)?, door))
            }
        }
    }

    /// How much more of its data file the door may have than LMDB has of its own, as a share of LMDB's: a quarter.
    const SIZE_SHARE: u64 = 4;
    /// How much the steps may grow the door's data file past what they grow LMDB's, beyond that share: 16 MiB.
    const SIZE_SLACK: u64 = 16 << 20;

    /// How long each data file is: LMDB's `data.mdb` and the door's `data`, what each has given out of the file.
    #[derive(Clone, Copy)]
    struct Sizes {
        lmdb: u64,
        door: u64,
    }

    impl Sizes {
        fn of(lmdb: &Path, door: &Path) -> io::Result<Sizes> {
            Ok(Sizes { lmdb: fs::metadata(lmdb.join("data.mdb"))?.len(), door: fs::metadata(door.join("data"))?.len() })
        }

        /// The door's no longer than LMDB's and a quarter of it.
        fn held(self, what: &str) -> Held {
            let holds = self.door <= self.lmdb + self.lmdb / SIZE_SHARE;
            Held { what: what.to_string(), row: self.row(holds), holds }
        }

        /// What the steps grew the door's by, from `before`, no more than they grew LMDB's, a quarter of LMDB's
        /// besides, and 16 MiB: a file whose free space is said again and again takes its own pages, and no more.
        fn grown(self, before: Sizes, what: &str) -> Held {
            let (lmdb, door) = (self.lmdb.saturating_sub(before.lmdb), self.door.saturating_sub(before.door));
            let holds = door <= lmdb + self.lmdb / SIZE_SHARE + SIZE_SLACK;
            Held { what: what.to_string(), row: Sizes { lmdb, door }.row(holds), holds }
        }

        fn row(self, holds: bool) -> String {
            format!(
                "The door: {} bytes. LMDB: {} bytes. {}",
                self.door,
                self.lmdb,
                if holds { "It holds." } else { "It does not hold." }
            )
        }
    }

    /// The `n`th flush of a reply as the exemplar writes one: 40 to 120 bytes, about 80.
    fn flush(n: u64) -> Vec<u8> {
        let len = 40 + (n * 37 % 81);
        (0..len).map(|at| b"abcdefghijklmnopqrstuvwxyz ,."[((n * 13 + at) % 29) as usize]).collect()
    }

    /// How many times LMDB's a step or a reply with nothing synced may take: `speed.step-and-reply-unsynced`.
    const UNSYNCED_TIMES: u32 = 3;
    /// [`UNSYNCED_TIMES`] as the claim says it.
    const UNSYNCED_SAID: &str = "three";

    /// The step and the reply made durable, held to faster than LMDB's; those with nothing synced shown beside.
    pub fn step_and_reply_durable(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        step_and_reply(repository, command, conditions, true)
    }

    /// The step and the reply with nothing synced, held to [`UNSYNCED_TIMES`] LMDB's; those made durable shown beside.
    pub fn step_and_reply_unsynced(
        repository: &Path,
        command: &str,
        conditions: &Conditions,
    ) -> Result<Record, String> {
        step_and_reply(repository, command, conditions, false)
    }

    /// Both readings are one run: `durable` says which three of the six figures the record holds to its claim.
    fn step_and_reply(
        repository: &Path,
        command: &str,
        conditions: &Conditions,
        durable: bool,
    ) -> Result<Record, String> {
        let (lmdb_dir, door_dir) = places(repository, "speed-step-and-reply").map_err(failed)?;
        let shape = Shape::APACK;
        let env = Env::open(&lmdb_dir).map_err(failed)?;
        let mut both = Both {
            env: &env,
            elmdb: ElmdbV2::open(&env, shape.text_indexed).map_err(failed)?,
            seal: Seal::open(&lmdb_dir).map_err(failed)?,
            db: Db::open(&door_dir).map_err(door_failed)?,
        };

        // The file as it stands before a step is taken, on both, made durable once.
        let mut trace = Trace::new(shape);
        for commit in trace.load() {
            let plan = both.elmdb.plan_of_a_load(&commit).map_err(failed)?;
            both.elmdb.run(&plan).map_err(failed)?;
            door::run(&both.db, &plan).map_err(failed)?;
        }
        both.seal.seal(&env).map_err(failed)?;
        both.db.wait_durable(both.db.committed()).map_err(door_failed)?;
        let loaded = Sizes::of(&lmdb_dir, &door_dir).map_err(failed)?;

        let mut steps = |sealed: bool| -> io::Result<(Timing, Timing)> {
            let (mut lmdb, mut door) = (Vec::new(), Vec::new());
            for round in 0..STEP_SETTLING + STEP_ROUNDS {
                let (on_lmdb, on_door) = both.timed(&trace.step(), sealed, round)?;
                if round >= STEP_SETTLING {
                    lmdb.push(on_lmdb);
                    door.push(on_door);
                }
            }
            Ok((Timing::of(lmdb), Timing::of(door)))
        };
        let (step_lmdb, step_door) = steps(false).map_err(failed)?;
        let (step_lmdb_sealed, step_door_sealed) = steps(true).map_err(failed)?;
        let stepped = Sizes::of(&lmdb_dir, &door_dir).map_err(failed)?;

        let mut replies = |in_segments: bool, sealed: bool| -> io::Result<(Timing, Timing)> {
            let (mut lmdb, mut door) = (Vec::new(), Vec::new());
            for reply in 0..REPLY_SETTLING + REPLIES {
                let commits =
                    if in_segments { trace.streamed_reply_as_the_app_writes_it() } else { trace.streamed_reply() };
                both.both(&commits[0])?;
                let (mut on_lmdb, mut on_door) = (Duration::ZERO, Duration::ZERO);
                for (at, commit) in commits[1..].iter().enumerate() {
                    let (lmdb, door) = both.timed(commit, sealed, at)?;
                    on_lmdb += lmdb;
                    on_door += door;
                }
                if reply >= REPLY_SETTLING {
                    lmdb.push(on_lmdb);
                    door.push(on_door);
                }
            }
            Ok((Timing::of(lmdb), Timing::of(door)))
        };
        let (app_lmdb, app_door) = replies(true, false).map_err(failed)?;
        let (app_lmdb_sealed, app_door_sealed) = replies(true, true).map_err(failed)?;
        let (plain_lmdb, plain_door) = replies(false, false).map_err(failed)?;
        let (plain_lmdb_sealed, plain_door_sealed) = replies(false, true).map_err(failed)?;

        // The reply as the exemplar writes one on the door: each flush a commit that appends what arrived to the
        // message's text, and nothing else. It is the door's alone, since LMDB has no append.
        let flushes = u64::from(shape.reply_flushes);
        let appended = |sealed: bool| -> Result<Timing, Wrong> {
            let mut samples = Vec::new();
            for reply in 0..REPLY_SETTLING + REPLIES {
                let message = format!("reply/{sealed}/{reply}").into_bytes();
                both.db.write(|tx| tx.append(b"messages", &message, b""))?;
                let began = Instant::now();
                for n in 0..flushes {
                    let arrived = flush(n);
                    let ((), commit) = both.db.write(|tx| tx.append(b"messages", &message, &arrived).map(|_| ()))?;
                    if sealed && both.db.wait_durable(commit.seq)? != Durability::Durable {
                        return Err(Wrong::Found("a flush was not answered durable".to_string()));
                    }
                }
                if reply >= REPLY_SETTLING {
                    samples.push(began.elapsed());
                }
            }
            Ok(Timing::of(samples))
        };
        let exemplar = appended(false).map_err(wrong)?;
        let exemplar_sealed = appended(true).map_err(wrong)?;
        let page = env.page_size();
        drop(both);
        drop(env);
        let _ = fs::remove_dir_all(lmdb_dir.parent().expect("it is in a directory of its own"));

        let handlers = shape.step_handlers;
        let unsynced = |what: &str, lmdb, door| Beside::within(what, lmdb, door, UNSYNCED_TIMES);
        let open = [
            unsynced(&format!("A step of {handlers} handlers, nothing synced"), step_lmdb, step_door),
            unsynced("A reply as the app writes one, nothing synced", app_lmdb, app_door),
            unsynced("A reply appended to, nothing synced", plain_lmdb, plain_door),
        ];
        let sealed = [
            Beside::faster(&format!("A step of {handlers} handlers, made durable"), step_lmdb_sealed, step_door_sealed),
            Beside::faster(
                "A reply as the app writes one, made durable at every flush",
                app_lmdb_sealed,
                app_door_sealed,
            ),
            Beside::faster("A reply appended to, made durable at every flush", plain_lmdb_sealed, plain_door_sealed),
        ];
        // The three the record's claim is of are held to it; the other three are in the record and held to nothing.
        let (figures, beside) = if durable { (sealed, open) } else { (open, sealed) };
        let reading = figures.iter().chain(&beside).map(Beside::said).collect::<Vec<_>>().join("; ");
        let steps = 2 * (STEP_SETTLING + STEP_ROUNDS);
        let sizes = [
            loaded.held("The data file after the load"),
            stepped.held(&format!("The data file after {steps} steps")),
            stepped.grown(loaded, &format!("What {steps} steps grew the data file by")),
        ];
        let (id, claim, held_by) = if durable {
            (
                "speed.step-and-reply-durable",
                "The step and the streamed reply, as their exemplars and made durable, are faster than LMDB's \
                 baselines for them."
                    .to_string(),
                "the door's less than LMDB's".to_string(),
            )
        } else {
            (
                "speed.step-and-reply-unsynced",
                format!(
                    "The step and the streamed reply, as their exemplars and with nothing synced, take no more than \
                     {UNSYNCED_SAID} times LMDB's baselines for them."
                ),
                format!("the door's no more than {UNSYNCED_TIMES} times LMDB's"),
            )
        };
        let record = Record::new(
            id,
            &claim,
            &format!(
                "{reading}. A reply of {flushes} flushes as the exemplar writes one, each an append and nothing \
                 else, took {} on the door, and {} made durable at every flush.",
                say(exemplar.median()),
                say(exemplar_sealed.median())
            ),
            &format!(
                "On each, what `baseline.step` and `baseline.streamed-reply` read of LMDB: what elmdb v2 asks of LMDB \
                 for a step of {handlers} handlers in three nested units, and for each flush of a reply of \
                 {flushes} as the app writes one and appended to, each made by the trace and planned once before \
                 the clock starts, and the same plan run on both. On the door each of elmdb's databases is a tree \
                 under its name and each child transaction a nested unit (`crates/measure/src/door.rs`). A step is \
                 timed from beginning its write to its commit, and made durable to the return of what makes it \
                 durable: on LMDB elmdb's seal of a strict commit, on the door `Db::wait_durable`. A reply is the sum \
                 of its flushes; the commit that makes the message is not timed. The two take turns, step by step \
                 and flush by flush. {STEP_ROUNDS} steps are kept of each run after {STEP_SETTLING}, and {REPLIES} \
                 replies after {REPLY_SETTLING}. The exemplar's reply is the door's alone: a message's text \
                 appended to with what arrived at each flush, of 40 to 120 bytes"
            ),
            command,
            conditions,
            &format!(
                "This is the same calls on both, under the same clock: what elmdb v2 asks of LMDB, asked of the door. \
                 It is the store against the store, and elmdb's own work above it is on neither. Each figure the \
                 claim is of is held to it by its median, {held_by}; the spread is in its row. The other three are \
                 the same run's, held by the record of the claim that is of them. The exemplar's reply writes less \
                 than either lowering, since it keeps no index on the text and sets nothing whole, so it is not \
                 held to the claim here: it is the reply as a caller on the door would write one, beside what the \
                 same work costs on both."
            ),
        )
        .with("What was timed", "Asked", &format!("elmdb at `{ELMDB}`, as `baseline.step` and `baseline.streamed-reply` follow it; `Shape::APACK`, seed {:#x}", shape.seed))
        .with("Asked", "The exemplar's reply", &format!("Appended to, nothing synced: {}. Made durable at every flush: {}", exemplar.phrase(), exemplar_sealed.phrase()))
        .with(
            "The exemplar's reply",
            "The data files",
            "Each is held as well: a door faster than LMDB that grows its file without bound is not the store the \
             claim is of. LMDB's `data.mdb` and the door's `data`, read after the load is made durable and after \
             the steps: the door's no longer than LMDB's and a quarter of it, and what the steps grew it by no more \
             than they grew LMDB's, a quarter of LMDB's besides, and 16 MiB",
        );
        let shown = beside.iter().map(|figure| Held { what: figure.what.clone(), row: figure.shown(), holds: true });
        let held_too: Vec<Held> = figures.iter().map(Held::from).chain(shown).chain(sizes).collect();
        held_all(about(record, Some(page), repository), &held_too)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn at(ms: u64) -> Timing {
            Timing::of(vec![Duration::from_millis(ms)])
        }

        /// What `speed.step-and-reply-unsynced` is held by: the bound itself holds, and a millisecond past it does
        /// not; and what `speed.step-and-reply-durable` is held by: less than LMDB's, and level is not less.
        #[test]
        fn a_figure_is_held_at_its_bound_and_not_past_it() {
            assert!(Beside::within("", at(10), at(30), 3).holds);
            assert!(!Beside::within("", at(10), at(31), 3).holds);
            assert!(Beside::within("", at(10), at(9), 3).holds);
            assert!(Beside::faster("", at(10), at(9)).holds);
            assert!(!Beside::faster("", at(10), at(10)).holds);
            assert_eq!(UNSYNCED_TIMES, 3, "the bound the claim says");
            assert_eq!(UNSYNCED_SAID, "three");
        }
    }
}
