//! Every page of the file accounted for, by a walk of the file that uses none of the kernel's own reading.

use crate::chain;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use hardwood_format::branch::Branch;
use hardwood_format::head::Head;
use hardwood_format::leaf::{Leaf, Part};
use hardwood_format::page::{self, Kind};
use hardwood_format::seq::Seq;
use hardwood_format::{PageNumber, catalog};
use hardwood_kernel::store;
use hardwood_kernel::system::Fault;
use hardwood_kernel::tree::{At, Db, Error, Layout, Range};
use hardwood_sim::{Refusing, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;
type Trees = BTreeMap<Vec<u8>, Rows>;

struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }

    /// A key from a space of `keys`; one in forty is long, some past a page, so that keys spill.
    fn key(&mut self, keys: u64) -> Vec<u8> {
        self.key_long(keys, 40)
    }

    /// A key from a space of `keys`, one in `long` of them long.
    fn key_long(&mut self, keys: u64, long: u64) -> Vec<u8> {
        let number = format!("{:06}", self.below(keys));
        if self.below(long) == 0 {
            let shared = [300, 700, 5000][self.below(3) as usize];
            return [vec![b'L'; shared], number.into_bytes()].concat();
        }
        [&b"key/"[..], number.as_bytes()].concat()
    }

    /// Bytes to append: mostly a few, and one time in ten some pages' worth.
    fn appended(&mut self) -> Vec<u8> {
        let len = if self.below(10) == 0 { 1000 + self.below(9000) } else { 1 + self.below(300) };
        (0..len).map(|_| self.below(256) as u8).collect()
    }

    /// A value of up to `most` bytes; one in thirty is too big for a cell, and takes pages of its own.
    fn value(&mut self, most: u64) -> Vec<u8> {
        let len = if self.below(30) == 0 { 1100 + self.below(20_000) } else { self.below(most + 1) };
        (0..len).map(|_| self.below(256) as u8).collect()
    }

    fn range(&mut self, keys: u64) -> Range {
        let bound = |drawn: &mut Drawn| match drawn.below(4) {
            0 => Bound::Unbounded,
            1 | 2 => Bound::Included(drawn.key(keys)),
            _ => Bound::Excluded(drawn.key(keys)),
        };
        (bound(self), bound(self))
    }
}

fn within(rows: &Rows, range: &Range) -> Vec<Vec<u8>> {
    let after = |key: &Vec<u8>| match &range.0 {
        Bound::Included(start) => key >= start,
        Bound::Excluded(start) => key > start,
        Bound::Unbounded => true,
    };
    let before = |key: &Vec<u8>| match &range.1 {
        Bound::Included(end) => key <= end,
        Bound::Excluded(end) => key < end,
        Bound::Unbounded => true,
    };
    rows.keys().filter(|key| after(key) && before(key)).cloned().collect()
}

/// A page of the file, held to the checksum its parent has for it.
fn page(file: &[u8], number: PageNumber, checksum: u32) -> &[u8] {
    let at = number.get() as usize * PAGE;
    let bytes = &file[at..at + PAGE];
    assert_eq!(page::checksum(bytes), Ok(checksum), "page {} is not what its parent says", number.get());
    bytes
}

/// Every page under a page, itself with them, each with the stamp of the page of the tree it belongs to: a
/// page a key or a value spilled into belongs to the page that names it. A catalog's leaves name trees, whose
/// pages are under the catalog.
fn under(file: &[u8], (number, checksum): (PageNumber, u32), level: u8, is_catalog: bool, into: &mut Vec<(u64, Seq)>) {
    let bytes = page(file, number, checksum);
    let header = page::Header::read(bytes).expect("it has a header");
    into.push((number.get(), header.stamp));
    let mut spilled = |part: &Part<'_>| {
        let Some(spill) = part.rest else { return };
        if spill.head {
            // A value appended to: its head, and the runs the head lists.
            let at = spill.page.get() as usize * PAGE;
            let head = Head::read(&file[at..at + PAGE]).expect("it is a head");
            assert_eq!(
                (head.len(), head.hash()),
                (spill.len, spill.hash),
                "the head at {} is the value's",
                spill.page.get()
            );
            into.push((spill.page.get(), header.stamp));
            for run in head.runs() {
                into.extend((run.page.get()..run.page.get() + run.pages).map(|page| (page, header.stamp)));
            }
        } else {
            let pages = spill.len.div_ceil(PAGE as u64);
            into.extend((spill.page.get()..spill.page.get() + pages).map(|page| (page, header.stamp)));
        }
    };
    let mut below = Vec::new();
    match (header.kind, level) {
        (Kind::Leaf, 1) => {
            for cell in Leaf::open(bytes).expect("it is a leaf").cells() {
                let cell = cell.expect("it is a cell");
                spilled(&cell.key);
                spilled(&cell.value);
                if is_catalog {
                    let entry = catalog::Entry::read(cell.value.here).expect("it is an entry");
                    below.extend(entry.root.map(|(page, checksum, _)| ((page, checksum), entry.height, false)));
                }
            }
        }
        (Kind::Branch, 2..) => {
            for entry in Branch::open(bytes).expect("it is a branch").entries() {
                let entry = entry.expect("it is an entry");
                spilled(&entry.key);
                below.push(((entry.child.page, entry.child.checksum), level - 1, is_catalog));
            }
        }
        (kind, level) => panic!("page {} is a {kind:?} at level {level}", number.get()),
    }
    for (child, level, is_catalog) in below {
        under(file, child, level, is_catalog, into);
    }
}

/// The pages a commit reaches, each once, with the stamp of the page it belongs to.
fn reached(db: &Db<Sim>, at: At, said: &str) -> BTreeMap<u64, Seq> {
    let mut pages = Vec::new();
    if let Some(root) = db.root(at).expect("it is held") {
        under(db.store().file().bytes(), (root.child.page, root.child.checksum), root.height, true, &mut pages);
    }
    let reached: BTreeMap<u64, Seq> = pages.iter().copied().collect();
    assert_eq!(reached.len(), pages.len(), "{said}: a page is reached twice from {at:?}");
    reached
}

/// Every page of the file is the first, which is the file's own, or exactly one of: reached from the newest
/// commit, the newest commit's space, waiting, or free. A page waits in the queue or under a subtree that was dropped whole. No page a
/// held commit reaches is free, and nothing waits that no held commit could read.
fn accounted(db: &Db<Sim>, holds: &BTreeMap<u64, u64>, said: &str) -> BTreeMap<u64, Seq> {
    let newest = reached(db, At::Newest, said);
    let mut owner: BTreeMap<u64, &str> = BTreeMap::new();
    owner.insert(0, "the file's own");
    let mut own = |page: u64, who: &'static str| {
        if let Some(other) = owner.insert(page, who) {
            panic!("{said}: page {page} is {who} and {other}");
        }
    };
    newest.keys().for_each(|&page| own(page, "reached from the newest commit"));
    // What the newest commit says of the space is written in a chain of pages, which it reaches.
    if let Some(space) = db.space_of(At::Newest).expect("the newest commit is there") {
        let chain = chain::pages(db.store().file().bytes(), space, db.store().page_size() as u64);
        chain.into_iter().for_each(|(page, _)| own(page, "the newest commit's space"));
    }
    for (first, pages) in db.space().free() {
        (first..first + pages).for_each(|page| own(page, "free"));
    }
    // What the write that is open spilled is its own until it commits.
    db.spilled_pages().iter().for_each(|&page| own(page, "spilled by the open write"));
    // What waits is under the sequence number of the commit that stopped using it, as numbers are ordered.
    let key = |at: At| u64::from_le_bytes(db.seq(at).expect("it is held").to_bytes());
    let newest_key = key(At::Newest);
    let oldest = holds.keys().map(|handle| key(At::Held(*handle))).min().unwrap_or(newest_key).min(newest_key);
    for (commit, (first, pages)) in db.space().queued() {
        // What the newest commit stopped using waits for the next, which frees it: a commit frees only what the
        // commits before it stopped using, since until it is published they are what is read.
        assert!(
            commit > oldest || commit == newest_key,
            "{said}: commit {commit} stopped using what still waits, and the oldest held is {oldest}"
        );
        (first..first + pages).for_each(|page| own(page, "waiting in the queue"));
    }
    for (commit, child, level) in db.dropped() {
        assert!(commit <= newest_key, "{said}");
        let mut pages = Vec::new();
        under(db.store().file().bytes(), (child.page, child.checksum), level, false, &mut pages);
        pages.into_iter().for_each(|(page, _)| own(page, "waiting under a subtree that was dropped"));
    }
    let end = db.store().end();
    assert_eq!(owner.len() as u64, end, "{said}: a page of {end} is nobody's");
    assert!(owner.keys().all(|&page| page < end), "{said}: a page past the end is somebody's");
    for &handle in holds.keys() {
        for page in reached(db, At::Held(handle), said).keys() {
            assert_ne!(
                owner[page], "free",
                "{said}: page {page} is free, and the commit handle {handle} holds reaches it"
            );
        }
    }
    newest
}

/// The most times running the system is let refuse a call before the test fails, and not for ever if a change makes
/// every call refused. The refusals are drawn by seed, and the most any seed here draws running is 3.
const TRIES: u32 = 64;

/// Commit nothing until all that was dropped has been read: each commit reads some of it, so it is done in no
/// more commits than the file has pages, where a commit that read none would go on for ever.
fn read_through(db: &mut Db<Sim>) {
    let most = db.store().end();
    let mut commits = 0;
    while db.dropped().count() > 0 {
        assert!(commits < most, "{commits} commits read what was dropped and it is not all read");
        db.begin().expect("no write is open");
        db.commit().expect("it is committed");
        commits += 1;
    }
}

fn refused(error: &Error) -> bool {
    matches!(error, Error::Store(store::Error::System(Fault::Io(_) | Fault::Full)))
}

/// Ask until the system does not refuse.
fn asked<T>(
    db: &mut Db<Sim>,
    refusals: &mut u32,
    mut ask: impl FnMut(&mut Db<Sim>) -> Result<T, Error>,
) -> Result<T, Error> {
    for _ in 0..TRIES {
        match ask(db) {
            Err(error) if refused(&error) => *refusals += 1,
            answered => return answered,
        }
    }
    panic!("the system refused a call {TRIES} times running")
}

/// What is read of the trees at `at` is what the map has.
fn same(db: &mut Db<Sim>, at: At, trees: &Trees, refusals: &mut u32, said: &str) {
    let all = (Bound::Unbounded, Bound::Unbounded);
    assert_eq!(
        asked(db, refusals, |db| db.trees(at)),
        Ok(trees.keys().cloned().collect()),
        "{said}: the trees at {at:?}"
    );
    for (name, rows) in trees {
        let read = asked(db, refusals, |db| db.scan(at, name, &all, false, usize::MAX)).expect("it is read");
        assert!(read.into_iter().collect::<Rows>() == *rows, "{said}: the rows of {name:?} at {at:?}");
    }
}

/// Puts, appends, deletes, ranges deleted, trees dropped, swapped and named again, committed every so often, with
/// commits held and let go, and for some seeds a system that refuses one call in three hundred. After every
/// commit and every hold let go, every page is accounted for; a commit's pages are where free space was or
/// past the end, in one run when a free extent held them; and what a held commit reads is what it was.
#[test]
fn every_page_is_accounted_for_after_every_commit_and_no_held_commit_loses_one() {
    accounted_over(1..=10, 40);
}

/// The same with a tenth of the keys long, so that a leaf a write changes as its page's bytes holds long keys whose
/// rests stay where they lie, are written again where its prefix changes, and go where they are taken out (W5): a page
/// of a rest is free only where no page written names it (`space.every-page-accounted`).
#[test]
fn every_page_is_accounted_for_where_a_tenth_of_the_keys_are_long() {
    accounted_over(11..=16, 10);
}

fn accounted_over(seeds: std::ops::RangeInclusive<u64>, long: u64) {
    for seed in seeds {
        let refusing = seed % 2 == 0;
        let (keys, most) = [(300, 60), (3000, 200), (12_000, 40)][(seed % 3) as usize];
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut refusals = 0;
        let mut tries = 0;
        let mut db = loop {
            assert!(tries < u64::from(TRIES), "seed {seed}: making the database was refused {TRIES} times running");
            let file =
                if refusing { Sim::refusing(Refusing::every_call(seed + 1000 * tries, 300)) } else { Sim::new() };
            match Db::create(file, PAGE as u32, WHICH) {
                Ok(db) => break db,
                Err(error) if refused(&error) => tries += 1,
                Err(other) => panic!("seed {seed}: {other:?}"),
            }
        };
        // Some seeds with a write that spills what it has in memory every few operations.
        if seed % 2 == 1 {
            db.set_bound(16);
        }
        let names: [&[u8]; 3] = [b"a", b"b", &[b'n'; 1500]];
        let mut now = Trees::new();
        // What each handle holds: the commit's number, and what the trees were.
        let mut holds: BTreeMap<u64, u64> = BTreeMap::new();
        let mut held: BTreeMap<u64, Trees> = BTreeMap::new();
        let (mut in_one, mut in_more, mut reused, mut let_go, mut dropped_most) = (0, 0, 0u64, 0, 0);
        let mut spilled_commits = 0;
        let mut appended = 0;
        db.begin().expect("no write is open");
        for step in 0..6000 {
            let said = format!("seed {seed}, step {step}");
            let name = names[drawn.below(3) as usize];
            let other = names[drawn.below(3) as usize];
            let key = drawn.key_long(keys, long);
            match drawn.below(120) {
                0 | 1 => {
                    let range = drawn.range(keys);
                    let gone = now.get(name).map(|rows| within(rows, &range)).unwrap_or_default();
                    let answered = asked(&mut db, &mut refusals, |db| db.delete_range(name, &range));
                    assert_eq!(answered, Ok(gone.len() as u64), "{said}: a range deleted");
                    gone.iter().for_each(|key| drop(now.get_mut(name).expect("it is there").remove(key)));
                }
                2 => {
                    let both = now.contains_key(name) && now.contains_key(other);
                    let answered = asked(&mut db, &mut refusals, |db| db.swap(name, other));
                    assert_eq!(answered, if both { Ok(()) } else { Err(Error::NoSuchTree) }, "{said}: a swap");
                    if both && name != other {
                        let (one, two) = (now.remove(name).expect("it is there"), now.remove(other).expect("it is"));
                        now.insert(name.to_vec(), two);
                        now.insert(other.to_vec(), one);
                    }
                }
                3 => {
                    let expected = match (now.contains_key(name), now.contains_key(other)) {
                        (false, _) => Err(Error::NoSuchTree),
                        (true, true) => Err(Error::TreeThere),
                        (true, false) => Ok(()),
                    };
                    assert_eq!(asked(&mut db, &mut refusals, |db| db.rename(name, other)), expected, "{said}");
                    if expected.is_ok() {
                        let moved = now.remove(name).expect("it is there");
                        now.insert(other.to_vec(), moved);
                    }
                }
                4 if drawn.below(3) == 0 => {
                    let answered = asked(&mut db, &mut refusals, |db| db.drop_tree(name));
                    assert_eq!(answered, Ok(now.remove(name).is_some()), "{said}: a tree dropped");
                }
                5 => {
                    let expected = if now.contains_key(name) { Err(Error::TreeThere) } else { Ok(()) };
                    let answered = asked(&mut db, &mut refusals, |db| db.create_tree(name, Layout::default()));
                    assert_eq!(answered, expected, "{said}: a tree made");
                    now.entry(name.to_vec()).or_default();
                }
                6..=9 if !holds.is_empty() => {
                    // A commit is let go, after a look at what it reads: the oldest as often as any other.
                    let nth = if drawn.below(2) == 0 { 0 } else { drawn.below(holds.len() as u64) as usize };
                    let handle = *holds.keys().nth(nth).expect("it is there");
                    same(&mut db, At::Held(handle), &held[&handle], &mut refusals, &said);
                    assert_eq!(db.let_go(handle), Ok(()), "{said}");
                    holds.remove(&handle);
                    held.remove(&handle);
                    accounted(&db, &holds, &said);
                    let_go += 1;
                }
                10..=13 => {
                    // What a commit takes its pages from: what is free, and what waits for a commit nothing holds
                    // any longer, which it frees as it begins.
                    let key = |at: At| u64::from_le_bytes(db.seq(at).expect("it is held").to_bytes());
                    let oldest = holds.keys().map(|handle| key(At::Held(*handle))).min().unwrap_or(u64::MAX);
                    let oldest = oldest.min(key(At::Newest));
                    let releasable = db.space().queued().filter(|(commit, _)| *commit <= oldest).map(|(_, run)| run);
                    // As extents, each run of pages one after another joined, as freeing them joins them.
                    let pages: BTreeSet<u64> =
                        db.space().free().chain(releasable).flat_map(|(first, pages)| first..first + pages).collect();
                    let mut free: Vec<(u64, u64)> = Vec::new();
                    for page in pages {
                        match free.last_mut() {
                            Some((first, pages)) if *first + *pages == page => *pages += 1,
                            _ => free.push((page, 1)),
                        }
                    }
                    let end = db.store().end();
                    // What the write spilled it took before the commit, and the commit may still reach.
                    let spilled: BTreeSet<u64> = db.spilled_pages().iter().copied().collect();
                    // A value the commit before has is carried on, in a leaf that is written again.
                    let had: BTreeSet<u64> = reached(&db, At::Newest, &said).into_keys().collect();
                    let number = asked(&mut db, &mut refusals, |db| db.commit()).expect("it is committed");
                    spilled_commits += usize::from(!spilled.is_empty());
                    let newest = accounted(&db, &holds, &said);
                    dropped_most = dropped_most.max(db.dropped().count());
                    // What the commit wrote: the pages it stamped, and what they spilled.
                    let seq = Seq::new(1, number as u32);
                    let wrote: BTreeSet<u64> = newest
                        .iter()
                        .filter(|(page, stamp)| **stamp == seq && !had.contains(page))
                        .map(|(page, _)| *page)
                        .collect();
                    let was_free =
                        |page: &u64| free.iter().any(|&(first, pages)| (first..first + pages).contains(page));
                    assert!(
                        wrote.iter().all(|page| was_free(page) || *page >= end || spilled.contains(page)),
                        "{said}: a page written over"
                    );
                    reused += wrote.iter().filter(|page| was_free(page)).count() as u64;
                    // A write that spilled took its pages at more than one time, and they lie where each spill put them.
                    if let (true, Some(&first), Some(&last)) = (spilled.is_empty(), wrote.first(), wrote.last()) {
                        // A page or two may have been written and given way, so a run may have that many gaps.
                        let pages = wrote.len() as u64;
                        let longest = free.iter().map(|&(_, pages)| pages).max().unwrap_or(0);
                        if longest >= pages + 4 {
                            assert!(
                                last - first < pages + 4,
                                "{said}: {pages} pages lie over {}, and {longest} were free in a run",
                                last - first + 1
                            );
                            let took = free
                                .iter()
                                .find(|&&(from, held)| (from..from + held).contains(&first))
                                .expect("it was free");
                            let smaller = free.iter().any(|&(_, held)| held >= pages + 4 && held < took.1);
                            assert!(
                                !smaller,
                                "{said}: {pages} pages taken from {} free, and a smaller run held them",
                                took.1
                            );
                            in_one += 1;
                        } else if last - first >= pages {
                            in_more += 1;
                        }
                    }
                    if drawn.below(3) == 0 {
                        let handle = db.hold();
                        holds.insert(handle, number);
                        held.insert(handle, now.clone());
                    }
                    db.begin().expect("no write is open");
                }
                rest if rest % 4 == 1 => {
                    // A few keys appended to over and over, so that their values grow over many commits and are
                    // put again, deleted and carried between them; and now and then any key, whose value may have been
                    // put whole in pages of its own.
                    let key = if drawn.below(8) == 0 { key } else { format!("grow/{}", drawn.below(6)).into_bytes() };
                    let bytes = drawn.appended();
                    let answered = asked(&mut db, &mut refusals, |db| db.append(name, &key, &bytes));
                    let rows = now.entry(name.to_vec()).or_default();
                    let had = rows.contains_key(&key);
                    rows.entry(key).or_default().extend_from_slice(&bytes);
                    assert_eq!(answered, Ok(had), "{said}: whether what was appended to was there");
                    appended += 1;
                }
                rest if rest % 4 == 0 => {
                    let was = asked(&mut db, &mut refusals, |db| db.delete(name, &key)).expect("a write is open");
                    let had = now.get_mut(name).is_some_and(|rows| rows.remove(&key).is_some());
                    assert_eq!(was, had, "{said}: whether what was deleted was there");
                }
                _ => {
                    let value = drawn.value(most);
                    let was = asked(&mut db, &mut refusals, |db| db.put(name, &key, &value)).expect("a write is open");
                    let had = now.entry(name.to_vec()).or_default().insert(key, value).is_some();
                    assert_eq!(was, had, "{said}: whether what was put was there");
                }
            }
        }
        db.abort().expect("a write is open");
        for (&handle, trees) in &held {
            same(&mut db, At::Held(handle), trees, &mut refusals, &format!("seed {seed}, at the end"));
        }
        // With every hold let go and nothing more dropped than a few commits read, nothing waits but what the
        // newest commit stopped using, which the next frees: the chain of the space before it, where it began the
        // chain again, and nothing where it did not.
        holds.keys().for_each(|&handle| db.let_go(handle).expect("it is held"));
        db.store_mut().file_mut().refuse_no_more();
        for _ in 0..200 {
            db.begin().expect("no write is open");
            db.commit().expect("it is committed");
        }
        accounted(&db, &BTreeMap::new(), &format!("seed {seed}, at the end"));
        assert_eq!(
            spilled_commits > 0,
            seed % 2 == 1,
            "seed {seed}: {spilled_commits} commits of a write that spilled"
        );
        let newest = u64::from_le_bytes(db.seq(At::Newest).expect("it is there").to_bytes());
        let waiting: Vec<_> = db.space().queued().collect();
        assert!(waiting.iter().all(|(commit, _)| *commit == newest), "seed {seed}: something still waits");
        assert_eq!(db.dropped().count(), 0, "seed {seed}: something still waits");
        let space = db.space_of(At::Newest).expect("it is there").expect("it has one");
        let chain = chain::pages(db.store().file().bytes(), space, PAGE as u64);
        let began = chain.iter().all(|(_, stamp)| *stamp == db.seq(At::Newest).expect("it is there"));
        assert!(began || waiting.is_empty(), "seed {seed}: what waits is not the chain before one begun again");
        assert!(!db.store().is_poisoned(), "seed {seed}");
        assert!(
            in_one > 20 && reused > 200 && let_go > 10,
            "seed {seed}: {in_one} commits in one run, {in_more} in more, {reused} pages used again, {let_go} holds let go"
        );
        assert!(refusals > 5 || !refusing, "seed {seed}: {refusals} refusals");
        assert!(appended > 1000, "seed {seed}: {appended} appends");
        eprintln!(
            "account: seed {seed}: {in_one} commits in one run of free space and {in_more} in more, {reused} pages used again, {let_go} holds let go, {dropped_most} subtrees waiting at most, {refusals} refusals, {} pages",
            db.store().end()
        );
    }
}

/// A tree written over and over with nothing held: what one commit stops using the next ones write into, so
/// the free pages stay a small part of the file however long it goes on, and a commit takes its pages from
/// them before it takes any from the end.
#[test]
fn what_is_freed_is_written_into_and_does_not_pile_up() {
    let mut drawn = Drawn(0x9e37_79b9_7f4a_7c15);
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    let mut most_free = 0;
    for commit in 0..600 {
        db.begin().expect("no write is open");
        for _ in 0..40 {
            let (key, value) = (drawn.key(500), drawn.value(120));
            db.put(b"t", &key, &value).expect("a write is open");
        }
        let (free, end) = (db.space().free_pages(), db.store().end());
        db.commit().expect("it is committed");
        // The file grew only if what was free did not hold the commit: so by no more than the commit is.
        let wrote =
            reached(&db, At::Newest, "").values().filter(|stamp| **stamp == Seq::new(1, commit + 1)).count() as u64;
        let grew = db.store().end() - end;
        assert!(
            grew == 0 || grew + free <= wrote + 64 + 6,
            "commit {commit}: the file grew by {grew} with {free} free, for {wrote} pages"
        );
        if commit >= 100 {
            most_free = most_free.max(db.space().free_pages());
        }
    }
    let reached = accounted(&db, &BTreeMap::new(), "at the end").len() as u64;
    assert!(most_free * 2 < reached, "{most_free} pages were free at once, and the tree has {reached}");
    eprintln!("account: {} pages, {reached} reached, {most_free} free at most", db.store().end());
}

/// A tree of many pages dropped is read a few pages a commit: until it has all been read its pages wait, held
/// by the subtrees not yet read, and then they are free and written into.
#[test]
fn a_tree_dropped_whole_is_freed_a_few_pages_a_commit() {
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for n in 0..30_000 {
        db.put(b"big", format!("row/{n:08}").as_bytes(), &[n as u8; 200]).expect("a write is open");
    }
    db.put(b"big", b"spilled", &[9; 50_000]).expect("a write is open");
    db.commit().expect("it is committed");
    let pages = reached(&db, At::Newest, "").len() as u64;
    assert!(pages > 1500, "the tree has {pages} pages");
    // Held while it is dropped, it is read as it was, and nothing of it is free.
    let handle = db.hold();
    db.begin().expect("no write is open");
    assert_eq!(db.drop_tree(b"big"), Ok(true));
    db.commit().expect("it is committed");
    let holds = BTreeMap::from([(handle, 1)]);
    let mut commits = 0;
    let most = db.store().end();
    while db.dropped().count() > 0 {
        assert!(commits < most, "{commits} commits read what was dropped and it is not all read");
        accounted(&db, &holds, "dropped and held");
        db.begin().expect("no write is open");
        db.commit().expect("it is committed");
        commits += 1;
    }
    accounted(&db, &holds, "dropped, read and held");
    assert!(commits >= pages / 64 - 1, "{pages} pages were read in {commits} commits");
    assert_eq!(db.space().free_pages(), 0, "the commit that reads it is held");
    assert_eq!(db.count(At::Held(handle), b"big", &(Bound::Unbounded, Bound::Unbounded)), Ok(30_001));
    assert_eq!(db.get(At::Held(handle), b"big", b"spilled"), Ok(Some(vec![9; 50_000])));
    // A read of what was dropped that the system refuses is put off and counted: the commit is made, the
    // subtree is still to be read, and the next commit reads it.
    {
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..30_000 {
            db.put(b"big", format!("row/{n:08}").as_bytes(), &[n as u8; 200]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        db.begin().expect("no write is open");
        assert_eq!(db.drop_tree(b"big"), Ok(true));
        db.commit().expect("it is committed");
        let waiting = db.dropped().count();
        assert!(waiting > 0 && db.put_off() == 0, "{waiting} subtrees wait");
        accounted(&db, &BTreeMap::new(), "a read put off");
        db.begin().expect("no write is open");
        db.store_mut().file_mut().refuse_next(hardwood_sim::Call::CopyOut);
        assert_eq!(db.commit(), Ok(db.newest()), "a commit of nothing reads only what was dropped, and is made");
        assert_eq!((db.put_off(), db.dropped().count()), (1, waiting), "the read was put off, and nothing read");
        accounted(&db, &BTreeMap::new(), "a read put off");
        read_through(&mut db);
        assert_eq!(db.put_off(), 1);
        accounted(&db, &BTreeMap::new(), "read after all");
    }
    db.let_go(handle).expect("it is held");
    accounted(&db, &BTreeMap::new(), "let go");
    assert_eq!(db.space().queued().count(), 0);
    assert!(db.space().free_pages() >= pages - 2, "{} pages are free of {pages}", db.space().free_pages());
    // And another as large is written where it was.
    let end = db.store().end();
    db.begin().expect("no write is open");
    for n in 0..30_000 {
        db.put(b"again", format!("row/{n:08}").as_bytes(), &[n as u8; 200]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    assert!(db.store().end() <= end + 64, "the file was {end} pages and is {}", db.store().end());
    accounted(&db, &BTreeMap::new(), "written again");
}

/// A tree cut down until its root has one child gives way to the child, and that to its own. A page that gave
/// way is used by nothing: one the commit before wrote waits as any page it stopped using does, and one this
/// commit wrote is free at once.
#[test]
fn a_page_that_gives_way_is_accounted_for_whoever_wrote_it() {
    let row = |n: u32| format!("row/{n:08}").into_bytes();
    for touched in [false, true] {
        let said = if touched { "the last branch written again" } else { "the last branch as it was" };
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..30_000 {
            db.put(b"t", &row(n), &[n as u8; 200]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        assert_eq!(db.root(At::Newest).expect("it is there").map(|root| root.height), Some(1));
        // The last branch is left one leaf, of one row: a branch of one, under a root that has others.
        db.begin().expect("no write is open");
        let range = (Bound::Excluded(row(15_000)), Bound::Excluded(row(29_999)));
        assert_eq!(db.delete_range(b"t", &range), Ok(14_998));
        db.commit().expect("it is committed");
        accounted(&db, &BTreeMap::new(), said);
        let handle = db.hold();
        // And then the root is left that branch alone, as a page or as what a put has made of it.
        db.begin().expect("no write is open");
        if touched {
            assert_eq!(db.put(b"t", &row(29_999), b"another"), Ok(true));
        }
        assert_eq!(db.delete_range(b"t", &(Bound::Unbounded, Bound::Included(row(15_000)))), Ok(15_001));
        let written = db.store().file().asked(hardwood_sim::Call::Write).0;
        db.commit().expect("it is committed");
        let holds = BTreeMap::from([(handle, 2)]);
        accounted(&db, &holds, said);
        // Left as it was, the last branch is not read to be joined to a branch that holds nothing, and not
        // written again to give way at once: the commit writes the catalog's page and its pages of the chain, and
        // no other.
        let wrote = db.store().file().asked(hardwood_sim::Call::Write).0 - written;
        let space = db.space_of(At::Newest).expect("it is there").expect("it has one");
        let newest = db.seq(At::Newest).expect("it is there");
        let chain = chain::pages(db.store().file().bytes(), space, PAGE as u64);
        let its_own = chain.iter().filter(|(_, stamp)| *stamp == newest).count();
        assert!(touched || wrote == 1 + its_own, "{said}: the commit wrote {wrote} pages, {its_own} of the chain");
        let last = if touched { b"another".to_vec() } else { vec![29_999u32 as u8; 200] };
        assert_eq!(
            db.scan(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded), false, 9),
            Ok(vec![(row(29_999), last)])
        );
        // What is left is a leaf and the catalog's: every other page waits or is free.
        assert_eq!(reached(&db, At::Newest, said).len(), 2, "{said}");
        assert_eq!(db.count(At::Held(handle), b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(15_002), "{said}");
        db.let_go(handle).expect("it is held");
        read_through(&mut db);
        accounted(&db, &BTreeMap::new(), said);
        // Nothing waits but what the newest commit stopped using, which the next commit frees.
        let newest = u64::from_le_bytes(db.seq(At::Newest).expect("it is there").to_bytes());
        assert!(db.space().queued().all(|(commit, _)| commit == newest), "{said}");
    }
}

/// How full each page of the trees a commit names is: the page, the bytes of it that are used, and whether
/// it is one that may be nearly empty, which is the last page of a tree at its level, a page alone under its
/// parent, and a root.
fn fills(
    file: &[u8],
    number: PageNumber,
    level: u8,
    (is_catalog, may_be_small): (bool, bool),
    into: &mut Vec<(u64, usize, bool, bool)>,
) {
    let at = number.get() as usize * PAGE;
    let bytes = &file[at..at + PAGE];
    match (page::Header::read(bytes).expect("it has a header").kind, level) {
        (Kind::Leaf, 1) => {
            let leaf = Leaf::open(bytes).expect("it is a leaf");
            let cells: Vec<_> = leaf.cells().map(|cell| cell.expect("it is a cell")).collect();
            if is_catalog {
                for cell in &cells {
                    let entry = catalog::Entry::read(cell.value.here).expect("it is an entry");
                    if let Some((page, _, _)) = entry.root {
                        fills(file, page, entry.height, (false, true), into);
                    }
                }
            } else {
                let used = 18 + leaf.prefix().len() + cells.iter().map(|cell| cell.bytes()).sum::<usize>();
                into.push((number.get(), used, may_be_small, true));
            }
        }
        (Kind::Branch, 2..) => {
            let branch = Branch::open(bytes).expect("it is a branch");
            let entries: Vec<_> = branch.entries().map(|entry| entry.expect("it is an entry")).collect();
            if !is_catalog {
                let used = 20 + branch.prefix().len() + entries.iter().map(|entry| entry.bytes()).sum::<usize>();
                into.push((number.get(), used, may_be_small, false));
            }
            for (nth, entry) in entries.iter().enumerate() {
                // The last under the end of the tree is the end of the tree, and one alone is alone.
                let small = (may_be_small && nth + 1 == entries.len()) || entries.len() == 1;
                fills(file, entry.child.page, level - 1, (is_catalog, is_catalog || small), into);
            }
        }
        (kind, level) => panic!("page {} is a {kind:?} at level {level}", number.get()),
    }
}

/// No page of a tree is less than two fifths full but one that may be: an overflow was cut in halves, and
/// what a write left small was joined to what is beside it.
fn no_page_is_nearly_empty(db: &Db<Sim>, said: &str) {
    let mut pages = Vec::new();
    if let Some(root) = db.root(At::Newest).expect("it is there") {
        fills(db.store().file().bytes(), root.child.page, root.height, (true, true), &mut pages);
    }
    for (page, used, may_be_small, _) in pages {
        assert!(may_be_small || used * 5 >= PAGE * 2, "{said}: page {page} has {used} bytes used");
    }
}

/// A tree whose rows are written over and over with values of other sizes, and deleted and put again, is
/// never many more pages than it was once its keys were all there: a leaf that has become small is joined to
/// the one beside it, and one that overflows is cut in two halves. And the file stops growing.
#[test]
fn a_tree_written_over_and_over_stays_the_size_it_was() {
    let mut drawn = Drawn(0x9e37_79b9_7f4a_7c15);
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    let (mut early, mut early_end, mut most) = (0, 0, 0);
    let mut lens: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    for commit in 0..4000 {
        db.begin().expect("no write is open");
        for _ in 0..40 {
            // Twelve thousand keys, all of them there before long: what changes after that is the values.
            let key = format!("key/{:06}", drawn.below(12_000)).into_bytes();
            if drawn.below(5) == 0 {
                db.delete(b"t", &key).expect("a write is open");
                lens.remove(&key);
            } else {
                let len = drawn.below(121);
                let value: Vec<u8> = (0..len).map(|_| drawn.below(256) as u8).collect();
                db.put(b"t", &key, &value).expect("a write is open");
                lens.insert(key, value.len());
            }
        }
        db.commit().expect("it is committed");
        if commit % 50 == 0 {
            no_page_is_nearly_empty(&db, &format!("commit {commit}"));
            // And the whole tree is no more than half as many pages again as its rows need, and a few.
            let needed = lens.iter().map(|(key, len)| 7 + key.len() - 4 + len).sum::<usize>().div_ceil(PAGE - 30);
            let pages = reached(&db, At::Newest, "").len();
            assert!(pages <= needed + needed / 2 + 4, "commit {commit}: {pages} pages for rows that need {needed}");
            // And the file is not much more than its tree: what commits stop using is given out again, from
            // early on, and not only after the tree has stopped growing.
            let end = db.store().end();
            assert!(
                commit < 100 || end <= 2 * pages as u64 + 64,
                "commit {commit}: a file of {end} for a tree of {pages}"
            );
        }
        if commit == 1000 {
            (early, early_end) = (reached(&db, At::Newest, "").len(), db.store().end());
        }
        if commit > 1000 && commit % 50 == 0 {
            most = most.max(reached(&db, At::Newest, "").len());
        }
    }
    let end = db.store().end();
    accounted(&db, &BTreeMap::new(), "at the end");
    assert!(most <= early + early / 8, "the tree was {early} pages after 1000 commits and {most} at most after");
    assert!(
        end <= early_end + early_end / 8,
        "the file was {early_end} pages after 1000 commits and is {end} after 4000"
    );
    eprintln!("account: {early} pages reached of {early_end} after 1000 commits, {most} at most after, of {end}");
}

/// Rows put in order fill their leaves: the tree is no more pages than its rows need, and a tenth.
#[test]
fn rows_put_in_order_fill_their_leaves() {
    for each in [1, 40, 5000] {
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        let mut bytes = 0;
        db.begin().expect("no write is open");
        for n in 0..20_000u32 {
            let (key, value) = (format!("row/{n:08}").into_bytes(), [n as u8; 150]);
            bytes += 7 + 2 + value.len();
            db.put(b"t", &key, &value).expect("a write is open");
            if n % each == each - 1 {
                let number = db.commit().expect("it is committed");
                db.begin().expect("no write is open");
                // A row put at the end is its leaf written again, what is over that, and the catalog's: no
                // leaf beside it is read and written again to no purpose. It is asked where the last leaf has
                // two or three rows, so that it is small and would be joined to the one before if any was.
                if each == 1 && n % 500 == 477 {
                    let stamped = |stamp: &Seq| *stamp == Seq::new(1, number as u32);
                    let reached = reached(&db, At::Newest, "");
                    let wrote = reached.values().filter(|stamp| stamped(stamp)).count();
                    assert!(wrote <= 4, "row {n} put at the end wrote {wrote} pages");
                    // What each commit stops using is given out again: the file is its tree and a few pages.
                    let end = db.store().end();
                    assert!(
                        end <= 2 * reached.len() as u64 + 64,
                        "row {n}: a file of {end} for a tree of {}",
                        reached.len()
                    );
                }
            }
        }
        db.commit().expect("it is committed");
        no_page_is_nearly_empty(&db, &format!("{each} rows a commit"));
        let pages = reached(&db, At::Newest, "").len();
        let needed = bytes.div_ceil(PAGE - 30);
        assert!(pages <= needed + needed / 10, "{each} rows a commit: {pages} pages for rows that need {needed}");
    }
}

/// A tree of three levels with nine rows in ten deleted, here and there through all of it, is written as the
/// pages its rows need and not as the pages it had: its leaves are joined, and then the branches over them,
/// which are small for having fewer leaves. What is read of it is what is left, and every page it had and has
/// not is free.
#[test]
fn a_tree_thinned_all_through_is_written_as_what_is_left_needs() {
    let row = |n: u32| format!("row/{n:08}").into_bytes();
    let all = (Bound::Unbounded, Bound::Unbounded);
    for in_one_write in [true, false] {
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..40_000 {
            db.put(b"t", &row(n), &[n as u8; 150]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        let full = reached(&db, At::Newest, "").len();
        db.begin().expect("no write is open");
        for n in (0..40_000).filter(|n| n % 10 != 0) {
            assert_eq!(db.delete(b"t", &row(n)), Ok(true));
            // In one write every leaf is in memory when they are joined; a few at a time, most are pages.
            if !in_one_write && n % 97 == 0 {
                db.commit().expect("it is committed");
                db.begin().expect("no write is open");
            }
        }
        db.commit().expect("it is committed");
        accounted(&db, &BTreeMap::new(), "thinned");
        let left: Vec<(Vec<u8>, Vec<u8>)> = (0..40_000).step_by(10).map(|n| (row(n), vec![n as u8; 150])).collect();
        assert!(db.scan(At::Newest, b"t", &all, false, usize::MAX).expect("it is read") == left);
        let pages = reached(&db, At::Newest, "").len();
        let needed = (left.len() * (7 + 2 + 150)).div_ceil(PAGE - 30);
        assert!(
            pages <= needed * 2 + 4,
            "in one write {in_one_write}: {pages} pages for rows that need {needed}, of {full}"
        );
        let space = db.space_of(At::Newest).expect("it is there").map_or(0, |space| space.len.div_ceil(PAGE as u64));
        // What the newest commit stopped using waits for the next, and nothing else waits.
        let newest = u64::from_le_bytes(db.seq(At::Newest).expect("it is there").to_bytes());
        assert!(db.space().queued().all(|(commit, _)| commit == newest), "in one write {in_one_write}");
        let waiting: u64 = db.space().queued().map(|(_, (_, pages))| pages).sum();
        assert_eq!(
            db.space().free_pages() + waiting + pages as u64 + space + 1,
            db.store().end(),
            "in one write {in_one_write}"
        );
        eprintln!(
            "account: thinned, in one write {in_one_write}: {pages} pages of {full}, for rows that need {needed}"
        );
    }
}

/// A branch a write read into memory, emptied with a range, and then put a row into is small, and is joined
/// to the branch before it under a separator of its own: every row is found where it was. The branch is read
/// by a put, which reads a leaf of it too and leaves that leaf there with nothing in it; or by a range that
/// takes one leaf of it whole, which leaves the branch with nothing under it at all.
#[test]
fn a_branch_emptied_and_put_into_is_joined_under_its_own_separator() {
    let row = |n: u32| format!("row/{n:08}").into_bytes();
    let all = (Bound::Unbounded, Bound::Unbounded);
    // One row put into it makes a leaf that is small too, and is joined to the leaf before it once its branch
    // has been; twenty make one that is not, and stays under the separator its branch had.
    for (read_by_a_put, rows) in [(true, 1), (true, 20), (false, 1), (false, 20)] {
        let said = &format!("{}, {rows} put", if read_by_a_put { "read by a put" } else { "read by a range" });
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..40_000 {
            db.put(b"t", &row(n), &[n as u8; 150]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        db.begin().expect("no write is open");
        if read_by_a_put {
            assert_eq!(db.put(b"t", &row(12_000), b"read into memory"), Ok(true), "{said}");
        } else {
            // From the separator before the leaf's first row to the one after its last: the leaf goes unread.
            let leaf = (Bound::Included(b"row/00012".to_vec()), Bound::Excluded(row(12_025)));
            assert_eq!(db.delete_range(b"t", &leaf), Ok(25), "{said}");
        }
        let gone = if read_by_a_put { 4000 } else { 3975 };
        let range = (Bound::Included(row(10_000)), Bound::Excluded(row(14_000)));
        assert_eq!(db.delete_range(b"t", &range), Ok(gone), "{said}");
        // What was emptied is read as holding nothing, a branch with nothing under it among it.
        assert_eq!(db.get(At::Writing, b"t", &row(12_000)), Ok(None), "{said}");
        assert_eq!(db.get(At::Writing, b"t", &row(12_300)), Ok(None), "{said}");
        for n in 12_000..12_000 + rows {
            assert_eq!(db.put(b"t", &row(n), &[7; 150]), Ok(false), "{said}");
        }
        let left: Vec<(Vec<u8>, Vec<u8>)> = (0..40_000)
            .filter(|n| !(10_000..14_000).contains(n))
            .map(|n| (row(n), vec![n as u8; 150]))
            .chain((12_000..12_000 + rows).map(|n| (row(n), vec![7; 150])))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect();
        assert!(
            db.scan(At::Writing, b"t", &all, false, usize::MAX).expect("it is read") == left,
            "{said}: in the write"
        );
        db.commit().expect("it is committed");
        accounted(&db, &BTreeMap::new(), said);
        assert!(db.scan(At::Newest, b"t", &all, false, usize::MAX).expect("it is read") == left, "{said}: committed");
        for n in [9_974, 9_999, 12_000, 11_999 + rows, 14_000, 14_001, 39_999] {
            let expected = left.iter().find(|(key, _)| *key == row(n)).map(|(_, value)| value.clone());
            assert_eq!(db.get(At::Newest, b"t", &row(n)), Ok(expected), "{said}: row {n}");
        }
        no_page_is_nearly_empty(&db, said);
    }
}

/// How many leaves the trees of the newest commit have.
fn leaves(db: &Db<Sim>) -> usize {
    let mut pages = Vec::new();
    if let Some(root) = db.root(At::Newest).expect("it is there") {
        fills(db.store().file().bytes(), root.child.page, root.height, (true, true), &mut pages);
    }
    pages.iter().filter(|(_, _, _, is_leaf)| *is_leaf).count()
}

/// Rows at the limits of what a cell holds are packed by what they take and no more: a value of exactly the
/// most a cell holds is in the cell, a key whose rest is exactly the most is in the cell, and a leaf holds as
/// many of either as fit.
#[test]
fn rows_at_the_limits_of_a_cell_fill_their_leaves() {
    // Values of 1,024 bytes, the most a cell of a 4 KiB page holds: three to a leaf, and none in pages of its own.
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for n in 0..300u32 {
        db.put(b"t", format!("k{n:05}").as_bytes(), &[n as u8; 1024]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    assert_eq!(leaves(&db), 100, "three values of the most a cell holds to a leaf");
    // The leaves, the branches over them, and the catalog: no page of a value.
    assert!(reached(&db, At::Newest, "").len() <= 100 + 5, "a value at the limit is in its cell");
    // Keys of a prefix of 512 bytes and then 512 more, the most a cell holds of a key, each with 60 bytes under
    // it: six to a leaf, where a key counted as going on elsewhere would leave room for five.
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for n in 0..60u32 {
        let key = [vec![b'L'; 512], format!("{n:0512}").into_bytes()].concat();
        db.put(b"t", &key, &[n as u8; 60]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    assert_eq!(leaves(&db), 10, "six keys of the most a cell holds to a leaf");
    for n in [0u32, 5, 6, 59] {
        let key = [vec![b'L'; 512], format!("{n:0512}").into_bytes()].concat();
        assert_eq!(db.get(At::Newest, b"t", &key), Ok(Some(vec![n as u8; 60])));
    }
}

/// A branch of two leaves, one of them left small, is written as one: two are enough to join.
#[test]
fn the_first_of_two_leaves_left_small_is_joined_to_the_other() {
    let row = |n: u32| format!("row/{n:08}").into_bytes();
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for n in 0..40 {
        db.put(b"t", &row(n), &[n as u8; 150]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    assert_eq!(leaves(&db), 2);
    db.begin().expect("no write is open");
    // All but two rows of the first leaf go; the second, which is the end of the tree, is as it was.
    assert_eq!(db.delete_range(b"t", &(Bound::Included(row(2)), Bound::Excluded(row(20)))), Ok(18));
    db.commit().expect("it is committed");
    assert_eq!(leaves(&db), 1, "twenty-two rows are one leaf");
    assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(22));
    accounted(&db, &BTreeMap::new(), "two leaves joined");
}

/// What a parent says of a page is not read for again: a count or a sum of everything, of a range that takes
/// whole subtrees, a row asked for past the last, and a delete of everything read the catalog and the pages at
/// a range's ends, and a scan reads the way down to where it begins and no page past where it stops.
#[test]
fn a_read_reads_the_pages_it_needs_and_no_others() {
    use hardwood_kernel::tree::Field;
    let row = |n: u32| format!("row/{n:08}").into_bytes();
    let all = (Bound::Unbounded, Bound::Unbounded);
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    let summed = Layout { sum: Some(Field { at: 0, width: 8 }), least_and_greatest: Some(Field { at: 8, width: 8 }) };
    db.create_tree(b"t", summed).expect("it is not there");
    for n in 0..30_000u32 {
        db.put(b"t", &row(n), &[n as u8; 150]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let pages = reached(&db, At::Newest, "").len();
    assert!(pages > 1000, "{pages} pages");
    // How many pages an asking reads of a database that keeps none.
    let reads = |db: &mut Db<Sim>, ask: &mut dyn FnMut(&mut Db<Sim>)| {
        db.forget();
        let before = db.store().file().asked(hardwood_sim::Call::CopyOut).0;
        ask(db);
        db.store().file().asked(hardwood_sim::Call::CopyOut).0 - before
    };
    let within = (Bound::Included(row(1_000)), Bound::Excluded(row(29_000)));
    let few = (Bound::Included(row(15_000)), Bound::Excluded(row(15_010)));
    type Asking<'a> = Box<dyn FnMut(&mut Db<Sim>) + 'a>;
    let mut asked: Vec<(&str, usize, Asking<'_>)> = vec![
        ("a count of everything", 1, Box::new(|db| assert_eq!(db.count(At::Newest, b"t", &all), Ok(30_000)))),
        ("a sum of everything", 1, Box::new(|db| assert!(db.sum(At::Newest, b"t", &all).is_ok()))),
        (
            "the least and greatest of everything",
            1,
            Box::new(|db| assert!(db.least_and_greatest(At::Newest, b"t", &all).is_ok())),
        ),
        ("a row past the last", 1, Box::new(|db| assert_eq!(db.select(At::Newest, b"t", 30_000), Ok(None)))),
        ("a count of most of it", 12, Box::new(|db| assert_eq!(db.count(At::Newest, b"t", &within), Ok(28_000)))),
        ("a sum of most of it", 12, Box::new(|db| assert!(db.sum(At::Newest, b"t", &within).is_ok()))),
        (
            "a scan of ten rows",
            8,
            Box::new(|db| assert_eq!(db.scan(At::Newest, b"t", &few, false, 100).map(|rows| rows.len()), Ok(10))),
        ),
        (
            "a scan of ten rows from the end",
            8,
            Box::new(|db| assert_eq!(db.scan(At::Newest, b"t", &few, true, 100).map(|rows| rows.len()), Ok(10))),
        ),
        (
            "the first row of all",
            6,
            Box::new(|db| assert_eq!(db.scan(At::Newest, b"t", &all, false, 1).map(|rows| rows.len()), Ok(1))),
        ),
    ];
    for (what, most, ask) in &mut asked {
        let read = reads(&mut db, ask.as_mut());
        assert!(read <= *most, "{what} read {read} pages of {pages}, and needs no more than {most}");
    }
    db.begin().expect("no write is open");
    // Ten rows of one leaf: the way down to it, and nothing beside it.
    let read = reads(&mut db, &mut |db| assert_eq!(db.delete_range(b"t", &few), Ok(10)));
    assert!(read <= 5, "a delete of ten rows read {read} pages");
    // Most of the tree: the pages at the two ends, and none of those that go whole.
    let read = reads(&mut db, &mut |db| assert_eq!(db.delete_range(b"t", &within), Ok(27_990)));
    assert!(read <= 10, "a delete of most of it read {read} pages");
    db.abort().expect("a write is open");
    db.begin().expect("no write is open");
    let read = reads(&mut db, &mut |db| assert_eq!(db.delete_range(b"t", &all), Ok(30_000)));
    // The catalog's page, to find the tree, and no page of the tree.
    assert!(read <= 1, "a delete of everything read {read} pages");
}

/// Where the rests of long keys lie that the newest commit's leaves name: the first page of each.
fn rests(db: &Db<Sim>) -> BTreeSet<u64> {
    let file = db.store().file().bytes();
    let size = db.store().page_size();
    let mut rests = BTreeSet::new();
    for &number in reached(db, At::Newest, "rests").keys() {
        // A page of a value or a rest is no leaf whole: its checksum is not its bytes'.
        let Ok(leaf) = Leaf::whole(&file[number as usize * size..][..size]) else { continue };
        for cell in leaf.cells() {
            rests.extend(cell.expect("a cell").key.rest.map(|rest| rest.page.get()));
        }
    }
    rests
}

/// A put into a leaf that holds a long key, and a put over that key, write none of its rest again while the prefix
/// stands: it lies where it lay (W5). Counted as how many rests each commit writes again, by where the newest commit's
/// leaves say they lie. Expected before it was read: none by bytes, and one each commit by rows, which writes the rest
/// of 4,489 bytes again; and every page is accounted for either way.
#[cfg(debug_assertions)] // `write_by_rows` is a build with checks'.
#[test]
fn a_put_into_a_leaf_holding_a_long_key_writes_none_of_its_rest_again() {
    let long = [vec![b'L'; 5000], b"k".to_vec()].concat();
    for by_rows in [false, true] {
        let said = format!("by rows {by_rows}");
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        db.write_by_rows(by_rows);
        let commit = |db: &mut Db<Sim>, key: &[u8], value: &[u8]| {
            db.begin().expect("no write is open");
            db.put(b"t", key, value).expect("it is put");
            db.commit().expect("it is committed");
            accounted(db, &BTreeMap::new(), &said);
            rests(db)
        };
        commit(&mut db, b"a", b"1");
        let first = commit(&mut db, &long, b"2");
        assert_eq!(first.len(), 1, "{said}");
        let after_put = commit(&mut db, b"b", b"3");
        let after_over = commit(&mut db, &long, b"4");
        assert_eq!(db.get(At::Newest, b"t", &long), Ok(Some(b"4".to_vec())), "{said}");
        assert_eq!(db.verify(Seq::NONE), Ok(()), "{said}");
        let again = [first.difference(&after_put).count(), after_put.difference(&after_over).count()];
        assert_eq!(again, if by_rows { [1, 1] } else { [0, 0] }, "{said}: rests written again");
    }
}

/// A long key taken out and put again in one write, and taken out with a mark after it and put again and rolled back
/// to the mark, and put over with a mark before it rolled back to: each commit holds what the reference has, and every
/// page is accounted for, a rest taken out freed only where no page written names it (W5).
#[test]
fn a_long_key_taken_out_and_put_again_leaves_every_page_accounted_for() {
    let key = |n: u8| [vec![b'L'; 1500], vec![n]].concat();
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    let mut reference: Rows = BTreeMap::new();
    let check = |db: &mut Db<Sim>, reference: &Rows, said: &str| {
        accounted(db, &BTreeMap::new(), said);
        assert_eq!(db.verify(Seq::NONE), Ok(()), "{said}");
        let all = (Bound::Unbounded, Bound::Unbounded);
        let read: Rows = db.scan(At::Newest, b"t", &all, false, usize::MAX).expect("it is read").into_iter().collect();
        assert!(read == *reference, "{said}: the rows");
    };
    db.begin().expect("no write is open");
    for n in 0..6 {
        db.put(b"t", &[b'k', n], b"short").expect("it is put");
        reference.insert(vec![b'k', n], b"short".to_vec());
        db.put(b"t", &key(n), &[n; 20]).expect("it is put");
        reference.insert(key(n), vec![n; 20]);
    }
    db.commit().expect("it is committed");
    check(&mut db, &reference, "made");
    // Out and in again in one write.
    db.begin().expect("no write is open");
    db.delete(b"t", &key(1)).expect("it is taken out");
    db.put(b"t", &key(1), b"again").expect("it is put");
    reference.insert(key(1), b"again".to_vec());
    db.commit().expect("it is committed");
    check(&mut db, &reference, "out and in");
    // Out, a mark, in again, and back to the mark: it is out.
    db.begin().expect("no write is open");
    db.delete(b"t", &key(2)).expect("it is taken out");
    let mark = db.savepoint().expect("a write is open");
    db.put(b"t", &key(2), b"again").expect("it is put");
    db.rollback(mark).expect("it is a mark");
    reference.remove(&key(2));
    db.commit().expect("it is committed");
    check(&mut db, &reference, "out, a mark, in, back");
    // A mark, out and in again, and back to the mark: it is as it was; then put over.
    db.begin().expect("no write is open");
    let mark = db.savepoint().expect("a write is open");
    db.delete(b"t", &key(3)).expect("it is taken out");
    db.put(b"t", &key(3), b"new").expect("it is put");
    db.rollback(mark).expect("it is a mark");
    db.put(b"t", &key(3), b"over").expect("it is put");
    reference.insert(key(3), b"over".to_vec());
    db.commit().expect("it is committed");
    check(&mut db, &reference, "a mark, out, in, back, over");
}

/// A leaf of long keys cut where the prefix changes for some of its cells and not for others, and then joined: cut, the
/// cells whose prefix stands keep their rests where they lie and the others' are written again; joined, every rest is
/// written again, a join being made of the rows of the two; and every page is accounted for (W5). Keys of three stems, each key 1,206 bytes and each cell 581 with its slot: a page holds seven
/// under no prefix, each rest beginning at byte 512. The leaf ends the tree, so it is filled before it is cut: nine
/// cells are seven under no prefix and two of the third stem under a prefix of 512, where their rests begin at byte
/// 1,024 and are written again. Joined, the two leaves are one under no prefix again.
#[test]
fn a_leaf_of_long_keys_cut_and_joined_keeps_the_rests_whose_prefix_stands() {
    let key = |stem: u8, n: u8| [vec![stem], vec![b'x'; 1200], format!("{n:05}").into_bytes()].concat();
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    let mut reference: Rows = BTreeMap::new();
    let commit = |db: &mut Db<Sim>, reference: &mut Rows, puts: &[(u8, u8)], deletes: &[(u8, u8)], said: &str| {
        db.begin().expect("no write is open");
        for &(stem, n) in puts {
            db.put(b"t", &key(stem, n), &[n; 30]).expect("it is put");
            reference.insert(key(stem, n), vec![n; 30]);
        }
        for &(stem, n) in deletes {
            db.delete(b"t", &key(stem, n)).expect("it is taken out");
            reference.remove(&key(stem, n));
        }
        db.commit().expect("it is committed");
        accounted(db, &BTreeMap::new(), said);
        assert_eq!(db.verify(Seq::NONE), Ok(()), "{said}");
        let all = (Bound::Unbounded, Bound::Unbounded);
        let read: Rows = db.scan(At::Newest, b"t", &all, false, usize::MAX).expect("it is read").into_iter().collect();
        assert!(read == *reference, "{said}: the rows");
        rests(db)
    };
    let made = commit(&mut db, &mut reference, &[(b'a', 0), (b'b', 0), (b'c', 5), (b'c', 6)], &[], "made");
    assert_eq!((made.len(), leaves(&db)), (4, 1));
    // More of the third stem, before the two it has: the leaf no longer fits a page.
    let more: Vec<(u8, u8)> = (0..5).map(|n| (b'c', n)).collect();
    let cut = commit(&mut db, &mut reference, &more, &[], "cut");
    assert_eq!((cut.len(), leaves(&db)), (9, 2));
    let kept = made.intersection(&cut).count();
    assert_eq!(kept, 2, "the first two stems' rests lie where they lay, and the third's are written again");
    // All but one of the third stem out: the two leaves are one again, under no prefix.
    let out: Vec<(u8, u8)> = [0, 1, 2, 3, 4, 6].map(|n| (b'c', n)).to_vec();
    let joined = commit(&mut db, &mut reference, &[], &out, "joined");
    assert_eq!((joined.len(), leaves(&db)), (3, 1));
    assert_eq!(cut.intersection(&joined).count(), 0, "a join writes its rests again");
}

/// Hold every branch under `(number, checksum)` to its fence: the first key it holds is the separator its parent
/// has for it, and no key at all under a root.
fn fenced(file: &[u8], (number, checksum): (PageNumber, u32), level: u8, is_catalog: bool, fence: &[u8], said: &str) {
    let bytes = page(file, number, checksum);
    let header = page::Header::read(bytes).expect("it has a header");
    match (header.kind, level) {
        (Kind::Leaf, 1) => {
            if is_catalog {
                for cell in Leaf::open(bytes).expect("it is a leaf").cells() {
                    let entry = catalog::Entry::read(cell.expect("it is a cell").value.here).expect("it is an entry");
                    if let Some((page, checksum, _)) = entry.root {
                        fenced(file, (page, checksum), entry.height, false, &[], said);
                    }
                }
            }
        }
        (Kind::Branch, 2..) => {
            let branch = Branch::open(bytes).expect("it is a branch");
            for (nth, entry) in branch.entries().enumerate() {
                let entry = entry.expect("it is an entry");
                assert!(entry.key.rest.is_none(), "{said}: a short key lies in its branch");
                let key = [branch.prefix(), entry.key.here].concat();
                if nth == 0 {
                    assert_eq!(key, fence, "{said}: the branch at page {} begins at its fence", number.get());
                }
                fenced(file, (entry.child.page, entry.child.checksum), level - 1, is_catalog, &key, said);
            }
        }
        (kind, level) => panic!("page {} is a {kind:?} at level {level}", number.get()),
    }
}

/// A branch's first key is its fence, whatever went from under it: where a branch's first child holds nothing and
/// goes, the child after it, a page not changed, is written under the branch's fence and not under the separator it
/// had (W14 puts such a page into the branch itself, where it went through a vector of its own).
#[test]
fn a_branch_begins_at_its_fence_whatever_went_from_under_it() {
    let key = |n: u32| format!("k{n:05}").into_bytes();
    // Every length at the front, one of which is of just the first leaf's rows, and runs within.
    let front = (1..140).map(|len| (600_u32, 0_u32, len));
    let within = [(600, 1, 290), (600, 300, 290), (9000, 0, 290), (9000, 2500, 290), (9000, 6000, 75), (9000, 0, 3000)];
    for (rows, start, len) in front.chain(within) {
        let said = format!("{rows} rows, {len} deleted from {start}");
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..rows {
            db.put(b"t", &key(n), &[7; 40]).expect("it is put");
        }
        db.commit().expect("it is committed");
        db.begin().expect("no write is open");
        for n in start..start + len {
            assert_eq!(db.delete(b"t", &key(n)), Ok(true));
        }
        db.commit().expect("it is committed");
        let root = db.root(At::Newest).expect("it is held").expect("there is a tree");
        fenced(db.store().file().bytes(), (root.child.page, root.child.checksum), root.height, true, &[], &said);
    }
}
