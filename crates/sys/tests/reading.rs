//! A database's directory opened to read (`Directory::open_reading`), on the real system: the kernel's open that
//! writes nothing reads every commit through it, every change asked of it is refused, and the directory is, after,
//! what it was, every name and every byte. A mount that is read-only in fact is elmdb's check, in its repository.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use hardwood_kernel::commit::{Hold, Unlocked};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sys::Directory;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-sys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Every file of the directory, by name, with its bytes.
fn everything(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("it is listed")
        .map(|entry| entry.expect("an entry").path())
        .map(|path| {
            (path.file_name().expect("a name").to_string_lossy().into_owned(), std::fs::read(&path).expect("read"))
        })
        .collect()
}

#[test]
fn a_directory_opened_to_read_is_read_through_and_left_as_it_was() {
    let dir = fresh("reading");
    {
        let mut hold = Hold::make(Directory::open(&dir).expect("it opens"), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..30u32 {
            hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[1; 100])).expect("it is committed");
            if n == 9 {
                assert!(hold.checkpoint().expect("it is taken").is_some());
            }
        }
        hold.sync().expect("it syncs");
    }
    let before = everything(&dir);
    let mut unlocked =
        Unlocked::open(Directory::open_reading(&dir).expect("it opens"), WHICH, LEAST).expect("it opens");
    let rows = unlocked
        .read(|db| db.scan(At::Writing, b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX))
        .expect("it is read");
    assert_eq!(rows.len(), 30);
    assert_eq!(rows.last().map(|(key, _)| key.clone()), Some(29u32.to_be_bytes().to_vec()));
    drop(unlocked);
    // Every change, asked of it directly, is refused as a file system mounted read-only refuses it.
    let mut reading = Directory::open_reading(&dir).expect("it opens");
    let read_only = |answer: Fault| matches!(answer, Fault::Io(code) if code != -1);
    assert!(reading.segment(1 << 40, true).is_err_and(read_only), "a segment made");
    assert!(reading.delete_segment(0).is_err_and(read_only), "a segment deleted");
    assert!(reading.sync_directory().is_err_and(read_only), "the directory synced");
    assert!(reading.shared(8).is_err_and(read_only), "the lock file");
    assert!(reading.slots(reading.me(), 0, 64).is_err_and(read_only), "a slot");
    assert!(reading.forget(1).is_err_and(read_only), "a process forgotten");
    for which in [Lock::Writer, Lock::Recovery, Lock::Own] {
        assert!(reading.lock(which, How::Exclusive, false).is_err_and(read_only), "{which:?}");
    }
    let mut data = reading.data().expect("the data file opens to read");
    let mut header = [0; 16];
    data.copy_out(0, &mut header).expect("it is read");
    assert!(data.write(0, &header).is_err(), "and not to write");
    assert!(data.grow(data.len() + u64::from(PAGE)).is_err(), "or grow");
    drop((data, reading));
    assert_eq!(everything(&dir), before, "nothing in the directory was made, removed or changed");
    // A directory that is not there is not made.
    let gone = fresh("reading-none");
    assert!(Directory::open_reading(&gone).is_err());
    assert!(!gone.exists());
    let _ = std::fs::remove_dir_all(&dir);
}
