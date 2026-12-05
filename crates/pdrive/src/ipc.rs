//! The control socket between the daemon and the command line.
//!
//! `$XDG_RUNTIME_DIR/pdrive/control.sock`, in a folder of the user's only (0700), and every
//! connection checked with `SO_PEERCRED`: only a process of the same user is answered. One JSON
//! request per line, one JSON reply per line; `subscribe` gets a line at every change of the
//! status, until it hangs up. The types below are the whole protocol: versioned with the binary,
//! the daemon and the command line always come from the same build (no compatibility to keep).
//!
//! The daemon answers from the state its control thread publishes (`daemon::serve`): a request
//! never waits for a run in progress; what asks for an action (pause, reset) is passed on to the
//! control thread, which carries it out at its next boundary. An unreadable request gets an error
//! reply and the connection stays usable. Without an absolute `XDG_RUNTIME_DIR` the daemon syncs
//! without a socket and the command line says so; `reset` and `exclude` then work on the database
//! directly, its lock telling whether a daemon runs.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use pdrive_engine::guards::DeletionAllowance;
use pdrive_engine::status::{FileStatus, Headline};
use serde::{Deserialize, Serialize};

/// A line longer than this is not one of ours: the connection is closed.
pub const MAX_LINE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "XDG_RUNTIME_DIR is not set to an absolute path: the command line cannot find the daemon's \
     socket (it is set in a systemd user session)"
)]
pub struct NoRuntimeDir;

/// `$XDG_RUNTIME_DIR/pdrive/control.sock`.
pub fn socket_path(runtime_dir: Option<&OsStr>) -> Result<PathBuf, NoRuntimeDir> {
    runtime_dir
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("pdrive").join("control.sock"))
        .ok_or(NoRuntimeDir)
}

// =============================================================================================
// Protocol
// =============================================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// Absolute paths (the command line makes them so); a path that is not UTF-8 is never sent.
    Filestatus {
        paths: Vec<String>,
    },
    Pause,
    Resume {
        /// `true` on the wire for [`DeletionAllowance::Confirmed`].
        #[serde(with = "allowance_as_bool")]
        allow_deletions: DeletionAllowance,
    },
    /// Forget the synced state; the next run merges both sides.
    Reset,
    /// The status now, then at every change.
    Subscribe,
    /// `pdrive exclude list`.
    ExcludeList,
    /// `pdrive exclude add`: absolute paths of folders.
    ExcludeAdd {
        paths: Vec<String>,
    },
    /// `pdrive exclude remove`: absolute paths of excluded folders.
    ExcludeRemove {
        paths: Vec<String>,
    },
}

/// `allow_deletions` as the boolean it is on the wire.
mod allowance_as_bool {
    use pdrive_engine::guards::DeletionAllowance;
    use serde::{Deserialize, Deserializer, Serializer};

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the signature serde's `with` calls"
    )]
    pub fn serialize<S: Serializer>(
        allowance: &DeletionAllowance,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(*allowance == DeletionAllowance::Confirmed)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DeletionAllowance, D::Error> {
        Ok(if bool::deserialize(deserializer)? {
            DeletionAllowance::Confirmed
        } else {
            DeletionAllowance::AskFirst
        })
    }
}

/// Whether the sync is paused (`pdrive pause`): `true` on the wire for [`PauseState::Paused`]
/// (`already` of a pause, `was_paused` of a resume).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum PauseState {
    Paused,
    Running,
}

impl From<bool> for PauseState {
    fn from(paused: bool) -> Self {
        if paused { Self::Paused } else { Self::Running }
    }
}

impl From<PauseState> for bool {
    fn from(state: PauseState) -> Self {
        state == PauseState::Paused
    }
}

/// A problem of the last run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemView {
    /// Relative to the synced folder; none for a problem of the whole run.
    pub path: Option<String>,
    /// The line of the log: `docs/a.txt: unsyncable (…)`.
    pub problem: String,
}

/// Files in progress named in a status (`StatusView::in_progress`); `syncing` counts them all.
/// A bound, because a subscriber gets the whole status at every change, and a first sync can have
/// tens of thousands of files to send.
pub const IN_PROGRESS_SHOWN: usize = 10;

/// The daemon's state, by name: what `pdrive status --json` and the bar's widget tell apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusState {
    NotRunning,
    Starting,
    UpToDate,
    Syncing,
    Paused,
    Offline,
    /// Deletions held until the user confirms them.
    Waiting,
    /// Synced, except what the last run could not sync.
    Incomplete,
    Attention,
    Error,
}

impl StatusState {
    /// Every state, for what must know them all outside Rust (the bar's widget, checked by
    /// `tests/omarchy_plugin.rs`); a test below keeps it whole.
    pub const ALL: [Self; 10] = [
        Self::NotRunning,
        Self::Starting,
        Self::UpToDate,
        Self::Syncing,
        Self::Paused,
        Self::Offline,
        Self::Waiting,
        Self::Incomplete,
        Self::Attention,
        Self::Error,
    ];

    #[must_use]
    pub fn of(headline: &Headline) -> Self {
        match headline {
            Headline::NotRunning => Self::NotRunning,
            Headline::Starting => Self::Starting,
            Headline::UpToDate => Self::UpToDate,
            Headline::Syncing(_) => Self::Syncing,
            Headline::Paused => Self::Paused,
            Headline::Offline(_) => Self::Offline,
            Headline::WaitingForConfirmation(_) => Self::Waiting,
            Headline::Incomplete(_) => Self::Incomplete,
            Headline::NeedsAttention(_) => Self::Attention,
            Headline::Error(_) => Self::Error,
        }
    }
}

/// `pdrive status`, and `pdrive status --json` as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusView {
    pub state: StatusState,
    /// The headline: `Up to date`, `Syncing 3 files`…
    pub text: String,
    /// Why it is offline, needs attention or failed.
    pub reason: Option<String>,
    /// Files and folders with work left.
    pub syncing: usize,
    /// Deletions waiting for `pdrive resume --allow-deletions`.
    pub held_deletions: usize,
    pub problems: Vec<ProblemView>,
    /// The synced folder, absolute, if its path is UTF-8: what the bar's widget opens. None when
    /// no daemon answers (the folder is the daemon's to say, never guessed).
    pub local_root: Option<String>,
    /// The first files and folders with work left, relative to the synced folder, in path
    /// order: at most [`IN_PROGRESS_SHOWN`].
    pub in_progress: Vec<String>,
}

impl StatusView {
    #[must_use]
    pub fn not_running() -> Self {
        let headline = Headline::NotRunning;
        Self {
            state: StatusState::of(&headline),
            text: headline.to_string(),
            reason: None,
            syncing: 0,
            held_deletions: 0,
            problems: Vec::new(),
            local_root: None,
            in_progress: Vec::new(),
        }
    }
}

/// The state of a path, by name: what `pdrive filestatus --json` tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    UpToDate,
    Syncing,
    Unsyncable,
    Excluded,
    Conflict,
    Unwatched,
    DoesNotExist,
    /// The daemon did not answer for this path: said by the command line, never by the daemon.
    Unknown,
}

impl FileState {
    #[must_use]
    pub fn of(status: &FileStatus) -> Self {
        match status {
            FileStatus::UpToDate => Self::UpToDate,
            FileStatus::Syncing => Self::Syncing,
            FileStatus::Unsyncable(_) => Self::Unsyncable,
            FileStatus::Excluded => Self::Excluded,
            FileStatus::Conflict => Self::Conflict,
            FileStatus::Unwatched => Self::Unwatched,
            FileStatus::DoesNotExist => Self::DoesNotExist,
        }
    }
}

/// One line of `pdrive filestatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileView {
    /// As it was asked.
    pub path: String,
    pub state: FileState,
    /// `up to date`, `unsyncable (why)`…
    pub text: String,
}

/// What `pdrive exclude` did, and the exclusions as they are after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusionsView {
    /// The excluded folders, relative to the synced folder, sorted.
    pub excluded: Vec<String>,
    /// `exclude remove`: the folders no longer excluded.
    pub removed: Vec<String>,
    /// What was refused, one sentence each.
    pub refused: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Status(StatusView),
    Files(Vec<FileView>),
    Paused {
        /// Before this request.
        already: PauseState,
    },
    Resumed {
        /// Before this request.
        was_paused: PauseState,
        /// The deletions the next run carries out (`--allow-deletions` with deletions held).
        deletions_confirmed: usize,
    },
    Reset {
        message: String,
    },
    Exclusions(ExclusionsView),
    Error {
        message: String,
    },
}

// =============================================================================================
// Lines
// =============================================================================================

#[derive(Debug, thiserror::Error)]
pub enum ReadLineError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("a line of more than {MAX_LINE} bytes")]
    TooLong,
    #[error("a line that is not UTF-8")]
    NotUtf8,
}

/// The next line, without its `\n`; `None` at the end of the stream.
pub fn read_line(reader: &mut impl BufRead) -> Result<Option<String>, ReadLineError> {
    let mut bytes = Vec::new();
    let limit = u64::try_from(MAX_LINE)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    reader.take(limit).read_until(b'\n', &mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    } else if bytes.len() > MAX_LINE {
        return Err(ReadLineError::TooLong);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| ReadLineError::NotUtf8)
}

#[derive(Debug, thiserror::Error)]
pub enum WriteMessageError {
    #[error("cannot encode the message: {0}")]
    Encode(#[source] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// One message on one line.
pub fn write_message(
    writer: &mut impl Write,
    message: &impl Serialize,
) -> Result<(), WriteMessageError> {
    let mut line = serde_json::to_vec(message).map_err(WriteMessageError::Encode)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()?;
    Ok(())
}

// =============================================================================================
// Server side
// =============================================================================================

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("cannot create the socket's folder {}: {source}", .path.display())]
    Folder {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} is not a folder of this user's: the socket is not put there", .0.display())]
    NotOurs(PathBuf),
    #[error("{} exists and is not a socket: it is left alone", .0.display())]
    NotASocket(PathBuf),
    #[error("cannot listen on {}: {source}", .path.display())]
    Stale {
        path: PathBuf,
        #[source]
        source: RemoveSocketError,
    },
    #[error("cannot listen on {}: {source}", .path.display())]
    Bind {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// What [`remove_socket`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketFile {
    Removed,
    Absent,
    /// Something else has the name: left alone.
    NotASocket,
}

#[derive(Debug, thiserror::Error)]
pub enum RemoveSocketError {
    #[error(transparent)]
    Look(std::io::Error),
    #[error(transparent)]
    Remove(std::io::Error),
}

/// Removes the socket file at `path`, and nothing else: whatever is not a socket is left where
/// it is. The only deletion of the control socket's code (a stale socket at `bind`, the daemon's
/// own when it stops), in a folder that is the user's only.
pub fn remove_socket(path: &Path) -> Result<SocketFile, RemoveSocketError> {
    match std::fs::symlink_metadata(path) {
        Ok(existing) if existing.file_type().is_socket() => std::fs::remove_file(path)
            .map(|()| SocketFile::Removed)
            .map_err(RemoveSocketError::Remove),
        Ok(_) => Ok(SocketFile::NotASocket),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(SocketFile::Absent),
        Err(error) => Err(RemoveSocketError::Look(error)),
    }
}

/// Listens on `socket`, in a folder made the user's only (0700). A socket file left there is a
/// stale one: the daemon holds the state database's instance lock before it binds, so no other
/// daemon of this state listens on it. Anything else at that name is left alone.
pub fn bind(socket: &Path) -> Result<UnixListener, BindError> {
    let folder = socket.parent().unwrap_or(Path::new("/"));
    let folder_error = |source| BindError::Folder {
        path: folder.to_path_buf(),
        source,
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(folder_error)?;
    let metadata = std::fs::symlink_metadata(folder).map_err(folder_error)?;
    if !metadata.is_dir() || metadata.uid() != rustix::process::getuid().as_raw() {
        return Err(BindError::NotOurs(folder.to_path_buf()));
    }
    // An existing folder keeps its mode: made the user's only, whatever it was.
    if metadata.permissions().mode() & 0o777 != 0o700 {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
            .map_err(folder_error)?;
    }
    match remove_socket(socket) {
        Ok(SocketFile::Removed | SocketFile::Absent) => {}
        Ok(SocketFile::NotASocket) => return Err(BindError::NotASocket(socket.to_path_buf())),
        Err(source) => {
            return Err(BindError::Stale {
                path: socket.to_path_buf(),
                source,
            });
        }
    }
    UnixListener::bind(socket).map_err(|source| BindError::Bind {
        path: socket.to_path_buf(),
        source,
    })
}

/// Whether a peer is answered: only a process of the daemon's own user. `None`: the kernel did
/// not say who it is, which is refused too.
#[must_use]
pub fn peer_allowed(peer: Option<u32>, own: u32) -> bool {
    peer == Some(own)
}

/// The user of the process at the other end (`SO_PEERCRED`, as the kernel recorded it at
/// `connect`).
pub fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    rustix::net::sockopt::socket_peercred(stream)
        .map(|credentials| credentials.uid.as_raw())
        .map_err(std::io::Error::from)
}

// =============================================================================================
// Client side
// =============================================================================================

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// Nothing listens: no socket, or a stale one.
    #[error("the daemon is not running")]
    NotRunning,
    #[error("cannot reach the daemon at {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
#[error("cannot talk to the daemon: {0}")]
pub struct SendRequestError(#[source] WriteMessageError);

#[derive(Debug, thiserror::Error)]
pub enum ReceiveReplyError {
    #[error("cannot read the daemon's reply: {0}")]
    Read(#[source] ReadLineError),
    #[error("the daemon hung up")]
    HungUp,
    #[error("the daemon's reply cannot be read: {0}")]
    Decode(#[source] serde_json::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum AskError {
    #[error(transparent)]
    Send(SendRequestError),
    #[error(transparent)]
    Receive(ReceiveReplyError),
}

/// A connection to the daemon.
pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Client {
    pub fn connect(socket: &Path) -> Result<Self, ConnectError> {
        let stream = match UnixStream::connect(socket) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(ConnectError::NotRunning);
            }
            Err(source) => {
                return Err(ConnectError::Io {
                    path: socket.to_path_buf(),
                    source,
                });
            }
        };
        let writer = stream.try_clone().map_err(|source| ConnectError::Io {
            path: socket.to_path_buf(),
            source,
        })?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
        })
    }

    pub fn send(&mut self, request: &Request) -> Result<(), SendRequestError> {
        write_message(&mut self.writer, request).map_err(SendRequestError)
    }

    /// The next reply; waits as long as the daemon takes (a reset waits for the transfer in
    /// progress).
    pub fn receive(&mut self) -> Result<Reply, ReceiveReplyError> {
        let line = read_line(&mut self.reader)
            .map_err(ReceiveReplyError::Read)?
            .ok_or(ReceiveReplyError::HungUp)?;
        serde_json::from_str(&line).map_err(ReceiveReplyError::Decode)
    }

    pub fn ask(&mut self, request: &Request) -> Result<Reply, AskError> {
        self.send(request).map_err(AskError::Send)?;
        self.receive().map_err(AskError::Receive)
    }

    /// Whether a reply was already read from the socket but not yet received: polling the socket
    /// would not announce it.
    #[must_use]
    pub fn has_buffered(&self) -> bool {
        !self.reader.buffer().is_empty()
    }
}

/// The socket, to wait for the daemon's next line along with something else (`pdrive status --follow`).
impl std::os::fd::AsFd for Client {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.reader.get_ref().as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_is_in_the_runtime_folder() {
        assert_eq!(
            socket_path(Some(OsStr::new("/run/user/1000"))).unwrap(),
            Path::new("/run/user/1000/pdrive/control.sock")
        );
        assert_eq!(socket_path(Some(OsStr::new("relative"))), Err(NoRuntimeDir));
        assert_eq!(socket_path(None), Err(NoRuntimeDir));
    }

    #[test]
    fn only_the_same_user_is_answered() {
        assert!(peer_allowed(Some(1000), 1000));
        assert!(!peer_allowed(Some(1001), 1000));
        assert!(!peer_allowed(Some(0), 1000));
        assert!(!peer_allowed(None, 1000));
    }

    #[test]
    fn the_messages_are_one_json_object_per_line() {
        let mut line = Vec::new();
        write_message(
            &mut line,
            &Request::Filestatus {
                paths: vec!["/home/alice/ProtonDrive/a\nb".to_owned()],
            },
        )
        .unwrap();
        assert_eq!(line.split(|byte| *byte == b'\n').count(), 2);
        assert_eq!(line.last(), Some(&b'\n'));
        assert_eq!(
            String::from_utf8(line.clone()).unwrap(),
            "{\"request\":\"filestatus\",\"paths\":[\"/home/alice/ProtonDrive/a\\nb\"]}\n"
        );
        let mut reader = line.as_slice();
        let read = read_line(&mut reader).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Request>(&read).unwrap(),
            Request::Filestatus {
                paths: vec!["/home/alice/ProtonDrive/a\nb".to_owned()]
            }
        );
        assert!(read_line(&mut reader).unwrap().is_none());
        for request in [
            Request::Status,
            Request::Pause,
            Request::Resume {
                allow_deletions: DeletionAllowance::Confirmed,
            },
            Request::Reset,
            Request::Subscribe,
        ] {
            let text = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), request);
        }
        assert_eq!(
            serde_json::to_string(&Request::Status).unwrap(),
            "{\"request\":\"status\"}"
        );
    }

    fn wire(value: &impl Serialize) -> String {
        serde_json::to_string(value).unwrap()
    }

    #[test]
    fn the_enums_of_the_protocol_keep_their_booleans_and_names_on_the_wire() {
        assert_eq!(
            wire(&Request::Resume {
                allow_deletions: DeletionAllowance::Confirmed
            }),
            "{\"request\":\"resume\",\"allow_deletions\":true}"
        );
        assert_eq!(
            wire(&Request::Resume {
                allow_deletions: DeletionAllowance::AskFirst
            }),
            "{\"request\":\"resume\",\"allow_deletions\":false}"
        );
        assert_eq!(
            wire(&Reply::Paused {
                already: PauseState::Paused
            }),
            "{\"paused\":{\"already\":true}}"
        );
        assert_eq!(
            wire(&Reply::Resumed {
                was_paused: PauseState::Running,
                deletions_confirmed: 2
            }),
            "{\"resumed\":{\"was_paused\":false,\"deletions_confirmed\":2}}"
        );
        for (state, name) in [
            (FileState::UpToDate, "up_to_date"),
            (FileState::Syncing, "syncing"),
            (FileState::Unsyncable, "unsyncable"),
            (FileState::Excluded, "excluded"),
            (FileState::Conflict, "conflict"),
            (FileState::Unwatched, "unwatched"),
            (FileState::DoesNotExist, "does_not_exist"),
            (FileState::Unknown, "unknown"),
        ] {
            assert_eq!(wire(&state), format!("\"{name}\""));
        }
        for status in [
            FileStatus::UpToDate,
            FileStatus::Syncing,
            FileStatus::Unsyncable("why".to_owned()),
            FileStatus::Excluded,
            FileStatus::Conflict,
            FileStatus::Unwatched,
            FileStatus::DoesNotExist,
        ] {
            assert_eq!(
                wire(&FileState::of(&status)),
                format!("\"{}\"", status.kind())
            );
        }
        let back: Reply =
            serde_json::from_str("{\"resumed\":{\"was_paused\":true,\"deletions_confirmed\":0}}")
                .unwrap();
        assert_eq!(
            back,
            Reply::Resumed {
                was_paused: PauseState::Paused,
                deletions_confirmed: 0
            }
        );
    }

    #[test]
    fn only_a_socket_is_ever_removed_and_the_folder_is_made_private() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("pdrive");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let socket = folder.join("control.sock");
        std::fs::write(&socket, b"not a socket").unwrap();
        assert_eq!(remove_socket(&socket).unwrap(), SocketFile::NotASocket);
        assert!(matches!(bind(&socket), Err(BindError::NotASocket(_))));
        assert_eq!(std::fs::read(&socket).unwrap(), b"not a socket");
        std::fs::remove_file(&socket).unwrap();

        drop(bind(&socket).unwrap());
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // A stale socket (its daemon gone) is replaced.
        let listener = bind(&socket).unwrap();
        let client = UnixStream::connect(&socket).unwrap();
        assert_eq!(
            peer_uid(&listener.accept().unwrap().0).unwrap(),
            rustix::process::getuid().as_raw()
        );
        drop(client);
        assert_eq!(remove_socket(&socket).unwrap(), SocketFile::Removed);
        assert_eq!(remove_socket(&socket).unwrap(), SocketFile::Absent);
    }

    #[test]
    fn the_states_keep_their_names_on_the_wire() {
        let named = [
            (Headline::NotRunning, "not_running"),
            (Headline::Starting, "starting"),
            (Headline::UpToDate, "up_to_date"),
            (Headline::Syncing(3), "syncing"),
            (Headline::Paused, "paused"),
            (Headline::Offline("timed out".to_owned()), "offline"),
            (Headline::WaitingForConfirmation(2), "waiting"),
            (Headline::Incomplete(1), "incomplete"),
            (
                Headline::NeedsAttention("signed out".to_owned()),
                "attention",
            ),
            (Headline::Error("disk full".to_owned()), "error"),
        ];
        for (headline, name) in named {
            let state = StatusState::of(&headline);
            let quoted = serde_json::to_string(name).unwrap();
            assert_eq!(serde_json::to_string(&state).unwrap(), quoted);
            assert_eq!(serde_json::from_str::<StatusState>(&quoted).unwrap(), state);
        }
    }

    #[test]
    fn every_state_is_in_the_list_of_all_once() {
        // Exhaustive: a new state does not compile until it has its place in `ALL`.
        let place = |state: StatusState| match state {
            StatusState::NotRunning => 0,
            StatusState::Starting => 1,
            StatusState::UpToDate => 2,
            StatusState::Syncing => 3,
            StatusState::Paused => 4,
            StatusState::Offline => 5,
            StatusState::Waiting => 6,
            StatusState::Incomplete => 7,
            StatusState::Attention => 8,
            StatusState::Error => 9,
        };
        for (index, state) in StatusState::ALL.into_iter().enumerate() {
            assert_eq!(place(state), index, "{state:?}");
        }
    }

    #[test]
    fn a_line_too_long_is_refused() {
        let long = vec![b'x'; MAX_LINE + 10];
        assert!(matches!(
            read_line(&mut long.as_slice()),
            Err(ReadLineError::TooLong)
        ));
        let mut exact = vec![b'x'; MAX_LINE];
        exact.push(b'\n');
        assert_eq!(
            read_line(&mut exact.as_slice()).unwrap().unwrap().len(),
            MAX_LINE
        );
    }
}
