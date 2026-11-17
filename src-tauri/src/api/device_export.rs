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

/// `MB_Reception_20261116_175800-180300.mp4`: letters, digits, `-` and `_`.
pub fn clip_name(camera: &str, start: NaiveDateTime, end: NaiveDateTime) -> String {
    let mut name: String =
        camera.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    name = name.trim_matches('_').chars().take(60).collect();
    if name.is_empty() {
        name = "Camera".into();
    }
    format!("{name}_{}-{}.mp4", start.format("%Y%m%d_%H%M%S"), end.format("%H%M%S"))
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let stem = name.trim_end_matches(".mp4");
    (2..10_000).map(|n| dir.join(format!("{stem}-{n}.mp4"))).find(|p| !p.exists()).unwrap_or(first)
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
}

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
            None => last + samples.len().checked_sub(2).map(|i| last - samples[i].time).unwrap_or(3600).max(1),
        };
        self.sequence += 1;
        let fragment = mp4::fragment(self.sequence, &samples, end);
        drop(samples);
        self.pending.clear();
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
        } else if frame.key {
            self.flush(Some(frame.pts_us)).await?;
        }
        self.last_pts = frame.pts_us;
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
    exports.jobs.lock().unwrap_or_else(|e| e.into_inner()).insert(id, job.clone());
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
        let skew = device.clock_skew_secs.unwrap_or(0);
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
    skew: i64,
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
        return;
    };
    exports.update(id, |j| j.state = JobState::Running);
    let job = exports.get(id).expect("job exists");
    let result = pull(core, id, &job, profile, (start, end, scale), skew, target, &mut cancel).await;
    let (state, outcome) = match &result {
        Ok(_) => (JobState::Done, Outcome::Success),
        Err(e) if e == "cancelled" => (JobState::Cancelled, Outcome::Failure),
        Err(_) => (JobState::Failed, Outcome::Failure),
    };
    exports.update(id, |j| {
        j.state = state.clone();
        match &result {
            Ok(note) => {
                j.progress = 1.0;
                j.message = note.clone();
            }
            Err(e) => j.message = e.clone(),
        }
    });
    exports.cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    let job = exports.get(id).expect("job exists");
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
    skew: i64,
    target: Option<PathBuf>,
    cancel: &mut watch::Receiver<bool>,
) -> Result<String, String> {
    let shift = chrono::Duration::seconds(skew);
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
    let range_secs = (end - start).num_seconds().max(1) as f64;
    // Recorders send at normal speed; allow for reconnections.
    let deadline = Instant::now() + Duration::from_secs_f64(range_secs * 2.0 + 120.0);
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
            unique_path(&clip_dir, &clip_name(&job.camera, start, end))
        }
    };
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
    if note.is_empty() && media + 2.0 < range_secs {
        note = format!("the recorder had video for {:.0} s of the {:.0} s requested", media, range_secs);
    }
    // C7: a clip used as evidence must say where it is not continuous.
    if gaps.count > 0 {
        let gap_note =
            format!("{} gap(s) in the video, {:.1} s missing in total", gaps.count, gaps.missing_us as f64 / 1e6);
        note = if note.is_empty() { gap_note } else { format!("{note}; {gap_note}") };
    }
    if gaps.reconnects > 0 {
        let r = format!(
            "the connection to the recorder was re-established {} time(s); continuity across those points \
             is not verified, compare with the recorder's timeline",
            gaps.reconnects
        );
        note = if note.is_empty() { r } else { format!("{note}; {r}") };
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
        "recorder_clock_skew_secs": skew,
        "media_seconds": (media * 10.0).round() / 10.0,
        "gaps": gaps.count,
        "reconnects": gaps.reconnects,
        "gap_seconds": (gaps.missing_us as f64 / 1e5).round() / 10.0,
        "exported_by": job.requested_by,
        "exported_at": crate::db::now(),
        "note": note,
        "software": concat!("CUL VMS ", env!("CARGO_PKG_VERSION")),
    });
    let report_path = path.with_extension("json");
    tokio::fs::write(&report_path, serde_json::to_vec_pretty(&report).unwrap_or_default())
        .await
        .map_err(|e| format!("cannot write the report: {e}"))?;
    core.exports.update(id, |j| {
        j.bytes = bytes;
        j.sha256 = sha.clone();
        j.file = path.display().to_string();
    });
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_names_are_safe_and_readable() {
        let t = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(
            clip_name("MB Reception", t("2026-11-16 17:58:00"), t("2026-11-16 18:03:00")),
            "MB_Reception_20261116_175800-180300.mp4"
        );
        assert_eq!(
            clip_name("../..\\x", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05")),
            "x_20261116_000000-000005.mp4"
        );
        assert_eq!(
            clip_name("???", t("2026-11-16 00:00:00"), t("2026-11-16 00:00:05")),
            "Camera_20261116_000000-000005.mp4"
        );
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
}
