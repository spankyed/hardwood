//! What the design needs of a hole punched in a file another part of the process has mapped.
//!
//! Space is given back by punching holes in the data file (design.md, Giving space back), and once reads go through a
//! map (Decisions, the read path), a hole is punched under a live mapping of the file: what is free lies between pages
//! that readers map and read. Linux documents that this is safe. macOS and Windows do not say, so it is probed here: a
//! file is filled a page at a time, mapped and read through the map, and then holes are punched in it by the call the
//! kernel makes (`hardwood_sys`, through the kernel's `File`): one of whole allocation units, and one of two pages
//! inside one. Through the same mapping, still live, the pages of each hole read as zeros, and every other page reads
//! as it was filled, as it does by reading the file.

#[cfg(any(target_os = "macos", windows))]
use std::path::PathBuf;

#[cfg(any(target_os = "macos", windows))]
use hardwood_kernel::system::{File as _, System as _};
#[cfg(any(target_os = "macos", windows))]
use hardwood_sys::Directory;

#[cfg(any(target_os = "macos", windows))]
const PAGE: usize = 4096;
/// Four of Windows' 64 KiB units of allocation, and as many of any smaller one.
#[cfg(any(target_os = "macos", windows))]
const PAGES: usize = 64;
/// The holes, as a first page and a number of pages: a unit of 64 KiB, and two pages inside the next but one.
#[cfg(any(target_os = "macos", windows))]
const HOLES: [(usize, usize); 2] = [(16, 16), (41, 2)];

/// What every byte of `page` is filled with: no page's is zero, and no two pages next to each other have the same.
#[cfg(any(target_os = "macos", windows))]
fn filled(page: usize) -> u8 {
    (page as u8).wrapping_mul(7).wrapping_add(1) | 1
}

#[cfg(any(target_os = "macos", windows))]
fn in_a_hole(page: usize) -> bool {
    HOLES.iter().any(|&(first, pages)| (first..first + pages).contains(&page))
}

/// A database directory of its own, with its data file filled a page at a time and synced, and the file opened by
/// the system's own handle.
#[cfg(any(target_os = "macos", windows))]
fn made(name: &str) -> (PathBuf, <Directory as hardwood_kernel::system::System>::File) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the directory is made");
    let mut data = Directory::open(&dir).expect("the directory opens").data().expect("the data file opens");
    data.grow((PAGES * PAGE) as u64).expect("the file grows");
    for page in 0..PAGES {
        data.write((page * PAGE) as u64, &[filled(page); PAGE]).expect("the page is written");
    }
    data.sync().expect("the file is synced");
    (dir, data)
}

/// Each page as `byte` says it is: the pages of a hole all zeros, every other page as it was filled.
#[cfg(any(target_os = "macos", windows))]
fn as_punched(what: &str, byte: impl Fn(usize) -> u8) {
    for page in 0..PAGES {
        let want = if in_a_hole(page) { 0 } else { filled(page) };
        let wrong = (page * PAGE..(page + 1) * PAGE).find(|at| byte(*at) != want);
        assert!(wrong.is_none(), "{what}: byte {} of page {page} is not {want}", wrong.unwrap_or(0) % PAGE);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::os::unix::fs::MetadataExt as _;

    use hardwood_kernel::system::File as _;
    use hardwood_probes::maps::Map;

    use super::{HOLES, PAGE, PAGES, as_punched, filled, made};

    // holds: os.punch-hole-under-map.macos
    #[test]
    fn a_hole_punched_under_a_live_shared_mapping_reads_as_zeros_and_every_other_page_as_it_was() {
        let (dir, mut data) = made("punch-under-map");
        let path = dir.join("data");
        let file = std::fs::File::open(&path).expect("the file opens");
        let map = Map::of(&file, PAGES * PAGE).expect("the file is mapped");
        // Every page is in the map before the holes are punched.
        for page in 0..PAGES {
            assert_eq!(map.byte(page * PAGE + 123), filled(page));
        }
        let before = std::fs::metadata(&path).expect("it is there").blocks();
        for (first, pages) in HOLES {
            data.punch((first * PAGE) as u64, (pages * PAGE) as u64).expect("the hole is punched");
        }
        as_punched("through the map", |at| map.byte(at));
        let read = std::fs::read(&path).expect("the file is read");
        as_punched("by reading the file", |at| read[at]);
        assert_eq!(std::fs::metadata(&path).expect("it is there").len(), (PAGES * PAGE) as u64, "as long as it was");
        // It is a hole, and not zeros written: the file holds fewer blocks, by at least the whole unit.
        let after = std::fs::metadata(&path).expect("it is there").blocks();
        assert!(before - after >= (HOLES[0].1 * PAGE / 512) as u64, "{before} blocks of 512 bytes, then {after}");
    }
}

#[cfg(windows)]
mod windows {
    use hardwood_kernel::system::File as _;
    use hardwood_probes::views::View;

    use super::{HOLES, PAGE, PAGES, as_punched, filled, made};

    // holds: os.punch-hole-under-map.windows
    #[test]
    fn a_range_zeroed_under_a_live_view_reads_as_zeros_and_every_other_page_as_it_was() {
        let (dir, mut data) = made("punch-under-view");
        let file = std::fs::File::options().read(true).write(true).open(dir.join("data")).expect("the file opens");
        let mut view = View::of(&file, PAGES * PAGE).expect("the file is mapped");
        for page in 0..PAGES {
            assert_eq!(view.read(page * PAGE + 123, 1), [filled(page)]);
        }
        for (first, pages) in HOLES {
            data.punch((first * PAGE) as u64, (pages * PAGE) as u64).expect("the range is zeroed");
        }
        let all = view.read(0, PAGES * PAGE);
        as_punched("through the view", |at| all[at]);
        // And the view is live: what is written through it into a hole is there to read.
        let (first, _) = HOLES[0];
        view.write(first * PAGE, b"written after");
        assert_eq!(view.read(first * PAGE, 13), b"written after");
    }
}
