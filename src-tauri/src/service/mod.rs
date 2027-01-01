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

pub use dispatch::CLIENT_SIDE;
pub use host::{run, run_blocking};

use std::sync::atomic::{AtomicBool, Ordering};

/// Set once, in the service-host process, before the engine is served.
static IS_SERVICE_HOST: AtomicBool = AtomicBool::new(false);

/// Marks this process as the headless service host. Called once at service
/// start, before any command is dispatched.
pub fn mark_service_host() {
    IS_SERVICE_HOST.store(true, Ordering::Relaxed);
}

/// True in the service-host process. A command side-effect that acts on the
/// *caller's* own Windows account — the per-user "start with Windows" Run key,
/// automatic sign-in — must not run in the service (which is a different
/// account); the thin client applies it instead. The in-process (embedded) app
/// and every test leave this `false`, so their behaviour is unchanged.
pub fn is_service_host() -> bool {
    IS_SERVICE_HOST.load(Ordering::Relaxed)
}
