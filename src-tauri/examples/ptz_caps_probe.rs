//! Read-only PTZ replies of a Dahua recorder's channels, without starting
//! the app, to compare a real PTZ camera with a fixed one.
//!
//! Reads the installed database read-only for the recorder's stored
//! credentials. For each channel given, sends two read-only requests, one
//! after another:
//! - `ptz.cgi?action=getCurrentProtocolCaps&channel=N` (what PTZ detection uses);
//! - `ptz.cgi?action=getStatus&channel=N` (the position read).
//!
//! Prints each HTTP status and full reply. The password is never printed.
//! Nothing is written to the recorder or the database. Stops at the first
//! refused login.
//!
//! cargo run --example ptz_caps_probe -- <recorder host> <channel> [<channel> ...]
//!
//! With `PTZ_PROBE_CAPS_ONLY=1`, only the capability request is sent.

use sentravue_lib::devices::drivers::{dahua, http::DeviceHttp};
use sentravue_lib::devices::repo;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let host = args.next().expect("recorder host");
    let channels: Vec<i64> = args.map(|a| a.parse().expect("channel number")).collect();
    assert!(!channels.is_empty(), "give at least one channel number");
    let path = std::env::var("SENTRAVUE_DB").unwrap_or_else(|_| r"C:\ProgramData\Sentravue\sentravue.db".into());
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path).read_only(true))
        .await
        .expect("open database read-only");
    let (device_id, driver, status): (i64, String, String) =
        sqlx::query_as("SELECT id, driver, status FROM devices WHERE host = ? ORDER BY id LIMIT 1")
            .bind(&host)
            .fetch_one(&db)
            .await
            .expect("recorder not found in the database");
    println!("device {device_id}: driver {driver}, stored status {status}");
    if driver != "dahua" {
        println!("not a Dahua-driver device; nothing sent");
        return;
    }
    if status == "auth_failed" {
        println!("the app has this recorder's login marked as refused; nothing sent");
        return;
    }
    let creds = repo::credentials(&db, device_id).await.expect("stored credentials");
    let http = DeviceHttp::new(&creds, std::time::Duration::from_secs(8)).expect("http client");
    // PTZ_PROBE_CAPS_ONLY=1: only the capability request, one per channel.
    let actions: &[&str] = if std::env::var("PTZ_PROBE_CAPS_ONLY").is_ok_and(|v| v == "1") {
        &["getCurrentProtocolCaps"]
    } else {
        &["getCurrentProtocolCaps", "getStatus"]
    };
    for ch in channels {
        for &action in actions {
            let path = format!("/cgi-bin/ptz.cgi?action={action}&channel={ch}");
            println!("\n=== channel {ch}: {action} ===");
            match http.get(&path).await {
                Ok(r) => {
                    println!("HTTP {}", r.status);
                    println!("{}", r.body.trim());
                    if dahua::refused_login(&r.body) || r.status == 401 {
                        println!("REFUSED: stop; do not repeat");
                        return;
                    }
                }
                Err(e) => {
                    println!("request failed: {e}");
                    if matches!(e, sentravue_lib::error::AppError::DeviceAuth) {
                        println!("REFUSED: stop; do not repeat");
                    }
                    return;
                }
            }
        }
    }
}
