//! Playback of recordings stored on the recorders themselves (Dahua NVR /
//! XVR, Hikvision DVR), as SmartPSS and iVMS-4200 do.
//!
//! - [`search_device_recordings`] builds the timeline for one camera.
//! - [`open_device_playback`] returns a media-plane ticket for a stream
//!   that plays from a chosen time. Seeking opens a new playback from the
//!   new time (both vendor apps do the same); the old one closes when its
//!   viewer disconnects.
//!
//! All times exchanged with the UI are this computer's local wall-clock
//! time. Recorder clocks drift, and a recorder stamps footage with its
//! own clock, so requests are shifted by the device's measured skew and
//! results shifted back. Footage that happened at 17:30 on .227 (3 h 47 min
//! slow) is found under 13:43 on the recorder, and shown at 17:30 here.

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{audit_ok, permit_channel, session};
use crate::app::Core;
use crate::devices::{drivers, repo};
use crate::error::{AppError, AppResult};
use crate::security::permissions as p;
use crate::stream::types::{PlaybackEntry, StreamKey, StreamProfile};

/// Longest range one search may cover.
pub const MAX_SEARCH_DAYS: i64 = 7;
/// Playback speeds offered (RTSP `Scale`), as in SmartPSS (1/4 to 8x).
pub const SPEEDS: &[f32] = &[0.25, 0.5, 1.0, 2.0, 4.0, 8.0];

/// Checks a requested speed; `None` means normal speed.
pub fn speed(requested: Option<f32>) -> AppResult<f32> {
    let s = requested.unwrap_or(1.0);
    if SPEEDS.iter().any(|v| (v - s).abs() < 1e-6) {
        Ok(s)
    } else {
        Err(AppError::invalid("speed must be one of 0.25, 0.5, 1, 2, 4 or 8"))
    }
}

/// Longest single playback request; the viewer reopens to go further.
pub const MAX_PLAYBACK_HOURS: i64 = 24;

const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";

fn parse_local(label: &str, s: &str) -> AppResult<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s.trim(), TIME_FORMAT)
        .map_err(|_| AppError::invalid(format!("{label} must look like 2026-11-16T08:00:00")))
}

fn fmt(t: NaiveDateTime) -> String {
    t.format(TIME_FORMAT).to_string()
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceSpan {
    /// This computer's local time, `YYYY-MM-DDThh:mm:ss`.
    pub start: String,
    pub end: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceRecordings {
    pub channel_id: i64,
    /// Device clock minus this computer's, applied to every time here.
    pub clock_skew_secs: i64,
    /// False when the skew could not be measured and 0 was assumed.
    pub skew_known: bool,
    pub spans: Vec<DeviceSpan>,
    /// The recorder's result limit was reached: later footage may be missing.
    pub truncated: bool,
}

/// Files one recorder search returns at most (the drivers' page size times
/// their page count); reaching it means the result was cut off.
const RECORDER_SEARCH_LIMIT: usize = 5000;

struct Target {
    creds: repo::DeviceCredentials,
    number: i64,
    device_name: String,
    stored_skew: Option<i64>,
}

async fn target(core: &Core, channel_id: i64) -> AppResult<Target> {
    let channel = repo::get_channel(&core.db, channel_id).await?;
    let device = repo::get_device(&core.db, channel.device_id).await?;
    if !drivers::supports(&device.driver) {
        return Err(AppError::Unsupported(
            "playback from the recorder is available for Dahua and Hikvision devices".into(),
        ));
    }
    if !device.enabled {
        return Err(AppError::invalid("the device is disabled"));
    }
    Ok(Target {
        creds: repo::credentials(&core.db, device.id).await?,
        number: channel.channel_number,
        device_name: device.name,
        stored_skew: device.clock_skew_secs,
    })
}

/// Lists recordings of one camera between `from` and `to` (local time).
pub async fn search_device_recordings(
    core: &Core,
    token: &str,
    channel_id: i64,
    from: &str,
    to: &str,
    background: bool,
) -> AppResult<DeviceRecordings> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::PLAYBACK_VIEW, channel_id).await?;
    let (from, to) = (parse_local("start", from)?, parse_local("end", to)?);
    if to <= from || to - from > chrono::Duration::days(MAX_SEARCH_DAYS) {
        return Err(AppError::invalid(format!("search a range of up to {MAX_SEARCH_DAYS} days")));
    }
    let t = target(core, channel_id).await?;
    let device_id = t.creds.device_id;
    // Per recorder and address: a recorder moved to a new address is a new one here.
    let key = format!("{device_id}@{}:{}", t.creds.host, t.creds.http_port);
    // One search at a time per recorder: picking 30 cameras of one recorder
    // must not open 30 logins and finders at once (recorders allow a few).
    // The operator's own search goes before background (calendar) ones.
    let asked = std::time::Instant::now();
    // The operator's newest range on this recorder: searches of an older
    // range still waiting are dropped when their turn comes (playback on
    // .52 and .43 waited 30-58 s behind searches the page no longer used).
    let range = format!("{from}|{to}");
    let who = operator_key(token);
    if !background {
        latest_range(&key, who, Some(&range));
    }
    let _turn = search_turn(&key).acquire(background).await;
    let waited = asked.elapsed();
    if !background && latest_range(&key, who, None).as_deref() != Some(range.as_str()) {
        return Err(AppError::invalid("a newer search on this recorder replaced this one"));
    }
    // Checked after waiting our turn, so searches queued behind one that was
    // refused stop too. A recorder that rejected the password is not signed
    // in to again from here (recorders lock the account after a few).
    let device = repo::get_device(&core.db, device_id).await?;
    let changed = device.updated_at.clone();
    if search_refused(&key, &changed) || device.status == "auth_failed" {
        return Err(AppError::Device(
            "the recorder rejected the user name or password; correct it in Devices before searching".into(),
        ));
    }
    // Measure the skew (it drifts), at most once a minute per recorder;
    // otherwise use the last reading.
    let measured = if skew_due(&key) {
        let m = noting_refusal(&key, &changed, drivers::check(&t.creds).await);
        if matches!(m, Err(AppError::DeviceAuth)) {
            return Err(AppError::DeviceAuth);
        }
        let m = m.ok().flatten();
        if let Some(skew) = m {
            repo::set_device_clock(&core.db, device_id, Some(skew)).await?;
        }
        m
    } else {
        None
    };
    // Read after waiting our turn: an earlier search may have measured it.
    let stored = device.clock_skew_secs;
    let skew_opt = measured.or(stored).or(t.stored_skew);
    let skew = skew_opt.unwrap_or(0);
    let shift = chrono::Duration::seconds(skew);
    let mut spans =
        noting_refusal(&key, &changed, drivers::search_recordings(&t.creds, t.number, from + shift, to + shift).await)?;
    let mut truncated = spans.len() >= RECORDER_SEARCH_LIMIT;
    // The recorder stopped at its limit (newest footage cut off): a week of
    // motion-split recording can exceed it. Search again day by day.
    if truncated && to - from > chrono::Duration::days(1) {
        spans.clear();
        truncated = false;
        let mut day_start = from;
        while day_start < to {
            let day_end = (day_start + chrono::Duration::days(1)).min(to);
            let day = noting_refusal(
                &key,
                &changed,
                drivers::search_recordings(&t.creds, t.number, day_start + shift, day_end + shift).await,
            )?;
            truncated |= day.len() >= RECORDER_SEARCH_LIMIT;
            spans.extend(day);
            day_start = day_end;
        }
        // A file across midnight is found by both days.
        spans.sort_by_key(|s| (s.start, s.end));
        spans.dedup_by(|a, b| a.start == b.start && a.end == b.end && a.kind == b.kind);
    }
    // How long playback had to wait, and where: in our queue or at the recorder.
    tracing::info!(
        device_id,
        channel_id,
        background,
        queued_ms = waited.as_millis() as u64,
        recorder_ms = (asked.elapsed() - waited).as_millis() as u64,
        files = spans.len(),
        "recorder search"
    );
    Ok(DeviceRecordings {
        channel_id,
        clock_skew_secs: skew,
        skew_known: skew_opt.is_some(),
        truncated,
        spans: spans
            .into_iter()
            .map(|r| DeviceSpan { start: fmt(r.start - shift), end: fmt(r.end - shift), kind: r.kind })
            .collect(),
    })
}

/// Identifies an operator's sign-in without keeping the token itself.
fn operator_key(token: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut h);
    h.finish()
}

/// The range each operator last searched on each recorder. With `set`,
/// records it; returns the latest.
fn latest_range(recorder: &str, who: u64, set: Option<&str>) -> Option<String> {
    type Latest = std::collections::HashMap<(String, u64), String>;
    static LATEST: std::sync::Mutex<Option<Latest>> = std::sync::Mutex::new(None);
    let mut map = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(Default::default);
    let k = (recorder.to_string(), who);
    if let Some(r) = set {
        map.insert(k.clone(), r.to_string());
    }
    map.get(&k).cloned()
}

/// When each recorder last refused a search login, and the device's
/// `updated_at` then: editing the device (a corrected password) lifts it.
type Refusals = std::collections::HashMap<String, (std::time::Instant, String)>;
static SEARCH_REFUSED: std::sync::Mutex<Option<Refusals>> = std::sync::Mutex::new(None);
/// How long searches of a recorder that refused the password are not tried.
const SEARCH_REFUSED_FOR: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn search_refused(key: &str, updated_at: &str) -> bool {
    let map = SEARCH_REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().and_then(|m| m.get(key)).is_some_and(|(t, at)| at == updated_at && t.elapsed() < SEARCH_REFUSED_FOR)
}

/// Passes `r` through, noting a refused login so queued searches stop.
fn noting_refusal<T>(key: &str, updated_at: &str, r: AppResult<T>) -> AppResult<T> {
    if matches!(r, Err(AppError::DeviceAuth)) {
        SEARCH_REFUSED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(key.to_string(), (std::time::Instant::now(), updated_at.to_string()));
    }
    r
}

/// The per-recorder search queue: one search at a time, and a search the
/// operator asked for (the timeline) goes before background ones (the
/// calendar's day marks), which would otherwise hold it up for many seconds.
pub(crate) struct SearchTurn {
    sem: std::sync::Arc<tokio::sync::Semaphore>,
    /// Operator searches waiting for (or about to take) the turn.
    waiting: std::sync::atomic::AtomicUsize,
    /// Wakes background searches once no operator search is waiting.
    clear: tokio::sync::Notify,
}

impl SearchTurn {
    fn new() -> Self {
        SearchTurn {
            sem: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            waiting: std::sync::atomic::AtomicUsize::new(0),
            clear: tokio::sync::Notify::new(),
        }
    }

    /// Waits for this recorder's turn. Background searches let any waiting
    /// operator search go first.
    pub(crate) async fn acquire(&self, background: bool) -> tokio::sync::OwnedSemaphorePermit {
        use std::sync::atomic::Ordering::SeqCst;
        if !background {
            /// Counts this search as waiting until it has the turn, or is
            /// abandoned (a dropped future must not hold background searches forever).
            struct Waiting<'a>(&'a SearchTurn);
            impl Drop for Waiting<'_> {
                fn drop(&mut self) {
                    if self.0.waiting.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                        self.0.clear.notify_waiters();
                    }
                }
            }
            self.waiting.fetch_add(1, SeqCst);
            let counted = Waiting(self);
            let permit = self.sem.clone().acquire_owned().await.expect("never closed");
            drop(counted);
            return permit;
        }
        loop {
            let cleared = self.clear.notified();
            tokio::pin!(cleared);
            cleared.as_mut().enable();
            if self.waiting.load(SeqCst) == 0 {
                let permit = self.sem.clone().acquire_owned().await.expect("never closed");
                if self.waiting.load(SeqCst) == 0 {
                    return permit;
                }
                // An operator search arrived while this one waited: let it go first.
                drop(permit);
                continue;
            }
            cleared.await;
        }
    }
}

fn search_turn(key: &str) -> std::sync::Arc<SearchTurn> {
    static TURNS: std::sync::Mutex<Option<std::collections::HashMap<String, std::sync::Arc<SearchTurn>>>> =
        std::sync::Mutex::new(None);
    TURNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .entry(key.to_string())
        .or_insert_with(|| std::sync::Arc::new(SearchTurn::new()))
        .clone()
}

/// True (and noted) when the recorder's clock was not measured in the last
/// minute; a batch of searches on one recorder measures it once.
fn skew_due(key: &str) -> bool {
    static MEASURED: std::sync::Mutex<Option<std::collections::HashMap<String, std::time::Instant>>> =
        std::sync::Mutex::new(None);
    let mut map = MEASURED.lock().unwrap_or_else(|e| e.into_inner());
    let map = map.get_or_insert_with(Default::default);
    if map.get(key).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60)) {
        return false;
    }
    map.insert(key.to_string(), std::time::Instant::now());
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlaybackRequest {
    pub channel_id: i64,
    #[serde(default = "main_profile")]
    pub profile: StreamProfile,
    /// Local time to start from, `YYYY-MM-DDThh:mm:ss`.
    pub start: String,
    /// Local time to stop at; defaults to the end of that day.
    #[serde(default)]
    pub end: Option<String>,
    /// Playback speed (default 1). To change speed while playing, reopen
    /// from the current position with the new speed.
    #[serde(default)]
    pub speed: Option<f32>,
}

fn main_profile() -> StreamProfile {
    StreamProfile::Main
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaybackTicket {
    /// Media-plane WebSocket address with a single-use ticket; the stream
    /// uses the same wire format as live video.
    pub url: String,
    pub channel_id: i64,
    pub profile: StreamProfile,
    pub playback_id: u32,
    /// Local time the video starts at, and the skew that was applied.
    pub start: String,
    pub end: String,
    pub clock_skew_secs: i64,
    /// Speed requested from the recorder. A recorder may ignore it and
    /// play at normal speed; the frame timestamps show the actual rate.
    pub speed: f32,
}

/// Opens a playback from the recorder, starting at `start`.
pub async fn open_device_playback(core: &Core, token: &str, req: PlaybackRequest) -> AppResult<PlaybackTicket> {
    let s = session(core, token)?;
    permit_channel(core, &s, p::PLAYBACK_VIEW, req.channel_id).await?;
    let start = parse_local("start", &req.start)?;
    let end = match req.end.as_deref() {
        Some(e) => parse_local("end", e)?,
        None => start.date().and_hms_opt(23, 59, 59).expect("valid time"),
    };
    if end <= start || end - start > chrono::Duration::hours(MAX_PLAYBACK_HOURS) {
        return Err(AppError::invalid(format!("play a range of up to {MAX_PLAYBACK_HOURS} hours")));
    }
    let scale = speed(req.speed)?;
    let t = target(core, req.channel_id).await?;
    let skew = t.stored_skew.unwrap_or(0);
    let shift = chrono::Duration::seconds(skew);
    let id = core.streams.playbacks().insert(PlaybackEntry {
        channel_id: req.channel_id,
        device_start: start + shift,
        device_end: end + shift,
        played: std::time::Duration::ZERO,
        scale,
        download: false,
    });
    let key = StreamKey { channel_id: req.channel_id, profile: req.profile, playback: id };
    let ticket = core.streams.issue_ticket_for(key, token);
    // Viewing recorded footage is recorded, as exports are.
    audit_ok(
        core,
        &s,
        "playback.device_open",
        format!("channel:{}", req.channel_id),
        json!({ "device": t.device_name, "start": fmt(start), "end": fmt(end), "skew_secs": skew, "speed": scale }),
    )
    .await;
    Ok(PlaybackTicket {
        url: format!("ws://127.0.0.1:{}/stream?ticket={ticket}", core.media_port),
        channel_id: req.channel_id,
        profile: req.profile,
        playback_id: id,
        start: fmt(start),
        end: fmt(end),
        clock_skew_secs: skew,
        speed: scale,
    })
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;
    use crate::devices::drivers::http::testserver;
    use crate::devices::model::ChannelInput;

    async fn hik_channel(f: &Fixture, port: u16) -> i64 {
        let mut d = super::super::devices::tests::input("DVR .227", "127.0.0.1", "rtsp");
        d.driver = "hikvision".into();
        d.http_port = port as i64;
        let dev = repo::create_device(&f.core.db, d).await.unwrap();
        repo::create_channel(
            &f.core.db,
            dev.id,
            ChannelInput {
                channel_number: 1,
                name: "Camera 01".into(),
                enabled: true,
                main_stream_url: "rtsp://127.0.0.1:554/Streaming/Channels/101".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
    }

    const SLOW_CLOCK: &str = r#"<Time xmlns="http://www.hikvision.com/ver20/XMLSchema"><timeMode>manual</timeMode><localTime>2000-01-01T00:00:00+05:30</localTime><timeZone>CST-5:30:00</timeZone></Time>"#;

    #[tokio::test]
    async fn operator_search_goes_before_queued_calendar_searches() {
        use std::sync::{Arc, Mutex};
        let turn = Arc::new(super::SearchTurn::new());
        let order = Arc::new(Mutex::new(Vec::new()));
        // A search is running.
        let running = turn.acquire(false).await;
        // Three calendar searches queue up, then the operator's.
        let mut tasks = Vec::new();
        for (name, background) in [("cal1", true), ("cal2", true), ("cal3", true), ("operator", false)] {
            let (turn, order) = (turn.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let _p = turn.acquire(background).await;
                order.lock().unwrap().push(name);
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }));
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        drop(running);
        for t in tasks {
            t.await.unwrap();
        }
        let order = order.lock().unwrap().clone();
        assert_eq!(order.first(), Some(&"operator"), "order was {order:?}");
        assert_eq!(order.len(), 4, "every calendar search still runs");
    }

    #[test]
    fn a_newer_range_replaces_an_operator_s_older_one_on_that_recorder_only() {
        let (a, b) = (super::operator_key("token-a"), super::operator_key("token-b"));
        super::latest_range("t1@h:80", a, Some("mon"));
        super::latest_range("t1@h:80", b, Some("mon"));
        super::latest_range("t2@h:80", a, Some("mon"));
        super::latest_range("t1@h:80", a, Some("tue"));
        assert_eq!(super::latest_range("t1@h:80", a, None).as_deref(), Some("tue"));
        // Another operator, and the same operator on another recorder, keep theirs.
        assert_eq!(super::latest_range("t1@h:80", b, None).as_deref(), Some("mon"));
        assert_eq!(super::latest_range("t2@h:80", a, None).as_deref(), Some("mon"));
    }

    #[tokio::test]
    async fn an_abandoned_operator_search_does_not_block_calendar_searches() {
        let turn = std::sync::Arc::new(super::SearchTurn::new());
        let running = turn.acquire(false).await;
        // An operator search starts waiting, then is abandoned.
        let abandoned = tokio::time::timeout(std::time::Duration::from_millis(30), turn.acquire(false)).await;
        assert!(abandoned.is_err());
        drop(running);
        let cal = tokio::time::timeout(std::time::Duration::from_millis(500), turn.acquire(true)).await;
        assert!(cal.is_ok(), "the calendar search must still get its turn");
    }

    #[tokio::test]
    async fn one_search_at_a_time_per_recorder() {
        let turn = std::sync::Arc::new(super::SearchTurn::new());
        let first = turn.acquire(true).await;
        let second = tokio::time::timeout(std::time::Duration::from_millis(50), turn.acquire(false)).await;
        assert!(second.is_err(), "a second search must wait");
        drop(first);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(500), turn.acquire(false)).await.is_ok());
    }

    #[tokio::test]
    async fn search_shifts_times_by_the_recorder_clock_skew() {
        let f = fixture().await;
        let result = r#"<CMSearchResult xmlns="http://www.hikvision.com/ver20/XMLSchema"><responseStatusStrg>OK</responseStatusStrg><matchList>
<searchMatchItem><timeSpan><startTime>2000-01-01T00:00:00Z</startTime><endTime>2000-01-01T01:00:00Z</endTime></timeSpan></searchMatchItem>
</matchList></CMSearchResult>"#;
        let (port, _, log) = testserver::start_recorded(
            vec![("/ISAPI/System/time", 200, SLOW_CLOCK), ("/ISAPI/ContentMgmt/search", 200, result)],
            Some("DS-7A08HQHI-K1"),
        )
        .await;
        let ch = hik_channel(&f, port).await;
        let now = chrono::Local::now().naive_local();
        let (from, to) = (now - chrono::Duration::hours(1), now);
        let r = search_device_recordings(&f.core, &f.admin.token, ch, &fmt(from), &fmt(to), false).await.unwrap();
        assert!(r.skew_known);
        assert!(r.clock_skew_secs < -3600 * 24 * 365, "the test recorder runs in 2000");
        // The recorder was asked about its own (year 2000) time ...
        let search =
            log.lock().unwrap().iter().find(|l| l.starts_with("POST /ISAPI/ContentMgmt/search")).cloned().unwrap();
        assert!(search.contains("<startTime>1999-12-31T23"), "{search}");
        // ... and the answer is shown in this computer's time.
        assert_eq!(r.spans.len(), 1);
        let start = NaiveDateTime::parse_from_str(&r.spans[0].start, TIME_FORMAT).unwrap();
        assert!((start - (now - chrono::Duration::seconds(1))).num_seconds().abs() <= 5, "{start} vs {now}");
    }

    #[tokio::test]
    async fn playback_ticket_opens_a_private_session_for_the_range() {
        let f = fixture().await;
        let port = testserver::start(vec![], None).await;
        let ch = hik_channel(&f, port).await;
        let t = open_device_playback(
            &f.core,
            &f.admin.token,
            PlaybackRequest {
                channel_id: ch,
                profile: StreamProfile::Sub,
                start: "2026-11-16T17:30:00".into(),
                end: None,
                speed: None,
            },
        )
        .await
        .unwrap();
        assert!(t.playback_id != 0);
        assert_eq!(t.end, "2026-11-16T23:59:59");
        let entry = f.core.streams.playbacks().get(t.playback_id).unwrap();
        assert_eq!(entry.device_start.to_string(), "2026-11-16 17:30:00", "no skew known: unshifted");
        let src = crate::app::resolve_playback(
            &f.core.db,
            f.core.streams.playbacks(),
            StreamKey { channel_id: ch, profile: StreamProfile::Sub, playback: t.playback_id },
        )
        .await
        .unwrap();
        assert_eq!(
            src.url,
            "rtsp://127.0.0.1:554/Streaming/tracks/102?starttime=20261116T173000Z&endtime=20261116T235959Z"
        );
        // After a fault 90 s in, the stream resumes 90 s later.
        f.core.streams.playbacks().advance(t.playback_id, std::time::Duration::from_secs(90));
        let src = crate::app::resolve_playback(
            &f.core.db,
            f.core.streams.playbacks(),
            StreamKey { channel_id: ch, profile: StreamProfile::Sub, playback: t.playback_id },
        )
        .await
        .unwrap();
        assert!(src.url.contains("starttime=20261116T173130Z"), "{}", src.url);
        let audit = f.core.audit.list(Some("playback.device_open"), None, None, None, 10, 0).await.unwrap();
        assert_eq!(audit.len(), 1);
    }

    #[tokio::test]
    async fn playback_needs_permission_for_that_camera() {
        let f = fixture().await;
        let port = testserver::start(vec![], None).await;
        let ch = hik_channel(&f, port).await;
        // Live only, no playback.
        let viewer = f.user_with("viewer", &[p::LIVE_VIEW], &[ch]).await;
        let req = PlaybackRequest {
            channel_id: ch,
            profile: StreamProfile::Main,
            start: "2026-11-16T08:00:00".into(),
            end: None,
            speed: None,
        };
        assert!(open_device_playback(&f.core, &viewer.token, req.clone()).await.is_err());
        // Playback, but for another camera only.
        let other_ch = hik_channel(&f, port + 1).await;
        let other = f.user_with("other", &[p::PLAYBACK_VIEW], &[other_ch]).await;
        assert!(open_device_playback(&f.core, &other.token, req.clone()).await.is_err());
        // Playback for this camera: allowed.
        let ok = f.user_with("allowed", &[p::PLAYBACK_VIEW], &[ch]).await;
        assert!(open_device_playback(&f.core, &ok.token, req).await.is_ok());
    }

    #[test]
    fn ranges_are_bounded() {
        assert!(parse_local("start", "2026-11-16 08:00").is_err());
        assert!(parse_local("start", "2026-11-16T08:00:00").is_ok());
    }
}
