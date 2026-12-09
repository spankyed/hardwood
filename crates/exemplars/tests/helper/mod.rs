//! The helper process the exemplars run as other processes (`src/bin/hardwood-exemplar.rs`), and what they say.

#![allow(dead_code, reason = "each test that uses it uses some of it")]

use std::cell::Cell;
use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The longest a helper may go without a line before the test fails, naming it and what it said last. A helper
/// alive and silent past it is hung, a deadlock in the kernel say, which would otherwise hold the test to the
/// runner's limit. The longest silence each helper had is written to the run's log as it ends, beside this: the
/// longest seen is the bulk load's, 1.2 s on macOS, 1.5 s on Linux and 2.7 s on Windows (CI, 2026-12-09), and it is
/// measured between the lines the test takes, so it overstates the helper's own silence. A line that comes after a
/// tenth of this, about eleven times the longest seen, fails as well, so a slow climb is seen before a hang is.
const SILENT: Duration = Duration::from_secs(300);

/// A helper process, killed if the test ends before it does.
pub struct Helper {
    name: String,
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    /// What it said last, for a failure to name.
    last: std::cell::RefCell<Option<String>>,
    /// When it last said a line, or was started.
    since: Cell<Instant>,
    /// The longest it went without a line.
    longest: Cell<Duration>,
}

impl Helper {
    /// Start `hardwood-exemplar` with `args`.
    pub fn start(name: &str, args: &[&str]) -> Helper {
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
        Helper {
            name: name.to_owned(),
            child,
            input,
            lines,
            last: std::cell::RefCell::new(None),
            since: Cell::new(Instant::now()),
            longest: Cell::new(Duration::ZERO),
        }
    }

    /// Its next line, or `None` once it has closed its output; failing if it is silent for [`SILENT`].
    fn line(&self) -> Option<String> {
        let said = match self.lines.recv_timeout(SILENT) {
            Ok(line) => Some(line),
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("{} said nothing for {SILENT:?}; the last it said was {:?}", self.name, self.last.borrow())
            }
        };
        let silent = self.since.get().elapsed();
        assert!(silent < SILENT / 100_000, "{} said {said:?} after {silent:?}, past a tenth of {SILENT:?}", self.name);
        self.longest.set(self.longest.get().max(silent));
        self.since.set(Instant::now());
        if let Some(line) = &said {
            self.last.replace(Some(line.clone()));
        }
        said
    }

    /// Once it says it has the database open.
    pub fn ready(self) -> Helper {
        assert_eq!(self.line().as_deref(), Some("ready"), "{} opens the database", self.name);
        self
    }

    pub fn begin(&mut self) {
        let mut input = self.input.take().expect("it begins once");
        writeln!(input, "go").expect("it is told to begin");
    }

    /// Every line it says until it ends, and that it ended well.
    pub fn finish(mut self) -> Vec<String> {
        let lines: Vec<String> = std::iter::from_fn(|| self.line()).collect();
        let status = self.child.wait().expect("it is waited for");
        assert!(status.success(), "{} ended with {status}, having said {lines:?}", self.name);
        lines
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let line =
            format!("{}: the longest it said nothing was {:?}, against {SILENT:?}", self.name, self.longest.get());
        let _ = writeln!(std::io::stderr(), "{line}");
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Helper {
    /// Say a line to it.
    pub fn tell(&mut self, line: &str) {
        let input = self.input.as_mut().expect("it can be told");
        writeln!(input, "{line}").expect("it is told");
    }

    /// The next line it says.
    pub fn next(&self) -> String {
        self.line()
            .unwrap_or_else(|| panic!("{} said nothing more; the last it said was {:?}", self.name, self.last.borrow()))
    }
}

impl Helper {
    /// Kill it with `SIGKILL` (`TerminateProcess` on Windows), and say how it ended and what else it had said.
    pub fn kill(mut self) -> (std::process::ExitStatus, Vec<String>) {
        self.child.kill().expect("it is killed");
        let status = self.child.wait().expect("it is waited for");
        let rest: Vec<String> = self.lines.try_iter().collect();
        (status, rest)
    }
}
