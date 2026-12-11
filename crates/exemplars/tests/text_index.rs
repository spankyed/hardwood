//! A text index as elmdb v3 keeps one (`docs/design.md`, Materialized): a write puts small keys of term and entity in
//! the index's delta tree, a fold moves them into a segment planted whole, and a query merges the segments with the
//! delta, the delta winning and a newer segment over an older. The fold is a maintenance commit, and it takes out of
//! the delta only what is as it folded it, so an entity written between its read and its install keeps its newer
//! words.
//!
//! Every answer is scored by BM25 and compared bit for bit: before a fold, after it, and against the same scores worked
//! out from the documents themselves, kept beside in memory.

use std::collections::BTreeMap;
use std::ops::{Bound, ControlFlow};

use hardwood::{Db, Snap};
use hardwood_exemplars::Place;

const DOCS: &[u8] = b"text/docs";
const DELTA: &[u8] = b"text/delta";
const SEGMENTS: &[u8] = b"text/segments";
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);
const QUERIES: [&[&str]; 5] = [&["rust"], &["page", "tree"], &["commit", "journal", "page"], &["fold"], &["zebra"]];
const WORDS: [&str; 12] =
    ["rust", "page", "tree", "commit", "journal", "fold", "delta", "segment", "query", "index", "word", "space"];

/// A document's words, drawn from `seed`.
fn words(seed: u64) -> Vec<&'static str> {
    let len = 3 + seed * 7 % 9;
    (0..len).map(|at| WORDS[((seed * 31 + at * at * 17 + at) % 12) as usize]).collect()
}

fn term_key(term: &str, doc: u64) -> Vec<u8> {
    let mut key = term.as_bytes().to_vec();
    key.push(0);
    key.extend_from_slice(&doc.to_be_bytes());
    key
}

fn prefix(term: &str) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
    let mut low = term.as_bytes().to_vec();
    low.push(0);
    let mut high = term.as_bytes().to_vec();
    high.push(1);
    (Bound::Included(low), Bound::Excluded(high))
}

fn counts(words: &[&'static str]) -> BTreeMap<&'static str, u32> {
    let mut tf = BTreeMap::new();
    for word in words {
        *tf.entry(*word).or_default() += 1;
    }
    tf
}

/// A document's forward record: its length, then its distinct terms, each ended by a zero.
fn record(words: &[&'static str]) -> Vec<u8> {
    let mut value = (words.len() as u32).to_le_bytes().to_vec();
    for term in counts(words).keys() {
        value.extend_from_slice(term.as_bytes());
        value.push(0);
    }
    value
}

fn terms_of(record: &[u8]) -> Vec<String> {
    record[4..].split(|&b| b == 0).filter(|t| !t.is_empty()).map(|t| String::from_utf8(t.to_vec()).unwrap()).collect()
}

/// BM25 of the documents with `postings` for each query term: `(doc, tf)` with each document's length, out of `n`
/// documents of `total` words. Summed term by term in the query's order, so that the same inputs give the same bits.
/// Best first, and by document among equals.
fn bm25(postings: &[Vec<(u64, u32)>], lengths: &BTreeMap<u64, u32>, n: u64, total: u64) -> Vec<(u64, u64)> {
    let (k1, b) = (1.2_f64, 0.75_f64);
    let average = total as f64 / n.max(1) as f64;
    let mut scores: BTreeMap<u64, f64> = BTreeMap::new();
    for list in postings {
        let df = list.len() as f64;
        let idf = ((n as f64 - df + 0.5) / (df + 0.5) + 1.0).ln();
        for &(doc, tf) in list {
            let (tf, dl) = (f64::from(tf), f64::from(lengths[&doc]));
            *scores.entry(doc).or_default() += idf * tf * (k1 + 1.0) / (tf + k1 * (1.0 - b + b * dl / average));
        }
    }
    let mut ranked: Vec<(u64, u64)> = scores.into_iter().map(|(doc, score)| (doc, score.to_bits())).collect();
    ranked.sort_by(|x, y| f64::from_bits(y.1).total_cmp(&f64::from_bits(x.1)).then(x.0.cmp(&y.0)));
    ranked
}

/// The answer to `query` as the index has it at the read's snapshot: each term's postings from the segments, oldest
/// first and each newer over it, then the delta over them all; an empty value is a word taken out.
fn answer(snap: &mut Snap<'_>, query: &[&str]) -> Result<Vec<(u64, u64)>, hardwood::Error> {
    let segments: Vec<Vec<u8>> =
        snap.scan(SEGMENTS, &ALL, false, usize::MAX)?.into_iter().map(|(_, name)| name).collect();
    let mut lengths = BTreeMap::new();
    let mut total = 0;
    // A document's length is four bytes of its record, read where the record lies: no record is copied out for it.
    snap.scan_with(DOCS, &ALL, false, |doc, value| {
        let len = u32::from_le_bytes(value[..4].try_into().expect("a record has its length"));
        lengths.insert(u64::from_be_bytes(doc.try_into().expect("a document is eight bytes")), len);
        total += u64::from(len);
        ControlFlow::<()>::Continue(())
    })?;
    let mut postings = Vec::new();
    for term in query {
        let mut merged: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        for tree in segments.iter().map(Vec::as_slice).chain([DELTA]) {
            for (key, tf) in snap.scan(tree, &prefix(term), false, usize::MAX)? {
                merged.insert(u64::from_be_bytes(key[key.len() - 8..].try_into().expect("eight bytes")), tf);
            }
        }
        postings.push(
            merged
                .into_iter()
                .filter(|(_, tf)| !tf.is_empty())
                .map(|(doc, tf)| (doc, u32::from_le_bytes(tf[..].try_into().expect("a count is four bytes"))))
                .collect::<Vec<_>>(),
        );
    }
    Ok(bm25(&postings, &lengths, lengths.len() as u64, total))
}

/// The documents as they are, kept beside the database.
#[derive(Default)]
struct Kept(BTreeMap<u64, Vec<&'static str>>);

impl Kept {
    fn answer(&self, query: &[&str]) -> Vec<(u64, u64)> {
        let lengths = self.0.iter().map(|(&doc, words)| (doc, words.len() as u32)).collect();
        let total = self.0.values().map(|words| words.len() as u64).sum();
        let postings: Vec<Vec<(u64, u32)>> = query
            .iter()
            .map(|term| {
                self.0.iter().filter_map(|(&doc, words)| counts(words).get(term).map(|&tf| (doc, tf))).collect()
            })
            .collect();
        bm25(&postings, &lengths, self.0.len() as u64, total)
    }
}

/// Index `doc` as `words`, or take it out with None: one commit, of small keys in the delta and the forward record.
fn index(db: &Db, kept: &mut Kept, doc: u64, words: Option<Vec<&'static str>>) {
    let delta_before = db.read(|snap| snap.count(DELTA)).expect("it is read").0;
    let ((), _) = db
        .write(|tx| {
            let id = doc.to_be_bytes();
            let had = tx.get(DOCS, &id)?.map(|record| terms_of(&record)).unwrap_or_default();
            let now = words.as_deref().map(counts).unwrap_or_default();
            for term in had.iter().filter(|term| !now.contains_key(term.as_str())) {
                tx.put(DELTA, &term_key(term, doc), b"")?;
            }
            for (term, tf) in &now {
                tx.put(DELTA, &term_key(term, doc), &tf.to_le_bytes())?;
            }
            match &words {
                Some(words) => tx.put(DOCS, &id, &record(words)).map(|_| ()),
                None => tx.delete(DOCS, &id).map(|_| ()),
            }
        })
        .expect("it is indexed");
    match words {
        Some(words) => kept.0.insert(doc, words),
        None => kept.0.remove(&doc),
    };
    // What the write added to the delta is its terms, each a key of a word and an entity and a value of four bytes.
    let (delta, _) = db.read(|snap| snap.scan(DELTA, &ALL, false, usize::MAX)).expect("it is read");
    assert!(delta.len() as u64 >= delta_before && delta.iter().all(|(_, tf)| tf.len() <= 4));
}

/// What a fold read of the delta, built aside as a segment.
struct Folding {
    read: Vec<(Vec<u8>, Vec<u8>)>,
    segment: hardwood::Loaded,
}

/// Read the delta and build it aside as a segment, outside any write.
fn fold_read(db: &Db) -> Folding {
    let (read, _) = db.read(|snap| snap.scan(DELTA, &ALL, false, usize::MAX)).expect("it is read");
    let mut loading = db.load();
    for (key, tf) in &read {
        loading.put(key, tf).expect("it is loaded");
    }
    Folding { read, segment: loading.seal().expect("it is sealed") }
}

/// Install a fold: a maintenance commit that plants the segment and takes out of the delta only what is as it folded
/// it. Says how many it took out.
fn fold_install(db: &Db, folding: &Folding) -> (u64, hardwood::Seq) {
    let (taken, commit) = db
        .write(|tx| {
            tx.maintains()?;
            let n = tx.count(SEGMENTS)?;
            let name = format!("text/segment/{n:08}").into_bytes();
            tx.plant(&name, &folding.segment)?;
            tx.put(SEGMENTS, &n.to_be_bytes(), &name)?;
            let mut taken = 0;
            for (key, tf) in &folding.read {
                if tx.get(DELTA, key)?.as_ref() == Some(tf) {
                    tx.delete(DELTA, key)?;
                    taken += 1;
                }
            }
            Ok::<_, hardwood::Error>(taken)
        })
        .expect("the fold is installed");
    (taken, commit.seq)
}

fn answers(db: &Db, kept: &Kept, said: &str) -> Vec<Vec<(u64, u64)>> {
    QUERIES
        .iter()
        .map(|query| {
            let (got, _) = db.read(|snap| answer(snap, query)).expect("it is answered");
            assert_eq!(got, kept.answer(query), "{said}: {query:?} is not as the documents score it");
            got
        })
        .collect()
}

// holds: use.text-index
#[test]
fn a_fold_moves_the_delta_into_a_segment_and_every_answer_is_the_same_bits() {
    let place = Place::new("text-index");
    let db = Db::open(place.path()).expect("it opens");
    let mut kept = Kept::default();
    for doc in 0..40 {
        index(&db, &mut kept, doc, Some(words(doc)));
    }
    index(&db, &mut kept, 7, Some(words(107)));
    index(&db, &mut kept, 9, None);
    let before = answers(&db, &kept, "before the first fold");
    assert!(before.iter().take(4).all(|answer| !answer.is_empty()) && before[4].is_empty());

    // The first fold takes the whole delta, and the answers are the same bits.
    let folding = fold_read(&db);
    let (taken, _) = fold_install(&db, &folding);
    assert_eq!(taken, folding.read.len() as u64);
    assert_eq!(db.read(|snap| snap.count(DELTA)).expect("it is read").0, 0);
    assert_eq!(answers(&db, &kept, "after the first fold"), before);

    // More writes, words taken out of documents in the segment among them, and a document written again between the
    // second fold's read and its install: its newer words stay in the delta and win.
    for doc in 40..60 {
        index(&db, &mut kept, doc, Some(words(doc)));
    }
    index(&db, &mut kept, 3, None);
    index(&db, &mut kept, 12, Some(words(212)));
    let folding = fold_read(&db);
    index(&db, &mut kept, 45, Some(words(345)));
    let between = answers(&db, &kept, "between the second fold's read and its install");
    let since = db.committed();
    let (taken, seq) = fold_install(&db, &folding);
    assert!(taken < folding.read.len() as u64, "the fold took out the words written since it read");
    assert!(db.read(|snap| snap.count(DELTA)).expect("it is read").0 > 0);
    assert_eq!(answers(&db, &kept, "after the second fold"), between);

    // The fold is told as a maintenance commit.
    let changes = db.changes(since).expect("it is read");
    let (folded, ranges) = &changes.expect("the journal holds it")[0];
    assert!(*folded == seq && ranges.maintains());

    // Opened again, every answer is as it was.
    drop(db);
    let db = Db::open(place.path()).expect("it opens again");
    assert_eq!(answers(&db, &kept, "opened again"), between);
}
