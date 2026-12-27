//! War Room keys. See `docs/identity.md`.
//!
//! The crate root verifies signatures and runs anywhere, including the Worker. [`store`] and
//! [`recovery`] create, keep and back up private keys, and exist only in native builds.

#[cfg(not(target_family = "wasm"))]
mod key;
#[cfg(not(target_family = "wasm"))]
pub mod recovery;
#[cfg(not(target_family = "wasm"))]
pub mod store;
mod verify;

pub use verify::{
    IdentityError, check_identity, decode_agent_pass, decode_identity, decode_invitation,
    encode_agent_pass, encode_identity, encode_invitation, new_challenge, verify_agent_pass,
    verify_invitation, verify_proof,
};
#[cfg(not(target_family = "wasm"))]
pub use {
    key::{InvitationLink, PrivateIdentity},
    recovery::RecoveryError,
    store::{IdentityStore, ProfileName, Rotation, StoreError},
};
