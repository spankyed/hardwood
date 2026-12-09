//! A write that spills again and again, with one of its spills refused by the system after it read back what an
//! earlier one wrote: what that spill freed before it was refused stays free, what it could no longer free is the
//! commit's, and every page of the file is one thing once.

use std::collections::BTreeSet;

use hardwood_checks::walk::{Said, accounted, chain_pages, pages_under, walk};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::{Asked, Call, Sim};

const WHICH: [u8; 16] = *b"spilled, refused";
const PAGE: u64 = 4096;

/// Every page before the end is the newest commit's, free, or waiting, as the kernel says, and one of them alone.
fn every_page_once(db: &Db<Sim>) -> Result<(), String> {
    let file = db.store().file().bytes();
    let root = db.root(At::Newest).map_err(|why| format!("{why:?}"))?.map(|root| (root.child, root.height));
    let newest = walk(file, root)?;
    let space = db.space_of(At::Newest).map_err(|why| format!("{why:?}"))?;
    let space = space.map(|spill| chain_pages(file, spill, PAGE)).transpose()?.unwrap_or_default();
    let mut said = Said { end: db.store().end(), free: db.space().free_and_out(), waiting: BTreeSet::new(), space };
    for (_, (first, pages)) in db.space().queued() {
        said.waiting.extend(first..first + pages);
    }
    for (_, child, level) in db.dropped().collect::<Vec<_>>() {
        said.waiting.extend(pages_under(file, &child, level)?);
    }
    accounted(&newest, &[], &said)
}

#[test]
fn a_spill_refused_after_a_read_back_leaves_every_page_one_thing_once() {
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("it is made");
    db.begin().expect("no write is open");
    db.put(b"t", b"before", &[1; 100]).expect("it is put");
    db.commit().expect("it is committed");
    db.set_bound(2);
    db.begin().expect("no write is open");
    for round in 0..12_u8 {
        // Past the first rounds, a spill reads back what an earlier one wrote; the next write of one is refused.
        if round == 6 {
            db.store_mut().file_mut().refuse_next(Call::Write);
        }
        for n in 0..20_u32 {
            // A spill is for memory: a refused one fails no put, and the next operation tries again.
            db.put(b"t", &n.to_be_bytes(), &[round; 1000]).expect("it is put");
        }
    }
    let log = db.store().file().log();
    assert!(log.iter().any(|(asked, did)| matches!(asked, Asked::Write { .. }) && did.is_err()), "a spill was refused");
    db.commit().expect("it is committed");
    every_page_once(&db).unwrap_or_else(|what| panic!("{what}"));
    for n in 0..20_u32 {
        assert_eq!(db.get(At::Newest, b"t", &n.to_be_bytes()), Ok(Some(vec![11; 1000])));
    }
}
