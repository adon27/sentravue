//! One read-only camera-state check of a Dahua recorder, without starting
//! the app.
//!
//! Reads the installed database read-only for the recorder's stored
//! credentials, then sends ONE request, the same one the app sends:
//! `GET /cgi-bin/LogicDeviceManager.cgi?action=getCameraState&uniqueChannels[0]=-1`
//! (Digest: the first, unsigned try is answered with the 401 challenge, then
//! the signed request). Prints the HTTP status and the reply, which holds
//! channel numbers and states only. The password is never printed. Nothing
//! is written to the recorder or the database. Stops on a refusal.
//!
//! cargo run --example camera_state_probe -- <recorder host>

use sentravue_lib::devices::drivers::{dahua, http::DeviceHttp};
use sentravue_lib::devices::repo;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[tokio::main]
async fn main() {
    let host = std::env::args().nth(1).expect("recorder host");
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
    match http.get(dahua::CAMERA_STATE_PATH).await {
        Ok(r) => {
            println!("HTTP {}", r.status);
            println!("{}", r.body.trim());
            if dahua::refused_login(&r.body) || r.status == 401 {
                println!("REFUSED: stop; do not repeat");
                return;
            }
            let states = dahua::parse_camera_states(&dahua::parse_kv(&r.body));
            for (n, s) in &states {
                println!("channel {n:>2}: {s}{}", if dahua::no_camera(s) { "  -> marked No camera" } else { "" });
            }
            if states.is_empty() {
                println!("no channel states in the reply: nothing would be marked");
            }
        }
        Err(e) => println!("request failed: {e}"),
    }
}
