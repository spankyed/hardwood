//! A commit's pages built and written: counted, placed in runs, cut into leaves and branches, joined and settled,
//! and the space they take claimed.

#[allow(clippy::wildcard_imports)]
use super::*;

impl<F: File> Db<F> {
    /// Bytes too long for a cell, in pages of their own: kept with the commit's pages, and written with them where
    /// they were placed, in the call of the run they lie in (W3c).
    pub(super) fn spill(&mut self, bytes: &[u8]) -> Result<Spill, Error> {
        let pages = (bytes.len() as u64).div_ceil(self.store.page_size() as u64);
        let page = self.place(pages)?;
        if self.plan.counting {
            return Ok(Spill { len: bytes.len() as u64, page, hash: [0; 16], head: false });
        }
        self.out_bytes(page, bytes)?;
        Ok(Spill { len: bytes.len() as u64, page, hash: Blake3::of(bytes), head: false })
    }

    /// Keep bytes that lie in pages of their own from `first` on as pages of the commit being made, the last padded
    /// with zeros, as [`store::Store::write_spilled`] writes them: they carry no sum, and are held by the hash of the cell or
    /// the head that names them.
    fn out_bytes(&mut self, first: PageNumber, bytes: &[u8]) -> Result<(), Error> {
        let size = self.store.page_size();
        for (nth, piece) in (0..).zip(bytes.chunks(size)) {
            let mut page = vec![0; size];
            page[..piece.len()].copy_from_slice(piece);
            self.out(PageNumber::new(first.get() + nth).ok_or(FULL)?, page);
        }
        Ok(())
    }

    /// What of a grown value is in memory, written as a run of its own, and its head after it, which lists the runs it
    /// kept and that one. Counting, they are counted.
    fn write_grown(&mut self, grown: &Grown, seq: Seq) -> Result<Spill, Error> {
        let size = self.store.page_size();
        let tail = self.place((grown.tail.len() as u64).div_ceil(size as u64))?;
        let at = self.place(1)?;
        let spill = Spill { len: grown.len, page: at, hash: grown.hash, head: true };
        if self.plan.counting {
            return Ok(spill);
        }
        self.out_bytes(tail, &grown.tail)?;
        let stack: Vec<[u8; 32]> = grown.hashing.before_the_last_chunk().1.collect();
        let mut page = vec![0; size];
        let file = self.store.file();
        head::write_by(&mut page, seq, grown.len, grown.hash, &grown.runs(tail, size), &stack, |before, input| {
            file.crc32c(before, input)
        })
        .map_err(|_| Malformed::OverLimit)?;
        self.out(at, page);
        Ok(spill)
    }

    /// Say where `pages` pages of the commit being made go, one after another. Counting, they are counted
    /// and go nowhere. A run of several goes where one as long was kept for it; anything else goes into the
    /// first of the commit's runs with room, which are filled in the order they were given; and what has
    /// nowhere takes a run of its own.
    pub(super) fn place(&mut self, pages: u64) -> Result<PageNumber, Error> {
        if self.plan.counting {
            match pages {
                0 | 1 => self.plan.count += pages,
                _ => self.plan.values.push(pages),
            }
            return PageNumber::new(1).ok_or(FULL);
        }
        self.plan.placed += pages;
        // No run is kept of one page: a page that goes alone goes with the rest.
        let kept = self.plan.kept.iter().position(|(_, held)| *held == pages);
        let first = if let Some(kept) = kept {
            self.plan.kept.swap_remove(kept).0
        } else if let Some(run) = self.plan.runs.iter_mut().find(|(_, room)| *room >= pages) {
            let first = run.0;
            *run = (run.0 + pages, run.1 - pages);
            first
        } else if self.plan.staging {
            return Err(Error::NoRoom { pages });
        } else {
            let first = match self.space.take(pages) {
                Some(first) => first,
                None => own(&mut self.store)?.take(pages)?.get(),
            };
            self.plan.taken.push((first, pages));
            first
        };
        PageNumber::new(first).ok_or(FULL)
    }

    /// Keep a page of the commit being made, to be written where it was placed once the build is done. Counting,
    /// nothing is.
    fn out(&mut self, page: PageNumber, bytes: Vec<u8>) {
        if !self.plan.counting {
            self.plan.pages.insert(page.get(), bytes);
        }
    }

    /// Keep a leaf or a branch the build laid, as [`Db::out`] keeps a page, and that it is one.
    fn out_node(&mut self, page: PageNumber, bytes: Vec<u8>) {
        if !self.plan.counting {
            self.plan.laid.push(page.get());
        }
        self.out(page, bytes);
    }

    /// Write the pages a build laid out: each run of them, one after another in the file, in one call, so that the
    /// system is asked once a run and not once a page. A build that checks itself may be asked to write a page at a
    /// time instead ([`Db::write_by_page`]), for a check that the file comes to the same bytes.
    pub(super) fn put_out(&mut self, pages: BTreeMap<u64, Vec<u8>>, laid: &[u64]) -> Result<(), Error> {
        #[cfg(debug_assertions)]
        {
            let breaks = pages.keys().zip(pages.keys().skip(1)).filter(|(at, next)| *at + 1 != **next).count();
            self.runs_written.0 += pages.len() as u64;
            self.runs_written.1 += (breaks + usize::from(!pages.is_empty())) as u64;
        }
        #[cfg(debug_assertions)]
        if self.by_page {
            for (page, bytes) in &pages {
                own(&mut self.store)?.write(PageNumber::new(*page).ok_or(FULL)?, bytes)?;
            }
            return Ok(());
        }
        // What the store is told of each leaf and branch laid, once all are written: the checksum and the stamp it
        // carries (W26). A write refused leaves nothing told.
        let told: Vec<(u64, [u8; page::Header::BYTES])> = laid
            .iter()
            .filter_map(|number| {
                let bytes = pages.get(number)?;
                Some((*number, bytes.get(..page::Header::BYTES)?.try_into().ok()?))
            })
            .collect();
        #[cfg(debug_assertions)]
        let checked: Vec<Vec<u8>> = laid.iter().filter_map(|number| pages.get(number).cloned()).collect();
        let mut pages = pages;
        while let Some((first, bytes)) = pages.pop_first() {
            // The pages that follow it in the file with none between.
            let more = pages.keys().zip(first + 1..).take_while(|(page, next)| *page == next).count();
            let at = PageNumber::new(first).ok_or(FULL)?;
            if more == 0 {
                // A page alone is written from where it is.
                own(&mut self.store)?.write_pages(at, &bytes)?;
                continue;
            }
            // A run is gathered into a buffer asked for once at the run's length (W21): one that grew as it was
            // filled was asked for again and moved at every doubling.
            let mut buffer = Vec::with_capacity((more + 1) * bytes.len());
            buffer.extend_from_slice(&bytes);
            for _ in 0..more {
                let Some((_, bytes)) = pages.pop_first() else { break };
                buffer.extend_from_slice(&bytes);
            }
            own(&mut self.store)?.write_pages(at, &buffer)?;
        }
        // A build with checks holds each to its structure here, as a read would and refusing as it would: the store
        // is spared that pass when it reads the page back, so the layout is held to the reading at the write.
        #[cfg(debug_assertions)]
        for bytes in &checked {
            self.hold_laid(bytes)?;
        }
        for (number, header) in told {
            if let Some(page) = PageNumber::new(number) {
                self.store.laid(page, &header);
            }
        }
        Ok(())
    }

    /// Take runs for a commit of `singles` pages that go one at a time and a run of each length in `values`.
    ///
    /// One run for all of it, from the smallest free extent that holds it, if one does. If none does, the two
    /// are placed apart, because they want opposite things. Each of `values` is kept a run of its own, the
    /// longest first, from the smallest free extent that holds it or else the end of the file: so a value
    /// leaves the long extents alone. Then the pages that go one at a time are given the largest extents
    /// left, largest first, and the end of the file for the rest: so they lie in as few runs as what is free
    /// allows. The values are kept theirs first, or the single pages would break up the extents they need.
    ///
    /// What it answers is the runs for single pages in the order to fill them, and the runs kept for values.
    pub(super) fn runs(&mut self, singles: u64, values: &[u64]) -> Result<(Vec<Extent>, Vec<Extent>), Error> {
        let all = singles + values.iter().sum::<u64>();
        if all == 0 {
            return Ok((Vec::new(), Vec::new()));
        }
        if let Some(first) = self.space.take(all) {
            return Ok((vec![(first, all)], Vec::new()));
        }
        let (mut runs, mut kept) = (Vec::new(), Vec::new());
        let taken = self.runs_apart(singles, values, &mut runs, &mut kept);
        if let Err(refused) = taken {
            runs.into_iter().chain(kept).for_each(|run| self.space.give(run));
            return Err(refused);
        }
        Ok((runs, kept))
    }

    fn runs_apart(
        &mut self,
        singles: u64,
        values: &[u64],
        runs: &mut Vec<Extent>,
        kept: &mut Vec<Extent>,
    ) -> Result<(), Error> {
        let mut values = values.to_vec();
        values.sort_unstable_by(|one, other| other.cmp(one));
        for pages in values {
            let first = match self.space.take(pages) {
                Some(first) => first,
                None => own(&mut self.store)?.take(pages)?.get(),
            };
            kept.push((first, pages));
        }
        let mut rest = singles;
        while rest > 0 {
            let Some((first, held)) = self.space.take_largest() else { break };
            // SCRATCH (W27), never to merge: from the extent's first aligned page, the pages before it given back.
            let at = match first.next_multiple_of(crate::space::ALIGN) {
                at if at < first + held => at,
                _ => first,
            };
            self.space.give((first, at - first));
            let took = (first + held - at).min(rest);
            self.space.give((at + took, first + held - at - took));
            runs.push((at, took));
            rest -= took;
        }
        // What the free extents do not hold goes past the end of the file, where each page is given its place as
        // it is written: one after another, since nothing else is placed there in between.
        Ok(())
    }

    /// What a page has under it: where its keys and values lie that lie in pages of their own, and its children. Of a
    /// value with a head, the head says where its runs are, and is read when they are asked for ([`Db::extents`]).
    pub(super) fn parts(&mut self, child: &Child, level: u8) -> Result<Parts, Error> {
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
        // Nothing is said to wait or to be free that is not a page of the file.
        let size = self.store.page_size() as u64;
        for spill in &spills {
            self.store.holds(spill.page, if spill.head { size } else { spill.len })?;
        }
        Ok((spills, children))
    }

    /// The pages a node in memory still has as pages, and the pages its nodes in memory were read from.
    pub(super) fn pages_of(node: &Node, had: &mut Had) {
        match node {
            Node::Page(child) => had.kept.push(child.page.get()),
            Node::Leaf(_, from) | Node::Laid(_, from) => had.read.extend(from.pages.iter().map(|page| page.get())),
            Node::Branch(entries, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                entries.iter().for_each(|(_, child)| Self::pages_of(child, had));
            }
        }
    }

    /// Count `cells` read of a leaf held as bytes ([`Db::cells_read`]), in a build with checks.
    fn count_cells(&mut self, cells: u64) {
        #[cfg(debug_assertions)]
        {
            self.cells_read += cells;
        }
        let _ = cells;
    }

    /// What a write's trees reach, as [`Db::pages_of`] says it, and through the pages the write spilled, which are
    /// stamped with its own number: each is read, its pages and what it spilled are `live`, and what it has as
    /// children is asked the same. So a page of the commit before that a spilled page has as a child is kept, and a
    /// value that a leaf in memory or a spilled one carries on is live, if the write spilled it, and is not freed.
    fn reached(
        &mut self,
        node: &Node,
        level: u8,
        seq: Seq,
        had: &mut Had,
        live: &mut BTreeSet<u64>,
    ) -> Result<(), Error> {
        match node {
            Node::Page(child) if child.stamp == seq => {
                live.insert(child.page.get());
                let (spills, children) = self.parts(child, level)?;
                for spill in &spills {
                    self.carry(spill, had, live)?;
                }
                for child in children {
                    self.reached(&Node::Page(Under::new(child, &[])), level - 1, seq, had, live)?;
                }
            }
            Node::Page(child) => had.kept.push(child.page.get()),
            // The rests of its long keys left where they lie are carried on as the count of the commit said. Its values
            // that lie elsewhere are read from its cells, and no row is made of it (W6): the rows it would make have
            // those values and others only in their cells, which reach nothing. A build with checks makes the rows,
            // and holds the values found to theirs.
            Node::Laid(laid, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                let was = laid.reads();
                let elsewhere: Vec<Value> = laid.elsewhere().collect();
                self.count_cells(laid.reads() - was);
                #[cfg(debug_assertions)]
                {
                    self.reached_laid += 1;
                    let rows: Vec<Value> = laid.rows().into_iter().map(|(_, value)| value).collect();
                    let lying = |values: &[Value]| -> alloc::string::String {
                        alloc::format!(
                            "{:?}",
                            values.iter().filter(|value| !matches!(value, Value::Here(_))).collect::<Vec<_>>()
                        )
                    };
                    assert_eq!(lying(&elsewhere), lying(&rows), "a leaf's values that lie elsewhere are its rows'");
                }
                for value in &elsewhere {
                    self.reach_value(value, had, live)?;
                }
            }
            Node::Leaf(rows, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                for (_, value) in rows.iter() {
                    self.reach_value(value, had, live)?;
                }
            }
            Node::Branch(entries, from) => {
                had.read.extend(from.pages.iter().map(|page| page.get()));
                for (_, child) in entries.iter() {
                    self.reached(child, level - 1, seq, had, live)?;
                }
            }
        }
        Ok(())
    }

    /// A value a write's trees reach: as it lies, if it lies in pages of its own, or as it was appended to.
    fn reach_value(&mut self, value: &Value, had: &mut Had, live: &mut BTreeSet<u64>) -> Result<(), Error> {
        match value {
            Value::Here(_) => {}
            // A head the write did not spill is of a commit before, and so is every run it lists: none of them is the
            // write's to keep, and the head is not read for them.
            Value::There(spill) if spill.head && !had.spilled.contains(&spill.page.get()) => {
                had.carried.insert(spill.page.get());
            }
            Value::There(spill) => self.carry(spill, had, live)?,
            Value::Grown(grown) => {
                for run in &grown.kept {
                    live.extend(run.page.get()..run.page.get() + run.pages);
                    Self::keep(had, (run.page.get(), run.pages));
                }
            }
        }
        Ok(())
    }

    /// A value that lies in pages of its own and that a write's trees reach as it lies: everything it lies in is live, and
    /// it is carried on. Of one with a head, the runs it lists are kept, though the value they were the commit before's
    /// had another head: the write appended to that value and spilled what it made.
    fn carry(&mut self, spill: &Spill, had: &mut Had, live: &mut BTreeSet<u64>) -> Result<(), Error> {
        for (first, pages) in self.extents(spill)? {
            live.extend(first..first + pages);
            if spill.head {
                Self::keep(had, (first, pages));
            }
        }
        had.carried.insert(spill.page.get());
        Ok(())
    }

    /// Say that the pages of a run from its first on are kept, as many as the most anything keeps of it.
    pub(super) fn keep(had: &mut Had, (first, pages): Extent) {
        let kept = had.runs.entry(first).or_insert(0);
        *kept = (*kept).max(pages);
    }

    /// What a commit stops using of a subtree the commit before it has. A page the write still has as a page is
    /// used, with all under it. A page the write read into memory is written again somewhere else, so it is no
    /// longer used, nor what it spilled but for a value carried on, and each of its children is asked the same. And a page the write
    /// neither has nor read went with everything under it: it is `dropped`, and nothing of it is read here.
    ///
    /// What a page names is what the write noted of it as it loaded it, where it noted that page as `child` names it;
    /// the page is read for it otherwise. In a build with checks the page is read either way, and the two held equal.
    fn leaves(&mut self, child: &Child, level: u8, had: &Had, noted: &Noted, left: &mut Left) -> Result<(), Error> {
        let page = child.page.get();
        if had.keeps(page) {
            return Ok(());
        }
        if !had.read.contains(&page) {
            left.dropped.push((*child, level));
            return Ok(());
        }
        // A guard, which no case reaches: within a write a page number of the commit before names one version, the
        // write's own pages are not noted, and what was noted building is cleared where a write begins. Matched on the
        // whole child all the same, so that a note can never stand for another version of its page.
        let found = noted.get(&page).or_else(|| self.noted_building.get(&page)).filter(|(named, _)| named == child);
        let (spills, children) = match found.cloned() {
            Some((_, parts)) => {
                #[cfg(debug_assertions)]
                {
                    self.left_read.0 += 1;
                    assert_eq!(self.parts(child, level)?, parts, "what was noted of page {page} is what it names");
                }
                parts
            }
            None => {
                #[cfg(debug_assertions)]
                {
                    self.left_read.1 += 1;
                }
                self.parts(child, level)?
            }
        };
        left.freed.push((page, 1));
        for spill in spills.iter().filter(|spill| !had.carried.contains(&spill.page.get())) {
            // Of a value appended to, the runs it keeps stay, and of the last of them, all but the page it copied.
            for (first, pages) in self.extents(spill)? {
                let kept = had.runs.get(&first).copied().unwrap_or(0).min(pages);
                if kept < pages {
                    left.freed.push((first + kept, pages - kept));
                }
            }
        }
        for child in &children {
            self.leaves(child, level - 1, had, noted, left)?;
        }
        Ok(())
    }

    /// Everything a write stops using of the commit it began from, the catalog as the write leaves it being
    /// `catalog`: the pages, and the subtrees that went whole.
    fn left(&mut self, write: &Write, catalog: &Node, rests: &BTreeMap<u64, Spill>) -> Result<Left, Error> {
        let before = self.commits[self.commits.len() - 1];
        let mut had = Had {
            read: write.read.iter().copied().collect(),
            spilled: write.spilled.iter().copied().collect(),
            ..Had::default()
        };
        let mut left = Left::default();
        for tree in write.trees.values().flatten() {
            if let Some(root) = &tree.root {
                self.reached(root, tree.height, write.seq, &mut had, &mut left.live)?;
            }
        }
        // A long key's rest a leaf the write changed keeps where it lies, as its count found, is carried on.
        for rest in rests.values() {
            self.carry(rest, &mut had, &mut left.live)?;
        }
        Self::pages_of(catalog, &mut had);
        had.kept.sort_unstable();
        // A tree's pages are under one name in the commit before, whatever name the write has them under now.
        for name in write.trees.keys() {
            if let Some(Tree { root: Some(Node::Page(root)), height, .. }) = self.committed(before, name)? {
                self.leaves(&root, height, &had, &write.noted, &mut left)?;
            }
        }
        if let Some(root) = before.catalog {
            self.leaves(&root, before.height, &had, &write.noted, &mut left)?;
        }
        // A tree planted is had as a tree of the commit before is: what the write no longer reaches of it is left.
        for done in &write.done {
            if let Done::Plant { planted, .. } = done {
                self.leaves(&planted.root, planted.height, &had, &write.noted, &mut left)?;
            }
        }
        Ok(left)
    }

    /// Read some of what was dropped whole, and put each page read in the queue with what it spilled, under `number`,
    /// the commit that reads it: its children are dropped in its place. A page that cannot be read now is left for
    /// another time.
    ///
    /// No commit from the one that dropped it on reaches the page, so it could wait under that one; it waits under
    /// the commit that read it instead, for the next commit to free as it begins. Freed by this commit, it could be
    /// taken by it and written over, and a commit refused after that leaves it dropped, to be read again as damage.
    fn walk_dropped(&mut self, number: u64) {
        for _ in 0..WALKS {
            let Some((commit, child, level)) = self.dropped.pop() else { break };
            let read = self.parts(&child, level).and_then(|(spills, children)| {
                let extents: Result<Vec<Vec<Extent>>, Error> = spills.iter().map(|spill| self.extents(spill)).collect();
                Ok((extents?, children))
            });
            let Ok((extents, children)) = read else {
                self.dropped.push((commit, child, level));
                self.put_off += 1;
                break;
            };
            self.space.queue(number, (child.page.get(), 1));
            #[cfg(debug_assertions)]
            {
                self.walked += 1 + extents.iter().map(|runs| runs.len() as u64).sum::<u64>();
            }
            extents.into_iter().flatten().for_each(|run| self.space.queue(number, run));
            self.dropped.extend(children.into_iter().map(|child| (commit, child, level - 1)));
        }
    }

    /// A key as a cell or an entry has one, after a prefix of `prefix` bytes: what does not fit is written to
    /// pages of its own.
    fn key_part<'k>(&mut self, key: &'k [u8], prefix: usize, limits: Limits) -> Result<Part<'k>, Error> {
        let rest = &key[prefix..];
        if rest.len() <= limits.key {
            return Ok(Part::whole(rest));
        }
        Ok(Part { here: &rest[..limits.key], rest: Some(self.spill(&rest[limits.key..])?) })
    }

    /// [`Db::key_part`], of a key of a leaf, keeping its rest where it lies if `kept` has it and it begins where it
    /// began: and said in the plan as kept.
    fn key_part_keeping<'k>(
        &mut self,
        key: &'k [u8],
        prefix: usize,
        limits: Limits,
        kept: &BTreeMap<Bytes, (usize, Spill)>,
    ) -> Result<Part<'k>, Error> {
        match kept.get(key) {
            Some((began, spill)) if key.len() - prefix > limits.key && *began == prefix + limits.key => {
                self.plan.rests.insert(spill.page.get(), *spill);
                Ok(Part { here: &key[prefix..*began], rest: Some(*spill) })
            }
            _ => self.key_part(key, prefix, limits),
        }
    }

    /// Write rows as leaves, as many as they need, and say what each is to its parent. `fence` is the separator
    /// the parent has for the first. A long key's rest in `kept` stays where it lies where it begins where it began.
    pub(super) fn write_leaves(
        &mut self,
        rows: &[Row],
        fence: &[u8],
        seq: Seq,
        layout: Layout,
        last: bool,
        kept: &BTreeMap<Bytes, (usize, Spill)>,
    ) -> Result<Vec<(Bytes, Under)>, Error> {
        let size = self.store.page_size();
        let limits = Limits::of(size);
        let mut written = Vec::new();
        for (from, to, prefix) in leaf_cuts(rows.len(), |at| &rows[at], size, last) {
            // The shortest key that is past every key of the leaf before and not past any of this one.
            let separator = match from {
                0 => fence.to_vec(),
                _ => rows[from].0[..common(&rows[from - 1].0, &rows[from].0) + 1].to_vec(),
            };
            if self.plan.counting && !self.plan.whole {
                // How many pages there are is where the rows are cut and what of them lies in pages of its own: what
                // the leaf says of them is for writing it.
                for (key, value) in &rows[from..to] {
                    self.key_part_keeping(key, prefix, limits, kept)?;
                    match value {
                        Value::Here(bytes) if bytes.len() > limits.value => _ = self.spill(bytes)?,
                        Value::Grown(grown) => _ = self.write_grown(grown, seq)?,
                        Value::Here(_) | Value::There(_) => {}
                    }
                }
                written.push((separator, Self::counted(self.place(1)?, seq)));
                #[cfg(debug_assertions)]
                {
                    self.plan.nodes += 1;
                }
                continue;
            }
            #[cfg(test)]
            let prefix = if self.lay_otherwise { prefix.saturating_sub(1) } else { prefix };
            let mut page = vec![0; size];
            let (mut count, mut hash, mut summary) = (0, 0u128, Summary::NONE);
            let checksum = {
                let mut cells = Vec::with_capacity(to - from);
                for (key, value) in &rows[from..to] {
                    let key_part = self.key_part_keeping(key, prefix, limits, kept)?;
                    let value_part = match value {
                        Value::Here(bytes) if bytes.len() <= limits.value => Part::whole(bytes),
                        Value::Here(bytes) => Part { here: &[], rest: Some(self.spill(bytes)?) },
                        // It stays where it lies.
                        Value::There(spill) => Part { here: &[], rest: Some(*spill) },
                        Value::Grown(grown) => Part { here: &[], rest: Some(self.write_grown(grown, seq)?) },
                    };
                    cells.push(Cell { key: key_part, value: value_part });
                    count += 1;
                    // What a row is hashed and summed to does not change how many pages there are, and a count does
                    // neither.
                    if !self.plan.counting {
                        hash = hash.wrapping_add(value.lift(key));
                        #[cfg(debug_assertions)]
                        {
                            self.lifted += 1;
                        }
                        summary = summary.with(self.summary_of(layout, value)?);
                    }
                }
                let mut writer =
                    leaf::Writer::new(&mut page, seq, &rows[from].0[..prefix]).map_err(|_| Malformed::OverLimit)?;
                for cell in &cells {
                    writer.push(cell).map_err(|_| Malformed::OverLimit)?;
                }
                // Sealing it is summing it, once, by the system's sum as a read is: the sum its parent has is the one
                // the page carries. A count that builds the page whole is a check that asks the system for nothing,
                // and seals by the format's sum.
                if self.plan.counting {
                    writer.finish()
                } else {
                    let file = self.store.file();
                    writer.finish_by(|before, input| file.crc32c(before, input))
                }
            };
            debug_assert_eq!(page::checksum(&page), Ok(checksum), "a page is sealed with its sum");
            let number = self.place(1)?;
            #[cfg(debug_assertions)]
            {
                self.plan.nodes += 1;
                self.plan.laid_out += 1;
            }
            self.out_node(number, page);
            let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
            let child = Under { child, summary: summary.bytes(layout) };
            written.push((separator, child));
        }
        Ok(written)
    }

    /// Write a leaf held as bytes, which is one page: its bytes as they are, with each value that had no place
    /// placed as the path of rows places it and its spill written over its stand-in, under the commit's stamp and
    /// sum; and what its parent says of it. In a build with checks it is held to the path of rows: its rows are cut
    /// as one page under its prefix and laid by the writer, with the values where they were placed, as these bytes,
    /// and every value it held was named by one cell and none written carries a stand-in.
    ///
    /// What it wrote is pushed onto `into`, under the fence it was given and not a copy of it (W20).
    fn write_laid<'n>(
        &mut self,
        laid: &Laid,
        fence: &'n [u8],
        seq: Seq,
        layout: Layout,
        last: bool,
        into: &mut Vec<(Fence<'n>, Under)>,
    ) -> Result<(), Error> {
        // A run of buffers is cut over all its rows, as a leaf of rows is; and so is a buffer whose rows the commit cuts
        // into more than one page. Where keys go on elsewhere, a shorter prefix does not lengthen their cells, so rows
        // that fit a page under the prefix of all of them may be cut where the first of them share a longer one. Where
        // none does under the buffer's prefix, none does under a longer one, and every cell is shorter by what a longer
        // prefix keeps: every run of the rows fits under its own, and the cuts are the one page.
        let size = self.store.page_size();
        let buffer = match laid.single() {
            Some(buffer) if !buffer.has_long_keys() => buffer,
            _ => {
                let rows = laid.rows();
                match laid.single() {
                    Some(buffer) if leaf_cuts(rows.len(), |at| &rows[at], size, last).len() == 1 => buffer,
                    _ => {
                        let written = self.write_leaves(&rows, fence, seq, layout, last, &laid.kept())?;
                        into.extend(written.into_iter().map(|(begins, under)| (Fence::Owned(begins), under)));
                        return Ok(());
                    }
                }
            }
        };
        if buffer.len() == 0 {
            return Ok(());
        }
        let was = buffer.reads();
        for rest in buffer.rests_lying() {
            self.plan.rests.insert(rest.page.get(), rest);
        }
        self.count_cells(buffer.reads() - was);
        debug_assert!(buffer.names_what_it_holds(), "what is held beside a leaf is named by its cells");
        // Placed cell by cell, a key's rest before its value, as the path of rows places them.
        let (mut keys, mut placed) = (Vec::new(), Vec::new());
        let was_waiting = buffer.reads();
        for (nth, rest, value) in buffer.waiting() {
            if let Some(rest) = rest {
                keys.push((nth, self.spill(rest)?));
            }
            let spill = match value {
                None => continue,
                Some(Value::Here(bytes)) => self.spill(bytes)?,
                Some(Value::Grown(grown)) => self.write_grown(grown, seq)?,
                Some(Value::There(_)) => unreachable!("a value that lies elsewhere has its place"),
            };
            placed.push((nth, spill));
        }
        self.count_cells(buffer.reads() - was_waiting);
        if self.plan.counting && !self.plan.whole {
            #[cfg(debug_assertions)]
            {
                self.plan.nodes += 1;
            }
            into.push((Fence::Borrowed(fence), Self::counted(self.place(1)?, seq)));
            return Ok(());
        }
        let (page, checksum) = if self.plan.counting {
            buffer.with_placed(&keys, &placed, seq, hardwood_format::hash::crc32c)
        } else {
            let file = self.store.file();
            buffer.with_placed(&keys, &placed, seq, |before, input| file.crc32c(before, input))
        };
        if cfg!(debug_assertions) {
            let rows = buffer.rows_placed(&placed);
            let cuts = leaf_cuts(rows.len(), |at| &rows[at], size, last);
            assert_eq!(cuts, [(0, rows.len(), buffer.leaf().prefix().len())], "a leaf held as bytes is a page of rows");
            // Each long key's rest is where it was placed or where it lay, of its length and hash: none stands in.
            let leaf = Leaf::open(&page).expect("it was laid");
            let ends = leaf.prefix().len() + Limits::of(size).key;
            let mut kept = BTreeMap::new();
            for (nth, (key, _)) in rows.iter().enumerate() {
                let rest = leaf.cell(nth).expect("a cell").key.rest;
                assert_eq!(rest.is_some(), key.len() > ends, "a key goes on elsewhere where it is long");
                if let Some(rest) = rest {
                    // A count places everything in page one, and sums nothing.
                    if !self.plan.counting {
                        assert_eq!((rest.len, rest.hash), (key[ends..].len() as u64, Blake3::of(&key[ends..])));
                    }
                    kept.insert(key.clone(), (ends, rest));
                }
            }
            let again = Buffer::lay_keeping(&rows, size, &kept)
                .map(|again| again.written(seq, hardwood_format::hash::crc32c).0);
            assert_eq!(again.as_deref(), Some(&page[..]), "the writer's bytes, with the values where they were placed");
            for (nth, spill) in keys.iter().chain(&placed) {
                let cell = leaf.cell(*nth).expect("a cell");
                assert!([cell.key.rest, cell.value.rest].contains(&Some(*spill)), "a stand-in written");
            }
        }
        debug_assert_eq!(page::checksum(&page), Ok(checksum), "a page is sealed with its sum");
        // What its rows hash to is carried with it, each change moving it by the rows it took out and put in; the sum
        // over its rows is what it is held to, each row's value as the write holds it, not read back from where it was
        // just placed. What they are summed to is summed again, where the tree keeps a summary.
        let hash = laid.hash();
        debug_assert_eq!(
            hash,
            buffer.rows().iter().fold(0u128, |hash, (key, value)| hash.wrapping_add(value.lift(key))),
            "a leaf's hash is moved by its changes to what its rows hash to"
        );
        let mut summary = Summary::NONE;
        if !self.plan.counting && layout.summary() > 0 {
            for (_, value) in &buffer.rows() {
                summary = summary.with(self.summary_of(layout, value)?);
            }
        }
        let number = self.place(1)?;
        #[cfg(debug_assertions)]
        {
            self.plan.nodes += 1;
            self.plan.laid_out += 1;
        }
        self.out_node(number, page);
        let count = buffer.len() as u64;
        let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
        into.push((Fence::Borrowed(fence), Under { child, summary: summary.bytes(layout) }));
        Ok(())
    }

    /// What a page counted is to its parent: where it was placed, and that it holds something, as a page written does;
    /// and nothing else it would say of what it holds, which a count does not read. Its parent is counted by its
    /// separator alone.
    fn counted(page: PageNumber, seq: Seq) -> Under {
        let child = Child { page, checksum: 0, stamp: seq, interval: seq, count: 1, hash: [0; 16] };
        Under { child, summary: [0; catalog::SUMMARY] }
    }

    /// Write entries as branches, as many as they need, and say what each is to its parent.
    pub(super) fn write_branches<K: AsRef<[u8]> + Clone>(
        &mut self,
        entries: &[(K, Under)],
        seq: Seq,
        layout: Layout,
        last: bool,
    ) -> Result<Vec<(K, Under)>, Error> {
        let wide = layout.summary();
        let size = self.store.page_size();
        let limits = Limits::of(size);
        let mut written = Vec::new();
        for (from, to, prefix) in branch_cuts(entries.len(), |at| entries[at].0.as_ref(), wide, size, last) {
            if self.plan.counting && !self.plan.whole {
                for (separator, _) in &entries[from..to] {
                    self.key_part(separator.as_ref(), prefix, limits)?;
                }
                written.push((entries[from].0.clone(), Self::counted(self.place(1)?, seq)));
                #[cfg(debug_assertions)]
                {
                    self.plan.nodes += 1;
                }
                continue;
            }
            let mut page = vec![0; size];
            let (mut count, mut hash, mut summary) = (0u64, 0u128, Summary::NONE);
            let checksum = {
                let mut parts = Vec::with_capacity(to - from);
                for (separator, child) in &entries[from..to] {
                    parts.push(self.key_part(separator.as_ref(), prefix, limits)?);
                    count += child.count;
                    hash = hash.wrapping_add(u128::from_le_bytes(child.hash));
                    summary = summary.with(Summary::read(layout, &child.summary));
                }
                let mut writer = branch::Writer::new(&mut page, seq, &entries[from].0.as_ref()[..prefix], wide as u8)
                    .map_err(|_| Malformed::OverLimit)?;
                for (key, (_, child)) in parts.iter().zip(&entries[from..to]) {
                    let entry = branch::Entry { key: *key, child: child.child, summary: &child.summary[..wide] };
                    writer.push(&entry).map_err(|_| Malformed::OverLimit)?;
                }
                // Sealing it is summing it, once, by the system's sum as a read is: the sum its parent has is the one
                // the page carries. A count that builds the page whole is a check that asks the system for nothing,
                // and seals by the format's sum.
                if self.plan.counting {
                    writer.finish()
                } else {
                    let file = self.store.file();
                    writer.finish_by(|before, input| file.crc32c(before, input))
                }
            };
            debug_assert_eq!(page::checksum(&page), Ok(checksum), "a page is sealed with its sum");
            let number = self.place(1)?;
            #[cfg(debug_assertions)]
            {
                self.plan.nodes += 1;
                self.plan.laid_out += 1;
            }
            self.out_node(number, page);
            let child = Child { page: number, checksum, stamp: seq, interval: seq, count, hash: hash.to_le_bytes() };
            written.push((entries[from].0.clone(), Under { child, summary: summary.bytes(layout) }));
        }
        Ok(written)
    }

    /// What a branch in memory comes to a level down: what each of its children is to it, once written.
    fn write_below<'n>(
        &mut self,
        entries: &'n [(Sep, Node)],
        fence: &'n [u8],
        seq: Seq,
        layout: Layout,
        last: bool,
    ) -> Result<Vec<(Fence<'n>, Under)>, Error> {
        // Room for every child at once (W14): a child that is a page comes to one entry, and all but a few are.
        let mut below: Vec<(Fence<'n>, Under)> = Vec::with_capacity(entries.len());
        // Whether a child that held nothing came first: the keys it covered fall to the next written.
        let mut emptied_first = false;
        for (at, (separator, child)) in entries.iter().enumerate() {
            // The first thing written is under the fence, whatever separator its entry had: what was first may
            // hold nothing now.
            let fence = if below.is_empty() { fence } else { separator.as_slice() };
            let last = last && at + 1 == entries.len();
            let from = below.len();
            if let Node::Page(child) = child {
                // A page not changed is what it was, put where it goes and into no vector of its own (W14), under
                // the separator its entry has and no copy of it (W20).
                below.push((Fence::Borrowed(fence), *child));
            } else {
                self.write_out(child, fence, seq, layout, last, &mut below)?;
                if below.len() == from {
                    // It holds nothing and goes: the keys it covered are the entry's before it now, or the next's
                    // if it was first, and that entry's interval moves, though its page may not be written.
                    match below.last_mut() {
                        Some((_, under)) => under.child.interval = seq,
                        None => emptied_first = true,
                    }
                    continue;
                }
            }
            if emptied_first {
                below[from].1.child.interval = seq;
                emptied_first = false;
            }
        }
        Ok(below)
    }

    /// Write what of a node is in memory, the lowest first, and say what it is to its parent: nothing, if it
    /// holds nothing; more than one thing, if it needed more than one page. What it says is of pages at the
    /// node's own level: a branch left with one child is written as a branch of one.
    ///
    /// `last` is whether nothing of the tree comes after the node. What needs more than one page is cut so
    /// that its last two pages are as full as each other, except at the end of the tree, where each page is
    /// filled and what is left over starts the next: rows put in order then fill their leaves, and rows put
    /// anywhere leave no page nearly empty beside a full one.
    fn write_out<'n>(
        &mut self,
        node: &'n Node,
        fence: &'n [u8],
        seq: Seq,
        layout: Layout,
        last: bool,
        into: &mut Vec<(Fence<'n>, Under)>,
    ) -> Result<(), Error> {
        let from = into.len();
        let read = match node {
            Node::Page(child) => {
                into.push((Fence::Borrowed(fence), *child));
                return Ok(());
            }
            Node::Leaf(rows, read) => {
                let written = self.write_leaves(rows, fence, seq, layout, last, &BTreeMap::new())?;
                into.extend(written.into_iter().map(|(begins, under)| (Fence::Owned(begins), under)));
                read
            }
            Node::Laid(laid, read) => {
                self.write_laid(laid, fence, seq, layout, last, into)?;
                read
            }
            Node::Branch(entries, read) => {
                let below = self.write_below(entries, fence, seq, layout, last)?;
                if !below.is_empty() {
                    into.extend(self.write_branches(&below, seq, layout, last)?);
                }
                read
            }
        };
        Self::kept(&mut into[from..], read);
        Ok(())
    }

    /// A node written as one page over the keys it covered when it was read keeps the interval its parent's entry had
    /// for it: its page is written again, and its keys have not moved. As more than one its keys moved, and each page
    /// has the commit's; but for a node others were joined to, each page takes the newest interval of the parts whose
    /// keys it covers, the commit's if any of them has none (`stamps.rs`, `a_join_takes_the_newer`): a join moves no
    /// key from one child to another, so what each part's interval said of its keys is said of them still, and over
    /// exactly one part's keys that is the part's own (`a_join_cut_where_it_met_keeps`).
    pub(super) fn kept<K: AsRef<[u8]>>(written: &mut [(K, Under)], read: &Read) {
        if let ([(_, under)], Some(interval)) = (&mut written[..], read.interval) {
            under.child.interval = interval;
            return;
        }
        let newest: Vec<Option<Seq>> = (0..written.len())
            .map(|at| {
                // Each covers from its separator to where the next begins. The first page's and the first part's is
                // where the node begins, or no key, and every other begins after it.
                let page = (written[at].0.as_ref(), written.get(at + 1).map(|(begins, _)| begins.as_ref()));
                let mut parts = read.parts.iter().enumerate().filter(|&(nth, (from, _))| {
                    meets(page, (from.as_slice(), read.parts.get(nth + 1).map(|(begins, _)| begins.as_slice())))
                });
                parts
                    .try_fold(None, |newest: Option<Seq>, (_, (_, interval))| interval.map(|it| newest.max(Some(it))))
                    .flatten()
            })
            .collect();
        for ((_, under), newest) in written.iter_mut().zip(newest) {
            if let Some(newest) = newest {
                under.child.interval = newest;
            }
        }
    }

    /// Join what a write has left small to what is beside it, in every tree it has touched.
    fn join(&mut self, write: &mut Write) -> Result<(), Error> {
        for tree in write.trees.values_mut().flatten() {
            if let Some(root) = &mut tree.root {
                self.settle(root, tree.height, tree.layout.summary(), true)?;
                self.refence(root, tree.height, true)?;
            }
        }
        Ok(())
    }

    /// Read into memory each branch kept as a page that comes first under its parent once all before it hold nothing,
    /// under every branch in memory. Its first separator is its fence, the separator its parent holds for it, and that
    /// is now its parent's own fence: it is written again to hold it.
    ///
    /// Under a `root` that is left one child that holds anything, the root gives way to it, and it to its own while it
    /// has one ([`Db::write_tree`]): what it gives way to is read to be written again only if it is a branch whose first
    /// separator is not the root's fence, which is of no bytes. One that gives way to a leaf is not written at all.
    ///
    /// And the first under a branch that was itself fenced anew, kept as a page, is read in too, and so on down: its
    /// first separator is its parent's, which has changed.
    pub(super) fn refence(&mut self, node: &mut Node, level: u8, root: bool) -> Result<(), Error> {
        self.refence_if(node, level, root, false)
    }

    /// [`Db::refence`], of a node `fenced_anew` if its first separator is to change.
    fn refence_if(&mut self, node: &mut Node, level: u8, root: bool, fenced_anew: bool) -> Result<(), Error> {
        let Node::Branch(entries, _) = node else { return Ok(()) };
        if level < 3 {
            // What is under it is leaves, which hold no fence.
            return Ok(());
        }
        let mut holding = entries.iter().enumerate().filter(|(_, (_, child))| !holds_nothing(child)).map(|(at, _)| at);
        let (first, alone) = (holding.next(), holding.next().is_none());
        if root && alone {
            let Some(first) = first else { return Ok(()) };
            if let Node::Page(under) = &entries[first].1 {
                let child = under.child;
                if !self.gives_way_fenced(child, level - 1)? {
                    Rc::make_mut(entries)[first].1 = self.load_noted(&child, level - 1)?;
                }
            }
            let anew = first > 0 || fenced_anew;
            return self.refence_if(&mut Rc::make_mut(entries)[first].1, level - 1, true, anew);
        }
        if let Some(first) = first.filter(|first| *first > 0 || fenced_anew)
            && let Node::Page(under) = &entries[first].1
        {
            let child = under.child;
            Rc::make_mut(entries)[first].1 = self.load_noted(&child, level - 1)?;
        }
        if entries.iter().any(|(_, child)| !matches!(child, Node::Page(_))) {
            for (at, (_, child)) in Rc::make_mut(entries).iter_mut().enumerate() {
                let anew = first == Some(at) && (at > 0 || fenced_anew);
                self.refence_if(child, level - 1, false, anew)?;
            }
        }
        Ok(())
    }

    /// Whether what a root gives way to, given way to in turn while it is a branch of one child that is a page, holds
    /// the root's fence: a leaf does, holding none, and a branch of more than one does if its first separator is of no
    /// bytes.
    fn gives_way_fenced(&mut self, mut child: Child, mut level: u8) -> Result<bool, Error> {
        while level > 1 {
            let Node::Branch(entries, _) = self.load(&child, level)? else { return Ok(true) };
            match entries.as_slice() {
                [(_, Node::Page(under))] => (child, level) = (under.child, level - 1),
                [(fence, _), ..] => return Ok(fence.is_empty()),
                [] => return Ok(true),
            }
        }
        Ok(true)
    }

    /// Join each small node under a branch in memory to the node before it, lowest level first: or the first
    /// to the one after it. A node is small that holds something and would fill less than half a page. The
    /// node it is joined to is read into memory if it is a page, and written again with it, as one page or as
    /// two that are as full as each other. The end of the tree is left as it is, to be put after.
    ///
    /// Half, and not less: with rows written over at random, joining under a half and cutting an overflow in
    /// halves held 9,600 rows in 260 pages and wrote 45 pages a commit; joining under a quarter, 309 and 46;
    /// and filling each page before starting the next, with either, 340 to 430 and 48 to 51.
    ///
    /// What is joined is one node, read from the pages of both. Nothing a read can see is changed: the rows
    /// are the same rows under the same branch, and the separator that was between them is gone with the entry.
    fn settle(&mut self, node: &mut Node, level: u8, wide: usize, last: bool) -> Result<(), Error> {
        let Node::Branch(entries, _) = node else { return Ok(()) };
        let size = self.store.page_size();
        let is_small = |child: &Node| (1..size / 2).contains(&weight(child, size, wide));
        // Only what is in memory is joined: a branch all of whose children are pages has nothing small in it
        // that this write made so.
        if level > 2 && entries.iter().any(|(_, child)| matches!(child, Node::Branch(..))) {
            let entries = Rc::make_mut(entries);
            let count = entries.len();
            for (at, (_, child)) in entries.iter_mut().enumerate() {
                self.settle(child, level - 1, wide, last && at + 1 == count)?;
            }
        }
        // Each node made by joins, by where it begins, and where what was joined into it met, each by the key of the
        // row or written entry after it, or none at its end: weighed by each join after, and looked at once the joining
        // is done. By keys and not by places, since settling what a join of branches put side by side may join an entry
        // to the one before it and take it away (the reviewer, on #391): a place counted after it would then be another
        // entry's, and a key that went had its two sides joined, which met nowhere any longer.
        // Whether its first part was passed over weighing nothing, a page unread or a node that held nothing, or small
        // with its join left alone, is kept with it.
        let mut joined_at: Vec<(Bytes, Vec<Option<Bytes>>, bool)> = Vec::new();
        // The newest is the one asked for nearly always, so it is looked at first.
        let find = |joined_at: &[(Bytes, Vec<Option<Bytes>>, bool)], key: &[u8]| {
            joined_at.iter().rposition(|(begins, ..)| begins.as_slice() == key)
        };
        // The small nodes whose join was left alone, in a build with checks.
        let mut left_alone: Vec<Bytes> = Vec::new();
        let mut at = 0;
        while at < entries.len() {
            let ends = last && at + 1 == entries.len();
            if entries.len() < 2 || ends || !is_small(&entries[at].1) {
                at += 1;
                continue;
            }
            let (into, from) = if at == 0 { (0, 1) } else { (at - 1, at) };
            // The two are read aside first: where the write would cut them back where they meet, nothing is joined,
            // and a page of the two stays a page, neither written again nor its parent's entry changed.
            let mut both = [Node::Leaf(Rc::default(), Read::default()), Node::Leaf(Rc::default(), Read::default())];
            for (aside, which) in both.iter_mut().zip([into, from]) {
                *aside = match &entries[which].1 {
                    Node::Page(child) => {
                        self.neighbours_read += 1;
                        self.load_noted(child, level - 1)?
                    }
                    node => node.clone().by_rows(),
                };
            }
            let joined_last = last && from + 1 == entries.len();
            let fences = (entries[into].0.as_slice(), entries[from].0.as_slice());
            // Where what the first was made of met, if joins made it, and where the two meet: the pages read are given
            // back only by a cut at all of them. What joins made of the second is not weighed: the second is small, so
            // what follows where the two meet is one page of the cut, and a cut at where its parts met never comes.
            let into_met = find(&joined_at, fences.0).map(|at| places(&both[0], &joined_at[at].1)).unwrap_or_default();
            let before = held(&both[0]);
            let met = pages_met(into_met.into_iter().chain([before]), before + held(&both[1]));
            // Two that end the tree are cut filling the first, and are two only where the first is small: then
            // the even cut and the filling one both cut past where they meet, or neither cuts, so which the two
            // are weighed by does not change whether they are joined.
            debug_assert!(
                !joined_last
                    || self.cuts_back(&both, fences, wide, true, &met)
                        == self.cuts_back(&both, fences, wide, false, &met),
                "two at the end of the tree are cut back by one cut and not the other"
            );
            if !self.join_as_before && self.cuts_back(&both, fences, wide, joined_last, &met) {
                if cfg!(debug_assertions) {
                    left_alone.push(entries[at].0.to_vec());
                }
                at += 1;
                continue;
            }
            // What is shared with a mark is copied here, as it is where it is changed.
            let entries = Rc::make_mut(entries);
            let unweighed = cfg!(debug_assertions)
                && (weight(&entries[into].1, size, wide) == 0
                    || left_alone.iter().any(|left| left.as_slice() == entries[into].0.as_slice()));
            let [one, other] = both;
            (entries[into].1, entries[from].1) = (one, other);
            let (separator, joined) = entries.remove(from);
            let begins = entries[into].0.clone();
            // Kept in every build: whether the next join gives back the pages read is weighed by it.
            let met_now;
            {
                let met = first_key(&joined, &separator);
                // What was met in the one joined from, if joins made it, is met further along now, at the same keys.
                let later = find(&joined_at, &separator).map(|at| joined_at.remove(at));
                // Joins go from the first entry on, so one made by joins is joined to the one before only if its
                // first part was passed over weighing nothing, or small with its join left alone: one small would
                // otherwise have been joined to the one before first, and one in memory and not small would have
                // kept the two from being small. A page not read is weighed as nothing, and may be small once read.
                debug_assert!(
                    later.as_ref().is_none_or(|(.., unweighed)| *unweighed),
                    "what joins made is joined to the one before only when its first part was passed over unweighed or \
                     left alone"
                );
                let (mut boundaries, unweighed) = match find(&joined_at, &begins) {
                    Some(at) => {
                        let (_, boundaries, first) = joined_at.remove(at);
                        (boundaries, first)
                    }
                    None => (Vec::new(), unweighed),
                };
                // Held after the two are put together: the key is there before anything settles.
                met_now = met.clone();
                boundaries.push(met);
                boundaries.extend(later.into_iter().flat_map(|(_, met, _)| met));
                joined_at.push((begins.to_vec(), boundaries, unweighed));
            }
            // The two together cover keys neither covered alone, and with them whatever the other's interval said of
            // keys its children came to cover unwritten: a page written over keys of both takes the newer of the two
            // intervals, and the commit's where either has none (`stamps.rs`, `a_join_moves_its_interval`,
            // `a_join_takes_the_newer`). Cut again where they met, each page keeps its own (`kept`).
            let parts = |read: &mut Read, also: &mut Read| {
                if read.parts.is_empty() {
                    read.parts.push((begins.to_vec(), read.interval));
                }
                // One joined to before was then `into`, never the first entry, and began where it begins now.
                if also.parts.is_empty() {
                    also.parts.push((separator.to_vec(), also.interval));
                }
                read.parts.append(&mut also.parts);
                read.interval = None;
            };
            match (&mut entries[into].1, joined) {
                (Node::Leaf(rows, read), Node::Leaf(mut more, mut also)) => {
                    Rc::make_mut(rows).append(Rc::make_mut(&mut more));
                    debug_assert!(
                        met_now.as_ref().is_none_or(|key| rows.iter().any(|(row, _)| row == key)),
                        "where the two met is recorded by a key the joined leaf has"
                    );
                    parts(read, &mut also);
                    read.pages.append(&mut also.pages);
                }
                (Node::Branch(under, read), Node::Branch(mut more, mut also)) => {
                    parts(read, &mut also);
                    let more = Rc::make_mut(&mut more);
                    // Its first separator was its fence, and is now a separator like the rest: the one its
                    // parent had for it.
                    if let Some(first) = more.first_mut() {
                        first.0 = separator;
                    }
                    Rc::make_mut(under).append(more);
                    // Where the two met is recorded by a key the joined branch has before anything settles: its first
                    // written entry's, which the separator is where that entry was the first. A branch's first entry
                    // keeps the key it was written with, which may be below the separator its parent holds for it.
                    debug_assert!(
                        met_now
                            .as_ref()
                            .is_none_or(|key| written(under).any(|(entry, _)| entry.as_slice() == key.as_slice())),
                        "where the two met is recorded by a key the joined branch has"
                    );
                    read.pages.append(&mut also.pages);
                    // What was alone under the one may be small beside what is under the other.
                    let ends = last && into + 1 == entries.len();
                    self.settle(&mut entries[into].1, level - 1, wide, ends)?;
                }
                // Every node under a branch is at one level, so they are both leaves or both branches.
                _ => return Err(Error::NotTheTree(Malformed::Reserved)),
            }
            // What it was joined to is looked at next: the two together may be small still, as they are when
            // the one before held nothing.
            at = into;
        }
        // What joins made is never cut, as the write cuts it, at just the places where what was joined met: that
        // writes again the pages that were read. Looked at as each node finally stands, so what the skip above
        // foresaw is held to what is written.
        for (begins, met, _) in &joined_at {
            let Some(at) = entries.iter().position(|(key, _)| key.as_slice() == begins.as_slice()) else { continue };
            let ends = last && at + 1 == entries.len();
            let places = places(&entries[at].1, met);
            self.met_settled_away += (met.len() - places.len()) as u64;
            let pages = pages_met(places.into_iter(), held(&entries[at].1));
            let cut_back =
                !pages.is_empty() && self.cut_at(&entries[at].1, begins, wide, ends).is_some_and(|cut| cut == pages);
            self.joins_of_more += u64::from(met.len() > 1);
            if self.join_as_before {
                self.joins_cut_back += u64::from(cut_back);
            } else {
                assert!(!cut_back, "a join wrote again the pages it read");
            }
        }
        Ok(())
    }

    /// Where a node in memory is cut, as the write cuts it, between the pages it comes to: for each page after the
    /// first, the rows or written entries before it. `fence` is the separator its parent has for it, and `last`
    /// whether it ends the tree.
    fn cut_at(&self, node: &Node, fence: &Bytes, wide: usize, last: bool) -> Option<Vec<usize>> {
        let size = self.store.page_size();
        let cuts = match node {
            Node::Leaf(rows, _) => leaf_cuts(rows.len(), |at| &rows[at], size, last),
            Node::Laid(laid, _) => {
                let rows = laid.rows();
                leaf_cuts(rows.len(), |at| &rows[at], size, last)
            }
            Node::Branch(entries, _) => {
                let keys = fenced(entries, fence);
                branch_cuts(keys.len(), |at| keys[at], wide, size, last)
            }
            Node::Page(_) => return None,
        };
        Some(cuts.iter().skip(1).map(|&(from, _, _)| from).collect())
    }

    /// Whether two nodes side by side, joined and cut as the write cuts them, are cut where `met` says what they were
    /// made of met, and nowhere else: so a join of them would read one, and write all again, for the same pages.
    /// `met` is where the two meet, after where what joins made either of met. `fences` are the separators their
    /// parent has for each, the first of which the two would have together, and `last` whether they would end the
    /// tree.
    ///
    /// Of two leaves that is so exactly: the rows each would hold are the rows each holds. Of two branches it is
    /// weighed by the entries in memory that are written, as `weight` weighs them.
    fn cuts_back(&self, both: &[Node; 2], fences: (&[u8], &[u8]), wide: usize, last: bool, met: &[usize]) -> bool {
        // Of what was one page, or nothing, a join reads and writes no page more than the one: and one that held nothing,
        // joined, takes what is small on to the one before it.
        let at =
            |cuts: cuts::Cuts| !met.is_empty() && cuts.iter().skip(1).map(|&(from, _, _)| from).eq(met.iter().copied());
        let size = self.store.page_size();
        match both {
            [Node::Leaf(rows, _), Node::Leaf(more, _)] => {
                let row = |at: usize| if at < rows.len() { &rows[at] } else { &more[at - rows.len()] };
                at(leaf_cuts(rows.len() + more.len(), row, size, last))
            }
            [Node::Branch(one, _), Node::Branch(other, _)] => {
                // The other's first entry takes the separator, as the join gives it: where that entry holds nothing,
                // the first of the other's that is written keeps its own key, and is not fenced as it is alone.
                let theirs = other.iter().enumerate().filter(|(_, (_, child))| !holds_nothing(child));
                let theirs = theirs.map(|(at, (key, _))| if at == 0 { fences.1 } else { key.as_slice() });
                let keys: Vec<&[u8]> = fenced(one, fences.0).into_iter().chain(theirs).collect();
                at(branch_cuts(keys.len(), |at| keys[at], wide, size, last))
            }
            _ => false,
        }
    }

    /// Write a tree, and say what its root is, how many levels it has, and whether its root gave way to what was
    /// under it: nothing and none if it holds nothing. A root that gave way covers keys its other entries covered,
    /// which its own entries do not say they came to (the model of stamps, `stamps.rs`), whether this commit wrote
    /// its page or not.
    pub(super) fn write_tree(
        &mut self,
        root: &Node,
        height: u8,
        seq: Seq,
        layout: Layout,
    ) -> Result<(Option<Under>, u8, bool), Error> {
        // A root that is a branch is written as what is under it, so that one left with a single child gives way
        // to the child, and that one to its own, down to a root with more than one or to a leaf.
        let (mut top, mut level) = match root {
            Node::Branch(entries, _) => (self.write_below(entries, &[], seq, layout, true)?, height - 1),
            root => {
                let mut top = Vec::new();
                self.write_out(root, &[], seq, layout, true, &mut top)?;
                (top, height)
            }
        };
        // One child of a branch is all that is left of it: the root gave way to it.
        let mut gave_way = matches!(root, Node::Branch(..)) && top.len() == 1;
        // Counting, nothing was written to be read, and what gives way was counted: no page is written here.
        while top.len() == 1 && level > 1 && matches!(root, Node::Branch(..)) && !self.plan.counting {
            let over = top[0].1;
            // A page this build laid out is kept until the build ends: what it kept is written now, so that the one
            // to be read is read from the file as any page is. Every page kept is placed and whole. A root gives way
            // rarely, so the run is cut in two only then.
            if self.plan.pages.contains_key(&over.page.get()) {
                let pages = core::mem::take(&mut self.plan.pages);
                let laid = core::mem::take(&mut self.plan.laid);
                self.put_out(pages, &laid)?;
            }
            let Node::Branch(entries, _) = self.load(&over, level)? else { break };
            if entries.len() != 1 {
                break;
            }
            let Some((_, Node::Page(child))) = entries.first().cloned() else { break };
            // The page that gave way is used by nothing now: one this commit wrote is free once the commit is
            // made, and one it did not write is what the commit before reads, and waits. Its one separator is
            // the tree's fence, which is no bytes and spills nowhere.
            let gone = (over.page.get(), 1);
            if over.stamp == seq {
                self.plan.unused.push(gone)
            } else {
                self.plan.passed.push(gone)
            }
            (top, level, gave_way) = (vec![(Fence::Borrowed(&[]), child)], level - 1, true);
        }
        while top.len() > 1 {
            top = self.write_branches(&top, seq, layout, true)?;
            level = level.checked_add(1).ok_or(Error::TooDeep)?;
        }
        Ok(match top.pop() {
            Some((_, child)) => (Some(child), level, gave_way),
            None => (None, 0, false),
        })
    }

    /// Commit the write that is open, and say the commit's number.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`]; [`Error::TooDeep`]; and what the page store can answer, with the write then as it
    /// was, to be committed again or given up.
    ///
    /// # What a commit may put off
    ///
    /// Once the commit is made it reads some of what earlier commits dropped whole, to put those pages in the
    /// queue. That is the one read whose refusal is not answered: the commit is made and says so, the subtree
    /// stays in [`Db::dropped`] with its pages waiting under it, the next commit reads it, and [`Db::put_off`]
    /// is one more. No other call the system refuses is passed over.
    pub fn commit(&mut self) -> Result<u64, Error> {
        let mut write = self.write.take().ok_or(Error::NoWrite)?;
        // Joining changes where rows lie in memory and nothing a read can see: stopped part-way, the write is
        // what it was to every read.
        let committed = self.join(&mut write).and_then(|()| self.commit_of(&write));
        if committed.is_err() {
            self.write = Some(write);
        }
        committed
    }

    /// Make a commit of a write, and free what it stops using.
    ///
    /// Its pages are counted, then what it stops using is found, then it is given runs for as many pages as
    /// were counted, and then it is written. Everything before the writing reads and changes nothing, and a
    /// writing that fails leaves every run it took free, which they were: nothing that is read has a page in
    /// them.
    fn commit_of(&mut self, write: &Write) -> Result<u64, Error> {
        // What is linked is the commit's from here, wherever it lies; refused, the commit leaves it as it found it.
        #[cfg(debug_assertions)]
        let was = self.space.clone();
        let end = self.store.end();
        self.space.mark();
        let committed = self.claim_links(write).and_then(|()| self.commit_claimed(write));
        if committed.is_err() {
            self.space.back();
            #[cfg(debug_assertions)]
            assert_eq!(self.space, was, "a refused commit leaves the space as it found it");
            own(&mut self.store)?.given_out(end)?;
        } else {
            self.space.keep();
        }
        committed
    }

    fn commit_claimed(&mut self, write: &Write) -> Result<u64, Error> {
        // Free what the commits up to the newest stopped using, before this one takes its pages. What this one
        // stops using is read by the newest, which is what every reader and every other writer knows of until
        // this one is published, and whose writer may die before it is: it waits for the next commit.
        // What it takes is given back, if it is refused, by going back to the space as it was: a caller that has not
        // marked it would leave those pages taken by nothing.
        debug_assert!(self.space.is_marked(), "a commit is made with the space marked, to go back to if it is refused");
        let newest = self.commits[self.commits.len() - 1].seq;
        self.reclaim_before(newest);
        // What was dropped, for a commit refused at its last step to leave as it found it. The space and the end of
        // the file a refused commit leaves as they were before it is put back by `Db::commit_of`, its only caller.
        let was = self.dropped.clone();
        self.plan = Plan { counting: true, ..Plan::default() };
        let counted = self.build(write);
        let plan = core::mem::take(&mut self.plan);
        #[cfg(debug_assertions)]
        let nodes = laid_out_by_the_cuts(&plan);
        let Plan { count: singles, values, rests, .. } = plan;
        let (_, _, catalog) = counted?;
        // The count the one from the cuts is held to: every page built whole and counted. It is a check, and looks
        // without acting: it runs with the store kept quiet, so it asks the system for nothing and moves nothing of
        // what is kept, and a commit it would need the file for is not compared.
        #[cfg(debug_assertions)]
        let mut whole_refused = None;
        #[cfg(debug_assertions)]
        if self.wholes.on {
            let quiet = self.store.quiet();
            self.plan = Plan { counting: true, whole: true, ..Plan::default() };
            let built = self.build(write);
            let Plan { count, values: mut whole, nodes: built_whole, laid_out, .. } = core::mem::take(&mut self.plan);
            drop(quiet);
            match built {
                Ok(_) => {
                    assert_eq!(
                        (built_whole, laid_out),
                        (nodes, nodes),
                        "the whole count lays out every leaf and branch"
                    );
                    let mut cut = values.clone();
                    cut.sort_unstable();
                    whole.sort_unstable();
                    assert_eq!((singles, cut), (count, whole), "pages counted from their cuts are those built");
                    self.wholes.compared += 1;
                }
                Err(Error::Store(store::Error::Quiet)) => self.wholes.skipped += 1,
                // What only building a page finds, a cell that is not to be laid out: the pass that writes is to be
                // refused it as well, which is held once it has been.
                Err(refused) => {
                    // A store kept quiet answers nothing else the count from the cuts did not meet first.
                    assert!(
                        !matches!(refused, Error::Store(_)),
                        "the whole count is refused by the store: {refused:?}"
                    );
                    whole_refused = Some(refused);
                }
            }
        }
        let Left { freed, dropped, live } = self.left(write, &catalog, &rests)?;
        // What it linked and then took away, put over or dropped is free at once: nothing ever read it.
        let size = self.store.page_size() as u64;
        for done in &write.done {
            if let Done::Link { value, .. } = done
                && !live.contains(&value.page.get())
            {
                self.space.give((value.page.get(), value.len.div_ceil(size)));
            }
        }
        let (runs, kept) = self.runs(singles, &values)?;
        #[cfg(debug_assertions)]
        let counted = singles + values.iter().sum::<u64>();
        self.plan = Plan { runs, kept, ..Plan::default() };
        let built = self.build(write);
        let mut plan = core::mem::take(&mut self.plan);
        // Written once the chain's pages are laid out with them (`Db::write_space`).
        let mut pages = core::mem::take(&mut plan.pages);
        #[cfg(debug_assertions)]
        if let Some(whole) = whole_refused {
            assert_eq!(built.as_ref().err(), Some(&whole), "what the whole count is refused, the pass that writes is");
        }
        let (catalog, height, _) = match built {
            Ok(built) => {
                #[cfg(debug_assertions)]
                {
                    // Every page counted is placed. A root that gives way is placed and then given back as unused.
                    assert_eq!(plan.placed, counted, "what is written is the pages counted");
                    laid_out_once(&plan, nodes);
                }
                built
            }
            // What it took is given back by going back to the space as it was before the commit (`Db::commit_of`).
            Err(refused) => return Err(refused),
        };
        let number = key(write.seq);
        plan.runs.into_iter().chain(plan.kept).chain(plan.unused).for_each(|run| self.space.give(run));
        freed
            .into_iter()
            .chain(plan.passed)
            .chain(write.passed.iter().copied())
            .for_each(|run| self.space.queue(number, run));
        // What the write spilled and no longer reaches was never known to anyone else: it is free now. So is what it
        // took of its own and names in no plant or link; what a plant names is had as a tree of the commit before is,
        // and what a link names and no longer reaches was given back above.
        write.spilled.iter().filter(|page| !live.contains(page)).for_each(|page| self.space.give((*page, 1)));
        unnamed(write, size).into_iter().for_each(|extent| self.space.give(extent));
        self.dropped.extend(dropped.into_iter().map(|(child, level)| (number, child, level)));
        // What is read of what was dropped waits under this commit, as what it stopped using does, and the next commit
        // frees it as it begins: not this one, since what was dropped is still dropped if this commit is refused, to be
        // read again by the next, and a page of it this commit took and wrote over would be read as damage.
        self.walk_dropped(number);
        #[cfg(debug_assertions)]
        let (its, after) = (runs_of(pages.keys()), pages.keys().next_back().map(|page| page + 1));
        let written = self.write_space(write.seq, number, &mut pages).and_then(|(spill, said)| {
            #[cfg(debug_assertions)]
            {
                let chain: Vec<u64> = said
                    .chain
                    .iter()
                    .filter(|before| before.stamp == write.seq)
                    .map(|before| before.page.get())
                    .collect();
                let follows = after.is_some_and(|after| chain.iter().zip(after..).all(|(page, past)| *page == past));
                self.chain_written.0 += 1;
                self.chain_written.1 += u64::from(follows);
                self.chain_written.2 += chain.len() as u64;
                // A page of the chain may join two of the commit's runs, and take a call away.
                self.chain_written.3 += runs_of(pages.keys()).saturating_sub(its);
            }
            self.put_out(pages, &plan.laid)?;
            self.space_written(said);
            Ok(spill)
        });
        let written = match written {
            Ok(written) => written,
            Err(refused) => {
                // Nothing the commit wrote is reached, and what it dropped is not dropped. `Db::commit_of` puts the
                // space and the end of the file back as they were.
                self.dropped = was;
                return Err(refused);
            }
        };
        self.commits.push(Commit { seq: write.seq, catalog, height, space: Some(written) });
        Ok(self.newest())
    }

    /// Take out of what is held out the pages of each value a write links, and of each tree it plants: they are the
    /// tree's.
    fn claim_links(&mut self, write: &Write) -> Result<(), Error> {
        let size = self.store.page_size() as u64;
        for done in &write.done {
            // It is held out, as a lease or as named by a record ahead, which put the end past it.
            match done {
                Done::Link { value, .. } => self.space.claim((value.page.get(), value.len.div_ceil(size))),
                Done::Plant { planted, .. } => planted.extents().for_each(|extent| self.space.claim(extent)),
                _ => {}
            }
        }
        Ok(())
    }

    /// Where a commit's free space is written: none for the database before anything was committed.
    ///
    /// # Errors
    ///
    /// [`Error::NoWrite`] and [`Error::NoSuchHold`].
    pub fn space_of(&self, at: At) -> Result<Option<Spill>, Error> {
        Ok(self.commit_at(at)?.space)
    }

    /// Write the trees of a write and the catalog that names them, and say the catalog's root, how many levels
    /// it has, and the catalog as it was in memory before it was written.
    fn build(&mut self, write: &Write) -> Result<(Option<Under>, u8, Node), Error> {
        let before = self.commits[self.commits.len() - 1];
        let seq = write.seq;
        let mut catalog = before.catalog.map(Node::Page).unwrap_or(Node::Leaf(Rc::default(), Read::default()));
        let height = before.height.max(1);
        for (name, tree) in &write.trees {
            let Some(tree) = tree else {
                self.change(&mut catalog, height, name, None)?;
                continue;
            };
            let (root, levels, gave_way) = match &tree.root {
                Some(root) => self.write_tree(root, tree.height, seq, tree.layout)?,
                None => (None, 0, false),
            };
            let summary = root.map_or([0; catalog::SUMMARY], |root| root.summary);
            let entry = catalog::Entry {
                root: root.map(|child| (child.page, child.checksum, child.stamp)),
                swapped: if gave_way { seq } else { tree.swapped },
                height: levels,
                count: root.map_or(0, |child| child.count),
                hash: root.map_or([0; 16], |child| child.hash),
                created: tree.created,
                layout: tree.layout,
                summary: &summary[..tree.layout.summary()],
            };
            let mut bytes = [0; catalog::Entry::MOST];
            let len = entry.write(&mut bytes)?;
            self.change(&mut catalog, height, name, Some(Value::Here(bytes[..len].to_vec())))?;
        }
        self.refence(&mut catalog, height, true)?;
        let (root, height, gave_way) = self.write_tree(&catalog, height, seq, Layout::default())?;
        // The catalog's root says, by its interval, the commit that last had it give way, as a tree's catalog entry
        // does by its swapped: a root written again over the names it covered keeps the one before's. A catalog
        // first written, or one whose interval was written as its stamp, is said changed by it, which is sound.
        let interval = match before.catalog {
            Some(was) if !gave_way => was.child.interval,
            _ => seq,
        };
        let root = root.map(|root| Under { child: Child { interval, ..root.child }, ..root });
        Ok((root, height, catalog))
    }
}

/// How many runs of pages one after another `pages` lie in, in order.
#[cfg(debug_assertions)]
fn runs_of<'a>(pages: impl Iterator<Item = &'a u64> + Clone) -> u64 {
    let breaks = pages.clone().zip(pages.clone().skip(1)).filter(|(at, next)| **at + 1 != **next).count();
    (breaks + usize::from(pages.clone().next().is_some())) as u64
}

/// How many rows a node in memory holds, or entries that are written: where what joins made of it met is counted in
/// these. A page holds none in memory.
fn held(node: &Node) -> usize {
    match node {
        Node::Leaf(rows, _) => rows.len(),
        Node::Laid(laid, _) => laid.len(),
        Node::Branch(under, _) => written(under).count(),
        Node::Page(_) => 0,
    }
}

/// The key of the first row of a node joined to the one before it, or of its first entry that is written, as the
/// join gives it: a branch's first entry takes `separator`, the one its parent had for it. None if it holds nothing.
/// The entry's own key is not that: a branch's first entry keeps the key it was written with, which may be well
/// below the separator its parent now holds for it.
fn first_key(node: &Node, separator: &[u8]) -> Option<Bytes> {
    match node {
        Node::Leaf(rows, _) => rows.first().map(|(key, _)| key.clone()),
        Node::Laid(laid, _) => laid.keys().into_iter().next(),
        Node::Branch(entries, _) => match entries.first() {
            Some((_, child)) if !holds_nothing(child) => Some(separator.to_vec()),
            _ => written(entries).next().map(|(key, _)| key.to_vec()),
        },
        Node::Page(_) => None,
    }
}

/// Where in a node in memory each of `keys` is, in rows or written entries from its start, as [`held`] counts them:
/// none is its end. A key the node no longer has is left out: an entry settling joined to the one before it.
fn places(node: &Node, keys: &[Option<Bytes>]) -> Vec<usize> {
    let laid = match node {
        Node::Laid(laid, _) => laid.keys(),
        _ => Vec::new(),
    };
    let have: Vec<&[u8]> = match node {
        Node::Leaf(rows, _) => rows.iter().map(|(key, _)| key.as_slice()).collect(),
        Node::Laid(..) => laid.iter().map(Vec::as_slice).collect(),
        Node::Branch(entries, _) => written(entries).map(|(key, _)| key.as_slice()).collect(),
        Node::Page(_) => Vec::new(),
    };
    let found = keys.iter().filter_map(|key| match key {
        None => Some(have.len()),
        Some(key) => have.binary_search(&key.as_slice()).ok(),
    });
    let found: Vec<usize> = found.collect();
    // Only a join of branches settles what it put side by side, so only a branch loses a key.
    debug_assert!(
        matches!(node, Node::Branch(..)) || found.len() == keys.len(),
        "a leaf joins made lost a row where its parts met"
    );
    found
}

/// Where the pages read of a node joins made began, after the first, of the places what was joined into it met, the
/// node holding `held`: a part that held nothing was no page, and its place is another's or the node's start or end.
fn pages_met(met: impl Iterator<Item = usize>, held: usize) -> Vec<usize> {
    let mut pages: Vec<usize> = met.filter(|at| (1..held).contains(at)).collect();
    pages.dedup();
    pages
}
