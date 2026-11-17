//! Append-only, hash-chained audit trail.
//!
//! Each record stores `hash = SHA-256(prev_hash | fields)`. Database triggers
//! reject UPDATE and DELETE; the only deletion path is `purge_older_than`,
//! which is itself audited. `verify_chain` detects any alteration or gap.

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::Row;
use tokio::sync::Mutex;

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    Failure,
    Denied,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Outcome::Success => "success",
            Outcome::Failure => "failure",
            Outcome::Denied => "denied",
        }
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct AuditRecord {
    pub id: i64,
    pub occurred_at: String,
    pub user_id: Option<i64>,
    pub username: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub details: String,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChainStatus {
    pub records: i64,
    pub intact: bool,
    /// Id of the first record whose hash does not match, if any.
    pub first_bad_id: Option<i64>,
}

/// Who performed an audited action.
#[derive(Debug, Clone, Default)]
pub struct Actor {
    pub user_id: Option<i64>,
    pub username: String,
}

impl Actor {
    pub fn system() -> Self {
        Actor { user_id: None, username: "system".into() }
    }
}

pub struct Audit {
    db: Db,
    // Serialises writers so that two records can never share a prev_hash.
    write_lock: Mutex<()>,
}

#[allow(clippy::too_many_arguments)]
fn compute_hash(
    prev_hash: &str,
    occurred_at: &str,
    user_id: Option<i64>,
    username: &str,
    action: &str,
    target: &str,
    outcome: &str,
    details: &str,
) -> String {
    let mut h = Sha256::new();
    // Length-prefix every field so that field boundaries are unambiguous.
    let uid = user_id.map(|v| v.to_string()).unwrap_or_default();
    for field in [prev_hash, occurred_at, &uid, username, action, target, outcome, details] {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
    hex::encode(h.finalize())
}

impl Audit {
    pub fn new(db: Db) -> Self {
        Audit { db, write_lock: Mutex::new(()) }
    }

    /// Records an action. `details` must already be free of secrets.
    pub async fn record(
        &self,
        actor: &Actor,
        action: &str,
        target: &str,
        outcome: Outcome,
        details: serde_json::Value,
    ) -> AppResult<()> {
        let _guard = self.write_lock.lock().await;
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let prev: Option<String> =
            sqlx::query_scalar("SELECT hash FROM audit_log ORDER BY id DESC LIMIT 1").fetch_optional(&mut *tx).await?;
        let prev = match prev {
            Some(p) => p,
            None => {
                // After a retention purge the chain continues from the
                // anchor stored by the purge.
                sqlx::query_scalar("SELECT value FROM settings WHERE key = 'audit.chain_anchor'")
                    .fetch_optional(&mut *tx)
                    .await?
                    .unwrap_or_else(|| GENESIS.to_string())
            }
        };
        let occurred_at = now();
        let details = details.to_string();
        let hash = compute_hash(
            &prev,
            &occurred_at,
            actor.user_id,
            &actor.username,
            action,
            target,
            outcome.as_str(),
            &details,
        );
        sqlx::query(
            "INSERT INTO audit_log \
             (occurred_at, user_id, username, action, target, outcome, details, prev_hash, hash) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&occurred_at)
        .bind(actor.user_id)
        .bind(&actor.username)
        .bind(action)
        .bind(target)
        .bind(outcome.as_str())
        .bind(&details)
        .bind(&prev)
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records an action and logs, rather than propagates, a failure to do
    /// so. Used where the audited operation has already happened.
    pub async fn record_best_effort(
        &self,
        actor: &Actor,
        action: &str,
        target: &str,
        outcome: Outcome,
        details: serde_json::Value,
    ) {
        if let Err(e) = self.record(actor, action, target, outcome, details).await {
            tracing::error!(error = %e, action, "failed to write audit record");
        }
    }

    pub async fn list(
        &self,
        action_prefix: Option<&str>,
        username: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> AppResult<Vec<AuditRecord>> {
        let mut qb = sqlx::QueryBuilder::new("SELECT * FROM audit_log WHERE 1 = 1");
        if let Some(p) = action_prefix.filter(|s| !s.is_empty()) {
            qb.push(" AND action LIKE ").push_bind(format!("{}%", escape_like(p))).push(" ESCAPE '\\'");
        }
        if let Some(u) = username.filter(|s| !s.is_empty()) {
            qb.push(" AND username = ").push_bind(u.to_string());
        }
        if let Some(f) = from.filter(|s| !s.is_empty()) {
            qb.push(" AND occurred_at >= ").push_bind(f.to_string());
        }
        if let Some(t) = to.filter(|s| !s.is_empty()) {
            qb.push(" AND occurred_at <= ").push_bind(t.to_string());
        }
        qb.push(" ORDER BY id DESC LIMIT ").push_bind(limit.clamp(1, 1000));
        qb.push(" OFFSET ").push_bind(offset.max(0));
        Ok(qb.build_query_as::<AuditRecord>().fetch_all(&self.db).await?)
    }

    /// Recomputes every hash and checks the links between records.
    pub async fn verify_chain(&self) -> AppResult<ChainStatus> {
        let anchor: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'audit.chain_anchor'")
            .fetch_optional(&self.db)
            .await?;
        let mut expected_prev = anchor.unwrap_or_else(|| GENESIS.to_string());
        let mut records = 0i64;
        let mut last_id = 0i64;
        loop {
            let rows = sqlx::query("SELECT * FROM audit_log WHERE id > ? ORDER BY id LIMIT 2000")
                .bind(last_id)
                .fetch_all(&self.db)
                .await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                let id: i64 = row.get("id");
                let prev_hash: String = row.get("prev_hash");
                let hash: String = row.get("hash");
                let computed = compute_hash(
                    &prev_hash,
                    row.get::<String, _>("occurred_at").as_str(),
                    row.get("user_id"),
                    row.get::<String, _>("username").as_str(),
                    row.get::<String, _>("action").as_str(),
                    row.get::<String, _>("target").as_str(),
                    row.get::<String, _>("outcome").as_str(),
                    row.get::<String, _>("details").as_str(),
                );
                if prev_hash != expected_prev || computed != hash {
                    return Ok(ChainStatus { records, intact: false, first_bad_id: Some(id) });
                }
                expected_prev = hash;
                records += 1;
                last_id = id;
            }
        }
        Ok(ChainStatus { records, intact: true, first_bad_id: None })
    }

    /// Retention: removes records older than `cutoff` (RFC 3339). The hash of
    /// the last removed record becomes the chain anchor, and the purge is
    /// recorded as a new audit entry.
    pub async fn purge_older_than(&self, actor: &Actor, cutoff: &str) -> AppResult<u64> {
        let removed;
        {
            let _guard = self.write_lock.lock().await;
            let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
            let anchor: Option<String> =
                sqlx::query_scalar("SELECT hash FROM audit_log WHERE occurred_at < ? ORDER BY id DESC LIMIT 1")
                    .bind(cutoff)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some(anchor) = anchor else {
                return Ok(0);
            };
            // Records are ordered by id; only a contiguous prefix is removed.
            let max_id: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MIN(id), 9223372036854775807) FROM audit_log WHERE occurred_at >= ?",
            )
            .bind(cutoff)
            .fetch_one(&mut *tx)
            .await?;
            let anchor = if max_id == i64::MAX {
                anchor
            } else {
                sqlx::query_scalar("SELECT hash FROM audit_log WHERE id < ? ORDER BY id DESC LIMIT 1")
                    .bind(max_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .ok_or_else(|| AppError::internal("audit purge anchor missing"))?
            };
            sqlx::query("UPDATE audit_purge_marker SET allowed = 1 WHERE id = 1").execute(&mut *tx).await?;
            removed =
                sqlx::query("DELETE FROM audit_log WHERE id < ?").bind(max_id).execute(&mut *tx).await?.rows_affected();
            sqlx::query("UPDATE audit_purge_marker SET allowed = 0 WHERE id = 1").execute(&mut *tx).await?;
            sqlx::query(
                "INSERT INTO settings (key, value, updated_at) VALUES ('audit.chain_anchor', ?, ?) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            )
            .bind(&anchor)
            .bind(now())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        self.record(
            actor,
            "audit.purge",
            "audit_log",
            Outcome::Success,
            serde_json::json!({ "cutoff": cutoff, "removed": removed }),
        )
        .await?;
        Ok(removed)
    }
}

pub fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn audit() -> Audit {
        Audit::new(crate::db::open_in_memory().await.unwrap())
    }

    #[tokio::test]
    async fn chain_is_intact_after_writes() {
        let a = audit().await;
        for i in 0..5 {
            a.record(&Actor::system(), "test.action", &format!("t{i}"), Outcome::Success, json!({})).await.unwrap();
        }
        let s = a.verify_chain().await.unwrap();
        assert!(s.intact);
        assert_eq!(s.records, 5);
    }

    #[tokio::test]
    async fn update_and_delete_are_rejected() {
        let a = audit().await;
        a.record(&Actor::system(), "x", "y", Outcome::Success, json!({})).await.unwrap();
        assert!(sqlx::query("UPDATE audit_log SET action = 'z'").execute(&a.db).await.is_err());
        assert!(sqlx::query("DELETE FROM audit_log").execute(&a.db).await.is_err());
        assert!(a.verify_chain().await.unwrap().intact);
    }

    #[tokio::test]
    async fn tampering_is_detected() {
        let a = audit().await;
        for _ in 0..3 {
            a.record(&Actor::system(), "x", "y", Outcome::Success, json!({})).await.unwrap();
        }
        // Simulate an attacker with direct database access who removes the
        // trigger and rewrites a record.
        sqlx::query("DROP TRIGGER audit_log_no_update").execute(&a.db).await.unwrap();
        sqlx::query("UPDATE audit_log SET username = 'nobody' WHERE id = 2").execute(&a.db).await.unwrap();
        let s = a.verify_chain().await.unwrap();
        assert!(!s.intact);
        assert_eq!(s.first_bad_id, Some(2));
    }

    #[tokio::test]
    async fn purge_keeps_chain_verifiable() {
        let a = audit().await;
        for _ in 0..4 {
            a.record(&Actor::system(), "old", "y", Outcome::Success, json!({})).await.unwrap();
        }
        let cutoff = "9999-01-01T00:00:00.000Z";
        let removed = a.purge_older_than(&Actor::system(), cutoff).await.unwrap();
        assert_eq!(removed, 4);
        let s = a.verify_chain().await.unwrap();
        assert!(s.intact);
        assert_eq!(s.records, 1, "only the purge record remains");
        // Deletion is blocked again after the purge.
        assert!(sqlx::query("DELETE FROM audit_log").execute(&a.db).await.is_err());
    }
}
