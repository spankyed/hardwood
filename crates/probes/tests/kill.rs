//! The kernel on the real system, killed at each of its calls of the system in turn: in a commit, a
//! commit larger than a journal record, a checkpoint, a sync, and the recovery of what the last death left; alone,
//! and with other processes waiting on it. Whatever step it dies at, nothing is left that a person must clear: the
//! next process opens the database by itself, finds every commit that was acknowledged and no part of one that was
//! not, and the processes that were waiting go on.
//!
//! The kernel is not stopped at a step by a hook of its own. The helper (`hardwood-dies`) makes its calls of the
//! system through a wrapper that counts them (`src/dying.rs`) and kills itself at the one numbered; one
//! run of the helper that never dies says how many calls a whole life makes, and the probe kills at each.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc;

use hardwood_probes::dying::killed;

/// A run of the helper, killed if the probe ends before it does.
struct Helper {
    what: String,
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
}

impl Helper {
    fn start(args: &[&str]) -> Helper {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hardwood-dies"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the helper starts");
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
        Helper { what: args.join(" "), child, input, lines }
    }

    /// Started, and once it says `ready`.
    fn ready(args: &[&str]) -> Helper {
        let helper = Helper::start(args);
        assert_eq!(helper.lines.recv().as_deref(), Ok("ready"), "{} opens the database", helper.what);
        helper
    }

    fn tell(&mut self) {
        let mut input = self.input.take().expect("told once");
        writeln!(input, "go").expect("it is told");
    }

    /// How it ended, and every line it said, what it said of a failure last.
    fn end(mut self) -> (ExitStatus, Vec<String>) {
        let mut lines: Vec<String> = self.lines.iter().collect();
        let status = self.child.wait().expect("it is waited for");
        let mut failure = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut failure);
        }
        if !failure.is_empty() {
            lines.push(format!("failed: {}", failure.trim()));
        }
        (status, lines)
    }

    /// Every line it said, once it has ended well.
    fn finish(self) -> Vec<String> {
        let what = self.what.clone();
        let (status, lines) = self.end();
        assert!(status.success(), "{what} ended with {status}, having said {lines:?}");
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

/// A directory of the probe's own, empty. Each death has one of its own, since a system may take a while to let go
/// of the files of a process that was killed, and one that is open is not deleted on Windows.
fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn text(dir: &Path) -> &str {
    dir.to_str().expect("a path that is text")
}

/// The keys every `acked` line names.
fn acked(lines: &[String]) -> Vec<u64> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("acked "))
        .flat_map(|keys| keys.split(' ').map(|key| key.parse().expect("a key")))
        .collect()
}

/// A life killed at call `n`: it was killed, or it ended well having made fewer calls. Say whether it
/// died, and the keys it acknowledged first.
fn life(dir: &Path, n: u64) -> (bool, Vec<u64>) {
    let (status, lines) = Helper::start(&["life", text(dir), &n.to_string()]).end();
    let died = killed(status);
    assert!(died || status.success(), "the life killed at {n} ended with {status}, having said {lines:?}");
    assert_eq!(died, !lines.iter().any(|line| line.starts_with("done")), "at {n}: {lines:?}");
    (died, acked(&lines))
}

/// The database opened by a process of its own, with nothing done by hand first: its rows are keys 0 to n - 1 and
/// each transaction whole, and every key acknowledged is among them.
fn verify(dir: &Path, acknowledged: &[u64], n: u64) -> u64 {
    let lines = Helper::start(&["verify", text(dir)]).finish();
    let rows: u64 = lines
        .iter()
        .find_map(|line| line.strip_prefix("rows "))
        .unwrap_or_else(|| panic!("at {n}: {lines:?}"))
        .parse()
        .expect("a count");
    if let Some(newest) = acknowledged.iter().max() {
        assert!(*newest < rows, "at {n}: key {newest} was acknowledged and {rows} rows are there");
    }
    rows
}

/// How many calls of the system a whole life makes, on a database made by one life before it.
fn calls_of_a_life() -> u64 {
    let dir = fresh("kill-count");
    let lines = Helper::start(&["life", text(&dir), &u64::MAX.to_string()]).finish();
    assert!(lines.iter().any(|line| line.starts_with("done")));
    let lines = Helper::start(&["life", text(&dir), &u64::MAX.to_string()]).finish();
    let _ = std::fs::remove_dir_all(&dir);
    lines.iter().find_map(|line| line.strip_prefix("done ")).expect("it says how many").parse().expect("a count")
}

// holds: death.leaves-nothing
#[test]
fn the_kernel_killed_at_each_call_and_its_recovery_killed_at_each_leave_nothing_to_clear() {
    let whole = calls_of_a_life();
    let (mut first_deaths, mut second_deaths) = (0, 0);
    for n in 0.. {
        let dir = fresh(&format!("kill-alone-{n}"));
        // The first life makes the database and dies at call n; the second recovers what it left, and dies at its
        // own call n, which for the first calls is a step of that recovery.
        let (died, mut acknowledged) = life(&dir, n);
        let (again, more) = life(&dir, n);
        acknowledged.extend(more);
        verify(&dir, &acknowledged, n);
        let _ = std::fs::remove_dir_all(&dir);
        first_deaths += u64::from(died);
        second_deaths += u64::from(again);
        if !died && !again {
            break;
        }
    }
    assert!(first_deaths > whole / 2, "{first_deaths} deaths of {whole} calls");
    assert!(second_deaths > whole / 2, "{second_deaths} deaths in a second life");
}

// holds: death.leaves-nothing
#[test]
fn the_kernel_killed_at_each_call_with_others_waiting_leaves_them_to_go_on() {
    let mut deaths = 0;
    for n in 0.. {
        let dir = fresh(&format!("kill-waiting-{n}"));
        let (made, mut acknowledged) = life(&dir, u64::MAX);
        assert!(!made);
        // One waits to commit, for the writer lock if the life holds it; one waits to hear a commit.
        let mut committer = Helper::ready(&["commit", text(&dir)]);
        let mut hearer = Helper::ready(&["hear", text(&dir)]);
        let dying = Helper::start(&["life", text(&dir), &n.to_string()]);
        hearer.tell();
        committer.tell();
        let (status, lines) = dying.end();
        let died = killed(status);
        assert!(died || status.success(), "the life killed at {n} ended with {status}, having said {lines:?}");
        acknowledged.extend(acked(&lines));
        acknowledged.extend(acked(&committer.finish()));
        assert_eq!(hearer.finish(), vec!["heard"], "at {n}");
        verify(&dir, &acknowledged, n);
        let _ = std::fs::remove_dir_all(&dir);
        deaths += u64::from(died);
        if !died {
            break;
        }
    }
    assert!(deaths > 100, "only {deaths} deaths");
}
