//! A writer, two readers and a backup, each a process of its own on one database, as apack-state runs its writer,
//! its views and its backup. Each hears the others' commits by waiting on `Db::wait_for_commit`, never by looking
//! again after a sleep: a reader reads once for each commit it is woken by, and the writer goes on to its next
//! event only once it has heard the backup's commit covering the last.

#![cfg(unix)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;

use hardwood_exemplars::Place;

/// A helper process, killed if the test ends before it does.
struct Helper {
    name: String,
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
}

impl Helper {
    /// Start `hardwood-exemplar` with `args`.
    fn start(name: &str, args: &[&str]) -> Helper {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hardwood-exemplar"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("it starts");
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().expect("piped"));
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        Helper { name: name.to_owned(), child, input, lines }
    }

    /// Once it says it has the database open.
    fn ready(self) -> Helper {
        assert_eq!(self.lines.recv().as_deref(), Ok("ready"), "{} opens the database", self.name);
        self
    }

    fn begin(&mut self) {
        let mut input = self.input.take().expect("it begins once");
        writeln!(input, "go").expect("it is told to begin");
    }

    /// Every line it says until it ends, and that it ended well.
    fn finish(mut self) -> Vec<String> {
        let lines: Vec<String> = self.lines.iter().collect();
        let status = self.child.wait().expect("it is waited for");
        assert!(status.success(), "{} ended with {status}, having said {lines:?}", self.name);
        lines
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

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
