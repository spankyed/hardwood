//! Take a reading and, when asked and the machine is quiet, write its record.
//!
//! `hardwood-measure <reading> [--record] [--loaded]`
//!
//! Without `--record` the reading is printed and nothing is kept. With it, the record is written into `records/`
//! unless the machine is loaded and the reading is one that is timed, since a time taken then is not worth
//! keeping. `--loaded` writes it anyway; the record says what the load was either way. A reading that is counted
//! and not timed is recorded whatever the load. A record is never written from a debug build, nor from a repository
//! with changes that are not committed: commit the program, take the reading, then commit the record.
//!
//! Readings:
//! - `sync-cost` (macOS): what each of the three ways to sync a file costs after a small write.
//! - `durable-commit` (Unix): a small durable commit on LMDB as elmdb v2 makes one, alone and from four processes.
//! - `point-read`, `range-count`, `drop-index` (Unix): a point read, a count over a range and emptying an index,
//!   on LMDB as elmdb v2 uses it.
//! - `journal-volume`: what a commit puts in the journal against what it makes the data file write, counted from
//!   the trace.
//! - `step` (Unix): an apack-state step of three nested units and ten handlers, lowered to what elmdb v2 asks of
//!   LMDB.
//! - `streamed-reply` (Unix): a reply streamed into a message, as the app writes one and as an append, lowered
//!   likewise.
//! - `page-size` (Unix): what a page of 4, 8 and 16 KiB does to the trace's file, counted, and what writing and
//!   syncing a commit's pages at each size costs, timed with the pages scattered and with them in one run.
//! - `speed-reads`, `speed-durable-commit`, `speed-step-and-reply-durable`, `speed-step-and-reply-unsynced` (Unix):
//!   the door read beside LMDB for what `point-read` and `range-count`, `durable-commit`, and `step` and
//!   `streamed-reply` read of LMDB alone, for the speed claims of stage 5's gate. The last two are one run, each
//!   holding its own three of the six figures. A record of one is written only if the claim holds.
//! - `all`: every one of those that is a reading of this system, one after another, under one set of conditions.

mod durable_commit;
mod journal_volume;
mod page_size;
mod reads;
mod speed;
mod step;
mod streamed_reply;
mod sync_cost;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use hardwood_measure::conditions::Conditions;

const USAGE: &str = "hardwood-measure <reading> [--record] [--loaded]

  sync-cost        macOS: fsync, F_BARRIERFSYNC and F_FULLFSYNC after a 4 KiB write
  durable-commit   Unix: a small durable commit on LMDB as elmdb v2 makes one, alone and from four processes
  point-read       Unix: a point read on LMDB among keys that share a long prefix
  range-count      Unix: a count over a range on LMDB
  drop-index       Unix: emptying a large index on LMDB
  journal-volume   a commit's journal record against the pages it writes, counted from the trace
  step             Unix: an apack-state step of three nested units and ten handlers, as elmdb v2 puts it
  streamed-reply   Unix: a reply of 240 flushes, as the app writes one and appended to, as elmdb v2 puts it
  page-size        Unix: the trace's file at 4, 8 and 16 KiB pages, and what a commit's pages cost at each
  speed-reads           Unix: a point read, a count and a scan on the door beside LMDB
  speed-durable-commit  Unix: a small durable commit on the door beside LMDB, alone and from four processes
  speed-step-and-reply-durable   Unix: the step and the streamed reply made durable, the door beside LMDB
  speed-step-and-reply-unsynced  Unix: the same run, held by what nothing synced may take
  all              every reading above that is of this system, one after another";

/// How a reading that is not of this system begins what it says, so that `all` passes over it.
const NOT_HERE: &str = "not a reading of this system: ";

/// A reading: what takes it, given the repository, the command that was run and the conditions.
type Reading = fn(&Path, &str, &Conditions) -> Result<hardwood_measure::record::Record, String>;

/// Whether a reading is of time, which a loaded machine spoils, or of a count, which it does not.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Timed,
    Counted,
}

/// Every reading by name, in the order `all` takes them.
const READINGS: [(&str, Kind, Reading); 13] = [
    ("sync-cost", Kind::Timed, sync_cost::read),
    ("durable-commit", Kind::Timed, durable_commit::read),
    ("point-read", Kind::Timed, reads::point_read),
    ("range-count", Kind::Timed, reads::range_count),
    ("drop-index", Kind::Timed, reads::drop_index),
    ("journal-volume", Kind::Counted, journal_volume::read),
    ("step", Kind::Timed, step::read),
    ("streamed-reply", Kind::Timed, streamed_reply::read),
    ("page-size", Kind::Timed, page_size::read),
    ("speed-reads", Kind::Timed, speed::reads),
    ("speed-durable-commit", Kind::Timed, speed::durable_commit),
    ("speed-step-and-reply-durable", Kind::Timed, speed::step_and_reply_durable),
    ("speed-step-and-reply-unsynced", Kind::Timed, speed::step_and_reply_unsynced),
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [worker, dir] = args.iter().map(String::as_str).collect::<Vec<_>>().as_slice()
        && *worker == durable_commit::WORKER
    {
        return match durable_commit::work(Path::new(dir)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(problem) => {
                eprintln!("{problem}");
                ExitCode::FAILURE
            }
        };
    }
    let (flags, readings): (Vec<&str>, Vec<&str>) =
        args.iter().map(String::as_str).partition(|arg| arg.starts_with("--"));
    let (record, loaded) = (flags.contains(&"--record"), flags.contains(&"--loaded"));
    let [reading] = readings.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if flags.iter().any(|flag| !["--record", "--loaded"].contains(flag)) {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }

    let chosen: Vec<(&str, Kind, Reading)> = match *reading {
        "all" => READINGS.to_vec(),
        name => READINGS.iter().copied().filter(|(reading, _, _)| *reading == name).collect(),
    };
    if chosen.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let timed = chosen.iter().any(|(_, kind, _)| *kind == Kind::Timed);

    let repository = repository();
    let conditions = Conditions::read(&repository);
    eprintln!(
        "machine  {}\nsystem   {}\nload     {}\ncommit   {}",
        conditions.machine,
        conditions.system,
        conditions.load_said(),
        conditions.commit
    );
    if record && cfg!(debug_assertions) {
        eprintln!(
            "\nthis is a debug build: a reading from it is not what the program costs. Run it with `--release`. Nothing was read."
        );
        return ExitCode::FAILURE;
    }
    if record && conditions.changed {
        eprintln!(
            "\nthe repository has changes that are not committed: the reading would be of a program no commit holds. Nothing was read."
        );
        return ExitCode::FAILURE;
    }
    if record && timed && !loaded && !conditions.quiet() {
        eprintln!("\nthe machine is loaded: a time taken now is not worth keeping. Nothing was read.");
        return ExitCode::FAILURE;
    }

    // What was run, not what should have been: a debug build says so.
    let profile = if cfg!(debug_assertions) { "" } else { "--release " };
    let flags = if flags.is_empty() { String::new() } else { format!(" {}", flags.join(" ")) };
    let mut failed = Vec::new();
    for (name, _, take) in chosen {
        // Under `all` the command that was run is `all`, whichever reading this is.
        let ran = if *reading == "all" { "all" } else { name };
        let command = format!("cargo run {profile}-p hardwood-measure -- {ran}{flags}");
        match take(&repository, &command, &conditions) {
            Ok(taken) => {
                println!("\n{}", taken.markdown());
                if record {
                    match taken.write(&repository) {
                        Ok(path) => eprintln!("written to {}", path.display()),
                        Err(error) => {
                            eprintln!("the record of {name} was not written: {error}");
                            failed.push(name);
                        }
                    }
                }
            }
            Err(problem) if *reading == "all" && problem.starts_with(NOT_HERE) => eprintln!("\n{name}: {problem}"),
            Err(problem) => {
                eprintln!("\n{name}: {problem}");
                failed.push(name);
            }
        }
    }
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        eprintln!("\nfailed: {}", failed.join(", "));
        ExitCode::FAILURE
    }
}

/// The repository: two directories above this crate.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the crate sits in the repository")
}
