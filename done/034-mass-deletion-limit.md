# 034 — The mass-deletion guard asks only beyond 1000 deletions

Fixes #44.

## Problem

The guard held deletions beyond 50 on one side in a cycle, or beyond 10 % of the synced nodes once
there were more than 10. In a small tree the percentage makes 11 deletions enough. A bare git
repository in the synced folder reaches that in normal use: each push writes a pack of three files
and git's automatic maintenance merges the small packs, so four packs merged at once are 12
deletions. The user confirms every time, and learns to confirm without looking.

The percentage has a second defect (#44): it is computed again at each cycle against the current
number of synced nodes, so additions release held deletions without any confirmation.

## Decisions

- One absolute limit, 1000 deletions on one side in a cycle. No percentage.
- No exception for git repositories: any small folder has the same problem.
- Accepted consequence: deleting a folder of a few hundred files by mistake reaches the other side
  without a question. It is in that side's trash. A root missing, replaced or emptied is still
  stopped by the root guard, whatever the number of files.

## Implementation notes

- `guards.rs`: `MASS_DELETION_LIMIT` replaces the count, the percentage and its floor.
  `hold_deletions` no longer needs the synced tree; it takes the limit as a `DeletionLimit`, which
  production always fills with `MASS_DELETION_LIMIT`.
- The limit is a parameter because of the property
  `guards_hold_deletions_beyond_the_threshold_until_confirmed`: with trees around 1000 nodes it took
  127 s instead of a few seconds. It runs with a limit of 50 on trees of up to about 220 nodes. The
  scenarios of `tests/guards.rs` and the tests of `crates/pdrive/tests/` run with the real limit.
- `tests/guards.rs`: 1000 deletions out of 1001 go through, 1001 are held; a held deletion stays
  held while 12,000 nodes are added (#44).
- `cli_status.rs`, `sync_once.rs`, `remote_events.rs`: the held deletions are now 1001 nodes (in the
  first two mostly folders, quicker to sync than files). `cli_status.rs` looks at Proton Drive's
  trash instead of decrypting the whole remote tree at each check, which took over a minute.

No live test: nothing new is sent to Proton.
