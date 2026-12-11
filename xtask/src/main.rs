//! What this repository holds itself to, as one program: `cargo xtask <task>`.
//!
//! `check` is everything, and is all that CI runs, so a change that passes here passes there. The other tasks are
//! its parts and what writes the files it compares. Nothing here has a dependency: it builds from a clean checkout
//! with no network.

mod check;
mod claims;
mod layers;
mod ledger;
mod listed;
mod mutants;
mod rows;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
cargo xtask <task>

  check            everything below, then format, lints, tests and docs: what CI runs, in sum
  check --except-models
                   check without hardwood-models' tests, which CI runs apart and only where they can change
  layers           each crate is listed in xtask/src/layers.rs and sees and depends on only what it says
  claims           the ledger in xtask/src/claims.rs is sound, and docs/claims.md is what it and the tree give
  claims --write   write docs/claims.md
  rows             no document has a row, a decision or an entry twice, nor a conflict's marks
  listed           every test file of a crate with autotests off is compiled: named by one of its [[test]] targets
  gate <stage>     what stage <stage>'s gate still needs";

/// What a task found wrong: nothing, or each problem as a line.
type Outcome = Result<(), Vec<String>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = root();
    let outcome = match args.as_slice() {
        ["check"] => check::all(&root, false),
        ["check", "--except-models"] => check::all(&root, true),
        ["layers"] => layers::check(&root, layers::LAYERS),
        ["claims"] => ledger::check(&root, &claims::LEDGER),
        ["claims", "--write"] => ledger::write(&root, &claims::LEDGER),
        ["rows"] => rows::check(&root),
        ["listed"] => listed::check(&root),
        ["gate", stage] => match stage.parse() {
            Ok(stage) => ledger::gate(&root, &claims::LEDGER, stage),
            Err(_) => Err(vec![format!("`{stage}` is not a stage number")]),
        },
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(problems) => {
            for problem in problems {
                eprintln!("{problem}");
            }
            ExitCode::FAILURE
        }
    }
}

/// The repository: where this crate's directory sits.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask is a directory of the repository").to_path_buf()
}
