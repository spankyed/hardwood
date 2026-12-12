//! A write's changes in memory: puts, deletes, appends and links, trees made, dropped and renamed, plants, and the
//! savepoints a write is taken back to.

#[allow(clippy::wildcard_imports)]
use super::*;

impl<F: File> Db<F> {
    /// A node of `level` levels that holds nothing.
    fn nothing(&self, level: u8) -> Node {
        match level {
            0 | 1 => self.empty_leaf(),
            _ => Node::Branch(Rc::new(vec![(Sep::Own(Vec::new()), self.nothing(level - 1))]), Read::default()),
        }
    }

    /// Change a node that is in memory, reading it there first if it is a page. Whether the key was there.
    pub(super) fn change(
        &mut self,
        node: &mut Node,
        level: u8,
        key: &[u8],
        value: Option<Value>,
    ) -> Result<bool, Error> {
        self.change_with(node, level, key, |_, _| Ok(value))
    }

    /// [`Db::change`], to what `with` makes of what is under the key: nothing in the leaf is changed until it has.
    fn change_with(
        &mut self,
        node: &mut Node,
        level: u8,
        key: &[u8],
        with: impl FnOnce(&mut Self, Option<&Value>) -> Result<Option<Value>, Error>,
    ) -> Result<bool, Error> {
        if let Node::Page(child) = node {
            *node = self.load_as(child, level, true)?;
        }
        match node {
            Node::Page(_) => unreachable!("it was read into memory"),
            Node::Laid(laid, read) => {
                let place = laid.find(key);
                let was = laid.get(place);
                let value = with(self, was.as_ref())?;
                // What is shared with a mark is copied where it is changed: a page, by its count of references. A
                // buffer cut in two is a page more in memory, which is brought as what is read is, so that what the
                // write holds is weighed as often as it grows.
                let held = laid.bytes();
                let made = laid.change(key, place, value.as_ref());
                self.brought += laid.bytes().saturating_sub(held);
                if let Some(moved) = made {
                    self.moved(moved);
                } else {
                    let mut rows = laid.rows();
                    self.moved(rows.len() * size_of::<Row>());
                    match (laid.index(place), value) {
                        (Ok(at), Some(value)) => rows[at].1 = value,
                        (Ok(at), None) => drop(rows.remove(at)),
                        (Err(at), Some(value)) => rows.insert(at, (key.to_vec(), value)),
                        (Err(_), None) => {}
                    }
                    *node = Node::Leaf(Rc::new(rows), read.clone());
                }
                Ok(place.found())
            }
            Node::Leaf(rows, _) => {
                let found = rows.binary_search_by(|(held, _)| held.as_slice().cmp(key));
                let value = with(self, found.ok().map(|at| &rows[at].1))?;
                // What is shared with a mark is copied here, the first time it is changed after the mark.
                let rows = Rc::make_mut(rows);
                let after = match found {
                    Ok(at) => rows.len() - at - 1,
                    Err(at) => rows.len() - at,
                };
                if found.is_ok() != value.is_some() {
                    self.moved(after * size_of::<Row>());
                }
                match (found, value) {
                    (Ok(at), Some(value)) => rows[at].1 = value,
                    (Ok(at), None) => drop(rows.remove(at)),
                    (Err(at), Some(value)) => rows.insert(at, (key.to_vec(), value)),
                    (Err(_), None) => {}
                }
                Ok(found.is_ok())
            }
            Node::Branch(entries, _) => {
                let entries = Rc::make_mut(entries);
                if entries.is_empty() {
                    // Everything under it was cut out. What is put goes into a way down made for it.
                    entries.push((Sep::Own(Vec::new()), self.nothing(level - 1)));
                }
                let at = Self::under(entries, key);
                self.change_with(&mut entries[at].1, level - 1, key, with)
            }
        }
    }

    /// What `was` is with `bytes` after it: in a cell if a cell holds it all, and otherwise grown, with what is new in
    /// memory and what of it lay in pages of its own left there. Nothing is a change.
    fn grown(&mut self, was: Option<&Value>, bytes: &[u8]) -> Result<Value, Error> {
        if bytes.is_empty() {
            return Ok(was.cloned().unwrap_or(Value::Here(Vec::new())));
        }
        let none = Value::Here(Vec::new());
        let mut grown = match was.unwrap_or(&none) {
            Value::Here(here) if here.len() + bytes.len() <= Limits::of(self.store.page_size()).value => {
                return Ok(Value::Here([here, bytes].concat()));
            }
            Value::Here(here) => Grown::of(here),
            Value::There(spill) => self.reopened(spill)?,
            Value::Grown(grown) => Grown::clone(grown),
        };
        grown.push(bytes);
        self.merge(&mut grown)?;
        Ok(Value::Grown(Rc::new(grown)))
    }

    /// A value that lies in pages of its own, to be appended to: its whole pages left where they lie, and its last page
    /// read into memory, to be written again with what follows if it is not full. Its hash is taken on from its head
    /// and its last chunk, which lies in its last page; of one with no head, from all of it, read once. Either way it
    /// is held to what the cell says before anything is put after it.
    fn reopened(&mut self, spill: &Spill) -> Result<Grown, Error> {
        let size = self.store.page_size() as u64;
        let (mut kept, resumed) = self.lying(spill)?;
        let before = (spill.len - 1) / size * size;
        let mut last = vec![0; usize::try_from(spill.len - before).expect("it is a page or less")];
        let run = kept[kept.len() - 1];
        let page = PageNumber::new(run.page.get() + run.pages - 1).expect("a run is within the file");
        self.store.read_spilled(page, 0, &mut last)?;
        let hashing = match resumed {
            Some(mut hashing) => {
                let from = head::chunks_before_the_last(spill.len) * CHUNK as u64 - before;
                hashing.update(&last[usize::try_from(from).expect("it is within a page")..]);
                hashing
            }
            None => {
                let mut hashing = Blake3::new();
                let mut piece = vec![0; usize::try_from(size * 256).expect("a megabyte or so")];
                // Bounded by how many pieces there are, not by a place it moves on: whatever it is changed to, it ends.
                for at in (0..before).step_by(piece.len()) {
                    let take = usize::try_from((before - at).min(piece.len() as u64)).expect("a piece or less");
                    self.store.read_spilled(spill.page, at, &mut piece[..take])?;
                    hashing.update(&piece[..take]);
                }
                hashing.update(&last);
                hashing
            }
        };
        if hashing.finish_128() != spill.hash {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let tail = if spill.len.is_multiple_of(size) {
            Vec::new()
        } else {
            let at = kept.len() - 1;
            kept[at].pages -= 1;
            if kept[at].pages == 0 {
                kept.pop();
            }
            last
        };
        Ok(Grown { kept, tail, len: spill.len, hashing, hash: spill.hash })
    }

    /// Merge into a grown value's tail each run before it of no more than twice as many pages as the tail fills whole,
    /// the first run never. So each run after the first is more than twice the next, counting the last's whole pages:
    /// a value has a run for about each doubling, and a page is copied again each time the run it is in grows by half. An
    /// append that fills no page merges nothing, and writes a page and a head.
    fn merge(&mut self, grown: &mut Grown) -> Result<(), Error> {
        let size = self.store.page_size();
        while grown.kept.len() > 1 {
            let run = grown.kept[grown.kept.len() - 1];
            if run.pages > 2 * (grown.tail.len() / size) as u64 {
                break;
            }
            let mut bytes = vec![0; usize::try_from(run.pages).expect("it was in memory") * size];
            self.store.read_spilled(run.page, 0, &mut bytes)?;
            bytes.extend_from_slice(&grown.tail);
            grown.tail = bytes;
            grown.kept.pop();
        }
        Ok(())
    }

    /// Take every key of `range` out of a node that is in memory, and say how many there were. A page all of
    /// whose keys are in the range goes whole, counted by what its parent says of it and not read.
    fn cut(
        &mut self,
        node: &mut Node,
        level: u8,
        range: &Range,
        low: &[u8],
        high: Option<&[u8]>,
    ) -> Result<u64, Error> {
        if let Node::Page(child) = node {
            *node = self.load_noted(child, level)?;
        }
        // A cut changes a leaf's rows as a whole.
        if let Node::Laid(..) = node {
            *node = node.clone().by_rows();
        }
        match node {
            Node::Page(_) | Node::Laid(..) => unreachable!("it was read into memory, as rows"),
            Node::Leaf(rows, _) => {
                let before = rows.len();
                let rows = Rc::make_mut(rows);
                rows.retain(|(key, _)| !(after_start(range, key) && before_end(range, key)));
                Ok((before - rows.len()) as u64)
            }
            Node::Branch(entries, _) => {
                let entries = Rc::make_mut(entries);
                let (mut gone, mut at) = (0, 0);
                while at < entries.len() {
                    let below = if at == 0 { low.to_vec() } else { entries[at].0.to_vec() };
                    let above =
                        entries.get(at + 1).map(|(separator, _)| separator.to_vec()).or(high.map(<[u8]>::to_vec));
                    // What the first entry's keys lie above is what was handed down, which for the leftmost of a
                    // tree is no key at all: so nothing more is asked of the leftmost than of the rest.
                    let all = covers(range, &below, above.as_deref());
                    match &entries[at].1 {
                        Node::Page(child) if all => {
                            gone += child.count;
                            entries.remove(at);
                            // The keys it covered are its neighbour's now, the one before or, if it was the first,
                            // the one after: that entry's interval moves, though its page is not written.
                            let neighbour = if at > 0 { at - 1 } else { 0 };
                            let seq = self.making();
                            match entries.get_mut(neighbour) {
                                Some((_, Node::Page(under))) => under.child.interval = seq,
                                Some((_, Node::Leaf(_, read) | Node::Laid(_, read) | Node::Branch(_, read))) => {
                                    read.interval = None;
                                    // A join's keys came to its last part if it is the one before, or to its first
                                    // if it is the one after: the others cover what they covered.
                                    let grown = if at > 0 { read.parts.last_mut() } else { read.parts.first_mut() };
                                    if let Some(part) = grown {
                                        part.1 = None;
                                    }
                                }
                                None => {}
                            }
                            continue;
                        }
                        _ if misses(range, &below, above.as_deref()) => {}
                        _ => gone += self.cut(&mut entries[at].1, level - 1, range, &below, above.as_deref())?,
                    }
                    at += 1;
                }
                Ok(gone)
            }
        }
    }

    /// Whether the open write has a tree of this name.
    fn there(&mut self, tree: &[u8]) -> Result<bool, Error> {
        Ok(self.fetch(tree)?.is_some())
    }

    /// Say what the open write has under a name: a tree, or that it has taken the name's tree away.
    pub(super) fn set(&mut self, name: &[u8], tree: Option<Tree>) {
        if let Some(write) = &mut self.write {
            write.trees.insert(name.to_vec(), tree);
        }
    }

    /// Change a tree of the open write, and say what `change` answered: or `None`, if no tree has the name and
    /// none is to be made for it.
    ///
    /// This is the one way a tree is changed. The tree is the write's while it is changed, so that what only
    /// the write has is changed where it lies, and it is the write's again whatever `change` answers. A change
    /// that fails must have changed nothing a read can see: one that reads as it goes changes a copy.
    fn changing<T>(
        &mut self,
        name: &[u8],
        make: bool,
        change: impl FnOnce(&mut Self, &mut Tree) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        let (held, was_the_writes) = match write.trees.remove(name) {
            Some(Some(touched)) => (Some(touched), true),
            // Taken away by this write: the name is free, and stays so unless a tree is made.
            Some(None) => {
                write.trees.insert(name.to_vec(), None);
                (None, false)
            }
            None => {
                let newest = self.commits[self.commits.len() - 1];
                (self.committed(newest, name)?, false)
            }
        };
        let made = held.is_none() && make;
        let Some(mut held) = held.or_else(|| make.then(|| Tree::new(self.making(), Layout::default()))) else {
            return Ok(None);
        };
        let answered = change(self, &mut held);
        if was_the_writes || answered.is_ok() {
            self.set(name, Some(held));
        }
        // A tree made by what is put into it is made, as the record says and replay does: the name is new to the
        // catalog, which a listing of the trees reads.
        if made && answered.is_ok() {
            self.did(Done::Create { tree: name.to_vec(), layout: Layout::default() });
        }
        answered.map(Some)
    }

    /// The sequence number the write that is open is to be committed as.
    pub(super) fn making(&self) -> Seq {
        self.write.as_ref().map_or(Seq::NONE, |write| write.seq)
    }

    /// Make a tree that carries the summaries of `layout`.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TreeThere`] if a tree has the name; [`Error::FieldUnsound`] if a field of
    /// the layout is of a width it may not be.
    pub fn create_tree(&mut self, tree: &[u8], layout: Layout) -> Result<(), Error> {
        if self.there(tree)? {
            return Err(Error::TreeThere);
        }
        if !layout.is_sound() {
            return Err(Error::FieldUnsound);
        }
        self.set(tree, Some(Tree::new(self.making(), layout)));
        self.did(Done::Create { tree: tree.to_vec(), layout });
        Ok(())
    }

    /// Say what the write that is open did.
    fn did(&mut self, done: Done) {
        let Some(write) = self.write.as_mut() else { return };
        if let Done::Put { key, value, .. } | Done::Append { key, bytes: value, .. } = &done {
            self.brought += key.len() + value.len();
        }
        match &done {
            // Puts and deletes of keys apart, with nothing else between, come to the same whatever their order: one of
            // a key put or deleted before takes the place of that one, and the record says the key once.
            Done::Put { tree, key, .. } | Done::Delete { tree, key } => {
                match write.latest.entry((tree.clone(), key.clone())) {
                    Entry::Occupied(at) => write.done[*at.get()] = done,
                    Entry::Vacant(at) => {
                        at.insert(write.done.len());
                        write.done.push(done);
                    }
                }
            }
            _ => {
                write.latest.clear();
                write.done.push(done);
            }
        }
        // Counting is a walk of every row the write has, so it waits for an eighth of the bound to be brought in, or
        // a page: it is then a few steps for each row brought, and what the write has passes the bound by that and
        // by what one operation brings, and no more.
        let page = self.store.page_size();
        if self.brought >= (self.bound.saturating_mul(page) / 8).max(page) {
            self.brought = 0;
            if self.held_pages() > self.bound {
                // A spill is for memory: one the system refuses leaves the write as it was, to try again.
                let _ = self.spill_write();
            }
        }
    }

    /// How many pages what the write that is open has in memory would fill: none outside one. For a check of the
    /// bound.
    #[must_use]
    pub fn held_pages(&self) -> usize {
        let page = self.store.page_size();
        let trees = self.write.iter().flat_map(|write| write.trees.values().flatten());
        let bytes: usize = trees.filter_map(|tree| tree.root.as_ref()).map(|root| in_memory(root, page)).sum();
        bytes.div_ceil(page)
    }

    /// Write every node the write has in memory as a commit would, and have its trees hold them as pages
    /// (design.md, A spill). Nothing is published, and the pages are the write's own.
    ///
    /// # Errors
    ///
    /// What the store refuses. Every page the spill took is then free, and the write is as it was.
    fn spill_write(&mut self) -> Result<(), Error> {
        let mut write = self.write.take().ok_or(Error::NoWrite)?;
        let spilled = self.spill_write_of(&mut write);
        self.write = Some(write);
        spilled
    }

    fn spill_write_of(&mut self, write: &mut Write) -> Result<(), Error> {
        let seq = write.seq;
        let names: Vec<Bytes> = write
            .trees
            .iter()
            .filter(|(_, tree)| {
                tree.as_ref().is_some_and(|tree| tree.root.as_ref().is_some_and(|root| !matches!(root, Node::Page(_))))
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in &names {
            let tree = write.trees.get_mut(name).and_then(Option::as_mut).expect("it is there");
            let height = tree.height;
            self.refence(tree.root.as_mut().expect("it has one"), height, true)?;
        }
        let mut had = Had::default();
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            Self::pages_of(tree.root.as_ref().expect("it has one"), &mut had);
        }
        // A page a leaf or a branch in memory was read from is reached by nothing: the node is written again below. So
        // is a value in pages of its own that such a leaf held when it was read, and no leaf in memory holds now: put
        // over or taken away. Of them, what the write spilled since its newest mark is free now, for this spill to take,
        // since no mark has it, a mark's trees being in memory; the rest is the commit's to free. So a write spilled
        // again and again takes no more than it holds (design.md, A spill).
        let mut gone = had.read.clone();
        let mut held = BTreeSet::new();
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            values_held(tree.root.as_ref().expect("it has one"), &mut held);
        }
        // What was kept of each leaf of the write's own is as it was read, since it was last written.
        let loaded = core::mem::take(&mut write.loaded);
        let values: Vec<Spill> = gone.iter().filter_map(|page| loaded.get(page)).flatten().copied().collect();
        // One still held is held where it lies, its head and every run. One that is not, and was appended to since, has
        // what it keeps of its runs held by what was appended.
        // A value appended to whose first run it kept is held by that run, and left whole to the commit: the last page
        // the append copied away from it too, which is one page.
        for value in values.iter().filter(|value| !held.contains(&value.page.get())) {
            // A value that cannot be found where it lies is left to the commit, as one spilled before this is.
            let Ok((runs, _)) = self.lying(value) else { continue };
            let pages = runs.iter().flat_map(|run| run.page.get()..run.page.get() + run.pages);
            let pages = pages.chain(value.head.then_some(value.page.get()));
            gone.extend(pages.filter(|page| !held.contains(page)));
        }
        let floor = write.marks.last().map_or(0, |mark| mark.spilled);
        let mut after = write.spilled.split_off(floor);
        after.retain(|page| match gone.contains(page) {
            true => {
                self.space.give((*page, 1));
                false
            }
            false => true,
        });
        write.spilled.extend(after);
        // Counted first, as a commit's pages are, for the runs that hold them.
        self.plan = Plan { counting: true, ..Plan::default() };
        let mut counted = Ok(());
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            let root = tree.root.as_ref().expect("it has one");
            if let Err(refused) = self.write_tree(root, tree.height, seq, tree.layout) {
                counted = Err(refused);
                break;
            }
        }
        let plan = core::mem::take(&mut self.plan);
        #[cfg(debug_assertions)]
        let nodes = laid_out_by_the_cuts(&plan);
        let Plan { count: singles, values, .. } = plan;
        counted?;
        #[cfg(debug_assertions)]
        let counted = singles + values.iter().sum::<u64>();
        let (runs, kept_runs) = self.runs(singles, &values)?;
        let taken: Vec<Extent> = runs.iter().chain(&kept_runs).copied().collect();
        self.plan = Plan { taken, runs, kept: kept_runs, ..Plan::default() };
        let mut written = Vec::new();
        for name in &names {
            let tree = write.trees[name].as_ref().expect("it is there");
            let root = tree.root.as_ref().expect("it has one");
            match self.write_tree(root, tree.height, seq, tree.layout) {
                Ok(root) => written.push(root),
                Err(refused) => {
                    let plan = core::mem::take(&mut self.plan);
                    plan.taken.into_iter().for_each(|run| self.space.give(run));
                    return Err(refused);
                }
            }
        }
        let mut plan = core::mem::take(&mut self.plan);
        // Every page counted is placed, as in a commit: one counted and not placed would be given back unused, and
        // the count held to nothing exact.
        #[cfg(debug_assertions)]
        {
            assert_eq!(plan.placed, counted, "what a spill writes is the pages counted");
            laid_out_once(&plan, nodes);
        }
        if let Err(refused) = self.put_out(core::mem::take(&mut plan.pages), &plan.laid) {
            plan.taken.into_iter().for_each(|run| self.space.give(run));
            return Err(refused);
        }
        // What the spill took and did not fill is free again; what it filled is the write's.
        let mut unfilled: BTreeSet<u64> = BTreeSet::new();
        for (first, pages) in plan.runs.iter().chain(&plan.kept).chain(&plan.unused) {
            unfilled.extend(*first..first + pages);
        }
        for (first, pages) in &plan.taken {
            write.spilled.extend((*first..first + pages).filter(|page| !unfilled.contains(page)));
        }
        plan.runs.into_iter().chain(plan.kept).chain(plan.unused).for_each(|run| self.space.give(run));
        write.passed.extend(plan.passed);
        write.read.extend(had.read);
        for (name, (root, levels, gave_way)) in names.iter().zip(written) {
            let tree = write.trees.get_mut(name).and_then(Option::as_mut).expect("it is there");
            tree.root = root.map(Node::Page);
            tree.height = levels;
            if gave_way {
                tree.swapped = seq;
            }
        }
        Ok(())
    }

    /// What the write that is open has done, in order: what its journal record is to say.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn done(&self) -> Result<&[Done], Error> {
        Ok(&self.write.as_ref().ok_or(Error::NoWrite)?.done)
    }

    /// Take a tree away, with everything in it. Whether it was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and what reading a page can answer.
    pub fn drop_tree(&mut self, tree: &[u8]) -> Result<bool, Error> {
        let was = self.there(tree)?;
        if was {
            self.set(tree, None);
            self.did(Done::Drop { tree: tree.to_vec() });
        }
        Ok(was)
    }

    /// Give a tree another name.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::NoSuchTree`] if no tree has the name it has; [`Error::TreeThere`] if a tree
    /// has the name it is to have.
    pub fn rename(&mut self, from: &[u8], to: &[u8]) -> Result<(), Error> {
        let Some(moved) = self.fetch(from)? else { return Err(Error::NoSuchTree) };
        if self.there(to)? {
            return Err(Error::TreeThere);
        }
        self.set(from, None);
        // Under its new name it is a root this commit did not write: what was under that name is not what is.
        let moved = Tree { swapped: self.making(), ..moved };
        self.set(to, Some(moved));
        self.did(Done::Rename { from: from.to_vec(), to: to.to_vec() });
        Ok(())
    }

    /// Give each of two trees what the other holds, its layout with it.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and [`Error::NoSuchTree`] if either is not there.
    pub fn swap(&mut self, one: &[u8], other: &[u8]) -> Result<(), Error> {
        // Both are had before either is set, so there is no moment at which the write has one and not the other.
        let (Some(held), Some(others)) = (self.fetch(one)?, self.fetch(other)?) else {
            return Err(Error::NoSuchTree);
        };
        // Each name has a root this commit did not write there.
        let now = self.making();
        self.set(one, Some(Tree { swapped: now, ..others }));
        self.set(other, Some(Tree { swapped: now, ..held }));
        self.did(Done::Swap { one: one.to_vec(), other: other.to_vec() });
        Ok(())
    }

    /// Put a value under a key, over whatever is there. Whether the key was there. One whose put no journal record
    /// holds ([`Record::OPS`]) is written now into pages of the write's own, synced, read back and linked
    /// ([`Db::link`]), so that the record names where it lies; the sync is of the data file, and one that fails is the
    /// session's to end ([`Db::sync_failed`]). That is so only of a value longer than a cell holds, which alone may lie
    /// elsewhere: one a cell holds is put as any is, beside a key so long that no record holds the put, and the commit
    /// refuses what no record holds.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::ValueLacksField`] if the value is too short for a field the tree keeps a
    /// summary of; and what reading a page can answer. The write is then as it was, but for pages a long value was
    /// written into, which are the write's until it ends. A long value is answered as well what the store refuses as
    /// it is written, synced and read back.
    pub fn put(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        // One no record holds is linked from pages of the write's own, written, synced and read back now. Refused, the
        // pages are the write's until it ends. A value a cell holds lies nowhere else, so it is not linked, as one
        // sealed is not (`Hold::sealed`). A page is 4,096 bytes at least (`format::file`), so a cell holds `LIFTED`.
        let lies_elsewhere = value.len() > Limits::of(self.store.page_size()).value;
        if lies_elsewhere && (Op::Put { tree, key, value }).bytes() > Record::OPS {
            let spill = self.staged(value)?;
            return self.link(tree, key, spill);
        }
        // A tree is made by what is put into it, and only once the put is done.
        let was = self.changing(tree, true, |db, held| {
            if !held.takes(value.len() as u64) {
                return Err(Error::ValueLacksField);
            }
            let height = held.height.max(1);
            let mut root = match held.root.take() {
                Some(root) => root,
                None => db.empty_leaf(),
            };
            // Nothing is changed until the leaf is reached, and a page read on the way is the page it was.
            let was = db.change(&mut root, height, key, Some(Value::Here(value.to_vec())));
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Put { tree: tree.to_vec(), key: key.to_vec(), value: value.to_vec() });
        Ok(was.unwrap_or(false))
    }

    /// Put `bytes` at the end of what is under a key: the value with them after it, or them alone if the key had none,
    /// which makes the tree if there is none. Whether the key was there. A value longer than a cell holds is grown: the
    /// runs it lies in stay where they are, and at the commit what is new is written after a copy of its last page, with
    /// a head that lists its runs and keeps its hash before its last chunk (`format::head`). So an append writes what it
    /// adds, a page and a head, and the runs it merges, whatever the length of the value. What no journal record holds
    /// is added a record's worth at a time, all of it or, refused, none.
    ///
    /// # Errors
    ///
    /// As [`Db::put`]; and [`Error::NotTheTree`] if what the value hashes to on from where it lies is not what its cell
    /// says. The write is then as it was.
    pub fn append(&mut self, tree: &[u8], key: &[u8], bytes: &[u8]) -> Result<bool, Error> {
        // What no record holds is added a record's worth at a time, which is the same as adding it at once.
        let most = Record::OPS.saturating_sub(Op::Append { tree, key, bytes: &[] }.bytes());
        if bytes.len() > most && most > 0 {
            let mark = self.savepoint()?;
            let mut chunks = bytes.chunks(most);
            let appended = chunks
                .try_fold(None, |was, chunk| self.append_one(tree, key, chunk).map(|now| Some(was.unwrap_or(now))));
            match appended {
                Ok(_) => self.release(mark)?,
                Err(_) => self.rollback(mark)?,
            }
            return appended.map(|was| was.unwrap_or(false));
        }
        self.append_one(tree, key, bytes)
    }

    fn append_one(&mut self, tree: &[u8], key: &[u8], bytes: &[u8]) -> Result<bool, Error> {
        let was = self.changing(tree, true, |db, held| {
            let (height, layout) = (held.height.max(1), held.layout);
            let mut root = match held.root.take() {
                Some(root) => root,
                None => db.empty_leaf(),
            };
            let was = db.change_with(&mut root, height, key, |db, was| {
                let value = db.grown(was, bytes)?;
                if takes(layout, value.len()) { Ok(Some(value)) } else { Err(Error::ValueLacksField) }
            });
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Append { tree: tree.to_vec(), key: key.to_vec(), bytes: bytes.to_vec() });
        Ok(was.unwrap_or(false))
    }

    /// If what is under a key is `expected`, make it `new`: for each, `None` is the key not being there. Whether
    /// anything was done. A key that is not there and is not wanted makes no tree.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn compare_and_put(
        &mut self,
        tree: &[u8],
        key: &[u8],
        expected: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<bool, Error> {
        if self.get(At::Writing, tree, key)?.as_deref() != expected {
            return Ok(false);
        }
        match new {
            Some(new) => self.put(tree, key, new)?,
            None => self.delete(tree, key)?,
        };
        Ok(true)
    }

    /// Put a value under a key that is not there, and leave one that is. Whether it was put.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn insert_if_absent(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        self.compare_and_put(tree, key, None, Some(value))
    }

    /// Take a key away. Whether it was there.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn delete(&mut self, tree: &[u8], key: &[u8]) -> Result<bool, Error> {
        let was = self.changing(tree, false, |db, held| {
            let height = held.height;
            match &mut held.root {
                Some(root) => db.change(root, height, key, None),
                None => Ok(false),
            }
        })?;
        let was = was.unwrap_or(false);
        if was {
            self.did(Done::Delete { tree: tree.to_vec(), key: key.to_vec() });
        }
        Ok(was)
    }

    /// Take every key of a range away, and say how many there were.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn delete_range(&mut self, tree: &[u8], range: &Range) -> Result<u64, Error> {
        let gone = self.changing(tree, false, |db, held| {
            let height = held.height;
            match &mut held.root {
                // All of a tree goes without a page of it read.
                Some(Node::Page(child)) if matches!(range, (Bound::Unbounded, Bound::Unbounded)) => {
                    let gone = child.count;
                    (held.root, held.height) = (None, 0);
                    Ok(gone)
                }
                Some(root) => {
                    // A cut takes pages out as it goes and reads others. It is made of a copy, which shares
                    // every node it does not change and is the tree only once the cut is whole.
                    let mut cut = root.clone();
                    let gone = db.cut(&mut cut, height, range, &[], None)?;
                    *root = cut;
                    Ok(gone)
                }
                None => Ok(0),
            }
        })?;
        let gone = gone.unwrap_or(0);
        if gone > 0 {
            self.did(Done::DeleteRange { tree: tree.to_vec(), range: range.clone() });
        }
        Ok(gone)
    }

    /// Do again what a journal record says was done: what replay is.
    ///
    /// # Errors
    ///
    /// What the call it is would answer; and [`Error::NotTheTree`] for an epoch's end, which is no write's to
    /// do but the epoch commit's.
    pub fn apply(&mut self, op: &Op<'_>) -> Result<(), Error> {
        let range = |start: Bound<&[u8]>, end: Bound<&[u8]>| (start.map(<[u8]>::to_vec), end.map(<[u8]>::to_vec));
        match *op {
            Op::Put { tree, key, value } => self.put(tree, key, value).map(|_| ()),
            Op::Delete { tree, key } => self.delete(tree, key).map(|_| ()),
            Op::DeleteRange { tree, start, end } => self.delete_range(tree, &range(start, end)).map(|_| ()),
            Op::Create { tree, layout } => self.create_tree(tree, layout),
            Op::Drop { tree } => self.drop_tree(tree).map(|_| ()),
            Op::Rename { from, to } => self.rename(from, to),
            Op::Swap { one, other } => self.swap(one, other),
            Op::Ended { epoch, place } => self.ended(epoch, place),
            Op::Link { tree, key, value } => self.link(tree, key, value).map(|_| ()),
            Op::Append { tree, key, bytes } => self.append(tree, key, bytes).map(|_| ()),
            Op::Plant { tree, root, extents } => self.plant(tree, &Planted::of(&root, extents)),
            // What it says is in the record replayed, and nothing of the tree is changed by it.
            Op::Maintains => Ok(()),
        }
    }

    /// Put under a key a value that lies in pages of its own already, written there outside the write and as long as
    /// `value` says: what was staged, linked. Nothing of it is read or written. Its pages are the tree's from the commit on,
    /// taken out of what is free then wherever they lie, past the end of what is given out among them; until then they are
    /// the lease's that keeps them from every write. Whether the key was there.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::ValueLacksField`]; and what reading a page can answer. The write is then as it was. A value
    /// a cell could hold is no value that lies elsewhere, and its commit is refused.
    pub fn link(&mut self, tree: &[u8], key: &[u8], value: Spill) -> Result<bool, Error> {
        // What is staged lies in one run, and has no head.
        if value.head {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let was = self.changing(tree, true, |db, held| {
            if !held.takes(value.len) {
                return Err(Error::ValueLacksField);
            }
            let height = held.height.max(1);
            let mut root = match held.root.take() {
                Some(root) => root,
                None => db.empty_leaf(),
            };
            let was = db.change(&mut root, height, key, Some(Value::There(value)));
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Link { tree: tree.to_vec(), key: key.to_vec(), value });
        Ok(was.unwrap_or(false))
    }

    /// Make a tree of what was built aside (`load`), under a name no tree has: its pages are not read or written, and
    /// are the tree's from the commit on, taken out of what is free then wherever they lie, as a value linked is
    /// ([`Db::link`]). The commit is what made the tree, and the commit that last made its root a page it did not write.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TreeThere`]; [`Error::FieldUnsound`]; and [`Error::NotTheTree`] for a root stamped
    /// at none or at this write's number or after, which its pages were not written before, or that lies in none of the
    /// extents named. The write is then as it was.
    pub fn plant(&mut self, tree: &[u8], planted: &Planted) -> Result<(), Error> {
        if self.there(tree)? {
            return Err(Error::TreeThere);
        }
        if !planted.layout.is_sound() {
            return Err(Error::FieldUnsound);
        }
        let (now, root) = (self.making(), planted.root);
        let lies = planted.extents().any(|(first, pages)| (first..first + pages).contains(&root.page.get()));
        if root.stamp == Seq::NONE || root.stamp >= now || !lies {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        let root = Under::new(Child { interval: now, ..root }, &planted.summary);
        let layout = planted.layout;
        self.set(
            tree,
            Some(Tree { root: Some(Node::Page(root)), height: planted.height, created: now, swapped: now, layout }),
        );
        self.did(Done::Plant { tree: tree.to_vec(), planted: planted.clone() });
        Ok(())
    }

    /// Say that the write changes how what it writes is stored and not what it means: a fold or a merge of an index
    /// (`docs/design.md`, Maintenance commits). Its commit says so to whoever reads what it changed
    /// ([`crate::tracked::Ranges::maintains`]), who may pass it over. Nothing here holds the write to it; said more
    /// than once, it is said once.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn maintains(&mut self) -> Result<(), Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?;
        if !write.done.contains(&Done::Maintains) {
            self.did(Done::Maintains);
        }
        Ok(())
    }

    /// Say where an epoch ended, in the epochs tree: the place of its last commit, and the epoch of the commit
    /// that says so, which is this write's. What an epoch commit does, and nothing else.
    ///
    /// # Errors
    ///
    /// As [`Db::put`].
    pub fn ended(&mut self, epoch: u32, place: u32) -> Result<(), Error> {
        let mut value = [0; 8];
        value[..4].copy_from_slice(&place.to_be_bytes());
        value[4..].copy_from_slice(&self.making().epoch().to_be_bytes());
        self.changing(EPOCHS, true, |db, held| {
            let height = held.height.max(1);
            let mut root = match held.root.take() {
                Some(root) => root,
                None => db.empty_leaf(),
            };
            let was = db.change(&mut root, height, &epoch.to_be_bytes(), Some(Value::Here(value.to_vec())));
            (held.root, held.height) = (Some(root), height);
            was
        })?;
        self.did(Done::Ended { epoch, place });
        Ok(())
    }

    /// Where each epoch ended, as a commit has it: the epoch, the place of its last commit, and the epoch of the
    /// commit that says so. In order of epoch.
    ///
    /// # Errors
    ///
    /// What reading the tree can answer, and [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn ends(&mut self, at: At) -> Result<Vec<(u32, u32, u32)>, Error> {
        let all = (Bound::Unbounded, Bound::Unbounded);
        let rows = match self.scan(at, EPOCHS, &all, false, usize::MAX) {
            Err(Error::NoSuchTree) => return Ok(Vec::new()),
            rows => rows?,
        };
        let word = |bytes: &[u8]| bytes.first_chunk::<4>().map(|four| u32::from_be_bytes(*four));
        rows.iter()
            .map(|(key, value)| match (word(key), word(value), value.get(4..).and_then(word)) {
                (Some(epoch), Some(place), Some(by)) if key.len() == 4 && value.len() == 8 => Ok((epoch, place, by)),
                _ => Err(Error::NotTheTree(Malformed::Reserved)),
            })
            .collect()
    }

    /// The content hash of every tree as of a commit: the wrapping sum of each tree's, least significant byte
    /// first. What a commit's record carries, and replay is held to.
    ///
    /// # Errors
    ///
    /// What reading the catalog can answer, and [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn content(&mut self, at: At) -> Result<Hash128, Error> {
        let mut sum = 0u128;
        for tree in self.trees(at)? {
            sum = sum.wrapping_add(self.content_hash(at, &tree)?);
        }
        Ok(sum.to_le_bytes())
    }

    /// Set a mark, and say its number: one more than the marks there are.
    ///
    /// A mark is what the write's trees are, each of which shares its nodes with the write until the write
    /// changes them. So setting one costs a count for each tree the write has touched, and what it holds is the
    /// nodes changed after it.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`].
    pub fn savepoint(&mut self) -> Result<usize, Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        write.marks.push(Mark {
            trees: write.trees.clone(),
            done: write.done.len(),
            spilled: write.spilled.len(),
            read: write.read.len(),
            passed: write.passed.len(),
        });
        // What was done before the mark is what a rollback to it keeps, and nothing after it takes its place.
        write.latest.clear();
        Ok(write.marks.len())
    }

    /// Put everything back as it was when a mark was set, and take that mark and every later one away.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], and [`Error::NoSuchMark`] if the mark was never set or has been taken away.
    pub fn rollback(&mut self, mark: usize) -> Result<(), Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        if mark == 0 || mark > write.marks.len() {
            return Err(Error::NoSuchMark);
        }
        write.marks.truncate(mark);
        let Mark { trees, done, spilled, read, passed } = write.marks.pop().unwrap_or_default();
        write.trees = trees;
        write.done.truncate(done);
        write.latest.clear();
        // A mark's trees are in memory and reach nothing spilled after it: that is free now.
        let after: Vec<u64> = write.spilled.drain(spilled..).collect();
        write.read.truncate(read);
        write.passed.truncate(passed);
        after.into_iter().for_each(|page| self.space.give((page, 1)));
        Ok(())
    }

    /// Take a mark and every later one away, and keep what was done since.
    ///
    /// # Errors
    ///
    /// As [`Db::rollback`].
    pub fn release(&mut self, mark: usize) -> Result<(), Error> {
        let write = self.write.as_mut().ok_or(Error::NoWrite)?;
        if mark == 0 || mark > write.marks.len() {
            return Err(Error::NoSuchMark);
        }
        write.marks.truncate(mark - 1);
        Ok(())
    }
}
