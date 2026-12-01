//! The trace replayed as elmdb v2 would put it lands in LMDB, and asks of LMDB what elmdb asks.
#![cfg(unix)]

use std::fs;
use std::path::Path;

use hardwood_measure::elmdb_v2::{Act, Counts, Db, ElmdbV2, Plan};
use hardwood_measure::lmdb::Env;
use hardwood_measure::trace::{Commit, Shape, Trace};

fn fresh(name: &str) -> Env {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    Env::open(&dir).expect("the environment opens")
}

fn loaded<'env>(env: &'env Env, trace: &mut Trace) -> ElmdbV2<'env> {
    let mut elmdb = ElmdbV2::open(env, trace.shape().text_indexed).expect("elmdb's databases open");
    for commit in trace.load() {
        elmdb.load(&commit).expect("a commit of the load is put");
    }
    elmdb
}

/// Every child a plan begins it commits, and none is committed that was not begun.
fn deepest(plan: &Plan) -> usize {
    let (mut open, mut deepest) = (0_usize, 0);
    for act in &plan.acts {
        match act {
            Act::Child => open += 1,
            Act::CommitChild => open = open.checked_sub(1).expect("a child is committed that was not begun"),
            _ => {}
        }
        deepest = deepest.max(open);
    }
    assert_eq!(open, 0, "a child is left open");
    deepest
}

fn of(acts: &[Act], db: Db) -> Counts {
    let about = |act: &&Act| match act {
        Act::Get(at, _) | Act::Unpack(at, _) | Act::Put(at, ..) | Act::PutIfAbsent(at, ..) => *at == db,
        Act::Pack { db: at, .. } | Act::Delete(at, _) | Act::Walk(at, _) => *at == db,
        Act::Child | Act::CommitChild => false,
    };
    Plan { acts: acts.iter().filter(about).cloned().collect() }.counts()
}

#[test]
fn the_small_trace_loads_with_its_indexes_and_a_step_adds_the_rows_it_makes() {
    let env = fresh("elmdb-v2-small");
    let shape = Shape::SMALL;
    let mut trace = Trace::new(shape);
    let mut elmdb = loaded(&env, &mut trace);
    assert_eq!(elmdb.entities().expect("the rows are counted"), u64::from(shape.entities));
    // The index on status holds a key a status while no more than 256 rows have each; and the messages' texts are
    // in both of their indexes.
    let [by_status, by_term, by_trigram] = elmdb.indexes().expect("the indexes are counted");
    assert_eq!(by_status, u64::from(shape.index_values));
    assert!(by_term > 1000 && by_trigram > 1000, "{by_term} and {by_trigram}");

    let before = elmdb.entities().expect("counted");
    let mut made = 0;
    for _ in 0..250 {
        let plan = elmdb.plan(&trace.step()).expect("a step is planned");
        // The step's own transaction, and under it a handler's child, a command's, a batch's and a flush's.
        assert_eq!(deepest(&plan), 4);
        let counts = plan.counts();
        assert_eq!(counts.children, 4 * shape.step_handlers as usize);
        made += of(&plan.acts, Db::ExtId).puts;
        // A row made is put once and a row changed is read twice and put once.
        let rows = of(&plan.acts, Db::Entities);
        assert_eq!(rows.puts, shape.step_handlers as usize);
        assert_eq!(rows.gets, 2 * (rows.puts - of(&plan.acts, Db::ExtId).puts));
        elmdb.run(&plan).expect("a step is put");
    }
    assert!(made > 1000, "the steps made {made} rows");
    assert_eq!(elmdb.entities().expect("counted"), before + made as u64);
    // By now each status has more than 256 rows: its holders are in buckets, one a range of 256 entity keys,
    // under a key of its own that holds only how many.
    let ranges = (before + made as u64).div_ceil(256);
    let by_status = elmdb.indexes().expect("counted")[0];
    let statuses = u64::from(shape.index_values);
    assert!((statuses + ranges..=statuses * (1 + ranges)).contains(&by_status), "{by_status} keys, {ranges} ranges");
}

#[test]
fn a_reply_appended_to_rewrites_its_text_and_every_term_of_it_at_each_flush() {
    let env = fresh("elmdb-v2-appended");
    let shape = Shape::SMALL;
    let mut trace = Trace::new(shape);
    let mut elmdb = loaded(&env, &mut trace);
    let [_, by_term, _] = elmdb.indexes().expect("counted");
    let reply = trace.streamed_reply();
    let plans: Vec<Plan> = reply.iter().map(|commit| elmdb.plan(commit).expect("a flush is planned")).collect();
    for plan in &plans {
        assert_eq!(deepest(plan), 4);
        assert_eq!(plan.counts().children, 4);
    }
    // While the text is in its row no blob is put; once it is over 4,096 bytes every flush reads the blob that was
    // there, decompresses it and puts the whole text again.
    let blobs: Vec<Counts> = plans.iter().map(|plan| of(&plan.acts, Db::Blobs)).collect();
    assert_eq!(blobs[1], Counts::default());
    let last = blobs.last().expect("there are flushes");
    assert_eq!((last.gets, last.puts), (1, 1));
    assert!((18_000..19_000).contains(&last.put_bytes), "{last:?}");
    assert!(plans.last().expect("flushes").acts.iter().any(|act| matches!(act, Act::Unpack(Db::Blobs, _))));
    // The text index does not diff: the last flush removes every term the text had and inserts every term it has,
    // three gets and three puts or deletes each.
    let terms = of(&plans.last().expect("flushes").acts, Db::TextIndex);
    assert!(terms.gets > 3 * 1500 && terms.puts + terms.deletes > 3 * 1500, "{terms:?}");
    // The trigram index does: a late flush brings few trigrams the text had not held.
    let early = of(&plans[2].acts, Db::TrigramIndex);
    let late = of(&plans.last().expect("flushes").acts, Db::TrigramIndex);
    assert!(late.gets < early.gets + 40 && late.gets < terms.gets / 20, "{early:?} then {late:?}");
    for plan in &plans {
        elmdb.run(plan).expect("a flush is put");
    }
    assert_eq!(elmdb.entities().expect("counted"), u64::from(shape.entities) + 1);
    assert!(elmdb.indexes().expect("counted")[1] >= by_term);
}

#[test]
fn a_reply_as_the_app_writes_it_links_a_segment_a_flush_and_touches_the_indexes_only_at_a_fold() {
    let env = fresh("elmdb-v2-segments");
    let shape = Shape::SMALL;
    let mut trace = Trace::new(shape);
    let mut elmdb = loaded(&env, &mut trace);
    let reply: Vec<Commit> = trace.streamed_reply_as_the_app_writes_it();
    elmdb.commit(&reply[0]).expect("the message is made");
    let mut folds = 0;
    for (flush, commit) in reply.iter().enumerate().skip(1) {
        let plan = elmdb.plan(commit).expect("a flush is planned");
        assert_eq!(deepest(&plan), 4);
        let (links, indexed) = (of(&plan.acts, Db::Relations), of(&plan.acts, Db::TextIndex));
        // A segment made and linked: two batches, two children each, under the handler's and the command's.
        assert_eq!(links.puts, 1);
        if indexed.puts == 0 {
            assert_eq!(plan.counts().children, 2 + 2 * 2, "flush {flush}");
            assert_eq!(links.deletes, 0);
        } else {
            folds += 1;
            // A fold sets the text and, for each segment, unlinks it and destroys it: a batch each.
            let segments = links.deletes;
            assert!((1..=shape.segments_before_fold as usize).contains(&segments));
            assert_eq!(plan.counts().children, 2 + 2 * (2 + 1 + 2 * segments), "flush {flush}");
        }
        elmdb.run(&plan).expect("a flush is put");
    }
    assert_eq!(folds, 8);
    // Every segment is gone, and every link: only the message is left.
    assert_eq!(elmdb.entities().expect("counted"), u64::from(shape.entities) + 1);
    let plan = elmdb.plan(&Commit { parts: Vec::new() }).expect("an empty commit is planned");
    assert_eq!(of(&plan.acts, Db::Meta), Counts { gets: 3, puts: 1, put_bytes: 8, ..Counts::default() });
}

#[test]
fn an_operation_elmdb_has_no_call_for_is_refused() {
    use hardwood_measure::trace::{Op, Part, Tree, Value};
    let env = fresh("elmdb-v2-refused");
    let mut elmdb = ElmdbV2::open(&env, false).expect("elmdb's databases open");
    let lone = |op| Commit { parts: vec![Part::Op(op)] };
    // A text with no row put beside it, an index entry with no row before it, a row never put.
    let text =
        Op::Put { tree: Tree::Large, key: b"large/Message/text/\0\0\0\0\0\0\0\x01".to_vec(), value: Value::new(9, 1) };
    assert!(elmdb.plan(&lone(text)).is_err());
    let entry = Op::Put { tree: Tree::Index, key: b"index/x".to_vec(), value: Value::new(0, 0) };
    assert!(elmdb.plan(&lone(entry)).is_err());
    assert!(elmdb.plan(&lone(Op::Delete { tree: Tree::Rows, key: b"row/Note/\0\0\0\0\0\0\0\x01".to_vec() })).is_err());
    assert!(elmdb.plan(&lone(Op::Get { tree: Tree::Terms, key: Vec::new() })).is_err());
}
