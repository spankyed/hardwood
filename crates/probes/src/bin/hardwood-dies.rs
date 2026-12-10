//! The kernel on the real system, as the processes of `tests/kill.rs`: one that is killed at a step, and others
//! that wait on it. Each says what it has done, a line at a time, as soon as it has done it.
//!
//! `hardwood-dies life <dir> <n>` opens the database in `<dir>` (made if there is none, recovered if it needs it),
//! commits a small transaction, one larger than a journal record, and a small one, checkpoints and syncs, saying
//! `acked <keys>` after each commit, and is killed at its call of the system numbered `n` if it makes that
//! many. It says `done <calls>` if it does not die.
//! `hardwood-dies commit <dir>` opens the database, says `ready`, and once it reads a line commits one small
//! transaction, waiting for the writer lock if another holds it, and says `acked <key>`.
//! `hardwood-dies hear <dir>` opens the database, says `ready`, and once it reads a line waits for a commit after
//! the newest it knew of, and says `heard`.
//! `hardwood-dies together <dir> <rounds>` opens the database, commits one small transaction, saying `acked <key>`, and
//! closes it, so many times, saying `ready` before the first once it reads a line.
//! `hardwood-dies verify <dir>` opens the database and says `rows <n>` if its rows are the keys 0 to n - 1, and
//! each transaction's whole; it fails otherwise.
//!
//! The rows are in the tree `k`, under each key's number big-endian: a small transaction's value is `small`, and a
//! large one puts three keys of 400 KiB each.

use std::io::{BufRead as _, Write as _};
use std::ops::Bound;
use std::path::Path;
use std::process::ExitCode;

use hardwood_format::file::Header;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::{At, Db};
use hardwood_probes::dying::{Calls, Dying};
use hardwood_sys::Directory;

const WHICH: [u8; 16] = *b"killed each step";
const TREE: &[u8] = b"k";
const LARGE: usize = 400 << 10;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["life", dir, n] => match n.parse() {
            Ok(n) => life(Path::new(dir), n),
            Err(_) => Err("the call to die at is a number".into()),
        },
        ["commit", dir] => commit(Path::new(dir)),
        ["hear", dir] => hear(Path::new(dir)),
        ["together", dir, rounds] => match rounds.parse() {
            Ok(rounds) => together(Path::new(dir), rounds),
            Err(_) => Err("how many rounds is a number".into()),
        },
        ["verify", dir] => verify(Path::new(dir)),
        _ => {
            Err("hardwood-dies life <dir> <n> | commit <dir> | hear <dir> | together <dir> <rounds> | verify <dir>"
                .into())
        }
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem}");
            ExitCode::FAILURE
        }
    }
}

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn told() -> Result<(), String> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).map_err(|error| error.to_string())?;
    Ok(())
}

fn kernel(error: Error) -> String {
    format!("{error:?}")
}

/// The database in `dir`, opened over `system`: made if its data file has no header, opened otherwise.
fn attach<S: System>(dir: &Path, system: S) -> Result<Hold<S>, String> {
    let header =
        std::fs::read(dir.join("data")).ok().and_then(|bytes| Header::from_bytes(bytes.get(..Header::BYTES)?).ok());
    match header {
        Some(header) => Hold::open(system, header.database(), LEAST).map_err(kernel),
        None => Hold::make(system, Header::PAGE, WHICH, LEAST, 1).map_err(kernel),
    }
}

fn directory(dir: &Path) -> Result<Directory, String> {
    Directory::open(dir).map_err(|error| format!("{}: {error}", dir.display()))
}

/// Put `values` values of `len` bytes under the next keys, in one transaction, and say which.
fn put<S: System>(hold: &mut Hold<S>, values: u64, len: usize) -> Result<(), String> {
    let (_, first) = hold
        .transact(|db: &mut Db<S::File>| {
            let first = match db.count(At::Writing, TREE, &ALL) {
                Err(hardwood_kernel::tree::Error::NoSuchTree) => 0,
                count => count?,
            };
            for key in first..first + values {
                let value = if len == 0 { b"small".to_vec() } else { vec![key as u8; len] };
                db.put(TREE, &key.to_be_bytes(), &value)?;
            }
            Ok(first)
        })
        .map_err(kernel)?;
    let keys: Vec<String> = (first..first + values).map(|key| key.to_string()).collect();
    say(&format!("acked {}", keys.join(" ")));
    Ok(())
}

fn life(dir: &Path, dies_at: u64) -> Result<(), String> {
    let calls = Calls::new(dies_at);
    let mut hold = attach(dir, Dying::new(directory(dir)?, std::sync::Arc::clone(&calls)))?;
    put(&mut hold, 1, 0)?;
    put(&mut hold, 3, LARGE)?;
    put(&mut hold, 1, 0)?;
    hold.checkpoint().map_err(kernel)?;
    hold.sync().map_err(kernel)?;
    drop(hold);
    say(&format!("done {}", calls.made()));
    Ok(())
}

fn commit(dir: &Path) -> Result<(), String> {
    let mut hold = attach(dir, directory(dir)?)?;
    say("ready");
    told()?;
    put(&mut hold, 1, 0)
}

fn hear(dir: &Path) -> Result<(), String> {
    let mut hold = attach(dir, directory(dir)?)?;
    let knew = hold.lock_file().committed();
    say("ready");
    told()?;
    hold.wait_for(knew, u64::MAX).map_err(kernel)?;
    say("heard");
    Ok(())
}

fn together(dir: &Path, rounds: u64) -> Result<(), String> {
    say("ready");
    told()?;
    for round in 0..rounds {
        let mut hold = attach(dir, directory(dir)?).map_err(|failed| format!("round {round}: {failed}"))?;
        put(&mut hold, 1, 0).map_err(|failed| format!("round {round}: {failed}"))?;
    }
    Ok(())
}

fn verify(dir: &Path) -> Result<(), String> {
    let mut hold = attach(dir, directory(dir)?)?;
    // It may have joined: on Windows a lock of a process that was killed is let go some time after, and is there
    // meanwhile as a live one's is.
    hold.catch_up().map_err(kernel)?;
    let rows = match hold.tree().scan(At::Newest, TREE, &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Vec::new(),
        rows => rows.map_err(|error| format!("{error:?}"))?,
    };
    let mut large = 0;
    for (at, (key, value)) in rows.iter().enumerate() {
        if key.as_slice() != (at as u64).to_be_bytes() {
            return Err(format!("row {at} is under {key:?}: a key is missing"));
        }
        match value.len() {
            LARGE if value.iter().all(|byte| *byte == at as u8) => large += 1,
            5 if value == b"small" => {
                if large % 3 != 0 {
                    return Err(format!("a large transaction before row {at} is not whole"));
                }
            }
            other => return Err(format!("row {at} holds {other} bytes that no transaction wrote")),
        }
    }
    if large % 3 != 0 {
        return Err("the last large transaction is not whole".into());
    }
    say(&format!("rows {}", rows.len()));
    Ok(())
}
