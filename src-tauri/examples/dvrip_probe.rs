//! One-channel check of the Dahua private-protocol (37777) source against a
//! real recorder, without starting the app.
//!
//! Reads the installed database read-only, resolves the channel exactly as
//! the stream engine does (stored credentials included), then makes ONE
//! private-protocol attempt (at most one login) and reports what arrived.
//! RTSP is not tried. The password is never printed.
//!
//! cargo run --example dvrip_probe -- <recorder host> <channel number> [main|sub] [seconds]

use std::sync::Arc;
use std::time::{Duration, Instant};

use sentravue_lib::stream::dvrip::{self, DvripState};
use sentravue_lib::stream::rtsp::Sink;
use sentravue_lib::stream::types::{Frame, StreamKey, StreamProfile, VideoConfig};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[derive(Default)]
struct Count {
    configs: Vec<Arc<VideoConfig>>,
    frames: u64,
    keys: u64,
    bytes: u64,
    first: Option<Instant>,
}

impl Sink for Count {
    fn on_config(&mut self, c: Arc<VideoConfig>) {
        println!("decoder config: {} {} {}x{}", c.codec.label(), c.codec_string, c.width, c.height);
        self.configs.push(c);
    }
    fn on_frame(&mut self, f: Frame, _: u16) {
        self.first.get_or_insert_with(Instant::now);
        self.frames += 1;
        self.keys += f.key as u64;
        self.bytes += f.len() as u64;
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into())).init();
    let args: Vec<String> = std::env::args().collect();
    let host = args.get(1).expect("recorder host").clone();
    let number: i64 = args.get(2).expect("channel number").parse().expect("channel number");
    let profile =
        if args.get(3).map(String::as_str) == Some("main") { StreamProfile::Main } else { StreamProfile::Sub };
    let secs: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(15);

    let path = std::env::var("SENTRAVUE_DB").unwrap_or_else(|_| r"C:\ProgramData\Sentravue\sentravue.db".into());
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path).read_only(true))
        .await
        .expect("open database read-only");
    let channel_id: i64 = sqlx::query_scalar(
        "SELECT c.id FROM channels c JOIN devices d ON d.id = c.device_id \
         WHERE d.host = ? AND c.channel_number = ? ORDER BY c.id LIMIT 1",
    )
    .bind(&host)
    .bind(number)
    .fetch_one(&db)
    .await
    .expect("channel not found for that recorder");

    let key = StreamKey { channel_id, profile, playback: 0 };
    let source = sentravue_lib::app::resolve_stream(&db, key).await.expect("resolve");
    let Some(target) = source.dvrip.clone() else {
        println!("channel {channel_id} is not on a Dahua-driver device: no private-protocol target");
        return;
    };
    println!(
        "channel id {channel_id}: {}:{} channel {} {}",
        target.host,
        target.port,
        target.channel,
        if target.sub { "sub" } else { "main" }
    );

    let state = DvripState::default();
    let mut sink = Count::default();
    let start = Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(secs),
        dvrip::run(&target, &source.username, &source.password, &state, Instant::now(), &mut sink, || {
            println!("playing after {:.1} s", start.elapsed().as_secs_f32())
        }),
    )
    .await;
    match r {
        Err(_) => println!("stopped after {secs} s (still playing)"),
        Ok(res) => println!("ended: {res:?}"),
    }
    let span = sink.first.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
    println!(
        "frames {} (key {}), {} KB, {:.1} fps, configs {}",
        sink.frames,
        sink.keys,
        sink.bytes / 1024,
        if span > 0.0 { sink.frames as f32 / span } else { 0.0 },
        sink.configs.len()
    );
}
