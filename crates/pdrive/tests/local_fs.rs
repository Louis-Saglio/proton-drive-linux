//! The local executor (ticket 013): each scenario runs on the disk (`DiskFs`, a temporary folder
//! with its XDG trash in a temporary `XDG_DATA_HOME`) and in memory (`MemoryFs`), which must
//! behave the same. Nothing is ever replaced nor lost: a publication over a name that appeared
//! is refused, a replacement keeps an edit made during the download as a conflict copy, the
//! trash receives files and folders with a correct `.trashinfo` and never overwrites an entry,
//! the startup cleanup sends exchanged-out versions to the trash.

#![cfg(test)]

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use pdrive::local::fs::DiskFs;
use pdrive::local::memory::{MemoryFs, MemoryNode};
use pdrive::local::scan::HashPolicy;
use pdrive::local::{
    CreateDirError, Durability, LocalFs, MoveError, OpenSourceError, PreviousVersion,
    PublishNewError, RenameToConflictCopyError, ReplaceError, SyncedVersion, TrashError,
    TrashExpectation,
};
use pdrive_engine::{
    ConflictLabel, ConflictTime, DeviceName, LocalEntryKind, LocalExpectation, LocalFileState,
    LocalIdentity, LocalName, LocalPath, NodeName, Sha1Digest,
};

fn path(text: &str) -> LocalPath {
    LocalPath::new(
        text.split('/')
            .map(|component| NodeName::new(component.to_owned()).unwrap())
            .collect(),
    )
    .unwrap()
}

fn now() -> ConflictTime {
    ConflictTime::new(2026, 11, 28, 14, 30, 5).unwrap()
}

fn label() -> ConflictLabel {
    ConflictLabel {
        device: DeviceName::new("laptop".to_owned()).unwrap(),
        time: now(),
    }
}

/// What a scenario sees of a world.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrashedItem {
    /// Relative to the root.
    original: String,
    /// The entry's name in the trash.
    entry: String,
}

/// A synced folder and its trash, on the disk or in memory, and what the user does to it.
trait World {
    type Fs: LocalFs;
    fn fs(&mut self) -> &mut Self::Fs;
    fn mkdir(&mut self, path: &str);
    /// Writes in place (same inode when the file exists).
    fn write(&mut self, path: &str, content: &[u8]);
    /// Saves the way many editors do: a new inode renamed over the file.
    fn save_atomically(&mut self, path: &str, content: &[u8]);
    /// Writes as many bytes over the file in place and puts its modification time back, as
    /// `cp -p` or `touch -r` do: only the content changes.
    fn overwrite_keeping_signature(&mut self, path: &str, content: &[u8]);
    fn symlink_away(&mut self, path: &str);
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    /// Sorted names of a folder (`""` for the root), `.pdrive` left out.
    fn names(&self, folder: &str) -> Vec<String>;
    fn trashed(&self) -> Vec<TrashedItem>;
    /// A file in a trash entry (`""` for the entry itself).
    fn trashed_file(&self, entry: &str, relative: &str) -> Option<Vec<u8>>;
    fn temporaries(&self) -> Vec<String>;
    fn put_leftover(&mut self, name: &str, content: &[u8]);
    /// What was written outside the synced folder through a link (must stay empty).
    fn outside(&self) -> usize;
}

struct Disk {
    _scratch: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    away: PathBuf,
    fs: DiskFs,
}

impl Disk {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("Proton Drive");
        let data = scratch.path().join("data");
        let away = scratch.path().join("away");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&away).unwrap();
        let fs = DiskFs::open(&root, &data).unwrap();
        Self {
            _scratch: scratch,
            root,
            data,
            away,
            fs,
        }
    }

    fn at(&self, path: &str) -> PathBuf {
        if path.is_empty() {
            self.root.clone()
        } else {
            self.root.join(path)
        }
    }
}

fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            decoded.push(u8::from_str_radix(&text[index + 1..index + 3], 16).unwrap());
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).unwrap()
}

impl World for Disk {
    type Fs = DiskFs;

    fn fs(&mut self) -> &mut DiskFs {
        &mut self.fs
    }

    fn mkdir(&mut self, path: &str) {
        std::fs::create_dir(self.at(path)).unwrap();
    }

    fn write(&mut self, path: &str, content: &[u8]) {
        std::fs::write(self.at(path), content).unwrap();
    }

    fn save_atomically(&mut self, path: &str, content: &[u8]) {
        let saved = self.away.join("editor-save");
        std::fs::write(&saved, content).unwrap();
        std::fs::rename(&saved, self.at(path)).unwrap();
    }

    fn overwrite_keeping_signature(&mut self, path: &str, content: &[u8]) {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(self.at(path))
            .unwrap();
        let before = file.metadata().unwrap();
        assert_eq!(before.len(), content.len() as u64);
        file.write_all(content).unwrap();
        // `utimensat`, to the nanosecond, as `touch -r` does.
        file.set_modified(before.modified().unwrap()).unwrap();
    }

    fn symlink_away(&mut self, path: &str) {
        std::os::unix::fs::symlink(&self.away, self.at(path)).unwrap();
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(self.at(path)).ok()
    }

    fn names(&self, folder: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.at(folder))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !(folder.is_empty() && name == ".pdrive"))
            .collect();
        names.sort();
        names
    }

    fn trashed(&self) -> Vec<TrashedItem> {
        let info = self.data.join("Trash/info");
        let Ok(entries) = std::fs::read_dir(&info) else {
            return Vec::new();
        };
        let canonical = std::fs::canonicalize(&self.root).unwrap();
        let mut items: Vec<TrashedItem> = entries
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                let content = std::fs::read_to_string(entry.path()).unwrap();
                let original = content
                    .lines()
                    .find_map(|line| line.strip_prefix("Path="))
                    .map(percent_decoded)
                    .unwrap();
                let relative = Path::new(&original)
                    .strip_prefix(&canonical)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                TrashedItem {
                    original: relative,
                    entry: name.strip_suffix(".trashinfo").unwrap().to_owned(),
                }
            })
            .collect();
        items.sort_by(|a, b| a.entry.cmp(&b.entry));
        items
    }

    fn trashed_file(&self, entry: &str, relative: &str) -> Option<Vec<u8>> {
        let mut location = self.data.join("Trash/files").join(entry);
        if !relative.is_empty() {
            location = location.join(relative);
        }
        std::fs::read(location).ok()
    }

    fn temporaries(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(".pdrive/tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn put_leftover(&mut self, name: &str, content: &[u8]) {
        std::fs::write(self.root.join(".pdrive/tmp").join(name), content).unwrap();
    }

    fn outside(&self) -> usize {
        std::fs::read_dir(&self.away).unwrap().count()
    }
}

struct Memory {
    fs: MemoryFs,
}

impl Memory {
    fn new() -> Self {
        Self {
            fs: MemoryFs::new(),
        }
    }
}

impl World for Memory {
    type Fs = MemoryFs;

    fn fs(&mut self) -> &mut MemoryFs {
        &mut self.fs
    }

    fn mkdir(&mut self, text: &str) {
        self.fs.create_folder(&path(text)).unwrap();
    }

    fn write(&mut self, text: &str, content: &[u8]) {
        self.fs.write_file(&path(text), content).unwrap();
    }

    fn save_atomically(&mut self, text: &str, content: &[u8]) {
        self.fs.save_file_atomically(&path(text), content).unwrap();
    }

    fn overwrite_keeping_signature(&mut self, text: &str, content: &[u8]) {
        self.fs
            .overwrite_keeping_signature(&path(text), content)
            .unwrap();
    }

    fn symlink_away(&mut self, text: &str) {
        self.fs.create_symlink(&path(text)).unwrap();
    }

    fn read(&self, text: &str) -> Option<Vec<u8>> {
        self.fs.read(&path(text)).map(<[u8]>::to_vec)
    }

    fn names(&self, folder: &str) -> Vec<String> {
        let depth = if folder.is_empty() {
            1
        } else {
            folder.split('/').count() + 1
        };
        let mut names: Vec<String> = self
            .fs
            .tree()
            .keys()
            .filter(|key| key.len() == depth)
            .filter(|key| {
                folder.is_empty()
                    || key[..depth - 1]
                        .iter()
                        .map(NodeName::as_str)
                        .collect::<Vec<_>>()
                        .join("/")
                        == folder
            })
            .map(|key| key.last().unwrap().as_str().to_owned())
            .collect();
        names.sort();
        names
    }

    fn trashed(&self) -> Vec<TrashedItem> {
        let mut items: Vec<TrashedItem> = self
            .fs
            .trashed()
            .iter()
            .map(|item| TrashedItem {
                original: item.original.to_string(),
                entry: item
                    .trashed_as
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
            })
            .collect();
        items.sort_by(|a, b| a.entry.cmp(&b.entry));
        items
    }

    fn trashed_file(&self, entry: &str, relative: &str) -> Option<Vec<u8>> {
        let item = self
            .fs
            .trashed()
            .iter()
            .find(|item| item.trashed_as.file_name().unwrap() == entry)?;
        let key: Vec<NodeName> = if relative.is_empty() {
            Vec::new()
        } else {
            path(relative).components().to_vec()
        };
        match item.nodes.get(&key)? {
            MemoryNode::File { content, .. } => Some(content.clone()),
            _ => None,
        }
    }

    fn temporaries(&self) -> Vec<String> {
        self.fs
            .temporaries()
            .iter()
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    fn put_leftover(&mut self, name: &str, content: &[u8]) {
        self.fs
            .put_temporary(NodeName::new(name.to_owned()).unwrap(), content);
    }

    fn outside(&self) -> usize {
        0
    }
}

/// Scans and returns, by path, each entry's identity and, for a file, its state.
fn observed<W: World>(world: &mut W) -> BTreeMap<String, (LocalIdentity, Option<LocalFileState>)> {
    let scan = world.fs().scan(&HashPolicy::default()).unwrap();
    let entries = scan.observation.entries();
    let mut paths: Vec<String> = Vec::new();
    let mut found = BTreeMap::new();
    for entry in entries {
        let LocalName::Valid(name) = &entry.name else {
            paths.push(String::from("\u{fffd}"));
            continue;
        };
        let full = match entry.parent {
            None => name.as_str().to_owned(),
            Some(parent) => format!("{}/{}", paths[parent.0], name),
        };
        let state = match &entry.kind {
            LocalEntryKind::File(file) => Some(LocalFileState {
                identity: entry.identity,
                signature: file.signature,
            }),
            _ => None,
        };
        found.insert(full.clone(), (entry.identity, state));
        paths.push(full);
    }
    found
}

fn file_state<W: World>(world: &mut W, text: &str) -> LocalFileState {
    observed(world)[text].1.unwrap()
}

fn folder_identity<W: World>(world: &mut W, text: &str) -> LocalIdentity {
    observed(world)[text].0
}

/// The file as `synced` would record it: its state and the SHA-1 of its content.
fn synced_version<W: World>(world: &mut W, text: &str) -> SyncedVersion {
    use sha1::Digest as _;
    SyncedVersion {
        state: file_state(world, text),
        sha1: Some(Sha1Digest(
            sha1::Sha1::digest(world.read(text).unwrap()).into(),
        )),
    }
}

fn download<W: World>(world: &mut W, content: &[u8]) -> <W::Fs as LocalFs>::Temp {
    let mut temp = world.fs().create_temp().unwrap();
    temp.write_all(content).unwrap();
    temp
}

// =============================================================================================
// Scenarios
// =============================================================================================

fn a_download_takes_a_free_name_as_written<W: World>(world: &mut W) {
    world.mkdir("docs");
    let temp = download(world, b"remote content");
    let published = world
        .fs()
        .publish_new(temp, &path("docs/report.pdf"))
        .unwrap();
    assert_eq!(published.durability, Durability::Durable);
    assert_eq!(world.read("docs/report.pdf").unwrap(), b"remote content");
    assert_eq!(file_state(world, "docs/report.pdf"), published.state);
    assert!(world.temporaries().is_empty());
}

fn a_name_that_appeared_meanwhile_is_never_replaced<W: World>(world: &mut W) {
    let temp = download(world, b"remote content");
    world.write("notes.txt", b"written by the user meanwhile");
    let refused = world.fs().publish_new(temp, &path("notes.txt"));
    assert!(
        matches!(refused, Err(PublishNewError::Taken(_))),
        "{refused:?}"
    );
    assert_eq!(
        world.read("notes.txt").unwrap(),
        b"written by the user meanwhile"
    );
    assert_eq!(world.names(""), vec!["notes.txt"]);
    assert!(world.temporaries().is_empty());
    assert!(world.trashed().is_empty());
}

fn a_download_is_never_written_through_a_link_nor_into_a_missing_folder<W: World>(world: &mut W) {
    world.symlink_away("link");
    let temp = download(world, b"x");
    let refused = world.fs().publish_new(temp, &path("link/file"));
    assert!(
        matches!(refused, Err(PublishNewError::ParentChanged(_))),
        "{refused:?}"
    );
    let temp = download(world, b"x");
    let refused = world.fs().publish_new(temp, &path("missing/file"));
    assert!(
        matches!(refused, Err(PublishNewError::ParentChanged(_))),
        "{refused:?}"
    );
    let temp = download(world, b"x");
    let refused = world.fs().publish_new(temp, &path(".pdrive/file"));
    assert!(
        matches!(refused, Err(PublishNewError::Reserved(_))),
        "{refused:?}"
    );
    assert_eq!(world.outside(), 0);
    assert!(world.temporaries().is_empty());
}

fn a_replacement_of_the_synced_version_leaves_nothing_behind<W: World>(world: &mut W) {
    world.write("a.txt", b"synced version");
    let expected = synced_version(world, "a.txt");
    let temp = download(world, b"new remote version");
    let replaced = world
        .fs()
        .replace(temp, &path("a.txt"), &expected, &label())
        .unwrap();
    assert_eq!(replaced.previous, PreviousVersion::Removed);
    assert_eq!(replaced.durability, Durability::Durable);
    assert_eq!(world.read("a.txt").unwrap(), b"new remote version");
    assert_eq!(file_state(world, "a.txt"), replaced.state);
    assert_eq!(world.names(""), vec!["a.txt"]);
    assert!(world.temporaries().is_empty());
    assert!(world.trashed().is_empty());
}

fn an_edit_made_during_the_download_is_kept_as_a_conflict_copy<W: World>(world: &mut W) {
    world.mkdir("d");
    world.write("d/a.txt", b"synced version");
    let expected = synced_version(world, "d/a.txt");
    // Prepared (downloaded, verified), then the user edits before the exchange.
    let temp = download(world, b"new remote version");
    world.write("d/a.txt", b"edited during the download");
    let replaced = world
        .fs()
        .replace(temp, &path("d/a.txt"), &expected, &label())
        .unwrap();
    let copy_name = "a (conflicted copy laptop 2026-11-28 143005).txt";
    let PreviousVersion::KeptAsConflictCopy { copy } = &replaced.previous else {
        panic!("{:?}", replaced.previous)
    };
    assert_eq!(copy, &path(&format!("d/{copy_name}")));
    assert_eq!(
        file_state(world, &format!("d/{copy_name}")).identity,
        expected.state.identity,
        "the edited inode is the copy"
    );
    assert_eq!(world.read("d/a.txt").unwrap(), b"new remote version");
    assert_eq!(
        world.read(&format!("d/{copy_name}")).unwrap(),
        b"edited during the download"
    );
    assert_eq!(world.names("d"), vec![copy_name, "a.txt"]);
    assert!(world.temporaries().is_empty());
}

fn an_atomic_save_during_the_download_is_kept_as_a_conflict_copy<W: World>(world: &mut W) {
    world.write("a.txt", b"synced version");
    // The name a first copy would take is already used: the copy gets the next number.
    world.write(
        "a (conflicted copy laptop 2026-11-28 143005).txt",
        b"older copy",
    );
    let expected = synced_version(world, "a.txt");
    let temp = download(world, b"new remote version");
    world.save_atomically("a.txt", b"saved by an editor");
    let replaced = world
        .fs()
        .replace(temp, &path("a.txt"), &expected, &label())
        .unwrap();
    let copy_name = "a (conflicted copy laptop 2026-11-28 143005 2).txt";
    assert!(
        matches!(&replaced.previous, PreviousVersion::KeptAsConflictCopy { copy, .. } if *copy == path(copy_name)),
        "{:?}",
        replaced.previous
    );
    assert_eq!(world.read(copy_name).unwrap(), b"saved by an editor");
    assert_eq!(
        world
            .read("a (conflicted copy laptop 2026-11-28 143005).txt")
            .unwrap(),
        b"older copy"
    );
    assert_eq!(world.read("a.txt").unwrap(), b"new remote version");
}

/// Same size, mtime put back (`cp -p`, `touch -r`): only the content tells the edit from the
/// synced version, which alone may be removed (review 025, ARCHITECTURE § 8.2).
fn an_edit_that_keeps_size_and_mtime_is_kept_as_a_conflict_copy<W: World>(world: &mut W) {
    world.write("a.txt", b"synced version");
    let expected = synced_version(world, "a.txt");
    let temp = download(world, b"new remote version");
    world.overwrite_keeping_signature("a.txt", b"SYNCED VERSION");
    assert_eq!(file_state(world, "a.txt"), expected.state);
    let replaced = world
        .fs()
        .replace(temp, &path("a.txt"), &expected, &label())
        .unwrap();
    let copy_name = "a (conflicted copy laptop 2026-11-28 143005).txt";
    assert!(
        matches!(&replaced.previous, PreviousVersion::KeptAsConflictCopy { copy } if *copy == path(copy_name)),
        "{:?}",
        replaced.previous
    );
    assert_eq!(world.read(copy_name).unwrap(), b"SYNCED VERSION");
    assert_eq!(world.read("a.txt").unwrap(), b"new remote version");
    assert!(world.temporaries().is_empty());
}

/// Without the recorded content, nothing proves the version that leaves unchanged: kept.
fn a_version_without_a_recorded_digest_is_kept_as_a_conflict_copy<W: World>(world: &mut W) {
    world.write("a.txt", b"synced version");
    let expected = SyncedVersion {
        sha1: None,
        ..synced_version(world, "a.txt")
    };
    let temp = download(world, b"new remote version");
    let replaced = world
        .fs()
        .replace(temp, &path("a.txt"), &expected, &label())
        .unwrap();
    assert!(
        matches!(
            replaced.previous,
            PreviousVersion::KeptAsConflictCopy { .. }
        ),
        "{:?}",
        replaced.previous
    );
    assert_eq!(
        world
            .read("a (conflicted copy laptop 2026-11-28 143005).txt")
            .unwrap(),
        b"synced version"
    );
}

fn a_replacement_whose_target_went_away_changes_nothing<W: World>(world: &mut W) {
    world.write("a.txt", b"synced version");
    let expected = synced_version(world, "a.txt");
    let temp = download(world, b"new");
    assert!(
        world
            .fs()
            .trash(
                &path("a.txt"),
                &TrashExpectation::File(expected.state),
                now()
            )
            .is_ok()
    );
    let refused = world
        .fs()
        .replace(temp, &path("a.txt"), &expected, &label());
    assert!(
        matches!(refused, Err(ReplaceError::TargetChanged(_))),
        "{refused:?}"
    );
    assert!(world.names("").is_empty());
    world.mkdir("a.txt");
    let temp = download(world, b"new");
    let refused = world
        .fs()
        .replace(temp, &path("a.txt"), &expected, &label());
    assert!(
        matches!(refused, Err(ReplaceError::TargetChanged(_))),
        "{refused:?}"
    );
    assert!(world.temporaries().is_empty());
}

fn a_trashed_file_keeps_its_place_and_content_in_the_trash<W: World>(world: &mut W) {
    world.mkdir("été 2026");
    world.write("été 2026/100% done.txt", b"content");
    let expected = file_state(world, "été 2026/100% done.txt");
    let trashed = world
        .fs()
        .trash(
            &path("été 2026/100% done.txt"),
            &TrashExpectation::File(expected),
            now(),
        )
        .unwrap();
    assert!(trashed.trashed_as.ends_with("files/100% done.txt"));
    assert!(world.names("été 2026").is_empty());
    assert_eq!(
        world.trashed(),
        vec![TrashedItem {
            original: "été 2026/100% done.txt".to_owned(),
            entry: "100% done.txt".to_owned(),
        }]
    );
    assert_eq!(world.trashed_file("100% done.txt", "").unwrap(), b"content");
}

fn two_trashed_files_of_the_same_name_never_overwrite_each_other<W: World>(world: &mut W) {
    world.mkdir("one");
    world.mkdir("two");
    world.write("one/same.txt", b"first");
    world.write("two/same.txt", b"second");
    for (text, _) in [("one/same.txt", 1), ("two/same.txt", 2)] {
        let expected = file_state(world, text);
        world
            .fs()
            .trash(&path(text), &TrashExpectation::File(expected), now())
            .unwrap();
    }
    let trashed = world.trashed();
    assert_eq!(
        trashed,
        vec![
            TrashedItem {
                original: "one/same.txt".to_owned(),
                entry: "same.txt".to_owned(),
            },
            TrashedItem {
                original: "two/same.txt".to_owned(),
                entry: "same.txt.2".to_owned(),
            },
        ]
    );
    assert_eq!(world.trashed_file("same.txt", "").unwrap(), b"first");
    assert_eq!(world.trashed_file("same.txt.2", "").unwrap(), b"second");
}

fn a_file_that_changed_since_the_scan_is_not_trashed<W: World>(world: &mut W) {
    world.write("a.txt", b"scanned");
    let expected = file_state(world, "a.txt");
    world.write("a.txt", b"edited since");
    let refused = world
        .fs()
        .trash(&path("a.txt"), &TrashExpectation::File(expected), now());
    assert!(
        matches!(refused, Err(TrashError::Changed(_))),
        "{refused:?}"
    );
    assert_eq!(world.read("a.txt").unwrap(), b"edited since");
    assert!(world.trashed().is_empty());
}

fn a_folder_goes_to_the_trash_whole_and_only_as_scanned<W: World>(world: &mut W) {
    world.mkdir("f");
    world.mkdir("f/sub");
    world.write("f/sub/deep.txt", b"deep");
    world.write("f/top.txt", b"top");
    let scan = world.fs().scan(&HashPolicy::default()).unwrap();
    let identity = folder_identity(world, "f");
    let expected = TrashExpectation::for_action(
        &LocalExpectation::Folder(identity),
        &path("f"),
        &scan.observation,
    )
    .unwrap();

    // Something new in it since the scan: refused, nothing moved.
    world.write("f/sub/new.txt", b"new");
    let refused = world.fs().trash(&path("f"), &expected, now());
    assert!(
        matches!(refused, Err(TrashError::Changed(_))),
        "{refused:?}"
    );
    assert_eq!(world.names("f/sub"), vec!["deep.txt", "new.txt"]);

    // As scanned again: the whole folder goes, with its content.
    let scan = world.fs().scan(&HashPolicy::default()).unwrap();
    let expected = TrashExpectation::for_action(
        &LocalExpectation::Folder(identity),
        &path("f"),
        &scan.observation,
    )
    .unwrap();
    world.fs().trash(&path("f"), &expected, now()).unwrap();
    assert!(world.names("").is_empty());
    assert_eq!(world.trashed_file("f", "sub/deep.txt").unwrap(), b"deep");
    assert_eq!(world.trashed_file("f", "sub/new.txt").unwrap(), b"new");
    assert_eq!(world.trashed_file("f", "top.txt").unwrap(), b"top");
}

fn an_edit_inside_a_folder_since_the_scan_keeps_it_out_of_the_trash<W: World>(world: &mut W) {
    world.mkdir("f");
    world.write("f/a.txt", b"scanned");
    let scan = world.fs().scan(&HashPolicy::default()).unwrap();
    let identity = folder_identity(world, "f");
    let expected = TrashExpectation::for_action(
        &LocalExpectation::Folder(identity),
        &path("f"),
        &scan.observation,
    )
    .unwrap();
    world.write("f/a.txt", b"edited");
    assert!(matches!(
        world.fs().trash(&path("f"), &expected, now()),
        Err(TrashError::Changed(_))
    ));
    // Wrong identity: another folder of the same name.
    let other = TrashExpectation::for_action(
        &LocalExpectation::Folder(LocalIdentity {
            device: identity.device,
            inode: identity.inode + 1000,
        }),
        &path("f"),
        &scan.observation,
    );
    assert_eq!(other, None);
    assert_eq!(world.read("f/a.txt").unwrap(), b"edited");
    assert!(world.trashed().is_empty());
}

fn moves_check_the_identity_and_never_replace<W: World>(world: &mut W) {
    world.mkdir("d");
    world.write("a.txt", b"a");
    world.write("b.txt", b"b");
    let a = file_state(world, "a.txt");
    let b = file_state(world, "b.txt");
    let refused =
        world
            .fs()
            .move_node(&path("a.txt"), &path("d/a.txt"), &LocalExpectation::File(b));
    assert!(
        matches!(refused, Err(MoveError::SourceChanged(_))),
        "{refused:?}"
    );
    let refused = world
        .fs()
        .move_node(&path("a.txt"), &path("b.txt"), &LocalExpectation::File(a));
    assert!(matches!(refused, Err(MoveError::Taken(_))), "{refused:?}");
    assert_eq!(world.read("b.txt").unwrap(), b"b");
    world
        .fs()
        .move_node(&path("a.txt"), &path("d/a.txt"), &LocalExpectation::File(a))
        .unwrap();
    assert_eq!(world.read("d/a.txt").unwrap(), b"a");
    assert_eq!(file_state(world, "d/a.txt"), a);

    // A folder moves with its content.
    let d = folder_identity(world, "d");
    world
        .fs()
        .move_node(&path("d"), &path("e"), &LocalExpectation::Folder(d))
        .unwrap();
    assert_eq!(world.read("e/a.txt").unwrap(), b"a");
    let refused = world.fs().move_node(
        &path("e"),
        &path("f"),
        &LocalExpectation::Folder(LocalIdentity {
            device: d.device,
            inode: d.inode + 1000,
        }),
    );
    assert!(
        matches!(refused, Err(MoveError::SourceChanged(_))),
        "{refused:?}"
    );
}

fn conflict_copies_take_only_a_free_name<W: World>(world: &mut W) {
    world.write("a.txt", b"local version");
    world.write("taken.txt", b"someone else");
    let a = file_state(world, "a.txt");
    let refused = world.fs().rename_to_conflict_copy(
        &path("a.txt"),
        &path("taken.txt"),
        &LocalExpectation::File(a),
    );
    assert!(
        matches!(refused, Err(RenameToConflictCopyError::Taken(_))),
        "{refused:?}"
    );
    world
        .fs()
        .rename_to_conflict_copy(
            &path("a.txt"),
            &path("a (conflicted copy).txt"),
            &LocalExpectation::File(a),
        )
        .unwrap();
    assert_eq!(
        world.read("a (conflicted copy).txt").unwrap(),
        b"local version"
    );
    assert_eq!(world.read("taken.txt").unwrap(), b"someone else");
}

fn folders_are_created_at_free_names_only<W: World>(world: &mut W) {
    let identity = world.fs().create_dir(&path("new")).unwrap();
    assert_eq!(folder_identity(world, "new"), identity);
    assert!(matches!(
        world.fs().create_dir(&path("new")),
        Err(CreateDirError::Taken(_))
    ));
    assert!(matches!(
        world.fs().create_dir(&path("missing/new")),
        Err(CreateDirError::ParentChanged(_))
    ));
    assert!(matches!(
        world.fs().create_dir(&path(".pdrive/new")),
        Err(CreateDirError::Reserved(_))
    ));
}

fn the_startup_cleanup_removes_downloads_and_trashes_what_left_by_exchange<W: World>(
    world: &mut W,
) {
    world.put_leftover("part-0123456789abcdef", b"half a download");
    world.put_leftover("swap-fedcba9876543210-report.pdf", b"the user's version");
    world.put_leftover("unknown", b"never pdrive's");
    let cleanup = world.fs().clean_temporaries(now()).unwrap();
    assert_eq!(cleanup.removed_partial, 1);
    assert_eq!(cleanup.trashed.len(), 2);
    assert!(cleanup.stuck.is_empty());
    assert!(world.temporaries().is_empty());
    let trashed = world.trashed();
    let entries: Vec<&str> = trashed.iter().map(|item| item.entry.as_str()).collect();
    assert_eq!(entries, vec!["report.pdf", "unknown"]);
    assert_eq!(
        world.trashed_file("report.pdf", "").unwrap(),
        b"the user's version"
    );
    assert_eq!(
        trashed[0].original,
        ".pdrive/tmp/swap-fedcba9876543210-report.pdf"
    );
}

fn an_upload_reads_the_file_only_if_it_is_as_scanned<W: World>(world: &mut W) {
    use std::io::Read as _;
    world.write("report.txt", b"version one");
    let scanned = file_state(world, "report.txt");
    let mut source = world
        .fs()
        .open_source(&path("report.txt"), &scanned)
        .unwrap();
    let mut read = Vec::new();
    source.read_to_end(&mut read).unwrap();
    assert_eq!(read, b"version one");

    // Edited since the scan: not read at all, whatever its content.
    world.write("report.txt", b"version two, longer");
    assert!(matches!(
        world.fs().open_source(&path("report.txt"), &scanned),
        Err(OpenSourceError::SourceChanged(_))
    ));
    // A link, or nothing: the same, and nothing outside the folder is read.
    world.symlink_away("linked.txt");
    for name in ["linked.txt", "missing.txt"] {
        assert!(matches!(
            world.fs().open_source(&path(name), &scanned),
            Err(OpenSourceError::SourceChanged(_))
        ));
    }
    assert!(matches!(
        world
            .fs()
            .open_source(&path("missing/report.txt"), &scanned),
        Err(OpenSourceError::ParentChanged(_))
    ));
    assert!(matches!(
        world.fs().open_source(&path(".pdrive/root-id"), &scanned),
        Err(OpenSourceError::Reserved(_))
    ));
}

macro_rules! on_disk_and_in_memory {
    ($($scenario:ident),* $(,)?) => {
        mod disk {
            use super::*;
            $(#[test] fn $scenario() { super::$scenario(&mut Disk::new()); })*
        }
        mod memory {
            use super::*;
            $(#[test] fn $scenario() { super::$scenario(&mut Memory::new()); })*
        }
    };
}

on_disk_and_in_memory!(
    a_download_takes_a_free_name_as_written,
    a_name_that_appeared_meanwhile_is_never_replaced,
    a_download_is_never_written_through_a_link_nor_into_a_missing_folder,
    a_replacement_of_the_synced_version_leaves_nothing_behind,
    an_edit_made_during_the_download_is_kept_as_a_conflict_copy,
    an_atomic_save_during_the_download_is_kept_as_a_conflict_copy,
    an_edit_that_keeps_size_and_mtime_is_kept_as_a_conflict_copy,
    a_version_without_a_recorded_digest_is_kept_as_a_conflict_copy,
    a_replacement_whose_target_went_away_changes_nothing,
    a_trashed_file_keeps_its_place_and_content_in_the_trash,
    two_trashed_files_of_the_same_name_never_overwrite_each_other,
    a_file_that_changed_since_the_scan_is_not_trashed,
    a_folder_goes_to_the_trash_whole_and_only_as_scanned,
    an_edit_inside_a_folder_since_the_scan_keeps_it_out_of_the_trash,
    moves_check_the_identity_and_never_replace,
    conflict_copies_take_only_a_free_name,
    folders_are_created_at_free_names_only,
    the_startup_cleanup_removes_downloads_and_trashes_what_left_by_exchange,
    an_upload_reads_the_file_only_if_it_is_as_scanned,
);

// =============================================================================================
// The disk only: the trash's files and the temporary folder as other programs see them
// =============================================================================================

#[test]
fn the_trash_info_names_the_original_place_encoded_and_the_local_date() {
    let mut world = Disk::new();
    world.mkdir("a b");
    world.write("a b/é%.txt", b"x");
    let expected = file_state(&mut world, "a b/é%.txt");
    world
        .fs()
        .trash(
            &path("a b/é%.txt"),
            &TrashExpectation::File(expected),
            now(),
        )
        .unwrap();
    let canonical = std::fs::canonicalize(&world.root).unwrap();
    let info = std::fs::read_to_string(world.data.join("Trash/info/é%.txt.trashinfo")).unwrap();
    let encoded_root = pdrive::local::trash::encode_trash_path(&canonical);
    assert_eq!(
        info,
        format!(
            "[Trash Info]\nPath={encoded_root}/a%20b/%C3%A9%25.txt\n\
             DeletionDate=2026-11-28T14:30:05\n"
        )
    );
    assert!(encoded_root.contains("Proton%20Drive"));
    let mode = std::fs::metadata(world.data.join("Trash/info/é%.txt.trashinfo"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_folder_holding_a_name_that_is_not_utf8_is_never_trashed_on_a_snapshot() {
    use std::os::unix::ffi::OsStrExt;
    let mut world = Disk::new();
    world.mkdir("f");
    std::fs::write(
        world
            .root
            .join("f")
            .join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")),
        b"latin-1 name",
    )
    .unwrap();
    let scan = world.fs().scan(&HashPolicy::default()).unwrap();
    let identity = folder_identity(&mut world, "f");
    assert_eq!(
        TrashExpectation::for_action(
            &LocalExpectation::Folder(identity),
            &path("f"),
            &scan.observation
        ),
        None
    );
}

#[test]
fn the_temporary_folder_is_private_and_a_link_in_its_place_is_refused() {
    let world = Disk::new();
    let mode = std::fs::metadata(world.root.join(".pdrive/tmp"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("root");
    std::fs::create_dir_all(root.join(".pdrive")).unwrap();
    std::os::unix::fs::symlink(scratch.path(), root.join(".pdrive/tmp")).unwrap();
    assert!(DiskFs::open(&root, &scratch.path().join("data")).is_err());
    assert!(DiskFs::open(Path::new("relative/root"), &scratch.path().join("data")).is_err());
}

#[test]
fn a_crash_between_the_exchange_and_its_check_leaves_the_users_version_to_the_trash() {
    // What a replacement interrupted right after `RENAME_EXCHANGE` leaves: the new version in
    // place, the user's in `.pdrive/tmp/swap-…`. A restart sends the latter to the trash.
    let mut world = Disk::new();
    world.write("a.txt", b"user's edit");
    world.put_leftover("swap-00000000000000aa-a.txt", b"user's older version");
    let cleanup = world.fs().clean_temporaries(now()).unwrap();
    assert_eq!(cleanup.trashed.len(), 1);
    assert_eq!(
        world.trashed_file("a.txt", "").unwrap(),
        b"user's older version"
    );
    assert_eq!(world.read("a.txt").unwrap(), b"user's edit");
}

// =============================================================================================
// In memory only: the races the disk cannot be made to produce on demand
// =============================================================================================

#[test]
fn an_edit_between_the_check_and_the_exchange_is_kept_as_a_conflict_copy() {
    let mut world = Memory::new();
    world.write("a.txt", b"synced version");
    let expected = synced_version(&mut world, "a.txt");
    let temp = download(&mut world, b"new remote version");
    world.fs.interfere_before_next_effect(|fs| {
        fs.write_file(&path("a.txt"), b"edited at the last moment")
            .unwrap();
    });
    let replaced = world
        .fs
        .replace(temp, &path("a.txt"), &expected, &label())
        .unwrap();
    assert!(matches!(
        replaced.previous,
        PreviousVersion::KeptAsConflictCopy { .. }
    ));
    assert_eq!(
        world
            .read("a (conflicted copy laptop 2026-11-28 143005).txt")
            .unwrap(),
        b"edited at the last moment"
    );
    assert_eq!(world.read("a.txt").unwrap(), b"new remote version");
}

#[test]
fn a_name_taken_between_the_check_and_the_publication_is_left_alone() {
    let mut world = Memory::new();
    let temp = download(&mut world, b"remote");
    world.fs.interfere_before_next_effect(|fs| {
        fs.write_file(&path("a.txt"), b"the user's").unwrap();
    });
    assert!(matches!(
        world.fs.publish_new(temp, &path("a.txt")),
        Err(PublishNewError::Taken(_))
    ));
    assert_eq!(world.read("a.txt").unwrap(), b"the user's");
    assert!(world.temporaries().is_empty());
}

#[test]
fn a_file_added_to_a_folder_as_it_goes_to_the_trash_goes_with_it_never_lost() {
    let mut world = Memory::new();
    world.mkdir("f");
    let scan = world.fs.scan(&HashPolicy::default()).unwrap();
    let identity = folder_identity(&mut world, "f");
    let expected = TrashExpectation::for_action(
        &LocalExpectation::Folder(identity),
        &path("f"),
        &scan.observation,
    )
    .unwrap();
    world.fs.interfere_before_next_effect(|fs| {
        fs.write_file(&path("f/late.txt"), b"late").unwrap();
    });
    world.fs.trash(&path("f"), &expected, now()).unwrap();
    assert_eq!(world.trashed_file("f", "late.txt").unwrap(), b"late");
}

#[test]
fn a_failed_effect_changes_nothing() {
    let mut world = Memory::new();
    world.write("a.txt", b"a");
    let a = file_state(&mut world, "a.txt");
    world.fs.fail_next_effect();
    assert!(matches!(
        world
            .fs
            .move_node(&path("a.txt"), &path("b.txt"), &LocalExpectation::File(a)),
        Err(MoveError::Io { .. })
    ));
    assert_eq!(world.names(""), vec!["a.txt"]);
    let temp = download(&mut world, b"remote");
    world.fs.fail_next_effect();
    assert!(world.fs.publish_new(temp, &path("b.txt")).is_err());
    assert_eq!(world.names(""), vec!["a.txt"]);
    assert!(world.temporaries().is_empty());
}

#[test]
fn a_file_written_while_it_is_read_for_an_upload_fails_the_read_at_its_end() {
    use std::io::{Read as _, Write as _};
    let mut world = Disk::new();
    world.write("report.txt", b"version one, the whole of it");
    let scanned = file_state(&mut world, "report.txt");
    let mut source = world
        .fs()
        .open_source(&path("report.txt"), &scanned)
        .unwrap();
    let mut start = [0_u8; 8];
    source.read_exact(&mut start).unwrap();
    // Written in place, same size, while the upload reads it: what was read mixes versions.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(world.at("report.txt"))
        .unwrap();
    file.write_all(b"VERSION TWO").unwrap();
    drop(file);
    let mut rest = Vec::new();
    let error = source.read_to_end(&mut rest).unwrap_err();
    assert!(
        error.to_string().contains("changed while it was read"),
        "{error}"
    );

    // Untouched, the same read goes to its end.
    world.write("quiet.txt", b"nobody writes here");
    let scanned = file_state(&mut world, "quiet.txt");
    let mut source = world
        .fs()
        .open_source(&path("quiet.txt"), &scanned)
        .unwrap();
    let mut read = Vec::new();
    source.read_to_end(&mut read).unwrap();
    assert_eq!(read, b"nobody writes here");
}
