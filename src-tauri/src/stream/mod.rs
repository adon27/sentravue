//! Independent video engine.
//!
//! Owns camera connections, reconnection, fan-out, backpressure, viewer
//! limits and stream health. It has no dependency on the UI, the database
//! or any manufacturer integration: stream locations are supplied through a
//! resolver callback.

pub mod dvrip;
pub mod hub;
pub mod manager;
pub mod rtsp;
pub mod server;
pub mod session;
pub mod types;
