//! A record: one reading, as the file in `records/` that a claim is held by.

use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::conditions::Conditions;

/// A reading and everything needed to weigh it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The claim it is a reading for, as `xtask/src/claims.rs` names it. The file is named for it.
    pub claim: String,
    /// The claim's sentence.
    pub says: String,
    /// The reading, as one sentence.
    pub reading: String,
    /// What is said of how it was read, a name and what it was, in the order they are written.
    pub rows: Vec<(String, String)>,
    /// What the reading shows and what it does not.
    pub shows: String,
}

impl Record {
    /// A record of `reading` for `claim`, with what every record says of how it was read: what was timed, by
    /// which program and command, at which commit, on what machine and system, under what load, and when.
    pub fn new(
        claim: &str,
        says: &str,
        reading: &str,
        timed: &str,
        command: &str,
        conditions: &Conditions,
        shows: &str,
    ) -> Record {
        let row = |name: &str, what: &str| (name.to_string(), what.to_string());
        Record {
            claim: claim.to_string(),
            says: says.to_string(),
            reading: reading.to_string(),
            rows: vec![
                row("What was timed", timed),
                row("Program", "`hardwood-measure`, in `crates/measure`"),
                row("Command", &format!("`{command}`")),
                row("Commit", &conditions.commit),
                row("Machine", &conditions.machine),
                row("System", &conditions.system),
                row("Load", &conditions.load_said()),
                row("Read", &conditions.day),
            ],
            shows: shows.to_string(),
        }
    }

    /// Add a row after the one named `after`, or at the end if there is none of that name.
    pub fn with(mut self, after: &str, name: &str, what: &str) -> Record {
        let at = self.rows.iter().position(|(row, _)| row == after).map_or(self.rows.len(), |at| at + 1);
        self.rows.insert(at, (name.to_string(), what.to_string()));
        self
    }

    /// The record as the file holds it.
    pub fn markdown(&self) -> String {
        let mut text =
            format!("# {}\n\n{}\n\n**Reading: {}**\n\n| | |\n| --- | --- |\n", self.claim, self.says, self.reading);
        for (name, what) in &self.rows {
            text.push_str(&format!("| {name} | {} |\n", what.replace('|', "\\|").replace('\n', " ")));
        }
        text.push_str(&format!("\n{}\n", self.shows.trim()));
        text
    }

    /// Write the record into `records/` of the repository at `repository`, and say where.
    pub fn write(&self, repository: &Path) -> io::Result<PathBuf> {
        let records = repository.join("records");
        fs::create_dir_all(&records)?;
        let path = records.join(format!("{}.md", self.claim));
        fs::write(&path, self.markdown())?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conditions() -> Conditions {
        Conditions {
            machine: "Apple M1 Pro, MacBookPro18,3".to_string(),
            system: "macOS 26.3 (25D125)".to_string(),
            cores: 10,
            load: Some([0.9, 1.1, 1.3]),
            commit: "`abc1234`".to_string(),
            changed: false,
            day: "2026-12-01".to_string(),
        }
    }

    fn record() -> Record {
        Record::new(
            "os.example.macos",
            "On macOS, a thing costs what is read here.",
            "the thing took 1.00 ms at the median of 200.",
            "One thing, from before it to after it",
            "cargo run --release -p hardwood-measure -- example --record",
            &conditions(),
            "What one machine did on one day.\n",
        )
    }

    #[test]
    fn a_record_is_the_claim_its_sentence_the_reading_and_how_it_was_read() {
        assert_eq!(
            record().markdown(),
            "# os.example.macos\n\n\
             On macOS, a thing costs what is read here.\n\n\
             **Reading: the thing took 1.00 ms at the median of 200.**\n\n\
             | | |\n| --- | --- |\n\
             | What was timed | One thing, from before it to after it |\n\
             | Program | `hardwood-measure`, in `crates/measure` |\n\
             | Command | `cargo run --release -p hardwood-measure -- example --record` |\n\
             | Commit | `abc1234` |\n\
             | Machine | Apple M1 Pro, MacBookPro18,3 |\n\
             | System | macOS 26.3 (25D125) |\n\
             | Load | 0.90, 1.10, 1.30 over the last 1, 5 and 15 minutes, on 10 cores |\n\
             | Read | 2026-12-01 |\n\
             \nWhat one machine did on one day.\n"
        );
    }

    #[test]
    fn a_row_of_its_own_goes_after_the_one_it_names_or_last() {
        let record = record().with("System", "Volume", "/dev/disk3s5 (apfs)").with("Nothing", "Rounds", "200 | each");
        let names: Vec<&str> = record.rows.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names[5..], ["System", "Volume", "Load", "Read", "Rounds"]);
        assert!(record.markdown().contains("| Rounds | 200 \\| each |\n"));
    }
}
