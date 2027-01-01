//! Headless service host.
//!
//! The service runs the engine (`Core`) in its own process and exposes the
//! command API over a local Windows named pipe, so several per-user client
//! processes can share one engine, database and media server instead of each
//! opening the database itself. See `docs/multi-user-architecture.md`.
//!
//! The host, the pipe transport and the full command surface are wired end to
//! end: every command the window registers is either dispatched to the engine
//! or marked client-side (see `dispatch::CLIENT_SIDE`). The remote client and
//! Windows-service installation come later.

pub mod control;
mod dispatch;
mod host;

#[cfg(test)]
mod tests;

pub use host::{run, run_blocking};
