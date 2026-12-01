# os.barrier-fsync-cost.macos

`F_BARRIERFSYNC` is read against `F_FULLFSYNC` and `fsync` on APFS.

**Reading: writing inside space already there, at the median of 200, `fsync` took 34.3 µs, `F_BARRIERFSYNC` took 449.7 µs and `F_FULLFSYNC` took 3.03 ms.**

| | |
| --- | --- |
| What was timed | The sync call alone, after a 4096-byte write. Each kind is timed in 5 runs of its own of 40 rounds, the kinds taking the runs in turn and in a different order each time, and the first 4 rounds of every run are not kept, since they carry what the run before left in the drive's cache. The write goes inside a file that was written to its full size and synced with `F_FULLFSYNC` before anything was timed; the rows marked as extending the file write at its end instead, so each sync also carries a change of its size |
| `fsync` | 34.3 µs at the median, 71.1 µs for nine in ten, 479.9 µs at most |
| `F_BARRIERFSYNC` | 449.7 µs at the median, 583.0 µs for nine in ten, 860.5 µs at most |
| `F_FULLFSYNC` | 3.03 ms at the median, 4.24 ms for nine in ten, 18.00 ms at most |
| `fsync`, extending the file | 52.7 µs at the median, 108.4 µs for nine in ten, 718.8 µs at most |
| `F_BARRIERFSYNC`, extending the file | 506.9 µs at the median, 823.5 µs for nine in ten, 1.16 ms at most |
| `F_FULLFSYNC`, extending the file | 3.83 ms at the median, 4.83 ms for nine in ten, 7.88 ms at most |
| Program | `hardwood-measure`, in `crates/measure` |
| Command | `cargo run --release -p hardwood-measure -- all --record --loaded` |
| Commit | `d35e491` |
| Machine | Apple M1 Pro, MacBookPro18,1 |
| System | macOS 26.3.1 (25D771280a) |
| Volume | /dev/disk3s5 (apfs) |
| Load | 15.22, 17.96, 36.13 over the last 1, 5 and 15 minutes, on 10 cores |
| Read | 2026-12-01 |

This is what the three calls cost on one machine and one drive. It says nothing of what each guarantees: `fsync` on macOS does not ask the drive to flush, `F_BARRIERFSYNC` asks for ordering and not for durability, and only `F_FULLFSYNC` asks for the write to be on the medium.
