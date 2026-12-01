//! LMDB opens, commits and syncs with elmdb's settings. Nothing is timed.
#![cfg(unix)]

use std::fs;
use std::path::Path;

use hardwood_measure::lmdb::Env;

#[test]
fn an_environment_opens_commits_and_syncs_and_opens_again() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lmdb-opens");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    {
        let env = Env::open(&dir).expect("the environment opens");
        assert!(env.page_size().is_power_of_two() && env.page_size() >= 4096);
        env.commit(&[(b"a key", b"a value"), (b"another", &[7; 5000])]).expect("the rows are committed");
        env.sync().expect("the environment is synced");
    }
    // What was committed is there for the next open to add to, in the database the first one made.
    let env = Env::open(&dir).expect("the environment opens again");
    env.commit(&[(b"a third", b"")]).expect("a row is committed");
    assert!(dir.join("data.mdb").metadata().expect("the data file is there").len() > 0);
}

fn fresh(name: &str) -> Env {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    Env::open(&dir).expect("the environment opens")
}

#[test]
fn a_child_transaction_is_kept_when_committed_and_undone_when_not() {
    let env = fresh("lmdb-children");
    let rows = env.rows();
    let mut writing = env.write().expect("a write transaction begins");
    writing.put(rows, b"outer", b"1").expect("put");
    writing.child().expect("a child begins");
    writing.put(rows, b"kept", b"22").expect("put");
    writing.child().expect("a child of the child begins");
    assert_eq!(writing.depth(), 2);
    writing.put(rows, b"undone", b"333").expect("put");
    // The innermost sees everything above it.
    assert_eq!(writing.get(rows, b"outer").expect("get"), Some(1));
    assert_eq!(writing.get(rows, b"undone").expect("get"), Some(3));
    writing.abort_child();
    assert_eq!(writing.get(rows, b"undone").expect("get"), None);
    writing.commit_child().expect("the child commits into its parent");
    assert_eq!(writing.depth(), 0);
    writing.commit().expect("the outermost commits");

    let reading = env.read().expect("a read transaction begins");
    assert_eq!(reading.get(rows, b"outer").expect("get").map(|(len, _)| len), Some(1));
    assert_eq!(reading.get(rows, b"kept").expect("get").map(|(len, _)| len), Some(2));
    assert_eq!(reading.get(rows, b"undone").expect("get"), None);
}

#[test]
fn a_write_transaction_dropped_with_children_open_is_undone_whole() {
    let env = fresh("lmdb-dropped");
    let rows = env.rows();
    {
        let mut writing = env.write().expect("a write transaction begins");
        writing.put(rows, b"never", b"x").expect("put");
        writing.child().expect("a child begins");
        writing.put(rows, b"nor this", b"y").expect("put");
    }
    // The writer lock was let go with it: another write transaction begins and finds nothing.
    let writing = env.write().expect("a write transaction begins after the dropped one");
    assert_eq!(writing.get(rows, b"never").expect("get"), None);
    assert_eq!(writing.get(rows, b"nor this").expect("get"), None);
}

#[test]
fn a_key_is_put_only_once_if_asked_and_deleted_only_if_there() {
    let env = fresh("lmdb-absent");
    let rows = env.rows();
    let mut writing = env.write().expect("a write transaction begins");
    assert!(writing.put_if_absent(rows, b"id", b"first").expect("put"));
    assert!(!writing.put_if_absent(rows, b"id", b"second, longer").expect("put"));
    assert_eq!(writing.get(rows, b"id").expect("get"), Some(5));
    assert!(writing.delete(rows, b"id").expect("delete"));
    assert!(!writing.delete(rows, b"id").expect("delete"));
    writing.commit().expect("commit");
}

#[test]
fn a_database_of_integers_holds_rows_under_numbers() {
    let env = fresh("lmdb-integers");
    let entities = env.database_of_integers(c"entities").expect("the database is made");
    let mut writing = env.write().expect("a write transaction begins");
    for number in [3_u64, 70_000, 1] {
        writing.put(entities, &number.to_ne_bytes(), &[0; 9]).expect("put");
    }
    assert_eq!(writing.get(entities, &70_000_u64.to_ne_bytes()).expect("get"), Some(9));
    assert_eq!(writing.get(entities, &2_u64.to_ne_bytes()).expect("get"), None);
    writing.commit().expect("commit");
}

#[test]
fn a_write_transaction_reads_what_it_put_and_walks_the_keys_under_a_prefix() {
    let env = fresh("lmdb-walk");
    let rows = env.rows();
    let mut writing = env.write().expect("a write transaction begins");
    for (key, value) in [(&b"a/1"[..], &b"one"[..]), (b"a/2", b""), (b"a/3", b"three"), (b"b/1", b"other")] {
        writing.put(rows, key, value).expect("put");
    }
    // The value itself, where LMDB holds it; an empty one is read as empty, and a key not there as nothing.
    assert_eq!(writing.read(rows, b"a/3", <[u8]>::to_vec).expect("read"), Some(b"three".to_vec()));
    assert_eq!(writing.read(rows, b"a/2", <[u8]>::to_vec).expect("read"), Some(Vec::new()));
    assert_eq!(writing.read(rows, b"a/4", <[u8]>::to_vec).expect("read"), None);
    // Every key under a prefix and none past it, whether or not the prefix is itself a key.
    assert_eq!(writing.walk(rows, b"a/").expect("walk"), 3);
    assert_eq!(writing.walk(rows, b"a/2").expect("walk"), 1);
    assert_eq!(writing.walk(rows, b"b").expect("walk"), 1);
    assert_eq!(writing.walk(rows, b"c").expect("walk"), 0);
    // A child sees what its parent put, and what it deletes is gone from its own walk.
    writing.child().expect("a child begins");
    assert!(writing.delete(rows, b"a/1").expect("delete"));
    assert_eq!(writing.walk(rows, b"a/").expect("walk"), 2);
    writing.abort_child();
    assert_eq!(writing.walk(rows, b"a/").expect("walk"), 3);
    writing.commit().expect("commit");
}
