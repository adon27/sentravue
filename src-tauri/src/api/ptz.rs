//! PTZ control through the ONVIF PTZ service.
//!
//! Only functions the device reports as supported are offered: a channel
//! is PTZ-capable when the device exposes a PTZ service and the channel's
//! media profile carries a PTZ configuration.

use serde::Serialize;
use serde_json::json;

use super::{audit_ok, permit_channel, session};
use crate::app::Core;
use crate::devices::onvif::Preset;
use crate::devices::repo;
use crate::error::{AppError, AppResult};
use crate::security::permissions as p;
use crate::security::session::Session;

struct Target {
    device_id: i64,
    profile_token: String,
}

async fn target(core: &Core, s: &Session, channel_id: i64) -> AppResult<Target> {
    permit_channel(core, s, p::PTZ_CONTROL, channel_id).await?;
    let ch = repo::get_channel(&core.db, channel_id).await?;
    if !ch.ptz_capable || ch.onvif_main_token.is_empty() {
        return Err(AppError::Unsupported("this camera does not report PTZ support".into()));
    }
    Ok(Target { device_id: ch.device_id, profile_token: ch.onvif_main_token })
}

#[derive(Debug, Serialize)]
pub struct PtzCapabilities {
    pub pan_tilt: bool,
    pub zoom: bool,
    pub presets: bool,
    /// Focus control is not part of the implemented ONVIF PTZ operations.
    pub focus: bool,
}

pub async fn capabilities(core: &Core, token: &str, channel_id: i64) -> AppResult<PtzCapabilities> {
    let s = session(core, token)?;
    match target(core, &s, channel_id).await {
        Ok(_) => Ok(PtzCapabilities { pan_tilt: true, zoom: true, presets: true, focus: false }),
        Err(AppError::Unsupported(_)) => {
            Ok(PtzCapabilities { pan_tilt: false, zoom: false, presets: false, focus: false })
        }
        Err(e) => Err(e),
    }
}

/// Starts a continuous movement. Each component is a velocity in
/// -1.0..=1.0; the caller must send `stop` when the control is released.
pub async fn move_continuous(
    core: &Core,
    token: &str,
    channel_id: i64,
    pan: f32,
    tilt: f32,
    zoom: f32,
) -> AppResult<()> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    core.onvif(t.device_id).await?.ptz_move(&t.profile_token, pan, tilt, zoom).await
}

pub async fn stop(core: &Core, token: &str, channel_id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    core.onvif(t.device_id).await?.ptz_stop(&t.profile_token).await
}

pub async fn presets(core: &Core, token: &str, channel_id: i64) -> AppResult<Vec<Preset>> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    core.onvif(t.device_id).await?.ptz_presets(&t.profile_token).await
}

pub async fn goto_preset(core: &Core, token: &str, channel_id: i64, preset_token: &str) -> AppResult<()> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    core.onvif(t.device_id).await?.ptz_goto_preset(&t.profile_token, preset_token).await
}

pub async fn set_preset(core: &Core, token: &str, channel_id: i64, name: &str) -> AppResult<String> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::invalid("preset name must be 1-64 characters"));
    }
    let preset = core.onvif(t.device_id).await?.ptz_set_preset(&t.profile_token, name).await?;
    audit_ok(core, &s, "ptz.preset_set", format!("channel:{channel_id}"), json!({ "name": name })).await;
    Ok(preset)
}

pub async fn remove_preset(core: &Core, token: &str, channel_id: i64, preset_token: &str) -> AppResult<()> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    core.onvif(t.device_id).await?.ptz_remove_preset(&t.profile_token, preset_token).await?;
    audit_ok(core, &s, "ptz.preset_removed", format!("channel:{channel_id}"), json!({ "preset": preset_token })).await;
    Ok(())
}
