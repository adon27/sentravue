//! Device inventory and manufacturer integrations.
//!
//! Integrations live in their own sub-modules and are reached through the
//! functions in `driver`; the stream engine never depends on them.

pub mod drivers;
pub mod model;
pub mod onvif;
pub mod repo;
pub mod templates;
pub mod vendor_discovery;
pub mod vendor_import;
