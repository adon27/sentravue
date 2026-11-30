//! PTZ control, through the ONVIF PTZ service or, for recorder channels
//! without an ONVIF profile, through the Dahua CGI (`ptz.cgi`).
//!
//! Only functions the device reports as supported are offered: a channel
//! is PTZ-capable when detection (or an administrator) marked it so. Its
//! commands go over ONVIF when it has an ONVIF media profile, otherwise
//! through the Dahua driver ([`route`]).
//!
//! Safety stop: a Dahua move runs until a stop is sent. So that a lost
//! stop (a dropped event, a closed window, a network blip) can never leave
//! a camera turning, every Dahua move (re)arms a per-channel timer that
//! sends the stop itself [`SAFETY_STOP_AFTER`] after the last move. The
//! page re-sends a held move every second. The ONVIF path is unchanged.
//!
//! Refused passwords: recorders lock the account after a few failed logins.
//! Once a recorder refuses a Dahua PTZ command (or is marked `auth_failed`),
//! no PTZ command, stop or safety stop signs in to it again until the device
//! is edited (or 10 minutes pass), as for recorder playback searches.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;

use super::{audit_ok, permit_channel, session};
use crate::app::Core;
use crate::devices::drivers::{self, dahua};
use crate::devices::model::Channel;
use crate::devices::onvif::Preset;
use crate::devices::repo::{self, DeviceCredentials};
use crate::error::{AppError, AppResult};
use crate::security::permissions as p;
use crate::security::session::Session;

/// A Dahua move with no new move or stop for this long is stopped by the
/// engine itself.
pub const SAFETY_STOP_AFTER: Duration = Duration::from_secs(3);

const NOT_PTZ: &str = "this camera does not report PTZ support";

/// Where PTZ commands for a channel go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    Onvif,
    Dahua,
}

/// The one rule for whether, and how, a channel on a device using `driver`
/// takes PTZ commands. Live View's camera tree uses it too, so a camera is
/// offered for PTZ exactly when its commands can reach it.
pub(crate) fn route(ch: &Channel, driver: &str) -> AppResult<Route> {
    if !ch.ptz_capable {
        return Err(AppError::Unsupported(NOT_PTZ.into()));
    }
    if !ch.onvif_main_token.is_empty() {
        return Ok(Route::Onvif);
    }
    match driver {
        "dahua" => Ok(Route::Dahua),
        "hikvision" => Err(drivers::ptz_unavailable(driver)),
        _ => Err(AppError::Unsupported(NOT_PTZ.into())),
    }
}

enum Target {
    Onvif { device_id: i64, profile_token: String },
    Dahua(Dahua),
}

/// A channel reached through the Dahua CGI.
struct Dahua {
    creds: DeviceCredentials,
    /// The channel number in the recorder's addressing (1-based).
    number: i64,
    recorder: Recorder,
}

/// A recorder as the refusal memo knows it: `"id@host:port"` and the
/// device's `updated_at` (editing the device, say to correct the password,
/// lifts a refusal), as for recorder playback searches.
#[derive(Clone)]
struct Recorder {
    key: String,
    updated_at: String,
}

/// How long PTZ commands to a recorder that refused the password are not
/// sent (unless the device is edited first), as for playback searches.
const PTZ_REFUSED_FOR: Duration = Duration::from_secs(10 * 60);

/// When each recorder last refused a PTZ login, and its `updated_at` then.
type Refusals = Arc<Mutex<HashMap<String, (Instant, String)>>>;

fn is_refused(refusals: &Refusals, r: &Recorder) -> bool {
    refusals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&r.key)
        .is_some_and(|(t, at)| *at == r.updated_at && t.elapsed() < PTZ_REFUSED_FOR)
}

/// Passes `res` through, noting a refused login so that no further PTZ
/// command (a held button's renewals, its stop, the safety stop) signs in
/// to that recorder again: one failed login, not one a second.
fn noting_refusal<T>(refusals: &Refusals, r: &Recorder, res: AppResult<T>) -> AppResult<T> {
    if matches!(res, Err(AppError::DeviceAuth)) {
        refusals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(r.key.clone(), (Instant::now(), r.updated_at.clone()));
    }
    res
}

/// The channel's PTZ route. On the Dahua route a recorder that refused the
/// password (marked `auth_failed`, or a refusal noted here) is refused
/// without sending anything, unless `guard` is off (for what asks the
/// camera nothing).
async fn resolve(core: &Core, s: &Session, channel_id: i64, guard: bool) -> AppResult<Target> {
    permit_channel(core, s, p::PTZ_CONTROL, channel_id).await?;
    let ch = repo::get_channel(&core.db, channel_id).await?;
    let device = repo::get_device(&core.db, ch.device_id).await?;
    match route(&ch, &device.driver)? {
        Route::Onvif => Ok(Target::Onvif { device_id: ch.device_id, profile_token: ch.onvif_main_token }),
        Route::Dahua => {
            let creds = repo::credentials(&core.db, ch.device_id).await?;
            let recorder = Recorder {
                key: format!("{}@{}:{}", device.id, creds.host, creds.http_port),
                updated_at: device.updated_at,
            };
            if guard && (device.status == "auth_failed" || is_refused(&core.ptz_stops.refused, &recorder)) {
                return Err(AppError::DeviceAuth);
            }
            Ok(Target::Dahua(Dahua { creds, number: ch.channel_number, recorder }))
        }
    }
}

async fn target(core: &Core, s: &Session, channel_id: i64) -> AppResult<Target> {
    resolve(core, s, channel_id, true).await
}

/// Pending safety stops, by channel id: the Dahua code each channel was
/// last started with and the timer that will stop it.
/// Also the recorders that refused a PTZ login.
#[derive(Default)]
pub struct SafetyStops {
    armed: Arc<Mutex<HashMap<i64, Armed>>>,
    generation: AtomicU64,
    refused: Refusals,
}

/// A channel that was started with `code` and not yet known to be stopped:
/// either its safety stop is pending, or that stop could not be sent and
/// the code is kept for the next stop.
struct Armed {
    code: &'static str,
    generation: u64,
    creds: DeviceCredentials,
    number: i64,
    recorder: Recorder,
    /// The safety-stop timer; `None` when the code is only remembered (the
    /// recorder refused the login, and trying again would only add failed
    /// logins).
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Armed {
    fn abort(&self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Pause before the safety stop's one retry.
const SAFETY_RETRY_AFTER: Duration = Duration::from_secs(1);

/// Time allowed at shutdown for the stops of every moving channel.
const SHUTDOWN_STOP_BUDGET: Duration = Duration::from_secs(2);

/// Every code `dahua::ptz_code` can start, for a stop when the moving code
/// is not known.
const ALL_MOVE_CODES: [&str; 10] =
    ["Up", "Down", "Left", "Right", "LeftUp", "RightUp", "LeftDown", "RightDown", "ZoomTele", "ZoomWide"];

impl SafetyStops {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, Armed>> {
        self.armed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The code the channel is moving with, while it is not known stopped.
    fn moving(&self, channel_id: i64) -> Option<&'static str> {
        self.lock().get(&channel_id).map(|a| a.code)
    }

    /// (Re)arms the channel's safety stop for `code`, replacing any pending
    /// one. Armed before the start is sent, so that even a start that timed
    /// out on our side but reached the camera is stopped, and again when the
    /// start is answered. The stop is retried once (not after a refused
    /// login); if it still fails the code stays remembered, so the
    /// operator's next Stop sends it. Nothing is sent to a recorder that has
    /// refused the password: the code is only kept.
    fn arm(&self, channel_id: i64, creds: DeviceCredentials, number: i64, code: &'static str, recorder: Recorder) {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        let armed = self.armed.clone();
        let refusals = self.refused.clone();
        let mut map = self.lock();
        let task_creds = creds.clone();
        let task_recorder = recorder.clone();
        let task = tokio::spawn(async move {
            // Keeps the code for the next Stop, without the timer.
            let keep_only = || {
                let mut map = armed.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(a) = map.get_mut(&channel_id).filter(|a| a.generation == generation) {
                    a.task = None;
                }
            };
            let send = || async {
                if is_refused(&refusals, &task_recorder) {
                    return Err(AppError::DeviceAuth);
                }
                noting_refusal(&refusals, &task_recorder, drivers::ptz_stop(&task_creds, number, code).await)
            };
            tokio::time::sleep(SAFETY_STOP_AFTER).await;
            let mut sent = send().await;
            if let Some(e) = sent.as_ref().err().filter(|e| !matches!(e, AppError::DeviceAuth)) {
                tracing::warn!(channel_id, code, error = %e, "PTZ safety stop failed; trying once more");
                tokio::time::sleep(SAFETY_RETRY_AFTER).await;
                sent = send().await;
            }
            match sent {
                Ok(()) => {
                    tracing::info!(channel_id, code, "PTZ safety stop sent: no move or stop for 3 s");
                    let mut map = armed.lock().unwrap_or_else(|e| e.into_inner());
                    if map.get(&channel_id).is_some_and(|a| a.generation == generation) {
                        map.remove(&channel_id);
                    }
                }
                Err(AppError::DeviceAuth) => {
                    tracing::error!(
                        channel_id,
                        code,
                        "PTZ safety stop not sent: the recorder refused the password; correct it in Devices"
                    );
                    keep_only();
                }
                Err(e) => tracing::error!(
                    channel_id,
                    code,
                    error = %e,
                    "PTZ safety stop could not be sent; the next Stop will send it"
                ),
            }
        });
        if let Some(old) = map.insert(channel_id, Armed { code, generation, creds, number, recorder, task: Some(task) })
        {
            old.abort();
        }
    }

    /// Remembers `code` for the channel's next stop without a timer.
    fn remember(&self, channel_id: i64, creds: DeviceCredentials, number: i64, code: &'static str, recorder: Recorder) {
        let generation = self.generation.fetch_add(1, Ordering::Relaxed);
        let entry = Armed { code, generation, creds, number, recorder, task: None };
        if let Some(old) = self.lock().insert(channel_id, entry) {
            old.abort();
        }
    }

    /// After a stop for `code` failed with `e`: arms the safety stop again
    /// so it is retried, unless the recorder refused the login, when the
    /// code is only remembered for the operator's next Stop.
    fn after_failed_stop(&self, channel_id: i64, t: &Dahua, code: &'static str, e: &AppError) {
        if matches!(e, AppError::DeviceAuth) {
            self.remember(channel_id, t.creds.clone(), t.number, code, t.recorder.clone());
        } else {
            self.arm(channel_id, t.creds.clone(), t.number, code, t.recorder.clone());
        }
    }

    /// Forgets the channel's move and cancels its pending safety stop;
    /// returns the code it was for.
    fn disarm(&self, channel_id: i64) -> Option<&'static str> {
        self.lock().remove(&channel_id).map(|a| {
            a.abort();
            a.code
        })
    }

    /// At shutdown: stops every channel still moving (or not known stopped)
    /// now, instead of leaving it to timers that die with the process. All
    /// stops go out together, within [`SHUTDOWN_STOP_BUDGET`]. Channels with
    /// no timer (kept after a refused login) and recorders that refused the
    /// password are skipped: a stop there would only be another failed login.
    pub async fn flush(&self) {
        let pending: Vec<(i64, Armed)> = self
            .lock()
            .drain()
            .filter(|(channel_id, a)| {
                let skip = a.task.is_none() || is_refused(&self.refused, &a.recorder);
                if skip {
                    a.abort();
                    tracing::warn!(
                        channel_id,
                        code = a.code,
                        "PTZ stop at shutdown skipped: the recorder refused the password"
                    );
                }
                !skip
            })
            .collect();
        if pending.is_empty() {
            return;
        }
        let stops = pending.into_iter().map(|(channel_id, a)| async move {
            a.abort();
            match drivers::ptz_stop(&a.creds, a.number, a.code).await {
                Ok(()) => tracing::info!(channel_id, code = a.code, "PTZ stopped at shutdown"),
                Err(e) => tracing::warn!(channel_id, code = a.code, error = %e, "PTZ stop at shutdown failed"),
            }
        });
        if tokio::time::timeout(SHUTDOWN_STOP_BUDGET, futures_util::future::join_all(stops)).await.is_err() {
            tracing::warn!("PTZ stops at shutdown did not all finish in time");
        }
    }

    #[cfg(test)]
    pub(crate) fn is_armed(&self, channel_id: i64) -> bool {
        self.lock().contains_key(&channel_id)
    }
}

/// Passes a Dahua command's result through, noting a refused login (see
/// [`noting_refusal`]).
fn noted<T>(core: &Core, d: &Dahua, r: AppResult<T>) -> AppResult<T> {
    noting_refusal(&core.ptz_stops.refused, &d.recorder, r)
}

/// Stops a Dahua channel's movement. With the moving code known, its stop
/// is sent (on failure the safety stop is armed again so it is tried once
/// more, or after a refused login the code is only kept). With no code
/// known (after a restart, say) a stop goes out for every code a move can
/// use, one after another. A code the recorder answers with an error does
/// not end the sweep (the first such error is returned at the end), but a
/// refused login or an unreachable recorder ends it at once: one failed
/// login per Stop, never ten (site rule after the 17 Nov lock-out).
async fn dahua_stop(core: &Core, channel_id: i64, d: &Dahua) -> AppResult<()> {
    let Some(code) = core.ptz_stops.disarm(channel_id) else {
        let mut first_error = None;
        for code in ALL_MOVE_CODES {
            match drivers::ptz_stop(&d.creds, d.number, code).await {
                Ok(()) => {}
                // Answered (an error status, or "not offered"): try the rest.
                Err(e) if drivers::answered_with_status(&e) || matches!(e, AppError::Unsupported(_)) => {
                    first_error.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        return first_error.map_or(Ok(()), Err);
    };
    let r = drivers::ptz_stop(&d.creds, d.number, code).await;
    if let Err(e) = &r {
        core.ptz_stops.after_failed_stop(channel_id, d, code, e);
    }
    r
}

/// Runs a command that replaces any continuous move (go to a preset, go to
/// a position): a running move is stopped first (its pending safety stop
/// would otherwise cut the new travel short). If that stop fails, the
/// command is not sent and the safety stop is armed again (or, after a
/// refused login, the code is only kept).
async fn dahua_replacing_move(
    core: &Core,
    channel_id: i64,
    d: &Dahua,
    command: impl std::future::Future<Output = AppResult<()>>,
) -> AppResult<()> {
    if let Some(code) = core.ptz_stops.disarm(channel_id) {
        if let Err(e) = drivers::ptz_stop(&d.creds, d.number, code).await {
            core.ptz_stops.after_failed_stop(channel_id, d, code, &e);
            return Err(e);
        }
    }
    command.await
}

/// A Dahua preset token: its number, 1-255.
fn preset_number(preset_token: &str) -> AppResult<u16> {
    preset_token
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|n| (1..=255).contains(n))
        .ok_or_else(|| AppError::invalid("preset must be a number from 1 to 255"))
}

#[derive(Debug, Serialize)]
pub struct PtzCapabilities {
    pub pan_tilt: bool,
    pub zoom: bool,
    pub presets: bool,
    /// Focus control is not part of the implemented PTZ operations.
    pub focus: bool,
}

/// Asks the camera nothing, so it answers even for a recorder that refused
/// the password (the controls then say so when used).
pub async fn capabilities(core: &Core, token: &str, channel_id: i64) -> AppResult<PtzCapabilities> {
    let s = session(core, token)?;
    match resolve(core, &s, channel_id, false).await {
        Ok(_) => Ok(PtzCapabilities { pan_tilt: true, zoom: true, presets: true, focus: false }),
        Err(AppError::Unsupported(_)) => {
            Ok(PtzCapabilities { pan_tilt: false, zoom: false, presets: false, focus: false })
        }
        Err(e) => Err(e),
    }
}

/// Starts a continuous movement. Each component is a velocity in
/// -1.0..=1.0; the caller must send `stop` when the control is released
/// (and, on a Dahua channel, re-send a held move within
/// [`SAFETY_STOP_AFTER`]).
pub async fn move_continuous(
    core: &Core,
    token: &str,
    channel_id: i64,
    pan: f32,
    tilt: f32,
    zoom: f32,
) -> AppResult<()> {
    let s = session(core, token)?;
    match target(core, &s, channel_id).await? {
        Target::Onvif { device_id, profile_token } => {
            core.onvif(device_id).await?.ptz_move(&profile_token, pan, tilt, zoom).await
        }
        Target::Dahua(d) => {
            let r = dahua_move(core, channel_id, &d, pan, tilt, zoom).await;
            noted(core, &d, r)
        }
    }
}

async fn dahua_move(core: &Core, channel_id: i64, d: &Dahua, pan: f32, tilt: f32, zoom: f32) -> AppResult<()> {
    let c = |v: f32| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
    let Some((code, speed)) = dahua::ptz_code(c(pan), c(tilt), c(zoom)) else {
        return dahua_stop(core, channel_id, d).await;
    };
    let stops = &core.ptz_stops;
    // Dahua takes a new start while moving; a different code stops the old
    // one first. If that fails its safety stop stays armed (after a refused
    // login the code is only kept).
    if let Some(old) = stops.moving(channel_id).filter(|old| *old != code) {
        if let Err(e) = drivers::ptz_stop(&d.creds, d.number, old).await {
            if matches!(e, AppError::DeviceAuth) {
                stops.remember(channel_id, d.creds.clone(), d.number, old, d.recorder.clone());
            }
            return Err(e);
        }
    }
    stops.arm(channel_id, d.creds.clone(), d.number, code, d.recorder.clone());
    let r = drivers::ptz_start(&d.creds, d.number, code, speed).await;
    match &r {
        // Armed again from the reply: a start slower than the safety stop
        // would otherwise land after that stop and leave the camera moving.
        Ok(()) => stops.arm(channel_id, d.creds.clone(), d.number, code, d.recorder.clone()),
        // Refused: a timed stop would only be one more failed login.
        Err(AppError::DeviceAuth) => stops.remember(channel_id, d.creds.clone(), d.number, code, d.recorder.clone()),
        Err(_) => {}
    }
    r
}

pub async fn stop(core: &Core, token: &str, channel_id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    match target(core, &s, channel_id).await? {
        Target::Onvif { device_id, profile_token } => core.onvif(device_id).await?.ptz_stop(&profile_token).await,
        Target::Dahua(d) => {
            let r = dahua_stop(core, channel_id, &d).await;
            noted(core, &d, r)
        }
    }
}

pub async fn presets(core: &Core, token: &str, channel_id: i64) -> AppResult<Vec<Preset>> {
    let s = session(core, token)?;
    match target(core, &s, channel_id).await? {
        Target::Onvif { device_id, profile_token } => core.onvif(device_id).await?.ptz_presets(&profile_token).await,
        Target::Dahua(d) => {
            let list = noted(core, &d, drivers::ptz_presets(&d.creds, d.number).await)?;
            Ok(list.into_iter().map(|(n, name)| dahua_preset(n, name)).collect())
        }
    }
}

/// A Dahua preset as listed. Presets saved by Sentravue have no name (ptz.cgi
/// takes none), so an unnamed one is shown by its number.
fn dahua_preset(n: u16, name: String) -> Preset {
    let name = if name.trim().is_empty() { format!("Preset {n}") } else { name };
    Preset { token: n.to_string(), name }
}

pub async fn goto_preset(core: &Core, token: &str, channel_id: i64, preset_token: &str) -> AppResult<()> {
    let s = session(core, token)?;
    match target(core, &s, channel_id).await? {
        Target::Onvif { device_id, profile_token } => {
            core.onvif(device_id).await?.ptz_goto_preset(&profile_token, preset_token).await
        }
        Target::Dahua(d) => {
            let n = preset_number(preset_token)?;
            let r = dahua_replacing_move(core, channel_id, &d, drivers::ptz_goto(&d.creds, d.number, n)).await;
            noted(core, &d, r)
        }
    }
}

/// Saves the current position as a preset. On a Dahua channel the name is
/// checked and audited but not sent (ptz.cgi has no name argument): the
/// preset takes the lowest free number, which is returned as its token.
pub async fn set_preset(core: &Core, token: &str, channel_id: i64, name: &str) -> AppResult<String> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::invalid("preset name must be 1-64 characters"));
    }
    let preset = match t {
        Target::Onvif { device_id, profile_token } => {
            core.onvif(device_id).await?.ptz_set_preset(&profile_token, name).await?
        }
        Target::Dahua(d) => {
            let listed = noted(core, &d, drivers::ptz_presets(&d.creds, d.number).await)?;
            let used: HashSet<u16> = listed.into_iter().map(|(n, _)| n).collect();
            let n = (1..=255u16)
                .find(|n| !used.contains(n))
                .ok_or_else(|| AppError::invalid("all 255 presets on this camera are in use; remove one first"))?;
            noted(core, &d, drivers::ptz_set(&d.creds, d.number, n).await)?;
            n.to_string()
        }
    };
    audit_ok(core, &s, "ptz.preset_set", format!("channel:{channel_id}"), json!({ "name": name, "preset": preset }))
        .await;
    Ok(preset)
}

pub async fn remove_preset(core: &Core, token: &str, channel_id: i64, preset_token: &str) -> AppResult<()> {
    let s = session(core, token)?;
    match target(core, &s, channel_id).await? {
        Target::Onvif { device_id, profile_token } => {
            core.onvif(device_id).await?.ptz_remove_preset(&profile_token, preset_token).await?
        }
        Target::Dahua(d) => {
            let n = preset_number(preset_token)?;
            noted(core, &d, drivers::ptz_clear(&d.creds, d.number, n).await)?
        }
    }
    audit_ok(core, &s, "ptz.preset_removed", format!("channel:{channel_id}"), json!({ "preset": preset_token })).await;
    Ok(())
}

/// The camera's current `[pan, tilt, zoom]` as the Dahua driver reports it.
/// `None` when the camera gives no complete position, and over ONVIF (not
/// offered there).
pub async fn position(core: &Core, token: &str, channel_id: i64) -> AppResult<Option<[f64; 3]>> {
    let s = session(core, token)?;
    let position = match target(core, &s, channel_id).await? {
        Target::Onvif { .. } => None,
        Target::Dahua(d) => {
            noted(core, &d, drivers::ptz_position(&d.creds, d.number).await)?.map(|(p, t, z)| [p, t, z])
        }
    };
    audit_ok(core, &s, "ptz.position_read", format!("channel:{channel_id}"), json!({ "position": position })).await;
    Ok(position)
}

/// Moves to an absolute position in the camera's own units (as
/// [`position`] reports them). Used by the on-site return-to-position
/// test; Dahua only.
pub async fn move_absolute(core: &Core, token: &str, channel_id: i64, pan: f64, tilt: f64, zoom: f64) -> AppResult<()> {
    let s = session(core, token)?;
    let t = target(core, &s, channel_id).await?;
    if ![pan, tilt, zoom].iter().all(|v| v.is_finite()) {
        return Err(AppError::invalid("pan, tilt and zoom must be finite numbers"));
    }
    match t {
        Target::Onvif { .. } => {
            return Err(AppError::Unsupported("absolute PTZ moves are not available for ONVIF cameras".into()))
        }
        Target::Dahua(d) => {
            let command = drivers::ptz_move_absolute(&d.creds, d.number, pan, tilt, zoom);
            let r = dahua_replacing_move(core, channel_id, &d, command).await;
            noted(core, &d, r)?
        }
    }
    audit_ok(
        core,
        &s,
        "ptz.move_absolute",
        format!("channel:{channel_id}"),
        json!({ "pan": pan, "tilt": tilt, "zoom": zoom }),
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::super::devices::tests::input as device_input;
    use super::super::testkit::*;
    use super::*;
    use crate::devices::drivers::http::testserver;
    use crate::devices::model::ChannelInput;

    type Log = Arc<Mutex<Vec<String>>>;

    const PTZ_OK: (&str, u16, &str) = ("/cgi-bin/ptz.cgi*", 200, "OK\r\n");

    /// A Dahua recorder on a recording test server, with channel 2 marked
    /// PTZ-capable (no ONVIF token). Returns the channel id and the log.
    async fn dahua_channel(f: &Fixture, mut routes: Vec<(&'static str, u16, &'static str)>) -> (i64, Log) {
        routes.push(PTZ_OK);
        let (port, _, log) = testserver::start_recorded(routes, Some("Login to BA01")).await;
        let mut d = device_input("NVR PTZ", "127.0.0.1", "dahua");
        d.http_port = port as i64;
        // Disabled: the health pass leaves it alone, so the log holds PTZ only.
        d.enabled = false;
        let d = repo::create_device(&f.core.db, d).await.unwrap();
        let ch = repo::create_channel(
            &f.core.db,
            d.id,
            ChannelInput { channel_number: 2, name: "Gate PTZ".into(), ptz_capable: true, ..Default::default() },
        )
        .await
        .unwrap();
        (ch.id, log)
    }

    /// Every request line sent to ptz.cgi (each command is logged twice: the
    /// digest challenge, then the signed retry).
    fn raw_ptz_requests(log: &Log) -> Vec<String> {
        log.lock()
            .unwrap()
            .iter()
            .map(|l| l.lines().next().unwrap_or("").to_string())
            .filter(|l| l.contains("ptz.cgi"))
            .collect()
    }

    /// As [`raw_ptz_requests`], with consecutive repeats folded.
    fn ptz_requests(log: &Log) -> Vec<String> {
        let mut out = raw_ptz_requests(log);
        out.dedup();
        out
    }

    fn stops(log: &Log) -> Vec<String> {
        ptz_requests(log).into_iter().filter(|l| l.contains("action=stop")).collect()
    }

    const START_RIGHT: &str = "GET /cgi-bin/ptz.cgi?action=start&channel=2&code=Right&arg1=0&arg2=4&arg3=0";
    const STOP_RIGHT: &str = "GET /cgi-bin/ptz.cgi?action=stop&channel=2&code=Right&arg1=0&arg2=0&arg3=0";
    const START_ZOOM: &str = "GET /cgi-bin/ptz.cgi?action=start&channel=2&code=ZoomTele&arg1=0&arg2=4&arg3=0";
    const STOP_ZOOM: &str = "GET /cgi-bin/ptz.cgi?action=stop&channel=2&code=ZoomTele&arg1=0&arg2=0&arg3=0";

    #[tokio::test]
    async fn dahua_channel_moves_and_stops_through_cgi() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(
            &f,
            vec![(
                "/cgi-bin/ptz.cgi?action=getStatus&channel=2",
                200,
                "status.Postion[0]=90.5\r\nstatus.Postion[1]=-10\r\nstatus.Postion[2]=4\r\n",
            )],
        )
        .await;

        let caps = capabilities(&f.core, t, ch).await.unwrap();
        assert!(caps.pan_tilt && caps.zoom && caps.presets && !caps.focus);
        assert!(log.lock().unwrap().is_empty(), "capabilities ask the camera nothing");

        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        // Same code again (a held button): no stop in between.
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        // A new code stops the old one first.
        move_continuous(&f.core, t, ch, 0.0, 0.0, 0.5).await.unwrap();
        stop(&f.core, t, ch).await.unwrap();
        assert!(!f.core.ptz_stops.is_armed(ch), "an explicit stop disarms the safety stop");
        // A move of all (near) zeros is a stop.
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        move_continuous(&f.core, t, ch, 0.01, 0.0, 0.0).await.unwrap();
        assert!(!f.core.ptz_stops.is_armed(ch));
        // ptz_requests() folds consecutive duplicates, so read every request.
        // Each command is a challenge then a signed retry: keep every second line.
        let sent: Vec<String> = raw_ptz_requests(&log).into_iter().step_by(2).collect();
        assert_eq!(sent, [START_RIGHT, START_RIGHT, STOP_RIGHT, START_ZOOM, STOP_ZOOM, START_RIGHT, STOP_RIGHT]);

        // Position and absolute move (the on-site return-to-position test).
        assert_eq!(position(&f.core, t, ch).await.unwrap(), Some([90.5, -10.0, 4.0]));
        move_absolute(&f.core, t, ch, 90.5, -10.0, 4.0).await.unwrap();
        assert_eq!(
            ptz_requests(&log).last().unwrap(),
            "GET /cgi-bin/ptz.cgi?action=moveAbsolutely&channel=2&arg1=90.5&arg2=-10&arg3=4"
        );
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let before = log.lock().unwrap().len();
            assert!(matches!(move_absolute(&f.core, t, ch, bad, 0.0, 0.0).await, Err(AppError::Invalid(_))));
            assert!(matches!(move_absolute(&f.core, t, ch, 0.0, 0.0, bad).await, Err(AppError::Invalid(_))));
            assert_eq!(log.lock().unwrap().len(), before, "nothing sent for a non-finite value");
        }
        let audit = f.core.audit.list(Some("ptz."), None, None, None, 100, 0).await.unwrap();
        let target = format!("channel:{ch}");
        let read = audit.iter().find(|r| r.action == "ptz.position_read").expect("position read audited");
        assert_eq!(read.target, target);
        let abs = audit.iter().find(|r| r.action == "ptz.move_absolute").expect("absolute move audited");
        assert_eq!(abs.target, target);
        assert!(abs.details.contains("90.5") && abs.details.contains("-10"), "{}", abs.details);
    }

    #[tokio::test]
    async fn safety_stop_after_three_seconds() {
        assert_eq!(SAFETY_STOP_AFTER, Duration::from_secs(3));
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(&f, vec![]).await;
        let moved = Instant::now();
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        assert!(f.core.ptz_stops.is_armed(ch));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(stops(&log).is_empty(), "no stop before 3 s: {:?}", ptz_requests(&log));
        while stops(&log).is_empty() && moved.elapsed() < Duration::from_secs(8) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(moved.elapsed() >= SAFETY_STOP_AFTER);
        assert_eq!(stops(&log), [STOP_RIGHT], "the stop is for the code last started");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!f.core.ptz_stops.is_armed(ch), "a fired safety stop is cleared");

        // An explicit stop cancels it: nothing more is sent afterwards.
        move_continuous(&f.core, t, ch, 0.0, 0.0, 0.5).await.unwrap();
        stop(&f.core, t, ch).await.unwrap();
        let sent = ptz_requests(&log).len();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(ptz_requests(&log).len(), sent, "{:?}", ptz_requests(&log));
        assert_eq!(stops(&log), [STOP_RIGHT, STOP_ZOOM]);
    }

    #[tokio::test]
    async fn new_move_renews_the_safety_stop() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(&f, vec![]).await;
        let first = Instant::now();
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let second = Instant::now();
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        // 3.5 s after the first move: its stop would have gone by now.
        assert!(first.elapsed() > SAFETY_STOP_AFTER);
        assert!(stops(&log).is_empty(), "renewed, not stopped: {:?}", ptz_requests(&log));
        while stops(&log).is_empty() && first.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(second.elapsed() >= SAFETY_STOP_AFTER, "3 s after the second move");
        assert_eq!(stops(&log), [STOP_RIGHT]);
    }

    fn stop_line(code: &str) -> String {
        format!("GET /cgi-bin/ptz.cgi?action=stop&channel=2&code={code}&arg1=0&arg2=0&arg3=0")
    }

    #[tokio::test]
    async fn stop_with_no_known_move_stops_every_code() {
        let f = fixture().await;
        let t = &f.admin.token;
        // As after a restart: the camera may be moving, the code is not known.
        let (ch, log) = dahua_channel(&f, vec![]).await;
        stop(&f.core, t, ch).await.unwrap();
        let sent: Vec<String> = raw_ptz_requests(&log).into_iter().step_by(2).collect();
        let every: Vec<String> = ALL_MOVE_CODES.iter().map(|c| stop_line(c)).collect();
        assert_eq!(sent, every);
        // Every code ptz_code can produce is covered.
        for (p, ti, z) in [(1.0, 0.0, 0.0), (-1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, -1.0, 0.0), (0.0, 0.0, 1.0)] {
            for sign in [1.0, -1.0] {
                let (code, _) = dahua::ptz_code(p * sign, ti * sign, z * sign).unwrap();
                assert!(ALL_MOVE_CODES.contains(&code), "{code}");
            }
        }
        for (p, ti) in [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
            assert!(ALL_MOVE_CODES.contains(&dahua::ptz_code(p, ti, 0.0).unwrap().0));
        }
        // One refusal: all ten are still tried, then the error is returned.
        let (ch, log) = dahua_channel(
            &f,
            vec![("/cgi-bin/ptz.cgi?action=stop&channel=2&code=Left&arg1=0&arg2=0&arg3=0", 500, "Error\r\n")],
        )
        .await;
        assert!(stop(&f.core, t, ch).await.is_err());
        let sent: Vec<String> = raw_ptz_requests(&log).into_iter().step_by(2).collect();
        assert_eq!(sent, every);
    }

    /// Points the channel's recorder at another test server.
    async fn move_recorder(f: &Fixture, ch: i64, port: u16) {
        sqlx::query("UPDATE devices SET http_port = ? WHERE id = (SELECT device_id FROM channels WHERE id = ?)")
            .bind(port as i64)
            .bind(ch)
            .execute(&f.core.db)
            .await
            .unwrap();
    }

    /// A recorder that refuses every password; returns its port and log.
    async fn refusing_recorder() -> (u16, Log) {
        let (port, _, log) = testserver::start_recorded(vec![PTZ_OK], Some("reject")).await;
        (port, log)
    }

    /// Signed PTZ requests that reached the server (each is a challenge plus
    /// the signed try).
    fn ptz_commands(log: &Log) -> usize {
        raw_ptz_requests(log).len() / 2
    }

    #[tokio::test]
    async fn stop_sweep_ends_at_a_refused_login_or_unreachable_recorder() {
        let f = fixture().await;
        let t = &f.admin.token;
        // Refused login: one signed request, not ten.
        let (ch, _) = dahua_channel(&f, vec![]).await;
        let (port, log) = refusing_recorder().await;
        move_recorder(&f, ch, port).await;
        assert!(matches!(stop(&f.core, t, ch).await, Err(AppError::DeviceAuth)));
        assert_eq!(ptz_commands(&log), 1, "{:?}", raw_ptz_requests(&log));
        assert_eq!(ptz_requests(&log), [stop_line("Up")]);

        // A recorder that drops every connection: the sweep ends at the first code.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = accepted.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(sock);
            }
        });
        let (ch, _) = dahua_channel(&f, vec![]).await;
        move_recorder(&f, ch, port).await;
        let r = stop(&f.core, t, ch).await;
        assert!(r.is_err() && !matches!(r, Err(AppError::DeviceAuth)), "{r:?}");
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refused_login_is_not_retried_but_the_code_is_kept() {
        let f = fixture().await;
        let t = &f.admin.token;
        // A: the operator's Stop is refused (the password changed after the
        // move). B: the safety stop is refused (Dahua's "Invalid Authority"
        // reply, which the driver reads as a refused login). C: the start
        // itself is refused.
        let (a, _) = dahua_channel(&f, vec![]).await;
        let refused_body = "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n";
        let (b, log_b) = dahua_channel(&f, vec![(STOP_RIGHT.strip_prefix("GET ").unwrap(), 200, refused_body)]).await;
        let (c, _) = dahua_channel(&f, vec![]).await;
        let (port_c, log_c) = refusing_recorder().await;
        move_recorder(&f, c, port_c).await;

        let moved_b = Instant::now();
        move_continuous(&f.core, t, b, 0.5, 0.0, 0.0).await.unwrap();
        move_continuous(&f.core, t, a, 0.5, 0.0, 0.0).await.unwrap();
        assert!(matches!(move_continuous(&f.core, t, c, 0.5, 0.0, 0.0).await, Err(AppError::DeviceAuth)));
        let (port_a, log_a) = refusing_recorder().await;
        move_recorder(&f, a, port_a).await;
        assert!(matches!(stop(&f.core, t, a).await, Err(AppError::DeviceAuth)));

        let b_stops = || raw_ptz_requests(&log_b).iter().filter(|l| **l == STOP_RIGHT).count() / 2;
        while b_stops() == 0 && moved_b.elapsed() < Duration::from_secs(8) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(b_stops(), 1, "the safety stop was tried");
        tokio::time::sleep(Duration::from_millis(4000)).await;
        assert_eq!(ptz_commands(&log_a), 1, "no re-armed retry: {:?}", raw_ptz_requests(&log_a));
        assert_eq!(b_stops(), 1, "no retry after a refusal: {:?}", raw_ptz_requests(&log_b));
        assert_eq!(ptz_commands(&log_c), 1, "no timed stop after a refused start: {:?}", raw_ptz_requests(&log_c));
        for ch in [a, b, c] {
            assert!(f.core.ptz_stops.is_armed(ch), "code kept for channel {ch}");
        }

        // The operator's next Stop is not sent to a recorder that refused the
        // password: it could only fail too, and add a failed login.
        for ch in [a, b, c] {
            assert!(matches!(stop(&f.core, t, ch).await, Err(AppError::DeviceAuth)));
        }
        assert_eq!(ptz_commands(&log_a), 1);
        assert_eq!(b_stops(), 1);
        assert_eq!(ptz_commands(&log_c), 1);
        // Once the device is edited (a corrected password), the next Stop
        // sends the kept code (not the ten-code sweep).
        for ch in [a, b, c] {
            edit_device(&f, ch, "2099-01-01T00:00:00Z").await;
        }
        assert!(matches!(stop(&f.core, t, a).await, Err(AppError::DeviceAuth)));
        assert_eq!(ptz_requests(&log_a), [STOP_RIGHT]);
        assert_eq!(ptz_commands(&log_a), 2);
        assert!(matches!(stop(&f.core, t, b).await, Err(AppError::DeviceAuth)));
        assert_eq!(b_stops(), 2);
        assert!(matches!(stop(&f.core, t, c).await, Err(AppError::DeviceAuth)));
        assert_eq!(ptz_requests(&log_c), [START_RIGHT, STOP_RIGHT]);
    }

    #[tokio::test]
    async fn failed_safety_stop_is_retried_and_left_for_the_next_stop() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(
            &f,
            vec![("/cgi-bin/ptz.cgi?action=stop&channel=2&code=Right&arg1=0&arg2=0&arg3=0", 500, "Error\r\n")],
        )
        .await;
        let moved = Instant::now();
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        let tries = || raw_ptz_requests(&log).iter().filter(|l| **l == STOP_RIGHT).count() / 2;
        while tries() < 2 && moved.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(tries(), 2, "tried, then retried once");
        assert!(moved.elapsed() >= SAFETY_STOP_AFTER + SAFETY_RETRY_AFTER);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(f.core.ptz_stops.is_armed(ch), "the code is kept after both tries failed");
        // The operator's Stop sends that code, not the ten-code sweep.
        assert!(stop(&f.core, t, ch).await.is_err());
        assert_eq!(tries(), 3);
        assert_eq!(stops(&log), [STOP_RIGHT]);
    }

    #[tokio::test]
    async fn goto_and_absolute_stop_a_running_move_first() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(&f, vec![]).await;
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        goto_preset(&f.core, t, ch, "4").await.unwrap();
        assert!(!f.core.ptz_stops.is_armed(ch));
        move_continuous(&f.core, t, ch, 0.0, 0.0, 0.5).await.unwrap();
        move_absolute(&f.core, t, ch, 10.0, 5.0, 1.0).await.unwrap();
        assert!(!f.core.ptz_stops.is_armed(ch));
        // Nothing moving: goes straight to the preset.
        goto_preset(&f.core, t, ch, "5").await.unwrap();
        let sent: Vec<String> = raw_ptz_requests(&log).into_iter().step_by(2).collect();
        assert_eq!(
            sent,
            [
                START_RIGHT,
                STOP_RIGHT,
                "GET /cgi-bin/ptz.cgi?action=start&channel=2&code=GotoPreset&arg1=0&arg2=4&arg3=0",
                START_ZOOM,
                STOP_ZOOM,
                "GET /cgi-bin/ptz.cgi?action=moveAbsolutely&channel=2&arg1=10&arg2=5&arg3=1",
                "GET /cgi-bin/ptz.cgi?action=start&channel=2&code=GotoPreset&arg1=0&arg2=5&arg3=0",
            ]
        );
    }

    #[tokio::test]
    async fn shutdown_stops_moving_cameras() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(&f, vec![]).await;
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        let closing = Instant::now();
        f.core.shutdown().await;
        assert!(closing.elapsed() < Duration::from_secs(3), "the stop does not wait for the timer");
        assert_eq!(stops(&log), [STOP_RIGHT]);
        assert!(!f.core.ptz_stops.is_armed(ch));
    }

    #[tokio::test]
    async fn set_preset_uses_lowest_free_number() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(
            &f,
            vec![(
                "/cgi-bin/ptz.cgi?action=getPresets&channel=2",
                200,
                "presets[0].Index=1\r\npresets[0].Name=Door\r\npresets[1].Index=2\r\npresets[1].Name=Yard\r\n\
                 presets[2].Index=4\r\npresets[2].Name=Gate\r\n",
            )],
        )
        .await;
        let list = presets(&f.core, t, ch).await.unwrap();
        let pairs: Vec<(&str, &str)> = list.iter().map(|p| (p.token.as_str(), p.name.as_str())).collect();
        assert_eq!(pairs, [("1", "Door"), ("2", "Yard"), ("4", "Gate")]);

        assert_eq!(set_preset(&f.core, t, ch, "  Car park ").await.unwrap(), "3");
        assert_eq!(
            ptz_requests(&log).last().unwrap(),
            "GET /cgi-bin/ptz.cgi?action=start&channel=2&code=SetPreset&arg1=0&arg2=3&arg3=0"
        );
        let audit = f.core.audit.list(Some("ptz.preset_set"), None, None, None, 10, 0).await.unwrap();
        assert!(audit[0].details.contains("Car park"), "{}", audit[0].details);
        assert!(audit[0].details.contains(r#""preset":"3""#), "{}", audit[0].details);
        // The name is still checked, before anything is sent.
        let before = log.lock().unwrap().len();
        assert!(matches!(set_preset(&f.core, t, ch, " ").await, Err(AppError::Invalid(_))));
        assert!(matches!(set_preset(&f.core, t, ch, &"x".repeat(65)).await, Err(AppError::Invalid(_))));

        goto_preset(&f.core, t, ch, "4").await.unwrap();
        assert!(ptz_requests(&log).last().unwrap().contains("code=GotoPreset&arg1=0&arg2=4&"));
        remove_preset(&f.core, t, ch, "2").await.unwrap();
        assert!(ptz_requests(&log).last().unwrap().contains("code=ClearPreset&arg1=0&arg2=2&"));
        // Listed once by presets(), once more by set_preset (challenge + retry each).
        assert_eq!(raw_ptz_requests(&log).iter().filter(|l| l.contains("getPresets")).count(), 2 * 2);
        let before_bad = log.lock().unwrap().len();
        assert!(before_bad > before);
        for bad in ["0", "256", "abc", "", "-1", "Profile_1"] {
            assert!(matches!(goto_preset(&f.core, t, ch, bad).await, Err(AppError::Invalid(_))), "{bad}");
            assert!(matches!(remove_preset(&f.core, t, ch, bad).await, Err(AppError::Invalid(_))), "{bad}");
        }
        assert_eq!(log.lock().unwrap().len(), before_bad, "nothing sent for an invalid preset");

        // All 255 numbers taken.
        let full: &'static str = Box::leak(
            (0..255)
                .map(|i| format!("presets[{i}].Index={}\r\npresets[{i}].Name=P\r\n", i + 1))
                .collect::<String>()
                .into_boxed_str(),
        );
        let (ch, log) = dahua_channel(&f, vec![("/cgi-bin/ptz.cgi?action=getPresets&channel=2", 200, full)]).await;
        let r = set_preset(&f.core, t, ch, "One more").await;
        assert!(matches!(r, Err(AppError::Invalid(_))), "{r:?}");
        assert!(ptz_requests(&log).iter().all(|l| !l.contains("SetPreset")));
    }

    #[tokio::test]
    async fn ptz_refused_without_permission_or_scope() {
        let f = fixture().await;
        let (ch, log) = dahua_channel(&f, vec![]).await;
        let (other, _) = dahua_channel(&f, vec![]).await;
        let nobody = f.user_with("nobody", &[p::LIVE_VIEW], &[]).await;
        let scoped = f.user_with("scoped", &[p::PTZ_CONTROL], &[other]).await;

        async fn all(core: &Core, t: &str, ch: i64) -> Vec<(&'static str, AppResult<()>)> {
            vec![
                ("capabilities", capabilities(core, t, ch).await.map(|_| ())),
                ("move", move_continuous(core, t, ch, 0.5, 0.0, 0.0).await),
                ("stop", stop(core, t, ch).await),
                ("presets", presets(core, t, ch).await.map(|_| ())),
                ("goto", goto_preset(core, t, ch, "1").await),
                ("set", set_preset(core, t, ch, "Gate").await.map(|_| ())),
                ("remove", remove_preset(core, t, ch, "1").await),
                ("position", position(core, t, ch).await.map(|_| ())),
                ("absolute", move_absolute(core, t, ch, 1.0, 2.0, 3.0).await),
            ]
        }
        for (name, r) in all(&f.core, &nobody.token, ch).await {
            assert!(matches!(&r, Err(AppError::Forbidden(perm)) if perm == p::PTZ_CONTROL), "{name}: {r:?}");
        }
        for (name, r) in all(&f.core, &scoped.token, ch).await {
            assert!(matches!(&r, Err(AppError::NotFound(_))), "{name}: {r:?}");
        }
        assert!(log.lock().unwrap().is_empty(), "nothing reached the device: {:?}", log.lock().unwrap());
        assert!(!f.core.ptz_stops.is_armed(ch));
    }

    const ONVIF_DEVICE: &str = "<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\" \
        xmlns:tt=\"http://www.onvif.org/ver10/schema\" xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\">\
        <s:Body><tds:GetCapabilitiesResponse><tds:Capabilities><tt:PTZ>\
        <tt:XAddr>http://192.0.2.9/onvif/ptz_service</tt:XAddr></tt:PTZ></tds:Capabilities>\
        </tds:GetCapabilitiesResponse></s:Body></s:Envelope>";
    const ONVIF_PTZ: &str = "<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\"><s:Body>\
        <tptz:Response xmlns:tptz=\"http://www.onvif.org/ver20/ptz/wsdl\"/></s:Body></s:Envelope>";

    #[tokio::test]
    async fn onvif_path_unchanged() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (port, _, log) = testserver::start_recorded(
            vec![("/onvif/device_service", 200, ONVIF_DEVICE), ("/onvif/ptz_service", 200, ONVIF_PTZ), PTZ_OK],
            None,
        )
        .await;
        // A Dahua device whose channel has an ONVIF profile: ONVIF still wins.
        let mut d = device_input("Dahua camera", "127.0.0.1", "dahua");
        d.http_port = port as i64;
        d.enabled = false;
        let d = repo::create_device(&f.core.db, d).await.unwrap();
        let ch = repo::create_channel(
            &f.core.db,
            d.id,
            ChannelInput {
                channel_number: 1,
                name: "Lobby".into(),
                ptz_capable: true,
                onvif_main_token: "Profile_1".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id;

        let caps = capabilities(&f.core, t, ch).await.unwrap();
        assert!(caps.pan_tilt && caps.zoom && caps.presets && !caps.focus);
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        assert!(!f.core.ptz_stops.is_armed(ch), "no backend safety stop on the ONVIF path");
        stop(&f.core, t, ch).await.unwrap();
        let ptz: Vec<String> =
            log.lock().unwrap().iter().filter(|l| l.starts_with("POST /onvif/ptz_service")).cloned().collect();
        assert_eq!(ptz.len(), 2, "{ptz:?}");
        assert!(ptz[0].contains("ContinuousMove") && ptz[0].contains("Profile_1") && ptz[0].contains("x=\"0.500\""));
        assert!(ptz[1].contains("<tptz:Stop>") && ptz[1].contains("Profile_1"));
        assert!(log.lock().unwrap().iter().all(|l| !l.contains("ptz.cgi")), "no Dahua CGI on the ONVIF path");
        // Not offered over ONVIF.
        assert_eq!(position(&f.core, t, ch).await.unwrap(), None);
        assert!(matches!(move_absolute(&f.core, t, ch, 1.0, 2.0, 3.0).await, Err(AppError::Unsupported(_))));

        // Without the PTZ mark, ONVIF is refused as before.
        sqlx::query("UPDATE channels SET ptz_capable = 0 WHERE id = ?").bind(ch).execute(&f.core.db).await.unwrap();
        assert!(matches!(move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await, Err(AppError::Unsupported(_))));
        let caps = capabilities(&f.core, t, ch).await.unwrap();
        assert!(!caps.pan_tilt && !caps.zoom && !caps.presets);
    }

    /// Every PTZ command that reaches the camera, in the order a held button,
    /// its release and the preset list would send them.
    async fn every_command(core: &Core, t: &str, ch: i64) -> Vec<(&'static str, AppResult<()>)> {
        vec![
            ("renewal", move_continuous(core, t, ch, 0.5, 0.0, 0.0).await),
            ("renewal", move_continuous(core, t, ch, 0.5, 0.0, 0.0).await),
            ("other move", move_continuous(core, t, ch, 0.0, 0.0, 0.5).await),
            ("stop", stop(core, t, ch).await),
            ("presets", presets(core, t, ch).await.map(|_| ())),
            ("goto", goto_preset(core, t, ch, "1").await),
            ("set", set_preset(core, t, ch, "Gate").await.map(|_| ())),
            ("remove", remove_preset(core, t, ch, "1").await),
            ("position", position(core, t, ch).await.map(|_| ())),
            ("absolute", move_absolute(core, t, ch, 1.0, 2.0, 3.0).await),
        ]
    }

    /// As an administrator's edit of the device does (a corrected password).
    async fn edit_device(f: &Fixture, ch: i64, at: &str) {
        sqlx::query("UPDATE devices SET updated_at = ? WHERE id = (SELECT device_id FROM channels WHERE id = ?)")
            .bind(at)
            .bind(ch)
            .execute(&f.core.db)
            .await
            .unwrap();
    }

    const REFUSED_BODY: &str = "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n";

    #[tokio::test]
    async fn refused_recorder_is_not_signed_in_to_again_until_the_device_is_edited() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, _) = dahua_channel(&f, vec![]).await;
        let (port, log) = refusing_recorder().await;
        move_recorder(&f, ch, port).await;
        // The press is refused once...
        assert!(matches!(move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await, Err(AppError::DeviceAuth)));
        assert_eq!(ptz_commands(&log), 1);
        // ...then the renewals, the release's stop and the presets send nothing.
        for (name, r) in every_command(&f.core, t, ch).await {
            assert!(matches!(r, Err(AppError::DeviceAuth)), "{name}: {r:?}");
        }
        assert_eq!(ptz_commands(&log), 1, "{:?}", raw_ptz_requests(&log));
        // Capabilities ask the camera nothing and still answer.
        assert!(capabilities(&f.core, t, ch).await.unwrap().pan_tilt);
        // Editing the device lifts it: the next command is sent (and refused).
        edit_device(&f, ch, "2099-01-01T00:00:00Z").await;
        assert!(matches!(move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await, Err(AppError::DeviceAuth)));
        assert_eq!(ptz_commands(&log), 2);
        assert!(matches!(stop(&f.core, t, ch).await, Err(AppError::DeviceAuth)));
        assert_eq!(ptz_commands(&log), 2, "blocked again after the new refusal");
    }

    #[tokio::test]
    async fn recorder_marked_auth_failed_gets_no_ptz_requests() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) = dahua_channel(&f, vec![]).await;
        sqlx::query(
            "UPDATE devices SET status = 'auth_failed' WHERE id = (SELECT device_id FROM channels WHERE id = ?)",
        )
        .bind(ch)
        .execute(&f.core.db)
        .await
        .unwrap();
        for (name, r) in every_command(&f.core, t, ch).await {
            assert!(matches!(r, Err(AppError::DeviceAuth)), "{name}: {r:?}");
        }
        assert!(log.lock().unwrap().is_empty(), "nothing sent: {:?}", log.lock().unwrap());
        assert!(!f.core.ptz_stops.is_armed(ch));
        assert!(capabilities(&f.core, t, ch).await.unwrap().pan_tilt);
    }

    #[tokio::test]
    async fn a_refused_preset_list_blocks_the_recorder_and_its_safety_stop() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, log) =
            dahua_channel(&f, vec![("/cgi-bin/ptz.cgi?action=getPresets&channel=2", 200, REFUSED_BODY)]).await;
        let moved = Instant::now();
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        assert!(matches!(presets(&f.core, t, ch).await, Err(AppError::DeviceAuth)));
        let sent = ptz_commands(&log);
        assert_eq!(sent, 2, "{:?}", raw_ptz_requests(&log));
        for (name, r) in every_command(&f.core, t, ch).await {
            assert!(matches!(r, Err(AppError::DeviceAuth)), "{name}: {r:?}");
        }
        // The pending safety stop is not sent to a recorder that refused the
        // password (one failed login, not more), nor is a stop at shutdown.
        while moved.elapsed() < SAFETY_STOP_AFTER + Duration::from_millis(1500) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        f.core.shutdown().await;
        assert_eq!(ptz_commands(&log), sent, "{:?}", raw_ptz_requests(&log));
        assert!(stops(&log).is_empty());
    }

    #[tokio::test]
    async fn shutdown_skips_a_refused_start() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, _) = dahua_channel(&f, vec![]).await;
        let (port, log) = refusing_recorder().await;
        move_recorder(&f, ch, port).await;
        assert!(matches!(move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await, Err(AppError::DeviceAuth)));
        assert!(f.core.ptz_stops.is_armed(ch), "the code is kept");
        f.core.shutdown().await;
        assert_eq!(ptz_commands(&log), 1, "no stop at shutdown after a refusal: {:?}", raw_ptz_requests(&log));
    }

    #[tokio::test]
    async fn a_start_slower_than_the_safety_stop_is_still_stopped() {
        let f = fixture().await;
        let t = &f.admin.token;
        let slow_start = START_RIGHT.strip_prefix("GET ").unwrap();
        let (ch, log) = dahua_channel(&f, vec![(slow_start, 200, "@delay=3500;OK\r\n")]).await;
        let pressed = Instant::now();
        move_continuous(&f.core, t, ch, 0.5, 0.0, 0.0).await.unwrap();
        let replied = Instant::now();
        assert!(pressed.elapsed() >= Duration::from_millis(3400), "{:?}", pressed.elapsed());
        let stop_count = || raw_ptz_requests(&log).iter().filter(|l| **l == STOP_RIGHT).count() / 2;
        assert_eq!(stop_count(), 1, "the pre-armed stop went before the reply");
        assert!(f.core.ptz_stops.is_armed(ch), "armed again from the reply");
        while stop_count() < 2 && replied.elapsed() < Duration::from_secs(6) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(stop_count(), 2, "a stop follows the late start: {:?}", ptz_requests(&log));
        assert!(replied.elapsed() >= SAFETY_STOP_AFTER - Duration::from_millis(100));
        assert!(replied.elapsed() < SAFETY_STOP_AFTER + Duration::from_secs(1));
    }

    #[tokio::test]
    async fn unnamed_dahua_presets_are_shown_by_number() {
        let f = fixture().await;
        let t = &f.admin.token;
        let (ch, _) = dahua_channel(
            &f,
            vec![(
                "/cgi-bin/ptz.cgi?action=getPresets&channel=2",
                200,
                "presets[0].Index=1\r\npresets[0].Name=Door\r\npresets[1].Index=3\r\npresets[1].Name=\r\n\
                 presets[2].Index=7\r\npresets[2].Name=  \r\n",
            )],
        )
        .await;
        let list = presets(&f.core, t, ch).await.unwrap();
        let pairs: Vec<(&str, &str)> = list.iter().map(|p| (p.token.as_str(), p.name.as_str())).collect();
        assert_eq!(pairs, [("1", "Door"), ("3", "Preset 3"), ("7", "Preset 7")]);
    }

    pub(crate) fn channel(ptz_capable: bool, token: &str) -> Channel {
        Channel {
            id: 1,
            device_id: 1,
            channel_number: 1,
            name: String::new(),
            enabled: true,
            main_stream_url: String::new(),
            sub_stream_url: String::new(),
            onvif_main_token: token.into(),
            onvif_sub_token: String::new(),
            ptz_capable,
            ptz_manual: None,
            codec: String::new(),
            width: 0,
            height: 0,
            status: String::new(),
            group_id: None,
            no_camera: false,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn route_rule() {
        assert_eq!(route(&channel(true, "P1"), "onvif").unwrap(), Route::Onvif);
        assert_eq!(route(&channel(true, "P1"), "dahua").unwrap(), Route::Onvif);
        assert_eq!(route(&channel(true, ""), "dahua").unwrap(), Route::Dahua);
        assert!(matches!(route(&channel(false, ""), "dahua"), Err(AppError::Unsupported(_))));
        assert!(matches!(route(&channel(false, "P1"), "onvif"), Err(AppError::Unsupported(_))));
        assert!(
            matches!(route(&channel(true, ""), "rtsp"), Err(AppError::Unsupported(m)) if m.contains("does not report PTZ"))
        );
        assert!(
            matches!(route(&channel(true, ""), "hikvision"), Err(AppError::Unsupported(m)) if m.contains("Hikvision"))
        );
    }
}
