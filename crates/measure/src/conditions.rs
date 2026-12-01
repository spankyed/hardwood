//! What a reading was read under: the machine, the system, the commit and the load.

use std::path::Path;
use std::process::Command;

/// The share of a machine's cores that may be busy, by its load average over the last minute, for a reading taken
/// on it to be worth keeping.
pub const QUIET: f64 = 0.25;

/// The conditions of a reading.
#[derive(Debug, Clone, PartialEq)]
pub struct Conditions {
    /// The processor and the model of the machine, as the system names them.
    pub machine: String,
    /// The operating system and its version.
    pub system: String,
    /// How many cores the machine has.
    pub cores: usize,
    /// The load averages over the last one, five and fifteen minutes, where the system has them.
    pub load: Option<[f64; 3]>,
    /// The commit the program was run in, and whether anything was changed since.
    pub commit: String,
    /// Whether anything in the repository differs from that commit. A reading taken then is of a program no
    /// commit holds.
    pub changed: bool,
    /// The day it was read, as `2026-12-01`.
    pub day: String,
}

impl Conditions {
    /// The conditions now, of a program run from the repository at `repository`.
    pub fn read(repository: &Path) -> Conditions {
        let (commit, changed) = commit(repository);
        Conditions {
            machine: on(machine(), std::env::var("GITHUB_ACTIONS").ok(), std::env::var("ImageOS").ok()),
            system: system(),
            cores: std::thread::available_parallelism().map_or(1, usize::from),
            load: load(),
            commit,
            changed,
            day: said(Command::new("date").args(["-u", "+%F"])).unwrap_or_else(|| "unknown".to_string()),
        }
    }

    /// Whether the machine is quiet enough for a reading to be worth keeping: its load over the last minute is
    /// known and is at most [`QUIET`] of its cores.
    pub fn quiet(&self) -> bool {
        self.load.is_some_and(|[minute, ..]| minute <= self.cores as f64 * QUIET)
    }

    /// The load as a record says it: `0.92, 1.10, 1.31 over the last 1, 5 and 15 minutes, on 10 cores`.
    pub fn load_said(&self) -> String {
        match self.load {
            Some([one, five, fifteen]) => {
                format!("{one:.2}, {five:.2}, {fifteen:.2} over the last 1, 5 and 15 minutes, on {} cores", self.cores)
            }
            None => format!("not known on this system; {} cores", self.cores),
        }
    }
}

/// The volume `path` is on and the kind of filesystem it is, as a record says it: `/dev/disk3s5 (apfs)`.
pub fn volume(path: &Path) -> String {
    let Some(table) = said(Command::new("df").arg("-P").arg(path)) else { return "unknown".to_string() };
    let Some(row) = table.lines().nth(1) else { return "unknown".to_string() };
    let mut columns = row.split_whitespace();
    let (Some(device), Some(mounted)) = (columns.next(), columns.last()) else { return "unknown".to_string() };
    let kind = said(&mut Command::new("mount")).and_then(|mounts| kind_of(&mounts, device, mounted));
    match kind {
        Some(kind) => format!("{device} ({kind})"),
        None => device.to_string(),
    }
}

/// The kind of the filesystem `device` is mounted as at `mounted`, from what `mount` printed: macOS writes
/// `device on /point (apfs, local, ...)` and Linux `device on /point type ext4 (rw,...)`.
fn kind_of(mounts: &str, device: &str, mounted: &str) -> Option<String> {
    let line = mounts.lines().find(|line| line.starts_with(&format!("{device} on {mounted} ")))?;
    let rest = &line[device.len() + " on ".len() + mounted.len() + 1..];
    let kind = match rest.strip_prefix("type ") {
        Some(linux) => linux.split_whitespace().next()?,
        None => rest.trim_start_matches('(').split([',', ')']).next()?,
    };
    Some(kind.trim().to_string()).filter(|kind| !kind.is_empty())
}

/// What a command printed, trimmed, if it ran and succeeded: nothing at all is an answer too.
fn ran(command: &mut Command) -> Option<String> {
    let output = command.output().ok().filter(|output| output.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// What a command printed, trimmed, if it ran and succeeded and printed anything.
fn said(command: &mut Command) -> Option<String> {
    ran(command).filter(|text| !text.is_empty())
}

/// The machine as a record names it. One that GitHub hosts says so, with the image it runs: a reading there is
/// of a virtual machine, whose disk is its host's to flush and whose neighbours are not in its load.
fn on(machine: String, github_actions: Option<String>, image: Option<String>) -> String {
    if github_actions.as_deref() != Some("true") {
        return machine;
    }
    let image = image.map_or_else(String::new, |image| format!(", image `{image}`"));
    format!(
        "{machine}; a runner hosted by GitHub{image}: a virtual machine, whose disk is its host's to flush and \
         whose neighbours are not in the load below"
    )
}

fn machine() -> String {
    if cfg!(target_os = "macos") {
        let processor = said(Command::new("sysctl").args(["-n", "machdep.cpu.brand_string"]));
        let model = said(Command::new("sysctl").args(["-n", "hw.model"]));
        match (processor, model) {
            (Some(processor), Some(model)) => format!("{processor}, {model}"),
            (Some(one), None) | (None, Some(one)) => one,
            (None, None) => "unknown".to_string(),
        }
    } else {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|info| {
                let line = info.lines().find(|line| line.starts_with("model name"))?;
                Some(line.split_once(':')?.1.trim().to_string())
            })
            .unwrap_or_else(|| "unknown".to_string())
    }
}

fn system() -> String {
    if cfg!(target_os = "macos") {
        let name = said(Command::new("sw_vers").arg("-productName"));
        let version = said(Command::new("sw_vers").arg("-productVersion"));
        let build = said(Command::new("sw_vers").arg("-buildVersion"));
        if let (Some(name), Some(version), Some(build)) = (name, version, build) {
            return format!("{name} {version} ({build})");
        }
    }
    said(Command::new("uname").arg("-srm")).unwrap_or_else(|| std::env::consts::OS.to_string())
}

/// The commit, as a record says it, and whether anything differs from it.
fn commit(repository: &Path) -> (String, bool) {
    let git = |args: &[&str]| ran(Command::new("git").arg("-C").arg(repository).args(args));
    commit_said(git(&["rev-parse", "--short", "HEAD"]), git(&["status", "--porcelain"]))
}

/// The same, from what `git rev-parse` and `git status --porcelain` printed, each `None` if it did not run or
/// failed. The repository is unchanged only if the second ran, succeeded and printed nothing: one that could not
/// be asked is not called clean.
fn commit_said(commit: Option<String>, changes: Option<String>) -> (String, bool) {
    let Some(commit) = commit.filter(|commit| !commit.is_empty()) else { return ("unknown".to_string(), true) };
    match changes {
        Some(changes) if changes.is_empty() => (format!("`{commit}`"), false),
        Some(_) => (format!("`{commit}`, with changes not committed"), true),
        None => (format!("`{commit}`, and whether anything was changed since could not be told"), true),
    }
}

#[cfg(unix)]
fn load() -> Option<[f64; 3]> {
    let mut averages = [0.0_f64; 3];
    // SAFETY: `averages` is three doubles, which is what the call is told it may write.
    let read = unsafe { libc::getloadavg(averages.as_mut_ptr(), 3) };
    (read == 3).then_some(averages)
}

#[cfg(not(unix))]
fn load() -> Option<[f64; 3]> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conditions(cores: usize, load: Option<[f64; 3]>) -> Conditions {
        Conditions {
            machine: "a machine".to_string(),
            system: "a system".to_string(),
            cores,
            load,
            commit: "`abc1234`".to_string(),
            changed: false,
            day: "2026-12-01".to_string(),
        }
    }

    #[test]
    fn a_machine_is_quiet_while_a_quarter_of_its_cores_or_fewer_are_busy() {
        assert!(conditions(8, Some([2.0, 9.0, 9.0])).quiet());
        assert!(!conditions(8, Some([2.01, 0.0, 0.0])).quiet());
        assert!(conditions(10, Some([0.0, 0.0, 0.0])).quiet());
    }

    #[test]
    fn a_machine_github_hosts_says_so_and_another_is_named_as_it_is() {
        let named = |actions: Option<&str>, image: Option<&str>| {
            on("a machine".to_string(), actions.map(str::to_string), image.map(str::to_string))
        };
        assert_eq!(named(None, None), "a machine");
        assert_eq!(named(Some("false"), Some("macos15")), "a machine");
        let hosted = named(Some("true"), Some("macos15"));
        assert!(
            hosted.starts_with("a machine; a runner hosted by GitHub, image `macos15`: a virtual machine"),
            "{hosted}"
        );
        assert!(named(Some("true"), None).starts_with("a machine; a runner hosted by GitHub: a virtual"));
    }

    #[test]
    fn a_machine_whose_load_is_not_known_is_not_called_quiet() {
        assert!(!conditions(8, None).quiet());
    }

    #[test]
    fn the_load_is_said_with_the_cores_it_is_a_load_of() {
        assert_eq!(
            conditions(10, Some([0.916, 1.1, 1.314])).load_said(),
            "0.92, 1.10, 1.31 over the last 1, 5 and 15 minutes, on 10 cores"
        );
        assert_eq!(conditions(4, None).load_said(), "not known on this system; 4 cores");
    }

    #[test]
    fn the_kind_of_a_filesystem_is_read_from_either_systems_mount() {
        let macos = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                     /dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse, protect)\n";
        assert_eq!(kind_of(macos, "/dev/disk3s5", "/System/Volumes/Data").as_deref(), Some("apfs"));
        let linux = "/dev/root on / type ext4 (rw,relatime,discard)\ntmpfs on /run type tmpfs (rw,nosuid)\n";
        assert_eq!(kind_of(linux, "/dev/root", "/").as_deref(), Some("ext4"));
        assert_eq!(kind_of(linux, "/dev/sdb1", "/mnt"), None);
    }

    #[test]
    fn a_repository_is_unchanged_only_if_git_said_so() {
        let some = |text: &str| Some(text.to_string());
        assert_eq!(commit_said(some("abc1234"), some("")), ("`abc1234`".to_string(), false));
        assert_eq!(
            commit_said(some("abc1234"), some(" M Cargo.toml")),
            ("`abc1234`, with changes not committed".to_string(), true)
        );
        // `git status` did not run or failed: that is not the same as its finding nothing.
        let (said, changed) = commit_said(some("abc1234"), None);
        assert!(changed && said.starts_with("`abc1234`, and whether"));
        assert_eq!(commit_said(None, some("")), ("unknown".to_string(), true));
        assert_eq!(commit_said(some(""), some("")), ("unknown".to_string(), true));
    }

    #[test]
    fn the_conditions_of_this_run_can_be_read() {
        let here = Conditions::read(Path::new(env!("CARGO_MANIFEST_DIR")));
        assert!(here.cores >= 1);
        assert!(!here.machine.is_empty() && !here.system.is_empty() && !here.day.is_empty());
        assert_eq!(here.load.is_some(), cfg!(unix));
    }
}
