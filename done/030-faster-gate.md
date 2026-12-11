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

So the gate's length depends on where `TMPDIR` points, which the gate does not control. On many
distributions `/tmp` is already a tmpfs, and a gate run from a plain terminal is fast; an
environment that sets `TMPDIR` to a folder on disk (as agent sandboxes commonly do) makes the
same gate take several minutes.

## Decisions

- The gate keeps every step, every test and every counter. Nothing is weakened, skipped or
  sampled to gain time.
- No production code changes for speed: `synchronous=FULL` and the flushes stay as they are.
- `conformity.sh` keeps its logic and its output; only the way it computes the indentation
  changes.
- Running the test binaries in parallel (for example with `cargo-nextest`) is out of scope.
- **The whole test step runs on a tmpfs.** It is a file system of the Linux kernel, not a
  simulation: the same VFS and system calls (`renameat2` with `RENAME_NOREPLACE` and
  `RENAME_EXCHANGE`, `statx`, inotify, hard links), so pdrive's code runs unchanged. What differs
  is specific to each file system and is not what the gate tests: a flush costs nothing (no test
  can check durability without cutting the power anyway), and inode numbers are allocated
  differently. Behaviour on a disk file system is left to the live tests, run by hand outside the
  gate.

## What to do

1. `conformity.sh`: compute `indent` from `trimmed` in the loop without a subshell, and remove
   `indentation_of` if nothing else uses it.
2. `gate.sh`: run the test steps with `TMPDIR` pointing to a fresh folder on a tmpfs. Pick the
   tmpfs portably (`$XDG_RUNTIME_DIR`, then `/dev/shm`), check that it is a tmpfs, and remove
   the folder when the gate ends, even when it fails. If no tmpfs is available, run on the
   default `TMPDIR` and print that the step runs on disk. The gate must behave the same in CI.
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

## Implementation notes

- `conformity.sh`: the indentation is computed inline from `trimmed`
  (`indent=$((${#line} - ${#trimmed}))`); `indentation_of` is gone (it had no other caller).
  Output and exit code are identical to the previous script on the repository (all three counters
  at 0) and on a throwaway probe tree holding a `Result<…, String>`, uncovered `.unwrap()` and
  `.expect(` (including after a covered statement, after a `#[cfg(test)] use …;` and in a
  tab-indented function), `pub fn` and multi-line `pub(crate) fn` taking a `bool`, a
  `#[cfg(test)]` module, a statement under `#[expect(clippy::unwrap_used, …)]` and a function under
  a multi-line `#[expect(clippy::expect_used, …)]`, and a comment holding both patterns.
- `gate.sh`: the two test steps run with `TMPDIR` set to a `mktemp` folder on the first usable
  tmpfs among `$XDG_RUNTIME_DIR` and `/dev/shm`: a tmpfs (`stat --file-system`) with at least
  1 GiB and 200,000 inodes free, not mounted `noexec` (`findmnt`). Review found that the file
  system type alone is not enough: Docker's default `/dev/shm` (64 MiB, `noexec`) made
  `scan_large` run out of space and `cli_status` unable to run the script it writes. The folder is
  removed by an `EXIT` trap, which also runs when a step fails or the gate is interrupted, after
  giving back the permissions a failing test may have taken away (`cli_status`, `daemon` and `cli`
  have tests that set folders to 0o000 or 0o500). Without a usable tmpfs the steps run on the
  default `TMPDIR` and the step title says so. The other steps keep the caller's `TMPDIR`: they
  write nothing that a flush slows down. A `SIGKILL` of the gate still leaves its folder behind
  (no trap runs); it goes at the next logout or reboot.
- The tests' peak use of the tmpfs, measured during a full gate: about 200 MB and up to 50,000
  files (`scan_large`); `$XDG_RUNTIME_DIR` is 10% of the RAM by default with logind.
- `docs/DEVELOPER_GUIDE.md` § Building and testing says where the tests run and why.

Results (one machine, 16 threads, warm build, gate run with `TMPDIR` on btrfs as before):

| Step | Before | After |
|---|---|---|
| Formatting | 0.8 s | 0.7 s |
| `conformity.sh` | 30.0 s (35 s alone) | 1.3 s |
| Clippy | 23.1 s (first run after a build) | 0.2 s (warm) |
| Build | 0.2 s | 0.2 s |
| Tests | 225.5 s | 92.6 s |
| Omarchy plugin in Quickshell | 8.8 s | 8.6 s |
| **Whole gate** | **288 s** | **104 s** |

Clippy's 23 s before is a first run after a build, not a cost of the old gate: like for like, the
whole gate went from about 265 s to 104 s.

The same 56 test binaries pass with the same counts per binary before and after (789 passed,
14 ignored in total, the Omarchy step included). A throwaway failing test made the gate fail
(exit 101) and left no folder behind; the fallback without a tmpfs was checked by running the
selection with a disk folder as the only candidate. The selection was also checked in a mount
namespace: a 64 MiB `/dev/shm`, a `noexec` one and one with 1,000 inodes are refused, a 4 GiB one
is taken.
