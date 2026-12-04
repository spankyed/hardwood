//! A reply streamed into a message, as apack writes one once it is on elmdb v3: each flush of the model's output is a
//! commit that appends what arrived to the message's text, and nothing else. There are no segment rows to fold and the
//! text is never set whole, which is how the app gets around today's cost of setting it (`baseline.streamed-reply`).
//!
//! The text is read after every flush as everything that arrived, by a write and by a read. A message beside it stays
//! as it was. What a flush writes is held by a simulation (`value.append-writes-its-tail`); here it is what a caller
//! writes: the bytes that arrived.

use hardwood::Db;
use hardwood_exemplars::Place;

const FLUSHES: u64 = 240;

/// The `n`th flush: 40 to 120 bytes, about 80, as the model sends them.
fn flush(n: u64) -> Vec<u8> {
    let len = 40 + (n * 37 % 81);
    (0..len).map(|at| b"abcdefghijklmnopqrstuvwxyz ,."[((n * 13 + at) % 29) as usize]).collect()
}

// holds: use.streamed-reply
#[test]
fn a_reply_is_a_commit_for_each_flush_that_appends_what_arrived() {
    let place = Place::new("streamed-reply");
    let db = Db::open(place.path()).expect("it opens");
    db.write(|tx| {
        tx.put(b"messages", b"m-1", b"an earlier message, done")?;
        tx.append(b"messages", b"m-2", b"")
    })
    .expect("the message is made");
    let mut text = Vec::new();
    for n in 0..FLUSHES {
        let arrived = flush(n);
        let ((was, read), commit) = db
            .write(|tx| {
                let was = tx.append(b"messages", b"m-2", &arrived)?;
                Ok::<_, hardwood::Error>((was, tx.get(b"messages", b"m-2")?))
            })
            .expect("the flush commits");
        text.extend_from_slice(&arrived);
        assert!(was, "flush {n}: the message was there");
        assert_eq!(read.as_deref(), Some(&text[..]), "flush {n}: the write reads what arrived");
        let (got, at) = db.read(|snap| snap.get(b"messages", b"m-2")).expect("it is read");
        assert!(at >= commit.seq, "flush {n}: the read is of the flush or later");
        assert_eq!(got.as_deref(), Some(&text[..]), "flush {n}: a read has everything that arrived");
    }
    assert!((18 * 1024..=20 * 1024).contains(&text.len()), "the reply ends at {} bytes", text.len());
    let (earlier, _) = db.read(|snap| snap.get(b"messages", b"m-1")).expect("it is read");
    assert_eq!(earlier.as_deref(), Some(&b"an earlier message, done"[..]));
    drop(db);
    // Opened again, the reply is whole.
    let db = Db::open(place.path()).expect("it opens again");
    let (got, _) = db.read(|snap| snap.get(b"messages", b"m-2")).expect("it is read");
    assert_eq!(got, Some(text));
}
