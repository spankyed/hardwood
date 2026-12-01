//! The trace replayed as elmdb v2 would put it lands in LMDB: every row, and a step with its child transactions.
#![cfg(unix)]

use std::fs;
use std::path::Path;

use hardwood_measure::elmdb_v2::ElmdbV2;
use hardwood_measure::lmdb::Env;
use hardwood_measure::trace::{Shape, Trace};

#[test]
fn the_small_trace_loads_and_a_step_adds_the_rows_it_makes() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("elmdb-v2-small");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    let env = Env::open(&dir).expect("the environment opens");
    let mut elmdb = ElmdbV2::open(&env).expect("elmdb's databases open");

    let shape = Shape::SMALL;
    let mut trace = Trace::new(shape);
    let load = trace.load();
    for commit in &load {
        elmdb.commit(commit).expect("a commit of the load is put");
    }
    assert_eq!(elmdb.commits(), load.len() as u64);
    assert_eq!(elmdb.entities().expect("the rows are counted"), u64::from(shape.entities));

    // A step makes some rows and changes others: the count goes up by those it makes and by no more than ten.
    let before = elmdb.entities().expect("counted");
    let step = trace.step();
    assert_eq!(step.depth(), 3, "a step nests three deep");
    elmdb.commit(&step).expect("a step is put");
    let made = elmdb.entities().expect("counted") - before;
    assert!(made <= u64::from(shape.step_handlers), "{made} rows from ten handlers");
    for _ in 0..50 {
        let step = trace.step();
        elmdb.commit(&step).expect("a step is put");
    }
    assert!(elmdb.entities().expect("counted") > before, "fifty steps made no row");
}
