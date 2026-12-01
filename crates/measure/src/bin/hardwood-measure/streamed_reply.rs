//! A reply streamed into a message, on LMDB as elmdb v2 puts it: as the app writes one today and as a caller would
//! with no workaround.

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
    use std::time::{Duration, Instant};
    use std::{fs, io};

    use hardwood_measure::conditions::{Conditions, volume};
    use hardwood_measure::elmdb_v2::{Counts, Db, ELMDB, ElmdbV2, Plan};
    use hardwood_measure::lmdb::Env;
    use hardwood_measure::record::Record;
    use hardwood_measure::timing::{Timing, say};
    use hardwood_measure::trace::{Shape, Trace};

    use crate::durable_commit::Seal;

    /// Replies written each way, with nothing synced and again sealed at every flush.
    const REPLIES: usize = 5;
    /// Replies written first each way, whose times are not kept.
    const SETTLING: usize = 1;

    /// What the replies of one run came to.
    struct Run {
        /// Each reply, from its first flush to its last.
        replies: Timing,
        /// Each flush that folded nothing: every flush, of a reply that is appended to.
        flushes: Timing,
        /// Each flush that also folded the segments into the text, if any did.
        folds: Option<Timing>,
        /// What the flushes asked of LMDB in all, and how many flushes that was.
        asked: (Counts, usize),
        /// Of that, what was asked of the two indexes on the text.
        of_indexes: Counts,
    }

    fn of_indexes(plan: &Plan) -> Counts {
        let mut plan = plan.clone();
        plan.acts.retain(|act| {
            use hardwood_measure::elmdb_v2::Act;
            matches!(
                act,
                Act::Get(Db::TextIndex | Db::TrigramIndex, _)
                    | Act::Put(Db::TextIndex | Db::TrigramIndex, ..)
                    | Act::Pack { db: Db::TextIndex | Db::TrigramIndex, .. }
                    | Act::Delete(Db::TextIndex | Db::TrigramIndex, _)
            )
        });
        plan.counts()
    }

    pub fn read(repository: &Path, command: &str, conditions: &Conditions) -> Result<Record, String> {
        let failed = |error: io::Error| format!("the reading failed: {error}");
        let dir = repository.join("target").join("measure").join("streamed-reply");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(failed)?;
        let shape = Shape::APACK;
        let env = Env::open(&dir).map_err(failed)?;
        let mut elmdb = ElmdbV2::open(&env, shape.text_indexed).map_err(failed)?;
        let mut seal = Seal::open(&dir).map_err(failed)?;

        // The file as it stands before a reply is written, flushed once.
        let mut trace = Trace::new(shape);
        for commit in trace.load() {
            elmdb.load(&commit).map_err(failed)?;
        }
        let loaded = elmdb.entities().map_err(failed)?;
        let [_, by_term, by_trigram] = elmdb.indexes().map_err(failed)?;
        seal.seal(&env).map_err(failed)?;

        // A flush is made by the trace, and what it asks of LMDB planned, before its clock starts: the text is
        // cut into terms there, so tokenizing is in no time read here. The commit that makes the message is not
        // timed either: the flushes that follow are what a streamed reply is.
        let mut run = |in_segments: bool, sealed: bool| -> io::Result<Run> {
            let (mut replies, mut flushes, mut folds) = (Vec::new(), Vec::new(), Vec::new());
            let (mut asked, mut of_the_indexes, mut counted) = (Counts::default(), Counts::default(), 0);
            for reply in 0..SETTLING + REPLIES {
                let commits =
                    if in_segments { trace.streamed_reply_as_the_app_writes_it() } else { trace.streamed_reply() };
                elmdb.commit(&commits[0])?;
                let mut whole = Duration::ZERO;
                for commit in &commits[1..] {
                    let plan = elmdb.plan(commit)?;
                    let indexes = of_indexes(&plan);
                    // A flush that set the text, of a reply written in segments, folded them into it.
                    let folded = in_segments && indexes.puts > 0;
                    let began = Instant::now();
                    elmdb.run(&plan)?;
                    if sealed {
                        seal.seal(&env)?;
                    }
                    let took = began.elapsed();
                    whole += took;
                    if reply >= SETTLING {
                        if folded { &mut folds } else { &mut flushes }.push(took);
                        asked += plan.counts();
                        of_the_indexes += indexes;
                        counted += 1;
                    }
                }
                if reply >= SETTLING {
                    replies.push(whole);
                }
            }
            Ok(Run {
                replies: Timing::of(replies),
                flushes: Timing::of(flushes),
                folds: (!folds.is_empty()).then(|| Timing::of(folds)),
                asked: (asked, counted),
                of_indexes: of_the_indexes,
            })
        };
        let app = run(true, false).map_err(failed)?;
        let app_sealed = run(true, true).map_err(failed)?;
        let plain = run(false, false).map_err(failed)?;
        let plain_sealed = run(false, true).map_err(failed)?;
        let page = env.page_size();
        drop(elmdb);
        drop(env);
        fs::remove_dir_all(&dir).map_err(failed)?;

        let flushes = shape.reply_flushes;
        let asked = |run: &Run| {
            let ((all, flushes), indexes) = (run.asked, run.of_indexes);
            let mean = |count: usize| count as f64 / flushes as f64;
            format!(
                "at the mean a flush is {:.0} gets, {:.0} puts of {:.1} KiB in all, {:.0} deletes and {:.1} child \
                 transactions; of those the two indexes on the text are {:.0} gets and {:.0} puts of {:.1} KiB",
                mean(all.gets),
                mean(all.puts),
                mean(all.put_bytes) / 1024.0,
                mean(all.deletes),
                mean(all.children),
                mean(indexes.gets),
                mean(indexes.puts),
                mean(indexes.put_bytes) / 1024.0,
            )
        };
        let timed = |run: &Run| {
            let folds = run.folds.as_ref().map_or_else(String::new, |folds| {
                format!("; a flush that folds, of {}: {}", folds.rounds(), folds.phrase())
            });
            format!(
                "A reply, of {REPLIES}: {}. A flush that folds nothing, of {}: {}{folds}",
                run.replies.phrase(),
                run.flushes.rounds(),
                run.flushes.phrase(),
            )
        };
        let record = Record::new(
            "baseline.streamed-reply",
            "LMDB as elmdb v2 uses it is read for a streamed reply of 240 flushes ending at 19 KiB, as the app writes \
             one today and as a caller would write one with no workaround.",
            &format!(
                "at least: a reply of {flushes} flushes took {} as the app writes one and {} appended to, at the \
                 median of {REPLIES} with nothing synced; sealed as a strict commit at every flush, {} and {}. It is \
                 a floor, since the rows of the text's two indexes are put and no text is tokenized under the \
                 clock: elmdb v2's own figure is 1.3 to 1.8 ms for each write of an indexed text.",
                say(app.replies.median()),
                say(plain.replies.median()),
                say(app_sealed.replies.median()),
                say(plain_sealed.replies.median()),
            ),
            &format!(
                "Each flush of a reply, from beginning its write transaction to its commit, and for the sealed rows \
                 to the return of the sync that seals it; a reply is the sum of its {flushes} flushes. The commit \
                 that makes the message is not timed. Written as the app writes one (`appendMessageText`), a flush \
                 reads the message, makes a segment row, links it to the message and reads the message's segments; \
                 when there are {} of them, and when the reply ends, it also reads the text, sets it whole, and \
                 unlinks and destroys each segment: a fold. Appended to, a flush sets the text whole with what \
                 arrived at its end, since elmdb v2 has no append. A text over 4,096 bytes is kept apart from its \
                 row, compressed, and setting it reads and decompresses what was there. Setting it also keeps its \
                 two indexes: the text index removes every term the text had and inserts every term it has, and the \
                 trigram index adds what the text had not held. A flush is made by the trace, and what it asks of \
                 LMDB planned, before the clock starts",
                shape.segments_before_fold,
            ),
            command,
            conditions,
            "This is what elmdb v2 asks of LMDB for a reply, with elmdb's sizes and none of elmdb's own work above \
             it. What is timed is LMDB's calls and the compressing and decompressing of rows and texts. What is \
             not: cutting a text into terms and trigrams, encoding an index's values, the cursor walks that \
             recompute a term's bounds, hooks, and the engine above the calls. What is assumed: the sizes of the \
             text index's shared values, which are formulas over what was put in the same bucket of 128 entities \
             (a block 18 bytes and 3 a document, positions 1 byte and 8 a document and 1.5 an occurrence) and a \
             trigram's bitmap, 16 bytes and 2 a document; that each write the app makes is a batch of its own with \
             the two child transactions elmdb opens for one; and the trace: a text of made-up words with the \
             vocabulary of prose, which zstd takes to 2.4 times smaller where prose goes further, and flushes of \
             80 bytes or so. The app does not run on elmdb v2 today: it pins v1, and the way it writes a reply was \
             made to get around what setting a text whole cost there.",
        )
        .with("What was timed", "As the app writes one, asked of LMDB", &format!("Counted: {}", asked(&app)))
        .with("As the app writes one, asked of LMDB", "As the app writes one, nothing synced", &timed(&app))
        .with("As the app writes one, nothing synced", "As the app writes one, sealed", &timed(&app_sealed))
        .with("As the app writes one, sealed", "Appended to, asked of LMDB", &format!("Counted: {}", asked(&plain)))
        .with("Appended to, asked of LMDB", "Appended to, nothing synced", &timed(&plain))
        .with("Appended to, nothing synced", "Appended to, sealed", &timed(&plain_sealed))
        .with(
            "Appended to, sealed",
            "The file",
            &format!(
                "The trace's, loaded first: {loaded} rows, of which {} are messages whose text carries a text index \
                 and a trigram index; {by_term} keys in the text index and {by_trigram} in the trigram index",
                shape.messages
            ),
        )
        .with(
            "Program",
            "LMDB",
            &format!(
                "`lmdb-master-sys` 0.2.6, opened `MDB_NOTLS`, `MDB_NOSYNC`, `MDB_NORDAHEAD`; pages of {page} bytes, \
                 which it takes from the system"
            ),
        )
        .with(
            "LMDB",
            "Follows",
            &format!(
                "elmdb at `{ELMDB}`: `crates/elmdb-engine/src/commit.rs` and `row.rs` for what a commit puts, \
                 `crates/elmdb-projections/src/text.rs` and `trigram.rs` for the indexes on a text; and the app's \
                 `appendMessageText` and `foldMessageText` for what a flush does"
            ),
        )
        .with("Follows", "Trace", &format!("`Shape::APACK`, seed {:#x}", shape.seed))
        .with("System", "Volume", &volume(&repository.join("target")));
        Ok(record)
    }
}
