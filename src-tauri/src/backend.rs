//! The engine a Tauri command runs against.
//!
//! Phase 1 of the multi-user split (see `docs/multi-user-architecture.md`): the
//! command layer in [`crate::commands`] holds the engine as `Backend` rather
//! than a bare `Arc<Core>`, so there is a single managed type to change when a
//! remote backend arrives. Today there is one variant, `Embedded`, the engine
//! running in this process; behaviour is unchanged.
//!
//! A later phase adds a `Remote` variant that forwards each command to the
//! Sentravue background service. That variant has no local `Core`, so the
//! `Deref` below (and the direct `&core` access in each command) gives way to
//! per-command dispatch at that point. This phase only puts the seam in place;
//! it does not implement the forwarding.

use std::ops::Deref;
use std::sync::Arc;

use crate::app::Core;

/// What a Tauri command runs against.
pub enum Backend {
    /// The engine running in this process. Current behaviour.
    Embedded(Arc<Core>),
}

impl Backend {
    /// Wraps the in-process engine.
    pub fn embedded(core: Arc<Core>) -> Backend {
        Backend::Embedded(core)
    }

    /// The in-process engine.
    ///
    /// Temporary while only `Embedded` exists: once a `Remote` backend is
    /// added, commands dispatch through a method here rather than reaching the
    /// `Core` directly, and this accessor (with the `Deref` below) is removed.
    pub fn core(&self) -> &Arc<Core> {
        match self {
            Backend::Embedded(core) => core,
        }
    }
}

/// Lets a command keep writing `&core` (deref-coercing to `&Core`) unchanged,
/// so introducing the seam touches no command body.
impl Deref for Backend {
    type Target = Arc<Core>;

    fn deref(&self) -> &Arc<Core> {
        self.core()
    }
}
