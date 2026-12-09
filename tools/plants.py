"""Throwaway: plant each refusal of chain.rs out by hand, one at a time, and run followed.rs against it."""
import subprocess, sys

FILE = "crates/kernel/src/tree/chain.rs"
PLANTS = [
    ("apply: free out not free", "self.free.remove(&extent).then_some(()).ok_or(Malformed::Reserved)?;", "let _ = self.free.remove(&extent);", True),
    ("apply: free in free already", "self.free.insert(extent).then_some(()).ok_or(Malformed::Reserved)?;", "let _ = self.free.insert(extent);", True),
    ("apply: waiting out not waiting", "self.waiting.remove(&entry).then_some(()).ok_or(Malformed::Reserved)?;", "let _ = self.waiting.remove(&entry);", True),
    ("apply: waiting in waiting already", "self.waiting.insert(entry).then_some(()).ok_or(Malformed::Reserved)?;", "let _ = self.waiting.insert(entry);", True),
    ("apply: dropped out not dropped", "if before - self.dropped.len() != out.len() {", "if false {", True),
    ("apply: dropped in dropped already", "if had.contains(&which(&dropped)) {", "if false {", True),
    ("done: waiting past the end", "if self.waiting.iter().any(|&(_, (first, pages))| first + pages > self.end) {", "if false {", True),
    ("read_chain: fewer pages than said", "if chain.len() as u64 != count {", "if false {", True),
    ("read_chain: the count running out alone (the later count holds)", "if read.len() as u64 >= count {", "if false {", False),
    ("chain_page: newest not named by its hash", "Err(hash) => Blake3::of(&bytes) == hash,", "Err(_) => true,", True),
]

def test():
    run = subprocess.run(["cargo", "test", "-p", "hardwood-kernel", "--test", "followed", "--", "--test-threads=1"],
                         capture_output=True, text=True)
    failed = [line for line in run.stdout.splitlines() if line.endswith("FAILED")]
    if run.returncode and not failed:
        print(run.stderr[-6000:])
    return run.returncode, failed

original = open(FILE).read()
code, failed = test()
print(f"unplanted: exit {code} {failed}")
if code:
    sys.exit("the tests do not pass unplanted")
ok = True
both = original.replace(PLANTS[7][1], PLANTS[7][2]).replace(PLANTS[8][1], PLANTS[8][2])
for name, old, new, caught in PLANTS + [("read_chain: both counts", None, None, True)]:
    planted = both if old is None else original.replace(old, new)
    assert planted != original and (old is None or original.count(old) == 1), name
    open(FILE, "w").write(planted)
    code, failed = test()
    open(FILE, "w").write(original)
    print(f"{'caught' if code else 'passed'} ({'as expected' if bool(code) == caught else 'NOT AS EXPECTED'}): {name}: {failed}")
    ok &= bool(code) == caught
sys.exit(0 if ok else 1)
