//! The helper process the exemplars run as other processes (`src/bin/hardwood-exemplar.rs`), and what they say.

#![allow(dead_code, reason = "each test that uses it uses some of it")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;

/// A helper process, killed if the test ends before it does.
pub struct Helper {
    name: String,
    child: Child,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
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
        Helper { name: name.to_owned(), child, input, lines }
    }

    /// Once it says it has the database open.
    pub fn ready(self) -> Helper {
        assert_eq!(self.lines.recv().as_deref(), Ok("ready"), "{} opens the database", self.name);
        self
    }

    pub fn begin(&mut self) {
        let mut input = self.input.take().expect("it begins once");
        writeln!(input, "go").expect("it is told to begin");
    }

    /// Every line it says until it ends, and that it ended well.
    pub fn finish(mut self) -> Vec<String> {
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

impl Helper {
    /// Say a line to it.
    pub fn tell(&mut self, line: &str) {
        let input = self.input.as_mut().expect("it can be told");
        writeln!(input, "{line}").expect("it is told");
    }

    /// The next line it says.
    pub fn next(&self) -> String {
        self.lines.recv().unwrap_or_else(|_| panic!("{} said nothing more", self.name))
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
