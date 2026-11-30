//! Users, roles and authentication.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};
use crate::security::password;
use crate::security::permissions::{self, BUILTIN_ROLES, ROLE_ADMIN};
use crate::security::session::NewSession;

const MAX_FAILED_ATTEMPTS: i64 = 5;
const LOCKOUT_MINUTES: i64 = 15;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role_id: i64,
    pub role_name: String,
    pub is_active: bool,
    pub must_change_password: bool,
    pub locked_until: Option<String>,
    pub last_login_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Role {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub is_builtin: bool,
    pub permissions: Vec<String>,
    pub channel_ids: Vec<i64>,
    pub group_ids: Vec<i64>,
    pub user_count: i64,
}

#[derive(Debug, Deserialize)]
pub struct RoleInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub channel_ids: Vec<i64>,
    #[serde(default)]
    pub group_ids: Vec<i64>,
}

#[derive(Debug, Deserialize)]
pub struct UserInput {
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    pub role_id: i64,
    /// Required on creation; optional on update (None keeps the password).
    pub password: Option<String>,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(default)]
    pub must_change_password: bool,
}

fn default_true() -> bool {
    true
}

macro_rules! user_select {
    () => {
        "SELECT u.id, u.username, u.display_name, u.role_id, r.name AS role_name, \
     u.is_active, u.must_change_password, u.locked_until, u.last_login_at, u.created_at \
     FROM users u JOIN roles r ON r.id = u.role_id"
    };
}

fn validate_username(name: &str) -> AppResult<String> {
    let name = name.trim();
    let ok = (3..=64).contains(&name.chars().count())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'));
    if !ok {
        return Err(AppError::invalid("username must be 3-64 characters: letters, digits, '.', '_', '-' or '@'"));
    }
    Ok(name.to_string())
}

/// Creates the built-in roles if they do not exist. Idempotent.
pub async fn ensure_builtin_roles(db: &Db) -> AppResult<()> {
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    for role in BUILTIN_ROLES {
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM roles WHERE name = ?").bind(role.name).fetch_optional(&mut *tx).await?;
        if existing.is_some() {
            continue;
        }
        let id = sqlx::query("INSERT INTO roles (name, description, is_builtin, created_at) VALUES (?, ?, 1, ?)")
            .bind(role.name)
            .bind(role.description)
            .bind(now())
            .execute(&mut *tx)
            .await?
            .last_insert_rowid();
        for p in role.permissions {
            sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES (?, ?)")
                .bind(id)
                .bind(*p)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// True until the first administrator account has been created.
pub async fn needs_setup(db: &Db) -> AppResult<bool> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(db).await?;
    Ok(n == 0)
}

/// Creates the first administrator. Only allowed while no user exists; there
/// is no default account or default password.
pub async fn create_first_admin(db: &Db, username: &str, display_name: &str, pw: &str) -> AppResult<i64> {
    let username = validate_username(username)?;
    password::validate_policy(pw)?;
    let hash = hash_blocking(pw.to_string()).await?;
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&mut *tx).await?;
    if n != 0 {
        return Err(AppError::Forbidden("initial setup has already been completed".into()));
    }
    let role_id: i64 =
        sqlx::query_scalar("SELECT id FROM roles WHERE name = ?").bind(ROLE_ADMIN).fetch_one(&mut *tx).await?;
    let t = now();
    let id = sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role_id, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&username)
    .bind(display_name.trim())
    .bind(&hash)
    .bind(role_id)
    .bind(&t)
    .bind(&t)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    tx.commit().await?;
    Ok(id)
}

async fn hash_blocking(pw: String) -> AppResult<String> {
    tokio::task::spawn_blocking(move || password::hash(&pw))
        .await
        .map_err(|e| AppError::internal(format!("hash task failed: {e}")))?
}

async fn verify_blocking(pw: String, hash: String) -> AppResult<bool> {
    tokio::task::spawn_blocking(move || password::verify(&pw, &hash))
        .await
        .map_err(|e| AppError::internal(format!("verify task failed: {e}")))
}

// A valid hash of a random value, used to spend the same time on unknown
// usernames as on known ones.
async fn dummy_hash() -> &'static str {
    static DUMMY: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    DUMMY
        .get_or_init(|| async { hash_blocking("sentravue-timing-equaliser-0".to_string()).await.unwrap_or_default() })
        .await
}

pub(crate) async fn role_permissions(db: &Db, role_id: i64) -> AppResult<HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT permission FROM role_permissions WHERE role_id = ?")
        .bind(role_id)
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().collect())
}

/// Counts one failed password attempt and locks the account when the limit
/// is reached. A single statement: concurrent wrong guesses cannot each read
/// the same old count and slip past the lockout (red-team finding on BE-01).
/// Returns the lock end time when this attempt locked the account.
async fn record_failed_attempt(db: &Db, user_id: i64) -> AppResult<Option<String>> {
    let until = (chrono::Utc::now() + chrono::Duration::minutes(LOCKOUT_MINUTES))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let locked: Option<Option<String>> = sqlx::query_scalar(
        "UPDATE users SET \
           locked_until = CASE WHEN failed_attempts + 1 >= ? THEN ? ELSE locked_until END, \
           failed_attempts = CASE WHEN failed_attempts + 1 >= ? THEN 0 ELSE failed_attempts + 1 END \
         WHERE id = ? RETURNING locked_until",
    )
    .bind(MAX_FAILED_ATTEMPTS)
    .bind(&until)
    .bind(MAX_FAILED_ATTEMPTS)
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    Ok(locked.flatten().filter(|l| *l == until))
}

/// Re-checks the password of a signed-in user (unlock, password change,
/// confirmation of sensitive actions) by user id, with the same lockout as
/// signing in, but without recording a sign-in. Using the id, not the
/// username cached in the session, keeps it right after a rename.
pub async fn confirm_password(db: &Db, user_id: i64, pw: &str) -> AppResult<()> {
    let row: Option<(String, bool, Option<String>)> =
        sqlx::query_as("SELECT password_hash, is_active, locked_until FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    let Some((hash, active, locked_until)) = row else { return Err(AppError::BadCredentials) };
    let t = now();
    if let Some(until) = locked_until.filter(|u| u.as_str() > t.as_str()) {
        return Err(AppError::Locked(format!("account locked until {until}")));
    }
    if !verify_blocking(pw.to_string(), hash).await? {
        if let Some(until) = record_failed_attempt(db, user_id).await? {
            return Err(AppError::Locked(format!("account locked until {until}")));
        }
        return Err(AppError::BadCredentials);
    }
    if !active {
        return Err(AppError::BadCredentials);
    }
    sqlx::query("UPDATE users SET failed_attempts = 0 WHERE id = ?").bind(user_id).execute(db).await?;
    Ok(())
}

/// Verifies a username and password. Applies lockout after repeated
/// failures. Returns the data needed to open a session.
pub async fn authenticate(db: &Db, username: &str, pw: &str) -> AppResult<NewSession> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        username: String,
        display_name: String,
        password_hash: String,
        role_id: i64,
        role_name: String,
        is_active: bool,
        must_change_password: bool,

        locked_until: Option<String>,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT u.id, u.username, u.display_name, u.password_hash, u.role_id, r.name AS role_name, \
         u.is_active, u.must_change_password, u.locked_until \
         FROM users u JOIN roles r ON r.id = u.role_id WHERE u.username = ?",
    )
    .bind(username.trim())
    .fetch_optional(db)
    .await?;

    let Some(row) = row else {
        let _ = verify_blocking(pw.to_string(), dummy_hash().await.to_string()).await;
        return Err(AppError::BadCredentials);
    };

    let t = now();
    if let Some(until) = &row.locked_until {
        if until.as_str() > t.as_str() {
            return Err(AppError::Locked(format!("account locked until {until}")));
        }
    }

    let ok = verify_blocking(pw.to_string(), row.password_hash.clone()).await?;
    if !ok || !row.is_active {
        if !ok {
            record_failed_attempt(db, row.id).await?;
        }
        // Deactivated accounts get the same answer as a wrong password.
        return Err(AppError::BadCredentials);
    }

    sqlx::query("UPDATE users SET failed_attempts = 0, locked_until = NULL, last_login_at = ? WHERE id = ?")
        .bind(&t)
        .bind(row.id)
        .execute(db)
        .await?;

    Ok(NewSession {
        user_id: row.id,
        username: row.username,
        display_name: row.display_name,
        role_id: row.role_id,
        role_name: row.role_name,
        permissions: role_permissions(db, row.role_id).await?,
        must_change_password: row.must_change_password,
    })
}

/// Builds session data for an already-verified user (automatic sign-in).
/// Returns `None` when the account no longer exists or is not active. The
/// second value is the stored password hash, for revocation checks.
pub async fn session_for_user(db: &Db, user_id: i64) -> AppResult<Option<(NewSession, String)>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        username: String,
        display_name: String,
        password_hash: String,
        role_id: i64,
        role_name: String,
        is_active: bool,
        must_change_password: bool,
    }
    let row: Option<Row> = sqlx::query_as(
        "SELECT u.id, u.username, u.display_name, u.password_hash, u.role_id, r.name AS role_name, \
         u.is_active, u.must_change_password FROM users u JOIN roles r ON r.id = u.role_id WHERE u.id = ?",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if !row.is_active {
        return Ok(None);
    }
    sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?").bind(now()).bind(row.id).execute(db).await?;
    let session = NewSession {
        user_id: row.id,
        username: row.username,
        display_name: row.display_name,
        role_id: row.role_id,
        role_name: row.role_name,
        permissions: role_permissions(db, row.role_id).await?,
        must_change_password: row.must_change_password,
    };
    Ok(Some((session, row.password_hash)))
}

/// Checks a password for an existing user without side effects on lockout
/// counters beyond a normal failed attempt. Used to unlock a session and to
/// confirm sensitive operations.
pub async fn verify_user_password(db: &Db, user_id: i64, pw: &str) -> AppResult<bool> {
    let row: Option<(String, bool)> = sqlx::query_as("SELECT password_hash, is_active FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let Some((hash, active)) = row else {
        return Ok(false);
    };
    Ok(active && verify_blocking(pw.to_string(), hash).await?)
}

pub async fn change_password(db: &Db, user_id: i64, current: &str, new: &str) -> AppResult<()> {
    if !verify_user_password(db, user_id, current).await? {
        return Err(AppError::BadCredentials);
    }
    if current == new {
        return Err(AppError::invalid("new password must differ from the current password"));
    }
    password::validate_policy(new)?;
    let hash = hash_blocking(new.to_string()).await?;
    sqlx::query("UPDATE users SET password_hash = ?, must_change_password = 0, updated_at = ? WHERE id = ?")
        .bind(hash)
        .bind(now())
        .bind(user_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn list_users(db: &Db) -> AppResult<Vec<User>> {
    Ok(sqlx::query_as(concat!(user_select!(), " ORDER BY u.username")).fetch_all(db).await?)
}

pub async fn get_user(db: &Db, id: i64) -> AppResult<User> {
    sqlx::query_as(concat!(user_select!(), " WHERE u.id = ?"))
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::not_found("user"))
}

async fn role_exists(db: &Db, role_id: i64) -> AppResult<()> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM roles WHERE id = ?").bind(role_id).fetch_one(db).await?;
    if n == 0 {
        return Err(AppError::invalid("role does not exist"));
    }
    Ok(())
}

pub async fn create_user(db: &Db, input: &UserInput) -> AppResult<User> {
    let username = validate_username(&input.username)?;
    let pw = input.password.as_deref().ok_or_else(|| AppError::invalid("password is required"))?;
    password::validate_policy(pw)?;
    role_exists(db, input.role_id).await?;
    let hash = hash_blocking(pw.to_string()).await?;
    let t = now();
    let res = sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role_id, is_active, \
         must_change_password, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&username)
    .bind(input.display_name.trim())
    .bind(hash)
    .bind(input.role_id)
    .bind(input.is_active)
    .bind(input.must_change_password)
    .bind(&t)
    .bind(&t)
    .execute(db)
    .await;
    match res {
        Ok(r) => get_user(db, r.last_insert_rowid()).await,
        Err(e) if crate::error::is_unique_violation(&e) => Err(AppError::Conflict(format!("username '{username}'"))),
        Err(e) => Err(e.into()),
    }
}

/// Number of active users holding the Administrator role, optionally
/// excluding one user.
/// Counts active administrators other than `exclude`, inside a transaction.
async fn active_admins_excluding_tx(tx: &mut sqlx::SqliteConnection, exclude: i64) -> AppResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM users u JOIN roles r ON r.id = u.role_id \
         WHERE r.name = ? AND u.is_active = 1 AND u.id <> ?",
    )
    .bind(ROLE_ADMIN)
    .bind(exclude)
    .fetch_one(tx)
    .await?)
}

pub async fn update_user(db: &Db, id: i64, input: &UserInput) -> AppResult<User> {
    get_user(db, id).await?;
    let username = validate_username(&input.username)?;
    role_exists(db, input.role_id).await?;
    // Hash first: it is slow and must not hold the database write lock.
    let hash = match input.password.as_deref().filter(|p| !p.is_empty()) {
        Some(pw) => {
            password::validate_policy(pw)?;
            Some(hash_blocking(pw.to_string()).await?)
        }
        None => None,
    };

    // The system must always keep at least one active administrator. The
    // check and the change happen in one write transaction, so two
    // administrators demoting each other at once cannot both succeed.
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let current_role: String =
        sqlx::query_scalar("SELECT r.name FROM users u JOIN roles r ON r.id = u.role_id WHERE u.id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let new_role: String =
        sqlx::query_scalar("SELECT name FROM roles WHERE id = ?").bind(input.role_id).fetch_one(&mut *tx).await?;
    let loses_admin = current_role == ROLE_ADMIN && (new_role != ROLE_ADMIN || !input.is_active);
    if loses_admin && active_admins_excluding_tx(&mut tx, id).await? == 0 {
        return Err(AppError::invalid("the last active administrator cannot be demoted or deactivated"));
    }
    let res = sqlx::query(
        "UPDATE users SET username = ?, display_name = ?, role_id = ?, is_active = ?, \
         must_change_password = ?, password_hash = COALESCE(?, password_hash), \
         failed_attempts = 0, locked_until = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(&username)
    .bind(input.display_name.trim())
    .bind(input.role_id)
    .bind(input.is_active)
    .bind(input.must_change_password)
    .bind(hash)
    .bind(now())
    .bind(id)
    .execute(&mut *tx)
    .await;
    match res {
        Ok(_) => {
            tx.commit().await?;
            get_user(db, id).await
        }
        Err(e) if crate::error::is_unique_violation(&e) => Err(AppError::Conflict(format!("username '{username}'"))),
        Err(e) => Err(e.into()),
    }
}

pub async fn delete_user(db: &Db, id: i64, acting_user: i64) -> AppResult<User> {
    let existing = get_user(db, id).await?;
    if id == acting_user {
        return Err(AppError::invalid("you cannot delete your own account"));
    }
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let still_admin: Option<(String, bool)> =
        sqlx::query_as("SELECT r.name, u.is_active FROM users u JOIN roles r ON r.id = u.role_id WHERE u.id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let is_active_admin = still_admin.is_some_and(|(role, active)| role == ROLE_ADMIN && active);
    if is_active_admin && active_admins_excluding_tx(&mut tx, id).await? == 0 {
        return Err(AppError::invalid("the last active administrator cannot be deleted"));
    }
    sqlx::query("DELETE FROM users WHERE id = ?").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(existing)
}

pub async fn list_roles(db: &Db) -> AppResult<Vec<Role>> {
    let rows: Vec<(i64, String, String, bool, i64)> = sqlx::query_as(
        "SELECT r.id, r.name, r.description, r.is_builtin, \
         (SELECT COUNT(*) FROM users u WHERE u.role_id = r.id) \
         FROM roles r ORDER BY r.is_builtin DESC, r.name",
    )
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, name, description, is_builtin, user_count) in rows {
        let mut perms: Vec<String> = if name == ROLE_ADMIN {
            permissions::ALL.iter().map(|p| p.name.to_string()).collect()
        } else {
            role_permissions(db, id).await?.into_iter().collect()
        };
        perms.sort();
        let channel_ids = sqlx::query_scalar("SELECT channel_id FROM role_channel_access WHERE role_id = ? ORDER BY 1")
            .bind(id)
            .fetch_all(db)
            .await?;
        let group_ids = sqlx::query_scalar("SELECT group_id FROM role_group_access WHERE role_id = ? ORDER BY 1")
            .bind(id)
            .fetch_all(db)
            .await?;
        out.push(Role { id, name, description, is_builtin, permissions: perms, channel_ids, group_ids, user_count });
    }
    Ok(out)
}

fn validate_role_input(input: &RoleInput) -> AppResult<String> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(AppError::invalid("role name must be 1-64 characters"));
    }
    for p in &input.permissions {
        if !permissions::is_known(p) {
            return Err(AppError::invalid(format!("unknown permission '{p}'")));
        }
    }
    Ok(name.to_string())
}

async fn write_role_grants(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    role_id: i64,
    input: &RoleInput,
) -> AppResult<()> {
    sqlx::query("DELETE FROM role_permissions WHERE role_id = ?").bind(role_id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM role_channel_access WHERE role_id = ?").bind(role_id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM role_group_access WHERE role_id = ?").bind(role_id).execute(&mut **tx).await?;
    let perms: HashSet<&String> = input.permissions.iter().collect();
    for p in perms {
        sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES (?, ?)")
            .bind(role_id)
            .bind(p)
            .execute(&mut **tx)
            .await?;
    }
    let channels: HashSet<i64> = input.channel_ids.iter().copied().collect();
    for c in channels {
        sqlx::query("INSERT INTO role_channel_access (role_id, channel_id) VALUES (?, ?)")
            .bind(role_id)
            .bind(c)
            .execute(&mut **tx)
            .await
            .map_err(|_| AppError::invalid(format!("channel {c} does not exist")))?;
    }
    let groups: HashSet<i64> = input.group_ids.iter().copied().collect();
    for g in groups {
        sqlx::query("INSERT INTO role_group_access (role_id, group_id) VALUES (?, ?)")
            .bind(role_id)
            .bind(g)
            .execute(&mut **tx)
            .await
            .map_err(|_| AppError::invalid(format!("group {g} does not exist")))?;
    }
    Ok(())
}

pub async fn create_role(db: &Db, input: &RoleInput) -> AppResult<i64> {
    let name = validate_role_input(input)?;
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let res = sqlx::query("INSERT INTO roles (name, description, is_builtin, created_at) VALUES (?, ?, 0, ?)")
        .bind(&name)
        .bind(input.description.trim())
        .bind(now())
        .execute(&mut *tx)
        .await;
    let id = match res {
        Ok(r) => r.last_insert_rowid(),
        Err(e) if crate::error::is_unique_violation(&e) => return Err(AppError::Conflict(format!("role '{name}'"))),
        Err(e) => return Err(e.into()),
    };
    write_role_grants(&mut tx, id, input).await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn update_role(db: &Db, id: i64, input: &RoleInput) -> AppResult<()> {
    let name = validate_role_input(input)?;
    let existing: Option<(String, bool)> =
        sqlx::query_as("SELECT name, is_builtin FROM roles WHERE id = ?").bind(id).fetch_optional(db).await?;
    let (old_name, is_builtin) = existing.ok_or_else(|| AppError::not_found("role"))?;
    if old_name == ROLE_ADMIN {
        return Err(AppError::invalid("the Administrator role cannot be modified"));
    }
    if is_builtin && name != old_name {
        return Err(AppError::invalid("built-in roles cannot be renamed"));
    }
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let res = sqlx::query("UPDATE roles SET name = ?, description = ? WHERE id = ?")
        .bind(&name)
        .bind(input.description.trim())
        .bind(id)
        .execute(&mut *tx)
        .await;
    if let Err(e) = res {
        return Err(if crate::error::is_unique_violation(&e) {
            AppError::Conflict(format!("role '{name}'"))
        } else {
            e.into()
        });
    }
    write_role_grants(&mut tx, id, input).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn delete_role(db: &Db, id: i64) -> AppResult<String> {
    let existing: Option<(String, bool)> =
        sqlx::query_as("SELECT name, is_builtin FROM roles WHERE id = ?").bind(id).fetch_optional(db).await?;
    let (name, is_builtin) = existing.ok_or_else(|| AppError::not_found("role"))?;
    if is_builtin {
        return Err(AppError::invalid("built-in roles cannot be deleted"));
    }
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role_id = ?").bind(id).fetch_one(db).await?;
    if users > 0 {
        return Err(AppError::invalid("role is still assigned to users"));
    }
    sqlx::query("DELETE FROM roles WHERE id = ?").bind(id).execute(db).await?;
    Ok(name)
}

/// Whether a role may access a channel: either directly granted, or granted
/// through the channel's device group or any ancestor group.
pub async fn role_can_access_channel(db: &Db, role_id: i64, channel_id: i64) -> AppResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "WITH RECURSIVE ancestors(id) AS ( \
             SELECT d.group_id FROM channels c JOIN devices d ON d.id = c.device_id WHERE c.id = ?1 \
             UNION \
             SELECT g.parent_id FROM device_groups g JOIN ancestors a ON g.id = a.id \
             WHERE g.parent_id IS NOT NULL \
         ) \
         SELECT \
           (SELECT COUNT(*) FROM role_channel_access WHERE role_id = ?2 AND channel_id = ?1) + \
           (SELECT COUNT(*) FROM role_group_access WHERE role_id = ?2 AND group_id IN (SELECT id FROM ancestors))",
    )
    .bind(channel_id)
    .bind(role_id)
    .fetch_one(db)
    .await?;
    Ok(n > 0)
}

/// Ids of every channel a role can access through scoped grants.
pub async fn accessible_channel_ids(db: &Db, role_id: i64) -> AppResult<HashSet<i64>> {
    let rows: Vec<i64> = sqlx::query_scalar(
        "WITH RECURSIVE granted(id) AS ( \
             SELECT group_id FROM role_group_access WHERE role_id = ?1 \
             UNION \
             SELECT g.id FROM device_groups g JOIN granted p ON g.parent_id = p.id \
         ) \
         SELECT c.id FROM channels c JOIN devices d ON d.id = c.device_id \
         WHERE d.group_id IN (SELECT id FROM granted) \
         UNION \
         SELECT channel_id FROM role_channel_access WHERE role_id = ?1",
    )
    .bind(role_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> Db {
        let db = crate::db::open_in_memory().await.unwrap();
        ensure_builtin_roles(&db).await.unwrap();
        db
    }

    async fn role_id(db: &Db, name: &str) -> i64 {
        sqlx::query_scalar("SELECT id FROM roles WHERE name = ?").bind(name).fetch_one(db).await.unwrap()
    }

    /// A file database with the real connection pool, so that concurrent
    /// requests really run in parallel (the in-memory one has 1 connection).
    async fn pooled_db() -> (Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open(&dir.path().join("t.db")).await.unwrap();
        ensure_builtin_roles(&db).await.unwrap();
        (db, dir)
    }

    fn user_pw(name: &str, role_id: i64, pw: &str) -> UserInput {
        UserInput {
            username: name.into(),
            display_name: name.into(),
            role_id,
            password: Some(pw.into()),
            is_active: true,
            must_change_password: false,
        }
    }

    /// Red-team finding: concurrent wrong passwords must not slip past the
    /// lockout by each reading the same old failure count.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_wrong_passwords_still_lock_the_account() {
        let (db, _dir) = pooled_db().await;
        let admin = role_id(&db, ROLE_ADMIN).await;
        create_user(&db, &user_pw("guard", admin, "right-password-1")).await.unwrap();
        let attempts = (0..MAX_FAILED_ATTEMPTS)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(async move { authenticate(&db, "guard", "wrong-password").await })
            })
            .collect::<Vec<_>>();
        for a in attempts {
            let _ = a.await.unwrap();
        }
        let locked: Option<String> =
            sqlx::query_scalar("SELECT locked_until FROM users WHERE username = 'guard'").fetch_one(&db).await.unwrap();
        assert!(locked.is_some(), "{MAX_FAILED_ATTEMPTS} parallel wrong passwords lock the account");
        assert!(matches!(authenticate(&db, "guard", "right-password-1").await, Err(AppError::Locked(_))));
    }

    /// Red-team finding: two administrators demoting each other at the same
    /// moment must not leave the system without an administrator.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_demotions_keep_one_administrator() {
        let (db, _dir) = pooled_db().await;
        let admin = role_id(&db, ROLE_ADMIN).await;
        let operator = role_id(&db, "Operator").await;
        let a = create_user(&db, &user_pw("admin-a", admin, "password-a-1")).await.unwrap();
        let b = create_user(&db, &user_pw("admin-b", admin, "password-b-1")).await.unwrap();
        for _ in 0..5 {
            let (d1, d2) = (db.clone(), db.clone());
            let (ia, ib) = (a.id, b.id);
            let t1 = tokio::spawn(async move { update_user(&d1, ia, &user_pw("admin-a", operator, "")).await });
            let t2 = tokio::spawn(async move { update_user(&d2, ib, &user_pw("admin-b", operator, "")).await });
            let _ = (t1.await.unwrap(), t2.await.unwrap());
            let admins: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM users u JOIN roles r ON r.id = u.role_id WHERE r.name = ? AND u.is_active = 1",
            )
            .bind(ROLE_ADMIN)
            .fetch_one(&db)
            .await
            .unwrap();
            assert!(admins >= 1, "at least one active administrator remains");
            // Restore both as administrators for the next round.
            for (id, n) in [(a.id, "admin-a"), (b.id, "admin-b")] {
                update_user(&db, id, &user_pw(n, admin, "")).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn confirm_password_checks_by_id_with_lockout_and_no_sign_in_record() {
        let (db, _dir) = pooled_db().await;
        let admin = role_id(&db, ROLE_ADMIN).await;
        let u = create_user(&db, &user_pw("renamed", admin, "right-password-1")).await.unwrap();
        // A rename does not matter: the check is by id.
        update_user(&db, u.id, &user_pw("renamed-later", admin, "")).await.unwrap();
        confirm_password(&db, u.id, "right-password-1").await.unwrap();
        let last: Option<String> =
            sqlx::query_scalar("SELECT last_login_at FROM users WHERE id = ?").bind(u.id).fetch_one(&db).await.unwrap();
        assert!(last.is_none(), "a password confirmation is not a sign-in");
        let mut locked = false;
        for _ in 0..MAX_FAILED_ATTEMPTS {
            if let Err(AppError::Locked(_)) = confirm_password(&db, u.id, "wrong").await {
                locked = true;
            }
        }
        assert!(locked, "wrong confirmations lock the account like wrong sign-ins");
    }

    fn user(name: &str, role_id: i64) -> UserInput {
        UserInput {
            username: name.into(),
            display_name: String::new(),
            role_id,
            password: Some("valid-password-1".into()),
            is_active: true,
            must_change_password: false,
        }
    }

    #[tokio::test]
    async fn setup_is_one_time_only() {
        let db = db().await;
        assert!(needs_setup(&db).await.unwrap());
        create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        assert!(!needs_setup(&db).await.unwrap());
        let again = create_first_admin(&db, "admin2", "Admin", "first-password-1").await;
        assert!(matches!(again, Err(AppError::Forbidden(_))));
    }

    #[tokio::test]
    async fn weak_setup_password_is_rejected() {
        let db = db().await;
        assert!(create_first_admin(&db, "admin", "", "short").await.is_err());
        assert!(needs_setup(&db).await.unwrap());
    }

    #[tokio::test]
    async fn login_success_and_failure() {
        let db = db().await;
        create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        let s = authenticate(&db, "ADMIN", "first-password-1").await.unwrap();
        assert_eq!(s.role_name, ROLE_ADMIN);
        assert!(matches!(authenticate(&db, "admin", "wrong").await, Err(AppError::BadCredentials)));
        assert!(matches!(authenticate(&db, "ghost", "x").await, Err(AppError::BadCredentials)));
    }

    #[tokio::test]
    async fn sql_injection_in_username_is_inert() {
        let db = db().await;
        create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        let r = authenticate(&db, "admin' OR '1'='1", "anything").await;
        assert!(matches!(r, Err(AppError::BadCredentials)));
        let r = authenticate(&db, "admin'; DROP TABLE users; --", "x").await;
        assert!(matches!(r, Err(AppError::BadCredentials)));
        assert!(!needs_setup(&db).await.unwrap());
    }

    #[tokio::test]
    async fn account_locks_after_repeated_failures() {
        let db = db().await;
        create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ = authenticate(&db, "admin", "wrong").await;
        }
        // Even the correct password is refused while locked.
        assert!(matches!(authenticate(&db, "admin", "first-password-1").await, Err(AppError::Locked(_))));
    }

    #[tokio::test]
    async fn deactivated_user_cannot_sign_in() {
        let db = db().await;
        create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        let viewer = role_id(&db, "Viewer").await;
        let mut input = user("viewer1", viewer);
        let u = create_user(&db, &input).await.unwrap();
        assert!(authenticate(&db, "viewer1", "valid-password-1").await.is_ok());
        input.is_active = false;
        input.password = None;
        update_user(&db, u.id, &input).await.unwrap();
        assert!(matches!(authenticate(&db, "viewer1", "valid-password-1").await, Err(AppError::BadCredentials)));
    }

    #[tokio::test]
    async fn last_admin_is_protected() {
        let db = db().await;
        let id = create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        let viewer = role_id(&db, "Viewer").await;
        let mut input = user("admin", viewer);
        input.password = None;
        assert!(update_user(&db, id, &input).await.is_err(), "demotion must fail");
        let admin_role = role_id(&db, ROLE_ADMIN).await;
        let mut input = user("admin", admin_role);
        input.password = None;
        input.is_active = false;
        assert!(update_user(&db, id, &input).await.is_err(), "deactivation must fail");
        assert!(delete_user(&db, id, 999).await.is_err(), "deletion must fail");
    }

    #[tokio::test]
    async fn duplicate_username_conflicts() {
        let db = db().await;
        let viewer = role_id(&db, "Viewer").await;
        create_user(&db, &user("sam", viewer)).await.unwrap();
        assert!(matches!(create_user(&db, &user("SAM", viewer)).await, Err(AppError::Conflict(_))));
    }

    #[tokio::test]
    async fn change_password_requires_current() {
        let db = db().await;
        let id = create_first_admin(&db, "admin", "Admin", "first-password-1").await.unwrap();
        assert!(change_password(&db, id, "wrong", "another-password-2").await.is_err());
        change_password(&db, id, "first-password-1", "another-password-2").await.unwrap();
        assert!(authenticate(&db, "admin", "another-password-2").await.is_ok());
    }

    #[tokio::test]
    async fn role_rules() {
        let db = db().await;
        let admin = role_id(&db, ROLE_ADMIN).await;
        let input = RoleInput {
            name: "Night Guard".into(),
            description: String::new(),
            permissions: vec![permissions::LIVE_VIEW.into()],
            channel_ids: vec![],
            group_ids: vec![],
        };
        assert!(update_role(&db, admin, &input).await.is_err());
        assert!(delete_role(&db, admin).await.is_err());
        let id = create_role(&db, &input).await.unwrap();
        assert!(matches!(create_role(&db, &input).await, Err(AppError::Conflict(_))));
        let bad = RoleInput { permissions: vec!["root.everything".into()], ..input };
        assert!(update_role(&db, id, &bad).await.is_err());
        create_user(&db, &user("guard", id)).await.unwrap();
        assert!(delete_role(&db, id).await.is_err(), "role in use");
    }

    #[tokio::test]
    async fn scoped_channel_access_follows_group_hierarchy() {
        let db = db().await;
        let t = now();
        // Building(1) > Floor(2); device in Floor; another device ungrouped.
        sqlx::query(
            "INSERT INTO device_groups (id, parent_id, name, created_at) VALUES (1, NULL, 'B', ?), (2, 1, 'F', ?)",
        )
        .bind(&t)
        .bind(&t)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO devices (id, name, kind, driver, host, group_id, created_at, updated_at) VALUES \
             (1, 'a', 'nvr', 'rtsp', '192.0.2.1', 2, ?1, ?1), (2, 'b', 'nvr', 'rtsp', '192.0.2.2', NULL, ?1, ?1)",
        )
        .bind(&t)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO channels (id, device_id, channel_number, name, created_at, updated_at) VALUES \
             (10, 1, 1, 'x', ?1, ?1), (20, 2, 1, 'y', ?1, ?1), (21, 2, 2, 'z', ?1, ?1)",
        )
        .bind(&t)
        .execute(&db)
        .await
        .unwrap();
        let input = RoleInput {
            name: "Scoped".into(),
            description: String::new(),
            permissions: vec![permissions::LIVE_VIEW.into()],
            channel_ids: vec![21],
            group_ids: vec![1],
        };
        let role = create_role(&db, &input).await.unwrap();
        assert!(role_can_access_channel(&db, role, 10).await.unwrap(), "via ancestor group");
        assert!(role_can_access_channel(&db, role, 21).await.unwrap(), "direct grant");
        assert!(!role_can_access_channel(&db, role, 20).await.unwrap(), "no grant");
        let ids = accessible_channel_ids(&db, role).await.unwrap();
        assert_eq!(ids, HashSet::from([10, 21]));
    }
}
