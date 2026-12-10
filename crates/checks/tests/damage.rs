//! What a reader is answered where the data file is damaged (`reader.damage-refuses-what-reaches-it`), and what the
//! store its hold's readers share believes of a page (`reader.believes-what-it-summed`), over drawn databases: three
//! trees of rows rewritten at random over several commits, so that their leaves move about the file and the numbers
//! of pages freed are used again.
//!
//! A page is damaged as a write that went wrong leaves it: one byte of its body changed, its header as it was. Only
//! leaves are damaged, so what a read reaches is known exactly: a row's get reaches the leaf that holds it, and a scan
//! of a tree every leaf of the tree.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_checks::Drawn;
use hardwood_kernel::commit::{Error, Hold, LEASE, Reader};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::store;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::Machine;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const TREES: u8 = 3;
const KEYS: u8 = 40;
const SEEDS: u64 = 40;

/// The value commit `n` gives the row `key` of tree `tree`: no two rows, and no two commits of a row, alike, so that
/// the page that holds a row as a commit wrote it is found by its bytes.
fn value(tree: u8, key: u8, n: u8) -> Vec<u8> {
    [tree, key, n, 0xD0].repeat(75)
}

fn name(tree: u8) -> [u8; 2] {
    [b't', tree]
}

/// A database, and the commit each row was last written by.
struct Drawn3 {
    machine: Machine,
    hold: Hold<hardwood_sim::machine::Process>,
    newest: BTreeMap<(u8, u8), u8>,
    n: u8,
}

impl Drawn3 {
    fn made() -> Drawn3 {
        let machine = Machine::new();
        let hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut made = Drawn3 { machine, hold, newest: BTreeMap::new(), n: 0 };
        let all: Vec<(u8, u8)> = (0..TREES).flat_map(|tree| (0..KEYS).map(move |key| (tree, key))).collect();
        made.commit(&all);
        made
    }

    /// A commit that writes the rows given again.
    fn commit(&mut self, rows: &[(u8, u8)]) {
        self.n += 1;
        let n = self.n;
        self.hold
            .transact(|db| {
                for &(tree, key) in rows {
                    db.put(&name(tree), &[key], &value(tree, key, n))?;
                }
                Ok(())
            })
            .expect("it is committed");
        for &row in rows {
            self.newest.insert(row, n);
        }
    }

    /// A commit of a drawn half or so of the rows.
    fn drawn_commit(&mut self, drawn: &mut Drawn) {
        let rows: Vec<(u8, u8)> = self.newest.keys().copied().filter(|_| drawn.once_in(2)).collect();
        self.commit(&rows);
    }

    /// The page of the data file that holds each row as its newest commit wrote it.
    fn leaves(&self) -> BTreeMap<(u8, u8), u64> {
        self.stamped().into_iter().map(|(row, (page, _))| (row, page)).collect()
    }

    /// The page of the data file that holds each row as its newest commit wrote it, and the stamp it was written with.
    fn stamped(&self) -> BTreeMap<(u8, u8), (u64, u64)> {
        let file = self.machine.process().data().expect("it is there");
        let mut bytes = vec![0; file.len() as usize];
        file.copy_out(0, &mut bytes).expect("it is read");
        let mut leaves = BTreeMap::new();
        for (&(tree, key), &n) in &self.newest {
            let marked = value(tree, key, n);
            // A leaf copied by a later commit leaves the row's bytes in the page it was copied from, freed: the leaf
            // the tree reaches is the copy last written, the one with the newest stamp.
            let holding = bytes
                .chunks(PAGE as usize)
                .enumerate()
                .filter(|(_, page)| page.windows(marked.len()).any(|w| w == marked));
            let stamp = |page: &[u8]| u64::from_le_bytes(page[8..16].try_into().expect("eight bytes"));
            let holding: Vec<(usize, &[u8])> = holding.collect();
            let (at, page) = *holding.iter().max_by_key(|(_, page)| stamp(page)).expect("the row is in the file");
            // Two copies with one stamp, a page written twice in a commit, would leave which the tree reaches unknown.
            let alike = holding.iter().filter(|(_, other)| stamp(other) == stamp(page)).count();
            assert_eq!(alike, 1, "({tree}, {key}) is in {alike} pages stamped alike");
            leaves.insert((tree, key), (at as u64, stamp(page)));
        }
        leaves
    }

    /// One byte of a page's body changed, its header left as it was.
    fn write_wrong(&self, page: u64) {
        let mut file = self.machine.process().data().expect("it is there");
        let at = page * u64::from(PAGE) + u64::from(PAGE) / 2;
        let mut byte = [0];
        file.copy_out(at, &mut byte).expect("it is read");
        file.write(at, &[byte[0] ^ 0xFF]).expect("it is written");
    }
}

type Answer = Result<Option<Vec<u8>>, Error>;

fn get<S: System>(reader: &mut Reader<S>, tree: u8, key: u8) -> Answer {
    reader.read(|db| db.get(At::Newest, &name(tree), &[key]).map(|value| value.map(|bytes| bytes.to_vec())))
}

fn scan<S: System>(reader: &mut Reader<S>, tree: u8) -> Result<usize, Error> {
    let all = (Bound::Unbounded, Bound::Unbounded);
    reader.read(|db| db.scan(At::Newest, &name(tree), &all, false, usize::MAX).map(|rows| rows.len()))
}

fn damaged<T>(answer: &Result<T, Error>) -> bool {
    matches!(answer, Err(Error::Tree(tree::Error::Store(store::Error::Damaged { .. }))))
}

/// A leaf of the newest commit is damaged. A live reader begun after is answered the damage by every get of a row the
/// leaf holds and by a scan of its tree, and every other get and scan its rows, the damaged ones asked first and the
/// rest after, so that what was answered first poisons nothing. A reader expired before the damage is answered that
/// it expired, wherever it reads. A reader begun after all that reads the same as the first.
// holds: reader.damage-refuses-what-reaches-it
#[test]
fn a_damaged_leaf_refuses_the_reads_that_reach_it_and_no_others() {
    for seed in 0..SEEDS {
        let mut drawn = Drawn::new(seed);
        let mut db = Drawn3::made();
        for _ in 0..2 + drawn.below(6) {
            db.drawn_commit(&mut drawn);
        }
        // A reader left behind past its lease, and a commit after that marks it expired.
        let mut expired = db.hold.read().expect("it starts");
        db.drawn_commit(&mut drawn);
        db.machine.advance(LEASE + 1_000);
        db.drawn_commit(&mut drawn);
        db.drawn_commit(&mut drawn);
        let leaves = db.leaves();
        let rows: Vec<(u8, u8)> = leaves.keys().copied().collect();
        let (hit_tree, hit_key) = rows[drawn.below(rows.len() as u64) as usize];
        let hit = leaves[&(hit_tree, hit_key)];
        db.write_wrong(hit);
        let reaches = |tree: u8, key: u8| leaves[&(tree, key)] == hit;
        let at = format!("seed {seed}: leaf {hit}, which holds ({hit_tree}, {hit_key})");
        for reader in 0..2 {
            let mut live = db.hold.read().expect("it starts");
            let (first, rest): (Vec<_>, Vec<_>) = rows.iter().partition(|(tree, key)| reaches(*tree, *key));
            for &(tree, key) in first.iter().chain(&rest) {
                let answer = get(&mut live, tree, key);
                if reaches(tree, key) {
                    assert!(damaged(&answer), "{at}, reader {reader}: ({tree}, {key}) answered {answer:?}");
                } else {
                    let newest = db.newest[&(tree, key)];
                    assert_eq!(answer, Ok(Some(value(tree, key, newest))), "{at}, reader {reader}: ({tree}, {key})");
                }
            }
            for tree in 0..TREES {
                let answer = scan(&mut live, tree);
                if tree == hit_tree {
                    assert!(damaged(&answer), "{at}, reader {reader}: a scan of tree {tree} answered {answer:?}");
                } else {
                    assert_eq!(answer, Ok(usize::from(KEYS)), "{at}, reader {reader}: a scan of tree {tree}");
                }
            }
        }
        let other = rows.iter().copied().find(|(tree, key)| !reaches(*tree, *key)).expect("a row elsewhere");
        for (tree, key) in [(hit_tree, hit_key), other] {
            assert_eq!(
                get(&mut expired, tree, key),
                Err(Error::Expired),
                "{at}: the expired reader at ({tree}, {key})"
            );
        }
    }
}

/// A reader reads every row, and the store believes the leaves it summed. Commits follow until one writes a row's
/// leaf at a number the store believed, and that page is then damaged: a reader begun after is answered the damage
/// by every get that reaches it, since the parent names a stamp the store did not sum there, and every other row.
// holds: reader.believes-what-it-summed
#[test]
fn a_leaf_written_wrong_at_a_number_believed_before_is_summed_and_refused() {
    let mut used_again = 0;
    for seed in 0..SEEDS {
        let mut drawn = Drawn::new(seed);
        let mut db = Drawn3::made();
        for _ in 0..2 + drawn.below(4) {
            db.drawn_commit(&mut drawn);
        }
        let mut reader = db.hold.read().expect("it starts");
        for (&(tree, key), &n) in &db.newest {
            assert_eq!(get(&mut reader, tree, key), Ok(Some(value(tree, key, n))));
        }
        let believed: Vec<(u64, u64)> = db.stamped().into_values().collect();
        drop(reader);
        let mut found = None;
        for _ in 0..40 {
            db.drawn_commit(&mut drawn);
            // A number believed, written again since: the same page, another stamp. A page believed and not written
            // again is not summed again while it is believed, and is no case of this.
            let stamped = db.stamped();
            let again =
                stamped.iter().find(|(_, (page, stamp))| believed.iter().any(|(was, at)| was == page && at != stamp));
            if let Some((&row, &(page, _))) = again {
                found = Some((row, page, db.leaves()));
                break;
            }
        }
        let Some((row, page, leaves)) = found else { continue };
        used_again += 1;
        db.write_wrong(page);
        let at = format!("seed {seed}: leaf {page}, believed before and written again for {row:?}");
        let mut live = db.hold.read().expect("it starts");
        for (&(tree, key), &leaf) in &leaves {
            let answer = get(&mut live, tree, key);
            if leaf == page {
                assert!(damaged(&answer), "{at}: ({tree}, {key}) answered {answer:?}");
            } else {
                assert_eq!(answer, Ok(Some(value(tree, key, db.newest[&(tree, key)]))), "{at}: ({tree}, {key})");
            }
        }
    }
    assert!(used_again >= SEEDS / 2, "a believed number was used again in only {used_again} of {SEEDS} seeds");
}

/// A reader begun before commits that grow the file well past its end reads its snapshot whole, and one begun after
/// reads every row, the new ones too: never refused for want of room, nor read past the end of the file.
// holds: reader.believes-what-it-summed
#[test]
fn readers_before_and_after_the_file_grows_read_whole_pages_of_their_snapshots() {
    let mut db = Drawn3::made();
    let mut before = db.hold.read().expect("it starts");
    let len = db.machine.process().data().expect("it is there").len();
    db.hold
        .transact(|tx| {
            for key in 0..3_000u32 {
                tx.put(b"grown", &key.to_be_bytes(), &[7; 300])?;
            }
            Ok(())
        })
        .expect("it is committed");
    assert!(db.machine.process().data().expect("it is there").len() > 4 * len, "the file grew");
    let mut after = db.hold.read().expect("it starts");
    let all = (Bound::Unbounded, Bound::Unbounded);
    let grown = |reader: &mut Reader<_>| {
        reader.read(|tx| tx.scan(At::Newest, b"grown", &all, false, usize::MAX).map(|rows| rows.len()))
    };
    assert_eq!((grown(&mut before), grown(&mut after)), (Ok(0), Ok(3_000)));
    for tree in 0..TREES {
        assert_eq!((scan(&mut before, tree), scan(&mut after, tree)), (Ok(usize::from(KEYS)), Ok(usize::from(KEYS))));
    }
}
