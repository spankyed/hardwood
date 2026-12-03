//! A writer, two readers and a backup, each a process of its own on one database, as apack-state runs its writer,
//! its views and its backup. Each hears the others' commits by waiting on `Db::wait_for_commit`, never by looking
//! again after a sleep: a reader reads once for each commit it is woken by, and the writer goes on to its next
//! event only once it has heard the backup's commit covering the last.

mod helper;

use hardwood_exemplars::Place;
use helper::Helper;

/// The numbers after the word in each line that begins with it: `read 3 1.7` as `(3, (1, 7))`.
fn said(lines: &[String], word: &str) -> Vec<(u64, (u32, u32))> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix(word)?.strip_prefix(' '))
        .map(|rest| {
            let (count, seq) = rest.split_once(' ').expect("a count and a commit");
            let (epoch, place) = seq.split_once('.').expect("an epoch and a place");
            (count.parse().expect("a count"), (epoch.parse().expect("an epoch"), place.parse().expect("a place")))
        })
        .collect()
}

const EVENTS: u64 = 100;

// holds: use.several-processes
#[test]
#[ignore = "not to land"]
fn a_writer_readers_and_a_backup_in_processes_of_their_own_each_hear_the_others_commits() {
    let place = Place::new("processes");
    let dir = place.path().to_str().expect("a path that is text");
    let copy = place.path().with_extension("backup");
    let n = EVENTS.to_string();
    // All four are started at once, and open the database together: the first to come makes it.
    let started = vec![
        Helper::start("backup", &["backup", dir, &n, copy.to_str().expect("text")]),
        Helper::start("reader one", &["reader", dir, &n]),
        Helper::start("reader two", &["reader", dir, &n]),
        Helper::start("writer", &["writer", dir, &n]),
    ];
    let mut helpers: Vec<Helper> = started.into_iter().map(Helper::ready).collect();
    for helper in &mut helpers {
        helper.begin();
    }
    let mut said_by: Vec<Vec<String>> = helpers.into_iter().map(Helper::finish).collect();
    let writer = said_by.pop().expect("the writer");
    let readers = said_by.split_off(1);
    let backup = said_by.pop().expect("the backup");

    // The writer heard the backup's commit covering each event before it wrote the next.
    let heard: Vec<&String> = writer.iter().filter(|line| line.starts_with("heard")).collect();
    assert_eq!(heard.len() as u64, EVENTS);
    for (i, line) in writer.iter().enumerate().filter(|(_, line)| line.starts_with("wrote")) {
        let event: u64 = line.split(' ').nth(1).expect("its event").parse().expect("a number");
        assert_eq!(writer.get(i + 1), Some(&format!("heard {event}")), "{line} is followed by hearing the backup");
    }
    let commits = EVENTS + said(&backup, "copied").len() as u64;

    // Each reader read every count up to the last, each at a commit no older than the one before, and read once
    // for each commit it was woken by and no more: it waited, and did not look again and again.
    for lines in &readers {
        let reads = said(lines, "read");
        assert_eq!(reads.last().map(|(count, _)| *count), Some(EVENTS), "{lines:?}");
        assert!(reads.windows(2).all(|two| two[0].0 <= two[1].0 && two[0].1 < two[1].1), "{reads:?}");
        assert!(reads.len() as u64 <= commits + 1, "{} reads for {commits} commits", reads.len());
    }

    // The backup copied everything, and its file is every event.
    let copies = said(&backup, "copied");
    assert_eq!(copies.last().map(|(count, _)| *count), Some(EVENTS));
    let mut whole = Vec::new();
    for event in 1..=EVENTS {
        whole.extend_from_slice(&event.to_be_bytes());
        whole.extend_from_slice(b"happened");
    }
    assert_eq!(std::fs::read(&copy).expect("it is there"), whole);
    let _ = std::fs::remove_file(&copy);
}
