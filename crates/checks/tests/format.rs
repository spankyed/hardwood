//! What the format's readers say at the edges of what they read: each case here is one a mutant of the format
//! got past every other check with, and so a place where the code and the description could part unseen.

use hardwood_format::branch::Branch;
use hardwood_format::catalog::{self, Layout};
use hardwood_format::leaf::Leaf;
use hardwood_format::page::Kind;
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};

/// A page of `len` bytes with a header of `kind` and no entries, and nothing else said: no prefix, no summary.
fn empty(kind: u8, len: usize) -> Vec<u8> {
    let mut page = vec![0; len];
    page[0] = kind;
    page[8..16].copy_from_slice(&Seq::new(1, 1).to_bytes());
    page
}

/// A leaf of no cells is its header and the length of its prefix, eighteen bytes: one of exactly that many
/// opens, with its slots ending where the page does, and one a byte shorter does not.
#[test]
fn a_leaf_that_is_its_header_and_nothing_more_opens_and_is_empty() {
    let page = empty(1, 18);
    let leaf = Leaf::open(&page).expect("a leaf of no cells, as short as one can be");
    assert!(leaf.is_empty() && leaf.prefix().is_empty() && leaf.cells().next().is_none());
    assert_eq!(Leaf::open(&empty(1, 17)).err(), Some(Malformed::OutOfPage));
}

/// A branch's header goes on to the length of its prefix, its summary's width and a byte kept zero: twenty bytes.
#[test]
fn a_branch_that_is_its_header_and_nothing_more_opens_and_is_empty() {
    let page = empty(2, 20);
    let branch = Branch::open(&page).expect("a branch of no entries, as short as one can be");
    assert!(branch.is_empty() && branch.entries().next().is_none());
    assert_eq!(branch.header().kind, Kind::Branch);
    assert_eq!(Branch::open(&empty(2, 19)).err(), Some(Malformed::OutOfPage));
    // And one with an entry is not empty.
    let mut one = empty(2, 20);
    one[2] = 1;
    assert!(Branch::open(&one).is_err(), "an entry whose slot lies past the page");
}

/// A root is never the file's first page: an entry that says it is is not written, as it is not read.
#[test]
fn a_catalog_entry_whose_root_is_page_zero_is_not_written() {
    let root = Some((PageNumber::new(0).expect("a page number"), 1, Seq::new(1, 1)));
    let entry = catalog::Entry {
        root,
        swapped: Seq::NONE,
        height: 1,
        reach: PageNumber::new(1).expect("a page number"),
        count: 1,
        hash: [1; 16],
        created: Seq::new(1, 1),
        layout: Layout::default(),
        summary: &[],
    };
    assert_eq!(entry.write(&mut [0; 72]), Err(Malformed::Reserved));
    let at_one =
        catalog::Entry { root: root.map(|(_, sum, seq)| (PageNumber::new(1).expect("one"), sum, seq)), ..entry };
    assert_eq!(at_one.write(&mut [0; 72]), Ok(72));
}

/// Every way bytes can be wrong says what it is, so that an error a caller sees can be read.
#[test]
fn every_malformation_says_what_it_is() {
    let every = [
        Malformed::TooShort { needs: 16, has: 3 },
        Malformed::NotADataFile,
        Malformed::UnknownVersion(9),
        Malformed::PageSize(1000),
        Malformed::Checksum { carried: 1, computed: 2 },
        Malformed::PageKind(7),
        Malformed::Reserved,
        Malformed::NotA(Kind::Leaf),
        Malformed::OutOfPage,
        Malformed::OverLimit,
    ];
    let said: Vec<String> = every.iter().map(ToString::to_string).collect();
    for (malformed, said) in every.iter().zip(&said) {
        assert!(said.len() > 8, "{malformed:?} says {said:?}");
    }
    assert!(said[0].contains('3') && said[0].contains("16"), "{}", said[0]);
    assert!(said[4].contains("00000001") && said[4].contains("00000002"), "{}", said[4]);
}
