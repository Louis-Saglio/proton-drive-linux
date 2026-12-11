//! Real-account test of content transfers, inside the sandbox.
//!
//! Ignored by default, never run by `gate.sh`. Rules: `docs/DEVELOPER_GUIDE.md` § Tests on a real
//! account. Run once, by hand:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive-proton --test live_transfer -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Everything it writes is under `proton-drive-linux-tests/` (found by its exact name, the only
//! lookup by name), through a `DriveClient` sandboxed on it, and everything it downloads is a
//! file it uploaded itself during the same run. In `run-<UTC time>/`: files of 0 B, 1 B, 4 MiB,
//! 4 MiB + 1 and ~20 MiB (seeded pseudo-random bytes) uploaded, downloaded and compared; a new
//! revision, read back; a second upload from the same expected revision, which must be refused
//! with nothing created; probes of what the server answers to a stale `CurrentRevisionID` and to
//! a draft revision left open (created on purpose, then cleared by the next upload); uploads
//! whose source fails in their second block, whose drafts must be deleted; the version history
//! checked after each step. Then `to-check-by-hand/<run>/` gets a short text (two versions),
//! a PNG and a 10 MiB file with its SHA-256 next to it, for a person to open in the web app, and
//! `run-<UTC time>` goes to the trash.
//!
//! The report gives sizes, times, rates, counts and the shape of responses (field names and JSON
//! types, never values); never a token, a key, nor the content of any file.
//!
//! The same scenario runs against the fake server in the gate (`rehearsal_…`) first, so that
//! the one real run is not wasted on a bug of the test itself.

#![cfg(test)]

mod common;

use std::fmt::Write as _;
use std::io::Read;
use std::time::{Duration, Instant};

use base64::Engine as _;
use common::{
    Shape, alice_with_drive_and_key, compare_shapes, fast_policy, memory_client, run_name,
    shape_of, stop_on_request_error,
};
use fake_proton::{FakeProton, FakeUser, FileSpec, KeyMaterial, inspect_file, inspect_node};
use pdrive_proton::account::{
    AccountKeys, ByteCount, FetchUserInfoError, UnlockAccountKeysError, fetch_user_info,
    unlock_account_keys,
};
use pdrive_proton::api::{
    ApiBase, ApiClient, ApiFailure, Method, NetworkPolicy, QueryName, Route, SendError,
};
use pdrive_proton::drive::{
    AbortCause, BatchOutcome, DeclaredCheck, DraftCleanup, DriveClient, KeyChain, ListFolderError,
    ListedNode, ModificationTime, MyFiles, NewName, NodeKind, NodeState, OpenMyFilesError,
    RemoteNode, RevisionState, RevisionSummary, Sha1Digest, UPLOAD_BLOCK_SIZE, UnlockedFolder,
    UploadError, UploadRevisionError, UploadRevisionSeenError, create_test_folder, list_folder,
    open_my_files,
};
use pdrive_proton::ids::{LinkId, RevisionId};
use pdrive_proton::sandbox::{Sandbox, TEST_FOLDER_NAME};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore, RequestError};
use sha1::Digest as _;

/// The folder kept for a manual check, next to the runs, in the test folder.
const MANUAL_CHECK_FOLDER: &str = "to-check-by-hand";

/// The sizes tested: empty, one byte, exactly one block, one block and a byte, and about
/// 20 MiB (five full blocks and a partial sixth, enough to page through the block list).
const SIZES: [usize; 5] = [
    0,
    1,
    UPLOAD_BLOCK_SIZE,
    UPLOAD_BLOCK_SIZE + 1,
    5 * UPLOAD_BLOCK_SIZE + 12_345,
];

const MIB: f64 = 1_048_576.0;

/// Waits before listing again when a write is not visible yet (the community client's bug B118);
/// counted.
const LISTING_RETRIES: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(3),
];

/// Bytes that differ from block to block, from a seed (xorshift: reproducible, not secret).
fn content(size: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn sha1_of(bytes: &[u8]) -> Sha1Digest {
    Sha1Digest::from_bytes(sha1::Sha1::digest(bytes).into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        })
}

fn new_name(text: &str) -> NewName {
    NewName::new(text.to_owned()).unwrap()
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a rate for a report, a few significant digits"
)]
fn rate(bytes: usize, elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if bytes == 0 || seconds == 0.0 {
        format!("{seconds:.2} s")
    } else {
        format!("{seconds:.2} s, {:.2} MiB/s", bytes as f64 / MIB / seconds)
    }
}

/// Gives `bytes` up to `fail_after`, then a read error: a local file that becomes unreadable
/// halfway through an upload.
struct FailingSource {
    bytes: Vec<u8>,
    position: usize,
    fail_after: usize,
}

impl Read for FailingSource {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.fail_after {
            return Err(std::io::Error::other("the disk went away (test)"));
        }
        let end = self
            .fail_after
            .min(self.bytes.len())
            .min(self.position + buffer.len());
        let count = end - self.position;
        buffer[..count].copy_from_slice(&self.bytes[self.position..end]);
        self.position = end;
        Ok(count)
    }
}

// ----- A PNG, written by hand: no image crate for one test picture -----

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    let mut checked = kind.to_vec();
    checked.extend_from_slice(data);
    out.extend_from_slice(&checked);
    out.extend_from_slice(&crc32(&checked).to_be_bytes());
}

/// A 320 × 200 RGB picture (a gradient crossed by two bands), zlib "stored" blocks.
fn png() -> Vec<u8> {
    let (width, height) = (320_u32, 200_u32);
    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0); // filter: none
        for x in 0..width {
            let band = (x + y) % 80 < 12 || x.abs_diff(2 * y) < 6;
            let (red, green, blue) = if band {
                (255, 255, 255)
            } else {
                (
                    u8::try_from(x * 255 / width).unwrap(),
                    u8::try_from(y * 255 / height).unwrap(),
                    0x8a,
                )
            };
            raw.extend_from_slice(&[red, green, blue]);
        }
    }
    let mut zlib = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (index, chunk) in chunks.iter().enumerate() {
        zlib.push(u8::from(index + 1 == chunks.len()));
        let length = u16::try_from(chunk.len()).unwrap();
        zlib.extend_from_slice(&length.to_le_bytes());
        zlib.extend_from_slice(&(!length).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1_u32, 0_u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    png_chunk(&mut out, *b"IHDR", &header);
    png_chunk(&mut out, *b"IDAT", &zlib);
    png_chunk(&mut out, *b"IEND", &[]);
    out
}

// ----- The scenario -----

/// What the scenario learned: a readable report, the shapes of raw responses, and facts about
/// the server's behavior, each compared between the real server and the fake.
#[derive(Default)]
struct Notes {
    text: String,
    shapes: Vec<(&'static str, Shape)>,
    facts: Vec<(&'static str, String)>,
    listing_retries: usize,
}

impl Notes {
    fn note(&mut self, line: &str) {
        writeln!(self.text, "{line}").unwrap();
    }

    fn fact(&mut self, name: &'static str, value: String) {
        writeln!(self.text, "fact: {name}: {value}").unwrap();
        self.facts.push((name, value));
    }
}

struct Run<'a> {
    client: &'a AuthenticatedClient,
    account: &'a AccountKeys,
    my_files: &'a MyFiles,
    drive: DriveClient<'a>,
}

fn failure_of(error: &RequestError) -> Option<&ApiFailure> {
    match error {
        RequestError::Send(SendError::Api { failure, .. }) => Some(failure),
        RequestError::SessionExpired
        | RequestError::AccountUnavailable(_)
        | RequestError::RefreshUnavailable(_)
        | RequestError::RefreshResponseUnreadable
        | RequestError::SaveSession(_)
        | RequestError::Send(_) => None,
    }
}

fn describe_failure(failure: &ApiFailure, active: Option<&RevisionId>) -> String {
    let conflict = &failure.conflict;
    format!(
        "HTTP {} code {}; details: link {}, revision {}, draft revision {}, draft client {}",
        failure.status,
        failure
            .code
            .map_or_else(|| "none".to_owned(), |code| code.number().to_string()),
        if conflict.link_id.is_some() {
            "yes"
        } else {
            "no"
        },
        match (&conflict.revision_id, active) {
            (None, _) => "no",
            (Some(named), Some(active)) if named == active => "yes (the active one)",
            (Some(_), _) => "yes (another)",
        },
        if conflict.draft_revision_id.is_some() {
            "yes"
        } else {
            "no"
        },
        match conflict.draft_client_uid.as_deref() {
            None => "no".to_owned(),
            Some(uid) => format!("yes ({} bytes)", uid.len()),
        },
    )
}

impl Run<'_> {
    fn list(&self, step: &str, folder: &UnlockedFolder) -> Vec<ListedNode> {
        match list_folder(self.client, self.account, self.my_files, folder) {
            Ok(children) => children,
            Err(ListFolderError::Request(error)) => {
                stop_on_request_error(step, &error, self.client.refreshes())
            }
            Err(error) => panic!("STOP ({step}): {error}"),
        }
    }

    /// Lists `folder` until `link_id` is an active child whose revision is `revision` (any
    /// revision if `None`), within [`LISTING_RETRIES`].
    fn wait_listed(
        &self,
        notes: &mut Notes,
        step: &str,
        folder: &UnlockedFolder,
        link_id: &LinkId,
        revision: Option<&RevisionId>,
    ) -> ListedNode {
        let mut waits = LISTING_RETRIES.iter();
        loop {
            let found = self.list(step, folder).into_iter().find(|child| {
                let node = child.node();
                &node.link_id == link_id
                    && node.state == NodeState::Active
                    && revision.is_none_or(|revision| node.revision.as_ref() == Some(revision))
            });
            if let Some(found) = found {
                assert!(
                    found.node().is_readable(),
                    "STOP ({step}): a node of ours is unreadable: {:?}",
                    found.node()
                );
                assert_eq!(
                    found.node().signatures.first_problem(),
                    None,
                    "STOP ({step}): a signature of ours does not verify"
                );
                assert!(
                    found.node().chain == KeyChain::Authenticated,
                    "STOP ({step}): a node of ours is not authenticated"
                );
                return found;
            }
            let Some(wait) = waits.next() else {
                panic!("STOP ({step}): not listed as expected")
            };
            notes.listing_retries += 1;
            std::thread::sleep(*wait);
        }
    }

    fn mtime(&self) -> ModificationTime {
        let seconds = self.client.api().server_time().unwrap().unix_seconds();
        ModificationTime::from_unix(i64::try_from(seconds).unwrap(), 0).unwrap()
    }

    /// Uploads `bytes` as a new file and waits for it to be listed.
    fn upload(
        &self,
        notes: &mut Notes,
        folder: &UnlockedFolder,
        name: &str,
        bytes: &[u8],
    ) -> RemoteNode {
        let started = Instant::now();
        let uploaded = self
            .drive
            .upload_new(
                folder,
                &new_name(name),
                &mut &bytes[..],
                ByteCount::new(bytes.len() as u64),
                Some(self.mtime()),
            )
            .unwrap_or_else(|error| panic!("STOP (upload {name}): {error}"));
        let elapsed = started.elapsed();
        assert_eq!(
            uploaded.size.get(),
            bytes.len() as u64,
            "STOP (upload {name})"
        );
        assert_eq!(uploaded.sha1, sha1_of(bytes), "STOP (upload {name})");
        assert_eq!(
            uploaded.blocks,
            bytes.len().div_ceil(UPLOAD_BLOCK_SIZE),
            "STOP (upload {name})"
        );
        notes.note(&format!(
            "uploaded {name} ({} bytes, {} blocks): {}",
            bytes.len(),
            uploaded.blocks,
            rate(bytes.len(), elapsed)
        ));
        self.wait_listed(
            notes,
            &format!("{name} listed"),
            folder,
            &uploaded.link_id,
            Some(&uploaded.revision_id),
        )
        .into_node()
    }

    /// Downloads `node` (ours) and checks it is `expected`, verified without any warning.
    fn download(
        &self,
        notes: &mut Notes,
        node: &RemoteNode,
        folder: &UnlockedFolder,
        expected: &[u8],
        what: &str,
    ) {
        let started = Instant::now();
        let mut written = Vec::with_capacity(expected.len());
        let report = self
            .drive
            .download(node, folder, &mut written)
            .unwrap_or_else(|error| panic!("STOP (download {what}): {error}"));
        let elapsed = started.elapsed();
        assert!(
            written == expected,
            "STOP (download {what}): {} bytes read back, not the {} uploaded",
            written.len(),
            expected.len()
        );
        assert_eq!(report.sha1, sha1_of(expected), "STOP (download {what})");
        assert_eq!(
            (report.declared_size, report.declared_sha1),
            (DeclaredCheck::Matched, DeclaredCheck::Matched),
            "STOP (download {what})"
        );
        notes.note(&format!(
            "downloaded {what} ({} bytes, {} blocks), identical: {}",
            expected.len(),
            report.blocks,
            rate(expected.len(), elapsed)
        ));
    }

    fn revisions(&self, step: &str, file: &LinkId) -> Vec<RevisionSummary> {
        self.drive
            .list_revisions(file)
            .unwrap_or_else(|error| panic!("STOP ({step}): {error}"))
    }

    /// The history of `file` without drafts must be exactly `expected` (obsolete ones and the
    /// active one, in any order); returns its drafts.
    fn expect_history(
        &self,
        step: &str,
        file: &LinkId,
        expected: &[(&RevisionId, RevisionState)],
    ) -> Vec<RevisionSummary> {
        let listed = self.revisions(step, file);
        let (drafts, mut committed): (Vec<_>, Vec<_>) = listed
            .into_iter()
            .partition(|revision| revision.state == RevisionState::Draft);
        let mut expected: Vec<(RevisionId, RevisionState)> = expected
            .iter()
            .map(|(id, state)| ((*id).clone(), *state))
            .collect();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        committed.sort_by(|a, b| a.revision_id.cmp(&b.revision_id));
        let committed: Vec<(RevisionId, RevisionState)> = committed
            .into_iter()
            .map(|revision| (revision.revision_id, revision.state))
            .collect();
        assert!(
            committed == expected,
            "STOP ({step}): history {:?}, expected {:?}",
            committed.iter().map(|(_, state)| state).collect::<Vec<_>>(),
            expected.iter().map(|(_, state)| state).collect::<Vec<_>>()
        );
        drafts
    }

    fn raw(&self, route: &Route, body: Option<&str>) -> Result<Vec<u8>, RequestError> {
        self.client.request(route, body.map(str::as_bytes))
    }

    fn raw_ok(&self, step: &str, route: &Route, body: Option<&str>) -> Vec<u8> {
        match self.raw(route, body) {
            Ok(response) => response,
            Err(error) => stop_on_request_error(step, &error, self.client.refreshes()),
        }
    }

    fn route(&self, method: Method, path: &str) -> Route {
        Route::new(
            method,
            &format!("drive/v2/volumes/{}/{path}", self.my_files.volume()),
        )
        .unwrap()
    }

    /// `POST …/files/{l}/revisions` as the upload sends it, by hand: to see what the server
    /// answers when pdrive's own re-read would not let the request go.
    fn open_revision_draft(
        &self,
        file: &LinkId,
        current: &RevisionId,
    ) -> Result<Vec<u8>, RequestError> {
        let body = serde_json::json!({
            "CurrentRevisionID": current.as_str(),
            "ClientUID": self.client.client_uid().as_str(),
            "IntendedUploadSize": null,
        })
        .to_string();
        self.raw(
            &self.route(Method::Post, &format!("files/{file}/revisions")),
            Some(&body),
        )
    }

    fn revision_route(&self, file: &LinkId, revision: &RevisionId) -> Route {
        self.route(Method::Get, &format!("files/{file}/revisions/{revision}"))
    }
}

fn block_indexes(body: &[u8]) -> Vec<u64> {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap();
    value["Revision"]["Blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["Index"].as_u64().unwrap())
        .collect()
}

/// Hosts of the `BareURL`s of a revision page, in order of appearance, without duplicates.
fn block_hosts(body: &[u8]) -> Vec<String> {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap();
    let mut hosts = Vec::new();
    for block in value["Revision"]["Blocks"].as_array().unwrap() {
        let url = block["BareURL"].as_str().unwrap_or("");
        let host = url
            .split_once("://")
            .map_or("", |(_, rest)| rest.split(['/', ':']).next().unwrap_or(""))
            .to_owned();
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

fn is_proton_host(host: &str) -> bool {
    host.ends_with(".proton.me")
        && host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'.'
        })
}

/// The whole scenario; panics with `STOP (step)` on the first surprise, without sending
/// anything more.
#[expect(
    clippy::too_many_lines,
    reason = "one scenario, step after step, like the real run reads"
)]
fn scenario(client: &AuthenticatedClient) -> Notes {
    let started = Instant::now();
    let mut notes = Notes::default();
    let user = match fetch_user_info(client) {
        Ok(user) => user,
        Err(FetchUserInfoError::Request(error)) => {
            stop_on_request_error("core/v4/users", &error, client.refreshes())
        }
        Err(error) => panic!("STOP (core/v4/users): {error}"),
    };
    let account = match unlock_account_keys(client, &user.keys) {
        Ok(keys) => keys,
        Err(UnlockAccountKeysError::Request(error)) => {
            stop_on_request_error("core/v4/addresses", &error, client.refreshes())
        }
        Err(error) => panic!("STOP (unlocking): {error}"),
    };
    let my_files = match open_my_files(client, &account) {
        Ok(my_files) => my_files,
        Err(OpenMyFilesError::Request(error)) => {
            stop_on_request_error("my-files", &error, client.refreshes())
        }
        Err(error) => panic!("STOP (my-files): {error}"),
    };

    // The test folder, by exact name, the only time a node is found by name at the root.
    let unrestricted = Run {
        client,
        account: &account,
        my_files: &my_files,
        drive: DriveClient::new(client, &account, &my_files, Sandbox::Unrestricted),
    };
    let mut candidates: Vec<ListedNode> = unrestricted
        .list("listing the root", my_files.root())
        .into_iter()
        .filter(|child| {
            child
                .node()
                .name
                .as_ref()
                .is_ok_and(|name| name.as_str() == TEST_FOLDER_NAME)
        })
        .collect();
    drop(unrestricted);
    let test_folder = match (candidates.pop(), candidates.len()) {
        (None, _) => {
            let created = create_test_folder(client, &account, &my_files)
                .unwrap_or_else(|error| panic!("STOP (creating the test folder): {error}"));
            notes.note("test folder: absent, created at the root");
            created
        }
        (Some(found), 0)
            if found.node().kind == NodeKind::Folder
                && found.node().state == NodeState::Active
                && found.folder().is_some() =>
        {
            notes.note("test folder: already there");
            found
        }
        (Some(_), others) => panic!(
            "STOP (test folder): {} node(s) named {TEST_FOLDER_NAME}, not one active folder",
            others + 1
        ),
    };
    let tests = test_folder.folder().unwrap();
    let run = Run {
        client,
        account: &account,
        my_files: &my_files,
        drive: DriveClient::new(
            client,
            &account,
            &my_files,
            Sandbox::TestFolder(test_folder.node().link_id.clone()),
        ),
    };

    let run_name = run_name(client);
    let run_folder = run
        .drive
        .create_folder(tests, &new_name(&run_name))
        .unwrap_or_else(|error| panic!("STOP (create {run_name}): {error}"));
    notes.note(&format!("created {TEST_FOLDER_NAME}/{run_name}"));
    let run_listed = run.wait_listed(
        &mut notes,
        "the run folder",
        tests,
        &run_folder.node().link_id,
        None,
    );
    let here = run_listed.folder().unwrap();

    // 1. New files of each size, uploaded then downloaded and compared.
    let mut files = Vec::new();
    for (seed, size) in SIZES.into_iter().enumerate() {
        let bytes = content(size, 100 + seed as u64);
        let name = format!("size-{size}.bin");
        let node = run.upload(&mut notes, here, &name, &bytes);
        run.download(&mut notes, &node, here, &bytes, &name);
        run.expect_history(
            &format!("history of {name}"),
            &node.link_id,
            &[(node.revision.as_ref().unwrap(), RevisionState::Active)],
        );
        files.push((node, bytes));
    }
    let ids: Vec<&str> = files
        .iter()
        .map(|(node, _)| node.link_id.as_str())
        .collect();
    let body = serde_json::json!({ "LinkIDs": ids }).to_string();
    let links = run.raw_ok(
        "raw links of our files",
        &run.route(Method::Post, "links"),
        Some(&body),
    );
    notes
        .shapes
        .push(("links of our files", shape_of(&links, "links")));

    // 2. The block list of the largest file, as the download reads it, then in pages of 2.
    let (large, _) = files.last().unwrap();
    let large_revision = large.revision.as_ref().unwrap();
    let page = run.raw_ok(
        "revision with its blocks",
        &run.revision_route(&large.link_id, large_revision)
            .with_query(QueryName::PageSize, "10")
            .unwrap()
            .with_query(QueryName::FromBlockIndex, "1")
            .unwrap(),
        None,
    );
    notes
        .shapes
        .push(("revision with blocks", shape_of(&page, "revision")));
    notes.fact(
        "blocks listed with PageSize=10 (6 blocks)",
        format!("{:?}", block_indexes(&page)),
    );
    let hosts = block_hosts(&page);
    notes.note(&format!(
        "storage hosts of the download URLs: {} ({} host(s))",
        hosts.join(", "),
        hosts.len()
    ));
    notes.fact(
        "download URLs on *.proton.me",
        hosts.iter().all(|host| is_proton_host(host)).to_string(),
    );
    let mut paged = Vec::new();
    for from in ["1", "3", "5"] {
        let route = run
            .revision_route(&large.link_id, large_revision)
            .with_query(QueryName::PageSize, "2")
            .unwrap()
            .with_query(QueryName::FromBlockIndex, from)
            .unwrap();
        match run.raw(&route, None) {
            Ok(page) => paged.push(format!("{:?}", block_indexes(&page))),
            Err(error) => match failure_of(&error) {
                Some(failure) => {
                    paged.push(format!("refused: {}", describe_failure(failure, None)));
                }
                None => stop_on_request_error("revision paged by 2", &error, client.refreshes()),
            },
        }
    }
    notes.fact("pages of PageSize=2 from 1, 3, 5", paged.join(", "));
    let history = run.revisions("raw history", &large.link_id);
    assert_eq!(history.len(), 1, "STOP (history of a new file)");
    let list_route = run.route(Method::Get, &format!("files/{}/revisions", large.link_id));
    let list = run.raw_ok("raw revision list", &list_route, None);
    notes
        .shapes
        .push(("revision list", shape_of(&list, "revisions")));

    // 3. A new revision, read back; then a second upload from the same expected revision.
    let (target, first_bytes) = &files[3];
    let first = target.revision.clone().unwrap();
    let second_bytes = content(UPLOAD_BLOCK_SIZE + 100, 200);
    let started_revision = Instant::now();
    let second = run
        .drive
        .upload_revision(
            target,
            here,
            &first,
            &mut &second_bytes[..],
            ByteCount::new(second_bytes.len() as u64),
            Some(run.mtime()),
        )
        .unwrap_or_else(|error| panic!("STOP (new revision): {error}"));
    notes.note(&format!(
        "new revision of size-{}.bin ({} bytes): {}",
        first_bytes.len(),
        second_bytes.len(),
        rate(second_bytes.len(), started_revision.elapsed())
    ));
    let target_now = run
        .wait_listed(
            &mut notes,
            "the new revision listed",
            here,
            &target.link_id,
            Some(&second.revision_id),
        )
        .into_node();
    run.download(
        &mut notes,
        &target_now,
        here,
        &second_bytes,
        "the new revision",
    );
    run.expect_history(
        "history after the new revision",
        &target.link_id,
        &[
            (&first, RevisionState::Obsolete),
            (&second.revision_id, RevisionState::Active),
        ],
    );

    let conflict_bytes = content(1_000, 300);
    match run.drive.upload_revision(
        target,
        here,
        &first,
        &mut &conflict_bytes[..],
        ByteCount::new(conflict_bytes.len() as u64),
        Some(run.mtime()),
    ) {
        Err(UploadRevisionError::Seen(UploadRevisionSeenError::RevisionChanged { current }))
            if current.as_ref() == Some(&second.revision_id) =>
        {
            notes.note("second upload from the same expected revision: refused (RevisionChanged)");
        }
        other => panic!("STOP (second upload from the same revision): {other:?}"),
    }
    run.expect_history(
        "history after the refused upload",
        &target.link_id,
        &[
            (&first, RevisionState::Obsolete),
            (&second.revision_id, RevisionState::Active),
        ],
    );

    // 4. What the server itself answers to a stale `CurrentRevisionID` (pdrive's re-read never
    //    lets it go): it must refuse, or a sync from an old plan would overwrite a version.
    match run.open_revision_draft(&target.link_id, &first) {
        Ok(_) => panic!(
            "STOP (stale CurrentRevisionID): the server opened a draft on a superseded revision"
        ),
        Err(error) => match failure_of(&error) {
            Some(failure) => notes.fact(
                "draft revision on a stale CurrentRevisionID",
                describe_failure(failure, Some(&second.revision_id)),
            ),
            None => stop_on_request_error("stale CurrentRevisionID", &error, client.refreshes()),
        },
    }
    let drafts = run.expect_history(
        "history after the stale request",
        &target.link_id,
        &[
            (&first, RevisionState::Obsolete),
            (&second.revision_id, RevisionState::Active),
        ],
    );
    assert!(
        drafts.is_empty(),
        "STOP (stale CurrentRevisionID): a draft appeared"
    );

    // 5. A draft revision left open on purpose, as an interrupted run of this installation would
    //    leave it; the next upload must recognize it as ours, delete it, and succeed.
    let opened = run
        .open_revision_draft(&target.link_id, &second.revision_id)
        .unwrap_or_else(|error| {
            stop_on_request_error("opening a draft revision", &error, client.refreshes())
        });
    notes
        .shapes
        .push(("draft revision created", shape_of(&opened, "draft")));
    let opened: serde_json::Value = serde_json::from_slice(&opened).unwrap();
    let draft = RevisionId::new(opened["Revision"]["ID"].as_str().unwrap().to_owned()).unwrap();
    match run.raw(
        &run.revision_route(&target.link_id, &draft)
            .with_query(QueryName::PageSize, "1")
            .unwrap(),
        None,
    ) {
        Ok(body) => {
            notes
                .shapes
                .push(("draft revision read", shape_of(&body, "draft read")));
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            notes.fact(
                "GET of a draft revision",
                format!("answered, State {}", value["Revision"]["State"]),
            );
        }
        Err(error) => match failure_of(&error) {
            Some(failure) => notes.fact(
                "GET of a draft revision",
                format!("refused: {}", describe_failure(failure, None)),
            ),
            None => stop_on_request_error("reading the draft", &error, client.refreshes()),
        },
    }
    let listed_drafts = run.expect_history(
        "history with a draft open",
        &target.link_id,
        &[
            (&first, RevisionState::Obsolete),
            (&second.revision_id, RevisionState::Active),
        ],
    );
    notes.fact(
        "the revision list shows an open draft",
        match listed_drafts.as_slice() {
            [] => "no".to_owned(),
            [listed] if listed.revision_id == draft => format!(
                "yes, with our ClientUID: {}",
                listed.client_uid.as_deref() == Some(client.client_uid().as_str())
            ),
            other => format!("{} other draft(s)", other.len()),
        },
    );
    let verification = run.raw_ok(
        "verification data of the draft",
        &Route::new(
            Method::Get,
            &format!(
                "drive/v2/volumes/{}/links/{}/revisions/{draft}/verification",
                my_files.volume(),
                target.link_id
            ),
        )
        .unwrap(),
        None,
    );
    notes
        .shapes
        .push(("verification data", shape_of(&verification, "verification")));
    let verification: serde_json::Value = serde_json::from_slice(&verification).unwrap();
    let decode = |field: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(verification[field].as_str().unwrap_or(""))
            .unwrap_or_default()
    };
    let (code, key_packet) = (decode("VerificationCode"), decode("ContentKeyPacket"));
    notes.fact(
        "VerificationCode",
        format!(
            "{} bytes; the last 32 bytes of the ContentKeyPacket: {}",
            code.len(),
            key_packet.len() >= 32 && key_packet[key_packet.len() - 32..] == code[..]
        ),
    );

    let third_bytes = content(2 * UPLOAD_BLOCK_SIZE + 7, 400);
    let third = match run.drive.upload_revision(
        &target_now,
        here,
        &second.revision_id,
        &mut &third_bytes[..],
        ByteCount::new(third_bytes.len() as u64),
        Some(run.mtime()),
    ) {
        Ok(third) => {
            notes.fact(
                "upload over our own open draft revision",
                "the draft was deleted, the upload succeeded".to_owned(),
            );
            third
        }
        Err(
            error @ UploadRevisionError::Seen(UploadRevisionSeenError::DraftByOtherClient {
                ..
            }),
        ) => {
            panic!("STOP (upload over our open draft): not recognized as ours: {error}")
        }
        Err(error) => panic!("STOP (upload over our open draft): {error}"),
    };
    match run.raw(
        &run.revision_route(&target.link_id, &draft)
            .with_query(QueryName::PageSize, "1")
            .unwrap(),
        None,
    ) {
        Ok(body) => {
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            notes.fact(
                "GET of our deleted draft revision",
                format!("still answered, State {}", value["Revision"]["State"]),
            );
        }
        Err(error) => match failure_of(&error) {
            Some(failure) => notes.fact(
                "GET of our deleted draft revision",
                format!("refused: {}", describe_failure(failure, None)),
            ),
            None => stop_on_request_error("reading the deleted draft", &error, client.refreshes()),
        },
    }
    let target_now = run
        .wait_listed(
            &mut notes,
            "the third revision listed",
            here,
            &target.link_id,
            Some(&third.revision_id),
        )
        .into_node();
    run.download(
        &mut notes,
        &target_now,
        here,
        &third_bytes,
        "the third revision",
    );
    let drafts = run.expect_history(
        "history after the third revision",
        &target.link_id,
        &[
            (&first, RevisionState::Obsolete),
            (&second.revision_id, RevisionState::Obsolete),
            (&third.revision_id, RevisionState::Active),
        ],
    );
    assert!(drafts.is_empty(), "STOP (third revision): a draft is left");

    // 6. Sources that fail in their second block: nothing committed, our drafts deleted.
    let (block_file, block_bytes) = &files[2];
    let failing = content(UPLOAD_BLOCK_SIZE + 1_000, 500);
    match run.drive.upload_revision(
        block_file,
        here,
        block_file.revision.as_ref().unwrap(),
        &mut FailingSource {
            bytes: failing.clone(),
            position: 0,
            fail_after: UPLOAD_BLOCK_SIZE + 500,
        },
        ByteCount::new(failing.len() as u64),
        Some(run.mtime()),
    ) {
        Err(UploadRevisionError::Seen(UploadRevisionSeenError::Aborted {
            cause, draft, ..
        })) if matches!(*cause, AbortCause::Read(_)) => {
            notes.fact(
                "revision whose source fails in block 2",
                format!("aborted, draft: {draft:?}"),
            );
            assert!(
                matches!(draft, DraftCleanup::Deleted),
                "STOP (failing revision)"
            );
        }
        other => panic!("STOP (failing revision): {other:?}"),
    }
    let drafts = run.expect_history(
        "history after the failed revision",
        &block_file.link_id,
        &[(block_file.revision.as_ref().unwrap(), RevisionState::Active)],
    );
    assert!(drafts.is_empty(), "STOP (failed revision): a draft is left");
    let block_now = run
        .wait_listed(
            &mut notes,
            "the file unchanged",
            here,
            &block_file.link_id,
            block_file.revision.as_ref(),
        )
        .into_node();
    run.download(
        &mut notes,
        &block_now,
        here,
        block_bytes,
        "the file after the failed revision",
    );

    let interrupted = "interrupted.bin";
    let failing = content(2 * UPLOAD_BLOCK_SIZE, 600);
    let left = match run.drive.upload_new(
        here,
        &new_name(interrupted),
        &mut FailingSource {
            bytes: failing.clone(),
            position: 0,
            fail_after: UPLOAD_BLOCK_SIZE + 1_000_000,
        },
        ByteCount::new(failing.len() as u64),
        Some(run.mtime()),
    ) {
        Err(UploadError::Aborted {
            link_id,
            cause,
            draft,
        }) if matches!(*cause, AbortCause::Read(_)) => {
            notes.fact(
                "new file whose source fails in block 2",
                format!("aborted, draft: {draft:?}"),
            );
            assert!(
                matches!(draft, DraftCleanup::Deleted),
                "STOP (failing new file)"
            );
            link_id
        }
        other => panic!("STOP (failing new file): {other:?}"),
    };
    let body = serde_json::json!({ "LinkIDs": [left.as_str()] }).to_string();
    match run.raw(&run.route(Method::Post, "links"), Some(&body)) {
        Ok(body) => {
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            notes.fact(
                "POST links of our deleted draft",
                format!(
                    "answered with {} link(s)",
                    value["Links"].as_array().map_or(0, Vec::len)
                ),
            );
        }
        Err(error) => match failure_of(&error) {
            Some(failure) => notes.fact(
                "POST links of our deleted draft",
                format!("refused: {}", describe_failure(failure, None)),
            ),
            None => stop_on_request_error("links of the deleted draft", &error, client.refreshes()),
        },
    }
    assert!(
        run.list("after the failed upload", here)
            .iter()
            .all(|child| child.node().link_id != left),
        "STOP (failing new file): its draft is listed"
    );
    let retried = content(10, 700);
    let retried_node = run.upload(&mut notes, here, interrupted, &retried);
    run.download(
        &mut notes,
        &retried_node,
        here,
        &retried,
        "the name freed by the deleted draft",
    );

    // 7. For the manual check, in the web app: a short text in two versions, a picture, 10 MiB
    //    and its SHA-256.
    let mut manual_folder: Vec<ListedNode> = run
        .list("the test folder", tests)
        .into_iter()
        .filter(|child| {
            child.node().state == NodeState::Active
                && child
                    .node()
                    .name
                    .as_ref()
                    .is_ok_and(|name| name.as_str() == MANUAL_CHECK_FOLDER)
        })
        .collect();
    let manual_folder = match (manual_folder.pop(), manual_folder.len()) {
        (None, _) => {
            let created = run
                .drive
                .create_folder(tests, &new_name(MANUAL_CHECK_FOLDER))
                .unwrap_or_else(|error| panic!("STOP (create {MANUAL_CHECK_FOLDER}): {error}"));
            run.wait_listed(
                &mut notes,
                MANUAL_CHECK_FOLDER,
                tests,
                &created.node().link_id,
                None,
            )
        }
        (Some(found), 0) if found.folder().is_some() => found,
        (Some(_), _) => panic!("STOP ({MANUAL_CHECK_FOLDER}): not one folder"),
    };
    let created = run
        .drive
        .create_folder(manual_folder.folder().unwrap(), &new_name(&run_name))
        .unwrap_or_else(|error| panic!("STOP (create {MANUAL_CHECK_FOLDER}/{run_name}): {error}"));
    let manual_listed = run.wait_listed(
        &mut notes,
        "the folder for the manual check",
        manual_folder.folder().unwrap(),
        &created.node().link_id,
        None,
    );
    let manual = manual_listed.folder().unwrap();
    let text_v1 = format!(
        "Hello!\n\nThis file was uploaded by pdrive, the Proton Drive client for Linux, during the \
         run {run_name}.\nAccents: é è ê à ç ù œ — quotation marks « like these ».\n"
    )
    .into_bytes();
    let text = run.upload(&mut notes, manual, "hello.txt", &text_v1);
    let text_v2 = [
        text_v1.as_slice(),
        "\nVersion 2: this line was added by a new revision uploaded by pdrive; the version \
         history must show version 1, without this line.\n"
            .as_bytes(),
    ]
    .concat();
    let text_second = run
        .drive
        .upload_revision(
            &text,
            manual,
            text.revision.as_ref().unwrap(),
            &mut &text_v2[..],
            ByteCount::new(text_v2.len() as u64),
            Some(run.mtime()),
        )
        .unwrap_or_else(|error| panic!("STOP (hello.txt version 2): {error}"));
    let text_now = run
        .wait_listed(
            &mut notes,
            "hello.txt version 2",
            manual,
            &text.link_id,
            Some(&text_second.revision_id),
        )
        .into_node();
    run.download(
        &mut notes,
        &text_now,
        manual,
        &text_v2,
        "hello.txt version 2",
    );
    let picture = png();
    let picture_node = run.upload(&mut notes, manual, "image.png", &picture);
    run.download(&mut notes, &picture_node, manual, &picture, "image.png");
    let random = content(10 * 1_048_576, 800);
    let random_node = run.upload(&mut notes, manual, "random-10MiB.bin", &random);
    run.download(
        &mut notes,
        &random_node,
        manual,
        &random,
        "random-10MiB.bin",
    );
    let digest = sha256_hex(&random);
    let checksum = format!("{digest}  random-10MiB.bin\n").into_bytes();
    let checksum_node = run.upload(&mut notes, manual, "random-10MiB.bin.sha256", &checksum);
    run.download(
        &mut notes,
        &checksum_node,
        manual,
        &checksum,
        "random-10MiB.bin.sha256",
    );
    notes.note(&format!(
        "for the manual check: {TEST_FOLDER_NAME}/{MANUAL_CHECK_FOLDER}/{run_name}/: hello.txt ({} then {} bytes), \
         image.png ({} bytes, SHA-256 {}), random-10MiB.bin (SHA-256 {digest}), \
         random-10MiB.bin.sha256",
        text_v1.len(),
        text_v2.len(),
        picture.len(),
        sha256_hex(&picture),
    ));

    // 8. The run goes to the trash; the folder for the manual check stays.
    let outcomes = run
        .drive
        .trash(&[run_listed.node()])
        .unwrap_or_else(|error| panic!("STOP (trash {run_name}): {error}"));
    match outcomes.as_slice() {
        [(link_id, BatchOutcome::Done)] if *link_id == run_folder.node().link_id => {}
        other => panic!("STOP (trash {run_name}): {other:?}"),
    }
    let mut waits = LISTING_RETRIES.iter();
    while run.list("the run trashed", tests).iter().any(|child| {
        child.node().link_id == run_folder.node().link_id && child.node().state == NodeState::Active
    }) {
        let Some(wait) = waits.next() else {
            panic!("STOP (the run trashed): still listed")
        };
        notes.listing_retries += 1;
        std::thread::sleep(*wait);
    }
    notes.note(&format!("trashed {run_name}; {MANUAL_CHECK_FOLDER} stays"));
    let waits = notes.listing_retries;
    notes.note(&format!(
        "listing retries (write not visible yet): {waits}; refreshes: {}; time: {:.1} s",
        client.refreshes(),
        started.elapsed().as_secs_f64()
    ));
    notes
}

/// Like the real root: a few files, no folder.
fn reference_user() -> (FakeUser, KeyMaterial) {
    alice_with_drive_and_key(|drive| {
        let root = drive.root();
        for (index, name) in ["one.txt", "two.pdf", "three.key"].into_iter().enumerate() {
            drive
                .file(
                    &root,
                    name,
                    &FileSpec {
                        size: 10 * u64::try_from(index).unwrap(),
                        sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_owned(),
                        modification_time: "2026-11-01T10:00:00.000Z".to_owned(),
                    },
                )
                .unwrap();
        }
    })
}

fn rehearsal() -> (Notes, FakeProton, KeyMaterial) {
    let (user, address_key) = reference_user();
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let notes = scenario(&client);
    (notes, fake, address_key)
}

/// Fields of the session file, by name only, and its mode: the run must leave it whole.
fn session_file_fields(path: &std::path::Path) -> (Vec<String>, u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut fields: Vec<String> = document
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, value)| value.as_str().is_some_and(|text| !text.is_empty()))
        .map(|(name, _)| name.clone())
        .collect();
    fields.sort();
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    (fields, mode)
}

#[test]
#[ignore = "real Proton account: run by hand, once (see docs/DEVELOPER_GUIDE.md § Tests on a real account)"]
fn transfers_on_the_real_account() {
    let Some(path) = std::env::var_os("PDRIVE_LIVE_SESSION") else {
        panic!("PDRIVE_LIVE_SESSION must name the imported session file");
    };
    let path = std::path::PathBuf::from(path);
    // The rehearsal first: if the scenario fails against the fake, no real request is sent.
    let (reference, _fake, _) = rehearsal();

    let store = FileSessionStore::open(&path)
        .unwrap_or_else(|error| panic!("STOP: cannot open the session: {error}"));
    let client = AuthenticatedClient::new(
        ApiClient::new(ApiBase::production(), NetworkPolicy::PRODUCTION),
        Box::new(store),
    )
    .unwrap_or_else(|error| panic!("STOP: {error}"));
    let notes = scenario(&client);
    println!("{}", notes.text);
    for (what, real) in &notes.shapes {
        let Some((_, fake)) = reference.shapes.iter().find(|(name, _)| name == what) else {
            println!("shape of {what}: no reference");
            continue;
        };
        let differences = compare_shapes(real, fake);
        println!("shape of {what}: {} differences", differences.len());
        for difference in differences {
            println!("  {difference}");
        }
    }
    for (what, real) in &notes.facts {
        let fake = reference
            .facts
            .iter()
            .find(|(name, _)| name == what)
            .map_or("(none)", |(_, value)| value.as_str());
        let verdict = if fake == real { "same" } else { "DIFFERS" };
        println!("fact {what}: {verdict}\n  real: {real}\n  fake: {fake}");
    }
    let (fields, mode) = session_file_fields(&path);
    println!("session file after the run: mode {mode:o}, fields {fields:?}");
    for field in [
        "client_access_token",
        "client_refresh_token",
        "client_salted_key_pass",
        "client_uid",
        "pdrive_client_uid",
    ] {
        assert!(
            fields.iter().any(|name| name == field),
            "session file lost {field}"
        );
    }
    assert_eq!(mode, 0o600);
}

#[test]
fn rehearsal_against_the_fake_server() {
    let (notes, fake, address_key) = rehearsal();
    println!("{}", notes.text);
    let fact = |name: &str| {
        notes
            .facts
            .iter()
            .find(|(what, _)| *what == name)
            .map(|(_, value)| value.clone())
            .unwrap()
    };
    assert_eq!(
        fact("blocks listed with PageSize=10 (6 blocks)"),
        "[1, 2, 3, 4, 5, 6]"
    );
    assert_eq!(
        fact("pages of PageSize=2 from 1, 3, 5"),
        "[1, 2], [3, 4], [5, 6]"
    );
    assert_eq!(
        fact("draft revision on a stale CurrentRevisionID"),
        "HTTP 409 code 2511; details: link no, revision no, draft revision no, draft client no"
    );
    assert_eq!(
        fact("the revision list shows an open draft"),
        "yes, with our ClientUID: true"
    );
    assert_eq!(fact("GET of a draft revision"), "answered, State 0");
    assert!(fact("GET of our deleted draft revision").starts_with("refused: HTTP 422 code 2501"));
    assert_eq!(
        fact("revision whose source fails in block 2"),
        "aborted, draft: Deleted"
    );
    for name in [
        "links of our files",
        "revision with blocks",
        "revision list",
        "draft revision created",
        "draft revision read",
        "verification data",
    ] {
        assert!(notes.shapes.iter().any(|(what, _)| *what == name), "{name}");
    }

    // Everything written went into the test folder: one folder at the root, the test folder,
    // every other write below it.
    let drive = fake.drive().unwrap();
    let folders_at_root = drive
        .links
        .iter()
        .filter(|link| link.parent_link_id.as_deref() == Some(drive.root_link_id.as_str()))
        .filter(|link| link.folder.is_some())
        .count();
    assert_eq!(folders_at_root, 1);
    let run_in_trash = drive.links.iter().filter(|link| link.state == 2).count();
    assert_eq!(
        run_in_trash, 1,
        "the run folder, and only it, is in the trash"
    );
    let name_of = |link_id: &str| inspect_node(&drive, &address_key, link_id).unwrap().name;
    let manual = drive
        .links
        .iter()
        .find(|link| {
            link.folder.is_some()
                && link.state == 1
                && name_of(&link.link_id) == MANUAL_CHECK_FOLDER
        })
        .unwrap();
    // What the manual check will open, read by an independent implementation: names, media types
    // the web app previews, and the content.
    let run = drive
        .links
        .iter()
        .find(|link| link.parent_link_id.as_deref() == Some(manual.link_id.as_str()))
        .unwrap();
    let mut seen: Vec<(String, String, usize)> = drive
        .links
        .iter()
        .filter(|link| link.parent_link_id.as_deref() == Some(run.link_id.as_str()))
        .map(|link| {
            let inspected = inspect_file(&drive, &address_key, &link.link_id).unwrap();
            assert_eq!(
                inspected.manifest_signature,
                fake_proton::SignatureCheck::Valid
            );
            (
                inspected.node.name,
                link.file.as_ref().unwrap().media_type.clone(),
                inspected.content.len(),
            )
        })
        .collect();
    seen.sort();
    let names: Vec<(&str, &str)> = seen
        .iter()
        .map(|(name, media_type, _)| (name.as_str(), media_type.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("hello.txt", "text/plain"),
            ("image.png", "image/png"),
            ("random-10MiB.bin", "application/octet-stream"),
            ("random-10MiB.bin.sha256", "application/octet-stream"),
        ]
    );
    let text = drive
        .links
        .iter()
        .filter(|link| link.parent_link_id.as_deref() == Some(run.link_id.as_str()))
        .find(|link| name_of(&link.link_id) == "hello.txt")
        .unwrap();
    assert_eq!(text.file.as_ref().unwrap().obsolete_revisions.len(), 1);
}

#[test]
fn the_test_picture_is_a_valid_png() {
    let picture = png();
    assert_eq!(&picture[..8], b"\x89PNG\r\n\x1a\n");
    // IHDR right after the signature, 13 bytes, with a CRC that matches.
    assert_eq!(&picture[8..16], b"\x00\x00\x00\x0dIHDR");
    let crc = u32::from_be_bytes(picture[29..33].try_into().unwrap());
    assert_eq!(crc, crc32(&picture[12..29]));
    assert!(picture.ends_with(b"IEND\xae\x42\x60\x82"));
    // CRC-32 check value (ITU-T V.42).
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[test]
fn a_failing_source_gives_its_bytes_then_an_error() {
    let mut source = FailingSource {
        bytes: vec![7; 10],
        position: 0,
        fail_after: 6,
    };
    let mut buffer = [0; 4];
    assert_eq!(source.read(&mut buffer).unwrap(), 4);
    assert_eq!(source.read(&mut buffer).unwrap(), 2);
    assert!(source.read(&mut buffer).is_err());
}
