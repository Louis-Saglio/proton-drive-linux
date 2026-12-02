# RESEARCH.md — State of play and choice of technical path

Written during the night of 27 to 28 November 2026 (phase 0). This document is the summary; the
detail, with line-by-line references to the source code read, is in `docs/research/`:

| Note | Subject |
| --- | --- |
| [01](docs/research/01-official-sdk-interface.md) | Official TypeScript SDK: public interface, requirements, wiring by the official CLI |
| [02](docs/research/02-protocol-nodes-and-keys.md) | Protocol: volumes, shares, nodes, key hierarchy, names, xattr, metadata writes |
| [03](docs/research/03-protocol-upload-download.md) | Protocol: upload, download, revisions, blocks, verification token, manifest |
| [04](docs/research/04-authentication-and-account.md) | SRP authentication, 2FA, two-password mode, account keys, session, session resumption |
| [05](docs/research/05-csharp-sdk-and-ffi.md) | C# SDK, C exports (NativeAOT), bindings, `dotnet-crypto` |
| [06](docs/research/06-crypto-rust.md) | Rust crypto libraries (`proton-crypto-rs`, rPGP, Sequoia, third-party ports) |
| [07](docs/research/07-windows-sync-engine.md) | Sync engine of the official Windows client (ideas only, GPL-3.0) |
| [08](docs/research/08-go-proton-api-and-rclone.md) | `go-proton-api` (including its fake server), Proton-API-Bridge, rclone; rules of the real server |
| [09](docs/research/09-linux-landscape.md) | Linux landscape (official, community), terms of service, Dropbox reference behavior, waybar, SNI, Nautilus |
| [10](docs/research/10-events.md) | Drive events protocol and recommended consumption algorithm |
| [12](docs/research/12-community-client-narrrl.md) | Community client `narrrl/proton-drive-linux` and its registry of ~300 real bugs |

Note 11 (in-depth audit of the third-party Rust port `proton-sdk`/`proton-drive-rs`) was not
finished: the subagent was cut off when the model quota ran out. The useful facts about this port
are taken up here from notes 06, 09 and 12 and from my own reading. Notes 07 and 12 were written
from GPL-3.0 code: they describe ideas, they contain no code to reuse.

## 1. Local sources

Shallow read-only clones in `refs/` (ignored by git), made on 2026-11-27:

| Repository | Commit | Date | License |
| --- | --- | --- | --- |
| [ProtonDriveApps/sdk](https://github.com/ProtonDriveApps/sdk) | `39933bb1` | 2026-11-19 | MIT |
| [ProtonDriveApps/windows-drive](https://github.com/ProtonDriveApps/windows-drive) | `123f65d8` | 2026-10-29 | GPL-3.0 |
| [ProtonDriveApps/dotnet-crypto](https://github.com/ProtonDriveApps/dotnet-crypto) | `fc2c1088` | 2026-10-22 | MIT |
| [ProtonMail/proton-crypto-rs](https://github.com/ProtonMail/proton-crypto-rs) | `3f28b875` | 2026-11-11 | MIT |
| [ProtonMail/clients](https://github.com/ProtonMail/clients) | `2ecb794d` | 2026-06-24 | GPL-3.0 / AGPL-3.0 |
| [ProtonMail/WebClients](https://github.com/ProtonMail/WebClients) | `2fe725ce` | 2026-11-27 | GPL-3.0 |
| [ProtonMail/go-proton-api](https://github.com/ProtonMail/go-proton-api) | `79fbe062` | 2026-11-02 | MIT |
| [ProtonMail/go-srp](https://github.com/ProtonMail/go-srp) | `d3236887` | 2025-01-21 | MIT |
| [ProtonMail/gopenpgp](https://github.com/ProtonMail/gopenpgp) | `dcc4859a` | 2026-09-30 | MIT |
| [henrybear327/Proton-API-Bridge](https://github.com/henrybear327/Proton-API-Bridge) (+ rclone forks) | `4ab06a05` | 2025-01-27 | MIT |
| [narrrl/proton-sdk-rs](https://github.com/narrrl/proton-sdk-rs) | `0e8db2d8` | 2026-11-25 | MIT |
| [narrrl/proton-drive-linux](https://github.com/narrrl/proton-drive-linux) | `9b541899` | 2026-11-27 | MIT |
| [narrrl/proton-rs](https://github.com/narrrl/proton-rs) | `414093f7` | 2026-11-22 | MIT |
| [tirbofish/proton-sdk-rs2](https://github.com/tirbofish/proton-sdk-rs2) | `1b996857` | 2026-11-02 | MIT |
| [osirison/proton-drive-sync-engine](https://github.com/osirison/proton-drive-sync-engine) | `7f2c51e9` | 2026-11-18 | Apache-2.0 |

## 2. What exists as of 2026-11-28

### 2.1 On Proton's side

- **No official Linux client**, neither a public beta nor an announced closed beta. The roadmap of
  2026-10-15 ([blog](https://proton.me/blog/2026-autumn-winter-roadmaps)) targets "a beta of the
  official Linux application", first as a daemon without an interface, with no date; the interface
  is pushed back to 2027 (Reddit, Drive engineering director, [2026-08-26](https://www.reddit.com/r/ProtonDrive/comments/1vyy38c/)).
  The [download page](https://proton.me/drive/download) only offers the CLI. (note 09 §1)
- **The official sync engine is readable** in `windows-drive`
  (`sync/cs/src/Proton.Drive.Sdk.Sync.*`, .NET 10, GPL-3.0); Proton says the Linux client will
  reuse this engine. It is neither exported by the SDK nor usable from Rust. (notes 07, 09)
- **Official SDK** ([ProtonDriveApps/sdk](https://github.com/ProtonDriveApps/sdk), MIT):
  TypeScript (`@protontech/drive-sdk` 0.24.0, npm, 2026-11-19) and C# (`cs/v0.33.1`, 2026-11-18),
  Kotlin/Swift bindings in incubation. **No Rust SDK.** Status: "not yet ready for
  third-party production use"; non-commercial personal projects are allowed under conditions.
  The SDK does no login and no session: the host provides HTTP, account, unlocked keys.
  Module "Sync — coming soon", with no code. (notes 01, 05)
- **Official CLI** `proton-drive` 0.9.0 (2026-10-05, TypeScript + Bun): no sync,
  no mount, login through the browser. Driving it from a daemon is slow and fragile
  (cache never refreshed, no concurrency; observed in production by osirison). (notes 01, 09)
- **Rules for third-party clients** (SDK README, and rclone forum thread 53609 where Proton
  engineers clarified the rules between March and September 2026): honest `x-pm-appversion` of the
  form `external-drive-{name}@{semver}-{channel}` (name in lowercase and underscores, **no hyphen**:
  a hyphen gives 400 code 2064); host `drive-api.proton.me` only; sync by
  events, polling at most every 30 s, no frequent recursive walks; exponential
  backoff; no Proton mark; the mention "third-party application, not supported by Proton"
  before any entry of credentials. (notes 01 §10, 08 §4, 09 §2)
- **Terms of service modified on 2026-11-05** ([proton.me/legal/terms](https://proton.me/legal/terms), §2.10):
  automated access is allowed as long as the traffic remains indistinguishable from normal human use.
  Known incidents: **temporary** login blocks (code 2028, lifted after ~24 h without
  attempts), CAPTCHA (9001) when the application identifier changes; no report of a
  closed account. (note 09 §6)

### 2.2 The cryptographic format

- Hierarchy: user key (unlocked by the "key passphrase" = last 31
  characters of `bcrypt($2y$, cost 10, salt)`) → address key (token encrypted by the user key
  and signed) → share key → root node key → key of each node. Each key is
  locked by a random passphrase, encrypted for the parent's key and signed by the address key.
  Names are encrypted for the parent's key; uniqueness within a folder relies on
  `Hash = HMAC-SHA256(parent's hash key, UTF-8 name)` in hexadecimal, **without Unicode normalization
  or case folding**. (note 02)
- **"Crypto 1.5" in production since June 2026** ([blog of 2026-06-04](https://proton.me/blog/drive-cryptography-update)):
  new files use a PKESK v6 and SEIPDv2 blocks (AES-256-GCM). All revisions of a file
  must keep the format of the first one, otherwise they are rejected. rclone produced for a month
  files unreadable by the web application by getting this wrong.
  (notes 03, 06 §3, 09 §2.1)
- **"Crypto v2" announced** (SDK README: "end of 2026 / early 2027"; Proton: "will slip to
  2027"): deep change to the encryption of metadata; any client limited to the old model
  will stop interoperating. Traces already exist in the generated types (`/drive/v3/…`,
  `*CryptoV2*`, error 2032) but no SDK calls them. **No public specification.**
  (notes 02 §13, 08, 09)
- Upload: draft → verification code → per 4 MiB block: encryption, encrypted detached signature,
  SHA-256 of the ciphertext, **verification token** (XOR of the server code with the first 32
  bytes of the encrypted block, after a check decryption) → storage URL → multipart `POST` →
  revision validation with `ManifestSignature` (armored detached signature, by the address
  key, of the concatenated SHA-256s of the blocks) and encrypted `XAttr` (size, mtime, block sizes,
  SHA-1 of the plaintext). Without a verification token, storage refuses the block (rclone sends none
  and only works through a temporary exemption). (notes 03, 08)
- Comparison without downloading: `RevisionID` of the active revision (identity), then SHA-1 of the
  plaintext and size taken from the decrypted xattr. **A node's mtime is not a revision identity**
  (the server rewrites it on move and on validation). (notes 03 §11, 12 §4.2)

### 2.3 Events

`GET drive/volumes/{vol}/events/latest` then `GET drive/v2/volumes/{vol}/events/{id}`: an event
carries only a `LinkID`, an optional parent, `IsTrashed`, `IsShared` and a type (0 Delete, 1 Create,
2 Update, 3 UpdateMetadata). There is no metadata: the node must be re-read by ID. Moving to the
trash = type 3 with `IsTrashed`. A moved or trashed subtree produces only one event, for its root.
Duplicates, replays and out-of-order delivery were observed. `Refresh=true`: cursor lost, full
re-check. Retention is "about one month", not guaranteed. The stream covers the whole volume.
(note 10)

### 2.4 Rust libraries

| Library | Status | Verdict |
| --- | --- | --- |
| `proton-rpgp` + `proton-srp` (Proton, MIT) | OpenPGP with the Proton profile on rPGP; SRP client **and server**. This is the crypto foundation of the official C# SDK (`dotnet-crypto` wraps exactly these two crates). The only Rust path that produces the current AEAD format. Published on Proton's cargo registry (`rust-registry.proton.me`, public, no authentication) and on the GitHub mirror. "Not intended or vetted for general usage outside Proton": no support, unstable API (11 minor versions in 10 months). | **Held** |
| `proton-crypto` / `proton-crypto-account` (Proton, MIT) | Generic layer with two engines (Go by default, Rust optional); the Go engine does not expose AEAD. Useful as a **test** dependency to build fake accounts. | Tests only |
| `proton-crypto*` crates **on crates.io** | Republished by a third party (`tirbofish`), modified manifests, version numbers unrelated to the official ones. | **Rejected** (supply chain) |
| `muon` (Proton) | Official HTTP/session client of Mail, downloadable from the Proton registry, **no license** in the package. | Rejected (legal); good reading |
| `ProtonMail/clients` (login, session, keys in Rust) | AGPL/GPL, not published, coupled to the monorepo. | Rejected (license) |
| `pgp` (rPGP) directly | MIT/Apache; would force us to rewrite the Proton profile. | Rejected (via `proton-rpgp`) |
| `sequoia-openpgp` | LGPL, Nettle by default, no Proton conventions. | Rejected |
| `proton-sdk` + `proton-drive-rs` (narrrl, MIT) | Complete pure-Rust port of the SDK (SRP, TOTP, keys, nodes, AEAD upload/download, events), 0.12.6 (2026-11-22), ~31,700 lines including a 10,400-line `client.rs`; 50 versions in 5 months; single maintainer; tracks upstream (`UPSTREAM_SYNC.md`). Does not use Proton's crypto crates (rPGP directly, home-grown variable-time SRP on `num-bigint`). | Reference for reading, not a foundation (§3) |
| `proton-drive-sdk` (tirbofish) | Agent-driven port, very little used. | Rejected |

(notes 06, 09 §4, 12; `cargo info` metadata of 2026-11-27)

Verified last night: `proton-rpgp` 0.10/0.11 and `proton-srp` 0.9 compile here (cargo 1.98.1),
both from the Proton registry and from the GitHub mirror at commit `3f28b875`.

### 2.5 Community clients for Linux

More than 70 repositories under the GitHub topic `proton-drive` (2026-11-27), almost all recent and
with a single author (full table: note 09 §4). The most relevant:

- **`narrrl/proton-drive-linux`** (Rust, MIT, v3.10.0, AUR `proton-drive-for-linux`): the most
  complete. But "My files" exists locally only as an on-demand **FUSE mount**; an ordinary folder
  synced in both directions is possible only for a **subfolder** of My files (`sync attach`, a
  13-day-old feature); FUSE and GTK are hard dependencies; no `filestatus`, no aggregated state for
  a bar, no Dropbox-style exclusion; remote deletion → permanent local deletion. Its **registry of
  302 bugs** (`docs/BUGS.md`) is the most valuable source of this research: data losses through
  "absence taken for a deletion", false conflicts caused by mtime, stale plans, bypassed guards,
  API behaviors (note 12 §4).
- **`osirison/proton-drive-sync-engine`** (Rust, Apache-2.0): drives the official CLI; three
  sources of truth + SQLite; documents real pitfalls of the event stream (note 10 §8).
- **`steph-ben/nucleon-sync`** (Bun + official JS SDK), **`NSky/protondrive-client`** (C# SDK):
  young, embedded runtime.
- **rclone `protondrive`**: experimental, no designated maintainer, format and corruption incidents
  in 2026; to be ruled out as a foundation. (notes 08, 09 §5)

No project combines: ordinary folder `~/ProtonDrive` ↔ root of My files, CLI modeled on `dropbox`,
waybar module, native Rust with no embedded runtime or FUSE.

### 2.6 Reference behavior (Dropbox)

`dropbox status` ("Up to date", "Syncing N files…"), `dropbox filestatus` ("path: up to
date | syncing | unsyncable | selective sync"), `dropbox exclude add|remove|list` (folders
only: the excluded folder leaves the disk and stays in the cloud), copies "`name (Louis's
conflicted copy YYYY-MM-DD).ext`", recoverable deletions in "Deleted files". Engineering articles:
["Rewriting the heart of our sync engine"](https://dropbox.tech/infrastructure/rewriting-the-heart-of-our-sync-engine)
(2020-03-09: stable identifiers, a deterministic control thread, Rust) and
["Testing sync at Dropbox"](https://dropbox.tech/infrastructure/-testing-our-new-sync-engine)
(2020-04-20: three trees remote / local / synced, random tests with a seed, CanopyCheck,
Trinity). (note 09 §7)

## 3. Options compared for talking to Proton Drive

| Criterion | (a) Native Rust protocol on `proton-rpgp`/`proton-srp`, ported from the official SDK | (b) Depend on `proton-sdk`/`proton-drive-rs` (narrrl) | (c) C# SDK as a native library (NativeAOT + C exports) | (d) TypeScript SDK in an auxiliary Bun/Node process | (e) Drive the official CLI |
| --- | --- | --- | --- | --- | --- |
| Crypto conformance | Proton's own: same crates as the C# SDK | Third-party reimplementation of the OpenPGP profile, home-grown SRP | Proton's own | Proton's own | Proton's own |
| Who sees the secrets | Our code + Proton crates | A single third-party author | .NET runtime (copies in managed memory) | JS runtime | The CLI |
| Login, session, 2FA | To be written (the SDK does not provide them either) | Provided | To be written (host side) | To be written (incubating account module) | Browser, through the CLI |
| Events, fine control of transfers | Complete | Complete | Complete but behind protobuf | Complete | Nonexistent / stale cache |
| Build chain | cargo only | cargo only | cargo + .NET 10 AOT + non-public recipe, no linux-x64 binary | cargo + Bun/Node (~80 MB) | cargo + Proton binary |
| Tracking the API / Crypto v2 | To be ported by ourselves, isolated in one crate | Depends on a third party's availability | Rebuild and adapt the binding for each version | Update the npm package | Free |
| Offline testability | Total (fake HTTP server) | Good (overridable base URL) | Weak (FFI) | Medium | Weak |
| Compliance with Louis's principles (Rust, simplicity, no runtime) | Yes | Yes | No | No | No |
| Time to the first synced file | The longest (~8 protocol tickets) | The shortest | Long and risky | Medium | Short, but a dead end |

## 4. Decision

**Option (a): a native Rust implementation of the Drive protocol, isolated in a `pdrive-proton`
crate, on the official `proton-rpgp` and `proton-srp` crates, faithfully porting the official SDK
(MIT, TypeScript and C#) with notes 02, 03, 04 and 10 as the specification.**

Reasons, in order of weight:

1. **Never corrupt data and stay readable by the official clients.** The crypto is done by the very
   code that Proton ships in its C# SDK; the current AEAD format is reachable only through this path
   in Rust. The rclone incidents and narrrl's bug registry show that the risk comes mostly from
   format discrepancies and protocol edge cases: we want to control and test them ourselves.
2. **Maintainability as the API evolves.** Crypto v2 will arrive in 2027 and will break every client
   that is not updated. In options (b) to (e), the date of our update depends on a third party or
   on a heavy build chain. In (a), the change is confined to one crate whose interface to the
   engine (the `Remote` port) does not move, and the official SDK serves as a living reference to
   port.
3. **Louis's principles**: Rust, no embedded runtime, no Electron, a single build tool.
4. **Security**: the key passphrase and the unlocked keys pass only through our code and Proton's
   crates.

What the decision costs, and how we limit it:

- **More work** before the first real synchronization. The split into tickets (see `todo/`)
  delivers one layer per ticket, each tested against a fake server and, when it is safe, on Louis's
  real account (imported session), in a test folder.
- **Risk of format discrepancy.** Countermeasures: crypto entirely delegated to `proton-rpgp` (no
  OpenPGP primitive written by hand); official test vectors (`proton-rpgp/test-data`,
  `dotnet-crypto/tests/data`, `proton-srp/tests`); a fake server stricter than the real one where
  there is doubt; a real round trip in the test folder; final check by Louis from the web
  application (`docs/first-run.md`).
- The third-party port `proton-sdk-rs` remains a **reference for reading** (MIT) for undocumented
  details (server time to date the keys, pagination parameters, 202 responses), with the source
  credited in the code when an idea comes from it.

Rejected: (b) because it would entrust keys and content to an unaudited third-party
reimplementation with a single maintainer, written very quickly, without Proton's crypto crates;
(c) because of the build chain (.NET AOT without a public recipe, three runtimes in one process,
`unsafe` FFI); (d) because of the embedded runtime; (e) because of the stale cache and the absence
of events.

**Wait for the official client?** No date, launch limited to the daemon, probably in .NET, with no
status CLI or bar module announced. The project keeps its own value (sync engine and its tests,
integration into Louis's desktop) and its `Remote` port would make it possible to plug in an
official component later. Signals to watch: announcement of a Linux beta, Crypto v2 migration notes
in the SDK README, the `Proton.Drive.Sdk.Sync.Linux` project.

## 5. Dependency on Proton's crates: terms

- Source: **official GitHub mirror** `https://github.com/ProtonMail/proton-crypto-rs`, pinned by
  `rev` (`3f28b875…`, versions `proton-rpgp` 0.10.0 and `proton-srp` 0.9.0). Proton's cargo
  registry is ahead (0.11.1 of 2026-11-25) but it has to be declared in `.cargo/config.toml`, a
  file that tonight's environment refuses to write (a "sensitive" file). Switching to the registry
  is a two-line change, to be made by Louis if he wishes (see `ARCHITECTURE.md` § 2).
- **Never** the crates of the same name on crates.io.
- `Cargo.lock` is versioned, `--locked` in the gate; each version bump is a re-read diff.

## 6. Lessons drawn from existing clients (to apply from the design stage)

From narrrl's bug registry (note 12 §4), the Windows engine (note 07 §10) and osirison (note 10 §8):

1. **An absence is not a deletion.** An incomplete scan or listing (`read_dir` error, undecryptable
   node, missing page, timeout) must produce no deletion: three states per path, present / proven
   absent / unknown; "unknown" freezes its subtree.
2. **A remote deletion is proven by a re-read by ID**, never by an absence in a listing of
   children; it goes to the local trash (XDG), never `unlink`.
3. **Mass guards**: local root absent, empty or replaced (mount point); a large share of the items
   deleted at once → stop and explicit decision, with a non-destructive way out.
4. **Revision identity is the remote revision ID and the content (SHA-1), never the mtime.**
5. **The database records exactly what was transferred**, never a later re-read.
6. **The plan is stale at the moment of acting**: re-check the expected state just before each side
   effect, on both sides (`CurrentRevisionID` and `OriginalHash` on the server side; inode, size,
   mtime on the disk side).
7. **Exclusions and configuration changes never produce a deletion.**
8. **No atomic replacement on the server side**; an editor save (temporary file + `rename`) must
   become a new revision of the existing node.
9. **The listing is not consistent right after a write**; the events from our own writes must be
   absorbed by state comparison.
10. **Remote names**: reject `/`, NUL, `.`, `..` and names that are too long before any disk
    access.
11. **Only upload a stable file**; detect a "torn" read.
12. **Every destructive action writes an audit line with its cause.**
13. **`synchronous=FULL`** for the SQLite commits that accept a change.
14. **Refresh tokens are single-use**: a single process refreshes, and persists the new pair
    immediately.

## 7. What we cannot know without a real account

Acceptance of our `x-pm-appversion` (CAPTCHA possible), the exact HTTP statuses of many errors,
server-side cryptographic checks, rate thresholds, event retention, a possible binding of a session
to the application identifier that created it (the session imported tonight comes from rclone:
refreshing it under our identifier is a risk, see `ARCHITECTURE.md` § 14). The live tests
are designed to remove these doubts one by one, read-only first.

## 8. Observed development environment

cargo/rustc 1.98.1 (stable), clippy, rustfmt; Go 1.27 (mise), Bun, Node, Deno, .NET
(`/usr/sbin/dotnet`), gcc, clang, SQLite 3.54, libdbus 1.16, libsecret 0.21, fuse3; gnome-keyring
running. Missing: shellcheck, cargo-deny, cargo-audit, waybar.
