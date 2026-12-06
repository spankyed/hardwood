#!/usr/bin/env bash
# Each plant is a fault put by hand into what #225 changes; every one must be caught. Run i of N runs the plants
# whose number is i modulo N.
set -u
SHARD=$1; N=$2; i=0
L=crates/hardwood/src/lib.rs; C=crates/kernel/src/commit.rs
D=(-p hardwood -p hardwood-kernel --lib --test commit --test unit --test door --test giving --test loads --test values)
p() {
  if (( i++ % N == SHARD )); then python3 .github/plants/plant.py "$@"; fi
}
# The door: a unit's first write.
p $L 'Ok(Some(commits)) => Ok(commits.iter().any(|(_, changed)| read.meets(changed))),' 'Ok(Some(commits)) => Ok(commits.iter().all(|(_, changed)| read.meets(changed))),' "${D[@]}"
p $L 'Ok(Some(commits)) => Ok(commits.iter().any(|(_, changed)| read.meets(changed))),' 'Ok(Some(commits)) => Ok(commits.iter().take(1).any(|(_, changed)| read.meets(changed))),' "${D[@]}"
p $L 'Ok(Some(commits)) => Ok(commits.iter().any(|(_, changed)| read.meets(changed))),' 'Ok(Some(commits)) => Ok(commits.iter().skip(1).any(|(_, changed)| read.meets(changed))),' "${D[@]}"
p $L '    for names in read.of_catalog() {' '    for names in read.of_catalog().take(0) {' "${D[@]}"
p $L 'let (Bound::Included(name), Bound::Included(end)) = names else { return Ok(true) };' 'let (Bound::Included(name), Bound::Included(end)) = names else { continue };' "${D[@]}"
p $L '        if name != end {
            return Ok(true);
        }' '        if name != end {
            continue;
        }' "${D[@]}"
p $L '        if !trees.contains(&name.as_slice()) {' '        if false {' "${D[@]}"
p $L 'Ok(false) => (0..marks).try_for_each' 'Ok(false) => (1..marks).try_for_each' "${D[@]}"
p $L '            Is::Reading { marks, .. } if (1..=*marks).contains(&mark) => {
                *marks = mark - 1;' '            Is::Reading { marks, .. } if (1..=*marks).contains(&mark) => {
                *marks = mark;' "${D[@]}"
p $L '            Is::Reading { .. } => Err(Error::Tree(tree::Error::NoSuchMark)),' '            Is::Reading { .. } => Ok(()),' "${D[@]}"
p $L '                        self.is = Is::Ended;
                        Err(E::from(Error::Kernel(commit::Error::Expired)))' '                        Err(E::from(Error::Kernel(commit::Error::Expired))) // planted' "${D[@]}"
p $L '            Is::Reading { reader, .. } => Ok(Commit { seq: reader.seq() }),' '            Is::Reading { .. } => Ok(Commit { seq: self.db.committed() }),' "${D[@]}"
p $L '            Is::Writing => Ok(self.db.inner.hold.borrow_mut().give_up()?),' '            Is::Writing => Ok(()),' "${D[@]}"
p $L '            if std::thread::panicking() {
                hold.abandon();' '            if true {
                hold.abandon();' "${D[@]}"
p $L '            } else {
                let _ = hold.give_up();
            }' '            } else {
            }' "${D[@]}"
p $L '        self.inner.wrote.set(true);
        let mut hold = self.inner.hold.borrow_mut();' '        let mut hold = self.inner.hold.borrow_mut(); // planted' "${D[@]}"
p $L '            Is::Writing => Ok(self.db.inner.hold.borrow_mut().tree().savepoint()?),' '            Is::Writing => Ok(0),' "${D[@]}"
# The kernel: a write held open.
p $C '        // What would take the lock while a write is open is refused: the lock is this process'"'"'s own.
        if self.open.is_some() {
            return Err(Error::Tree(tree::Error::WriteOpen));
        }' '        // planted: nothing is refused while a write is open' "${D[@]}"
p $C '    fn locked_open(&mut self, open: impl FnOnce(&mut Self) -> Result<Seq, Error>) -> Result<Seq, Error> {
        if self.open.is_some() {
            return Err(Error::Tree(tree::Error::WriteOpen));
        }' '    fn locked_open(&mut self, open: impl FnOnce(&mut Self) -> Result<Seq, Error>) -> Result<Seq, Error> { // planted' "${D[@]}"
p $C '            self.tree.abandon();
            let _ = self.system.unlock(Lock::Writer);
        }
    }

    /// Whether a write is open' '            self.tree.abandon();
        }
    }

    /// Whether a write is open' "${D[@]}"
p $C '                let refused = self.as_in_session(refused);
                self.system.unlock(Lock::Writer)?;
                Err(refused)' '                let refused = self.as_in_session(refused);
                Err(refused)' "${D[@]}"
p $C '        match self.write(seq, began, ran) {
            Ok(()) => Ok(seq),
            Err(Error::Unknown) => Err(Error::Unknown),
            Err(refused) => {
                self.lock.clear();' '        match self.write(seq, began, ran) {
            Ok(()) => Ok(seq),
            Err(Error::Unknown) => Err(Error::Unknown),
            Err(refused) => { // planted' "${D[@]}"
p $C '            Err(Error::Tree(tree::Error::NoWrite)) => Ok(()),
            Err(refused) => Err(refused),
            Ok(_) => unreachable!("a write given up commits nothing"),' '            Err(refused) => Err(refused), // planted
            Ok(_) => unreachable!("a write given up commits nothing"),' "${D[@]}"
p $C '            self.hold.tree.abandon();
            self.hold.open = None;' '            self.hold.tree.abandon(); // planted' "${D[@]}"
p $C '        let began = (self.journal.tail(), self.journal.chain());
        if let Err(refused) = self.tree.begin_as(seq) {' '        let began = (self.journal.tail(), None);
        if let Err(refused) = self.tree.begin_as(seq) {' "${D[@]}"
p $C '        if self.open.is_none() {
            return Err(Error::Tree(tree::Error::NoWrite));
        }
        self.unlocked_after(|hold| hold.close_write(Ok(())))' '        self.unlocked_after(|hold| hold.close_write(Ok(()))) // planted' "${D[@]}"
