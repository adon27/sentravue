//! Device supervisor: keeps an up-to-date state for every enabled device.
//!
//! Each device is checked on its own schedule, in parallel and bounded:
//!
//! - Dahua and Hikvision devices with one authenticated API request that
//!   also reads the clock, so "online" means "accepts our login", not just
//!   "a port answers".
//! - Other devices by a TCP connection to their service port, as before.
//!
//! A healthy device is checked every `health.interval_secs`. A failing one
//! is retried with exponential backoff and jitter (5 s doubling to 5 min),
//! so an unreachable recorder costs little. Every state carries a reason
//! the operator can act on ("no response", "connection refused", "user
//! name or password rejected").
//!
//! Rejected credentials stop further logins to that device until its
//! settings change or a manual probe succeeds: Dahua and Hikvision lock an
//! account after a few failed logins, and a supervisor retrying every 30 s
//! would keep the camera account locked.
//!
//! When a device that has no channels comes online (for example it was
//! off when it was added), its channels are imported then.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

use crate::app::{probe_reachable, Core};
use crate::devices::model::Device;
use crate::devices::{drivers, repo};
use crate::error::{AppError, AppResult};
use crate::events::{kind, NewEvent};
use crate::settings;

const CONCURRENCY: usize = 16;
const BACKOFF_BASE: Duration = Duration::from_secs(5);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
const SKEW_WARN_SECS: i64 = 30;
/// A device paused after a rejected login gets one more try after this
/// long. Longer than a Dahua lockout (about 30 min), so a password that was
/// rejected only because someone else locked the account recovers by
/// itself, while a wrong password costs one attempt per period at most.
pub const AUTH_RETRY_AFTER: Duration = Duration::from_secs(35 * 60);
/// How often an online device that still has no channels tries the channel
/// import again.
pub const CHANNEL_IMPORT_RETRY: Duration = Duration::from_secs(10 * 60);
/// How often an online Dahua recorder is asked which channels have a
/// camera behind them, so a slot that loses (or gets) its camera is marked
/// without a manual "Re-read channels". One read-only request.
pub const CAMERA_STATE_REFRESH: Duration = Duration::from_secs(15 * 60);

/// What the supervisor remembers about one device between passes.
#[derive(Debug, Clone, Default)]
pub struct DeviceState {
    next_due: Option<Instant>,
    failures: u32,
    /// Set after rejected credentials: the device's `updated_at` at that
    /// time. Checks resume once the settings change, or after
    /// [`AUTH_RETRY_AFTER`].
    paused_for: Option<String>,
    /// When logins were paused (or last retried while paused).
    paused_at: Option<Instant>,
    /// Earliest time for the next automatic channel import of an online
    /// device that has none.
    import_retry_at: Option<Instant>,
    /// Earliest time for the next read of which channels have a camera
    /// (Dahua recorders with channels). `None`: read on the next online pass.
    camera_state_at: Option<Instant>,
    /// The device's `updated_at` when the camera state was last read: a
    /// settings change (which clears the marks) makes it due at once.
    camera_state_for: Option<String>,
}

/// Supervisor memory for all devices.
pub type States = HashMap<i64, DeviceState>;

/// Result of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub status: &'static str,
    pub detail: String,
    /// Clock skew in seconds, when read.
    pub skew: Option<i64>,
}

impl Outcome {
    fn online(skew: Option<i64>) -> Outcome {
        Outcome { status: "online", detail: String::new(), skew }
    }
}

/// Maps a driver error to a status and an operator-facing reason.
pub fn outcome_for_error(e: &AppError) -> Outcome {
    let (status, detail) = match e {
        AppError::DeviceAuth => (
            "auth_failed",
            "user name or password rejected; logins paused until the device settings are changed \
             (repeated attempts can lock the account)"
                .to_string(),
        ),
        AppError::Timeout(_) => ("offline", "no response (timed out)".to_string()),
        AppError::Device(m) if m == "could not connect to the device" => {
            ("offline", "unreachable: connection refused or no route".to_string())
        }
        other => ("error", other.to_string()),
    };
    Outcome { status, detail, skew: None }
}

/// Delay before retrying after `failures` consecutive failures, ±20 %.
pub fn backoff(failures: u32) -> Duration {
    let exp = BACKOFF_BASE.saturating_mul(1u32 << failures.saturating_sub(1).min(10));
    let base = exp.min(BACKOFF_MAX);
    let mut r = [0u8; 2];
    crate::util::fill_random(&mut r);
    let jitter = (u16::from_le_bytes(r) as f64 / u16::MAX as f64) * 0.4 + 0.8;
    base.mul_f64(jitter)
}

fn is_due(state: Option<&DeviceState>, device: &Device, now: Instant) -> bool {
    let Some(s) = state else { return true };
    if s.paused_for.as_deref() == Some(device.updated_at.as_str()) && device.status == "auth_failed" {
        return s.paused_at.is_some_and(|t| now.saturating_duration_since(t) >= AUTH_RETRY_AFTER);
    }
    s.next_due.is_none_or(|t| t <= now)
}

/// Signed-in health checks of a device that offers only Basic login (its
/// password crosses the network base64-encoded at each one) are this far
/// apart; 1,423 were sent to .63 on 17 Nov 2026 at the normal interval.
pub const BASIC_SIGNED_IN_EVERY: Duration = Duration::from_secs(15 * 60);

/// When each device last had a signed-in check (process lifetime).
static SIGNED_IN_AT: std::sync::Mutex<Option<HashMap<String, Instant>>> = std::sync::Mutex::new(None);

/// Key of a device in [`SIGNED_IN_AT`]: id and address, so a recorder moved
/// to a new address is checked as new.
fn signed_in_key(d: &Device) -> String {
    format!("{}@{}:{}", d.id, d.host, d.http_port)
}

fn signed_in_check_due(device: &Device, now: Instant) -> bool {
    let map = SIGNED_IN_AT.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref()
        .and_then(|m| m.get(&signed_in_key(device)))
        .is_none_or(|t| now.saturating_duration_since(*t) >= BASIC_SIGNED_IN_EVERY)
}

/// When the device last had a signed-in check (any driver that signs in).
fn last_signed_in(device: &Device) -> Option<Instant> {
    SIGNED_IN_AT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&signed_in_key(device)).copied())
}

fn note_signed_in_check(device: &Device, now: Instant) {
    SIGNED_IN_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(signed_in_key(device), now);
}

/// Checks one device without changing anything.
pub async fn check(core: &Core, device: &Device) -> Outcome {
    if drivers::supports(&device.driver) {
        let creds = match repo::credentials(&core.db, device.id).await {
            Ok(c) => c,
            Err(e) => return Outcome { status: "error", detail: e.to_string(), skew: None },
        };
        // A device that offers only Basic login gets the signed-in check
        // every BASIC_SIGNED_IN_EVERY; in between, a connection to its HTTP
        // port (no credentials) shows whether it is still there.
        // Only while it is online: any other state gets the full check, so a
        // recorder that recovers is confirmed with a real sign-in.
        if drivers::http::offers_only_basic(&creds)
            && device.status == "online"
            && !signed_in_check_due(device, Instant::now())
        {
            return if probe_reachable(&device.host, device.http_port as u16).await {
                Outcome { status: "online", detail: device.status_detail.clone(), skew: None }
            } else {
                Outcome { status: "offline", detail: "no response on the HTTP port".into(), skew: None }
            };
        }
        let result = drivers::check(&creds).await;
        note_signed_in_check(device, Instant::now());
        return match result {
            Ok(skew) => Outcome::online(skew),
            Err(e) => outcome_for_error(&e),
        };
    }
    // ONVIF devices are checked on their HTTP port, everything else on RTSP.
    let port = if device.driver == "onvif" { device.http_port } else { device.rtsp_port } as u16;
    if probe_reachable(&device.host, port).await {
        // Reachability alone does not clear rejected credentials; the
        // stream engine or a probe reports when they work again.
        if device.status == "auth_failed" {
            return Outcome { status: "auth_failed", detail: device.status_detail.clone(), skew: None };
        }
        // A recorder added as "Generic RTSP" never reads its cameras and
        // looks "online" with 0 channels (.52 and .63 on 17 Nov 2026). Say so,
        // when the device answers as Dahua or Hikvision (asked without a login).
        if device.driver == "rtsp" && device.channel_count == 0 {
            if let Some(vendor @ ("dahua" | "hikvision")) =
                drivers::detect_driver(&device.host, device.http_port as u16, device.use_https).await
            {
                let name = if vendor == "dahua" { "Dahua" } else { "Hikvision" };
                return Outcome {
                    status: "online",
                    detail: format!(
                        "this is a {name} recorder: set Integration to {name} (RTSP port 554) and enter its password to read its cameras"
                    ),
                    skew: None,
                };
            }
        }
        Outcome::online(None)
    } else {
        Outcome { status: "offline", detail: "no response on the service port".into(), skew: None }
    }
}

/// Checks one device now and stores the result, outside the schedule. Used
/// right after a device is added or its settings change, so the operator
/// sees online, offline or "password rejected" within seconds instead of
/// at the next pass (which, after failures, can be minutes away). A device
/// that comes online without channels then imports them, as in a pass.
pub fn check_soon(core: Arc<Core>, device_id: i64) {
    tokio::spawn(async move {
        let Ok(d) = repo::get_device(&core.db, device_id).await else { return };
        if !d.enabled {
            return;
        }
        let outcome = check(&core, &d).await;
        if let Err(e) = apply(&core, &d, &outcome).await {
            tracing::error!(device_id, error = %e, "storing device status failed");
        }
    });
}

/// Stores an outcome and raises events on changes.
async fn apply(core: &Arc<Core>, device: &Device, outcome: &Outcome) -> AppResult<()> {
    let previous = repo::set_device_status(&core.db, device.id, outcome.status, &outcome.detail).await?;
    if previous.is_some() || device.status_detail != outcome.detail {
        core.publish_status("device", device.id, device.id, outcome.status, &outcome.detail);
        tracing::info!(
            device_id = device.id,
            host = %device.host,
            from = %device.status,
            to = outcome.status,
            detail = %outcome.detail,
            "device status changed"
        );
    }
    if let Some(skew) = outcome.skew {
        repo::set_device_clock(&core.db, device.id, Some(skew)).await?;
        let was_ok = device.clock_skew_secs.is_none_or(|s| s.abs() < SKEW_WARN_SECS);
        if skew.abs() >= SKEW_WARN_SECS && was_ok {
            record(
                core,
                device,
                kind::CLOCK_SKEW,
                "warning",
                format!("{}: device clock is {} this computer", device.name, crate::api::devices::describe_skew(skew)),
                serde_json::json!({ "skew_secs": skew }),
            )
            .await;
        }
    }
    let Some(previous) = previous else { return Ok(()) };
    let event = match (previous.as_str(), outcome.status) {
        (_, "offline") => {
            Some((kind::DEVICE_OFFLINE, "critical", format!("{} is offline: {}", device.name, outcome.detail)))
        }
        (_, "auth_failed") => Some((
            kind::DEVICE_AUTH_FAILED,
            "critical",
            format!("{}: the device rejected the user name or password", device.name),
        )),
        ("offline" | "error" | "auth_failed", "online") => {
            Some((kind::DEVICE_ONLINE, "info", format!("{} is back online", device.name)))
        }
        _ => None,
    };
    if let Some((kind, severity, message)) = event {
        record(core, device, kind, severity, message, serde_json::json!({ "host": device.host })).await;
    }
    // A device that comes online without channels gets them now.
    if outcome.status == "online"
        && previous != "online"
        && device.channel_count == 0
        && crate::api::devices::imports_channels(&device.driver)
    {
        let (core, id) = (core.clone(), device.id);
        tokio::spawn(async move {
            let _ = crate::api::devices::import_from_device(&core, id).await;
        });
    }
    Ok(())
}

async fn record(
    core: &Core,
    device: &Device,
    kind: &'static str,
    severity: &'static str,
    message: String,
    details: serde_json::Value,
) {
    core.events
        .record_logged(NewEvent {
            kind,
            severity,
            source: "system",
            device_id: Some(device.id),
            channel_id: None,
            message,
            details,
        })
        .await;
}

/// Checks every enabled device that is due, in parallel, and updates the
/// states. Returns how many devices were checked.
pub async fn pass(core: &Arc<Core>, states: &mut States) -> AppResult<usize> {
    let devices = repo::list_devices(&core.db).await?;
    states.retain(|id, _| devices.iter().any(|d| d.id == *id && d.enabled));
    let interval =
        Duration::from_secs(settings::get_i64(&core.db, settings::HEALTH_INTERVAL).await.unwrap_or(30).max(10) as u64);
    let now = Instant::now();
    let due: Vec<Device> = devices.into_iter().filter(|d| d.enabled && is_due(states.get(&d.id), d, now)).collect();
    let checked = due.len();
    let limiter = Arc::new(Semaphore::new(CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    for d in due {
        let (core, limiter) = (core.clone(), limiter.clone());
        let presence_due = camera_presence_due(&core, states.get(&d.id), &d, now);
        tasks.spawn(async move {
            let _permit = limiter.acquire_owned().await;
            let signed_in_before = last_signed_in(&d);
            let outcome = check(&core, &d).await;
            if let Err(e) = apply(&core, &d, &outcome).await {
                tracing::error!(device_id = d.id, error = %e, "storing device status failed");
            }
            // Only after a login that just worked, so it never adds to a
            // refused one. A Basic-only recorder found online by the light,
            // credential-free check has not signed in: its password is not
            // sent again just for this.
            let signed_in_now = last_signed_in(&d) != signed_in_before;
            let presence = if presence_due && signed_in_now && outcome.status == "online" {
                Some(refresh_camera_presence(&core, &d).await)
            } else {
                None
            };
            (d, outcome, presence)
        });
    }
    while let Some(joined) = tasks.join_next().await {
        let Ok((d, outcome, presence)) = joined else { continue };
        let state = states.entry(d.id).or_default();
        let now = Instant::now();
        match outcome.status {
            "online" => {
                let (import_retry_at, mut camera_state_at, mut camera_state_for) =
                    (state.import_retry_at, state.camera_state_at, state.camera_state_for.take());
                if presence.is_some() {
                    camera_state_at = Some(now + CAMERA_STATE_REFRESH);
                    camera_state_for = Some(d.updated_at.clone());
                }
                *state = DeviceState {
                    next_due: Some(now + interval),
                    import_retry_at,
                    camera_state_at,
                    camera_state_for,
                    ..Default::default()
                };
                retry_channel_import(core, &d, state, now);
                correct_kind(core, &d).await;
            }
            "auth_failed" if drivers::supports(&d.driver) => {
                state.failures += 1;
                // Read back: the settings may have changed during the check.
                let current = repo::get_device(&core.db, d.id).await.map(|x| x.updated_at).unwrap_or(d.updated_at);
                state.paused_for = Some(current);
                state.paused_at = Some(now);
                state.next_due = Some(now + interval);
            }
            _ => {
                state.failures += 1;
                state.next_due = Some(now + backoff(state.failures).min(interval.max(BACKOFF_MAX)));
            }
        }
    }
    Ok(checked)
}

/// True when a Dahua recorder that has channels should be asked which of
/// them have a camera: on its first healthy check after start or after its
/// settings changed, then every [`CAMERA_STATE_REFRESH`]; never once it
/// refused the request or showed it does not offer it (`Core::camera_state_skipped`).
fn camera_presence_due(core: &Core, state: Option<&DeviceState>, d: &Device, now: Instant) -> bool {
    if d.driver != "dahua" || d.channel_count == 0 {
        return false;
    }
    if core.camera_state_skipped.lock().map(|s| s.contains(&d.id)).unwrap_or(true) {
        return false;
    }
    match state {
        Some(s) if s.camera_state_for.as_deref() != Some(d.updated_at.as_str()) => true,
        Some(s) => s.camera_state_at.is_none_or(|t| t <= now),
        None => true,
    }
}

/// Reads which channels have a camera behind them and stores the marks
/// ([`crate::api::devices::read_camera_presence`]), one read-only request,
/// serialised with channel imports so an older reading never overwrites a
/// newer one.
pub async fn refresh_camera_presence(core: &Core, d: &Device) -> AppResult<()> {
    let _serial = core.import_lock.lock().await;
    crate::api::devices::read_camera_presence(core, d.id).await
}

/// An online device with no channels imports them again, at most every
/// [`CHANNEL_IMPORT_RETRY`]. `apply` imports on the change to online; this
/// covers a device that was already stored as online when the application
/// started, and an import that failed. (On 17 Nov 2026 five recorders sat
/// online with 0 channels until someone pressed "Re-read channels".)
fn retry_channel_import(core: &Arc<Core>, d: &Device, state: &mut DeviceState, now: Instant) {
    if d.channel_count > 0 || !crate::api::devices::imports_channels(&d.driver) {
        state.import_retry_at = None;
        return;
    }
    match state.import_retry_at {
        Some(t) if t > now => {}
        // Just came online: `apply` has started an import already.
        None if d.status != "online" => state.import_retry_at = Some(now + CHANNEL_IMPORT_RETRY),
        _ => {
            state.import_retry_at = Some(now + CHANNEL_IMPORT_RETRY);
            tracing::info!(device_id = d.id, host = %d.host, "online without channels; importing channels");
            let (core, id) = (core.clone(), d.id);
            tokio::spawn(async move {
                let _ = crate::api::devices::import_from_device(&core, id).await;
            });
        }
    }
}

/// Sets the device type from the stored model name when they disagree, so
/// recorders added before the type was read correctly (every SmartPSS
/// import was stored as "nvr") show DVR / Hybrid DVR without a re-import.
async fn correct_kind(core: &Arc<Core>, d: &Device) {
    let kind = match d.driver.as_str() {
        "dahua" => crate::devices::vendor_import::dahua_kind_from_model(&d.model),
        "hikvision" => drivers::hikvision_kind_from_model(&d.model),
        _ => None,
    };
    if let Some(kind) = kind.filter(|k| *k != d.kind) {
        if repo::set_device_kind(&core.db, d.id, kind).await.is_ok() {
            tracing::info!(device_id = d.id, host = %d.host, from = %d.kind, to = kind, "device type corrected from its model");
        }
    }
}

/// Runs the supervisor for the life of the application.
pub async fn run(core: std::sync::Weak<Core>) {
    // Let the application finish starting before the first pass.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut states = States::new();
    loop {
        let Some(core) = core.upgrade() else { return };
        if let Err(e) = pass(&core, &mut states).await {
            tracing::error!(error = %e, "device supervisor pass failed");
        }
        drop(core);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::drivers::http::testserver;
    use crate::devices::model::DeviceInput;

    #[test]
    fn backoff_grows_and_is_capped() {
        let within = |d: Duration, base: u64| {
            let s = d.as_secs_f64();
            s >= base as f64 * 0.79 && s <= base as f64 * 1.21
        };
        assert!(within(backoff(1), 5));
        assert!(within(backoff(2), 10));
        assert!(within(backoff(4), 40));
        assert!(within(backoff(30), 300), "capped at 5 minutes");
    }

    #[test]
    fn errors_map_to_actionable_reasons() {
        assert_eq!(outcome_for_error(&AppError::DeviceAuth).status, "auth_failed");
        assert_eq!(outcome_for_error(&AppError::Timeout("x".into())).detail, "no response (timed out)");
        let refused = outcome_for_error(&AppError::Device("could not connect to the device".into()));
        assert_eq!(
            (refused.status, refused.detail.as_str()),
            ("offline", "unreachable: connection refused or no route")
        );
        assert_eq!(outcome_for_error(&AppError::Device("HTTP 500".into())).status, "error");
    }

    async fn core() -> (Arc<Core>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory().await.unwrap();
        let core = Core::start_with_db(db, crate::app::AppPaths::new(dir.path())).await.unwrap();
        (core, dir)
    }

    fn dahua(port: u16) -> DeviceInput {
        DeviceInput {
            name: "XVR .68".into(),
            kind: "hybrid_dvr".into(),
            driver: "dahua".into(),
            host: "127.0.0.1".into(),
            http_port: port as i64,
            rtsp_port: 554,
            use_https: false,
            username: "viewer".into(),
            password: Some("pw-1".into()),
            rtsp_transport: "tcp".into(),
            group_id: None,
            enabled: true,
            notes: String::new(),
            manufacturer: String::new(),
            model: String::new(),
        }
    }

    #[tokio::test]
    async fn healthy_device_is_online_with_its_clock_and_not_rechecked_early() {
        let (core, _dir) = core().await;
        let (port, hits) = testserver::start_counted(
            vec![("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2000-01-01 00:00:00\r\n")],
            Some("Login to X"),
        )
        .await;
        let d = repo::create_device(&core.db, dahua(port)).await.unwrap();
        // It already has its channels, so coming online imports nothing.
        repo::create_channel(
            &core.db,
            d.id,
            crate::devices::model::ChannelInput {
                channel_number: 1,
                name: "Gate".into(),
                enabled: true,
                main_stream_url: "rtsp://127.0.0.1:554/cam/realmonitor?channel=1&subtype=0".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut states = States::new();
        assert_eq!(pass(&core, &mut states).await.unwrap(), 1);
        let dev = repo::get_device(&core.db, d.id).await.unwrap();
        assert_eq!(dev.status, "online");
        assert!(dev.clock_skew_secs.unwrap() < -3600);
        let events = core.events.list(&Default::default(), None).await.unwrap();
        assert_eq!(events.iter().filter(|e| e.kind == kind::CLOCK_SKEW).count(), 1);

        // Not due again until the interval passes.
        let before = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(pass(&core, &mut states).await.unwrap(), 0);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), before);
    }

    /// .63 on 17 Nov 2026: a recorder that offers only Basic login got the
    /// password base64-encoded on the wire at every health check.
    #[tokio::test]
    async fn basic_only_device_is_signed_in_to_every_15_minutes_only() {
        let (core, _dir) = core().await;
        let (port, hits) = testserver::start_counted(
            vec![("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 12:00:00\r\n")],
            Some("basic:Device_CGI"),
        )
        .await;
        let mut input = dahua(port);
        input.username = "admin".into();
        input.password = Some("pw".into());
        // Disabled, so the background supervisor (first pass after 3 s, and
        // a loaded test run can take longer) never adds its own requests.
        input.enabled = false;
        let d = repo::create_device(&core.db, input).await.unwrap();
        let first = check(&core, &d).await;
        assert_eq!(first.status, "online", "{}", first.detail);
        let signed_in = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert!(signed_in >= 2, "challenge and Basic request");

        // Not online yet (stored status): always the full, signed-in check.
        check(&core, &d).await;
        let before = signed_in;
        let signed_in = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert!(signed_in > before, "signed in again while not online");

        repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
        let d = repo::get_device(&core.db, d.id).await.unwrap();
        for _ in 0..3 {
            assert_eq!(check(&core, &d).await.status, "online");
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), signed_in, "no request (no password) in between");

        // Due again after the period.
        note_signed_in_check(&d, Instant::now() - BASIC_SIGNED_IN_EVERY);
        assert_eq!(check(&core, &d).await.status, "online");
        assert!(hits.load(std::sync::atomic::Ordering::SeqCst) > signed_in);
    }

    async fn with_channel(
        core: &Core,
        routes: Vec<(&'static str, u16, &'static str)>,
    ) -> (Device, Arc<std::sync::Mutex<Vec<String>>>) {
        let (port, _, log) = testserver::start_recorded(routes, Some("Login to X")).await;
        let d = repo::create_device(&core.db, dahua(port)).await.unwrap();
        repo::create_channel(
            &core.db,
            d.id,
            crate::devices::model::ChannelInput {
                channel_number: 1,
                name: "MBA Director Office".into(),
                enabled: true,
                main_stream_url: "rtsp://127.0.0.1:554/cam/realmonitor?channel=1&subtype=0".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (d, log)
    }

    fn camera_state_requests(log: &std::sync::Mutex<Vec<String>>) -> usize {
        log.lock().unwrap().iter().filter(|r| r.contains("getCameraState")).count()
    }

    #[tokio::test]
    async fn empty_slot_is_marked_by_the_health_pass_then_read_only_every_refresh() {
        let (core, _dir) = core().await;
        let (d, log) = with_channel(
            &core,
            vec![
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 12:00:00\r\n"),
                (
                    crate::devices::drivers::dahua::CAMERA_STATE_PATH,
                    200,
                    "states[0].channel=0\r\nstates[0].connectionState=Empty\r\n",
                ),
            ],
        )
        .await;
        let mut states = States::new();
        pass(&core, &mut states).await.unwrap();
        assert!(
            repo::get_channel(&core.db, repo::list_channels(&core.db, Some(d.id)).await.unwrap()[0].id)
                .await
                .unwrap()
                .no_camera
        );
        // Digest: the challenge and the signed request.
        let one_read = camera_state_requests(&log);
        assert!((1..=2).contains(&one_read));

        // Due again for health, but not for the camera state.
        states.get_mut(&d.id).unwrap().next_due = Some(Instant::now());
        pass(&core, &mut states).await.unwrap();
        assert_eq!(camera_state_requests(&log), one_read);
        // Once the refresh time has come, it is read again.
        let s = states.get_mut(&d.id).unwrap();
        s.next_due = Some(Instant::now());
        s.camera_state_at = Some(Instant::now());
        pass(&core, &mut states).await.unwrap();
        assert_eq!(camera_state_requests(&log), 2 * one_read);
    }

    #[tokio::test]
    async fn refused_camera_state_is_not_asked_again() {
        let (core, _dir) = core().await;
        let (d, log) = with_channel(
            &core,
            vec![
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 12:00:00\r\n"),
                (
                    crate::devices::drivers::dahua::CAMERA_STATE_PATH,
                    200,
                    "Error\r\nErrorID=0, Detail=Invalid Authority!\r\n",
                ),
            ],
        )
        .await;
        let mut states = States::new();
        pass(&core, &mut states).await.unwrap();
        let one_read = camera_state_requests(&log);
        assert!((1..=2).contains(&one_read));
        assert_eq!(repo::get_device(&core.db, d.id).await.unwrap().status, "online", "the device itself is fine");
        let s = states.get_mut(&d.id).unwrap();
        s.next_due = Some(Instant::now());
        s.camera_state_at = Some(Instant::now());
        pass(&core, &mut states).await.unwrap();
        assert_eq!(camera_state_requests(&log), one_read, "one refusal, never repeated");
    }

    #[tokio::test]
    async fn rejected_password_pauses_logins_until_settings_change() {
        let (core, _dir) = core().await;
        let (port, hits) = testserver::start_counted(vec![], Some("reject")).await;
        let d = repo::create_device(&core.db, dahua(port)).await.unwrap();
        let mut states = States::new();
        pass(&core, &mut states).await.unwrap();
        let dev = repo::get_device(&core.db, d.id).await.unwrap();
        assert_eq!(dev.status, "auth_failed");
        assert!(dev.status_detail.contains("logins paused"));
        let events = core.events.list(&Default::default(), None).await.unwrap();
        assert!(events.iter().any(|e| e.kind == kind::DEVICE_AUTH_FAILED));

        // Even when due, no further login is attempted.
        states.get_mut(&d.id).unwrap().next_due = Some(Instant::now());
        let before = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(pass(&core, &mut states).await.unwrap(), 0);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), before, "no request reached the device");

        // Changing the device's settings (a new password) resumes checks.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut input = dahua(port);
        input.password = Some("pw-2".into());
        repo::update_device(&core.db, d.id, input).await.unwrap();
        assert_eq!(pass(&core, &mut states).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn paused_device_gets_one_retry_after_a_lockout_period() {
        let (core, _dir) = core().await;
        let (port, hits) = testserver::start_counted(vec![], Some("reject")).await;
        let d = repo::create_device(&core.db, dahua(port)).await.unwrap();
        let mut states = States::new();
        pass(&core, &mut states).await.unwrap();
        assert_eq!(repo::get_device(&core.db, d.id).await.unwrap().status, "auth_failed");

        // Still inside the lockout period: nothing is sent.
        states.get_mut(&d.id).unwrap().next_due = Some(Instant::now());
        assert_eq!(pass(&core, &mut states).await.unwrap(), 0);

        // After the period, exactly one more check, which pauses again.
        let long_ago = Instant::now().checked_sub(AUTH_RETRY_AFTER + Duration::from_secs(60)).unwrap();
        states.get_mut(&d.id).unwrap().paused_at = Some(long_ago);
        let before = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(pass(&core, &mut states).await.unwrap(), 1);
        assert!(hits.load(std::sync::atomic::Ordering::SeqCst) > before, "the retry reached the device");
        assert_eq!(pass(&core, &mut states).await.unwrap(), 0, "paused again for another period");
    }

    #[tokio::test]
    async fn generic_rtsp_device_that_is_a_dahua_recorder_says_so() {
        let (core, _dir) = core().await;
        // One port answers like a Dahua recorder: RTSP open and the CGI challenging.
        let port = testserver::start(vec![], Some("Login to 9Z0000SIMA00005")).await;
        let mut input = dahua(port);
        input.driver = "rtsp".into();
        input.rtsp_port = port as i64;
        let d = repo::create_device(&core.db, input).await.unwrap();
        let o = check(&core, &repo::get_device(&core.db, d.id).await.unwrap()).await;
        assert_eq!(o.status, "online");
        assert!(o.detail.contains("set Integration to Dahua"), "{}", o.detail);
    }

    #[tokio::test]
    async fn stored_type_is_corrected_from_the_model_name() {
        let (core, _dir) = core().await;
        let port = testserver::start(
            vec![("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 12:00:00\r\n")],
            Some("Login to 9Z0000SIMA00004"),
        )
        .await;
        // As imported from SmartPSS before the fix: "nvr", but the model says XVR.
        let mut input = dahua(port);
        input.kind = "nvr".into();
        let d = repo::create_device(&core.db, input).await.unwrap();
        repo::set_device_identity(&core.db, d.id, "Dahua", "DH-XVR4B16", "", "9Z0000SIMA00004").await.unwrap();
        let mut states = States::new();
        pass(&core, &mut states).await.unwrap();
        assert_eq!(repo::get_device(&core.db, d.id).await.unwrap().kind, "hybrid_dvr");
    }

    #[tokio::test]
    async fn device_already_online_without_channels_imports_them() {
        let (core, _dir) = core().await;
        let routes = vec![
            ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-17 10:50:39\r\n"),
            ("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=DH-XVR5108HS\r\n"),
            ("/cgi-bin/magicBox.cgi?action=getDeviceClass", 200, "class=HCVR\r\n"),
            (
                "/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle",
                200,
                "table.ChannelTitle[0].Name=CB IV Hall Front Area\r\ntable.ChannelTitle[1].Name=CB IV Hall\r\n",
            ),
        ];
        let port = testserver::start(routes, Some("Login to 9Z0000SIMA00002")).await;
        // Imported from SmartPSS, so stored as "nvr" until the device says otherwise.
        let mut input = dahua(port);
        input.kind = "nvr".into();
        let d = repo::create_device(&core.db, input).await.unwrap();
        // As after a restart: stored online, no channels (.70 on 17 Nov).
        repo::set_device_status(&core.db, d.id, "online", "").await.unwrap();
        let mut states = States::new();
        pass(&core, &mut states).await.unwrap();
        let mut channels = Vec::new();
        for _ in 0..100 {
            channels = repo::list_channels(&core.db, Some(d.id)).await.unwrap();
            if !channels.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(channels.len(), 2, "channels imported without a status change");
        assert!(states[&d.id].import_retry_at.is_some(), "the next attempt is rate-limited");
        let dev = repo::get_device(&core.db, d.id).await.unwrap();
        assert_eq!(dev.kind, "hybrid_dvr", "class=HCVR sets the kind (F1)");
    }

    #[tokio::test]
    async fn unreachable_device_backs_off_and_comes_back_with_its_channels() {
        let (core, _dir) = core().await;
        // A port with nothing listening.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let d = repo::create_device(&core.db, dahua(port)).await.unwrap();
        let mut states = States::new();
        let mut live = core.status_updates.subscribe();
        pass(&core, &mut states).await.unwrap();
        let dev = repo::get_device(&core.db, d.id).await.unwrap();
        assert_eq!(dev.status, "offline");
        assert_eq!(dev.status_detail, "unreachable: connection refused or no route");
        // The change is pushed live (the dashboard shows it without polling).
        let update = live.try_recv().expect("a live status update");
        assert_eq!((update.kind, update.id, update.status.as_str()), ("device", d.id, "offline"));
        assert_eq!(update.detail, "unreachable: connection refused or no route");
        let wait = states[&d.id].next_due.unwrap() - Instant::now();
        assert!(wait <= Duration::from_secs(7), "first retry after about 5 s, not the full interval");

        // The recorder comes back (here: at a new port), with channels.
        let routes = vec![
            ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2026-11-16 18:00:00\r\n"),
            ("/cgi-bin/magicBox.cgi?action=getDeviceType", 200, "type=DH-XVR5216AN-4KL-X\r\n"),
            (
                "/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle",
                200,
                "table.ChannelTitle[0].Name=Gate\r\n",
            ),
        ];
        let new_port = testserver::start(routes, Some("Login to X")).await;
        let mut input = dahua(new_port);
        input.password = None;
        repo::update_device(&core.db, d.id, input).await.unwrap();
        states.get_mut(&d.id).unwrap().next_due = Some(Instant::now());
        pass(&core, &mut states).await.unwrap();
        assert_eq!(repo::get_device(&core.db, d.id).await.unwrap().status, "online");
        let mut channels = Vec::new();
        for _ in 0..100 {
            channels = repo::list_channels(&core.db, Some(d.id)).await.unwrap();
            if !channels.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(channels.len(), 1, "channels imported once the device came online");
        let events = core.events.list(&Default::default(), None).await.unwrap();
        assert!(events.iter().any(|e| e.kind == kind::DEVICE_ONLINE));
    }
}
