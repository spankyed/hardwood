//! What the design needs of a mapped file on Windows.
//!
//! On Windows the writer writes through a mapped view, because Microsoft documents that `WriteFile` and a mapped
//! view are not necessarily coherent. So what is written through a view has to be what every other reader gets:
//! another process's view, and a read of the file. And the design maps a file once into a range reserved ahead and
//! grows it there, which on Windows means mapping the new part beside the old without moving the old.
#![cfg(windows)]

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::process::Command;

use hardwood_probes::views::{Reserved, View};

/// The system's allocation granularity, which a view's address and a chunk's size are multiples of.
const CHUNK: usize = 64 * 1024;

fn file(name: &str, len: u64) -> (PathBuf, File) {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let file =
        File::options().read(true).write(true).create(true).truncate(true).open(&path).expect("the file is made");
    file.set_len(len).expect("the file is sized");
    (path, file)
}

fn read_at(path: &PathBuf, offset: u64, len: usize) -> Vec<u8> {
    let mut file = File::open(path).expect("the file opens");
    file.seek(SeekFrom::Start(offset)).expect("the file seeks");
    let mut bytes = vec![0; len];
    file.read_exact(&mut bytes).expect("the file is read");
    bytes
}

// holds: os.view-write.windows
#[test]
fn what_is_written_through_a_view_is_what_another_view_and_a_read_give() {
    let (path, file) = file("view-write", CHUNK as u64);
    let mut view = View::of(&file, CHUNK).expect("the file is mapped");
    let written = b"written through a view";
    let offset = 4096 + 17;
    view.write(offset, written);

    // A read of the file, by another open of it, with no flush in between.
    assert_eq!(read_at(&path, offset as u64, written.len()), written);

    // Another process's view.
    let peeked = Command::new(env!("CARGO_BIN_EXE_hardwood-probe"))
        .args(["peek", path.to_str().expect("the path is text"), &offset.to_string(), &written.len().to_string()])
        .output()
        .expect("the other process runs");
    assert!(peeked.status.success(), "{}", String::from_utf8_lossy(&peeked.stderr));
    let hex: String = written.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(String::from_utf8_lossy(&peeked.stdout).trim(), hex);

    // And the other way: what a write to the file puts there is what the view holds.
    {
        use std::io::Write as _;
        let mut other = File::options().write(true).open(&path).expect("the file opens");
        other.seek(SeekFrom::Start(100)).expect("the file seeks");
        other.write_all(b"written to the file").expect("the file is written");
    }
    assert_eq!(view.read(100, 19), b"written to the file");
}

// holds: os.reserve-grow.windows
#[test]
fn a_reserved_range_takes_a_file_that_grows_without_moving_what_is_mapped() {
    let (path, file) = file("reserve-grow", CHUNK as u64);
    let mut reserved = Reserved::new(CHUNK, 4).expect("the range is reserved");
    let base = reserved.base();

    reserved.map_next(&file).expect("the first chunk is mapped");
    reserved.write(10, b"in the first chunk");

    for chunks in 2..=4u64 {
        file.set_len(chunks * CHUNK as u64).expect("the file grows");
        reserved.map_next(&file).expect("the next chunk is mapped beside the last");
        // What was mapped is where it was and holds what it held.
        assert_eq!(reserved.base(), base);
        assert_eq!(reserved.read(10, 18), b"in the first chunk");
        let offset = (chunks as usize - 1) * CHUNK + 10;
        reserved.write(offset, b"in a later chunk");
        // One run of addresses covers the old part and the new: a write across the seam reads back whole.
        let seam = (chunks as usize - 1) * CHUNK - 4;
        reserved.write(seam, b"acrossit");
        assert_eq!(reserved.read(seam, 8), b"acrossit");
        assert_eq!(read_at(&path, offset as u64, 16), b"in a later chunk");
        assert_eq!(read_at(&path, seam as u64, 8), b"acrossit");
    }
    assert_eq!(reserved.mapped(), 4 * CHUNK);
    assert_eq!(read_at(&path, 10, 18), b"in the first chunk");
}
