//! The state database (ARCHITECTURE § 5): the last synced state, the remote mirror and the
//! journal of side effects in progress, in SQLite.
//!
//! What it guarantees:
//! - **durability**: WAL with `synchronous=FULL` (note 12 B229: `NORMAL` loses the last
//!   transactions on a power cut), so that a committed transaction is on the disk;
//! - **one writer**: an exclusive `flock` on `lock`, held as long as the [`StateDb`] lives, so that
//!   two pdrive processes never sync the same folder;
//! - **never repaired in silence** (note 12 B216): a database of another schema version, of another
//!   application, or damaged is refused with an explicit error and left untouched. Only a fresh,
//!   empty file receives the schema. There are no migrations before the first release: a new
//!   schema means `pdrive reset`;
//! - **explicit transactions**: every write goes through a [`StateTransaction`], which writes
//!   nothing unless committed;
//! - **valid content**: constraints in the schema (one shape per kind of row, unique places,
//!   unique links) and full validation on load, by the engine's own constructors.
//!
//! The file is created 0600 (it holds file names in clear, as the disk does; never content nor
//! keys), in a 0700 folder.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{DirBuilder, File, OpenOptions};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pdrive_engine::guards::{LocalRootRecord, RemoteMode, RemoteRootRecord, RootMarker};
use pdrive_engine::remote_decision::{DirtyLine, DirtyReason, ScanDepth, mark};
use pdrive_engine::{
    Completeness, ContentSignature, DeviceName, FileSize, InvalidRemoteObservation, LinkId,
    LocalFileBinding, LocalFileState, LocalFolderBinding, LocalIdentity, LocalPath,
    ModificationTime, NodeName, RemoteBinding, RemoteFile, RemoteGone, RemoteKind, RemoteName,
    RemoteNode, RemoteObservation, RevisionId, Sha1Digest, SyncedFile, SyncedId, SyncedKind,
    SyncedNode, SyncedParent, SyncedTree, UnknownReason, VolumeId,
};
use pdrive_proton::drive::DisplayPath;
use pdrive_proton::ids::{self, ShareId};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

/// The version of the schema below. Any change to the schema changes it: an older database is
/// then refused (never migrated, never recreated in silence).
pub const SCHEMA_VERSION: i64 = 7;

/// `PRAGMA application_id` of a pdrive database ("pdrv"): a SQLite file of another application is
/// never taken for an empty or older state.
const APPLICATION_ID: i64 = 0x7064_7276;

pub const DATABASE_FILE: &str = "state.db";
pub const LOCK_FILE: &str = "lock";

const SCHEMA: &str = "
CREATE TABLE settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    local_root BLOB NOT NULL,
    local_root_device INTEGER NOT NULL,
    local_root_inode INTEGER NOT NULL,
    root_marker TEXT NOT NULL,
    volume_id TEXT NOT NULL,
    share_id TEXT NOT NULL,
    remote_root_link_id TEXT NOT NULL,
    remote_root_path TEXT NOT NULL,
    device_name TEXT NOT NULL
) STRICT;

-- AUTOINCREMENT: an id is never reused, so that an intent naming a row that was deleted
-- meanwhile can never designate another one.
CREATE TABLE synced (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_id INTEGER REFERENCES synced (id) DEFERRABLE INITIALLY DEFERRED,
    name TEXT NOT NULL,
    link_id TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('folder', 'file')),
    local_device INTEGER,
    local_inode INTEGER,
    size INTEGER,
    mtime_seconds INTEGER,
    mtime_nanoseconds INTEGER CHECK (mtime_nanoseconds BETWEEN 0 AND 999999999),
    sha1 BLOB CHECK (length(sha1) = 20),
    revision_id TEXT,
    remote_binding TEXT NOT NULL CHECK (remote_binding IN ('bound', 'vacant')),
    CHECK (
        (kind = 'folder'
            AND ((local_device IS NOT NULL AND local_inode IS NOT NULL)
                OR (local_device IS NULL AND local_inode IS NULL))
            AND size IS NULL AND mtime_seconds IS NULL AND mtime_nanoseconds IS NULL
            AND sha1 IS NULL AND revision_id IS NULL)
        OR (kind = 'file' AND sha1 IS NOT NULL AND revision_id IS NOT NULL AND (
            (local_device IS NOT NULL AND local_inode IS NOT NULL AND size IS NOT NULL
                AND mtime_seconds IS NOT NULL AND mtime_nanoseconds IS NOT NULL)
            OR (local_device IS NULL AND local_inode IS NULL AND size IS NULL
                AND mtime_seconds IS NULL AND mtime_nanoseconds IS NULL)))
    )
) STRICT;
-- Ids start at 1: 0 stands for the root. NULLs are distinct in a plain UNIQUE constraint.
CREATE UNIQUE INDEX synced_place ON synced (coalesce(parent_id, 0), name);
CREATE UNIQUE INDEX synced_folder_identity ON synced (local_device, local_inode)
    WHERE kind = 'folder';

CREATE TABLE remote_node (
    link_id TEXT PRIMARY KEY,
    parent_link_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('folder', 'file')),
    presence TEXT NOT NULL
        CHECK (presence IN ('active', 'pending', 'trashed', 'left_scope', 'confirmed_absent')),
    name TEXT,
    listing TEXT CHECK (listing IN ('complete', 'unknown')),
    listing_unknown_reason TEXT,
    revision_id TEXT,
    previous_revision_id TEXT,
    size INTEGER,
    sha1 BLOB CHECK (length(sha1) = 20),
    seen_generation INTEGER NOT NULL CHECK (seen_generation >= 0),
    CHECK (
        (kind = 'folder' AND listing IS NOT NULL
            AND (listing = 'unknown') = (listing_unknown_reason IS NOT NULL)
            AND revision_id IS NULL AND previous_revision_id IS NULL
            AND size IS NULL AND sha1 IS NULL)
        OR (kind = 'file' AND revision_id IS NOT NULL
            AND listing IS NULL AND listing_unknown_reason IS NULL)
    )
) STRICT, WITHOUT ROWID;

CREATE TABLE volume_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    event_cursor TEXT,
    mode TEXT NOT NULL CHECK (mode IN ('bootstrap', 'steady', 'resync')),
    generation INTEGER NOT NULL CHECK (generation >= 0),
    -- When the cursor was put in place by the last bootstrap or renewal (Unix seconds): until
    -- the read delay after it, nothing is read (ticket 017: anchored, not counted from each run).
    renewed_at INTEGER NOT NULL
) STRICT;

-- Remote nodes to read again by ID (ticket 015, note 10 § 10.2): marked by an event, a folder's
-- listing, a verdict on a parent, a Refresh or an interrupted run, in the same transaction as
-- what marked them.
CREATE TABLE remote_dirty (
    link_id TEXT PRIMARY KEY,
    reason TEXT NOT NULL
        CHECK (reason IN ('verify', 'deleted', 'enumerated', 'created', 'updated')),
    first_seen_at INTEGER NOT NULL,
    not_before INTEGER NOT NULL,
    read_after INTEGER NOT NULL,
    attempts INTEGER NOT NULL CHECK (attempts >= 0),
    absent_since INTEGER
) STRICT, WITHOUT ROWID;

-- Remote folders whose children are to be listed (note 10 § 10.5).
CREATE TABLE folder_scan (
    link_id TEXT PRIMARY KEY,
    depth TEXT NOT NULL CHECK (depth IN ('shallow', 'deep'))
) STRICT, WITHOUT ROWID;

CREATE TABLE intent (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL CHECK (kind IN (
        'upload', 'upload_revision', 'download', 'download_revision',
        'create_local_folder', 'create_remote_folder', 'move_local', 'move_remote',
        'trash_local', 'trash_remote', 'conflict_copy')),
    copy_path TEXT,
    copy_device INTEGER,
    copy_inode INTEGER,
    sets_aside INTEGER,
    CHECK ((kind = 'conflict_copy') = (copy_path IS NOT NULL)
        AND (copy_path IS NULL) = (copy_device IS NULL)
        AND (copy_path IS NULL) = (copy_inode IS NULL)
        AND (sets_aside IS NULL OR kind = 'conflict_copy'))
) STRICT;
CREATE TABLE intent_local (
    intent_id INTEGER NOT NULL REFERENCES intent (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    path TEXT NOT NULL,
    PRIMARY KEY (intent_id, position)
) STRICT, WITHOUT ROWID;
CREATE TABLE intent_remote (
    intent_id INTEGER NOT NULL REFERENCES intent (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    link_id TEXT NOT NULL,
    PRIMARY KEY (intent_id, position)
) STRICT, WITHOUT ROWID;

-- One line per destructive or conflict effect, kept 90 days. Paths are bytes: a leftover of
-- .pdrive/tmp may have a name that is not UTF-8.
CREATE TABLE audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    event TEXT NOT NULL CHECK (event IN ('trashed_locally', 'trashed_remotely', 'conflict_copy')),
    subject BLOB NOT NULL CHECK (length(subject) > 0),
    destination BLOB,
    cause TEXT NOT NULL CHECK (cause IN (
        'deleted_remotely', 'deleted_locally', 'edit_conflict', 'edited_during_download',
        'left_by_interrupted_replacement', 'excluded')),
    CHECK ((event = 'trashed_remotely') = (destination IS NULL))
) STRICT;
CREATE INDEX audit_at ON audit (at);

-- One line per action that failed (ticket 014): what it is about, how many times it failed in a
-- row, when to try again, why. Cleared by the action's success.
CREATE TABLE retry (
    subject TEXT PRIMARY KEY CHECK (length(subject) > 0),
    path TEXT NOT NULL,
    attempts INTEGER NOT NULL CHECK (attempts > 0),
    next_attempt_at INTEGER NOT NULL,
    last_error TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- Folders excluded from the sync (ticket 019, `pdrive exclude add`): by link, so that the
-- exclusion follows the folder when another client moves it; the path is the one it was excluded
-- under, shown when the mirror no longer places the folder. `removing_local`: recorded, its local
-- copy not yet in the trash and its synced rows not yet forgotten (both done in the transaction
-- that makes it `active`).
CREATE TABLE exclusion (
    link_id TEXT PRIMARY KEY,
    path TEXT NOT NULL CHECK (length(path) > 0),
    stage TEXT NOT NULL CHECK (stage IN ('removing_local', 'active'))
) STRICT, WITHOUT ROWID;
";

// =============================================================================================
// Location
// =============================================================================================

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot locate the state folder: neither XDG_STATE_HOME nor HOME is an absolute path")]
pub struct NoStateDirectory;

/// `$XDG_STATE_HOME/pdrive`, or `$HOME/.local/state/pdrive`. A relative `XDG_STATE_HOME` is
/// ignored, as the XDG base directory specification says.
pub fn state_directory(
    xdg_state_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, NoStateDirectory> {
    let absolute = |value: Option<&OsStr>| {
        value
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(Path::to_path_buf)
    };
    absolute(xdg_state_home)
        .or_else(|| absolute(home).map(|home| home.join(".local").join("state")))
        .map(|base| base.join("pdrive"))
        .ok_or(NoStateDirectory)
}

// =============================================================================================
// Opening
// =============================================================================================

/// A connection setting that must hold for the guarantees above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    JournalMode,
    Synchronous,
    ForeignKeys,
}

impl std::fmt::Display for Setting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::JournalMode => "journal_mode=WAL",
            Self::Synchronous => "synchronous=FULL",
            Self::ForeignKeys => "foreign_keys=ON",
        })
    }
}

/// The open state database. Dropping it closes the database, then releases the lock.
pub struct StateDb {
    connection: Connection,
    path: PathBuf,
    // Never read: holding the open file holds the `flock`.
    _lock: File,
}

impl std::fmt::Debug for StateDb {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StateDb")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TakeLockError {
    #[error("cannot create the state folder {}: {source}", .path.display())]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open the lock file {}: {source}", .path.display())]
    OpenLock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("another pdrive is already using {} (is the daemon running?)", .0.display())]
    Locked(PathBuf),
    #[error("cannot lock {}: {source}", .path.display())]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Creates the state folder (0700) and takes the instance lock: one pdrive at a time on it.
fn take_lock(directory: &Path) -> Result<File, TakeLockError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|source| TakeLockError::CreateDirectory {
            path: directory.to_path_buf(),
            source,
        })?;
    let lock_path = directory.join(LOCK_FILE);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|source| TakeLockError::OpenLock {
            path: lock_path.clone(),
            source,
        })?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(TakeLockError::Locked(directory.to_path_buf()))
        }
        Err(std::fs::TryLockError::Error(source)) => Err(TakeLockError::Lock {
            path: lock_path,
            source,
        }),
    }
}

/// What is damaged in a state database.
#[derive(Debug)]
pub enum Damage {
    /// SQLite says it is not a database, or corrupt.
    Sqlite(rusqlite::Error),
    /// What `PRAGMA quick_check` found.
    Check(Vec<String>),
}

impl std::fmt::Display for Damage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sqlite(error) => error.fmt(formatter),
            Self::Check(verdicts) => formatter.write_str(&verdicts.join("; ")),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenLockedError {
    #[error("cannot create the state database {}: {source}", .path.display())]
    CreateDatabase {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open the state database {}: {source}", .path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error(
        "{} is not a pdrive state database; it was left untouched (move it away to start over)",
        .0.display()
    )]
    NotPdrive(PathBuf),
    #[error(
        "the state database {} has schema version {found}, this pdrive needs version {expected}; \
         it was left untouched: run `pdrive reset` to start over from a merge of both sides \
         (nothing is deleted)",
        .path.display()
    )]
    SchemaMismatch {
        path: PathBuf,
        found: i64,
        expected: i64,
    },
    #[error(
        "the state database {} is damaged ({detail}); it was left untouched: run `pdrive reset` \
         to start over from a merge of both sides (nothing is deleted)",
        .path.display()
    )]
    Damaged { path: PathBuf, detail: Damage },
    #[error("cannot read the state database {}: {detail}", .path.display())]
    Read {
        path: PathBuf,
        #[source]
        detail: rusqlite::Error,
    },
    #[error("cannot set {setting} on the state database {}: {source}", .path.display())]
    Configure {
        path: PathBuf,
        setting: Setting,
        #[source]
        source: rusqlite::Error,
    },
    #[error("the state database {} does not accept {setting}", .path.display())]
    Refused { path: PathBuf, setting: Setting },
    #[error("cannot create the schema of the state database {}: {source}", .path.display())]
    CreateSchema {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
}

/// Whether the database file holds a pdrive state of this schema.
enum Header {
    Fresh,
    Current,
}

impl StateDb {
    /// Opens (or creates) `<directory>/state.db`, the instance lock already held.
    fn open_locked(directory: &Path, lock: File) -> Result<Self, OpenLockedError> {
        // Created by us, 0600, before SQLite sees it; SQLite gives its `-wal` and `-shm` files
        // the permissions of the database. Opened below without `SQLITE_OPEN_CREATE`.
        let path = directory.join(DATABASE_FILE);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => file
                .sync_all()
                .and_then(|()| File::open(directory)?.sync_all())
                .map_err(|source| OpenLockedError::CreateDatabase {
                    path: path.clone(),
                    source,
                })?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(OpenLockedError::CreateDatabase { path, source }),
        }
        let mut connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|source| OpenLockedError::Open {
            path: path.clone(),
            source,
        })?;

        // Read only, before anything writes: a database that is refused stays byte for byte as
        // it was.
        // Only what SQLite itself calls corrupt is "damaged"; anything else (busy, I/O) is a
        // failure to open, which a later attempt may not meet.
        let damaged = |path: &Path, error: rusqlite::Error| match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt) => {
                OpenLockedError::Damaged {
                    path: path.to_path_buf(),
                    detail: Damage::Sqlite(error),
                }
            }
            _ => OpenLockedError::Read {
                path: path.to_path_buf(),
                detail: error,
            },
        };
        let read_pragma = |connection: &Connection, pragma: &str| {
            connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get::<_, i64>(0))
        };
        let application_id =
            read_pragma(&connection, "application_id").map_err(|error| damaged(&path, error))?;
        let user_version =
            read_pragma(&connection, "user_version").map_err(|error| damaged(&path, error))?;
        let objects: i64 = connection
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .map_err(|error| damaged(&path, error))?;
        let header = match (application_id, user_version, objects) {
            (0, 0, 0) => Header::Fresh,
            (APPLICATION_ID, SCHEMA_VERSION, _) => Header::Current,
            (APPLICATION_ID, found, _) => {
                return Err(OpenLockedError::SchemaMismatch {
                    path,
                    found,
                    expected: SCHEMA_VERSION,
                });
            }
            _ => return Err(OpenLockedError::NotPdrive(path)),
        };
        if matches!(header, Header::Current) {
            let mut verdicts: Vec<String> = Vec::new();
            {
                let mut statement = connection
                    .prepare("PRAGMA quick_check(10)")
                    .map_err(|error| damaged(&path, error))?;
                let rows = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|error| damaged(&path, error))?;
                for row in rows {
                    verdicts.push(row.map_err(|error| damaged(&path, error))?);
                }
            }
            if verdicts != ["ok"] {
                return Err(OpenLockedError::Damaged {
                    path,
                    detail: Damage::Check(verdicts),
                });
            }
        }

        let configure = |setting: Setting| {
            let path = &path;
            move |source| OpenLockedError::Configure {
                path: path.clone(),
                setting,
                source,
            }
        };
        let journal_mode: String = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(configure(Setting::JournalMode))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(OpenLockedError::Refused {
                path: path.clone(),
                setting: Setting::JournalMode,
            });
        }
        connection
            .execute_batch("PRAGMA synchronous = FULL")
            .map_err(configure(Setting::Synchronous))?;
        let synchronous =
            read_pragma(&connection, "synchronous").map_err(configure(Setting::Synchronous))?;
        // 2 is FULL.
        if synchronous != 2 {
            return Err(OpenLockedError::Refused {
                path: path.clone(),
                setting: Setting::Synchronous,
            });
        }
        connection
            .execute_batch("PRAGMA foreign_keys = ON")
            .map_err(configure(Setting::ForeignKeys))?;
        let foreign_keys =
            read_pragma(&connection, "foreign_keys").map_err(configure(Setting::ForeignKeys))?;
        if foreign_keys != 1 {
            return Err(OpenLockedError::Refused {
                path: path.clone(),
                setting: Setting::ForeignKeys,
            });
        }

        if matches!(header, Header::Fresh) {
            let create_schema = |source| OpenLockedError::CreateSchema {
                path: path.clone(),
                source,
            };
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(create_schema)?;
            transaction
                .execute_batch(SCHEMA)
                .and_then(|()| {
                    transaction.execute_batch(&format!(
                        "PRAGMA application_id = {APPLICATION_ID}; \
                         PRAGMA user_version = {SCHEMA_VERSION};"
                    ))
                })
                .map_err(create_schema)?;
            transaction.commit().map_err(create_schema)?;
        }

        Ok(Self {
            connection,
            path,
            _lock: lock,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenStateError {
    #[error("cannot create the state folder {}: {source}", .path.display())]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open the lock file {}: {source}", .path.display())]
    OpenLock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("another pdrive is already using {} (is the daemon running?)", .0.display())]
    Locked(PathBuf),
    #[error("cannot lock {}: {source}", .path.display())]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot create the state database {}: {source}", .path.display())]
    CreateDatabase {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open the state database {}: {source}", .path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error(
        "{} is not a pdrive state database; it was left untouched (move it away to start over)",
        .0.display()
    )]
    NotPdrive(PathBuf),
    #[error(
        "the state database {} has schema version {found}, this pdrive needs version {expected}; \
         it was left untouched: run `pdrive reset` to start over from a merge of both sides \
         (nothing is deleted)",
        .path.display()
    )]
    SchemaMismatch {
        path: PathBuf,
        found: i64,
        expected: i64,
    },
    #[error(
        "the state database {} is damaged ({detail}); it was left untouched: run `pdrive reset` \
         to start over from a merge of both sides (nothing is deleted)",
        .path.display()
    )]
    Damaged { path: PathBuf, detail: Damage },
    #[error("cannot read the state database {}: {detail}", .path.display())]
    Read {
        path: PathBuf,
        #[source]
        detail: rusqlite::Error,
    },
    #[error("cannot set {setting} on the state database {}: {source}", .path.display())]
    Configure {
        path: PathBuf,
        setting: Setting,
        #[source]
        source: rusqlite::Error,
    },
    #[error("the state database {} does not accept {setting}", .path.display())]
    Refused { path: PathBuf, setting: Setting },
    #[error("cannot create the schema of the state database {}: {source}", .path.display())]
    CreateSchema {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
}

impl StateDb {
    /// Opens (or creates) `<directory>/state.db`, after taking the instance lock
    /// `<directory>/lock`.
    pub fn open(directory: &Path) -> Result<Self, OpenStateError> {
        let lock = take_lock(directory).map_err(|error| match error {
            TakeLockError::CreateDirectory { path, source } => {
                OpenStateError::CreateDirectory { path, source }
            }
            TakeLockError::OpenLock { path, source } => OpenStateError::OpenLock { path, source },
            TakeLockError::Locked(path) => OpenStateError::Locked(path),
            TakeLockError::Lock { path, source } => OpenStateError::Lock { path, source },
        })?;
        Self::open_locked(directory, lock).map_err(|error| match error {
            OpenLockedError::CreateDatabase { path, source } => {
                OpenStateError::CreateDatabase { path, source }
            }
            OpenLockedError::Open { path, source } => OpenStateError::Open { path, source },
            OpenLockedError::NotPdrive(path) => OpenStateError::NotPdrive(path),
            OpenLockedError::SchemaMismatch {
                path,
                found,
                expected,
            } => OpenStateError::SchemaMismatch {
                path,
                found,
                expected,
            },
            OpenLockedError::Damaged { path, detail } => OpenStateError::Damaged { path, detail },
            OpenLockedError::Read { path, detail } => OpenStateError::Read { path, detail },
            OpenLockedError::Configure {
                path,
                setting,
                source,
            } => OpenStateError::Configure {
                path,
                setting,
                source,
            },
            OpenLockedError::Refused { path, setting } => OpenStateError::Refused { path, setting },
            OpenLockedError::CreateSchema { path, source } => {
                OpenStateError::CreateSchema { path, source }
            }
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

// =============================================================================================
// Transactions
// =============================================================================================

/// Every write of the state. Dropped without [`StateTransaction::commit`], it writes nothing.
pub struct StateTransaction<'db> {
    transaction: rusqlite::Transaction<'db>,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot start a transaction on the state database: {0}")]
pub struct BeginError(#[source] rusqlite::Error);

impl StateDb {
    /// An `IMMEDIATE` transaction: the write lock is taken now, never halfway through.
    pub fn begin(&mut self) -> Result<StateTransaction<'_>, BeginError> {
        self.connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map(|transaction| StateTransaction { transaction })
            .map_err(BeginError)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot commit to the state database: {0}")]
pub struct CommitError(#[source] rusqlite::Error);

impl StateTransaction<'_> {
    /// Deferred constraints (a parent row deleted before its children) are checked here.
    pub fn commit(self) -> Result<(), CommitError> {
        self.transaction.commit().map_err(CommitError)
    }
}

// =============================================================================================
// Stored values
// =============================================================================================

// Device and inode numbers, sizes are `u64`; SQLite integers are `i64`. The bits are kept as
// they are (an inode number above 2^63 comes back intact); SQL never compares them by order.

fn stored_u64(value: u64) -> i64 {
    value.cast_signed()
}

fn loaded_u64(value: i64) -> u64 {
    value.cast_unsigned()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the stored path `{0}` is not a path of valid names")]
pub struct InvalidStoredPath(String);

/// Names never contain `/`: joined by it, a path is stored losslessly as text.
fn stored_path(path: &LocalPath) -> String {
    path.to_string()
}

fn loaded_path(text: String) -> Result<LocalPath, InvalidStoredPath> {
    let components: Option<Vec<NodeName>> = text
        .split('/')
        .map(|component| NodeName::new(component.to_owned()).ok())
        .collect();
    components
        .and_then(LocalPath::new)
        .ok_or(InvalidStoredPath(text))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a stored SHA-1 is {0} bytes long instead of 20")]
pub struct InvalidStoredDigest(usize);

fn loaded_sha1(bytes: Vec<u8>) -> Result<Sha1Digest, InvalidStoredDigest> {
    let length = bytes.len();
    <[u8; 20]>::try_from(bytes)
        .map(Sha1Digest)
        .map_err(|_| InvalidStoredDigest(length))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the stored identifier {0} is out of range")]
pub struct InvalidStoredId(i64);

fn loaded_synced_id(value: i64) -> Result<SyncedId, InvalidStoredId> {
    u64::try_from(value)
        .ok()
        .filter(|&id| id > 0)
        .map(SyncedId)
        .ok_or(InvalidStoredId(value))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("synced row {} cannot be stored: its id is out of SQLite's range", .0.0)]
pub struct UnstorableSyncedId(SyncedId);

fn stored_synced_id(id: SyncedId) -> Result<i64, UnstorableSyncedId> {
    i64::try_from(id.0)
        .ok()
        .filter(|&value| value > 0)
        .ok_or(UnstorableSyncedId(id))
}

// Proton's identifiers are checked as pdrive-proton checks those of the server: a damaged
// database never yields an identifier that could become a path in a request.

/// A stored link that Proton would not accept: the database was damaged.
#[derive(Debug)]
struct LoadedLinkError(ids::InvalidLinkId);

fn loaded_link(value: String) -> Result<LinkId, LoadedLinkError> {
    ids::LinkId::new(value)
        .map(|link| LinkId(link.as_str().into()))
        .map_err(LoadedLinkError)
}

/// A stored link that Proton would not accept: the database was damaged.
#[derive(Debug)]
struct StoredLinkInvalid(ids::InvalidLinkId);

/// A stored revision that Proton would not accept: the database was damaged.
#[derive(Debug)]
struct StoredRevisionInvalid(ids::InvalidRevisionId);

/// The identifiers of one cycle's loads, each held once: a link is in the synced state and in
/// the mirror, a folder is the parent of each of its children, a revision is in both; Proton's
/// identifiers are 88 characters, and a tree of 100 000 nodes would hold each up to four times
/// (ticket 022). Dropped after the loads; what they returned keeps sharing.
#[derive(Debug, Default)]
pub struct SharedIds(HashSet<Arc<str>>);

impl SharedIds {
    fn share(&mut self, value: &str) -> Arc<str> {
        if let Some(shared) = self.0.get(value) {
            return Arc::clone(shared);
        }
        let shared: Arc<str> = value.into();
        self.0.insert(Arc::clone(&shared));
        shared
    }

    fn link(&mut self, value: String) -> Result<LinkId, StoredLinkInvalid> {
        ids::LinkId::new(value)
            .map(|link| LinkId(self.share(link.as_str())))
            .map_err(StoredLinkInvalid)
    }

    fn revision(&mut self, value: String) -> Result<RevisionId, StoredRevisionInvalid> {
        ids::RevisionId::new(value)
            .map(|revision| RevisionId(self.share(revision.as_str())))
            .map_err(StoredRevisionInvalid)
    }
}

/// A stored volume that Proton would not accept: the database was damaged.
#[derive(Debug)]
struct LoadedVolumeError(ids::InvalidVolumeId);

fn loaded_volume(value: String) -> Result<VolumeId, LoadedVolumeError> {
    ids::VolumeId::new(value)
        .map(|volume| VolumeId(volume.as_str().to_owned()))
        .map_err(LoadedVolumeError)
}

// =============================================================================================
// settings
// =============================================================================================

/// What `pdrive init` records: which local folder is synced with which remote folder, and the
/// name of this device in conflict copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub local_root: PathBuf,
    /// The root's identity and marker, for the root guard (ARCHITECTURE § 6.7).
    pub local_root_record: LocalRootRecord,
    pub remote_root: RemoteRootRecord,
    pub share: ShareId,
    /// The remote folder as the user named it, for display only: the link is the reference.
    pub remote_display_path: DisplayPath,
    pub device: DeviceName,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot save the settings: {0}")]
pub struct SaveSettingsError(#[source] rusqlite::Error);

impl StateTransaction<'_> {
    pub fn save_settings(&self, settings: &Settings) -> Result<(), SaveSettingsError> {
        self.transaction
            .execute(
                "INSERT OR REPLACE INTO settings (id, local_root, local_root_device,
                     local_root_inode, root_marker, volume_id, share_id, remote_root_link_id,
                     remote_root_path, device_name)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    settings.local_root.as_os_str().as_bytes(),
                    stored_u64(settings.local_root_record.identity.device),
                    stored_u64(settings.local_root_record.identity.inode),
                    settings.local_root_record.marker.0,
                    settings.remote_root.volume.0,
                    settings.share.as_str(),
                    settings.remote_root.link.0,
                    settings.remote_display_path.to_string(),
                    settings.device.as_str(),
                ],
            )
            .map(|_| ())
            .map_err(SaveSettingsError)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadSettingsError {
    #[error("cannot read the settings: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("the stored settings are invalid: {0}")]
    Volume(#[source] ids::InvalidVolumeId),
    #[error("the stored settings are invalid: {0}")]
    Link(#[source] ids::InvalidLinkId),
    #[error("the stored settings are invalid: {0}")]
    Share(#[source] ids::InvalidShareId),
    #[error("the stored remote folder path is invalid: {0}")]
    DisplayPath(#[source] pdrive_proton::drive::ParseDisplayPathError),
    #[error("the stored device name is invalid: {0}")]
    DeviceName(#[source] pdrive_engine::conflict_name::InvalidDeviceName),
}

/// One row of `settings`, as stored.
struct StoredSettings {
    local_root: Vec<u8>,
    device: i64,
    inode: i64,
    marker: String,
    volume: String,
    share: String,
    link: String,
    display_path: String,
    device_name: String,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct LoadSettingsError(#[from] ReadSettingsError);

impl StateDb {
    /// `None` before `pdrive init`.
    pub fn load_settings(&self) -> Result<Option<Settings>, LoadSettingsError> {
        Ok(read_settings(&self.connection)?)
    }
}

/// The settings through any connection: also that of a database set aside by `pdrive reset`,
/// whose other tables may not be readable.
fn read_settings(connection: &Connection) -> Result<Option<Settings>, ReadSettingsError> {
    let stored = connection
        .query_row(
            "SELECT local_root, local_root_device, local_root_inode, root_marker, volume_id,
                     share_id, remote_root_link_id, remote_root_path, device_name
                 FROM settings WHERE id = 1",
            [],
            |row| {
                Ok(StoredSettings {
                    local_root: row.get(0)?,
                    device: row.get(1)?,
                    inode: row.get(2)?,
                    marker: row.get(3)?,
                    volume: row.get(4)?,
                    share: row.get(5)?,
                    link: row.get(6)?,
                    display_path: row.get(7)?,
                    device_name: row.get(8)?,
                })
            },
        )
        .optional()
        .map_err(ReadSettingsError::Read)?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    Ok(Some(Settings {
        local_root: PathBuf::from(std::ffi::OsString::from_vec(stored.local_root)),
        local_root_record: LocalRootRecord {
            identity: LocalIdentity {
                device: loaded_u64(stored.device),
                inode: loaded_u64(stored.inode),
            },
            marker: RootMarker(stored.marker),
        },
        remote_root: RemoteRootRecord {
            volume: loaded_volume(stored.volume)
                .map_err(|LoadedVolumeError(error)| ReadSettingsError::Volume(error))?,
            link: loaded_link(stored.link)
                .map_err(|LoadedLinkError(error)| ReadSettingsError::Link(error))?,
        },
        share: ShareId::new(stored.share).map_err(ReadSettingsError::Share)?,
        remote_display_path: DisplayPath::parse(&stored.display_path)
            .map_err(ReadSettingsError::DisplayPath)?,
        device: DeviceName::new(stored.device_name).map_err(ReadSettingsError::DeviceName)?,
    }))
}

// =============================================================================================
// synced
// =============================================================================================

const FOLDER: &str = "folder";
const FILE: &str = "file";

/// The columns of a `synced` row after `id`, `parent_id`, `name`, `link_id`.
struct SyncedColumns {
    kind: &'static str,
    device: Option<i64>,
    inode: Option<i64>,
    size: Option<i64>,
    mtime_seconds: Option<i64>,
    mtime_nanoseconds: Option<u32>,
    sha1: Option<[u8; 20]>,
    revision: Option<String>,
}

const REMOTE_BOUND: &str = "bound";
const REMOTE_VACANT: &str = "vacant";

fn stored_remote_binding(binding: RemoteBinding) -> &'static str {
    match binding {
        RemoteBinding::Bound => REMOTE_BOUND,
        RemoteBinding::Vacant => REMOTE_VACANT,
    }
}

fn synced_columns(kind: &SyncedKind) -> SyncedColumns {
    match kind {
        SyncedKind::Folder { local } => {
            let bound = match local {
                LocalFolderBinding::Bound(identity) => Some(identity),
                LocalFolderBinding::Vacant => None,
            };
            SyncedColumns {
                kind: FOLDER,
                device: bound.map(|identity| stored_u64(identity.device)),
                inode: bound.map(|identity| stored_u64(identity.inode)),
                size: None,
                mtime_seconds: None,
                mtime_nanoseconds: None,
                sha1: None,
                revision: None,
            }
        }
        SyncedKind::File(file) => {
            let bound = match file.local {
                LocalFileBinding::Bound(state) => Some(state),
                LocalFileBinding::SetAside => None,
            };
            SyncedColumns {
                kind: FILE,
                device: bound.map(|state| stored_u64(state.identity.device)),
                inode: bound.map(|state| stored_u64(state.identity.inode)),
                size: bound.map(|state| stored_u64(state.signature.size.0)),
                mtime_seconds: bound.map(|state| state.signature.modified.seconds()),
                mtime_nanoseconds: bound.map(|state| state.signature.modified.nanoseconds()),
                sha1: Some(file.sha1.0),
                revision: Some(file.revision.0.to_string()),
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(transparent)]
pub struct StoredParentError(#[from] UnstorableSyncedId);

fn stored_parent(parent: SyncedParent) -> Result<Option<i64>, StoredParentError> {
    match parent {
        SyncedParent::Root => Ok(None),
        SyncedParent::Node(id) => Ok(Some(stored_synced_id(id)?)),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InsertSyncedError {
    #[error(transparent)]
    Parent(#[from] StoredParentError),
    #[error("cannot add the synced row of {name}: {source}")]
    Write {
        name: NodeName,
        #[source]
        source: rusqlite::Error,
    },
    #[error("the new synced row of {0} received an id out of range")]
    Id(NodeName),
}

impl StateTransaction<'_> {
    /// Adds a row, bound to its link (a new node is where it was just made); the database
    /// chooses its id, never one used before.
    pub fn insert_synced(
        &self,
        parent: SyncedParent,
        name: &NodeName,
        remote: &LinkId,
        kind: &SyncedKind,
    ) -> Result<SyncedId, InsertSyncedError> {
        let columns = synced_columns(kind);
        self.transaction
            .execute(
                "INSERT INTO synced (parent_id, name, link_id, kind, local_device, local_inode,
                     size, mtime_seconds, mtime_nanoseconds, sha1, revision_id, remote_binding)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'bound')",
                params![
                    stored_parent(parent)?,
                    name.as_str(),
                    remote.0,
                    columns.kind,
                    columns.device,
                    columns.inode,
                    columns.size,
                    columns.mtime_seconds,
                    columns.mtime_nanoseconds,
                    columns.sha1,
                    columns.revision,
                ],
            )
            .map_err(|source| InsertSyncedError::Write {
                name: name.clone(),
                source,
            })?;
        loaded_synced_id(self.transaction.last_insert_rowid())
            .map_err(|_| InsertSyncedError::Id(name.clone()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReplaceSyncedError {
    #[error(transparent)]
    Id(#[from] UnstorableSyncedId),
    #[error(transparent)]
    Parent(#[from] StoredParentError),
    #[error("cannot rewrite synced row {}: {source}", .id.0)]
    Write {
        id: SyncedId,
        #[source]
        source: rusqlite::Error,
    },
    #[error("synced row {} does not exist", .0.0)]
    Missing(SyncedId),
}

impl StateTransaction<'_> {
    /// Rewrites every column of an existing row.
    pub fn replace_synced(&self, node: &SyncedNode) -> Result<(), ReplaceSyncedError> {
        let columns = synced_columns(&node.kind);
        let changed = self
            .transaction
            .execute(
                "UPDATE synced SET parent_id = ?2, name = ?3, link_id = ?4, kind = ?5,
                     local_device = ?6, local_inode = ?7, size = ?8, mtime_seconds = ?9,
                     mtime_nanoseconds = ?10, sha1 = ?11, revision_id = ?12, remote_binding = ?13
                 WHERE id = ?1",
                params![
                    stored_synced_id(node.id)?,
                    stored_parent(node.parent)?,
                    node.name.as_str(),
                    node.remote.0,
                    columns.kind,
                    columns.device,
                    columns.inode,
                    columns.size,
                    columns.mtime_seconds,
                    columns.mtime_nanoseconds,
                    columns.sha1,
                    columns.revision,
                    stored_remote_binding(node.remote_binding),
                ],
            )
            .map_err(|source| ReplaceSyncedError::Write {
                id: node.id,
                source,
            })?;
        if changed == 0 {
            return Err(ReplaceSyncedError::Missing(node.id));
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DeleteSyncedError {
    #[error(transparent)]
    Id(#[from] UnstorableSyncedId),
    #[error("cannot delete synced row {}: {source}", .id.0)]
    Write {
        id: SyncedId,
        #[source]
        source: rusqlite::Error,
    },
    #[error("synced row {} does not exist", .0.0)]
    Missing(SyncedId),
}

impl StateTransaction<'_> {
    /// A folder's rows may be deleted in any order within the transaction: the parent constraint
    /// is checked at commit.
    pub fn delete_synced(&self, id: SyncedId) -> Result<(), DeleteSyncedError> {
        let changed = self
            .transaction
            .execute(
                "DELETE FROM synced WHERE id = ?1",
                params![stored_synced_id(id)?],
            )
            .map_err(|source| DeleteSyncedError::Write { id, source })?;
        if changed == 0 {
            return Err(DeleteSyncedError::Missing(id));
        }
        Ok(())
    }
}

/// The side where pdrive puts a node back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VacantSide {
    Local,
    Remote,
}

#[derive(Debug, thiserror::Error)]
pub enum MarkVacantError {
    #[error(transparent)]
    Id(#[from] UnstorableSyncedId),
    #[error("cannot mark synced row {} as being put back: {source}", .id.0)]
    Write {
        id: SyncedId,
        #[source]
        source: rusqlite::Error,
    },
}

impl StateTransaction<'_> {
    /// Records that the node of row `id` is absent from `side` by pdrive's doing, until pdrive
    /// puts it back there (ticket 027): locally, the row loses its local identity and signature
    /// (a file is then [`LocalFileBinding::SetAside`], a folder [`LocalFolderBinding::Vacant`]);
    /// remotely, it is [`RemoteBinding::Vacant`]. A row that no longer exists has nothing to put
    /// back.
    pub fn mark_vacant(&self, id: SyncedId, side: VacantSide) -> Result<(), MarkVacantError> {
        let sql = match side {
            VacantSide::Local => {
                "UPDATE synced SET local_device = NULL, local_inode = NULL, size = NULL,
                     mtime_seconds = NULL, mtime_nanoseconds = NULL
                 WHERE id = ?1"
            }
            VacantSide::Remote => "UPDATE synced SET remote_binding = 'vacant' WHERE id = ?1",
        };
        self.transaction
            .execute(sql, params![stored_synced_id(id)?])
            .map_err(|source| MarkVacantError::Write { id, source })?;
        Ok(())
    }
}

/// What a stored `synced` row says that the engine's types cannot hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidSyncedRow {
    #[error(transparent)]
    Id(#[from] InvalidStoredId),
    #[error("invalid name: {0}")]
    Name(#[source] pdrive_engine::InvalidName),
    #[error(transparent)]
    Link(ids::InvalidLinkId),
    #[error(transparent)]
    Revision(ids::InvalidRevisionId),
    #[error(transparent)]
    Sha1(#[from] InvalidStoredDigest),
    #[error("invalid modification time: {0}")]
    ModificationTime(#[source] pdrive_engine::InvalidModificationTime),
    #[error("its columns do not describe a folder nor a file")]
    Shape,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadSyncedSharingError {
    #[error("cannot read the synced state: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("synced row {id} is invalid: {problem}")]
    Row {
        id: i64,
        #[source]
        problem: InvalidSyncedRow,
    },
    #[error("the synced state is inconsistent: {0}")]
    Tree(#[source] pdrive_engine::InvalidSyncedTree),
}

/// One row of `synced`, as stored.
struct StoredSynced {
    id: i64,
    parent: Option<i64>,
    name: String,
    link: String,
    kind: String,
    device: Option<i64>,
    inode: Option<i64>,
    size: Option<i64>,
    mtime_seconds: Option<i64>,
    mtime_nanoseconds: Option<u32>,
    sha1: Option<Vec<u8>>,
    revision: Option<String>,
    remote_binding: String,
}

fn loaded_synced(
    stored: StoredSynced,
    shared: &mut SharedIds,
) -> Result<SyncedNode, InvalidSyncedRow> {
    let kind = match (
        stored.kind.as_str(),
        stored.device,
        stored.inode,
        stored.sha1,
        stored.revision,
    ) {
        (FOLDER, device, inode, None, None)
            if stored.size.is_none()
                && stored.mtime_seconds.is_none()
                && stored.mtime_nanoseconds.is_none() =>
        {
            SyncedKind::Folder {
                local: match (device, inode) {
                    (Some(device), Some(inode)) => LocalFolderBinding::Bound(LocalIdentity {
                        device: loaded_u64(device),
                        inode: loaded_u64(inode),
                    }),
                    (None, None) => LocalFolderBinding::Vacant,
                    _ => return Err(InvalidSyncedRow::Shape),
                },
            }
        }
        (FILE, device, inode, Some(sha1), Some(revision)) => {
            let local = match (
                device,
                inode,
                stored.size,
                stored.mtime_seconds,
                stored.mtime_nanoseconds,
            ) {
                (Some(device), Some(inode), Some(size), Some(seconds), Some(nanoseconds)) => {
                    LocalFileBinding::Bound(LocalFileState {
                        identity: LocalIdentity {
                            device: loaded_u64(device),
                            inode: loaded_u64(inode),
                        },
                        signature: ContentSignature {
                            size: FileSize(loaded_u64(size)),
                            modified: ModificationTime::new(seconds, nanoseconds)
                                .map_err(InvalidSyncedRow::ModificationTime)?,
                        },
                    })
                }
                (None, None, None, None, None) => LocalFileBinding::SetAside,
                _ => return Err(InvalidSyncedRow::Shape),
            };
            SyncedKind::File(SyncedFile {
                local,
                sha1: loaded_sha1(sha1)?,
                revision: shared
                    .revision(revision)
                    .map_err(|invalid| InvalidSyncedRow::Revision(invalid.0))?,
            })
        }
        _ => return Err(InvalidSyncedRow::Shape),
    };
    Ok(SyncedNode {
        id: loaded_synced_id(stored.id)?,
        parent: match stored.parent {
            None => SyncedParent::Root,
            Some(parent) => SyncedParent::Node(loaded_synced_id(parent)?),
        },
        name: NodeName::new(stored.name).map_err(InvalidSyncedRow::Name)?,
        remote: shared
            .link(stored.link)
            .map_err(|invalid| InvalidSyncedRow::Link(invalid.0))?,
        remote_binding: match stored.remote_binding.as_str() {
            REMOTE_BOUND => RemoteBinding::Bound,
            REMOTE_VACANT => RemoteBinding::Vacant,
            _ => return Err(InvalidSyncedRow::Shape),
        },
        kind,
    })
}

impl StateDb {
    /// [`StateDb::load_synced`], its identifiers shared with the other loads of `shared`.
    pub fn load_synced_sharing(
        &self,
        shared: &mut SharedIds,
    ) -> Result<SyncedTree, LoadSyncedSharingError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, parent_id, name, link_id, kind, local_device, local_inode, size,
                     mtime_seconds, mtime_nanoseconds, sha1, revision_id, remote_binding
                 FROM synced",
            )
            .map_err(LoadSyncedSharingError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok(StoredSynced {
                    id: row.get(0)?,
                    parent: row.get(1)?,
                    name: row.get(2)?,
                    link: row.get(3)?,
                    kind: row.get(4)?,
                    device: row.get(5)?,
                    inode: row.get(6)?,
                    size: row.get(7)?,
                    mtime_seconds: row.get(8)?,
                    mtime_nanoseconds: row.get(9)?,
                    sha1: row.get(10)?,
                    revision: row.get(11)?,
                    remote_binding: row.get(12)?,
                })
            })
            .map_err(LoadSyncedSharingError::Read)?;
        let mut nodes = Vec::new();
        for row in rows {
            let stored = row.map_err(LoadSyncedSharingError::Read)?;
            let id = stored.id;
            nodes.push(
                loaded_synced(stored, shared)
                    .map_err(|problem| LoadSyncedSharingError::Row { id, problem })?,
            );
        }
        SyncedTree::new(nodes).map_err(LoadSyncedSharingError::Tree)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadSyncedError {
    #[error("cannot read the synced state: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("synced row {id} is invalid: {problem}")]
    Row {
        id: i64,
        #[source]
        problem: InvalidSyncedRow,
    },
    #[error("the synced state is inconsistent: {0}")]
    Tree(#[source] pdrive_engine::InvalidSyncedTree),
}

impl StateDb {
    /// The whole synced state, validated by the engine (parents, unique places, links and
    /// identities): an inconsistent state is an error, never repaired.
    pub fn load_synced(&self) -> Result<SyncedTree, LoadSyncedError> {
        self.load_synced_sharing(&mut SharedIds::default())
            .map_err(|error| match error {
                LoadSyncedSharingError::Read(error) => LoadSyncedError::Read(error),
                LoadSyncedSharingError::Row { id, problem } => LoadSyncedError::Row { id, problem },
                LoadSyncedSharingError::Tree(error) => LoadSyncedError::Tree(error),
            })
    }
}

/// The local side of a synced row, as recorded: what the daemon compares with the disk when
/// inotify reports a path (ticket 026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedLocal {
    Folder(LocalIdentity),
    /// A folder pdrive is putting back ([`LocalFolderBinding::Vacant`]): whatever is on the disk
    /// there is news.
    VacantFolder,
    File(LocalFileBinding),
}

#[derive(Debug, thiserror::Error)]
pub enum RecordedAlongError {
    #[error("cannot read the synced state: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("a synced row at the reported path is invalid")]
    Row,
}

impl StateDb {
    /// The local side recorded for each component of `path`, from the root down; it stops at
    /// the first component without a synced row (nothing is recorded below it).
    pub fn recorded_along(
        &self,
        path: &LocalPath,
    ) -> Result<Vec<RecordedLocal>, RecordedAlongError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, kind, local_device, local_inode, size, mtime_seconds,
                     mtime_nanoseconds
                 FROM synced WHERE coalesce(parent_id, 0) = ?1 AND name = ?2",
            )
            .map_err(RecordedAlongError::Read)?;
        let mut recorded = Vec::new();
        let mut parent: i64 = 0;
        for name in path.components() {
            type Row = (
                i64,
                String,
                Option<i64>,
                Option<i64>,
                Option<i64>,
                Option<i64>,
                Option<u32>,
            );
            let row: Option<Row> = statement
                .query_row(params![parent, name.as_str()], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                })
                .optional()
                .map_err(RecordedAlongError::Read)?;
            let Some((id, kind, device, inode, size, seconds, nanoseconds)) = row else {
                break;
            };
            let identity = device.zip(inode).map(|(device, inode)| LocalIdentity {
                device: loaded_u64(device),
                inode: loaded_u64(inode),
            });
            let local = match (kind.as_str(), identity) {
                (FOLDER, Some(identity)) => RecordedLocal::Folder(identity),
                (FOLDER, None) => RecordedLocal::VacantFolder,
                (FILE, None) => RecordedLocal::File(LocalFileBinding::SetAside),
                (FILE, Some(identity)) => {
                    let (Some(size), Some(seconds), Some(nanoseconds)) =
                        (size, seconds, nanoseconds)
                    else {
                        return Err(RecordedAlongError::Row);
                    };
                    RecordedLocal::File(LocalFileBinding::Bound(LocalFileState {
                        identity,
                        signature: ContentSignature {
                            size: FileSize(loaded_u64(size)),
                            modified: ModificationTime::new(seconds, nanoseconds)
                                .map_err(|_| RecordedAlongError::Row)?,
                        },
                    }))
                }
                _ => return Err(RecordedAlongError::Row),
            };
            recorded.push(local);
            parent = id;
        }
        Ok(recorded)
    }
}

// =============================================================================================
// remote_node: the remote mirror
// =============================================================================================

pub use pdrive_engine::remote_decision::{
    Generation, MirrorFile, MirrorKind, MirrorName, MirrorNode, MirrorPresence, UnixSeconds,
};

fn stored_presence(presence: MirrorPresence) -> &'static str {
    match presence {
        MirrorPresence::Active => "active",
        MirrorPresence::Pending => "pending",
        MirrorPresence::Gone(RemoteGone::Trashed) => "trashed",
        MirrorPresence::Gone(RemoteGone::LeftScope) => "left_scope",
        MirrorPresence::Gone(RemoteGone::ConfirmedAbsent) => "confirmed_absent",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SaveMirrorNodeError {
    #[error("generation {0} is out of SQLite's range")]
    Generation(u64),
    #[error("cannot save remote node {}: {source}", .link.0)]
    Write {
        link: LinkId,
        #[source]
        source: rusqlite::Error,
    },
}

impl StateTransaction<'_> {
    /// Inserts the node, or rewrites it entirely.
    pub fn save_mirror_node(&self, node: &MirrorNode) -> Result<(), SaveMirrorNodeError> {
        let (kind, listing, reason, file) = match &node.kind {
            MirrorKind::Folder(Completeness::Complete) => (FOLDER, Some("complete"), None, None),
            MirrorKind::Folder(Completeness::Unknown(reason)) => {
                (FOLDER, Some("unknown"), Some(reason.0.as_str()), None)
            }
            MirrorKind::File(file) => (FILE, None, None, Some(file)),
        };
        let name = match &node.name {
            MirrorName::Decrypted(name) => Some(name.as_str()),
            MirrorName::Undecryptable => None,
        };
        let generation = i64::try_from(node.seen_generation.0)
            .map_err(|_| SaveMirrorNodeError::Generation(node.seen_generation.0))?;
        self.transaction
            .execute(
                "INSERT OR REPLACE INTO remote_node (link_id, parent_link_id, kind, presence, name,
                     listing, listing_unknown_reason, revision_id, previous_revision_id, size,
                     sha1, seen_generation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    node.link.0,
                    node.parent.0,
                    kind,
                    stored_presence(node.presence),
                    name,
                    listing,
                    reason,
                    file.map(|file| &*file.revision.0),
                    file.and_then(|file| file.previous_revision.as_ref())
                        .map(|revision| &*revision.0),
                    file.and_then(|file| file.size)
                        .map(|size| stored_u64(size.0)),
                    file.and_then(|file| file.sha1).map(|sha1| sha1.0),
                    generation,
                ],
            )
            .map(|_| ())
            .map_err(|source| SaveMirrorNodeError::Write {
                link: node.link.clone(),
                source,
            })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DeleteMirrorNodeError {
    #[error("cannot delete remote node {}: {source}", .link.0)]
    Write {
        link: LinkId,
        #[source]
        source: rusqlite::Error,
    },
    #[error("remote node {} is not in the mirror", .0.0)]
    Missing(LinkId),
}

impl StateTransaction<'_> {
    pub fn delete_mirror_node(&self, link: &LinkId) -> Result<(), DeleteMirrorNodeError> {
        let changed = self
            .transaction
            .execute(
                "DELETE FROM remote_node WHERE link_id = ?1",
                params![link.0],
            )
            .map_err(|source| DeleteMirrorNodeError::Write {
                link: link.clone(),
                source,
            })?;
        if changed == 0 {
            return Err(DeleteMirrorNodeError::Missing(link.clone()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidMirrorRow {
    #[error(transparent)]
    Link(ids::InvalidLinkId),
    #[error(transparent)]
    Revision(ids::InvalidRevisionId),
    #[error(transparent)]
    Sha1(#[from] InvalidStoredDigest),
    #[error("its columns do not describe a folder nor a file")]
    Shape,
    #[error("unknown presence `{0}`")]
    Presence(String),
    #[error("generation {0} is out of range")]
    Generation(i64),
}

#[derive(Debug, thiserror::Error)]
pub enum LoadMirrorSharingError {
    #[error("cannot read the remote mirror: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("remote node {link} is invalid in the mirror: {problem}")]
    Row {
        link: String,
        #[source]
        problem: InvalidMirrorRow,
    },
}

/// One row of `remote_node`, as stored.
struct StoredMirror {
    link: String,
    parent: String,
    kind: String,
    presence: String,
    name: Option<String>,
    listing: Option<String>,
    listing_reason: Option<String>,
    revision: Option<String>,
    previous_revision: Option<String>,
    size: Option<i64>,
    sha1: Option<Vec<u8>>,
    generation: i64,
}

fn loaded_mirror(
    stored: StoredMirror,
    shared: &mut SharedIds,
) -> Result<MirrorNode, InvalidMirrorRow> {
    let kind = match (
        stored.kind.as_str(),
        stored.listing.as_deref(),
        stored.listing_reason,
        stored.revision,
    ) {
        (FOLDER, Some("complete"), None, None)
            if stored.previous_revision.is_none()
                && stored.size.is_none()
                && stored.sha1.is_none() =>
        {
            MirrorKind::Folder(Completeness::Complete)
        }
        (FOLDER, Some("unknown"), Some(reason), None)
            if stored.previous_revision.is_none()
                && stored.size.is_none()
                && stored.sha1.is_none() =>
        {
            MirrorKind::Folder(Completeness::Unknown(UnknownReason(reason)))
        }
        (FILE, None, None, Some(revision)) => MirrorKind::File(MirrorFile {
            revision: shared
                .revision(revision)
                .map_err(|invalid| InvalidMirrorRow::Revision(invalid.0))?,
            previous_revision: stored
                .previous_revision
                .map(|revision| shared.revision(revision))
                .transpose()
                .map_err(|invalid| InvalidMirrorRow::Revision(invalid.0))?,
            size: stored.size.map(|size| FileSize(loaded_u64(size))),
            sha1: stored.sha1.map(loaded_sha1).transpose()?,
        }),
        _ => return Err(InvalidMirrorRow::Shape),
    };
    let presence = match stored.presence.as_str() {
        "active" => MirrorPresence::Active,
        "pending" => MirrorPresence::Pending,
        "trashed" => MirrorPresence::Gone(RemoteGone::Trashed),
        "left_scope" => MirrorPresence::Gone(RemoteGone::LeftScope),
        "confirmed_absent" => MirrorPresence::Gone(RemoteGone::ConfirmedAbsent),
        _ => return Err(InvalidMirrorRow::Presence(stored.presence)),
    };
    Ok(MirrorNode {
        link: shared
            .link(stored.link)
            .map_err(|invalid| InvalidMirrorRow::Link(invalid.0))?,
        parent: shared
            .link(stored.parent)
            .map_err(|invalid| InvalidMirrorRow::Link(invalid.0))?,
        name: stored
            .name
            .map_or(MirrorName::Undecryptable, MirrorName::Decrypted),
        kind,
        presence,
        seen_generation: Generation(
            u64::try_from(stored.generation)
                .map_err(|_| InvalidMirrorRow::Generation(stored.generation))?,
        ),
    })
}

impl StateDb {
    /// [`StateDb::load_mirror`], its identifiers shared with the other loads of `shared`.
    pub fn load_mirror_sharing(
        &self,
        shared: &mut SharedIds,
    ) -> Result<Vec<MirrorNode>, LoadMirrorSharingError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT link_id, parent_link_id, kind, presence, name, listing,
                     listing_unknown_reason, revision_id, previous_revision_id, size, sha1,
                     seen_generation
                 FROM remote_node ORDER BY link_id",
            )
            .map_err(LoadMirrorSharingError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok(StoredMirror {
                    link: row.get(0)?,
                    parent: row.get(1)?,
                    kind: row.get(2)?,
                    presence: row.get(3)?,
                    name: row.get(4)?,
                    listing: row.get(5)?,
                    listing_reason: row.get(6)?,
                    revision: row.get(7)?,
                    previous_revision: row.get(8)?,
                    size: row.get(9)?,
                    sha1: row.get(10)?,
                    generation: row.get(11)?,
                })
            })
            .map_err(LoadMirrorSharingError::Read)?;
        let mut nodes = Vec::new();
        for row in rows {
            let stored = row.map_err(LoadMirrorSharingError::Read)?;
            let link = stored.link.clone();
            nodes.push(
                loaded_mirror(stored, shared)
                    .map_err(|problem| LoadMirrorSharingError::Row { link, problem })?,
            );
        }
        Ok(nodes)
    }
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct LoadMirrorError(#[from] LoadMirrorSharingError);

impl StateDb {
    /// Every node of the mirror, gone ones included, ordered by link.
    pub fn load_mirror(&self) -> Result<Vec<MirrorNode>, LoadMirrorError> {
        Ok(self.load_mirror_sharing(&mut SharedIds::default())?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the remote mirror is not a valid observation: {0}")]
pub struct MirrorObservationError(#[source] pub InvalidRemoteObservation);

/// The engine's view of the mirror: active nodes, and the verdict of each gone one. Pure.
pub fn remote_observation(
    root: LinkId,
    mirror: &[MirrorNode],
) -> Result<RemoteObservation, MirrorObservationError> {
    let mut nodes = Vec::new();
    let mut gone = std::collections::HashMap::new();
    for node in mirror {
        match node.presence {
            MirrorPresence::Gone(verdict) => {
                gone.insert(node.link.clone(), verdict);
            }
            // Neither present nor proven gone: the engine freezes what a synced row says of it.
            MirrorPresence::Pending => {}
            MirrorPresence::Active => nodes.push(RemoteNode {
                link: node.link.clone(),
                parent: node.parent.clone(),
                name: match &node.name {
                    MirrorName::Decrypted(name) => RemoteName::from_decrypted(name.clone()),
                    MirrorName::Undecryptable => RemoteName::Undecryptable,
                },
                kind: match &node.kind {
                    MirrorKind::Folder(completeness) => RemoteKind::Folder(completeness.clone()),
                    MirrorKind::File(file) => RemoteKind::File(RemoteFile {
                        revision: file.revision.clone(),
                        sha1: file.sha1,
                    }),
                },
            }),
        }
    }
    RemoteObservation::new(root, nodes, gone).map_err(MirrorObservationError)
}

// =============================================================================================
// volume_state
// =============================================================================================

/// The position in the remote event stream (an opaque event ID).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventCursor(pub String);

/// The state of the remote mirror as a whole (note 10 § 10.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeState {
    /// `None` before the bootstrap read the latest event.
    pub cursor: Option<EventCursor>,
    pub mode: RemoteMode,
    pub generation: Generation,
    /// When the last bootstrap or renewal put the cursor in place: while the mirror is renewed,
    /// nothing is read before the read delay after it (a read could lag behind a change made
    /// before the cursor moved, and no event would ever correct it).
    pub renewed_at: UnixSeconds,
}

#[derive(Debug, thiserror::Error)]
pub enum SaveVolumeStateError {
    #[error("generation {0} is out of SQLite's range")]
    Generation(u64),
    #[error("cannot save the state of the remote mirror: {0}")]
    Write(#[source] rusqlite::Error),
}

impl StateTransaction<'_> {
    pub fn save_volume_state(&self, state: &VolumeState) -> Result<(), SaveVolumeStateError> {
        let generation = i64::try_from(state.generation.0)
            .map_err(|_| SaveVolumeStateError::Generation(state.generation.0))?;
        let mode = match state.mode {
            RemoteMode::Bootstrap => "bootstrap",
            RemoteMode::Steady => "steady",
            RemoteMode::Resync => "resync",
        };
        self.transaction
            .execute(
                "INSERT OR REPLACE INTO volume_state
                     (id, event_cursor, mode, generation, renewed_at)
                 VALUES (1, ?1, ?2, ?3, ?4)",
                params![
                    state.cursor.as_ref().map(|cursor| cursor.0.as_str()),
                    mode,
                    generation,
                    state.renewed_at.0
                ],
            )
            .map(|_| ())
            .map_err(SaveVolumeStateError::Write)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadVolumeStateError {
    #[error("cannot read the state of the remote mirror: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("the stored mirror mode `{0}` is unknown")]
    Mode(String),
    #[error("the stored generation {0} is out of range")]
    Generation(i64),
}

impl StateDb {
    /// `None` before the first sync.
    pub fn load_volume_state(&self) -> Result<Option<VolumeState>, LoadVolumeStateError> {
        let stored = self
            .connection
            .query_row(
                "SELECT event_cursor, mode, generation, renewed_at FROM volume_state WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(LoadVolumeStateError::Read)?;
        let Some((cursor, mode, generation, renewed_at)) = stored else {
            return Ok(None);
        };
        Ok(Some(VolumeState {
            cursor: cursor.map(EventCursor),
            mode: match mode.as_str() {
                "bootstrap" => RemoteMode::Bootstrap,
                "steady" => RemoteMode::Steady,
                "resync" => RemoteMode::Resync,
                _ => return Err(LoadVolumeStateError::Mode(mode)),
            },
            generation: Generation(
                u64::try_from(generation)
                    .map_err(|_| LoadVolumeStateError::Generation(generation))?,
            ),
            renewed_at: UnixSeconds(renewed_at),
        }))
    }
}

// =============================================================================================
// remote_dirty and folder_scan: what the mirror has yet to read (note 10 § 10.2)
// =============================================================================================

fn stored_reason(reason: DirtyReason) -> &'static str {
    match reason {
        DirtyReason::Verify => "verify",
        DirtyReason::Deleted => "deleted",
        DirtyReason::Enumerated => "enumerated",
        DirtyReason::Created => "created",
        DirtyReason::Updated => "updated",
    }
}

fn stored_depth(depth: ScanDepth) -> &'static str {
    match depth {
        ScanDepth::Shallow => "shallow",
        ScanDepth::Deep => "deep",
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot save the mark of remote node {}: {source}", .link.0)]
pub struct SaveDirtyError {
    link: LinkId,
    #[source]
    source: rusqlite::Error,
}

impl SaveDirtyError {
    fn into_source(self) -> rusqlite::Error {
        self.source
    }
}

impl StateTransaction<'_> {
    /// Inserts the line, or rewrites it entirely.
    pub fn save_dirty(&self, line: &DirtyLine) -> Result<(), SaveDirtyError> {
        self.transaction
            .execute(
                "INSERT OR REPLACE INTO remote_dirty (link_id, reason, first_seen_at, not_before,
                     read_after, attempts, absent_since)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    line.link.0,
                    stored_reason(line.reason),
                    line.first_seen.0,
                    line.not_before.0,
                    line.read_after.0,
                    line.attempts,
                    line.absent_since.map(|since| since.0),
                ],
            )
            .map(|_| ())
            .map_err(|source| SaveDirtyError {
                link: line.link.clone(),
                source,
            })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot mark remote node {} to read again: {source}", .link.0)]
pub struct MarkDirtyError {
    link: LinkId,
    #[source]
    source: rusqlite::Error,
}

impl StateTransaction<'_> {
    /// Marks `link` to read again, merged with the line it may have (the engine's [`mark`]: a
    /// pending absence keeps its first read).
    pub fn mark_dirty(
        &self,
        link: &LinkId,
        reason: DirtyReason,
        now: UnixSeconds,
    ) -> Result<(), MarkDirtyError> {
        let failed = |source| MarkDirtyError {
            link: link.clone(),
            source,
        };
        let existing = self
            .transaction
            .query_row(
                "SELECT reason, first_seen_at, not_before, read_after, attempts, absent_since
                 FROM remote_dirty WHERE link_id = ?1",
                params![link.0],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, u32>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(failed)?
            .map(
                |(stored, first_seen, not_before, read_after, attempts, absent_since)| DirtyLine {
                    link: link.clone(),
                    reason: loaded_reason(&stored).unwrap_or(DirtyReason::Verify),
                    first_seen: UnixSeconds(first_seen),
                    not_before: UnixSeconds(not_before),
                    read_after: UnixSeconds(read_after),
                    attempts,
                    absent_since: absent_since.map(UnixSeconds),
                },
            );
        let merged = mark(existing.as_ref(), link, reason, now, now);
        self.save_dirty(&merged)
            .map_err(|error| failed(error.into_source()))
    }
}

fn loaded_reason(stored: &str) -> Option<DirtyReason> {
    Some(match stored {
        "verify" => DirtyReason::Verify,
        "deleted" => DirtyReason::Deleted,
        "enumerated" => DirtyReason::Enumerated,
        "created" => DirtyReason::Created,
        "updated" => DirtyReason::Updated,
        _ => return None,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("cannot delete the mark of remote node {}: {source}", .link.0)]
pub struct DeleteDirtyError {
    link: LinkId,
    #[source]
    source: rusqlite::Error,
}

impl StateTransaction<'_> {
    /// Deletes the line of `link`, if it has one.
    pub fn delete_dirty(&self, link: &LinkId) -> Result<(), DeleteDirtyError> {
        self.transaction
            .execute(
                "DELETE FROM remote_dirty WHERE link_id = ?1",
                params![link.0],
            )
            .map(|_| ())
            .map_err(|source| DeleteDirtyError {
                link: link.clone(),
                source,
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidDirtyRow {
    #[error(transparent)]
    Id(ids::InvalidLinkId),
    #[error("unknown reason `{0}`")]
    Reason(String),
}

#[derive(Debug, thiserror::Error)]
pub enum LoadDirtyError {
    #[error("cannot read the remote nodes to read again: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("the mark of remote node {link} is invalid: {problem}")]
    Row {
        link: String,
        #[source]
        problem: InvalidDirtyRow,
    },
}

impl StateDb {
    /// Every node to read again, by link.
    pub fn load_dirty(&self) -> Result<Vec<DirtyLine>, LoadDirtyError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT link_id, reason, first_seen_at, not_before, read_after, attempts,
                     absent_since
                 FROM remote_dirty ORDER BY link_id",
            )
            .map_err(LoadDirtyError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, u32>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            })
            .map_err(LoadDirtyError::Read)?;
        let mut lines = Vec::new();
        for row in rows {
            let (link, reason, first_seen, not_before, read_after, attempts, absent_since) =
                row.map_err(LoadDirtyError::Read)?;
            let invalid = |problem| LoadDirtyError::Row {
                link: link.clone(),
                problem,
            };
            let Some(reason) = loaded_reason(&reason) else {
                return Err(invalid(InvalidDirtyRow::Reason(reason)));
            };
            lines.push(DirtyLine {
                link: loaded_link(link.clone())
                    .map_err(|LoadedLinkError(error)| invalid(InvalidDirtyRow::Id(error)))?,
                reason,
                first_seen: UnixSeconds(first_seen),
                not_before: UnixSeconds(not_before),
                read_after: UnixSeconds(read_after),
                attempts,
                absent_since: absent_since.map(UnixSeconds),
            });
        }
        Ok(lines)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot save the examination of remote folder {}: {source}", .link.0)]
pub struct SaveScanError {
    link: LinkId,
    #[source]
    source: rusqlite::Error,
}

impl StateTransaction<'_> {
    /// Asks for the examination of `folder`; asked twice, the deeper one stands.
    pub fn save_scan(&self, folder: &LinkId, depth: ScanDepth) -> Result<(), SaveScanError> {
        self.transaction
            .execute(
                "INSERT INTO folder_scan (link_id, depth) VALUES (?1, ?2)
                 ON CONFLICT (link_id) DO UPDATE SET depth =
                     CASE WHEN folder_scan.depth = 'deep' THEN 'deep' ELSE excluded.depth END",
                params![folder.0, stored_depth(depth)],
            )
            .map(|_| ())
            .map_err(|source| SaveScanError {
                link: folder.clone(),
                source,
            })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot delete the examination of remote folder {}: {source}", .link.0)]
pub struct DeleteScanError {
    link: LinkId,
    #[source]
    source: rusqlite::Error,
}

impl StateTransaction<'_> {
    pub fn delete_scan(&self, folder: &LinkId) -> Result<(), DeleteScanError> {
        self.transaction
            .execute(
                "DELETE FROM folder_scan WHERE link_id = ?1",
                params![folder.0],
            )
            .map(|_| ())
            .map_err(|source| DeleteScanError {
                link: folder.clone(),
                source,
            })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadScansError {
    #[error("cannot read the remote folders to examine: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("the examination of remote folder {link} is invalid: {problem}")]
    Row {
        link: String,
        #[source]
        problem: ids::InvalidLinkId,
    },
    #[error("unknown examination depth `{0}`")]
    Depth(String),
}

impl StateDb {
    /// Every folder to examine, by link.
    pub fn load_scans(&self) -> Result<Vec<(LinkId, ScanDepth)>, LoadScansError> {
        let mut statement = self
            .connection
            .prepare("SELECT link_id, depth FROM folder_scan ORDER BY link_id")
            .map_err(LoadScansError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(LoadScansError::Read)?;
        let mut scans = Vec::new();
        for row in rows {
            let (link, depth) = row.map_err(LoadScansError::Read)?;
            let depth = match depth.as_str() {
                "shallow" => ScanDepth::Shallow,
                "deep" => ScanDepth::Deep,
                _ => return Err(LoadScansError::Depth(depth)),
            };
            let link = loaded_link(link.clone())
                .map_err(|LoadedLinkError(problem)| LoadScansError::Row { link, problem })?;
            scans.push((link, depth));
        }
        Ok(scans)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot prune the remote mirror: {0}")]
pub struct PruneMirrorError(#[source] rusqlite::Error);

impl StateTransaction<'_> {
    /// Deletes the verdicts no `synced` row names any more: they were kept as the engine's proof
    /// of a remote deletion, and nothing needs that proof now. Returns how many.
    pub fn prune_gone_mirror_nodes(&self) -> Result<usize, PruneMirrorError> {
        self.transaction
            .execute(
                "DELETE FROM remote_node
                 WHERE presence IN ('trashed', 'left_scope', 'confirmed_absent')
                     AND link_id NOT IN (SELECT link_id FROM synced)",
                [],
            )
            .map_err(PruneMirrorError)
    }
}

// =============================================================================================
// intent: the journal of side effects in progress (ARCHITECTURE § 9)
// =============================================================================================

/// A rename to a conflict copy: at recovery, a copy found with the expected identity records
/// the set-aside row before any reconciliation (ARCHITECTURE § 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictCopyIntent {
    pub copy: LocalPath,
    pub identity: LocalIdentity,
    /// The synced file whose local place the rename vacates. Not a foreign key: the row may be
    /// gone at recovery, and ids are never reused.
    pub sets_aside: Option<SyncedId>,
}

/// The side effect in progress: the plan's actions that touch a side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentKind {
    Upload,
    UploadRevision,
    Download,
    DownloadRevision,
    CreateLocalFolder,
    CreateRemoteFolder,
    MoveLocal,
    MoveRemote,
    TrashLocal,
    TrashRemote,
    RenameLocalToConflictCopy(ConflictCopyIntent),
}

/// An effect recorded before it is attempted: what to verify again on both sides if pdrive
/// stops before the transaction that closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub kind: IntentKind,
    /// Local places the effect touches (source and destination): rescanned.
    pub local: Vec<LocalPath>,
    /// Remote nodes the effect touches: read again by ID. Grows with
    /// [`StateTransaction::add_intent_link`] as soon as a new link is known (an upload's draft).
    pub remote: Vec<LinkId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IntentId(i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedIntent {
    pub id: IntentId,
    pub intent: Intent,
}

fn stored_intent_kind(kind: &IntentKind) -> &'static str {
    match kind {
        IntentKind::Upload => "upload",
        IntentKind::UploadRevision => "upload_revision",
        IntentKind::Download => "download",
        IntentKind::DownloadRevision => "download_revision",
        IntentKind::CreateLocalFolder => "create_local_folder",
        IntentKind::CreateRemoteFolder => "create_remote_folder",
        IntentKind::MoveLocal => "move_local",
        IntentKind::MoveRemote => "move_remote",
        IntentKind::TrashLocal => "trash_local",
        IntentKind::TrashRemote => "trash_remote",
        IntentKind::RenameLocalToConflictCopy(_) => "conflict_copy",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RecordIntentError {
    #[error(transparent)]
    SetsAside(#[from] UnstorableSyncedId),
    #[error("cannot record an intent: {0}")]
    Write(#[source] rusqlite::Error),
}

impl StateTransaction<'_> {
    pub fn record_intent(&self, intent: &Intent) -> Result<IntentId, RecordIntentError> {
        let copy = match &intent.kind {
            IntentKind::RenameLocalToConflictCopy(copy) => Some(copy),
            _ => None,
        };
        let sets_aside = copy
            .and_then(|copy| copy.sets_aside)
            .map(stored_synced_id)
            .transpose()?;
        self.transaction
            .execute(
                "INSERT INTO intent (kind, copy_path, copy_device, copy_inode, sets_aside)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    stored_intent_kind(&intent.kind),
                    copy.map(|copy| stored_path(&copy.copy)),
                    copy.map(|copy| stored_u64(copy.identity.device)),
                    copy.map(|copy| stored_u64(copy.identity.inode)),
                    sets_aside,
                ],
            )
            .map_err(RecordIntentError::Write)?;
        let id = IntentId(self.transaction.last_insert_rowid());
        for (position, path) in (0_i64..).zip(&intent.local) {
            self.transaction
                .execute(
                    "INSERT INTO intent_local (intent_id, position, path) VALUES (?1, ?2, ?3)",
                    params![id.0, position, stored_path(path)],
                )
                .map_err(RecordIntentError::Write)?;
        }
        for (position, link) in (0_i64..).zip(&intent.remote) {
            self.transaction
                .execute(
                    "INSERT INTO intent_remote (intent_id, position, link_id)
                     VALUES (?1, ?2, ?3)",
                    params![id.0, position, link.0],
                )
                .map_err(RecordIntentError::Write)?;
        }
        Ok(id)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AddIntentLinkError {
    #[error("cannot add link {} to an intent: {source}", .link.0)]
    Write {
        link: LinkId,
        #[source]
        source: rusqlite::Error,
    },
    #[error("the intent is not in the journal")]
    Missing,
}

impl StateTransaction<'_> {
    /// Records a link learned while the effect runs (the draft of an upload), so that a restart
    /// reads it again — and the echo of the effect is recognized (ARCHITECTURE § 7.2).
    pub fn add_intent_link(&self, id: IntentId, link: &LinkId) -> Result<(), AddIntentLinkError> {
        let write = |source| AddIntentLinkError::Write {
            link: link.clone(),
            source,
        };
        let exists: bool = self
            .transaction
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM intent WHERE id = ?1)",
                params![id.0],
                |row| row.get(0),
            )
            .map_err(write)?;
        if !exists {
            return Err(AddIntentLinkError::Missing);
        }
        self.transaction
            .execute(
                "INSERT INTO intent_remote (intent_id, position, link_id)
                 VALUES (?1,
                     (SELECT coalesce(max(position) + 1, 0) FROM intent_remote
                      WHERE intent_id = ?1),
                     ?2)",
                params![id.0, link.0],
            )
            .map(|_| ())
            .map_err(write)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CloseIntentError {
    #[error("cannot close an intent: {0}")]
    Write(#[source] rusqlite::Error),
    #[error("the intent is not in the journal")]
    Missing,
}

impl StateTransaction<'_> {
    /// In the transaction that records the effect's result (ARCHITECTURE § 9).
    pub fn close_intent(&self, id: IntentId) -> Result<(), CloseIntentError> {
        let changed = self
            .transaction
            .execute("DELETE FROM intent WHERE id = ?1", params![id.0])
            .map_err(CloseIntentError::Write)?;
        if changed == 0 {
            return Err(CloseIntentError::Missing);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidIntentRow {
    #[error(transparent)]
    Path(#[from] InvalidStoredPath),
    #[error(transparent)]
    Link(ids::InvalidLinkId),
    #[error(transparent)]
    SetsAside(#[from] InvalidStoredId),
    #[error("its columns do not describe an intent")]
    Shape,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadIntentsError {
    #[error("cannot read the journal of intents: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("intent {id} is invalid: {problem}")]
    Row {
        id: i64,
        #[source]
        problem: InvalidIntentRow,
    },
}

/// One row of `intent`, as stored.
struct StoredIntent {
    id: i64,
    kind: String,
    copy_path: Option<String>,
    copy_device: Option<i64>,
    copy_inode: Option<i64>,
    sets_aside: Option<i64>,
}

fn loaded_intent_kind(stored: StoredIntent) -> Result<IntentKind, InvalidIntentRow> {
    let simple = |kind| {
        if stored.copy_path.is_none()
            && stored.copy_device.is_none()
            && stored.copy_inode.is_none()
            && stored.sets_aside.is_none()
        {
            Ok(kind)
        } else {
            Err(InvalidIntentRow::Shape)
        }
    };
    match stored.kind.as_str() {
        "upload" => simple(IntentKind::Upload),
        "upload_revision" => simple(IntentKind::UploadRevision),
        "download" => simple(IntentKind::Download),
        "download_revision" => simple(IntentKind::DownloadRevision),
        "create_local_folder" => simple(IntentKind::CreateLocalFolder),
        "create_remote_folder" => simple(IntentKind::CreateRemoteFolder),
        "move_local" => simple(IntentKind::MoveLocal),
        "move_remote" => simple(IntentKind::MoveRemote),
        "trash_local" => simple(IntentKind::TrashLocal),
        "trash_remote" => simple(IntentKind::TrashRemote),
        "conflict_copy" => match (stored.copy_path, stored.copy_device, stored.copy_inode) {
            (Some(path), Some(device), Some(inode)) => {
                Ok(IntentKind::RenameLocalToConflictCopy(ConflictCopyIntent {
                    copy: loaded_path(path)?,
                    identity: LocalIdentity {
                        device: loaded_u64(device),
                        inode: loaded_u64(inode),
                    },
                    sets_aside: stored.sets_aside.map(loaded_synced_id).transpose()?,
                }))
            }
            _ => Err(InvalidIntentRow::Shape),
        },
        _ => Err(InvalidIntentRow::Shape),
    }
}

impl StateDb {
    /// The intents left by a run that stopped before closing them, oldest first.
    pub fn load_intents(&self) -> Result<Vec<RecordedIntent>, LoadIntentsError> {
        let mut intents = Vec::new();
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, kind, copy_path, copy_device, copy_inode, sets_aside
                 FROM intent ORDER BY id",
            )
            .map_err(LoadIntentsError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok(StoredIntent {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    copy_path: row.get(2)?,
                    copy_device: row.get(3)?,
                    copy_inode: row.get(4)?,
                    sets_aside: row.get(5)?,
                })
            })
            .map_err(LoadIntentsError::Read)?;
        let mut locals = self
            .connection
            .prepare("SELECT path FROM intent_local WHERE intent_id = ?1 ORDER BY position")
            .map_err(LoadIntentsError::Read)?;
        let mut remotes = self
            .connection
            .prepare("SELECT link_id FROM intent_remote WHERE intent_id = ?1 ORDER BY position")
            .map_err(LoadIntentsError::Read)?;
        for row in rows {
            let stored = row.map_err(LoadIntentsError::Read)?;
            let id = stored.id;
            let invalid = |problem| LoadIntentsError::Row { id, problem };
            let kind = loaded_intent_kind(stored).map_err(invalid)?;
            let mut local = Vec::new();
            for path in locals
                .query_map(params![id], |row| row.get::<_, String>(0))
                .map_err(LoadIntentsError::Read)?
            {
                local.push(loaded_path(path.map_err(LoadIntentsError::Read)?).map_err(
                    |problem| LoadIntentsError::Row {
                        id,
                        problem: problem.into(),
                    },
                )?);
            }
            let mut remote = Vec::new();
            for link in remotes
                .query_map(params![id], |row| row.get::<_, String>(0))
                .map_err(LoadIntentsError::Read)?
            {
                remote.push(loaded_link(link.map_err(LoadIntentsError::Read)?).map_err(
                    |LoadedLinkError(problem)| LoadIntentsError::Row {
                        id,
                        problem: InvalidIntentRow::Link(problem),
                    },
                )?);
            }
            intents.push(RecordedIntent {
                id: IntentId(id),
                intent: Intent {
                    kind,
                    local,
                    remote,
                },
            });
        }
        Ok(intents)
    }
}

// =============================================================================================
// audit: one line per destructive or conflict effect (ARCHITECTURE § 5, § 8.3)
// =============================================================================================

/// How long audit lines are kept: 90 days.
pub const AUDIT_RETENTION_SECONDS: i64 = 90 * 24 * 60 * 60;

/// What happened to the subject of an audit line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditEvent {
    /// Moved to the XDG trash, where it is now.
    TrashedLocally { trashed_as: PathBuf },
    /// Moved to Proton's trash.
    TrashedRemotely,
    /// Renamed out of the way as a conflict copy.
    ConflictCopy { copy: LocalPath },
}

/// Why it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditCause {
    /// Deleted on Proton: the local copy goes to the XDG trash.
    DeletedRemotely,
    /// Deleted here: the remote node goes to Proton's trash.
    DeletedLocally,
    /// Edited on both sides (or created under the same name): the plan's conflict copy.
    EditConflict,
    /// Edited here while its new remote version was downloading: the exchanged-out version.
    EditedDuringDownload,
    /// Found in `.pdrive/tmp/` at startup, exchanged out by a replacement that stopped halfway.
    LeftByInterruptedReplacement,
    /// Excluded from the sync (`pdrive exclude add`): the local copy of a folder that stays in
    /// Proton Drive.
    Excluded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub at: UnixSeconds,
    /// Relative to the local root: where the node was (`.pdrive/tmp/…` for a leftover).
    pub subject: PathBuf,
    pub event: AuditEvent,
    pub cause: AuditCause,
}

fn stored_audit_cause(cause: AuditCause) -> &'static str {
    match cause {
        AuditCause::DeletedRemotely => "deleted_remotely",
        AuditCause::DeletedLocally => "deleted_locally",
        AuditCause::EditConflict => "edit_conflict",
        AuditCause::EditedDuringDownload => "edited_during_download",
        AuditCause::LeftByInterruptedReplacement => "left_by_interrupted_replacement",
        AuditCause::Excluded => "excluded",
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RecordAuditError {
    #[error("the audit line has no subject")]
    NoSubject,
    #[error("cannot record an audit line: {0}")]
    Write(#[source] rusqlite::Error),
}

impl StateTransaction<'_> {
    /// In the transaction that closes the effect's intent.
    pub fn record_audit(&self, entry: &AuditEntry) -> Result<(), RecordAuditError> {
        let subject = entry.subject.as_os_str().as_bytes();
        if subject.is_empty() {
            return Err(RecordAuditError::NoSubject);
        }
        let (event, destination): (&str, Option<Vec<u8>>) = match &entry.event {
            AuditEvent::TrashedLocally { trashed_as } => (
                "trashed_locally",
                Some(trashed_as.as_os_str().as_bytes().to_vec()),
            ),
            AuditEvent::TrashedRemotely => ("trashed_remotely", None),
            AuditEvent::ConflictCopy { copy } => {
                ("conflict_copy", Some(stored_path(copy).into_bytes()))
            }
        };
        self.transaction
            .execute(
                "INSERT INTO audit (at, event, subject, destination, cause)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    entry.at.0,
                    event,
                    subject,
                    destination,
                    stored_audit_cause(entry.cause)
                ],
            )
            .map(|_| ())
            .map_err(RecordAuditError::Write)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot prune the audit lines: {0}")]
pub struct PruneAuditError(#[source] rusqlite::Error);

impl StateTransaction<'_> {
    /// Deletes the lines older than `before` (now minus [`AUDIT_RETENTION_SECONDS`]); returns
    /// how many.
    pub fn prune_audit(&self, before: UnixSeconds) -> Result<usize, PruneAuditError> {
        self.transaction
            .execute("DELETE FROM audit WHERE at < ?1", params![before.0])
            .map_err(PruneAuditError)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidAuditRow {
    #[error(transparent)]
    Path(#[from] InvalidStoredPath),
    #[error("its columns do not describe an audit line")]
    Shape,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadAuditError {
    #[error("cannot read the audit lines: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("audit line {id} is invalid: {problem}")]
    Row {
        id: i64,
        #[source]
        problem: InvalidAuditRow,
    },
}

/// One row of `audit`, as stored.
struct StoredAudit {
    at: i64,
    event: String,
    subject: Vec<u8>,
    destination: Option<Vec<u8>>,
    cause: String,
}

fn loaded_audit(stored: StoredAudit) -> Result<AuditEntry, InvalidAuditRow> {
    let event = match (stored.event.as_str(), stored.destination) {
        ("trashed_locally", Some(destination)) => AuditEvent::TrashedLocally {
            trashed_as: PathBuf::from(std::ffi::OsString::from_vec(destination)),
        },
        ("trashed_remotely", None) => AuditEvent::TrashedRemotely,
        ("conflict_copy", Some(destination)) => AuditEvent::ConflictCopy {
            copy: loaded_path(String::from_utf8(destination).map_err(|_| InvalidAuditRow::Shape)?)?,
        },
        _ => return Err(InvalidAuditRow::Shape),
    };
    let cause = match stored.cause.as_str() {
        "deleted_remotely" => AuditCause::DeletedRemotely,
        "deleted_locally" => AuditCause::DeletedLocally,
        "edit_conflict" => AuditCause::EditConflict,
        "edited_during_download" => AuditCause::EditedDuringDownload,
        "left_by_interrupted_replacement" => AuditCause::LeftByInterruptedReplacement,
        "excluded" => AuditCause::Excluded,
        _ => return Err(InvalidAuditRow::Shape),
    };
    Ok(AuditEntry {
        at: UnixSeconds(stored.at),
        subject: PathBuf::from(std::ffi::OsString::from_vec(stored.subject)),
        event,
        cause,
    })
}

impl StateDb {
    /// Every audit line, oldest first.
    pub fn load_audit(&self) -> Result<Vec<AuditEntry>, LoadAuditError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, at, event, subject, destination, cause FROM audit ORDER BY id")
            .map_err(LoadAuditError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    StoredAudit {
                        at: row.get(1)?,
                        event: row.get(2)?,
                        subject: row.get(3)?,
                        destination: row.get(4)?,
                        cause: row.get(5)?,
                    },
                ))
            })
            .map_err(LoadAuditError::Read)?;
        rows.map(|row| {
            let (id, stored) = row.map_err(LoadAuditError::Read)?;
            loaded_audit(stored).map_err(|problem| LoadAuditError::Row { id, problem })
        })
        .collect()
    }
}

// =============================================================================================
// The mirror as a whole
// =============================================================================================

// =============================================================================================
// retry: actions that failed (ticket 014)
// =============================================================================================

/// What a failed action is about, stable from one plan to the next: the plan is recomputed every
/// cycle, so the action itself has no identity, but the node it acts on has.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RetrySubject {
    /// A synced row (an edit, a move, a trash of a synced node).
    Synced(SyncedId),
    /// A local node that is not synced yet (an upload, a folder to create remotely).
    Local(LocalPath),
    /// A remote node that is not synced yet (a download, a folder to create locally).
    Remote(LinkId),
}

fn stored_retry_subject(subject: &RetrySubject) -> String {
    match subject {
        RetrySubject::Synced(id) => format!("synced:{}", id.0),
        RetrySubject::Local(path) => format!("local:{}", stored_path(path)),
        RetrySubject::Remote(link) => format!("remote:{}", link.0),
    }
}

fn loaded_retry_subject(text: &str) -> Option<RetrySubject> {
    let (kind, value) = text.split_once(':')?;
    match kind {
        "synced" => value
            .parse::<i64>()
            .ok()
            .and_then(|id| loaded_synced_id(id).ok())
            .map(RetrySubject::Synced),
        "local" => loaded_path(value.to_owned()).ok().map(RetrySubject::Local),
        "remote" => loaded_link(value.to_owned()).ok().map(RetrySubject::Remote),
        _ => None,
    }
}

/// Longest wait before an action that keeps failing is tried again.
pub const MAX_RETRY_DELAY_SECONDS: i64 = 60 * 60;

/// Pure: one minute after the first failure, doubling, at most an hour.
#[must_use]
pub fn retry_delay_seconds(attempts: u32) -> i64 {
    let doublings = attempts.saturating_sub(1).min(6);
    (60_i64 << doublings).min(MAX_RETRY_DELAY_SECONDS)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryEntry {
    pub subject: RetrySubject,
    /// Relative to the local root, for display (`status`, `filestatus`).
    pub path: String,
    /// Failures in a row.
    pub attempts: u32,
    pub next_attempt: UnixSeconds,
    pub last_error: String,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot record a failed action: {0}")]
pub struct RecordFailureError(#[source] rusqlite::Error);

impl StateTransaction<'_> {
    /// Counts one more failure of what `subject` is about; returns the line as now stored.
    pub fn record_failure(
        &self,
        subject: &RetrySubject,
        path: &str,
        error: &str,
        now: UnixSeconds,
    ) -> Result<RetryEntry, RecordFailureError> {
        let key = stored_retry_subject(subject);
        let previous: Option<i64> = self
            .transaction
            .query_row(
                "SELECT attempts FROM retry WHERE subject = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(RecordFailureError)?;
        let attempts = previous
            .and_then(|attempts| u32::try_from(attempts).ok())
            .unwrap_or(0)
            .saturating_add(1);
        let next_attempt = UnixSeconds(now.0.saturating_add(retry_delay_seconds(attempts)));
        self.transaction
            .execute(
                "INSERT OR REPLACE INTO retry (subject, path, attempts, next_attempt_at, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![key, path, attempts, next_attempt.0, error],
            )
            .map_err(RecordFailureError)?;
        Ok(RetryEntry {
            subject: subject.clone(),
            path: path.to_owned(),
            attempts,
            next_attempt,
            last_error: error.to_owned(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot clear a failed action: {0}")]
pub struct ClearFailureError(#[source] rusqlite::Error);

impl StateTransaction<'_> {
    /// What `subject` is about succeeded: its failures are forgotten. Nothing to forget is fine.
    pub fn clear_failure(&self, subject: &RetrySubject) -> Result<(), ClearFailureError> {
        self.transaction
            .execute(
                "DELETE FROM retry WHERE subject = ?1",
                params![stored_retry_subject(subject)],
            )
            .map(|_| ())
            .map_err(ClearFailureError)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadFailuresError {
    #[error("cannot read the failed actions: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("the failed action `{0}` is invalid")]
    Row(String),
}

impl StateDb {
    /// Every failed action, by subject.
    pub fn load_failures(&self) -> Result<Vec<RetryEntry>, LoadFailuresError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT subject, path, attempts, next_attempt_at, last_error FROM retry
                 ORDER BY subject",
            )
            .map_err(LoadFailuresError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(LoadFailuresError::Read)?;
        rows.map(|row| {
            let (subject, path, attempts, next_attempt, last_error) =
                row.map_err(LoadFailuresError::Read)?;
            let (Some(parsed), Ok(attempts)) =
                (loaded_retry_subject(&subject), u32::try_from(attempts))
            else {
                return Err(LoadFailuresError::Row(subject));
            };
            Ok(RetryEntry {
                subject: parsed,
                path,
                attempts,
                next_attempt: UnixSeconds(next_attempt),
                last_error,
            })
        })
        .collect()
    }
}

// =============================================================================================
// exclusion: selective sync (ticket 019)
// =============================================================================================

/// Where an exclusion is (ARCHITECTURE § 6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionStage {
    /// Recorded; the local copy is not in the trash yet, the synced rows are not forgotten yet.
    RemovingLocal,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusion {
    pub link: LinkId,
    /// Below the local root, as it was excluded.
    pub path: LocalPath,
    pub stage: ExclusionStage,
}

fn stored_stage(stage: ExclusionStage) -> &'static str {
    match stage {
        ExclusionStage::RemovingLocal => "removing_local",
        ExclusionStage::Active => "active",
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot record the exclusion of {path}: {source}")]
pub struct SaveExclusionError {
    path: LocalPath,
    #[source]
    source: rusqlite::Error,
}

impl StateTransaction<'_> {
    /// Records an exclusion, or moves it to another stage.
    pub fn save_exclusion(&self, exclusion: &Exclusion) -> Result<(), SaveExclusionError> {
        self.transaction
            .execute(
                "INSERT OR REPLACE INTO exclusion (link_id, path, stage) VALUES (?1, ?2, ?3)",
                params![
                    exclusion.link.0,
                    stored_path(&exclusion.path),
                    stored_stage(exclusion.stage)
                ],
            )
            .map(|_| ())
            .map_err(|source| SaveExclusionError {
                path: exclusion.path.clone(),
                source,
            })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DeleteExclusionError {
    #[error("cannot remove the exclusion of link {link}: {source}", link = .link.0)]
    Write {
        link: LinkId,
        #[source]
        source: rusqlite::Error,
    },
    #[error("link {} is not excluded", .0.0)]
    Missing(LinkId),
}

impl StateTransaction<'_> {
    pub fn delete_exclusion(&self, link: &LinkId) -> Result<(), DeleteExclusionError> {
        let changed = self
            .transaction
            .execute("DELETE FROM exclusion WHERE link_id = ?1", params![link.0])
            .map_err(|source| DeleteExclusionError::Write {
                link: link.clone(),
                source,
            })?;
        if changed == 0 {
            return Err(DeleteExclusionError::Missing(link.clone()));
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadExclusionsError {
    #[error("cannot read the exclusions: {0}")]
    Read(#[source] rusqlite::Error),
    #[error("the exclusion of link `{0}` is invalid")]
    Row(String),
}

impl StateDb {
    /// Every exclusion, by link.
    pub fn load_exclusions(&self) -> Result<Vec<Exclusion>, LoadExclusionsError> {
        let mut statement = self
            .connection
            .prepare("SELECT link_id, path, stage FROM exclusion ORDER BY link_id")
            .map_err(LoadExclusionsError::Read)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(LoadExclusionsError::Read)?;
        rows.map(|row| {
            let (link, path, stage) = row.map_err(LoadExclusionsError::Read)?;
            let stage = match stage.as_str() {
                "removing_local" => ExclusionStage::RemovingLocal,
                "active" => ExclusionStage::Active,
                _ => return Err(LoadExclusionsError::Row(link)),
            };
            match (loaded_link(link.clone()), loaded_path(path)) {
                (Ok(link), Ok(path)) => Ok(Exclusion { link, path, stage }),
                _ => Err(LoadExclusionsError::Row(link)),
            }
        })
        .collect()
    }
}

// =============================================================================================
// Reset (ticket 018)
// =============================================================================================

#[derive(Debug, thiserror::Error)]
pub enum ForgetSyncError {
    #[error("cannot forget the synced state ({table}): {source}")]
    Delete {
        table: &'static str,
        #[source]
        source: rusqlite::Error,
    },
}

impl StateTransaction<'_> {
    /// `pdrive reset`: forgets what was synced, the remote mirror and its cursor, the journal and
    /// the retries; keeps the settings, the audit and the exclusions (the user's choice). The next run is a first sync: a merge of
    /// both sides, which deletes nothing (ARCHITECTURE § 6.4).
    pub fn forget_sync(&self) -> Result<(), ForgetSyncError> {
        // `intent_local` and `intent_remote` follow `intent` (ON DELETE CASCADE).
        for table in [
            "intent",
            "retry",
            "remote_dirty",
            "folder_scan",
            "remote_node",
            "volume_state",
            "synced",
        ] {
            self.transaction
                .execute(&format!("DELETE FROM {table}"), [])
                .map_err(|source| ForgetSyncError::Delete { table, source })?;
        }
        Ok(())
    }
}

/// What [`StateDb::set_aside`] did.
#[derive(Debug)]
pub struct SetAside {
    /// Where the database that could not be opened is now (its `-wal` and `-shm` beside it, under
    /// the same name: SQLite opens them together).
    pub backup: PathBuf,
    /// The settings, if they could still be read from it; then saved in the new database.
    pub settings: Option<Settings>,
}

/// Why the settings could not be saved in the new database.
#[derive(Debug, thiserror::Error)]
pub enum SaveSettingsFailure {
    #[error(transparent)]
    Begin(#[from] BeginError),
    #[error(transparent)]
    Save(#[from] SaveSettingsError),
    #[error(transparent)]
    Commit(#[from] CommitError),
}

#[derive(Debug, thiserror::Error)]
pub enum SetAsideError {
    #[error(transparent)]
    Lock(TakeLockError),
    #[error("there is no state database in {} to set aside", .0.display())]
    Missing(PathBuf),
    #[error("no free name to set {} aside", .0.display())]
    NoFreeName(PathBuf),
    #[error("cannot move {} to {}: {source}", .from.display(), .to.display())]
    Move {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot make the move of the state database durable: {0}")]
    Sync(#[source] std::io::Error),
    #[error(
        "the state database was set aside as {}, but a new one cannot be created: {source}",
        .backup.display()
    )]
    Create {
        backup: PathBuf,
        #[source]
        source: OpenLockedError,
    },
    #[error(
        "the state database was set aside as {}, but its settings cannot be saved in the new \
         one: {reason}",
        .backup.display()
    )]
    SaveSettings {
        backup: PathBuf,
        #[source]
        reason: SaveSettingsFailure,
    },
}

/// The settings of a database that does not open, read without changing a byte of it (read only:
/// SQLite neither replays nor checkpoints its WAL into it). `None` if they cannot be read.
fn salvage_settings(path: &Path) -> Option<Settings> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .ok()?;
    if application_id != APPLICATION_ID {
        return None;
    }
    read_settings(&connection).ok().flatten()
}

/// `state.db` + `-wal` or `-shm`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

impl StateDb {
    /// `pdrive reset` on a database that cannot be opened (another schema version, damaged, not
    /// pdrive's): under the instance lock, it is **moved aside**, never deleted —
    /// `state.db` → `state.db.<stamp>.bak`, `state.db-wal` → `state.db.<stamp>.bak-wal`, same for
    /// `-shm`, never over an existing file — then a new database is created, with the settings of
    /// the old one when they can still be read.
    pub fn set_aside(directory: &Path, stamp: &str) -> Result<(Self, SetAside), SetAsideError> {
        let lock = take_lock(directory).map_err(SetAsideError::Lock)?;
        let path = directory.join(DATABASE_FILE);
        if !path.exists() {
            return Err(SetAsideError::Missing(directory.to_path_buf()));
        }
        let settings = salvage_settings(&path);
        let backup = (1..=99)
            .map(|attempt| {
                let number = if attempt == 1 {
                    String::new()
                } else {
                    format!("-{attempt}")
                };
                directory.join(format!("{DATABASE_FILE}.{stamp}{number}.bak"))
            })
            .find(|candidate| {
                ["", "-wal", "-shm"]
                    .iter()
                    .all(|suffix| !with_suffix(candidate, suffix).exists())
            })
            .ok_or_else(|| SetAsideError::NoFreeName(path.clone()))?;
        // The database last: until it moves, it is where it was, with what of its WAL had not
        // moved yet; a WAL already moved waits beside the backup's name, which SQLite pairs with
        // it.
        for suffix in ["-wal", "-shm", ""] {
            let from = with_suffix(&path, suffix);
            let to = with_suffix(&backup, suffix);
            match rustix::fs::renameat_with(
                rustix::fs::CWD,
                &from,
                rustix::fs::CWD,
                &to,
                rustix::fs::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => {}
                Err(rustix::io::Errno::NOENT) if !suffix.is_empty() => {}
                Err(error) => {
                    return Err(SetAsideError::Move {
                        from,
                        to,
                        source: error.into(),
                    });
                }
            }
        }
        File::open(directory)
            .and_then(|folder| folder.sync_all())
            .map_err(SetAsideError::Sync)?;
        let mut db =
            Self::open_locked(directory, lock).map_err(|source| SetAsideError::Create {
                backup: backup.clone(),
                source,
            })?;
        if let Some(settings) = &settings {
            let saved = db
                .begin()
                .map_err(SaveSettingsFailure::Begin)
                .and_then(|transaction| {
                    transaction.save_settings(settings)?;
                    Ok(transaction.commit()?)
                });
            if let Err(reason) = saved {
                return Err(SetAsideError::SaveSettings { backup, reason });
            }
        }
        Ok((db, SetAside { backup, settings }))
    }
}

// =============================================================================================
// Reader (ticket 018)
// =============================================================================================

/// A read-only connection to the state of a running daemon, for `pdrive filestatus`: the daemon's
/// control thread stays the only writer; in WAL mode a reader sees the last committed
/// transaction and never waits for, nor holds up, the writer.
pub struct StateReader {
    connection: Connection,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenReaderError {
    #[error("cannot open the state database {} to read it: {source}", .path.display())]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("the state database {} is not this pdrive's", .0.display())]
    NotCurrent(PathBuf),
}

#[derive(Debug, thiserror::Error)]
#[error("cannot read the synced state: {0}")]
pub struct IsSyncedError(#[source] rusqlite::Error);

impl StateReader {
    pub fn open(directory: &Path) -> Result<Self, OpenReaderError> {
        let path = directory.join(DATABASE_FILE);
        let open = |source| OpenReaderError::Open {
            path: path.clone(),
            source,
        };
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(open)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(1))
            .map_err(open)?;
        let read_pragma = |pragma: &str| {
            connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get::<_, i64>(0))
        };
        let header = (
            read_pragma("application_id").map_err(open)?,
            read_pragma("user_version").map_err(open)?,
        );
        if header != (APPLICATION_ID, SCHEMA_VERSION) {
            return Err(OpenReaderError::NotCurrent(path));
        }
        Ok(Self { connection })
    }

    /// Whether a synced row is at `path`, its folders included, in one read transaction.
    pub fn is_synced(&self, path: &LocalPath) -> Result<bool, IsSyncedError> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(IsSyncedError)?;
        let mut parent: i64 = 0;
        for name in path.components() {
            let found: Option<i64> = transaction
                .query_row(
                    "SELECT id FROM synced WHERE coalesce(parent_id, 0) = ?1 AND name = ?2",
                    params![parent, name.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(IsSyncedError)?;
            match found {
                Some(id) => parent = id,
                None => return Ok(false),
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_wait_longer_after_each_failure_up_to_an_hour() {
        assert_eq!(retry_delay_seconds(1), 60);
        assert_eq!(retry_delay_seconds(2), 120);
        assert_eq!(retry_delay_seconds(6), 1920);
        assert_eq!(retry_delay_seconds(7), 3600);
        assert_eq!(retry_delay_seconds(u32::MAX), 3600);
    }

    #[test]
    fn retry_subjects_round_trip() {
        let path = LocalPath::new(vec![NodeName::new("a b".to_owned()).unwrap()]).unwrap();
        for subject in [
            RetrySubject::Synced(SyncedId(42)),
            RetrySubject::Local(path),
            RetrySubject::Remote(LinkId("abc==".into())),
        ] {
            assert_eq!(
                loaded_retry_subject(&stored_retry_subject(&subject)),
                Some(subject)
            );
        }
        assert_eq!(loaded_retry_subject("synced:0"), None);
        assert_eq!(loaded_retry_subject("other:1"), None);
    }

    #[test]
    fn the_state_folder_follows_the_xdg_specification() {
        assert_eq!(
            state_directory(Some(OsStr::new("/x/state")), Some(OsStr::new("/home/l"))),
            Ok(PathBuf::from("/x/state/pdrive"))
        );
        assert_eq!(
            state_directory(Some(OsStr::new("relative")), Some(OsStr::new("/home/l"))),
            Ok(PathBuf::from("/home/l/.local/state/pdrive"))
        );
        assert_eq!(
            state_directory(None, Some(OsStr::new("/home/l"))),
            Ok(PathBuf::from("/home/l/.local/state/pdrive"))
        );
        assert_eq!(
            state_directory(None, Some(OsStr::new(""))),
            Err(NoStateDirectory)
        );
        assert_eq!(state_directory(None, None), Err(NoStateDirectory));
    }

    #[test]
    fn device_and_inode_numbers_above_two_to_the_63_survive_storage() {
        for value in [0, 1, u64::from(u32::MAX), 1 << 63, u64::MAX] {
            assert_eq!(loaded_u64(stored_u64(value)), value);
        }
    }

    #[test]
    fn stored_paths_round_trip_and_damaged_ones_are_refused() {
        let path = LocalPath::new(vec![
            NodeName::new("a b".to_owned()).unwrap(),
            NodeName::new("é.txt".to_owned()).unwrap(),
        ])
        .unwrap();
        assert_eq!(loaded_path(stored_path(&path)), Ok(path));
        for damaged in ["", "a//b", "/a", "a/", "a/../b", "a/./b"] {
            assert!(loaded_path(damaged.to_owned()).is_err(), "{damaged:?}");
        }
    }
}
