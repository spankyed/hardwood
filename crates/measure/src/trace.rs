//! A trace shaped like apack's production file, made from a seed.
//!
//! The readings that are not of one call need something to do: a step of apack-state, a reply streamed into a
//! message, a file of the size and mix the design is sized for. This is that, in one place, so that what an LMDB
//! baseline replays is exactly what a reading of the kernel's own formats counts.
//!
//! Nothing here is drawn from any real file. Every number is a parameter of [`Shape`], and each is either a figure
//! `docs/elmdb.md` gives of apack's production file and of what elmdb's consumers do, or an assumption, and says
//! which.
//!
//! A trace is commits. A [`Commit`] is the operations a consumer makes on named trees, with the units they were
//! made in marked, since apack-state nests three deep and a store has to be able to undo any level. An operation
//! names a value by its length and a seed, and [`Value::fill`] gives its bytes: text-like, so that a store that
//! compresses what it is given compresses these about as it would compress prose.

/// A source of numbers that gives the same ones for the same seed, on every system: xoshiro256**, seeded by
/// splitmix64. The repository takes no dependency for it.
#[derive(Debug, Clone)]
pub struct Rng {
    state: [u64; 4],
}

impl Rng {
    /// The source for `seed`.
    pub fn new(seed: u64) -> Rng {
        let mut next = seed;
        let mut split = || {
            next = next.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = next;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            mixed ^ (mixed >> 31)
        };
        Rng { state: [split(), split(), split(), split()] }
    }

    /// The next number.
    pub fn draw(&mut self) -> u64 {
        let [first, second, third, fourth] = &mut self.state;
        let result = second.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let shifted = *second << 17;
        *third ^= *first;
        *fourth ^= *second;
        *second ^= *third;
        *first ^= *fourth;
        *third ^= shifted;
        *fourth = fourth.rotate_left(45);
        result
    }

    /// A number below `bound`, which is above zero. The low numbers are no likelier than the high ones by more
    /// than one part in 2^32 for any bound a trace uses.
    pub fn below(&mut self, bound: u64) -> u64 {
        assert!(bound > 0, "there is no number below zero to give");
        ((u128::from(self.draw()) * u128::from(bound)) >> 64) as u64
    }

    /// A number from `least` up to and including `most`.
    pub fn between(&mut self, least: u64, most: u64) -> u64 {
        assert!(least <= most);
        least + self.below(most - least + 1)
    }
}

/// A value by its length and the seed its bytes are made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Value {
    /// How many bytes it is.
    pub len: u32,
    /// What its bytes are made from.
    pub seed: u64,
}

/// The words a value's text is made of, commonest first.
const WORDS: [&str; 64] = [
    "the", "of", "and", "to", "a", "in", "is", "that", "it", "for", "as", "with", "was", "on", "be", "by", "this",
    "are", "or", "from", "at", "not", "have", "an", "which", "one", "but", "all", "were", "when", "there", "can",
    "more", "if", "no", "out", "other", "what", "time", "up", "into", "only", "state", "some", "could", "them",
    "message", "than", "then", "its", "over", "also", "new", "these", "after", "first", "two", "any", "handler",
    "work", "our", "request", "result", "between",
];

impl Value {
    /// A value of `len` bytes from `seed`.
    pub fn new(len: usize, seed: u64) -> Value {
        Value { len: u32::try_from(len).expect("a value of a trace is under 4 GiB"), seed }
    }

    /// The value's bytes: words, commoner ones more often, in sentences. The same bytes for the same value.
    ///
    /// The first `n` bytes of a value are the first `n` bytes of any longer value of the same seed, so a value
    /// that grows by being appended to has, at each length, the bytes it had before and more.
    pub fn fill(&self) -> Vec<u8> {
        let len = self.len as usize;
        let mut rng = Rng::new(self.seed);
        let mut bytes = Vec::with_capacity(len + 16);
        let mut in_sentence = 0;
        while bytes.len() < len {
            // The smaller of two draws: a word's chance falls off with its place, about as it does in prose.
            let word = WORDS[rng.below(64).min(rng.below(64)) as usize];
            bytes.extend_from_slice(word.as_bytes());
            in_sentence += 1;
            if in_sentence >= 6 && rng.below(8) == 0 {
                bytes.extend_from_slice(b". ");
                in_sentence = 0;
            } else {
                bytes.push(b' ');
            }
        }
        bytes.truncate(len);
        bytes
    }

    /// The value this one is the start of, `more` bytes longer.
    pub fn grown(&self, more: usize) -> Value {
        Value::new(self.len as usize + more, self.seed)
    }
}

/// What a trace is sized by. [`Shape::APACK`] is the file the design is sized for.
///
/// A figure marked *census* is one `docs/elmdb.md` gives. One marked *assumed* is not known from there, and a
/// reading that leans on it has to say so.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    /// What every number of the trace is made from.
    pub seed: u64,
    /// Entities in the file. *Census:* 68.6k.
    pub entities: u32,
    /// How many of them are messages, each with one large field. *Census:* `Message.blocks` is in 7.5k rows.
    pub messages: u32,
    /// The bytes of that field across all messages. *Census:* 141 MB, which is 18.8 KiB a message.
    pub blocks_bytes: u64,
    /// The commits a streamed reply makes, each appending to the field. *Census:* about 41.
    pub reply_commits: u32,
    /// The handlers of a step, each a unit inside the step's, each making one repository command, a unit inside
    /// the handler's. *Census:* apack-state nests three deep; ten handlers is the step the baseline is named for.
    pub step_handlers: u32,
    /// The bytes of an ordinary row, least and most. *Assumed*, around the one figure there is: SQLite held a
    /// note in 185 bytes.
    pub row_bytes: (u32, u32),
    /// The values an indexed field takes. *Assumed:* each ordinary row has one indexed field, a status of a few
    /// values, since the census says indexes are kept inside every commit and not how many.
    pub index_values: u32,
    /// Of a hundred handlers, how many change a row that is there, where the rest make a new one. *Assumed.*
    pub patches_in_a_hundred: u32,
    /// Of a hundred patches, how many change the indexed field. *Assumed.*
    pub reindexed_in_a_hundred: u32,
    /// Whether the large field of a message is text-indexed. *Assumed* not: the schema is the app's. With an
    /// index every append also rewrites the field's entries, in elmdb v2 by far the larger part of the commit.
    pub blocks_indexed: bool,
}

impl Shape {
    /// apack's production file as `docs/elmdb.md` describes it.
    pub const APACK: Shape = Shape {
        seed: 0x6861_7264_776f_6f64,
        entities: 68_600,
        messages: 7_500,
        blocks_bytes: 141_000_000,
        reply_commits: 41,
        step_handlers: 10,
        row_bytes: (60, 310),
        index_values: 6,
        patches_in_a_hundred: 50,
        reindexed_in_a_hundred: 25,
        blocks_indexed: false,
    };

    /// The same proportions at a hundredth of the size, for a test or a trial.
    pub const SMALL: Shape = Shape { entities: 686, messages: 75, blocks_bytes: 1_410_000, ..Shape::APACK };

    /// The mean size of a message's large field.
    pub fn blocks_mean(&self) -> u64 {
        self.blocks_bytes / u64::from(self.messages.max(1))
    }
}

/// The trees a consumer keeps, by what is in them. A store gives each a name of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tree {
    /// A row for each entity, under its type and its number.
    Rows,
    /// A large field of a row, a value of its own that is appended to.
    Large,
    /// An index: a key for each row, made of the field's value and the row's key, and nothing under it.
    Index,
}

/// One thing a consumer does to a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Put a value under a key, over whatever was there.
    Put {
        /// The tree.
        tree: Tree,
        /// The key.
        key: Vec<u8>,
        /// The value.
        value: Value,
    },
    /// Remove a key that is there.
    Delete {
        /// The tree.
        tree: Tree,
        /// The key.
        key: Vec<u8>,
    },
    /// Add bytes to the end of the value under a key that is there. `then` is the whole value afterwards, and
    /// what is added is its last `more` bytes: a store with no append puts `then`.
    Append {
        /// The tree.
        tree: Tree,
        /// The key.
        key: Vec<u8>,
        /// How many bytes are added.
        more: u32,
        /// The value once they are.
        then: Value,
    },
}

/// A part of a commit: one operation, or a unit of them that is undone alone if it fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// An operation.
    Op(Op),
    /// A unit inside the one it is in.
    Unit(Vec<Part>),
}

/// Everything committed at once: the outermost unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// What the outermost unit holds.
    pub parts: Vec<Part>,
}

impl Commit {
    /// Its operations in order, with the units they were made in taken away.
    pub fn ops(&self) -> Vec<&Op> {
        fn gather<'a>(parts: &'a [Part], into: &mut Vec<&'a Op>) {
            for part in parts {
                match part {
                    Part::Op(op) => into.push(op),
                    Part::Unit(parts) => gather(parts, into),
                }
            }
        }
        let mut ops = Vec::new();
        gather(&self.parts, &mut ops);
        ops
    }

    /// How deep its units nest: one for a commit of operations alone.
    pub fn depth(&self) -> usize {
        fn deepest(parts: &[Part]) -> usize {
            1 + parts
                .iter()
                .map(|part| if let Part::Unit(parts) = part { deepest(parts) } else { 0 })
                .max()
                .unwrap_or(0)
        }
        deepest(&self.parts)
    }
}

/// The types of ordinary row, which a key begins with. A message is a type of its own.
const TYPES: [&str; 6] = ["Note", "Thread", "Task", "Run", "Agent", "Setting"];
const MESSAGE: &str = "Message";
/// The values an indexed field takes, of which a shape uses the first few.
const STATUSES: [&str; 8] = ["open", "active", "waiting", "done", "failed", "archived", "draft", "queued"];

/// The key of a row: its type, then its number, so that rows of a type share a prefix as elmdb's keys do.
pub fn row_key(kind: &str, number: u64) -> Vec<u8> {
    [b"row/", kind.as_bytes(), b"/", &number.to_be_bytes()[..]].concat()
}

/// The key of a row's large field.
pub fn large_key(kind: &str, field: &str, number: u64) -> Vec<u8> {
    [b"large/", kind.as_bytes(), b"/", field.as_bytes(), b"/", &number.to_be_bytes()[..]].concat()
}

/// The key of a row's entry in the index on a field: the field's value, then the row's number.
pub fn index_key(kind: &str, field: &str, value: &str, number: u64) -> Vec<u8> {
    [b"index/", kind.as_bytes(), b"/", field.as_bytes(), b"/", value.as_bytes(), b"/", &number.to_be_bytes()[..]]
        .concat()
}

/// An ordinary row the trace has made: which type and status it has.
#[derive(Debug, Clone, Copy)]
struct Row {
    kind: u8,
    number: u64,
    status: u8,
}

/// A trace being made: what has been written so far, so that what comes next changes rows that are there.
#[derive(Debug, Clone)]
pub struct Trace {
    shape: Shape,
    rng: Rng,
    rows: Vec<Row>,
    next: u64,
}

impl Trace {
    /// A trace of `shape`, with nothing written yet.
    pub fn new(shape: Shape) -> Trace {
        Trace { shape, rng: Rng::new(shape.seed), rows: Vec::new(), next: 1 }
    }

    /// The shape it is made to.
    pub fn shape(&self) -> &Shape {
        &self.shape
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    fn row_value(&mut self) -> Value {
        let (least, most) = self.shape.row_bytes;
        Value::new(self.rng.between(u64::from(least), u64::from(most)) as usize, self.rng.draw())
    }

    /// A new ordinary row and its index entry.
    fn create(&mut self) -> Vec<Op> {
        let row = Row {
            kind: self.rng.below(TYPES.len() as u64) as u8,
            number: self.number(),
            status: self.rng.below(u64::from(self.shape.index_values.clamp(1, 8))) as u8,
        };
        self.rows.push(row);
        let (kind, status) = (TYPES[row.kind as usize], STATUSES[row.status as usize]);
        vec![
            Op::Put { tree: Tree::Rows, key: row_key(kind, row.number), value: self.row_value() },
            Op::Put { tree: Tree::Index, key: index_key(kind, "status", status, row.number), value: Value::new(0, 0) },
        ]
    }

    /// A row that is there put again, and its index entry moved if the indexed field changed.
    fn patch(&mut self) -> Vec<Op> {
        let at = self.rng.below(self.rows.len() as u64) as usize;
        let row = self.rows[at];
        let kind = TYPES[row.kind as usize];
        let mut ops = vec![Op::Put { tree: Tree::Rows, key: row_key(kind, row.number), value: self.row_value() }];
        let values = u64::from(self.shape.index_values.clamp(1, 8));
        if values > 1 && self.rng.below(100) < u64::from(self.shape.reindexed_in_a_hundred) {
            // Another status than the one it has.
            let status = ((u64::from(row.status) + 1 + self.rng.below(values - 1)) % values) as u8;
            self.rows[at].status = status;
            let (was, is) = (STATUSES[row.status as usize], STATUSES[status as usize]);
            ops.push(Op::Delete { tree: Tree::Index, key: index_key(kind, "status", was, row.number) });
            ops.push(Op::Put {
                tree: Tree::Index,
                key: index_key(kind, "status", is, row.number),
                value: Value::new(0, 0),
            });
        }
        ops
    }

    /// A message and its large field, whole, as loading the file puts it.
    fn message(&mut self) -> Vec<Op> {
        let number = self.number();
        // From a twentieth of the mean to nearly twice it, evenly: the mean is the census's, the spread assumed.
        let mean = self.shape.blocks_mean();
        let len = self.rng.between(mean / 20, 2 * mean - mean / 20) as usize;
        vec![
            Op::Put { tree: Tree::Rows, key: row_key(MESSAGE, number), value: self.row_value() },
            Op::Put {
                tree: Tree::Large,
                key: large_key(MESSAGE, "blocks", number),
                value: Value::new(len, self.rng.draw()),
            },
        ]
    }

    /// The file as it stands: every entity of the shape made, a thousand to a commit, messages among the rest in
    /// the proportion the shape has them.
    pub fn load(&mut self) -> Vec<Commit> {
        let (entities, messages) = (u64::from(self.shape.entities), u64::from(self.shape.messages));
        let mut commits = Vec::new();
        let mut parts = Vec::new();
        let mut made = 0;
        for entity in 0..entities {
            // Spread evenly: one is a message whenever the count of messages due by here goes up.
            let due = (entity + 1) * messages / entities;
            let ops = if due > made {
                made = due;
                self.message()
            } else {
                self.create()
            };
            parts.extend(ops.into_iter().map(Part::Op));
            if (entity + 1) % 1000 == 0 || entity + 1 == entities {
                commits.push(Commit { parts: std::mem::take(&mut parts) });
            }
        }
        commits
    }

    /// A step of apack-state: the step's unit, in it a unit for each handler, in each of those a unit for the one
    /// repository command the handler makes, which makes a new row or changes one that is there.
    pub fn step(&mut self) -> Commit {
        let handlers = (0..self.shape.step_handlers).map(|_| {
            let patches = !self.rows.is_empty() && self.rng.below(100) < u64::from(self.shape.patches_in_a_hundred);
            let ops = if patches { self.patch() } else { self.create() };
            let command = Part::Unit(ops.into_iter().map(Part::Op).collect());
            Part::Unit(vec![command])
        });
        Commit { parts: handlers.collect() }
    }

    /// A reply streamed into a new message: one commit that makes the message with nothing in its large field,
    /// then as many as the shape says, each adding to the field and putting the row again. The field ends at the
    /// mean size of one.
    pub fn streamed_reply(&mut self) -> Vec<Commit> {
        let number = self.number();
        let (row, field) = (row_key(MESSAGE, number), large_key(MESSAGE, "blocks", number));
        let mut blocks = Value::new(0, self.rng.draw());
        let unit = |ops: Vec<Op>| Commit { parts: ops.into_iter().map(Part::Op).collect() };
        let mut commits = vec![unit(vec![
            Op::Put { tree: Tree::Rows, key: row.clone(), value: self.row_value() },
            Op::Put { tree: Tree::Large, key: field.clone(), value: blocks },
        ])];
        let (total, commits_left) = (self.shape.blocks_mean(), u64::from(self.shape.reply_commits));
        for commit in 0..commits_left {
            // Uneven chunks that come to the whole: each is from half to one and a half of an even share of
            // what is left, and the last is the rest.
            let left = total - u64::from(blocks.len);
            let share = left / (commits_left - commit);
            let more = if commit + 1 == commits_left { left } else { self.rng.between(share / 2, share + share / 2) };
            blocks = blocks.grown(more as usize);
            commits.push(unit(vec![
                Op::Append { tree: Tree::Large, key: field.clone(), more: more as u32, then: blocks },
                Op::Put { tree: Tree::Rows, key: row.clone(), value: self.row_value() },
            ]));
        }
        commits
    }
}

/// What trees hold after some commits: each key and the length of what is under it. It is the plainest store
/// there is, for checking a trace against and for a reading to ask what was there before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    held: std::collections::BTreeMap<(Tree, Vec<u8>), Value>,
}

impl Contents {
    /// Nothing.
    pub fn new() -> Contents {
        Contents::default()
    }

    /// Do `op`, or say why it cannot be done to what is here.
    pub fn apply(&mut self, op: &Op) -> Result<(), String> {
        match op {
            Op::Put { tree, key, value } => {
                self.held.insert((*tree, key.clone()), *value);
            }
            Op::Delete { tree, key } => {
                self.held.remove(&(*tree, key.clone())).ok_or("a key that is not there is deleted")?;
            }
            Op::Append { tree, key, more, then } => {
                let was = self.held.get(&(*tree, key.clone())).ok_or("a value that is not there is appended to")?;
                if was.seed != then.seed || was.len + more != then.len {
                    return Err("an append does not leave what was there with more after it".to_string());
                }
                self.held.insert((*tree, key.clone()), *then);
            }
        }
        Ok(())
    }

    /// The value under a key, if one is.
    pub fn get(&self, tree: Tree, key: &[u8]) -> Option<Value> {
        self.held.get(&(tree, key.to_vec())).copied()
    }

    /// How many keys a tree holds, and the bytes of the values under them.
    pub fn of(&self, tree: Tree) -> (usize, u64) {
        let values = self.held.iter().filter(|((held, _), _)| *held == tree);
        values.fold((0, 0), |(keys, bytes), (_, value)| (keys + 1, bytes + u64::from(value.len)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_gives_the_same_numbers_every_time_and_another_seed_others() {
        let numbers = |seed| {
            let mut rng = Rng::new(seed);
            [rng.draw(), rng.draw(), rng.draw()]
        };
        assert_eq!(numbers(7), numbers(7));
        assert_ne!(numbers(7), numbers(8));
        // What the generator's authors give for it, seeded as they seed it: a change to either function shows.
        assert_eq!(numbers(0)[0], 0x99ec_5f36_cb75_f2b4);
    }

    #[test]
    fn a_number_below_a_bound_is_below_it_and_every_one_is_given() {
        let mut rng = Rng::new(1);
        let mut given = [0_u32; 5];
        for _ in 0..5000 {
            given[rng.below(5) as usize] += 1;
        }
        assert!(given.iter().all(|count| (800..1200).contains(count)), "{given:?}");
        assert!((0..1000).all(|_| (3..=4).contains(&rng.between(3, 4))));
        assert_eq!(rng.between(9, 9), 9);
    }

    #[test]
    fn a_value_is_its_length_of_text_and_a_longer_one_of_the_same_seed_begins_with_it() {
        let value = Value::new(1000, 42);
        let bytes = value.fill();
        assert_eq!(bytes.len(), 1000);
        assert_eq!(bytes, value.fill());
        assert_ne!(bytes, Value::new(1000, 43).fill());
        assert!(bytes.iter().all(|byte| byte.is_ascii_lowercase() || *byte == b' ' || *byte == b'.'));
        let grown = value.grown(500).fill();
        assert_eq!(grown.len(), 1500);
        assert_eq!(grown[..1000], bytes[..]);
        assert!(Value::new(0, 1).fill().is_empty());
    }

    /// Text-like means it has the repetition prose has: far fewer distinct four-byte runs than random bytes of
    /// the same length would have, which is what a compressor finds.
    #[test]
    fn a_value_repeats_itself_as_prose_does() {
        let bytes = Value::new(19 * 1024, 3).fill();
        let runs: std::collections::HashSet<&[u8]> = bytes.windows(4).collect();
        assert!(runs.len() * 4 < bytes.len(), "{} distinct runs in {} bytes", runs.len(), bytes.len());
    }

    fn replayed(commits: &[Commit], onto: &mut Contents) {
        for commit in commits {
            for op in commit.ops() {
                onto.apply(op).unwrap_or_else(|problem| panic!("{problem}: {op:?}"));
            }
        }
    }

    #[test]
    fn a_shape_and_a_seed_give_one_trace() {
        let made = |shape| {
            let mut trace = Trace::new(shape);
            (trace.load(), trace.step(), trace.streamed_reply())
        };
        assert_eq!(made(Shape::SMALL), made(Shape::SMALL));
        assert_ne!(made(Shape::SMALL).1, made(Shape { seed: 1, ..Shape::SMALL }).1);
    }

    #[test]
    fn the_file_as_it_stands_has_the_entities_the_messages_and_the_bytes_the_shape_gives() {
        for (shape, within) in [(Shape::SMALL, 10), (Shape::APACK, 50)] {
            let mut contents = Contents::new();
            let load = Trace::new(shape).load();
            replayed(&load, &mut contents);
            assert_eq!(contents.of(Tree::Rows).0, shape.entities as usize);
            let (messages, bytes) = contents.of(Tree::Large);
            assert_eq!(messages, shape.messages as usize);
            // Sizes are drawn, so the total is near the shape's and not on it: within a tenth for 75 messages,
            // within a fiftieth for 7,500.
            let off = bytes.abs_diff(shape.blocks_bytes);
            assert!(off * within < shape.blocks_bytes, "{bytes} bytes against {}", shape.blocks_bytes);
            // Every ordinary row is in the index once.
            assert_eq!(contents.of(Tree::Index), ((shape.entities - shape.messages) as usize, 0));
            assert!(load.iter().all(|commit| commit.depth() == 1 && commit.ops().len() <= 2000));
        }
    }

    #[test]
    fn a_step_is_three_units_deep_and_every_handler_makes_one_command() {
        let shape = Shape::SMALL;
        let mut trace = Trace::new(shape);
        let mut contents = Contents::new();
        replayed(&trace.load(), &mut contents);
        for _ in 0..200 {
            let step = trace.step();
            // The step's unit, a handler's, a command's.
            assert_eq!(step.depth(), 3);
            assert_eq!(step.parts.len(), shape.step_handlers as usize);
            for handler in &step.parts {
                let Part::Unit(commands) = handler else { panic!("a handler is a unit") };
                let [Part::Unit(ops)] = commands.as_slice() else { panic!("a handler makes one command") };
                // A row put, with its index entry put, or moved, or left.
                assert!(matches!(ops.len(), 1..=3), "{ops:?}");
                assert!(matches!(&ops[0], Part::Op(Op::Put { tree: Tree::Rows, .. })));
            }
            // Whatever it changes or deletes was there.
            replayed(std::slice::from_ref(&step), &mut contents);
        }
        // Still one index entry a row: a moved entry was taken from where it was.
        assert_eq!(contents.of(Tree::Index).0, contents.of(Tree::Rows).0 - shape.messages as usize);
    }

    #[test]
    fn a_streamed_reply_grows_one_field_to_the_mean_in_the_commits_the_shape_gives() {
        let shape = Shape::APACK;
        let mut trace = Trace::new(shape);
        let reply = trace.streamed_reply();
        assert_eq!(reply.len(), 1 + shape.reply_commits as usize);
        let mut contents = Contents::new();
        replayed(&reply, &mut contents);
        assert_eq!(contents.of(Tree::Large), (1, shape.blocks_mean()));
        assert_eq!(contents.of(Tree::Rows).0, 1);
        let mut whole = Vec::new();
        for commit in &reply[1..] {
            let [Op::Append { more, then, .. }, Op::Put { tree: Tree::Rows, .. }] = commit.ops()[..] else {
                panic!("a commit of a reply appends and puts the row: {commit:?}")
            };
            assert!(*more > 0);
            // What is added is the end of what is then there, after what was there before.
            let then = then.fill();
            assert_eq!(then[..whole.len()], whole[..]);
            assert_eq!(then.len(), whole.len() + *more as usize);
            whole = then;
        }
        assert_eq!(whole.len() as u64, 18_800);
    }

    #[test]
    fn keys_of_one_type_and_field_share_what_comes_before_the_number() {
        let (first, second) = (index_key("Note", "status", "open", 1), index_key("Note", "status", "open", 2));
        assert_eq!(first.len(), second.len());
        assert_eq!(first[..first.len() - 8], second[..second.len() - 8]);
        assert!(first < second && row_key("Note", 2) < row_key("Note", 256));
        assert_eq!(large_key("Message", "blocks", 7), b"large/Message/blocks/\0\0\0\0\0\0\0\x07");
    }

    #[test]
    fn what_cannot_be_done_to_what_is_there_is_refused() {
        let mut contents = Contents::new();
        let key = b"k".to_vec();
        let gone = Op::Delete { tree: Tree::Rows, key: key.clone() };
        assert!(contents.apply(&gone).is_err());
        let value = Value::new(10, 1);
        let append = |more, then| Op::Append { tree: Tree::Large, key: key.clone(), more, then };
        assert!(contents.apply(&append(5, value.grown(5))).is_err());
        contents.apply(&Op::Put { tree: Tree::Large, key: key.clone(), value }).expect("a put is always done");
        assert!(contents.apply(&append(5, value.grown(6))).is_err());
        assert!(contents.apply(&append(5, Value::new(15, 2))).is_err());
        contents.apply(&append(5, value.grown(5))).expect("an append of what follows is done");
        assert_eq!(contents.get(Tree::Large, &key), Some(Value::new(15, 1)));
    }
}
