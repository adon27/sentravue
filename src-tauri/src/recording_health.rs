//! Recording health check: are the recorders actually recording?
//!
//! Every few minutes (setting `recording.health_interval_minutes`) each
//! enabled, online Dahua or Hikvision recorder is asked two things:
//!
//! 1. For every enabled camera channel, what it has recorded over the last
//!    `recording.health_window_minutes`, using the same recorder search as
//!    playback (`drivers::search_recordings`). A channel with nothing in
//!    that window is "not recording".
//! 2. The state of its disks (`drivers::storage_status`): missing, failed,
//!    unformatted, or full without overwriting.
//!
//! Problems become events only when they start or end (`recording_missing`
//! / `recording_restored`, `recorder_no_disk` / `recorder_disk_error` /
//! `recorder_disk_full` / `recorder_disk_ok`), so a camera that has been
//! silent all day raises one event, not one every ten minutes. The latest
//! state is kept in memory for the `recording_health` command.
//!
//! Recorders are not hammered: at most [`CONCURRENCY`] devices at a time,
//! their channels one after another (Dahua allows only a few open
//! searches), each device at most once per interval. A device that is not
//! "online" according to the supervisor is never contacted, and a device
//! that rejects the password is left alone until its settings change:
//! repeated failed logins lock the account.
//!
//! Recorders stamp files with their own clock, so "now" is shifted by the
//! device's stored clock skew before searching (as playback does).
//!
//! Behaviour against the site's real recorders is NOT verified yet: the
//! search is the one playback uses, but the disk requests come from the
//! vendors' published APIs only.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use chrono::{NaiveDateTime, Timelike};
use serde::Serialize;
use tokio::sync::Semaphore;

use crate::app::Core;
use crate::devices::drivers::{self, DiskInfo, DiskState, RecordSpan, StorageStatus};
use crate::devices::model::{Channel, Device};
use crate::devices::repo;
use crate::error::{AppError, AppResult};
use crate::events::{kind, NewEvent};
use crate::settings;

/// Devices checked at the same time.
pub const CONCURRENCY: usize = 4;
/// How often the loop looks for devices that are due.
const TICK: Duration = Duration::from_secs(30);
/// Slack for file boundaries and clocks: a file that ended within this of
/// the hour is taken as "the current hourly file is not listed yet".
pub const GRACE: chrono::Duration = chrono::Duration::minutes(2);
/// After this many consecutive "no answer" errors the rest of a device's
/// channels are skipped for this round.
const MAX_UNANSWERED: usize = 2;

const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";

fn fmt(t: NaiveDateTime) -> String {
    t.format(TIME_FORMAT).to_string()
}

// ---- decisions (pure) ----------------------------------------------------------

/// Whether a channel is recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Recording {
    Ok,
    Missing,
    /// Could not be checked (device offline, search refused...).
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelVerdict {
    pub recording: Recording,
    pub reason: String,
    /// End of the latest recording found, in the recorder's clock.
    pub last_end: Option<NaiveDateTime>,
}

/// The device-clock range to search for a check at `now_dev`: the window,
/// widened back to just before the start of the current hour so a closed
/// hourly file can be seen even when the open one is not listed.
pub fn search_range(now_dev: NaiveDateTime, window: chrono::Duration) -> (NaiveDateTime, NaiveDateTime) {
    let hour = floor_hour(now_dev);
    let from = (now_dev - window).min(hour - GRACE - GRACE);
    (from, now_dev + GRACE)
}

fn floor_hour(t: NaiveDateTime) -> NaiveDateTime {
    t.with_minute(0).and_then(|t| t.with_second(0)).and_then(|t| t.with_nanosecond(0)).unwrap_or(t)
}

/// Decides from a search result whether the channel has recorded within
/// `window` before `now_dev` (both in the recorder's clock).
///
/// - Any span ending at or after `now_dev - window` (an open file's end
///   may be "now" or a little behind) means it is recording.
/// - Dahua and Hikvision cut files at the hour, and some firmware list
///   only closed files: a latest file ending within [`GRACE`] of the start
///   of the current hour is taken as "recording into a file that is not
///   listed yet".
/// - Otherwise it is missing.
pub fn assess(spans: &[RecordSpan], now_dev: NaiveDateTime, window: chrono::Duration) -> ChannelVerdict {
    let window_start = now_dev - window;
    let last_end = spans.iter().filter(|s| s.start <= now_dev + GRACE).map(|s| s.end).max();
    let minutes = window.num_minutes();
    match last_end {
        Some(end) if end >= window_start => {
            ChannelVerdict { recording: Recording::Ok, reason: String::new(), last_end: Some(end) }
        }
        Some(end) if (end - floor_hour(now_dev)).abs() <= GRACE => ChannelVerdict {
            recording: Recording::Ok,
            reason: "the hourly file being written is not listed yet; the previous one ended on the hour".into(),
            last_end: Some(end),
        },
        Some(end) => ChannelVerdict {
            recording: Recording::Missing,
            reason: format!("nothing recorded in the last {minutes} minutes"),
            last_end: Some(end),
        },
        None => ChannelVerdict {
            recording: Recording::Missing,
            reason: format!("nothing recorded in the last {minutes} minutes"),
            last_end: None,
        },
    }
}

/// Overall disk status of a recorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskStatus {
    Ok,
    /// Full (or below the free-space threshold) and overwriting the oldest
    /// footage, as recorders normally run: fine.
    FullOverwriting,
    /// Full or below the threshold, and not known to overwrite.
    Full,
    NoDisk,
    Error,
    Unformatted,
    /// Not read, or the reply was not understood.
    Unknown,
}

impl DiskStatus {
    /// Event to raise when the recorder enters this status, `None` for
    /// healthy or unknown statuses.
    fn problem(self) -> Option<(&'static str, &'static str, &'static str)> {
        match self {
            DiskStatus::NoDisk => Some((kind::RECORDER_NO_DISK, "critical", "has no disk")),
            DiskStatus::Error => Some((kind::RECORDER_DISK_ERROR, "critical", "reports a disk error")),
            DiskStatus::Unformatted => Some((kind::RECORDER_DISK_ERROR, "critical", "has an unformatted disk")),
            DiskStatus::Full => Some((kind::RECORDER_DISK_FULL, "warning", "disk is full")),
            _ => None,
        }
    }

    fn healthy(self) -> bool {
        matches!(self, DiskStatus::Ok | DiskStatus::FullOverwriting)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskReport {
    pub status: DiskStatus,
    pub detail: String,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub free_percent: Option<f64>,
    /// Whether the recorder said it overwrites when full (`None`: not said).
    pub overwrite: Option<bool>,
    pub disks: Vec<DiskInfo>,
}

impl DiskReport {
    fn unknown(detail: String) -> DiskReport {
        DiskReport {
            status: DiskStatus::Unknown,
            detail,
            total_bytes: None,
            free_bytes: None,
            free_percent: None,
            overwrite: None,
            disks: vec![],
        }
    }
}

fn disk_list(disks: &[DiskInfo], state: DiskState) -> String {
    disks
        .iter()
        .filter(|d| d.state == state)
        .map(|d| if d.raw_state.is_empty() { d.name.clone() } else { format!("{} ({})", d.name, d.raw_state) })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Judges a storage report. `channels_ok` / `channels_missing` come from the
/// same round's recording check and settle two cases the reply alone
/// cannot: a "no disk" reply while footage is being written is a reply
/// this code misread, and a full disk while every camera records is a
/// recorder overwriting old footage (most do; few say so through the API).
pub fn judge_disks(st: &StorageStatus, warn_percent: i64, channels_ok: usize, channels_missing: usize) -> DiskReport {
    let with_size: Vec<&DiskInfo> =
        st.disks.iter().filter(|d| d.state == DiskState::Ok && d.total_bytes.is_some_and(|t| t > 0)).collect();
    let total: Option<u64> = (!with_size.is_empty()).then(|| with_size.iter().filter_map(|d| d.total_bytes).sum());
    let free: Option<u64> = (!with_size.is_empty() && with_size.iter().all(|d| d.free_bytes.is_some()))
        .then(|| with_size.iter().filter_map(|d| d.free_bytes).sum());
    let free_percent = match (total, free) {
        (Some(t), Some(f)) if t > 0 => Some((f as f64 / t as f64 * 1000.0).round() / 10.0),
        _ => None,
    };
    let mut report = DiskReport {
        status: DiskStatus::Ok,
        detail: String::new(),
        total_bytes: total,
        free_bytes: free,
        free_percent,
        overwrite: st.overwrite,
        disks: st.disks.clone(),
    };
    let set = |r: &mut DiskReport, status, detail: String| {
        r.status = status;
        r.detail = detail;
    };
    if !st.recognised {
        set(&mut report, DiskStatus::Unknown, "the recorder's storage reply was not recognised".into());
    } else if st.disks.is_empty() {
        if channels_ok > 0 {
            set(
                &mut report,
                DiskStatus::Unknown,
                "the storage reply lists no disk, but recordings are being written; reply not understood".into(),
            );
        } else {
            set(&mut report, DiskStatus::NoDisk, "the recorder reports no disk".into());
        }
    } else if st.disks.iter().any(|d| d.state == DiskState::Error) {
        set(&mut report, DiskStatus::Error, format!("disk error: {}", disk_list(&st.disks, DiskState::Error)));
    } else if st.disks.iter().any(|d| d.state == DiskState::Unformatted) {
        set(
            &mut report,
            DiskStatus::Unformatted,
            format!("unformatted disk: {}", disk_list(&st.disks, DiskState::Unformatted)),
        );
    } else if let Some(pct) = free_percent.filter(|p| warn_percent > 0 && *p < warn_percent as f64) {
        let inferred = channels_missing == 0 && channels_ok > 0;
        match st.overwrite {
            Some(true) => {
                set(&mut report, DiskStatus::FullOverwriting, format!("{pct}% free; overwriting old footage"))
            }
            None if inferred => set(
                &mut report,
                DiskStatus::FullOverwriting,
                format!("{pct}% free; every camera is still recording, so old footage is being overwritten"),
            ),
            _ => set(
                &mut report,
                DiskStatus::Full,
                format!(
                    "{pct}% free (warning below {warn_percent}%){}",
                    if st.overwrite == Some(false) { "; overwrite is turned off" } else { "" }
                ),
            ),
        }
    } else if st.disks.iter().all(|d| d.state == DiskState::Busy) {
        set(&mut report, DiskStatus::Unknown, "disks are being formatted or repaired".into());
    }
    report
}

// ---- state and transitions -----------------------------------------------------

/// What was last reported for one device, so events fire only on change.
#[derive(Debug, Clone, Default)]
pub struct Reported {
    /// Disk problem last reported (`None`: healthy or nothing reported).
    pub disk: Option<DiskStatus>,
    /// Channels last reported as not recording.
    pub missing: HashSet<i64>,
}

/// An event to record, decided under the state lock and stored after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub kind: &'static str,
    pub severity: &'static str,
    pub channel_id: Option<i64>,
    pub message: String,
    pub details: serde_json::Value,
}

impl Reported {
    /// Updates the memory with a disk status; returns an event on change.
    pub fn disk_transition(&mut self, device_name: &str, report: &DiskReport) -> Option<Pending> {
        let status = report.status;
        if status == DiskStatus::Unknown {
            return None;
        }
        let details = serde_json::json!({ "disk_status": status, "detail": report.detail });
        if let Some((kind, severity, what)) = status.problem() {
            if self.disk == Some(status) {
                return None;
            }
            self.disk = Some(status);
            return Some(Pending {
                kind,
                severity,
                channel_id: None,
                message: format!("{device_name} {what}: {}", report.detail),
                details,
            });
        }
        debug_assert!(status.healthy());
        self.disk.take().map(|_| Pending {
            kind: kind::RECORDER_DISK_OK,
            severity: "info",
            channel_id: None,
            message: format!("{device_name}: disks are healthy again"),
            details,
        })
    }

    /// Updates the memory with a channel verdict; returns an event on change.
    pub fn channel_transition(&mut self, device_name: &str, channel: &Channel, v: &ChannelVerdict) -> Option<Pending> {
        let details = serde_json::json!({
            "channel_number": channel.channel_number,
            "reason": v.reason,
            "last_recording_end_device_clock": v.last_end.map(fmt),
        });
        match v.recording {
            Recording::Missing if self.missing.insert(channel.id) => Some(Pending {
                kind: kind::RECORDING_MISSING,
                severity: "critical",
                channel_id: Some(channel.id),
                message: format!("{} on {device_name} is not recording: {}", channel.name, v.reason),
                details,
            }),
            Recording::Ok if self.missing.remove(&channel.id) => Some(Pending {
                kind: kind::RECORDING_RESTORED,
                severity: "info",
                channel_id: Some(channel.id),
                message: format!("{} on {device_name} is recording again", channel.name),
                details,
            }),
            _ => None,
        }
    }
}

/// The latest result for one channel, as shown to the operator.
#[derive(Debug, Clone, Serialize)]
pub struct ChannelHealth {
    pub channel_id: i64,
    pub channel_number: i64,
    pub name: String,
    pub recording: Recording,
    pub reason: String,
    /// End of the latest recording found, in this computer's local time.
    pub last_recording_end: Option<String>,
    pub checked_at: Option<String>,
}

/// Memory for one device.
#[derive(Debug, Clone, Default)]
struct DeviceEntry {
    next_due: Option<Instant>,
    /// Device `updated_at` when it rejected the password: no further
    /// logins until it changes.
    auth_paused_for: Option<String>,
    checked_at: Option<String>,
    detail: String,
    skew_known: bool,
    disk: Option<DiskReport>,
    channels: HashMap<i64, ChannelHealth>,
    reported: Reported,
    /// `reported` was loaded from the alerts still open in the database
    /// (after a restart), so a recovery closes them.
    seeded: bool,
}

/// In-memory state of the check, held by [`Core`].
#[derive(Default)]
pub struct RecordingHealth {
    devices: Mutex<HashMap<i64, DeviceEntry>>,
}

impl RecordingHealth {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, DeviceEntry>> {
        self.devices.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// ---- checking ------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub enabled: bool,
    pub interval: Duration,
    pub window: chrono::Duration,
    pub warn_percent: i64,
}

impl Config {
    pub async fn load(core: &Core) -> Config {
        let db = &core.db;
        let enabled = settings::get(db, settings::RECORDING_HEALTH_CHECK).await.map(|v| v == "true").unwrap_or(true);
        let interval = settings::get_i64(db, settings::RECORDING_HEALTH_INTERVAL).await.unwrap_or(10).max(1);
        let window = settings::get_i64(db, settings::RECORDING_HEALTH_WINDOW).await.unwrap_or(15).max(1);
        let warn_percent = settings::get_i64(db, settings::RECORDING_DISK_FREE_WARN).await.unwrap_or(5);
        Config {
            enabled,
            interval: Duration::from_secs(interval as u64 * 60),
            window: chrono::Duration::minutes(window),
            warn_percent,
        }
    }
}

/// Result of checking one device.
struct DeviceCheck {
    channels: Vec<(Channel, ChannelVerdict)>,
    disk: DiskReport,
    /// The device rejected the password during the check.
    auth_failed: bool,
    skew: i64,
    skew_known: bool,
}

fn is_unanswered(e: &AppError) -> bool {
    matches!(e, AppError::Timeout(_)) || matches!(e, AppError::Device(m) if m == "could not connect to the device")
}

async fn check_device(core: &Core, device: &Device, cfg: Config) -> AppResult<DeviceCheck> {
    let creds = repo::credentials(&core.db, device.id).await?;
    let channels: Vec<Channel> = repo::list_channels(&core.db, Some(device.id))
        .await?
        .into_iter()
        .filter(|c| c.enabled && !c.no_camera)
        .collect();
    let skew = device.clock_skew_secs.unwrap_or(0);
    let mut out = DeviceCheck {
        channels: Vec::with_capacity(channels.len()),
        disk: DiskReport::unknown(String::new()),
        auth_failed: false,
        skew,
        skew_known: device.clock_skew_secs.is_some(),
    };
    let mut unanswered = 0;
    for ch in channels {
        if out.auth_failed || unanswered >= MAX_UNANSWERED {
            let reason = if out.auth_failed {
                "not checked: the recorder rejected the password"
            } else {
                "not checked: the recorder stopped answering"
            };
            out.channels
                .push((ch, ChannelVerdict { recording: Recording::Unknown, reason: reason.into(), last_end: None }));
            continue;
        }
        // Recorder clock: this computer's time shifted by the stored skew.
        let now_dev = chrono::Local::now().naive_local() + chrono::Duration::seconds(skew);
        let (from, to) = search_range(now_dev, cfg.window);
        let verdict = match drivers::search_recordings(&creds, ch.channel_number, from, to).await {
            Ok(spans) => {
                unanswered = 0;
                assess(&spans, now_dev, cfg.window)
            }
            Err(e) => {
                if matches!(e, AppError::DeviceAuth) {
                    out.auth_failed = true;
                } else if is_unanswered(&e) {
                    unanswered += 1;
                }
                ChannelVerdict { recording: Recording::Unknown, reason: format!("search failed: {e}"), last_end: None }
            }
        };
        out.channels.push((ch, verdict));
    }
    let ok = out.channels.iter().filter(|(_, v)| v.recording == Recording::Ok).count();
    let missing = out.channels.iter().filter(|(_, v)| v.recording == Recording::Missing).count();
    out.disk = if out.auth_failed {
        DiskReport::unknown("not checked: the recorder rejected the password".into())
    } else if unanswered >= MAX_UNANSWERED {
        DiskReport::unknown("not checked: the recorder stopped answering".into())
    } else {
        match drivers::storage_status(&creds).await {
            Ok(st) => judge_disks(&st, cfg.warn_percent, ok, missing),
            Err(AppError::DeviceAuth) => {
                out.auth_failed = true;
                DiskReport::unknown("not checked: the recorder rejected the password".into())
            }
            Err(e) => DiskReport::unknown(format!("disk status not read: {e}")),
        }
    };
    Ok(out)
}

/// Why a device is not contacted this round, or `None` to check it.
fn skip_reason(device: &Device, entry: Option<&DeviceEntry>) -> Option<String> {
    if entry.and_then(|e| e.auth_paused_for.as_deref()) == Some(device.updated_at.as_str()) {
        return Some("not checked: the recorder rejected the password; change its settings to retry".into());
    }
    match device.status.as_str() {
        "online" => None,
        "auth_failed" => Some("not checked: the device rejects the user name or password".into()),
        "offline" => Some("not checked: the device is offline".into()),
        "unknown" | "" => Some("waiting for the first device health check".into()),
        other => Some(format!("not checked: device status is '{other}'")),
    }
}

/// Checks every due device once. With `force`, devices are checked even
/// when not yet due (tests). Returns how many devices were checked.
pub async fn pass(core: &Arc<Core>, force: bool) -> AppResult<usize> {
    let cfg = Config::load(core).await;
    if !cfg.enabled {
        return Ok(0);
    }
    let devices: Vec<Device> =
        repo::list_devices(&core.db).await?.into_iter().filter(|d| d.enabled && drivers::supports(&d.driver)).collect();
    let now = Instant::now();
    let mut due = Vec::new();
    {
        let mut state = core.recording_health.lock();
        state.retain(|id, _| devices.iter().any(|d| d.id == *id));
        for d in devices {
            let entry = state.entry(d.id).or_default();
            if entry.auth_paused_for.as_deref().is_some_and(|p| p != d.updated_at) {
                entry.auth_paused_for = None; // settings changed: may try again
            }
            if let Some(reason) = skip_reason(&d, Some(entry)) {
                entry.detail = reason;
                continue;
            }
            if force || entry.next_due.is_none_or(|t| t <= now) {
                due.push(d);
            }
        }
    }
    let checked = due.len();
    let limiter = Arc::new(Semaphore::new(CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    for d in due {
        let (core, limiter) = (core.clone(), limiter.clone());
        tasks.spawn(async move {
            let _permit = limiter.acquire_owned().await;
            let result = check_device(&core, &d, cfg).await;
            (d, result)
        });
    }
    while let Some(joined) = tasks.join_next().await {
        let Ok((d, result)) = joined else { continue };
        seed_reported(core, d.id).await;
        let pending = apply(core, &d, result, cfg);
        for p in pending {
            core.events
                .record_logged(NewEvent {
                    kind: p.kind,
                    severity: p.severity,
                    source: "system",
                    device_id: Some(d.id),
                    channel_id: p.channel_id,
                    message: p.message,
                    details: p.details,
                })
                .await;
        }
    }
    Ok(checked)
}

/// Once per device after start: what is still reported (open alerts in the
/// database), so a camera that records again, or disks that recover while
/// Sentravue was closed, close their alert instead of leaving it open.
async fn seed_reported(core: &Core, device_id: i64) {
    if core.recording_health.lock().get(&device_id).is_some_and(|e| e.seeded) {
        return;
    }
    let missing: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT channel_id FROM events WHERE device_id = ? AND kind = ? AND channel_id IS NOT NULL          AND json_extract(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at') IS NULL",
    )
    .bind(device_id)
    .bind(kind::RECORDING_MISSING)
    .fetch_all(&core.db)
    .await
    .unwrap_or_default();
    let disk: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM events WHERE device_id = ? AND kind IN (?, ?, ?)          AND json_extract(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at') IS NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(device_id)
    .bind(kind::RECORDER_NO_DISK)
    .bind(kind::RECORDER_DISK_ERROR)
    .bind(kind::RECORDER_DISK_FULL)
    .fetch_optional(&core.db)
    .await
    .ok()
    .flatten();
    let mut state = core.recording_health.lock();
    let entry = state.entry(device_id).or_default();
    if entry.seeded {
        return;
    }
    entry.seeded = true;
    entry.reported.missing.extend(missing);
    if entry.reported.disk.is_none() {
        entry.reported.disk = match disk.as_deref() {
            Some(k) if k == kind::RECORDER_NO_DISK => Some(DiskStatus::NoDisk),
            Some(k) if k == kind::RECORDER_DISK_ERROR => Some(DiskStatus::Error),
            Some(k) if k == kind::RECORDER_DISK_FULL => Some(DiskStatus::Full),
            _ => None,
        };
    }
}

/// Stores one device's result and returns the events to record.
fn apply(core: &Core, d: &Device, result: AppResult<DeviceCheck>, cfg: Config) -> Vec<Pending> {
    let mut state = core.recording_health.lock();
    let entry = state.entry(d.id).or_default();
    entry.next_due = Some(Instant::now() + cfg.interval);
    let check = match result {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(device_id = d.id, error = %e, "recording health check failed");
            entry.detail = format!("check failed: {e}");
            return vec![];
        }
    };
    let checked_at = fmt(chrono::Local::now().naive_local());
    entry.checked_at = Some(checked_at.clone());
    entry.skew_known = check.skew_known;
    entry.detail = if check.auth_failed {
        "the recorder rejected the password; no further logins until its settings change".into()
    } else if check.skew_known {
        String::new()
    } else {
        "device clock offset unknown; times assume its clock matches this computer".into()
    };
    if check.auth_failed {
        entry.auth_paused_for = Some(d.updated_at.clone());
        tracing::warn!(device_id = d.id, "recording health check: password rejected; checks paused");
    }
    let shift = chrono::Duration::seconds(check.skew);
    let mut pending = Vec::new();
    let live: HashSet<i64> = check.channels.iter().map(|(c, _)| c.id).collect();
    entry.channels.retain(|id, _| live.contains(id));
    entry.reported.missing.retain(|id| live.contains(id));
    for (ch, v) in &check.channels {
        pending.extend(entry.reported.channel_transition(&d.name, ch, v));
        entry.channels.insert(
            ch.id,
            ChannelHealth {
                channel_id: ch.id,
                channel_number: ch.channel_number,
                name: ch.name.clone(),
                recording: v.recording,
                reason: v.reason.clone(),
                last_recording_end: v.last_end.map(|t| fmt(t - shift)),
                checked_at: Some(checked_at.clone()),
            },
        );
    }
    pending.extend(entry.reported.disk_transition(&d.name, &check.disk));
    entry.disk = Some(check.disk);
    pending
}

/// Runs the check for the life of the application.
pub async fn run(core: Weak<Core>) {
    // Let the supervisor establish device status first.
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        let Some(c) = core.upgrade() else { return };
        if let Err(e) = pass(&c, false).await {
            tracing::error!(error = %e, "recording health pass failed");
        }
        drop(c);
        tokio::time::sleep(TICK).await;
    }
}

// ---- report for the operator ---------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct DeviceHealth {
    pub device_id: i64,
    pub device_name: String,
    pub driver: String,
    /// The supervisor's status of the device ("online", "offline"...).
    pub device_status: String,
    /// "ok", "problem" (a channel not recording or a disk problem),
    /// "unknown" (checked, but some answers are missing), "pending" (not reached
    /// yet since Sentravue started), "not_checked" (skipped: offline, password refused).
    pub state: &'static str,
    pub detail: String,
    pub checked_at: Option<String>,
    pub clock_skew_known: bool,
    pub disk: Option<DiskReport>,
    pub channels: Vec<ChannelHealth>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub devices: usize,
    pub devices_checked: usize,
    pub devices_with_problems: usize,
    pub channels_ok: usize,
    pub channels_missing: usize,
    pub channels_unknown: usize,
    pub disk_problems: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct HealthReport {
    pub enabled: bool,
    pub interval_minutes: u64,
    pub window_minutes: i64,
    pub free_warn_percent: i64,
    pub summary: Summary,
    pub devices: Vec<DeviceHealth>,
}

/// Builds the report from the inventory and the latest results, limited
/// to `scope` (channel ids the caller may see; `None`: all). A device with
/// none of the caller's channels is left out.
pub async fn report(core: &Core, scope: Option<&HashSet<i64>>) -> AppResult<HealthReport> {
    let cfg = Config::load(core).await;
    let devices: Vec<Device> =
        repo::list_devices(&core.db).await?.into_iter().filter(|d| d.enabled && drivers::supports(&d.driver)).collect();
    let all_channels = repo::list_channels(&core.db, None).await?;
    let state = core.recording_health.lock().clone();
    let mut out = Vec::new();
    let mut summary = Summary::default();
    for d in devices {
        let entry = state.get(&d.id);
        let mut channels: Vec<ChannelHealth> = all_channels
            .iter()
            .filter(|c| c.device_id == d.id && c.enabled && !c.no_camera && scope.is_none_or(|s| s.contains(&c.id)))
            .map(|c| {
                entry.and_then(|e| e.channels.get(&c.id)).cloned().unwrap_or_else(|| ChannelHealth {
                    channel_id: c.id,
                    channel_number: c.channel_number,
                    name: c.name.clone(),
                    recording: Recording::Unknown,
                    reason: "not checked yet".into(),
                    last_recording_end: None,
                    checked_at: None,
                })
            })
            .collect();
        if scope.is_some() && channels.is_empty() {
            continue;
        }
        channels.sort_by_key(|c| c.channel_number);
        let disk = entry.and_then(|e| e.disk.clone());
        let checked_at = entry.and_then(|e| e.checked_at.clone());
        let missing = channels.iter().filter(|c| c.recording == Recording::Missing).count();
        let unknown = channels.iter().filter(|c| c.recording == Recording::Unknown).count();
        let disk_problem = disk.as_ref().is_some_and(|r| r.status.problem().is_some());
        let skipped = skip_reason(&d, entry);
        let state = if skipped.is_some() {
            "not_checked"
        } else if checked_at.is_none() {
            // Not reached yet in this run (just after a start).
            "pending"
        } else if missing > 0 || disk_problem {
            "problem"
        } else if unknown > 0 || disk.as_ref().is_none_or(|r| r.status == DiskStatus::Unknown) {
            "unknown"
        } else {
            "ok"
        };
        summary.devices += 1;
        summary.devices_checked += usize::from(checked_at.is_some());
        summary.devices_with_problems += usize::from(state == "problem");
        summary.channels_ok += channels.len() - missing - unknown;
        summary.channels_missing += missing;
        summary.channels_unknown += unknown;
        summary.disk_problems += usize::from(disk_problem);
        out.push(DeviceHealth {
            device_id: d.id,
            device_name: d.name.clone(),
            driver: d.driver.clone(),
            device_status: d.status.clone(),
            state,
            detail: skipped.or_else(|| entry.map(|e| e.detail.clone())).unwrap_or_else(|| "not checked yet".into()),
            checked_at,
            clock_skew_known: entry.is_some_and(|e| e.skew_known),
            disk,
            channels,
        });
    }
    Ok(HealthReport {
        enabled: cfg.enabled,
        interval_minutes: cfg.interval.as_secs() / 60,
        window_minutes: cfg.window.num_minutes(),
        free_warn_percent: cfg.warn_percent,
        summary,
        devices: out,
    })
}

#[cfg(test)]
mod tests;
