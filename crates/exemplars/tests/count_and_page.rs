//! A list as apack-state's views show one, on the door: how many there are, which page a row is on, the row at an
//! offset, and the page after a cursor, each asked of one snapshot by a seek the door names (`count_in`, `rank`,
//! `select`, and `scan` from the cursor with a limit), never by reading the rows before.
//!
//! That each is a seek is seen by what it reads (`Snap::pages_read`): as many pages as the tree is high or a few
//! more, the same for a table of a thousand rows as for one of twenty thousand, where reading every row reads
//! every leaf.

#![cfg(unix)]

use std::ops::Bound;

use hardwood::{Db, Error, Row, Snap};
use hardwood_exemplars::Place;

const PAGE: u64 = 25;

/// A page of a view: the rows, which page of how many it is, and the cursor for the page after.
#[derive(Debug, PartialEq)]
struct Page {
    rows: Vec<Row>,
    number: u64,
    of: u64,
    next: Option<Vec<u8>>,
}

/// The page that begins after `cursor`, or the first; numbered by the offset of its first row.
fn page_after(snap: &mut Snap<'_>, tree: &[u8], cursor: Option<&[u8]>) -> Result<Page, Error> {
    let total = snap.count(tree)?;
    let from = cursor.map_or(Bound::Unbounded, |cursor| Bound::Excluded(cursor.to_vec()));
    let rows = snap.scan(tree, &(from, Bound::Unbounded), false, PAGE as usize)?;
    let first = match rows.first() {
        Some((key, _)) => snap.rank(tree, key)?,
        None => total,
    };
    let next = (first + (rows.len() as u64) < total).then(|| rows.last().map(|(key, _)| key.clone())).flatten();
    Ok(Page { rows, number: first / PAGE + 1, of: total.div_ceil(PAGE), next })
}

/// The page with the row at `offset` on it, as a view jumping to a position finds it.
fn page_at(snap: &mut Snap<'_>, tree: &[u8], offset: u64) -> Result<Page, Error> {
    let start = offset / PAGE * PAGE;
    let cursor = match start {
        0 => None,
        _ => snap.select(tree, start - 1)?.map(|(key, _)| key),
    };
    page_after(snap, tree, cursor.as_deref())
}

fn key(n: u64) -> Vec<u8> {
    format!("item-{n:06}").into_bytes()
}

// holds: use.count-and-page
#[test]
fn a_view_counts_pages_and_jumps_by_seeks_and_answers_as_the_rows_are() {
    let place = Place::new("pages");
    let db = Db::open(place.path()).expect("it opens");
    let rows: u64 = 5_000;
    // Every third number, so that a key between two is never there.
    db.write(|tx| {
        for n in 0..rows {
            tx.put(b"items", &key(n * 3), &n.to_le_bytes())?;
        }
        Ok::<_, Error>(())
    })
    .expect("it commits");
    let all: Vec<Row> = (0..rows).map(|n| (key(n * 3), n.to_le_bytes().to_vec())).collect();

    db.read(|snap| {
        // Paged from the first to the last, each page after the cursor of the one before.
        let mut cursor = None;
        let mut seen = Vec::new();
        for number in 1.. {
            let page = page_after(snap, b"items", cursor.as_deref())?;
            assert_eq!((page.number, page.of), (number, rows.div_ceil(PAGE)));
            seen.extend(page.rows.iter().cloned());
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, all);

        // Jumped to by offset: the page each row is on, and the row there.
        for offset in [0, 1, PAGE - 1, PAGE, 1_234, rows / 2, rows - PAGE, rows - 1] {
            let page = page_at(snap, b"items", offset)?;
            let start = (offset / PAGE * PAGE) as usize;
            assert_eq!(page.rows, all[start..(start + PAGE as usize).min(all.len())]);
            assert_eq!(page.number, offset / PAGE + 1);
            assert_eq!(snap.select(b"items", offset)?, Some(all[offset as usize].clone()));
            assert_eq!(snap.rank(b"items", &all[offset as usize].0)?, offset);
        }
        assert_eq!(snap.select(b"items", rows)?, None);

        // How many in a range, and the offset of a key that is not there: where it would be.
        let range = (Bound::Included(key(300)), Bound::Excluded(key(3_000)));
        assert_eq!(snap.count_in(b"items", &range)?, 900);
        assert_eq!(snap.rank(b"items", &key(301))?, 101);
        assert_eq!(snap.count(b"missing")?, 0);
        Ok::<_, Error>(())
    })
    .expect("it reads");
}

/// The most pages one seek is to read here: a tree of twenty thousand rows is three levels high, and a page of rows
/// after a cursor may cross into a second leaf.
const SEEK: u64 = 8;

/// What one read of a fresh snapshot reads, and what it answers.
fn reading<T>(db: &Db, read: impl FnOnce(&mut Snap<'_>) -> Result<T, Error>) -> (T, u64) {
    let ((answer, pages), _) = db.read(|snap| read(snap).map(|answer| (answer, snap.pages_read()))).expect("it reads");
    (answer, pages)
}

// holds: use.count-and-page
#[test]
fn a_count_an_offset_and_the_page_after_a_cursor_each_read_a_few_pages_however_many_rows_there_are() {
    for rows in [1_000_u64, 20_000] {
        let place = Place::new(&format!("seeks-{rows}"));
        let db = Db::open(place.path()).expect("it opens");
        db.write(|tx| {
            for n in 0..rows {
                tx.put(b"items", &key(n * 3), &n.to_le_bytes())?;
            }
            Ok::<_, Error>(())
        })
        .expect("it commits");
        let middle = rows / 2;
        let range = (Bound::Included(key(3)), Bound::Excluded(key(middle * 3)));
        let (counted, count) = reading(&db, |snap| snap.count_in(b"items", &range));
        assert_eq!(counted, middle - 1);
        let (ranked, rank) = reading(&db, |snap| snap.rank(b"items", &key((rows - 7) * 3)));
        assert_eq!(ranked, rows - 7);
        let (selected, select) = reading(&db, |snap| snap.select(b"items", middle));
        assert_eq!(selected.map(|(at, _)| at), Some(key(middle * 3)));
        let (page, paged) = reading(&db, |snap| page_after(snap, b"items", Some(&key(middle * 3))));
        assert_eq!(page.rows.first().map(|(at, _)| at.clone()), Some(key((middle + 1) * 3)));
        for (what, pages) in [("a count", count), ("an offset", rank), ("the row at an offset", select)] {
            assert!(pages <= SEEK, "{what} of {rows} rows read {pages} pages");
        }
        assert!(paged <= 2 * SEEK, "the page after a cursor, with its count and its number, read {paged} pages");
        // Every row, read: every leaf is.
        let (all, walked) =
            reading(&db, |snap| snap.scan(b"items", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX));
        assert_eq!(all.len() as u64, rows);
        assert!(walked > 4 * SEEK || rows < 5_000, "a walk of {rows} rows read only {walked} pages");
    }
}
