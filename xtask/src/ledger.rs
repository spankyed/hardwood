//! The ledger: what the design claims, what each claim needs before a stage's gate is passed, and what in the tree
//! holds it.
//!
//! A claim says what it needs. What it has is never written down: it is found. A test, probe or fuzz target that
//! holds a claim carries a `// holds: <claim>` line, and where that file sits says what kind of evidence it is; a
//! reading is a file in `records/` named for its claim. So the ledger cannot say a claim is held when nothing holds
//! it, and removing the test that held it takes the claim back to open.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::{fs, io};

use crate::Outcome;

/// A kind of evidence, which is also where it lives.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Evidence {
    /// Every state of a small model of the protocol, visited.
    Model,
    /// The kernel itself on the simulated system, against the reference.
    Sim,
    /// A run on a real operating system: what the design assumes of one, or the kernel killed on one.
    Os,
    /// A fuzz target that has the claim as its property.
    Fuzz,
    /// Something a consumer needs, done on the door the way that consumer would do it.
    Exemplar,
    /// A reading, written down with the conditions it was read under.
    Record,
}

impl Evidence {
    const ALL: [Evidence; 6] =
        [Evidence::Model, Evidence::Sim, Evidence::Os, Evidence::Fuzz, Evidence::Exemplar, Evidence::Record];

    /// As a need reads in `docs/claims.md`.
    pub fn name(self) -> &'static str {
        match self {
            Evidence::Model => "a model",
            Evidence::Sim => "a simulation",
            Evidence::Os => "a run on the system",
            Evidence::Fuzz => "a fuzz target",
            Evidence::Exemplar => "an exemplar",
            Evidence::Record => "a record",
        }
    }

    /// The directory whose files are this kind of evidence.
    pub fn home(self) -> &'static str {
        match self {
            Evidence::Model => "crates/models/",
            Evidence::Sim => "crates/checks/",
            Evidence::Os => "crates/probes/",
            Evidence::Fuzz => "fuzz/",
            Evidence::Exemplar => "crates/exemplars/",
            Evidence::Record => "records/",
        }
    }
}

/// One kind of evidence a claim must have before the gate of stage `by` is passed.
pub struct Need {
    pub by: u8,
    pub evidence: Evidence,
}

/// Whether a claim is still made.
pub enum Standing {
    Open,
    /// No longer claimed, and why: kept so that what was once believed is on the record.
    #[allow(dead_code, reason = "nothing has been withdrawn yet")]
    Withdrawn(&'static str),
}

pub struct Claim {
    /// Lower-case words joined by `-`, grouped by `.`: `commit.durable-prefix`.
    pub id: &'static str,
    /// What holds, as one sentence a check could fail.
    pub says: &'static str,
    pub needs: &'static [Need],
    pub standing: Standing,
}

pub struct Ledger {
    /// The stage in progress. The gate of every stage before it is passed and must stay passed.
    pub working_on: u8,
    /// Each stage's name, by number.
    pub stages: &'static [&'static str],
    pub claims: &'static [Claim],
}

/// A `// holds:` line, or a file in `records/`.
#[derive(Debug, PartialEq, Eq)]
pub struct Mark {
    pub id: String,
    pub evidence: Evidence,
    /// From the repository's root, with `/` between its parts.
    pub path: String,
}

/// What the tree was found to hold.
#[derive(Default, Debug)]
pub struct Found {
    pub marks: Vec<Mark>,
    /// Marks that are not evidence of anything: outside every home, or naming nothing.
    pub strays: Vec<String>,
}

const MARK: &str = "// holds:";

impl Found {
    /// Every mark under `root`.
    pub fn read(root: &Path) -> io::Result<Found> {
        let mut found = Found::default();
        for scanned in ["crates", "fuzz"] {
            for path in files(root, scanned)? {
                if path.ends_with(".rs") {
                    found.source(&path, &fs::read_to_string(root.join(&path))?);
                }
            }
        }
        for path in files(root, "records")? {
            found.record(&path);
        }
        Ok(found)
    }

    /// The marks of one source file.
    fn source(&mut self, path: &str, text: &str) {
        for (number, line) in text.lines().enumerate() {
            let Some(id) = line.trim().strip_prefix(MARK) else { continue };
            let (id, at) = (id.trim(), format!("{path}:{}", number + 1));
            if id.is_empty() {
                self.strays.push(format!("{at}: a `{MARK}` line names no claim"));
                continue;
            }
            match Evidence::ALL.into_iter().find(|kind| *kind != Evidence::Record && path.starts_with(kind.home())) {
                Some(evidence) => self.marks.push(Mark { id: id.to_string(), evidence, path: path.to_string() }),
                None => self.strays.push(format!("{at}: `{id}` is marked held in a file that is no kind of evidence")),
            }
        }
    }

    /// A file of `records/`, named for the claim it is a reading for.
    fn record(&mut self, path: &str) {
        let name = path.strip_prefix(Evidence::Record.home()).unwrap_or(path);
        let id = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        self.marks.push(Mark { id: id.to_string(), evidence: Evidence::Record, path: path.to_string() });
    }

    /// The files that hold `claim` with `evidence`, in order, each once.
    fn held(&self, claim: &Claim, evidence: Evidence) -> Vec<&str> {
        let paths: BTreeSet<&str> = self
            .marks
            .iter()
            .filter(|mark| mark.id == claim.id && mark.evidence == evidence)
            .map(|mark| mark.path.as_str())
            .collect();
        paths.into_iter().collect()
    }
}

/// Every file under `root/dir`, as a path from `root`, in order. Nothing if `dir` is not there.
fn files(root: &Path, dir: &str) -> io::Result<Vec<String>> {
    let mut entries = match fs::read_dir(root.join(dir)) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    entries.sort_by_key(fs::DirEntry::file_name);
    let mut found = Vec::new();
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = format!("{dir}/{name}");
        if entry.file_type()?.is_dir() {
            if name != "target" {
                found.extend(files(root, &path)?);
            }
        } else {
            found.push(path);
        }
    }
    Ok(found)
}

/// Everything wrong with the ledger, and with the tree's marks against it.
pub fn problems(ledger: &Ledger, found: &Found) -> Vec<String> {
    let mut problems = found.strays.clone();
    let mut ids = BTreeSet::new();
    for claim in ledger.claims {
        let id = claim.id;
        let well_formed = id.split(['.', '-']).all(|word| {
            !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        });
        if !well_formed {
            problems.push(format!("`{id}`: an id is lower-case words joined by `-` and grouped by `.`"));
        }
        if !ids.insert(id) {
            problems.push(format!("`{id}` is in the ledger twice"));
        }
        if claim.says.trim().is_empty() {
            problems.push(format!("`{id}` says nothing"));
        }
        match claim.standing {
            Standing::Withdrawn(why) if why.trim().is_empty() => {
                problems.push(format!("`{id}` is withdrawn without saying why"));
            }
            Standing::Withdrawn(_) => {}
            Standing::Open if claim.needs.is_empty() => {
                problems.push(format!("`{id}` needs nothing, so nothing could show it false"));
            }
            Standing::Open => {}
        }
        let mut kinds = BTreeSet::new();
        for need in claim.needs {
            if usize::from(need.by) >= ledger.stages.len() {
                problems.push(format!("`{id}` needs {} by stage {}, which is no stage", need.evidence.name(), need.by));
            }
            if !kinds.insert(need.evidence) {
                problems.push(format!("`{id}` needs {} twice", need.evidence.name()));
            }
            let open = matches!(claim.standing, Standing::Open);
            if open && need.by < ledger.working_on && found.held(claim, need.evidence).is_empty() {
                problems.push(format!(
                    "stage {}'s gate is passed, and `{id}` has no {} in `{}`",
                    need.by,
                    need.evidence.name().split_once(' ').map_or("", |(_, noun)| noun),
                    need.evidence.home()
                ));
            }
        }
    }
    for mark in &found.marks {
        let Mark { id, evidence, path } = mark;
        match ledger.claims.iter().find(|claim| claim.id == id) {
            None => problems.push(format!("{path}: `{id}` is not a claim in xtask/src/claims.rs")),
            Some(Claim { standing: Standing::Withdrawn(_), .. }) => {
                problems.push(format!("{path}: `{id}` is withdrawn, and nothing holds a claim that is not made"));
            }
            Some(claim) if claim.needs.iter().all(|need| need.evidence != *evidence) => {
                problems.push(format!("{path}: `{id}` does not need {}; say so in the ledger first", evidence.name()));
            }
            Some(_) => {}
        }
    }
    problems
}

/// `docs/claims.md`: each stage's gate as the claims it needs held and what holds each.
pub fn render(ledger: &Ledger, found: &Found) -> String {
    let mut out = String::from(
        "# Claims\n\n\
         <!-- Written by `cargo xtask claims --write` from `xtask/src/claims.rs` and the `// holds:` lines in the \
         tree. `cargo xtask check` fails when this file is not what they give. -->\n\n\
         What the design says holds, by the stage whose gate needs it, and what in the tree holds each so far. \
         [repository.md](repository.md) says how a claim comes to be held; [plan.md](plan.md) says what each stage \
         builds.\n",
    );
    let _ = writeln!(out, "\nStage {} is in progress.", ledger.working_on);
    for (stage, name) in ledger.stages.iter().enumerate() {
        let mut rows = String::new();
        let (mut held, mut needed) = (0, 0);
        for claim in ledger.claims.iter().filter(|claim| matches!(claim.standing, Standing::Open)) {
            for need in claim.needs.iter().filter(|need| usize::from(need.by) == stage) {
                let by = found.held(claim, need.evidence);
                needed += 1;
                held += usize::from(!by.is_empty());
                let by = match by.as_slice() {
                    [] => "nothing yet".to_string(),
                    paths => paths.iter().map(|path| format!("`{path}`")).collect::<Vec<_>>().join(", "),
                };
                let _ = writeln!(rows, "| `{}` | {} | {} | {by} |", claim.id, cell(claim.says), need.evidence.name());
            }
        }
        if needed == 0 {
            continue;
        }
        let _ = write!(out, "\n## Stage {stage} · {name}\n\n{held} of {needed} held.\n\n");
        out.push_str("| Claim | Says | Needs | Held by |\n| --- | --- | --- | --- |\n");
        out.push_str(&rows);
    }
    let mut withdrawn = ledger.claims.iter().filter_map(|claim| match claim.standing {
        Standing::Withdrawn(why) => Some((claim, why)),
        Standing::Open => None,
    });
    if let Some(first) = withdrawn.next() {
        out.push_str("\n## Withdrawn\n\n| Claim | Said | Why it is not claimed |\n| --- | --- | --- |\n");
        for (claim, why) in std::iter::once(first).chain(withdrawn) {
            let _ = writeln!(out, "| `{}` | {} | {} |", claim.id, cell(claim.says), cell(why));
        }
    }
    out
}

/// Text as one cell of a table.
fn cell(text: &str) -> String {
    text.replace('|', "\\|")
}

const RENDERED: &str = "docs/claims.md";

fn read(root: &Path) -> Result<Found, Vec<String>> {
    Found::read(root).map_err(|error| vec![format!("the tree could not be read for its marks: {error}")])
}

/// The ledger is sound and `docs/claims.md` is what it and the tree give.
pub fn check(root: &Path, ledger: &Ledger) -> Outcome {
    let found = read(root)?;
    let mut problems = problems(ledger, &found);
    if fs::read_to_string(root.join(RENDERED)).ok().as_deref() != Some(render(ledger, &found).as_str()) {
        problems.push(format!("{RENDERED} is not what the ledger and the tree give: run `cargo xtask claims --write`"));
    }
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

/// Write `docs/claims.md`, refusing a ledger that is not sound.
pub fn write(root: &Path, ledger: &Ledger) -> Outcome {
    let found = read(root)?;
    let problems = problems(ledger, &found);
    if !problems.is_empty() {
        return Err(problems);
    }
    fs::write(root.join(RENDERED), render(ledger, &found)).map_err(|error| vec![format!("{RENDERED}: {error}")])
}

/// Every need of `stage` and the stages before it that nothing holds yet.
pub fn open(ledger: &Ledger, found: &Found, stage: u8) -> Vec<String> {
    let mut open = Vec::new();
    for claim in ledger.claims.iter().filter(|claim| matches!(claim.standing, Standing::Open)) {
        for need in claim.needs.iter().filter(|need| need.by <= stage) {
            if found.held(claim, need.evidence).is_empty() {
                open.push(format!(
                    "stage {}  {:<40}  needs {} in {}",
                    need.by,
                    claim.id,
                    need.evidence.name(),
                    need.evidence.home()
                ));
            }
        }
    }
    open
}

/// Say what `stage`'s gate still needs, and fail if it needs anything.
pub fn gate(root: &Path, ledger: &Ledger, stage: u8) -> Outcome {
    if usize::from(stage) >= ledger.stages.len() {
        return Err(vec![format!("there is no stage {stage}")]);
    }
    let found = read(root)?;
    let open = open(ledger, &found, stage);
    if open.is_empty() {
        println!("stage {stage}'s gate is passed");
        return Ok(());
    }
    let count = open.len();
    Err(open.into_iter().chain([format!("stage {stage}'s gate needs {count} more")]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn claim(id: &'static str, needs: &'static [Need]) -> Claim {
        Claim { id, says: "It holds.", needs, standing: Standing::Open }
    }

    fn ledger(working_on: u8, claims: &'static [Claim]) -> Ledger {
        Ledger { working_on, stages: &["first", "second"], claims }
    }

    fn found(sources: &[(&str, &str)], records: &[&str]) -> Found {
        let mut found = Found::default();
        for (path, text) in sources {
            found.source(path, text);
        }
        for path in records {
            found.record(path);
        }
        found
    }

    const MODELLED: &[Claim] = &[claim("commit.prefix", &[Need { by: 0, evidence: Evidence::Model }])];

    #[test]
    fn a_mark_is_evidence_of_the_kind_its_directory_is() {
        let found = found(
            &[
                ("crates/models/src/commit.rs", "fn other() {}\n    // holds: commit.prefix\n#[test]\nfn it() {}\n"),
                ("crates/checks/tests/crash.rs", "// holds: commit.prefix\n"),
                ("crates/probes/src/locks.rs", "// holds:   os.lock  \n"),
                ("fuzz/fuzz_targets/open.rs", "// holds: file.safe\n"),
                ("crates/exemplars/src/step.rs", "// holds: use.step\n"),
            ],
            &["records/baseline.commit.md"],
        );
        let kinds: Vec<(&str, Evidence)> = found.marks.iter().map(|mark| (mark.id.as_str(), mark.evidence)).collect();
        assert_eq!(
            kinds,
            [
                ("commit.prefix", Evidence::Model),
                ("commit.prefix", Evidence::Sim),
                ("os.lock", Evidence::Os),
                ("file.safe", Evidence::Fuzz),
                ("use.step", Evidence::Exemplar),
                ("baseline.commit", Evidence::Record),
            ]
        );
        assert!(found.strays.is_empty());
    }

    #[test]
    fn a_mark_outside_every_home_or_naming_nothing_is_a_stray() {
        let found = found(&[("crates/kernel/src/tree.rs", "// holds: commit.prefix\n// holds:\n")], &[]);
        assert!(found.marks.is_empty());
        assert_eq!(found.strays.len(), 2);
        assert!(found.strays[0].starts_with("crates/kernel/src/tree.rs:1: `commit.prefix`"));
        assert!(found.strays[1].starts_with("crates/kernel/src/tree.rs:2: "));
        assert_eq!(problems(&ledger(0, MODELLED), &found), found.strays);
    }

    #[test]
    fn prose_about_marks_is_not_a_mark() {
        let found = found(
            &[("crates/models/src/lib.rs", "//! carries a `// holds: <claim>` line\nlet s = \"// holds: x\";\n")],
            &[],
        );
        assert!(found.marks.is_empty() && found.strays.is_empty());
    }

    #[test]
    fn a_sound_ledger_has_no_problems_held_or_not() {
        let held = found(&[("crates/models/src/commit.rs", "// holds: commit.prefix\n")], &[]);
        assert_eq!(problems(&ledger(0, MODELLED), &held), Vec::<String>::new());
        assert_eq!(problems(&ledger(0, MODELLED), &Found::default()), Vec::<String>::new());
    }

    #[test]
    fn a_passed_gate_must_stay_passed() {
        let problems = problems(&ledger(1, MODELLED), &Found::default());
        assert_eq!(problems, ["stage 0's gate is passed, and `commit.prefix` has no model in `crates/models/`"]);
        let held = found(&[("crates/models/src/commit.rs", "// holds: commit.prefix\n")], &[]);
        assert!(super::problems(&ledger(1, MODELLED), &held).is_empty());

        const USED: &[Claim] = &[claim("use.step", &[Need { by: 0, evidence: Evidence::Exemplar }])];
        let problems = super::problems(&ledger(1, USED), &Found::default());
        assert_eq!(problems, ["stage 0's gate is passed, and `use.step` has no exemplar in `crates/exemplars/`"]);
    }

    #[test]
    fn a_mark_must_name_a_claim_that_needs_its_kind() {
        let found = found(
            &[("crates/checks/tests/crash.rs", "// holds: commit.prefix\n// holds: commit.prefx\n")],
            &["records/commit.prefix.md"],
        );
        let problems = problems(&ledger(0, MODELLED), &found);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("does not need a simulation"));
        assert!(problems[1].contains("`commit.prefx` is not a claim"));
        assert!(problems[2].contains("does not need a record"));
    }

    #[test]
    fn the_ledger_itself_is_held_to_its_shape() {
        const BAD: &[Claim] = &[
            claim("Commit.Prefix", &[Need { by: 0, evidence: Evidence::Model }]),
            claim("commit..prefix", &[Need { by: 0, evidence: Evidence::Model }]),
            claim("twice", &[Need { by: 0, evidence: Evidence::Model }, Need { by: 1, evidence: Evidence::Model }]),
            claim("twice", &[Need { by: 2, evidence: Evidence::Sim }]),
            claim("needs-nothing", &[]),
            Claim { id: "unexplained", says: "It held.", needs: &[], standing: Standing::Withdrawn(" ") },
            Claim {
                id: "silent",
                says: "",
                needs: &[Need { by: 0, evidence: Evidence::Os }],
                standing: Standing::Open,
            },
        ];
        let problems = problems(&ledger(0, BAD), &Found::default());
        let expected = [
            "`Commit.Prefix`: an id is",
            "`commit..prefix`: an id is",
            "`twice` needs a model twice",
            "`twice` is in the ledger twice",
            "`twice` needs a simulation by stage 2, which is no stage",
            "`needs-nothing` needs nothing",
            "`unexplained` is withdrawn without saying why",
            "`silent` says nothing",
        ];
        assert_eq!(problems.len(), expected.len(), "{problems:?}");
        for (problem, expected) in problems.iter().zip(expected) {
            assert!(problem.starts_with(expected), "{problem}");
        }
    }

    #[test]
    fn nothing_holds_a_withdrawn_claim() {
        const GONE: &[Claim] = &[Claim {
            id: "barrier.cheap",
            says: "A barrier costs less than a full sync.",
            needs: &[Need { by: 0, evidence: Evidence::Record }],
            standing: Standing::Withdrawn("It was read and it does not."),
        }];
        assert!(problems(&ledger(1, GONE), &Found::default()).is_empty());
        let problems = problems(&ledger(1, GONE), &found(&[], &["records/barrier.cheap.md"]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("is withdrawn"));
    }

    const TWO_STAGES: &[Claim] = &[
        claim("commit.prefix", &[Need { by: 0, evidence: Evidence::Model }, Need { by: 1, evidence: Evidence::Sim }]),
        claim("speed.commit", &[Need { by: 1, evidence: Evidence::Record }]),
        Claim {
            id: "barrier.cheap",
            says: "A barrier costs less | than a full sync.",
            needs: &[],
            standing: Standing::Withdrawn("It was read and it does not."),
        },
    ];

    #[test]
    fn the_rendering_is_each_stage_by_what_it_needs_and_what_holds_it() {
        let found = found(
            &[
                ("crates/models/src/commit.rs", "// holds: commit.prefix\n"),
                ("crates/models/src/recovery.rs", "// holds: commit.prefix\n// holds: commit.prefix\n"),
            ],
            &[],
        );
        let rendered = render(&ledger(1, TWO_STAGES), &found);
        let body = rendered.split_once("\nStage 1 is in progress.\n").expect("the stage in progress is named").1;
        assert_eq!(
            body,
            "\n## Stage 0 · first\n\n1 of 1 held.\n\n\
             | Claim | Says | Needs | Held by |\n| --- | --- | --- | --- |\n\
             | `commit.prefix` | It holds. | a model | `crates/models/src/commit.rs`, `crates/models/src/recovery.rs` |\n\
             \n## Stage 1 · second\n\n0 of 2 held.\n\n\
             | Claim | Says | Needs | Held by |\n| --- | --- | --- | --- |\n\
             | `commit.prefix` | It holds. | a simulation | nothing yet |\n\
             | `speed.commit` | It holds. | a record | nothing yet |\n\
             \n## Withdrawn\n\n| Claim | Said | Why it is not claimed |\n| --- | --- | --- |\n\
             | `barrier.cheap` | A barrier costs less \\| than a full sync. | It was read and it does not. |\n"
        );
    }

    #[test]
    fn a_gate_is_every_need_up_to_its_stage_that_nothing_holds() {
        let ledger = ledger(0, TWO_STAGES);
        let modelled = found(&[("crates/models/src/commit.rs", "// holds: commit.prefix\n")], &[]);
        assert_eq!(open(&ledger, &Found::default(), 0).len(), 1);
        assert!(open(&ledger, &modelled, 0).is_empty());
        let later = open(&ledger, &modelled, 1);
        assert_eq!(later.len(), 2);
        assert!(later[0].contains("commit.prefix") && later[0].contains("a simulation in crates/checks/"));
        assert!(later[1].contains("speed.commit") && later[1].contains("a record in records/"));
    }
}
