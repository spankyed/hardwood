//! Values that lie in pages of their own, at lengths the other checks do not reach: one of more than the pieces an
//! append reads it in, appended to before it has a head, and one with a head over several runs, written again.

use hardwood_format::seq::Seq;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;

fn made() -> Db<Sim> {
    Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database")
}

/// Bytes no others are: what is put or appended at the `n`th time, `len` of them.
fn bytes(n: usize, len: usize) -> Vec<u8> {
    (0..len).map(|at| (at / 251) as u8 ^ (at % 251) as u8 ^ (n as u8).wrapping_mul(37)).collect()
}

fn commit(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) {
    db.begin().expect("no write is open");
    write(db);
    db.commit().expect("it is committed");
}

/// A value put whole has no head, and its first append reads all of it to take its hash on. Past a megabyte that is
/// read in pieces, the last of them shorter: the value appended to reads as its bytes, at every length about the
/// piece.
#[test]
fn a_value_of_more_than_a_megabyte_with_no_head_is_appended_to() {
    for len in [256 * PAGE + 300, 300 * PAGE + 300, 511 * PAGE + 1, 513 * PAGE + 7] {
        let mut db = made();
        let mut value = bytes(1, len);
        commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
        let more = bytes(2, 3 * PAGE + 11);
        commit(&mut db, |db| assert_eq!(db.append(b"t", b"v", &more), Ok(true), "{len} bytes"));
        value.extend_from_slice(&more);
        db.forget();
        assert_eq!(db.get(At::Newest, b"t", b"v"), Ok(Some(value)), "{len} bytes");
    }
}

/// What a checkpointer writes again is the bytes that are there: a value appended to, with a head and several runs
/// and a last page it does not fill, is written again where it lies, the file is as it was, and the value reads as its
/// bytes.
#[test]
fn a_value_with_a_head_over_several_runs_written_again_leaves_the_file_as_it_was() {
    let mut db = made();
    let mut value = bytes(1, 256 * PAGE + 300);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    for n in 2..6 {
        let more = bytes(n, n * PAGE + 7 * n);
        commit(&mut db, |db| assert_eq!(db.append(b"t", b"v", &more), Ok(true)));
        value.extend_from_slice(&more);
    }
    assert!(!value.len().is_multiple_of(PAGE));
    let newest = db.seq(At::Newest).expect("it is there");
    let file = db.store().file().bytes().to_vec();
    db.write_again(Seq::NONE, newest).expect("it is written again");
    assert!(db.store().file().bytes() == file.as_slice(), "writing again changed the file");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    assert_eq!(db.get(At::Newest, b"t", b"v"), Ok(Some(value)));
}
