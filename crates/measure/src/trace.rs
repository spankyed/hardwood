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
//! A trace is commits. A [`Commit`] is what a caller does to named trees, reads included, with the units it was
//! done in marked, since apack-state nests three deep and a store has to be able to undo any level. An operation
//! names a value by a seed, a place and a length, and [`Value::fill`] gives its bytes: text, of a vocabulary as
//! large and as uneven as prose has, so that a store that compresses or indexes what it is given does about what
//! it would do to prose.
//!
//! An index on a text is not here as operations. It is the engine's work, and each engine does it its own way:
//! elmdb v2 rewrites a text's entries when the text changes, and an engine on the kernel adds a few small keys for
//! what was appended. The trace says which text is indexed ([`Shape::text_indexed`]) and gives both the same way
//! of cutting a text up ([`terms`], [`trigrams`]).

use std::collections::BTreeSet;

/// A source of numbers that gives the same ones for the same seed, on every system: xoshiro256**, seeded by
/// splitmix64. The repository takes no dependency for it.
#[derive(Debug, Clone)]
pub struct Rng {
    state: [u64; 4],
}

/// One step of splitmix64: the number after `state`, and the state after it.
fn split(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut mixed = *state;
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

impl Rng {
    /// The source for `seed`.
    pub fn new(mut seed: u64) -> Rng {
        Rng { state: [split(&mut seed), split(&mut seed), split(&mut seed), split(&mut seed)] }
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

/// How many words a text draws from: 2^12, the commonest first.
const VOCABULARY_BITS: u64 = 12;
/// Letters, commonest first, of which a word's are drawn unevenly.
const LETTERS: &[u8; 26] = b"etaoinshrdlcumwfgypbvkjxqz";

/// The word of a rank, the same every time: two letters for the commonest, up to eleven for the rarest.
fn word(rank: u64, into: &mut Vec<u8>) {
    let mut state = rank.wrapping_mul(0x2545_f491_4f6c_dd1d);
    let octave = 63 - rank.max(1).leading_zeros() as u64;
    let len = 2 + octave / 2 + split(&mut state) % 3;
    for _ in 0..len {
        // The smallest of three draws: a letter's chance falls off with its place, as it does in prose.
        let draws = [split(&mut state) % 26, split(&mut state) % 26, split(&mut state) % 26];
        into.push(LETTERS[draws.into_iter().min().expect("there are three") as usize]);
    }
}

/// Bytes by the seed they are made from, where among them they begin, and how many they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Value {
    /// What the bytes are made from. Every value of one seed is a stretch of one text.
    pub seed: u64,
    /// How far into that text it begins.
    pub skip: u32,
    /// How many bytes it is.
    pub len: u32,
}

impl Value {
    /// The first `len` bytes of the text of `seed`.
    pub fn new(len: usize, seed: u64) -> Value {
        Value { seed, skip: 0, len: u32::try_from(len).expect("a value of a trace is under 4 GiB") }
    }

    /// The value's bytes: words in sentences, the same bytes for the same value.
    ///
    /// A word's rank is drawn so that a word is about half as likely as one of half its rank, as words are in
    /// prose. Measured on 19 KiB of it: 2,853 words of which 1,018 are different, 2,885 different trigrams inside
    /// words, and zstd at level 1 takes it to 8.2 KiB, 2.4 times. Everything is integers, so the bytes are the same
    /// on every system.
    pub fn fill(&self) -> Vec<u8> {
        let end = self.skip as usize + self.len as usize;
        let mut rng = Rng::new(self.seed);
        let mut bytes = Vec::with_capacity(end + 16);
        let mut in_sentence = 0;
        while bytes.len() < end {
            // An octave evenly, then a rank evenly within it: each octave is as likely as the next, and has twice
            // the words.
            let octave = rng.below(VOCABULARY_BITS);
            word((1 << octave) + rng.below(1 << octave), &mut bytes);
            in_sentence += 1;
            if in_sentence >= 6 && rng.below(8) == 0 {
                bytes.extend_from_slice(b". ");
                in_sentence = 0;
            } else {
                bytes.push(b' ');
            }
        }
        bytes.truncate(end);
        bytes.split_off(self.skip as usize)
    }

    /// The value this one is the start of, `more` bytes longer.
    pub fn grown(&self, more: usize) -> Value {
        Value { len: self.len + u32::try_from(more).expect("a value of a trace is under 4 GiB"), ..*self }
    }

    /// The last `len` bytes of this value, as a value of their own.
    pub fn tail(&self, len: u32) -> Value {
        assert!(len <= self.len);
        Value { seed: self.seed, skip: self.skip + self.len - len, len }
    }
}

/// The different terms of a text: each run of letters, once, in order of spelling.
pub fn terms(text: &[u8]) -> BTreeSet<&[u8]> {
    text.split(|byte| !byte.is_ascii_alphabetic()).filter(|term| !term.is_empty()).collect()
}

/// The different trigrams of a text: each run of three bytes inside a term, once.
pub fn trigrams(text: &[u8]) -> BTreeSet<[u8; 3]> {
    let inside = text.split(|byte| !byte.is_ascii_alphabetic()).flat_map(|term| term.windows(3));
    inside.map(|run| [run[0], run[1], run[2]]).collect()
}

/// The different trigrams of a text as elmdb v2's trigram index cuts it: each run of three bytes of the text, spaces
/// and punctuation with the rest, once. A reading of that index uses this one; the two are not the same index.
pub fn trigrams_across(text: &[u8]) -> BTreeSet<[u8; 3]> {
    text.windows(3).map(|run| [run[0], run[1], run[2]]).collect()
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
    /// How many of them are messages, each with one large text. *Census:* 7.5k rows held the large field.
    pub messages: u32,
    /// The bytes of that text across all messages. *Census:* 141 MB, which is 18.8 KiB a message. The figure is
    /// of `Message.blocks`, from before the app made a block a row of its own; it is used here as the size of
    /// what a message holds.
    pub large_bytes: u64,
    /// The times a streamed reply writes what has arrived. *Census:* about 41 in ten seconds, and a turn of a
    /// minute at that rate is 240.
    pub reply_flushes: u32,
    /// How many segments a reply written as the app writes one has before they are folded into the text.
    /// *Census:* 32.
    pub segments_before_fold: u32,
    /// Whether a message's text carries a text index and a trigram index. *Census:* it does.
    pub text_indexed: bool,
    /// The handlers of a step, each a unit inside the step's, each making one repository command, a unit inside
    /// the handler's. *Census:* apack-state nests three deep; ten handlers is the step the baseline is named for.
    pub step_handlers: u32,
    /// The bytes of an ordinary row, least and most. *Assumed*, around the one figure there is: SQLite held a
    /// note in 185 bytes.
    pub row_bytes: (u32, u32),
    /// The values an indexed field takes. *Assumed:* every row has one indexed field, a status of a few values.
    /// The census says a message has one and that indexes are kept inside every commit, and not how many others
    /// there are.
    pub index_values: u32,
    /// Of a hundred handlers, how many change a row that is there, where the rest make a new one. *Assumed.*
    pub patches_in_a_hundred: u32,
    /// Of a hundred patches, how many change the indexed field. *Assumed.*
    pub reindexed_in_a_hundred: u32,
}

impl Shape {
    /// apack's production file as `docs/elmdb.md` describes it.
    pub const APACK: Shape = Shape {
        seed: 0x6861_7264_776f_6f64,
        entities: 68_600,
        messages: 7_500,
        large_bytes: 141_000_000,
        reply_flushes: 240,
        segments_before_fold: 32,
        text_indexed: true,
        step_handlers: 10,
        row_bytes: (60, 310),
        index_values: 6,
        patches_in_a_hundred: 50,
        reindexed_in_a_hundred: 25,
    };

    /// The same proportions at a hundredth of the size, for a test or a trial.
    pub const SMALL: Shape = Shape { entities: 686, messages: 75, large_bytes: 1_410_000, ..Shape::APACK };

    /// The mean size of a message's text.
    pub fn large_mean(&self) -> u64 {
        self.large_bytes / u64::from(self.messages.max(1))
    }
}

/// The trees a caller's operations are on, by what is in them. A store gives each a name of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tree {
    /// A row for each entity, under its type and its number.
    Rows,
    /// A large field of a row, a value of its own that is appended to.
    Large,
    /// An index: a key for each row, made of the field's value and the row's key, and nothing under it.
    Index,
    /// The links between rows: a key at each end of one, naming the other.
    Edges,
    /// What an engine on the kernel keeps for a text index: a small key for each term of what was added to a
    /// text. A caller never writes here, and no [`Trace`] does: a reading that counts what the kernel would hold
    /// does, for the text a trace marks as indexed.
    Terms,
    /// The same for a trigram index: a key for each trigram a text has come to hold.
    Trigrams,
}

/// One thing a caller does to a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Read the value under a key.
    Get {
        /// The tree.
        tree: Tree,
        /// The key.
        key: Vec<u8>,
    },
    /// Read every key that begins with a prefix.
    Scan {
        /// The tree.
        tree: Tree,
        /// What the keys begin with.
        prefix: Vec<u8>,
    },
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

impl Op {
    /// Whether it only reads.
    pub fn reads(&self) -> bool {
        matches!(self, Op::Get { .. } | Op::Scan { .. })
    }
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
    /// A commit of these operations as a step makes them: in the unit of one handler, in the unit of the one
    /// command it makes.
    pub fn of_one_command(ops: Vec<Op>) -> Commit {
        let command = Part::Unit(ops.into_iter().map(Part::Op).collect());
        Commit { parts: vec![Part::Unit(vec![command])] }
    }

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
            let inner = parts.iter().map(|part| if let Part::Unit(parts) = part { deepest(parts) } else { 0 });
            1 + inner.max().unwrap_or(0)
        }
        deepest(&self.parts)
    }
}

/// The types of ordinary row, which a key begins with. A message and a segment of one are types of their own.
const TYPES: [&str; 6] = ["Note", "Thread", "Task", "Run", "Agent", "Setting"];
/// The type of a message.
pub const MESSAGE: &str = "Message";
/// The type of a segment of a message's text, as the app keeps what a reply has streamed until it is folded.
pub const SEGMENT: &str = "MessageText";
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

/// What the keys of the links of one kind at one row begin with, on the side `out` says.
pub fn edges_prefix(out: bool, kind: &str, at: u64) -> Vec<u8> {
    let side: &[u8] = if out { b"edge/out/" } else { b"edge/in/" };
    [side, kind.as_bytes(), b"/", &at.to_be_bytes()[..], b"/"].concat()
}

/// The two keys of a link of `kind` from one row to another: one at each end, naming the other.
pub fn edge_keys(kind: &str, from: u64, to: u64) -> [Vec<u8>; 2] {
    let key = |out, at: u64, other: u64| [&edges_prefix(out, kind, at)[..], &other.to_be_bytes()[..]].concat();
    [key(true, from, to), key(false, to, from)]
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

    fn statuses(&self) -> u64 {
        u64::from(self.shape.index_values.clamp(1, 8))
    }

    /// A new ordinary row and its index entry.
    fn create(&mut self) -> Vec<Op> {
        let row = Row {
            kind: self.rng.below(TYPES.len() as u64) as u8,
            number: self.number(),
            status: self.rng.below(self.statuses()) as u8,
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
        let values = self.statuses();
        if values > 1 && self.rng.below(100) < u64::from(self.shape.reindexed_in_a_hundred) {
            // Another status than the one it has.
            let status = ((u64::from(row.status) + 1 + self.rng.below(values - 1)) % values) as u8;
            self.rows[at].status = status;
            let (was, is) = (STATUSES[row.status as usize], STATUSES[status as usize]);
            let entry = |status| index_key(kind, "status", status, row.number);
            ops.push(Op::Delete { tree: Tree::Index, key: entry(was) });
            ops.push(Op::Put { tree: Tree::Index, key: entry(is), value: Value::new(0, 0) });
        }
        ops
    }

    /// A new message: its row, its index entry, and its text, of `len` bytes.
    fn message(&mut self, len: usize) -> (u64, Value, Vec<Op>) {
        let number = self.number();
        let status = STATUSES[self.rng.below(self.statuses()) as usize];
        let text = Value::new(len, self.rng.draw());
        let ops = vec![
            Op::Put { tree: Tree::Rows, key: row_key(MESSAGE, number), value: self.row_value() },
            Op::Put { tree: Tree::Index, key: index_key(MESSAGE, "status", status, number), value: Value::new(0, 0) },
            Op::Put { tree: Tree::Large, key: large_key(MESSAGE, "text", number), value: text },
        ];
        (number, text, ops)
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
                // From a twentieth of the mean to nearly twice it, evenly: the mean is the census's, the spread
                // assumed.
                let mean = self.shape.large_mean();
                let len = self.rng.between(mean / 20, 2 * mean - mean / 20) as usize;
                self.message(len).2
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

    /// How many bytes each flush of a reply brings: uneven, and coming to the mean size of a message's text.
    fn flushes(&mut self) -> Vec<u32> {
        let (total, flushes) = (self.shape.large_mean(), u64::from(self.shape.reply_flushes));
        let mut left = total;
        let each = |flush: u64, left: &mut u64, rng: &mut Rng| {
            // From half to one and a half of an even share of what is left; the last is the rest.
            let share = *left / (flushes - flush);
            let more = if flush + 1 == flushes { *left } else { rng.between(share / 2, share + share / 2) };
            *left -= more;
            more as u32
        };
        (0..flushes).map(|flush| each(flush, &mut left, &mut self.rng)).collect()
    }

    /// A reply streamed into a new message, as a caller would write it with nothing in the way: one commit that
    /// makes the message with no text, then one a flush, each appending what arrived to the text and putting the
    /// row again. Each is a step of one handler and one command.
    pub fn streamed_reply(&mut self) -> Vec<Commit> {
        let (number, mut text, made) = self.message(0);
        let (row, field) = (row_key(MESSAGE, number), large_key(MESSAGE, "text", number));
        let mut commits = vec![Commit::of_one_command(made)];
        for more in self.flushes() {
            text = text.grown(more as usize);
            commits.push(Commit::of_one_command(vec![
                Op::Append { tree: Tree::Large, key: field.clone(), more, then: text },
                Op::Put { tree: Tree::Rows, key: row.clone(), value: self.row_value() },
            ]));
        }
        commits
    }

    /// The same reply as the app writes one today, having no append to call.
    ///
    /// What arrives at a flush is made a row of its own, a segment, and linked to the message; the caller reads
    /// the message first and counts its segments after. When there are as many segments as the shape says, and
    /// when the reply ends, the text so far is put whole into the message and each segment is unlinked and
    /// destroyed, in the same commit as the flush that brought it to that. The text's indexes are kept at a fold
    /// and not between.
    pub fn streamed_reply_as_the_app_writes_it(&mut self) -> Vec<Commit> {
        let (number, mut text, made) = self.message(0);
        let (row, field) = (row_key(MESSAGE, number), large_key(MESSAGE, "text", number));
        let mut commits = vec![Commit::of_one_command(made)];
        let mut segments: Vec<u64> = Vec::new();
        let flushes = self.flushes();
        for (flush, more) in flushes.iter().enumerate() {
            text = text.grown(*more as usize);
            let segment = self.number();
            segments.push(segment);
            let [out, back] = edge_keys("has_message_text", number, segment);
            let mut ops = vec![
                Op::Get { tree: Tree::Rows, key: row.clone() },
                // The segment holds what arrived and where in the text it goes.
                Op::Put { tree: Tree::Rows, key: row_key(SEGMENT, segment), value: text.tail(*more) },
                Op::Put { tree: Tree::Edges, key: out, value: Value::new(0, 0) },
                Op::Put { tree: Tree::Edges, key: back, value: Value::new(0, 0) },
                Op::Scan { tree: Tree::Edges, prefix: edges_prefix(true, "has_message_text", number) },
            ];
            if segments.len() as u32 >= self.shape.segments_before_fold || flush + 1 == flushes.len() {
                ops.push(Op::Get { tree: Tree::Large, key: field.clone() });
                ops.push(Op::Put { tree: Tree::Large, key: field.clone(), value: text });
                ops.push(Op::Put { tree: Tree::Rows, key: row.clone(), value: self.row_value() });
                for segment in segments.drain(..) {
                    let [out, back] = edge_keys("has_message_text", number, segment);
                    ops.push(Op::Delete { tree: Tree::Edges, key: out });
                    ops.push(Op::Delete { tree: Tree::Edges, key: back });
                    ops.push(Op::Delete { tree: Tree::Rows, key: row_key(SEGMENT, segment) });
                }
            }
            commits.push(Commit::of_one_command(ops));
        }
        commits
    }
}

/// What trees hold after some commits: each key and what is under it. It is the plainest store there is, for
/// checking a trace against and for a reading to ask what was there before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    held: std::collections::BTreeMap<(Tree, Vec<u8>), Value>,
}

impl Contents {
    /// Nothing.
    pub fn new() -> Contents {
        Contents::default()
    }

    /// Do `op`, or say why it cannot be done to what is here. A read of what is not here is refused too: a trace
    /// reads what it has written.
    pub fn apply(&mut self, op: &Op) -> Result<(), String> {
        match op {
            Op::Get { tree, key } => {
                self.held.get(&(*tree, key.clone())).ok_or("a key that is not there is read")?;
            }
            Op::Scan { .. } => {}
            Op::Put { tree, key, value } => {
                self.held.insert((*tree, key.clone()), *value);
            }
            Op::Delete { tree, key } => {
                self.held.remove(&(*tree, key.clone())).ok_or("a key that is not there is deleted")?;
            }
            Op::Append { tree, key, more, then } => {
                let was = self.held.get(&(*tree, key.clone())).ok_or("a value that is not there is appended to")?;
                if (was.seed, was.skip) != (then.seed, then.skip) || was.len + more != then.len {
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

    /// How many keys of a tree begin with a prefix.
    pub fn scan(&self, tree: Tree, prefix: &[u8]) -> usize {
        self.held
            .range((tree, prefix.to_vec())..)
            .take_while(|((held, key), _)| *held == tree && key.starts_with(prefix))
            .count()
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
    fn a_value_is_a_stretch_of_its_seed_s_text_wherever_it_begins() {
        let value = Value::new(1000, 42);
        let bytes = value.fill();
        assert_eq!(bytes.len(), 1000);
        assert_eq!(bytes, value.fill());
        assert_ne!(bytes, Value::new(1000, 43).fill());
        assert!(bytes.iter().all(|byte| byte.is_ascii_lowercase() || *byte == b' ' || *byte == b'.'));
        // A longer one of the same seed begins with it, and its tail is what was added.
        let grown = value.grown(500);
        assert_eq!(grown.fill()[..1000], bytes[..]);
        assert_eq!(grown.tail(500).fill(), grown.fill()[1000..]);
        assert_eq!(grown.tail(500), Value { seed: 42, skip: 1000, len: 500 });
        assert_eq!(grown.tail(1500), grown);
        assert!(Value::new(0, 1).fill().is_empty());
    }

    /// The text has the vocabulary prose has: a third or so of its words are different, a few make up much of
    /// it, and it has thousands of different trigrams. An index on it is then worked about as hard as one on
    /// prose.
    #[test]
    fn a_text_has_the_vocabulary_of_prose() {
        let bytes = Value::new(19 * 1024, 3).fill();
        let words: Vec<&[u8]> =
            bytes.split(|byte| !byte.is_ascii_alphabetic()).filter(|word| !word.is_empty()).collect();
        let different = terms(&bytes);
        assert!((2500..4500).contains(&words.len()), "{} words", words.len());
        assert!(
            (words.len() / 5..words.len() / 2).contains(&different.len()),
            "{} of {}",
            different.len(),
            words.len()
        );
        // The commonest word alone is several in a hundred.
        let mut counts = std::collections::HashMap::new();
        for word in &words {
            *counts.entry(*word).or_insert(0_usize) += 1;
        }
        let commonest = counts.values().copied().max().expect("there are words");
        assert!(commonest * 100 > words.len() * 3, "{commonest} of {}", words.len());
        assert!((1500..9000).contains(&trigrams(&bytes).len()), "{} trigrams", trigrams(&bytes).len());
    }

    #[test]
    fn terms_and_trigrams_are_each_given_once_and_never_across_a_gap() {
        let text = b"the cat. the cart";
        assert_eq!(terms(text).into_iter().collect::<Vec<_>>(), [&b"cart"[..], b"cat", b"the"]);
        assert_eq!(trigrams(text).into_iter().collect::<Vec<_>>(), [*b"art", *b"car", *b"cat", *b"the"]);
        assert!(terms(b" . ").is_empty() && trigrams(b"ab cd").is_empty());
        // Across the gaps, as elmdb cuts a text: every run of three, a space as good as a letter.
        let across: Vec<[u8; 3]> = trigrams_across(b"ab cd").into_iter().collect();
        assert_eq!(across, [*b" cd", *b"ab ", *b"b c"]);
        assert!(trigrams_across(text).len() > trigrams(text).len());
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
            (trace.load(), trace.step(), trace.streamed_reply(), trace.streamed_reply_as_the_app_writes_it())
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
            let off = bytes.abs_diff(shape.large_bytes);
            assert!(off * within < shape.large_bytes, "{bytes} bytes against {}", shape.large_bytes);
            // Every row is in the index once.
            assert_eq!(contents.of(Tree::Index), (shape.entities as usize, 0));
            assert!(load.iter().all(|commit| commit.depth() == 1 && commit.ops().len() <= 3000));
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
        assert_eq!(contents.of(Tree::Index).0, contents.of(Tree::Rows).0);
    }

    #[test]
    fn a_streamed_reply_grows_one_text_to_the_mean_a_flush_at_a_time() {
        let shape = Shape::APACK;
        let reply = Trace::new(shape).streamed_reply();
        assert_eq!(reply.len(), 1 + shape.reply_flushes as usize);
        assert!(reply.iter().all(|commit| commit.depth() == 3));
        let mut contents = Contents::new();
        replayed(&reply, &mut contents);
        assert_eq!(contents.of(Tree::Large), (1, shape.large_mean()));
        assert_eq!((contents.of(Tree::Rows).0, contents.of(Tree::Edges).0), (1, 0));
        let mut whole = Vec::new();
        for commit in &reply[1..] {
            let [Op::Append { more, then, .. }, Op::Put { tree: Tree::Rows, .. }] = commit.ops()[..] else {
                panic!("a flush appends and puts the row: {commit:?}")
            };
            assert!((20..=200).contains(more), "{more}");
            // What is added is the end of what is then there, after what was there before.
            let then_bytes = then.fill();
            assert_eq!(then_bytes[..whole.len()], whole[..]);
            assert_eq!(then.tail(*more).fill(), then_bytes[whole.len()..]);
            whole = then_bytes;
        }
        assert_eq!(whole.len() as u64, 18_800);
    }

    #[test]
    fn the_reply_as_the_app_writes_it_leaves_the_same_message_by_way_of_segments_and_folds() {
        let shape = Shape::APACK;
        let plain = Trace::new(shape).streamed_reply();
        let as_written = Trace::new(shape).streamed_reply_as_the_app_writes_it();
        assert_eq!(as_written.len(), plain.len());
        assert!(as_written.iter().all(|commit| commit.depth() == 3));

        // Whatever it reads, deletes or counts is there; and the segments it counts are never more than a fold's.
        let mut contents = Contents::new();
        let mut folds = 0;
        let message = 1;
        for commit in &as_written {
            for op in commit.ops() {
                contents.apply(op).unwrap_or_else(|problem| panic!("{problem}: {op:?}"));
                if let Op::Scan { tree, prefix } = op {
                    assert!((1..=shape.segments_before_fold as usize).contains(&contents.scan(*tree, prefix)));
                }
                folds += usize::from(matches!(op, Op::Put { tree: Tree::Large, value, .. } if value.len > 0));
            }
        }
        // 240 flushes at 32 a fold: seven folds of 32 and one of the 16 left when the reply ends.
        assert_eq!(folds, 8);

        // It ends as the plain reply ends: the same text, one row, no segment and no link left.
        let mut plainly = Contents::new();
        replayed(&plain, &mut plainly);
        let text = large_key(MESSAGE, "text", message);
        assert_eq!(contents.get(Tree::Large, &text), plainly.get(Tree::Large, &text));
        assert_eq!(contents.get(Tree::Large, &text).map(|text| text.len), Some(18_800));
        assert_eq!((contents.of(Tree::Rows).0, contents.of(Tree::Edges).0), (1, 0));
        // And a segment held exactly what its flush brought.
        let segment = as_written[1].ops().into_iter().find_map(|op| match op {
            Op::Put { tree: Tree::Rows, key, value } if key.starts_with(b"row/MessageText/") => Some(*value),
            _ => None,
        });
        let Some(Op::Append { more, then, .. }) = plain[1].ops().first().copied() else { panic!("a flush appends") };
        assert_eq!(segment, Some(then.tail(*more)));
    }

    #[test]
    fn keys_of_one_type_and_field_share_what_comes_before_the_number() {
        let (first, second) = (index_key("Note", "status", "open", 1), index_key("Note", "status", "open", 2));
        assert_eq!(first.len(), second.len());
        assert_eq!(first[..first.len() - 8], second[..second.len() - 8]);
        assert!(first < second && row_key("Note", 2) < row_key("Note", 256));
        assert_eq!(large_key("Message", "text", 7), b"large/Message/text/\0\0\0\0\0\0\0\x07");
        // A link is a key at each end, and the keys at one end begin alike.
        let [out, back] = edge_keys("has", 1, 2);
        assert!(out.starts_with(&edges_prefix(true, "has", 1)) && back.starts_with(&edges_prefix(false, "has", 2)));
        assert!(edge_keys("has", 1, 3)[0].starts_with(&edges_prefix(true, "has", 1)));
        assert_ne!(out, back);
    }

    #[test]
    fn what_cannot_be_done_to_what_is_there_is_refused() {
        let mut contents = Contents::new();
        let key = b"k".to_vec();
        assert!(contents.apply(&Op::Delete { tree: Tree::Rows, key: key.clone() }).is_err());
        assert!(contents.apply(&Op::Get { tree: Tree::Rows, key: key.clone() }).is_err());
        let value = Value::new(10, 1);
        let append = |more, then| Op::Append { tree: Tree::Large, key: key.clone(), more, then };
        assert!(contents.apply(&append(5, value.grown(5))).is_err());
        contents.apply(&Op::Put { tree: Tree::Large, key: key.clone(), value }).expect("a put is always done");
        contents.apply(&Op::Get { tree: Tree::Large, key: key.clone() }).expect("what is there is read");
        assert!(contents.apply(&append(5, value.grown(6))).is_err());
        assert!(contents.apply(&append(5, Value::new(15, 2))).is_err());
        contents.apply(&append(5, value.grown(5))).expect("an append of what follows is done");
        assert_eq!(contents.get(Tree::Large, &key), Some(Value::new(15, 1)));
        assert_eq!((contents.scan(Tree::Large, b"k"), contents.scan(Tree::Large, b"j")), (1, 0));
    }
}
