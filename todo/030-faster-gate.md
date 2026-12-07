# 030 — A faster gate

## Problem

`./gate.sh` runs before every commit and is the only automated judge of a change, so its length
is paid on every ticket and every review round. On a warm build it takes about 4 to 5 minutes,
and two steps account for almost all of it:

- **The tests: 242 s**, summed over the 55 test binaries (`cargo test` runs them one after
  the other). `tests/sync_crash.rs` alone takes 124 s, and inside it two tests take 98 s
  (`random_perturbations_converge_from_a_crash_at_every_boundary`) and 60 s
  (`each_scenario_converges_from_a_crash_at_every_boundary`) when run alone.
- **`conformity.sh`: 32 s.** The script reads every production line in a bash loop, and
  `indent=$(indentation_of "$line")` forks a subshell for each of the ~55,000 lines.

Clippy and the build are below a second when warm; formatting and the Quickshell step are a few
seconds.

Measurements (one machine, 16 threads, `TMPDIR` on btrfs, warm build):

| Change | Before | After |
|---|---|---|
| Whole `cargo test --workspace` with `TMPDIR` on a tmpfs (`/dev/shm`) | 242 s (sum of binaries) | 92 s wall clock, same 787 passed / 14 ignored per binary |
| `random_perturbations_converge_from_a_crash_at_every_boundary` alone, `TMPDIR` on a tmpfs | 98 s | 3 s |
| `conformity.sh` with the indentation computed inline (`trimmed` first, then `indent=$((${#line} - ${#trimmed}))`) | 32 s | 1.2 s, identical output on the repository and on a probe file holding each kind of violation |

The tests are slow because of the file system, not because of what they compute: they open
SQLite databases in temporary folders, and the state database runs with `synchronous=FULL`, so
every transaction is flushed to disk. This was not profiled; it is the likely cause given that
a tmpfs, where a flush costs nothing, removes almost all of the time.

## Decisions

- The gate keeps every step, every test and every counter. Nothing is weakened, skipped or
  sampled to gain time.
- No production code changes for speed: `synchronous=FULL` and the flushes stay as they are.
- `conformity.sh` keeps its logic and its output; only the way it computes the indentation
  changes.
- Running the test binaries in parallel (for example with `cargo-nextest`) is out of scope.

## Open question (to settle with the owner before implementing)

- **Where the tests run.** On a tmpfs, the gate no longer exercises a disk file system:
  `tests/local_fs.rs`, `scan.rs` and the end-to-end tests would see tmpfs, not ext4 or btrfs.
  Options: (a) the whole test step on a tmpfs, with disk behaviour left to the live tests, which
  use the real synced folder; (b) a tmpfs for every test binary except the ones that exist to
  check the local file system (`local_fs`, `scan`, `scan_large`); (c) a tmpfs only for
  `sync_crash`.

## What to do

1. `conformity.sh`: compute `indent` from `trimmed` in the loop without a subshell, and remove
   `indentation_of` if nothing else uses it.
2. `gate.sh`: run the test steps with `TMPDIR` pointing to a fresh folder on a tmpfs, scoped as
   the open question decides. Pick the tmpfs portably (`$XDG_RUNTIME_DIR`, then `/dev/shm`), check
   that it is a tmpfs, remove the folder when the gate ends, even when it fails, and if no tmpfs
   is available, run on the default `TMPDIR` and print that the step runs on disk. The gate must
   behave the same in CI.
3. `docs/DEVELOPER_GUIDE.md` § Building and testing: say where the gate's tests run and why, in
   the same commit.

## Tests

- `conformity.sh` gives exactly the same output as before on the repository, and still counts a
  `Result<…, String>`, an uncovered `.unwrap()` and `.expect(`, a `pub fn` taking a `bool`, and
  still skips `#[cfg(test)]` items and code covered by `#[expect(clippy::unwrap_used …)]`, checked
  on a throwaway probe tree. The probe is not committed.
- `./gate.sh` is green, with the same number of tests passed and ignored per binary as before.
  Report the wall-clock time of the whole gate and of each step, before and after.
- `./gate.sh` still fails when a test fails, and the tmpfs folder is removed in that case too
  (checked once with a throwaway failing test, not committed).

No live test: nothing here talks to Proton.
