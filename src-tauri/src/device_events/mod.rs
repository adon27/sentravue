//! Live alarms from Dahua and Hikvision recorders.
//!
//! One long-lived subscription per enabled Dahua or Hikvision device, as
//! SmartPSS and iVMS-4200 keep:
//!
//! - Dahua: `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]&heartbeat=5`.
//! - Hikvision: `GET /ISAPI/Event/notification/alertStream`.
//!
//! Alarms (motion, video loss, tampering, alarm inputs, disk, network and
//! smart events) are mapped to the event kinds in [`crate::events::kind`]
//! and recorded through the event engine, which forwards them to the
//! window. Each alarm is tied to the device and, when it concerns a camera,
//! to the Sentravue channel with the same `channel_number`. Repeats of the
//! same alarm on the same channel within a few seconds are folded into
//! one event; the end of a condition (Stop / inactive) is not recorded.
//!
//! A dropped stream is reopened with backoff (5 s doubling to 5 min). Older
//! Dahua firmware (V3.2xx) ignores `heartbeat=5` and sends nothing until
//! an alarm, so a Dahua stream is held to the 30 s heartbeat rule only once
//! it has sent a heartbeat; until then it may stay quiet for 15 min. Each
//! reopen is a login, so a recorder that offers only Basic login (password
//! sent base64-encoded) is reopened no more than every 15 min. No
//! connection is attempted while the device's status is `auth_failed`, and
//! a subscription the recorder refuses (401) stops until the device's
//! settings change: recorders lock an account after a few failed logins.
//!
//! The device list is re-read every 10 s, so subscriptions follow devices
//! being added, edited, disabled or deleted, and the
//! `events.device_alarms` setting.

pub mod parse;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::app::Core;
use crate::db::{now, Db};
use crate::devices::drivers::http::DeviceHttp;
use crate::devices::model::Device;
use crate::devices::{drivers, repo};
use crate::error::{AppError, AppResult};
use crate::events::{kind, EventEngine, NewEvent};
use crate::settings;

pub const DAHUA_PATH: &str = "/cgi-bin/eventManager.cgi?action=attach&codes=[All]&heartbeat=5";
/// The same subscription without the heartbeat parameter, tried after a
/// recorder answers the full form with HTTP 400.
pub const DAHUA_PATH_PLAIN: &str = "/cgi-bin/eventManager.cgi?action=attach&codes=[All]";
pub const HIKVISION_PATH: &str = "/ISAPI/Event/notification/alertStream";

/// Timings, adjustable for tests.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    pub connect_timeout: Duration,
    /// Wait for the response headers.
    pub header_timeout: Duration,
    /// Silence after which a Dahua stream (heartbeat every 5 s) is dead.
    pub idle_dahua: Duration,
    /// Silence allowed on a Dahua stream that has not sent a heartbeat
    /// (older firmware sends nothing between alarms).
    pub idle_quiet: Duration,
    /// Least delay before reopening the stream of a recorder that offers
    /// only Basic login.
    pub basic_only_floor: Duration,
    /// Silence after which a Hikvision stream is dead. Firmware V4.30
    /// sends a heartbeat every few seconds; others may be quieter.
    pub idle_hikvision: Duration,
    /// Repeats of one alarm within this time are one event.
    pub dedup_window: Duration,
    /// A stream that ran this long resets the backoff.
    pub healthy_after: Duration,
    /// How often a paused subscription looks at the device status again.
    pub pause_poll: Duration,
    /// How often the device list is re-read.
    pub sync_interval: Duration,
    /// Delay before the first sync, so the health supervisor has had a
    /// pass (and marked devices with rejected passwords) first.
    pub start_delay: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            backoff_base: Duration::from_secs(5),
            backoff_max: Duration::from_secs(300),
            connect_timeout: Duration::from_secs(5),
            header_timeout: Duration::from_secs(10),
            idle_dahua: Duration::from_secs(30),
            idle_quiet: Duration::from_secs(15 * 60),
            basic_only_floor: Duration::from_secs(15 * 60),
            idle_hikvision: Duration::from_secs(120),
            dedup_window: Duration::from_secs(10),
            healthy_after: Duration::from_secs(60),
            pause_poll: Duration::from_secs(10),
            sync_interval: Duration::from_secs(10),
            start_delay: Duration::from_secs(15),
        }
    }
}

/// What a subscription is doing, for diagnostics.
#[derive(Debug, Clone, Serialize)]
pub struct SubscriptionStatus {
    pub device_id: i64,
    /// `connecting`, `connected`, `waiting` (backoff after a drop) or
    /// `paused` (credentials rejected; no logins until settings change).
    pub state: &'static str,
    pub detail: String,
    pub since: String,
    /// Alarms recorded since the subscription started.
    pub events: u64,
}

type StatusMap = Arc<Mutex<HashMap<i64, SubscriptionStatus>>>;

struct Subscription {
    /// Device settings the task was started with; a change restarts it.
    fingerprint: String,
    task: tokio::task::JoinHandle<()>,
}

/// Owner of all subscriptions (one per device).
pub struct DeviceEvents {
    subs: Mutex<HashMap<i64, Subscription>>,
    status: StatusMap,
    stopped: AtomicBool,
    timing: Mutex<Timing>,
}

impl Default for DeviceEvents {
    fn default() -> Self {
        DeviceEvents {
            subs: Mutex::new(HashMap::new()),
            status: Arc::new(Mutex::new(HashMap::new())),
            stopped: AtomicBool::new(false),
            timing: Mutex::new(Timing::default()),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn fingerprint(d: &Device) -> String {
    format!("{}|{}|{}", d.driver, d.enabled, d.updated_at)
}

impl DeviceEvents {
    pub fn timing(&self) -> Timing {
        *lock(&self.timing)
    }

    /// Replaces the timings for subscriptions started from now on.
    pub fn set_timing(&self, timing: Timing) {
        *lock(&self.timing) = timing;
    }

    /// Current state of every subscription.
    pub fn statuses(&self) -> Vec<SubscriptionStatus> {
        let mut out: Vec<_> = lock(&self.status).values().cloned().collect();
        out.sort_by_key(|s| s.device_id);
        out
    }

    pub fn status_of(&self, device_id: i64) -> Option<SubscriptionStatus> {
        lock(&self.status).get(&device_id).cloned()
    }

    /// Starts, restarts and stops subscriptions to match the device list
    /// and the setting. Returns the number of running subscriptions.
    pub async fn sync(&self, core: &Arc<Core>) -> AppResult<usize> {
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(0);
        }
        let enabled = settings::get(&core.db, settings::DEVICE_ALARMS).await? == "true";
        let wanted: HashMap<i64, String> = if enabled {
            repo::list_devices(&core.db)
                .await?
                .iter()
                .filter(|d| d.enabled && drivers::supports(&d.driver))
                .map(|d| (d.id, fingerprint(d)))
                .collect()
        } else {
            HashMap::new()
        };
        let timing = self.timing();
        let mut subs = lock(&self.subs);
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(0);
        }
        subs.retain(|id, sub| {
            let keep = wanted.get(id) == Some(&sub.fingerprint);
            if !keep {
                sub.task.abort();
                lock(&self.status).remove(id);
                tracing::info!(device_id = id, "alarm subscription stopped");
            }
            keep
        });
        for (id, fp) in wanted {
            if subs.contains_key(&id) {
                continue;
            }
            let task = tokio::spawn(run_device_restarting(Arc::downgrade(core), id, timing, self.status.clone()));
            subs.insert(id, Subscription { fingerprint: fp, task });
        }
        Ok(subs.len())
    }

    /// Stops every subscription for good (application shutdown).
    pub fn stop_all(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        for (_, sub) in lock(&self.subs).drain() {
            sub.task.abort();
        }
        lock(&self.status).clear();
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Keeps subscriptions in step with the device list for the life of the
/// application.
pub async fn run(core: Weak<Core>) {
    let Some(first) = core.upgrade() else { return };
    let timing = first.device_events.timing();
    drop(first);
    tokio::time::sleep(timing.start_delay).await;
    loop {
        let Some(core) = core.upgrade() else { return };
        if core.device_events.is_stopped() {
            return;
        }
        if let Err(e) = core.device_events.sync(&core).await {
            tracing::error!(error = %e, "alarm subscription sync failed");
        }
        let interval = core.device_events.timing().sync_interval;
        drop(core);
        tokio::time::sleep(interval).await;
    }
}

/// Delay before reconnecting after `failures` consecutive failures, ±20 %.
pub fn backoff(timing: &Timing, failures: u32) -> Duration {
    let exp = timing.backoff_base.saturating_mul(1u32 << failures.saturating_sub(1).min(10));
    let base = exp.min(timing.backoff_max);
    let mut r = [0u8; 2];
    crate::util::fill_random(&mut r);
    let jitter = (u16::from_le_bytes(r) as f64 / u16::MAX as f64) * 0.4 + 0.8;
    base.mul_f64(jitter)
}

/// Delay before reopening a stream: the backoff, and for a recorder that
/// offers only Basic login at least [`Timing::basic_only_floor`].
pub fn reconnect_delay(timing: &Timing, failures: u32, basic_only: bool) -> Duration {
    let delay = backoff(timing, failures);
    if basic_only {
        delay.max(timing.basic_only_floor)
    } else {
        delay
    }
}

fn set_status(status: &StatusMap, device_id: i64, state: &'static str, detail: impl Into<String>) {
    let mut map = lock(status);
    let entry = map.entry(device_id).or_insert_with(|| SubscriptionStatus {
        device_id,
        state,
        detail: String::new(),
        since: now(),
        events: 0,
    });
    if entry.state != state {
        entry.since = now();
    }
    entry.state = state;
    entry.detail = detail.into();
}

/// Runs [`run_device`], starting it again after a panic (in the HTTP or XML
/// libraries, say), so one bad reply cannot end a recorder's alarms for the
/// rest of the run. A normal return (device gone, login refused) is final:
/// restarting then would retry a refused login and risk an account lockout.
async fn run_device_restarting(core: Weak<Core>, device_id: i64, timing: Timing, status: StatusMap) {
    use futures_util::FutureExt;
    let mut panics = 0u32;
    loop {
        let run = std::panic::AssertUnwindSafe(run_device(core.clone(), device_id, timing, status.clone()))
            .catch_unwind()
            .await;
        if run.is_ok() {
            return;
        }
        panics += 1;
        tracing::error!(device_id, panics, "alarm subscription panicked; restarting it");
        set_status(&status, device_id, "waiting", "internal error; restarting");
        tokio::time::sleep(timing.backoff_max.min(timing.backoff_base.saturating_mul(panics))).await;
    }
}

/// The subscription loop for one device. Ends when the device is gone or
/// disabled, or when the recorder refuses the login (the manager starts a
/// new one when the device's settings change).
async fn run_device(core: Weak<Core>, device_id: i64, timing: Timing, status: StatusMap) {
    let mut failures = 0u32;
    let mut dedup = Dedup::new(timing.dedup_window);
    // Dahua: request without the heartbeat parameter (after a 400).
    let mut plain = false;
    loop {
        let Some(c) = core.upgrade() else { return };
        let (db, events) = (c.db.clone(), c.events.clone());
        drop(c);
        let device = match repo::get_device(&db, device_id).await {
            Ok(d) if d.enabled && drivers::supports(&d.driver) => d,
            Ok(_) => return,
            Err(AppError::NotFound(_)) => return,
            Err(e) => {
                tracing::warn!(device_id, error = %e, "alarm subscription could not read the device");
                tokio::time::sleep(timing.pause_poll).await;
                continue;
            }
        };
        if device.status == "auth_failed" {
            set_status(
                &status,
                device_id,
                "paused",
                "the device rejected the user name or password; alarms resume when its settings are changed",
            );
            tokio::time::sleep(timing.pause_poll).await;
            continue;
        }
        set_status(&status, device_id, "connecting", "");
        let started = Instant::now();
        let ctx = Ctx { db: &db, events: &events, device: &device, status: &status };
        let err = match subscribe(&ctx, &timing, &mut dedup, &mut plain).await {
            Ok(never) => match never {},
            Err(e) => e,
        };
        if matches!(err, AppError::DeviceAuth) {
            tracing::warn!(device_id, host = %device.host, "recorder refused the alarm subscription");
            set_status(
                &status,
                device_id,
                "paused",
                "the recorder refused the alarm subscription (user name, password or the account's rights); \
                 alarms resume when the device settings are changed",
            );
            events
                .record_logged(NewEvent {
                    kind: kind::ALARM_SUBSCRIPTION_REFUSED,
                    severity: "warning",
                    source: "device",
                    device_id: Some(device_id),
                    channel_id: None,
                    message: format!(
                        "{}: the recorder refused the alarm subscription; its alarms are not received until \
                         the device's user name or password is corrected",
                        device.name
                    ),
                    details: serde_json::json!({ "host": device.host }),
                })
                .await;
            return;
        }
        failures = if started.elapsed() >= timing.healthy_after { 1 } else { failures + 1 };
        let basic_only = repo::credentials(&db, device_id)
            .await
            .map(|c| crate::devices::drivers::http::offers_only_basic(&c))
            .unwrap_or(false);
        let delay = reconnect_delay(&timing, failures, basic_only);
        tracing::info!(
            device_id,
            host = %device.host,
            error = %err,
            retry_in_secs = delay.as_secs(),
            "alarm stream ended; reconnecting later"
        );
        set_status(&status, device_id, "waiting", format!("{err}; retrying in {} s", delay.as_secs()));
        tokio::time::sleep(delay).await;
    }
}

enum Never {}

struct Ctx<'a> {
    db: &'a Db,
    events: &'a Arc<EventEngine>,
    device: &'a Device,
    status: &'a StatusMap,
}

/// Opens the stream and records alarms until it fails.
async fn subscribe(ctx: &Ctx<'_>, timing: &Timing, dedup: &mut Dedup, plain: &mut bool) -> AppResult<Never> {
    let device = ctx.device;
    let creds = repo::credentials(ctx.db, device.id).await?;
    let (path, idle) = match device.driver.as_str() {
        "dahua" if *plain => (DAHUA_PATH_PLAIN, timing.idle_dahua),
        "dahua" => (DAHUA_PATH, timing.idle_dahua),
        "hikvision" => (HIKVISION_PATH, timing.idle_hikvision),
        other => return Err(AppError::Unsupported(format!("no alarm stream for '{other}' devices"))),
    };
    let http = DeviceHttp::streaming(&creds, timing.connect_timeout)?;
    let stream = http.get_stream(path, timing.header_timeout).await?;
    if !stream.ok() {
        let status = stream.status;
        let said = stream.snippet(160).await;
        // A Dahua recorder that rejects the request (400) gets the other
        // form next time: some firmware refuses the heartbeat parameter.
        if status == 400 && device.driver == "dahua" {
            *plain = !*plain;
        }
        let said = if said.is_empty() { String::new() } else { format!(": \"{said}\"") };
        return Err(AppError::Device(format!("the recorder did not open the alarm stream (HTTP {status}){said}")));
    }
    let mut stream = stream;
    let hik = device.driver == "hikvision";
    // Older Dahua firmware never sends a heartbeat; until one arrives the
    // stream may be quiet for long stretches.
    let mut heard_heartbeat = hik;
    let mut splitter = match parse::boundary(&stream.content_type) {
        Some(b) => parse::PartSplitter::multipart(&b),
        None if hik => parse::PartSplitter::hikvision_documents(),
        None => parse::PartSplitter::multipart("myboundary"),
    };
    tracing::info!(device_id = device.id, host = %device.host, "alarm stream open");
    set_status(ctx.status, device.id, "connected", "");
    loop {
        let wait = if heard_heartbeat { idle } else { timing.idle_quiet };
        let Some(chunk) = stream.next_chunk(wait).await? else {
            return Err(AppError::Device("the recorder closed the alarm stream".into()));
        };
        for part in splitter.push(&chunk) {
            if !hik && !heard_heartbeat && parse::is_dahua_heartbeat(&part) {
                heard_heartbeat = true;
            }
            let alarms = if hik { parse::hikvision(&part).into_iter().collect() } else { parse::dahua(&part) };
            for alarm in alarms {
                handle(ctx, alarm, dedup).await;
            }
        }
    }
}

/// Folds repeats: an alarm is recorded unless the same alarm (device,
/// channel, kind) was seen, starting or ending, within the window.
struct Dedup {
    window: Duration,
    last: HashMap<(Option<i64>, &'static str), Instant>,
}

impl Dedup {
    fn new(window: Duration) -> Dedup {
        Dedup { window, last: HashMap::new() }
    }

    /// Notes an occurrence; true when it should be recorded.
    fn admit(&mut self, key: (Option<i64>, &'static str), at: Instant) -> bool {
        let recent = self.last.get(&key).is_some_and(|t| at.duration_since(*t) < self.window);
        self.last.insert(key, at);
        !recent
    }

    /// Notes the end of a condition, which also counts as "seen".
    fn touch(&mut self, key: (Option<i64>, &'static str), at: Instant) {
        if let Some(t) = self.last.get_mut(&key) {
            *t = at;
        }
    }
}

/// A Sentravue channel of the device.
async fn find_channel(db: &Db, device_id: i64, candidates: &[i64]) -> Option<(i64, String, i64)> {
    for n in candidates {
        let row: Option<(i64, String)> =
            sqlx::query_as("SELECT id, name FROM channels WHERE device_id = ? AND channel_number = ?")
                .bind(device_id)
                .bind(n)
                .fetch_optional(db)
                .await
                .ok()
                .flatten();
        if let Some((id, name)) = row {
            return Some((id, name, *n));
        }
    }
    None
}

async fn handle(ctx: &Ctx<'_>, alarm: parse::RawAlarm, dedup: &mut Dedup) {
    let device = ctx.device;
    let Some(class) = parse::classify(&device.driver, &alarm.code) else {
        tracing::debug!(device_id = device.id, code = %alarm.code, "recorder event ignored");
        return;
    };
    // For an alarm input, the number is the input, not a camera.
    let input_no = (class.kind == kind::ALARM_INPUT)
        .then(|| alarm.details["input_port"].as_i64().or(alarm.channel_candidates.first().copied()))
        .flatten();
    let key_no = if class.per_channel { alarm.channel_candidates.first().copied() } else { input_no };
    let key = (key_no, class.kind);
    let at = Instant::now();
    if !alarm.active {
        dedup.touch(key, at);
        // A camera's video coming back closes its "offline" period.
        if class.kind == kind::DEVICE_VIDEO_LOSS {
            if let Some((channel_id, _, _)) = find_channel(ctx.db, device.id, &alarm.channel_candidates).await {
                let now = crate::db::now();
                if let Err(e) = ctx.events.close_open(Some(device.id), Some(channel_id), &[class.kind], &now).await {
                    tracing::warn!(error = %e, "could not close the video loss period");
                }
            }
        }
        return;
    }
    if !dedup.admit(key, at) {
        return;
    }
    let channel =
        if class.per_channel { find_channel(ctx.db, device.id, &alarm.channel_candidates).await } else { None };
    let message = match (&channel, key_no) {
        (Some((_, name, _)), _) => format!("{} on {} ({})", class.label, name, device.name),
        (None, Some(n)) if class.per_channel => format!("{} on channel {n} of {}", class.label, device.name),
        (None, Some(n)) => format!("{} (input {n}) on {}", class.label, device.name),
        (None, None) => format!("{} on {}", class.label, device.name),
    };
    let mut details = alarm.details;
    if let Some(obj) = details.as_object_mut() {
        obj.insert(
            "channel_number".into(),
            channel.as_ref().map(|c| c.2).or(key_no.filter(|_| class.per_channel)).into(),
        );
        if let Some(n) = input_no {
            obj.insert("alarm_input".into(), n.into());
        }
    }
    ctx.events
        .record_logged(NewEvent {
            kind: class.kind,
            severity: class.severity,
            source: "device",
            device_id: Some(device.id),
            channel_id: channel.map(|c| c.0),
            message,
            details,
        })
        .await;
    if let Some(s) = lock(ctx.status).get_mut(&device.id) {
        s.events += 1;
    }
}

#[cfg(test)]
mod tests;
