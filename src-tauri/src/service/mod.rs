//! Headless service host.
//!
//! The service runs the engine (`Core`) in its own process and exposes the
//! command API over a local Windows named pipe, so several per-user client
//! processes can share one engine, database and media server instead of each
//! opening the database itself. See `docs/multi-user-architecture.md`.
//!
//! The host, the pipe transport and the full command surface are wired end to
//! end: every command the window registers is either dispatched to the engine
//! or marked client-side (see `dispatch::CLIENT_SIDE`). The wire protocol lives
//! in [`wire`]; [`control`] is the server and [`client::RemoteClient`] is the
//! thin client's end of the pipe, which also relays the filtered push stream.
//! Wiring `RemoteClient` into the client's Tauri shell, and the Windows-service
//! installation, come later (Phase 3b and Phase 4).

pub mod client;
pub mod control;
mod dispatch;
mod host;
pub mod wire;

#[cfg(test)]
mod tests;

pub use host::{run, run_blocking};
