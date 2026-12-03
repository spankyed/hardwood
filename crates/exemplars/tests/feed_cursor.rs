//! A feed consumer as apack-state's projections are one, on the door: it reads the commits after its cursor
//! (`Db::changes`), takes them 500 new events at a time, and in one write adds what it derived and puts its cursor at
//! the last commit it took (`Tx::advance`). Killed at any moment, it has committed a batch whole or not at all, and a
//! consumer of the same name that starts after reads on from the cursor: each event is counted once.
//!
//! The writer and both consumers are processes of their own (`hardwood-exemplar events` and `consume`).
//!
//! A consumer that fell behind the journal (a checkpoint trimmed past its cursor) is told so, and rebuilds from the
//! tree in the one write that puts its cursor at the commit that write reads from.

mod helper;

use hardwood::{Db, Error};
use hardwood_exemplars::Place;
use helper::Helper;

const EVENTS: u64 = 4_000;

fn number(bytes: Option<Vec<u8>>) -> u64 {
    bytes.map_or(0, |bytes| u64::from_be_bytes(bytes.try_into().expect("eight bytes")))
}

/// The batches a consumer said it committed: how many events each, and the commit it put its cursor at.
fn batches(lines: &[String]) -> Vec<(usize, String)> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("batch "))
        .map(|rest| {
            let (events, at) = rest.split_once(' ').expect("events and a commit");
            (events.parse().expect("a count"), at.to_owned())
        })
        .collect()
}

// holds: use.feed-cursor
#[test]
fn a_consumer_killed_mid_feed_and_started_again_counts_each_event_once() {
    let place = Place::new("feed");
    let dir = place.path().to_str().expect("a path that is text");
    let n = EVENTS.to_string();
    // The writer, seven events a commit, and the first consumer, both at once.
    let mut writer = Helper::start("the writer", &["events", dir, "1", &n, "7"]).ready();
    let mut first = Helper::start("the first consumer", &["consume", dir, "totals", &n]).ready();
    writer.tell("go");
    first.tell("go");
    // Once it has committed two batches, it is killed: SIGKILL, in whatever it is doing.
    let mut said = Vec::new();
    while batches(&said).len() < 2 {
        said.push(first.next());
    }
    let (status, rest) = first.kill();
    said.extend(rest);
    assert!(!status.success(), "it was killed: {status}");
    let before = batches(&said);
    // A consumer of the same name reads on from the cursor the first left.
    let mut second = Helper::start("the second consumer", &["consume", dir, "totals", &n]).ready();
    second.tell("go");
    let after = batches(&second.finish());
    assert_eq!(writer.finish(), vec!["done"]);

    let db = Db::open(place.path()).expect("it opens");
    let ((count, sum, cursor), _) = db
        .read(|snap| {
            Ok::<_, Error>((
                number(snap.get(b"derived", b"count")?),
                number(snap.get(b"derived", b"sum")?),
                snap.cursor(b"totals")?,
            ))
        })
        .expect("it reads");
    assert_eq!(count, EVENTS, "each event counted once: {before:?} then {after:?}");
    assert_eq!(sum, EVENTS * (EVENTS + 1) / 2, "each event's value added once");
    assert!(cursor.is_some());
    // Every batch is 500 events or fewer, and the batches the two said they committed hold every event but those
    // of a batch the first committed and was killed before saying so.
    for (events, _) in before.iter().chain(&after) {
        assert!(*events <= 500, "{events} events in a batch");
    }
    let said: usize = before.iter().chain(&after).map(|(events, _)| events).sum();
    assert!(said as u64 <= EVENTS && EVENTS - said as u64 <= 500, "{said} said of {EVENTS}");
}

/// The numbers a consumer said it rebuilt.
fn rebuilt(lines: &[String]) -> Vec<String> {
    lines.iter().filter_map(|line| line.strip_prefix("rebuilt ")).map(str::to_owned).collect()
}

/// A consumer whose cursor the journal was trimmed past: told it is behind, it rebuilds in one write, which counts
/// every event there is, and reads on from where that write read from.
// holds: use.feed-cursor
#[test]
fn a_consumer_behind_the_journal_rebuilds_in_its_write_and_reads_on() {
    let place = Place::new("behind");
    let dir = place.path().to_str().expect("a path that is text");
    let run = |role: &str, args: &[&str]| {
        let args: Vec<&str> = std::iter::once(role).chain(args.iter().copied()).collect();
        let mut helper = Helper::start(role, &args).ready();
        helper.tell("go");
        helper.finish()
    };
    let consumer = |n: &str| run("consume", &[dir, "totals", n]);
    // Its first events, processed, and its cursor left there.
    assert_eq!(run("events", &[dir, "1", "500", "7"]), vec!["done"]);
    assert_eq!(batches(&consumer("500")).iter().map(|(events, _)| events).sum::<usize>(), 500);
    // Journal of over 64 segments, the feed's cap, so that a checkpoint trims past the cursor; and more events.
    assert_eq!(run("bulk", &[dir, "100", "921600"]), vec!["done"]);
    assert_eq!(run("events", &[dir, "501", "1000", "7"]), vec!["done"]);
    let said = consumer("1000");
    assert_eq!(rebuilt(&said).len(), 1, "{said:?}");
    assert!(batches(&said).is_empty(), "rebuilt whole: {said:?}");
    // It reads on from where it rebuilt, in batches as before, and nothing is counted again.
    assert_eq!(run("events", &[dir, "1001", "1200", "7"]), vec!["done"]);
    let said = consumer("1200");
    assert!(rebuilt(&said).is_empty(), "{said:?}");
    assert_eq!(batches(&said).iter().map(|(events, _)| events).sum::<usize>(), 200, "{said:?}");
    let db = Db::open(place.path()).expect("it opens");
    let ((count, sum), _) = db
        .read(|snap| Ok::<_, Error>((number(snap.get(b"derived", b"count")?), number(snap.get(b"derived", b"sum")?))))
        .expect("it reads");
    assert_eq!((count, sum), (1_200, 1_200 * 1_201 / 2));
}
