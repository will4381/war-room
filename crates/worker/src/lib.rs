//! War Room backend: one Durable Object with its own SQLite database per workspace. See `docs/worker.md`.
//!
//! - [`server`]: connections, authentication and live updates.
//! - [`db`] and [`query`]: the workspace in SQLite, and what clients ask of it.
//! - [`release`]: which static files hold a desktop release.
//! - [`host`]: the few things the runtime provides, so that all of the above runs in native tests.
//! - `runtime` (wasm only): the Worker, the Durable Object and their JavaScript bindings.

pub mod db;
pub mod host;
pub mod query;
pub mod release;
pub mod server;
pub mod webhook;

#[cfg(target_family = "wasm")]
mod runtime;
#[cfg(test)]
mod tests;

use war_core::is_valid_id;

/// How the Worker answers a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Route<'a> {
    Health,
    /// Upgrade to a WebSocket in the Durable Object of this workspace.
    Workspace(&'a str),
    Refuse(u16, &'static str),
}

/// Decides before anything reaches a Durable Object.
pub fn route<'a>(
    method: &str,
    path: &'a str,
    header: impl Fn(&str) -> Option<String>,
) -> Route<'a> {
    if path == "/health" {
        return match method {
            "GET" | "HEAD" => Route::Health,
            _ => Route::Refuse(405, "use GET"),
        };
    }
    let id = path.strip_prefix("/v1/workspaces/");
    let Some(id) = id.filter(|id| is_valid_id(id)) else {
        return Route::Refuse(404, "not found");
    };
    if method != "GET" {
        return Route::Refuse(405, "use GET");
    }
    let websocket = header("upgrade").is_some_and(|h| h.eq_ignore_ascii_case("websocket"));
    let version = header("sec-websocket-version").is_none_or(|v| v == "13");
    if !websocket || !version {
        return Route::Refuse(426, "use a WebSocket");
    }
    // Browsers always send it and War Room has no web client, so no web page can connect.
    if header("origin").is_some() {
        return Route::Refuse(403, "browsers cannot connect");
    }
    Route::Workspace(id)
}
