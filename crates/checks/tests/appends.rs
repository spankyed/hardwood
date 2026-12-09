//! What an append writes, read from outside: the simulated file's own log of writes at each commit, and a walk of the tree
//! each commit leaves, which says what runs each value lies in. Values are put and then appended to, by drawn lengths from a
//! byte to several pages, one append a commit or several, two values in a tree among small rows; after every commit each
//! value reads as its bytes and every page is accounted for.

use std::collections::{BTreeMap, BTreeSet};

use hardwood_checks::Drawn;
use hardwood_checks::walk::{Said, Walked, accounted as held, chain_pages, pages_under, walk};
use hardwood_format::head::Head;
use hardwood_kernel::tree::{At, Db, LIFTED};
use hardwood_sim::{Asked, Sim};

const WHICH: [u8; 16] = *b"appended to kept";
const PAGE: usize = 4096;

/// Bytes no others are: the `n`th drawn of a value, `len` of them.
fn bytes(n: u64, len: usize) -> Vec<u8> {
    (0..len).map(|at| (at as u64 * 31 + n * 97 + (at as u64 >> 8)) as u8).collect()
}

/// The pages the file's log says were written since it was last forgotten.
fn written(db: &Db<Sim>) -> BTreeSet<u64> {
    let mut pages = BTreeSet::new();
    for (asked, _) in db.store().file().log() {
        if let Asked::Write { at, bytes } = asked
            && !bytes.is_empty()
        {
            pages.extend(at / PAGE as u64..=(at + bytes.len() as u64 - 1) / PAGE as u64);
        }
    }
    pages
}

/// Each value's pages as the newest commit has them: the runs the walk found it in, and its head if it has one.
struct Lies {
    runs: Vec<(u64, u64)>,
    head: Option<u64>,
}

/// The newest commit's tree, walked.
fn newest(db: &Db<Sim>) -> Walked {
    let root = db.root(At::Newest).expect("it is read").map(|root| (root.child, root.height));
    walk(db.store().file().bytes(), root).expect("the tree walks")
}

/// Where a value lies, by reading the file: a cell's value is the only thing spilled in a run that starts at its first page,
/// and a head is a page that reads as a head of the value's length.
fn lies(db: &Db<Sim>, walked: &Walked, value: &[u8]) -> Lies {
    let file = db.store().file().bytes();
    let hash = hardwood_format::hash::Blake3::of(value);
    let head = (1..file.len() / PAGE).find(|page| {
        walked.reached.contains(&(*page as u64))
            && Head::read(&file[page * PAGE..(page + 1) * PAGE])
                .is_ok_and(|head| (head.len(), head.hash()) == (value.len() as u64, hash))
    });
    // The runs whose bytes, one after another, are the value.
    let mut runs = Vec::new();
    let mut at = 0;
    for &(first, pages) in &walked.runs {
        let start = first as usize * PAGE;
        if at < value.len() && file[start..].starts_with(&value[at..(at + PAGE).min(value.len())]) {
            runs.push((first, pages));
            at += pages as usize * PAGE;
        }
    }
    assert!(at >= value.len(), "the runs of a value of {} bytes hold {at}", value.len());
    Lies { runs, head: head.map(|page| page as u64) }
}

/// Every page before the end is the newest commit's, free, or waiting, as the kernel says.
fn accounted(db: &Db<Sim>, newest: &Walked) -> Result<(), String> {
    let file = db.store().file().bytes();
    let space = db.space_of(At::Newest).map_err(|why| format!("{why:?}"))?;
    let space = space.map(|spill| chain_pages(file, spill, PAGE as u64)).transpose()?.unwrap_or_default();
    let mut said = Said { end: db.store().end(), free: db.space().free().collect(), waiting: BTreeSet::new(), space };
    for (_, (first, pages)) in db.space().queued() {
        said.waiting.extend(first..first + pages);
    }
    for (_, child, level) in db.dropped().collect::<Vec<_>>() {
        said.waiting.extend(pages_under(file, &child, level)?);
    }
    held(newest, &[], &said)
}

fn pages(runs: &[(u64, u64)]) -> BTreeSet<u64> {
    runs.iter().flat_map(|(first, pages)| *first..first + pages).collect()
}

/// One way of appending: the value's first length, and how each append's length is drawn.
#[derive(Clone, Copy, Debug)]
enum Lengths {
    /// A reply streamed: a few hundred bytes, and a few pages now and then.
    Streamed,
    /// Around a page's and a chunk's edges.
    Edges,
    /// Large pieces, of several pages.
    Large,
    /// All sorts.
    Mixed,
}

fn length(lengths: Lengths, drawn: &mut Drawn) -> usize {
    match lengths {
        Lengths::Streamed if drawn.once_in(40) => 3 * PAGE + drawn.below(PAGE as u64) as usize,
        Lengths::Streamed => 1 + drawn.below(400) as usize,
        Lengths::Edges => {
            let edge = [1024, PAGE, 2 * PAGE][drawn.below(3) as usize];
            (edge as i64 + drawn.below(5) as i64 - 2).max(1) as usize
        }
        Lengths::Large => PAGE * (2 + drawn.below(12) as usize) + drawn.below(PAGE as u64) as usize,
        Lengths::Mixed => match drawn.below(4) {
            0 => 1 + drawn.below(64) as usize,
            1 => 1 + drawn.below(3000) as usize,
            2 => PAGE + drawn.below(3 * PAGE as u64) as usize,
            _ => 1 + drawn.below(20 * PAGE as u64) as usize,
        },
    }
}

/// What a run of appends to two values wrote, over every commit.
#[derive(Default, Debug)]
struct Wrote {
    appends: u64,
    added: u64,
    value_pages: u64,
    most: u64,
}

fn run(seed: u64, lengths: Lengths, first: usize, commits: u64, wrote: &mut Wrote) {
    let at = |n: u64| format!("seed {seed}, {lengths:?}, first {first}, commit {n}");
    let mut drawn = Drawn::new(seed);
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("it is made");
    let mut values: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    db.begin().expect("begun");
    for key in [&b"a"[..], b"b"] {
        let value = bytes(u64::from(key[0]), first);
        db.put(b"t", key, &value).expect("it is put");
        values.insert(key.to_vec(), value);
    }
    for n in 0..30_u8 {
        db.put(b"t", &[b'r', n], &[n; 20]).expect("it is put");
    }
    db.commit().expect("committed");
    let walked = newest(&db);
    // The pages each value lay in before it was first appended to, which nothing writes again while it is there.
    let mut before: BTreeMap<Vec<u8>, BTreeSet<u64>> = BTreeMap::new();
    for (key, value) in &values {
        if value.len() > LIFTED {
            let mut kept = pages(&lies(&db, &walked, value).runs);
            // A last page that is not full is copied by the first append into a run of its own, and is not the value's
            // after; it is not written either.
            if !value.len().is_multiple_of(PAGE) {
                kept.pop_last();
            }
            before.insert(key.clone(), kept);
        }
    }
    for n in 1..=commits {
        db.store_mut().file_mut().forget_log();
        db.begin().expect("begun");
        let mut appended: Vec<(Vec<u8>, usize)> = Vec::new();
        for _ in 0..1 + u64::from(drawn.once_in(4)) * drawn.below(3) {
            let key = if drawn.once_in(3) { b"b".to_vec() } else { b"a".to_vec() };
            let len = length(lengths, &mut drawn);
            let more = bytes(n * 7 + key[0] as u64, len);
            assert!(db.append(b"t", &key, &more).expect("a write is open"), "{}", at(n));
            values.get_mut(&key).expect("it is there").extend_from_slice(&more);
            appended.push((key, len));
        }
        // Now and then a small row changes beside them, which writes their leaf and nothing of them.
        if drawn.once_in(3) {
            let k = drawn.below(30) as u8;
            db.put(b"t", &[b'r', k], &[n as u8; 20]).expect("it is put");
        }
        db.commit().expect("committed");
        let written = written(&db);
        let walked = newest(&db);
        for (key, value) in &values {
            assert_eq!(db.get(At::Newest, b"t", key).expect("it is read").as_ref(), Some(value), "{}", at(n));
            if let Some(kept) = before.get(key) {
                let now = pages(&lies(&db, &walked, value).runs);
                assert!(kept.is_subset(&now), "{}: the pages {:?} lay in before its first append moved", at(n), key);
                assert!(
                    written.is_disjoint(kept),
                    "{}: what {:?} lay in before its first append is written",
                    at(n),
                    key
                );
            }
        }
        // What the commit wrote of the values it appended to: pages of their runs, and heads.
        for key in appended.iter().map(|(key, _)| key.clone()).collect::<BTreeSet<_>>() {
            let value = &values[&key];
            if value.len() <= LIFTED {
                continue;
            }
            let lie = lies(&db, &walked, value);
            // Merging leaves each run but the first more than twice as long as the next: a run for about each doubling.
            let value_pages = value.len().div_ceil(PAGE) as u64;
            assert!(
                lie.runs.len() as u64 <= 3 + value_pages.ilog2() as u64,
                "{}: a value of {value_pages} pages lies in {} runs",
                at(n),
                lie.runs.len()
            );
            let of_value = pages(&lie.runs).intersection(&written).count() as u64 + u64::from(lie.head.is_some());
            let added: usize = appended.iter().filter(|(of, _)| *of == key).map(|(_, len)| *len).sum();
            let times = appended.iter().filter(|(of, _)| *of == key).count() as u64;
            wrote.appends += times;
            wrote.added += added as u64;
            wrote.value_pages += of_value;
            wrote.most = wrote.most.max(of_value);
            // What it adds, the page it took on, and a head; or more, where runs were merged.
            assert!(of_value >= (added / PAGE) as u64, "{}: {of_value} pages written for {added} bytes", at(n));
        }
        accounted(&db, &walked).unwrap_or_else(|what| panic!("{}: {what}", at(n)));
    }
}

// holds: value.append-writes-its-tail
#[test]
fn an_append_writes_its_tail_a_head_and_now_and_then_a_merge_and_never_what_lay_before() {
    // Each case and seed on a thread of its own: they share nothing.
    std::thread::scope(|scope| {
        for (lengths, first, commits) in [
            (Lengths::Streamed, 40 * PAGE + 77, 400),
            (Lengths::Streamed, 300, 400),
            (Lengths::Edges, 3 * PAGE, 300),
            (Lengths::Large, 5 * PAGE + 1, 120),
            (Lengths::Mixed, 2 * PAGE + 5, 300),
            (Lengths::Mixed, 1, 300),
        ] {
            for seed in 1..=4 {
                scope.spawn(move || {
                    let mut wrote = Wrote::default();
                    run(seed, lengths, first, commits, &mut wrote);
                    // Over them all: a page taken on and a head for each, what was added, and merges, each page of
                    // which is written again only as its run grows: within twice the pages added times the logarithm
                    // of their number.
                    let added = wrote.added.div_ceil(PAGE as u64).max(2);
                    let merged = wrote.value_pages.saturating_sub(2 * wrote.appends + added);
                    assert!(
                        merged <= 2 * added * u64::from(added.ilog2()),
                        "seed {seed}, {lengths:?}: {wrote:?}, {merged} pages merged for {added} added"
                    );
                });
            }
        }
    });
}
