//! Stream manager: one session per (channel, profile), shared by all
//! consumers; viewer limits; tickets for the media plane; idle cleanup.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use retina::client::SessionGroup;
use tokio::sync::{broadcast, Semaphore};

use super::hub::Subscription;
use super::session::{EngineEvent, EngineShared, Resolver, StreamSession};
use super::types::{PlaybackRegistry, StreamKey, StreamStats};
use crate::error::{AppError, AppResult};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Maximum simultaneous viewer connections (decoders in the UI). This
    /// is a resource guard chosen by the administrator, not a limit on
    /// registered cameras.
    pub max_viewers: usize,
    /// Maximum simultaneous connection attempts.
    pub max_connecting: usize,
    /// How long an unused stream stays connected (lets a user flip between
    /// layouts without reconnecting).
    pub linger: Duration,
    /// How long an unused live stream stays connected: going to Playback or
    /// Events and back to Live View then shows the wall at once instead of
    /// reconnecting every camera. At most `max_viewers` unused live streams
    /// are kept (oldest closed first), so a tour cannot pile them up.
    /// Recorder playbacks use `linger`.
    pub live_linger: Duration,
    pub ticket_ttl: Duration,
    /// File that keeps the channels using the private protocol (port 37777)
    /// across restarts; `None` keeps them in memory only.
    pub dvrip_memory: Option<std::path::PathBuf>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            max_viewers: 64,
            max_connecting: 8,
            linger: Duration::from_secs(8),
            live_linger: Duration::from_secs(120),
            ticket_ttl: Duration::from_secs(30),
            dvrip_memory: None,
        }
    }
}

struct Ticket {
    key: StreamKey,
    expires: Instant,
    /// Session that asked for the stream; `None` for internal consumers.
    owner: Option<String>,
}

/// Decides whether the session behind a viewer may keep watching. Supplied
/// by the application (the engine knows nothing about users).
pub type ViewerValidator = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub struct StreamManager {
    shared: Arc<EngineShared>,
    sessions: Mutex<HashMap<StreamKey, Arc<StreamSession>>>,
    tickets: Mutex<HashMap<String, Ticket>>,
    viewers: Arc<AtomicUsize>,
    max_viewers: AtomicUsize,
    linger: Duration,
    live_linger: Mutex<Duration>,
    ticket_ttl: Duration,
    validator: Mutex<Option<ViewerValidator>>,
}

/// A viewer's hold on a stream. Dropping it frees the viewer slot.
pub struct ViewerLease {
    pub subscription: Subscription,
    pub key: StreamKey,
    viewers: Arc<AtomicUsize>,
}

impl Drop for ViewerLease {
    fn drop(&mut self) {
        self.viewers.fetch_sub(1, Ordering::AcqRel);
    }
}

impl StreamManager {
    pub fn new(config: EngineConfig, resolver: Resolver) -> Arc<StreamManager> {
        Self::with_playbacks(config, resolver, Arc::default())
    }

    /// As [`StreamManager::new`], sharing a playback registry with the
    /// resolver so it can find the time range of a playback key.
    pub fn with_playbacks(
        config: EngineConfig,
        resolver: Resolver,
        playbacks: Arc<PlaybackRegistry>,
    ) -> Arc<StreamManager> {
        let (events, _) = broadcast::channel(1024);
        let shared = Arc::new(EngineShared {
            resolver,
            connect_limiter: Arc::new(Semaphore::new(config.max_connecting.max(1))),
            group: Arc::new(SessionGroup::default()),
            events,
            epoch: Instant::now(),
            playbacks,
            dvrip: Arc::new(match &config.dvrip_memory {
                Some(file) => super::dvrip::DvripState::persistent(file.clone()),
                None => super::dvrip::DvripState::default(),
            }),
        });
        Arc::new(StreamManager {
            shared,
            sessions: Mutex::new(HashMap::new()),
            tickets: Mutex::new(HashMap::new()),
            viewers: Arc::new(AtomicUsize::new(0)),
            max_viewers: AtomicUsize::new(config.max_viewers.max(1)),
            linger: config.linger,
            live_linger: Mutex::new(config.live_linger.max(config.linger)),
            ticket_ttl: config.ticket_ttl,
            validator: Mutex::new(None),
        })
    }

    /// Sets the check that ends a viewer whose session ended, locked or was
    /// revoked. Viewers re-check it every few seconds.
    pub fn set_viewer_validator(&self, validator: ViewerValidator) {
        *self.validator.lock().unwrap_or_else(|e| e.into_inner()) = Some(validator);
    }

    /// Whether the session `owner` may keep watching (always true for
    /// ownerless viewers, or before a validator is set).
    pub fn viewer_allowed(&self, owner: Option<&str>) -> bool {
        let Some(owner) = owner else { return true };
        let validator = self.validator.lock().unwrap_or_else(|e| e.into_inner()).clone();
        validator.map(|v| v(owner)).unwrap_or(true)
    }

    /// Starts the background task that closes unused streams. Call once,
    /// from within the Tokio runtime.
    pub fn spawn_reaper(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(manager) = weak.upgrade() else { return };
                // A panic in one pass must not end the reaper: idle
                // recorder connections would then never be closed.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| manager.reap())).is_err() {
                    tracing::error!("stream reaper pass panicked; continuing");
                }
            }
        });
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<StreamKey, Arc<StreamSession>>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Closes sessions that have had no consumer for the linger period.
    pub fn reap(&self) {
        let mut stopped = Vec::new();
        let live_linger = self.live_linger();
        {
            let mut sessions = self.sessions();
            sessions.retain(|key, session| {
                let mut idle = session.idle_since.lock().unwrap_or_else(|e| e.into_inner());
                if session.hub.subscriber_count() > 0 {
                    *idle = None;
                    return true;
                }
                let linger = if key.is_playback() { self.linger } else { live_linger };
                match *idle {
                    None => {
                        *idle = Some(Instant::now());
                        true
                    }
                    Some(since) if since.elapsed() < linger => true,
                    Some(_) => {
                        stopped.push(session.clone());
                        false
                    }
                }
            });
            // Unused live streams kept for a quick return: no more than the
            // live stream limit (oldest closed first). A tour leaves each
            // step's cameras unused; without this they would pile up on the
            // recorders.
            let cap = self.max_viewers();
            let mut idle_live: Vec<(Instant, StreamKey)> = sessions
                .iter()
                .filter(|(k, s)| !k.is_playback() && s.hub.subscriber_count() == 0)
                .filter_map(|(k, s)| (*s.idle_since.lock().unwrap_or_else(|e| e.into_inner())).map(|t| (t, *k)))
                .collect();
            if idle_live.len() > cap {
                idle_live.sort_by_key(|(t, _)| *t);
                let excess = idle_live.len() - cap;
                for (_, key) in idle_live.into_iter().take(excess) {
                    if let Some(s) = sessions.remove(&key) {
                        stopped.push(s);
                    }
                }
            }
        }
        for s in stopped {
            self.finish(&s);
        }
        let now = Instant::now();
        let mut in_use: std::collections::HashSet<u32> = {
            let mut tickets = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
            tickets.retain(|_, t| t.expires > now);
            tickets.values().map(|t| t.key.playback).collect()
        };
        in_use.extend(self.sessions().keys().map(|k| k.playback));
        // A playback whose ticket was never redeemed has no session to
        // remove it; drop it once its ticket would have expired.
        self.shared.playbacks.retain_in_use(self.ticket_ttl * 2, |id| in_use.contains(&id));
    }

    pub fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.shared.events.subscribe()
    }

    /// How long an unused live stream stays connected (see
    /// [`EngineConfig::live_linger`]); never shorter than the playback linger.
    pub fn set_live_linger(&self, d: Duration) {
        *self.live_linger.lock().unwrap_or_else(|e| e.into_inner()) = d.max(self.linger);
    }

    fn live_linger(&self) -> Duration {
        *self.live_linger.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_max_viewers(&self, n: usize) {
        self.max_viewers.store(n.max(1), Ordering::Release);
    }

    pub fn max_viewers(&self) -> usize {
        self.max_viewers.load(Ordering::Acquire)
    }

    pub fn viewer_count(&self) -> usize {
        self.viewers.load(Ordering::Acquire)
    }

    pub fn session_count(&self) -> usize {
        self.sessions().len()
    }

    /// Subscribes to a stream, starting its session if necessary. Used
    /// directly by non-viewer consumers such as the recorder.
    pub fn subscribe(&self, key: StreamKey) -> Subscription {
        let mut sessions = self.sessions();
        let session = sessions.entry(key).or_insert_with(|| {
            let s = StreamSession::new(key, self.shared.epoch);
            s.start(self.shared.clone());
            s
        });
        // Subscribing under the map lock means the reaper cannot remove
        // the session between lookup and subscription.
        *session.idle_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        session.hub.subscribe()
    }

    /// Subscribes as a viewer, subject to the viewer limit.
    pub fn open_viewer(&self, key: StreamKey) -> AppResult<ViewerLease> {
        let max = self.max_viewers();
        let mut current = self.viewers.load(Ordering::Acquire);
        loop {
            if current >= max {
                return Err(AppError::Invalid(format!(
                    "the limit of {max} simultaneous live streams has been reached; \
                     close a view or raise the limit in Settings"
                )));
            }
            match self.viewers.compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        Ok(ViewerLease { subscription: self.subscribe(key), key, viewers: self.viewers.clone() })
    }

    /// Issues a single-use ticket that lets one media connection open
    /// `key`. The caller must already have checked the user's permission.
    pub fn issue_ticket(&self, key: StreamKey) -> String {
        self.issue(key, None)
    }

    /// Issues a ticket bound to a user session: the stream closes when that
    /// session ends, locks or is revoked.
    pub fn issue_ticket_for(&self, key: StreamKey, session_token: &str) -> String {
        self.issue(key, Some(session_token.to_string()))
    }

    fn issue(&self, key: StreamKey, owner: Option<String>) -> String {
        let ticket = crate::util::random_hex(24);
        let mut tickets = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        tickets.retain(|_, t| t.expires > now);
        tickets.insert(ticket.clone(), Ticket { key, expires: now + self.ticket_ttl, owner });
        ticket
    }

    /// Consumes a ticket. Returns the stream it grants, once.
    pub fn redeem_ticket(&self, ticket: &str) -> Option<StreamKey> {
        self.redeem_ticket_with_owner(ticket).map(|(k, _)| k)
    }

    /// Consumes a ticket, returning the stream and the session it belongs to.
    pub fn redeem_ticket_with_owner(&self, ticket: &str) -> Option<(StreamKey, Option<String>)> {
        let t = self.tickets.lock().unwrap_or_else(|e| e.into_inner()).remove(ticket)?;
        (t.expires > Instant::now()).then_some((t.key, t.owner))
    }

    /// Reconnects a stream immediately (after a credential or address
    /// change, or a manual retry). Existing consumers stay subscribed.
    pub fn restart_channel(&self, channel_id: i64) {
        for (key, session) in self.sessions().iter() {
            // A playback restarted from outside would lose its position.
            if key.channel_id == channel_id && !key.is_playback() {
                session.start(self.shared.clone());
            }
        }
    }

    /// Stops every stream of a channel and ends its subscriptions (channel
    /// or device removed or disabled, or access revoked).
    pub fn stop_channel(&self, channel_id: i64) {
        let removed: Vec<_> = {
            let mut sessions = self.sessions();
            let keys: Vec<_> = sessions.keys().filter(|k| k.channel_id == channel_id).copied().collect();
            keys.into_iter().filter_map(|k| sessions.remove(&k)).collect()
        };
        for s in removed {
            self.finish(&s);
        }
    }

    pub fn stop_all(&self) {
        let removed: Vec<_> = self.sessions().drain().map(|(_, s)| s).collect();
        for s in removed {
            self.finish(&s);
        }
    }

    /// Stops a removed session and forgets its playback range, if any.
    fn finish(&self, s: &StreamSession) {
        s.stop(&self.shared);
        if s.key.is_playback() {
            self.shared.playbacks.remove(s.key.playback);
        }
    }

    /// The registry of open recorder playbacks.
    pub fn playbacks(&self) -> &Arc<PlaybackRegistry> {
        &self.shared.playbacks
    }

    pub fn stats(&self) -> Vec<StreamStats> {
        let mut out: Vec<_> = self.sessions().values().map(|s| s.stats()).collect();
        out.sort_by_key(|s| (s.channel_id, s.profile.as_str()));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::types::{Packet, SessionState, StreamProfile};

    fn unreachable_resolver() -> Resolver {
        Arc::new(|_key| Box::pin(async { Err(AppError::not_found("channel")) }))
    }

    fn key(n: i64) -> StreamKey {
        StreamKey { channel_id: n, profile: StreamProfile::Sub, playback: 0 }
    }

    fn manager(max_viewers: usize, linger_ms: u64) -> Arc<StreamManager> {
        StreamManager::new(
            EngineConfig {
                max_viewers,
                max_connecting: 2,
                linger: Duration::from_millis(linger_ms),
                live_linger: Duration::from_millis(linger_ms),
                ticket_ttl: Duration::from_millis(80),
                dvrip_memory: None,
            },
            unreachable_resolver(),
        )
    }

    #[tokio::test]
    async fn sessions_are_shared_between_consumers() {
        let m = manager(8, 1000);
        let _a = m.subscribe(key(1));
        let _b = m.subscribe(key(1));
        let _c = m.subscribe(key(2));
        assert_eq!(m.session_count(), 2, "one connection per stream, not per consumer");
    }

    #[tokio::test]
    async fn viewer_limit_is_enforced_and_released() {
        let m = manager(2, 1000);
        let a = m.open_viewer(key(1)).unwrap();
        let _b = m.open_viewer(key(2)).unwrap();
        assert!(m.open_viewer(key(3)).is_err());
        assert_eq!(m.session_count(), 2, "a refused viewer must not start a connection");
        drop(a);
        assert!(m.open_viewer(key(3)).is_ok());
        m.set_max_viewers(1);
        assert!(m.open_viewer(key(4)).is_err());
    }

    #[tokio::test]
    async fn many_streams_can_be_opened_when_configured() {
        let m = manager(1000, 1000);
        let leases: Vec<_> = (0..300).map(|i| m.open_viewer(key(i)).unwrap()).collect();
        assert_eq!(m.viewer_count(), 300);
        assert_eq!(m.session_count(), 300);
        drop(leases);
        assert_eq!(m.viewer_count(), 0);
    }

    #[tokio::test]
    async fn idle_sessions_are_released_after_linger() {
        let m = manager(8, 30);
        let sub = m.subscribe(key(1));
        m.reap();
        assert_eq!(m.session_count(), 1, "in use");
        drop(sub);
        m.reap(); // marks idle
        assert_eq!(m.session_count(), 1, "linger period");
        tokio::time::sleep(Duration::from_millis(60)).await;
        m.reap();
        assert_eq!(m.session_count(), 0);
    }

    #[tokio::test]
    async fn returning_consumer_cancels_idle_release() {
        let m = manager(8, 30);
        drop(m.subscribe(key(1)));
        m.reap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _again = m.subscribe(key(1));
        m.reap();
        assert_eq!(m.session_count(), 1);
    }

    #[tokio::test]
    async fn tickets_are_single_use_and_expire() {
        let m = manager(8, 1000);
        let t = m.issue_ticket(key(5));
        assert_eq!(m.redeem_ticket(&t), Some(key(5)));
        assert_eq!(m.redeem_ticket(&t), None, "single use");
        assert_eq!(m.redeem_ticket("forged"), None);
        let t = m.issue_ticket(key(5));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(m.redeem_ticket(&t), None, "expired");
    }

    #[tokio::test]
    async fn resolver_failure_is_reported_as_error_state() {
        let m = manager(8, 1000);
        let mut sub = m.subscribe(key(1));
        let state = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Packet::State(s @ SessionState::Error(_))) = sub.next().await {
                    return s;
                }
            }
        })
        .await
        .expect("error state expected");
        assert!(state.message().contains("channel"));
    }

    /// Unused live streams stay connected for a quick return to Live View,
    /// but never more of them than the live stream limit (oldest first).
    #[tokio::test]
    async fn unused_live_streams_linger_up_to_the_limit() {
        let m = StreamManager::new(
            EngineConfig {
                max_viewers: 2,
                max_connecting: 2,
                linger: Duration::from_millis(10),
                live_linger: Duration::from_secs(600),
                ticket_ttl: Duration::from_millis(80),
                dvrip_memory: None,
            },
            unreachable_resolver(),
        );
        for n in 1..=3 {
            drop(m.subscribe(key(n)));
            m.reap(); // marks it unused
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        m.reap();
        assert_eq!(m.session_count(), 2, "the oldest unused stream beyond the limit is closed");
        let remaining: Vec<i64> = m.sessions().keys().map(|k| k.channel_id).collect();
        assert!(!remaining.contains(&1), "{remaining:?}");
    }

    #[tokio::test]
    async fn stopping_a_channel_ends_subscriptions() {
        let m = manager(8, 1000);
        let mut sub = m.subscribe(key(1));
        m.stop_channel(1);
        assert_eq!(m.session_count(), 0);
        let ended = tokio::time::timeout(Duration::from_secs(5), async { while sub.next().await.is_some() {} }).await;
        assert!(ended.is_ok(), "subscription must end after stop");
    }

    /// A recorder playback whose ticket is never used (expired, refused)
    /// has no session to clean it up; the reaper drops it.
    #[tokio::test]
    async fn unused_playback_entries_are_dropped() {
        let m = manager(8, 1000);
        let entry = || crate::stream::types::PlaybackEntry {
            channel_id: 1,
            device_start: chrono::NaiveDate::from_ymd_opt(2026, 11, 17).unwrap().and_hms_opt(10, 0, 0).unwrap(),
            device_end: chrono::NaiveDate::from_ymd_opt(2026, 11, 17).unwrap().and_hms_opt(10, 5, 0).unwrap(),
            played: Duration::ZERO,
            scale: 1.0,
            download: false,
        };
        let abandoned = m.playbacks().insert(entry());
        let waiting = m.playbacks().insert(entry());
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ticket = m.issue_ticket(StreamKey { channel_id: 1, profile: StreamProfile::Main, playback: waiting });
        m.reap();
        assert!(m.playbacks().get(abandoned).is_none(), "never used: dropped");
        assert!(m.playbacks().get(waiting).is_some(), "a ticket still waits for it: kept");
    }
}
