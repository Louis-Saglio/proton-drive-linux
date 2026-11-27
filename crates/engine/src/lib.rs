//! Sync engine: the pure domain of `pdrive`.
//!
//! This crate decides *what* has to happen to make the local folder and the remote
//! folder converge; it never performs I/O itself. Everything that touches the disk, the
//! network or the clock sits behind the ports declared here and is implemented in other
//! crates, so the whole reconciliation logic can be exercised by property tests against
//! in-memory fakes.
//!
//! See `ARCHITECTURE.md` at the repository root.
