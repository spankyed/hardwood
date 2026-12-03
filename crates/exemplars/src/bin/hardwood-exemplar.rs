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
//! `hardwood-exemplar scripted <dir> <tree>/<key>...` commits a put of each `<tree>/<key>` in turn, a commit each,
//! reading a line before each and saying `committed <seq>` after it: another process's commits, in step with
//! whoever reads them.
//! `hardwood-exemplar events <dir> <n> <each>` commits the events 1 to n into `events`, `each` to a commit, the
//! value of event i being i, and says `done`.
//! `hardwood-exemplar consume <dir> <name> <n>` is a feed consumer: from its cursor it reads the commits after
//! (`Db::changes`), takes them while their new events number no more than 500, and in one write adds each event to
//! the totals in `derived` and puts its cursor at the last commit taken, saying `batch <events> <epoch>.<place>`;
//! until it has counted n events. A commit that made the tree is told as the whole tree, not its keys: for it the
//! consumer reads the events past the highest it has counted, which it keeps in the same write. It says `behind` and fails if the journal no longer holds the commits after its
//! cursor.

fn main() -> std::process::ExitCode {
    roles::main()
}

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
            ["events", dir, n, each] => match (n.parse(), each.parse()) {
                (Ok(n), Ok(each)) => begun(dir).and_then(|db| events(&db, n, each)),
                _ => Err(Error::Reserved),
            },
            ["consume", dir, name, n] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| consume(&db, name, n)))
            }
            ["scripted", dir, puts @ ..] => begun(dir).and_then(|db| scripted(&db, puts)),
            ["backup", dir, n, file] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| backup(&db, n, file)))
            }
            _ => {
                eprintln!(
                    "hardwood-exemplar writer <dir> <n> | reader <dir> <n> | backup <dir> <n> <file> | scripted <dir> \
                     <tree>/<key>..."
                );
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

    fn scripted(db: &Db, puts: &[&str]) -> Result<(), Error> {
        for put in puts {
            let (tree, key) = put.split_once('/').ok_or(Error::Reserved)?;
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line)?;
            let (_, commit) = db.write(|tx| tx.put(tree.as_bytes(), key.as_bytes(), b"from another process"))?;
            say(&format!("committed {}", shown(commit.seq)));
        }
        Ok(())
    }

    fn events(db: &Db, n: u64, each: u64) -> Result<(), Error> {
        let mut first = 1;
        while first <= n {
            let last = (first + each - 1).min(n);
            db.write(|tx| {
                for event in first..=last {
                    tx.put(b"events", &event.to_be_bytes(), &event.to_be_bytes())?;
                }
                Ok::<_, Error>(())
            })?;
            first = last + 1;
        }
        say("done");
        Ok(())
    }

    /// The most new events one batch of a consumer takes.
    const BATCH: usize = 500;

    fn number(bytes: Option<Vec<u8>>) -> u64 {
        bytes.map_or(0, |bytes| u64::from_be_bytes(bytes.try_into().expect("eight bytes")))
    }

    fn consume(db: &Db, name: &str, n: u64) -> Result<(), Error> {
        let name = name.as_bytes();
        let (mut cursor, _) = db.read(|snap| snap.cursor(name))?;
        let mut cursor = cursor.take().unwrap_or(Seq::NONE);
        loop {
            let (counted, _) = db.read(|snap| snap.get(b"derived", b"count"))?;
            if number(counted) >= n {
                return Ok(());
            }
            let Some(commits) = db.changes(cursor)? else {
                say("behind");
                return Err(Error::Reserved);
            };
            // The commits taken, while their new events number no more than a batch, and those events. A commit that
            // made the tree says it changed the whole of it, not which keys it put: past the highest event counted,
            // the tree is read for them.
            let (mut taken, mut keys, mut whole) = (None, Vec::new(), false);
            for (seq, changed) in &commits {
                let mut new: Vec<Vec<u8>> = Vec::new();
                for (_, ranges) in changed.of_trees().filter(|(tree, _)| *tree == b"events") {
                    for range in ranges {
                        match range {
                            (Bound::Included(key), Bound::Included(end)) if key == end => new.push(key.clone()),
                            _ => whole = true,
                        }
                    }
                }
                if !keys.is_empty() && keys.len() + new.len() > BATCH {
                    break;
                }
                keys.extend(new);
                taken = Some(*seq);
                if whole {
                    break;
                }
            }
            if whole {
                let (highest, _) = db.read(|snap| snap.get(b"derived", b"highest"))?;
                let after = highest.map_or(Bound::Unbounded, Bound::Excluded);
                let (rows, _) = db.read(|snap| snap.scan(b"events", &(after, Bound::Unbounded), false, BATCH))?;
                keys.extend(rows.into_iter().map(|(key, _)| key));
            }
            keys.sort();
            keys.dedup();
            let Some(last) = taken else {
                db.wait_for_commit(cursor)?;
                continue;
            };
            if keys.is_empty() && !whole {
                // Only commits of no events, its own among them: past them, and nothing to write.
                cursor = last;
                if last == db.committed() {
                    db.wait_for_commit(last)?;
                }
                continue;
            }
            let (added, _) = db.write(|tx| {
                let mut added = 0_usize;
                let (mut count, mut sum) = (number(tx.get(b"derived", b"count")?), number(tx.get(b"derived", b"sum")?));
                let mut highest = tx.get(b"derived", b"highest")?;
                // Events are numbered in the order they are written, and each is counted once: past the highest.
                for key in &keys {
                    if highest.as_ref().is_some_and(|highest| key <= highest) {
                        continue;
                    }
                    sum += number(tx.get(b"events", key)?);
                    count += 1;
                    added += 1;
                    highest = Some(key.clone());
                }
                tx.put(b"derived", b"count", &count.to_be_bytes())?;
                tx.put(b"derived", b"sum", &sum.to_be_bytes())?;
                if let Some(highest) = &highest {
                    tx.put(b"derived", b"highest", highest)?;
                }
                tx.advance(name, last)?;
                Ok::<_, Error>(added)
            })?;
            cursor = last;
            say(&format!("batch {added} {}", shown(last)));
        }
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
