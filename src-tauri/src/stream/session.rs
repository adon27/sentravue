//! One camera stream: owns the connection task, reconnection policy and
//! statistics, and publishes into a `Hub`.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use retina::client::SessionGroup;
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

use super::dvrip::{self, DvripState};
use super::hub::Hub;
use super::rtsp::{self, RtspError, Sink};
use super::types::{Frame, PlaybackRegistry, SessionState, StreamKey, StreamSource, StreamStats, VideoConfig};
use crate::error::AppError;

pub type ResolveFuture = Pin<Box<dyn Future<Output = Result<StreamSource, AppError>> + Send>>;
/// Looks up where a stream lives. Supplied by the application layer so the
/// engine has no dependency on the device inventory or credential store.
pub type Resolver = Arc<dyn Fn(StreamKey) -> ResolveFuture + Send + Sync>;

#[derive(Debug, Clone)]
pub struct EngineEvent {
    pub key: StreamKey,
    pub state: SessionState,
}

/// Dependencies shared by every session.
pub struct EngineShared {
    pub resolver: Resolver,
    /// Bounds simultaneous connection attempts (prevents reconnect storms
    /// when, for example, a switch or recorder comes back).
    pub connect_limiter: Arc<Semaphore>,
    pub group: Arc<SessionGroup>,
    pub events: broadcast::Sender<EngineEvent>,
    pub epoch: Instant,
    /// Open recorder playbacks (see `StreamKey::playback`).
    pub playbacks: Arc<PlaybackRegistry>,
    /// What the Dahua private-protocol fallback has learned (which channels
    /// need it, which recorders refused a login).
    pub dvrip: Arc<DvripState>,
}

pub const BACKOFF_MIN: Duration = Duration::from_secs(1);
pub const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Retry interval after the device rejected the credentials. Deliberately
/// long: many recorders lock the account or the client address after a
/// handful of failed logins.
pub const AUTH_RETRY: Duration = Duration::from_secs(300);
pub const ERROR_RETRY: Duration = Duration::from_secs(60);
/// Retry interval when the device says the stream does not exist (404). The
/// answer is definite, and each attempt is a signed-in request to a recorder
/// that may count it, so it is not repeated every few seconds.
pub const NOT_FOUND_RETRY: Duration = Duration::from_secs(120);
/// Consecutive RTSP time-outs (without video) after which a Dahua channel
/// is tried over the private protocol.
pub const DVRIP_AFTER_TIMEOUTS: u32 = 2;
/// A playback interrupted with less than this left is treated as ended.
const PLAYBACK_TAIL: Duration = Duration::from_secs(2);
/// A connection that stayed up this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// Exponential backoff with jitter.
#[derive(Debug)]
pub struct Backoff {
    current: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { current: BACKOFF_MIN }
    }
}

impl Backoff {
    pub fn reset(&mut self) {
        self.current = BACKOFF_MIN;
    }

    /// Next delay: the current step with +/-25% jitter, then doubles.
    pub fn next_delay(&mut self) -> Duration {
        let base = self.current;
        self.current = (self.current * 2).min(BACKOFF_MAX);
        let mut b = [0u8; 2];
        crate::util::fill_random(&mut b);
        let r = u16::from_le_bytes(b) as f64 / u16::MAX as f64; // 0..=1
        base.mul_f64(0.75 + 0.5 * r)
    }
}

#[derive(Default)]
struct Rate {
    window_start: Option<Instant>,
    frames: u32,
    bytes: u64,
    fps: f32,
    kbps: u32,
}

#[derive(Default)]
struct Counters {
    frames: AtomicU64,
    bytes: AtomicU64,
    lost: AtomicU64,
    reconnects: AtomicU64,
    /// Milliseconds since the engine epoch of the last frame, plus one
    /// (zero means "no frame yet").
    last_frame_ms: AtomicU64,
    rate: Mutex<Rate>,
    /// First and last presentation time of the current connection
    /// attempt (`i64::MIN`: none yet); a playback uses them to resume.
    attempt_first_pts: AtomicI64,
    attempt_last_pts: AtomicI64,
    /// Last presentation time delivered by any attempt, plus one (zero:
    /// none yet); a resumed playback's timestamps continue just after it.
    delivered_last_pts: AtomicI64,
}

pub struct StreamSession {
    pub key: StreamKey,
    pub hub: Arc<Hub>,
    counters: Counters,
    created: Instant,
    epoch: Instant,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Set by the manager's reaper while the session has no consumers.
    pub(super) idle_since: Mutex<Option<Instant>>,
}

struct SessionSink {
    session: Arc<StreamSession>,
}

impl Sink for SessionSink {
    fn on_config(&mut self, config: Arc<VideoConfig>) {
        self.session.hub.publish_config(config);
    }

    fn on_frame(&mut self, frame: Frame, lost_packets: u16) {
        let s = &self.session;
        let len = frame.len() as u64;
        let _ =
            s.counters.attempt_first_pts.compare_exchange(i64::MIN, frame.pts_us, Ordering::Relaxed, Ordering::Relaxed);
        s.counters.attempt_last_pts.store(frame.pts_us, Ordering::Relaxed);
        s.counters.delivered_last_pts.store(frame.pts_us.max(0) + 1, Ordering::Relaxed);
        s.counters.frames.fetch_add(1, Ordering::Relaxed);
        s.counters.bytes.fetch_add(len, Ordering::Relaxed);
        if lost_packets > 0 {
            s.counters.lost.fetch_add(lost_packets as u64, Ordering::Relaxed);
        }
        let now = Instant::now();
        s.counters.last_frame_ms.store(now.duration_since(s.epoch).as_millis() as u64 + 1, Ordering::Relaxed);
        {
            let mut rate = s.counters.rate.lock().unwrap_or_else(|e| e.into_inner());
            let start = *rate.window_start.get_or_insert(now);
            rate.frames += 1;
            rate.bytes += len;
            let elapsed = now.duration_since(start);
            if elapsed >= Duration::from_secs(2) {
                let secs = elapsed.as_secs_f32();
                rate.fps = rate.frames as f32 / secs;
                rate.kbps = (rate.bytes as f32 * 8.0 / 1000.0 / secs) as u32;
                rate.frames = 0;
                rate.bytes = 0;
                rate.window_start = Some(now);
            }
        }
        s.hub.publish_frame(Arc::new(frame));
    }
}

impl StreamSession {
    pub fn new(key: StreamKey, epoch: Instant) -> Arc<StreamSession> {
        Arc::new(StreamSession {
            key,
            hub: Arc::new(Hub::new()),
            counters: Counters::default(),
            created: Instant::now(),
            epoch,
            task: Mutex::new(None),
            idle_since: Mutex::new(None),
        })
    }

    fn set_state(&self, shared: &EngineShared, state: SessionState) {
        if self.hub.state() == state {
            return;
        }
        if !matches!(state, SessionState::Live) {
            let mut rate = self.counters.rate.lock().unwrap_or_else(|e| e.into_inner());
            *rate = Rate::default();
        }
        self.hub.publish_state(state.clone());
        let _ = shared.events.send(EngineEvent { key: self.key, state });
    }

    /// Starts (or restarts) the connection task.
    pub fn start(self: &Arc<Self>, shared: Arc<EngineShared>) {
        let mut task = self.task.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = task.take() {
            old.abort();
        }
        let session = self.clone();
        *task = Some(tokio::spawn(async move { worker_restarting(session, shared).await }));
    }

    /// Stops the connection and ends every subscription.
    pub fn stop(&self, shared: &EngineShared) {
        if let Some(task) = self.task.lock().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
        self.set_state(shared, SessionState::Stopped);
    }

    pub fn stats(&self) -> StreamStats {
        let state = self.hub.state();
        let config = self.hub.config();
        let (fps, kbps) = {
            let rate = self.counters.rate.lock().unwrap_or_else(|e| e.into_inner());
            (rate.fps, rate.kbps)
        };
        let live = matches!(state, SessionState::Live);
        let last = self.counters.last_frame_ms.load(Ordering::Relaxed);
        let now_ms = self.epoch.elapsed().as_millis() as u64 + 1;
        StreamStats {
            channel_id: self.key.channel_id,
            profile: self.key.profile,
            state: state.name().to_string(),
            message: state.message().to_string(),
            codec: config.as_ref().map(|c| c.codec.label().to_string()).unwrap_or_default(),
            width: config.as_ref().map(|c| c.width).unwrap_or(0),
            height: config.as_ref().map(|c| c.height).unwrap_or(0),
            fps: if live { (fps * 10.0).round() / 10.0 } else { 0.0 },
            bitrate_kbps: if live { kbps } else { 0 },
            frames: self.counters.frames.load(Ordering::Relaxed),
            bytes: self.counters.bytes.load(Ordering::Relaxed),
            lost_packets: self.counters.lost.load(Ordering::Relaxed),
            dropped_for_viewers: self.hub.dropped(),
            reconnects: self.counters.reconnects.load(Ordering::Relaxed),
            subscribers: self.hub.subscriber_count(),
            uptime_secs: self.created.elapsed().as_secs(),
            last_frame_age_ms: (last > 0).then(|| now_ms.saturating_sub(last)),
        }
    }
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        if let Some(task) = self.task.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
    }
}

/// How to react to the end of a connection attempt.
pub fn after_failure(result: &Result<(), RtspError>, backoff: &mut Backoff) -> (SessionState, Duration) {
    match result {
        Ok(()) => (SessionState::Reconnecting("the device closed the stream".into()), backoff.next_delay()),
        Err(RtspError::Auth) => (SessionState::AuthFailed, AUTH_RETRY),
        Err(e @ (RtspError::Unsupported(_) | RtspError::BadAddress(_))) => {
            (SessionState::Error(e.to_string()), ERROR_RETRY)
        }
        Err(e) if e.to_string().ends_with("(404)") => (SessionState::Reconnecting(e.to_string()), NOT_FOUND_RETRY),
        Err(e) => (SessionState::Reconnecting(e.to_string()), backoff.next_delay()),
    }
}

/// Called once, when video first flows on a connection attempt.
fn playing<'a>(
    session: &'a StreamSession,
    shared: &'a EngineShared,
    permit: &'a mut Option<OwnedSemaphorePermit>,
    live_at: &'a mut Option<Instant>,
) -> impl FnMut() + Send + 'a {
    move || {
        permit.take();
        *live_at = Some(Instant::now());
        session.set_state(shared, SessionState::Live);
    }
}

/// Whether an RTSP failure (without video) should be followed at once by
/// a try over the Dahua private protocol: the recorder says the stream does
/// not exist (404), or it timed out `DVRIP_AFTER_TIMEOUTS` times in a row.
pub fn wants_dvrip(result: &Result<(), RtspError>, consecutive_timeouts: u32) -> bool {
    match result {
        Err(RtspError::Timeout(_)) => consecutive_timeouts >= DVRIP_AFTER_TIMEOUTS,
        Err(e @ RtspError::Connection(_)) => e.to_string().ends_with("(404)"),
        // Some older Dahua firmware (.63 on site) refuses RTSP sign-in with
        // the same user name and password it accepts on its web page and on
        // 37777, where SmartPSS plays it. One try over 37777: logins there
        // are one at a time per recorder, and a refusal there stops every
        // channel of the recorder (DvripState::blocked), so this cannot turn
        // into a burst of failed logins.
        Err(RtspError::Auth) => true,
        _ => false,
    }
}

/// One connection attempt: RTSP, or for a Dahua channel that RTSP refuses,
/// the private protocol (TCP 37777). A channel whose video came over the
/// private protocol uses it first from then on.
async fn connect_once(
    session: &Arc<StreamSession>,
    shared: &EngineShared,
    source: &StreamSource,
    permit: &mut Option<OwnedSemaphorePermit>,
    live_at: &mut Option<Instant>,
    rtsp_timeouts: &mut u32,
) -> Result<(), RtspError> {
    let channel_id = session.key.channel_id;
    let mut sink = SessionSink { session: session.clone() };
    let target = source.dvrip.as_ref().filter(|_| !session.key.is_playback());

    if let Some(t) = target.filter(|t| shared.dvrip.works(channel_id) && !shared.dvrip.blocked(&t.host)) {
        let r = dvrip::run(
            t,
            &source.username,
            &source.password,
            &shared.dvrip,
            shared.epoch,
            &mut sink,
            playing(session, shared, permit, live_at),
        )
        .await;
        match (&r, live_at.is_some()) {
            (_, true) | (Err(RtspError::Auth), _) => {}
            // The recorder accepted the request and sent nothing.
            (Err(RtspError::Timeout(_)), false) => shared.dvrip.note_no_video(channel_id),
            // No video this time: RTSP gets the next attempt again.
            _ => shared.dvrip.forget(channel_id),
        }
        return r;
    }

    // A recorder playback that reconnects resumes from the footage already
    // played: its timestamps carry on from there (media time), so the clock
    // and timeline do not jump by the outage (1x) or fall behind (8x).
    // Based on the last timestamp actually delivered (not on `played`, which
    // can be a little less), so a resumed playback never repeats or goes
    // back in time.
    let media_offset =
        session.key.is_playback().then(|| match session.counters.delivered_last_pts.load(Ordering::Relaxed) {
            0 => Duration::ZERO,
            last => Duration::from_micros((last - 1) as u64) + RESUME_STEP,
        });

    // A recorder playback of a Dahua channel known to need the private
    // protocol (its live video came that way) goes there directly.
    let pb = source.dvrip_playback.as_ref().filter(|_| session.key.is_playback());
    if let Some(pb) = pb.filter(|p| shared.dvrip.works(channel_id) && !shared.dvrip.blocked(&p.target.host)) {
        return dvrip_playback(session, shared, source, pb, media_offset.unwrap_or_default(), permit, live_at).await;
    }

    let r = rtsp::run(
        source,
        shared.group.clone(),
        shared.epoch,
        media_offset,
        &mut sink,
        playing(session, shared, permit, live_at),
    )
    .await;
    *rtsp_timeouts = match (&r, live_at.is_some()) {
        (Err(RtspError::Timeout(_)), false) => *rtsp_timeouts + 1,
        _ => 0,
    };
    if let Some(pb) = pb {
        // Some recorders serve only part of their channels over RTSP (404
        // for the rest, live and playback alike: .52 on site) and play them
        // over 37777, as SmartPSS does.
        if live_at.is_some() || !wants_dvrip(&r, *rtsp_timeouts) || shared.dvrip.blocked(&pb.target.host) {
            return r;
        }
        tracing::info!(
            channel = channel_id,
            rtsp = %r.as_ref().err().map(ToString::to_string).unwrap_or_default(),
            "RTSP refused this recorder playback; playing it over the Dahua private protocol (port {})",
            pb.target.port
        );
        let d = dvrip_playback(session, shared, source, pb, media_offset.unwrap_or_default(), permit, live_at).await;
        if live_at.is_some() {
            *rtsp_timeouts = 0;
            return d;
        }
        return match d {
            Err(RtspError::Auth) => d,
            Err(e) => {
                tracing::info!(channel = channel_id, error = %e, "the private protocol gave no playback either");
                r
            }
            Ok(()) => r,
        };
    }
    let Some(t) = target else { return r };
    if live_at.is_some()
        || !wants_dvrip(&r, *rtsp_timeouts)
        || shared.dvrip.blocked(&t.host)
        || shared.dvrip.recently_empty(channel_id)
    {
        return r;
    }
    tracing::info!(
        channel = channel_id,
        profile = session.key.profile.as_str(),
        rtsp = %r.as_ref().err().map(ToString::to_string).unwrap_or_default(),
        "RTSP refused this recorder channel; trying the Dahua private protocol (port {})",
        t.port
    );
    // Remembered as soon as video flows, not when the stream ends: a camera
    // still playing when the application closes must use 37777 first next
    // time too.
    let dvrip_state = shared.dvrip.clone();
    let mut on_playing = playing(session, shared, permit, live_at);
    let d = dvrip::run(t, &source.username, &source.password, &shared.dvrip, shared.epoch, &mut sink, move || {
        on_playing();
        dvrip_state.remember(channel_id);
    })
    .await;
    if live_at.is_some() {
        shared.dvrip.remember(channel_id);
        *rtsp_timeouts = 0;
        return d;
    }
    match d {
        // A refused login sets the longer wait.
        Err(RtspError::Auth) => d,
        Err(e) => {
            // Accepted but nothing sent (an empty recorder channel): not tried
            // again over 37777 for a while; RTSP retries go on.
            let empty = matches!(e, RtspError::Timeout(_));
            if empty {
                shared.dvrip.note_no_video(channel_id);
            }
            tracing::info!(
                channel = channel_id,
                error = %e,
                private_protocol_paused_s = if empty { dvrip::NO_VIDEO_RETRY.as_secs() } else { 0 },
                "the private protocol gave no video either"
            );
            r
        }
        Ok(()) => r,
    }
}

/// Plays a recorder playback over the private protocol: finds the files
/// with the recorder's own search, then plays them. A channel whose video
/// came this way uses it first from then on.
async fn dvrip_playback(
    session: &Arc<StreamSession>,
    shared: &EngineShared,
    source: &StreamSource,
    pb: &dvrip::PlaybackSource,
    media_offset: Duration,
    permit: &mut Option<OwnedSemaphorePermit>,
    live_at: &mut Option<Instant>,
) -> Result<(), RtspError> {
    let channel_id = session.key.channel_id;
    let plan = pb.plan().await?;
    let mut sink = SessionSink { session: session.clone() };
    let dvrip_state = shared.dvrip.clone();
    let mut on_playing = playing(session, shared, permit, live_at);
    dvrip::run_playback(
        &pb.target,
        &plan,
        &source.username,
        &source.password,
        &shared.dvrip,
        media_offset,
        pb.speed,
        &mut sink,
        move || {
            on_playing();
            dvrip_state.remember(channel_id);
        },
    )
    .await
}

/// Runs [`worker`], starting it again if it panics (a malformed packet in
/// the RTSP library, say). Without this the channel would stay "live" with
/// no video and its recording would wait forever.
async fn worker_restarting(session: Arc<StreamSession>, shared: Arc<EngineShared>) {
    use futures_util::FutureExt;
    let mut panics = 0u32;
    loop {
        let run = std::panic::AssertUnwindSafe(worker(session.clone(), shared.clone())).catch_unwind().await;
        if run.is_ok() {
            return;
        }
        panics += 1;
        tracing::error!(channel = session.key.channel_id, panics, "stream worker panicked; restarting it");
        session.set_state(&shared, SessionState::Reconnecting("internal error; reconnecting".into()));
        tokio::time::sleep(PANIC_RESTART_DELAY.saturating_mul(panics.min(12))).await;
    }
}

/// Gap left after the last played picture when a playback resumes, so its
/// timestamps keep increasing.
const RESUME_STEP: Duration = Duration::from_millis(40);

const PANIC_RESTART_DELAY: Duration = if cfg!(test) { Duration::from_millis(10) } else { Duration::from_secs(5) };

async fn worker(session: Arc<StreamSession>, shared: Arc<EngineShared>) {
    let mut backoff = Backoff::default();
    let mut rtsp_timeouts = 0u32;
    loop {
        session.set_state(&shared, SessionState::Connecting);
        // Wait for a connection slot. The slot is released as soon as video
        // flows, or when the attempt fails.
        let permit = match shared.connect_limiter.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => return, // engine shut down
        };
        let mut permit = Some(permit);
        let mut live_at: Option<Instant> = None;
        session.counters.attempt_first_pts.store(i64::MIN, Ordering::Relaxed);
        session.counters.attempt_last_pts.store(i64::MIN, Ordering::Relaxed);

        let result = match (shared.resolver)(session.key).await {
            Err(e) => Err(RtspError::BadAddress(e.to_string())),
            Ok(source) => connect_once(&session, &shared, &source, &mut permit, &mut live_at, &mut rtsp_timeouts).await,
        };
        drop(permit);

        if session.key.is_playback() {
            // The recorder closes a playback when the requested range ends:
            // that is the end, not a fault to reconnect from.
            if result.is_ok() {
                tracing::info!(
                    channel = session.key.channel_id,
                    playback = session.key.playback,
                    "playback reached the end"
                );
                session.set_state(&shared, SessionState::Stopped);
                return;
            }
            // A playback whose range cannot be played (closed, used up, not
            // a recorder) is finished, not retried every minute.
            if let Err(RtspError::BadAddress(reason)) = &result {
                session.set_state(&shared, SessionState::Error(reason.clone()));
                return;
            }
            // After a fault, resume where the video got to ...
            let first = session.counters.attempt_first_pts.load(Ordering::Relaxed);
            let last = session.counters.attempt_last_pts.load(Ordering::Relaxed);
            if first != i64::MIN && last > first {
                shared.playbacks.advance(session.key.playback, Duration::from_micros((last - first) as u64));
            }
            // ... unless (almost) nothing is left: some recorders simply
            // close the connection at the end instead of ending the stream.
            if shared.playbacks.remaining(session.key.playback).is_none_or(|r| r < PLAYBACK_TAIL) {
                tracing::info!(
                    channel = session.key.channel_id,
                    playback = session.key.playback,
                    "playback reached the end"
                );
                session.set_state(&shared, SessionState::Stopped);
                return;
            }
        }

        if live_at.map(|t| t.elapsed() >= STABLE_AFTER).unwrap_or(false) {
            backoff.reset();
        }
        let (state, delay) = after_failure(&result, &mut backoff);
        tracing::info!(
            channel = session.key.channel_id,
            profile = session.key.profile.as_str(),
            state = state.name(),
            reason = state.message(),
            retry_in_ms = delay.as_millis() as u64,
            "stream connection ended"
        );
        session.counters.reconnects.fetch_add(1, Ordering::Relaxed);
        session.set_state(&shared, state);
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_is_bounded_and_resets() {
        let mut b = Backoff::default();
        let mut previous_base = Duration::ZERO;
        for step in 0..12 {
            let base = b.current;
            let d = b.next_delay();
            assert!(d >= base.mul_f64(0.75) && d <= base.mul_f64(1.25), "step {step}: {d:?} vs {base:?}");
            assert!(base >= previous_base);
            assert!(base <= BACKOFF_MAX);
            previous_base = base;
        }
        assert_eq!(b.current, BACKOFF_MAX);
        b.reset();
        assert_eq!(b.current, BACKOFF_MIN);
    }

    #[test]
    fn private_protocol_is_tried_after_404_or_repeated_timeouts_only() {
        let not_found = Err(RtspError::Connection("no video from this camera (404)".into()));
        assert!(wants_dvrip(&not_found, 0));
        let timeout = Err(RtspError::Timeout("while connecting".into()));
        assert!(!wants_dvrip(&timeout, 1), "one time-out may be a passing network problem");
        assert!(wants_dvrip(&timeout, DVRIP_AFTER_TIMEOUTS));
        assert!(wants_dvrip(&Err(RtspError::Auth), 0), "an RTSP-only refusal gets one try on 37777");
        assert!(!wants_dvrip(&Err(RtspError::Connection("connection refused".into())), 9));
        assert!(!wants_dvrip(&Ok(()), 9));
    }

    #[test]
    fn failure_policy() {
        let mut b = Backoff::default();
        let (s, d) = after_failure(&Err(RtspError::Auth), &mut b);
        assert_eq!(s, SessionState::AuthFailed);
        assert_eq!(d, AUTH_RETRY, "auth failures must not be retried quickly");
        let missing = Err(crate::stream::rtsp::RtspError::Connection("no video from this camera (404)".into()));
        let (_, d) = after_failure(&missing, &mut b);
        assert_eq!(d, NOT_FOUND_RETRY, "a stream the device says does not exist is not retried quickly");
        let (s, d) = after_failure(&Err(RtspError::Unsupported("x".into())), &mut b);
        assert!(matches!(s, SessionState::Error(_)));
        assert_eq!(d, ERROR_RETRY);
        let (s, d) = after_failure(&Err(RtspError::Timeout("t".into())), &mut b);
        assert!(matches!(s, SessionState::Reconnecting(_)));
        assert!(d <= BACKOFF_MIN.mul_f64(1.25));
        let (s, _) = after_failure(&Ok(()), &mut b);
        assert!(matches!(s, SessionState::Reconnecting(_)));
    }
}
