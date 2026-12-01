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
