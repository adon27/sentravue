//! Local recording engine.
//!
//! A recorder is one more consumer of the stream engine: it subscribes to a
//! channel's stream and writes the encoded pictures to fragmented MP4 files
//! without decoding them. Files are cut into segments of a few minutes;
//! each segment is a row in `recordings` with its SHA-256.
//!
//! Local recording is optional and off until an administrator adds a
//! storage location and starts or schedules recording.

pub mod mp4;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Datelike, Timelike};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};
use crate::events::{kind, EventEngine, NewEvent};
use crate::stream::manager::StreamManager;
use crate::stream::types::{Frame, Packet, SessionState, StreamKey, StreamProfile, VideoConfig};
use crate::sysinfo;

/// A fragment is flushed at each key frame, or earlier when this much data
/// is pending (very long GOPs).
/// Longest wait for all recordings to close when stopping them together.
const STOP_ALL_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);
const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;
const MAX_PENDING_FRAMES: usize = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    Manual,
    Continuous,
    Scheduled,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::Manual => "manual",
            Trigger::Continuous => "continuous",
            Trigger::Scheduled => "scheduled",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveRecording {
    pub channel_id: i64,
    pub trigger: Trigger,
    pub profile: StreamProfile,
    pub started_secs_ago: u64,
    /// "recording", "waiting" (no video yet) or an error description.
    pub state: String,
}

struct Handle {
    trigger: Trigger,
    profile: StreamProfile,
    started: Instant,
    stop: watch::Sender<bool>,
    state: Arc<Mutex<String>>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Location {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub min_free_gb: i64,
    pub retention_days: i64,
}

pub struct RecordingManager {
    db: Db,
    streams: Arc<StreamManager>,
    events: Arc<EventEngine>,
    active: Mutex<HashMap<i64, Handle>>,
    segment: Mutex<Duration>,
    /// Locations for which a low-space warning is currently raised.
    warned: Mutex<std::collections::HashSet<i64>>,
    /// Set when the application is shutting down: no new recording starts
    /// (BE-12: the scheduler could otherwise restart one between stopping
    /// all recordings and closing the database).
    stopping: std::sync::atomic::AtomicBool,
}

/// Picks the first enabled location that has more than its reserve free.
pub async fn usable_location(db: &Db) -> AppResult<Location> {
    let locations: Vec<Location> = sqlx::query_as(
        "SELECT id, name, path, min_free_gb, retention_days FROM storage_locations WHERE enabled = 1 ORDER BY id",
    )
    .fetch_all(db)
    .await?;
    if locations.is_empty() {
        return Err(AppError::Storage("no storage location is configured; add one under Storage".into()));
    }
    // A location that is only slow to answer (busy NAS) is used when no
    // other is known to be fine: recordings must not stop for a slow reply.
    let mut slow = None;
    for l in locations {
        match sysinfo::disk_space_checked(Path::new(&l.path)).await {
            sysinfo::SpaceCheck::Known(space) if space.free_bytes > (l.min_free_gb.max(0) as u64) << 30 => {
                return Ok(l)
            }
            sysinfo::SpaceCheck::Slow if slow.is_none() => slow = Some(l),
            _ => continue,
        }
    }
    slow.ok_or_else(|| {
        AppError::Storage("every storage location is unavailable or below its free-space reserve".into())
    })
}

/// Path of a new segment: `<location>/<channel>/<yyyy-mm-dd>/<hhmmss>-<random>.mp4`.
/// Every component is generated here; nothing comes from user input.
fn segment_path(location: &Path, channel_id: i64, at: chrono::DateTime<chrono::Utc>) -> PathBuf {
    location.join(format!("channel-{channel_id}")).join(at.format("%Y-%m-%d").to_string()).join(format!(
        "{}-{}.mp4",
        at.format("%H%M%S"),
        crate::util::random_hex(4)
    ))
}

struct Segment {
    id: i64,
    file: tokio::io::BufWriter<tokio::fs::File>,
    hasher: Sha256,
    bytes: u64,
    frames: u64,
    sequence: u32,
    first_pts: i64,
    opened: Instant,
    pending: Vec<Arc<Frame>>,
    pending_bytes: usize,
}

fn to_ticks(pts_us: i64, first_pts: i64) -> u64 {
    ((pts_us - first_pts).max(0) as u64) * 9 / 100
}

impl Segment {
    async fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all(data).await?;
        self.hasher.update(data);
        self.bytes += data.len() as u64;
        Ok(())
    }

    /// Writes the pending pictures as one fragment. `next_pts` is the time
    /// of the picture that follows, when known.
    async fn flush(&mut self, next_pts: Option<i64>) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let samples: Vec<mp4::Sample<'_>> = self
            .pending
            .iter()
            .map(|f| mp4::Sample { data: f.data(), time: to_ticks(f.pts_us, self.first_pts), key: f.key })
            .collect();
        let last = samples.last().expect("non-empty").time;
        let end = match next_pts {
            Some(p) => to_ticks(p, self.first_pts),
            // Unknown: repeat the previous picture's duration (or 1/25 s).
            None => {
                last + samples.len().checked_sub(2).map(|i| last.saturating_sub(samples[i].time)).unwrap_or(3600).max(1)
            }
        };
        self.sequence += 1;
        let fragment = mp4::fragment(self.sequence, &samples, end);
        drop(samples);
        self.frames += self.pending.len() as u64;
        self.pending.clear();
        self.pending_bytes = 0;
        self.write(&fragment).await?;
        // Data reaches the operating system at each fragment, so a crash
        // loses at most the fragment being assembled.
        self.file.flush().await
    }
}

impl RecordingManager {
    pub fn new(
        db: Db,
        streams: Arc<StreamManager>,
        events: Arc<EventEngine>,
        segment_secs: u64,
    ) -> Arc<RecordingManager> {
        Arc::new(RecordingManager {
            db,
            streams,
            events,
            active: Mutex::new(HashMap::new()),
            segment: Mutex::new(Duration::from_secs(segment_secs.max(10))),
            warned: Mutex::new(Default::default()),
            stopping: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn set_segment_secs(&self, secs: u64) {
        *self.segment.lock().unwrap_or_else(|e| e.into_inner()) = Duration::from_secs(secs.max(10));
    }

    fn active(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Handle>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list_active(&self) -> Vec<ActiveRecording> {
        let mut out: Vec<_> = self
            .active()
            .iter()
            .map(|(id, h)| ActiveRecording {
                channel_id: *id,
                trigger: h.trigger,
                profile: h.profile,
                started_secs_ago: h.started.elapsed().as_secs(),
                state: h.state.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            })
            .collect();
        out.sort_by_key(|a| a.channel_id);
        out
    }

    pub fn trigger_of(&self, channel_id: i64) -> Option<Trigger> {
        self.active().get(&channel_id).map(|h| h.trigger)
    }

    /// Starts recording a channel. Fails if it is already being recorded
    /// or if no storage location can take data.
    pub async fn start(self: &Arc<Self>, channel_id: i64, profile: StreamProfile, trigger: Trigger) -> AppResult<()> {
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AppError::invalid("Sentravue is shutting down"));
        }
        usable_location(&self.db).await?;
        let mut active = self.active();
        active.retain(|_, h| !h.task.is_finished());
        if active.contains_key(&channel_id) {
            return Err(AppError::Conflict("this channel is already being recorded".into()));
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let state = Arc::new(Mutex::new("waiting".to_string()));
        let manager = self.clone();
        let task_state = state.clone();
        let task = tokio::spawn(async move {
            use futures_util::FutureExt;
            // A panic is reported like an error, so a stopped manual
            // recording never disappears without an alert.
            let reason =
                std::panic::AssertUnwindSafe(manager.record(channel_id, profile, trigger, stop_rx, &task_state))
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err(AppError::Internal("the recording task failed unexpectedly".into())));
            if let Err(e) = reason {
                tracing::error!(channel = channel_id, error = %e, "recording stopped with an error");
                *task_state.lock().unwrap_or_else(|p| p.into_inner()) = format!("stopped: {e}");
                manager
                    .events
                    .record_logged(NewEvent {
                        kind: kind::RECORDING_ERROR,
                        severity: "critical",
                        source: "system",
                        device_id: None,
                        channel_id: Some(channel_id),
                        message: format!("Recording stopped: {e}"),
                        details: serde_json::Value::Null,
                    })
                    .await;
            }
        });
        active.insert(channel_id, Handle { trigger, profile, started: Instant::now(), stop: stop_tx, state, task });
        Ok(())
    }

    /// Stops recording a channel and waits until its file is closed.
    /// Returns false when the channel was not being recorded.
    pub async fn stop(&self, channel_id: i64) -> bool {
        let Some(handle) = self.active().remove(&channel_id) else { return false };
        let _ = handle.stop.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(10), handle.task).await;
        true
    }

    /// Stops every recording and refuses new ones from then on (shutdown).
    pub async fn shut_down(&self) {
        self.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        self.stop_all().await;
    }

    /// Stops every recording at once, within one overall time limit, so
    /// closing the application never waits 10 s per channel on slow storage.
    pub async fn stop_all(&self) {
        let ids: Vec<i64> = self.active().keys().copied().collect();
        let all = futures_util::future::join_all(ids.into_iter().map(|id| self.stop(id)));
        if tokio::time::timeout(STOP_ALL_LIMIT, all).await.is_err() {
            tracing::warn!("some recordings did not finish closing in time");
        }
    }

    async fn open_segment(
        &self,
        channel_id: i64,
        trigger: Trigger,
        config: &VideoConfig,
        first: &Frame,
    ) -> AppResult<Segment> {
        let location = usable_location(&self.db).await?;
        let started = chrono::Utc::now();
        let path = segment_path(Path::new(&location.path), channel_id, started);
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await?;
        let id = sqlx::query(
            "INSERT INTO recordings (channel_id, location_id, file_path, started_at, trigger, codec, status) \
             VALUES (?, ?, ?, ?, ?, ?, 'recording')",
        )
        .bind(channel_id)
        .bind(location.id)
        .bind(path.to_string_lossy().as_ref())
        .bind(started.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .bind(trigger.as_str())
        .bind(&config.codec_string)
        .execute(&self.db)
        .await?
        .last_insert_rowid();
        let mut segment = Segment {
            id,
            file: tokio::io::BufWriter::with_capacity(256 * 1024, file),
            hasher: Sha256::new(),
            bytes: 0,
            frames: 0,
            sequence: 0,
            first_pts: first.pts_us,
            opened: Instant::now(),
            pending: Vec::new(),
            pending_bytes: 0,
        };
        segment.write(&mp4::init_segment(&config.sample_entry, config.width, config.height)).await?;
        Ok(segment)
    }

    async fn close_segment(&self, mut segment: Segment) {
        let result: std::io::Result<()> = async {
            segment.flush(None).await?;
            segment.file.flush().await?;
            segment.file.get_ref().sync_all().await
        }
        .await;
        let status = if result.is_ok() { "complete" } else { "corrupt" };
        if let Err(e) = &result {
            tracing::error!(recording = segment.id, error = %e, "failed to finalise recording segment");
        }
        let sha = hex::encode(segment.hasher.finalize());
        let update = sqlx::query(
            "UPDATE recordings SET ended_at = ?, size_bytes = ?, frame_count = ?, sha256 = ?, status = ? WHERE id = ?",
        )
        .bind(now())
        .bind(segment.bytes as i64)
        .bind(segment.frames as i64)
        .bind(sha)
        .bind(status)
        .bind(segment.id)
        .execute(&self.db)
        .await;
        if let Err(e) = update {
            tracing::error!(recording = segment.id, error = %e, "failed to record segment completion");
        }
    }

    async fn record(
        &self,
        channel_id: i64,
        profile: StreamProfile,
        trigger: Trigger,
        mut stop: watch::Receiver<bool>,
        state: &Mutex<String>,
    ) -> AppResult<()> {
        let set_state = |s: &str| *state.lock().unwrap_or_else(|e| e.into_inner()) = s.to_string();
        let mut subscription = self.streams.subscribe(StreamKey { channel_id, profile, playback: 0 });
        let mut config: Option<Arc<VideoConfig>> = None;
        let mut segment: Option<Segment> = None;

        let outcome: AppResult<()> = async {
            loop {
                let packet = tokio::select! {
                    _ = stop.changed() => break,
                    p = subscription.next() => p,
                };
                let Some(packet) = packet else { break };
                match packet {
                    Packet::Config(c) => {
                        // A new configuration means a new file.
                        if let Some(s) = segment.take() {
                            self.close_segment(s).await;
                        }
                        if c.sample_entry.is_empty() {
                            return Err(AppError::Unsupported(format!(
                                "{} streams cannot be recorded to MP4",
                                c.codec.label()
                            )));
                        }
                        config = Some(c);
                    }
                    Packet::State(s) => {
                        if !matches!(s, SessionState::Live) {
                            // The picture chain is broken; close the file so
                            // the gap is visible as a gap between recordings.
                            if let Some(seg) = segment.take() {
                                self.close_segment(seg).await;
                            }
                            set_state("waiting");
                        }
                        if matches!(s, SessionState::Stopped) {
                            break;
                        }
                    }
                    Packet::Frame(frame) => {
                        let Some(cfg) = &config else { continue };
                        let segment_len = *self.segment.lock().unwrap_or_else(|e| e.into_inner());
                        let mut rotate = false;
                        if let (true, Some(seg)) = (frame.key, segment.as_mut()) {
                            seg.flush(Some(frame.pts_us)).await?;
                            rotate = seg.opened.elapsed() >= segment_len;
                        }
                        if rotate {
                            if let Some(seg) = segment.take() {
                                self.close_segment(seg).await;
                            }
                        }
                        if segment.is_none() {
                            if !frame.key {
                                continue; // a file must start with a key frame
                            }
                            segment = Some(self.open_segment(channel_id, trigger, cfg, &frame).await?);
                            set_state("recording");
                        }
                        let seg = segment.as_mut().expect("opened above");
                        seg.pending_bytes += frame.len();
                        seg.pending.push(frame);
                        if seg.pending_bytes > MAX_PENDING_BYTES || seg.pending.len() > MAX_PENDING_FRAMES {
                            seg.flush(None).await?;
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        if let Some(s) = segment.take() {
            self.close_segment(s).await;
        }
        outcome
    }

    // ---- schedules -----------------------------------------------------------

    /// Starts and stops recorders so that they match the schedules. Manual
    /// recordings are left alone.
    pub async fn apply_schedules(self: &Arc<Self>, local_now: chrono::DateTime<chrono::Local>) -> AppResult<()> {
        #[derive(sqlx::FromRow)]
        struct Row {
            channel_id: i64,
            mode: String,
            profile: String,
            weekly: String,
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT s.channel_id, s.mode, s.profile, s.weekly FROM recording_schedules s \
             JOIN channels c ON c.id = s.channel_id JOIN devices d ON d.id = c.device_id \
             WHERE s.enabled = 1 AND c.enabled = 1 AND c.no_camera = 0 AND d.enabled = 1",
        )
        .fetch_all(&self.db)
        .await?;
        let mut wanted: HashMap<i64, (Trigger, StreamProfile)> = HashMap::new();
        for r in rows {
            let profile = if r.profile == "sub" { StreamProfile::Sub } else { StreamProfile::Main };
            match r.mode.as_str() {
                "continuous" => {
                    wanted.insert(r.channel_id, (Trigger::Continuous, profile));
                }
                "scheduled" if schedule_active(&r.weekly, local_now) => {
                    wanted.insert(r.channel_id, (Trigger::Scheduled, profile));
                }
                _ => {}
            }
        }
        // Stop schedule-driven recorders that are no longer wanted.
        let to_stop: Vec<i64> = self
            .active()
            .iter()
            .filter(|(id, h)| h.trigger != Trigger::Manual && !wanted.contains_key(id))
            .map(|(id, _)| *id)
            .collect();
        for id in to_stop {
            self.stop(id).await;
        }
        for (channel_id, (trigger, profile)) in wanted {
            let running = {
                let mut active = self.active();
                active.retain(|_, h| !h.task.is_finished());
                active.contains_key(&channel_id)
            };
            if !running {
                if let Err(e) = self.start(channel_id, profile, trigger).await {
                    tracing::warn!(channel = channel_id, error = %e, "scheduled recording could not start");
                }
            }
        }
        Ok(())
    }

    // ---- storage ---------------------------------------------------------------

    /// Applies retention and free-space rules and raises storage events.
    /// Returns the number of recordings removed.
    pub async fn storage_pass(&self) -> AppResult<u64> {
        // BE-06 / OPS-10: age-based retention applies to every location,
        // including disabled ones (no new recordings go there, but their old
        // recordings must still expire). Free-space and alarms are only for
        // enabled locations.
        let all: Vec<(i64, bool)> =
            sqlx::query_as("SELECT id, enabled FROM storage_locations").fetch_all(&self.db).await?;
        let locations: Vec<Location> =
            sqlx::query_as("SELECT id, name, path, min_free_gb, retention_days FROM storage_locations")
                .fetch_all(&self.db)
                .await?;
        let mut removed = 0;
        for l in locations {
            let enabled = all.iter().any(|(id, e)| *id == l.id && *e);
            // 1. Age-based retention.
            let cutoff = (chrono::Utc::now() - chrono::Duration::days(l.retention_days.max(1)))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let old: Vec<(i64, String)> = sqlx::query_as(
                "SELECT id, file_path FROM recordings WHERE location_id = ? AND status <> 'recording' AND started_at < ?",
            )
            .bind(l.id)
            .bind(&cutoff)
            .fetch_all(&self.db)
            .await?;
            for (id, path) in old {
                removed += self.remove_recording(id, &path).await as u64;
            }
            if !enabled {
                continue;
            }

            // 2. Free-space reserve: delete the oldest recordings first.
            let reserve = (l.min_free_gb.max(0) as u64) << 30;
            let check = sysinfo::disk_space_checked(Path::new(&l.path)).await;
            if check == sysinfo::SpaceCheck::Slow {
                // No answer in time: neither delete nor raise an alarm on a
                // guess; the next pass (5 minutes) asks again.
                continue;
            }
            let mut space = check.known();
            let mut guard = 0;
            while space.map(|s| s.free_bytes < reserve).unwrap_or(false) && guard < 500 {
                guard += 1;
                let oldest: Option<(i64, String)> = sqlx::query_as(
                    "SELECT id, file_path FROM recordings WHERE location_id = ? AND status <> 'recording' ORDER BY started_at LIMIT 1",
                )
                .bind(l.id)
                .fetch_optional(&self.db)
                .await?;
                let Some((id, path)) = oldest else { break };
                removed += self.remove_recording(id, &path).await as u64;
                match sysinfo::disk_space_checked(Path::new(&l.path)).await {
                    // Slow now: stop deleting; keep the last known figure.
                    sysinfo::SpaceCheck::Slow => break,
                    c => space = c.known(),
                }
            }

            // 3. Events, raised once per transition.
            let state = match space {
                None => Some((kind::STORAGE_CRITICAL, "critical", format!("Storage \"{}\" is not reachable", l.name))),
                Some(s) if s.free_bytes < reserve => Some((
                    kind::STORAGE_CRITICAL,
                    "critical",
                    format!("Storage \"{}\" is below its free-space reserve; recording to it has stopped", l.name),
                )),
                Some(s) if s.free_bytes < reserve.saturating_mul(2) => {
                    Some((kind::STORAGE_WARNING, "warning", format!("Storage \"{}\" is running low on space", l.name)))
                }
                Some(_) => None,
            };
            let newly = {
                let mut warned = self.warned.lock().unwrap_or_else(|e| e.into_inner());
                match &state {
                    Some(_) => warned.insert(l.id),
                    None => {
                        warned.remove(&l.id);
                        false
                    }
                }
            };
            if let (true, Some((kind, severity, message))) = (newly, state) {
                self.events
                    .record_logged(NewEvent {
                        kind,
                        severity,
                        source: "system",
                        device_id: None,
                        channel_id: None,
                        message,
                        details: serde_json::json!({ "path": l.path }),
                    })
                    .await;
            }
        }
        Ok(removed)
    }

    /// Deletes a recording's file and row. Returns true when the row was
    /// removed.
    pub async fn remove_recording(&self, id: i64, path: &str) -> bool {
        match tokio::fs::remove_file(path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(recording = id, error = %e, "could not delete recording file");
                return false;
            }
        }
        // Remove the day and channel folders when they become empty.
        let mut dir = Path::new(path).parent();
        for _ in 0..2 {
            let Some(d) = dir else { break };
            if tokio::fs::remove_dir(d).await.is_err() {
                break;
            }
            dir = d.parent();
        }
        sqlx::query("DELETE FROM recordings WHERE id = ?").bind(id).execute(&self.db).await.is_ok()
    }

    /// After a crash or power loss, rows still marked "recording" belong
    /// to files that were never closed. Fragmented MP4 stays readable up to
    /// the last complete fragment, so they are kept and marked accordingly.
    pub async fn recover(&self) -> AppResult<u64> {
        let rows: Vec<(i64, String)> =
            sqlx::query_as("SELECT id, file_path FROM recordings WHERE status = 'recording'")
                .fetch_all(&self.db)
                .await?;
        let mut n = 0;
        for (id, path) in rows {
            let meta = tokio::fs::metadata(&path).await.ok();
            let (status, size, ended) = match meta {
                Some(m) if m.len() > 0 => {
                    let ended: chrono::DateTime<chrono::Utc> =
                        m.modified().map(Into::into).unwrap_or_else(|_| chrono::Utc::now());
                    ("interrupted", m.len() as i64, ended.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                }
                _ => ("missing", 0, now()),
            };
            sqlx::query("UPDATE recordings SET status = ?, size_bytes = ?, ended_at = ? WHERE id = ?")
                .bind(status)
                .bind(size)
                .bind(ended)
                .bind(id)
                .execute(&self.db)
                .await?;
            n += 1;
        }
        Ok(n)
    }
}

/// Whether a weekly schedule is active at `at`. The schedule is JSON:
/// seven arrays (Monday first) of `[start_minute, end_minute)` ranges.
pub fn schedule_active(weekly: &str, at: chrono::DateTime<chrono::Local>) -> bool {
    let Ok(days) = serde_json::from_str::<Vec<Vec<(u32, u32)>>>(weekly) else { return false };
    let day = at.weekday().num_days_from_monday() as usize;
    let minute = at.hour() * 60 + at.minute();
    days.get(day).map(|ranges| ranges.iter().any(|(s, e)| minute >= *s && minute < *e)).unwrap_or(false)
}

/// Validates a weekly schedule and returns it in canonical JSON.
pub fn validate_weekly(weekly: &[Vec<(u32, u32)>]) -> AppResult<String> {
    if weekly.len() != 7 {
        return Err(AppError::invalid("a schedule needs seven days"));
    }
    for day in weekly {
        if day.len() > 48 {
            return Err(AppError::invalid("too many time ranges in one day"));
        }
        for (start, end) in day {
            if start >= end || *end > 1440 {
                return Err(AppError::invalid("a time range must start before it ends, within the day"));
            }
        }
    }
    serde_json::to_string(weekly).map_err(|e| AppError::internal(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn weekly_schedule_evaluation() {
        // Monday 08:00-18:00 and Saturday 00:00-24:00.
        let mut days = vec![Vec::new(); 7];
        days[0] = vec![(480, 1080)];
        days[5] = vec![(0, 1440)];
        let json = validate_weekly(&days).unwrap();
        let at = |y, m, d, h, min| chrono::Local.with_ymd_and_hms(y, m, d, h, min, 0).single().unwrap();
        // 2026-11-16 is a Monday.
        assert!(schedule_active(&json, at(2026, 11, 16, 8, 0)));
        assert!(schedule_active(&json, at(2026, 11, 16, 17, 59)));
        assert!(!schedule_active(&json, at(2026, 11, 16, 18, 0)), "end is exclusive");
        assert!(!schedule_active(&json, at(2026, 11, 16, 7, 59)));
        assert!(!schedule_active(&json, at(2026, 11, 17, 12, 0)), "Tuesday");
        assert!(schedule_active(&json, at(2026, 11, 21, 23, 59)), "Saturday");
        assert!(!schedule_active("not json", at(2026, 11, 16, 9, 0)));
        assert!(!schedule_active("[]", at(2026, 11, 16, 9, 0)));
    }

    /// A storage share that is only slow to answer keeps being recorded to;
    /// one that is missing is not.
    #[cfg(windows)]
    #[tokio::test]
    async fn slow_storage_is_still_used_but_missing_storage_is_not() {
        let db = crate::db::open_in_memory().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let add = |name: &'static str, path: String| {
            let db = db.clone();
            async move {
                sqlx::query("INSERT INTO storage_locations (name, path, min_free_gb, created_at) VALUES (?, ?, 0, ?)")
                    .bind(name)
                    .bind(path)
                    .bind(crate::db::now())
                    .execute(&db)
                    .await
                    .unwrap();
            }
        };
        add("Missing", "Q:\\definitely\\missing\\volume".into()).await;
        assert!(usable_location(&db).await.is_err());
        add("NAS", dir.path().to_string_lossy().into_owned()).await;
        crate::sysinfo::tests::mark_slow(dir.path());
        assert_eq!(usable_location(&db).await.unwrap().name, "NAS", "slow is not gone");
    }

    #[test]
    fn weekly_schedule_validation() {
        assert!(validate_weekly(&vec![Vec::new(); 6]).is_err());
        let mut days = vec![Vec::new(); 7];
        days[2] = vec![(600, 600)];
        assert!(validate_weekly(&days).is_err());
        days[2] = vec![(600, 1441)];
        assert!(validate_weekly(&days).is_err());
        days[2] = vec![(0, 1440)];
        assert!(validate_weekly(&days).is_ok());
    }

    #[test]
    fn segment_paths_are_generated_inside_the_location() {
        let at = chrono::Utc.with_ymd_and_hms(2026, 11, 16, 9, 5, 7).single().unwrap();
        let p = segment_path(Path::new("D:\\cctv"), 42, at);
        assert!(p.starts_with("D:\\cctv"));
        let rel: Vec<_> = p
            .strip_prefix("D:\\cctv")
            .unwrap()
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(rel[0], "channel-42");
        assert_eq!(rel[1], "2026-11-16");
        assert!(rel[2].starts_with("090507-") && rel[2].ends_with(".mp4"));
        assert_ne!(segment_path(Path::new("D:\\cctv"), 42, at), p, "names are unique");
    }

    #[test]
    fn timestamps_convert_to_the_mp4_timescale() {
        assert_eq!(to_ticks(1_000_000, 0), 90_000);
        assert_eq!(to_ticks(5_100_000, 5_000_000), 9_000);
        assert_eq!(to_ticks(10, 20), 0, "never negative");
    }
}
