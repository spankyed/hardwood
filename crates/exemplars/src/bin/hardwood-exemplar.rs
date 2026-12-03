//! The other processes an exemplar needs, each on one database: a writer, a reader and a backup, as apack-state
//! would run them in processes of their own. Each opens the database, says `ready`, waits for a line on its input
//! to begin, does its part, and ends. None sleeps or polls: each that waits for another's commit waits on
//! `Db::wait_for_commit`.
//!
//! `hardwood-exemplar writer <dir> <n>` commits the events 1 to n, one a commit, saying `wrote <i> <epoch>.<place>` after each;
//! after each it waits to hear the backup's commit that covers it, saying `heard <i>`.
//! `hardwood-exemplar reader <dir> <n>` reads how many events there are, saying `read <count> <seq>`, and waits for
//! the next commit, until it has read n.
//! `hardwood-exemplar backup <dir> <n> <file>` copies every event to `<file>` whenever there are more than it
//! copied, and commits how many it copied, saying `copied <count> <seq>`, until it has copied n.

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    roles::main()
}

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod roles {
    use std::io::{BufRead as _, Write as _};
    use std::ops::Bound;
    use std::process::ExitCode;

    use hardwood::{Db, Error, Seq};

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let done = match args.as_slice() {
            ["writer", dir, n] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| writer(&db, n)))
            }
            ["reader", dir, n] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| reader(&db, n)))
            }
            ["backup", dir, n, file] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| backup(&db, n, file)))
            }
            _ => {
                eprintln!("hardwood-exemplar writer <dir> <n> | reader <dir> <n> | backup <dir> <n> <file>");
                return ExitCode::FAILURE;
            }
        };
        match done {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        }
    }

    fn say(line: &str) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    /// The database opened, `ready` said, and a line read to begin on.
    fn begun(dir: &str) -> Result<Db, Error> {
        let db = Db::open(dir)?;
        say("ready");
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(db)
    }

    /// A commit's number as `<epoch>.<place>`.
    fn shown(seq: Seq) -> String {
        format!("{}.{}", seq.epoch(), seq.place())
    }

    const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

    fn writer(db: &Db, n: u64) -> Result<(), Error> {
        for i in 1..=n {
            let (_, commit) = db.write(|tx| tx.put(b"events", &i.to_be_bytes(), b"happened"))?;
            say(&format!("wrote {i} {}", shown(commit.seq)));
            // The backup's commit that covers this one, heard and not looked for.
            loop {
                let (copied, seq) = db.read(|snap| snap.get(b"backups", b"copied"))?;
                let copied = copied.map_or(0, |bytes| u64::from_be_bytes(bytes.try_into().expect("a count")));
                if copied >= i {
                    break;
                }
                db.wait_for_commit(seq)?;
            }
            say(&format!("heard {i}"));
        }
        Ok(())
    }

    fn reader(db: &Db, n: u64) -> Result<(), Error> {
        loop {
            let (count, seq) = db.read(|snap| snap.count(b"events"))?;
            say(&format!("read {count} {}", shown(seq)));
            if count >= n {
                return Ok(());
            }
            db.wait_for_commit(seq)?;
        }
    }

    fn backup(db: &Db, n: u64, file: &str) -> Result<(), Error> {
        let mut copied = 0;
        loop {
            let (rows, seq) = db.read(|snap| snap.scan(b"events", &ALL, false, usize::MAX))?;
            if rows.len() as u64 > copied {
                let mut bytes = Vec::new();
                for (key, value) in &rows {
                    bytes.extend_from_slice(key);
                    bytes.extend_from_slice(value);
                }
                let next = format!("{file}.next");
                std::fs::write(&next, &bytes)?;
                std::fs::rename(&next, file)?;
                copied = rows.len() as u64;
                let (_, commit) = db.write(|tx| tx.put(b"backups", b"copied", &copied.to_be_bytes()))?;
                say(&format!("copied {copied} {}", shown(commit.seq)));
                // Its own commit is after what it read: read again before waiting, so nothing is missed.
                continue;
            }
            if copied >= n {
                return Ok(());
            }
            let _: Seq = db.wait_for_commit(seq)?;
        }
    }
}
