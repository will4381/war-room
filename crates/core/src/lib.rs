//! War Room domain: records, commands, authorization, transitions and derived
//! views. Pure and deterministic: no I/O, clock, randomness or cryptography.
//! See `docs/contract.md`.

mod extension;
pub mod intel;
pub mod ops;
mod rules;
mod state;
pub mod strategy;
mod types;
mod views;

pub use rules::{Access, Decision, Op, authorize, create_workspace, decide, join_workspace};
pub use state::{Applied, ExportPage, SnapshotPage, State, Store, WorkspaceExport};
pub use types::*;
pub use views::{
    InboxItem, InboxKind, SearchHit, SearchKind, StatusSummary, TaskDetail, TaskFilter, inbox,
    inbox_item, list_tasks, search, snippet_around, status, task_detail, text_matches,
};
