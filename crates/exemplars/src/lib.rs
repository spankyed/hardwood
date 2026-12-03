//! Each thing elmdb needs, done on the door the way its consumer would do it (`docs/elmdb.md`, `docs/plan.md`).
//!
//! An exemplar is a small program on the door, written as apack-state or elmdb would write it, and held to what its
//! consumer needs: each is a test under `tests/` with a `// holds: <claim>` line, and what several processes need is
//! run in processes of their own, by the helper `hardwood-exemplar` this crate builds. An exemplar that is awkward
//! to write is a finding against the door, and the door changes.
//!
//! What they share is here: a directory of one's own for a database, and the rows a step's handlers keep.

#![cfg(unix)]

use std::path::{Path, PathBuf};

/// A directory of its own for one exemplar's database, empty, under the system's temporary directory, and taken
/// away when this is dropped.
#[derive(Debug)]
pub struct Place {
    dir: PathBuf,
}

impl Place {
    /// An empty directory named for `name` and this process.
    #[must_use]
    pub fn new(name: &str) -> Place {
        let dir = std::env::temp_dir().join(format!("hardwood-exemplar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Place { dir }
    }

    /// Where it is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
