//! Fan-out of one stream to many consumers with bounded memory.
//!
//! - The publisher never blocks: packets go to a fixed-capacity broadcast
//!   ring. A consumer that falls behind loses its backlog and resumes at
//!   the next key frame (a decoder cannot continue from a broken GOP).
//! - The frames since the last key frame are cached (within limits) so a
//!   new viewer gets a picture immediately instead of waiting for the next
//!   key frame.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use super::types::{Frame, Packet, SessionState, VideoConfig};

/// Broadcast ring capacity in packets (about 10 s at 25 fps).
pub const RING_CAPACITY: usize = 256;
/// Limits for the cached group of pictures.
pub const GOP_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const GOP_CACHE_MAX_FRAMES: usize = 600;

struct Inner {
    config: Option<Arc<VideoConfig>>,
    state: SessionState,
    gop: Vec<Arc<Frame>>,
    gop_bytes: usize,
    /// False when the current GOP is not completely cached.
    gop_complete: bool,
}

pub struct Hub {
    inner: Mutex<Inner>,
    tx: broadcast::Sender<Packet>,
    dropped: AtomicU64,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(RING_CAPACITY);
        Hub {
            inner: Mutex::new(Inner {
                config: None,
                state: SessionState::Idle,
                gop: Vec::new(),
                gop_bytes: 0,
                gop_complete: false,
            }),
            tx,
            dropped: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic while holding this lock cannot leave the data in a state
        // that is unsafe to read, so poisoning is ignored.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn publish_config(&self, config: Arc<VideoConfig>) {
        let mut inner = self.lock();
        inner.config = Some(config.clone());
        inner.gop.clear();
        inner.gop_bytes = 0;
        inner.gop_complete = false;
        let _ = self.tx.send(Packet::Config(config));
    }

    pub fn publish_frame(&self, frame: Arc<Frame>) {
        let mut inner = self.lock();
        if frame.key {
            inner.gop.clear();
            inner.gop_bytes = 0;
            inner.gop_complete = true;
        }
        if inner.gop_complete {
            if inner.gop.len() >= GOP_CACHE_MAX_FRAMES || inner.gop_bytes + frame.len() > GOP_CACHE_MAX_BYTES {
                inner.gop.clear();
                inner.gop_bytes = 0;
                inner.gop_complete = false;
            } else {
                inner.gop_bytes += frame.len();
                inner.gop.push(frame.clone());
            }
        }
        // Sending while holding the lock makes subscribe() atomic with
        // respect to publication: a new subscriber sees each frame exactly
        // once, either in the cached GOP or from the ring.
        let _ = self.tx.send(Packet::Frame(frame));
    }

    pub fn publish_state(&self, state: SessionState) {
        let mut inner = self.lock();
        if inner.state == state {
            return;
        }
        if !matches!(state, SessionState::Live) {
            // The picture chain is broken; cached frames must not be mixed
            // with frames from a new connection.
            inner.gop.clear();
            inner.gop_bytes = 0;
            inner.gop_complete = false;
        }
        inner.state = state.clone();
        let _ = self.tx.send(Packet::State(state));
    }

    pub fn state(&self) -> SessionState {
        self.lock().state.clone()
    }

    pub fn config(&self) -> Option<Arc<VideoConfig>> {
        self.lock().config.clone()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn subscribe(self: &Arc<Self>) -> Subscription {
        let inner = self.lock();
        let mut initial = VecDeque::with_capacity(inner.gop.len() + 2);
        initial.push_back(Packet::State(inner.state.clone()));
        if let Some(cfg) = &inner.config {
            initial.push_back(Packet::Config(cfg.clone()));
        }
        let have_gop = inner.gop_complete && !inner.gop.is_empty();
        if have_gop {
            initial.extend(inner.gop.iter().cloned().map(Packet::Frame));
        }
        let rx = self.tx.subscribe();
        drop(inner);
        Subscription { hub: self.clone(), initial, rx, need_key: !have_gop, ended: false }
    }
}

pub struct Subscription {
    hub: Arc<Hub>,
    initial: VecDeque<Packet>,
    rx: broadcast::Receiver<Packet>,
    need_key: bool,
    ended: bool,
}

impl Subscription {
    /// Next packet, or `None` when the stream session has been shut down.
    pub async fn next(&mut self) -> Option<Packet> {
        if self.ended {
            return None;
        }
        if let Some(p) = self.initial.pop_front() {
            if matches!(p, Packet::State(SessionState::Stopped)) {
                self.ended = true;
            }
            return Some(p);
        }
        loop {
            match self.rx.recv().await {
                Ok(Packet::Frame(f)) => {
                    if self.need_key && !f.key {
                        self.hub.dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    self.need_key = false;
                    return Some(Packet::Frame(f));
                }
                Ok(Packet::State(s)) => {
                    if !matches!(s, SessionState::Live) {
                        self.need_key = true;
                    }
                    if matches!(s, SessionState::Stopped) {
                        // The session has been shut down for good.
                        self.ended = true;
                    }
                    return Some(Packet::State(s));
                }
                Ok(other) => return Some(other),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    // This consumer is too slow. Its backlog is gone; wait
                    // for the next key frame.
                    self.hub.dropped.fetch_add(n, Ordering::Relaxed);
                    self.need_key = true;
                    // A config packet may have been among the lost ones.
                    if let Some(cfg) = self.hub.config() {
                        return Some(Packet::Config(cfg));
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::types::Codec;
    use bytes::Bytes;

    fn frame(pts: i64, key: bool) -> Arc<Frame> {
        Arc::new(Frame::new(&[0u8; 100], pts, key))
    }

    fn config() -> Arc<VideoConfig> {
        Arc::new(VideoConfig {
            codec: Codec::H264,
            codec_string: "avc1.42E01E".into(),
            width: 640,
            height: 360,
            extra_data: Bytes::new(),
            sample_entry: Bytes::new(),
        })
    }

    async fn next_frame(sub: &mut Subscription) -> Arc<Frame> {
        loop {
            match sub.next().await.expect("hub closed") {
                Packet::Frame(f) => return f,
                _ => continue,
            }
        }
    }

    #[tokio::test]
    async fn late_subscriber_starts_from_cached_key_frame() {
        let hub = Arc::new(Hub::new());
        hub.publish_config(config());
        hub.publish_state(SessionState::Live);
        hub.publish_frame(frame(0, true));
        hub.publish_frame(frame(1, false));
        hub.publish_frame(frame(2, false));
        let mut sub = hub.subscribe();
        assert!(matches!(sub.next().await, Some(Packet::State(SessionState::Live))));
        assert!(matches!(sub.next().await, Some(Packet::Config(_))));
        for expected in 0..3 {
            let f = next_frame(&mut sub).await;
            assert_eq!(f.pts_us, expected);
        }
        hub.publish_frame(frame(3, false));
        assert_eq!(next_frame(&mut sub).await.pts_us, 3, "no gap and no duplicate");
    }

    #[tokio::test]
    async fn subscriber_without_cached_gop_waits_for_key_frame() {
        let hub = Arc::new(Hub::new());
        hub.publish_config(config());
        hub.publish_frame(frame(0, false)); // mid-GOP, not cacheable
        let mut sub = hub.subscribe();
        hub.publish_frame(frame(1, false));
        hub.publish_frame(frame(2, true));
        hub.publish_frame(frame(3, false));
        let f = next_frame(&mut sub).await;
        assert!(f.key);
        assert_eq!(f.pts_us, 2);
        assert_eq!(next_frame(&mut sub).await.pts_us, 3);
        assert_eq!(hub.dropped(), 1);
    }

    #[tokio::test]
    async fn slow_subscriber_is_bounded_and_resumes_at_key_frame() {
        let hub = Arc::new(Hub::new());
        hub.publish_config(config());
        hub.publish_frame(frame(0, true));
        let mut sub = hub.subscribe();
        // Publish far more than the ring holds without the subscriber
        // reading anything. Memory stays bounded by the ring capacity.
        let total = RING_CAPACITY as i64 * 3;
        for i in 1..=total {
            hub.publish_frame(frame(i, i % 50 == 0));
        }
        // Drain the cached initial packets (state, config, first frame).
        let first = next_frame(&mut sub).await;
        assert_eq!(first.pts_us, 0);
        // After the lag the next frame delivered must be a key frame.
        let resumed = next_frame(&mut sub).await;
        assert!(resumed.key, "must resume on a key frame, got pts {}", resumed.pts_us);
        assert!(resumed.pts_us > total - RING_CAPACITY as i64 - 50);
        assert!(hub.dropped() > 0);
    }

    #[tokio::test]
    async fn oversized_gop_is_not_cached() {
        let hub = Arc::new(Hub::new());
        hub.publish_config(config());
        hub.publish_frame(frame(0, true));
        for i in 1..=(GOP_CACHE_MAX_FRAMES as i64 + 5) {
            hub.publish_frame(frame(i, false));
        }
        let mut sub = hub.subscribe();
        hub.publish_frame(frame(10_000, true));
        assert_eq!(next_frame(&mut sub).await.pts_us, 10_000);
    }

    #[tokio::test]
    async fn disconnect_clears_cache_and_forces_key_frame() {
        let hub = Arc::new(Hub::new());
        hub.publish_config(config());
        hub.publish_state(SessionState::Live);
        hub.publish_frame(frame(0, true));
        let mut live = hub.subscribe();
        assert_eq!(next_frame(&mut live).await.pts_us, 0);
        hub.publish_state(SessionState::Reconnecting("lost".into()));
        hub.publish_state(SessionState::Live);
        hub.publish_frame(frame(5, false)); // tail of a GOP we never saw
        hub.publish_frame(frame(6, true));
        assert_eq!(next_frame(&mut live).await.pts_us, 6);
        let mut late = hub.subscribe();
        assert_eq!(next_frame(&mut late).await.pts_us, 6);
    }

    #[tokio::test]
    async fn stopped_session_ends_subscriptions() {
        let hub = Arc::new(Hub::new());
        let mut sub = hub.subscribe();
        hub.publish_state(SessionState::Stopped);
        let mut saw_stopped = false;
        while let Some(p) = sub.next().await {
            saw_stopped |= matches!(p, Packet::State(SessionState::Stopped));
        }
        assert!(saw_stopped);
        assert!(sub.next().await.is_none());
    }

    #[tokio::test]
    async fn subscriber_count_tracks_drops() {
        let hub = Arc::new(Hub::new());
        assert_eq!(hub.subscriber_count(), 0);
        let a = hub.subscribe();
        let b = hub.subscribe();
        assert_eq!(hub.subscriber_count(), 2);
        drop(a);
        drop(b);
        assert_eq!(hub.subscriber_count(), 0);
    }
}
