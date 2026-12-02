# 09 — State of play: Proton Drive on Linux (official, SDK, CLI, community), Dropbox references and desktop integrations

- **Subject**: where Proton stands on Linux, how good the official SDK and CLI are, which community clients exist, what the risks are for a third-party client, what reference behavior (Dropbox) to follow and which desktop integrations to target.
- **Date**: 2026-11-27 (research closed during the night of 27 to 28 November 2026; all pages were re-read on that date unless stated otherwise).
- **Conventions**: **[F]** sourced fact (URL + publication or last-activity date); **[R]** rumor or forum testimony (unverified); **[S]** supposition or inference on my part. An inference is never a fact, even when it rests on facts.
- **Method limits**: Reddit refuses automated requests; the r/ProtonDrive threads were read through the third-party archive Arctic Shift (`https://arctic-shift.photon-reddit.com/api/...`), full text, and the URLs cited are the Reddit ones. Web pages were read with a tool that summarizes: the long quotations are exact fragments joined end to end; the clauses of the terms of service were also re-read in the raw HTML. The GitHub counters (stars, commits) are those displayed on 2026-11-27. No call to the Proton API, no account.

## 0. The essentials

1. **There is still no official Proton Drive client for Linux, no public beta, no known closed beta, no repository.** Proton is aiming for a **beta of a headless sync daemon**; the graphical interface is pushed back to 2027. No date. [F, §1]
2. **The official sync engine already exists as open source**: it is C# (.NET 10), in the Windows client repository, under the namespace `Proton.Drive.Sdk.Sync.*`. The official Linux client will reuse this engine. [F for the code, S for "the Linux client will be in .NET", §1.4]
3. **The official SDK (TypeScript and C#) remains in pre-release**, "not ready for third-party production use", without built-in authentication. A **second cryptographic model change ("Crypto v2") is officially postponed to 2027** and will break any client that implements only the old model. [F, §2]
4. **The official CLI (0.9.0, 2026-10-05) does not sync** and has no mount; driving it from a daemon is possible but slow and fragile (stale cache, no concurrency). [F/R, §3]
5. **The community ecosystem has exploded since June 2026** (76 repositories under the GitHub topic `proton-drive`), including **a native Rust reimplementation published on crates.io** (`proton-sdk` + `proton-drive-rs`, MIT) and a complete client built on it (`narrrl/proton-drive-linux`, v3.10.0, in the AUR). [F, §4]
6. **rclone works in fits and starts**: backend classed as "experimental", with no designated maintainer, with in 2026 files unreadable by the web application and a corruption bug that was fixed. [F, §5]
7. **Proton's terms of service were modified on 2026-11-05** and explicitly regulate automated access; the blocks observed are temporary login blocks (code 2028), not account closures. [F/R, §6]

## 1. Proton's official position on Linux

### 1.1 Timeline of statements (primary sources)

| Date | Source | Content |
|---|---|---|
| 2025-07-04 | Blog, A. V. Singh — https://proton.me/blog/proton-drive-sdk-preview | [F] "This SDK is a work in progress. It's not ready for production use or third-party apps yet. "; the SDK is "a step toward offering a client" for Linux. |
| 2026-01-26 | Roadmap page — https://proton.me/drive/roadmap | [F] Entry "SDK update (in progress) ": "CLI tools for developers, and ultimately a Linux client." |
| 2026-04-24 | Blog, A. Yen — https://proton.me/blog/2026-spring-summer-roadmaps | [F] "We're also working on the highly anticipated Linux app." |
| 2026-06-04 | Blog — https://proton.me/blog/drive-sdk-june-2026 | [F] "the Proton Drive client for Linux, built from the ground up to leverage the SDK "; "a preview of the SDK is available on GitHub". |
| 2026-06-09 | Blog, M. Hořejšek — https://proton.me/blog/proton-drive-cli | [F] Announcement of the CLI; "only the applications include a full synchronization engine that runs in the background "; "a full-featured desktop client with sync is on its way". |
| 2026-06-09 | Reddit, u/Proton_Andrew (flair "Director of Engineering - Drive") — https://www.reddit.com/r/ProtonDrive/comments/1u1j4eu/ | [F] "The Journey to A Proton Drive Linux Client": three-part strategy (desktop client, CLI, SDK); internal proof of concept ("an initial version of the Windows sync engine running on Linux and powering a UI") ; "It will of course be open-sourced as well. "; "I will be very surprised if a beta does not happen by the end of the year, but I'm not able to make a promise". |
| 2026-06-09/11 | Comments in the same thread and in the AMA https://www.reddit.com/r/ProtonDrive/comments/1u04ftl/ | [F] See §1.3. |
| 2026-08-26 | Reddit, u/Proton_Andrew — https://www.reddit.com/r/ProtonDrive/comments/1vyy38c/ | [F] "Proton Drive Roadmap for the second half of 2026 ": "It is still our intention to release a **beta** of the official Proton app for Linux this year. […] this initial launch will likely consist of our headless daemon-mode only "; "A UI client will come along as well, but it probably will not be ready to launch this year "; summary: "headless sync engine daemon mode to get started, UI coming 2027". |
| 2026-10-15 | Blog, A. Yen — https://proton.me/blog/2026-autumn-winter-roadmaps | [F] "We are working towards releasing a beta of the official Proton Drive app for Linux. The initial launch will likely consist of our headless daemon mode only, meaning you'll have a sync engine running that keeps a configurable list of directories up to date". No date. |
| 2026-11-06 | Reddit, u/Proton_Andrew — thread https://www.reddit.com/r/ProtonDrive/comments/1xourlu/ | [F] "We don't officially support any third-party software or tools that interact with Proton Drive "; claimed neutrality; "no third-party tool is officially supported, use it at your own risk" described as the right attitude. |

### 1.2 State observed on 2026-11-27

- [F] For Linux, the download page offers only the CLI ("Download the Proton Drive CLI […] for Linux, macOS, or Windows"): no Linux application or daemon. https://proton.me/drive/download (read on 2026-11-27).
- [F] The GitHub organization contains no Linux client repository: 11 repositories (`android-drive`, `mac-drive`, `sdk`, `sdk-swift`, `windows-drive`, `dotnet-crypto`, `ios-drive`, etc.). https://github.com/orgs/ProtonDriveApps/repositories (2026-11-27).
- [F] Flathub lists no Proton Drive application (search "proton drive" on 2026-11-27: only `me.proton.Pass` appears). https://flathub.org
- [F] No official message announces a beta. In the threads of 11, 22 and 24 November 2026, the volunteer moderators still quote the roadmap ("Also soon") and users wait ("even a beta would be fine at this point"). https://www.reddit.com/r/ProtonDrive/comments/1xtlqqb/ , https://www.reddit.com/r/ProtonDrive/comments/1y2dn52/ , https://www.reddit.com/r/ProtonDrive/comments/1y4bgnr/
- [F] The UserVoice request "Drive Linux" has 2,180 votes, with no status or administrator reply; latest comments from 24 November 2026. https://protonmail.uservoice.com/forums/932839-proton-drive/suggestions/51117355-drive-linux
- [R] A volunteer moderator (not an employee) argues that "Autumn & Winter 2026 covers September 2026 until March 2027", which would allow a release in the first quarter of 2027. Thread 1xtlqqb, 2026-11-11.
- [F] Proton is hiring: the 26 August announcement pointed to a "full-time Linux developer" job posting; on 2026-11-27 the careers site shows a "Product Engineer (Linux)" position (Barcelona, Geneva, London, labeled "New"): "building native, open-source experiences that integrate deeply with the operating system". https://job-boards.eu.greenhouse.io/proton/jobs/5047353101
- [S] The phrase "limited beta" from the brief appears in no primary source I read; Proton speaks of "beta" and, on 2026-06-09, of a "public beta program" (AMA comment `oqmf0e6`).

### 1.3 What Proton said about the future client (employee comments, June-August 2026)

- **Scope** [F]: "The Linux app will function akin to the Windows application […] it will have a sync engine, you will be able to keep files offline" (u/Proton_Andrew, 2026-06-11, `or0gmpy`); eventual parity with Windows and macOS is the goal, with an initial release "with a narrow scope" (u/vonaesch, "Proton Dev", 2026-06-09).
- **Headless daemon** [F]: in June, "we don't have any official plans to provide a headless sync engine", corrected the same day ("the current proof of concept client, which contains the sync engine, can indeed run headless"); in August it became the launch plan. The daemon "is/will be the officially supported solution" for continuous sync; a one-shot sync command from the CLI is only being considered ("no promises").
- **Graphical interface** [F]: planned, "native" (u/vonaesch), driven by the engineers ("more technical"), not before 2027.
- **No mount** [F]: "We don't currently have a plan to provide the ability to mount your Proton Drive as a filesystem" (2026-06-11, `oqzse6j`).
- **Distributions and packages** [F]: no restriction to one distribution; Flatpak requested, not promised; "I will have more to say on that subject in 2027" (2026-08-27, `p668l65`).
- **Open source** [F]: yes ("It will of course be open-sourced as well", 2026-06-09).
- **SDK** [F]: "Every HTTP call the Linux client makes to a Proton Drive endpoint has to be made through the SDK, with no exceptions." (thread 1u1j4eu).
- **Timing** [F]: "it will most definitely be here within 2027, the question is whether it will be here BEFORE 2027 or not" (2026-06-10, `oqs0h3b`).

### 1.4 Language and architecture: what is established and what is inferred

- [F] The "non-web" SDK is in C#: "the C# SDK that is used across Windows, Mac, Android and iOS" (u/Proton_Andrew, 2026-06-09, `oqmhbrm`); only two implementations, TypeScript for the web and C# for everything else (thread 1u1j4eu).
- [F] The sync engine is the Windows one, made independent of the system: "turning our Windows sync capability (the "Sync Engine") into a platform-agnostic capability […] the Linux app is also using the same "Sync Engine"" (2026-08-26).
- [F] This engine is readable today in `ProtonDriveApps/windows-drive` (GPLv3, updated on 2026-10-29 according to the organization page): `sync/cs/src/Proton.Drive.Sdk.Sync.{Engine,Agent,Adapter,Client,DataAccess,Shared,Windows}`, 1,382 C# files, target `net10.0` (only the `.Windows` project targets Windows). The `Engine` project contains `Reconciliation`, `ConflictResolution`, `Consolidation`, `Propagation`. Local clone `refs/windows-drive` of 2026-11-27. There is no `.Linux` or `.Mac` project in the public tree.
- [S] The official Linux daemon will therefore very probably be a .NET program built on `Proton.Drive.Sdk.Sync.*` and the C# SDK. Proton has not stated it in black and white; no source names the graphical toolkit.
- [R] A Reddit comment of 2026-11-22 claims that the common SDK is "written in Rust": this is false judging by the repository. What is accurate [F]: Proton is introducing Rust piece by piece (replacement of the Go cryptography runtime on iOS, "common Rust-powered Proton Drive core on Android", search module in Rust), according to thread 1vyy38c.

## 2. Official SDK

- **Repository** [F]: https://github.com/ProtonDriveApps/sdk — MIT, 817 stars, 1,188 commits, 8 open issues (2026-11-27). Versions: `@protontech/drive-sdk` 0.24.0 on npm (2026-11-19, 75 versions since 2025-07-02, https://registry.npmjs.org/@protontech%2Fdrive-sdk); C# `cs/v0.33.1` (2026-11-18, `client/cs/CHANGELOG.md`). No GitHub "release". [R] The C# packages are not published on NuGet (README of `NSky/protondrive-client`, 2026-11-25).
- **Languages** [F]: TypeScript and C# natively; Kotlin and Swift as "incubating" bindings on top of C# (`client/README.md`, clone of 2026-11-27). "We do not plan any other bindings at this moment. However, you can use the C interface." then "we do not plan to officially support C interface" (issue #5, 2026-03-02 and 2026-03-04, https://github.com/ProtonDriveApps/sdk/issues/5). **No official Rust SDK.**
- **Status** [F] (README, clone of 2026-11-27): primary use = Proton applications; non-commercial personal projects allowed under conditions; "Commercial or production third-party apps: The SDK is not yet ready for third-party production use."; "non-compliant clients may be rate-limited or blocked".
- **Rules for third-party applications** [F] (same README):
  - go through the SDK, otherwise offer the same guarantees (cache, event-based sync, parallelism limits, exponential backoff);
  - official domains only;
  - honest `x-pm-appversion` header, of the form `external-drive-{name}@{semver}-{channel}+{suffix}`, `{name}` in lowercase and underscores; passing oneself off as an official client is forbidden; "a **specific version may be blocked** if it is known to ship a serious bug";
  - "Use event-based sync […] Do not poll the API or perform frequent recursive traversals of the file tree";
  - rate limits "per session and user", same rules as the official clients;
  - no Proton branding; mandatory warning when credentials are entered ("This is a third-party application not officially supported by Proton.");
  - the MIT license covers the code, not access to the service.
- **What the SDK does not do** [F]: "Authentication or login flows, Session management, User address provider". An experimental account module exists in `incubating/account` (C# and JS); "Long-term, there will be Account SDK and package that comes with batteries-included" (issue #72, 2026-10-20). The SDK does not cache address keys: without a cache on the application side, "the client will hit the rate limit" (issue #22, 2026-06-16).
- **Events** [F] (issue #22, 2026-06-16): journal retention time not guaranteed, "something about a month"; refresh the cursor at least once a week; the server may request a full refresh.
- **"Sync" module** [F]: "Sync - Coming soon" in the README; "We are figuring out exactly how to package up the sync engine so that it can be consumed by 3p devs as part of the SDK" (2026-08-26). It will be C# [S].
- **Limited-scope tokens** [F]: refused in March ("We don't plan this feature anytime soon", issue #7, 2026-03-02); in August, token access is "hoped" for the CLI this year, with no promise.
- **General availability** [F]: no date. "SDK is moving steadily towards the v1.0 release"; Crypto v2 is "the last major blocker for reaching SDK v1.0" (2026-08-26). [S] So no v1.0 before 2027.
- **Blocking and rate limiting of third parties** [F]:
  - issue #11 (opened 2026-02-18, closed 2026-03-03): a third-party CLI with a home-made SRP login receives "We are detecting potentially abusive traffic coming from your network and have temporarily blocked logins" (code 2028) for hours. Maintainer's reply: the identifier `external-drive-proton-drive-cli@0.1.1` is invalid (hyphen forbidden, 400 response code 2064 "Invalid section name") and "Rate limit is more strict when client causes many failures". https://github.com/ProtonDriveApps/sdk/issues/11
  - issue #74 (2026-10-05, closed 2026-10-20): a third-party client without the SDK receives code 2000 ("You are using an outdated version of the app") on `POST /drive/blocks`. Reply: "The appversion is not the problem. The problem is missing verifier. […] Proton will not provide support for 3p without the SDK." https://github.com/ProtonDriveApps/sdk/issues/74
  - [F] "Internally, we've seen a lot of new clients starting to call Drive" (u/Proton_Andrew, 2026-06-26, https://www.reddit.com/r/ProtonDrive/comments/1ug72v4/): Proton observes third-party clients and does not block them on principle.

### 2.1 The "new cryptographic model"

- **Crypto 1.5, already in production** [F] (blog of 2026-06-04, https://proton.me/blog/drive-cryptography-update): before, "uploaded files used a v3 PKESK and a v1 SEIPD"; now "a v6 PKESK and a v2 SEIPD" with AES-GCM. "all revisions on a file must match the encryption scheme used by the first one"; revisions in the wrong format "will be rejected". A client written for the old format can no longer update files created after the change.
- **Crypto v2, upcoming** [F]:
  - SDK README: targeted "end of 2026/early 2027", an estimate; after that, any client limited to the old cryptography "will **not** interoperate until upgraded".
  - u/horejsek1 ("Proton SDK Lead"), 2026-06-09: crypto v2 "will change drastically how especially node metadata are encrypted" (https://www.reddit.com/r/ProtonDrive/comments/1u04ftl/comment/oqmnofr/).
  - u/Proton_Andrew, 2026-08-26: "**Crypto v2 (transparency: will slip to 2027)**"; simplification of the model; some pieces will arrive earlier in the SDK; "3p devs be advised, we do expect to break your API a little bit more".
- [S] No public specification of Crypto v2 exists to date (nothing in the repository or on the blog): a native client will have to follow the SDK code as it evolves and plan for a migration in 2027.

### 2.2 Official Rust building blocks (outside the Drive SDK)

- [F] `ProtonMail/proton-crypto-rs` (MIT, 39 stars, 385 commits, 2026-11-27): `proton-crypto` (OpenPGP and SRP, GopenPGP engine by default or pure-Rust `proton-rpgp`), `proton-crypto-account`, `proton-srp`, `proton-device-verification`. README warnings: "Not intended or vetted for general usage outside Proton"; no external contributions; no visible crates.io link. https://github.com/ProtonMail/proton-crypto-rs
- [F] `ProtonMail/clients`: monorepo (Mail, Contact, Rust core `core-key`, `lattice-muon*`…), "sanitized" mirror, **no Drive project**. https://github.com/ProtonMail/clients (local clone of 2026-11-27).
- [F] The SDK's search module is announced as Rust (`proton-drive-sdk-search`, `incubating/README.md`), but its folder is not in the public tree cloned on 2026-11-27.

## 3. Official `proton-drive` CLI

- **Nature** [F]: TypeScript + Bun, single binary, code in `sdk/cli` (MIT). Identifier `cli-drive` for the official binaries, `cli-drive-<distro>` for an unmodified repackaging, `external-drive-sdkclijs` by default for a fork (`cli/README.md`, clone of 2026-11-27).
- **Versions** [F] (`cli/CHANGELOG.md` and https://proton.me/download/drive/cli/index.html): 0.4.2 (2026-06-09, first), 0.4.6 (17 Jun), 0.5.0 (13 Jul), 0.6.0 (17 Jul, `pass` storage), 0.7.0 (30 Jul, photos, albums, skipping identical contents), 0.8.0 (12 Aug, clarified conflict strategies), **0.9.0 (2026-10-05**: `takeout`, experimental search, resume after Ctrl-Z). Linux x64 and arm64 binaries, glibc and musl, plus FreeBSD. AUR: `proton-drive-cli-bin` 0.9.0-2 (2026-10-12, 14 votes).
- **Capabilities** [F]: list, upload, download, trash, share and invitations, photos and albums, full export; `--json`; interactive shell; `--folder-conflict-strategy merge --file-conflict-strategy skip` so as not to re-upload what already exists (u/horejsek1, 2026-06-29).
- **Login** [F]: `proton-drive auth login` through the browser, URL openable on another device; session in the keyring (libsecret, service `ch.proton.drive/drive-sdk-cli`), or `pass` (`PROTON_DRIVE_CREDENTIALS_STORE=pass`), or plaintext file `unsafe_file` ("do not use, for testing only").
- **Limits** [F]: no sync engine ("it will skip changed files, as CLI doesn't include sync engine"); no mount; Proton Docs and Sheets ignored; an unlocked Secret Service is required, hence the failures on a server without a graphical session (issue #39, closed 2026-06-26).
- **Reported defects**:
  - [F] closed issues: #43 "A single failed token refresh permanently signs out the CLI" (2026-07-14), #55 "upload reports success […] while some files are silently missing on the remote" (2026-08-13), #61 "filesystem list silently omits nodes after a cached node is removed" (2026-08-13); open: #75 symbolic links (2026-10-10), #76 names differing only by case (2026-10-11), #86 names with `[ ]` (2026-11-18). https://github.com/ProtonDriveApps/sdk/issues
  - [R] 2026-11-20: a nightly job with CLI 0.8.0 is logged out after "Failed to refresh session". https://www.reddit.com/r/ProtonDrive/comments/1y1h1rd/
  - [R] `cron` fails for lack of a keyring; a `systemd --user` timer works. Compare `claimedSize`, not `totalStorageSize`. About 8.8 s for an unchanged 24 kB file with `replace`. Thread 1ug72v4, 2026-06-27.
  - [R] According to `osirison/proton-drive-sync-engine` (`CLAUDE.md`, clone of 2026-11-27): the CLI is not concurrency-safe (shared SQLite store); its listings come from a cache that its event loop does not refresh in a short-lived process; a full cold traversal of about 1,000 folders takes 80 minutes (measured 2026-11-03).

## 4. Inventory of community clients and tools

Context [F]: 76 repositories under `proton-drive` and 37 under `protondrive` on 2026-11-27 (https://github.com/topics/proton-drive). On 2026-11-05, a thread asks for a rule against the serial announcements of AI-generated tools (https://www.reddit.com/r/ProtonDrive/comments/1xourlu/). Many projects are a few weeks old, with zero to ten stars and a single author.

### 4.1 Comparison table

| Project | Language, license | Approach | Maturity (as of 2026-11-27) | Features | Known problems |
|---|---|---|---|---|---|
| [narrrl/proton-drive-linux](https://github.com/narrrl/proton-drive-linux) | Rust, GTK4; MIT | Protocol reimplemented in Rust (its crates below) | v3.10.0 (2026-11-22); 1.0.0 on 2026-07-22; 941 commits; 91 stars; AUR `proton-drive-for-linux` | `systemd --user` daemon, on-demand FUSE mount of "My files", folders synced in both directions (filed under "Computers"), conflicted copies, `.pdfsignore`, `pdfs` CLI (~55 commands, `--json`), notification area icon, 2FA and CAPTCHA, keyring | Register of about 300 bugs (`docs/BUGS.md`); issues #53 and #40 open (sync does not start); #28 block 2028; single maintainer, a release every 2-3 days |
| [narrrl/proton-sdk-rs](https://github.com/narrrl/proton-sdk-rs) — crates `proton-sdk`, `proton-drive-rs` | Rust (`unsafe` forbidden); MIT | Pure Rust reimplementation of the C# SDK: rPGP 0.20, reqwest, SRP, TOTP, events, upload and download by blocks, SEIPDv2 | 0.12.6 (2026-11-22); created on 2026-06-28; ~4,000 downloads; 6 stars | Library: session, keys, nodes, trash, moves, revisions, share, photos, range reads | Upstream tracking documented (`UPSTREAM_SYNC.md`, pinned to the 2026-11-05 commit); unstable API (0.10 to 0.12 in one month); not audited; Crypto v2 still to be ported |
| [tirbofish/proton-sdk-rs2](https://github.com/tirbofish/proton-sdk-rs2) — crates `proton-sdk-rs2`, `proton-drive-sdk`, `pdcli` | Rust, GTK4; MIT | Rust port of the C# SDK | 0.5.1 (2026-11-02); created on 2026-04-12; 90 to 300 downloads | FUSE mount, background sync, notification area, photos, share | Agent-driven port (`SYNC.md`); very few users |
| [osirison/proton-drive-sync-engine](https://github.com/osirison/proton-drive-sync-engine) | Rust, Tauri; Apache-2.0 | Drives the official CLI; reads the event stream by reusing the CLI's session (`secret-tool`, `curl`) | "early prototype"; 539 commits; 4 stars; 33 open issues | Bidirectional, three sources of truth + SQLite, pure scheduler, approval of deletions, trash on both sides, conflict as a `.proton-cloud` file, selective, Nautilus and Nemo emblems | Inherits the CLI's defects (§3); a folder created from an iPhone stayed invisible for eleven days (its `CLAUDE.md`) |
| [steph-ben/nucleon-sync](https://github.com/steph-ben/nucleon-sync) | TypeScript, Bun; MIT | Official JS SDK; identifier `external-drive-nucleon_sync` | Beta; 114 commits; 4 stars; announced on 2026-11-09 | Bidirectional, systemd service, Proton trash, local quarantine, both versions kept on conflict, `exclude add`, approval beyond 20 deletions, AppIndicator icon | Embedded Bun runtime (~80 MB); Linux x64 only |
| [flofischerpfuhl-stack/nucleon-sync](https://github.com/flofischerpfuhl-stack/nucleon-sync) | Electron dashboard; GPL-3.0 | Wraps the official CLI | 14 commits; 1 star | Bidirectional, `systemd --user`, **waybar module and Omarchy integration** | Does not see remote changes: polling every 6 hours; Electron |
| [kosidhar/proton-drive](https://github.com/kosidhar/proton-drive) | TypeScript/Bun (daemon), Rust (egui, FUSE); MIT | Embedded official JS SDK | v0.1.0 on 2026-11-26, 0.1.3 on 2026-11-27; 883 commits; 92 open issues | Bidirectional, on-demand files, Nautilus extension, notification area, share | Pre-release; "built with a lot of help from AI coding tools" |
| [NSky/protondrive-client](https://github.com/NSky/protondrive-client) | C#, .NET 10; MIT | Official C# SDK, built from forks | 0.2.8 (AUR, 2026-11-27); 41 commits; 1 star | CLI, bidirectional sync via event stream, three-way comparison + SQLite, `systemd --user` service, trash, mass-deletion guards | No CAPTCHA; very recent (announced 2026-11-25) |
| [DamianB-BitFlipper/proton-drive-sync](https://github.com/DamianB-BitFlipper/proton-drive-sync) | TypeScript; GPL-3.0 | Not specified in the README [S: JS SDK] | 690 stars; 477 commits; AUR 0.2.4 of 2026-03-02 | Daemon, local web dashboard | Sync direction not documented [S: local to cloud]; 54 open issues |
| [ColinMario/Protondrive-for-Linux](https://github.com/ColinMario/Protondrive-for-Linux) | Go; GPL-3.0 | Official CLI + rclone for the mount | 76 stars; 14 commits; 2026-10-01 | Transfers, kept mirror, mount | No bidirectional sync |
| [khaosdoctor/proton-drive-linux-fs](https://github.com/khaosdoctor/proton-drive-linux-fs) | Go; MIT | FUSE file system, event stream | AUR `proton-drive-fs` 0.30.1 (2026-10-26); 18 stars | On-demand mount with write support | Open beta; the author says they relied heavily on AI |
| [Santuzius/syncative](https://github.com/Santuzius/syncative) | Rust, iced; GPL-3.0 | Proton via `go-proton-api` (Go) | 743 commits; 11 stars | Bidirectional multi-folder, backups, filters, Android | Depends on rclone's Go stack |
| [SigmaCodez/NeutronDrive](https://github.com/SigmaCodez/NeutronDrive) | Rust, Qt Quick, TypeScript bridge; MIT | Official JS SDK via a bridge | v1.1.2; 194 commits; 6 stars | FUSE, folder sync, trash, exclusions | Renames not tracked as moves |
| [CheckForUpdates/neutron-drive](https://github.com/CheckForUpdates/neutron-drive) | Rust, Qt6; GPL-3.0 | Native reimplementation | 3.0.3-alpha; 4 commits | FUSE, daemon | Tests on mocks only |
| [agusti-grau/atre-unofficial-proton-drive-client](https://github.com/agusti-grau/atre-unofficial-proton-drive-client) ("Atra") | Rust, iced; MIT | Native reimplementation (SRP, rPGP) | 23 commits; 0 stars; no release | CLI, GUI, `protond` daemon, inotify, conflicts | Claims to be "feature-complete"; the README speaks of "AES-256-CBC block encryption", which does not match the format described by Proton (§2.1): do not believe it without re-reading the code |
| [PHNX-Studios/phnx-drive-sync](https://github.com/PHNX-Studios/phnx-drive-sync) | TypeScript, Rust, Python; MIT | Embedded official SDK, login through the CLI | 66 commits; 0 stars | Bidirectional, FUSE, GTK4, Nautilus | Unproven |
| rclone `protondrive` | Go; MIT | `Proton-API-Bridge` + `go-proton-api` | See §5 | Copy, `bisync`, mount | See §5 |

Other projects seen, not studied: `m411s/nucleodrive` (.NET and Avalonia on the CLI),
`hleroy/kation` (KDE, AUR 0.5.1 of 2026-11-18), `al3xg0r/protondrive-gui` (PySide6 on the CLI),
`traktuner/docker-proton-drive-backup`, `tibo-develop/proton-drive-sync-for-linux` (rclone bisync +
systemd), `nearwood/profuse`, `YourDoritos/pDrive`, `broroeror/pdsync`, `screwys/pdrive-sync-rs`,
`glibersat/gnome-proton-drive` (GVfs, 2026-05-04), `LLeny/proton-drive-bridge` (FTP, 2025-12-11),
`roman-16/proton-cli`, `Christopher2K/proton-drive-sync-linux`, `ondreu/proton-sdk-sync`. AUR list
obtained from https://aur.archlinux.org/rpc/v5/search/proton on 2026-11-27.

### 4.2 Reading the table

- **Three families**: (a) wrappers around the official CLI, simple but slow and blind to remote
  changes; (b) applications built on the official JS or C# SDK, compliant with Proton's guidelines
  but with a Bun or .NET runtime; (c) native reimplementations in Rust or Go, with no runtime but
  needing to be resynchronized with upstream at every change.
- **Is there a native Rust implementation that can be reused as a library? Yes** [F]: narrrl's
  `proton-sdk` and `proton-drive-rs` (MIT, crates.io, `live_login.rs` example, upstream
  synchronization journal). It is the only one I have seen that is published, documented, tracked
  and proven by a real client at the same time. [S] It remains the work of one person, five months
  old, not audited, with a very high rate of change; using it puts the security of Louis's keys at
  stake.
- **No project fits the need exactly** [S]: the closest in technology (narrrl) is centered on a
  FUSE mount and files synced folders under "Computers"; the closest in Omarchy and waybar
  ergonomics (flofischerpfuhl) relies on Electron and a 6-hour polling interval.

## 5. rclone `protondrive` in 2026

- [F] Classified "Tier 4 — Experimental: Use with care; expect gaps/changes", maintainers
  "Community", "currently in Beta"; no event system ("yet to be implemented"); "There is no official
  API documentation available from Proton Drive". https://rclone.org/protondrive/ (source updated on
  2026-07-31), https://rclone.org/tiers/
- [F] No dedicated maintainer anymore: "Reluctantly, I'm considering marking the Proton Drive
  backend as **unsupported** until a new maintainer steps up" (ncw, issue #8873, opened on
  2025-10-03, closed on 2026-01-30). Issue #9252 "Implement Proton Drive support (find a
  maintainer)" has been open since 2026-03-12, last comment on 2026-11-26; ncw: "We can't accept
  anything which uses cgo" (2026-06-17), which rules out a direct binding to the C# SDK.
  https://github.com/rclone/rclone/issues/9252
- [F] The libraries are forks maintained by rclone (`rclone/Proton-API-Bridge`, 9 open pull
  requests; `rclone/go-proton-api`).
- [F] Incidents in 2026:
  - rclone 1.75.0 and the betas after 2026-07-13 wrote files in the new OpenPGP format that the web
    app could not read ("the Proton web app cannot yet decrypt one part of that format", ncw,
    2026-08-01); data intact but must be deleted and copied again; fix merged on 2026-08-24.
    https://forum.rclone.org/t/proton-drive-unable-to-decrypt/54087
  - upload corruption after a retried error in 1.75.0 ("we are retrying the upload after we've
    partially consumed the input"), fixed on 2026-08-04.
    https://github.com/rclone/rclone/issues/9722
  - permanent upload lockup after a block error (1.75.2 and 1.76.0), issue opened on 2026-10-31,
    fix not merged as of 2026-11-23. https://github.com/rclone/rclone/issues/10224
  - "Signature Verification Error" / "no keyring is generated", issue #8003 open since 2024-08-12
    (last activity 2026-07-29); [R] a user cannot list anything with 1.76.0 on 2026-11-25.
    https://www.reddit.com/r/ProtonDrive/comments/1y594yu/
- Conclusion [S]: usable for a one-off copy, not as the foundation of a reliable sync daemon.

## 6. Risks for the user of a third-party client

### 6.1 Terms of service

Source: https://proton.me/legal/terms , "Last modified: November 05, 2026", section 2 "Authorized use of the Services" (text re-read in the raw HTML on 2026-11-27).

- Unauthorized activity, clause 2.10 [F]: "Accessing the Services through automated means (including but not limited to bots, scripts, or similar technologies) in a manner that is distinguishable from the standard client behavior of human users, that deviates significantly from normal usage patterns, that exhibits characteristics of abuse, or that attempts to circumvent the Company's security controls;"
- The paragraph that follows [F]: "Notwithstanding clause 2.10 above, automated access to the Services is permitted provided that the resulting traffic remains indistinguishable from the standard client behavior of human users. The Company reserves the right, in its sole discretion, to block or restrict access in response to any activity that deviates significantly from normal usage patterns, exhibits characteristics of abuse, or attempts to bypass its security controls. Users engaging in such activity shall not be eligible for support or any recourse in relation to such access restrictions."
- [F] "Any Account found to be committing any of the listed unauthorized activities will be immediately suspended or restricted accordingly (which can include features and capabilities restrictions)."
- [F] The terms of service mention neither third-party clients, nor APIs, nor reverse engineering.
- [S] There is an apparent tension between "indistinguishable from the standard client behavior" (terms of service) and the obligation to identify yourself honestly as `external-drive-…` (SDK README). My reading: the terms of service target the volume and shape of the traffic, while the README targets the declared identity. No source confirms this reading; a restrained, event-driven client with backoff and no CAPTCHA circumvention satisfies both texts.

### 6.2 Documented incidents

- **Temporary login block, code 2028**: [F] SDK issue #11 (2026-02); [R] `narrrl/proton-drive-linux` #28 (2026-10-07 to 2026-10-11): `/auth/v4` answers 422 code 2028 with the message "This version of the app is no longer supported, please update", which lifted by itself after more than 24 hours without any attempt, https://github.com/narrrl/proton-drive-linux/issues/28 ; [R] rclone, 2025-10-28, same code, https://forum.rclone.org/t/proton-drive-rejecting-rclone/52914 . The same code therefore carries two different messages: do not rely on the text.
- **CAPTCHA at login**: [R] `narrrl/proton-drive-linux` #3 (HTTP 422, closed on 2026-08-20, handled since); `NSky/protondrive-client` does not handle it.
- **Upload rejected without a "verifier"**: [F] SDK issue #74 (§2).
- **Rate limits (429)**: [F] on public keys without a cache (issue #22); [R] transient 500 errors during large uploads (thread 1ug72v4).
- **Account suspended or closed for using a third-party client**: **no report found** in 2026 (Reddit, rclone forum, GitHub). Absence of evidence, not evidence of absence.
- **Data risk** [F]: the best-documented danger is not blocking but format incompatibility or a transfer bug (rclone, §5; CLI #55). Proton writes that the SDK protects "uploaded data from corruption due to incorrect encryption or invalid metadata".

### 6.3 Practical consequences [S]

A valid `x-pm-appversion` identifier from the very first request (no hyphen in the name); no automatic reconnection loop after an authentication failure; event-based synchronization with a cursor refreshed at least every week; address key cache; exponential backoff honoring `Retry-After`; a "third-party application" warning at login; first live tests in a test folder.

## 7. Reference behavior: the Dropbox client for Linux

Main source [F]: the official `dropbox` script (GPL, project `dropbox/nautilus-dropbox`, 278 stars), read on 2026-11-27 at https://linux.dropbox.com/packages/dropbox.py . The `dropboxd` daemon is proprietary: its status strings do not appear in the script. Official help: https://help.dropbox.com/installs/linux-commands ("Updated Nov 26, 2025").

- **Transport** [F]: Unix socket `~/.dropbox/command_socket`; request = command name, lines `key\tvalue…`, then `done`; response `ok`, lines, `done`. PID file `~/.dropbox/dropbox.pid`. Daemon absent: `Dropbox isn't running!`.
- **`dropbox status`** [F]: prints the lines returned by the daemon as they are (`get_dropbox_status`); empty list: `Idle`. [R] Lines observed by users: `Up to date`; during a sync `Syncing 45,868 files • 2 hrs`, `Indexing 273 files...`, `Uploading 3 files...`, `Downloading 45,592 files` (https://www.dropboxforum.com/discussions/101001016/syncing-in-linux/704277). I found no source for `Starting...` or `Connecting...`. Louis has the client: the real output is to be captured on his machine.
- **`dropbox filestatus [-l] [-a] [FILE]...`** (alias `stat`) [F]: one line per file, `"%-*s %s" % (indent, file+':', status)`, so name followed by `:`, alignment, status. Statuses handled by the script: `up to date`, `syncing`, `unsyncable`, `selective sync` or `ignored`; file missing: `File doesn't exist`. Without arguments: the current folder. `-l`: colored columns (green, cyan, red background, gray). [S] Outside the Dropbox folder the daemon answers `unwatched` (from memory, not re-sourced).
- **`dropbox exclude`** [F] (script text): "list" prints a list of directories currently excluded from syncing. "add" adds one or more directories to the exclusion list, then resynchronizes Dropbox. "remove" removes one or more directories from the exclusion list, then resynchronizes Dropbox. With no arguments, executes "list". Any specified path must be within Dropbox." Outputs: `Excluded: ` then sorted relative paths; `No directories are being ignored.`; `No longer excluded: `. Only **folders** are concerned. [S] An excluded folder is removed from disk and stays in the cloud.
- **`dropbox start [-i]`** [F]: "If dropboxd is already running, this will do nothing."; prints `Starting Dropbox...` then `Done!`, or `Dropbox is already running!`. **`dropbox stop`**: `Dropbox daemon stopped.` when the daemon closes the socket. **`dropbox running`**: exit code 1 if the daemon is running, 0 otherwise (the inverse of the shell convention). Other commands: `ls`, `autostart`, `lansync`, `throttle`, `proxy`, `sharelink`, `version`, `update`.
- **Conflicted copies** [F]: "The editor's username, "conflicted copy", and the save date will be added to the filename." and "The last version saved will always appear as the conflicted copy." (https://help.dropbox.com/organize/conflicted-copy , updated 2025-05-15). [R] Real example: `demo-current (Thor's conflicted copy 2014-09-14).png` (https://gist.github.com/jduprey/232ba910265d4cbbd495); a forum employee states that the desktop application uses the computer name. Form: `<base> (<name>'s conflicted copy YYYY-MM-DD)<.ext>`, suffix placed before the extension. The case of two conflicts on the same day is not documented. The free client Maestral adds `(case conflict)` and `(selective sync conflict)` (https://maestral.readthedocs.io/en/stable/background/sync_logic.html).
- **Deletions** [F]: a deleted file goes into "Deleted files", recoverable for 30 days (Basic, Plus, Family), 180 days (Professional, Essentials, Standard, Business) or 365 days (https://help.dropbox.com/delete-restore/recover-deleted-files-folders). [S] A local deletion propagates to all devices.

### 7.1 Dropbox engineering articles

- **"Rewriting the heart of our sync engine"**, Sujay Jayakar, 2020-03-09 — https://dropbox.tech/infrastructure/rewriting-the-heart-of-our-sync-engine [F]
  - The old engine suffered from its data model: "files lacked a stable identifier that would be preserved across moves"; a move was a deletion plus an addition.
  - Nucleus: unique identifiers, atomic moves, a protocol where client and server share the same view before any mutation ("any discrepancy is a bug").
  - "Almost all of our code runs on a single thread"; the rest (network, hashing, disk) is delegated.
  - "The Control thread is designed to be entirely deterministic when its inputs and scheduling decisions are fixed."
  - "betting on Rust was one of the best decisions we made".
- **"Testing sync at Dropbox"**, Isaac Goldberg, 2020-04-20 — https://dropbox.tech/infrastructure/-testing-our-new-sync-engine [F]
  - **Three trees**: Remote Tree ("the latest state of the user's Dropbox in the cloud"), Local Tree ("the last observed state of the user's Dropbox on disk"), Synced Tree ("the last known "fully synced" state"); goal: "converge all three trees to the same state".
  - **Deterministic randomness**: one seed, one pseudo-random generator for all decisions, "If the test fails, output the seed".
  - **CanopyCheck**: a tree is generated then perturbed to obtain the other two; the planner's operations are shuffled and assumed to succeed until exhausted; termination (200 iterations), absence of panics, and convergence are checked; the faulty input is shrunk node by node.
  - **Trinity**: in-memory file system, simulated server, advanceable clock, home-made futures executor; injection of disk and network errors, crashes, and reorderings. Limits: no real restart, so `fsync` is not validated; the server mock can drift.
  - Volume: "Every night we run tens of millions of randomized test runs."
- **Takeaways for this project** [S]: identify nodes by the Proton identifier and the inode, never by path; keep a persistent "synced" tree and a pure planner; a single control thread; seeded property tests on the planner from the first version, then simulation of the disk and the server.

## 8. Desktop integrations

### 8.1 Custom waybar module

Source [F]: manual page `waybar-custom(5)`, https://raw.githubusercontent.com/Alexays/Waybar/master/man/waybar-custom.5.scd (read on 2026-11-27).

- Module `custom/<name>`. With `"return-type": "json"`, one line per update: `{"text": "$text", "alt": "$alt", "tooltip": "$tooltip", "class": "$class", "percentage": $percentage }`; "The whole JSON object must be printed on a single line."; `class` accepts an array; `\r` for a multiline tooltip.
- `exec`: at most 256 KiB of output (per line if the script runs continuously). `exec-if`: `exec` only runs if this script exits with 0.
- `interval`: seconds, or `once`; "If no *interval* or *signal* is defined, it is assumed that the out script loops itself."; with both, the signal triggers an additional update.
- `signal`: integer N, signal `SIGRTMIN+N` (in practice `pkill -RTMIN+N waybar`).
- `restart-interval`: restarts a continuous script that has stopped; incompatible with `interval`.
- `format-icons` as an object: icon chosen from `alt`; `on-click`, `on-click-right`, `tooltip-format`, `hide-empty-text`.
- [S] Two possible setups: a `waybar` subcommand that stays connected to the daemon and prints one JSON line on each state change (without `interval`, with `restart-interval`), or a long `interval` plus a signal sent by the daemon. The first avoids polling.

### 8.2 StatusNotifierItem on Wayland and Hyprland

- [F] Specification: https://wiki.freedesktop.org/Specifications/StatusNotifierItem/StatusNotifierItem/ — D-Bus service `org.freedesktop.StatusNotifierItem-PID-ID`, object `StatusNotifierItem`; properties `Category`, `Id`, `Title`, `Status` (`Passive`, `Active`, `NeedsAttention`), `IconName`, `OverlayIconName`, `AttentionIconName`, `ToolTip`, `Menu` (`com.canonical.dbusmenu`); signals `NewIcon`, `NewStatus`, `NewToolTip`.
- [F] Hyprland has no notification area of its own; waybar's `tray` module serves as the host: "tray is still in beta", `Passive` items hidden by default (https://raw.githubusercontent.com/Alexays/Waybar/master/man/waybar-tray.5.scd).
- [F] In Rust: crate `ksni` 0.3.8, updated on 2026-11-26, 2.7 million downloads (https://crates.io/crates/ksni).

### 8.3 Nautilus emblems

- [F] `nautilus-python`: `Nautilus.InfoProvider` with `update_file_info(file)`, `update_file_info_full(provider, handle, closure, file)` (can return `Nautilus.OperationResult.IN_PROGRESS`) and `cancel_update(provider, handle)`; `Nautilus.FileInfo.add_emblem(emblem_name)`; `invalidate_extension_info()` to force a new request. https://gnome.pages.gitlab.gnome.org/nautilus-python/
- [F] C model: Dropbox's extension queries the daemon with `icon_overlay_file_status`, the same request as `dropbox filestatus`, sets the emblems `dropbox-uptodate`, `dropbox-syncing`, `dropbox-unsyncable` (`nautilus_file_info_add_emblem`), and the daemon notifies it with `shell_touch`, which calls `nautilus_file_info_invalidate_extension_info`. https://github.com/dropbox/nautilus-dropbox/blob/master/src/nautilus-dropbox.c
- [S] Design lesson: a single "status of a path" request on the daemon's socket serves `filestatus`, the waybar module and the emblems alike.

## 9. What changes (or not) in the plan

### 9.1 Facts in favor of waiting for the official client

- Proton is aiming for a beta of a sync daemon: exactly the core of the need, with the engine proven on Windows, open source, with no risk of being blocked and no burden of tracking the protocol (§1).
- Crypto v2 arrives in 2027 and will break clients that have not kept up (§2.1): any home-grown client will have to be reworked.
- The SDK already imposes fine-grained constraints ("verifier", key cache, identifier format) that a third-party client discovers through failure (§2, §6).
- On the other side: no date; a wait of several years and repeated slips; a "likely" launch limited to the daemon; nothing is said about a status CLI, a bar module, emblems or the shape of synced folders; packages pushed back to 2027; very probably a .NET runtime [S].

### 9.2 Facts in favor of reusing an existing project

- The `proton-sdk` and `proton-drive-rs` crates (MIT) already cover SRP, 2FA, two-password accounts, client-side CAPTCHA, events, blocks, SEIPDv2, trash, and track upstream week after week (§4). Reusing them as the protocol layer would spare the riskiest part of the brief.
- `narrrl/proton-drive-linux` is installable from the AUR today: it can serve as a stopgap or as a behavior reference, with no commitment.
- The official `proton-srp` and `proton-rpgp` building blocks (MIT) exist for account cryptography (§2.2).
- The official C# engine is readable (GPLv3): a source of ideas for reconciliation and conflicts, not code to copy into a project under another license.
- On the other side: a single maintainer, young code written very fast, unaudited; depending on it means entrusting it with the keys and the files; the Crypto v2 upgrade will depend on its availability; Proton supports no third party outside the SDK.
- Driving the official CLI is to be ruled out for a Dropbox-style daemon: stale cache, no concurrency, slowness, disconnections (§3).

### 9.3 Facts in favor of building

- No project meets the brief's requirements: an ordinary `~/ProtonDrive` folder synced with "My files", a CLI modeled on `dropbox`, a waybar module without polling, Rust with no Electron or embedded runtime (§4.2).
- Proton allows non-commercial personal projects and applies to third parties the same rate limits as to its own clients (§2).
- The project's own value is the **sync engine and its tests** (three trees, pure planner, seed-based simulation), independent of the protocol layer (§7.1).

### 9.4 What I conclude from this [S]

1. **The plan is not invalidated**: there is neither an official client nor an official Rust library. What changes is the scope to write yourself.
2. **Isolate the protocol layer behind a narrow interface** (session, listing, events, upload, download, move, trash): it could be served by a home-grown implementation, by narrrl's crates or, tomorrow, by an official component, and Crypto v2 would only reach that layer.
3. **Decide early, after reading the code, whether to adopt `proton-sdk` and `proton-drive-rs`** or to use them as a reference and a source of test vectors. Criteria: quality of the cryptography (signatures, verification, "verifier"), tests, number of dependencies, API stability.
4. **Limit the ambition of the first version** to what the official daemon will not provide right away (status CLI, waybar, single folder) and keep in mind that it may replace the core.
5. **Watch three signals**: an announcement of a Linux beta (r/ProtonDrive, https://proton.me/drive/download), the Crypto v2 migration notes in the SDK README, the appearance of a `Proton.Drive.Sdk.Sync.Linux` project or a `linux-drive` repository.

## 10. Uncertainties

- **Date of the official beta**: unknown; the "this year" intent dates from 2026-08-26, the post of 2026-10-15 no longer gives a deadline. An unannounced closed beta cannot be ruled out.
- **Technology of the official client**: C# and .NET are an inference (§1.4); package format, dependencies, existence of a status CLI: unknown.
- **Crypto v2**: neither a specification nor a firm date; the README says "end of 2026/early 2027", the head of engineering says 2027.
- **Blocks**: I found only temporary blocks; the thresholds are not public; I could not read the official replies to the UserVoice request "Rclone support".
- **Real quality of the third-party Rust crates**: judged here from READMEs, logs and metadata, not from a re-read of the code or a live test.
- **Dates of the last commit**: `git log` on the clones was denied to me; they come from changelogs, the AUR, crates.io and GitHub listings.
- **Exact strings of `dropbox status`** and the `unwatched` state: not officially documented; to be collected on Louis's machine. Format of conflicted copies in case of a same-day collision: not documented.
- **`DamianB-BitFlipper/proton-drive-sync`**: approach and sync direction not confirmed by the README read last night.
- **Terms of service**: my interpretation of clause 2.10 is mine alone (§6.1).
- **Reddit archive**: Arctic Shift may be incomplete (deleted or late comments); I found there only one comment by u/Proton_Andrew later than 2026-08-28.
