//! Headless service host.
//!
//! The service runs the engine (`Core`) in its own process and exposes the
//! command API over a local Windows named pipe, so several per-user client
//! processes can share one engine, database and media server instead of each
//! opening the database itself. See `docs/multi-user-architecture.md`.
//!
//! Phase 2a wires the host, the pipe transport and a first slice of commands
//! end to end (enough to sign in and read state); the remaining command
//! methods, the remote client, and Windows-service installation come later.

pub mod control;
mod dispatch;
mod host;

#[cfg(test)]
mod tests;

pub use host::{run, run_blocking};
