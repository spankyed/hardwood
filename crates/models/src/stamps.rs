//! What a stamp covers: `changed_since(range, S)` over a tree whose leaves are removed, whose subtrees are cut out
//! and whose root is replaced.
//!
//! The model is a small copy-on-write B+tree as `docs/design.md` describes its stamps (The kernel: file, pages and
//! trees). A page carries the sequence number of the commit that wrote it. A branch entry carries its child's stamp
//! and an interval stamp, which moves whenever the range of keys the entry covers changes. The catalog entry
//! carries the root's stamp and the commit that last swapped the root for a page that commit did not write.
//!
//! `changed_since` prunes a subtree whose stamp is not newer than `S`. That alone is unsound, and the two extra
//! stamps are why: when a leaf is emptied and removed, or a range delete cuts whole subtrees out, a neighbouring
//! entry comes to cover their keys without its own page being rewritten; and when a tree is replaced by one built
//! earlier, or a root with one child left gives way to that child, the new root's page is older than the change.
//!
//! The claim is one-sided: where `changed_since` says no, the range holds what it held at `S`. It may say yes for
//! a range that did not change (a leaf is one unit, and an entry whose interval moved is one unit), which costs a
//! re-run and nothing else. How much more it may say is the second claim: a yes is owed, the range meeting a leaf
//! some commit since `S` wrote, or an entry whose keys some commit since `S` changed, by a split, a neighbour
//! removed or cut out, or a root swapped or giving way. An entry whose child is written again over the keys it
//! covered keeps its interval, so a change under one entry of the root is not a yes for every key that entry covers.
//!
//! **A join** is a node a commit wrote put together with the one beside it under the same branch, as the kernel's
//! `settle` does with a small one: written again as one page if it fits, and if not cut in two anywhere each fits,
//! which is every cut the kernel's two halves as full as each other can make. A page so written takes the newest
//! interval of the two whose keys it covers: over exactly one's keys, that one's. A join loses no key and moves none
//! from one child to another, so what each interval said of its keys, newer than the other's or not, is said of them
//! still, and a page a join writes as a branch owes no yes of its own: its children are as they were.
//!
//! What the model leaves out: values (a key is there or not), and more than one named tree.

use crate::explore::{Parted, Whole};

/// The stamps `changed_since` reads beyond a page's own. [`Protocol::DESIGN`] is both.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A branch entry's interval stamp moves when the keys it covers change, and `changed_since` reads it.
    pub interval_stamps: bool,
    /// Which of the moves that soundness rests on are made: an entry come to cover the keys of a neighbour removed.
    pub moves: Moves,
    /// The catalog records the commit that last swapped the root, or had it give way to its one child, and
    /// `changed_since` reads it.
    pub root_swap_stamped: bool,
    /// An entry whose child is written again over the keys it covered keeps its interval stamp. Without it the
    /// interval moves whenever the child's page is written, as the kernel first built it: sound, and a yes for every
    /// key under an entry whose child was written.
    pub intervals_kept: bool,
    /// A page a join writes over keys neither of the two covered alone moves its interval. Without it a join written
    /// as one page keeps the interval of the node joined into, as `kept` in the kernel did: what the other's interval
    /// said of keys its children came to cover without being written is lost.
    pub a_join_moves_its_interval: bool,
    /// A join cut again where the two met keeps each one's interval. Without it every page a join writes moves its
    /// interval, as the kernel first built it: sound, and a yes for keys whose entry is as it was.
    pub a_join_cut_where_it_met_keeps: bool,
    /// A page a join writes over keys of both takes the newer of their intervals. Without it its interval moves, as
    /// the kernel built it before: sound, and a yes for every key under a branch so written, whose children are as
    /// they were.
    pub a_join_takes_the_newer: bool,
}

impl Protocol {
    /// All of them.
    pub const DESIGN: Protocol = Protocol {
        interval_stamps: true,
        moves: Moves::ALL,
        root_swap_stamped: true,
        intervals_kept: true,
        a_join_moves_its_interval: true,
        a_join_cut_where_it_met_keeps: true,
        a_join_takes_the_newer: true,
    };
}

/// Where an entry comes to cover the keys of a neighbour removed under the same branch, whether its interval moves.
/// A branch left with one child is still a branch unless it is the root: that child taking its siblings' keys is one
/// of these, and the root is [`Protocol::root_swap_stamped`]. Each is a site of the kernel's own (`Db::write_below`
/// for one emptied, `Db::cut` for one cut out).
#[derive(Clone, Copy, Debug)]
pub struct Moves {
    /// A neighbour emptied of its last key, its keys taken by the entry before it.
    pub emptied_to_the_one_before: bool,
    /// A first entry emptied, its keys taken by the one after, whose keys start from the branch's own then.
    pub emptied_first_to_the_one_after: bool,
    /// A neighbour a range delete cut out whole, its keys taken by the entry before it.
    pub cut_to_the_one_before: bool,
    /// A first entry a range delete cut out whole, its keys taken by the one after.
    pub cut_first_to_the_one_after: bool,
}

impl Moves {
    /// Every one.
    pub const ALL: Moves = Moves {
        emptied_to_the_one_before: true,
        emptied_first_to_the_one_after: true,
        cut_to_the_one_before: true,
        cut_first_to_the_one_after: true,
    };

    /// Whether an entry that took the keys of neighbours removed, each cut out or emptied, before it or after it,
    /// moves its interval.
    fn made(&self, taken: impl Iterator<Item = (bool, bool)>) -> bool {
        taken.into_iter().any(|(cut, after)| match (cut, after) {
            (false, false) => self.emptied_to_the_one_before,
            (false, true) => self.emptied_first_to_the_one_after,
            (true, false) => self.cut_to_the_one_before,
            (true, true) => self.cut_first_to_the_one_after,
        })
    }
}

/// A tree over a few keys, and how much may happen to it.
#[derive(Clone, Copy, Debug)]
pub struct Stamped {
    /// The stamps in force.
    pub protocol: Protocol,
    /// Keys are `0..keys`: at most 8.
    pub keys: u8,
    /// The most keys a leaf holds, and the most entries a branch holds.
    pub fanout: usize,
    /// Commits made in the run.
    pub commits: u8,
    /// Whether trees are built aside and swapped in.
    pub swaps: bool,
    /// Whether a commit joins what it wrote with what is beside it.
    pub joins: bool,
}

/// A set of keys, a bit each.
type Keys = u8;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Node {
    Leaf { stamp: u8, keys: Keys },
    Branch { stamp: u8, entries: Vec<Entry> },
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Entry {
    /// The entry covers from this key up to the next entry's, or to the end of its branch.
    low: u8,
    child_stamp: u8,
    interval_stamp: u8,
    child: Node,
}

impl Node {
    fn stamp(&self) -> u8 {
        match self {
            Node::Leaf { stamp, .. } | Node::Branch { stamp, .. } => *stamp,
        }
    }

    fn keys(&self) -> Keys {
        match self {
            Node::Leaf { keys, .. } => *keys,
            Node::Branch { entries, .. } => entries.iter().fold(0, |keys, entry| keys | entry.child.keys()),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Node::Leaf { keys, .. } => *keys == 0,
            Node::Branch { entries, .. } => entries.is_empty(),
        }
    }

    fn depth(&self) -> usize {
        match self {
            Node::Leaf { .. } => 1,
            Node::Branch { entries, .. } => 1 + entries.iter().map(|entry| entry.child.depth()).max().unwrap_or(0),
        }
    }
}

/// The keys of `[from, to)`.
fn range(from: u8, to: u8) -> Keys {
    (0..8).filter(|key| (from..to).contains(key)).fold(0, |keys, key| keys | 1 << key)
}

/// The range each entry of a branch covering `[low, high)` covers.
fn intervals(entries: &[Entry], low: u8, high: u8) -> Vec<(u8, u8)> {
    (0..entries.len())
        .map(|at| {
            let from = if at == 0 { low } else { entries[at].low };
            (from, entries.get(at + 1).map_or(high, |next| next.low))
        })
        .collect()
}

/// One thing that can happen: each is a commit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// Write a key that is not there.
    Put(u8),
    /// Delete a key that is there.
    Delete(u8),
    /// Delete every key of `[from, to)`, cutting out whole the subtrees that lie inside it.
    DeleteRange {
        /// The first key deleted.
        from: u8,
        /// The key after the last.
        to: u8,
    },
    /// Build a tree of these keys aside, as a bulk load does.
    Stage(u8),
    /// Make the tree built aside the tree, in one commit.
    Swap,
    /// Inside the commit just made: join the `pair`th two neighbours a join may be made of, in the order
    /// `Stamped::joins` finds them, written as one page if `cut` is 0, and if not as two, the first of `cut` keys or
    /// entries.
    Join {
        /// Which two.
        pair: u8,
        /// Where they are cut again.
        cut: u8,
    },
}

/// What the system holds: the tree, its catalog entry, and a tree being built aside.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The commit that made this tree.
    seq: u8,
    root: Node,
    /// The commit that last made the root a page it did not write.
    swapped: u8,
    staged: Option<Node>,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Ghost {
    /// The keys the tree held after each commit: what a snapshot at that commit reads.
    history: Vec<Keys>,
    /// The keys each commit owes a yes for: those of each leaf it wrote, of each entry whose keys it changed, and all
    /// of them where it swapped the root or had it give way. Said by what the commit did, not by any stamp. A page a
    /// join writes over keys of two is one unit with the newer: its keys are owed as of the commit that moved that
    /// one's interval, the yes an entry is for every key it covers once its interval has moved.
    owed: Vec<Keys>,
    /// What has happened to the tree, for the checks that it did.
    seen: Seen,
}

/// How much of what [`Stamped`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// What a commit did to the tree's shape, or what all of them have.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Seen {
    split: bool,
    absorbed: bool,
    cut: bool,
    collapsed: bool,
    swapped: bool,
    joined: bool,
    joined_and_cut_where_it_met: bool,
    joined_newer_into_older: bool,
    branches_joined_over_both: bool,
}

/// What one commit did: to the tree's shape, and the keys it owes a yes for.
#[derive(Clone, Copy, Debug, Default)]
struct Did {
    seen: Seen,
    owed: Keys,
    /// Keys owed as of an earlier commit: a page a join writes, as of the newer interval of the two it covers keys of.
    owed_as_of: [(u8, Keys); 2],
}

impl Seen {
    fn and(self, more: Seen) -> Seen {
        Seen {
            split: self.split || more.split,
            absorbed: self.absorbed || more.absorbed,
            cut: self.cut || more.cut,
            collapsed: self.collapsed || more.collapsed,
            swapped: self.swapped || more.swapped,
            joined: self.joined || more.joined,
            joined_and_cut_where_it_met: self.joined_and_cut_where_it_met || more.joined_and_cut_where_it_met,
            joined_newer_into_older: self.joined_newer_into_older || more.joined_newer_into_older,
            branches_joined_over_both: self.branches_joined_over_both || more.branches_joined_over_both,
        }
    }
}

impl Stamped {
    /// Leaves of `keys` at full fill under as many levels of branches as they need, every page stamped `seq`.
    fn bulk(&self, keys: Keys, seq: u8) -> Node {
        let all: Vec<u8> = (0..self.keys).filter(|key| keys & (1 << key) != 0).collect();
        let mut level: Vec<(u8, Node)> = all
            .chunks(self.fanout)
            .map(|chunk| (chunk[0], Node::Leaf { stamp: seq, keys: chunk.iter().fold(0, |keys, key| keys | 1 << key) }))
            .collect();
        if level.is_empty() {
            return Node::Leaf { stamp: seq, keys: 0 };
        }
        while level.len() > 1 {
            level = level
                .chunks(self.fanout)
                .map(|chunk| {
                    let entries = chunk.iter().cloned().map(|(low, child)| Entry {
                        low,
                        child_stamp: seq,
                        interval_stamp: seq,
                        child,
                    });
                    (chunk[0].0, Node::Branch { stamp: seq, entries: entries.collect() })
                })
                .collect();
        }
        level.remove(0).1
    }

    /// Write `key` under `node`, which covers `[low, high)`. A node that overflows gives back its upper half and the
    /// key it starts at.
    fn put(&self, node: &mut Node, (low, high): (u8, u8), key: u8, seq: u8, did: &mut Did) -> Option<(u8, Node)> {
        match node {
            Node::Leaf { stamp, keys } => {
                (*stamp, *keys) = (seq, *keys | 1 << key);
                did.owed |= range(low, high);
                let held: Vec<u8> = (0..8).filter(|key| *keys & (1 << key) != 0).collect();
                (held.len() > self.fanout).then(|| {
                    let upper = &held[held.len() / 2..];
                    let moved = upper.iter().fold(0, |keys, key| keys | 1 << key);
                    *keys &= !moved;
                    did.seen.split = true;
                    (upper[0], Node::Leaf { stamp: seq, keys: moved })
                })
            }
            Node::Branch { stamp, entries } => {
                *stamp = seq;
                let at = entries.iter().rposition(|entry| entry.low <= key).unwrap_or(0);
                let covers = intervals(entries, low, high)[at];
                let overflow = self.put(&mut entries[at].child, covers, key, seq, did);
                entries[at].child_stamp = seq;
                if !self.protocol.intervals_kept {
                    entries[at].interval_stamp = seq;
                }
                if let Some((low, child)) = overflow {
                    // The entry that was split covers less, and the new one covers what it gave up.
                    entries[at].interval_stamp = seq;
                    entries.insert(at + 1, Entry { low, child_stamp: seq, interval_stamp: seq, child });
                    did.owed |= range(covers.0, covers.1);
                }
                (entries.len() > self.fanout).then(|| {
                    let upper = entries.split_off(entries.len() / 2);
                    (upper[0].low, Node::Branch { stamp: seq, entries: upper })
                })
            }
        }
    }

    /// Delete the keys of `[from, to)` under `node`, which covers `[low, high)`, cutting out whole the subtrees that lie
    /// inside it if this is a range delete; a key deleted alone is found in its leaf, which may be emptied. Whether
    /// anything was deleted.
    fn delete(
        &self,
        node: &mut Node,
        (low, high): (u8, u8),
        (from, to): (u8, u8),
        cuts: bool,
        seq: u8,
        did: &mut Did,
    ) -> bool {
        match node {
            Node::Leaf { stamp, keys } => {
                let gone = *keys & range(from, to);
                if gone != 0 {
                    (*stamp, *keys) = (seq, *keys & !gone);
                    did.owed |= range(low, high);
                }
                gone != 0
            }
            Node::Branch { stamp, entries } => {
                let before = intervals(entries, low, high);
                let mut kept = Vec::new();
                // What each entry removed covered, and whether it was cut out whole.
                let mut removed = Vec::new();
                let mut changed = false;
                for (mut entry, covers) in std::mem::take(entries).into_iter().zip(&before) {
                    if cuts && from <= covers.0 && covers.1 <= to {
                        // Wholly inside: cut out, its pages not read.
                        (changed, did.seen.cut) = (true, true);
                        removed.push((*covers, true));
                        continue;
                    }
                    if covers.0 < to
                        && from < covers.1
                        && self.delete(&mut entry.child, *covers, (from, to), cuts, seq, did)
                    {
                        changed = true;
                        entry.child_stamp = seq;
                        if !self.protocol.intervals_kept {
                            entry.interval_stamp = seq;
                        }
                        if entry.child.is_empty() {
                            removed.push((*covers, false));
                            continue;
                        }
                    }
                    kept.push((entry, *covers));
                }
                if changed {
                    *stamp = seq;
                    let (mut entries_kept, was): (Vec<Entry>, Vec<(u8, u8)>) = kept.into_iter().unzip();
                    if let Some(first) = entries_kept.first_mut() {
                        first.low = low;
                    }
                    let now = intervals(&entries_kept, low, high);
                    for ((entry, was), now) in entries_kept.iter_mut().zip(&was).zip(&now) {
                        if was != now {
                            // It covers keys another entry covered, and its own page was not rewritten for it: those
                            // past its end were of entries after it, and those before its start of the first.
                            let taken = removed.iter().filter(|((from, to), _)| now.0 <= *from && *to <= now.1);
                            let taken = taken.filter(|((from, to), _)| *to <= was.0 || was.1 <= *from);
                            if self.protocol.moves.made(taken.map(|((from, _), cut)| (*cut, *from < was.0))) {
                                entry.interval_stamp = seq;
                            }
                            did.seen.absorbed |= entry.child_stamp != seq;
                            did.owed |= range(now.0, now.1);
                        }
                    }
                    *entries = entries_kept;
                } else {
                    *entries = kept.into_iter().map(|(entry, _)| entry).collect();
                }
                changed
            }
        }
    }

    /// Whether `[from, to)` may hold something other than it held at commit `since`.
    pub fn changed_since(&self, system: &System, (from, to): (u8, u8), since: u8) -> bool {
        if self.protocol.root_swap_stamped && system.swapped > since {
            return true;
        }
        system.root.stamp() > since && self.walk(&system.root, (0, self.keys), (from, to), since)
    }

    /// The same of a node whose stamp is newer than `since`.
    fn walk(&self, node: &Node, (low, high): (u8, u8), (from, to): (u8, u8), since: u8) -> bool {
        match node {
            // A leaf is one unit: any of its keys may be the one that changed.
            Node::Leaf { .. } => true,
            Node::Branch { entries, .. } => entries.iter().zip(intervals(entries, low, high)).any(|(entry, covers)| {
                let overlaps = covers.0 < to && from < covers.1;
                let moved = self.protocol.interval_stamps && entry.interval_stamp > since;
                overlaps && (moved || (entry.child_stamp > since && self.walk(&entry.child, covers, (from, to), since)))
            }),
        }
    }

    /// Every range of keys.
    fn ranges(&self) -> impl Iterator<Item = (u8, u8)> {
        let keys = self.keys;
        (0..keys).flat_map(move |from| (from + 1..=keys).map(move |to| (from, to)))
    }

    /// The trees a bulk load may build aside: none, the lower half, and all but the first key.
    fn staged_sets(&self) -> [Keys; 3] {
        [0, range(0, self.keys / 2), range(1, self.keys)]
    }
}

/// Where two neighbours a join may be made of lie: the path of entries down to their branch, and the first's place.
type Pair = (Vec<usize>, usize);

impl Stamped {
    /// Every two neighbours under one branch, one of them written by commit `seq`, in the order they are found.
    fn joins(node: &Node, seq: u8, path: &mut Vec<usize>, found: &mut Vec<Pair>) {
        let Node::Branch { entries, .. } = node else { return };
        for at in 0..entries.len() {
            if at + 1 < entries.len() && (entries[at].child_stamp == seq || entries[at + 1].child_stamp == seq) {
                found.push((path.clone(), at));
            }
            path.push(at);
            Self::joins(&entries[at].child, seq, path, found);
            path.pop();
        }
    }

    /// How many keys or entries the two at `at` hold together.
    fn joined_len(entries: &[Entry], at: usize) -> usize {
        let len = |node: &Node| match node {
            Node::Leaf { keys, .. } => keys.count_ones() as usize,
            Node::Branch { entries, .. } => entries.len(),
        };
        len(&entries[at].child) + len(&entries[at + 1].child)
    }

    /// The ways the `pair`th two may be cut again: 0 for one page where they fit in one, and each first page's size
    /// where they do not.
    fn cuts(&self, len: usize) -> Vec<u8> {
        if len <= self.fanout {
            return vec![0];
        }
        (1..len).filter(|cut| *cut <= self.fanout && len - cut <= self.fanout).map(|cut| cut as u8).collect()
    }

    /// The branch at `path` under `node`, and the keys it covers.
    fn at_path<'n>(node: &'n mut Node, path: &[usize], (low, high): (u8, u8)) -> (&'n mut Node, (u8, u8)) {
        match path.split_first() {
            None => (node, (low, high)),
            Some((&at, rest)) => {
                let Node::Branch { entries, .. } = node else { unreachable!("a path runs through branches") };
                let covers = intervals(entries, low, high)[at];
                Self::at_path(&mut entries[at].child, rest, covers)
            }
        }
    }

    /// Join the two at `at` under `node`, which covers `[low, high)`, written as one page or cut at `cut`.
    fn join(&self, node: &mut Node, (low, high): (u8, u8), at: usize, cut: u8, seq: u8, did: &mut Did) {
        let Node::Branch { stamp, entries } = node else { unreachable!("two are joined under a branch") };
        *stamp = seq;
        let covers = intervals(entries, low, high);
        let parts = [(covers[at], entries[at].interval_stamp), (covers[at + 1], entries[at + 1].interval_stamp)];
        let first_low = entries[at].low;
        let second = entries.remove(at + 1);
        let first = entries.remove(at);
        did.seen.joined = true;
        // Written as one page, what the second's interval said that the first's did not is in neither's alone.
        did.seen.joined_newer_into_older |= cut == 0 && parts[1].1 > parts[0].1;
        let pieces: Vec<(u8, Node)> = match (first.child, second.child) {
            (Node::Leaf { keys: one, .. }, Node::Leaf { keys: other, .. }) => {
                let all: Vec<u8> = (0..8).filter(|key| (one | other) & (1 << key) != 0).collect();
                let leaf =
                    |keys: &[u8]| Node::Leaf { stamp: seq, keys: keys.iter().fold(0, |keys, key| keys | 1 << key) };
                match usize::from(cut) {
                    0 => vec![(first_low, leaf(&all))],
                    cut => vec![(first_low, leaf(&all[..cut])), (all[cut], leaf(&all[cut..]))],
                }
            }
            (Node::Branch { entries: mut one, .. }, Node::Branch { entries: mut other, .. }) => {
                // The other's first entry began where its branch did, as its parent had it.
                if let Some(head) = other.first_mut() {
                    head.low = second.low;
                }
                one.append(&mut other);
                let branch = |entries: Vec<Entry>| Node::Branch { stamp: seq, entries };
                match usize::from(cut) {
                    0 => vec![(first_low, branch(one))],
                    cut => {
                        let rest = one.split_off(cut);
                        vec![(first_low, branch(one)), (rest[0].low, branch(rest))]
                    }
                }
            }
            _ => unreachable!("every node under a branch is at one level"),
        };
        let lows: Vec<u8> = pieces.iter().map(|(low, _)| *low).collect();
        for (nth, (piece_low, child)) in pieces.into_iter().enumerate() {
            let from = if at + nth == 0 { low } else { piece_low };
            let to = lows.get(nth + 1).copied().unwrap_or(parts[1].0.1);
            let was = parts.iter().find(|((was_from, was_to), _)| (*was_from, *was_to) == (from, to));
            let newer =
                parts.iter().filter(|((was_from, was_to), _)| *was_from < to && from < *was_to).map(|p| p.1).max();
            let leaf = matches!(child, Node::Leaf { .. });
            // Owed by what the join did, whatever the rules: a leaf it wrote. A branch it wrote has the children it had.
            if leaf {
                did.owed |= range(from, to);
            }
            did.seen.joined_and_cut_where_it_met |= was.is_some();
            did.seen.branches_joined_over_both |= !leaf && was.is_none();
            if let (None, Some(newer)) = (was, newer) {
                did.owed_as_of[nth] = (newer, range(from, to));
            }
            let interval_stamp = match (was, newer) {
                (Some((_, interval)), _) if self.protocol.a_join_cut_where_it_met_keeps => *interval,
                (None, _) if !self.protocol.a_join_moves_its_interval && cut == 0 => parts[0].1,
                (None, Some(newer)) if self.protocol.a_join_takes_the_newer => newer,
                _ => seq,
            };
            entries.insert(at + nth, Entry { low: piece_low, child_stamp: seq, interval_stamp, child });
        }
    }

    /// A root left with one child gives way to it, which covers from then on what the others covered, whether this
    /// commit wrote its page or not.
    fn give_way(&self, system: &mut System, seq: u8, did: &mut Did) {
        let whole = (0, self.keys);
        loop {
            match &mut system.root {
                Node::Branch { entries, .. } if entries.len() == 1 => {
                    system.root = entries.remove(0).child;
                    system.swapped = seq;
                    (did.seen.collapsed, did.owed) = (true, range(whole.0, whole.1));
                }
                Node::Branch { entries, .. } if entries.is_empty() => {
                    system.root = Node::Leaf { stamp: seq, keys: 0 };
                    did.owed = range(whole.0, whole.1);
                }
                _ => break,
            }
        }
    }

    /// The tree after a commit, and what the commit did.
    fn commit(&self, system: &System, action: &Action) -> (System, Did) {
        let mut system = system.clone();
        if let Action::Join { pair, cut } = *action {
            let (seq, mut did) = (system.seq, Did::default());
            let mut found = Vec::new();
            Self::joins(&system.root, seq, &mut Vec::new(), &mut found);
            let (path, at) = found.swap_remove(usize::from(pair));
            let (branch, covers) = Self::at_path(&mut system.root, &path, (0, self.keys));
            self.join(branch, covers, at, cut, seq, &mut did);
            // Every branch down to it is written again; the root among them.
            Self::rewritten(&mut system.root, &path, seq);
            self.give_way(&mut system, seq, &mut did);
            return (system, did);
        }
        system.seq += 1;
        let (seq, mut did) = (system.seq, Did::default());
        let whole = (0, self.keys);
        match *action {
            Action::Put(key) => {
                if let Some((low, child)) = self.put(&mut system.root, whole, key, seq, &mut did) {
                    let lower = std::mem::replace(&mut system.root, Node::Leaf { stamp: seq, keys: 0 });
                    let entry = |low, child| Entry { low, child_stamp: seq, interval_stamp: seq, child };
                    system.root = Node::Branch { stamp: seq, entries: vec![entry(0, lower), entry(low, child)] };
                    did.owed |= range(whole.0, whole.1);
                }
            }
            Action::Delete(key) => {
                self.delete(&mut system.root, whole, (key, key + 1), false, seq, &mut did);
            }
            Action::DeleteRange { from, to } => {
                self.delete(&mut system.root, whole, (from, to), true, seq, &mut did);
            }
            Action::Stage(set) => system.staged = Some(self.bulk(self.staged_sets()[usize::from(set)], seq)),
            Action::Swap => {
                system.root = system.staged.take().expect("a tree was built aside");
                system.swapped = seq;
                (did.seen.swapped, did.owed) = (true, range(whole.0, whole.1));
            }
            Action::Join { .. } => unreachable!("a join is made above"),
        }
        self.give_way(&mut system, seq, &mut did);
        (system, did)
    }

    /// The branches down `path` written by commit `seq`: each its own stamp and its entry's.
    fn rewritten(node: &mut Node, path: &[usize], seq: u8) {
        let Node::Branch { stamp, entries } = node else { return };
        *stamp = seq;
        if let Some((&at, rest)) = path.split_first() {
            entries[at].child_stamp = seq;
            Self::rewritten(&mut entries[at].child, rest, seq);
        }
    }
}

impl Parted for Stamped {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System { seq: 0, root: Node::Leaf { stamp: 0, keys: 0 }, swapped: 0, staged: None };
        let ghost = Ghost { history: vec![0], owed: vec![0], seen: Seen::default() };
        vec![Whole { system, ghost, spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        // A join is made inside the commit just made, of what it wrote: until the next, which writes its own.
        if self.joins {
            let mut found = Vec::new();
            Self::joins(&system.root, system.seq, &mut Vec::new(), &mut found);
            for (pair, (path, at)) in found.iter().enumerate() {
                let mut root = system.root.clone();
                let (Node::Branch { entries, .. }, _) = Self::at_path(&mut root, path, (0, self.keys)) else {
                    unreachable!("a path ends at a branch")
                };
                let len = Self::joined_len(entries, *at);
                actions.extend(self.cuts(len).into_iter().map(|cut| Action::Join { pair: pair as u8, cut }));
            }
        }
        if spent.commits == self.commits {
            return actions;
        }
        let held = system.root.keys();
        for key in 0..self.keys {
            actions.push(if held & (1 << key) == 0 { Action::Put(key) } else { Action::Delete(key) });
        }
        for (from, to) in self.ranges() {
            // A range of one key is a delete, and a range holding nothing writes nothing.
            if to - from > 1 && held & range(from, to) != 0 {
                actions.push(Action::DeleteRange { from, to });
            }
        }
        if self.swaps {
            match system.staged {
                None => actions.extend((0..3).map(Action::Stage)),
                Some(_) => actions.push(Action::Swap),
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        self.commit(system, action).0
    }

    /// The commit is made again from the tree as it was, for what it did to the tree's shape: a step says what
    /// the tree is, and not how it came to be.
    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let (_, did) = self.commit(before, action);
        let (mut history, mut owed) = (ghost.history.clone(), ghost.owed.clone());
        if matches!(action, Action::Join { .. }) {
            // Inside the commit it settles: what it owes is that commit's, but for what is owed as of one before.
            *owed.last_mut().expect("a commit was made") |= did.owed;
            for (as_of, keys) in did.owed_as_of {
                owed[usize::from(as_of)] |= keys;
            }
        } else {
            history.push(after.root.keys());
            owed.push(did.owed);
        }
        Ghost { history, owed, seen: ghost.seen.and(did.seen) }
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        match action {
            Action::Join { .. } => *spent,
            _ => Spent { commits: spent.commits + 1 },
        }
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Node, Stamped, State, range};

    /// Where `changed_since(range, S)` says no, the range holds what it held at `S`: for every range and every `S`.
    pub fn a_stamp_never_hides_a_change(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| {
            let now = state.system.root.keys();
            (0..=state.system.seq).all(|since| {
                let then = state.ghost.history[usize::from(since)];
                model.ranges().all(|(from, to)| {
                    model.changed_since(&state.system, (from, to), since) || (now ^ then) & range(from, to) == 0
                })
            })
        }
    }

    /// Where `changed_since(range, S)` says yes, the range meets keys some commit since `S` owes a yes for: those of a
    /// leaf it wrote, of an entry whose keys it changed, or all of them where it swapped the root or had it give way.
    pub fn a_yes_is_owed(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| {
            (0..state.system.seq).all(|since| {
                let owed = state.ghost.owed[usize::from(since) + 1..].iter().fold(0, |keys, owed| keys | owed);
                model.ranges().all(|(from, to)| {
                    !model.changed_since(&state.system, (from, to), since) || owed & range(from, to) != 0
                })
            })
        }
    }

    /// Nothing has changed since the newest commit, and `changed_since` says so of every range.
    pub fn nothing_has_changed_since_now(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| model.ranges().all(|range| !model.changed_since(&state.system, range, state.system.seq))
    }

    /// The tree is consistent with itself: an entry holds its child's stamp, no node but the root is empty, and
    /// every key is under the entry that covers it.
    pub fn the_tree_is_well_formed(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        fn well_formed(node: &Node, (low, high): (u8, u8), fanout: usize) -> bool {
            match node {
                Node::Leaf { keys, .. } => *keys & !range(low, high) == 0 && keys.count_ones() as usize <= fanout,
                Node::Branch { entries, .. } => {
                    entries.len() <= fanout
                        && entries.iter().zip(super::intervals(entries, low, high)).all(|(entry, covers)| {
                            entry.child_stamp == entry.child.stamp()
                                && !entry.child.is_empty()
                                && covers.0 < covers.1
                                && well_formed(&entry.child, covers, fanout)
                        })
                }
            }
        }
        move |state| well_formed(&state.system.root, (0, model.keys), model.fanout)
    }

    /// `changed_since` says no of one range while it says yes of another: it prunes, and is not saying yes to all.
    pub fn a_range_is_pruned(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| {
            (0..state.system.seq).any(|since| {
                model.changed_since(&state.system, (0, model.keys), since)
                    && model.ranges().any(|range| !model.changed_since(&state.system, range, since))
            })
        }
    }

    /// A range under an entry of the root whose child is a branch written since `S` is said unchanged: a change
    /// under one entry of the root is not a yes for every key that entry covers.
    pub fn a_range_under_a_written_entry_is_pruned(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| {
            let Node::Branch { entries, .. } = &state.system.root else { return false };
            let covers = super::intervals(entries, 0, model.keys);
            (0..state.system.seq).any(|since| {
                entries.iter().zip(&covers).any(|(entry, &(low, high))| {
                    let under = |&(from, to): &(u8, u8)| low <= from && to <= high;
                    matches!(entry.child, Node::Branch { .. })
                        && entry.child_stamp > since
                        && model.ranges().filter(under).any(|range| !model.changed_since(&state.system, range, since))
                })
            })
        }
    }

    /// A leaf overflowed and was split.
    pub fn a_leaf_splits(state: &State) -> bool {
        state.ghost.seen.split
    }

    /// An entry came to cover keys another entry covered, without its own page being rewritten.
    pub fn an_entry_absorbs_a_removed_neighbour(state: &State) -> bool {
        state.ghost.seen.absorbed
    }

    /// A range delete cut a subtree out whole.
    pub fn a_subtree_is_cut_out(state: &State) -> bool {
        state.ghost.seen.cut
    }

    /// A root with one child left gave way to it.
    pub fn a_root_collapses(state: &State) -> bool {
        state.ghost.seen.collapsed
    }

    /// A tree built aside was swapped in.
    pub fn a_tree_is_swapped_in(state: &State) -> bool {
        state.ghost.seen.swapped
    }

    /// Two were joined, one page or two.
    pub fn two_are_joined(state: &State) -> bool {
        state.ghost.seen.joined
    }

    /// A join was cut again where the two met.
    pub fn a_join_is_cut_where_it_met(state: &State) -> bool {
        state.ghost.seen.joined_and_cut_where_it_met
    }

    /// One whose interval was newer was joined into one whose interval was older, as one page.
    pub fn a_newer_interval_is_joined_into_an_older(state: &State) -> bool {
        state.ghost.seen.joined_newer_into_older
    }

    /// Two branches were joined and written as a page over keys of both.
    pub fn branches_are_joined_over_both(state: &State) -> bool {
        state.ghost.seen.branches_joined_over_both
    }

    /// The tree is three pages deep.
    pub fn the_tree_has_three_levels(state: &State) -> bool {
        state.system.root.depth() >= 3
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Action, Did, Entry, Ghost, Moves, Node, Protocol, Seen, Spent, Stamped, State, System, range};
    use crate::explore::{Check, Finding, Parted, Whole};

    fn check(model: &Stamped) -> Check<'_, Stamped> {
        Check::new(model)
            .may_end(|_| true)
            .limit(6_000_000)
            .always("a stamp never hides a change", holds::a_stamp_never_hides_a_change(model))
            .always("a yes is owed", holds::a_yes_is_owed(model))
            .always("nothing has changed since now", holds::nothing_has_changed_since_now(model))
            .always("the tree is well formed", holds::the_tree_is_well_formed(model))
    }

    /// Whether the run broke `broken` first, and in how many steps.
    fn breaks(model: &Stamped, broken: &str) -> bool {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } if *property == broken => {
                eprintln!("stamps: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("stamps:   {action:?}");
                }
                true
            }
            _ => panic!("{report}"),
        }
    }

    fn hides_a_change(model: &Stamped) -> bool {
        breaks(model, "a stamp never hides a change")
    }

    const TREE: Stamped =
        Stamped { protocol: Protocol::DESIGN, keys: 6, fanout: 2, commits: 4, swaps: false, joins: false };

    /// A tree whose commits join what they wrote with what is beside it.
    const JOINED: Stamped = Stamped { keys: 5, commits: 5, joins: true, ..TREE };

    // holds: stamp.covers-change
    // holds: stamp.yes-is-owed
    #[test]
    fn a_stamp_never_hides_a_change_under_removal_and_range_delete() {
        let model = Stamped { keys: 6, commits: 6, ..TREE };
        let report = check(&model)
            .sometimes("a range is pruned", holds::a_range_is_pruned(&model))
            .sometimes(
                "a range under a written entry is pruned",
                holds::a_range_under_a_written_entry_is_pruned(&model),
            )
            .sometimes("a leaf splits", holds::a_leaf_splits)
            .sometimes("an entry absorbs a removed neighbour", holds::an_entry_absorbs_a_removed_neighbour)
            .sometimes("a subtree is cut out", holds::a_subtree_is_cut_out)
            .sometimes("a root collapses", holds::a_root_collapses)
            .sometimes("the tree has three levels", holds::the_tree_has_three_levels)
            .run();
        report.assert_holds();
        eprintln!("stamps: removal and range delete: {} states, depth {}", report.states, report.depth);
    }

    // holds: stamp.covers-change
    // holds: stamp.yes-is-owed
    #[test]
    fn a_stamp_never_hides_a_change_under_a_root_swap() {
        let model = Stamped { keys: 4, commits: 5, swaps: true, ..TREE };
        let report = check(&model)
            .sometimes("a range is pruned", holds::a_range_is_pruned(&model))
            .sometimes("a tree is swapped in", holds::a_tree_is_swapped_in)
            .sometimes("a root collapses", holds::a_root_collapses)
            .sometimes("an entry absorbs a removed neighbour", holds::an_entry_absorbs_a_removed_neighbour)
            .run();
        report.assert_holds();
        eprintln!("stamps: root swap: {} states, depth {}", report.states, report.depth);
    }

    // holds: stamp.covers-change
    // holds: stamp.yes-is-owed
    #[test]
    fn a_stamp_never_hides_a_change_and_a_yes_is_owed_where_commits_join() {
        let report = check(&JOINED)
            .sometimes("a range is pruned", holds::a_range_is_pruned(&JOINED))
            .sometimes("two are joined", holds::two_are_joined)
            .sometimes("a join is cut where it met", holds::a_join_is_cut_where_it_met)
            .sometimes("a newer interval is joined into an older", holds::a_newer_interval_is_joined_into_an_older)
            .sometimes("branches are joined over both", holds::branches_are_joined_over_both)
            .sometimes("an entry absorbs a removed neighbour", holds::an_entry_absorbs_a_removed_neighbour)
            .sometimes("the tree has three levels", holds::the_tree_has_three_levels)
            .run();
        report.assert_holds();
        eprintln!("stamps: joins: {} states, depth {}", report.states, report.depth);
    }

    /// Two branches joined and written over keys of both, the page's interval moving, are a yes for every key under
    /// it, though its children are as they were and none of their leaves was written.
    #[test]
    fn a_join_of_branches_that_moves_its_interval_is_a_yes_nothing_owes() {
        let protocol = Protocol { a_join_takes_the_newer: false, ..Protocol::DESIGN };
        assert!(breaks(&Stamped { protocol, ..JOINED }, "a yes is owed"));
    }

    /// A root of four branches over keys 0 to 7, every page written by commit 1: `[0, 2)` of one leaf, `[2, 5)` of
    /// two, `[5, 7)` and `[7, 8)` of one each. What a search of every run cannot reach within eight keys: a branch with
    /// three or more beside one that took a neighbour's keys, so that a join of two leaves the root more than one.
    fn four_branches() -> State {
        let leaf = |keys: &[u8]| Node::Leaf { stamp: 1, keys: keys.iter().fold(0, |keys, key| keys | 1 << key) };
        let entry = |low, child| Entry { low, child_stamp: 1, interval_stamp: 1, child };
        let branch = |entries| Node::Branch { stamp: 1, entries };
        let root = branch(vec![
            entry(0, branch(vec![entry(0, leaf(&[0, 1]))])),
            entry(2, branch(vec![entry(2, leaf(&[2, 3])), entry(4, leaf(&[4]))])),
            entry(5, branch(vec![entry(5, leaf(&[5, 6]))])),
            entry(7, branch(vec![entry(7, leaf(&[7]))])),
        ]);
        let all = range(0, 8);
        let system = System { seq: 1, root, swapped: 0, staged: None };
        Whole {
            system,
            ghost: Ghost { history: vec![0, all], owed: vec![0, all], seen: Seen::default() },
            spent: Spent::default(),
        }
    }

    /// From [`four_branches`]: `[5, 7)` is cut out and the entry before it takes its keys, its interval moving; a key of
    /// that entry's first leaf is deleted, writing it; and the two first entries are joined as one page. Whether a stamp
    /// hid a change after each.
    fn the_one_that_took_joined_into_the_one_before(protocol: Protocol) -> bool {
        let model = Stamped { protocol, keys: 8, fanout: 4, commits: 3, swaps: false, joins: true };
        let hides = holds::a_stamp_never_hides_a_change(&model);
        let owed = holds::a_yes_is_owed(&model);
        let mut state = four_branches();
        for action in [Action::DeleteRange { from: 5, to: 7 }, Action::Delete(3), Action::Join { pair: 0, cut: 0 }] {
            assert!(model.actions(&state.system, &state.spent).contains(&action), "{action:?}");
            let system = model.step(&state.system, &action);
            let ghost = model.note(&state.ghost, &state.system, &action, &system);
            state = Whole { spent: model.spend(&state.spent, &action), system, ghost };
            assert!(owed(&state), "{action:?}");
            if !hides(&state) {
                return true;
            }
        }
        assert!(state.ghost.seen.joined_newer_into_older && state.ghost.seen.absorbed);
        false
    }

    /// A join written as one page that keeps the interval of the node joined into loses what the other's said: keys
    /// it came to cover, its children not written for them, are said unchanged. `[5, 7)` asked since commit 1 is no
    /// after the join, and was cut out by commit 2.
    #[test]
    fn a_join_that_keeps_the_interval_of_the_one_joined_into_hides_what_the_other_took() {
        assert!(!the_one_that_took_joined_into_the_one_before(Protocol::DESIGN));
        let protocol = Protocol { a_join_moves_its_interval: false, ..Protocol::DESIGN };
        assert!(the_one_that_took_joined_into_the_one_before(protocol));
    }

    /// Two joined and cut again where they met, each page moving its interval, are a yes for keys whose entry is as it
    /// was: the reviewer's case on #229.
    #[test]
    fn a_join_cut_where_it_met_that_moves_both_intervals_is_a_yes_nothing_owes() {
        let protocol = Protocol { a_join_cut_where_it_met_keeps: false, ..Protocol::DESIGN };
        assert!(breaks(&Stamped { protocol, ..JOINED }, "a yes is owed"));
    }

    #[test]
    fn without_interval_stamps_a_removed_leaf_hides_its_deletes() {
        let protocol = Protocol { interval_stamps: false, ..Protocol::DESIGN };
        // A root of two entries collapses when one goes, which the swap stamp covers: the entry that absorbs a
        // neighbour without being rewritten sits a level down, in a tree three pages deep.
        assert!(hides_a_change(&Stamped { protocol, keys: 5, commits: 6, ..TREE }));
    }

    #[test]
    fn without_the_root_swap_stamp_a_swapped_in_tree_hides_everything() {
        let protocol = Protocol { root_swap_stamped: false, ..Protocol::DESIGN };
        assert!(hides_a_change(&Stamped { protocol, keys: 4, swaps: true, ..TREE }));
    }

    #[test]
    fn without_the_root_swap_stamp_a_collapsed_root_hides_what_was_beside_it() {
        let protocol = Protocol { root_swap_stamped: false, ..Protocol::DESIGN };
        assert!(hides_a_change(&Stamped { protocol, keys: 4, ..TREE }));
    }

    /// Each move that soundness rests on, left out alone.
    fn without(moves: Moves) -> Stamped {
        Stamped { protocol: Protocol { moves, ..Protocol::DESIGN }, keys: 6, commits: 6, ..TREE }
    }

    #[test]
    fn without_the_move_of_the_entry_before_one_emptied_its_keys_are_hidden() {
        assert!(hides_a_change(&without(Moves { emptied_to_the_one_before: false, ..Moves::ALL })));
    }

    #[test]
    fn without_the_move_of_the_entry_after_a_first_one_emptied_its_keys_are_hidden() {
        assert!(hides_a_change(&without(Moves { emptied_first_to_the_one_after: false, ..Moves::ALL })));
    }

    #[test]
    fn without_the_move_of_the_entry_before_one_cut_out_its_keys_are_hidden() {
        assert!(hides_a_change(&without(Moves { cut_to_the_one_before: false, ..Moves::ALL })));
    }

    #[test]
    fn without_the_move_of_the_entry_after_a_first_one_cut_out_its_keys_are_hidden() {
        assert!(hides_a_change(&without(Moves { cut_first_to_the_one_after: false, ..Moves::ALL })));
    }

    #[test]
    fn where_an_interval_moves_with_its_page_a_change_is_a_yes_for_all_its_entry_covers() {
        let protocol = Protocol { intervals_kept: false, ..Protocol::DESIGN };
        // A change under one entry of a root whose children are branches: the entry's interval moves, and every key
        // under it is a yes, though no leaf beside the one written changed.
        assert!(breaks(&Stamped { protocol, keys: 6, commits: 6, ..TREE }, "a yes is owed"));
    }

    /// Eight keys and pages of four, joined by commit 3.
    const EIGHT: Stamped = Stamped { keys: 8, fanout: 4, commits: 3, joins: true, ..TREE };

    /// An entry of a leaf holding `keys`, its page written by `written` and its interval by `interval`.
    fn leaf(low: u8, written: u8, interval: u8, keys: &[u8]) -> Entry {
        let keys = keys.iter().fold(0, |keys, key| keys | 1 << key);
        Entry { low, child_stamp: written, interval_stamp: interval, child: Node::Leaf { stamp: written, keys } }
    }

    /// The branch over `[0, 8)` of `entries` after commit 3 joins the two at `at`, cut at `cut`, and what it did.
    fn joined(entries: Vec<Entry>, at: usize, cut: u8) -> (Vec<Entry>, Did) {
        let (mut node, mut did) = (Node::Branch { stamp: 1, entries }, Did::default());
        EIGHT.join(&mut node, (0, 8), at, cut, 3, &mut did);
        let Node::Branch { entries, .. } = node else { unreachable!("a join leaves a branch") };
        (entries, did)
    }

    /// A join is offered of each two neighbours the commit wrote either of, and of no two it wrote neither of.
    #[test]
    fn a_join_is_of_two_one_of_which_the_commit_wrote() {
        let root = Node::Branch {
            stamp: 3,
            entries: vec![leaf(0, 1, 1, &[0, 1]), leaf(2, 3, 3, &[2, 3]), leaf(4, 1, 1, &[4, 5]), leaf(6, 1, 1, &[6])],
        };
        let mut found = Vec::new();
        Stamped::joins(&root, 3, &mut Vec::new(), &mut found);
        assert_eq!(found, vec![(vec![], 0), (vec![], 1)]);
    }

    /// Two leaves cut again inside the first: the page over the first's keys alone keeps the first's older interval,
    /// and the page over both takes the newer, each owed as of the interval it takes.
    #[test]
    fn a_join_cut_inside_the_first_gives_its_first_page_the_first_s_interval() {
        let (entries, did) = joined(vec![leaf(0, 1, 1, &[0, 1, 2]), leaf(4, 3, 2, &[4, 5])], 0, 1);
        let stamps: Vec<(u8, u8)> = entries.iter().map(|entry| (entry.low, entry.interval_stamp)).collect();
        assert_eq!(stamps, vec![(0, 1), (1, 2)]);
        assert_eq!((did.owed, did.owed_as_of), (range(0, 8), [(1, range(0, 1)), (2, range(1, 8))]));
        let seen = did.seen;
        assert!(seen.joined && !seen.joined_and_cut_where_it_met);
        assert!(!seen.joined_newer_into_older && !seen.branches_joined_over_both);
    }

    /// Two leaves written as one page take the newer interval, and are seen as the newer joined into the older only
    /// where the second's is newer.
    #[test]
    fn a_join_as_one_page_takes_the_newer_interval() {
        let (entries, did) = joined(vec![leaf(0, 1, 1, &[0, 1]), leaf(4, 3, 2, &[4])], 0, 0);
        assert_eq!((entries.len(), entries[0].interval_stamp, did.owed_as_of[0]), (1, 2, (2, range(0, 8))));
        assert!(did.seen.joined_newer_into_older && !did.seen.branches_joined_over_both);
        let (entries, did) = joined(vec![leaf(0, 1, 2, &[0, 1]), leaf(4, 3, 2, &[4])], 0, 0);
        assert_eq!((entries[0].interval_stamp, did.seen.joined_newer_into_older), (2, false));
    }

    /// A first entry's low is not what it covers, which begins where its branch does: a join of it owes from there,
    /// and a join of two after it owes from the first's own low.
    #[test]
    fn a_join_owes_from_where_its_first_entry_s_interval_begins() {
        let entries = vec![leaf(2, 1, 1, &[2, 3]), leaf(4, 3, 3, &[5]), leaf(6, 1, 1, &[6, 7])];
        assert_eq!(joined(entries.clone(), 0, 0).1.owed, range(0, 6));
        assert_eq!(joined(entries, 1, 0).1.owed, range(4, 8));
    }

    /// What a run is held to reach is not reached by a tree no commit has written: each says something.
    #[test]
    fn nothing_the_runs_are_held_to_reach_holds_at_the_start() {
        let start = &EIGHT.initial()[0];
        let reached: [fn(&State) -> bool; 10] = [
            holds::a_leaf_splits,
            holds::an_entry_absorbs_a_removed_neighbour,
            holds::a_subtree_is_cut_out,
            holds::a_root_collapses,
            holds::a_tree_is_swapped_in,
            holds::two_are_joined,
            holds::a_join_is_cut_where_it_met,
            holds::a_newer_interval_is_joined_into_an_older,
            holds::branches_are_joined_over_both,
            holds::the_tree_has_three_levels,
        ];
        assert!(reached.iter().all(|holds| !holds(start)));
        assert!(
            !holds::a_range_is_pruned(&EIGHT)(start) && !holds::a_range_under_a_written_entry_is_pruned(&EIGHT)(start)
        );
    }
}
