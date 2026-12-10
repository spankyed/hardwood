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
//! `hardwood-exemplar events <dir> <first> <n> <each>` commits the events `first` to n into `events`, `each` to a
//! commit, the value of event i being i, and says `done`.
//! `hardwood-exemplar bulk <dir> <commits> <bytes>` commits that many values of so many bytes into `bulk`, a commit
//! each, and says `done`: journal that a checkpoint trims.
//! `hardwood-exemplar consume <dir> <name> <n>` is a feed consumer: from its cursor it reads the commits after
//! (`Db::changes`), takes them while their new events number no more than 500, and in one write adds each event to
//! the totals in `derived` and puts its cursor at the last commit taken, saying `batch <events> <epoch>.<place>`;
//! until it has counted n events. Told the journal no longer holds the commits after its cursor, it rebuilds: in one
//! write it scans every event, writes the totals anew and puts its cursor at the commit that write reads from
//! (`Tx::reads_from`), saying `rebuilt <events> <epoch>.<place>`.
//! `hardwood-exemplar churn <dir>` commits the events 1, 2, ... into `events`, one a commit, saying `wrote <i>
//! <epoch>.<place>` after each, until a commit puts `stop` in `control`; then it says `stopped`.
//! `hardwood-exemplar watch <dir>` reads the tree `data` at each commit it is woken by, and says `saw <state>
//! <epoch>.<place>` each time the state is not the one before: `empty`, `g<n>` where every row is of generation n and
//! there are as many as a load makes, or `torn`; until a commit puts `stop` in `control`.
//! `hardwood-exemplar hold <dir>` waits for a line, then in one read says `holding <state>`, waits for
//! another line, and reads `data` again in that same read, saying `still <state>`.

fn main() -> std::process::ExitCode {
    roles::main()
}

mod roles {
    use std::io::{BufRead as _, Write as _};
    use std::ops::Bound;
    use std::process::ExitCode;
    use std::time::Duration;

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
            ["events", dir, first, n, each] => match (first.parse(), n.parse(), each.parse()) {
                (Ok(first), Ok(n), Ok(each)) => begun(dir).and_then(|db| events(&db, first, n, each)),
                _ => Err(Error::Reserved),
            },
            ["bulk", dir, commits, bytes] => match (commits.parse(), bytes.parse()) {
                (Ok(commits), Ok(bytes)) => begun(dir).and_then(|db| bulk(&db, commits, bytes)),
                _ => Err(Error::Reserved),
            },
            ["consume", dir, name, n] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| consume(&db, name, n)))
            }
            ["churn", dir] => begun(dir).and_then(|db| churn(&db)),
            ["watch", dir] => begun(dir).and_then(|db| watch(&db)),
            ["hold", dir] => begun(dir).and_then(|db| hold(&db)),
            ["scripted", dir, puts @ ..] => begun(dir).and_then(|db| scripted(&db, puts)),
            ["backup", dir, n, file] => {
                n.parse().map_err(|_| Error::Reserved).and_then(|n| begun(dir).and_then(|db| backup(&db, n, file)))
            }
            _ => {
                eprintln!(
                    "hardwood-exemplar writer <dir> <n> | reader <dir> <n> | backup <dir> <n> <file> | scripted <dir> \
                     <tree>/<key>... | churn <dir> | watch <dir> | hold <dir>"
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
                db.wait_for_commit(seq, Duration::MAX)?;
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

    fn events(db: &Db, mut first: u64, n: u64, each: u64) -> Result<(), Error> {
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
        // The cursor the database has, and how far this has read, which may be past it by commits of no events.
        let mut stored = db.read(|snap| snap.cursor(name))?.0;
        let mut cursor = stored.unwrap_or(Seq::NONE);
        // A store refused, since a recovery lost what it read or another consumer of the name moved the cursor, is
        // read again from the cursor the database has, a few times: two consumers of one name that each undo the
        // other would be refused for ever.
        let mut refused = 0;
        loop {
            let (counted, _) = db.read(|snap| snap.get(b"derived", b"count"))?;
            if number(counted) >= n {
                return Ok(());
            }
            let Some(commits) = db.changes(cursor)? else {
                // Behind the journal: rebuilt from the tree in the write that puts the cursor where it read from.
                let rebuilt = db.write(|tx| {
                    let rows = tx.scan(b"events", &ALL, false, usize::MAX)?;
                    let sum: u64 = rows.iter().map(|(_, value)| number(Some(value.clone()))).sum();
                    tx.put(b"derived", b"count", &(rows.len() as u64).to_be_bytes())?;
                    tx.put(b"derived", b"sum", &sum.to_be_bytes())?;
                    let at = tx.reads_from()?;
                    tx.advance(name, stored, at)?;
                    Ok::<_, Error>((rows.len(), at))
                });
                let ((events, at), _) = match rebuilt {
                    Ok(rebuilt) => rebuilt,
                    Err(Error::CursorMoved | Error::NotInHistory { .. }) if refused < 3 => {
                        refused += 1;
                        (stored, cursor) = again(db, name)?;
                        continue;
                    }
                    Err(failed) => return Err(failed),
                };
                (stored, cursor) = (Some(at), at);
                say(&format!("rebuilt {events} {}", shown(at)));
                continue;
            };
            // The commits taken, while their new events number no more than a batch, and those events.
            let (mut taken, mut keys) = (None, Vec::new());
            for (seq, changed) in &commits {
                let new: Vec<Vec<u8>> = changed
                    .of_trees()
                    .filter(|(tree, _)| *tree == b"events")
                    .flat_map(|(_, ranges)| ranges.iter())
                    .filter_map(|range| match range {
                        (Bound::Included(key), Bound::Included(end)) if key == end => Some(key.clone()),
                        _ => None,
                    })
                    .collect();
                if !keys.is_empty() && keys.len() + new.len() > BATCH {
                    break;
                }
                keys.extend(new);
                taken = Some(*seq);
            }
            let Some(last) = taken else {
                db.wait_for_commit(cursor, Duration::MAX)?;
                continue;
            };
            if keys.is_empty() {
                // Only commits of no events, its own among them: past them, and nothing to write.
                cursor = last;
                if last == db.committed() {
                    db.wait_for_commit(last, Duration::MAX)?;
                }
                continue;
            }
            let made = db.write(|tx| {
                let mut count = number(tx.get(b"derived", b"count")?);
                let mut sum = number(tx.get(b"derived", b"sum")?);
                for key in &keys {
                    sum += number(tx.get(b"events", key)?);
                    count += 1;
                }
                tx.put(b"derived", b"count", &count.to_be_bytes())?;
                tx.put(b"derived", b"sum", &sum.to_be_bytes())?;
                tx.advance(name, stored, last)
            });
            match made {
                Ok(_) => {}
                Err(Error::CursorMoved | Error::NotInHistory { .. }) if refused < 3 => {
                    refused += 1;
                    (stored, cursor) = again(db, name)?;
                    continue;
                }
                Err(failed) => return Err(failed),
            }
            (stored, cursor) = (Some(last), last);
            refused = 0;
            say(&format!("batch {} {}", keys.len(), shown(last)));
        }
    }

    /// Where a consumer whose store was refused reads from again: the cursor the database has, and that.
    fn again(db: &Db, name: &[u8]) -> Result<(Option<Seq>, Seq), Error> {
        let (stored, _) = db.read(|snap| snap.cursor(name))?;
        Ok((stored, stored.unwrap_or(Seq::NONE)))
    }

    fn bulk(db: &Db, commits: u64, bytes: usize) -> Result<(), Error> {
        for n in 0..commits {
            db.write(|tx| tx.put(b"bulk", &n.to_be_bytes(), &vec![n as u8; bytes]).map(|_| ()))?;
        }
        say("done");
        Ok(())
    }

    fn stopped(db: &Db) -> Result<bool, Error> {
        Ok(db.read(|snap| snap.get(b"control", b"stop"))?.0.is_some())
    }

    fn churn(db: &Db) -> Result<(), Error> {
        let mut i = 0_u64;
        while !stopped(db)? {
            i += 1;
            let (_, commit) = db.write(|tx| tx.put(b"events", &i.to_be_bytes(), b"happened"))?;
            say(&format!("wrote {i} {}", shown(commit.seq)));
        }
        say("stopped");
        Ok(())
    }

    /// How many rows a load of `data` makes, each a key of eight bytes and a value of its generation and its key.
    const ROWS: u64 = 500;

    /// What `data` is at a snapshot: `empty`, `g<n>` if whole and of one generation, else `torn`.
    fn state(snap: &mut hardwood::Snap<'_>) -> Result<String, Error> {
        let rows = snap.scan(b"data", &ALL, false, usize::MAX)?;
        let Some((_, first)) = rows.first() else {
            return Ok("empty".to_owned());
        };
        let generation = first[0];
        let whole = rows.len() as u64 == ROWS
            && rows.iter().enumerate().all(|(i, (key, value))| {
                *key == (i as u64).to_be_bytes() && value[0] == generation && value[1..] == key[..]
            });
        Ok(if whole { format!("g{generation}") } else { "torn".to_owned() })
    }

    fn watch(db: &Db) -> Result<(), Error> {
        let mut was = String::new();
        loop {
            let ((now, stop), seq) =
                db.read(|snap| Ok::<_, Error>((state(snap)?, snap.get(b"control", b"stop")?.is_some())))?;
            if now != was {
                say(&format!("saw {now} {}", shown(seq)));
                was = now;
            }
            if stop {
                return Ok(());
            }
            db.wait_for_commit(seq, Duration::MAX)?;
        }
    }

    fn hold(db: &Db) -> Result<(), Error> {
        let line = || {
            let mut line = String::new();
            std::io::stdin().lock().read_line(&mut line).map(|_| ())
        };
        line()?;
        let ((), _) = db.read(|snap| {
            say(&format!("holding {}", state(snap)?));
            line()?;
            say(&format!("still {}", state(snap)?));
            Ok::<_, Error>(())
        })?;
        Ok(())
    }

    fn reader(db: &Db, n: u64) -> Result<(), Error> {
        loop {
            let (count, seq) = db.read(|snap| snap.count(b"events"))?;
            say(&format!("read {count} {}", shown(seq)));
            if count >= n {
                return Ok(());
            }
            db.wait_for_commit(seq, Duration::MAX)?;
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
            let _: Option<Seq> = db.wait_for_commit(seq, Duration::MAX)?;
        }
    }
}
