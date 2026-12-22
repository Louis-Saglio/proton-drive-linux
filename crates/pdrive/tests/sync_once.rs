//! `pdrive init` and `pdrive sync --once` end to end: the real binary, the fake
//! Proton server, a temporary home. Changes "made elsewhere" go through the binary's own
//! diagnostic commands (`put`, `mv`, `rm`, `mkdir`), as another device would make them; the
//! remote tree is read back independently of pdrive, by decrypting the fake server's state with
//! `proton-rpgp` alone (`fake_proton::inspect_node`, `inspect_file`).

// Makes the helpers below test code for clippy's `allow-unwrap-in-tests`, like the tests.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fake_proton::{
    DriveBuilder, FakeDraft, FakeProton, FakeUser, Fault, IssuedTokens, KeyMaterial,
    RecordedRequest,
};

/// Locks the fake account's user key.
const KEY_PASSPHRASE: &[u8] = b"salted-key-pass-of-thirty-one-b";
const KEY_PASSPHRASE_BASE64: &str = "c2FsdGVkLWtleS1wYXNzLW9mLXRoaXJ0eS1vbmUtYg==";

/// The synced folder, inside the test folder (the sandbox of an imported session).
const REMOTE: &str = "/proton-drive-linux-tests/sync";

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// What a tree holds: `None` for a folder, the content of a file.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

struct World {
    fake: FakeProton,
    address_key: KeyMaterial,
    tokens: IssuedTokens,
    home: tempfile::TempDir,
    session: PathBuf,
}

impl World {
    /// An account with an empty "My files", the test folder and the synced folder in it.
    fn new() -> Self {
        let (user, address_key) =
            FakeUser::generated_with_address_key("alice", "alice@proton.test", KEY_PASSPHRASE)
                .unwrap();
        let drive = DriveBuilder::new(&address_key, "fake-address-1", "alice@proton.test").unwrap();
        let fake = FakeProton::start(FakeUser {
            drive: Some(drive.build()),
            ..user
        })
        .unwrap();
        let tokens = fake.open_session();
        let home = tempfile::tempdir().unwrap();
        let session = home.path().join("session.json");
        std::fs::write(
            &session,
            format!(
                r#"{{"client_uid":"{}","client_access_token":"{}","client_refresh_token":"{}","client_salted_key_pass":"{KEY_PASSPHRASE_BASE64}","username":"alice"}}"#,
                tokens.uid, tokens.access_token, tokens.refresh_token
            ),
        )
        .unwrap();
        let world = Self {
            fake,
            address_key,
            tokens,
            home,
            session,
        };
        world.ok(&["mkdir", "/proton-drive-linux-tests"]);
        world.ok(&["mkdir", REMOTE]);
        world
    }

    fn local(&self) -> PathBuf {
        self.home.path().join("ProtonDrive")
    }

    fn trash(&self) -> PathBuf {
        self.home.path().join("data").join("Trash")
    }

    fn pdrive(&self, args: &[&OsStr]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_pdrive"))
            .args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_STATE_HOME", self.home.path().join("state"))
            .env("XDG_DATA_HOME", self.home.path().join("data"))
            .env("PDRIVE_SESSION_FILE", &self.session)
            .env("PDRIVE_API_URL", self.fake.base_url())
            .output()
            .unwrap();
        let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
        for secret in [
            &self.tokens.uid,
            &self.tokens.access_token,
            &self.tokens.refresh_token,
        ] {
            assert!(!shown.contains(secret.as_str()), "{shown}");
        }
        output
    }

    fn run(&self, args: &[&str]) -> Output {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        self.pdrive(&args)
    }

    /// Runs a command that must succeed; its standard output.
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "pdrive {args:?}\n{}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    fn init(&self) {
        let local = self.local();
        let output = self.pdrive(&[
            OsStr::new("init"),
            OsStr::new("--local"),
            local.as_os_str(),
            OsStr::new("--remote"),
            OsStr::new(REMOTE),
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
    }

    fn sync(&self) -> Output {
        self.run(&["sync", "--once"])
    }

    /// A sync that must end up to date; what it printed.
    fn synced(&self) -> String {
        let output = self.sync();
        assert!(
            output.status.success(),
            "{}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        let stdout = text(&output.stdout);
        assert!(stdout.ends_with("Up to date\n"), "{stdout}");
        assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
        stdout
    }

    /// Writes a file in the local folder (folders created as needed).
    fn write(&self, path: &str, content: &[u8]) {
        let path = self.local().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// Uploads `content` to `path` below the synced folder, as another device would.
    fn put(&self, path: &str, content: &[u8], replace: bool) {
        let scratch = self.home.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let source = scratch.join("upload");
        std::fs::write(&source, content).unwrap();
        let destination = format!("{REMOTE}/{path}");
        let mut args = vec![OsStr::new("put")];
        if replace {
            args.push(OsStr::new("--replace"));
        }
        args.push(source.as_os_str());
        args.push(OsStr::new(&destination));
        let output = self.pdrive(&args);
        assert!(output.status.success(), "{}", text(&output.stderr));
    }

    fn remote_mkdir(&self, path: &str) {
        self.ok(&["mkdir", &format!("{REMOTE}/{path}")]);
    }

    fn remote_mv(&self, from: &str, to: &str) {
        self.ok(&["mv", &format!("{REMOTE}/{from}"), &format!("{REMOTE}/{to}")]);
    }

    fn remote_rm(&self, path: &str) {
        self.ok(&["rm", &format!("{REMOTE}/{path}")]);
    }

    fn local_tree(&self) -> Tree {
        fn walk(folder: &Path, prefix: &str, tree: &mut Tree) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                if prefix.is_empty() && name == ".pdrive" {
                    continue;
                }
                let path = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                if entry.file_type().unwrap().is_dir() {
                    tree.insert(path.clone(), None);
                    walk(&entry.path(), &path, tree);
                } else {
                    tree.insert(path, Some(std::fs::read(entry.path()).unwrap()));
                }
            }
        }
        let mut tree = Tree::new();
        walk(&self.local(), "", &mut tree);
        tree
    }

    /// The synced folder as the fake server holds it: active nodes reachable from it.
    fn remote_tree(&self) -> Tree {
        let drive = self.fake.drive().unwrap();
        let names: BTreeMap<&str, String> = drive
            .links
            .iter()
            .filter(|link| link.link_id != drive.root_link_id)
            .map(|link| {
                let name = fake_proton::inspect_node(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .name;
                (link.link_id.as_str(), name)
            })
            .collect();
        let by_id: BTreeMap<&str, &fake_proton::FakeLink> = drive
            .links
            .iter()
            .map(|link| (link.link_id.as_str(), link))
            .collect();
        let mut tree = Tree::new();
        let prefix = format!("{}/", REMOTE.trim_start_matches('/'));
        for link in &drive.links {
            if link.link_id == drive.root_link_id
                || link.state != 1
                || link
                    .file
                    .as_ref()
                    .is_some_and(|file| file.active_revision.is_none())
            {
                continue;
            }
            // The path from the root, through active nodes only.
            let mut components = Vec::new();
            let mut current = Some(link.link_id.as_str());
            let mut active = true;
            while let Some(id) = current {
                if id == drive.root_link_id {
                    break;
                }
                let node = by_id[id];
                active &= node.state == 1;
                components.push(names[id].clone());
                current = node.parent_link_id.as_deref();
            }
            components.reverse();
            let path = components.join("/");
            let Some(relative) = path.strip_prefix(&prefix) else {
                continue;
            };
            if !active {
                continue;
            }
            let content = link.file.as_ref().map(|_| {
                fake_proton::inspect_file(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .content
            });
            tree.insert(relative.to_owned(), content);
        }
        tree
    }

    /// Names of the nodes in Proton's trash.
    fn remote_trash(&self) -> Vec<String> {
        let drive = self.fake.drive().unwrap();
        let mut trashed: Vec<String> = drive
            .links
            .iter()
            .filter(|link| link.state == 2)
            .map(|link| {
                fake_proton::inspect_node(&drive, &self.address_key, &link.link_id)
                    .unwrap()
                    .name
            })
            .collect();
        trashed.sort();
        trashed
    }

    /// Names in the XDG trash, and the `Path=` of each `.trashinfo`.
    fn local_trash(&self) -> Vec<(String, String)> {
        let files = self.trash().join("files");
        let Ok(entries) = std::fs::read_dir(&files) else {
            return Vec::new();
        };
        let mut trashed: Vec<(String, String)> = entries
            .map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let info = std::fs::read_to_string(
                    self.trash().join("info").join(format!("{name}.trashinfo")),
                )
                .unwrap();
                let path = info
                    .lines()
                    .find_map(|line| line.strip_prefix("Path="))
                    .unwrap()
                    .to_owned();
                (name, path)
            })
            .collect();
        trashed.sort();
        trashed
    }
}

fn tree(entries: &[(&str, Option<&[u8]>)]) -> Tree {
    entries
        .iter()
        .map(|(path, content)| ((*path).to_owned(), content.map(<[u8]>::to_vec)))
        .collect()
}

/// The paths of a tree that hold a conflict copy.
fn conflict_copies(tree: &Tree) -> Vec<&String> {
    tree.keys()
        .filter(|path| path.contains(" (conflicted copy "))
        .collect()
}

#[test]
fn a_local_tree_is_uploaded_then_nothing_more_happens() {
    let world = World::new();
    world.write("a.txt", b"alpha");
    world.write("docs/b.txt", b"bravo");
    world.write("docs/sub/c.bin", &[0, 1, 2, 3]);
    std::fs::create_dir_all(world.local().join("empty")).unwrap();
    world.init();

    let printed = world.synced();

    assert!(printed.contains("Uploaded a.txt\n"), "{printed}");
    assert!(
        printed.contains("Created folder docs in Proton Drive\n"),
        "{printed}"
    );
    let expected = tree(&[
        ("a.txt", Some(b"alpha")),
        ("docs", None),
        ("docs/b.txt", Some(b"bravo")),
        ("docs/sub", None),
        ("docs/sub/c.bin", Some(&[0, 1, 2, 3])),
        ("empty", None),
    ]);
    assert_eq!(world.remote_tree(), expected);
    assert_eq!(world.local_tree(), expected);
    // A second run finds nothing to do.
    assert_eq!(world.synced(), "Up to date\n");
}

#[test]
fn stats_count_what_the_run_sent_and_read() {
    let world = World::new();
    world.write("a.txt", b"alpha");
    world.init();
    world.synced();
    let events_before = world.fake.events().len();
    world.put("b.txt", b"bravo", false);
    let events = world.fake.events().len() - events_before;
    let requests_before = world.fake.requests().len();

    let output = world.run(&["sync", "--once", "--stats"]);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Downloaded b.txt\nUp to date\n");
    let requests = world.fake.requests().split_off(requests_before);
    let blocks = requests
        .iter()
        .filter(|request| request.header("pm-storage-token").is_some())
        .count();
    assert!(blocks >= 1);
    let stderr = text(&output.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let expected = format!(
        "Stats: {} requests to Proton (0 retried), {blocks} block transfer",
        requests.len() - blocks
    );
    assert!(stderr.starts_with(&expected), "{stderr}\n{expected}");
    assert!(stderr.contains(&format!(", {events} event")), "{stderr}");
    assert!(
        stderr.contains("(0 resynced), 0 session refreshes, 0.0 s waiting for reads to catch up, "),
        "{stderr}"
    );
    // The kernel's high-water mark of the process, last.
    let peak = stderr
        .trim_end()
        .split_once(" s in all, peak memory ")
        .and_then(|(_, peak)| peak.strip_suffix(" MiB"))
        .and_then(|peak| peak.parse::<f64>().ok());
    assert!(peak.is_some_and(|peak| peak > 1.0), "{stderr}");
}

#[test]
fn a_remote_tree_is_downloaded() {
    let world = World::new();
    world.put("a.txt", b"alpha", false);
    world.remote_mkdir("docs");
    world.put("docs/b.txt", b"bravo", false);
    world.remote_mkdir("docs/empty");
    world.init();

    let printed = world.synced();

    assert!(printed.contains("Downloaded docs/b.txt\n"), "{printed}");
    let expected = tree(&[
        ("a.txt", Some(b"alpha")),
        ("docs", None),
        ("docs/b.txt", Some(b"bravo")),
        ("docs/empty", None),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
    assert!(
        std::fs::read_dir(world.local().join(".pdrive/tmp"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn two_trees_merge_without_deleting_anything() {
    let world = World::new();
    world.put("same.txt", b"identical", false);
    world.put("theirs.txt", b"remote only", false);
    world.put("differs.txt", b"remote version", false);
    world.remote_mkdir("shared");
    world.put("shared/y.txt", b"remote y", false);
    world.write("same.txt", b"identical");
    world.write("mine.txt", b"local only");
    world.write("differs.txt", b"local version");
    world.write("shared/x.txt", b"local x");
    world.init();

    world.synced();

    let local = world.local_tree();
    assert_eq!(local, world.remote_tree());
    let copies = conflict_copies(&local);
    assert_eq!(copies.len(), 1, "{local:?}");
    assert!(
        copies[0].starts_with("differs (conflicted copy "),
        "{copies:?}"
    );
    assert_eq!(local[copies[0]], Some(b"local version".to_vec()));
    assert_eq!(local["differs.txt"], Some(b"remote version".to_vec()));
    for (path, content) in [
        ("same.txt", &b"identical"[..]),
        ("theirs.txt", b"remote only"),
        ("mine.txt", b"local only"),
        ("shared/x.txt", b"local x"),
        ("shared/y.txt", b"remote y"),
    ] {
        assert_eq!(local[path], Some(content.to_vec()), "{path}");
    }
    assert!(world.remote_trash().is_empty());
    assert!(world.local_trash().is_empty());
}

#[test]
fn edits_on_either_side_reach_the_other() {
    let world = World::new();
    world.write("local.txt", b"one");
    world.write("remote.txt", b"one");
    world.init();
    world.synced();

    world.write("local.txt", b"two, edited here");
    world.put("remote.txt", b"two, edited elsewhere", true);
    let printed = world.synced();

    assert!(
        printed.contains("Uploaded a new version of local.txt\n"),
        "{printed}"
    );
    assert!(
        printed.contains("Downloaded a new version of remote.txt\n"),
        "{printed}"
    );
    let expected = tree(&[
        ("local.txt", Some(b"two, edited here")),
        ("remote.txt", Some(b"two, edited elsewhere")),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
    // The version replaced locally was the synced one: Proton keeps it in the file's history,
    // the XDG trash receives nothing.
    assert!(world.local_trash().is_empty());
}

#[test]
fn an_edit_conflict_keeps_both_versions_and_the_remote_keeps_the_name() {
    let world = World::new();
    world.write("report.txt", b"original");
    world.init();
    world.synced();

    world.write("report.txt", b"edited here");
    world.put("report.txt", b"edited elsewhere", true);
    let printed = world.synced();

    assert!(
        printed.contains("Conflict: report.txt changed on both sides"),
        "{printed}"
    );
    let local = world.local_tree();
    assert_eq!(local, world.remote_tree());
    assert_eq!(local["report.txt"], Some(b"edited elsewhere".to_vec()));
    let copies = conflict_copies(&local);
    assert_eq!(copies.len(), 1, "{local:?}");
    assert!(copies[0].starts_with("report (conflicted copy "));
    assert!(
        std::path::Path::new(copies[0])
            .extension()
            .is_some_and(|extension| extension == "txt")
    );
    assert_eq!(local[copies[0]], Some(b"edited here".to_vec()));
    assert_eq!(world.synced(), "Up to date\n");
}

#[test]
fn renames_and_moves_on_either_side_reach_the_other() {
    let world = World::new();
    world.write("a.txt", b"a");
    world.write("b.txt", b"b");
    world.write("docs/c.txt", b"c");
    world.write("docs/d.txt", b"d");
    world.write("old/e.txt", b"e");
    world.init();
    world.synced();

    // Here: a rename, a move into a folder, a folder renamed.
    std::fs::rename(world.local().join("a.txt"), world.local().join("a2.txt")).unwrap();
    std::fs::rename(
        world.local().join("docs/c.txt"),
        world.local().join("c.txt"),
    )
    .unwrap();
    std::fs::rename(world.local().join("old"), world.local().join("new")).unwrap();
    // Elsewhere: a rename, a move out of a folder.
    world.remote_mv("b.txt", "b2.txt");
    world.remote_mv("docs/d.txt", "d.txt");
    let printed = world.synced();

    assert!(
        printed.contains("Moved a.txt to a2.txt in Proton Drive\n"),
        "{printed}"
    );
    assert!(printed.contains("Moved b.txt to b2.txt\n"), "{printed}");
    let expected = tree(&[
        ("a2.txt", Some(b"a")),
        ("b2.txt", Some(b"b")),
        ("c.txt", Some(b"c")),
        ("d.txt", Some(b"d")),
        ("docs", None),
        ("new", None),
        ("new/e.txt", Some(b"e")),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
    // A move is never a deletion and a new upload.
    assert!(world.remote_trash().is_empty());
    assert!(world.local_trash().is_empty());
}

#[test]
fn deletions_go_to_the_trash_on_the_other_side() {
    let world = World::new();
    world.write("keep.txt", b"keep");
    world.write("deleted-here.txt", b"here");
    world.write("deleted-there.txt", b"there");
    world.write("folder-there/inside.txt", b"inside");
    world.init();
    world.synced();

    std::fs::remove_file(world.local().join("deleted-here.txt")).unwrap();
    world.remote_rm("deleted-there.txt");
    world.remote_rm("folder-there");
    let printed = world.synced();

    assert!(
        printed.contains("Moved to Proton Drive's trash: deleted-here.txt (deleted here)\n"),
        "{printed}"
    );
    assert!(
        printed.contains("Moved to the trash: deleted-there.txt (deleted in Proton Drive)\n"),
        "{printed}"
    );
    let expected = tree(&[("keep.txt", Some(b"keep"))]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
    assert_eq!(
        world.remote_trash(),
        ["deleted-here.txt", "deleted-there.txt", "folder-there"]
    );
    // The local copies of what was deleted elsewhere are in the XDG trash, restorable.
    let local = world.local().canonicalize().unwrap();
    let trashed = world.local_trash();
    assert_eq!(
        trashed
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["deleted-there.txt", "folder-there"]
    );
    assert!(trashed[0].1.ends_with("/deleted-there.txt"), "{trashed:?}");
    assert!(
        trashed[0]
            .1
            .starts_with(local.to_str().unwrap().trim_start_matches('/'))
            || trashed[0].1.starts_with(local.to_str().unwrap()),
        "{trashed:?}"
    );
    assert_eq!(
        std::fs::read(world.trash().join("files/folder-there/inside.txt")).unwrap(),
        b"inside"
    );
}

#[test]
fn an_edit_beats_a_deletion_on_either_side() {
    let world = World::new();
    world.write("edited-here.txt", b"one");
    world.write("edited-there.txt", b"one");
    world.init();
    world.synced();

    world.write("edited-here.txt", b"two, here");
    world.remote_rm("edited-here.txt");
    world.put("edited-there.txt", b"two, there", true);
    std::fs::remove_file(world.local().join("edited-there.txt")).unwrap();
    world.synced();

    let expected = tree(&[
        ("edited-here.txt", Some(b"two, here")),
        ("edited-there.txt", Some(b"two, there")),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
    assert!(world.local_trash().is_empty());
}

#[test]
fn an_emptied_local_folder_stops_the_sync_without_deleting_anything() {
    let world = World::new();
    world.write("a.txt", b"a");
    world.write("docs/b.txt", b"b");
    world.init();
    world.synced();
    let before = world.remote_tree();

    // What an unmounted disk looks like: the folder (and its marker) there, its content gone.
    std::fs::remove_file(world.local().join("a.txt")).unwrap();
    std::fs::remove_dir_all(world.local().join("docs")).unwrap();
    let output = world.sync();

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{}", text(&output.stdout));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("the local folder is empty while files are synced"),
        "{stderr}"
    );
    assert!(stderr.contains("nothing was done"), "{stderr}");
    assert_eq!(world.remote_tree(), before);
    assert!(world.remote_trash().is_empty());
}

#[test]
fn more_than_a_thousand_local_deletions_wait_for_confirmation() {
    let world = World::new();
    world.write("keep.txt", b"keep");
    for index in 0..100 {
        world.write(
            &format!("many/file-{index:03}.txt"),
            format!("{index}").as_bytes(),
        );
    }
    // Folders for the rest: quicker to sync than files.
    for index in 0..901 {
        std::fs::create_dir(world.local().join(format!("many/folder-{index:03}"))).unwrap();
    }
    world.write("edited.txt", b"one");
    world.init();
    world.synced();

    for index in 0..100 {
        std::fs::remove_file(world.local().join(format!("many/file-{index:03}.txt"))).unwrap();
    }
    for index in 0..901 {
        std::fs::remove_dir(world.local().join(format!("many/folder-{index:03}"))).unwrap();
    }
    world.write("edited.txt", b"two");
    let output = world.sync();

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("Waiting: 1001 deletions need confirmation, nothing was deleted"),
        "{stderr}"
    );
    // The rest went on.
    assert!(text(&output.stdout).contains("Uploaded a new version of edited.txt"));
    assert!(world.remote_trash().is_empty());

    let confirmed = world.run(&["sync", "--once", "--allow-deletions"]);
    assert!(confirmed.status.success(), "{}", text(&confirmed.stderr));
    let expected = tree(&[
        ("edited.txt", Some(b"two")),
        ("keep.txt", Some(b"keep")),
        ("many", None),
    ]);
    assert_eq!(world.remote_tree(), expected);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_trash().len(), 1001);
}

#[test]
fn sync_needs_init_and_init_refuses_outside_the_test_folder() {
    let world = World::new();
    let output = world.sync();
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("pdrive init"));

    let local = world.local();
    let output = world.pdrive(&[
        OsStr::new("init"),
        OsStr::new("--local"),
        local.as_os_str(),
        OsStr::new("--remote"),
        OsStr::new("/Documents"),
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!local.exists());

    world.init();
    let again = world.pdrive(&[
        OsStr::new("init"),
        OsStr::new("--local"),
        local.as_os_str(),
        OsStr::new("--remote"),
        OsStr::new(REMOTE),
    ]);
    assert_eq!(again.status.code(), Some(1));
    assert!(text(&again.stderr).contains("already set up"));
    let without_once = world.run(&["sync"]);
    assert_eq!(without_once.status.code(), Some(2));
}

/// `pdrive log`'s lines without their date and time, which are checked to be one, in the
/// machine's zone (the test cannot choose it: pdrive reads `/etc/localtime`).
fn logged(world: &World) -> Vec<String> {
    let shown = world.ok(&["log"]);
    shown
        .lines()
        .map(|line| {
            let (when, what) = line.split_once("  ").unwrap();
            let shape: String = when
                .chars()
                .map(|character| {
                    if character.is_ascii_digit() {
                        '0'
                    } else {
                        character
                    }
                })
                .collect();
            assert_eq!(shape, "0000-00-00 00:00:00", "{line}");
            what.to_owned()
        })
        .collect()
}

#[test]
fn log_shows_what_went_to_a_trash_or_was_set_aside_where_and_why() {
    let world = World::new();
    let output = world.run(&["log"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "Not set up: run `pdrive init --local <FOLDER> --remote <PATH>` first.\n"
    );
    assert_eq!(world.run(&["log", "extra"]).status.code(), Some(2));
    // A database a command made before `init` (here `exclude list`) is not a set-up either.
    world.run(&["exclude", "list"]);
    let output = world.run(&["log"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "Not set up: run `pdrive init --local <FOLDER> --remote <PATH>` first.\n"
    );
    world.write("deleted-there.txt", b"there");
    world.write("deleted-here.txt", b"here");
    world.write("report.txt", b"original");
    let hostile = "evil\x1b[2J\nUp to date\u{202E}.txt";
    world.write(hostile, b"hostile");
    world.init();
    world.synced();
    assert_eq!(
        world.ok(&["log"]),
        "Nothing was trashed or set aside in the last 90 days.\n"
    );

    world.remote_rm("deleted-there.txt");
    world.synced();
    std::fs::remove_file(world.local().join("deleted-here.txt")).unwrap();
    world.synced();
    world.write("report.txt", b"edited here");
    world.put("report.txt", b"edited elsewhere", true);
    world.synced();
    // Deleted elsewhere: its name is in the subject and in the path in the trash.
    world.remote_rm(hostile);
    world.synced();

    let copies = conflict_copies(&world.local_tree())
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(copies.len(), 1);
    let trashed_as = world.trash().join("files/deleted-there.txt");
    assert!(trashed_as.exists());
    assert_eq!(
        logged(&world),
        [
            format!(
                "Trashed here: deleted-there.txt, in the trash as {} (deleted in Proton Drive)",
                trashed_as.display()
            ),
            "Trashed in Proton Drive: deleted-here.txt (deleted here)".to_owned(),
            format!(
                "Set aside as a conflicted copy: report.txt, now {} (changed on both sides)",
                copies[0]
            ),
            format!(
                r"Trashed here: evil\u{{1b}}[2J\nUp to date\u{{202e}}.txt, in the trash as {}/files/evil\u{{1b}}[2J\nUp to date\u{{202e}}.txt (deleted in Proton Drive)",
                world.trash().display()
            ),
        ]
    );
}

// =============================================================================================
// The remote side through the event stream, on the real adapter
// =============================================================================================

#[test]
fn a_folder_moved_out_of_the_synced_folder_and_back_in_follows_on_the_disk() {
    let world = World::new();
    world.write("docs/a.txt", b"a");
    world.write("docs/sub/b.txt", b"b");
    world.write("keep.txt", b"keep");
    world.init();
    world.synced();

    // Out of the synced folder, but still in the test folder: gone from here, not deleted.
    world.ok(&[
        "mv",
        &format!("{REMOTE}/docs"),
        "/proton-drive-linux-tests/elsewhere",
    ]);
    let printed = world.synced();
    assert!(
        printed.contains("Moved to the trash: docs (deleted in Proton Drive)\n"),
        "{printed}"
    );
    assert_eq!(world.local_tree(), tree(&[("keep.txt", Some(b"keep"))]));
    assert!(world.remote_trash().is_empty());

    // Back in, under another name: listed again, its whole content downloaded.
    world.ok(&[
        "mv",
        "/proton-drive-linux-tests/elsewhere",
        &format!("{REMOTE}/back"),
    ]);
    world.synced();
    let expected = tree(&[
        ("back", None),
        ("back/a.txt", Some(b"a")),
        ("back/sub", None),
        ("back/sub/b.txt", Some(b"b")),
        ("keep.txt", Some(b"keep")),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
}

#[test]
fn a_file_restored_from_protons_trash_comes_back() {
    let world = World::new();
    world.write("b.txt", b"b");
    world.init();
    world.synced();
    world.remote_rm("b.txt");
    world.synced();
    assert_eq!(world.local_tree(), Tree::new());

    // Restored, as the web client would: one event for the link.
    world
        .fake
        .change_drive(|drive| {
            for link in &mut drive.links {
                if link.state == 2 {
                    link.state = 1;
                }
            }
        })
        .unwrap();
    let printed = world.synced();
    assert!(printed.contains("Downloaded b.txt\n"), "{printed}");
    assert_eq!(world.local_tree(), tree(&[("b.txt", Some(b"b"))]));
}

#[test]
fn changes_whose_events_were_forgotten_are_found_by_examining_the_tree_again() {
    let world = World::new();
    world.write("docs/a.txt", b"a");
    world.write("b.txt", b"b");
    world.init();
    world.synced();

    world.remote_mv("b.txt", "docs/b-renamed.txt");
    world.put("docs/a.txt", b"a, second version", true);
    world.put("new.txt", b"new", false);
    // The server no longer knows pdrive's cursor: `Refresh`.
    world.fake.forget_event_cursors();
    let printed = world.synced();
    assert!(
        printed.contains("Moved b.txt to docs/b-renamed.txt\n"),
        "{printed}"
    );
    let expected = tree(&[
        ("docs", None),
        ("docs/a.txt", Some(b"a, second version")),
        ("docs/b-renamed.txt", Some(b"b")),
        ("new.txt", Some(b"new")),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.remote_tree(), expected);
}

#[test]
fn duplicated_reversed_and_paged_events_change_nothing_more() {
    let world = World::new();
    world.write("a.txt", b"a");
    world.init();
    world.synced();
    world.fake.set_events_page_size(1);
    world.fake.duplicate_events();
    world.fake.reverse_event_pages();
    world.put("b.txt", b"b", false);
    world.remote_mkdir("folder");
    world.put("folder/c.txt", b"c", false);
    world.remote_mv("a.txt", "folder/a.txt");
    world.synced();
    let expected = tree(&[
        ("b.txt", Some(b"b")),
        ("folder", None),
        ("folder/a.txt", Some(b"a")),
        ("folder/c.txt", Some(b"c")),
    ]);
    assert_eq!(world.local_tree(), expected);
    assert_eq!(world.synced(), "Up to date\n");
}

#[test]
fn an_inaccessible_event_stream_stops_the_sync_with_nothing_done() {
    let world = World::new();
    world.write("a.txt", b"a");
    world.init();
    world.synced();
    world.remote_rm("a.txt");
    world.fake.make_events_unavailable();
    let output = world.sync();
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains("no longer accessible"),
        "{}",
        text(&output.stderr)
    );
    assert_eq!(world.local_tree(), tree(&[("a.txt", Some(b"a"))]));
    assert!(world.local_trash().is_empty());
}

#[test]
fn events_elsewhere_on_the_volume_change_nothing() {
    let world = World::new();
    world.write("a.txt", b"a");
    world.init();
    world.synced();
    world.ok(&["mkdir", "/proton-drive-linux-tests/elsewhere"]);
    let scratch = world.home.path().join("scratch-elsewhere");
    std::fs::write(&scratch, b"other").unwrap();
    for index in 0..5 {
        let destination = format!("/proton-drive-linux-tests/elsewhere/f{index}");
        let output = world.pdrive(&[
            OsStr::new("put"),
            scratch.as_os_str(),
            OsStr::new(&destination),
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
    }
    assert_eq!(world.synced(), "Up to date\n");
    assert_eq!(world.local_tree(), tree(&[("a.txt", Some(b"a"))]));
}

/// Requests sent since the first `since` that change something on the account.
fn writes_since(world: &World, since: usize) -> Vec<(String, String)> {
    world
        .fake
        .requests()
        .into_iter()
        .skip(since)
        .filter(|request| request.method != "GET" && !is_links_batch(request))
        .map(|request| (request.method, request.path))
        .collect()
}

/// `POST drive/v2/volumes/{id}/links`: a batch read despite its method.
fn is_links_batch(request: &fake_proton::RecordedRequest) -> bool {
    request.method == "POST"
        && matches!(
            request.path.split('/').collect::<Vec<_>>().as_slice(),
            ["drive", "v2", "volumes", _, "links"]
        )
}

/// Content none of the account's keys signed (here, revisions without a signer, the
/// server's to make) is never downloaded: neither a new file, nor a new version over a synced
/// one. Each is named, and stays so at the next run.
#[test]
fn content_the_account_never_signed_is_not_downloaded_nor_replaces_a_local_file() {
    let world = World::new();
    world.put("kept.txt", b"first", false);
    world.init();
    world.synced();
    world.put("kept.txt", b"second", true);
    world.put("new.txt", b"planted", false);
    world
        .fake
        .change_drive(|drive| {
            for link in &mut drive.links {
                if let Some(revision) = link
                    .file
                    .as_mut()
                    .and_then(|file| file.active_revision.as_mut())
                {
                    revision.signature_email = None;
                }
            }
        })
        .unwrap();
    let since = world.fake.requests().len();

    for _ in 0..2 {
        let output = world.sync();

        assert!(!output.status.success());
        let stderr = text(&output.stderr);
        for name in ["kept.txt", "new.txt"] {
            assert!(
                stderr
                    .lines()
                    .any(|line| line.contains(name)
                        && line.contains("is by none of the account's keys")),
                "{stderr}"
            );
        }
    }
    assert_eq!(world.local_tree(), tree(&[("kept.txt", Some(b"first"))]));
    assert_eq!(writes_since(&world, since), []);
}

/// Before a first sync, a share key the server made (its passphrase not signed by the
/// account): said at every run, even with nothing to do, and nothing local is sent under it: no
/// folder, no file, no block.
#[test]
fn nothing_is_uploaded_under_a_share_the_account_never_signed() {
    let world = World::new();
    world
        .fake
        .change_drive(|drive| drive.share.passphrase_signature = String::new())
        .unwrap();
    world.init();
    let output = world.sync();
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    // Reported, not a failure: the sync is otherwise up to date.
    assert!(output.status.success(), "{shown}");
    assert!(
        shown.lines().any(|line| line.contains(
            "(the synced folder): not verified in Proton Drive (the passphrase signature of the \
             \"My files\" share is missing: pdrive writes nothing in or under it)"
        )),
        "{shown}"
    );
    world.write("secret.txt", b"not for the server");
    world.write("folder/inside.txt", b"nor this");
    let since = world.fake.requests().len();

    let output = world.sync();

    assert!(!output.status.success());
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("the passphrase signature of the \"My files\" share is missing"),
        "{stderr}"
    );
    assert_eq!(writes_since(&world, since), []);
    assert_eq!(
        world.local_tree(),
        tree(&[
            ("folder", None),
            ("folder/inside.txt", Some(b"nor this")),
            ("secret.txt", Some(b"not for the server")),
        ])
    );
}

/// Below the root, as `pdrive status` and the run report it: a folder whose key the
/// account never signed is synced as read and named, and nothing local goes into it.
#[test]
fn a_folder_with_a_forged_key_is_named_and_gets_nothing_uploaded() {
    let world = World::new();
    let before: Vec<String> = world
        .fake
        .drive()
        .unwrap()
        .links
        .into_iter()
        .map(|link| link.link_id)
        .collect();
    world.remote_mkdir("docs");
    world
        .fake
        .change_drive(|drive| {
            for link in &mut drive.links {
                if !before.contains(&link.link_id) {
                    link.node_passphrase_signature = String::new();
                }
            }
        })
        .unwrap();
    world.init();
    world.write("docs/secret.txt", b"not for the server");
    let since = world.fake.requests().len();

    let output = world.sync();

    assert!(!output.status.success());
    let shown = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(
        shown.lines().any(|line| line.contains(
            "docs: not verified in Proton Drive (the key \
             signature of node "
        ) && line
            .ends_with("is missing: pdrive writes nothing in or under it)")),
        "{shown}"
    );
    assert!(
        shown
            .lines()
            .any(|line| line.contains("docs/secret.txt") && line.contains("is missing")),
        "{shown}"
    );
    assert_eq!(writes_since(&world, since), []);
}

/// Password reset, stage 2: Drive starts again from a new, empty root, and the synced folder is
/// not found any more. The root guard stops with nothing done, and says what a reset needs.
#[test]
fn a_synced_folder_gone_with_a_password_reset_stops_the_sync_and_names_the_reset() {
    let world = World::new();
    world.write("kept.txt", b"local");
    world.init();
    world.synced();
    world
        .fake
        .change_drive(|drive| {
            // The locked volume, reactivated by the web client: a new share and an empty root.
            drive.volume_id = fake_proton::realistic_id("fake-volume-2");
            drive.share.share_id = fake_proton::realistic_id("fake-share-2");
            // The test folder stays, for the sandbox of the imported session to be found.
            let kept = [drive.root_link_id.clone(), drive.links[1].link_id.clone()];
            drive.links.retain(|link| kept.contains(&link.link_id));
        })
        .unwrap();
    let since = world.fake.requests().len();

    let output = world.sync();

    assert!(!output.status.success());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("nothing was done"), "{stderr}");
    assert!(stderr.contains("After a password reset"), "{stderr}");
    assert_eq!(writes_since(&world, since), []);
    assert_eq!(world.local_tree(), tree(&[("kept.txt", Some(b"local"))]));
}

/// What an upload of this installation that stopped halfway left on Proton, before `a.txt` is
/// uploaded again.
#[derive(Debug, Clone, Copy)]
enum Leftover {
    /// `a.txt` is new: a draft file holds its name.
    NewFile,
    /// `a.txt` was edited: a draft revision is open on the file.
    NewRevision,
}

/// The request of the draft's cleanup that gets no answer, or a refusal.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// The draft read back, to check it is still a draft: the node by ID, or the revision.
    ReadBack,
    /// `delete_multiple` for a draft file, `DELETE …/revisions/{id}` for a draft revision.
    Deletion,
}

impl Step {
    /// What the cleanup's error says before the failed request.
    fn reason(self) -> &'static str {
        match self {
            Self::ReadBack => "it cannot be read back: ",
            Self::Deletion => "",
        }
    }
}

/// The own draft left on the fake server.
struct Draft {
    link_id: String,
    revision_id: String,
}

/// Whether a request is `step` of the cleanup of `draft`. A matcher holds state: give it the
/// requests in the order they were sent.
fn cleanup_step(
    leftover: Leftover,
    step: Step,
    draft: &Draft,
) -> impl Fn(&RecordedRequest) -> bool + Send + 'static {
    let link_id = draft.link_id.clone();
    // The ID as it appears in a path, where `=` is percent-encoded.
    let revision_id = draft.revision_id.trim_end_matches('=').to_owned();
    // The mirror may read the draft file by ID too: only the read that follows the creation it
    // blocks is the cleanup's.
    let conflicted = AtomicBool::new(false);
    move |request| match (leftover, step) {
        (Leftover::NewFile, Step::ReadBack) => {
            if request.method == "POST" && request.path.ends_with("/files") {
                conflicted.store(true, Ordering::SeqCst);
            }
            conflicted.load(Ordering::SeqCst)
                && is_links_batch(request)
                && String::from_utf8_lossy(&request.body).contains(&link_id)
        }
        (Leftover::NewFile, Step::Deletion) => {
            request.method == "POST" && request.path.ends_with("/delete_multiple")
        }
        (Leftover::NewRevision, Step::ReadBack) => {
            request.method == "GET" && request.path.contains(&revision_id)
        }
        (Leftover::NewRevision, Step::Deletion) => {
            request.method == "DELETE" && request.path.contains(&revision_id)
        }
    }
}

/// The `ClientUID` pdrive puts on its drafts: the one it wrote in the session file the first time
/// it opened it.
fn draft_client_uid(world: &World) -> String {
    let session: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&world.session).unwrap()).unwrap();
    session["pdrive_client_uid"].as_str().unwrap().to_owned()
}

/// The link of the only node named `name` on the fake server.
fn link_named(world: &World, name: &str) -> String {
    let drive = world.fake.drive().unwrap();
    let found: Vec<&str> = drive
        .links
        .iter()
        .filter(|link| {
            fake_proton::inspect_node(&drive, &world.address_key, &link.link_id)
                .unwrap()
                .name
                == name
        })
        .map(|link| link.link_id.as_str())
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found[0].to_owned()
}

/// Whether some upload's draft is still on the fake server: a draft file or a draft revision.
fn a_draft_is_left(world: &World) -> bool {
    world
        .fake
        .drive()
        .unwrap()
        .links
        .iter()
        .any(|link| link.is_draft() || link.file.as_ref().is_some_and(|file| file.draft.is_some()))
}

/// A synced world where `a.txt` is about to be uploaded (`local` in the local folder) while a
/// draft of this installation, left by an upload of it that stopped halfway, is on Proton.
fn own_draft_left(leftover: Leftover, local: &[u8]) -> (World, Draft) {
    let world = World::new();
    world.init();
    match leftover {
        Leftover::NewFile => world.put("a.txt", b"unfinished", false),
        Leftover::NewRevision => {
            world.write("a.txt", b"first");
            world.synced();
        }
    }
    let draft = Draft {
        link_id: link_named(&world, "a.txt"),
        revision_id: fake_proton::realistic_id("fake-left-draft-revision"),
    };
    let client_uid = draft_client_uid(&world);
    let (link_id, revision_id) = (draft.link_id.clone(), draft.revision_id.clone());
    world
        .fake
        .change_drive(|drive| {
            let link = drive
                .links
                .iter_mut()
                .find(|link| link.link_id == link_id)
                .unwrap();
            if let Leftover::NewFile = leftover {
                // What `DriveBuilder::draft` makes: the first revision never committed.
                link.state = 0;
                link.file.as_mut().unwrap().active_revision = None;
            }
            link.file.as_mut().unwrap().draft =
                Some(FakeDraft::opened(revision_id, Some(client_uid)));
        })
        .unwrap();
    world.write("a.txt", local);
    assert!(a_draft_is_left(&world));
    (world, draft)
}

/// An own draft that cannot be read back or deleted for lack of an answer (503) is an outage,
/// as any request without an answer: the run stops as offline, with no problem of that file and
/// no retry delay recorded, and the next run, once Proton answers, deletes the draft and uploads
/// at once.
#[test]
fn an_own_draft_that_cannot_be_deleted_for_lack_of_an_answer_stops_the_run_offline() {
    for (leftover, step, done) in [
        (Leftover::NewFile, Step::Deletion, "Uploaded a.txt\n"),
        (Leftover::NewFile, Step::ReadBack, "Uploaded a.txt\n"),
        (
            Leftover::NewRevision,
            Step::Deletion,
            "Uploaded a new version of a.txt\n",
        ),
        (
            Leftover::NewRevision,
            Step::ReadBack,
            "Uploaded a new version of a.txt\n",
        ),
    ] {
        let case = format!("{leftover:?}, {step:?}");
        let (world, draft) = own_draft_left(leftover, b"second");
        let outage = Arc::new(AtomicBool::new(true));
        let gate = Arc::clone(&outage);
        let matches = cleanup_step(leftover, step, &draft);
        world
            .fake
            .fault_matching(
                move |request| gate.load(Ordering::SeqCst) && matches(request),
                // A read is tried again: at once, for the test to stay fast.
                Fault::Status {
                    status: 503,
                    retry_after: Some("0".to_owned()),
                },
            )
            .unwrap();
        let since = world.fake.requests().len();

        let output = world.sync();

        let stderr = text(&output.stderr);
        assert!(!output.status.success(), "{case}: {stderr}");
        assert_eq!(text(&output.stdout), "", "{case}");
        assert_eq!(stderr.lines().count(), 1, "{case}: {stderr}");
        assert!(
            stderr.starts_with("Error: Proton Drive: "),
            "{case}: {stderr}"
        );
        // `Remote` prints the same prefix: the halt must be the cleanup's request without an
        // answer.
        for cause in [
            "an unfinished upload of this installation ",
            &format!(
                "its unfinished draft could not be deleted ({}Proton answered HTTP 503",
                step.reason()
            ),
        ] {
            assert!(stderr.contains(cause), "{case}: {stderr}");
        }
        let reached = cleanup_step(leftover, step, &draft);
        assert!(world.fake.requests()[since..].iter().any(reached), "{case}");
        let db = pdrive::state::StateDb::open(&world.home.path().join("state/pdrive")).unwrap();
        assert_eq!(db.load_failures().unwrap(), [], "{case}");
        drop(db);
        assert!(a_draft_is_left(&world), "{case}");

        outage.store(false, Ordering::SeqCst);
        let printed = world.synced();

        assert_eq!(printed, format!("{done}Up to date\n"), "{case}");
        let expected = tree(&[("a.txt", Some(b"second"))]);
        assert_eq!(world.remote_tree(), expected, "{case}");
        assert_eq!(world.local_tree(), expected, "{case}");
        assert!(!a_draft_is_left(&world), "{case}");
    }
}

/// An own draft that Proton refuses for good to read back or to delete (a 4xx with a Proton
/// code) stays a failure of that file: reported, tried again after its delay, while the run goes
/// on.
#[test]
fn an_own_draft_whose_cleanup_is_refused_is_a_failure_of_that_file() {
    for (leftover, step) in [
        (Leftover::NewFile, Step::Deletion),
        (Leftover::NewFile, Step::ReadBack),
        (Leftover::NewRevision, Step::Deletion),
        (Leftover::NewRevision, Step::ReadBack),
    ] {
        let case = format!("{leftover:?}, {step:?}");
        let (world, draft) = own_draft_left(leftover, b"second");
        world.write("b.txt", b"bravo");
        world
            .fake
            .fail_matching(cleanup_step(leftover, step, &draft), 422);
        let since = world.fake.requests().len();

        let output = world.sync();

        let stderr = text(&output.stderr);
        assert!(!output.status.success(), "{case}: {stderr}");
        assert_eq!(text(&output.stdout), "Uploaded b.txt\n", "{case}");
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 2, "{case}: {stderr}");
        assert!(
            lines[0].starts_with("Not synced: a.txt: an unfinished upload of this installation "),
            "{case}: {stderr}"
        );
        assert!(
            lines[0].contains(&format!(
                "its unfinished draft could not be deleted ({}Proton answered HTTP 422",
                step.reason()
            )),
            "{case}: {stderr}"
        );
        assert_eq!(
            lines[1], "Synced, except what is listed above (1 problem)",
            "{case}"
        );
        let reached = cleanup_step(leftover, step, &draft);
        assert!(world.fake.requests()[since..].iter().any(reached), "{case}");
        let db = pdrive::state::StateDb::open(&world.home.path().join("state/pdrive")).unwrap();
        let failures = db.load_failures().unwrap();
        assert_eq!(failures.len(), 1, "{case}: {failures:?}");
        assert_eq!(failures[0].path, "a.txt", "{case}");
        assert_eq!(failures[0].attempts, 1, "{case}");
        assert!(a_draft_is_left(&world), "{case}");
    }
}
