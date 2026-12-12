//! The read path: a tree's pages found, believed and read, by key, by range, by count and by rank, with what each
//! summary says; and a commit's root followed.

#[allow(clippy::wildcard_imports)]
use super::*;

impl<F: File> Db<F> {
    /// Fill `into` from `runs`, one after another: as many bytes as it is long.
    pub(super) fn read_runs(&mut self, runs: &[Run], into: &mut [u8]) -> Result<(), Error> {
        let size = self.store.page_size() as u64;
        let mut at = 0;
        for run in runs {
            let take = usize::try_from(run.pages * size).unwrap_or(usize::MAX).min(into.len() - at);
            self.store.read_spilled(run.page, 0, &mut into[at..at + take])?;
            at += take;
        }
        Ok(())
    }

    /// Where a value that lies in pages of its own lies, in runs the file holds: one, or as its head says. Of one with a
    /// head, also its hash as it was before its last chunk, to be given that chunk again.
    pub(super) fn lying(&mut self, spill: &Spill) -> Result<(Vec<Run>, Option<Blake3>), Error> {
        let size = self.store.page_size() as u64;
        if !spill.head {
            self.store.holds(spill.page, spill.len)?;
            return Ok((vec![Run { page: spill.page, pages: spill.len.div_ceil(size) }], None));
        }
        let page = self.head_of(spill)?;
        let head = Head::read(&page)?;
        let runs: Vec<Run> = head.runs().collect();
        for run in &runs {
            self.store.holds(run.page, run.pages * size)?;
        }
        Ok((runs, Some(head.resumed())))
    }

    /// A value's head, read from the file and held to the value: whole, a head, and of the length and the hash its
    /// cell says. It is read where it lies each time, as the value is: a page kept of its number may be another's.
    pub(super) fn head_of(&mut self, spill: &Spill) -> Result<Vec<u8>, Error> {
        let size = self.store.page_size();
        self.store.holds(spill.page, size as u64)?;
        let mut page = vec![0; size];
        self.store.read_spilled(spill.page, 0, &mut page)?;
        let head = Head::read(&page)?;
        if (head.len(), head.hash()) != (spill.len, spill.hash) {
            return Err(Error::NotTheTree(Malformed::Reserved));
        }
        Ok(page)
    }

    /// The pages a value that lies in pages of its own takes: its head, if it has one, and its runs.
    pub(super) fn extents(&mut self, spill: &Spill) -> Result<Vec<Extent>, Error> {
        let (runs, _) = self.lying(spill)?;
        let head = spill.head.then_some((spill.page.get(), 1));
        Ok(head.into_iter().chain(runs.iter().map(|run| (run.page.get(), run.pages))).collect())
    }

    /// The bytes of a value the write appended to, held to its hash.
    fn grown_bytes(&mut self, grown: &Grown) -> Result<Bytes, Error> {
        let size = self.store.page_size();
        let kept: usize = grown.kept.iter().map(|run| run.pages as usize * size).sum();
        let mut bytes = vec![0; kept];
        self.read_runs(&grown.kept, &mut bytes)?;
        bytes.extend_from_slice(&grown.tail);
        if Blake3::of(&bytes) == grown.hash { Ok(bytes) } else { Err(Error::NotTheTree(Malformed::Reserved)) }
    }

    pub(super) fn whole(&mut self, prefix: &[u8], part: &Part<'_>) -> Result<Bytes, Error> {
        let mut bytes = [prefix, part.here].concat();
        if let Some(rest) = &part.rest {
            bytes.extend(self.spilled(rest)?);
        }
        Ok(bytes)
    }

    /// A row's value, read where it lies if that is not in memory.
    fn value(&mut self, value: &Value) -> Result<Bytes, Error> {
        match value {
            Value::Here(bytes) => Ok(bytes.clone()),
            Value::There(spill) => self.spilled(spill),
            Value::Grown(grown) => self.grown_bytes(grown),
        }
    }

    /// What `with` answers of a row's value, given it where it is in memory and not copied, or put together once
    /// from where it lies.
    fn value_with<T>(&mut self, value: &Value, with: impl FnOnce(&[u8]) -> T) -> Result<T, Error> {
        match value {
            Value::Here(bytes) => Ok(with(bytes)),
            Value::There(spill) => Ok(with(&self.spilled(spill)?)),
            Value::Grown(grown) => Ok(with(&self.grown_bytes(grown)?)),
        }
    }

    /// The summary of a row's value, which is read for it only if the tree keeps one.
    pub(super) fn summary_of(&mut self, layout: Layout, value: &Value) -> Result<Summary, Error> {
        match value {
            Value::Here(bytes) => Ok(Summary::of(layout, bytes)),
            _ if layout.summary() == 0 => Ok(Summary::NONE),
            value => Ok(Summary::of(layout, &self.value(value)?)),
        }
    }

    /// The node a page is, read into memory. A page `level` levels above nothing is a leaf at one and a branch
    /// above that, or it is not the tree's.
    pub(super) fn load(&mut self, child: &Child, level: u8) -> Result<Node, Error> {
        self.load_as(child, level, false)
    }

    /// Note what a page of a commit before names, loaded for the write that is open to change (`changing`): what finding what its
    /// commit stops using would read the page again for (W6). A page of the write's own is not noted.
    ///
    /// A commit changes the catalog as it builds, with the write taken out to be built from: what it loads then is
    /// noted beside the write, for the same commit to find.
    fn note(&mut self, changing: bool, child: &Child, parts: Parts) {
        if !changing {
            return;
        }
        match self.write.as_mut() {
            Some(write) if write.seq != child.stamp => _ = write.noted.insert(child.page.get(), (*child, parts)),
            Some(_) => {}
            None => _ = self.noted_building.insert(child.page.get(), (*child, parts)),
        }
    }

    /// [`Db::load`], of a node a write is to change: a leaf laid as the writer lays it is held as its page's bytes
    /// (W5), with the rests of its long keys read and each held to its hash, after just what its rows are held to.
    pub(super) fn load_as(&mut self, child: &Child, level: u8, changing: bool) -> Result<Node, Error> {
        self.load_given(child, level, changing, changing)
    }

    /// [`Db::load`], of a node the write takes in as rows to change them as a whole: a leaf a cut changes, a root's one
    /// child that it gives way to, a neighbour read aside to be joined. What it names is noted as for any node a write
    /// changes (W6), and a leaf is not held as its page's bytes.
    pub(super) fn load_noted(&mut self, child: &Child, level: u8) -> Result<Node, Error> {
        self.load_given(child, level, false, true)
    }

    /// The node a page is: a leaf laid as the writer lays it held as its page's bytes if `laid`, and what it names
    /// noted for the write if `noted`.
    fn load_given(&mut self, child: &Child, level: u8, laid: bool, noted: bool) -> Result<Node, Error> {
        let changing = noted;
        let bytes = self.store.page(&mut self.kept, child.page, Some((child.checksum, child.stamp)))?;
        let kind = page::Header::read(&bytes)?.kind;
        // The one look that says a leaf is laid gathers its cells that have anything elsewhere (W19): of a leaf laid
        // and already held to what a read holds it to, they are all that is wanted of its cells.
        let mut lying: Vec<(Option<Spill>, Option<Spill>)> = Vec::new();
        let held_laid = kind == Kind::Leaf
            && level == 1
            && laid
            && !self.holds_rows()
            && Leaf::open(&bytes).is_ok_and(|leaf| {
                leaf.laid_with(|_, cell| {
                    if cell.key.rest.is_some() || cell.value.rest.is_some() {
                        lying.push((cell.key.rest, cell.value.rest));
                    }
                })
            });
        match (kind, level) {
            // Its structure is held: a read walked it, each value's pages held to the file, each key's rest read and
            // held to its hash, and each key after the one before. Nothing of that is asked again.
            (Kind::Leaf, 1) if held_laid && self.store.structure_held(child.page, (child.checksum, child.stamp)) => {
                #[cfg(debug_assertions)]
                {
                    self.leaf_walks = (self.leaf_walks.0 + 1, self.leaf_walks.1 + 1);
                }
                let mut rests: BTreeMap<[u8; 16], Bytes> = BTreeMap::new();
                let mut spills = Vec::new();
                for (key, value) in lying {
                    spills.extend(key.into_iter().chain(value));
                    if let Some(rest) = key.filter(|rest| !rests.contains_key(&rest.hash)) {
                        let bytes = self.spilled(&rest)?;
                        rests.insert(rest.hash, bytes);
                    }
                }
                self.brought += bytes.len() + rests.values().map(Vec::len).sum::<usize>();
                let laid = Buffer::of(Rc::clone(&bytes), rests);
                if let Some(write) = self.write.as_mut().filter(|write| write.seq == child.stamp) {
                    write.loaded.insert(child.page.get(), laid.spills().collect());
                }
                self.note(changing, child, (spills, Vec::new()));
                Ok(Node::Laid(Laid::one(laid, u128::from_le_bytes(child.hash)), Read::of(child)))
            }
            (Kind::Leaf, 1) if held_laid => {
                let leaf = Leaf::open(&bytes)?;
                #[cfg(debug_assertions)]
                {
                    // The look that it is laid, and the walk that holds it to what a read would.
                    self.leaf_walks = (self.leaf_walks.0 + 1, self.leaf_walks.1 + 2);
                }
                let size = self.store.page_size() as u64;
                let mut rests: BTreeMap<[u8; 16], Bytes> = BTreeMap::new();
                let mut spills = Vec::new();
                for nth in 0..leaf.len() {
                    let cell = leaf.cell(nth)?;
                    spills.extend(cell.key.rest.into_iter().chain(cell.value.rest));
                    if let Some(rest) = cell.value.rest {
                        self.store.holds(rest.page, if rest.head { size } else { rest.len })?;
                    }
                    if let Some(rest) = cell.key.rest.filter(|rest| !rests.contains_key(&rest.hash)) {
                        let bytes = self.spilled(&rest)?;
                        rests.insert(rest.hash, bytes);
                    }
                    // Keys out of order are a page no writer writes: every key begins with the prefix, so what follows
                    // it, here and where it goes on, is in the order the keys are.
                    if nth > 0 {
                        fn after<'a>(
                            cell: &Cell<'a>,
                            rests: &'a BTreeMap<[u8; 16], Bytes>,
                        ) -> impl Iterator<Item = &'a u8> {
                            let rest = cell.key.rest.map_or(&[][..], |rest| &rests[&rest.hash][..]);
                            cell.key.here.iter().chain(rest)
                        }
                        if after(&leaf.cell(nth - 1)?, &rests).cmp(after(&cell, &rests)) != Ordering::Less {
                            return Err(Error::NotTheTree(Malformed::Reserved));
                        }
                    }
                }
                self.brought += bytes.len() + rests.values().map(Vec::len).sum::<usize>();
                let laid = Buffer::of(Rc::clone(&bytes), rests);
                if let Some(write) = self.write.as_mut().filter(|write| write.seq == child.stamp) {
                    write.loaded.insert(child.page.get(), laid.spills().collect());
                }
                self.note(changing, child, (spills, Vec::new()));
                // What its rows hash to is what its parent says, as the path of rows would sum it from them.
                Ok(Node::Laid(Laid::one(laid, u128::from_le_bytes(child.hash)), Read::of(child)))
            }
            (Kind::Leaf, 1) => {
                let leaf = Leaf::open(&bytes)?;
                #[cfg(test)]
                if laid && !self.holds_rows() {
                    self.changed_as_rows += 1;
                }
                let mut rows = Vec::with_capacity(leaf.len());
                let mut spills = Vec::new();
                for cell in leaf.cells() {
                    let cell = cell?;
                    spills.extend(cell.key.rest.into_iter().chain(cell.value.rest));
                    let value = match cell.value.rest {
                        // Asked of the file and not read: a length is what a page says.
                        Some(rest) => {
                            let size = self.store.page_size() as u64;
                            self.store.holds(rest.page, if rest.head { size } else { rest.len })?;
                            Value::There(rest)
                        }
                        None => Value::Here(cell.value.here.to_vec()),
                    };
                    let key = self.whole(leaf.prefix(), &cell.key)?;
                    // Keys out of order are a page no writer writes, and no search of it is to be answered.
                    if rows.last().is_some_and(|(before, _): &Row| *before >= key) {
                        return Err(Error::NotTheTree(Malformed::Reserved));
                    }
                    rows.push((key, value));
                }
                self.brought += bytes_of(&rows).max(bytes.len());
                self.as_rows += 1;
                if let Some(write) = self.write.as_mut().filter(|write| write.seq == child.stamp) {
                    let there = rows.iter().filter_map(|(_, value)| match value {
                        Value::There(rest) => Some(*rest),
                        _ => None,
                    });
                    write.loaded.insert(child.page.get(), there.collect());
                }
                self.note(changing, child, (spills, Vec::new()));
                Ok(Node::Leaf(Rc::new(rows), Read::of(child)))
            }
            (Kind::Branch, 2..) => {
                let branch = Branch::open(&bytes)?;
                // Every separator whole, one after another in one buffer (W24): where each ends, and what its
                // entry says of its child.
                // No more than the page holds beside what each entry says of its child, and the prefix once an
                // entry: a key that goes on elsewhere is longer, and the buffer grows for it.
                let room =
                    bytes.len().saturating_sub(branch.len() * Child::BYTES) + branch.len() * branch.prefix().len();
                let mut keys: Vec<u8> = Vec::with_capacity(room);
                let mut ends: Vec<(u32, Under)> = Vec::with_capacity(branch.len());
                let (mut spills, mut children) = (Vec::new(), Vec::with_capacity(branch.len()));
                for entry in branch.entries() {
                    let entry = entry?;
                    spills.extend(entry.key.rest);
                    children.push(entry.child);
                    let from = keys.len();
                    keys.extend_from_slice(branch.prefix());
                    keys.extend_from_slice(entry.key.here);
                    if let Some(rest) = &entry.key.rest {
                        keys.extend(self.spilled(rest)?);
                    }
                    // The first is the fence, which a search does not look at; the rest are in order.
                    if let [.., (_, _), (before, _)] = ends[..] {
                        let last = ends.len() - 1;
                        if keys[ends[last - 1].0 as usize..before as usize] >= keys[from..] {
                            return Err(Error::NotTheTree(Malformed::Reserved));
                        }
                    }
                    ends.push((keys.len() as u32, Under::new(entry.child, entry.summary)));
                }
                let keys = Rc::new(keys);
                let mut from = 0;
                let entries: Vec<(Sep, Node)> = ends
                    .into_iter()
                    .map(|(to, under)| {
                        let separator = Sep::Read(Rc::clone(&keys), from, to);
                        from = to;
                        (separator, Node::Page(under))
                    })
                    .collect();
                self.brought += bytes.len();
                self.as_rows += 1;
                self.note(changing, child, (spills, children));
                Ok(Node::Branch(Rc::new(entries), Read::of(child)))
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => Err(Error::NotTheTree(Malformed::NotA(Kind::Branch))),
            (Kind::Branch | Kind::Head | Kind::Space, _) => Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
    }

    /// Which entry of a branch a key is under: the last whose separator is not past it, and the first if none.
    pub(super) fn under(entries: &[(Sep, Node)], key: &[u8]) -> usize {
        entries.iter().skip(1).take_while(|(separator, _)| separator.as_slice() <= key).count()
    }

    pub(super) fn get_in(&mut self, node: &Node, level: u8, key: &[u8]) -> Result<Option<Bytes>, Error> {
        self.get_in_with(node, level, key, <[u8]>::to_vec)
    }

    /// What `with` answers of what is under `key` in `node`, given it and not copied: none, and `with` not called, if
    /// the key is not there.
    fn get_in_with<T>(
        &mut self,
        node: &Node,
        level: u8,
        key: &[u8],
        with: impl FnOnce(&[u8]) -> T,
    ) -> Result<Option<T>, Error> {
        match node {
            Node::Page(child) => self.get_on_page_with(child, level, key, with),
            Node::Leaf(rows, _) => match rows.binary_search_by(|(held, _)| held.as_slice().cmp(key)) {
                Ok(at) => self.value_with(&rows[at].1, with).map(Some),
                Err(_) => Ok(None),
            },
            Node::Laid(laid, _) => match laid.get(laid.find(key)) {
                Some(value) => self.value_with(&value, with).map(Some),
                None => Ok(None),
            },
            Node::Branch(entries, _) if entries.is_empty() => Ok(None),
            Node::Branch(entries, _) => self.get_in_with(&entries[Self::under(entries, key)].1, level - 1, key, with),
        }
    }

    /// What is under `key` in the page `child` and those under it, each searched in its bytes and not turned into rows:
    /// a branch's separators and a leaf's keys compared where they lie, and only the value found copied out. Each page
    /// is first held to what [`Db::load`] holds it to, so that it is refused exactly where turning it into rows is.
    #[cfg(test)]
    pub(super) fn get_on_page(&mut self, child: &Child, level: u8, key: &[u8]) -> Result<Option<Bytes>, Error> {
        self.get_on_page_with(child, level, key, <[u8]>::to_vec)
    }

    /// [`Db::get_on_page`], with the value found given to `with` where it lies in its leaf and not copied out; one that
    /// lies in pages of its own is put together once, for the call.
    fn get_on_page_with<T>(
        &mut self,
        child: &Child,
        level: u8,
        key: &[u8],
        with: impl FnOnce(&[u8]) -> T,
    ) -> Result<Option<T>, Error> {
        let (mut child, mut level) = (*child, level);
        let mut with = Some(with);
        loop {
            self.gone_into += 1;
            if level == 1 {
                match self.get_in_parts(&child, key, with.take().expect("it is given once"))? {
                    Ok(answer) => return Ok(answer),
                    Err(given_back) => with = Some(given_back),
                }
            }
            let (bytes, is_leaf) = self.believed(&child, level)?;
            if is_leaf {
                let with = with.take().expect("it is given once");
                let leaf = Leaf::open(&bytes)?;
                let Ok(at) = cells::find(&leaf, key, |rest| self.spilled(rest))? else {
                    return Ok(None);
                };
                // Where a value that lies elsewhere lies was held with the leaf.
                let value = leaf.cell(at)?.value;
                return match value.rest {
                    Some(rest) => Ok(Some(with(&self.spilled(&rest)?))),
                    None => Ok(Some(with(value.here))),
                };
            }
            let branch = Branch::open(&bytes)?;
            if branch.is_empty() {
                return Ok(None);
            }
            // The last entry whose separator is not past the key, and the first if none is: the first's separator
            // is the branch's fence, and not looked at.
            let past = cells::below(branch.len() - 1, true, |nth| {
                cells::order(branch.prefix(), &branch.entry(nth + 1)?.key, key, |rest| self.spilled(rest))
            })?;
            child = branch.entry(past)?.child;
            level -= 1;
        }
    }

    /// The bytes of the page `child` is, and whether it is a leaf: a page `level` levels above nothing is a leaf at one
    /// and a branch above that, or it is not the tree's. It is held to its structure once for as long as it is believed
    /// (R3): the pass is over every cell or entry, and refuses what turning the page into rows refuses.
    /// A get of a leaf by parts (R13), where it may be read so: `with` given the value found, or nothing if the key
    /// is not there; or `with` given back, and nothing read, where the leaf is to be read whole. That is where the
    /// tree does not read by parts, where the leaf is among the pages kept, where it was never summed whole and
    /// held to its structure as its parent has it, where it was the last leaf read by parts, so that a leaf read
    /// again and again is kept, and where what the page begins with is no longer the child's, which the whole read
    /// then says.
    fn get_in_parts<T, W: FnOnce(&[u8]) -> T>(
        &mut self,
        child: &Child,
        key: &[u8],
        with: W,
    ) -> Result<Result<Option<T>, W>, Error> {
        let expected = (child.checksum, child.stamp);
        let number = child.page.get();
        if !self.in_parts || !self.store.structure_held(child.page, expected) {
            return Ok(Err(with));
        }
        if self.parted == Some(number) || self.kept.has(child.page) {
            return Ok(Err(with));
        }
        self.parted = Some(number);
        let mut parts = core::mem::take(&mut self.parts);
        parts.resize(self.store.page_size(), 0);
        // Nothing is to be read of what was not copied: where a build checks itself, what was there is not a page's.
        #[cfg(debug_assertions)]
        parts.fill(0xd5);
        let answer = self.searched_in_parts(child, key, with, &mut parts);
        self.parts = parts;
        answer
    }

    /// [`Db::get_in_parts`] of a leaf that may be read so, its parts copied into `parts`, each where it lies in its
    /// page: the leaf's header, prefix and slots; of each cell the search looks at, its first bytes and then its
    /// key's if they go further; and the cell found.
    fn searched_in_parts<T, W: FnOnce(&[u8]) -> T>(
        &mut self,
        child: &Child,
        key: &[u8],
        with: W,
        parts: &mut [u8],
    ) -> Result<Result<Option<T>, W>, Error> {
        /// What is copied first of a leaf, where its header, its prefix and its slots most often end: no page is
        /// shorter.
        const HEAD: usize = 256;
        /// What is copied of a cell before its lengths are known.
        const LOOK: usize = 64;
        let (page, size) = (child.page, parts.len());
        self.store.part(page, 0, &mut parts[..HEAD])?;
        if !Store::<F>::begins_as(&parts[..HEAD], (child.checksum, child.stamp)) {
            return Ok(Err(with));
        }
        let leaf = Leaf::open(parts)?;
        let (len, slots) = (leaf.len(), leaf.head());
        if slots > HEAD {
            self.store.part(page, HEAD, &mut parts[HEAD..slots])?;
        }
        let found = cells::search(len, |nth| -> Result<Ordering, Error> {
            let begins = Leaf::open(parts)?.begins(nth)?;
            let look = begins + LOOK.min(size - begins);
            self.store.part(page, begins, &mut parts[begins..look])?;
            let (to_key, _) = Leaf::open(parts)?.extent(begins)?;
            let end = (begins + to_key).min(size);
            if end > look {
                self.store.part(page, look, &mut parts[look..end])?;
            }
            let leaf = Leaf::open(parts)?;
            cells::order(leaf.prefix(), &leaf.key(nth)?, key, |rest| self.spilled(rest))
        })?;
        let Ok(at) = found else { return Ok(Ok(None)) };
        let begins = Leaf::open(parts)?.begins(at)?;
        let (_, to_end) = Leaf::open(parts)?.extent(begins)?;
        let end = (begins + to_end).min(size);
        self.store.part(page, begins, &mut parts[begins..end])?;
        // Where a value that lies elsewhere lies was held with the leaf.
        let value = Leaf::open(parts)?.cell(at)?.value;
        match value.rest {
            Some(rest) => Ok(Ok(Some(with(&self.spilled(&rest)?)))),
            None => Ok(Ok(Some(with(value.here)))),
        }
    }

    fn believed(&mut self, child: &Child, level: u8) -> Result<(Rc<[u8]>, bool), Error> {
        let expected = (child.checksum, child.stamp);
        let bytes = self.store.page(&mut self.kept, child.page, Some(expected))?;
        match (page::Header::read(&bytes)?.kind, level) {
            (Kind::Leaf, 1) => {
                if !self.store.structure_held(child.page, expected) {
                    self.believe_leaf(&Leaf::open(&bytes)?)?;
                    self.store.hold_structure(child.page, expected);
                }
                Ok((bytes, true))
            }
            (Kind::Branch, 2..) => {
                if !self.store.structure_held(child.page, expected) {
                    self.believe_branch(&Branch::open(&bytes)?)?;
                    self.store.hold_structure(child.page, expected);
                }
                Ok((bytes, false))
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => Err(Error::NotTheTree(Malformed::NotA(Kind::Branch))),
            (Kind::Branch | Kind::Head | Kind::Space, _) => Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf))),
        }
    }

    /// The cells of a leaf whose keys are in `range`. A leaf's keys are in order, so they lie together: each end is
    /// searched for, and no cell between is looked at.
    fn cells_within(&mut self, leaf: &Leaf<'_>, range: &Range) -> Result<core::ops::Range<usize>, Error> {
        let mut below = |key: &[u8], or_at: bool| -> Result<usize, Error> {
            cells::below(leaf.len(), or_at, |nth| {
                cells::order(leaf.prefix(), &leaf.cell(nth)?.key, key, |rest| self.spilled(rest))
            })
        };
        let start = match &range.0 {
            Bound::Unbounded => 0,
            Bound::Included(start) => below(start, false)?,
            Bound::Excluded(start) => below(start, true)?,
        };
        let end = match &range.1 {
            Bound::Unbounded => leaf.len(),
            Bound::Included(end) => below(end, true)?,
            Bound::Excluded(end) => below(end, false)?,
        };
        Ok(start..end)
    }

    /// The entries of a branch under which a key of `range` may be: each covers from its separator up to but not the
    /// next one's, the first from wherever the branch does and the last to wherever it does, so they lie together and
    /// each end is searched for. The first entry's separator is the branch's fence, and not looked at.
    fn entries_within(&mut self, branch: &Branch<'_>, range: &Range) -> Result<core::ops::Range<usize>, Error> {
        if branch.is_empty() {
            return Ok(0..0);
        }
        // How many entries after the first have a separator before `key`, or before it or at it.
        let mut below = |key: &[u8], or_at: bool| -> Result<usize, Error> {
            cells::below(branch.len() - 1, or_at, |nth| {
                cells::order(branch.prefix(), &branch.entry(nth + 1)?.key, key, |rest| self.spilled(rest))
            })
        };
        // An entry is all before the range where the next one's separator is not past the range's start.
        let start = match &range.0 {
            Bound::Unbounded => 0,
            Bound::Included(start) | Bound::Excluded(start) => below(start, true)?,
        };
        // And all after it where its own separator is past the range's end, or at an end that is left out. The first
        // covers from no higher than no key, which only an end before every key leaves out.
        let end = match &range.1 {
            Bound::Unbounded => branch.len(),
            Bound::Excluded(end) if end.is_empty() => 0,
            Bound::Included(end) => 1 + below(end, true)?,
            Bound::Excluded(end) => 1 + below(end, false)?,
        };
        Ok(start..end)
    }

    /// Whether every key under the entry `nth` of a branch is in `range` at its start, and at its end. `within` are
    /// the entries a key of the range may be under ([`Db::entries_within`]), of which only the first can begin before
    /// the range and only the last end after it; `from` and `to` are whether the branch itself begins in the range
    /// and ends in it, which is what its first entry and its last do.
    fn covered(
        &mut self,
        branch: &Branch<'_>,
        nth: usize,
        within: &core::ops::Range<usize>,
        range: &Range,
        (from, to): (bool, bool),
    ) -> Result<(bool, bool), Error> {
        let mut order = |nth: usize, key: &[u8]| -> Result<Ordering, Error> {
            cells::order(branch.prefix(), &branch.entry(nth)?.key, key, |rest| self.spilled(rest))
        };
        let from = match &range.0 {
            _ if nth == 0 => from,
            Bound::Unbounded => true,
            _ if nth > within.start => true,
            Bound::Included(start) => order(nth, start)? != Ordering::Less,
            Bound::Excluded(start) => order(nth, start)? == Ordering::Greater,
        };
        let to = match &range.1 {
            _ if nth + 1 == branch.len() => to,
            Bound::Unbounded => true,
            _ if nth + 1 < within.end => true,
            Bound::Included(end) | Bound::Excluded(end) => order(nth + 1, end)? != Ordering::Greater,
        };
        Ok((from, to))
    }

    /// [`Db::walk`], of the page `child` and those under it, each walked where the store has it and not turned into
    /// rows (R8): `key` is where each row's key is put together for `each`, and a value is given as it lies in its
    /// leaf, or read where it lies elsewhere.
    fn walk_on_page(
        &mut self,
        child: &Child,
        level: u8,
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
        key: &mut Bytes,
    ) -> Result<bool, Error> {
        if level == 1
            && let Some(more) = self.walk_in_parts(child, range, backward, each, key)?
        {
            return Ok(more);
        }
        let (bytes, is_leaf) = self.believed(child, level)?;
        if !is_leaf {
            let branch = Branch::open(&bytes)?;
            let within = self.entries_within(&branch, range)?;
            for nth in 0..within.len() {
                let entry = branch.entry(if backward { within.end - 1 - nth } else { within.start + nth })?;
                if !self.walk_on_page(&entry.child, level - 1, range, backward, each, key)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        self.walk_leaf(&Leaf::open(&bytes)?, range, backward, each, key)
    }

    /// [`Db::walk_on_page`], of a leaf this tree has held whole and does not keep, read into bytes the tree has
    /// and not kept (R16): a walk of more leaves than are kept asks the allocator for no page and pushes out
    /// nothing that is kept. None, and nothing given, where the leaf is not read so, as [`Db::get_in_parts`]
    /// says, but that a leaf walked again is read so again: the walk then reads the page whole.
    fn walk_in_parts(
        &mut self,
        child: &Child,
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
        key: &mut Bytes,
    ) -> Result<Option<bool>, Error> {
        let expected = (child.checksum, child.stamp);
        if !self.in_parts || !self.store.structure_held(child.page, expected) || self.kept.has(child.page) {
            return Ok(None);
        }
        let mut parts = core::mem::take(&mut self.parts);
        parts.resize(self.store.page_size(), 0);
        let walked = self.store.part(child.page, 0, &mut parts).map_err(Error::from).and_then(|()| {
            // What the page begins with is held to its parent, as a get by parts holds it.
            if !Store::<F>::begins_as(&parts, expected) {
                return Ok(None);
            }
            self.walk_leaf(&Leaf::open(&parts)?, range, backward, each, key).map(Some)
        });
        self.parts = parts;
        walked
    }

    /// The rows of a leaf that are within a range, given to `each` in order: whether it asked for more.
    fn walk_leaf(
        &mut self,
        leaf: &Leaf<'_>,
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
        key: &mut Bytes,
    ) -> Result<bool, Error> {
        let within = self.cells_within(leaf, range)?;
        // The leaf's prefix is written once, and each key's part after it over the one before (R14).
        let prefix = leaf.prefix().len();
        key.clear();
        key.extend_from_slice(leaf.prefix());
        self.key_bytes += prefix as u64;
        for nth in 0..within.len() {
            let at = if backward { within.end - 1 - nth } else { within.start + nth };
            // A row that lies whole in its leaf, as most do, is read as its key's part and its value and given.
            // One that goes on elsewhere is read apart, so that no cell is put together every row to find that
            // it does not (R17).
            let more = match leaf.cell_here(at)? {
                Some((here, value)) => {
                    key.truncate(prefix);
                    key.extend_from_slice(here);
                    self.key_bytes += here.len() as u64;
                    each(key, value)
                }
                None => self.row_elsewhere(leaf, at, prefix, key, each)?,
            };
            if !more {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The row of a walk at `at` in a leaf, whose key or value goes on in pages of its own, given to `each`
    /// whole: whether it asked for more. `key` has the leaf's prefix, `prefix` bytes, and then what it will.
    #[cold]
    #[inline(never)]
    fn row_elsewhere(
        &mut self,
        leaf: &Leaf<'_>,
        at: usize,
        prefix: usize,
        key: &mut Bytes,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<bool, Error> {
        let cell = leaf.cell(at)?;
        key.truncate(prefix);
        key.extend_from_slice(cell.key.here);
        self.key_bytes += cell.key.here.len() as u64;
        if let Some(rest) = &cell.key.rest {
            key.extend(self.spilled(rest)?);
        }
        Ok(match cell.value.rest {
            Some(rest) => each(key, &self.spilled(&rest)?),
            None => each(key, cell.value.here),
        })
    }

    /// [`Db::count_in`], of the page `child` and those under it, each searched where the store has it (R8). `covered`
    /// is whether the page's keys begin in the range, and whether they end in it.
    fn count_on_page(&mut self, child: &Child, level: u8, range: &Range, covered: (bool, bool)) -> Result<u64, Error> {
        let (bytes, is_leaf) = self.believed(child, level)?;
        if is_leaf {
            return Ok(self.cells_within(&Leaf::open(&bytes)?, range)?.len() as u64);
        }
        let branch = Branch::open(&bytes)?;
        let within = self.entries_within(&branch, range)?;
        let mut count = 0;
        for nth in within.clone() {
            let under = branch.entry(nth)?.child;
            // A page all of whose keys are in the range is counted by what the branch says of it, and not read.
            count += match self.covered(&branch, nth, &within, range, covered)? {
                (true, true) => under.count,
                covered => self.count_on_page(&under, level - 1, range, covered)?,
            };
        }
        Ok(count)
    }

    /// [`Db::summary_in`], of the page `child` and those under it, as [`Db::count_on_page`] counts them.
    fn summary_on_page(
        &mut self,
        child: &Child,
        level: u8,
        layout: Layout,
        range: &Range,
        covered: (bool, bool),
    ) -> Result<Summary, Error> {
        let (bytes, is_leaf) = self.believed(child, level)?;
        let mut summary = Summary::NONE;
        if is_leaf {
            let leaf = Leaf::open(&bytes)?;
            for nth in self.cells_within(&leaf, range)? {
                let value = leaf.cell(nth)?.value;
                // A summary is asked only of a tree that keeps one, so a value that lies elsewhere is read for it.
                summary = summary.with(match value.rest {
                    None => Summary::of(layout, value.here),
                    Some(rest) => Summary::of(layout, &self.spilled(&rest)?),
                });
            }
            return Ok(summary);
        }
        let branch = Branch::open(&bytes)?;
        let within = self.entries_within(&branch, range)?;
        for nth in within.clone() {
            let entry = branch.entry(nth)?;
            summary = summary.with(match self.covered(&branch, nth, &within, range, covered)? {
                (true, true) => Summary::read(layout, &Under::new(entry.child, entry.summary).summary),
                covered => self.summary_on_page(&entry.child, level - 1, layout, range, covered)?,
            });
        }
        Ok(summary)
    }

    /// [`Db::select_in`], of the page `child` and those under it, each read where the store has it (R8): a branch's
    /// entries are passed over by the count each has, and only the row found is copied out.
    fn select_on_page(&mut self, child: &Child, level: u8, mut n: u64) -> Result<Option<(Bytes, Bytes)>, Error> {
        let (mut child, mut level) = (*child, level);
        loop {
            let (bytes, is_leaf) = self.believed(&child, level)?;
            if is_leaf {
                let leaf = Leaf::open(&bytes)?;
                let Some(nth) = usize::try_from(n).ok().filter(|nth| *nth < leaf.len()) else { return Ok(None) };
                let cell = leaf.cell(nth)?;
                let key = self.whole(leaf.prefix(), &cell.key)?;
                let value = match cell.value.rest {
                    Some(rest) => self.spilled(&rest)?,
                    None => cell.value.here.to_vec(),
                };
                return Ok(Some((key, value)));
            }
            let mut under = None;
            for entry in Branch::open(&bytes)?.entries() {
                let entry = entry?.child;
                if n < entry.count {
                    under = Some(entry);
                    break;
                }
                n -= entry.count;
            }
            let Some(under) = under else { return Ok(None) };
            child = under;
            level -= 1;
        }
    }

    /// Hold a leaf to what turning it into rows holds it to, and refuse what that refuses, in its order: each cell to
    /// the page, the pages a value lies in elsewhere to the file, and the rest of a key that lies elsewhere read and
    /// held to its hash. Each key is read once, and kept until the one after it is held to come after it.
    fn believe_leaf(&mut self, leaf: &Leaf<'_>) -> Result<(), Error> {
        let size = self.store.page_size() as u64;
        let mut before: Option<Held<'_>> = None;
        for cell in leaf.cells() {
            let cell = cell?;
            if let Some(rest) = cell.value.rest {
                self.store.holds(rest.page, if rest.head { size } else { rest.len })?;
            }
            let key = self.held(&cell.key)?;
            if before.is_some_and(|before| before.bytes() >= key.bytes()) {
                return Err(Error::NotTheTree(Malformed::Reserved));
            }
            before = Some(key);
        }
        Ok(())
    }

    /// In a build with checks, hold a page a build laid to its structure as a read would, and refuse as it would
    /// (W26): the store that laid it is spared that pass when it reads the page back, so the layout is held to the
    /// reading here, in every test and every simulated run.
    #[cfg(debug_assertions)]
    pub(super) fn hold_laid(&mut self, bytes: &[u8]) -> Result<(), Error> {
        match page::Header::read(bytes)?.kind {
            Kind::Leaf => self.believe_leaf(&Leaf::open(bytes)?)?,
            Kind::Branch => self.believe_branch(&Branch::open(bytes)?)?,
            Kind::Head | Kind::Space => return Ok(()),
        }
        self.laid_held += 1;
        Ok(())
    }

    /// Hold a branch to what turning it into entries holds it to, as [`Db::believe_leaf`] a leaf: each entry to the
    /// page, and the rest of a separator that lies elsewhere read and held to its hash.
    fn believe_branch(&mut self, branch: &Branch<'_>) -> Result<(), Error> {
        let mut before: Option<Held<'_>> = None;
        for (nth, entry) in branch.entries().enumerate() {
            let entry = entry?;
            let key = self.held(&entry.key)?;
            if before.is_some_and(|before| before.bytes() >= key.bytes()) {
                return Err(Error::NotTheTree(Malformed::Reserved));
            }
            // The first is the fence, which a search does not look at.
            before = (nth > 0).then_some(key);
        }
        Ok(())
    }

    /// A key of a page as a hold has it, after the page's prefix: what its cell holds, and all of it if it lies in
    /// part elsewhere, read and held to its hash.
    pub(super) fn held<'a>(&mut self, key: &Part<'a>) -> Result<Held<'a>, Error> {
        let whole = match &key.rest {
            Some(rest) => Some([key.here, &self.spilled(rest)?].concat()),
            None => None,
        };
        Ok(Held { here: key.here, whole })
    }

    /// Every row of `node` that is in `range`, in order or backward, until `each` says to stop. Whether it went
    /// on to the end.
    fn walk(
        &mut self,
        node: &Node,
        level: u8,
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<bool, Error> {
        match node {
            Node::Page(child) => {
                // Where each key is put together: room for a prefix and what a cell holds of a key, asked for once.
                let limits = Limits::of(self.store.page_size());
                let mut key = Vec::with_capacity(limits.prefix + limits.key);
                self.walk_on_page(child, level, range, backward, each, &mut key)
            }
            Node::Laid(..) => self.walk(&node.clone().by_rows(), level, range, backward, each),
            Node::Leaf(rows, _) => {
                for nth in 0..rows.len() {
                    let (key, value) = &rows[if backward { rows.len() - 1 - nth } else { nth }];
                    if !(after_start(range, key) && before_end(range, key)) {
                        continue;
                    }
                    let more = match value {
                        Value::Here(bytes) => each(key, bytes),
                        value => each(key, &self.value(value)?),
                    };
                    if !more {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Node::Branch(entries, _) => {
                let order: Vec<usize> =
                    if backward { (0..entries.len()).rev().collect() } else { (0..entries.len()).collect() };
                for at in order {
                    // The first entry covers from wherever the branch does, which is no higher than no key.
                    let low: &[u8] = if at == 0 { &[] } else { &entries[at].0 };
                    let high = entries.get(at + 1).map(|(separator, _)| separator.as_slice());
                    if misses(range, low, high) {
                        continue;
                    }
                    if !self.walk(&entries[at].1, level - 1, range, backward, each)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
        }
    }

    /// How many keys of `node` are in `range`, where the node covers from `low` up to but not `high`.
    fn count_in(
        &mut self,
        node: &Node,
        level: u8,
        range: &Range,
        low: &[u8],
        high: Option<&[u8]>,
    ) -> Result<u64, Error> {
        // A page all of whose keys are in the range is counted by what its parent says of it, and not read. What
        // a page's keys lie between is what was handed down: no key at all for the leftmost, whatever separator
        // it has, so nothing is asked of the leftmost that is not asked of the rest.
        let all = covers(range, low, high);
        match node {
            Node::Page(child) if all => Ok(child.count),
            Node::Page(child) => self.count_on_page(child, level, range, covered(range, low, high)),
            Node::Leaf(rows, _) => {
                Ok(rows.iter().filter(|(key, _)| after_start(range, key) && before_end(range, key)).count() as u64)
            }
            Node::Laid(..) => self.count_in(&node.clone().by_rows(), level, range, low, high),
            Node::Branch(entries, _) => {
                let mut count = 0;
                for (at, (separator, child)) in entries.iter().enumerate() {
                    let below = if at == 0 { low } else { separator.as_slice() };
                    let above = entries.get(at + 1).map(|(separator, _)| separator.as_slice()).or(high);
                    if misses(range, below, above) {
                        continue;
                    }
                    count += self.count_in(child, level - 1, range, below, above)?;
                }
                Ok(count)
            }
        }
    }

    /// The tree a commit has under a name, from the commit's catalog.
    pub(super) fn committed(&mut self, commit: Commit, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let Some(catalog) = commit.catalog else { return Ok(None) };
        // Found before in this catalog, it is not searched for again (R6). A catalog is what its root's parent says
        // of it: its page, its checksum and its stamp.
        let which = (catalog.child.page, catalog.child.checksum, catalog.child.stamp);
        if self.found.0 != Some(which) {
            self.found = (Some(which), Vec::new());
        }
        if let Some((_, found)) = self.found.1.iter().find(|(name, _)| name.as_slice() == tree) {
            return Ok(found.clone());
        }
        self.searched += 1;
        let found = match self.get_in(&Node::Page(catalog), commit.height, tree)? {
            None => None,
            Some(bytes) => {
                let entry = catalog::Entry::read(&bytes)?;
                let root = entry.root.map(|(page, checksum, stamp)| {
                    let (interval, count, hash) = (entry.swapped, entry.count, entry.hash);
                    Node::Page(Under::new(Child { page, checksum, stamp, interval, count, hash }, entry.summary))
                });
                let (height, created, swapped, layout) = (entry.height, entry.created, entry.swapped, entry.layout);
                Some(Tree { root, height, created, swapped, layout })
            }
        };
        // No more names are kept than a read is likely to ask of: past that, the oldest found goes.
        if self.found.1.len() == FOUND {
            self.found.1.remove(0);
        }
        self.found.1.push((tree.to_vec(), found.clone()));
        Ok(found)
    }

    /// The tree the open write has under a name, if it has one: its own if it has touched it, and the newest
    /// commit's if not. It is a copy that shares every node with the write's, so it costs a count, and nothing is
    /// taken out of the write to have it.
    pub(super) fn fetch(&mut self, tree: &[u8]) -> Result<Option<Tree>, Error> {
        let write = self.write.as_ref().ok_or(Error::NoWrite)?;
        match write.trees.get(tree) {
            Some(touched) => Ok(touched.clone()),
            None => {
                let newest = self.commits[self.commits.len() - 1];
                self.committed(newest, tree)
            }
        }
    }

    /// Read the tree a read at `at` sees: `read` is given the tree, or nothing if it is not there.
    pub(super) fn reading<T>(
        &mut self,
        at: At,
        tree: &[u8],
        read: impl FnOnce(&mut Self, Option<&Tree>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        // Whatever keys it asks of, a read's answer is of the tree being there and of its layout: its name in the
        // catalog, which a make, a drop, a rename and a swap change.
        self.record(|ranges| ranges.name(tree));
        let commit = self.commit_at(at)?;
        let seen = if at == At::Writing { self.fetch(tree)? } else { self.committed(commit, tree)? };
        read(self, seen.as_ref())
    }

    /// The commit that made `tree`, if it is there: what an index is known by (`docs/design.md`, The maintainer). It goes
    /// with the tree when the tree is named again or swapped, and a tree made again, after a drop, is another. A tree
    /// the open write made was made by its commit. A read of it records the name, as every read does.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], [`Error::NoSuchHold`], and what reading a page can answer.
    pub fn made(&mut self, at: At, tree: &[u8]) -> Result<Option<Seq>, Error> {
        self.reading(at, tree, |_, tree| Ok(tree.map(|tree| tree.created)))
    }

    /// The names of the trees there are, in order.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`], [`Error::NoSuchHold`], and what reading a page can answer.
    pub fn trees(&mut self, at: At) -> Result<Vec<Bytes>, Error> {
        self.record(|read| read.names((Bound::Unbounded, Bound::Unbounded)));
        let commit = self.commit_at(at)?;
        let mut names: Vec<Bytes> = Vec::new();
        if let Some(catalog) = commit.catalog {
            let all = (Bound::Unbounded, Bound::Unbounded);
            self.walk(&Node::Page(catalog), commit.height, &all, false, &mut |name, _| {
                names.push(name.to_vec());
                true
            })?;
        }
        if let Some(write) = self.write.as_ref().filter(|_| at == At::Writing) {
            names.retain(|name| !write.trees.contains_key(name));
            names.extend(write.trees.iter().filter(|(_, tree)| tree.is_some()).map(|(name, _)| name.clone()));
            names.sort();
        }
        Ok(names)
    }

    /// The value under a key.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn get(&mut self, at: At, tree: &[u8], key: &[u8]) -> Result<Option<Bytes>, Error> {
        self.get_with(at, tree, key, <[u8]>::to_vec)
    }

    /// What `with` answers of the value under a key, given it where it is and not copied out: none, and `with` not
    /// called, if the key is not there. A value that lies in its leaf is given as the leaf has it; one that lies in
    /// pages of its own is put together once, for the call.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn get_with<T>(
        &mut self,
        at: At,
        tree: &[u8],
        key: &[u8],
        with: impl FnOnce(&[u8]) -> T,
    ) -> Result<Option<T>, Error> {
        self.record(|read| read.key(tree, key));
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.get_in_with(root, height, key, with),
                None => Ok(None),
            }
        })
    }

    /// What is under each of `keys`, which are in order, given to `each` where it is and not copied out: `each` is
    /// called once for every key, in their order, with how many keys come before it and what is under it, or none
    /// if the key is not there. A key given twice is answered twice.
    ///
    /// The tree is gone down once for them all (E4): each page on the keys' paths is gone into once, however many
    /// of the keys are under it.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfOrder`] where a key is before the one given before it, with no key answered and nothing
    /// read; and as [`Db::trees`].
    pub fn get_many_with<K: AsRef<[u8]>>(
        &mut self,
        at: At,
        tree: &[u8],
        keys: &[K],
        each: &mut dyn FnMut(usize, Option<&[u8]>),
    ) -> Result<(), Error> {
        if keys.windows(2).any(|pair| pair[0].as_ref() > pair[1].as_ref()) {
            return Err(Error::OutOfOrder);
        }
        self.record(|read| keys.iter().for_each(|key| read.key(tree, key.as_ref())));
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.many_in(root, height, keys, 0, each),
                None => {
                    (0..keys.len()).for_each(|nth| each(nth, None));
                    Ok(())
                }
            }
        })
    }

    /// [`Db::get_many_with`] of `keys` under `node`, the first of them with `first` keys before it in the list.
    fn many_in<K: AsRef<[u8]>>(
        &mut self,
        node: &Node,
        level: u8,
        keys: &[K],
        first: usize,
        each: &mut dyn FnMut(usize, Option<&[u8]>),
    ) -> Result<(), Error> {
        match node {
            Node::Page(child) => self.many_on_page(child, level, keys, first, each),
            Node::Leaf(rows, _) => {
                for (nth, key) in keys.iter().enumerate() {
                    match rows.binary_search_by(|(held, _)| held.as_slice().cmp(key.as_ref())) {
                        Ok(at) => self.value_with(&rows[at].1, |value| each(first + nth, Some(value)))?,
                        Err(_) => each(first + nth, None),
                    }
                }
                Ok(())
            }
            Node::Laid(laid, _) => {
                for (nth, key) in keys.iter().enumerate() {
                    match laid.get(laid.find(key.as_ref())) {
                        Some(value) => self.value_with(&value, |value| each(first + nth, Some(value)))?,
                        None => each(first + nth, None),
                    }
                }
                Ok(())
            }
            Node::Branch(entries, _) if entries.is_empty() => {
                (0..keys.len()).for_each(|nth| each(first + nth, None));
                Ok(())
            }
            Node::Branch(entries, _) => {
                let mut from = 0;
                while from < keys.len() {
                    // The keys under the entry the first is under: those before the next entry's separator.
                    let under = Self::under(entries, keys[from].as_ref());
                    let run = match entries.get(under + 1) {
                        Some((next, _)) => {
                            1 + cells::run_before(&keys[from + 1..], |key| {
                                Ok::<bool, Error>(key.as_ref() < next.as_slice())
                            })?
                        }
                        None => keys.len() - from,
                    };
                    self.many_in(&entries[under].1, level - 1, &keys[from..from + run], first + from, each)?;
                    from += run;
                }
                Ok(())
            }
        }
    }

    /// [`Db::many_in`] of the page `child` and those under it, each searched in its bytes as a get searches it
    /// ([`Db::get_on_page_with`]). One key is got as a get gets it, its leaf by parts where it may be. Several are
    /// looked for in the page read whole: a branch gives each of its children the keys under it, and a leaf's
    /// cells are searched for each key from where the key before it was found or would have been.
    fn many_on_page<K: AsRef<[u8]>>(
        &mut self,
        child: &Child,
        level: u8,
        keys: &[K],
        first: usize,
        each: &mut dyn FnMut(usize, Option<&[u8]>),
    ) -> Result<(), Error> {
        if let [key] = keys {
            if self.get_on_page_with(child, level, key.as_ref(), |value| each(first, Some(value)))?.is_none() {
                each(first, None);
            }
            return Ok(());
        }
        self.gone_into += 1;
        let (bytes, is_leaf) = self.believed(child, level)?;
        if is_leaf {
            let leaf = Leaf::open(&bytes)?;
            // No cell before `from` is at or past a key left, and `last` is where the key before was found.
            let (mut from, mut last) = (0, None);
            for (nth, key) in keys.iter().enumerate() {
                let key = key.as_ref();
                // A key given again is answered as it was, and one after it is looked for from the cell after the
                // one it was found at, or from the cell it would have been at.
                if nth == 0 || keys[nth - 1].as_ref() != key {
                    let found = cells::search_from(leaf.len(), from, |at| {
                        self.looked += 1;
                        cells::order(leaf.prefix(), &leaf.cell(at)?.key, key, |rest| self.spilled(rest))
                    })?;
                    (from, last) = match found {
                        Ok(at) => (at + 1, Some(at)),
                        Err(at) => (at, None),
                    };
                }
                let Some(at) = last else {
                    each(first + nth, None);
                    continue;
                };
                // Where a value that lies elsewhere lies was held with the leaf.
                let value = leaf.cell(at)?.value;
                match value.rest {
                    Some(rest) => each(first + nth, Some(&self.spilled(&rest)?)),
                    None => each(first + nth, Some(value.here)),
                }
            }
            return Ok(());
        }
        let branch = Branch::open(&bytes)?;
        if branch.is_empty() {
            (0..keys.len()).for_each(|nth| each(first + nth, None));
            return Ok(());
        }
        let mut from = 0;
        while from < keys.len() {
            // The last entry whose separator is not past the key, and the first if none is, as a get finds it.
            let key = keys[from].as_ref();
            let under = cells::below(branch.len() - 1, true, |nth| {
                cells::order(branch.prefix(), &branch.entry(nth + 1)?.key, key, |rest| self.spilled(rest))
            })?;
            // The keys under it: those before the next entry's separator, the first of which this one is.
            let run = if under + 1 < branch.len() {
                let next = branch.entry(under + 1)?.key;
                1 + cells::run_before(&keys[from + 1..], |key| {
                    let order = cells::order(branch.prefix(), &next, key.as_ref(), |rest| self.spilled(rest))?;
                    Ok::<bool, Error>(order == Ordering::Greater)
                })?
            } else {
                keys.len() - from
            };
            let under_it = branch.entry(under)?.child;
            self.many_on_page(&under_it, level - 1, &keys[from..from + run], first + from, each)?;
            from += run;
        }
        Ok(())
    }

    /// The keys of a range and what is under them, in order from its start or backward from its end, and no more
    /// than `limit` of them.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn scan(
        &mut self,
        at: At,
        tree: &[u8],
        range: &Range,
        backward: bool,
        limit: usize,
    ) -> Result<Vec<(Bytes, Bytes)>, Error> {
        let mut rows = Vec::new();
        if limit == 0 {
            // Nothing is read but that the tree is there.
            self.reading(at, tree, |_, _| Ok(()))?;
            return Ok(rows);
        }
        self.scan_with(at, tree, range, backward, &mut |key, value| {
            rows.push((key.to_vec(), value.to_vec()));
            rows.len() < limit
        })?;
        Ok(rows)
    }

    /// The keys of a range and what is under them, in order from its start or backward from its end, each given to
    /// `each` where it is and not copied out, until `each` answers that it wants no more. A key is put together where
    /// the scan keeps one for all its rows, a value that lies in its leaf is given as the leaf has it, and one that
    /// lies in pages of its own is put together once, for the call.
    ///
    /// A read that is tracked records what it passed over: up to the key `each` stopped at, and the whole range if it
    /// did not stop.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn scan_with(
        &mut self,
        at: At,
        tree: &[u8],
        range: &Range,
        backward: bool,
        each: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), Error> {
        // The key it stopped at is kept only for a read that is tracked.
        let (tracked, mut stopped) = (self.tracking.is_some(), None);
        self.reading(at, tree, |db, tree| {
            if let Some((root, height)) = tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                db.walk(root, height, range, backward, &mut |key, value| {
                    let more = each(key, value);
                    if !more && tracked {
                        stopped = Some(key.to_vec());
                    }
                    more
                })?;
            }
            Ok(())
        })?;
        self.record(|ranges| {
            let read = match (stopped, backward) {
                (Some(last), false) => (range.0.clone(), Bound::Included(last)),
                (Some(last), true) => (Bound::Included(last), range.1.clone()),
                (None, _) => range.clone(),
            };
            ranges.range(tree, read);
        });
        Ok(())
    }

    /// How many keys a range holds.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn count(&mut self, at: At, tree: &[u8], range: &Range) -> Result<u64, Error> {
        self.record(|read| read.range(tree, range.clone()));
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.count_in(root, height, range, &[], None),
                None => Ok(0),
            }
        })
    }

    /// How many keys are under a node, by what is in memory and what each page's parent says.
    fn count_of(node: &Node) -> u64 {
        match node {
            Node::Page(under) => under.count,
            Node::Leaf(rows, _) => rows.len() as u64,
            Node::Laid(laid, _) => laid.len() as u64,
            Node::Branch(entries, _) => entries.iter().map(|(_, child)| Self::count_of(child)).sum(),
        }
    }

    /// The content hash of what is under a node, the same way.
    fn hash_of(node: &Node) -> u128 {
        match node {
            Node::Page(under) => u128::from_le_bytes(under.hash),
            Node::Leaf(rows, _) => rows.iter().fold(0, |hash, (key, value)| hash.wrapping_add(value.lift(key))),
            Node::Laid(..) => Self::hash_of(&node.clone().by_rows()),
            Node::Branch(entries, _) => {
                entries.iter().fold(0, |hash, (_, child)| hash.wrapping_add(Self::hash_of(child)))
            }
        }
    }

    /// The row of `node` with `n` rows before it.
    fn select_in(&mut self, node: &Node, level: u8, mut n: u64) -> Result<Option<(Bytes, Bytes)>, Error> {
        match node {
            Node::Page(under) if n >= under.count => Ok(None),
            Node::Page(under) => self.select_on_page(under, level, n),
            Node::Leaf(rows, _) => match usize::try_from(n).ok().and_then(|n| rows.get(n)) {
                Some((key, value)) => Ok(Some((key.clone(), self.value(value)?))),
                None => Ok(None),
            },
            Node::Laid(laid, _) => match usize::try_from(n).ok().and_then(|n| laid.nth(n)) {
                Some((key, value)) => Ok(Some((key, self.value(&value)?))),
                None => Ok(None),
            },
            Node::Branch(entries, _) => {
                for (_, child) in entries.iter() {
                    let under = Self::count_of(child);
                    if n < under {
                        return self.select_in(child, level - 1, n);
                    }
                    n -= under;
                }
                Ok(None)
            }
        }
    }

    /// The summary of the rows of `node` that are in `range`, where the node covers from `low` up to but not
    /// `high`. A page all of whose keys are in the range is summed by what its parent says of it, and not read.
    #[allow(clippy::too_many_arguments, reason = "what a node covers is three things, and a range and a layout")]
    fn summary_in(
        &mut self,
        node: &Node,
        level: u8,
        layout: Layout,
        range: &Range,
        low: &[u8],
        high: Option<&[u8]>,
    ) -> Result<Summary, Error> {
        let all = covers(range, low, high);
        match node {
            Node::Page(under) if all => Ok(Summary::read(layout, &under.summary)),
            Node::Page(under) => self.summary_on_page(under, level, layout, range, covered(range, low, high)),
            Node::Laid(..) => self.summary_in(&node.clone().by_rows(), level, layout, range, low, high),
            Node::Leaf(rows, _) => {
                let within = rows.iter().filter(|(key, _)| after_start(range, key) && before_end(range, key));
                let mut summary = Summary::NONE;
                for (_, value) in within {
                    summary = summary.with(self.summary_of(layout, value)?);
                }
                Ok(summary)
            }
            Node::Branch(entries, _) => {
                let mut summary = Summary::NONE;
                for (at, (separator, child)) in entries.iter().enumerate() {
                    let below = if at == 0 { low } else { separator.as_slice() };
                    let above = entries.get(at + 1).map(|(separator, _)| separator.as_slice()).or(high);
                    if misses(range, below, above) {
                        continue;
                    }
                    summary = summary.with(self.summary_in(child, level - 1, layout, range, below, above)?);
                }
                Ok(summary)
            }
        }
    }

    /// The summary of a range of a tree, and how many rows it is of, if the tree keeps what `kept` asks after.
    pub(super) fn summary(
        &mut self,
        at: At,
        tree: &[u8],
        range: &Range,
        kept: fn(&Layout) -> bool,
    ) -> Result<Summary, Error> {
        self.reading(at, tree, |db, tree| {
            let layout = tree.map(|tree| tree.layout).unwrap_or_default();
            if !kept(&layout) {
                return Err(Error::NoSuchSummary);
            }
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.summary_in(root, height, layout, range, &[], None),
                None => Ok(Summary::NONE),
            }
        })
    }

    /// The sum of the tree's summed field over a range. It is exact: a field is at most eight bytes.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchSummary`] if the tree keeps no sum, and as [`Db::trees`].
    pub fn sum(&mut self, at: At, tree: &[u8], range: &Range) -> Result<u128, Error> {
        self.record(|read| read.range(tree, range.clone()));
        Ok(self.summary(at, tree, range, |layout| layout.sum.is_some())?.sum)
    }

    /// The least and the greatest of the tree's field over a range, if any key is in the range.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchSummary`] if the tree keeps neither, and as [`Db::trees`].
    pub fn least_and_greatest(&mut self, at: At, tree: &[u8], range: &Range) -> Result<Option<(u128, u128)>, Error> {
        self.record(|read| read.range(tree, range.clone()));
        let summary = self.summary(at, tree, range, |layout| layout.least_and_greatest.is_some())?;
        Ok((summary.least <= summary.greatest).then_some((summary.least, summary.greatest)))
    }

    /// The tree's content hash: the sum of [`lift`] over its rows.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn content_hash(&mut self, at: At, tree: &[u8]) -> Result<u128, Error> {
        self.record(|read| read.tree(tree));
        self.reading(at, tree, |_, tree| Ok(tree.and_then(|tree| tree.root.as_ref()).map_or(0, Self::hash_of)))
    }

    /// How many keys come before a key, whether or not the key is there.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn rank(&mut self, at: At, tree: &[u8], key: &[u8]) -> Result<u64, Error> {
        self.count(at, tree, &(Bound::Unbounded, Bound::Excluded(key.to_vec())))
    }

    /// The key with `n` keys before it, and what is under it.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn select(&mut self, at: At, tree: &[u8], n: u64) -> Result<Option<(Bytes, Bytes)>, Error> {
        self.reading(at, tree, |db, tree| {
            match tree.and_then(|tree| tree.root.as_ref().map(|root| (root, tree.height))) {
                Some((root, height)) => db.select_in(root, height, n),
                None => Ok(None),
            }
        })
        .inspect(|found| {
            // Every key up to the one found, whose count before it is what found it; the whole tree if none was.
            let read = match found {
                Some((key, _)) => (Bound::Unbounded, Bound::Included(key.clone())),
                None => (Bound::Unbounded, Bound::Unbounded),
            };
            self.record(|ranges| ranges.range(tree, read));
        })
    }

    /// Move the cursor of the consumer `name` from `after`, where the consumer read it, none if it had none, to `seq`,
    /// in the write that is open: in the same commit as what the consumer derived from the commits up to it. Refused,
    /// the write is to be given up, with what was derived, and the consumer reads again from the cursor there is
    /// (the model of the feed, `feed.rs`).
    ///
    /// # Errors
    ///
    /// [`Error::CursorMoved`] and [`Error::NotInHistory`], and as [`Db::put`].
    pub fn advance(&mut self, name: &[u8], after: Option<Seq>, seq: Seq) -> Result<(), Error> {
        let held = self.get(At::Writing, CURSORS, name);
        let held = match held {
            Err(Error::NoSuchTree) => None,
            held => held?,
        };
        if held.as_deref() != after.map(Seq::to_bytes).as_ref().map(<[u8; 8]>::as_slice) {
            return Err(Error::CursorMoved);
        }
        if !self.holds(seq)? {
            return Err(Error::NotInHistory { seq });
        }
        self.put(CURSORS, name, &seq.to_bytes()).map(|_| ())
    }

    /// End the cursor of the consumer `name`, which is at `after` where the consumer read it, in the write that is
    /// open: the journal is no longer kept for it once this commits. Refused if the cursor is elsewhere or there is
    /// none, the write to be given up and the consumer to read its cursor again (the model of the feed, `feed.rs`).
    ///
    /// # Errors
    ///
    /// [`Error::CursorMoved`], and as [`Db::delete`].
    pub fn end_cursor(&mut self, name: &[u8], after: Seq) -> Result<(), Error> {
        let held = match self.get(At::Writing, CURSORS, name) {
            Err(Error::NoSuchTree) => None,
            held => held?,
        };
        if held.as_deref() != Some(after.to_bytes().as_slice()) {
            return Err(Error::CursorMoved);
        }
        self.delete(CURSORS, name).map(|_| ())
    }

    /// Every consumer's cursor as of a commit, by name.
    ///
    /// # Errors
    ///
    /// As [`Db::trees`].
    pub fn cursors(&mut self, at: At) -> Result<Vec<(Bytes, Seq)>, Error> {
        let all = (Bound::Unbounded, Bound::Unbounded);
        let rows = match self.scan(at, CURSORS, &all, false, usize::MAX) {
            Err(Error::NoSuchTree) => return Ok(Vec::new()),
            rows => rows?,
        };
        let seq =
            |bytes: &[u8]| bytes.try_into().map(Seq::from_bytes).map_err(|_| Error::NotTheTree(Malformed::OverLimit));
        rows.into_iter().map(|(name, value)| Ok((name, seq(&value)?))).collect()
    }

    /// Have the newest commit be one another process made and published: its sequence number, its catalog's
    /// root and how many levels it has, and where what it says of the space is. The space is loaded from there.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if a write is open, [`Error::Reading`] for a reader's tree, and what [`Db::adopt_space`]
    /// answers. Nothing is then changed.
    pub fn follow(&mut self, seq: Seq, catalog: Option<(Child, u8)>, space: Option<Spill>) -> Result<(), Error> {
        // A reader's tree is moved to no other commit than the one its slot holds.
        own(&mut self.store)?;
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        if let Some(space) = space {
            self.adopt_space(space)?;
        } else if self.abandoned {
            // No commit has said anything of the space: nothing is given out but the header's page.
            own(&mut self.store)?.given_out(1)?;
            let mut space = Space::new();
            space.counted_as(&self.space);
            self.space = space;
            self.dropped.clear();
            self.said = None;
        }
        self.abandoned = false;
        let (catalog, height) = catalog.map_or((None, 0), |(child, height)| (Some(Under::new(child, &[])), height));
        self.commits.push(Commit { seq, catalog, height, space });
        Ok(())
    }

    /// Have the newest commit be the one a reader finds by the root word, and say which commit that is: the
    /// catalog's root page and how many levels it has, the page held to its own checksum, since nothing holds a
    /// copy of it. Its stamp is the commit it is of, which is the commit the reader reads. With no root, it is
    /// `held`, the number the reader holds, which wrote no tree. Nothing of the space is had: a database followed
    /// so is one to read.
    ///
    /// # Errors
    ///
    /// [`Error::WriteOpen`] if a write is open, and what reading the page refuses. Nothing is then changed.
    pub fn follow_root(&mut self, held: Seq, root: Option<(PageNumber, u8)>) -> Result<Seq, Error> {
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        let Some((page, height)) = root else {
            self.commits.push(Commit { seq: held, catalog: None, height: 0, space: None });
            return Ok(held);
        };
        // What this reader, or the one before it, kept at the number may be an earlier page: the root is read from
        // the file, and summed.
        self.kept.forget(page);
        let bytes = self.store.page(&mut self.kept, page, None)?;
        let seq = page::Header::read(&bytes)?.stamp;
        let checksum = page::checksum_by(&bytes, |before, input| self.store.file().crc32c(before, input))?;
        let child = Child { page, checksum, stamp: seq, interval: seq, count: 0, hash: [0; 16] };
        // What a parent would say of it, but for the count and the hash, which are of what is under it.
        let node = self.load(&child, height)?;
        let child = Child { count: Self::count_of(&node), hash: Self::hash_of(&node).to_le_bytes(), ..child };
        self.commits.push(Commit { seq, catalog: Some(Under::new(child, &[])), height, space: None });
        Ok(seq)
    }

    /// [`Db::follow_root`] for a tree that is only read (R5): the root page is summed once, by the store as it is
    /// read with no parent, and the checksum it carries is then the checksum of its bytes; and it is held to its
    /// structure where it lies and not turned into rows, once for as long as the store believes it. It refuses what
    /// [`Db::follow_root`] refuses. What a parent would say of how many trees are under the root and of their
    /// entries' hash is not had, since it is of every row under it: so [`Db::root`] says none and zeros for them,
    /// and a tree followed so is not one to verify or to write from.
    ///
    /// # Errors
    ///
    /// As [`Db::follow_root`].
    pub fn follow_root_to_read(&mut self, held: Seq, root: Option<(PageNumber, u8)>) -> Result<Seq, Error> {
        if self.write.is_some() {
            return Err(Error::WriteOpen);
        }
        // A tree a reader before left is of that reader's commit: this one's takes its place.
        self.commits.truncate(1);
        let Some((page, height)) = root else {
            self.commits.push(Commit { seq: held, catalog: None, height: 0, space: None });
            return Ok(held);
        };
        // What this reader, or the one before it, kept at the number may be an earlier page: the root is read from
        // the file, and summed.
        self.kept.forget(page);
        let bytes = self.store.page(&mut self.kept, page, None)?;
        let header = page::Header::read(&bytes)?;
        let seq = header.stamp;
        let carried = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        // A page this reader kept was not summed by this read: then it is, as it always was.
        let checksum = match self.store.is_believed(page, (carried, seq)) {
            true => carried,
            false => page::checksum_by(&bytes, |before, input| self.store.file().crc32c(before, input))?,
        };
        let expected = (checksum, seq);
        match (header.kind, height) {
            (Kind::Leaf, 1) => {
                let leaf = Leaf::open(&bytes)?;
                if !self.store.structure_held(page, expected) {
                    self.believe_leaf(&leaf)?;
                    self.store.hold_structure(page, expected);
                }
            }
            (Kind::Branch, 2..) => {
                let branch = Branch::open(&bytes)?;
                if !self.store.structure_held(page, expected) {
                    self.believe_branch(&branch)?;
                    self.store.hold_structure(page, expected);
                }
            }
            (Kind::Leaf, _) | (Kind::Head | Kind::Space, 2..) => {
                return Err(Error::NotTheTree(Malformed::NotA(Kind::Branch)));
            }
            (Kind::Branch | Kind::Head | Kind::Space, _) => {
                return Err(Error::NotTheTree(Malformed::NotA(Kind::Leaf)));
            }
        }
        let child = Child { page, checksum, stamp: seq, interval: seq, count: 0, hash: [0; 16] };
        self.commits.push(Commit { seq, catalog: Some(Under::new(child, &[])), height, space: None });
        Ok(seq)
    }
}
