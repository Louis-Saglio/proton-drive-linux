# 025 — Bringing all the code into conformity with the `rust-developer` skill

Depends on: 024

Added on 2026-12-01 by Hermes. Louis had asked for it on 28 Nov: "the conformity pass with
`rust-developer` will be done once the last ticket is finished".

## Why

Tickets 001-021 were written without the prompt naming the `rust-developer` skill: half of the
sessions did not load it, and the code departs from its most important rules even though the gate
stayed green. Count of 2026-12-01 (rough grep, to be redone properly): 28
`Result<_, String>` outside tests, ~300 `unwrap()`/`expect(` (including inline tests, to be sorted).
Louis reads the code that the agents write for him: conformity with the skill is part of
"done".

## Work

1. **Invoke the `rust-developer` skill (Skill tool) before anything else**, then re-read `CLAUDE.md`
   (project conventions).
2. **Review, read-only**, per crate (`engine`, `proton`, `fake-proton`, `pdrive`): one
   subagent (Task) per crate, each invoking the skill first, with this format per deviation: ID,
   severity, `[bug]` if it is a correctness defect, file:line, skill rule cited,
   problem, fix, risk of the fix. Plus a section "Conflicts with project conventions"
   (a decision documented in `ARCHITECTURE.md`/`CLAUDE.md` takes precedence over a flaw in the
   skill: report it, do not fix it) and a "Verified and conforming" list.
3. **Triage** (you): fix the bugs and the low- or medium-risk deviations, giving priority to the
   hard rules of the skill — one dedicated error per fallible function, defined just above
   it, never shared; no `Result<_, String>`; no `unwrap`/`expect`/`panic!`/indexing
   in production except under `#[expect(…, reason = "…")]` that demonstrates infallibility;
   wrapper types for domain concepts; `enum` rather than `bool` or strings in public
   signatures; pure functions, I/O at the boundaries; dependencies justified in `Cargo.toml`.
   Deviations set aside: only with their reason, in the notes (product decision, documented
   conflict, risk disproportionate to the reliability of the sync).
4. **Fix** crate by crate, `./gate.sh` green after each crate. No test weakened, deleted
   or ignored to make it pass; an observable behavior that changes is a bug of the refactoring.
5. **Mechanical guard in `gate.sh`**: a short script (in the repository) that counts, in the
   production code (`crates/*/src`, excluding `#[cfg(test)]` and excluding `fake-proton` if the
   skill allows it for test code), the `Result<…, String>`, the `.unwrap()`/`.expect(` without
   `#[expect` above them, and the `pub fn` that take a `bool`; the gate fails if a counter
   exceeds its value after this ticket (ideally 0). It must stay simple and readable.
6. `ARCHITECTURE.md` updated if a type or a module changes shape.

## Acceptance criteria

- Review report recorded in the notes (counters before/after, deviations fixed, deviations left
  and why).
- Guard counters at the target value, verified by the gate.
- Behavior unchanged: the whole test suite green, with no assertion modified other than
  the renamed error types.
- `./gate.sh` green.

## Files concerned

All of `crates/`, `gate.sh`, `ARCHITECTURE.md`, `CLAUDE.md` (if a convention changes).

## Implementation notes

### Course of work

- `rust-developer` skill invoked, then read-only review by five subagents (each having
  loaded the skill first): `engine`, `proton`, `fake-proton`, and `pdrive` in two halves
  (application: CLI, daemon, IPC, login; sync: `sync/`, `local/`, `state.rs`, `remote/`).
  About 130 deviations found, including some thirty correctness defects.
- Triage, then fixes crate by crate by successive subagents, each with a closed list
  (to do / to leave and why) and the instruction not to touch any assertion other than
  the renaming of an error type. Each pass ended with fmt, clippy and the whole suite
  green. Order followed: `fake-proton`, then `engine` (in a worktree, in parallel), `proton`,
  `pdrive` sync, `pdrive` application.
- Guard `conformity.sh` (pure bash, a single line-by-line pass, relying on the form that
  `cargo fmt` produces), run by `gate.sh` right after formatting. It skips items under
  `#[cfg(test)]`. Verified by injecting a faulty function and a faulty test module: the three
  counters catch it, the test module is ignored.

### Counters (production code, `crates/*/src`, `fake-proton` included)

| Counter | Before | After (gate limit) |
|---|---|---|
| `Result<…, String>` | 37 | 0 |
| `.unwrap()`/`.expect(` without `#[expect]` | 0 (clippy already refused them) | 0 |
| `pub fn` that takes a `bool` | 4 | 0 |

Outside the counters: about 60 error types shared by several functions were split (one
per function, just above it, typed sources instead of `to_string()`). Examples:
`KeyFactoryError(String)` of `fake-proton` (28 functions), `StartError`, `DownloadError`,
`UploadRevisionError`, `SandboxRefusal`, `InvalidId` (one per identifier type),
`SecretServiceError`, `ExchangeError`, `OpenStateError`, `Fetch`, `NotExcludable`. Errors
moved just above their function. Booleans and strings turned into enums (`Reach`, `Mount`,
`Watching`, `PauseState`, `FileState`, `NotifyState`, `UnitAction`, `ListingFormat`,
`UploadedContent`, `Compression`, `ExcludeCommand`, named API codes). Wrapper types
(`DelaySeconds` everywhere in `remote_decision`, `RemoteIndex`, `AddressId`, `NameDefect`).
`#[expect(clippy::expect_used, reason = …)]` demonstrated for infallible serializations and
date bounds, in place of silent fallbacks.

### Decided exceptions (ARCHITECTURE § 16)

The only exceptions allowed to "one error per function": the errors of the ports (`RemoteDrive`,
`LocalFs`, `SessionStore`) returned by their adapters; the transport errors
(`api::SendError`, `session::RequestError`, `RunError` of the CLI); the orchestrator's
accumulator (`Halt`, `Effecting`); `Result<_, Reply>` of the fake server's route helpers; the
functions that only wrap a system call (`Errno`), and the `Read`/`Write` methods.

### Correctness defects fixed (each proved by a test that fails without the fix)

- **Engine**: a new inode under the synced name, with the same size and the same mtime
  (`cp -p`, `rsync -t`), passed as unchanged, and a remote revision could overwrite content
  that had never been uploaded: it is now judged on its SHA-1. Conflicted copies from a machine
  whose name contains `)` were not recognized. Inode shared by a folder or a single-link file
  accepted. Invented identifier (`SyncedId(0)`) in the cycle error. The scan redoes its walk
  if the engine refuses a shared inode (hard link created during the walk) instead of failing.
- **`pdrive`, sync**: `exclude add` could send the excluded folder to Proton's trash
  when the XDG trash reported an error after having received it (re-examined by `removal()`, and
  a run first completes or abandons an exclusion left as `removing_local`). Network cut
  during a write: `Offline` without a `retry` entry, instead of `Error` with a backoff
  up to 1 h (the intent is closed and the links marked to be re-read, no duplicate). An invalid ID
  in a re-read is no longer read as an absence. `retry` entries of a vanished subject erased.
- **`pdrive`, application**: the daemon classified the test folder's error by string
  comparison (a duplicate folder gave `Offline`); a refreshed but unsaved session
  was silently lost by the one-shot commands; a `stop` during `keep_until_saved`
  was lost; socketless fallback missed with a relative `XDG_RUNTIME_DIR`; invalid JSON in the
  fallback of `json_line`; unbounded timezone offsets (overflow); order of `init` (marker before
  the root's identity, no test: no way to make one fail without the other); expired
  session rendered the same way everywhere.
- **`pdrive-proton`**: a response larger than the limit was classified as "no response"
  (shown as offline): `SendError::ResponseTooLarge`, refused, never retried. Server error text
  filtered (control and bidi) before display. Copies of the access token and of the SRP proofs
  erased (`Zeroizing`). Causes kept instead of swallowed (`KeptReason`, `UnknownCommit`,
  `BlockCheck`, `ReadBackError`).
- **`fake-proton`**: the blocks of a revision that became obsolete during a download
  were served as 404 (the real server serves them); a returned block counted twice in the
  encrypted size; the test commands without a login account or without a Drive did nothing
  silently (they now return an error); a request with an unreadable body was not logged.

### Gaps left, and why

- **Defects whose fix touches the schema, the engine, or a product decision**: filed in
  `todo/027-defects-found-by-review-025.md`, with their reproduction. The most serious:
  **inherited restore lost after an interrupted run** (a move on one side, a deletion on the
  other, then a failed transfer: the children not yet restored go to the trash instead of being
  restored), **reproduced in both directions**. Nothing is destroyed (XDG or Proton trash), but
  "a move beats a deletion" is violated. Also: absence proven despite an unreadable folder
  elsewhere (reproduced), parking executed while the trash it prepares is held, durability of the
  renames in `replace`/`publish`, watch lost on EACCES, inactive signing keys, definition of the
  draft, storage 401, `login` refused while the daemon is querying the keyring.
- **Returned booleans** (`is_signed_out`, `has_unsaved_session`, `server_proof_matches`,
  `has_pending`, `is_conflict_copy_name`): predicates named as questions, and changing them would
  modify test assertions, which the ticket forbids.
- **Public integer or boolean fields of the fake server** (`FakeLink.state`, event types…): they
  mirror the API format, and assertions compare them.
- **Public fields of the engine identifiers** (`LinkId(pub Arc<str>)`…) and `ConflictTime::new`
  with six integers: a mechanical rework of the whole workspace for a small gain.
- **Strings in the port errors and in `Halt`/`SyncError`**: documented exception.
- **`Box<dyn Error>` in the session store errors**: the port is in `pdrive-proton`, the keyring
  adapter in `pdrive`; an associated type would make the client generic everywhere.
- **`UnknownReason(String)`**: stored in the database; the enum would require a schema change.
- **Wiping the in-memory session document** (secrets in a `serde_json::Map`): filed in 027 with
  the other hardening items, so as not to touch the rewrite of `live-session.json` in this
  rework.

### Tests and behavior

- No test removed or ignored (0 `#[test]`/`#[ignore]` removed, no `#[ignore]` added), 24 tests
  added. Assertions touched only to follow a type: renamed or nested errors
  (`DownloadError::Seen(DownloadSeenError::…)`), `plus(DelaySeconds(3))`, `NotifyState`,
  `open_top`, `NameDefect`, and eight `assert_eq!(x, DraftCleanup::Deleted)` /
  `CommitReadBack::NotCommitted` that became `assert!(matches!(…))` (their typed reasons contain
  non-comparable errors; the variants checked are unit variants, so the check is just as strict).
- CLI outputs unchanged byte for byte, except for the intended fixes: the reasons for the test
  folder and the root no longer start with `Error: ` in the daemon state; an expired session reads
  `Signed out…` in `mkdir`, `mv`, `get`, `put`, `rm`; the too-large response; the new unsaved
  session warning; a warning if revoking the replaced session fails at `login`. The IPC and
  `status --json` JSON is identical, verified by a test.
- Documentation: ARCHITECTURE (§ 3, 4, 6, 9, 10, 11, 15, 16), CLAUDE.md (gate, exceptions),
  developer guide (gate, conformity), user guide (`Offline`, session warning), CHANGELOG.

### Live tests

None. This rework changes nothing about what pdrive sends to Proton, and the whole suite runs
against the fake server. The next live test will confirm the session, upload and download after
the rework.

### Limits

- `conformity.sh` is a line-by-line scan, not an analyzer: it assumes the code is formatted by
  `cargo fmt` (the gate formats first). A public function that takes a `bool` under a type alias,
  or a `Result<_, String>` under an alias, would escape it.
- The engine agent's temporary worktree (`.claude/worktrees/`, branch
  `worktree-agent-ade63780994775e38`) could not be removed (command refused): it is ignored by
  git (`.gitignore`) and can be deleted with `git worktree remove --force
  .claude/worktrees/agent-ade63780994775e38 && git branch -D worktree-agent-ade63780994775e38`.
