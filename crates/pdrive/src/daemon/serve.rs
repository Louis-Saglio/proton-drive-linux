//! The daemon's side of the control socket: what the control thread publishes, and
//! the threads that answer from it.
//!
//! The control thread updates the [`Snapshot`] in place, under a mutex held for microseconds (a
//! path added, a problem list replaced); each connection has its own thread, which locks it just
//! long enough to read what it answers. Nothing here waits for a run: a request that asks for an
//! action (pause, reset) raises the `hold` flag, which stops the run in progress at its next
//! boundary, and passes the request to the control thread through its channel. A connection has
//! a read timeout of 60 s and a write timeout of 10 s, so that a client that stops talking does
//! not hold its thread.
//!
//! `filestatus` reads the synced row through a read-only SQLite connection of its own: in WAL
//! mode it sees the last committed transaction and neither blocks nor waits for the writer. An
//! unreadable database answers `syncing`, and so does a path on disk that is not synced yet:
//! never "up to date" by default.

use std::collections::BTreeSet;
use std::io::BufReader;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use pdrive_engine::conflict_name::is_conflict_copy_name;
use pdrive_engine::guards::DeletionAllowance;
use pdrive_engine::status::{
    Activity, FileStatus, Headline, NameShape, OnDisk, Overview, PathFacts, Place, SyncedRow,
    WorkLeft, file_status, has_pending, headline,
};
use pdrive_engine::{LocalPath, NodeName, RESERVED_ROOT_NAME};

use super::{ExclusionChange, Log, Message};
use crate::ipc::{
    self, ExclusionsView, FileState, FileView, PauseState, ProblemView, Reply, Request,
    StatusState, StatusView,
};
use crate::state::StateReader;

/// A problem of the last run, as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownProblem {
    /// What it is about, when it is about one path.
    pub path: Option<LocalPath>,
    /// The line of the log.
    pub line: String,
    /// Why, after `unsyncable` in `pdrive filestatus`.
    pub reason: String,
}

/// What the daemon shows of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub activity: Activity,
    pub pause: PauseState,
    /// Local changes inotify reported that no run has looked at yet.
    pub noticed: BTreeSet<LocalPath>,
    /// What the plan of the current (or the last) run still has to do, held actions included.
    pub planned: BTreeSet<LocalPath>,
    /// Remote changes the last run left to check again.
    pub still_checking: usize,
    pub held_deletions: usize,
    pub problems: Vec<ShownProblem>,
    /// The folders excluded from the sync, where they are now (`pdrive exclude list`, and
    /// `excluded` in `pdrive filestatus` for them and what is below them).
    pub excluded: BTreeSet<LocalPath>,
}

impl Snapshot {
    #[must_use]
    pub fn starting() -> Self {
        Self {
            activity: Activity::Starting,
            pause: PauseState::Running,
            noticed: BTreeSet::new(),
            planned: BTreeSet::new(),
            still_checking: 0,
            held_deletions: 0,
            problems: Vec::new(),
            excluded: BTreeSet::new(),
        }
    }

    fn pending(&self) -> usize {
        self.noticed.len()
            + self
                .planned
                .iter()
                .filter(|path| !self.noticed.contains(*path))
                .count()
            + self.still_checking
    }

    #[must_use]
    pub fn headline(&self) -> Headline {
        headline(&Overview {
            activity: match self.pause {
                PauseState::Paused => Activity::Paused,
                PauseState::Running => self.activity.clone(),
            },
            pending: self.pending(),
            held_deletions: self.held_deletions,
            problems: self.problems.len(),
        })
    }

    /// The status as `pdrive status` shows it; `local_root` is the synced folder.
    #[must_use]
    pub fn view(&self, local_root: &Path) -> StatusView {
        let headline = self.headline();
        let reason = match &headline {
            Headline::Offline(reason)
            | Headline::NeedsAttention(reason)
            | Headline::Error(reason) => Some(reason.clone()),
            Headline::NotRunning
            | Headline::Starting
            | Headline::UpToDate
            | Headline::Syncing(_)
            | Headline::Paused
            | Headline::WaitingForConfirmation(_)
            | Headline::Incomplete(_) => None,
        };
        StatusView {
            state: StatusState::of(&headline),
            text: headline.to_string(),
            reason,
            syncing: self.pending(),
            held_deletions: self.held_deletions,
            problems: self
                .problems
                .iter()
                .map(|problem| ProblemView {
                    path: problem.path.as_ref().map(ToString::to_string),
                    problem: problem.line.clone(),
                })
                .collect(),
            local_root: local_root.to_str().map(str::to_owned),
            // Both sets are sorted: their union, in path order, is the start of what is left.
            in_progress: self
                .noticed
                .union(&self.planned)
                .take(ipc::IN_PROGRESS_SHOWN)
                .map(ToString::to_string)
                .collect(),
        }
    }

    fn is_pending(&self, path: Option<&LocalPath>) -> bool {
        has_pending(&self.noticed, path) || has_pending(&self.planned, path)
    }

    /// Whether a path is an excluded folder or below one.
    fn is_excluded(&self, path: &LocalPath) -> bool {
        self.excluded
            .iter()
            .any(|top| path.components().starts_with(top.components()))
    }
}

/// The snapshot and its version, which every change moves on (for `subscribe`).
pub struct Shared {
    published: Mutex<(u64, Snapshot)>,
    changed: Condvar,
}

impl Shared {
    #[must_use]
    pub fn new(snapshot: Snapshot) -> Self {
        Self {
            published: Mutex::new((0, snapshot)),
            changed: Condvar::new(),
        }
    }

    /// A thread that panicked while holding the lock left a snapshot that is still a snapshot:
    /// the status goes on being served.
    fn lock(&self) -> MutexGuard<'_, (u64, Snapshot)> {
        self.published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Changes the snapshot; returns the headline after the change.
    pub fn update(&self, change: impl FnOnce(&mut Snapshot)) -> Headline {
        let mut published = self.lock();
        change(&mut published.1);
        published.0 = published.0.wrapping_add(1);
        let headline = published.1.headline();
        drop(published);
        self.changed.notify_all();
        headline
    }

    pub fn read<T>(&self, look: impl FnOnce(&Snapshot) -> T) -> T {
        look(&self.lock().1)
    }
}

/// What a connection's thread needs.
#[derive(Clone)]
pub struct Context {
    pub shared: Arc<Shared>,
    pub sender: Sender<Message>,
    /// Raised by a request the control thread must carry out between two actions.
    pub hold: Arc<AtomicBool>,
    pub state_folder: PathBuf,
    pub local_root: PathBuf,
}

/// The accepting thread could not be started.
#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct SpawnError(std::io::Error);

/// Accepts connections until the process ends, each on its own thread.
pub fn spawn(listener: UnixListener, context: Context) -> Result<(), SpawnError> {
    std::thread::Builder::new()
        .name("ipc".to_owned())
        .spawn(move || {
            let own = rustix::process::getuid().as_raw();
            for stream in listener.incoming() {
                let stream = match stream {
                    Ok(stream) => stream,
                    Err(error) => {
                        // Out of descriptors, most likely: let some connections end.
                        Log::warn(&format!("Control socket: {error}"));
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                };
                let peer = ipc::peer_uid(&stream).ok();
                if !ipc::peer_allowed(peer, own) {
                    Log::warn(&format!(
                        "Control socket: a process of another user (uid {}) was refused",
                        peer.map_or_else(|| "unknown".to_owned(), |uid| uid.to_string())
                    ));
                    continue;
                }
                let context = context.clone();
                let spawned = std::thread::Builder::new()
                    .name("ipc-client".to_owned())
                    .spawn(move || serve(stream, &context));
                if let Err(error) = spawned {
                    Log::warn(&format!("Control socket: cannot answer: {error}"));
                }
            }
        })
        .map(|_| ())
        .map_err(SpawnError)
}

/// Answers one connection, request after request, until it hangs up.
fn serve(stream: UnixStream, context: &Context) {
    // A client that connects and says nothing does not keep a thread forever; one that does not
    // read its replies does not either. Only a zero duration is refused (`EINVAL`), and neither
    // is zero: nothing to handle.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        let Ok(Some(line)) = ipc::read_line(&mut reader) else {
            return;
        };
        let reply = match serde_json::from_str::<Request>(&line) {
            Err(error) => Reply::Error {
                message: format!("not a request: {error}"),
            },
            Ok(Request::Subscribe) => {
                subscribe(&mut writer, context);
                return;
            }
            Ok(request) => answer(request, context),
        };
        if ipc::write_message(&mut writer, &reply).is_err() {
            return;
        }
    }
}

fn answer(request: Request, context: &Context) -> Reply {
    let gone = || Reply::Error {
        message: "the daemon is stopping".to_owned(),
    };
    match request {
        Request::Status | Request::Subscribe => Reply::Status(
            context
                .shared
                .read(|snapshot| snapshot.view(&context.local_root)),
        ),
        Request::Filestatus { paths } => {
            let reader = std::cell::OnceCell::new();
            let files = paths
                .into_iter()
                .map(|path| {
                    let status = path_status(&path, context, &reader);
                    FileView {
                        path,
                        state: FileState::of(&status),
                        text: status.to_string(),
                    }
                })
                .collect();
            Reply::Files(files)
        }
        Request::Pause => {
            let already = context.shared.read(|snapshot| snapshot.pause);
            context.hold.store(true, Ordering::SeqCst);
            if context.sender.send(Message::Pause).is_err() {
                return gone();
            }
            Reply::Paused { already }
        }
        Request::Resume { allow_deletions } => {
            let (was_paused, held) = context
                .shared
                .read(|snapshot| (snapshot.pause, snapshot.held_deletions));
            let confirmed = match allow_deletions {
                DeletionAllowance::Confirmed => held,
                DeletionAllowance::AskFirst => 0,
            };
            let deletions = if confirmed > 0 {
                DeletionAllowance::Confirmed
            } else {
                DeletionAllowance::AskFirst
            };
            if context.sender.send(Message::Resume { deletions }).is_err() {
                return gone();
            }
            Reply::Resumed {
                was_paused,
                deletions_confirmed: confirmed,
            }
        }
        Request::Reset => {
            let (sender, receiver) = std::sync::mpsc::channel();
            context.hold.store(true, Ordering::SeqCst);
            if context.sender.send(Message::Reset(sender)).is_err() {
                return gone();
            }
            match receiver.recv() {
                Ok(Ok(())) => Reply::Reset {
                    message: crate::RESET_DONE.to_owned(),
                },
                Ok(Err(error)) => Reply::Error {
                    message: error.to_string(),
                },
                Err(_) => gone(),
            }
        }
        Request::ExcludeList => Reply::Exclusions(ExclusionsView {
            excluded: context
                .shared
                .read(|snapshot| snapshot.excluded.iter().map(ToString::to_string).collect()),
            removed: Vec::new(),
            refused: Vec::new(),
        }),
        Request::ExcludeAdd { paths } => change_exclusions(ExclusionChange::Add, paths, context),
        Request::ExcludeRemove { paths } => {
            change_exclusions(ExclusionChange::Remove, paths, context)
        }
    }
}

/// `pdrive exclude add|remove`: carried out by the control thread between two actions, like a
/// reset (it is the only writer); the reply once done.
fn change_exclusions(change: ExclusionChange, paths: Vec<String>, context: &Context) -> Reply {
    let (sender, receiver) = std::sync::mpsc::channel();
    context.hold.store(true, Ordering::SeqCst);
    let sent = context.sender.send(Message::Exclude {
        change,
        paths,
        reply: sender,
    });
    match (sent, receiver.recv()) {
        (Ok(()), Ok(Ok(view))) => Reply::Exclusions(view),
        (Ok(()), Ok(Err(error))) => Reply::Error {
            message: error.to_string(),
        },
        _ => Reply::Error {
            message: "the daemon is stopping".to_owned(),
        },
    }
}

/// `path`, lexically: absolute, `.` dropped, `..` taken back (no link is followed: a link in
/// the synced folder is not synced, and the root is the path `pdrive init` recorded).
fn normalized(path: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => clean.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            Component::Normal(name) => clean.push(name),
            Component::Prefix(_) => return None,
        }
    }
    clean.is_absolute().then_some(clean)
}

/// Where `path` is relative to the synced folder at `root` (never [`Place::Excluded`]: the
/// exclusions are the snapshot's).
pub(crate) fn place_of(path: &Path, root: &Path) -> Place {
    let (Some(path), Some(root)) = (normalized(path), normalized(root)) else {
        return Place::Outside;
    };
    let Ok(relative) = path.strip_prefix(&root) else {
        return Place::Outside;
    };
    let mut names = Vec::new();
    for (depth, component) in relative.components().enumerate() {
        let Some(name) = component.as_os_str().to_str() else {
            return Place::Unnameable("its name is not valid UTF-8".to_owned());
        };
        if name == RESERVED_ROOT_NAME {
            return if depth == 0 {
                Place::Reserved
            } else {
                Place::Unnameable("the name .pdrive is reserved by pdrive".to_owned())
            };
        }
        match NodeName::new(name.to_owned()) {
            Ok(name) => names.push(name),
            Err(error) => return Place::Unnameable(error.to_string()),
        }
    }
    LocalPath::new(names).map_or(Place::Root, Place::Inside)
}

/// The state of one path asked about.
fn path_status(
    asked: &str,
    context: &Context,
    reader: &std::cell::OnceCell<Option<StateReader>>,
) -> FileStatus {
    let path = Path::new(asked);
    let place = match place_of(path, &context.local_root) {
        Place::Inside(inside)
            if context
                .shared
                .read(|snapshot| snapshot.is_excluded(&inside)) =>
        {
            Place::Excluded
        }
        place @ (Place::Outside
        | Place::Root
        | Place::Reserved
        | Place::Excluded
        | Place::Inside(_)
        | Place::Unnameable(_)) => place,
    };
    let on_disk = if std::fs::symlink_metadata(path).is_ok() {
        OnDisk::Present
    } else {
        OnDisk::Absent
    };
    let inside = match &place {
        Place::Inside(inside) => Some(inside),
        Place::Outside | Place::Root | Place::Reserved | Place::Excluded | Place::Unnameable(_) => {
            None
        }
    };
    let (problem, pending) = context.shared.read(|snapshot| {
        let problem = inside.and_then(|inside| {
            snapshot
                .problems
                .iter()
                .find(|problem| problem.path.as_ref() == Some(inside))
                .map(|problem| problem.reason.clone())
        });
        let pending = match &place {
            Place::Root => snapshot.is_pending(None),
            Place::Inside(inside) => snapshot.is_pending(Some(inside)),
            Place::Outside | Place::Reserved | Place::Excluded | Place::Unnameable(_) => false,
        };
        (problem, pending)
    });
    let name = if inside
        .and_then(|inside| inside.components().last())
        .is_some_and(is_conflict_copy_name)
    {
        NameShape::ConflictCopy
    } else {
        NameShape::Plain
    };
    // Read only when it matters, once per request; a database that cannot be read makes the
    // path "syncing", never "up to date".
    let recorded = inside.is_some_and(|inside| {
        reader
            .get_or_init(|| StateReader::open(&context.state_folder).ok())
            .as_ref()
            .is_some_and(|reader| reader.is_synced(inside).unwrap_or(false))
    });
    file_status(&PathFacts {
        place,
        on_disk,
        problem,
        work: if pending {
            WorkLeft::Pending
        } else {
            WorkLeft::Nothing
        },
        name,
        row: if recorded {
            SyncedRow::Recorded
        } else {
            SyncedRow::Unrecorded
        },
    })
}

/// Whether the client of a subscription hung up (checked between two changes).
fn hung_up(stream: &UnixStream) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds = [PollFd::new(stream, PollFlags::RDHUP)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match poll(&mut fds, Some(&zero)) {
        Ok(0) => false,
        Ok(_) => fds.iter().any(|fd| {
            fd.revents()
                .intersects(PollFlags::RDHUP | PollFlags::HUP | PollFlags::ERR)
        }),
        Err(_) => true,
    }
}

/// The status now, then a line at each change, until the client hangs up.
fn subscribe(writer: &mut UnixStream, context: &Context) {
    let mut last: Option<StatusView> = None;
    let mut seen = u64::MAX;
    loop {
        let (version, view) = {
            let mut published = context.shared.lock();
            while published.0 == seen {
                let (guard, timeout) = context
                    .shared
                    .changed
                    .wait_timeout(published, Duration::from_secs(5))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                published = guard;
                if timeout.timed_out() && published.0 == seen {
                    drop(published);
                    if hung_up(writer) {
                        return;
                    }
                    published = context.shared.lock();
                }
            }
            (published.0, published.1.view(&context.local_root))
        };
        seen = version;
        if last.as_ref() != Some(&view) {
            if ipc::write_message(writer, &Reply::Status(view.clone())).is_err() {
                return;
            }
            last = Some(view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> LocalPath {
        LocalPath::new(
            text.split('/')
                .map(|name| NodeName::new(name.to_owned()).unwrap())
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn a_path_is_placed_relative_to_the_synced_folder() {
        let root = Path::new("/home/alice/ProtonDrive");
        assert_eq!(
            place_of(Path::new("/home/alice/ProtonDrive"), root),
            Place::Root
        );
        assert_eq!(
            place_of(Path::new("/home/alice/ProtonDrive/./a/../b/c.txt"), root),
            Place::Inside(path("b/c.txt"))
        );
        assert_eq!(
            place_of(Path::new("/home/alice/ProtonDrive/../Documents"), root),
            Place::Outside
        );
        assert_eq!(
            place_of(Path::new("/home/alice/ProtonDriveX/a"), root),
            Place::Outside
        );
        assert_eq!(place_of(Path::new("relative"), root), Place::Outside);
        assert_eq!(
            place_of(Path::new("/home/alice/ProtonDrive/.pdrive/tmp/x"), root),
            Place::Reserved
        );
        assert!(matches!(
            place_of(Path::new("/home/alice/ProtonDrive/a/.pdrive"), root),
            Place::Unnameable(_)
        ));
    }

    #[test]
    fn the_count_of_pending_work_has_each_path_once() {
        let mut snapshot = Snapshot {
            activity: Activity::Running,
            ..Snapshot::starting()
        };
        snapshot.noticed.insert(path("a.txt"));
        snapshot.planned.insert(path("a.txt"));
        snapshot.planned.insert(path("b.txt"));
        snapshot.still_checking = 2;
        assert_eq!(snapshot.headline(), Headline::Syncing(4));
        assert!(snapshot.is_pending(None));
        assert!(snapshot.is_pending(Some(&path("b.txt"))));
        assert!(!snapshot.is_pending(Some(&path("c.txt"))));
        snapshot.pause = PauseState::Paused;
        let root = Path::new("/home/alice/ProtonDrive");
        assert_eq!(snapshot.view(root).state, StatusState::Paused);
        assert_eq!(snapshot.view(root).syncing, 4);
    }

    #[test]
    fn the_status_names_the_synced_folder_and_the_first_files_in_progress() {
        use std::os::unix::ffi::OsStrExt;

        let mut snapshot = Snapshot {
            activity: Activity::Running,
            ..Snapshot::starting()
        };
        let root = Path::new("/home/alice/Proton Drive");
        let view = snapshot.view(root);
        assert_eq!(view.local_root.as_deref(), Some("/home/alice/Proton Drive"));
        assert!(view.in_progress.is_empty());

        // Noticed and planned, each path once, in path order, at most IN_PROGRESS_SHOWN; the
        // count has them all.
        for index in 0..8 {
            snapshot.noticed.insert(path(&format!("n/{index:02}.txt")));
            snapshot.planned.insert(path(&format!("p/{index:02}.txt")));
        }
        snapshot.planned.insert(path("n/00.txt"));
        snapshot.planned.insert(path("a/first.txt"));
        let view = snapshot.view(root);
        assert_eq!(view.syncing, 17);
        assert_eq!(view.in_progress.len(), ipc::IN_PROGRESS_SHOWN);
        assert_eq!(view.in_progress[0], "a/first.txt");
        assert_eq!(view.in_progress[1], "n/00.txt");
        assert_eq!(view.in_progress[8], "n/07.txt");
        assert_eq!(view.in_progress[9], "p/00.txt");

        // A folder whose path is not UTF-8 is not named rather than named wrong.
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/home/alice/Drive\xff"));
        assert_eq!(snapshot.view(odd).local_root, None);
    }
}
