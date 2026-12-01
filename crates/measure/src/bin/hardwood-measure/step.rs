//! An apack-state step of three nested units and ten handlers, on LMDB as elmdb v2 puts it.

#[cfg(not(unix))]
pub fn read(
    _: &std::path::Path,
    _: &str,
    _: &hardwood_measure::conditions::Conditions,
) -> Result<hardwood_measure::record::Record, String> {
    Err(format!("{}the LMDB baselines are taken on macOS and Linux", crate::NOT_HERE))
}

#[cfg(unix)]
pub use unix::read;

#[cfg(unix)]
mod unix {
    use std::path::Path;
    use std::time::Instant;
    use std::{fs, io};

    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::elmdb_v2::{Counts, ELMDB, ElmdbV2};
    use hardwood_measure::lmdb::Env;
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};
    use hardwood_measure::trace::{Shape, Trace};

    use crate::durable_commit::Seal;

    const ROUNDS: usize = 200;
    /// Rounds at the head of a run that are not kept.
    const SETTLING: usize = 20;

    pub fn read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let failed = |error: io::Error| format!("the reading failed: {error}");
        let dir = repository.join("target").join("measure").join("step");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(failed)?;
        let shape = Shape::APACK;
        let env = Env::open(&dir).map_err(failed)?;
        let mut elmdb = ElmdbV2::open(&env, shape.text_indexed).map_err(failed)?;
        let mut seal = Seal::open(&dir).map_err(failed)?;

        // The file as it stands before a step is taken, flushed once.
        let mut trace = Trace::new(shape);
        for commit in trace.load() {
            elmdb.load(&commit).map_err(failed)?;
        }
        let loaded = elmdb.entities().map_err(failed)?;
        let [by_status, by_term, by_trigram] = elmdb.indexes().map_err(failed)?;
        seal.seal(&env).map_err(failed)?;

        // A step is made by the trace, and what it asks of LMDB planned, before the clock starts: neither is in
        // its time.
        let mut asked = Counts::default();
        let mut run = |sealed: bool| -> io::Result<Timing> {
            let mut samples = Vec::with_capacity(ROUNDS);
            for round in 0..SETTLING + ROUNDS {
                let plan = elmdb.plan(&trace.step())?;
                asked += plan.counts();
                let began = Instant::now();
                elmdb.run(&plan)?;
                if sealed {
                    seal.seal(&env)?;
                }
                if round >= SETTLING {
                    samples.push(began.elapsed());
                }
            }
            Ok(Timing::of(samples))
        };
        let unsynced = run(false).map_err(failed)?;
        let sealed = run(true).map_err(failed)?;
        let page = env.page_size();
        let mean = |count: usize| count as f64 / (2 * (SETTLING + ROUNDS)) as f64;
        drop(elmdb);
        drop(env);
        fs::remove_dir_all(&dir).map_err(failed)?;

        let handlers = shape.step_handlers;
        let record = Record::new(
            "baseline.step",
            "LMDB as elmdb v2 uses it is read for an apack-state step with three nested units and ten handlers.",
            &format!(
                "a step of {handlers} handlers took {} at the median of {ROUNDS} with nothing synced, and {} sealed \
                 as a strict commit.",
                say(unsynced.median()),
                say(sealed.median())
            ),
            &format!(
                "One step, from beginning its write transaction to its commit, and for the sealed row to the return \
                 of the sync that seals it. A step is {handlers} handlers, each making one repository command that \
                 makes a row or changes one. Each level is an LMDB child transaction, as a savepoint is in elmdb \
                 v2: one for the handler, one for the command, one the engine wraps the command's batch in, and \
                 one it begins and commits to flush its indexes, so {} children in all under the step's own \
                 transaction. A row made is a get and a put of the sequence, the external id put if absent, the \
                 row and its place in the list of its type; a row changed is read twice and put again; an index \
                 entry made or moved is, for each value, a get and a put of the value's count and of the bucket \
                 of 256 entity keys the row is in. The step ends with the commit sequence, the commit \
                 log's entry and its trim. The step is made by the trace, and what it asks of LMDB planned, before \
                 the clock starts",
                handlers * 4
            ),
            command,
            conditions,
            "This is what elmdb v2 asks of LMDB for a step, with elmdb's sizes and none of elmdb's own work above \
             it, so it is a floor. Three things are assumed. The index on status is one value index over the rows of every \
             type; whether the app's schema compiles to exactly that was not determined. The fourth child transaction, the one for \
             flushing indexes, is included though it was not confirmed that elmdb opens it when no index has \
             anything pending. And what a handler writes is the trace's: one row of 60 to 310 bytes, half of them \
             changes to a row that is there. apack-state's own checks run on an older elmdb, where a level is an \
             undo log inside one transaction and not a child transaction; this follows the newer.",
        )
        .with(
            "What was timed",
            "Asked of LMDB",
            &format!(
                "Counted, over every step of both runs: at the mean a step is {:.1} gets, {:.1} puts of {:.0} bytes \
                 in all, {:.1} deletes and {:.0} child transactions",
                mean(asked.gets),
                mean(asked.puts),
                mean(asked.put_bytes),
                mean(asked.deletes),
                mean(asked.children),
            ),
        )
        .with(
            "Asked of LMDB",
            "The file",
            &format!(
                "The trace's, loaded first: {loaded} rows, of which {} are messages whose text carries a text index \
                 and a trigram index, as the app's does; {by_status} keys in the index on status, {by_term} in the \
                 text index and {by_trigram} in the trigram index",
                shape.messages
            ),
        )
        .with("The file", "Nothing synced", &unsynced.phrase())
        .with("Nothing synced", "Sealed as a strict commit", &sealed.phrase())
        .with(
            "Program",
            "LMDB",
            &format!(
                "`lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of {page} bytes, \
                 which it takes from the system"
            ),
        )
        .with("LMDB", "Follows", &format!("elmdb at `{ELMDB}`: `crates/elmdb-engine/src/commit.rs` and `row.rs` for what a commit puts, `crates/elmdb-projections/src/text.rs` and `trigram.rs` for the indexes on a text, `crates/elmdb-lmdb/src/txn.rs` for a savepoint as a child transaction"))
        .with("Follows", "Trace", &format!("`Shape::APACK`, seed {:#x}", shape.seed))
        .with("System", "Volume", &volume(&repository.join("target")));
        Ok(record)
    }
}
