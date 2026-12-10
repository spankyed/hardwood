//! A live query as apack-state's views keep one, on the door: a read run with tracking, its answer shown, and the
//! read run again when a commit changed what it read, and at no other time, whichever process made the commit.
//!
//! A watch is the answer, the commit it was read at, and the ranges the read touched (`Db::read_tracked`). After a
//! commit it asks for every commit since (`Db::changes`) and is stale if one of them says it changed a range that
//! meets one of its own. A watch the journal no longer holds every commit for asks the stamps of each of its ranges
//! instead (`Snap::changed_since`), and a change of the names of the trees is stale whatever the stamps say.

mod helper;

use std::ops::Bound;
use std::time::Duration;

use hardwood::{Db, Error, Ranges, Seq};
use hardwood_exemplars::Place;
use helper::Helper;

/// What a view shows: how many orders a region has, and the region's total.
#[derive(Clone, Debug, PartialEq)]
struct View {
    orders: u64,
    total: Option<Vec<u8>>,
}

const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn region(name: &str) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
    (Bound::Included(format!("{name}/").into_bytes()), Bound::Excluded(format!("{name}0").into_bytes()))
}

/// The view of `name`'s region, read once.
fn view(db: &Db, name: &str) -> Result<(View, Seq, Ranges), Error> {
    db.read_tracked(|snap| {
        Ok::<_, Error>(View {
            orders: snap.count_in(b"orders", &region(name))?,
            total: snap.get(b"totals", name.as_bytes())?,
        })
    })
}

/// A view kept live.
struct Watch {
    name: &'static str,
    shown: View,
    read_at: Seq,
    ranges: Ranges,
    runs: u64,
}

impl Watch {
    fn new(db: &Db, name: &'static str) -> Watch {
        let (shown, read_at, ranges) = view(db, name).expect("it reads");
        Watch { name, shown, read_at, ranges, runs: 1 }
    }

    /// Whether a commit after the one read changed what was read.
    fn stale(&self, db: &Db) -> bool {
        match db.changes(self.read_at).expect("the journal is read") {
            Some(commits) => commits.iter().any(|(_, changed)| self.ranges.meets(changed)),
            // Fallen behind the journal: the stamps, range by range, of each tree it read; and of a name it read whose
            // tree's keys it did not, the whole tree. A listing of the names has no stamp and is stale.
            None => {
                db.read(|snap| {
                    let trees: Vec<&[u8]> = self.ranges.of_trees().map(|(tree, _)| tree).collect();
                    for (tree, ranges) in self.ranges.of_trees() {
                        for range in ranges {
                            if snap.changed_since(tree, range, self.read_at)? {
                                return Ok(true);
                            }
                        }
                    }
                    for name in self.ranges.of_catalog() {
                        match name {
                            (Bound::Included(one), Bound::Included(end)) if one == end => {
                                if !trees.contains(&one.as_slice()) && snap.changed_since(one, &ALL, self.read_at)? {
                                    return Ok(true);
                                }
                            }
                            _ => return Ok(true),
                        }
                    }
                    Ok::<_, Error>(false)
                })
                .expect("it reads")
                .0
            }
        }
    }

    /// After a commit: run the read again if it is stale, and say whether it ran. Either way the watch is of the
    /// newest commit after, since a commit that did not change what it read leaves the answer as it is.
    fn after_a_commit(&mut self, db: &Db) -> bool {
        if self.stale(db) {
            let (shown, read_at, ranges) = view(db, self.name).expect("it reads");
            (self.shown, self.read_at, self.ranges) = (shown, read_at, ranges);
            self.runs += 1;
            return true;
        }
        self.read_at = db.committed();
        false
    }
}

fn put(db: &Db, tree: &[u8], key: &str) {
    db.write(|tx| tx.put(tree, key.as_bytes(), b"1")).expect("it commits");
}

// holds: use.live-query
#[test]
fn a_watch_runs_again_when_what_it_read_changed_and_at_no_other_time() {
    let place = Place::new("live");
    let db = Db::open(place.path()).expect("it opens");
    put(&db, b"orders", "eu/1");
    let mut eu = Watch::new(&db, "eu");
    assert_eq!(eu.shown, View { orders: 1, total: None });

    // Each commit, and whether it changes what the view of the region read. The first put into `totals` makes the
    // tree, and the view read that there was none: what it read changed, though what it showed did not.
    let commits: [(&[u8], &str, bool); 10] = [
        (b"orders", "us/1", false),
        (b"orders", "eu/2", true),
        (b"customers", "eu/1", false),
        (b"totals", "us", true),
        (b"totals", "asia", false),
        (b"totals", "eu", true),
        (b"orders", "eu", false),
        (b"orders", "eu0", false),
        (b"orders", "eu/", true),
        (b"totals", "eua", false),
    ];
    for (tree, key, changes_it) in commits {
        put(&db, tree, key);
        let ran = eu.after_a_commit(&db);
        assert_eq!(ran, changes_it, "{} {key}: ran again", String::from_utf8_lossy(tree));
        let (now, _, _) = view(&db, "eu").expect("it reads");
        assert_eq!(eu.shown, now, "{} {key}: what is shown is so", String::from_utf8_lossy(tree));
    }
    // A delete of a row it counted, and a drop of a tree it read.
    db.write(|tx| tx.delete(b"orders", b"eu/2").map(|_| ())).expect("it commits");
    assert!(eu.after_a_commit(&db));
    assert_eq!(eu.shown, View { orders: 2, total: Some(b"1".to_vec()) });
    assert_eq!(eu.runs, 6);
}

/// The same view, kept by this process while another process commits, one commit at a time, each to a region and
/// a tree the script says: the view runs again for exactly the commits that changed its region.
// holds: use.live-query
#[test]
fn a_watch_runs_again_for_another_process_s_commits_that_changed_it_and_no_others() {
    let place = Place::new("live-processes");
    let dir = place.path().to_str().expect("a path that is text");
    let db = Db::open(place.path()).expect("it opens");
    put(&db, b"orders", "eu/1");
    let script =
        ["orders/us/1", "orders/eu/2", "totals/eu", "customers/eu/9", "orders/eu/3", "totals/us", "orders/asia/1"];
    let touches = script.iter().filter(|put| put.contains("/eu") && !put.starts_with("customers")).count();
    let mut args = vec!["scripted", dir];
    args.extend(script);
    let mut other = Helper::start("the other process", &args).ready();
    other.tell("go");
    let mut eu = Watch::new(&db, "eu");
    let mut ran = 0;
    for put in script {
        other.tell("next");
        let committed = other.next();
        assert!(committed.starts_with("committed"), "{put}: {committed}");
        // Heard, not looked for: the commit is published once the other process says so, and the wait ends.
        db.wait_for_commit(eu.read_at, Duration::MAX).expect("it waits");
        let moved = eu.after_a_commit(&db);
        ran += u64::from(moved);
        assert_eq!(moved, put.contains("/eu") && !put.starts_with("customers"), "{put}");
    }
    other.finish();
    assert_eq!(ran as usize, touches);
    assert_eq!(eu.shown, View { orders: 3, total: Some(b"from another process".to_vec()) });
}

/// A watch the journal was trimmed past: another region's commits, then bulk that forces a checkpoint, so that
/// `changes` no longer answers for it. It asks the stamps instead, which say it is fresh, and after a commit to its
/// region, stale.
// holds: use.live-query
#[test]
fn a_watch_behind_the_journal_asks_the_stamps() {
    let place = Place::new("live-behind");
    let db = Db::open(place.path()).expect("it opens");
    put(&db, b"orders", "eu/1");
    put(&db, b"totals", "eu");
    let mut eu = Watch::new(&db, "eu");
    // Commits beside the region would be of its leaf, and a leaf is one unit to the stamps: the journal grows by
    // another tree alone. Journal past the bound the door forces a checkpoint at, several times over.
    for n in 0..64u64 {
        db.write(|tx| tx.put(b"bulk", &n.to_be_bytes(), &vec![n as u8; 900 << 10]).map(|_| ())).expect("it commits");
    }
    assert_eq!(db.changes(eu.read_at).expect("the journal is read"), None, "the journal was trimmed past the watch");
    assert!(!eu.stale(&db), "the stamps say the region is as it was");
    put(&db, b"orders", "eu/2");
    assert_eq!(db.changes(eu.read_at).expect("the journal is read"), None, "still behind it");
    assert!(eu.stale(&db), "the stamps say the region changed");
    assert!(eu.after_a_commit(&db));
    assert_eq!((eu.shown.orders, eu.runs), (2, 2));
}
