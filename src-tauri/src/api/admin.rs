//! Administration: users, roles, settings, audit log, backup and the list
//! of networks authorised for discovery.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;
use serde_json::json;

use super::{audit_ok, permit, session};
use crate::app::Core;
use crate::db;
use crate::devices::onvif::discovery::Cidr;
use crate::error::{AppError, AppResult};
use crate::security::audit::{AuditRecord, ChainStatus};
use crate::security::permissions::{self, PermissionInfo};
use crate::security::session::Session;
use crate::security::users::{self, Role, RoleInput, User, UserInput};
use crate::settings;

// ---- grant limits ----------------------------------------------------------
//
// users.manage can be given to a custom role (for example a help desk).
// Such a user must not be able to grant more than they hold themselves:
// otherwise they could make themselves Administrator (audit lead
// users-manage-grants-administrator). Only an Administrator may assign,
// edit or remove the Administrator role or accounts holding more authority
// than the caller. Administrators are unaffected.

/// Refuses unless every permission and camera of `role_id` is also held by
/// the caller.
async fn ensure_can_grant_role(core: &Core, s: &Session, role_id: i64) -> AppResult<()> {
    if s.is_admin {
        return Ok(());
    }
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM roles WHERE id = ?").bind(role_id).fetch_optional(&core.db).await?;
    let name = name.ok_or_else(|| AppError::NotFound("role".into()))?;
    if name == permissions::ROLE_ADMIN {
        return Err(AppError::Forbidden("only an administrator can assign or change the Administrator role".into()));
    }
    for p in users::role_permissions(&core.db, role_id).await? {
        if !s.has(&p) {
            return Err(AppError::Forbidden(format!("cannot grant permission '{p}' that you do not hold")));
        }
    }
    if !s.all_channels() {
        let mine = users::accessible_channel_ids(&core.db, s.role_id).await?;
        let theirs = users::accessible_channel_ids(&core.db, role_id).await?;
        if !theirs.is_subset(&mine) {
            return Err(AppError::Forbidden("cannot grant cameras outside your own access".into()));
        }
    }
    Ok(())
}

/// Refuses role contents (permissions and camera scope) the caller does not hold.
async fn ensure_can_grant_input(core: &Core, s: &Session, input: &RoleInput) -> AppResult<()> {
    if s.is_admin {
        return Ok(());
    }
    if let Some(p) = input.permissions.iter().find(|p| !s.has(p)) {
        return Err(AppError::Forbidden(format!("cannot grant permission '{p}' that you do not hold")));
    }
    if !s.all_channels() {
        if !input.group_ids.is_empty() {
            return Err(AppError::Forbidden("cannot grant camera groups without access to all cameras".into()));
        }
        let mine = users::accessible_channel_ids(&core.db, s.role_id).await?;
        if input.channel_ids.iter().any(|c| !mine.contains(c)) {
            return Err(AppError::Forbidden("cannot grant cameras outside your own access".into()));
        }
    }
    Ok(())
}

// ---- users -----------------------------------------------------------------

pub async fn list_users(core: &Core, token: &str) -> AppResult<Vec<User>> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    users::list_users(&core.db).await
}

pub async fn create_user(core: &Core, token: &str, input: UserInput) -> AppResult<User> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    ensure_can_grant_role(core, &s, input.role_id).await?;
    let user = users::create_user(&core.db, &input).await?;
    audit_ok(
        core,
        &s,
        "user.create",
        format!("user:{}", user.id),
        json!({ "username": user.username, "role": user.role_name }),
    )
    .await;
    Ok(user)
}

pub async fn update_user(core: &Core, token: &str, id: i64, input: UserInput) -> AppResult<User> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    let before = users::get_user(&core.db, id).await?;
    // The account as it is now and the role it is given must both be
    // within the caller's own authority.
    ensure_can_grant_role(core, &s, before.role_id).await?;
    ensure_can_grant_role(core, &s, input.role_id).await?;
    let user = users::update_user(&core.db, id, &input).await?;
    let password_reset = input.password.as_deref().map(|p| !p.is_empty()).unwrap_or(false);
    // Role, activation or password changes invalidate existing sessions of
    // that user so stale privileges cannot be used.
    // (An administrator changing only their own password stays signed in.)
    let access_changed = before.role_id != user.role_id || !user.is_active;
    let password_reset_by_other = password_reset && id != s.user_id;
    if access_changed || password_reset_by_other {
        core.sessions.remove_user(id);
    }
    audit_ok(
        core,
        &s,
        "user.update",
        format!("user:{id}"),
        json!({
            "username": user.username,
            "role_before": before.role_name,
            "role_after": user.role_name,
            "active": user.is_active,
            "password_reset": password_reset,
        }),
    )
    .await;
    if before.role_id != user.role_id {
        audit_ok(
            core,
            &s,
            "permission.user_role_changed",
            format!("user:{id}"),
            json!({ "from": before.role_name, "to": user.role_name }),
        )
        .await;
    }
    Ok(user)
}

pub async fn delete_user(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    ensure_can_grant_role(core, &s, users::get_user(&core.db, id).await?.role_id).await?;
    let user = users::delete_user(&core.db, id, s.user_id).await?;
    core.sessions.remove_user(id);
    audit_ok(core, &s, "user.delete", format!("user:{id}"), json!({ "username": user.username })).await;
    Ok(())
}

// ---- roles -----------------------------------------------------------------

pub async fn list_roles(core: &Core, token: &str) -> AppResult<Vec<Role>> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    users::list_roles(&core.db).await
}

pub fn list_permissions(core: &Core, token: &str) -> AppResult<&'static [PermissionInfo]> {
    session(core, token)?;
    Ok(permissions::ALL)
}

pub async fn create_role(core: &Core, token: &str, input: RoleInput) -> AppResult<i64> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    ensure_can_grant_input(core, &s, &input).await?;
    let id = users::create_role(&core.db, &input).await?;
    audit_ok(
        core,
        &s,
        "permission.role_create",
        format!("role:{id}"),
        json!({ "name": input.name.trim(), "permissions": input.permissions }),
    )
    .await;
    Ok(id)
}

pub async fn update_role(core: &Core, token: &str, id: i64, input: RoleInput) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    ensure_can_grant_role(core, &s, id).await?;
    ensure_can_grant_input(core, &s, &input).await?;
    users::update_role(&core.db, id, &input).await?;
    core.sessions.remove_role(id);
    audit_ok(
        core,
        &s,
        "permission.role_update",
        format!("role:{id}"),
        json!({
            "name": input.name.trim(),
            "permissions": input.permissions,
            "channels": input.channel_ids.len(),
            "groups": input.group_ids.len(),
        }),
    )
    .await;
    Ok(())
}

pub async fn delete_role(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::USERS_MANAGE).await?;
    ensure_can_grant_role(core, &s, id).await?;
    let name = users::delete_role(&core.db, id).await?;
    audit_ok(core, &s, "permission.role_delete", format!("role:{id}"), json!({ "name": name })).await;
    Ok(())
}

// ---- settings --------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct SettingsView {
    pub definitions: &'static [settings::Definition],
    pub values: BTreeMap<String, String>,
}

/// Settings are readable by every signed-in user (the UI needs theme and
/// stream preferences); only administrators with the permission can write.
pub async fn get_settings(core: &Core, token: &str) -> AppResult<SettingsView> {
    session(core, token)?;
    Ok(SettingsView { definitions: settings::DEFINITIONS, values: settings::all(&core.db).await? })
}

pub async fn set_setting(core: &Core, token: &str, key: &str, value: &str) -> AppResult<String> {
    let s = session(core, token)?;
    permit(core, &s, permissions::SETTINGS_MANAGE).await?;
    let before = settings::get(&core.db, key).await?;
    if matches!(key, settings::SNAPSHOT_DIR | settings::CLIP_DIR) {
        super::files::check_folder(&settings::validate(settings::definition(key).expect("declared"), value)?).await?;
    }
    let stored = settings::set(&core.db, key, value).await?;
    match key {
        settings::MAX_VIEWERS => core.streams.set_max_viewers(stored.parse().unwrap_or(64)),
        settings::ALLOW_AUTO_LOGIN if stored == "false" => super::auth::clear_auto_login(core).await?,
        settings::SEGMENT_SECONDS => core.recorder.set_segment_secs(stored.parse().unwrap_or(120)),
        settings::START_WITH_WINDOWS => crate::platform::set_start_with_windows(stored == "true")?,
        settings::IDLE_LOCK_MINUTES => {
            core.sessions.set_idle_lock(Duration::from_secs(stored.parse::<u64>().unwrap_or(15) * 60))
        }
        _ => {}
    }
    audit_ok(core, &s, "config.setting", key, json!({ "from": before, "to": stored })).await;
    Ok(stored)
}

// ---- audit -----------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    pub action_prefix: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

pub async fn list_audit(core: &Core, token: &str, q: AuditQuery) -> AppResult<Vec<AuditRecord>> {
    let s = session(core, token)?;
    permit(core, &s, permissions::AUDIT_VIEW).await?;
    core.audit
        .list(
            q.action_prefix.as_deref(),
            q.username.as_deref(),
            q.from.as_deref(),
            q.to.as_deref(),
            q.limit.unwrap_or(200),
            q.offset.unwrap_or(0),
        )
        .await
}

pub async fn verify_audit(core: &Core, token: &str) -> AppResult<ChainStatus> {
    let s = session(core, token)?;
    permit(core, &s, permissions::AUDIT_VIEW).await?;
    let status = core.audit.verify_chain().await?;
    audit_ok(core, &s, "audit.verify", "audit_log", json!({ "intact": status.intact, "records": status.records }))
        .await;
    Ok(status)
}

// ---- backup ----------------------------------------------------------------

use crate::backup::valid_backup_name;
pub use crate::backup::BackupFile;

pub async fn list_backups(core: &Core, token: &str) -> AppResult<Vec<BackupFile>> {
    let s = session(core, token)?;
    permit(core, &s, permissions::BACKUP_MANAGE).await?;
    crate::backup::list_backup_files(&core.paths.backup_dir)
}

/// Name of a manual backup taken at local time `at`.
fn backup_file_name(at: chrono::NaiveDateTime) -> String {
    format!("sentravue-{}.db", at.format("%Y%m%d-%H%M%S"))
}

/// Creates a backup in the application's backup folder. The file name is
/// generated; callers cannot choose a path.
pub async fn create_backup(core: &Core, token: &str) -> AppResult<BackupFile> {
    let s = session(core, token)?;
    permit(core, &s, permissions::BACKUP_MANAGE).await?;
    // Local time, like automatic and pre-migration backups (D-10).
    let name = backup_file_name(chrono::Local::now().naive_local());
    let dest = core.paths.backup_dir.join(&name);
    db::backup(&core.db, &dest).await?;
    let meta = std::fs::metadata(&dest)?;
    audit_ok(core, &s, "backup.create", &name, json!({ "size_bytes": meta.len() })).await;
    Ok(BackupFile {
        name,
        size_bytes: meta.len(),
        modified_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
}

/// Stages a backup for restoration. It replaces the database the next time
/// the application starts; the current database is kept beside it.
pub async fn stage_restore(core: &Core, token: &str, name: &str, password: &str) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::BACKUP_MANAGE).await?;
    // Restoring replaces users, roles, passwords and the audit trail with
    // the snapshot's, so it is Administrator authority whatever role holds
    // backup.manage (audit lead sentravue/restore-reinstates-revoked-authority).
    if !s.is_admin {
        return Err(AppError::Forbidden("only an administrator can restore a backup".into()));
    }
    // The operator re-enters their password; wrong guesses count towards
    // the account lockout like sign-in, unlock and password change
    // (audit lead sentravue/stage-restore-password-reentry-without-lockout).
    if let Err(e) = users::confirm_password(&core.db, s.user_id, password).await {
        core.audit
            .record_best_effort(
                &s.actor(),
                "backup.restore_staged",
                name,
                crate::security::audit::Outcome::Failure,
                json!({ "reason": "password" }),
            )
            .await;
        if matches!(e, AppError::Locked(_)) {
            core.sessions.remove_user(s.user_id);
        }
        return Err(e);
    }
    if !valid_backup_name(name) {
        return Err(AppError::invalid("invalid backup name"));
    }
    let source = core.paths.backup_dir.join(name);
    db::verify_backup(&source).await?;
    let staged = db::pending_restore_path(&core.paths.db_file);
    // Who asked, so the restored database can record it after the swap.
    let request = db::RestoreRequest {
        backup: name.to_string(),
        user_id: Some(s.user_id),
        username: s.actor().username,
        staged_at: db::now(),
    };
    let request_json = serde_json::to_vec(&request).map_err(|e| AppError::internal(e.to_string()))?;
    std::fs::write(db::restore_request_path(&core.paths.db_file), request_json)?;
    std::fs::copy(&source, &staged)?;
    audit_ok(core, &s, "backup.restore_staged", name, json!({})).await;
    Ok(())
}

pub async fn cancel_restore(core: &Core, token: &str) -> AppResult<bool> {
    let s = session(core, token)?;
    permit(core, &s, permissions::BACKUP_MANAGE).await?;
    let staged = db::pending_restore_path(&core.paths.db_file);
    if staged.is_file() {
        std::fs::remove_file(staged)?;
        let _ = std::fs::remove_file(db::restore_request_path(&core.paths.db_file));
        audit_ok(core, &s, "backup.restore_cancelled", "", json!({})).await;
        return Ok(true);
    }
    Ok(false)
}

pub async fn delete_backup(core: &Core, token: &str, name: &str) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::BACKUP_MANAGE).await?;
    if !valid_backup_name(name) {
        return Err(AppError::invalid("invalid backup name"));
    }
    let path = core.paths.backup_dir.join(name);
    if !path.is_file() {
        return Err(AppError::not_found("backup"));
    }
    std::fs::remove_file(path)?;
    audit_ok(core, &s, "backup.delete", name, json!({})).await;
    Ok(())
}

// ---- authorised networks ---------------------------------------------------

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct AuthorizedNetwork {
    pub id: i64,
    pub cidr: String,
    pub label: String,
    pub created_at: String,
}

pub async fn list_networks(core: &Core, token: &str) -> AppResult<Vec<AuthorizedNetwork>> {
    let s = session(core, token)?;
    if !s.has(permissions::SETTINGS_MANAGE) {
        permit(core, &s, permissions::DISCOVERY_RUN).await?;
    }
    Ok(sqlx::query_as("SELECT id, cidr, label, created_at FROM authorized_networks ORDER BY cidr")
        .fetch_all(&core.db)
        .await?)
}

/// Authorises a network for discovery scans. Only private address space
/// can be authorised, in blocks no larger than a /16.
pub async fn add_network(core: &Core, token: &str, cidr: &str, label: &str) -> AppResult<AuthorizedNetwork> {
    let s = session(core, token)?;
    permit(core, &s, permissions::SETTINGS_MANAGE).await?;
    let parsed = Cidr::parse(cidr)?;
    if !parsed.is_site_network() {
        return Err(AppError::invalid(
            "only this site's networks can be authorised: private ranges, or ranges in the same /16 as this computer",
        ));
    }
    if parsed.prefix < 16 {
        return Err(AppError::invalid("authorised networks must be /16 or smaller"));
    }
    let label = label.trim();
    if label.chars().count() > 128 {
        return Err(AppError::invalid("label is too long"));
    }
    let canonical = parsed.to_string();
    let res = sqlx::query("INSERT INTO authorized_networks (cidr, label, created_by, created_at) VALUES (?, ?, ?, ?)")
        .bind(&canonical)
        .bind(label)
        .bind(s.user_id)
        .bind(db::now())
        .execute(&core.db)
        .await;
    let id = match res {
        Ok(r) => r.last_insert_rowid(),
        Err(e) if crate::error::is_unique_violation(&e) => {
            return Err(AppError::Conflict(format!("network {canonical}")))
        }
        Err(e) => return Err(e.into()),
    };
    audit_ok(core, &s, "config.network_authorised", &canonical, json!({ "label": label })).await;
    Ok(sqlx::query_as("SELECT id, cidr, label, created_at FROM authorized_networks WHERE id = ?")
        .bind(id)
        .fetch_one(&core.db)
        .await?)
}

pub async fn remove_network(core: &Core, token: &str, id: i64) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::SETTINGS_MANAGE).await?;
    let cidr: Option<String> = sqlx::query_scalar("SELECT cidr FROM authorized_networks WHERE id = ?")
        .bind(id)
        .fetch_optional(&core.db)
        .await?;
    let cidr = cidr.ok_or_else(|| AppError::not_found("network"))?;
    sqlx::query("DELETE FROM authorized_networks WHERE id = ?").bind(id).execute(&core.db).await?;
    audit_ok(core, &s, "config.network_removed", &cidr, json!({})).await;
    Ok(())
}

pub async fn authorised_cidrs(core: &Core) -> AppResult<Vec<Cidr>> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT cidr FROM authorized_networks").fetch_all(&core.db).await?;
    Ok(rows.iter().filter_map(|c| Cidr::parse(c).ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;
    use crate::security::permissions as p;

    #[tokio::test]
    async fn non_admin_cannot_use_admin_functions_and_denials_are_audited() {
        let f = fixture().await;
        let viewer = f.user_with("viewer", &[p::LIVE_VIEW], &[]).await;
        let t = &viewer.token;
        assert!(matches!(list_users(&f.core, t).await, Err(AppError::Forbidden(_))));
        assert!(matches!(list_roles(&f.core, t).await, Err(AppError::Forbidden(_))));
        assert!(matches!(set_setting(&f.core, t, settings::MAX_VIEWERS, "1").await, Err(AppError::Forbidden(_))));
        assert!(matches!(list_audit(&f.core, t, AuditQuery::default()).await, Err(AppError::Forbidden(_))));
        assert!(matches!(create_backup(&f.core, t).await, Err(AppError::Forbidden(_))));
        assert!(matches!(add_network(&f.core, t, "192.168.1.0/24", "").await, Err(AppError::Forbidden(_))));
        let input = UserInput {
            username: "evil".into(),
            display_name: String::new(),
            role_id: 1,
            password: Some("evil-password-1".into()),
            is_active: true,
            must_change_password: false,
        };
        assert!(matches!(create_user(&f.core, t, input).await, Err(AppError::Forbidden(_))));

        let denied = list_audit(
            &f.core,
            &f.admin.token,
            AuditQuery { action_prefix: Some("access.denied".into()), ..Default::default() },
        )
        .await
        .unwrap();
        assert_eq!(denied.len(), 7);
        assert!(denied.iter().all(|r| r.username == "viewer" && r.outcome == "denied"));
    }

    #[tokio::test]
    async fn forged_and_missing_tokens_are_rejected_everywhere() {
        let f = fixture().await;
        for token in ["", "0000", "' OR 1=1 --"] {
            assert!(matches!(list_users(&f.core, token).await, Err(AppError::Unauthenticated)));
            assert!(matches!(get_settings(&f.core, token).await, Err(AppError::Unauthenticated)));
            assert!(matches!(create_backup(&f.core, token).await, Err(AppError::Unauthenticated)));
        }
    }

    #[tokio::test]
    async fn role_change_ends_the_affected_users_sessions() {
        let f = fixture().await;
        let op = f.user_with("oper", &[p::LIVE_VIEW, p::DEVICES_VIEW], &[]).await;
        assert!(session(&f.core, &op.token).is_ok());
        let roles = list_roles(&f.core, &f.admin.token).await.unwrap();
        let role = roles.iter().find(|r| r.name == "role-oper").unwrap();
        update_role(
            &f.core,
            &f.admin.token,
            role.id,
            RoleInput {
                name: "role-oper".into(),
                description: String::new(),
                permissions: vec![],
                channel_ids: vec![],
                group_ids: vec![],
            },
        )
        .await
        .unwrap();
        assert!(session(&f.core, &op.token).is_err(), "stale session must not survive a permission change");
    }

    #[tokio::test]
    async fn deactivating_a_user_ends_their_session() {
        let f = fixture().await;
        let op = f.user_with("oper", &[p::LIVE_VIEW], &[]).await;
        let u = list_users(&f.core, &f.admin.token).await.unwrap().into_iter().find(|u| u.username == "oper").unwrap();
        update_user(
            &f.core,
            &f.admin.token,
            u.id,
            UserInput {
                username: "oper".into(),
                display_name: String::new(),
                role_id: u.role_id,
                password: None,
                is_active: false,
                must_change_password: false,
            },
        )
        .await
        .unwrap();
        assert!(session(&f.core, &op.token).is_err());
    }

    #[tokio::test]
    async fn settings_apply_immediately_and_are_audited() {
        let f = fixture().await;
        set_setting(&f.core, &f.admin.token, settings::MAX_VIEWERS, "7").await.unwrap();
        assert_eq!(f.core.streams.max_viewers(), 7);
        set_setting(&f.core, &f.admin.token, settings::IDLE_LOCK_MINUTES, "0").await.unwrap();
        assert!(f.core.sessions.idle_lock().is_zero());
        assert!(set_setting(&f.core, &f.admin.token, "audit.chain_anchor", "x").await.is_err());
        let recs = list_audit(
            &f.core,
            &f.admin.token,
            AuditQuery { action_prefix: Some("config.setting".into()), ..Default::default() },
        )
        .await
        .unwrap();
        assert_eq!(recs.len(), 2);
        assert!(recs[1].details.contains(r#""to":"7""#));
    }

    #[test]
    fn manual_backup_name_uses_the_given_local_time() {
        // create_backup passes local time (D-10); the in-memory test database
        // writes no file, so the real-app run (T-M15-04) checks the clock.
        let at = chrono::NaiveDate::from_ymd_opt(2026, 11, 19).unwrap().and_hms_opt(23, 5, 9).unwrap();
        assert_eq!(backup_file_name(at), "sentravue-20261119-230509.db");
    }

    #[tokio::test]
    async fn backup_names_cannot_escape_the_backup_folder() {
        let f = fixture().await;
        let t = &f.admin.token;
        for bad in ["../sentravue.db", "..\\..\\x.db", "C:\\Windows\\x.db", "/etc/passwd", "a/b.db", "x.txt", ""] {
            assert!(stage_restore(&f.core, t, bad, ADMIN_PW).await.is_err(), "{bad:?}");
            assert!(delete_backup(&f.core, t, bad).await.is_err(), "{bad:?}");
        }
        assert!(!valid_backup_name("..db"));
        assert!(valid_backup_name("sentravue-20260101-000000.db"));
    }

    #[tokio::test]
    async fn restore_requires_password_reconfirmation() {
        let f = fixture().await;
        // In-memory databases cannot be backed up with VACUUM INTO reliably
        // across connections, so stage with a syntactically valid name and
        // check that the password gate comes first.
        let r = stage_restore(&f.core, &f.admin.token, "sentravue-x.db", "wrong-password").await;
        assert!(matches!(r, Err(AppError::BadCredentials)));
    }

    #[tokio::test]
    async fn only_private_networks_can_be_authorised() {
        let f = fixture().await;
        let t = &f.admin.token;
        let n = add_network(&f.core, t, "192.168.10.99/24", "Cameras").await.unwrap();
        assert_eq!(n.cidr, "192.168.10.0/24");
        assert!(matches!(add_network(&f.core, t, "192.168.10.0/24", "").await, Err(AppError::Conflict(_))));
        assert!(add_network(&f.core, t, "8.8.8.0/24", "").await.is_err());
        assert!(add_network(&f.core, t, "10.0.0.0/8", "").await.is_err(), "too large");
        assert!(add_network(&f.core, t, "0.0.0.0/0", "").await.is_err());
        assert_eq!(authorised_cidrs(&f.core).await.unwrap().len(), 1);
        remove_network(&f.core, t, n.id).await.unwrap();
        assert!(authorised_cidrs(&f.core).await.unwrap().is_empty());
    }

    fn user_input(name: &str, role_id: i64, password: Option<&str>) -> UserInput {
        UserInput {
            username: name.into(),
            display_name: name.into(),
            role_id,
            password: password.map(Into::into),
            is_active: true,
            must_change_password: false,
        }
    }

    fn role_input(name: &str, perms: &[&str]) -> RoleInput {
        RoleInput {
            name: name.into(),
            description: String::new(),
            permissions: perms.iter().map(|p| p.to_string()).collect(),
            channel_ids: vec![],
            group_ids: vec![],
        }
    }

    // Audit lead users-manage-grants-administrator.
    #[tokio::test]
    async fn users_manage_cannot_grant_more_than_it_holds() {
        let f = fixture().await;
        let help = f.user_with("helpdesk", &[p::USERS_MANAGE], &[]).await;
        let t = &help.token;
        let admin_role = list_roles(&f.core, &f.admin.token)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.name == p::ROLE_ADMIN)
            .unwrap()
            .id;
        let own_role = users::get_user(&f.core.db, help.user_id).await.unwrap().role_id;

        // Cannot make itself (or anyone) Administrator.
        let r = update_user(&f.core, t, help.user_id, user_input("helpdesk", admin_role, None)).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
        let r = create_user(&f.core, t, user_input("mole", admin_role, Some(USER_PW))).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
        // Cannot reset an Administrator's password or delete them.
        let r =
            update_user(&f.core, t, f.admin.user_id, user_input("admin", admin_role, Some("new-password-77"))).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
        assert!(matches!(delete_user(&f.core, t, f.admin.user_id).await, Err(AppError::Forbidden(_))));
        // Cannot create or widen a role with permissions it lacks.
        let r = create_role(&f.core, t, role_input("wide", &[p::SETTINGS_MANAGE])).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
        let r =
            update_role(&f.core, t, own_role, role_input("role-helpdesk", &[p::USERS_MANAGE, p::BACKUP_MANAGE])).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
        assert!(users::get_user(&f.core.db, help.user_id).await.unwrap().role_id == own_role);

        // Within its own authority it still works.
        let narrow = create_role(&f.core, t, role_input("desk", &[p::USERS_MANAGE])).await.unwrap();
        create_user(&f.core, t, user_input("desk2", narrow, Some(USER_PW))).await.unwrap();
        // And an Administrator is unaffected.
        update_user(&f.core, &f.admin.token, help.user_id, user_input("helpdesk", admin_role, None)).await.unwrap();
    }

    // Audit leads sentravue/restore-reinstates-revoked-authority and
    // sentravue/stage-restore-password-reentry-without-lockout.
    #[tokio::test]
    async fn restore_needs_an_administrator_and_wrong_passwords_lock_the_account() {
        let f = fixture().await;
        let backup_only = f.user_with("backups", &[p::BACKUP_MANAGE], &[]).await;
        let r = stage_restore(&f.core, &backup_only.token, "sentravue-x.db", USER_PW).await;
        assert!(matches!(r, Err(AppError::Forbidden(_))), "{r:?}");
        let mut last = Ok(());
        for _ in 0..5 {
            last = stage_restore(&f.core, &f.admin.token, "sentravue-x.db", "wrong-password").await;
        }
        assert!(matches!(last, Err(AppError::Locked(_))), "the fifth wrong password locks the account: {last:?}");
        let locked: Option<String> = sqlx::query_scalar("SELECT locked_until FROM users WHERE id = ?")
            .bind(f.admin.user_id)
            .fetch_one(&f.core.db)
            .await
            .unwrap();
        assert!(locked.is_some());
        assert!(!f.core.sessions.may_stream(&f.admin.token), "the locked-out session is ended");
    }
}
