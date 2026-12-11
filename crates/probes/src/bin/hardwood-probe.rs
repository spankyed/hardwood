//! The other process a probe needs: one that holds a lock until it is killed, or reads a file through a view of
//! its own.
//!
//! `hardwood-probe hold <file>` takes the lock, says `held`, and waits to be killed.
//! `hardwood-probe share <file>` does the same with the lock shared.
//! `hardwood-probe hold-with-child <file>` takes the lock, says `held`, starts a child that lingers, and waits to
//! be killed. With `--inherited` the child is let inherit the file's descriptor (Unix).
//! `hardwood-probe linger` says `lingering`, answers each line it is sent with `here`, and ends when no more can
//! come.
//! `hardwood-probe map <file>` maps the file, says `mapped`, and answers each line it is sent with the file's first
//! byte as the map has it, until no more can come.
//! `hardwood-probe nothing` does nothing and ends: a child for a probe that only needs one to be started.
//! `hardwood-probe peek <file> <offset> <len>` prints, as hex, what a view of the file holds there (Windows).
//! `hardwood-probe order <dir> <rounds>` maps the lock file of the database in `dir`, plays the second side of the
//! store-buffering probe for so many rounds (`hardwood_probes::ordered`), and prints what each of its loads found, a
//! line each.

use std::fs::File;
use std::io::{BufRead as _, Write as _};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["hold", path] => hold(path, Lock::Exclusive, Child::None),
        ["share", path] => hold(path, Lock::Shared, Child::None),
        ["hold-with-child", path] => hold(path, Lock::Exclusive, Child::Apart),
        ["hold-with-child", path, "--inherited"] => hold(path, Lock::Exclusive, Child::Inheriting),
        ["linger"] => linger(),
        ["map", path] => map(path),
        ["nothing"] => Ok(()),
        ["order", dir, rounds] => match rounds.parse() {
            Ok(rounds) => order(dir, rounds),
            Err(_) => Err("the rounds are a number".into()),
        },
        ["peek", path, offset, len] => match (offset.parse(), len.parse()) {
            (Ok(offset), Ok(len)) => peek(path, offset, len),
            _ => Err("the offset and the length are numbers".into()),
        },
        _ => Err("hardwood-probe hold <file> | share <file> | hold-with-child <file> [--inherited] | linger | map <file> | nothing | order <dir> <rounds> | peek <file> <offset> <len>".into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    Exclusive,
    Shared,
}

/// The child the holder starts, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Child {
    None,
    /// One that has nothing of the file, as any child the design's processes start.
    Apart,
    /// One that inherits the file's descriptor.
    Inheriting,
}

fn open(path: &str) -> Result<File, String> {
    File::options().read(true).write(true).open(path).map_err(|error| format!("{path}: {error}"))
}

fn say(line: &str) -> Result<(), String> {
    let mut out = std::io::stdout();
    writeln!(out, "{line}").and_then(|()| out.flush()).map_err(|error| error.to_string())
}

fn hold(path: &str, lock: Lock, child: Child) -> Result<(), String> {
    let file = open(path)?;
    let taken = match lock {
        Lock::Exclusive => hardwood_probes::try_lock(&file),
        Lock::Shared => hardwood_probes::try_lock_shared(&file),
    };
    match taken {
        Ok(true) => {}
        Ok(false) => return Err(format!("{path} is locked by another open")),
        Err(error) => return Err(format!("{path}: {error}")),
    }
    say("held")?;
    // The child has this process's input and output, so it says `lingering` to whoever started this one, and
    // hears from them once this one is gone.
    let _child = match child {
        Child::None => None,
        Child::Apart => Some(lingerer()?),
        Child::Inheriting => {
            inherited(&file)?;
            Some(lingerer()?)
        }
    };
    // Until it is killed, with the lock held by the open above.
    loop {
        std::thread::park();
    }
}

fn lingerer() -> Result<std::process::Child, String> {
    let this = std::env::current_exe().map_err(|error| error.to_string())?;
    Command::new(this).arg("linger").spawn().map_err(|error| format!("the child was not started: {error}"))
}

#[cfg(unix)]
fn inherited(file: &File) -> Result<(), String> {
    hardwood_probes::let_children_inherit(file).map_err(|error| error.to_string())
}

#[cfg(not(unix))]
fn inherited(_: &File) -> Result<(), String> {
    Err("a child that inherits the descriptor is a probe of Unix".into())
}

/// The first byte of the file at `path`, read through a map of it each time a line comes.
fn map(path: &str) -> Result<(), String> {
    let file = open(path)?;
    #[cfg(unix)]
    let first = {
        let map = hardwood_probes::maps::Map::of(&file, 1).map_err(|error| format!("{path}: {error}"))?;
        move || map.byte(0)
    };
    #[cfg(windows)]
    let first = {
        let view = hardwood_probes::views::View::of(&file, 1).map_err(|error| format!("{path}: {error}"))?;
        move || view.read(0, 1)[0]
    };
    // The file is closed, and the map is what is left of it in this process.
    drop(file);
    say("mapped")?;
    for line in std::io::stdin().lock().lines() {
        line.map_err(|error| error.to_string())?;
        say(&first().to_string())?;
    }
    Ok(())
}

fn order(dir: &str, rounds: u64) -> Result<(), String> {
    use hardwood_kernel::system::System as _;
    let mut directory =
        hardwood_sys::Directory::open(std::path::Path::new(dir)).map_err(|error| format!("{dir}: {error}"))?;
    let words = directory.shared(8).map_err(|fault| format!("{dir}: {fault:?}"))?;
    let seen = hardwood_probes::ordered::side(&words, 4, 3, rounds);
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for value in seen {
        writeln!(out, "{value}").map_err(|error| error.to_string())?;
    }
    out.flush().map_err(|error| error.to_string())
}

fn linger() -> Result<(), String> {
    say("lingering")?;
    for line in std::io::stdin().lock().lines() {
        line.map_err(|error| error.to_string())?;
        say("here")?;
    }
    Ok(())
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
