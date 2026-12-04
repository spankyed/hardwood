//! A database whose files are not as they were left, opened on the real system as anyone would: a byte of a file's
//! header changed, each in turn, the data file gone, emptied or zeroed. The door opens it to what was in it, or refuses
//! it, and a refusal has written nothing: put back as it was, every file is, and the database opens to every row.

use std::collections::BTreeMap;
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use hardwood::{Db, Error};
use hardwood_exemplars::Place;

const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;
/// The files a database is, by name: not those that are its processes' alone.
type Files = BTreeMap<String, Vec<u8>>;

fn rows(dir: &Path) -> Result<Rows, Error> {
    let db = Db::open(dir)?;
    db.read(|snap| snap.scan(b"t", &ALL, false, usize::MAX)).map(|(rows, _)| rows)
}

/// The data file and the journal's segments, as they are.
fn files(dir: &Path) -> Files {
    fs::read_dir(dir)
        .expect("it is listed")
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            (name == "data" || name.starts_with("journal-"))
                .then(|| (name, fs::read(entry.path()).expect("it is read")))
        })
        .collect()
}

/// A directory of the files given, and nothing else.
fn placed(dir: &Path, files: &Files) -> PathBuf {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).expect("it is made");
    for (name, bytes) in files {
        fs::write(dir.join(name), bytes).expect("it is written");
    }
    dir.to_path_buf()
}

/// Opened as `changed` has it: to every row, or refused with every file as `changed` has it. Then, where it was
/// refused, put back as it was, it opens to every row. Whether it was refused.
fn opened_or_refused(dir: &Path, as_left: &Files, changed: &Files, wanted: &Rows, at: &str) -> bool {
    placed(dir, changed);
    match rows(dir) {
        Ok(found) => {
            assert!(found == *wanted, "{at}: it opened to {} rows of {}", found.len(), wanted.len());
            false
        }
        Err(_) => {
            let after = files(dir);
            for name in after.keys().chain(changed.keys()) {
                // A data file that was not there may be there and empty, which says nothing.
                let made = !changed.contains_key(name) && after.get(name).is_some_and(Vec::is_empty);
                assert!(made || after.get(name) == changed.get(name), "{at}: refused, and {name} was written");
            }
            // Put back, in the directory the refused open left.
            for (name, bytes) in as_left {
                fs::write(dir.join(name), bytes).expect("it is written");
            }
            let found = rows(dir).unwrap_or_else(|error| panic!("{at}: put back, it is refused: {error}"));
            assert!(found == *wanted, "{at}: put back, it opened to {} rows of {}", found.len(), wanted.len());
            true
        }
    }
}

/// A database of several commits, some large enough to move the journal into more segments, closed.
fn made(dir: &Path) -> (Files, Rows) {
    {
        let db = Db::open(dir).expect("it is made");
        for n in 0..30_u8 {
            let len = if n % 10 == 9 { 700 << 10 } else { 100 };
            db.write(|tx| tx.put(b"t", &[n], &vec![n; len])).expect("it is committed");
        }
    }
    let wanted = rows(dir).expect("it opens");
    assert_eq!(wanted.len(), 30);
    (files(dir), wanted)
}

#[test]
fn a_header_with_any_byte_changed_is_refused_and_nothing_is_written() {
    let place = Place::new("refused-headers");
    let (as_left, wanted) = made(&place.path().join("made"));
    let dir = place.path().join("changed");
    let (mut refused, mut opened) = (0, 0);
    for name in as_left.keys() {
        // Past the header too: the rest of the data file's first page is not read, and the rest of a segment's first
        // bytes are a record, whose damage is a journal's end.
        let header = if name == "data" { 64 } else { 44 };
        for at in 0..header {
            for change in [0x01, 0x80, 0xFF] {
                let mut changed = as_left.clone();
                changed.get_mut(name).expect("it is there")[at] ^= change;
                let at = format!("{name}, byte {at}, {change:#x}");
                match opened_or_refused(&dir, &as_left, &changed, &wanted, &at) {
                    true => refused += 1,
                    false => opened += 1,
                }
            }
        }
    }
    assert!(refused > 150, "{refused} refused, {opened} opened");
}

#[test]
fn a_database_whose_data_file_is_gone_or_emptied_is_refused_and_its_journal_is_left() {
    let place = Place::new("refused-data");
    let (as_left, wanted) = made(&place.path().join("made"));
    let dir = place.path().join("changed");
    let whole = as_left["data"].len();
    let mut ways: Vec<(String, Option<Vec<u8>>)> = vec![("gone".into(), None)];
    for len in [0, 1, 63, 64, 100, 4095, 4096] {
        ways.push((format!("the first {len} bytes"), Some(as_left["data"][..len.min(whole)].to_vec())));
        ways.push((format!("{len} zeros"), Some(vec![0; len])));
    }
    let mut zeroed = as_left["data"].clone();
    zeroed[..4096].fill(0);
    ways.push(("its first page zeros".into(), Some(zeroed)));
    for (at, data) in &ways {
        let mut changed = as_left.clone();
        let header = data.as_ref().is_some_and(|data| data.len() >= 64 && data[..64] == as_left["data"][..64]);
        match data {
            Some(bytes) => drop(changed.insert("data".into(), bytes.clone())),
            None => drop(changed.remove("data")),
        }
        // With its header there it may be made again from the journal, if that is whole.
        let refused = opened_or_refused(&dir, &as_left, &changed, &wanted, at);
        assert!(refused || header, "{at}: a database whose data file has no header is opened");
    }
}
