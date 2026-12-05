//! Sync engine: the pure domain of `pdrive`.
//!
//! This crate decides *what* has to happen to make the local folder and the remote folder
//! converge; it never performs I/O itself (no disk, no network, no clock: the caller passes the
//! time of conflict copies). Its inputs are the three states (`DEVELOPER_GUIDE` § Three states) —
//! [`SyncedTree`], [`LocalObservation`], [`RemoteObservation`] — and its output a [`Plan`] of
//! actions, each carrying the state it expects to find, which other crates execute.
//!
//! - [`model`]: names, identities, the three states, validated on construction;
//! - [`delta`]: pairing of the three states and per-side deltas;
//! - [`reconcile`]: the plan;
//! - [`conflict_name`]: names of conflict copies;
//! - [`guards`]: root checks and held deletions;
//! - [`exclusion`]: selective sync, the folders kept out of the disk;
//! - [`remote_decision`]: the remote mirror and what the remote events make of it;
//! - [`status`]: what `pdrive status` and `pdrive filestatus` say.
//!
//! See `docs/DEVELOPER_GUIDE.md` (§ Sync model and safety rules).

pub mod conflict_name;
pub mod delta;
pub mod exclusion;
pub mod guards;
pub mod model;
pub mod reconcile;
pub mod remote_decision;
pub mod status;

pub use conflict_name::{ConflictLabel, ConflictTime, DeviceName, conflict_copy_name};
pub use delta::{DeletionProof, Delta, Pairing, UnknownCause, pair};
pub use exclusion::Exclusions;
pub use model::*;
pub use reconcile::{
    Action, ActionId, Completion, HashRequest, LocalExpectation, Plan, PlannedAction, RecordKind,
    RemoteFolderRef, RemotePlace, RowPlace, RowRef, Subject, SyncedParentRef, SyncedRecord,
    UnsyncableReason, reconcile,
};
