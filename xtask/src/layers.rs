//! What each crate may see and depend on.
//!
//! The crate graph is the architecture, and the compiler is what enforces it: a crate that is `no_std` cannot open
//! a file, read a clock or start a thread, and a crate under the workspace's lints cannot write `unsafe`. This
//! table says which crate is which, and [`check`] holds the tree to it. A crate under `crates/` that is not listed
//! fails, so a new crate states its place before it has any code.
//!
//! `docs/repository.md` has the crates still to come and what each will be held to.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::Outcome;

/// How much of a system a crate can reach.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code, reason = "the crates that see less than `std` arrive at stage 1")]
pub enum Sees {
    /// `core` alone: no allocation.
    Core,
    /// `core` and `alloc`: memory, and no file, clock, thread or randomness.
    Alloc,
    /// All of `std`.
    Std,
}

pub struct Layer {
    /// From the repository's root.
    pub dir: &'static str,
    pub package: &'static str,
    pub sees: Sees,
    /// Whether it may hold `unsafe`. One that may not inherits the workspace's lints, which forbid it.
    pub unsafe_code: bool,
    /// Every crate it depends on, at run time or to build: of this workspace or not.
    pub deps: &'static [&'static str],
    /// Every crate its tests alone depend on.
    pub dev: &'static [&'static str],
}

pub const LAYERS: &[Layer] = &[
    Layer {
        dir: "crates/measure",
        package: "hardwood-measure",
        sees: Sees::Std,
        unsafe_code: true,
        deps: &["libc"],
        dev: &[],
    },
    Layer {
        dir: "crates/models",
        package: "hardwood-models",
        sees: Sees::Std,
        unsafe_code: false,
        deps: &[],
        dev: &[],
    },
    Layer {
        dir: "crates/probes",
        package: "hardwood-probes",
        sees: Sees::Std,
        unsafe_code: true,
        deps: &["libc", "windows-sys"],
        dev: &[],
    },
    Layer { dir: "xtask", package: "xtask", sees: Sees::Std, unsafe_code: false, deps: &[], dev: &[] },
];

/// What of a `Cargo.toml` the table is compared with.
#[derive(Default, Debug, PartialEq, Eq)]
struct Manifest {
    package: Option<String>,
    members: Vec<String>,
    deps: BTreeSet<String>,
    dev: BTreeSet<String>,
    inherits_lints: bool,
}

impl Manifest {
    /// Read the few things needed from a manifest written the way this repository writes them: one key a line, a
    /// dependency as a key of a dependencies table or a table of its own.
    fn read(text: &str) -> Manifest {
        let mut manifest = Manifest::default();
        let mut section = String::new();
        let mut in_members = false;
        for line in text.lines() {
            let line = line.split_once('#').map_or(line, |(before, _)| before).trim();
            if line.is_empty() {
                continue;
            }
            if in_members || (section == "workspace" && line.starts_with("members")) {
                manifest.members.extend(line.split('"').skip(1).step_by(2).map(str::to_string));
                in_members = !line.contains(']');
                continue;
            }
            if let Some(header) = line.strip_prefix('[') {
                section = header.trim_end_matches(']').trim().to_string();
                if let Some((dev, Some(name))) = dependencies_table(&section) {
                    manifest.depends(dev, name);
                }
                continue;
            }
            let key = line.split(['=', '.', ' ']).next().unwrap_or(line).trim_matches('"');
            match dependencies_table(&section) {
                Some((dev, None)) => manifest.depends(dev, key),
                Some((_, Some(_))) => {}
                None if section == "package" && key == "name" => {
                    manifest.package = line.split('"').nth(1).map(str::to_string);
                }
                None if section == "lints" && key == "workspace" => manifest.inherits_lints = line.ends_with("true"),
                None => {}
            }
        }
        manifest
    }

    fn depends(&mut self, dev: bool, name: &str) {
        if dev {
            self.dev.insert(name.to_string())
        } else {
            self.deps.insert(name.to_string())
        };
    }
}

/// Whether a section is a table of dependencies: `(for tests alone, the one crate it is the table of)`.
///
/// `dependencies`, `build-dependencies` and `dev-dependencies`, each also under a `target.<cfg>.`, each also
/// followed by `.<crate>`.
fn dependencies_table(section: &str) -> Option<(bool, Option<&str>)> {
    const WORD: &str = "dependencies";
    let at = section.rfind(WORD)?;
    let (before, after) = (&section[..at], &section[at + WORD.len()..]);
    let (before, dev) = match before.strip_suffix("dev-") {
        Some(before) => (before, true),
        None => (before.strip_suffix("build-").unwrap_or(before), false),
    };
    if !(before.is_empty() || before.ends_with('.')) {
        return None;
    }
    match after.strip_prefix('.') {
        Some(name) => Some((dev, Some(name.trim_matches('"')))),
        None if after.is_empty() => Some((dev, None)),
        None => None,
    }
}

/// Everything in the tree that is not as `layers` says.
pub fn check(root: &Path, layers: &[Layer]) -> Outcome {
    let mut problems = Vec::new();
    let read = |path: &str| fs::read_to_string(root.join(path)).map_err(|error| format!("{path}: {error}"));

    let listed: BTreeSet<&str> = layers.iter().map(|layer| layer.dir).collect();
    match fs::read_dir(root.join("crates")) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let dir = format!("crates/{}", entry.file_name().to_string_lossy());
                if entry.path().is_dir() && !listed.contains(dir.as_str()) {
                    problems.push(format!("{dir} is not listed in xtask/src/layers.rs: say what it may see first"));
                }
            }
        }
        Err(error) => problems.push(format!("crates: {error}")),
    }
    match read("Cargo.toml") {
        Ok(text) => {
            let members = Manifest::read(&text).members;
            let members: BTreeSet<&str> = members.iter().map(String::as_str).collect();
            if members != listed {
                problems.push(format!(
                    "the workspace's members are {members:?} and xtask/src/layers.rs lists {listed:?}: they are the same set"
                ));
            }
        }
        Err(problem) => problems.push(problem),
    }

    for layer in layers {
        let dir = layer.dir;
        let manifest = match read(&format!("{dir}/Cargo.toml")) {
            Ok(text) => Manifest::read(&text),
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        if manifest.package.as_deref() != Some(layer.package) {
            problems.push(format!("{dir} is package {:?}, listed as `{}`", manifest.package, layer.package));
        }
        for (what, has, may) in [("depends on", &manifest.deps, layer.deps), ("tests with", &manifest.dev, layer.dev)] {
            let may: BTreeSet<&str> = may.iter().copied().collect();
            for name in has.iter().filter(|name| !may.contains(name.as_str())) {
                problems.push(format!("{dir} {what} `{name}`, which xtask/src/layers.rs does not give it"));
            }
            for name in may.iter().filter(|name| !has.contains(**name)) {
                problems.push(format!("{dir} is given `{name}` in xtask/src/layers.rs and does not use it"));
            }
        }
        if !layer.unsafe_code && !manifest.inherits_lints {
            problems.push(format!("{dir} does not inherit the workspace's lints, which are what forbid `unsafe`"));
        }
        if layer.sees != Sees::Std {
            match read(&format!("{dir}/src/lib.rs")) {
                Ok(text) => {
                    if !text.lines().any(|line| line.trim() == "#![no_std]") {
                        problems.push(format!("{dir}/src/lib.rs is not `#![no_std]`, and it is listed as seeing less"));
                    }
                    if layer.sees == Sees::Core && text.contains("extern crate alloc") {
                        problems
                            .push(format!("{dir}/src/lib.rs takes `alloc`, and it is listed as seeing `core` alone"));
                    }
                }
                Err(problem) => problems.push(problem),
            }
        }
    }
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_manifest_gives_its_package_its_lints_and_every_dependency_however_written() {
        let manifest = Manifest::read(
            r#"
            [package]
            name = "hardwood-sys" # the real system
            version.workspace = true

            [lints]
            workspace = true

            [dependencies]
            hardwood-format.workspace = true
            # commented = "1"

            [build-dependencies]
            cc = "1"

            [target.'cfg(unix)'.dependencies]
            libc = { version = "0.2", default-features = false }

            [target.'cfg(windows)'.dependencies.windows-sys]
            version = "0.61"
            features = ["Win32_Storage_FileSystem"]

            [dev-dependencies]
            "tempfile" = "3"

            [target.'cfg(loom)'.dev-dependencies.loom]
            version = "0.7"

            [features]
            dependencies = []
            "#,
        );
        assert_eq!(manifest.package.as_deref(), Some("hardwood-sys"));
        assert!(manifest.inherits_lints);
        assert_eq!(manifest.deps, set(&["hardwood-format", "cc", "libc", "windows-sys"]));
        assert_eq!(manifest.dev, set(&["tempfile", "loom"]));
        assert!(manifest.members.is_empty());
    }

    #[test]
    fn a_workspace_gives_its_members_on_one_line_or_several() {
        let one = Manifest::read("[workspace]\nresolver = \"3\"\nmembers = [\"crates/models\", \"xtask\"]\n");
        assert_eq!(one.members, ["crates/models", "xtask"]);
        let several = Manifest::read(
            "[workspace]\nmembers = [\n    \"crates/models\", # the models\n    \"xtask\",\n]\n\n[workspace.package]\nname = \"no\"\n",
        );
        assert_eq!(several.members, ["crates/models", "xtask"]);
        assert_eq!(several.package, None);
    }

    #[test]
    fn lints_of_its_own_are_not_the_workspaces() {
        assert!(!Manifest::read("[lints.rust]\nunsafe_code = \"deny\"\n").inherits_lints);
        assert!(!Manifest::read("[lints]\nworkspace = false\n").inherits_lints);
    }

    #[test]
    fn only_a_table_of_dependencies_is_one() {
        assert_eq!(dependencies_table("dependencies"), Some((false, None)));
        assert_eq!(dependencies_table("dev-dependencies"), Some((true, None)));
        assert_eq!(dependencies_table("build-dependencies.cc"), Some((false, Some("cc"))));
        assert_eq!(dependencies_table("target.'cfg(unix)'.dev-dependencies"), Some((true, None)));
        assert_eq!(dependencies_table("workspace.dependencies"), Some((false, None)));
        assert_eq!(dependencies_table("features"), None);
        assert_eq!(dependencies_table("package.metadata.nodependencies"), None);
        assert_eq!(dependencies_table("dependencies-of-mine"), None);
    }

    /// A repository of one crate, written to a directory of its own under the build's.
    fn repository(name: &str, manifest: &str, lib: &str) -> std::path::PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/xtask-layers").join(name);
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("crates/kernel/src")).expect("the directory is made");
        fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/kernel\"]\n").expect("written");
        fs::write(root.join("crates/kernel/Cargo.toml"), manifest).expect("written");
        fs::write(root.join("crates/kernel/src/lib.rs"), lib).expect("written");
        root
    }

    const KERNEL: Layer = Layer {
        dir: "crates/kernel",
        package: "hardwood-kernel",
        sees: Sees::Alloc,
        unsafe_code: false,
        deps: &["hardwood-format"],
        dev: &[],
    };

    const SOUND: &str = "[package]\nname = \"hardwood-kernel\"\n[lints]\nworkspace = true\n[dependencies]\nhardwood-format.workspace = true\n";

    #[test]
    fn a_crate_as_listed_passes() {
        let root = repository("sound", SOUND, "//! The kernel.\n#![no_std]\nextern crate alloc;\n");
        assert_eq!(check(&root, &[KERNEL]), Ok(()));
    }

    #[test]
    fn a_crate_that_sees_or_depends_on_more_than_listed_fails_for_each() {
        let manifest =
            "[package]\nname = \"kernel\"\n[dependencies]\nlibc = \"0.2\"\n[dev-dependencies]\ntempfile = \"3\"\n";
        let root = repository("unsound", manifest, "//! The kernel.\n");
        let problems = check(&root, &[KERNEL]).expect_err("nothing is as listed");
        let expected = [
            "crates/kernel is package Some(\"kernel\"), listed as `hardwood-kernel`",
            "crates/kernel depends on `libc`",
            "crates/kernel is given `hardwood-format`",
            "crates/kernel tests with `tempfile`",
            "crates/kernel does not inherit the workspace's lints",
            "crates/kernel/src/lib.rs is not `#![no_std]`",
        ];
        assert_eq!(problems.len(), expected.len(), "{problems:?}");
        for (problem, expected) in problems.iter().zip(expected) {
            assert!(problem.starts_with(expected), "{problem}");
        }
    }

    #[test]
    fn a_crate_listed_as_seeing_core_alone_may_not_take_alloc() {
        let root = repository("core", SOUND, "#![no_std]\nextern crate alloc;\n");
        let problems = check(&root, &[Layer { sees: Sees::Core, ..KERNEL }]).expect_err("it takes alloc");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("takes `alloc`"));
    }

    #[test]
    fn a_crate_not_listed_and_a_listed_one_not_there_both_fail() {
        let root = repository("unlisted", SOUND, "#![no_std]\n");
        let problems = check(&root, &[]).expect_err("the crate is not listed");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("crates/kernel is not listed"));
        assert!(problems[1].starts_with("the workspace's members are"));

        let missing = Layer { dir: "crates/format", package: "hardwood-format", ..KERNEL };
        let problems = check(&root, &[KERNEL, missing]).expect_err("a listed crate is not there");
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("the workspace's members are"));
        assert!(problems[1].starts_with("crates/format/Cargo.toml: "));
    }
}
