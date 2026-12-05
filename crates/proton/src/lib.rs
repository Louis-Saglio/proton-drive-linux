//! Remote adapter: the only crate allowed to talk to Proton.
//!
//! It implements the engine's remote port on top of the Proton Drive protocol and owns
//! everything protocol-specific (sign-in, session, keys, nodes, transfers, events), so a
//! change in Proton's API or cryptographic model stays confined here.
//!
//! See `docs/DEVELOPER_GUIDE.md` § Talking to Proton.

pub mod account;
pub mod api;
pub mod crypto;
pub mod drive;
pub mod events;
pub mod ids;
pub mod sandbox;
pub mod session;
mod time;
