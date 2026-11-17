//! Dashboard and diagnostics. Every number comes from live application
//! state or an operating-system measurement.

use serde::Serialize;

use super::{channel_scope, permit, session_passive};
use crate::app::Core;
use crate::error::AppResult;
use crate::events::{Event, EventCounts, EventFilter};
use crate::security::permissions as p;
use crate::sysinfo;

#[derive(Debug, Serialize, Default)]
pub struct Counts {
    pub total: i64,
    pub online: i64,
    pub offline: i64,
    pub other: i64,
}

#[derive(Debug, Serialize)]
pub struct Dashboard {
    pub devices: Counts,
    pub recorders: Counts,
    pub channels: Counts,
    pub active_streams: usize,
    pub live_streams: usize,
    pub viewers: usize,
    pub max_viewers: usize,
    pub total_bitrate_kbps: u64,
    pub recordings_active: i64,
    pub storage: Vec<StorageUsage>,
    pub events: Option<EventCounts>,
    pub recent_events: Vec<Event>,
    pub health: Health,
}

#[derive(Debug, Serialize)]
pub struct StorageUsage {
    pub name: String,
    pub path: String,
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub available: bool,
}

#[derive(Debug, Serialize)]
pub struct Health {
    pub uptime_secs: u64,
    pub database_ok: bool,
    pub cpu_percent: Option<f32>,
    pub logical_cpus: usize,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub process_memory_bytes: Option<u64>,
    pub signed_in_users: usize,
    pub version: &'static str,
}

const CHANNEL_STATUS_SQL: &str = "SELECT CASE        WHEN c.status IN ('offline', 'auth_failed', 'error') THEN 'offline'        WHEN d.status = 'online' THEN 'online'        WHEN d.status IN ('offline', 'auth_failed', 'error') THEN 'offline'        ELSE 'unknown' END AS s, COUNT(*)      FROM channels c JOIN devices d ON d.id = c.device_id      WHERE c.enabled = 1 AND c.no_camera = 0 AND d.enabled = 1 GROUP BY s";

async fn status_counts(core: &Core, sql: &'static str) -> AppResult<Counts> {
    let rows: Vec<(String, i64)> = sqlx::query_as(sql).fetch_all(&core.db).await?;
    let mut c = Counts::default();
    for (status, n) in rows {
        c.total += n;
        match status.as_str() {
            "online" => c.online += n,
            "offline" => c.offline += n,
            _ => c.other += n,
        }
    }
    Ok(c)
}

pub async fn health(core: &Core) -> Health {
    let database_ok = sqlx::query_scalar::<_, i64>("SELECT 1").fetch_one(&core.db).await.is_ok();
    let mem = sysinfo::memory();
    Health {
        uptime_secs: core.started.elapsed().as_secs(),
        database_ok,
        cpu_percent: sysinfo::cpu_percent(),
        logical_cpus: sysinfo::logical_cpus(),
        memory_total_bytes: mem.map(|m| m.total_bytes),
        memory_available_bytes: mem.map(|m| m.available_bytes),
        process_memory_bytes: mem.map(|m| m.process_bytes),
        signed_in_users: core.sessions.active_count(),
        version: env!("CARGO_PKG_VERSION"),
    }
}

pub async fn storage_usage(core: &Core) -> AppResult<Vec<StorageUsage>> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT name, path FROM storage_locations WHERE enabled = 1 ORDER BY name")
            .fetch_all(&core.db)
            .await?;
    let mut out: Vec<StorageUsage> = rows
        .into_iter()
        .map(|(name, path)| {
            let space = sysinfo::disk_space(std::path::Path::new(&path));
            StorageUsage {
                name,
                path,
                total_bytes: space.map(|s| s.total_bytes),
                free_bytes: space.map(|s| s.free_bytes),
                available: space.is_some(),
            }
        })
        .collect();
    // The application data volume is always reported.
    let space = sysinfo::disk_space(&core.paths.data_dir);
    out.insert(
        0,
        StorageUsage {
            name: "Application data".into(),
            path: core.paths.data_dir.display().to_string(),
            total_bytes: space.map(|s| s.total_bytes),
            free_bytes: space.map(|s| s.free_bytes),
            available: space.is_some(),
        },
    );
    Ok(out)
}

/// Dashboard summary. Available to every signed-in user; sections the
/// user lacks permission for are omitted or restricted to their scope.
pub async fn dashboard(core: &Core, token: &str) -> AppResult<Dashboard> {
    let s = session_passive(core, token)?;
    let scope = channel_scope(core, &s).await?;
    let unrestricted = scope.is_none();

    let (devices, recorders, channels) = if unrestricted {
        (
            status_counts(core, "SELECT status, COUNT(*) FROM devices WHERE enabled = 1 GROUP BY status").await?,
            status_counts(
                core,
                "SELECT status, COUNT(*) FROM devices WHERE enabled = 1 AND kind <> 'ip_camera' GROUP BY status",
            )
            .await?,
            // A camera's own status is known only once it has been shown, so it
            // counts as online when its recorder is online and its last stream
            // did not fail; offline when the recorder is offline or the stream failed.
            status_counts(core, CHANNEL_STATUS_SQL).await?,
        )
    } else {
        // Scoped users get counts for their own cameras only.
        let set = scope.as_ref().expect("checked above");
        let mut channels = Counts::default();
        for c in crate::devices::repo::list_channels(&core.db, None).await? {
            if !c.enabled || !set.contains(&c.id) {
                continue;
            }
            channels.total += 1;
            match c.status.as_str() {
                "online" => channels.online += 1,
                "offline" => channels.offline += 1,
                _ => channels.other += 1,
            }
        }
        (Counts::default(), Counts::default(), channels)
    };

    let stats = core.streams.stats();
    let visible = |channel_id: i64| scope.as_ref().map(|set| set.contains(&channel_id)).unwrap_or(true);
    let active_streams = stats.iter().filter(|st| visible(st.channel_id)).count();
    let live_streams = stats.iter().filter(|st| visible(st.channel_id) && st.state == "live").count();
    let total_bitrate_kbps = stats.iter().filter(|st| visible(st.channel_id)).map(|st| st.bitrate_kbps as u64).sum();

    let (events, recent_events) = if s.has(p::EVENTS_VIEW) {
        let scope_vec = scope.as_ref().map(|set| set.iter().copied().collect::<Vec<_>>());
        let recent =
            core.events.list(&EventFilter { limit: Some(12), ..Default::default() }, scope_vec.as_deref()).await?;
        let counts = if unrestricted { Some(core.events.counts().await?) } else { None };
        (counts, recent)
    } else {
        (None, Vec::new())
    };

    let recordings_active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM recordings WHERE status = 'recording'").fetch_one(&core.db).await?;

    Ok(Dashboard {
        devices,
        recorders,
        channels,
        active_streams,
        live_streams,
        viewers: core.streams.viewer_count(),
        max_viewers: core.streams.max_viewers(),
        total_bitrate_kbps,
        recordings_active: if unrestricted { recordings_active } else { 0 },
        storage: if unrestricted { storage_usage(core).await? } else { Vec::new() },
        events,
        recent_events,
        health: health(core).await,
    })
}

#[derive(Debug, Serialize)]
pub struct Diagnostics {
    pub health: Health,
    pub data_dir: String,
    pub log_dir: String,
    pub database_size_bytes: u64,
    pub media_port: u16,
    pub engine: super::live::EngineStats,
    pub storage: Vec<StorageUsage>,
    pub audit_chain_intact: bool,
    pub audit_records: i64,
    /// Start-up H.265 decoding check; `None` while it is still running.
    pub decoder: Option<crate::codec_check::DecoderCapability>,
    /// Last backup, the daily schedule, the last automatic-backup failure
    /// and, after a restore, recording files the database does not list.
    pub backup: crate::backup::BackupStatus,
}

pub async fn diagnostics(core: &Core, token: &str) -> AppResult<Diagnostics> {
    let s = session_passive(core, token)?;
    permit(core, &s, p::SETTINGS_MANAGE).await?;
    let chain = core.audit.verify_chain().await?;
    Ok(Diagnostics {
        health: health(core).await,
        data_dir: core.paths.data_dir.display().to_string(),
        log_dir: core.paths.log_dir.display().to_string(),
        database_size_bytes: std::fs::metadata(&core.paths.db_file).map(|m| m.len()).unwrap_or(0),
        media_port: core.media_port,
        engine: super::live::stream_stats(core, token).await?,
        storage: storage_usage(core).await?,
        audit_chain_intact: chain.intact,
        audit_records: chain.records,
        decoder: core.decoder.get().cloned(),
        backup: crate::backup::status(core).await?,
    })
}

/// Result of the start-up H.265 decoding check, for a warning banner.
/// Available to every signed-in user (it says nothing about cameras);
/// `None` while the check is still running.
pub async fn decoder_capability(core: &Core, token: &str) -> AppResult<Option<crate::codec_check::DecoderCapability>> {
    session_passive(core, token)?;
    Ok(core.decoder.get().cloned())
}

#[cfg(test)]
mod tests {
    use super::super::devices::tests::input as device_input;
    use super::super::testkit::*;
    use super::*;
    use crate::devices::model::ChannelInput;
    use crate::devices::repo;

    #[tokio::test]
    async fn dashboard_reflects_actual_state() {
        let f = fixture().await;
        let d0 = dashboard(&f.core, &f.admin.token).await.unwrap();
        assert_eq!((d0.devices.total, d0.channels.total, d0.active_streams), (0, 0, 0));
        assert!(d0.health.database_ok);

        let d = repo::create_device(&f.core.db, device_input("NVR", "192.0.2.70", "rtsp")).await.unwrap();
        for n in 1..=3 {
            repo::create_channel(
                &f.core.db,
                d.id,
                ChannelInput { channel_number: n, name: format!("c{n}"), enabled: true, ..Default::default() },
            )
            .await
            .unwrap();
        }
        repo::set_device_status(&f.core.db, d.id, "offline", "x").await.unwrap();
        let d1 = dashboard(&f.core, &f.admin.token).await.unwrap();
        assert_eq!((d1.devices.total, d1.devices.offline, d1.recorders.total), (1, 1, 1));
        assert_eq!(d1.channels.total, 3);
        assert_eq!(d1.channels.offline, 3, "cameras of an offline recorder count as offline");
        assert!(!d1.storage.is_empty());
    }

    #[tokio::test]
    async fn scoped_user_dashboard_hides_global_information() {
        let f = fixture().await;
        let d = repo::create_device(&f.core.db, device_input("NVR", "192.0.2.70", "rtsp")).await.unwrap();
        let mut ids = vec![];
        for n in 1..=3 {
            let c = repo::create_channel(
                &f.core.db,
                d.id,
                ChannelInput { channel_number: n, name: format!("c{n}"), enabled: true, ..Default::default() },
            )
            .await
            .unwrap();
            ids.push(c.id);
        }
        let guard = f.user_with("guard", &[p::LIVE_VIEW], &[ids[0]]).await;
        let dash = dashboard(&f.core, &guard.token).await.unwrap();
        assert_eq!(dash.channels.total, 1);
        assert_eq!(dash.devices.total, 0);
        assert!(dash.storage.is_empty() && dash.events.is_none() && dash.recent_events.is_empty());
        assert!(diagnostics(&f.core, &guard.token).await.is_err());
        assert!(diagnostics(&f.core, &f.admin.token).await.unwrap().audit_chain_intact);
    }
}
