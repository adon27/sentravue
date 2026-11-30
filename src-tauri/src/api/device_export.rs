//! Export of clips stored on the recorders (Dahua, Hikvision) to MP4.
//!
//! A clip is pulled through a recorder playback session (the same path as
//! on-screen playback) and written to a fragmented MP4 without
//! re-encoding: H.264 or H.265 as recorded. Next to it go a SHA-256 and a
//! JSON report (camera, recorder, range, clock skew, user, time), as the
//! handover asks for evidential exports.
//!
//! Dahua recorders are asked for a download (`Rate-Control: no`): every
//! frame as fast as the network and the recorder's disk allow. Others send
//! at normal speed (or at the `Scale` asked), so a clip takes about as
//! long as it lasts. Jobs run in the background with progress, at most 2 per
//! recorder and 10 in all, and can be cancelled.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Semaphore};

use super::{audit_ok, permit_channel, session};
use crate::app::Core;
use crate::devices::{drivers, repo};
use crate::error::{AppError, AppResult};
use crate::recording::mp4;
use crate::security::audit::{Actor, Outcome};
use crate::security::permissions as p;
use crate::stream::types::{Frame, Packet, PlaybackEntry, SessionState, StreamKey, StreamProfile, VideoConfig};

pub const MAX_CLIP_HOURS: i64 = 4;
const TOTAL_PARALLEL: usize = 10;
const PER_RECORDER: usize = 2;
const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportJob {
    pub id: u32,
    pub channel_id: i64,
    pub camera: String,
    pub device: String,
    /// Local time range, `YYYY-MM-DDThh:mm:ss`.
    pub start: String,
    pub end: String,
    pub state: JobState,
    /// 0.0 to 1.0, by media time written.
    pub progress: f32,
    pub bytes: u64,
    pub file: String,
    pub sha256: String,
    /// Why a job failed, or a note on a finished one (e.g. ended early).
    pub message: String,
    pub requested_by: String,
}

/// Finished export jobs kept in the list (oldest dropped first).
const KEEP_JOBS: usize = 200;

/// Deletes part files (`*.partN.tmp`) an export left in `dir` when the
/// application closed mid-export. Only files older than an hour, so a
/// running export in another window is never touched.
pub async fn remove_leftover_parts(dir: PathBuf) {
    let removed = tokio::task::spawn_blocking(move || {
        let Ok(entries) = std::fs::read_dir(&dir) else { return 0 };
        let mut removed = 0;
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let is_part = name.ends_with(".tmp")
                && name.rsplit_once(".part").is_some_and(|(_, rest)| {
                    rest.strip_suffix(".tmp").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                });
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age >= std::time::Duration::from_secs(3600));
            if is_part && old && std::fs::remove_file(e.path()).is_ok() {
                removed += 1;
            }
        }
        removed
    })
    .await
    .unwrap_or(0);
    if removed > 0 {
        tracing::info!(removed, "left-over export part files deleted");
    }
}

/// Export jobs of this application run.
#[derive(Default)]
pub struct Exports {
    jobs: Mutex<BTreeMap<u32, ExportJob>>,
    cancels: Mutex<HashMap<u32, watch::Sender<bool>>>,
    next: AtomicU32,
    total: Mutex<Option<Arc<Semaphore>>>,
    per_device: Mutex<HashMap<i64, Arc<Semaphore>>>,
}

impl Exports {
    fn update(&self, id: u32, f: impl FnOnce(&mut ExportJob)) {
        if let Some(job) = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id) {
            f(job);
        }
    }

    fn total(&self) -> Arc<Semaphore> {
        self.total
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(|| Arc::new(Semaphore::new(TOTAL_PARALLEL)))
            .clone()
    }

    fn device(&self, device_id: i64) -> Arc<Semaphore> {
        self.per_device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(device_id)
            .or_insert_with(|| Arc::new(Semaphore::new(PER_RECORDER)))
            .clone()
    }

    pub fn list(&self) -> Vec<ExportJob> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).values().rev().cloned().collect()
    }

    pub fn get(&self, id: u32) -> Option<ExportJob> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()
    }
}

/// Letters, digits, `-` and `_` only, at most `max` characters.
fn safe_part(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }) {
        // One `_` for any run of other characters.
        if c == '_' && (out.is_empty() || out.ends_with('_')) {
            continue;
        }
        out.push(c);
    }
    out.trim_end_matches('_').chars().take(max).collect::<String>().trim_end_matches('_').to_string()
}

/// `MB_Reception_Library_NVR_20261116_175800-180300.mp4`: camera, recorder
/// (camera names repeat across recorders), start and end; letters, digits,
/// `-` and `_` only.
pub fn clip_name(camera: &str, recorder: &str, start: NaiveDateTime, end: NaiveDateTime) -> String {
    let mut name = safe_part(camera, 60);
    if name.is_empty() {
        name = "Camera".into();
    }
    let recorder = safe_part(recorder, 40);
    if !recorder.is_empty() {
        name = format!("{name}_{recorder}");
    }
    format!("{name}_{}-{}.mp4", start.format("%Y%m%d_%H%M%S"), end.format("%H%M%S"))
}

/// A clip path in `dir` that overwrites nothing: neither the clip nor its
/// `.json` report may exist yet, so both keep the same name ("-2" etc.).
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let free = |p: &PathBuf| !p.exists() && !p.with_extension("json").exists();
    let first = dir.join(name);
    if free(&first) {
        return first;
    }
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    (2..10_000).map(|n| dir.join(format!("{stem}-{n}.mp4"))).find(free).unwrap_or(first)
}

/// Finds breaks in the video by its timestamps (C7). Frames are normally
/// 40-100 ms apart, and timestamps are media time even at 4x speed, so a
/// jump of more than a second means video is missing: the recorder had
/// none, the connection was re-established, or frames were dropped.
///
/// The threshold adapts to the stream (red-team finding): at high playback
/// speeds many recorders send key frames only, 2 s or more apart in media
/// time, which is not a gap. A jump counts only when it is over a second
/// AND more than three times the usual spacing seen so far. After a
/// reconnection the timestamps restart from a new base, so the jump across
/// it is not counted; reconnections are reported separately.
#[derive(Debug, Default)]
pub struct GapTracker {
    last_pts: Option<i64>,
    recent: std::collections::VecDeque<i64>,
    pub count: u32,
    pub missing_us: i64,
    pub reconnects: u32,
}

impl GapTracker {
    const MIN_GAP_US: i64 = 1_000_000;
    const WINDOW: usize = 32;

    fn usual_step(&self) -> i64 {
        let mut v: Vec<i64> = self.recent.iter().copied().collect();
        if v.is_empty() {
            return 0;
        }
        v.sort_unstable();
        v[v.len() / 2]
    }

    pub fn observe(&mut self, pts_us: i64) {
        if let Some(last) = self.last_pts {
            let step = pts_us - last;
            let threshold = Self::MIN_GAP_US.max(3 * self.usual_step());
            if step > threshold && self.recent.len() >= 3 {
                self.count += 1;
                self.missing_us += step;
            } else if step > 0 {
                self.recent.push_back(step);
                if self.recent.len() > Self::WINDOW {
                    self.recent.pop_front();
                }
            }
        }
        self.last_pts = Some(pts_us);
    }

    /// The stream reconnected: the next frame starts a new timeline.
    pub fn reconnected(&mut self) {
        self.reconnects += 1;
        self.last_pts = None;
    }
}

/// Writes frames into a fragmented MP4, one fragment per picture group.
struct ClipWriter {
    file: tokio::io::BufWriter<tokio::fs::File>,
    hasher: Sha256,
    bytes: u64,
    sequence: u32,
    first_pts: Option<i64>,
    last_pts: i64,
    pending: Vec<Arc<Frame>>,
    pending_bytes: usize,
}

/// Caps on one fragment's buffered frames, as for recordings.
const CLIP_MAX_PENDING_FRAMES: usize = 1500;
const CLIP_MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;

fn ticks(pts_us: i64, first: i64) -> u64 {
    ((pts_us - first).max(0) as u64) * 9 / 100
}

impl ClipWriter {
    async fn create(path: &Path, config: &VideoConfig) -> std::io::Result<ClipWriter> {
        let file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(path).await?;
        let mut w = ClipWriter {
            file: tokio::io::BufWriter::new(file),
            hasher: Sha256::new(),
            bytes: 0,
            sequence: 0,
            first_pts: None,
            last_pts: 0,
            pending: Vec::new(),
            pending_bytes: 0,
        };
        w.write(&mp4::init_segment(&config.sample_entry, config.width, config.height)).await?;
        Ok(w)
    }

    async fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all(data).await?;
        self.hasher.update(data);
        self.bytes += data.len() as u64;
        Ok(())
    }

    async fn flush(&mut self, next_pts: Option<i64>) -> std::io::Result<()> {
        let Some(first) = self.first_pts else { return Ok(()) };
        if self.pending.is_empty() {
            return Ok(());
        }
        let samples: Vec<mp4::Sample<'_>> = self
            .pending
            .iter()
            .map(|f| mp4::Sample { data: f.data(), time: ticks(f.pts_us, first), key: f.key })
            .collect();
        let last = samples.last().expect("non-empty").time;
        let end = match next_pts {
            Some(p) => ticks(p, first),
            None => {
                last + samples.len().checked_sub(2).map(|i| last.saturating_sub(samples[i].time)).unwrap_or(3600).max(1)
            }
        };
        self.sequence += 1;
        let fragment = mp4::fragment(self.sequence, &samples, end);
        drop(samples);
        self.pending.clear();
        self.pending_bytes = 0;
        self.write(&fragment).await
    }

    /// Adds a frame. Returns false until the first key frame (a file must
    /// start with one).
    async fn push(&mut self, frame: Arc<Frame>) -> std::io::Result<bool> {
        if self.first_pts.is_none() {
            if !frame.key {
                return Ok(false);
            }
            self.first_pts = Some(frame.pts_us);
        } else if frame.key
            || self.pending.len() >= CLIP_MAX_PENDING_FRAMES
            || self.pending_bytes >= CLIP_MAX_PENDING_BYTES
        {
            // A fragment per picture group; a very long group (smart codecs,
            // or a stream that stops sending key frames) is cut early so the
            // buffer stays bounded, as recordings do.
            self.flush(Some(frame.pts_us)).await?;
        }
        self.last_pts = frame.pts_us;
        self.pending_bytes += frame.data().len();
        self.pending.push(frame);
        Ok(true)
    }

    fn media_secs(&self) -> f64 {
        self.first_pts.map(|f| (self.last_pts - f) as f64 / 1e6).unwrap_or(0.0)
    }

    async fn finish(mut self) -> std::io::Result<(u64, String)> {
        self.flush(None).await?;
        self.file.flush().await?;
        self.file.get_ref().sync_all().await?;
        Ok((self.bytes, hex::encode(self.hasher.finalize())))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExportRequest {
    pub channel_id: i64,
    #[serde(default = "main_profile")]
    pub profile: StreamProfile,
    /// Local time, `YYYY-MM-DDThh:mm:ss`.
    pub start: String,
    pub end: String,
    /// Ask the recorder to send faster than real time (RTSP `Scale`, 1 to
    /// 8). Recorders that ignore it send at normal speed; the clip is the
    /// same either way.
    #[serde(default)]
    pub speed: Option<f32>,
    /// Where to save, chosen in the "Save as" dialog: a full path ending in
    /// .mp4. Empty or missing: the clip folder (Settings), with a generated name.
    #[serde(default)]
    pub path: Option<String>,
}

/// Checks a chosen save path: absolute, `.mp4`, in an existing folder.
fn chosen_path(p: &str) -> AppResult<PathBuf> {
    let path = PathBuf::from(p.trim());
    let ok_ext = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
    if !path.is_absolute() || !ok_ext || p.len() > 400 || p.chars().any(char::is_control) {
        return Err(AppError::invalid("choose where to save the clip as an .mp4 file"));
    }
    if !path.parent().is_some_and(|d| d.is_dir()) {
        return Err(AppError::invalid("the folder chosen for the clip does not exist"));
    }
    Ok(path)
}

fn main_profile() -> StreamProfile {
    StreamProfile::Main
}

fn parse(label: &str, s: &str) -> AppResult<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s.trim(), TIME_FORMAT)
        .map_err(|_| AppError::invalid(format!("{label} must look like 2026-11-16T08:00:00")))
}

/// Queues an export and returns its job. The file appears in the exports
/// folder when the job is done.
pub async fn export_device_clip(core: &Core, token: &str, req: ExportRequest) -> AppResult<ExportJob> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::EXPORT_VIDEO, req.channel_id).await?;
    let (start, end) = (parse("start", &req.start)?, parse("end", &req.end)?);
    if end <= start || end - start > chrono::Duration::hours(MAX_CLIP_HOURS) {
        return Err(AppError::invalid(format!("export a range of up to {MAX_CLIP_HOURS} hours")));
    }
    let scale = super::device_playback::speed(req.speed)?;
    if scale < 1.0 {
        return Err(AppError::invalid("an export cannot be slower than normal speed"));
    }
    let target = req.path.as_deref().filter(|p| !p.trim().is_empty()).map(chosen_path).transpose()?;
    let channel = repo::get_channel(&core.db, req.channel_id).await?;
    let device = repo::get_device(&core.db, channel.device_id).await?;
    if !drivers::supports(&device.driver) {
        return Err(AppError::Unsupported(
            "export from the recorder is available for Dahua and Hikvision devices".into(),
        ));
    }
    let exports = &core.exports;
    let id = exports.next.fetch_add(1, Ordering::Relaxed) + 1;
    let job = ExportJob {
        id,
        channel_id: req.channel_id,
        camera: channel.name.clone(),
        device: device.name.clone(),
        start: start.format(TIME_FORMAT).to_string(),
        end: end.format(TIME_FORMAT).to_string(),
        state: JobState::Queued,
        progress: 0.0,
        bytes: 0,
        file: String::new(),
        sha256: String::new(),
        message: String::new(),
        requested_by: s.username.clone(),
    };
    {
        let mut jobs = exports.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.insert(id, job.clone());
        // Keep the list from growing over weeks: drop the oldest finished
        // jobs beyond the most recent KEEP_JOBS (running ones always stay).
        let excess = jobs.len().saturating_sub(KEEP_JOBS);
        let old: Vec<u32> = jobs
            .iter()
            .filter(|(_, j)| matches!(j.state, JobState::Done | JobState::Failed | JobState::Cancelled))
            .map(|(k, _)| *k)
            .take(excess)
            .collect();
        for k in old {
            jobs.remove(&k);
        }
    }
    let (cancel_tx, cancel_rx) = watch::channel(false);
    exports.cancels.lock().unwrap_or_else(|e| e.into_inner()).insert(id, cancel_tx);
    audit_ok(
        core,
        &s,
        "export.device_clip_started",
        format!("channel:{}", req.channel_id),
        json!({ "job": id, "start": job.start, "end": job.end }),
    )
    .await;
    let core = core.self_arc();
    let actor = s.actor();
    tokio::spawn(async move {
        // None: the recorder clock was never checked; 0 is assumed and the report says so.
        let skew = device.clock_skew_secs;
        run_job(&core, &actor, id, device.id, req.profile, (start, end, scale), skew, target, cancel_rx).await;
    });
    Ok(job)
}

/// Whether a user may see or cancel an export job (SEC-05): the camera must
/// be in their scope, and the job must be theirs unless they manage users.
fn may_see_job(
    s: &crate::security::session::Session,
    scope: &Option<std::collections::HashSet<i64>>,
    job: &ExportJob,
) -> bool {
    let in_scope = scope.as_ref().is_none_or(|set| set.contains(&job.channel_id));
    let own = job.requested_by == s.username || s.has(p::USERS_MANAGE);
    in_scope && own
}

pub async fn list_device_exports(core: &Core, token: &str) -> AppResult<Vec<ExportJob>> {
    let s = session(core, token)?;
    super::permit(core, &s, p::EXPORT_VIDEO).await?;
    let scope = super::channel_scope(core, &s).await?;
    Ok(core.exports.list().into_iter().filter(|j| may_see_job(&s, &scope, j)).collect())
}

/// Opens Explorer at a finished export with its file selected. Only a job's
/// own file can be shown, never a path from the caller.
pub async fn reveal_device_export(core: &Core, token: &str, id: u32) -> AppResult<()> {
    let s = session(core, token)?;
    super::permit(core, &s, p::EXPORT_VIDEO).await?;
    let scope = super::channel_scope(core, &s).await?;
    let job =
        core.exports.get(id).filter(|j| may_see_job(&s, &scope, j)).ok_or_else(|| AppError::not_found("export"))?;
    let file = PathBuf::from(&job.file);
    if job.file.is_empty() || !file.exists() {
        return Err(AppError::invalid("the exported file is no longer there"));
    }
    #[cfg(windows)]
    std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", file.display()))
        .spawn()
        .map_err(|e| AppError::internal(format!("Explorer could not be opened: {e}")))?;
    Ok(())
}

pub async fn cancel_device_export(core: &Core, token: &str, id: u32) -> AppResult<()> {
    let s = session(core, token)?;
    super::permit(core, &s, p::EXPORT_VIDEO).await?;
    let scope = super::channel_scope(core, &s).await?;
    // Someone else's job, or a camera out of scope, looks like no job at all.
    let job =
        core.exports.get(id).filter(|j| may_see_job(&s, &scope, j)).ok_or_else(|| AppError::not_found("export"))?;
    if !matches!(job.state, JobState::Queued | JobState::Running) {
        return Err(AppError::invalid("the export has already finished"));
    }
    if let Some(tx) = core.exports.cancels.lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
        let _ = tx.send(true);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_job(
    core: &Arc<Core>,
    actor: &Actor,
    id: u32,
    device_id: i64,
    profile: StreamProfile,
    (start, end, scale): (NaiveDateTime, NaiveDateTime, f32),
    skew: Option<i64>,
    target: Option<PathBuf>,
    mut cancel: watch::Receiver<bool>,
) {
    let exports = &core.exports;
    // Wait for a slot (10 in all, 2 per recorder).
    let total = exports.total();
    let device = exports.device(device_id);
    let slots = tokio::select! {
        _ = cancel.wait_for(|c| *c) => None,
        p = async { (total.acquire_owned().await, device.acquire_owned().await) } => Some(p),
    };
    let Some((Ok(_t), Ok(_d))) = slots else {
        exports.update(id, |j| j.state = JobState::Cancelled);
        exports.cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        return;
    };
    exports.update(id, |j| j.state = JobState::Running);
    let Some(job) = exports.get(id) else { return };
    let result = pull(core, id, &job, profile, (start, end, scale), skew, target, &mut cancel).await;
    let (state, outcome) = match &result {
        Ok(_) => (JobState::Done, Outcome::Success),
        Err(e) if e == "cancelled" => (JobState::Cancelled, Outcome::Failure),
        Err(_) => (JobState::Failed, Outcome::Failure),
    };
    // The finished job as it is now: once marked finished it may be pruned
    // from the list by another export starting, so it is not read back.
    let mut finished = job;
    exports.update(id, |j| {
        j.state = state.clone();
        match &result {
            Ok(note) => {
                j.progress = 1.0;
                j.message = note.clone();
            }
            Err(e) => j.message = e.clone(),
        }
        finished = j.clone();
    });
    exports.cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    let job = finished;
    tracing::info!(job = id, state = ?job.state, bytes = job.bytes, "recorder export finished");
    core.audit
        .record_best_effort(
            actor,
            "export.device_clip",
            &format!("channel:{}", job.channel_id),
            outcome,
            json!({ "job": id, "file": job.file, "sha256": job.sha256, "bytes": job.bytes, "message": job.message }),
        )
        .await;
}

/// Pulls the clip and writes the file and its report. Returns a note for a
/// clip that ended early, or the reason it failed.
#[allow(clippy::too_many_arguments)]
async fn pull(
    core: &Arc<Core>,
    id: u32,
    job: &ExportJob,
    profile: StreamProfile,
    (start, end, scale): (NaiveDateTime, NaiveDateTime, f32),
    skew: Option<i64>,
    target: Option<PathBuf>,
    cancel: &mut watch::Receiver<bool>,
) -> Result<String, String> {
    let path = match target {
        // The chosen file; an existing one is never overwritten (an earlier
        // export may be evidence): "-2" is added instead.
        Some(t) => {
            let dir = t.parent().map(Path::to_path_buf).unwrap_or_default();
            let name = t.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            unique_path(&dir, &name)
        }
        None => {
            let clip_dir = crate::api::files::clip_dir(core).await;
            tokio::fs::create_dir_all(&clip_dir).await.map_err(|e| e.to_string())?;
            unique_path(&clip_dir, &clip_name(&job.camera, &job.device, start, end))
        }
    };
    let range_secs = (end - start).num_seconds().max(1) as f64;
    let parts = part_count((end - start).num_seconds());
    if parts > 1 {
        return pull_parts(core, id, job, profile, (start, end, scale), skew, path, cancel, parts).await;
    }
    let shift = chrono::Duration::seconds(skew.unwrap_or(0));
    let playback = core.streams.playbacks().insert(PlaybackEntry {
        channel_id: job.channel_id,
        device_start: start + shift,
        device_end: end + shift,
        played: Duration::ZERO,
        scale,
        download: true,
    });
    let key = StreamKey { channel_id: job.channel_id, profile, playback };
    let mut sub = core.streams.subscribe(key);
    // Recorders may send at normal speed; allow for reconnections.
    let deadline = Instant::now() + Duration::from_secs_f64(range_secs * 2.0 + 120.0);
    let mut writer: Option<ClipWriter> = None;
    let mut config: Option<Arc<VideoConfig>> = None;
    let mut note = String::new();
    let mut gaps = GapTracker::default();

    let outcome: Result<(), String> = async {
        loop {
            let packet = tokio::select! {
                _ = cancel.wait_for(|c| *c) => return Err("cancelled".to_string()),
                _ = tokio::time::sleep_until(deadline.into()) => {
                    return Err("the recorder did not deliver the clip in time".to_string())
                }
                p = sub.next() => p,
            };
            match packet {
                None => break,
                Some(Packet::Config(c)) => {
                    if c.sample_entry.is_empty() {
                        return Err(format!("{} video cannot be written to MP4", c.codec.label()));
                    }
                    if let Some(old) = &config {
                        if old.sample_entry != c.sample_entry && writer.is_some() {
                            note = "the stream format changed; the clip ends there".into();
                            break;
                        }
                    }
                    config = Some(c);
                }
                Some(Packet::Frame(frame)) => {
                    let Some(cfg) = &config else { continue };
                    if writer.is_none() {
                        if !frame.key {
                            continue;
                        }
                        writer = Some(
                            ClipWriter::create(&path, cfg).await.map_err(|e| format!("cannot write the file: {e}"))?,
                        );
                    }
                    let w = writer.as_mut().expect("created above");
                    gaps.observe(frame.pts_us);
                    w.push(frame).await.map_err(|e| format!("cannot write the file: {e}"))?;
                    let done = (w.media_secs() / range_secs).min(1.0) as f32;
                    core.exports.update(id, |j| {
                        j.progress = done.min(0.99);
                        j.bytes = w.bytes;
                        j.file = path.display().to_string();
                    });
                    if w.media_secs() >= range_secs {
                        break;
                    }
                }
                Some(Packet::State(SessionState::Stopped)) => break,
                Some(Packet::State(SessionState::Error(m))) => return Err(m),
                Some(Packet::State(SessionState::AuthFailed)) => {
                    return Err("the recorder rejected the user name or password".into())
                }
                Some(Packet::State(SessionState::Reconnecting(_))) => gaps.reconnected(),
                Some(Packet::State(_)) => {}
            }
        }
        Ok(())
    }
    .await;
    drop(sub); // the playback session closes once unused

    let Some(w) = writer else {
        return Err(match outcome {
            Err(e) => e,
            Ok(()) => "the recorder has no video in this range".into(),
        });
    };
    let media = w.media_secs();
    let finished = w.finish().await.map_err(|e| format!("cannot finish the file: {e}"));
    if let Err(e) = outcome {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(e);
    }
    let (bytes, sha) = finished?;
    let gaps = GapSummary {
        count: gaps.count,
        missing_us: gaps.missing_us,
        reconnects: gaps.reconnects,
        unverified_joints: 0,
    };
    write_report(core, id, job, &path, (bytes, sha), media, note, gaps, skew, range_secs).await
}

/// Gap and joint figures for the report.
#[derive(Debug, Default, Clone, Copy)]
struct GapSummary {
    count: u32,
    missing_us: i64,
    reconnects: u32,
    unverified_joints: u32,
}

/// The job and report note when the recorder clock offset was never measured
/// (0 was assumed, so times may be off by the recorder's drift).
fn clock_note(skew: Option<i64>) -> Option<&'static str> {
    skew.is_none().then_some("the recorder clock was not checked; times may be off by its drift")
}

/// Writes the JSON report beside the clip and finishes the job record.
#[allow(clippy::too_many_arguments)]
async fn write_report(
    core: &Arc<Core>,
    id: u32,
    job: &ExportJob,
    path: &Path,
    (bytes, sha): (u64, String),
    media: f64,
    mut note: String,
    gaps: GapSummary,
    skew: Option<i64>,
    range_secs: f64,
) -> Result<String, String> {
    if note.is_empty() && media + 2.0 < range_secs {
        note = format!("the recorder had video for {:.0} s of the {:.0} s requested", media, range_secs);
    }
    // C7: a clip used as evidence must say where it is not continuous.
    if gaps.count > 0 {
        let gap_note =
            format!("{} gap(s) in the video, {:.1} s missing in total", gaps.count, gaps.missing_us as f64 / 1e6);
        note = if note.is_empty() { gap_note } else { format!("{note}; {gap_note}") };
    }
    if gaps.unverified_joints > 0 {
        let j = format!(
            "{} joint(s) between the parts copied in parallel could not be matched exactly; \
             a second or two may repeat or be missing there",
            gaps.unverified_joints
        );
        note = if note.is_empty() { j } else { format!("{note}; {j}") };
    }
    if gaps.reconnects > 0 {
        let r = format!(
            "the connection to the recorder was re-established {} time(s); continuity across those points \
             is not verified, compare with the recorder's timeline",
            gaps.reconnects
        );
        note = if note.is_empty() { r } else { format!("{note}; {r}") };
    }
    // An unknown clock offset is not hidden behind a 0 in the report.
    let clock_checked = skew.is_some();
    if let Some(c) = clock_note(skew) {
        note = if note.is_empty() { c.to_string() } else { format!("{note}; {c}") };
    }
    let report = json!({
        "file": path.file_name().map(|n| n.to_string_lossy().to_string()),
        "sha256": sha,
        "bytes": bytes,
        "camera": job.camera,
        "recorder": job.device,
        "channel_id": job.channel_id,
        "start_local": job.start,
        "end_local": job.end,
        "recorder_clock_skew_secs": skew.unwrap_or(0),
        "recorder_clock_checked": clock_checked,
        "media_seconds": (media * 10.0).round() / 10.0,
        "gaps": gaps.count,
        "reconnects": gaps.reconnects,
        "unverified_joints": gaps.unverified_joints,
        "gap_seconds": (gaps.missing_us as f64 / 1e5).round() / 10.0,
        "exported_by": job.requested_by,
        "exported_at": crate::db::now(),
        "note": note,
        "software": concat!("Sentravue ", env!("CARGO_PKG_VERSION")),
    });
    // Never replaces an existing file (it may be another export's report).
    let report_path = path.with_extension("json");
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&report_path)
        .await
        .map_err(|e| format!("cannot write the report: {e}"))?;
    tokio::io::AsyncWriteExt::write_all(&mut file, &serde_json::to_vec_pretty(&report).unwrap_or_default())
        .await
        .map_err(|e| format!("cannot write the report: {e}"))?;
    core.exports.update(id, |j| {
        j.bytes = bytes;
        j.sha256 = sha.clone();
        j.file = path.display().to_string();
    });
    Ok(note)
}

// ---- parallel copy (like a download manager) ---------------------------------
//
// A long clip is split into parts copied at the same time over separate
// playback connections, then joined into one MP4. The operator sees one job.
// Each part but the last runs PART_OVERLAP_SECS into the next one. Both come
// from the same recording on the recorder, so the next part's first key frame
// is byte-identical to a key frame in this part's tail: finding it gives the
// exact joint (no repeated or missing video). A joint that cannot be matched
// is joined end to end and named in the report.

/// Clips this long or longer are copied in parts.
const PART_MIN_SECS: i64 = 10 * 60;
/// Each part is at least this long.
const PART_LEN_SECS: i64 = 5 * 60;
const MAX_PARTS: i64 = 4;
const PART_OVERLAP_SECS: i64 = 15;
/// A part with no video this long after it starts is put back in the queue:
/// the recorder serves fewer playbacks at once than were opened (seen on a
/// busy NVR, .52), so the copy continues with fewer parts at a time.
const PART_FIRST_FRAME: Duration = Duration::from_secs(45);
/// Error text of a part that got no connection in time (requeued, not failed).
const PART_BUSY: &str = "recorder busy";

/// Parts for a clip of `secs` seconds (1: copied in one go).
fn part_count(secs: i64) -> usize {
    if secs < PART_MIN_SECS {
        return 1;
    }
    (secs / PART_LEN_SECS).clamp(1, MAX_PARTS) as usize
}

/// `n` ranges covering [start, end); all but the last run on by the overlap.
fn split_parts(start: NaiveDateTime, end: NaiveDateTime, n: usize) -> Vec<(NaiveDateTime, NaiveDateTime)> {
    let total = (end - start).num_seconds();
    let step = total / n as i64;
    (0..n as i64)
        .map(|i| {
            let s = start + chrono::Duration::seconds(step * i);
            let e = if i + 1 == n as i64 {
                end
            } else {
                (start + chrono::Duration::seconds(step * (i + 1) + PART_OVERLAP_SECS)).min(end)
            };
            (s, e)
        })
        .collect()
}

fn hash32(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&Sha256::digest(data));
    out
}

/// One copied part: its frames in a temporary file.
struct Part {
    path: PathBuf,
    config: Option<Arc<VideoConfig>>,
    first_key: Option<[u8; 32]>,
    first_pts: i64,
    frames: u64,
    gaps: GapTracker,
}

/// Temporary frame file: per frame, key (u8), pts (i64), length (u32), data.
struct PartReader {
    r: tokio::io::BufReader<tokio::fs::File>,
}

impl PartReader {
    async fn open(path: &Path) -> std::io::Result<PartReader> {
        Ok(PartReader { r: tokio::io::BufReader::new(tokio::fs::File::open(path).await?) })
    }

    async fn next(&mut self) -> std::io::Result<Option<(bool, i64, Vec<u8>)>> {
        use tokio::io::AsyncReadExt;
        let key = match self.r.read_u8().await {
            Ok(k) => k != 0,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        };
        let pts = self.r.read_i64().await?;
        let len = self.r.read_u32().await? as usize;
        let mut data = vec![0u8; len];
        self.r.read_exact(&mut data).await?;
        Ok(Some((key, pts, data)))
    }
}

/// Copies one part into `path`; `done_us` follows its media time.
#[allow(clippy::too_many_arguments)]
async fn copy_part(
    core: Arc<Core>,
    channel_id: i64,
    profile: StreamProfile,
    (start, end, scale): (NaiveDateTime, NaiveDateTime, f32),
    skew: i64,
    path: PathBuf,
    mut cancel: watch::Receiver<bool>,
    done_us: Arc<std::sync::atomic::AtomicI64>,
) -> Result<Part, String> {
    let shift = chrono::Duration::seconds(skew);
    let playback = core.streams.playbacks().insert(PlaybackEntry {
        channel_id,
        device_start: start + shift,
        device_end: end + shift,
        played: Duration::ZERO,
        scale,
        download: true,
    });
    let mut sub = core.streams.subscribe(StreamKey { channel_id, profile, playback });
    let span_us = (end - start).num_seconds().max(1) * 1_000_000;
    let deadline = Instant::now() + Duration::from_secs_f64(span_us as f64 / 1e6 * 2.0 + 120.0);
    let file = tokio::fs::File::create(&path).await.map_err(|e| format!("cannot write a temporary file: {e}"))?;
    let mut out = tokio::io::BufWriter::new(file);
    let mut part = Part {
        path: path.clone(),
        config: None,
        first_key: None,
        first_pts: 0,
        frames: 0,
        gaps: GapTracker::default(),
    };
    let first_frame_by = Instant::now() + PART_FIRST_FRAME;
    let result: Result<(), String> = async {
        loop {
            let waiting_first = part.frames == 0;
            let packet = tokio::select! {
                _ = cancel.wait_for(|c| *c) => return Err("cancelled".to_string()),
                _ = tokio::time::sleep_until(first_frame_by.into()), if waiting_first => {
                    return Err(PART_BUSY.to_string())
                }
                _ = tokio::time::sleep_until(deadline.into()) => {
                    return Err("the recorder did not deliver the clip in time".to_string())
                }
                p = sub.next() => p,
            };
            match packet {
                None => break,
                Some(Packet::Config(c)) => {
                    if c.sample_entry.is_empty() {
                        return Err(format!("{} video cannot be written to MP4", c.codec.label()));
                    }
                    if part.frames > 0 && part.config.as_ref().is_some_and(|old| old.sample_entry != c.sample_entry) {
                        break; // the format changed: this part ends there
                    }
                    part.config = Some(c);
                }
                Some(Packet::Frame(f)) => {
                    if part.config.is_none() || (part.frames == 0 && !f.key) {
                        continue;
                    }
                    let data = f.data();
                    if part.frames == 0 {
                        part.first_pts = f.pts_us;
                        part.first_key = Some(hash32(data));
                    }
                    part.gaps.observe(f.pts_us);
                    let io = async {
                        out.write_u8(f.key as u8).await?;
                        out.write_i64(f.pts_us).await?;
                        out.write_u32(data.len() as u32).await?;
                        out.write_all(data).await
                    };
                    io.await.map_err(|e| format!("cannot write a temporary file: {e}"))?;
                    part.frames += 1;
                    let media = f.pts_us - part.first_pts;
                    done_us.store(media.min(span_us), Ordering::Relaxed);
                    if media >= span_us {
                        break;
                    }
                }
                Some(Packet::State(SessionState::Stopped)) => break,
                Some(Packet::State(SessionState::Error(m))) => return Err(m),
                Some(Packet::State(SessionState::AuthFailed)) => {
                    return Err("the recorder rejected the user name or password".into())
                }
                Some(Packet::State(SessionState::Reconnecting(_))) => part.gaps.reconnected(),
                Some(Packet::State(_)) => {}
            }
        }
        Ok(())
    }
    .await;
    drop(sub);
    out.flush().await.map_err(|e| format!("cannot write a temporary file: {e}"))?;
    result.map(|()| part)
}

/// Copies the clip in `n` parts at once and joins them into `path`.
#[allow(clippy::too_many_arguments)]
async fn pull_parts(
    core: &Arc<Core>,
    id: u32,
    job: &ExportJob,
    profile: StreamProfile,
    (start, end, scale): (NaiveDateTime, NaiveDateTime, f32),
    skew: Option<i64>,
    path: PathBuf,
    cancel: &mut watch::Receiver<bool>,
    n: usize,
) -> Result<String, String> {
    let range_secs = (end - start).num_seconds().max(1) as f64;
    let ranges = split_parts(start, end, n);
    let total_us: i64 = ranges.iter().map(|(s, e)| (*e - *s).num_seconds() * 1_000_000).sum();
    let done: Vec<Arc<std::sync::atomic::AtomicI64>> =
        (0..n).map(|_| Arc::new(std::sync::atomic::AtomicI64::new(0))).collect();
    let temp = |i: usize| path.with_extension(format!("part{i}.tmp"));
    let mut tasks = tokio::task::JoinSet::new();
    let mut queue: std::collections::VecDeque<usize> = (0..n).collect();
    // Parts running at once; lowered when the recorder leaves one waiting.
    let mut limit = n;
    let mut busy_retries = 0u32;
    let spawn = |tasks: &mut tokio::task::JoinSet<(usize, Result<Part, String>)>, i: usize| {
        let (s, e) = ranges[i];
        let (core, c, d, tmp, channel_id) = (core.clone(), cancel.clone(), done[i].clone(), temp(i), job.channel_id);
        d.store(0, Ordering::Relaxed);
        tasks.spawn(async move {
            (i, copy_part(core, channel_id, profile, (s, e, scale), skew.unwrap_or(0), tmp, c, d).await)
        });
    };
    while tasks.len() < limit {
        let Some(i) = queue.pop_front() else { break };
        spawn(&mut tasks, i);
    }
    let mut parts: Vec<Option<Part>> = (0..n).map(|_| None).collect();
    let mut failure: Option<String> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        tokio::select! {
            r = tasks.join_next() => match r {
                None => break,
                Some(Ok((i, Ok(p)))) => {
                    parts[i] = Some(p);
                    while failure.is_none() && tasks.len() < limit {
                        let Some(j) = queue.pop_front() else { break };
                        spawn(&mut tasks, j);
                    }
                }
                Some(Ok((i, Err(e)))) if e == PART_BUSY && failure.is_none() => {
                    // The recorder did not serve this part: run it later, with
                    // one part fewer at a time. Alone and still no video: fail.
                    busy_retries += 1;
                    if (tasks.is_empty() && limit == 1) || busy_retries > 2 * n as u32 {
                        failure = Some("the recorder did not start sending the clip".into());
                        tasks.abort_all();
                    } else {
                        limit = limit.saturating_sub(1).max(1);
                        queue.push_back(i);
                        tracing::info!(job = id, part = i, limit, "recorder left a part waiting; continuing with fewer parts at once");
                        while tasks.len() < limit {
                            let Some(j) = queue.pop_front() else { break };
                            spawn(&mut tasks, j);
                        }
                    }
                }
                Some(Ok((_, Err(e)))) => {
                    if failure.is_none() {
                        failure = Some(e);
                        tasks.abort_all();
                    }
                }
                Some(Err(e)) => {
                    if failure.is_none() && !e.is_cancelled() {
                        failure = Some(e.to_string());
                    }
                }
            },
            _ = tick.tick() => {
                let copied: i64 = done.iter().map(|d| d.load(Ordering::Relaxed)).sum();
                let p = (copied as f64 / total_us.max(1) as f64 * 0.95) as f32;
                // Bytes copied so far: the part files as they grow (they
                // include the short overlaps, so slightly more than the clip).
                let bytes: u64 = (0..n).filter_map(|i| std::fs::metadata(temp(i)).ok()).map(|m| m.len()).sum();
                core.exports.update(id, |j| {
                    j.progress = p.min(0.95);
                    j.bytes = bytes;
                    j.file = path.display().to_string();
                });
            }
        }
    }
    let cleanup = || async {
        for i in 0..n {
            let _ = tokio::fs::remove_file(temp(i)).await;
        }
    };
    if let Some(e) = failure {
        cleanup().await;
        return Err(e);
    }
    let parts: Vec<Part> = parts.into_iter().flatten().filter(|p| p.frames > 0).collect();
    let Some(cfg) = parts.first().and_then(|p| p.config.clone()) else {
        cleanup().await;
        return Err("the recorder has no video in this range".into());
    };
    let joined = join_parts(&parts, &cfg, &path).await;
    cleanup().await;
    let (bytes, sha, media, mut gaps, note) = match joined {
        Ok(v) => v,
        Err(e) => {
            let _ = tokio::fs::remove_file(&path).await;
            return Err(e);
        }
    };
    for p in &parts {
        gaps.count += p.gaps.count;
        gaps.missing_us += p.gaps.missing_us;
        gaps.reconnects += p.gaps.reconnects;
    }
    write_report(core, id, job, &path, (bytes, sha), media, note, gaps, skew, range_secs).await
}

/// Joins the parts in order at their matching key frames.
async fn join_parts(
    parts: &[Part],
    cfg: &Arc<VideoConfig>,
    path: &Path,
) -> Result<(u64, String, f64, GapSummary, String), String> {
    let io = |e: std::io::Error| format!("cannot write the file: {e}");
    let mut writer = ClipWriter::create(path, cfg).await.map_err(io)?;
    let mut gaps = GapSummary::default();
    let mut note = String::new();
    let mut offset = 0i64;
    for (i, part) in parts.iter().enumerate() {
        if part.config.as_ref().is_some_and(|c| c.sample_entry != cfg.sample_entry) {
            note = "the stream format changed; the clip ends there".into();
            break;
        }
        let next = parts.get(i + 1);
        let mut reader = PartReader::open(&part.path).await.map_err(io)?;
        let mut last_out: Option<i64> = None;
        let mut spacing = 40_000i64;
        let mut joint: Option<i64> = None;
        while let Some((key, pts, data)) = reader.next().await.map_err(io)? {
            let out = pts + offset;
            if key && i > 0 && last_out.is_none() {
                // First frame of a joined part: already placed by `offset`.
            } else if key && next.is_some_and(|n| n.first_key == Some(hash32(&data))) {
                joint = Some(out);
                break;
            }
            if let Some(l) = last_out {
                spacing = (out - l).clamp(1, 1_000_000);
            }
            last_out = Some(out);
            writer.push(Arc::new(Frame::new(&data, out, key))).await.map_err(io)?;
        }
        if let Some(n) = next {
            offset = match joint {
                Some(at) => at - n.first_pts,
                None => {
                    gaps.unverified_joints += 1;
                    last_out.unwrap_or(0) + spacing - n.first_pts
                }
            };
        }
    }
    let media = writer.media_secs();
    let (bytes, sha) = writer.finish().await.map_err(|e| format!("cannot finish the file: {e}"))?;
    Ok((bytes, sha, media, gaps, note))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_clips_are_split_into_overlapping_parts() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(part_count(5 * 60), 1);
        assert_eq!(part_count(9 * 60 + 59), 1);
        assert_eq!(part_count(10 * 60), 2);
        assert_eq!(part_count(2 * 3600), 4);
        let parts = split_parts(t("2026-11-17 10:00:00"), t("2026-11-17 12:00:00"), 4);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], (t("2026-11-17 10:00:00"), t("2026-11-17 10:30:15")));
        assert_eq!(parts[1].0, t("2026-11-17 10:30:00"));
        assert_eq!(parts[3], (t("2026-11-17 11:30:00"), t("2026-11-17 12:00:00")));
    }

    #[test]
    fn clip_names_are_safe_and_readable() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(
            clip_name("MB Reception", "Library NVR", t("2026-11-16 17:58:00"), t("2026-11-16 18:03:00")),
            "MB_Reception_Library_NVR_20261116_175800-180300.mp4"
        );
        // Same camera name on two recorders: two different names.
        assert_ne!(
            clip_name("Camera 01", "Gate NVR", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05")),
            clip_name("Camera 01", "Hostel DVR", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05"))
        );
        assert_eq!(
            clip_name("../..\\x", "..\\..", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05")),
            "x_20261116_000000-000005.mp4"
        );
        assert_eq!(
            clip_name("???", "", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05")),
            "Camera_20261116_000000-000005.mp4"
        );
        assert_eq!(
            clip_name("Cam  :  1", "NVR-2 (Main)", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05")),
            "Cam_1_NVR-2_Main_20261116_000000-000005.mp4"
        );
    }

    #[test]
    fn an_unchecked_recorder_clock_is_noted() {
        assert!(clock_note(None).is_some_and(|n| n.contains("not checked")));
        assert_eq!(clock_note(Some(0)), None, "checked, no offset");
        assert_eq!(clock_note(Some(-42)), None, "checked, corrected");
    }

    /// SEC-05: a user sees and cancels only their own exports of cameras in
    /// their scope; user managers see all.
    #[test]
    fn export_jobs_are_visible_by_scope_and_ownership() {
        use crate::security::session::Session;
        let job = |by: &str, ch: i64| ExportJob {
            id: 1,
            channel_id: ch,
            camera: "Cam".into(),
            device: "NVR".into(),
            start: String::new(),
            end: String::new(),
            state: JobState::Running,
            progress: 0.0,
            bytes: 0,
            file: String::new(),
            sha256: String::new(),
            message: String::new(),
            requested_by: by.into(),
        };
        let session = |name: &str, perms: &[&str]| {
            let mut s = Session::test_default();
            s.user_id = 1;
            s.username = name.into();
            s.role_id = 1;
            s.permissions = perms.iter().map(|p| p.to_string()).collect();
            s
        };
        let op = session("op", &[p::EXPORT_VIDEO]);
        let admin = session("admin", &[p::EXPORT_VIDEO, p::USERS_MANAGE]);
        let scope: Option<std::collections::HashSet<i64>> = Some([5].into_iter().collect());
        assert!(may_see_job(&op, &scope, &job("op", 5)), "own job, camera in scope");
        assert!(!may_see_job(&op, &scope, &job("someone", 5)), "someone else's job");
        assert!(!may_see_job(&op, &scope, &job("op", 6)), "camera out of scope");
        assert!(!may_see_job(&op, &Some(Default::default()), &job("op", 5)), "empty scope sees nothing");
        assert!(may_see_job(&admin, &None, &job("someone", 6)), "a user manager sees all");
    }

    #[test]
    fn gaps_in_the_video_are_counted() {
        let mut g = GapTracker::default();
        for pts in [0, 40_000, 80_000, 120_000] {
            g.observe(pts);
        }
        assert_eq!(g.count, 0, "regular frames are not gaps");
        g.observe(3_120_000); // 3 s jump
        g.observe(3_160_000);
        g.observe(5_500_000); // 2.34 s jump
        assert_eq!(g.count, 2);
        assert_eq!(g.missing_us, 3_000_000 + 2_340_000);

        // Fast playback with key frames only, 2 s apart: not gaps; a jump
        // well beyond that spacing is.
        let mut k = GapTracker::default();
        for i in 0..10 {
            k.observe(i * 2_000_000);
        }
        assert_eq!(k.count, 0, "regular 2 s key-frame spacing is not a gap");
        k.observe(9 * 2_000_000 + 20_000_000);
        assert_eq!(k.count, 1, "a 20 s jump is");

        // A reconnection starts a new timeline: its jump is not a gap.
        let mut r = GapTracker::default();
        for i in 0..5 {
            r.observe(i * 40_000);
        }
        r.reconnected();
        r.observe(500_000_000);
        r.observe(500_040_000);
        assert_eq!((r.count, r.reconnects), (0, 1));
    }

    #[test]
    fn existing_files_are_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.mp4"), b"x").unwrap();
        assert_eq!(unique_path(dir.path(), "a.mp4"), dir.path().join("a-2.mp4"));
        assert_eq!(unique_path(dir.path(), "b.mp4"), dir.path().join("b.mp4"));
    }

    #[test]
    fn an_existing_report_is_never_overwritten() {
        // Saving as config.mp4 next to an unrelated config.json must not
        // replace config.json with the clip's report.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), b"keep").unwrap();
        assert_eq!(unique_path(dir.path(), "config.mp4"), dir.path().join("config-2.mp4"));
        // An upper-case extension from the Save as dialog keeps its stem.
        assert_eq!(unique_path(dir.path(), "config.MP4"), dir.path().join("config-2.mp4"));
    }

    #[tokio::test]
    async fn leftover_part_files_are_removed_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
        for name in ["Gate_x.part0.tmp", "Gate_x.part3.tmp", "notes.tmp", "Gate_x.mp4"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
            std::fs::File::options().write(true).open(dir.path().join(name)).unwrap().set_modified(old).unwrap();
        }
        std::fs::write(dir.path().join("Gate_y.part1.tmp"), b"running").unwrap();
        remove_leftover_parts(dir.path().to_path_buf()).await;
        let mut left: Vec<String> =
            std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        left.sort();
        assert_eq!(
            left,
            ["Gate_x.mp4", "Gate_y.part1.tmp", "notes.tmp"],
            "old parts only; a running export's part stays"
        );
    }
}
