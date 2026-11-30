//! Application settings stored in the database.
//!
//! Only keys declared in `DEFINITIONS` can be read or written, and every
//! value is validated against its definition.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Kind {
    Int {
        min: i64,
        max: i64,
    },
    Bool,
    Choice {
        options: &'static [&'static str],
    },
    /// A folder path; empty means the default folder.
    Folder,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Definition {
    pub key: &'static str,
    pub default: &'static str,
    pub kind: Kind,
    pub label: &'static str,
    pub help: &'static str,
    pub category: &'static str,
}

pub const MAX_VIEWERS: &str = "stream.max_viewers";
pub const MAX_CONNECTING: &str = "stream.max_connecting";
pub const GRID_PROFILE_THRESHOLD: &str = "stream.main_stream_max_tiles";
pub const HARDWARE_DECODE: &str = "stream.hardware_decode";
pub const PICTURE_SHAPE: &str = "live.picture_shape";
pub const IDLE_LOCK_MINUTES: &str = "session.idle_lock_minutes";
pub const HEALTH_INTERVAL: &str = "health.interval_secs";
pub const EVENT_RETENTION_DAYS: &str = "events.retention_days";
pub const AUDIT_RETENTION_DAYS: &str = "audit.retention_days";
pub const EVENT_SOUND: &str = "events.sound";
pub const DEVICE_ALARMS: &str = "events.device_alarms";
pub const THEME: &str = "ui.theme";
pub const ALERT_OFFLINE: &str = "alerts.offline";
pub const ALERT_RECORDING: &str = "alerts.recording";
pub const ALERT_DISK: &str = "alerts.disk";
pub const ALERT_MOTION: &str = "alerts.motion";
pub const ALERT_SMART: &str = "alerts.smart";
pub const ALERT_TAMPER: &str = "alerts.tamper";
pub const ALERT_ALARM_INPUT: &str = "alerts.alarm_input";
pub const ALERT_SECURITY: &str = "alerts.security";
pub const SEGMENT_SECONDS: &str = "recording.segment_seconds";
pub const RECORDING_HEALTH_CHECK: &str = "recording.health_check";
pub const RECORDING_HEALTH_INTERVAL: &str = "recording.health_interval_minutes";
pub const RECORDING_HEALTH_WINDOW: &str = "recording.health_window_minutes";
pub const RECORDING_DISK_FREE_WARN: &str = "recording.disk_free_warn_percent";
pub const ALLOW_AUTO_LOGIN: &str = "security.allow_auto_login";
pub const TIME_SYNC_DAILY: &str = "devices.time_sync_daily";
pub const START_WITH_WINDOWS: &str = "system.start_with_windows";
pub const BACKUP_DAILY_AT: &str = "backup.daily_at";
pub const BACKUP_KEEP: &str = "backup.keep";
pub const SNAPSHOT_DIR: &str = "files.snapshot_dir";
pub const CLIP_DIR: &str = "files.clip_dir";

/// "off" or a whole hour, for the daily time sync.
pub const DAILY_HOURS: &[&str] = &[
    "off", "00:00", "01:00", "02:00", "03:00", "04:00", "05:00", "06:00", "07:00", "08:00", "09:00", "10:00", "11:00",
    "12:00", "13:00", "14:00", "15:00", "16:00", "17:00", "18:00", "19:00", "20:00", "21:00", "22:00", "23:00",
];

pub const DEFINITIONS: &[Definition] = &[
    Definition {
        key: MAX_VIEWERS,
        default: "64",
        kind: Kind::Int { min: 1, max: 4096 },
        label: "Maximum simultaneous live streams",
        help: "",
        category: "Streaming",
    },
    Definition {
        key: MAX_CONNECTING,
        // 16: a 100-camera wall fills in about half the time of 8 (measured
        // on site, 18 Nov 2026); each attempt is one connection to one
        // recorder, and recorders serve many at once.
        default: "16",
        kind: Kind::Int { min: 1, max: 64 },
        label: "Simultaneous connection attempts",
        help: "",
        category: "Advanced",
    },
    Definition {
        key: GRID_PROFILE_THRESHOLD,
        default: "4",
        kind: Kind::Int { min: 0, max: 64 },
        label: "Use main stream up to this many tiles",
        help: "",
        category: "Streaming",
    },
    Definition {
        key: HARDWARE_DECODE,
        default: "prefer-hardware",
        kind: Kind::Choice { options: &["prefer-hardware", "prefer-software", "no-preference"] },
        label: "Video decoding (GPU or CPU)",
        help: "",
        category: "Streaming",
    },
    Definition {
        key: PICTURE_SHAPE,
        default: "stretch",
        kind: Kind::Choice { options: &["stretch", "original", "crop"] },
        label: "Picture shape in tiles",
        help: "Stretch fills each tile with the whole picture, as SmartPSS does. A camera's own choice (right-click the tile) overrides this.",
        category: "Streaming",
    },
    Definition {
        key: IDLE_LOCK_MINUTES,
        default: "15",
        kind: Kind::Int { min: 0, max: 720 },
        label: "Lock after this many idle minutes",
        help: "0 = never lock.",
        category: "Security",
    },
    Definition {
        key: ALLOW_AUTO_LOGIN,
        default: "true",
        kind: Kind::Bool,
        label: "Allow automatic sign-in",
        help: "Anyone using this Windows account gets in without a password.",
        category: "Security",
    },
    Definition {
        key: HEALTH_INTERVAL,
        default: "30",
        kind: Kind::Int { min: 10, max: 3600 },
        label: "Device health check interval (seconds)",
        help: "",
        category: "Advanced",
    },
    Definition {
        key: START_WITH_WINDOWS,
        default: "true",
        kind: Kind::Bool,
        label: "Start Sentravue when Windows starts",
        help: "",
        category: "System",
    },
    Definition {
        key: TIME_SYNC_DAILY,
        default: "off",
        kind: Kind::Choice { options: DAILY_HOURS },
        label: "Daily device time sync",
        help: "",
        category: "Devices",
    },
    Definition {
        key: BACKUP_DAILY_AT,
        default: "02:00",
        kind: Kind::Choice { options: DAILY_HOURS },
        label: "Daily database backup",
        help: "",
        category: "Backup",
    },
    Definition {
        key: BACKUP_KEEP,
        default: "14",
        kind: Kind::Int { min: 1, max: 365 },
        label: "Automatic backups to keep",
        help: "",
        category: "Backup",
    },
    Definition {
        key: EVENT_RETENTION_DAYS,
        default: "90",
        kind: Kind::Int { min: 1, max: 3650 },
        label: "Keep events for (days)",
        help: "",
        category: "Events",
    },
    Definition {
        key: AUDIT_RETENTION_DAYS,
        default: "365",
        kind: Kind::Int { min: 30, max: 3650 },
        label: "Keep audit records for (days)",
        help: "",
        category: "Security",
    },
    Definition {
        key: SEGMENT_SECONDS,
        default: "120",
        kind: Kind::Int { min: 30, max: 600 },
        label: "Recording file length (seconds)",
        help: "",
        category: "Advanced",
    },
    Definition {
        key: RECORDING_HEALTH_CHECK,
        default: "true",
        kind: Kind::Bool,
        label: "Check that recorders are recording",
        help: "",
        category: "Recording",
    },
    Definition {
        key: RECORDING_HEALTH_INTERVAL,
        default: "10",
        kind: Kind::Int { min: 2, max: 1440 },
        label: "Recording check interval (minutes)",
        help: "",
        category: "Advanced",
    },
    Definition {
        key: RECORDING_HEALTH_WINDOW,
        default: "15",
        kind: Kind::Int { min: 5, max: 1440 },
        label: "Report a camera after (minutes without recording)",
        help: "",
        category: "Advanced",
    },
    Definition {
        key: RECORDING_DISK_FREE_WARN,
        default: "5",
        kind: Kind::Int { min: 0, max: 50 },
        label: "Warn when recorder disk free space is below (%)",
        help: "0 = off.",
        category: "Recording",
    },
    Definition {
        key: ALERT_OFFLINE,
        default: "true",
        kind: Kind::Bool,
        label: "Recorder or camera offline (with from–to time)",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_RECORDING,
        default: "true",
        kind: Kind::Bool,
        label: "Recording stopped on a recorder",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_DISK,
        default: "true",
        kind: Kind::Bool,
        label: "Recorder or storage disk full, failed or missing",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_SECURITY,
        default: "true",
        kind: Kind::Bool,
        label: "Failed logins and IP address conflicts",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_TAMPER,
        default: "false",
        kind: Kind::Bool,
        label: "Camera covered or moved (tampering)",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_ALARM_INPUT,
        default: "false",
        kind: Kind::Bool,
        label: "Alarm inputs (sensors, panic buttons)",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_MOTION,
        default: "false",
        kind: Kind::Bool,
        label: "Motion detection",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: ALERT_SMART,
        default: "false",
        kind: Kind::Bool,
        label: "Smart events (line crossing, intrusion, face)",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: EVENT_SOUND,
        default: "true",
        kind: Kind::Bool,
        label: "Play a sound for critical events",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: DEVICE_ALARMS,
        default: "true",
        kind: Kind::Bool,
        label: "Receive alarms from recorders (needed for recorder alerts)",
        help: "",
        category: "Alerts",
    },
    Definition {
        key: SNAPSHOT_DIR,
        default: "",
        kind: Kind::Folder,
        label: "Snapshot folder",
        help: "",
        category: "Files",
    },
    Definition {
        key: CLIP_DIR,
        default: "",
        kind: Kind::Folder,
        label: "Downloaded clips folder",
        help: "",
        category: "Files",
    },
    Definition {
        key: THEME,
        default: "dark",
        kind: Kind::Choice { options: &["dark", "light"] },
        label: "Theme",
        help: "",
        category: "Interface",
    },
];

pub fn definition(key: &str) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|d| d.key == key)
}

pub fn validate(def: &Definition, value: &str) -> AppResult<String> {
    let value = value.trim();
    match def.kind {
        Kind::Int { min, max } => {
            let n: i64 =
                value.parse().map_err(|_| AppError::invalid(format!("{} must be a whole number", def.label)))?;
            if !(min..=max).contains(&n) {
                return Err(AppError::invalid(format!("{} must be between {min} and {max}", def.label)));
            }
            Ok(n.to_string())
        }
        Kind::Bool => match value {
            "true" | "false" => Ok(value.to_string()),
            _ => Err(AppError::invalid(format!("{} must be true or false", def.label))),
        },
        Kind::Folder => {
            let path = std::path::Path::new(value);
            if value.is_empty() {
                Ok(String::new())
            } else if value.len() > 240 || value.chars().any(char::is_control) || !path.is_absolute() {
                Err(AppError::invalid(format!("{} must be a full folder path, such as D:\\CCTV\\Snapshots", def.label)))
            } else {
                // Keep the slash of a drive root: "D:" alone means the current folder on D.
                let trimmed = value.trim_end_matches(['\\', '/']);
                Ok(if trimmed.ends_with(':') { value.to_string() } else { trimmed.to_string() })
            }
        }
        Kind::Choice { options } => {
            if options.contains(&value) {
                Ok(value.to_string())
            } else {
                Err(AppError::invalid(format!("{} has an invalid value", def.label)))
            }
        }
    }
}

pub async fn get(db: &Db, key: &str) -> AppResult<String> {
    let def = definition(key).ok_or_else(|| AppError::invalid(format!("unknown setting '{key}'")))?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = ?").bind(key).fetch_optional(db).await?;
    // A stored value that no longer validates (for example after an
    // upgrade narrowed a range) falls back to the default.
    Ok(stored.and_then(|v| validate(def, &v).ok()).unwrap_or_else(|| def.default.to_string()))
}

pub async fn get_i64(db: &Db, key: &str) -> AppResult<i64> {
    get(db, key).await?.parse().map_err(|_| AppError::internal(format!("setting '{key}' is not numeric")))
}

pub async fn set(db: &Db, key: &str, value: &str) -> AppResult<String> {
    let def = definition(key).ok_or_else(|| AppError::invalid(format!("unknown setting '{key}'")))?;
    let value = validate(def, value)?;
    sqlx::query(
        "INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(&value)
    .bind(now())
    .execute(db)
    .await?;
    Ok(value)
}

pub async fn all(db: &Db) -> AppResult<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for def in DEFINITIONS {
        out.insert(def.key.to_string(), get(db, def.key).await?);
    }
    Ok(out)
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    #[test]
    fn folder_paths_are_checked_and_drive_roots_kept() {
        let def = definition(SNAPSHOT_DIR).unwrap();
        assert_eq!(validate(def, "").unwrap(), "");
        assert_eq!(validate(def, "D:\\CCTV\\Snapshots\\").unwrap(), "D:\\CCTV\\Snapshots");
        assert_eq!(validate(def, "D:\\").unwrap(), "D:\\");
        assert!(validate(def, "Snapshots").is_err(), "relative path");
        assert!(validate(def, "D:\\a\u{7}b").is_err(), "control character");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn defaults_set_and_validation() {
        let db = crate::db::open_in_memory().await.unwrap();
        assert_eq!(get_i64(&db, MAX_VIEWERS).await.unwrap(), 64);
        assert_eq!(set(&db, MAX_VIEWERS, " 128 ").await.unwrap(), "128");
        assert_eq!(get_i64(&db, MAX_VIEWERS).await.unwrap(), 128);
        assert!(set(&db, MAX_VIEWERS, "0").await.is_err());
        assert!(set(&db, MAX_VIEWERS, "many").await.is_err());
        assert!(set(&db, THEME, "pink").await.is_err());
        assert_eq!(get(&db, PICTURE_SHAPE).await.unwrap(), "stretch", "fills tiles like SmartPSS");
        assert!(set(&db, PICTURE_SHAPE, "crop").await.is_ok());
        assert!(set(&db, PICTURE_SHAPE, "fill").await.is_err());
        assert!(set(&db, EVENT_SOUND, "yes").await.is_err());
        assert!(set(&db, "audit.chain_anchor", "x").await.is_err(), "internal keys are not settable");
        assert!(get(&db, "nope").await.is_err());
        assert_eq!(all(&db).await.unwrap().len(), DEFINITIONS.len());
    }

    #[test]
    fn defaults_are_valid() {
        for d in DEFINITIONS {
            assert!(validate(d, d.default).is_ok(), "{}", d.key);
        }
    }
}
