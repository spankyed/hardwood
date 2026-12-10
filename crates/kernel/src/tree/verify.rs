//! A tree checked whole against what its pages say of each other, and written again where it is told to be.

#[allow(clippy::wildcard_imports)]
use super::*;

impl<F: File> Db<F> {
    /// Hold the newest commit's tree to what it says of itself, as a recovery holds a checkpoint's: every page
    /// stamped after `since`, the commit of the checkpoint before it, read against the checksum and the stamp its
    /// parent holds, and every key or value in pages of its own under one against its hash. A page stamped at or
    /// before `since` is not read: that is one interval of writes, and not the whole file.
    ///
    /// # Errors
    ///
    /// What reading a page refuses, which is a page that is not what its parent says: [`Error::Store`] with what
    /// the store found, and [`Error::NotTheTree`].
    pub fn verify(&mut self, since: Seq) -> Result<(), Error> {
        self.verified(since, Seq::NONE)
    }

    /// Write again every page the newest commit reaches that is stamped after `since` and not after `to`, with what it
    /// spills, and what the commit says of the space if the commit is not after `to`: each read back and held to what
    /// its parent says, all of it, whatever this process had believed of it. The bytes are those that are there.
    ///
    /// # Errors
    ///
    /// What a page or a spill that is not what its parent says answers, and what the store refuses.
    pub fn write_again(&mut self, since: Seq, to: Seq) -> Result<(), Error> {
        self.forget();
        self.verified(since, to)?;
        let commit = self.commits[self.commits.len() - 1];
        match commit.space {
            Some(space) => self.write_space_again(space, since, to),
            None => Ok(()),
        }
    }

    fn verified(&mut self, since: Seq, again: Seq) -> Result<(), Error> {
        let commit = self.commits[self.commits.len() - 1];
        let Some(catalog) = commit.catalog else { return Ok(()) };
        self.verify_under(&catalog.child, commit.height, since, again)?;
        for name in self.trees(At::Newest)? {
            if let Some(Tree { root: Some(Node::Page(root)), height, .. }) = self.committed(commit, &name)? {
                self.verify_under(&root.child, height, since, again)?;
            }
        }
        Ok(())
    }

    /// Every page under a child stamped after `since`, held to what its parent says, with what it spills; and those
    /// not stamped after `again` written again.
    fn verify_under(&mut self, child: &Child, level: u8, since: Seq, again: Seq) -> Result<(), Error> {
        if child.stamp <= since {
            return Ok(());
        }
        let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
        let (mut spills, mut children) = (Vec::new(), Vec::new());
        match (page::Header::read(&bytes)?.kind, level) {
            (Kind::Leaf, 1) => {
                for cell in Leaf::open(&bytes)?.cells() {
                    let cell = cell?;
                    spills.extend(cell.key.rest.into_iter().chain(cell.value.rest));
                }
            }
            (Kind::Branch, 2..) => {
                for entry in Branch::open(&bytes)?.entries() {
                    let entry = entry?;
                    spills.extend(entry.key.rest);
                    children.push(entry.child);
                }
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => {
                return Err(Error::NotTheTree(Malformed::NotA(Kind::Branch)));
            }
            (Kind::Branch | Kind::Head | Kind::Space, _) => return Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
        let written = child.stamp <= again;
        if written {
            own(&mut self.store)?.write(child.page, &bytes)?;
        }
        for spill in &spills {
            let bytes = self.spilled(spill)?;
            // It may be older than its leaf, which carries it on: nothing says which commit wrote it.
            if again != Seq::NONE {
                self.write_spilled_again(spill, &bytes)?;
            }
        }
        for child in &children {
            self.verify_under(child, level - 1, since, again)?;
        }
        Ok(())
    }

    /// Write again a value that lies in pages of its own, as it was read: its bytes where they lie, and its head.
    fn write_spilled_again(&mut self, spill: &Spill, bytes: &[u8]) -> Result<(), Error> {
        if !spill.head {
            return Ok(own(&mut self.store)?.write_spilled(spill.page, bytes)?);
        }
        let page = self.head_of(spill)?;
        let (runs, _) = self.lying(spill)?;
        let size = self.store.page_size();
        let mut at = 0;
        for run in &runs {
            let take = (usize::try_from(run.pages).unwrap_or(usize::MAX).saturating_mul(size)).min(bytes.len() - at);
            own(&mut self.store)?.write_spilled(run.page, &bytes[at..at + take])?;
            at += take;
        }
        Ok(own(&mut self.store)?.write(spill.page, &page)?)
    }
}
