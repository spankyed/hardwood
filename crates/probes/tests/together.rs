//! Processes that open one database, commit and close it over and over, all at once, each open making its own file,
//! naming it, asking after every other's and tidying away those of the gone: on the real system, where a name may be
//! asked for at any moment of its removal. No open is refused, no commit acknowledged is missing, and nothing is left
//! to clear, whether the processes close or are killed.
//!
//! On Windows a name whose deletion has been asked is still listed, and cannot be opened, until the handle it was asked
//! of closes. One test there holds such names for as long as the processes run.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;

struct Helper {
    child: Child,
    input: ChildStdin,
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
        let input = child.stdin.take().expect("piped");
        let output = BufReader::new(child.stdout.take().expect("piped"));
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        Helper { child, input, lines }
    }

    fn begin(&mut self) {
        writeln!(self.input, "go").expect("it is told");
    }

    /// What it said, and what it failed with if it did.
    fn end(mut self) -> (Vec<String>, Option<String>) {
        drop(self.input);
        let lines: Vec<String> = self.lines.iter().collect();
        let status = self.child.wait().expect("it is waited for");
        let mut failure = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut failure);
        }
        (lines, (!status.success()).then(|| format!("{status}: {}", failure.trim())))
    }
}

fn fresh(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn text(dir: &Path) -> &str {
    dir.to_str().expect("a path that is text")
}

fn acked(lines: &[String]) -> Vec<u64> {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("acked "))
        .flat_map(|keys| keys.split(' ').map(|key| key.parse().expect("a key")))
        .collect()
}

/// A database made by one life before, so that what is raced for is opening it.
fn made(dir: &Path) -> Vec<u64> {
    let (lines, failed) = Helper::start(&["life", text(dir), &u64::MAX.to_string()]).end();
    assert_eq!(failed, None, "it is made");
    acked(&lines)
}

/// Opened by a process of its own: every key acknowledged is there. How many rows there are.
fn verified(dir: &Path, acknowledged: &[u64]) -> u64 {
    let (lines, failed) = Helper::start(&["verify", text(dir)]).end();
    assert_eq!(failed, None, "it opens after, and is whole");
    let rows = lines.iter().find_map(|line| line.strip_prefix("rows ")).expect("it says").parse().expect("a count");
    let mut keys = acknowledged.to_vec();
    keys.sort_unstable();
    assert!(keys.windows(2).all(|two| two[0] < two[1]), "a key was acknowledged twice");
    assert!(keys.last().is_none_or(|newest| *newest < rows), "{keys:?} of {rows} rows");
    rows
}

/// Run `processes` that open and close at once, `killed` of them killed after some of their rounds.
fn run(dir: &Path, processes: usize, killed: usize, rounds: u64) -> Vec<u64> {
    let mut acknowledged = made(dir);
    let rounds_said = rounds.to_string();
    let mut helpers: Vec<Helper> =
        (0..processes).map(|_| Helper::start(&["together", text(dir), &rounds_said])).collect();
    for helper in &helpers {
        assert_eq!(helper.lines.recv().as_deref(), Ok("ready"));
    }
    helpers.iter_mut().for_each(Helper::begin);
    for (nth, helper) in helpers.iter_mut().enumerate().take(killed) {
        // Killed at no chosen step: after some rounds, wherever it then is.
        for _ in 0..=nth * 3 {
            let Ok(line) = helper.lines.recv() else { break };
            acknowledged.extend(acked(&[line]));
        }
        helper.child.kill().expect("it is killed");
    }
    for (nth, helper) in helpers.into_iter().enumerate() {
        let (lines, failed) = helper.end();
        acknowledged.extend(acked(&lines));
        if nth >= killed {
            assert_eq!(failed, None, "process {nth}, having said {} lines", lines.len());
            assert_eq!(acked(&lines).len() as u64, rounds, "process {nth}");
        }
    }
    acknowledged
}

#[test]
fn processes_that_open_and_close_together_are_none_of_them_refused() {
    let dir = fresh("together-closing");
    let acknowledged = run(&dir, 6, 0, 30);
    assert_eq!(verified(&dir, &acknowledged), acknowledged.len() as u64, "each commit is there once");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn processes_killed_as_others_open_and_close_refuse_none_of_them() {
    for turn in 0..4 {
        let dir = fresh(&format!("together-killed-{turn}"));
        let acknowledged = run(&dir, 6, 3, 20);
        verified(&dir, &acknowledged);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
        SetFileInformationByHandle,
    };

    use super::{fresh, run, verified};

    /// Ask a file's deletion and keep the handle it was asked of: until it closes, the name is listed, and an open of
    /// it is refused.
    fn deleting(path: &Path) -> File {
        File::create(path).expect("it is made");
        let file = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
            .expect("it opens");
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle is open for the call, which only reads `info`, whose size is given.
        let asked = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).expect("a few bytes"),
            )
        };
        assert_ne!(asked, 0, "{}", io::Error::last_os_error());
        let refused = OpenOptions::new().read(true).open(path).expect_err("nothing opens it");
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
        file
    }

    /// What a gone process left, its deletion asked and not done for as long as six processes open and close.
    #[test]
    fn names_whose_deletion_is_asked_and_not_done_refuse_no_open() {
        let dir = fresh("together-deleting");
        fs::create_dir_all(&dir).expect("it is made");
        let held: Vec<File> = ["own-0000000000000007", "own-0000000000000007.new", "own-0000000000000009.new"]
            .into_iter()
            .map(|name| deleting(&dir.join(name)))
            .collect();
        let acknowledged = run(&dir, 6, 0, 15);
        verified(&dir, &acknowledged);
        drop(held);
        verified(&dir, &acknowledged);
        let left: Vec<_> = fs::read_dir(&dir)
            .expect("it is listed")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.ends_with(".new"))
            .collect();
        assert_eq!(left, Vec::<String>::new(), "nothing is left to clear");
        let _ = fs::remove_dir_all(&dir);
    }
}
