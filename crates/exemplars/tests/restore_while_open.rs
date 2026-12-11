//! A bulk load, a backup, a restore and a reset, each run while other processes have the database open, as
//! apack-state runs them beside its writer and its views (`docs/design.md`, Restore, replace and reset are commits).
//!
//! Three other processes are open on the database throughout: one commits an event at a time and does not stop, one
//! watches the tree that is loaded, backed up, restored and reset, and says each state it is in at a commit, and one
//! holds a read begun before the restore until after the reset. Each step waits for the watcher to have seen it
//! before the next begins, so another process sees every state, and sees each whole. That each step is one commit,
//! never a row at a time, is read from the journal: the commits that changed the tree are the steps, one each. The
//! held read finishes on the snapshot it began on.

mod helper;

use std::ops::{Bound, ControlFlow};

use hardwood::{Db, Ranges, Seq};
use hardwood_exemplars::Place;
use helper::Helper;

const DATA: &[u8] = b"data";
/// As many rows as the helper's watcher takes a whole load to be.
const ROWS: u64 = 500;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

/// Row `i` of generation `generation`: its key, and a value of the generation and the key.
fn row(i: u64, generation: u8) -> (Vec<u8>, Vec<u8>) {
    let key = i.to_be_bytes().to_vec();
    let mut value = vec![generation];
    value.extend_from_slice(&key);
    (key, value)
}

/// Build `rows` aside and plant them as `data` in one commit, taking away the tree there if there is one.
fn planted(db: &Db, rows: &[(Vec<u8>, Vec<u8>)]) -> Seq {
    let mut loading = db.load();
    for (key, value) in rows {
        loading.put(key, value).expect("it is loaded");
    }
    let loaded = loading.seal().expect("it is sealed");
    let ((), commit) = db
        .write(|tx| {
            tx.drop_tree(DATA)?;
            tx.plant(DATA, &loaded)
        })
        .expect("it is planted");
    commit.seq
}

/// A backup as a kept read writes it: every row of `data`, a key and a value each with its length before it.
fn backed_up(db: &Db) -> (Vec<u8>, Seq) {
    db.read_kept(|snap| {
        let mut bytes = Vec::new();
        // Each row is written from where it lies: nothing is copied but into the backup.
        snap.scan_with(DATA, &ALL, false, |key, value| {
            for part in [key, value] {
                bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
                bytes.extend_from_slice(part);
            }
            ControlFlow::<()>::Continue(())
        })?;
        Ok::<_, hardwood::Error>(bytes)
    })
    .expect("it is backed up")
}

/// The rows of a backup, in the order they were written.
fn rows_of(bytes: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut parts = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let len = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("a length")) as usize;
        parts.push(bytes[at + 4..at + 4 + len].to_vec());
        at += 4 + len;
    }
    parts.chunks(2).map(|pair| (pair[0].clone(), pair[1].clone())).collect()
}

/// Wait for the watcher to say it saw `state`, and say at which commit.
fn seen(watcher: &Helper, state: &str) -> (u32, u32) {
    let line = watcher.next();
    let rest = line.strip_prefix(&format!("saw {state} ")).unwrap_or_else(|| panic!("saw {state}, not {line}"));
    let (epoch, place) = rest.split_once('.').expect("an epoch and a place");
    (epoch.parse().expect("an epoch"), place.parse().expect("a place"))
}

fn at(seq: Seq) -> (u32, u32) {
    (seq.epoch(), seq.place())
}

/// The commit a churn line says it wrote.
fn wrote(line: &str) -> Option<(u32, u32)> {
    let (epoch, place) = line.strip_prefix("wrote ")?.split_once(' ')?.1.split_once('.')?;
    Some((epoch.parse().ok()?, place.parse().ok()?))
}

// holds: use.restore-while-open
#[test]
fn a_bulk_load_a_backup_a_restore_and_a_reset_each_run_while_other_processes_have_the_database_open() {
    let place = Place::new("restore-while-open");
    let dir = place.path().to_str().expect("a path that is text");
    let db = Db::open(place.path()).expect("it opens");
    // A feed's cursor, so that the journal keeps every commit from here: what each commit changed is read from it.
    let (since, _) = db
        .write(|tx| {
            let at = tx.reads_from()?;
            tx.advance(b"kept", None, at)?;
            Ok::<_, hardwood::Error>(at)
        })
        .expect("the cursor is put");
    let mut others: Vec<Helper> = [("churn", "churn"), ("watch", "watch"), ("hold", "hold")]
        .into_iter()
        .map(|(name, role)| Helper::start(name, &[role, dir]).ready())
        .collect();
    // The holder is told more than to begin, so its input stays open.
    let mut holder = others.pop().expect("the holder");
    holder.tell("go");
    for other in &mut others {
        other.begin();
    }
    let watcher = others.pop().expect("the watcher");
    let churn = others.pop().expect("the churn");
    seen(&watcher, "empty");

    // A bulk load, planted in one commit: the watcher sees no row of it, then every row.
    let first: Vec<_> = (0..ROWS).map(|i| row(i, 1)).collect();
    let loaded = planted(&db, &first);
    assert!(seen(&watcher, "g1") >= at(loaded));

    // A backup, a kept read of one snapshot, while the churn goes on committing.
    let (backup, backed) = backed_up(&db);
    assert_eq!(rows_of(&backup), first);

    // Every row written again, as a second generation, in one write.
    let ((), changed) = db
        .write(|tx| (0..ROWS).try_for_each(|i| tx.put(DATA, &row(i, 2).0, &row(i, 2).1).map(|_| ())))
        .expect("it is written");
    assert!(seen(&watcher, "g2") >= at(changed.seq));

    // Another process begins a read now, and holds it across the restore and the reset.
    holder.tell("hold");
    assert_eq!(holder.next(), "holding g2");

    // The restore: the backup built aside and planted in place of the tree there, in one commit.
    let restored = planted(&db, &rows_of(&backup));
    assert!(seen(&watcher, "g1") >= at(restored));
    let (now, _) = db.read(|snap| snap.scan(DATA, &ALL, false, usize::MAX)).expect("it is read");
    assert_eq!(now, first, "the tree is the backup's");

    // The churn has committed since the backup, between the steps: the writer lock was had by both.
    let mut churned = Vec::new();
    while !churned.last().and_then(|line: &String| wrote(line)).is_some_and(|seq| seq > at(backed)) {
        churned.push(churn.next());
    }

    // The reset: the tree taken away, in one commit.
    let ((), reset) = db.write(|tx| tx.drop_tree(DATA).map(|_| ())).expect("it is reset");
    assert!(seen(&watcher, "empty") >= at(reset.seq));

    // Each step was one commit, and nothing else changed the tree: a step of two commits, or of a row at a time,
    // would be more here, whether or not the watcher woke between them.
    let mut data = Ranges::new();
    data.tree(DATA);
    data.name(DATA);
    let journal = db.changes(since).expect("it is read").expect("the cursor keeps the journal");
    let steps: Vec<Seq> = journal.iter().filter(|(_, ranges)| ranges.meets(&data)).map(|(seq, _)| *seq).collect();
    assert_eq!(steps, [loaded, changed.seq, restored, reset.seq]);

    // The held read finishes on the snapshot it began on.
    holder.tell("go on");
    assert_eq!(holder.next(), "still g2");

    db.write(|tx| tx.put(b"control", b"stop", b"")).expect("they are told to stop");
    let watched = watcher.finish();
    assert!(watched.is_empty(), "the watcher saw nothing more, and nothing torn: {watched:?}");
    holder.finish();
    churned.extend(churn.finish());
    assert_eq!(churned.last().map(String::as_str), Some("stopped"));
    let commits: Vec<(u32, u32)> = churned.iter().filter_map(|line| wrote(line)).collect();
    assert!(commits.iter().any(|seq| *seq > at(backed) && *seq < at(reset.seq)), "{churned:?}");
    let (events, _) = db.read(|snap| snap.count(b"events")).expect("it is read");
    assert_eq!(events, commits.len() as u64, "every event the churn wrote is there");
}
