//! inotify on the synced folder (`docs/DEVELOPER_GUIDE.md § Change detection, local`): one watch
//! per folder, added as folders appear. The events are never read as operations: they only say
//! *which paths* changed and *when*, which tells the daemon that a scan is worth doing and which
//! files are still being written (the scan itself is the truth). Whatever makes events go missing —
//! the kernel's queue overflowing, the watch limit, the root unmounted — is said to the daemon,
//! which then scans everything instead of trusting the silence.
//!
//! The watcher runs on its own thread so that the kernel's queue is drained while the daemon's
//! control thread is busy (a long transfer): events pile up in the channel, not in the kernel.
//!
//! A folder that vanished or is no longer a folder when its watch is added (`ENOENT`, `ENOTDIR`,
//! `ELOOP`) has nothing to watch and is not held as unwatched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pdrive_engine::RESERVED_ROOT_NAME;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;

/// What the watcher tells the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchSignal {
    /// Something happened at these paths, relative to the root: the path of the entry created,
    /// written, renamed or removed (both paths of a rename within the tree), or a folder's own
    /// path for what happens to the folder itself. A new folder's files come with it: they may
    /// have been written before its watch was in place.
    Changed(Vec<PathBuf>),
    /// Events were lost (the kernel's queue overflowed, or the root came back after it was
    /// lost): anything may have changed. Every folder has been watched again.
    EventsLost,
    /// Whether every folder has a watch, each time that changes (and once at the start).
    Coverage(Coverage),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// Every folder of the tree is watched: a change shows as an event.
    Complete,
    /// The watch limit (`/proc/sys/fs/inotify/max_user_watches`) is reached: some folders
    /// change unseen.
    LimitReached { watched: usize },
    /// The kernel refused the watch of these folders, for another reason than the limit
    /// (`EACCES`, `ENOMEM`…): they change unseen, and are tried again every minute. `first` and
    /// its `reason`, to say which.
    FoldersUnwatched {
        folders: usize,
        first: PathBuf,
        reason: Errno,
    },
    /// The root itself is not watched (missing, unmounted, replaced): tried again every second.
    RootUnwatched,
    /// inotify cannot be used at all.
    Unavailable(Errno),
}

/// What the watcher asks of the kernel for each folder.
const EVENTS: WatchFlags = WatchFlags::CREATE
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::CLOSE_WRITE)
    .union(WatchFlags::MODIFY)
    .union(WatchFlags::ATTRIB)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF)
    // A folder replaced by a link between its listing and its watch is not followed.
    .union(WatchFlags::DONT_FOLLOW)
    .union(WatchFlags::ONLYDIR);

/// How long the watcher waits for events before it looks at the root again, when lost.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How often the folders refused a watch are tried again: a `chmod` gives no event to the
/// watcher of a folder it cannot read.
const UNWATCHED_RETRY: Duration = Duration::from_mins(1);

/// One event as read, its name copied out of the reading buffer.
struct Event {
    watch: i32,
    flags: ReadFlags,
    name: Option<PathBuf>,
}

/// Why a folder could not be watched.
enum Refused {
    /// The watch limit: no more watches for anyone.
    Limit,
    /// Gone meanwhile, or not a folder any more: nothing to watch there.
    Gone,
    /// The folder is there, but the kernel refused its watch (`EACCES`, `ENOMEM`…).
    Folder(Errno),
}

struct Watches {
    inotify: OwnedFd,
    root: PathBuf,
    /// The path of each watched folder, relative to the root (empty for the root).
    paths: HashMap<i32, PathBuf>,
    root_watch: Option<i32>,
    /// Test seam: at most this many watches, as if `max_user_watches` were that low.
    limit: Option<usize>,
    /// The watch limit and the root; the folders refused one by one are in `unwatched`
    /// ([`Watches::coverage`] says both).
    coverage: Coverage,
    /// Folders the kernel refused to watch, by path, with why: they and what is below them
    /// change unseen until [`Watches::watch_again`] succeeds.
    unwatched: BTreeMap<PathBuf, Errno>,
}

impl Watches {
    fn add(&self, relative: &Path) -> Result<i32, Refused> {
        if self
            .limit
            .is_some_and(|max| self.paths.len() >= max && !relative.as_os_str().is_empty())
        {
            return Err(Refused::Limit);
        }
        match inotify::add_watch(&self.inotify, self.root.join(relative), EVENTS) {
            Ok(watch) => Ok(watch),
            Err(Errno::NOSPC) => Err(Refused::Limit),
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Err(Refused::Gone),
            Err(error) => Err(Refused::Folder(error)),
        }
    }

    /// What is watched, as the daemon is told: a folder refused its watch makes it partial.
    fn coverage(&self) -> Coverage {
        match (&self.coverage, self.unwatched.first_key_value()) {
            (Coverage::Complete, Some((first, reason))) => Coverage::FoldersUnwatched {
                folders: self.unwatched.len(),
                first: first.clone(),
                reason: *reason,
            },
            (coverage, _) => coverage.clone(),
        }
    }

    /// Watches `start` and every folder below it (on the root's file system, never through a
    /// link); returns the files and folders found, for the daemon to treat as just written.
    /// Stops at the watch limit; a folder refused its watch is remembered, not walked.
    fn add_tree(&mut self, start: &Path, root_device: u64) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![start.to_path_buf()];
        while let Some(folder) = pending.pop() {
            match self.add(&folder) {
                Ok(watch) => {
                    self.unwatched.remove(&folder);
                    self.paths.insert(watch, folder.clone());
                }
                Err(Refused::Limit) => {
                    self.coverage = Coverage::LimitReached {
                        watched: self.paths.len(),
                    };
                    return found;
                }
                Err(Refused::Gone) => continue,
                Err(Refused::Folder(reason)) => {
                    self.unwatched.insert(folder, reason);
                    continue;
                }
            }
            let Ok(entries) = std::fs::read_dir(self.root.join(&folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                // The root's `.pdrive/` (marker, temporary files) is pdrive's own: not watched.
                if folder.as_os_str().is_empty() && name == OsStr::new(RESERVED_ROOT_NAME) {
                    continue;
                }
                let path = folder.join(&name);
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                found.push(path.clone());
                if kind.is_dir()
                    && entry
                        .metadata()
                        .is_ok_and(|metadata| metadata.dev() == root_device)
                {
                    pending.push(path);
                }
            }
        }
        found
    }

    /// Every folder watched again from the root, under its current path; watches of folders no
    /// longer in the tree (moved out, below `.pdrive`) are removed.
    fn rewalk(&mut self) {
        let root_device = match std::fs::metadata(&self.root) {
            Ok(metadata) if metadata.is_dir() => metadata.dev(),
            _ => {
                self.forget_all();
                self.coverage = Coverage::RootUnwatched;
                return;
            }
        };
        let previous: HashSet<i32> = self.paths.keys().copied().collect();
        self.paths.clear();
        self.unwatched.clear();
        self.coverage = Coverage::Complete;
        self.add_tree(Path::new(""), root_device);
        self.root_watch = self
            .paths
            .iter()
            .find(|(_, path)| path.as_os_str().is_empty())
            .map(|(watch, _)| *watch);
        for stale in previous.difference(&self.paths.keys().copied().collect()) {
            // Gone already (its folder deleted) is fine.
            let _ = inotify::remove_watch(&self.inotify, *stale);
        }
        if self.root_watch.is_none() {
            self.forget_all();
            self.coverage = Coverage::RootUnwatched;
        }
    }

    fn forget_all(&mut self) {
        for watch in self.paths.keys() {
            let _ = inotify::remove_watch(&self.inotify, *watch);
        }
        self.paths.clear();
        self.unwatched.clear();
        self.root_watch = None;
    }

    /// The folders refused a watch, tried again: a `chmod +r` gives no event. Those watched now
    /// come with what they hold (themselves included), which may have changed unseen.
    fn watch_again(&mut self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        if self.coverage != Coverage::Complete || self.unwatched.is_empty() {
            return found;
        }
        let Ok(root_device) = std::fs::metadata(&self.root).map(|metadata| metadata.dev()) else {
            return found;
        };
        let folders: Vec<PathBuf> = self.unwatched.keys().cloned().collect();
        for folder in folders {
            if self.coverage != Coverage::Complete {
                break;
            }
            self.unwatched.remove(&folder);
            let watched = self.paths.len();
            let below = self.add_tree(&folder, root_device);
            if self.paths.len() > watched {
                found.push(folder);
                found.extend(below);
            }
        }
        found
    }

    /// What a batch of events says; the watches follow the folders that appeared, moved or
    /// went away.
    fn digest(&mut self, events: Vec<Event>) -> (Vec<PathBuf>, bool) {
        let mut changed = Vec::new();
        let mut lost = false;
        let mut rewalk = false;
        let mut new_folders: Vec<PathBuf> = Vec::new();
        for event in events {
            if event.flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                lost = true;
                rewalk = true;
                continue;
            }
            let is_root = Some(event.watch) == self.root_watch;
            if event.flags.contains(ReadFlags::IGNORED) {
                self.paths.remove(&event.watch);
                if is_root {
                    self.root_watch = None;
                    rewalk = true;
                }
                continue;
            }
            if is_root
                && event
                    .flags
                    .intersects(ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::UNMOUNT)
            {
                // The root itself moved or went away: its watch no longer says anything about
                // the configured path.
                rewalk = true;
                continue;
            }
            let Some(folder) = self.paths.get(&event.watch) else {
                continue;
            };
            let path = match &event.name {
                Some(name) => folder.join(name),
                None => folder.clone(),
            };
            if event.flags.contains(ReadFlags::ISDIR) {
                if event.flags.contains(ReadFlags::MOVED_FROM) {
                    // The watches below it now carry stale paths.
                    rewalk = true;
                } else if event
                    .flags
                    .intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO)
                {
                    new_folders.push(path.clone());
                    // A folder moved in from elsewhere in the tree also leaves stale paths.
                    rewalk |= event.flags.contains(ReadFlags::MOVED_TO);
                }
            }
            changed.push(path);
        }
        let root_device = std::fs::metadata(&self.root).map(|metadata| metadata.dev());
        if rewalk {
            self.rewalk();
            // A rewalk watches the new folders too; their content is still news.
            for folder in &new_folders {
                changed.extend(list_tree(&self.root, folder));
            }
        } else if let Ok(device) = root_device {
            for folder in &new_folders {
                if self.coverage == Coverage::Complete {
                    changed.extend(self.add_tree(folder, device));
                }
            }
        }
        (changed, lost)
    }
}

/// The files and folders below `start`, without watching them.
fn list_tree(root: &Path, start: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![start.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = folder.join(entry.file_name());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path.clone());
            }
            found.push(path);
        }
    }
    found
}

/// Reads every event the kernel has queued (the descriptor is non-blocking).
fn read_events(inotify: &OwnedFd, buffer: &mut [MaybeUninit<u8>]) -> Result<Vec<Event>, Errno> {
    let mut reader = inotify::Reader::new(inotify, buffer);
    let mut events = Vec::new();
    loop {
        match reader.next() {
            Ok(event) => events.push(Event {
                watch: event.wd(),
                flags: event.events(),
                name: event
                    .file_name()
                    .map(|name| PathBuf::from(OsStr::from_bytes(name.to_bytes()))),
            }),
            Err(Errno::AGAIN) => return Ok(events),
            Err(Errno::INTR) => {}
            Err(error) => return Err(error),
        }
    }
}

/// Watches `root` on a thread of its own and calls `send` with what it sees, until `send`
/// returns `false` (nobody listens any more). `max_watches` is a test seam (the watch limit).
pub fn spawn(
    root: PathBuf,
    max_watches: Option<usize>,
    mut send: impl FnMut(WatchSignal) -> bool + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("inotify".to_owned())
        .spawn(move || {
            let inotify = match inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK) {
                Ok(inotify) => inotify,
                Err(error) => {
                    send(WatchSignal::Coverage(Coverage::Unavailable(error)));
                    return;
                }
            };
            let mut watches = Watches {
                inotify,
                root,
                paths: HashMap::new(),
                root_watch: None,
                limit: max_watches,
                coverage: Coverage::Complete,
                unwatched: BTreeMap::new(),
            };
            watches.rewalk();
            let mut told = watches.coverage();
            if !send(WatchSignal::Coverage(told.clone())) {
                return;
            }
            let mut tried_again = std::time::Instant::now();
            // Room for a few hundred events per read; the kernel never splits one.
            let mut buffer = vec![MaybeUninit::<u8>::uninit(); 64 * 1024];
            let timeout = Timespec {
                tv_sec: i64::try_from(POLL_INTERVAL.as_secs()).unwrap_or(1),
                tv_nsec: 0,
            };
            loop {
                let ready = {
                    let mut descriptors = [PollFd::new(&watches.inotify, PollFlags::IN)];
                    match poll(&mut descriptors, Some(&timeout)) {
                        Ok(ready) => ready,
                        Err(Errno::INTR) => 0,
                        Err(error) => {
                            send(WatchSignal::Coverage(Coverage::Unavailable(error)));
                            return;
                        }
                    }
                };
                let mut lost = false;
                let mut changed = Vec::new();
                if ready > 0 {
                    match read_events(&watches.inotify, &mut buffer) {
                        Ok(events) => (changed, lost) = watches.digest(events),
                        Err(error) => {
                            send(WatchSignal::Coverage(Coverage::Unavailable(error)));
                            return;
                        }
                    }
                } else if watches.coverage == Coverage::RootUnwatched {
                    watches.rewalk();
                    // Whatever happened while the root was away was not seen.
                    lost = watches.coverage != Coverage::RootUnwatched;
                }
                if tried_again.elapsed() >= UNWATCHED_RETRY {
                    tried_again = std::time::Instant::now();
                    changed.extend(watches.watch_again());
                }
                if watches.coverage() != told {
                    told = watches.coverage();
                    if !send(WatchSignal::Coverage(told.clone())) {
                        return;
                    }
                }
                if lost && !send(WatchSignal::EventsLost) {
                    return;
                }
                if !changed.is_empty() && !send(WatchSignal::Changed(changed)) {
                    return;
                }
            }
        })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn watches(root: &Path) -> Watches {
        Watches {
            inotify: inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).unwrap(),
            root: root.to_path_buf(),
            paths: HashMap::new(),
            root_watch: None,
            limit: None,
            coverage: Coverage::Complete,
            unwatched: BTreeMap::new(),
        }
    }

    /// A folder the kernel refuses to watch (here `EACCES`) is not called watched, and is
    /// watched once it can be: otherwise its changes would be seen only by the full scan of
    /// every 6 hours.
    #[test]
    fn a_folder_refused_a_watch_is_said_unwatched_and_watched_again_later() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("root");
        std::fs::create_dir_all(root.join("locked/inner")).unwrap();
        std::fs::create_dir(root.join("open")).unwrap();
        let locked = root.join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            // Running as root: permissions refuse nothing, the case cannot be made.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let mut watches = watches(&root);

        watches.rewalk();
        let coverage = watches.coverage();
        // Nothing to retry while it stays refused.
        let found = watches.watch_again();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            coverage,
            Coverage::FoldersUnwatched {
                folders: 1,
                first: PathBuf::from("locked"),
                reason: Errno::ACCESS,
            }
        );
        assert!(found.is_empty(), "{found:?}");
        let found = watches.watch_again();
        assert_eq!(watches.coverage(), Coverage::Complete);
        assert_eq!(
            found,
            vec![PathBuf::from("locked"), PathBuf::from("locked/inner")]
        );
        // Watched indeed: a file written below it is an event.
        std::fs::write(root.join("locked/inner/new.txt"), b"x").unwrap();
        let mut buffer = vec![MaybeUninit::<u8>::uninit(); 64 * 1024];
        let events = read_events(&watches.inotify, &mut buffer).unwrap();
        let (changed, lost) = watches.digest(events);
        assert!(!lost);
        assert!(
            changed.contains(&PathBuf::from("locked/inner/new.txt")),
            "{changed:?}"
        );
    }
}
