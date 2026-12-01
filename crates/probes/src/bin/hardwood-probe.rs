//! The other process a probe needs: one that holds a lock until it is killed, or reads a file through a view of
//! its own.
//!
//! `hardwood-probe hold <file>` takes the lock, says `held`, and waits to be killed.
//! `hardwood-probe peek <file> <offset> <len>` prints, as hex, what a view of the file holds there (Windows).

use std::fs::File;
use std::io::Write as _;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["hold", path] => hold(path),
        ["peek", path, offset, len] => match (offset.parse(), len.parse()) {
            (Ok(offset), Ok(len)) => peek(path, offset, len),
            _ => Err("the offset and the length are numbers".into()),
        },
        _ => Err("hardwood-probe hold <file> | peek <file> <offset> <len>".into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

fn open(path: &str) -> Result<File, String> {
    File::options().read(true).write(true).open(path).map_err(|error| format!("{path}: {error}"))
}

fn hold(path: &str) -> Result<(), String> {
    let file = open(path)?;
    match hardwood_probes::try_lock(&file) {
        Ok(true) => {}
        Ok(false) => return Err(format!("{path} is locked by another open")),
        Err(error) => return Err(format!("{path}: {error}")),
    }
    let mut out = std::io::stdout();
    writeln!(out, "held").and_then(|()| out.flush()).map_err(|error| error.to_string())?;
    // Until it is killed, with the lock held by the open above.
    loop {
        std::thread::park();
    }
}

#[cfg(windows)]
fn peek(path: &str, offset: usize, len: usize) -> Result<(), String> {
    let file = open(path)?;
    let view = hardwood_probes::views::View::of(&file, offset + len).map_err(|error| format!("{path}: {error}"))?;
    let hex: String = view.read(offset, len).iter().map(|byte| format!("{byte:02x}")).collect();
    println!("{hex}");
    Ok(())
}

#[cfg(not(windows))]
fn peek(_: &str, _: usize, _: usize) -> Result<(), String> {
    Err("peek is a probe of Windows".into())
}
