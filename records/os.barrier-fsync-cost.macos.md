# os.barrier-fsync-cost.macos

`F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS.

**Reading: writing inside space already there, at the median of 200, `fsync` took 31.8 µs, `F_BARRIERFSYNC` took 560.0 µs and `F_FULLFSYNC` took 4.13 ms.**

| | |
| --- | --- |
| What was timed | The sync call alone, after a 4096-byte write. Each kind is timed in 5 runs of its own of 40 rounds, the kinds taking the runs in turn and in a different order each time, and the first 4 rounds of every run are not kept, since they carry what the run before left in the drive's cache. The write goes inside a file that was written to its full size and synced with `F_FULLFSYNC` before anything was timed; the rows marked as extending the file write at its end instead, so each sync also carries a change of its size |
| `fsync` | 31.8 µs at the median, 53.9 µs for nine in ten, 1.30 ms at most |
| `F_BARRIERFSYNC` | 560.0 µs at the median, 1.40 ms for nine in ten, 6.03 ms at most |
| `F_FULLFSYNC` | 4.13 ms at the median, 5.72 ms for nine in ten, 16.65 ms at most |
| `fsync`, extending the file | 41.8 µs at the median, 120.9 µs for nine in ten, 745.5 µs at most |
| `F_BARRIERFSYNC`, extending the file | 743.8 µs at the median, 1.03 ms for nine in ten, 2.92 ms at most |
| `F_FULLFSYNC`, extending the file | 4.05 ms at the median, 5.09 ms for nine in ten, 15.05 ms at most |
| Program | `hardwood-measure`, in `crates/measure` |
| Command | `cargo run --release -p hardwood-measure -- sync-cost --record --loaded` |
| Commit | `ab7cebf` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Volume | /dev/disk3s5 (apfs) |
| Load | 33.18, 24.70, 24.92 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

This is what the three calls cost on one machine and one drive. It says nothing of what each guarantees: `fsync` on macOS does not ask the drive to flush, `F_BARRIERFSYNC` asks for ordering and not for durability, and only `F_FULLFSYNC` asks for the write to be on the medium.
