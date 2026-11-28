//! Real-account test of the metadata writes, inside the sandbox.
//!
//! Ignored by default, never run by `gate.sh`. Rules: `BRIEF.md`, section « Essais sur le vrai
//! compte de Louis ». Run once per ticket, by hand:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive-proton --test live_metadata -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! What it does: lists the root of "My files" (names decrypted, never printed) to find
//! `proton-drive-linux-tests/` by its exact name, creates it if it is not there (the one write
//! outside the sandbox), then, through a `DriveClient` sandboxed on its ID: creates
//! `run-<UTC time>/a`, renames `a` to `b`, creates `c`, moves `b` into `c`, trashes `c`,
//! restores it, and trashes `run-<UTC time>` (the test folder itself stays). Each step is
//! checked by listing again. Only pdrive's own folders are named in the report; no file content
//! is ever requested.
//!
//! The same scenario runs against the fake server in the gate (`rehearsal_…`) first, so that
//! the one real run is not wasted on a bug of the test itself.

#![cfg(test)]

mod common;

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use common::{
    Shape, alice_with_drive, compare_shapes, fast_policy, memory_client, shape_of,
    stop_on_request_error,
};
use fake_proton::{FakeProton, FakeUser, FileSpec};
use pdrive_proton::account::{
    FetchUserInfoError, UnlockAccountKeysError, fetch_user_info, unlock_account_keys,
};
use pdrive_proton::api::{ApiBase, ApiClient, Method, NetworkPolicy, Route};
use pdrive_proton::drive::{
    BatchOutcome, DriveClient, ListFolderError, ListedNode, MyFiles, NewName, NodeKind, NodeState,
    OpenMyFilesError, RemoteNode, UnlockedFolder, create_test_folder, list_folder, open_my_files,
};
use pdrive_proton::ids::LinkId;
use pdrive_proton::sandbox::{Sandbox, TEST_FOLDER_NAME};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore};

/// Waits before listing again when a write is not visible yet: Drive may answer a write before
/// its listing shows it (B118, note 12 § 4.3). The retries are counted in the report.
const LISTING_RETRIES: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(3),
];

struct Scenario<'a> {
    client: &'a AuthenticatedClient,
    report: String,
    listing_retries: usize,
}

impl Scenario<'_> {
    fn note(&mut self, line: &str) {
        writeln!(self.report, "{line}").unwrap();
    }

    fn list(
        &self,
        step: &str,
        account: &pdrive_proton::account::AccountKeys,
        my_files: &MyFiles,
        folder: &UnlockedFolder,
    ) -> Vec<ListedNode> {
        match list_folder(self.client, account, my_files, folder) {
            Ok(children) => children,
            Err(ListFolderError::Request(error)) => {
                stop_on_request_error(step, &error, self.client.refreshes())
            }
            Err(error) => panic!("STOP ({step}): {error}"),
        }
    }

    /// Lists `folder` until `link_id` is among its active children, within
    /// [`LISTING_RETRIES`]; returns it.
    fn wait_listed(
        &mut self,
        step: &str,
        account: &pdrive_proton::account::AccountKeys,
        my_files: &MyFiles,
        folder: &UnlockedFolder,
        link_id: &LinkId,
    ) -> ListedNode {
        let mut waits = LISTING_RETRIES.iter();
        loop {
            let found = self
                .list(step, account, my_files, folder)
                .into_iter()
                .find(|child| {
                    &child.node().link_id == link_id && child.node().state == NodeState::Active
                });
            if let Some(found) = found {
                assert_signed(step, found.node());
                return found;
            }
            let Some(wait) = waits.next() else {
                panic!("STOP ({step}): not listed")
            };
            self.listing_retries += 1;
            std::thread::sleep(*wait);
        }
    }

    /// Lists `folder` until `link_id` is no longer among its active children.
    fn wait_gone(
        &mut self,
        step: &str,
        account: &pdrive_proton::account::AccountKeys,
        my_files: &MyFiles,
        folder: &UnlockedFolder,
        link_id: &LinkId,
    ) {
        let mut waits = LISTING_RETRIES.iter();
        loop {
            let still = self
                .list(step, account, my_files, folder)
                .iter()
                .any(|child| {
                    &child.node().link_id == link_id && child.node().state == NodeState::Active
                });
            if !still {
                return;
            }
            let Some(wait) = waits.next() else {
                panic!("STOP ({step}): still listed as active")
            };
            self.listing_retries += 1;
            std::thread::sleep(*wait);
        }
    }

    /// Lists `folder` until `expected` (names of its active children, sorted) shows, within
    /// [`LISTING_RETRIES`]; returns the children.
    fn expect_children(
        &mut self,
        step: &str,
        account: &pdrive_proton::account::AccountKeys,
        my_files: &MyFiles,
        folder: &UnlockedFolder,
        expected: &[&str],
    ) -> Vec<ListedNode> {
        let mut waits = LISTING_RETRIES.iter();
        loop {
            let children = self.list(step, account, my_files, folder);
            let mut active: Vec<String> = children
                .iter()
                .filter(|child| child.node().state == NodeState::Active)
                .map(|child| match &child.node().name {
                    Ok(name) => name.as_str().to_owned(),
                    Err(error) => panic!("STOP ({step}): a name of ours is unreadable: {error}"),
                })
                .collect();
            active.sort();
            if active == expected {
                for child in &children {
                    assert_signed(step, child.node());
                }
                return children;
            }
            let Some(wait) = waits.next() else {
                panic!("STOP ({step}): listed {active:?}, expected {expected:?}")
            };
            self.listing_retries += 1;
            std::thread::sleep(*wait);
        }
    }
}

fn assert_signed(step: &str, node: &RemoteNode) {
    assert!(
        node.is_readable(),
        "STOP ({step}): a node of ours is unreadable: {node:?}"
    );
    assert_eq!(
        node.signatures.first_problem(),
        None,
        "STOP ({step}): a signature of ours does not verify"
    );
}

fn new_name(text: &str) -> NewName {
    NewName::new(text.to_owned()).unwrap()
}

/// `run-20261128T031500Z`, from the server's clock.
fn run_name(client: &AuthenticatedClient) -> String {
    let seconds = i64::try_from(client.api().server_time().unwrap().unix_seconds()).unwrap();
    let (days, second) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to civil date (Howard Hinnant's algorithm), for a readable folder name.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "run-{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second / 3_600,
        second / 60 % 60,
        second % 60
    )
}

/// Raw `POST links` of our own nodes, as a shape (field names and types only).
fn links_shape(
    client: &AuthenticatedClient,
    my_files: &MyFiles,
    ids: &[&LinkId],
    step: &str,
) -> Shape {
    let route = Route::new(
        Method::Post,
        &format!("drive/v2/volumes/{}/links", my_files.volume()),
    )
    .unwrap();
    let body =
        serde_json::json!({ "LinkIDs": ids.iter().map(|id| id.as_str()).collect::<Vec<_>>() });
    match client.request(&route, Some(body.to_string().as_bytes())) {
        Ok(response) => shape_of(&response, step),
        Err(error) => stop_on_request_error(step, &error, client.refreshes()),
    }
}

fn done(step: &str, outcomes: &[(LinkId, BatchOutcome)], expected: &LinkId) {
    match outcomes {
        [(link_id, BatchOutcome::Done)] if link_id == expected => {}
        other => panic!("STOP ({step}): {other:?}"),
    }
}

/// What the scenario learned.
struct Report {
    text: String,
    /// Shapes of the raw re-reads: our folders while active, and one of them in the trash.
    folders: Shape,
    trashed: Shape,
    created_test_folder: bool,
}

/// The whole scenario; panics with `STOP (step)` on the first surprise, without sending
/// anything more.
fn scenario(client: &AuthenticatedClient) -> Report {
    let started = Instant::now();
    let mut scenario = Scenario {
        client,
        report: String::new(),
        listing_retries: 0,
    };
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

    // The test folder, by exact name, the only time it is found by name.
    let root_children = scenario.list("listing the root", &account, &my_files, my_files.root());
    let mut candidates: Vec<ListedNode> = root_children
        .into_iter()
        .filter(|child| {
            child
                .node()
                .name
                .as_ref()
                .is_ok_and(|name| name.as_str() == TEST_FOLDER_NAME)
        })
        .collect();
    let (test_folder, created_test_folder) = match (candidates.pop(), candidates.len()) {
        (None, _) => {
            let created = create_test_folder(client, &account, &my_files)
                .unwrap_or_else(|error| panic!("STOP (creating the test folder): {error}"));
            scenario.note("test folder: absent, created at the root");
            (created, true)
        }
        (Some(found), 0)
            if found.node().kind == NodeKind::Folder
                && found.node().state == NodeState::Active
                && found.folder().is_some() =>
        {
            scenario.note("test folder: already there");
            (found, false)
        }
        (Some(_), others) => panic!(
            "STOP (test folder): {} node(s) named {TEST_FOLDER_NAME}, not one active folder",
            others + 1
        ),
    };
    assert_signed("test folder", test_folder.node());
    let tests = test_folder.folder().unwrap();
    let drive = DriveClient::new(
        client,
        &account,
        &my_files,
        Sandbox::TestFolder(test_folder.node().link_id.clone()),
    );
    let root = my_files.root();
    scenario.wait_listed(
        "the test folder at the root",
        &account,
        &my_files,
        root,
        &test_folder.node().link_id,
    );

    let run = run_name(client);
    let run_folder = drive
        .create_folder(tests, &new_name(&run))
        .unwrap_or_else(|error| panic!("STOP (create {run}): {error}"));
    scenario.note(&format!("created {TEST_FOLDER_NAME}/{run}"));
    let run_listed = scenario.wait_listed(
        "the run in the test folder",
        &account,
        &my_files,
        tests,
        &run_folder.node().link_id,
    );
    let run_unlocked = run_listed.folder().unwrap();

    let a = drive
        .create_folder(run_unlocked, &new_name("a"))
        .unwrap_or_else(|error| panic!("STOP (create a): {error}"));
    scenario.expect_children(
        "after creating a",
        &account,
        &my_files,
        run_unlocked,
        &["a"],
    );
    scenario.note("created a");

    let b = drive
        .rename(a.node(), run_unlocked, &new_name("b"))
        .unwrap_or_else(|error| panic!("STOP (rename a to b): {error}"));
    scenario.expect_children("after renaming", &account, &my_files, run_unlocked, &["b"]);
    scenario.note("renamed a to b");

    let c = drive
        .create_folder(run_unlocked, &new_name("c"))
        .unwrap_or_else(|error| panic!("STOP (create c): {error}"));
    scenario.expect_children(
        "after creating c",
        &account,
        &my_files,
        run_unlocked,
        &["b", "c"],
    );
    scenario.note("created c");

    let moved = drive
        .move_node(b.node(), run_unlocked, c.folder().unwrap(), &new_name("b"))
        .unwrap_or_else(|error| panic!("STOP (move b into c): {error}"));
    scenario.expect_children(
        "after the move (run)",
        &account,
        &my_files,
        run_unlocked,
        &["c"],
    );
    scenario.expect_children(
        "after the move (c)",
        &account,
        &my_files,
        c.folder().unwrap(),
        &["b"],
    );
    scenario.note("moved b into c");
    let folders = links_shape(
        client,
        &my_files,
        &[
            &run_folder.node().link_id,
            &c.node().link_id,
            &moved.node().link_id,
        ],
        "raw links of our folders",
    );

    let outcomes = drive
        .trash(&[c.node()])
        .unwrap_or_else(|error| panic!("STOP (trash c): {error}"));
    done("trash c", &outcomes, &c.node().link_id);
    let listed =
        scenario.expect_children("after trashing c", &account, &my_files, run_unlocked, &[]);
    let trashed_listed = listed
        .iter()
        .any(|child| child.node().link_id == c.node().link_id);
    scenario.note(&format!(
        "trashed c; the listing of its folder {} it (state Trashed)",
        if trashed_listed {
            "still shows"
        } else {
            "no longer shows"
        }
    ));
    let trashed = links_shape(
        client,
        &my_files,
        &[&c.node().link_id],
        "raw links of trashed c",
    );

    let in_trash = RemoteNode {
        state: NodeState::Trashed,
        ..c.node().clone()
    };
    let outcomes = drive
        .restore(&[&in_trash])
        .unwrap_or_else(|error| panic!("STOP (restore c): {error}"));
    done("restore c", &outcomes, &c.node().link_id);
    scenario.expect_children(
        "after restoring c",
        &account,
        &my_files,
        run_unlocked,
        &["c"],
    );
    scenario.expect_children(
        "inside restored c",
        &account,
        &my_files,
        c.folder().unwrap(),
        &["b"],
    );
    scenario.note("restored c, with b inside");

    let outcomes = drive
        .trash(&[run_listed.node()])
        .unwrap_or_else(|error| panic!("STOP (trash {run}): {error}"));
    done("trash run", &outcomes, &run_folder.node().link_id);
    scenario.wait_gone(
        "the run trashed",
        &account,
        &my_files,
        tests,
        &run_folder.node().link_id,
    );
    scenario.note(&format!("trashed {run}; {TEST_FOLDER_NAME} stays"));
    let retries = scenario.listing_retries;
    scenario.note(&format!(
        "listing retries (write not visible yet): {retries}; refreshes: {}; time: {:.1} s",
        client.refreshes(),
        started.elapsed().as_secs_f64()
    ));
    Report {
        text: scenario.report,
        folders,
        trashed,
        created_test_folder,
    }
}

/// Like the real root: a few files, no folder, no test folder.
fn reference_user() -> FakeUser {
    alice_with_drive(|drive| {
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

fn rehearsal() -> (Report, FakeProton) {
    let fake = FakeProton::start(reference_user()).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    let report = scenario(&client);
    (report, fake)
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn metadata_writes_on_the_real_account() {
    let Some(path) = std::env::var_os("PDRIVE_LIVE_SESSION") else {
        panic!("PDRIVE_LIVE_SESSION must name the imported session file");
    };
    // The rehearsal first: if the scenario fails against the fake, no real request is sent.
    let (reference, _fake) = rehearsal();

    let store = FileSessionStore::open(path)
        .unwrap_or_else(|error| panic!("STOP: cannot open the session: {error}"));
    let client = AuthenticatedClient::new(
        ApiClient::new(ApiBase::production(), NetworkPolicy::PRODUCTION),
        Box::new(store),
    )
    .unwrap_or_else(|error| panic!("STOP: {error}"));
    let report = scenario(&client);
    println!("{}", report.text);
    for (what, real, fake) in [
        ("our folders", &report.folders, &reference.folders),
        ("trashed folder", &report.trashed, &reference.trashed),
    ] {
        let differences = compare_shapes(real, fake);
        println!("shape of links ({what}): {} differences", differences.len());
        for difference in differences {
            println!("  {difference}");
        }
    }
}

#[test]
fn rehearsal_against_the_fake_server() {
    let (report, fake) = rehearsal();
    println!("{}", report.text);
    assert!(report.created_test_folder);
    assert!(report.folders.contains_key("Links[].Folder.NodeHashKey"));
    assert!(report.trashed.contains_key("Links[].Link.TrashTime"));
    // Second run on the same account: the test folder is found, not created again, and the
    // first run's folder is in the trash.
    let (client, _, _) = memory_client(&fake, fast_policy());
    let again = scenario(&client);
    assert!(!again.created_test_folder);
    let drive = fake.drive().unwrap();
    let test_folders = drive
        .links
        .iter()
        .filter(|link| {
            link.parent_link_id.as_deref() == Some(drive.root_link_id.as_str())
                && link.folder.is_some()
        })
        .count();
    assert_eq!(
        test_folders, 1,
        "exactly one folder at the root: the test folder"
    );
    let runs_in_trash = drive.links.iter().filter(|link| link.state == 2).count();
    assert_eq!(runs_in_trash, 2, "both runs end in the trash");
    // Nothing was ever written outside the test folder but the test folder itself.
    let writes_at_root = fake
        .requests()
        .iter()
        .filter(|request| request.method == "POST" && request.path.ends_with("/folders"))
        .filter(|request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            body["ParentLinkID"] == drive.root_link_id.as_str()
        })
        .count();
    assert_eq!(writes_at_root, 1);
}
