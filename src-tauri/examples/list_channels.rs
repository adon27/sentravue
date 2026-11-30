//! Lists the channels Sentravue has for one recorder (database read-only).
//! cargo run --example list_channels -- <host> [database file]

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Row;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let host = args.get(1).expect("host").clone();
    let path = args.get(2).cloned().unwrap_or_else(|| r"C:\ProgramData\Sentravue\sentravue.db".into());
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&path).read_only(true))
        .await
        .expect("open read-only");
    let dev = sqlx::query("SELECT id, name, driver, model, 0 AS channel_count, status FROM devices WHERE host = ?")
        .bind(&host)
        .fetch_all(&db)
        .await
        .unwrap();
    for d in &dev {
        println!(
            "device {} '{}' driver={} model={} channel_count={} status={}",
            d.get::<i64, _>("id"),
            d.get::<String, _>("name"),
            d.get::<String, _>("driver"),
            d.get::<String, _>("model"),
            d.get::<i64, _>("channel_count"),
            d.get::<String, _>("status")
        );
        let rows = sqlx::query(
            "SELECT id, channel_number, name, enabled, main_stream_url, sub_stream_url FROM channels \
             WHERE device_id = ? ORDER BY channel_number",
        )
        .bind(d.get::<i64, _>("id"))
        .fetch_all(&db)
        .await
        .unwrap();
        for r in rows {
            let url: String = r.get("main_stream_url");
            let path = url.split_once("/cam/").map(|(_, p)| p.to_string()).unwrap_or(url);
            println!(
                "  ch{:>2} id {:>4} {:<32} enabled={} sub={} {}",
                r.get::<i64, _>("channel_number"),
                r.get::<i64, _>("id"),
                r.get::<String, _>("name"),
                r.get::<bool, _>("enabled"),
                !r.get::<String, _>("sub_stream_url").is_empty(),
                path
            );
        }
    }
}
