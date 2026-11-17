//! Device clock synchronisation: one click for selected or all devices,
//! an optional daily automatic sync, and switching devices to NTP.
//!
//! Recorder clocks drift (Hikvision .227 ran 3 h 47 min slow on
//! 16 Nov 2026), and footage is stamped with the device's clock, so a
//! search by time finds the wrong video. Every change is read back to
//! confirm it and recorded in the audit log.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Semaphore;

use super::{audit_ok, permit, session};
use crate::app::Core;
use crate::devices::{drivers, repo};
use crate::error::{AppError, AppResult};
use crate::security::audit::Actor;
use crate::security::permissions as p;

const CONCURRENCY: usize = 8;
/// A read-back within this many seconds counts as synchronised (one HTTP
/// round trip plus the device's one-second clock resolution).
pub const SYNCED_WITHIN_SECS: i64 = 3;
/// A device this close is left alone. Stepping a recording NVR's clock, even
/// by a few seconds backwards, makes it cut its files and raise
/// `RecordFailure` on every channel (seen on .32, 17 Nov 2026, after a 5 s
/// step). Small drift is NTP's job.
pub const ALREADY_IN_SYNC_SECS: i64 = 30;

#[derive(Debug, Clone, Serialize)]
pub struct SyncOutcome {
    pub device_id: i64,
    pub name: String,
    /// Device minus PC before the change, when it could be read.
    pub skew_before: Option<i64>,
    /// Device minus PC read back after the change.
    pub skew_after: Option<i64>,
    /// True when the device accepted the change and reads back in sync, or
    /// was already within [`ALREADY_IN_SYNC_SECS`] and was left unchanged.
    pub synced: bool,
    /// True when the clock was already close enough and was not set.
    pub unchanged: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncReport {
    pub results: Vec<SyncOutcome>,
    pub synced: usize,
    pub failed: usize,
}

async fn sync_one(core: &Core, device: &crate::devices::model::Device) -> SyncOutcome {
    let mut out = SyncOutcome {
        device_id: device.id,
        name: device.name.clone(),
        skew_before: None,
        skew_after: None,
        synced: false,
        unchanged: false,
        error: None,
    };
    let result: AppResult<()> = async {
        let creds = repo::credentials(&core.db, device.id).await?;
        out.skew_before = drivers::check(&creds).await?;
        if let Some(skew) = out.skew_before.filter(|s| s.abs() <= ALREADY_IN_SYNC_SECS) {
            out.skew_after = Some(skew);
            out.unchanged = true;
            repo::set_device_clock(&core.db, device.id, Some(skew)).await?;
            return Ok(());
        }
        drivers::set_time(&creds).await?;
        out.skew_after = drivers::check(&creds).await?;
        repo::set_device_clock(&core.db, device.id, out.skew_after).await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            out.synced = out.unchanged || out.skew_after.is_some_and(|s| s.abs() <= SYNCED_WITHIN_SECS);
            if !out.synced {
                out.error = Some(match out.skew_after {
                    Some(s) => format!("the device accepted the time but reads back {s} s off"),
                    None => "the device accepted the time but does not report it back".into(),
                });
            }
        }
        Err(AppError::DeviceAuth) => out.error = Some("the device rejected the user name or password".into()),
        Err(e) => out.error = Some(e.to_string()),
    }
    out
}

/// Sets each device's clock to this computer's time and reads it back.
/// `ids` empty means every enabled Dahua and Hikvision device.
pub async fn sync_device_time_as(core: &Arc<Core>, actor: &Actor, ids: &[i64]) -> AppResult<SyncReport> {
    let devices: Vec<_> = repo::list_devices(&core.db)
        .await?
        .into_iter()
        .filter(|d| if ids.is_empty() { d.enabled } else { ids.contains(&d.id) })
        .collect();
    let limiter = Arc::new(Semaphore::new(CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    let mut results = Vec::new();
    for d in devices {
        if !drivers::supports(&d.driver) {
            if !ids.is_empty() {
                results.push(SyncOutcome {
                    device_id: d.id,
                    name: d.name.clone(),
                    skew_before: None,
                    skew_after: None,
                    synced: false,
                    unchanged: false,
                    error: Some("time sync is available for Dahua and Hikvision devices".into()),
                });
            }
            continue;
        }
        let (core, limiter) = (core.clone(), limiter.clone());
        tasks.spawn(async move {
            let _permit = limiter.acquire_owned().await;
            sync_one(&core, &d).await
        });
    }
    while let Some(joined) = tasks.join_next().await {
        if let Ok(r) = joined {
            results.push(r);
        }
    }
    results.sort_by_key(|r| r.device_id);
    let synced = results.iter().filter(|r| r.synced).count();
    let failed = results.len() - synced;
    for r in &results {
        tracing::info!(
            device_id = r.device_id,
            before = ?r.skew_before,
            after = ?r.skew_after,
            synced = r.synced,
            unchanged = r.unchanged,
            "device time sync"
        );
    }
    let summary: Vec<_> = results
        .iter()
        .map(
            |r| json!({ "device_id": r.device_id, "before": r.skew_before, "after": r.skew_after, "synced": r.synced, "unchanged": r.unchanged }),
        )
        .collect();
    core.audit
        .record_best_effort(
            actor,
            "device.time_sync",
            "",
            if failed == 0 {
                crate::security::audit::Outcome::Success
            } else {
                crate::security::audit::Outcome::Failure
            },
            json!({ "synced": synced, "failed": failed, "devices": summary }),
        )
        .await;
    Ok(SyncReport { results, synced, failed })
}

pub async fn sync_device_time(core: &Core, token: &str, ids: Vec<i64>) -> AppResult<SyncReport> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let actor = Actor { user_id: Some(s.user_id), username: s.username.clone() };
    sync_device_time_as(&core.self_arc(), &actor, &ids).await
}

#[derive(Debug, Clone, Deserialize)]
pub struct NtpRequest {
    pub ids: Vec<i64>,
    /// Host name or IP address of the NTP server.
    pub server: String,
    /// Re-sync interval in minutes (default 60).
    #[serde(default)]
    pub interval_minutes: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NtpOutcome {
    pub device_id: i64,
    pub name: String,
    pub ok: bool,
    pub error: Option<String>,
}

fn valid_ntp_server(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// Points devices at an NTP server and switches them to NTP time.
pub async fn enable_device_ntp(core: &Core, token: &str, req: NtpRequest) -> AppResult<Vec<NtpOutcome>> {
    let s = session(core, token)?;
    permit(core, &s, p::DEVICES_MANAGE).await?;
    let server = req.server.trim().to_string();
    if !valid_ntp_server(&server) {
        return Err(AppError::invalid("enter the NTP server as a host name or IP address"));
    }
    let interval = req.interval_minutes.unwrap_or(60).clamp(1, 10_080);
    let mut out = Vec::new();
    for id in &req.ids {
        let d = repo::get_device(&core.db, *id).await?;
        let result = async {
            let creds = repo::credentials(&core.db, d.id).await?;
            drivers::set_ntp(&creds, &server, interval).await
        }
        .await;
        out.push(NtpOutcome {
            device_id: d.id,
            name: d.name.clone(),
            ok: result.is_ok(),
            error: result.err().map(|e| e.to_string()),
        });
    }
    let ok = out.iter().filter(|o| o.ok).count();
    audit_ok(
        core,
        &s,
        "device.ntp_enable",
        "",
        json!({ "server": server, "interval_minutes": interval, "ok": ok, "failed": out.len() - ok, "ids": req.ids }),
    )
    .await;
    Ok(out)
}

/// Runs the daily automatic sync at the hour set in
/// `devices.time_sync_daily` (off by default).
/// Day of the last daily sync. Kept outside the loop so that a restarted
/// loop (see app::spawn_supervised) does not sync every device again.
static LAST_DAILY_RUN: std::sync::Mutex<Option<chrono::NaiveDate>> = std::sync::Mutex::new(None);

pub async fn daily_task(core: std::sync::Weak<Core>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let Some(core) = core.upgrade() else { return };
        let setting =
            crate::settings::get(&core.db, crate::settings::TIME_SYNC_DAILY).await.unwrap_or_else(|_| "off".into());
        let now = chrono::Local::now().naive_local();
        let last_run = *LAST_DAILY_RUN.lock().unwrap_or_else(|e| e.into_inner());
        if is_daily_due(&setting, now, last_run) {
            *LAST_DAILY_RUN.lock().unwrap_or_else(|e| e.into_inner()) = Some(now.date());
            match sync_device_time_as(&core, &Actor::system(), &[]).await {
                Ok(r) => tracing::info!(synced = r.synced, failed = r.failed, "daily device time sync"),
                Err(e) => tracing::error!(error = %e, "daily device time sync failed"),
            }
        }
    }
}

/// True once per day, in the hour named by the setting ("08:00").
pub fn is_daily_due(setting: &str, now: chrono::NaiveDateTime, last_run: Option<chrono::NaiveDate>) -> bool {
    let Some(hour) = setting.strip_suffix(":00").and_then(|h| h.parse::<u32>().ok()) else { return false };
    use chrono::Timelike;
    now.hour() == hour && last_run != Some(now.date())
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;
    use crate::devices::drivers::http::testserver;

    #[test]
    fn daily_sync_runs_once_in_its_hour() {
        let t = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        assert!(is_daily_due("08:00", t("2026-11-16 08:01"), None));
        assert!(!is_daily_due("08:00", t("2026-11-16 08:30"), Some(t("2026-11-16 08:01").date())));
        assert!(is_daily_due("08:00", t("2026-11-17 08:00"), Some(t("2026-11-16 08:01").date())));
        assert!(!is_daily_due("08:00", t("2026-11-16 09:00"), None));
        assert!(!is_daily_due("off", t("2026-11-16 08:00"), None));
    }

    #[test]
    fn ntp_server_is_validated() {
        assert!(valid_ntp_server("203.0.113.10") && valid_ntp_server("time.windows.com"));
        assert!(!valid_ntp_server("") && !valid_ntp_server("a b") && !valid_ntp_server("x;rm"));
    }

    fn dahua(port: u16) -> crate::devices::model::DeviceInput {
        let mut d = super::super::devices::tests::input("XVR .68", "127.0.0.1", "dahua");
        d.http_port = port as i64;
        d
    }

    #[tokio::test]
    async fn refused_change_is_reported() {
        let f = fixture().await;
        // The device does not offer setCurrentTime (404).
        let (port, _, log) = testserver::start_recorded(
            vec![("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2000-01-01 00:00:00\r\n")],
            Some("Login to X"),
        )
        .await;
        let d = repo::create_device(&f.core.db, dahua(port)).await.unwrap();
        let r = sync_device_time(&f.core, &f.admin.token, vec![d.id]).await.unwrap();
        assert_eq!((r.synced, r.failed), (0, 1));
        let o = &r.results[0];
        assert!(o.skew_before.unwrap() < -3600);
        assert!(o.error.as_deref().unwrap().contains("does not offer"), "{:?}", o.error);
        assert!(log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("GET /cgi-bin/global.cgi?action=setCurrentTime&time=")));
        let audit = f.core.audit.list(Some("device.time_sync"), None, None, None, 10, 0).await.unwrap();
        assert_eq!(audit.len(), 1);
    }

    #[tokio::test]
    async fn accepted_change_is_verified_by_reading_back() {
        let f = fixture().await;
        // The device answers OK but its clock stays in 2000: the read-back
        // must report that the sync did not take effect.
        let port = testserver::start(
            vec![
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, "result=2000-01-01 00:00:00\r\n"),
                ("/cgi-bin/global.cgi?action=setCurrentTime*", 200, "OK\r\n"),
            ],
            Some("Login to X"),
        )
        .await;
        let d = repo::create_device(&f.core.db, dahua(port)).await.unwrap();
        let r = sync_device_time(&f.core, &f.admin.token, vec![]).await.unwrap();
        let o = r.results.iter().find(|o| o.device_id == d.id).unwrap();
        assert!(!o.synced);
        assert!(
            o.error.as_deref().unwrap().starts_with("the device accepted the time but reads back"),
            "{:?}",
            o.error
        );
        let stored = repo::get_device(&f.core.db, d.id).await.unwrap();
        assert_eq!(stored.clock_skew_secs, o.skew_after, "the read-back is stored");
    }

    #[tokio::test]
    async fn a_clock_already_close_is_not_touched() {
        let f = fixture().await;
        // The device is 5 s fast: within the margin, so setCurrentTime must
        // not be sent (stepping it back is what raised RecordFailure on .32).
        let fast = chrono::Local::now().naive_local() + chrono::Duration::seconds(5);
        let reply: &'static str =
            Box::leak(format!("result={}\r\n", fast.format("%Y-%m-%d %H:%M:%S")).into_boxed_str());
        let (port, _, log) = testserver::start_recorded(
            vec![
                ("/cgi-bin/global.cgi?action=getCurrentTime", 200, reply),
                ("/cgi-bin/global.cgi?action=setCurrentTime*", 200, "OK\r\n"),
            ],
            Some("Login to X"),
        )
        .await;
        let d = repo::create_device(&f.core.db, dahua(port)).await.unwrap();
        let r = sync_device_time(&f.core, &f.admin.token, vec![d.id]).await.unwrap();
        let o = &r.results[0];
        assert!(o.synced && o.unchanged, "{o:?}");
        assert!(o.skew_before.unwrap().abs() <= ALREADY_IN_SYNC_SECS);
        assert!(!log.lock().unwrap().iter().any(|l| l.contains("setCurrentTime")), "the clock was not set");
    }

    #[tokio::test]
    async fn sync_requires_device_management() {
        let f = fixture().await;
        let viewer = f.user_with("viewer", &[p::LIVE_VIEW], &[]).await;
        assert!(matches!(sync_device_time(&f.core, &viewer.token, vec![]).await, Err(AppError::Forbidden(_))));
    }
}
