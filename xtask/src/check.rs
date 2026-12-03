//! Everything, in one run: what CI runs and nothing else.

use std::path::Path;
use std::process::Command;

use crate::{Outcome, claims, layers, ledger, rows};

/// Run every part, each to its end, and say which failed.
pub fn all(root: &Path) -> Outcome {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let run = |args: &[&str], env: &[(&str, &str)]| -> Outcome {
        let status = Command::new(&cargo).args(args).envs(env.iter().copied()).current_dir(root).status();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(vec![format!("`cargo {}` failed: {status}", args.join(" "))]),
            Err(error) => Err(vec![format!("`cargo {}` did not start: {error}", args.join(" "))]),
        }
    };

    type Part<'a> = (&'static str, Box<dyn Fn() -> Outcome + 'a>);
    let parts: [Part; 7] = [
        ("layers", Box::new(|| layers::check(root, layers::LAYERS))),
        ("claims", Box::new(|| ledger::check(root, &claims::LEDGER))),
        ("rows", Box::new(|| rows::check(root))),
        ("format", Box::new(|| run(&["fmt", "--all", "--check"], &[]))),
        ("lints", Box::new(|| run(&["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"], &[]))),
        ("tests", Box::new(|| run(&["test", "--workspace"], &[]))),
        ("docs", Box::new(|| run(&["doc", "--workspace", "--no-deps"], &[("RUSTDOCFLAGS", "-D warnings")]))),
    ];

    let mut failed = Vec::new();
    for (name, part) in parts {
        eprintln!("--- {name}");
        if let Err(problems) = part() {
            for problem in &problems {
                eprintln!("{problem}");
            }
            failed.push(name);
        }
    }
    if failed.is_empty() {
        eprintln!("--- all of it holds");
        Ok(())
    } else {
        Err(vec![format!("--- failed: {}", failed.join(", "))])
    }
}
