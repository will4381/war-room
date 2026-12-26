//! Direct, post-quantum-encrypted War Room connections for the CLI and the desktop app.
//! See `docs/client.md`.

mod agent;
mod client;
mod config;
mod error;
pub mod files;
mod location;
pub use location::{Destination, Location};
pub mod release;
pub mod runtime;
mod session;
#[cfg(test)]
mod tests;
mod transport;

pub use agent::{AgentPrompt, agent_label};
pub use client::{Ack, Client, ConnectOptions, Mode, Start, Status, Update, Updates};
pub use config::{Config, ConfigStore, DEFAULT_ENDPOINT, Preferences, Profile};
pub use error::Error;
pub use transport::{CONNECT_TIMEOUT, DoctorReport, Endpoint, TlsReport, doctor};

/// A new unique ID, for profiles and operations. Sorts by creation time.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}
