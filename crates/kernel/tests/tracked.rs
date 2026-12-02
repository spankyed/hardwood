//! Tracked reads against the commits after them: a read run again after a commit that answers otherwise recorded a
//! range the commit says it changed (`tracked.misses-nothing`), over reads and commits drawn from a seed.

use std::ops::Bound;

use hardwood_kernel::tracked::{Ranges, dirty};
use hardwood_kernel::tree::{At, Db, Error, Layout, Range};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";

struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }

    fn tree(&mut self) -> Vec<u8> {
        [b"a", b"b", b"c"][self.below(3) as usize].to_vec()
    }

    fn key(&mut self) -> Vec<u8> {
        vec![b'k', b'0' + self.below(8) as u8]
    }

    fn bound(&mut self) -> Bound<Vec<u8>> {
        match self.below(3) {
            0 => Bound::Unbounded,
            1 => Bound::Included(self.key()),
            _ => Bound::Excluded(self.key()),
        }
    }

    fn range(&mut self) -> Range {
        (self.bound(), self.bound())
    }
}

/// One read, by what it asks.
#[derive(Clone, Debug)]
enum Read {
    Get(Vec<u8>, Vec<u8>),
    Scan(Vec<u8>, Range, bool, usize),
    Count(Vec<u8>, Range),
    Rank(Vec<u8>, Vec<u8>),
    Select(Vec<u8>, u64),
    Hash(Vec<u8>),
    Trees,
}

impl Read {
    fn drawn(drawn: &mut Drawn) -> Read {
        match drawn.below(7) {
            0 => Read::Get(drawn.tree(), drawn.key()),
            1 => Read::Scan(drawn.tree(), drawn.range(), drawn.below(2) == 0, drawn.below(4) as usize),
            2 => Read::Count(drawn.tree(), drawn.range()),
            3 => Read::Rank(drawn.tree(), drawn.key()),
            4 => Read::Select(drawn.tree(), drawn.below(6)),
            5 => Read::Hash(drawn.tree()),
            _ => Read::Trees,
        }
    }

    /// What it answers, as text: a tree that is not there is an answer too.
    fn ask(&self, db: &mut Db<Sim>) -> String {
        let answer = match self {
            Read::Get(tree, key) => format!("{:?}", db.get(At::Newest, tree, key)),
            Read::Scan(tree, range, backward, limit) => {
                format!("{:?}", db.scan(At::Newest, tree, range, *backward, *limit))
            }
            Read::Count(tree, range) => format!("{:?}", db.count(At::Newest, tree, range)),
            Read::Rank(tree, key) => format!("{:?}", db.rank(At::Newest, tree, key)),
            Read::Select(tree, n) => format!("{:?}", db.select(At::Newest, tree, *n)),
            Read::Hash(tree) => format!("{:?}", db.content_hash(At::Newest, tree)),
            Read::Trees => format!("{:?}", db.trees(At::Newest)),
        };
        answer.replace(&format!("{:?}", Error::NoSuchTree), "none")
    }
}

/// One commit of a few things a write can do, each drawn: what it says it changed.
fn commit(db: &mut Db<Sim>, drawn: &mut Drawn) -> Ranges {
    db.begin().expect("no write is open");
    for _ in 0..1 + drawn.below(3) {
        let tree = drawn.tree();
        let _ = match drawn.below(10) {
            0..=4 => db.put(&tree, &drawn.key(), &[b'v', drawn.below(3) as u8]).map(|_| ()),
            5 | 6 => db.delete(&tree, &drawn.key()).map(|_| ()),
            7 => db.delete_range(&tree, &drawn.range()).map(|_| ()),
            8 => db.drop_tree(&tree).map(|_| ()),
            _ => match drawn.below(3) {
                0 => db.create_tree(&tree, Layout::default()),
                1 => db.rename(&tree, &drawn.tree()),
                _ => db.swap(&tree, &drawn.tree()),
            },
        };
    }
    let changed = dirty(db.done().expect("a write is open"));
    db.commit().expect("it is committed");
    changed
}

// The kernel's own: the simulation that holds `tracked.misses-nothing` is the checks'.
#[test]
fn a_read_a_commit_changes_recorded_a_range_the_commit_says_it_changed() {
    let (mut changed, mut kept) = (0, 0);
    for seed in 1..=200u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        for _ in 0..8 {
            commit(&mut db, &mut drawn);
        }
        for step in 0..60 {
            let reads: Vec<Read> = (0..1 + drawn.below(4)).map(|_| Read::drawn(&mut drawn)).collect();
            db.track();
            let before: Vec<String> = reads.iter().map(|read| read.ask(&mut db)).collect();
            let recorded = db.tracked().expect("it was tracking");
            let dirtied = commit(&mut db, &mut drawn);
            let after: Vec<String> = reads.iter().map(|read| read.ask(&mut db)).collect();
            if before != after {
                assert!(
                    recorded.meets(&dirtied),
                    "seed {seed}, step {step}: {reads:?} answered {before:?} and then {after:?}, recorded \
                     {recorded:?}, and the commit said {dirtied:?}"
                );
                changed += 1;
            } else {
                kept += 1;
            }
        }
    }
    assert!(changed > 1000 && kept > 1000, "{changed} reads a commit changed, {kept} it did not");
}
