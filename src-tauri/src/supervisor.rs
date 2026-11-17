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

/// What the supervisor remembers about one device between passes.
#[derive(Debug, Clone, Default)]
pub struct DeviceState {
    next_due: Option<Instant>,
    failures: u32,
    /// Set after rejected credentials: the device's `updated_at` at that
    /// time. Checks resume once the settings change.
    paused_for: Option<String>,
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
        return false;
    }
    s.next_due.is_none_or(|t| t <= now)
}

/// Checks one device without changing anything.
pub async fn check(core: &Core, device: &Device) -> Outcome {
    if drivers::supports(&device.driver) {
        let creds = match repo::credentials(&core.db, device.id).await {
            Ok(c) => c,
            Err(e) => return Outcome { status: "error", detail: e.to_string(), skew: None },
        };
        return match drivers::check(&creds).await {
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
        Outcome::online(None)
    } else {
        Outcome { status: "offline", detail: "no response on the service port".into(), skew: None }
    }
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
        tasks.spawn(async move {
            let _permit = limiter.acquire_owned().await;
            let outcome = check(&core, &d).await;
            if let Err(e) = apply(&core, &d, &outcome).await {
                tracing::error!(device_id = d.id, error = %e, "storing device status failed");
            }
            (d, outcome)
        });
    }
    while let Some(joined) = tasks.join_next().await {
        let Ok((d, outcome)) = joined else { continue };
        let state = states.entry(d.id).or_default();
        let now = Instant::now();
        match outcome.status {
            "online" => *state = DeviceState { next_due: Some(now + interval), failures: 0, paused_for: None },
            "auth_failed" if drivers::supports(&d.driver) => {
                state.failures += 1;
                // Read back: the settings may have changed during the check.
                let current = repo::get_device(&core.db, d.id).await.map(|x| x.updated_at).unwrap_or(d.updated_at);
                state.paused_for = Some(current);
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
