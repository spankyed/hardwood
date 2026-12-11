//! What a get through `hardwood::ReadOnly` costs beside one through `hardwood::Db`, against journals of several
//! sizes with no writer: the check that ends each read-only `read` is of the journal (D2, D2b). Unrecorded; run as
//! `cargo run --release -p hardwood-measure --example read_only_get -- <an empty directory>`.

#[cfg(unix)]
mod reading {
    use std::path::Path;
    use std::time::Instant;

    use hardwood::{Db, Error, ReadOnly};

    const KEYS: u32 = 2_000;
    const GETS: u32 = 2_000;

    fn key(n: u32) -> [u8; 8] {
        u64::from(n).to_be_bytes()
    }

    /// The bytes of every file in `dir` but the data file: the journal's segments, and the lock file.
    fn beside_the_data(dir: &Path) -> u64 {
        let files = std::fs::read_dir(dir).expect("it is listed");
        files
            .filter_map(Result::ok)
            .filter(|file| file.file_name() != "data")
            .map(|file| file.metadata().map_or(0, |meta| meta.len()))
            .sum()
    }

    pub fn main() {
        let root = std::env::args().nth(1).expect("a directory");
        println!(
            "| Commits | Journal and lock, bytes | Db, a get a read | ReadOnly, a get a read | ReadOnly, the gets in one read |"
        );
        println!("|---|---|---|---|---|");
        for commits in [100u32, 2_000, 30_000, 120_000] {
            let dir = Path::new(&root).join(format!("c{commits}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("it is made");
            {
                let db = Db::open(&dir).expect("it opens");
                let mut last = None;
                for n in 0..commits {
                    let (_, seq) = db
                        .write(|tx| tx.put(b"t", &key(n % KEYS), &[n as u8; 500]).map(|_| ()))
                        .expect("it is committed");
                    last = Some(seq);
                }
                db.wait_durable(last.expect("a commit").seq).expect("it is synced");
                let began = Instant::now();
                for n in 0..GETS {
                    let (got, _) = db.read(|snap| snap.get(b"t", &key(n % KEYS.min(commits)))).expect("it reads");
                    assert!(got.is_some());
                }
                let on_db = began.elapsed() / GETS;
                let journal = beside_the_data(&dir);
                // With `closed` said, the writer is closed before the read-only open, and is not if not.
                let db = if std::env::args().nth(2).as_deref() == Some("closed") {
                    drop(db);
                    None
                } else {
                    Some(db)
                };
                let reader = ReadOnly::open(&dir).expect("it opens to read");
                let began = Instant::now();
                for n in 0..GETS {
                    let (got, _) = reader.read(|snap| snap.get(b"t", &key(n % KEYS.min(commits)))).expect("it reads");
                    assert!(got.is_some());
                }
                let apart = began.elapsed() / GETS;
                let began = Instant::now();
                reader
                    .read(|snap| {
                        for n in 0..GETS {
                            assert!(snap.get(b"t", &key(n % KEYS.min(commits)))?.is_some());
                        }
                        Ok::<_, Error>(())
                    })
                    .expect("it reads");
                let together = began.elapsed() / GETS;
                println!("| {commits} | {journal} | {on_db:?} | {apart:?} | {together:?} |");
                drop(db);
            }
        }
    }
}

#[cfg(unix)]
fn main() {
    reading::main();
}

#[cfg(not(unix))]
fn main() {
    println!("the door's readings are taken on Unix");
}
