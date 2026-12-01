//! The mutants a run missed, and the ones that are let stand: the part of a gate that is not a claim.
//!
//! From stage 1 on a gate is passed only if every mutant of the format and the kernel that the checks missed is
//! either killed or written down with why it may stand (`docs/plan.md`, "How a gate is passed"). Running the
//! mutants takes hours and is the nightly tier's. What can be known here without running anything is whether the
//! two files that record it agree:
//!
//! - `mutants/missed.txt` is what the last whole run missed or timed out on. It is written from that run's
//!   output and never by hand. Its first two lines say the commit that was mutated and the run; then one mutant
//!   a line, sorted.
//! - `mutants/let-stand.txt` is written by hand: each mutant that may stand, and under it why.
//!
//! A mutant is named as `cargo-mutants` names it with the line and column taken out, so that a name does not go
//! stale when lines move: `crates/kernel/src/tree.rs: replace < with <= in Db<F>::evened`.
//!
//! What is held: every mutant missed has an entry; every entry is of a mutant that was missed, so that one which
//! no longer survives is taken off; every entry says why; both files are in order; and the commit that was
//! mutated is one this commit comes after.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::Outcome;

const LET_STAND: &str = "mutants/let-stand.txt";
const MISSED: &str = "mutants/missed.txt";

/// What a run missed: the commit it mutated, and each mutant.
#[derive(Debug, PartialEq, Eq)]
pub struct Missed {
    pub commit: String,
    pub mutants: Vec<String>,
}

/// Read `mutants/missed.txt`: `commit: <hash>`, `run: <which>`, then a mutant a line.
pub fn missed(text: &str) -> Result<Missed, Vec<String>> {
    let mut problems = Vec::new();
    let mut lines = text.lines();
    let mut header = |name: &str| match lines.next().and_then(|line| line.strip_prefix(name)).map(str::trim) {
        Some(said) if !said.is_empty() => said.to_string(),
        _ => {
            problems.push(format!("{MISSED}: its first two lines are `commit: <hash>` and `run: <which>`"));
            String::new()
        }
    };
    let (commit, _run) = (header("commit:"), header("run:"));
    let mutants: Vec<String> = lines.map(str::trim_end).filter(|line| !line.is_empty()).map(str::to_string).collect();
    if let Some(indented) = mutants.iter().find(|line| line.starts_with(char::is_whitespace) || line.starts_with('#')) {
        problems.push(format!("{MISSED}: `{indented}` is not a mutant's name: the file is written from a run"));
    }
    if !mutants.is_sorted() || mutants.windows(2).any(|pair| pair[0] == pair[1]) {
        problems.push(format!("{MISSED}: its mutants are not in order, each once"));
    }
    if problems.is_empty() { Ok(Missed { commit, mutants }) } else { Err(problems) }
}

/// Read `mutants/let-stand.txt`: each entry a mutant's name on a line of its own and, indented under it, why it
/// may stand, the first of those lines beginning `why: `. Lines beginning `#` are comments.
pub fn let_stand(text: &str) -> Result<Vec<String>, Vec<String>> {
    let mut problems = Vec::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in text.lines().map(str::trim_end).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if !line.starts_with(char::is_whitespace) {
            entries.push((line.to_string(), String::new()));
            continue;
        }
        match entries.last_mut() {
            None => problems.push(format!("{LET_STAND}: `{}` is under no mutant", line.trim())),
            Some((name, why)) if why.is_empty() => match line.trim().strip_prefix("why:").map(str::trim) {
                Some(said) if !said.is_empty() => *why = said.to_string(),
                _ => problems.push(format!("{LET_STAND}: under `{name}` the first line does not begin `why: `")),
            },
            Some((_, why)) => {
                why.push(' ');
                why.push_str(line.trim());
            }
        }
    }
    for (name, why) in &entries {
        if why.is_empty() {
            problems.push(format!("{LET_STAND}: `{name}` is let stand and nothing says why"));
        }
    }
    let names: Vec<String> = entries.into_iter().map(|(name, _)| name).collect();
    if !names.is_sorted() || names.windows(2).any(|pair| pair[0] == pair[1]) {
        problems.push(format!("{LET_STAND}: its entries are not in order, each once"));
    }
    if problems.is_empty() { Ok(names) } else { Err(problems) }
}

/// Everything that keeps the two from agreeing.
pub fn disagreements(missed: &Missed, let_stand: &[String]) -> Vec<String> {
    let (missed, stand): (BTreeSet<&String>, BTreeSet<&String>) =
        (missed.mutants.iter().collect(), let_stand.iter().collect());
    let killed_or_listed =
        missed.difference(&stand).map(|name| format!("missed, and neither killed nor let stand: {name}"));
    let stale = stand.difference(&missed).map(|name| format!("let stand, and the last run did not miss it: {name}"));
    killed_or_listed.chain(stale).collect()
}

/// Whether `commit` is one the commit checked out comes after.
fn is_before_this(root: &Path, commit: &str) -> bool {
    let asked = Command::new("git").current_dir(root).args(["merge-base", "--is-ancestor", commit, "HEAD"]).status();
    asked.is_ok_and(|status| status.success())
}

/// Hold the two files to each other. With `wanted`, a repository that has neither is refused: a gate from stage
/// 1 on needs a run to have been recorded. Without it, one that has neither has nothing to hold yet.
pub fn check(root: &Path, wanted: bool) -> Outcome {
    let read = |path: &str| fs::read_to_string(root.join(path)).ok();
    let (missed_text, stand_text) = match (read(MISSED), read(LET_STAND)) {
        (None, None) if !wanted => return Ok(()),
        (None, _) => {
            return Err(vec![format!(
                "{MISSED} is not there: no run of the mutants is recorded, and a gate from stage 1 on needs one"
            )]);
        }
        (Some(missed), stand) => (missed, stand.unwrap_or_default()),
    };
    let (missed, stand) = match (missed(&missed_text), let_stand(&stand_text)) {
        (Ok(missed), Ok(stand)) => (missed, stand),
        (missed, stand) => return Err(missed.err().into_iter().chain(stand.err()).flatten().collect()),
    };
    let mut problems = disagreements(&missed, &stand);
    if !is_before_this(root, &missed.commit) {
        problems
            .push(format!("{MISSED}: the commit it mutated, {}, is not one this commit comes after", missed.commit));
    }
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

#[cfg(test)]
mod tests {
    use super::{Missed, disagreements, let_stand, missed};

    const EVENED: &str = "crates/kernel/src/tree.rs: replace * with + in evened";
    const SETTLE: &str = "crates/kernel/src/tree.rs: replace / with * in Db<F>::settle (x2)";

    #[test]
    fn what_a_run_missed_is_its_commit_and_its_mutants_in_order() {
        let text = format!("commit: 6942747\nrun: 46661799076\n{EVENED}\n{SETTLE}\n");
        let read = missed(&text).expect("it is well made");
        assert_eq!(
            read,
            Missed { commit: "6942747".to_string(), mutants: vec![EVENED.to_string(), SETTLE.to_string()] }
        );
        assert_eq!(missed("commit: 6942747\nrun: 1\n").map(|missed| missed.mutants.len()), Ok(0));
        for unsound in [
            format!("{EVENED}\n"),
            format!("commit: 6942747\n{EVENED}\n"),
            format!("commit:\nrun: 1\n{EVENED}\n"),
            format!("commit: 6942747\nrun: 1\n{SETTLE}\n{EVENED}\n"),
            format!("commit: 6942747\nrun: 1\n{EVENED}\n{EVENED}\n"),
            format!("commit: 6942747\nrun: 1\n{EVENED}\n    why: by hand\n"),
        ] {
            assert!(missed(&unsound).is_err(), "{unsound:?}");
        }
    }

    #[test]
    fn a_mutant_is_let_stand_only_with_why() {
        let text = format!(
            "# Costs, not answers.\n\n{EVENED}\n    why: a page one cell fuller or emptier;\n    account.rs holds how full pages are.\n\n{SETTLE}\n    why: timeout\n"
        );
        assert_eq!(let_stand(&text), Ok(vec![EVENED.to_string(), SETTLE.to_string()]));
        assert_eq!(let_stand("# Nothing is let stand.\n"), Ok(Vec::new()));
        for unsound in [
            format!("{EVENED}\n"),
            format!("{EVENED}\n    why:\n"),
            format!("{EVENED}\n    because it is fine\n"),
            format!("    why: under nothing\n{EVENED}\n    why: a cost\n"),
            format!("{SETTLE}\n    why: a cost\n{EVENED}\n    why: a cost\n"),
            format!("{EVENED}\n    why: a cost\n{EVENED}\n    why: again\n"),
        ] {
            assert!(let_stand(&unsound).is_err(), "{unsound:?}");
        }
    }

    #[test]
    fn the_two_agree_when_each_missed_is_let_stand_and_nothing_else_is() {
        let run = |mutants: &[&str]| Missed {
            commit: String::new(),
            mutants: mutants.iter().map(|name| name.to_string()).collect(),
        };
        let stand = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(disagreements(&run(&[EVENED, SETTLE]), &stand(&[EVENED, SETTLE])), Vec::<String>::new());
        assert_eq!(disagreements(&run(&[]), &stand(&[])), Vec::<String>::new());
        // Missed and not written down: it is to be killed or let stand.
        let unlisted = disagreements(&run(&[EVENED, SETTLE]), &stand(&[EVENED]));
        assert!(
            unlisted.len() == 1
                && unlisted[0].contains("neither killed nor let stand")
                && unlisted[0].contains("settle")
        );
        // Written down and no longer missed: it comes off the list.
        let stale = disagreements(&run(&[EVENED]), &stand(&[EVENED, SETTLE]));
        assert!(stale.len() == 1 && stale[0].contains("did not miss it"), "{stale:?}");
    }
}
