//! In-memory fake of the Proton API, for tests only.
//!
//! No test in this repository may reach a real Proton server: the remote adapter is
//! exercised over real HTTP against this fake, which keeps accounts, keys, nodes, blocks
//! and events in memory and never decrypts anything, exactly like the real service.
//!
//! This crate is never linked into the `pdrive` binary.
//!
//! See `ARCHITECTURE.md` at the repository root.
