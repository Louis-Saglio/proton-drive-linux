//! Real-account test (read-only): identity, keys, bootstrap of "My files" and listing of its root.
//!
//! The live test is ignored by default and never run by `gate.sh`. Rules: `BRIEF.md`, section
//! « Essais sur le vrai compte de Louis ». Run once per ticket, by hand:
//!
//! ```text
//! cargo --config 'env.PDRIVE_LIVE_SESSION="/path/to/live-session.json"' \
//!     test -p pdrive-proton --test live_read -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! What it reads: metadata only (`core/v4/users`, `core/v4/addresses`, `drive/v2/shares/my-files`,
//! `folders/{root}/children`, `volumes/{id}/links`). No file content is ever requested. Names are
//! decrypted (the listing does it) but never printed: the report gives counts, kinds, states and
//! the *shape* of each response (field names and JSON types, never values), compared with the
//! fake server's, so that every difference can become a rule of the fake server.
//!
//! The same report also runs against the fake server, in the gate (`rehearsal_…`): the live run
//! happens once per ticket and must not be wasted on a bug of the test itself.

// Makes the helpers below test code for clippy's `allow-panic-in-tests`, like the tests.
#![cfg(test)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Instant;

use common::{alice_with_drive, fast_policy, memory_client};
use fake_proton::{FakeProton, FakeUser, FileSpec};
use pdrive_proton::account::{
    FetchUserInfoError, UnlockAccountKeysError, fetch_user_info, unlock_account_keys,
};
use pdrive_proton::api::{
    ApiBase, ApiClient, ApiCode, Method, NetworkPolicy, QueryName, Route, SendError,
};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    ListFolderError, ListedNode, MyFiles, NodeKind, NodeState, OpenMyFilesError, RemoteNode,
    list_folder, open_my_files,
};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore, RequestError};

/// The folder the real tests may write in (ticket 005 creates it; this one only looks).
const SANDBOX: &str = "proton-drive-linux-tests";

fn stop_on_request_error(step: &str, error: &RequestError, refreshes: u32) -> ! {
    match error {
        RequestError::SessionExpired => {
            panic!(
                "STOP ({step}): 401 after the refresh, or refresh refused (refreshes: {refreshes})"
            )
        }
        RequestError::Send(SendError::Api { failure, .. })
        | RequestError::RefreshUnavailable(SendError::Api { failure, .. })
            if failure.code == Some(ApiCode::HumanVerificationRequired) =>
        {
            panic!("STOP ({step}): human verification required (9001): {failure}")
        }
        other => panic!("STOP ({step}): unexpected answer (refreshes: {refreshes}): {other}"),
    }
}

// ----- Shapes of responses: field names and JSON types, never values -----

/// For each path in a JSON document (`Link.Name`, `Links[].File.ActiveRevision`), the JSON types
/// seen there. Arrays merge their elements, so the shape of a batch covers files and folders.
type Shape = BTreeMap<String, BTreeSet<&'static str>>;

fn json_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        serde_json::Value::Number(_) => "float",
        serde_json::Value::String(text) if text.is_empty() => "empty string",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(items) if items.is_empty() => "empty array",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn record_shape(value: &serde_json::Value, path: &str, shape: &mut Shape) {
    shape
        .entry(path.to_owned())
        .or_default()
        .insert(json_type(value));
    match value {
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                let child = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                record_shape(field, &child, shape);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                record_shape(item, &format!("{path}[]"), shape);
            }
        }
        _ => {}
    }
}

fn shape_of(body: &[u8], step: &str) -> Shape {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_else(|error| {
        panic!(
            "STOP ({step}): the response is not JSON (line {})",
            error.line()
        )
    });
    let mut shape = Shape::new();
    record_shape(&value, "", &mut shape);
    shape
}

/// Differences between the real server's shape and the fake's, one line each.
fn compare_shapes(real: &Shape, fake: &Shape) -> Vec<String> {
    let mut differences = Vec::new();
    for (path, types) in real {
        match fake.get(path) {
            None => differences.push(format!("only real: {path} ({})", joined(types))),
            Some(fake_types) if fake_types != types => differences.push(format!(
                "types differ: {path}: real {} / fake {}",
                joined(types),
                joined(fake_types)
            )),
            Some(_) => {}
        }
    }
    for (path, types) in fake {
        if !real.contains_key(path) {
            differences.push(format!("only fake: {path} ({})", joined(types)));
        }
    }
    differences
}

fn joined(types: &BTreeSet<&'static str>) -> String {
    types.iter().copied().collect::<Vec<_>>().join("|")
}

/// Raw responses of the three Drive read routes, as shapes, plus what the raw children page says.
struct Probe {
    my_files: Shape,
    children: Shape,
    links: Shape,
    /// `Code` of each route, in the order my-files, children, links.
    codes: Vec<Option<i64>>,
    child_ids: Vec<String>,
    more: Option<bool>,
}

fn code_of(body: &[u8]) -> Option<i64> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("Code").and_then(serde_json::Value::as_i64))
}

fn request(
    client: &AuthenticatedClient,
    route: &Route,
    body: Option<&[u8]>,
    step: &str,
) -> Vec<u8> {
    client
        .request(route, body)
        .unwrap_or_else(|error| stop_on_request_error(step, &error, client.refreshes()))
}

fn probe(client: &AuthenticatedClient, my_files: &MyFiles) -> Probe {
    let volume = my_files.volume();
    let root = my_files.root().link_id();
    let my_files_body = request(
        client,
        &Route::new(Method::Get, "drive/v2/shares/my-files").unwrap(),
        None,
        "raw my-files",
    );
    let children_body = request(
        client,
        &Route::new(
            Method::Get,
            &format!("drive/v2/volumes/{volume}/folders/{root}/children"),
        )
        .unwrap(),
        None,
        "raw children",
    );
    let page: serde_json::Value = serde_json::from_slice(&children_body).unwrap();
    let child_ids: Vec<String> = page
        .get("LinkIDs")
        .and_then(serde_json::Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let more = page.get("More").and_then(serde_json::Value::as_bool);
    // Only IDs the server just listed, as the client does; an empty batch is never sent.
    let batch: Vec<&str> = child_ids.iter().take(100).map(String::as_str).collect();
    let links_body = if batch.is_empty() {
        None
    } else {
        Some(request(
            client,
            &Route::new(Method::Post, &format!("drive/v2/volumes/{volume}/links")).unwrap(),
            Some(&serde_json::to_vec(&serde_json::json!({ "LinkIDs": batch })).unwrap()),
            "raw links",
        ))
    };
    Probe {
        codes: vec![
            code_of(&my_files_body),
            code_of(&children_body),
            links_body.as_deref().and_then(code_of),
        ],
        my_files: shape_of(&my_files_body, "raw my-files"),
        children: shape_of(&children_body, "raw children"),
        links: links_body
            .as_deref()
            .map(|body| shape_of(body, "raw links"))
            .unwrap_or_default(),
        child_ids,
        more,
    }
}

/// How the server reads an `AnchorID` the client chose (the first child): the fake treats it
/// as "after this ID, in listing order".
#[derive(Debug, PartialEq, Eq)]
enum AnchorOutcome {
    /// Fewer than two children: nothing to learn.
    NotTried,
    /// The page starts right after the anchor, as the fake does.
    Exclusive,
    /// The page starts with the anchor itself.
    Inclusive,
    /// Accepted, but the page is neither (another order, or another meaning).
    Other { returned: usize },
    /// Refused: the code (or HTTP status) of the answer.
    Refused(String),
}

/// Last request of the test: if the server refuses the anchor, nothing else is sent after it.
fn probe_anchor(
    client: &AuthenticatedClient,
    my_files: &MyFiles,
    child_ids: &[String],
) -> AnchorOutcome {
    let Some(first) = child_ids.first() else {
        return AnchorOutcome::NotTried;
    };
    if child_ids.len() < 2 {
        return AnchorOutcome::NotTried;
    }
    let route = Route::new(
        Method::Get,
        &format!(
            "drive/v2/volumes/{}/folders/{}/children",
            my_files.volume(),
            my_files.root().link_id()
        ),
    )
    .unwrap()
    .with_query(QueryName::AnchorId, first)
    .unwrap();
    let body = match client.request(&route, None) {
        Ok(body) => body,
        Err(RequestError::Send(SendError::Api { failure, .. })) => {
            return AnchorOutcome::Refused(format!(
                "HTTP {}, code {:?}",
                failure.status, failure.code
            ));
        }
        Err(error) => stop_on_request_error("children with AnchorID", &error, client.refreshes()),
    };
    let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let returned: Vec<&str> = page
        .get("LinkIDs")
        .and_then(serde_json::Value::as_array)
        .map(|ids| ids.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let ids: Vec<&str> = child_ids.iter().map(String::as_str).collect();
    if returned == ids[1..] {
        AnchorOutcome::Exclusive
    } else if returned == ids {
        AnchorOutcome::Inclusive
    } else {
        AnchorOutcome::Other {
            returned: returned.len(),
        }
    }
}

// ----- Counts of the typed listing -----

#[derive(Debug, Default)]
struct SignatureCounts {
    valid: usize,
    invalid: usize,
    not_signed: usize,
    no_key: usize,
    absent: usize,
}

impl SignatureCounts {
    fn add(&mut self, result: Option<VerificationResult>) {
        match result {
            Some(VerificationResult::Valid) => self.valid += 1,
            Some(VerificationResult::Invalid) => self.invalid += 1,
            Some(VerificationResult::NotSigned) => self.not_signed += 1,
            Some(VerificationResult::NoKey) => self.no_key += 1,
            None => self.absent += 1,
        }
    }
}

#[derive(Debug, Default)]
struct ListingCounts {
    folders: usize,
    files: usize,
    active: usize,
    drafts: usize,
    trashed: usize,
    name_errors: usize,
    key_errors: usize,
    attribute_errors: usize,
    hash_key_missing: usize,
    hash_key_errors: usize,
    active_files: usize,
    active_files_with_revision: usize,
    sizes_known: usize,
    sha1_known: usize,
    times_known: usize,
    key_signatures: SignatureCounts,
    name_signatures: SignatureCounts,
    hash_key_signatures: SignatureCounts,
    attribute_signatures: SignatureCounts,
}

fn count(nodes: &[ListedNode]) -> ListingCounts {
    let mut counts = ListingCounts::default();
    for listed in nodes {
        let node: &RemoteNode = listed.node();
        match node.kind {
            NodeKind::Folder => counts.folders += 1,
            NodeKind::File => counts.files += 1,
        }
        match node.state {
            NodeState::Active => counts.active += 1,
            NodeState::Draft => counts.drafts += 1,
            NodeState::Trashed => counts.trashed += 1,
        }
        counts.name_errors += usize::from(node.name.is_err());
        counts.key_errors += usize::from(node.node_key.is_err());
        counts.attribute_errors += usize::from(node.attributes.is_err());
        if node.kind == NodeKind::Folder {
            match listed.folder().map(|folder| folder.hash_key()) {
                Some(Ok(_)) | None => {}
                Some(Err(pdrive_proton::drive::HashKeyError::Missing)) => {
                    counts.hash_key_missing += 1;
                }
                Some(Err(_)) => counts.hash_key_errors += 1,
            }
        }
        if node.kind == NodeKind::File && node.state == NodeState::Active {
            counts.active_files += 1;
            counts.active_files_with_revision += usize::from(node.revision.is_some());
            if let Ok(attributes) = &node.attributes {
                counts.sizes_known += usize::from(attributes.size.is_some());
                counts.sha1_known += usize::from(attributes.sha1.is_some());
                counts.times_known += usize::from(attributes.modification_time.is_some());
            }
        }
        counts.key_signatures.add(node.signatures.node_key);
        counts.name_signatures.add(node.signatures.name);
        counts.hash_key_signatures.add(node.signatures.hash_key);
        counts.attribute_signatures.add(node.signatures.attributes);
    }
    counts
}

/// Where the sandbox folder stands, by exact name among the root's children.
#[derive(Debug, PartialEq, Eq)]
enum Sandbox {
    Absent,
    ActiveFolder,
    /// A node of that name exists but is not an active folder: the sandbox cannot be created
    /// there without a decision.
    Other {
        kind: NodeKind,
        state: NodeState,
    },
    Several,
}

fn find_sandbox(nodes: &[ListedNode]) -> Sandbox {
    let named: Vec<&RemoteNode> = nodes
        .iter()
        .map(ListedNode::node)
        .filter(|node| {
            node.name
                .as_ref()
                .is_ok_and(|name| name.as_str() == SANDBOX)
        })
        .collect();
    match named.as_slice() {
        [] => Sandbox::Absent,
        [node] if node.kind == NodeKind::Folder && node.state == NodeState::Active => {
            Sandbox::ActiveFolder
        }
        [node] => Sandbox::Other {
            kind: node.kind,
            state: node.state,
        },
        _ => Sandbox::Several,
    }
}

/// Shape of the identifiers the server sent (lengths and padding), never their value.
fn describe_ids(ids: &[String]) -> String {
    let lengths: BTreeSet<usize> = ids.iter().map(String::len).collect();
    let padded = ids.iter().filter(|id| id.ends_with('=')).count();
    format!(
        "{} ids, lengths {lengths:?}, {padded} ending with `=`",
        ids.len()
    )
}

/// Everything the test learns, printed at the end.
struct Report {
    text: String,
    counts: ListingCounts,
    sandbox: Sandbox,
    probe: Probe,
    anchor: AnchorOutcome,
}

/// The whole read-only chain, then the raw probes; panics with `STOP (step)` on the first
/// failure, without sending anything more.
fn read_report(client: &AuthenticatedClient) -> Report {
    let started = Instant::now();
    let mut text = String::new();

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
        // Typed errors of the key chain name no secret.
        Err(error) => panic!(
            "STOP (unlocking, refreshes: {}): {error}",
            client.refreshes()
        ),
    };
    writeln!(
        text,
        "keys: {} user keys, {} address keys over {} addresses, {} failures",
        account.user_keys().len(),
        account.address_key_count(),
        account.addresses().len(),
        account.failures().len()
    )
    .unwrap();

    let my_files = match open_my_files(client, &account) {
        Ok(my_files) => my_files,
        Err(OpenMyFilesError::Request(error)) => {
            stop_on_request_error("drive/v2/shares/my-files", &error, client.refreshes())
        }
        Err(error) => panic!("STOP (drive/v2/shares/my-files): {error}"),
    };
    let root = my_files.root_node();
    writeln!(
        text,
        "my files: share signature {:?}; root: {:?} {:?}, name {}, key {}, hash key {}, \
         signatures {:?}",
        my_files.share_signature(),
        root.kind,
        root.state,
        if root.name.is_ok() { "ok" } else { "error" },
        if root.node_key.is_ok() { "ok" } else { "error" },
        match my_files.root().hash_key() {
            Ok(_) => "ok".to_owned(),
            Err(error) => error.to_string(),
        },
        root.signatures,
    )
    .unwrap();

    let nodes = match list_folder(client, &account, &my_files, my_files.root()) {
        Ok(nodes) => nodes,
        Err(ListFolderError::Request(error)) => {
            stop_on_request_error("listing the root", &error, client.refreshes())
        }
        Err(error) => panic!("STOP (listing the root): {error}"),
    };
    let counts = count(&nodes);
    let sandbox = find_sandbox(&nodes);
    writeln!(text, "root listing: {} nodes; {counts:#?}", nodes.len()).unwrap();
    for (index, listed) in nodes.iter().enumerate() {
        // Per node: no name, no ID; enough to tell which kind of node an error is about.
        let node = listed.node();
        let mut problems = Vec::new();
        if let Err(error) = &node.name {
            problems.push(format!("name: {error}"));
        }
        if let Err(error) = &node.node_key {
            problems.push(format!("key: {error}"));
        }
        if let Err(error) = &node.attributes {
            problems.push(format!("attributes: {error}"));
        }
        if let Some((part, result)) = node.signatures.first_problem() {
            problems.push(format!("signature of {part:?}: {result:?}"));
        }
        writeln!(
            text,
            "  node {index}: {:?} {:?}, revision {}, {}",
            node.kind,
            node.state,
            if node.revision.is_some() { "yes" } else { "no" },
            if problems.is_empty() {
                "everything decrypted and verified".to_owned()
            } else {
                problems.join("; ")
            }
        )
        .unwrap();
    }
    writeln!(text, "sandbox `{SANDBOX}`: {sandbox:?}").unwrap();

    let probe = probe(client, &my_files);
    writeln!(
        text,
        "raw children page: {}, More = {:?}; codes (my-files, children, links): {:?}",
        describe_ids(&probe.child_ids),
        probe.more,
        probe.codes
    )
    .unwrap();
    let anchor = probe_anchor(client, &my_files, &probe.child_ids);
    writeln!(text, "AnchorID = first child (encoded %3D): {anchor:?}").unwrap();
    writeln!(
        text,
        "refreshes: {}; total time: {:.1} s",
        client.refreshes(),
        started.elapsed().as_secs_f64()
    )
    .unwrap();
    Report {
        text,
        counts,
        sandbox,
        probe,
        anchor,
    }
}

/// A fake Drive with every kind of node the real root may hold, for the shape comparison: the
/// shapes of the fake's answers are the reference the real ones are compared with.
fn reference_user() -> FakeUser {
    alice_with_drive(|drive| {
        let root = drive.root();
        let documents = drive.folder(&root, "Documents").unwrap();
        drive.folder(&documents, "2026").unwrap();
        drive
            .file(
                &root,
                "notes.txt",
                &FileSpec {
                    size: 3,
                    sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".to_owned(),
                    modification_time: "2026-11-01T10:00:00.000Z".to_owned(),
                },
            )
            .unwrap();
        drive
            .file(
                &root,
                "photo.jpg",
                &FileSpec {
                    size: 56,
                    sha1: "84983e441c3bd26ebaae4aa1f95129e5e54670f1".to_owned(),
                    modification_time: "2026-11-02T10:00:00.000Z".to_owned(),
                },
            )
            .unwrap();
    })
}

/// Runs the report against the reference fake, for its shapes.
fn reference_report() -> Report {
    let fake = FakeProton::start(reference_user()).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    read_report(&client)
}

fn shape_differences(real: &Probe, fake: &Probe) -> String {
    let mut text = String::new();
    for (route, real_shape, fake_shape) in [
        ("my-files", &real.my_files, &fake.my_files),
        ("children", &real.children, &fake.children),
        ("links", &real.links, &fake.links),
    ] {
        let differences = compare_shapes(real_shape, fake_shape);
        writeln!(text, "shape of {route}: {} differences", differences.len()).unwrap();
        for difference in differences {
            writeln!(text, "  {difference}").unwrap();
        }
    }
    text
}

#[test]
#[ignore = "real Proton account: run by hand, once per ticket (see BRIEF.md)"]
fn reading_my_files_on_the_real_account() {
    let Some(path) = std::env::var_os("PDRIVE_LIVE_SESSION") else {
        panic!("PDRIVE_LIVE_SESSION must name the imported session file");
    };
    // The reference first: if the fake cannot even produce it, no real request is wasted.
    let reference = reference_report();

    let store = FileSessionStore::open(path)
        .unwrap_or_else(|error| panic!("STOP: cannot open the session: {error}"));
    let client = AuthenticatedClient::new(
        ApiClient::new(ApiBase::production(), NetworkPolicy::PRODUCTION),
        Box::new(store),
    )
    .unwrap_or_else(|error| panic!("STOP: {error}"));
    let report = read_report(&client);
    println!("{}", report.text);
    println!("{}", shape_differences(&report.probe, &reference.probe));

    // Every node has a kind, a state, and a name or an explicit error (by type); every active
    // file must have a revision. Decryption errors and bad signatures are reported above, not
    // asserted: they are facts about the account to document, not failures of pdrive.
    let counts = &report.counts;
    assert_eq!(counts.active_files_with_revision, counts.active_files);
}

#[test]
fn rehearsal_against_the_fake_server() {
    let report = reference_report();
    let again = reference_report();
    println!("{}", report.text);

    let counts = &report.counts;
    assert_eq!((counts.folders, counts.files), (1, 2));
    assert_eq!((counts.active, counts.drafts, counts.trashed), (3, 0, 0));
    assert_eq!(
        (
            counts.name_errors,
            counts.key_errors,
            counts.attribute_errors
        ),
        (0, 0, 0)
    );
    assert_eq!((counts.hash_key_missing, counts.hash_key_errors), (0, 0));
    assert_eq!(counts.active_files_with_revision, 2);
    assert_eq!(
        (counts.sizes_known, counts.sha1_known, counts.times_known),
        (2, 2, 2)
    );
    assert_eq!(counts.name_signatures.valid, 3);
    assert_eq!(counts.key_signatures.valid, 3);
    assert_eq!(counts.attribute_signatures.valid, 3);
    assert_eq!(report.sandbox, Sandbox::Absent);
    assert_eq!(report.probe.codes, [Some(1000), Some(1000), Some(1000)]);
    assert_eq!(report.probe.more, Some(false));
    assert_eq!(report.anchor, AnchorOutcome::Exclusive);
    // Two runs of the same fake give the same shapes: the comparison has no noise of its own.
    assert_eq!(
        shape_differences(&report.probe, &again.probe)
            .lines()
            .count(),
        3
    );
    assert!(
        report
            .probe
            .links
            .contains_key("Links[].File.ActiveRevision.RevisionID")
    );
    assert!(
        report
            .probe
            .links
            .contains_key("Links[].Folder.NodeHashKey")
    );
}

#[test]
fn the_sandbox_is_found_by_exact_name_only() {
    let user = alice_with_drive(|drive| {
        let root = drive.root();
        drive.folder(&root, SANDBOX).unwrap();
        drive.folder(&root, "Proton-Drive-Linux-Tests").unwrap();
    });
    let fake = FakeProton::start(user).unwrap();
    let (client, _, _) = memory_client(&fake, fast_policy());
    assert_eq!(read_report(&client).sandbox, Sandbox::ActiveFolder);
}

#[test]
fn shapes_name_paths_and_types_without_values() {
    let mut shape = Shape::new();
    record_shape(
        &serde_json::json!({ "Code": 1000, "Links": [{ "Name": "secret", "X": null }, { "Name": "" }] }),
        "",
        &mut shape,
    );
    let printed = format!("{shape:?}");
    assert!(!printed.contains("secret"));
    assert_eq!(
        shape["Links[].Name"],
        BTreeSet::from(["string", "empty string"])
    );
    assert_eq!(shape["Links[].X"], BTreeSet::from(["null"]));
    let mut other = shape.clone();
    other.remove("Links[].X");
    other.insert("Extra".to_owned(), BTreeSet::from(["bool"]));
    assert_eq!(
        compare_shapes(&shape, &other),
        ["only real: Links[].X (null)", "only fake: Extra (bool)"]
    );
}
