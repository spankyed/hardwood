//! What changed between two commits, and the ranges a reader keeps track of.

#[allow(clippy::wildcard_imports)]
use super::*;

impl<F: File> Db<F> {
    /// Whether the keys of `range` in `tree` may hold other than they held as of commit `since`: no only where they
    /// cannot (`docs/design.md`, Change detection; the model of stamps, `stamps.rs`). A tree made, swapped or named
    /// again since has changed. Otherwise every subtree whose page is stamped no later than `since`, and whose entry's
    /// interval stamp is no later either, is passed over unread, and a leaf that is newer has changed: a leaf is one
    /// unit, and an entry whose interval moved is one unit, so it may say yes for a range that did not change, which
    /// costs a read again and nothing else. No more than that: an entry's interval moves where its keys do, and not
    /// where its page is only written again. A tree that is not there, or has no rows, has no pages to ask: it is
    /// answered by its name's entry in the catalog ([`Db::names_changed_since`]), which holds its root, so that every
    /// commit that changes the tree writes it again, one that makes, drops, renames, swaps, plants or empties it among
    /// them.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn changed_since(&mut self, at: At, tree: &[u8], range: &Range, since: Seq) -> Result<bool, Error> {
        let asked = self.reading(at, tree, |db, tree| {
            // A tree made since has no page older than that, and the interval of a tree's root is when it was last
            // swapped or named again: what is asked of the root says both.
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.changed_under(root, height, range, since).map(Some),
                None => Ok(None),
            }
        })?;
        match asked {
            Some(changed) => Ok(changed),
            None => {
                self.names_changed_since(at, &(Bound::Included(tree.to_vec()), Bound::Included(tree.to_vec())), since)
            }
        }
    }

    /// Whether the names of `names` in the catalog may hold other than they held as of commit `since`: no only where
    /// they cannot, asked of the catalog's pages as [`Db::changed_since`] asks a tree's, the catalog being a tree whose
    /// entries are the trees' names. A name's entry holds its tree's root, so a commit that changes the tree in any way
    /// writes it again. What the open write has touched has changed.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn names_changed_since(&mut self, at: At, names: &Range, since: Seq) -> Result<bool, Error> {
        self.record(|read| read.names(names.clone()));
        let commit = self.commit_at(at)?;
        if let Some(write) = self.write.as_ref().filter(|_| at == At::Writing)
            && write.trees.keys().any(|name| names.contains(name))
        {
            return Ok(true);
        }
        // With no catalog there is no tree: one there was at `since` was dropped.
        let Some(catalog) = commit.catalog else { return Ok(true) };
        // The catalog's root's interval is the commit that last had it give way (`Db::build`), as a tree's root's is
        // its swapped: one that gave way since covers names its other entries covered, which its entries do not say.
        self.changed_under(&Node::Page(catalog), commit.height, names, since)
    }

    fn changed_under(&mut self, node: &Node, level: u8, range: &Range, since: Seq) -> Result<bool, Error> {
        let Node::Page(child) = node else {
            // In memory: written by the write that is open, after every commit.
            return Ok(true);
        };
        // The keys the entry covers changed: it is one unit, and what lies under it says nothing of the keys that
        // came to it, which lie past what its pages cover.
        if child.interval > since {
            return Ok(true);
        }
        if child.stamp <= since {
            return Ok(false);
        }
        if level <= 1 {
            return Ok(true);
        }
        let Node::Branch(entries, _) = self.load(child, level)? else { return Ok(true) };
        let first = match &range.0 {
            Bound::Included(key) | Bound::Excluded(key) => Self::under(&entries, key),
            Bound::Unbounded => 0,
        };
        for (at, (separator, entry)) in entries.iter().enumerate().skip(first) {
            let past = match &range.1 {
                Bound::Included(end) => at > first && separator.as_slice() > end.as_slice(),
                Bound::Excluded(end) => at > first && separator.as_slice() >= end.as_slice(),
                Bound::Unbounded => false,
            };
            if past {
                break;
            }
            if self.changed_under(entry, level - 1, range, since)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether commit `seq` is of the history the open write builds on, the write's own among it: not if a recovery
    /// lost it, and not if it is not made yet. Of the write's epoch that is every commit up to the write, and of one
    /// before it those up to where it ended.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what reading where the epochs ended refuses.
    pub fn holds(&mut self, seq: Seq) -> Result<bool, Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?.seq;
        if seq == Seq::NONE || seq.epoch() == write.epoch() {
            return Ok(seq <= write);
        }
        let ended = |(epoch, place, _): &(u32, u32, u32)| *epoch == seq.epoch() && seq.place() <= *place;
        Ok(self.ends(At::Writing)?.iter().any(ended))
    }

    /// Record from here on what every read touches ([`crate::tracked`]), forgetting what was recorded before.
    pub fn track(&mut self) {
        self.tracking = Some(Ranges::new());
    }

    /// What has been recorded since [`Db::track`], and stop recording: nothing if it was not asked.
    pub fn tracked(&mut self) -> Option<Ranges> {
        self.tracking.take()
    }

    pub(super) fn record(&mut self, what: impl FnOnce(&mut Ranges)) {
        if let Some(ranges) = self.tracking.as_mut() {
            what(ranges);
        }
    }
}
