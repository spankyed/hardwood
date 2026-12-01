//! A record reaches the disk as the file its claim is found by.

use std::fs;
use std::path::Path;

use hardwood_measure::conditions::Conditions;
use hardwood_measure::record::Record;

#[test]
fn a_record_is_written_as_the_file_named_for_its_claim() {
    let conditions = Conditions::read(Path::new(env!("CARGO_MANIFEST_DIR")));
    let record = Record::new(
        "os.example.macos",
        "On macOS, a thing costs what is read here.",
        "the thing took 1.00 ms at the median of 200.",
        "One thing, from before it to after it",
        "cargo run --release -p hardwood-measure -- example --record",
        &conditions,
        "What one machine did on one day.",
    );
    let repository = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a-record-is-written");
    let _ = fs::remove_dir_all(&repository);
    let path = record.write(&repository).expect("the record is written");
    assert_eq!(path, repository.join("records").join("os.example.macos.md"));
    assert_eq!(fs::read_to_string(path).expect("it is read back"), record.markdown());
}
