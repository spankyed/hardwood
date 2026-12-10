//! The pages a commit says the space in, read from the file's bytes with none of the kernel's own reading.

use hardwood_format::hash::Blake3;
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;
use hardwood_format::space::{self, Before};

/// The chain `spill` names, newest first, each page with the commit that wrote it: the newest held to the hash
/// the commit has for it, each before it to the checksum and the stamp the page after it names, and the chain to
/// as many pages as the commit says.
pub fn pages(file: &[u8], spill: Spill, page_size: u64) -> Vec<(u64, Seq)> {
    let (mut at, mut named): (u64, Option<Before>) = (spill.page.get(), None);
    let mut pages = Vec::new();
    loop {
        let start = (at * page_size) as usize;
        let bytes = &file[start..start + page_size as usize];
        let read = space::read(bytes).unwrap_or_else(|why| panic!("the chain's page {at}: {why:?}"));
        match named {
            None => {
                assert!(Blake3::of(bytes) == spill.hash, "the chain's newest page {at} is not what its commit says")
            }
            Some(before) => assert_eq!(
                (u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")), read.stamp),
                (before.checksum, before.stamp),
                "the chain's page {at} is not what names it"
            ),
        }
        pages.push((at, read.stamp));
        // Read no further than the commit says: a chain that names a page it has already passed goes on for ever.
        assert!(pages.len() as u64 * page_size <= spill.len, "the chain is longer than its commit says");
        match read.before {
            Some(before) => (at, named) = (before.page.get(), Some(before)),
            None => break,
        }
    }
    assert_eq!(pages.len() as u64 * page_size, spill.len, "the chain is as long as its commit says");
    pages
}
