//! What reading costs on LMDB as elmdb v2 uses it: a point read, a count over a range, and emptying an index.

#[cfg(not(unix))]
mod not_here {
    use hardwood_measure::conditions::Conditions;
    use hardwood_measure::record::Record;
    use std::path::Path;

    fn no() -> Result<Record, String> {
        Err(format!("{}the LMDB baselines are taken on macOS and Linux", crate::NOT_HERE))
    }
    pub fn point_read(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
    pub fn range_count(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
    pub fn drop_index(_: &Path, _: &str, _: &Conditions) -> Result<Record, String> {
        no()
    }
}
#[cfg(not(unix))]
pub use not_here::{drop_index, point_read, range_count};

#[cfg(unix)]
pub use unix::{drop_index, point_read, range_count};

#[cfg(unix)]
mod unix {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use std::{fs, io};

    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::lmdb::{Database, Env};
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};
    use hardwood_measure::trace::Rng;

    /// The commit of elmdb whose use of LMDB these follow.
    const ELMDB: &str = "dbee3136";
    const KEYS: u64 = 1_000_000;
    /// Rounds kept of each reading, and how many reads make one round where a single read is too short to time.
    const ROUNDS: usize = 200;
    const BATCH: u64 = 1_000;

    fn failed(error: io::Error) -> String {
        format!("the reading failed: {error}")
    }

    /// An environment in a directory of its own under the build's, emptied first.
    fn environment(repository: &Path, name: &str) -> io::Result<(PathBuf, Env)> {
        let dir = repository.join("target").join("measure").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let env = Env::open(&dir)?;
        Ok((dir, env))
    }

    /// Put `KEYS` rows into `database`, each key from `key` and every value `value`, and flush them.
    fn fill<const N: usize>(
        env: &Env,
        database: Database,
        key: impl Fn(u64) -> [u8; N],
        value: &[u8],
    ) -> io::Result<()> {
        const AT_ONCE: u64 = 10_000;
        for batch in 0..KEYS / AT_ONCE {
            let keys: Vec<[u8; N]> = (0..AT_ONCE).map(|at| key(batch * AT_ONCE + at)).collect();
            let puts: Vec<(&[u8], &[u8])> = keys.iter().map(|key| (key.as_slice(), value)).collect();
            env.commit_into(database, &puts)?;
        }
        env.sync()
    }

    /// What every one of these records says of LMDB and of the volume, after what it says of itself.
    fn about(record: Record, env_page: usize, repository: &Path) -> Record {
        record
            .with(
                "Program",
                "LMDB",
                &format!(
                    "`lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of {env_page} \
                     bytes, which it takes from the system"
                ),
            )
            .with("LMDB", "Follows", &format!("elmdb at `{ELMDB}`, for how LMDB is opened and read"))
            .with("System", "Volume", &volume(&repository.join("target")))
    }

    /// A 48-byte key: 36 bytes every key shares, as the keys of one field of one type do in elmdb, then the row.
    fn row_key(row: u64) -> [u8; 48] {
        let mut key = *b"elmdb/baseline/Type/point-read/field\0\0\0\0\0\0\0\0\0\0\0\0";
        key[36..44].copy_from_slice(&row.to_be_bytes());
        key
    }

    pub fn point_read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        const VALUE: usize = 100;
        let (dir, env) = environment(repository, "point-read").map_err(failed)?;
        let rows = env.rows();
        fill(&env, rows, row_key, &[0xa5; VALUE]).map_err(failed)?;

        let read = |row: u64, reading: &hardwood_measure::lmdb::Reading<'_>| -> io::Result<()> {
            match reading.get(rows, &row_key(row))? {
                Some((VALUE, _)) => Ok(()),
                other => Err(io::Error::other(format!("row {row} read as {other:?}"))),
            }
        };
        // Every page is read once before anything is timed.
        {
            let reading = env.read().map_err(failed)?;
            for row in 0..KEYS {
                read(row, &reading).map_err(failed)?;
            }
        }
        let tree = env.read().and_then(|reading| reading.shape(rows)).map_err(failed)?;
        let mut random = Rng::new(1);
        let mut inside = Vec::with_capacity(ROUNDS);
        let mut around = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            let reading = env.read().map_err(failed)?;
            let began = Instant::now();
            for _ in 0..BATCH {
                read(random.below(KEYS), &reading).map_err(failed)?;
            }
            inside.push(began.elapsed() / BATCH as u32);
            drop(reading);

            let began = Instant::now();
            for _ in 0..BATCH {
                let reading = env.read().map_err(failed)?;
                read(random.below(KEYS), &reading).map_err(failed)?;
            }
            around.push(began.elapsed() / BATCH as u32);
        }
        let (inside, around) = (Timing::of(inside), Timing::of(around));
        let page = env.page_size();
        drop(env);
        fs::remove_dir_all(&dir).map_err(failed)?;

        let record = Record::new(
            "baseline.point-read",
            "LMDB as elmdb v2 uses it is read for a point read among keys that share long prefixes.",
            &format!(
                "a point read took {} at the median inside one read transaction, and {} with a read transaction \
                 begun and ended around it.",
                say(inside.median()),
                say(around.median())
            ),
            &format!(
                "One `mdb_get` of a row chosen at random, and a pass over the bytes it found. The tree has {KEYS} \
                 rows, each a {VALUE}-byte value under a 48-byte key whose first 36 bytes every key shares. Every \
                 row is read once before anything is timed, so the file is in memory. A round is {BATCH} reads and \
                 its time is divided by that; {ROUNDS} rounds are kept of each kind, the two kinds taking turns"
            ),
            command,
            conditions,
            "This is the read under any elmdb query that fetches a row by its key: LMDB's own search and nothing of \
             elmdb's decoding above it. With the file in memory it is a measure of the tree's depth and of key \
             comparison, which is what prefix compression and a different page size would change.",
        )
        .with("What was timed", "Inside one read transaction", &inside.phrase())
        .with("Inside one read transaction", "With a read transaction around each read", &around.phrase())
        .with("With a read transaction around each read", "The tree", &tree.said());
        Ok(about(record, page, repository))
    }

    /// A 32-byte key of an index: 24 bytes every key shares, then the entry.
    fn index_key(entry: u64) -> [u8; 32] {
        let mut key = *b"elmdb/baseline/index/val\0\0\0\0\0\0\0\0";
        key[24..].copy_from_slice(&entry.to_be_bytes());
        key
    }

    pub fn range_count(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        const RANGE: u64 = 100_000;
        let (dir, env) = environment(repository, "range-count").map_err(failed)?;
        let index = env.database(c"index").map_err(failed)?;
        fill(&env, index, index_key, &[0; 8]).map_err(failed)?;

        let reading = env.read().map_err(failed)?;
        if reading.count(index, &index_key(0), &index_key(KEYS)).map_err(failed)? != KEYS {
            return Err("the index does not hold what was put in it".to_string());
        }
        let mut random = Rng::new(2);
        let mut samples = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            let from = random.below(KEYS - RANGE);
            let began = Instant::now();
            let counted = reading.count(index, &index_key(from), &index_key(from + RANGE)).map_err(failed)?;
            samples.push(began.elapsed());
            if counted != RANGE {
                return Err(format!("a range of {RANGE} keys was counted as {counted}"));
            }
        }
        let counts = Timing::of(samples);
        let a_key = Duration::from_nanos((counts.median().as_nanos() / u128::from(RANGE)) as u64);
        drop(reading);
        let page = env.page_size();
        drop(env);
        fs::remove_dir_all(&dir).map_err(failed)?;

        let record = Record::new(
            "baseline.range-count",
            "LMDB as elmdb v2 uses it is read for a count over a range.",
            &format!(
                "a count over {RANGE} keys took {} at the median of {ROUNDS}, which is {} a key.",
                say(counts.median()),
                say(a_key)
            ),
            &format!(
                "A cursor set at the first key of the range and stepped over every key to its end, counting, which \
                 is how elmdb counts where it has no shorter way. The index has {KEYS} entries, each an 8-byte \
                 value under a 32-byte key whose first 24 bytes every key shares; the range is {RANGE} of them, \
                 from a start chosen at random each round. The whole index is walked once before anything is timed"
            ),
            command,
            conditions,
            "LMDB keeps no count below a database's total, so a count over part of one costs a step for every key \
             in it. A tree that carries counts in its branches answers the same question in the depth of the tree.",
        )
        .with("What was timed", "One count", &counts.phrase());
        Ok(about(record, page, repository))
    }

    pub fn drop_index(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        const TIMES: usize = 5;
        let (dir, env) = environment(repository, "drop-index").map_err(failed)?;
        let index = env.database(c"index").map_err(failed)?;
        let mut samples = Vec::with_capacity(TIMES);
        let mut tree = None;
        for _ in 0..TIMES {
            fill(&env, index, index_key, &[0; 8]).map_err(failed)?;
            tree = Some(env.read().and_then(|reading| reading.shape(index)).map_err(failed)?);
            let began = Instant::now();
            env.empty(index).map_err(failed)?;
            samples.push(began.elapsed());
            let left =
                env.read().and_then(|reading| reading.count(index, &index_key(0), &index_key(KEYS))).map_err(failed)?;
            if left != 0 {
                return Err(format!("an emptied index still held {left} entries"));
            }
        }
        let drops = Timing::of(samples);
        let page = env.page_size();
        drop(env);
        fs::remove_dir_all(&dir).map_err(failed)?;

        let record = Record::new(
            "baseline.drop-index",
            "LMDB as elmdb v2 uses it is read for dropping a large index.",
            &format!("emptying an index of {KEYS} entries took {} at the median of {TIMES}.", say(drops.median())),
            &format!(
                "`mdb_drop` of a named database with the database kept, and the commit of that transaction, which \
                 is how elmdb empties an index. The commit is not synced. The index has {KEYS} entries, each an \
                 8-byte value under a 32-byte key, and is filled again and flushed before each of the {TIMES} times"
            ),
            command,
            conditions,
            "LMDB empties a database by walking its branch pages to hand every page back, so the cost grows with \
             the index, and here that is a few branch pages for some thousands of leaves, which is why it is \
             quick. These values are 8 bytes, which is its good case: where values are too large for a leaf it \
             reads every leaf as well, so this is not what dropping anything costs. An index never holds such \
             values. Five times is few; the spread is in the row above.",
        )
        .with("What was timed", "One emptying", &drops.phrase())
        .with("One emptying", "The tree before it", &tree.map_or_else(String::new, |tree| tree.said()));
        Ok(about(record, page, repository))
    }
}
