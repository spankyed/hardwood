//! What elmdb v2 asks of LMDB, asked of the door: a [`Plan`] run through `hardwood` as [`ElmdbV2::run`] runs it on
//! LMDB, so that a speed claim is read of the same calls on both.
//!
//! Each of elmdb's databases is a tree of the door under the database's name. A child transaction is a nested unit
//! ([`hardwood::Tx::unit`]), committed into its parent when the unit ends. Values are packed and unpacked as on LMDB,
//! so the compressing is timed on both. Two things differ, and each costs the door more, not less: a get copies the
//! value out, where LMDB's points into its map, and a key LMDB orders as a native integer the door orders as bytes,
//! which changes no call.
//!
//! [`ElmdbV2::run`]: crate::elmdb_v2::ElmdbV2::run

use std::io;
use std::ops::Bound;

use hardwood::{Commit, Db, Tx};

use crate::elmdb_v2::{Act, Plan, name, packed, unpacked};

/// Why a plan stopped: what the door refused, or what zstd did.
struct Stopped(io::Error);

impl From<hardwood::Error> for Stopped {
    fn from(error: hardwood::Error) -> Stopped {
        Stopped(refused(&error))
    }
}

impl From<io::Error> for Stopped {
    fn from(error: io::Error) -> Stopped {
        Stopped(error)
    }
}

/// What the door refused, as the error every reading takes.
#[must_use]
pub fn refused(error: &hardwood::Error) -> io::Error {
    io::Error::other(format!("the door refused: {error}"))
}

/// Every key that begins with `prefix`.
fn beginning(prefix: &[u8]) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
    let mut after = prefix.to_vec();
    while let Some(last) = after.pop() {
        if last < u8::MAX {
            after.push(last + 1);
            return (Bound::Included(prefix.to_vec()), Bound::Excluded(after));
        }
    }
    (Bound::Included(prefix.to_vec()), Bound::Unbounded)
}

/// Run `acts` from `*at` in `tx` until the unit they are in ends, or they do.
fn acts(tx: &mut Tx<'_>, acts: &[Act], at: &mut usize) -> Result<(), Stopped> {
    while let Some(act) = acts.get(*at) {
        *at += 1;
        match act {
            Act::Child => tx.unit(|tx| self::acts(tx, acts, at))?,
            Act::CommitChild => return Ok(()),
            Act::Get(db, key) => {
                tx.get(name(*db).to_bytes(), key)?;
            }
            Act::Unpack(db, key) => {
                if let Some(held) = tx.get(name(*db).to_bytes(), key)? {
                    unpacked(&held)?;
                }
            }
            Act::Put(db, key, value) => {
                tx.put(name(*db).to_bytes(), key, value)?;
            }
            Act::PutIfAbsent(db, key, value) => {
                if tx.get(name(*db).to_bytes(), key)?.is_none() {
                    tx.put(name(*db).to_bytes(), key, value)?;
                }
            }
            Act::Pack { db, key, head, body, from, framed } => {
                tx.put(name(*db).to_bytes(), key, &packed(head, body, *from, *framed)?)?;
            }
            Act::Delete(db, key) => {
                tx.delete(name(*db).to_bytes(), key)?;
            }
            Act::Walk(db, prefix) => {
                tx.scan(name(*db).to_bytes(), &beginning(prefix), false, usize::MAX)?;
            }
        }
    }
    Ok(())
}

/// Run `plan` on `db` as one write, and say its commit.
///
/// # Errors
///
/// What the door refused, and what zstd did.
pub fn run(db: &Db, plan: &Plan) -> io::Result<Commit> {
    let mut at = 0;
    let ran = db.write(|tx| acts(tx, &plan.acts, &mut at));
    ran.map(|((), commit)| commit).map_err(|Stopped(error)| error)
}

#[cfg(test)]
mod tests {
    use super::beginning;
    use std::ops::Bound;

    #[test]
    fn a_prefix_is_every_key_that_begins_with_it() {
        assert_eq!(beginning(b"ab"), (Bound::Included(b"ab".to_vec()), Bound::Excluded(b"ac".to_vec())));
        assert_eq!(beginning(b"a\xff"), (Bound::Included(b"a\xff".to_vec()), Bound::Excluded(b"b".to_vec())));
        assert_eq!(beginning(b"\xff\xff"), (Bound::Included(b"\xff\xff".to_vec()), Bound::Unbounded));
    }
}
