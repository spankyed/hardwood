//! Two openers of one database in the directory it is given, the second joining the first, three times over, a
//! second closed before the next joins: what the nightly's `fuse` job runs over LazyFS, a filesystem in user space that libfuse
//! reaches by names (`.github/workflows/fuse.yml`, #318). On it a second name made by a link is a node of its own,
//! whose lock nobody holds: a process named by a link was found gone by the next opener, its file was forgotten, and
//! its next read was refused (`hardwood_sys`, `Directory::lock`). Each opener here must find the others there, keep
//! its own file under its own name, and read and write after the next has joined.
//!
//! It holds no claim. It runs on any filesystem and passes on every local one, where a link and a rename are alike:
//! what it tells apart is only a filesystem reached by names.
//!
//! Run: `cargo run -p hardwood --example two_openers -- <an empty directory on the filesystem to be checked>`.

use std::path::Path;
use std::sync::mpsc;
use std::thread;

use hardwood::Db;

/// The names of the processes' own files in `dir`: those a process is listed by, `own-` and its number, and those not
/// yet named, the same with `.new`. Any other name is neither: a forgotten file kept under a name nobody lists is not
/// a process there.
fn own_files(dir: &Path) -> (Vec<String>, Vec<String>) {
    let number = |hex: &str| !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    let (mut listed, mut unnamed) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(dir).expect("the directory is listed") {
        let name = entry.expect("an entry").file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("own-") else { continue };
        match rest.strip_suffix(".new") {
            Some(hex) if number(hex) => unnamed.push(name),
            None if number(rest) => listed.push(name),
            _ => {}
        }
    }
    listed.sort();
    unnamed.sort();
    (listed, unnamed)
}

fn get(db: &Db, key: &[u8]) -> Option<Vec<u8>> {
    db.read(|snap| snap.get(b"t", key)).expect("it reads").0
}

fn put(db: &Db, key: &[u8], value: &[u8]) {
    db.write(|tx| tx.put(b"t", key, value)).expect("it commits");
}

/// What the second opener is asked to do, in a thread of its own: a database a thread has open already is the same
/// one (`Db::open`), so a second opener in one process is one in another thread, as elmdb's readers are.
enum Ask {
    Get(Vec<u8>, mpsc::Sender<Option<Vec<u8>>>),
    Put(Vec<u8>, mpsc::Sender<()>),
}

/// A second opener of `dir`, opened in a thread of its own; it closes when what asks it is dropped.
struct Second {
    asks: mpsc::Sender<Ask>,
    thread: thread::JoinHandle<()>,
}

impl Second {
    fn open(dir: &Path) -> Second {
        let dir = dir.to_path_buf();
        let (asks, asked) = mpsc::channel();
        let (opened, open) = mpsc::channel();
        let thread = thread::spawn(move || {
            let db = Db::open(&dir).expect("the second opens");
            opened.send(()).expect("told");
            for ask in asked {
                match ask {
                    Ask::Get(key, answer) => answer.send(get(&db, &key)).expect("answered"),
                    Ask::Put(key, done) => {
                        put(&db, &key, b"second");
                        done.send(()).expect("answered");
                    }
                }
            }
        });
        open.recv().expect("the second opened");
        Second { asks, thread }
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let (answer, answered) = mpsc::channel();
        self.asks.send(Ask::Get(key.to_vec(), answer)).expect("asked");
        answered.recv().expect("the second answers")
    }

    fn put(&self, key: &[u8]) {
        let (done, answered) = mpsc::channel();
        self.asks.send(Ask::Put(key.to_vec(), done)).expect("asked");
        answered.recv().expect("the second answers");
    }

    fn close(self) {
        drop(self.asks);
        self.thread.join().expect("the second closes");
    }
}

/// `first` is open; a second opens, joining it, and each must then find both listed, read what the other wrote, and
/// write.
fn joined(dir: &Path, first: &Db, round: u8) -> Second {
    put(first, &[b'a', round], b"first");
    let second = Second::open(dir);
    let (listed, unnamed) = own_files(dir);
    assert_eq!(listed.len(), 2, "round {round}: both openers are listed, by their own files: {listed:?} {unnamed:?}");
    assert!(unnamed.is_empty(), "round {round}: no own file is left unnamed: {unnamed:?}");
    // The first reads after the second has joined: its own file is still its own.
    assert_eq!(get(first, &[b'a', round]).as_deref(), Some(&b"first"[..]), "round {round}: the first reads");
    assert_eq!(second.get(&[b'a', round]).as_deref(), Some(&b"first"[..]), "round {round}: the second reads it");
    second.put(&[b'b', round]);
    assert_eq!(get(first, &[b'b', round]).as_deref(), Some(&b"second"[..]), "round {round}: the first reads that");
    put(first, &[b'c', round], b"first");
    assert_eq!(second.get(&[b'c', round]).as_deref(), Some(&b"first"[..]), "round {round}: and the second this");
    second
}

fn main() {
    let dir = std::env::args_os().nth(1).expect("the directory to open in is given");
    let dir = Path::new(&dir).join(format!("two-openers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let first = Db::open(&dir).expect("the first opens");
    for round in 0..3 {
        // A closed opener's file is left for the next opener to tidy away, which the next round's count holds.
        joined(&dir, &first, round).close();
    }
    drop(first);
    let _ = std::fs::remove_dir_all(&dir);
    println!("two openers, three rounds: each found the other, kept its own name, and read and wrote after it joined");
}
