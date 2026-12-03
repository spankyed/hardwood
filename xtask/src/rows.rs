//! What a merge leaves twice in the documents.
//!
//! Two branches that each add a row to one table conflict, and a merge that keeps both sides keeps what they share
//! twice, or leaves the marks of the conflict. Neither is seen in a diff of one branch, and a row there twice is
//! two rules once one of them is changed.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::Outcome;

/// Every document under `docs/`, and the two at the root.
pub fn check(root: &Path) -> Outcome {
    let mut problems = Vec::new();
    let mut files = vec![root.join("README.md"), root.join("CLAUDE.md")];
    match fs::read_dir(root.join("docs")) {
        Ok(entries) => files.extend(entries.flatten().map(|entry| entry.path())),
        Err(error) => problems.push(format!("docs: {error}")),
    }
    files.retain(|file| file.extension().is_some_and(|extension| extension == "md"));
    files.sort();
    for file in files {
        let name = file.strip_prefix(root).unwrap_or(&file).display().to_string();
        match fs::read_to_string(&file) {
            Ok(text) => problems.extend(doubled(&text).into_iter().map(|problem| format!("{name}:{problem}"))),
            Err(error) => problems.push(format!("{name}: {error}")),
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

/// What is there twice: a row of a table; a decision, whatever the rest of its row says; a list's entry by its bold
/// title; and a conflict's marks. Each as its line's number and what it is.
fn doubled(text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut fenced = false;
    // Of the table that is open: its rows, and whether its first column is of decisions.
    let mut rows: BTreeMap<String, usize> = BTreeMap::new();
    let (mut in_table, mut decisions) = (false, false);
    let mut titles: BTreeMap<String, usize> = BTreeMap::new();
    for (at, line) in text.lines().enumerate().map(|(at, line)| (at + 1, line)) {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        if ["<<<<<<< ", ">>>>>>> "].iter().any(|mark| line.starts_with(mark)) || line == "=======" {
            problems.push(format!("{at}: a conflict's mark"));
        }
        if fenced {
            continue;
        }
        if line.starts_with('#') {
            titles.clear();
        }
        if !line.starts_with('|') {
            in_table = false;
        } else if !in_table {
            in_table = true;
            decisions = first_cell(line) == "Decision";
            rows.clear();
        } else if !line.starts_with("| -") && !line.starts_with("|-") {
            let row = if decisions { undated(first_cell(line)) } else { line };
            if let Some(first) = rows.insert(row.to_string(), at) {
                problems.push(format!("{at}: the row of line {first} again: {}", start(line)));
            }
        }
        if let Some(title) = line.strip_prefix("- **").and_then(|rest| rest.split("**").next())
            && let Some(first) = titles.insert(title.to_string(), at)
        {
            problems.push(format!("{at}: the entry of line {first} again: {}", start(line)));
        }
    }
    problems
}

/// A row's first cell.
fn first_cell(row: &str) -> &str {
    row.trim_start_matches('|').split(" | ").next().unwrap_or_default().trim()
}

/// A decision without the date and the history in brackets after it.
fn undated(decision: &str) -> &str {
    decision.split(" (20").next().unwrap_or(decision)
}

fn start(line: &str) -> String {
    line.chars().take(90).collect()
}

#[cfg(test)]
mod tests {
    use super::doubled;

    fn lines(text: &str) -> Vec<String> {
        doubled(text).iter().map(|problem| problem.split(':').next().unwrap_or_default().to_string()).collect()
    }

    #[test]
    fn a_row_there_twice_in_one_table_is_found_wherever_the_copies_are() {
        assert_eq!(lines("| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n| 1 | 2 |\n"), ["5"]);
        assert!(lines("| A | B |\n| --- | --- |\n| 1 | 2 |\n| 1 | 3 |\n").is_empty(), "the first cell alone");
        assert!(lines("| A |\n| --- |\n| 1 |\n\ntext\n\n| A |\n| --- |\n| 1 |\n").is_empty(), "two tables");
    }

    #[test]
    fn a_decision_there_twice_is_found_though_its_copies_differ() {
        let row = |rest: &str| format!("| One thing is done (2026-12-02; before) | {rest} | x |\n");
        let table = "| Decision | Why | What would walk it back |\n| --- | --- | --- |\n";
        assert_eq!(lines(&format!("{table}{}{}", row("old"), row("new"))), ["4"]);
        let other = "| One thing is done (2026-12-03) | later | x |\n";
        assert_eq!(lines(&format!("{table}{}{other}", row("old"))), ["4"], "dated otherwise");
        assert!(lines(&format!("{table}{}| Another (2026-12-02) | old | x |\n", row("old"))).is_empty());
    }

    #[test]
    fn an_entry_there_twice_under_one_heading_is_found_by_its_title() {
        assert_eq!(lines("## Owed\n- **A.** one\n- **B.** two\n- **A.** other words\n"), ["4"]);
        assert!(lines("## One\n- **A.** one\n## Two\n- **A.** one\n").is_empty());
    }

    #[test]
    fn a_conflict_s_marks_are_found_and_what_is_fenced_is_not_read_for_rows() {
        assert_eq!(lines("<<<<<<< HEAD\na\n=======\nb\n>>>>>>> other\n"), ["1", "3", "5"]);
        assert!(lines("```\n| A |\n| - |\n| 1 |\n| 1 |\n```\n").is_empty());
    }
}
