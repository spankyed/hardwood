# os.lock-release.windows

On Windows, a `LockFileEx` lock is released once its process is killed, within a time read here.

**Reading: the lock was free within 714.7 µs of the kill, the longest of 20.**

| | |
| --- | --- |
| What was timed | From `TerminateProcess` returning to the first `LockFileEx` by another process that succeeded. The other process waits for the killed one first and then asks once a millisecond, so a reading under a millisecond means the lock was free by the time the wait returned, all 20 times |
| Probe | `a_lockfileex_lock_is_released_when_its_process_is_killed`, in `crates/probes/tests/locks.rs` |
| Command | `cargo xtask check` |
| Commit | `347af9f` |
| Machine | A GitHub Actions hosted runner, image `windows-2025-vs2026` version `20261123.321.1` |
| System | Microsoft Windows Server 2025, 10.0.26100 |
| Read | 2026-12-01, [run 46573448601](https://github.com/spankyed/hardwood/actions/runs/46573448601) |

This is what one shared runner did on one day. It shows the release is prompt and not held up by anything slow; it
is not a bound Windows promises. Every run of the probe prints its own reading, as a line that starts
`reading os.lock-release.windows`.
