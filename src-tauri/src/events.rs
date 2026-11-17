//! Event engine: persistent event history, acknowledgement and live
//! notification of subscribers.

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};

pub const SEVERITIES: &[&str] = &["info", "warning", "critical"];

pub mod kind {
    pub const DEVICE_OFFLINE: &str = "device_offline";
    pub const DEVICE_ONLINE: &str = "device_online";
    pub const DEVICE_AUTH_FAILED: &str = "device_auth_failed";
    pub const CLOCK_SKEW: &str = "clock_skew";
    /// This computer cannot decode the cameras' video format.
    pub const DECODER_SUPPORT: &str = "decoder_support";
    /// The display part of the application failed and was recovered.
    pub const APP_RECOVERED: &str = "app_recovered";
    pub const VIDEO_LOSS: &str = "video_loss";
    pub const VIDEO_RESTORED: &str = "video_restored";
    pub const STREAM_ERROR: &str = "stream_error";
    pub const STORAGE_WARNING: &str = "storage_warning";
    pub const STORAGE_CRITICAL: &str = "storage_critical";
    pub const RECORDING_ERROR: &str = "recording_error";
    pub const MOTION: &str = "motion";
    pub const DEVICE_EVENT: &str = "device_event";

    // Alarms reported by the recorders themselves (see `device_events`).
    // `motion` above is shared with them.
    /// The recorder reports a camera input without video (distinct from
    /// `video_loss`, which this application's own stream raises).
    pub const DEVICE_VIDEO_LOSS: &str = "device_video_loss";
    /// Camera covered, blinded or moved.
    pub const TAMPER: &str = "tamper";
    /// A wired alarm input on the recorder changed (sensor, panic button).
    pub const ALARM_INPUT: &str = "alarm_input";
    pub const DISK_FULL: &str = "disk_full";
    /// Hard disk missing, failed or unformatted.
    pub const DISK_ERROR: &str = "disk_error";
    /// Failed logins or other unauthorised access at the recorder.
    pub const ILLEGAL_ACCESS: &str = "illegal_access";
    pub const IP_CONFLICT: &str = "ip_conflict";
    /// The recorder's network link went down.
    pub const NETWORK_DOWN: &str = "network_down";
    /// The recorder could not record.
    pub const RECORD_FAILURE: &str = "record_failure";
    /// Smart event: a line (tripwire) was crossed.
    pub const LINE_CROSS: &str = "line_cross";
    /// Smart event: someone or something entered a guarded area.
    pub const INTRUSION: &str = "intrusion";
    /// Smart event: a face was detected or recognised.
    pub const FACE: &str = "face";
    /// The recorder refused the alarm subscription (password or the
    /// account's rights); its alarms are paused until its settings change.
    pub const ALARM_SUBSCRIPTION_REFUSED: &str = "alarm_subscription_refused";

    // Raised by the periodic recording health check (`recording_health`),
    // which asks each recorder what it has recorded and how its disks are,
    // only when a state starts or ends.
    /// A camera has nothing recorded on its recorder in the check window.
    pub const RECORDING_MISSING: &str = "recording_missing";
    /// A camera reported as not recording is recording again.
    pub const RECORDING_RESTORED: &str = "recording_restored";
    /// The recorder reports a failed or unformatted disk.
    pub const RECORDER_DISK_ERROR: &str = "recorder_disk_error";
    /// The recorder's disks are full (or below the free-space warning) and
    /// it is not known to overwrite old footage.
    pub const RECORDER_DISK_FULL: &str = "recorder_disk_full";
    /// The recorder reports no disk at all.
    pub const RECORDER_NO_DISK: &str = "recorder_no_disk";
    /// A disk problem reported earlier has cleared.
    pub const RECORDER_DISK_OK: &str = "recorder_disk_ok";
}

/// Alert types the operator can switch off (Settings > Alerts). A switched-off
/// type is not stored, listed or counted. Kinds not listed here (application
/// and system messages) are always kept.
pub const ALERT_GROUPS: &[(&str, &[&str])] = &[
    (
        crate::settings::ALERT_OFFLINE,
        &[
            kind::DEVICE_OFFLINE,
            kind::DEVICE_ONLINE,
            kind::DEVICE_AUTH_FAILED,
            kind::VIDEO_LOSS,
            kind::VIDEO_RESTORED,
            kind::DEVICE_VIDEO_LOSS,
            kind::STREAM_ERROR,
            kind::NETWORK_DOWN,
        ],
    ),
    (
        crate::settings::ALERT_RECORDING,
        &[kind::RECORDING_MISSING, kind::RECORDING_RESTORED, kind::RECORD_FAILURE, kind::RECORDING_ERROR],
    ),
    (
        crate::settings::ALERT_DISK,
        &[
            kind::DISK_FULL,
            kind::DISK_ERROR,
            kind::RECORDER_DISK_ERROR,
            kind::RECORDER_DISK_FULL,
            kind::RECORDER_NO_DISK,
            kind::RECORDER_DISK_OK,
            kind::STORAGE_WARNING,
            kind::STORAGE_CRITICAL,
        ],
    ),
    (crate::settings::ALERT_SECURITY, &[kind::ILLEGAL_ACCESS, kind::IP_CONFLICT]),
    (crate::settings::ALERT_TAMPER, &[kind::TAMPER]),
    (crate::settings::ALERT_ALARM_INPUT, &[kind::ALARM_INPUT]),
    (crate::settings::ALERT_MOTION, &[kind::MOTION]),
    (crate::settings::ALERT_SMART, &[kind::LINE_CROSS, kind::INTRUSION, kind::FACE]),
];

/// An event that ends a condition, and the kinds of condition it ends. The
/// condition's event gets `ended_at` and the ending event `started_at`, so
/// the period (offline from 10:02 to 10:45, say) is known.
const ENDS: &[(&str, &[&str])] = &[
    (kind::DEVICE_ONLINE, &[kind::DEVICE_OFFLINE, kind::DEVICE_AUTH_FAILED]),
    (kind::VIDEO_RESTORED, &[kind::VIDEO_LOSS, kind::STREAM_ERROR]),
    (kind::RECORDING_RESTORED, &[kind::RECORDING_MISSING]),
    (kind::RECORDER_DISK_OK, &[kind::RECORDER_DISK_ERROR, kind::RECORDER_DISK_FULL, kind::RECORDER_NO_DISK]),
];

/// A condition that lasts until an ending event (or the recorder's own end
/// signal) closes it: raised once per outage.
fn is_lasting(kind: &str) -> bool {
    kind == kind::DEVICE_VIDEO_LOSS || ENDS.iter().any(|(_, starts)| starts.contains(&kind))
}

/// "45 s", "43 min", "2 h 5 min", "3 d 4 h".
pub fn human_duration(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        3600..=86_399 => match (s % 3600) / 60 {
            0 => format!("{} h", s / 3600),
            m => format!("{} h {m} min", s / 3600),
        },
        _ => match (s % 86_400) / 3600 {
            0 => format!("{} d", s / 86_400),
            h => format!("{} d {h} h", s / 86_400),
        },
    }
}

fn seconds_between(from: &str, to: &str) -> Option<i64> {
    let a = chrono::DateTime::parse_from_rfc3339(from).ok()?;
    let b = chrono::DateTime::parse_from_rfc3339(to).ok()?;
    Some((b - a).num_seconds())
}

/// Adds the conditions of `filter` (on `events e` joined with `devices d`
/// and `channels c`) and leaves out switched-off alert kinds (`hidden`).
/// Shared by `list` and `acknowledge_matching`, so both see the same events.
fn push_filter(qb: &mut sqlx::QueryBuilder<sqlx::Sqlite>, filter: &EventFilter, hidden: &[&str]) {
    if let Some(k) = filter.kind.as_deref().filter(|s| !s.is_empty()) {
        qb.push(" AND e.kind = ").push_bind(k.to_string());
    }
    if let Some(s) = filter.severity.as_deref().filter(|s| !s.is_empty()) {
        qb.push(" AND e.severity = ").push_bind(s.to_string());
    }
    if let Some(d) = filter.device_id {
        qb.push(" AND e.device_id = ").push_bind(d);
    }
    if let Some(c) = filter.channel_id {
        qb.push(" AND e.channel_id = ").push_bind(c);
    }
    if let Some(f) = filter.from.as_deref().filter(|s| !s.is_empty()) {
        qb.push(" AND e.occurred_at >= ").push_bind(f.to_string());
    }
    if let Some(t) = filter.to.as_deref().filter(|s| !s.is_empty()) {
        qb.push(" AND e.occurred_at <= ").push_bind(t.to_string());
    }
    if let Some(q) = filter.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let like = format!("%{}%", crate::security::audit::escape_like(q));
        qb.push(" AND (e.message LIKE ")
            .push_bind(like.clone())
            .push(" ESCAPE '\\' OR d.name LIKE ")
            .push_bind(like.clone())
            .push(" ESCAPE '\\' OR c.name LIKE ")
            .push_bind(like)
            .push(" ESCAPE '\\')");
    }
    if filter.unacknowledged_only {
        qb.push(" AND e.acknowledged_at IS NULL");
    }
    if !hidden.is_empty() {
        qb.push(" AND e.kind NOT IN ");
        push_kinds(qb, hidden);
    }
}

fn push_kinds(qb: &mut sqlx::QueryBuilder<sqlx::Sqlite>, kinds: &[&str]) {
    qb.push("(");
    let mut sep = qb.separated(", ");
    for k in kinds {
        sep.push_bind(k.to_string());
    }
    qb.push(")");
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Event {
    pub id: i64,
    pub occurred_at: String,
    pub kind: String,
    pub severity: String,
    pub source: String,
    pub device_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub message: String,
    pub details: String,
    pub acknowledged_by: Option<i64>,
    pub acknowledged_at: Option<String>,
    pub device_name: Option<String>,
    pub channel_name: Option<String>,
    /// Who acknowledged it (full name, or user name).
    pub acknowledged_by_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct NewEvent {
    pub kind: &'static str,
    pub severity: &'static str,
    pub source: &'static str,
    pub device_id: Option<i64>,
    pub channel_id: Option<i64>,
    pub message: String,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct EventFilter {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub device_id: Option<i64>,
    #[serde(default)]
    pub channel_id: Option<i64>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub unacknowledged_only: bool,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventCounts {
    pub unacknowledged: i64,
    pub unacknowledged_critical: i64,
    pub last_24h: i64,
}

macro_rules! event_select {
    () => {
        "SELECT e.id, e.occurred_at, e.kind, e.severity, e.source, e.device_id, e.channel_id, \
     e.message, e.details, e.acknowledged_by, e.acknowledged_at, \
     d.name AS device_name, c.name AS channel_name, \
     COALESCE(NULLIF(u.display_name, ''), u.username) AS acknowledged_by_name \
     FROM events e LEFT JOIN devices d ON d.id = e.device_id LEFT JOIN channels c ON c.id = e.channel_id \
     LEFT JOIN users u ON u.id = e.acknowledged_by"
    };
}

pub struct EventEngine {
    db: Db,
    tx: broadcast::Sender<Event>,
}

impl EventEngine {
    pub fn new(db: Db) -> Self {
        let (tx, _) = broadcast::channel(512);
        EventEngine { db, tx }
    }

    /// Live feed of newly recorded events.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    pub async fn get(&self, id: i64) -> AppResult<Event> {
        sqlx::query_as(concat!(event_select!(), " WHERE e.id = ?"))
            .bind(id)
            .fetch_optional(&self.db)
            .await?
            .ok_or_else(|| AppError::not_found("event"))
    }

    /// Stores an event and notifies subscribers.
    pub async fn record(&self, ev: NewEvent) -> AppResult<Event> {
        let severity = if SEVERITIES.contains(&ev.severity) { ev.severity } else { "info" };
        let source = if ev.source.is_empty() { "system" } else { ev.source };
        // One alert per outage: a condition that is already open for this
        // device / camera (for example after a restart) is not raised again.
        if is_lasting(ev.kind) {
            if let Some(open) = self.open_condition(ev.device_id, ev.channel_id, ev.kind).await? {
                return Ok(open);
            }
        }
        let at = now();
        let mut message = ev.message;
        let mut details = if ev.details.is_object() { ev.details } else { serde_json::json!({}) };
        if let Some((_, ends)) = ENDS.iter().find(|(k, _)| *k == ev.kind) {
            if let Some(started_at) = self.close_open(ev.device_id, ev.channel_id, ends, &at).await? {
                if let Some(secs) = seconds_between(&started_at, &at) {
                    message = format!("{message} (after {})", human_duration(secs));
                    details["duration_secs"] = secs.into();
                }
                details["started_at"] = started_at.into();
            }
        }
        let details = details.to_string();
        let id = sqlx::query(
            "INSERT INTO events (occurred_at, kind, severity, source, device_id, channel_id, message, details) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&at)
        .bind(ev.kind)
        .bind(severity)
        .bind(source)
        .bind(ev.device_id)
        .bind(ev.channel_id)
        .bind(&message)
        .bind(details)
        .execute(&self.db)
        .await?
        .last_insert_rowid();
        let event = self.get(id).await?;
        let _ = self.tx.send(event.clone());
        Ok(event)
    }

    /// Marks the open conditions of `kinds` on this device/channel as ended
    /// at `at`; returns when the latest of them started. Also used directly
    /// for a condition whose end has no event of its own (a recorder's video
    /// loss ending).
    pub async fn close_open(
        &self,
        device_id: Option<i64>,
        channel_id: Option<i64>,
        kinds: &[&str],
        at: &str,
    ) -> AppResult<Option<String>> {
        let scope = |qb: &mut sqlx::QueryBuilder<sqlx::Sqlite>| {
            qb.push(" device_id IS ").push_bind(device_id).push(" AND channel_id IS ").push_bind(channel_id);
            qb.push(" AND json_extract(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at') IS NULL AND kind IN ");
            push_kinds(qb, kinds);
        };
        let mut qb = sqlx::QueryBuilder::new("SELECT MAX(id), MAX(occurred_at) FROM events WHERE");
        scope(&mut qb);
        let (max_id, started): (Option<i64>, Option<String>) = qb.build_query_as().fetch_one(&self.db).await?;
        let (Some(max_id), Some(started)) = (max_id, started) else { return Ok(None) };
        let mut qb = sqlx::QueryBuilder::new(
            "UPDATE events SET details = json_set(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at', ",
        );
        qb.push_bind(at.to_string()).push(") WHERE id <= ").push_bind(max_id).push(" AND");
        scope(&mut qb);
        qb.build().execute(&self.db).await?;
        Ok(Some(started))
    }

    /// Gives events stored before periods were tracked their end: the next
    /// ending event of the same device and camera. Safe to run at every start.
    pub async fn close_past_periods(&self) -> AppResult<()> {
        // Recent events only: older ones are history and the scan stays short.
        let since =
            (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        for (end, starts) in ENDS {
            let mut qb = sqlx::QueryBuilder::new(
                "UPDATE events SET details = json_set(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at', \
                 (SELECT MIN(x.occurred_at) FROM events x WHERE x.kind = ",
            );
            qb.push_bind(end.to_string());
            qb.push(
                " AND x.id > events.id AND x.device_id IS events.device_id AND x.channel_id IS events.channel_id)) \
                     WHERE occurred_at >= ",
            );
            qb.push_bind(since.clone());
            qb.push(" AND json_extract(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at') IS NULL AND kind IN ");
            push_kinds(&mut qb, starts);
            qb.push(" AND EXISTS (SELECT 1 FROM events x WHERE x.kind = ").push_bind(end.to_string());
            qb.push(" AND x.id > events.id AND x.device_id IS events.device_id AND x.channel_id IS events.channel_id)");
            qb.build().execute(&self.db).await?;
        }
        Ok(())
    }

    /// The open (not yet ended) event of `kind` for this device / camera, if any.
    async fn open_condition(
        &self,
        device_id: Option<i64>,
        channel_id: Option<i64>,
        kind: &str,
    ) -> AppResult<Option<Event>> {
        let id: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(id) FROM events WHERE device_id IS ? AND channel_id IS ? AND kind = ? \
             AND json_extract(CASE WHEN json_valid(details) THEN details ELSE '{}' END, '$.ended_at') IS NULL",
        )
        .bind(device_id)
        .bind(channel_id)
        .bind(kind)
        .fetch_one(&self.db)
        .await?;
        match id {
            Some(id) => Ok(Some(self.get(id).await?)),
            None => Ok(None),
        }
    }

    /// Kinds the operator switched off in Settings > Alerts.
    pub async fn disabled_kinds(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for (key, kinds) in ALERT_GROUPS {
            if crate::settings::get(&self.db, key).await.is_ok_and(|v| v == "false") {
                out.extend_from_slice(kinds);
            }
        }
        out
    }

    /// Records an event; failures are logged because event sources (stream
    /// and health monitors) have nobody to report an error to.
    pub async fn record_logged(&self, ev: NewEvent) {
        let kind = ev.kind;
        // Alert types switched off in Settings > Alerts are not kept.
        if self.disabled_kinds().await.contains(&kind) {
            return;
        }
        if let Err(e) = self.record(ev).await {
            tracing::error!(error = %e, kind, "failed to record event");
        }
    }

    /// Lists events, newest first. `channel_scope` restricts results to
    /// events of the given channels (plus events not tied to a channel
    /// when `include_unscoped` is set); `None` means unrestricted.
    pub async fn list(&self, filter: &EventFilter, channel_scope: Option<&[i64]>) -> AppResult<Vec<Event>> {
        let mut qb = sqlx::QueryBuilder::new(concat!(event_select!(), " WHERE 1 = 1"));
        let hidden = self.disabled_kinds().await;
        push_filter(&mut qb, filter, &hidden);
        if let Some(scope) = channel_scope {
            qb.push(" AND e.channel_id IN (");
            if scope.is_empty() {
                qb.push("NULL");
            } else {
                let mut sep = qb.separated(", ");
                for id in scope {
                    sep.push_bind(*id);
                }
            }
            qb.push(")");
        }
        qb.push(" ORDER BY e.id DESC LIMIT ").push_bind(filter.limit.unwrap_or(200).clamp(1, 1000));
        qb.push(" OFFSET ").push_bind(filter.offset.unwrap_or(0).max(0));
        Ok(qb.build_query_as::<Event>().fetch_all(&self.db).await?)
    }

    pub async fn acknowledge(&self, id: i64, user_id: i64) -> AppResult<Event> {
        let n = sqlx::query(
            "UPDATE events SET acknowledged_by = ?, acknowledged_at = ? WHERE id = ? AND acknowledged_at IS NULL",
        )
        .bind(user_id)
        .bind(now())
        .bind(id)
        .execute(&self.db)
        .await?
        .rows_affected();
        let event = self.get(id).await?;
        if n == 0 && event.acknowledged_at.is_none() {
            return Err(AppError::internal("event could not be acknowledged"));
        }
        Ok(event)
    }

    /// Acknowledges every open event up to and including `up_to_id`, so
    /// events that arrive while the user is looking are not swept away.
    pub async fn acknowledge_all(&self, user_id: i64, up_to_id: i64) -> AppResult<u64> {
        Ok(sqlx::query(
            "UPDATE events SET acknowledged_by = ?, acknowledged_at = ? WHERE acknowledged_at IS NULL AND id <= ?",
        )
        .bind(user_id)
        .bind(now())
        .bind(up_to_id)
        .execute(&self.db)
        .await?
        .rows_affected())
    }

    /// Like `acknowledge_all`, but only the open events that `filter`
    /// matches (the filters on the Events page), up to `up_to_id`.
    pub async fn acknowledge_matching(&self, user_id: i64, up_to_id: i64, filter: &EventFilter) -> AppResult<u64> {
        let hidden = self.disabled_kinds().await;
        let mut qb = sqlx::QueryBuilder::new("UPDATE events SET acknowledged_by = ");
        qb.push_bind(user_id)
            .push(", acknowledged_at = ")
            .push_bind(now())
            .push(" WHERE acknowledged_at IS NULL AND id <= ")
            .push_bind(up_to_id)
            .push(" AND id IN (SELECT e.id FROM events e LEFT JOIN devices d ON d.id = e.device_id")
            .push(" LEFT JOIN channels c ON c.id = e.channel_id WHERE 1 = 1");
        push_filter(&mut qb, filter, &hidden);
        qb.push(")");
        Ok(qb.build().execute(&self.db).await?.rows_affected())
    }

    pub async fn counts(&self) -> AppResult<EventCounts> {
        self.counts_scoped(None).await
    }

    /// Counts with the same camera scope as `list` (AUTHZ-03): a scoped user
    /// counts only events of the cameras they may see.
    pub async fn counts_scoped(&self, channel_scope: Option<&[i64]>) -> AppResult<EventCounts> {
        let since =
            (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let hidden = self.disabled_kinds().await;
        let push_scope = |qb: &mut sqlx::QueryBuilder<sqlx::Sqlite>| {
            if !hidden.is_empty() {
                qb.push(" AND kind NOT IN ");
                push_kinds(qb, &hidden);
            }
            if let Some(scope) = channel_scope {
                qb.push(" AND channel_id IN (");
                if scope.is_empty() {
                    qb.push("NULL");
                } else {
                    let mut sep = qb.separated(", ");
                    for id in scope {
                        sep.push_bind(*id);
                    }
                }
                qb.push(")");
            }
        };
        let mut qb = sqlx::QueryBuilder::new("SELECT (SELECT COUNT(*) FROM events WHERE acknowledged_at IS NULL");
        push_scope(&mut qb);
        qb.push("), (SELECT COUNT(*) FROM events WHERE acknowledged_at IS NULL AND severity = 'critical'");
        push_scope(&mut qb);
        qb.push("), (SELECT COUNT(*) FROM events WHERE occurred_at >= ").push_bind(since);
        push_scope(&mut qb);
        qb.push(")");
        let (unack, critical, day): (i64, i64, i64) = qb.build_query_as().fetch_one(&self.db).await?;
        Ok(EventCounts { unacknowledged: unack, unacknowledged_critical: critical, last_24h: day })
    }

    /// Retention: deletes events older than `days`.
    pub async fn purge_older_than_days(&self, days: i64) -> AppResult<u64> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(days.max(1)))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        Ok(sqlx::query("DELETE FROM events WHERE occurred_at < ?")
            .bind(cutoff)
            .execute(&self.db)
            .await?
            .rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn engine() -> EventEngine {
        EventEngine::new(crate::db::open_in_memory().await.unwrap())
    }

    fn ev(kind: &'static str, severity: &'static str, msg: &str) -> NewEvent {
        NewEvent { kind, severity, source: "system", message: msg.into(), ..Default::default() }
    }

    #[tokio::test]
    async fn record_notifies_and_persists() {
        let e = engine().await;
        let mut rx = e.subscribe();
        let stored = e.record(ev(kind::VIDEO_LOSS, "warning", "Gate camera lost video")).await.unwrap();
        assert_eq!(rx.recv().await.unwrap().id, stored.id);
        let all = e.list(&EventFilter::default(), None).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].severity, "warning");
    }

    #[tokio::test]
    async fn filtering_and_search() {
        let e = engine().await;
        e.record(ev(kind::VIDEO_LOSS, "warning", "Gate camera lost video")).await.unwrap();
        e.record(ev(kind::DEVICE_OFFLINE, "critical", "NVR 01 offline")).await.unwrap();
        e.record(ev(kind::DEVICE_ONLINE, "info", "100% recovered_ok")).await.unwrap();
        let f = EventFilter { severity: Some("critical".into()), ..Default::default() };
        assert_eq!(e.list(&f, None).await.unwrap().len(), 1);
        let f = EventFilter { search: Some("gate".into()), ..Default::default() };
        assert_eq!(e.list(&f, None).await.unwrap().len(), 1);
        // LIKE wildcards in user input are literals.
        let f = EventFilter { search: Some("%".into()), ..Default::default() };
        assert_eq!(e.list(&f, None).await.unwrap().len(), 1);
        let f = EventFilter { search: Some("_".into()), ..Default::default() };
        assert_eq!(e.list(&f, None).await.unwrap().len(), 1);
        let f = EventFilter { search: Some("' OR 1=1 --".into()), ..Default::default() };
        assert!(e.list(&f, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn acknowledgement() {
        let e = engine().await;
        let a = e.record(ev(kind::DEVICE_EVENT, "warning", "a")).await.unwrap();
        let b = e.record(ev(kind::DEVICE_EVENT, "critical", "b")).await.unwrap();
        let c = e.counts().await.unwrap();
        assert_eq!((c.unacknowledged, c.unacknowledged_critical, c.last_24h), (2, 1, 2));
        // No users exist in this database, so acknowledge without a user id
        // reference would violate the foreign key; create one.
        crate::security::users::ensure_builtin_roles(&e.db).await.unwrap();
        let uid = crate::security::users::create_first_admin(&e.db, "admin", "", "first-password-1").await.unwrap();
        let acked = e.acknowledge(a.id, uid).await.unwrap();
        assert!(acked.acknowledged_at.is_some());
        let later = e.record(ev(kind::DEVICE_EVENT, "warning", "c")).await.unwrap();
        assert_eq!(e.acknowledge_all(uid, b.id).await.unwrap(), 1);
        let open = e.list(&EventFilter { unacknowledged_only: true, ..Default::default() }, None).await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, later.id, "newer events are not swept away");
    }

    #[tokio::test]
    async fn acknowledge_matching_follows_the_filters() {
        let e = engine().await;
        crate::security::users::ensure_builtin_roles(&e.db).await.unwrap();
        let uid = crate::security::users::create_first_admin(&e.db, "admin", "", "first-password-1").await.unwrap();
        let crit = e.record(ev(kind::DEVICE_EVENT, "critical", "gate alarm")).await.unwrap();
        let warn = e.record(ev(kind::DEVICE_EVENT, "warning", "gate tamper")).await.unwrap();
        let other = e.record(ev(kind::STORAGE_WARNING, "critical", "disk low")).await.unwrap();
        let newest = e.record(ev(kind::DEVICE_EVENT, "critical", "gate alarm again")).await.unwrap();
        // Only critical device events that mention the gate, up to `newest - 1`.
        let f = EventFilter {
            kind: Some(kind::DEVICE_EVENT.into()),
            severity: Some("critical".into()),
            search: Some("gate".into()),
            ..Default::default()
        };
        assert_eq!(e.acknowledge_matching(uid, newest.id - 1, &f).await.unwrap(), 1);
        assert!(e.get(crit.id).await.unwrap().acknowledged_at.is_some());
        assert!(e.get(warn.id).await.unwrap().acknowledged_at.is_none(), "other severity is left open");
        assert!(e.get(other.id).await.unwrap().acknowledged_at.is_none(), "other kind is left open");
        assert!(e.get(newest.id).await.unwrap().acknowledged_at.is_none(), "newer than up_to_id is left open");
        // A date range that ends before every event matches nothing.
        let past = EventFilter { to: Some("2000-01-01T00:00:00.000Z".into()), ..Default::default() };
        assert_eq!(e.acknowledge_matching(uid, newest.id, &past).await.unwrap(), 0);
        // No filter: every open event up to the id.
        assert_eq!(e.acknowledge_matching(uid, newest.id, &EventFilter::default()).await.unwrap(), 3);
        assert_eq!(e.counts().await.unwrap().unacknowledged, 0);
        let acked = e.get(crit.id).await.unwrap();
        assert_eq!(acked.acknowledged_by, Some(uid));
        assert_eq!(acked.acknowledged_by_name.as_deref(), Some("admin"), "who acknowledged is shown");
    }

    #[tokio::test]
    async fn offline_period_is_recorded_on_both_events() {
        let e = engine().await;
        let off = e.record(ev(kind::DEVICE_OFFLINE, "critical", "NVR 1 is offline")).await.unwrap();
        let on = e.record(ev(kind::DEVICE_ONLINE, "info", "NVR 1 is back online")).await.unwrap();
        assert!(on.message.starts_with("NVR 1 is back online (after "), "{}", on.message);
        let on_details: serde_json::Value = serde_json::from_str(&on.details).unwrap();
        assert_eq!(on_details["started_at"], off.occurred_at.as_str());
        let off = e.get(off.id).await.unwrap();
        let off_details: serde_json::Value = serde_json::from_str(&off.details).unwrap();
        assert_eq!(off_details["ended_at"], on.occurred_at.as_str());
        // Events from before periods were tracked get their end at start-up.
        // (Only the last 30 days are looked at; older ones stay as they are.)
        let ts = |hours: i64| {
            (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        let (down, up, ancient) = (ts(3), ts(2), ts(24 * 40));
        sqlx::query("INSERT INTO events (occurred_at, kind, severity, source, message, details) VALUES (?, 'device_offline', 'critical', 'system', 'old', '{}'), (?, 'device_online', 'info', 'system', 'old back', 'not json'), (?, 'recording_missing', 'critical', 'system', 'ancient', 'not json')")
            .bind(&down).bind(&up).bind(&ancient)
            .execute(&e.db).await.unwrap();
        e.close_past_periods().await.unwrap();
        let old: String =
            sqlx::query_scalar("SELECT json_extract(details, '$.ended_at') FROM events WHERE message = 'old'")
                .fetch_one(&e.db)
                .await
                .unwrap();
        assert_eq!(old, up);
        let ancient_details: String =
            sqlx::query_scalar("SELECT details FROM events WHERE message = 'ancient'").fetch_one(&e.db).await.unwrap();
        assert_eq!(ancient_details, "not json", "older than 30 days: untouched");
        // A second recovery does not re-close the old period.
        let again = e.record(ev(kind::DEVICE_ONLINE, "info", "NVR 1 is back online")).await.unwrap();
        assert_eq!(again.message, "NVR 1 is back online");
    }

    #[tokio::test]
    async fn switched_off_alerts_are_not_stored_listed_or_counted() {
        let e = engine().await;
        e.record(ev(kind::MOTION, "info", "old motion")).await.unwrap();
        // Motion is off by default.
        e.record_logged(ev(kind::MOTION, "info", "new motion")).await;
        e.record_logged(ev(kind::DEVICE_OFFLINE, "critical", "NVR offline")).await;
        let all = e.list(&EventFilter::default(), None).await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].kind, kind::DEVICE_OFFLINE);
        assert_eq!(e.counts().await.unwrap().unacknowledged, 1);
        // Switching motion on shows the stored one again.
        crate::settings::set(&e.db, crate::settings::ALERT_MOTION, "true").await.unwrap();
        assert_eq!(e.list(&EventFilter::default(), None).await.unwrap().len(), 2);
        crate::settings::set(&e.db, crate::settings::ALERT_OFFLINE, "false").await.unwrap();
        assert_eq!(e.counts().await.unwrap().unacknowledged, 1);
    }

    #[tokio::test]
    async fn one_alert_per_outage() {
        let e = engine().await;
        let first = e.record(ev(kind::DEVICE_OFFLINE, "critical", "NVR 1 is offline")).await.unwrap();
        // Raised again (a restart, a second check): the open alert stands.
        let again = e.record(ev(kind::DEVICE_OFFLINE, "critical", "NVR 1 is offline")).await.unwrap();
        assert_eq!(again.id, first.id);
        assert_eq!(e.list(&EventFilter::default(), None).await.unwrap().len(), 1);
        // After it ends, a new outage is a new alert.
        e.record(ev(kind::DEVICE_ONLINE, "info", "NVR 1 is back online")).await.unwrap();
        let next = e.record(ev(kind::DEVICE_OFFLINE, "critical", "NVR 1 is offline")).await.unwrap();
        assert_ne!(next.id, first.id);
        // One-off events are never folded.
        let a = e.record(ev(kind::MOTION, "info", "motion")).await.unwrap();
        let b = e.record(ev(kind::MOTION, "info", "motion")).await.unwrap();
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(human_duration(42), "42 s");
        assert_eq!(human_duration(43 * 60), "43 min");
        assert_eq!(human_duration(2 * 3600 + 5 * 60), "2 h 5 min");
        assert_eq!(human_duration(3 * 86_400 + 4 * 3600), "3 d 4 h");
    }

    #[tokio::test]
    async fn channel_scope_restricts_results() {
        let e = engine().await;
        let t = now();
        sqlx::query("INSERT INTO devices (id, name, kind, driver, host, created_at, updated_at) VALUES (1, 'd', 'nvr', 'rtsp', '192.0.2.1', ?1, ?1)")
            .bind(&t).execute(&e.db).await.unwrap();
        sqlx::query("INSERT INTO channels (id, device_id, channel_number, name, created_at, updated_at) VALUES (10, 1, 1, 'a', ?1, ?1), (11, 1, 2, 'b', ?1, ?1)")
            .bind(&t).execute(&e.db).await.unwrap();
        for ch in [10, 11] {
            let mut n = ev(kind::VIDEO_LOSS, "warning", "x");
            n.channel_id = Some(ch);
            e.record(n).await.unwrap();
        }
        e.record(ev(kind::STORAGE_WARNING, "warning", "disk")).await.unwrap();
        assert_eq!(e.list(&EventFilter::default(), None).await.unwrap().len(), 3);
        assert_eq!(e.list(&EventFilter::default(), Some(&[10])).await.unwrap().len(), 1);
        assert!(e.list(&EventFilter::default(), Some(&[])).await.unwrap().is_empty());
    }
}
