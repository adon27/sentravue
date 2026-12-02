//! Sign-in, sign-out, locking and password changes.

use serde::Serialize;
use serde_json::json;

use sha2::{Digest, Sha256};

use crate::app::Core;
use crate::error::{AppError, AppResult};
use crate::security::audit::{Actor, Outcome};
use crate::security::session::SessionInfo;
use crate::security::{dpapi, users};
use crate::settings;

#[derive(Debug, Serialize)]
pub struct AppStatus {
    pub needs_setup: bool,
    pub version: &'static str,
    pub product: &'static str,
    pub full_name: &'static str,
    pub developer: &'static str,
    pub license: &'static str,
    /// Whether the sign-in screen may offer "Sign in automatically".
    pub allow_auto_login: bool,
}

pub async fn app_status(core: &Core) -> AppResult<AppStatus> {
    Ok(AppStatus {
        needs_setup: users::needs_setup(&core.db).await?,
        version: env!("CARGO_PKG_VERSION"),
        product: "Sentravue",
        full_name: "Sentravue Video Management System",
        developer: "ADON DOMINIC",
        license: "Apache-2.0",
        allow_auto_login: auto_login_allowed(core).await,
    })
}

/// Creates the first administrator account. Works only once.
pub async fn setup_admin(core: &Core, username: &str, display_name: &str, password: &str) -> AppResult<SessionInfo> {
    let id = users::create_first_admin(&core.db, username, display_name, password).await?;
    let actor = Actor { user_id: Some(id), username: username.trim().to_string() };
    core.audit.record(&actor, "setup.first_admin", &format!("user:{id}"), Outcome::Success, json!({})).await?;
    login(core, username, password).await
}

pub async fn login(core: &Core, username: &str, password: &str) -> AppResult<SessionInfo> {
    match users::authenticate(&core.db, username, password).await {
        Ok(new_session) => {
            let actor = Actor { user_id: Some(new_session.user_id), username: new_session.username.clone() };
            let info = core.sessions.create(new_session);
            core.audit.record_best_effort(&actor, "auth.login", "", Outcome::Success, json!({})).await;
            Ok(info)
        }
        Err(e) => {
            // The attempted name is recorded only when it belongs to a real
            // account: people sometimes type a password into the user
            // name field, and that must not end up in the audit log.
            let known: Option<(i64, String)> = sqlx::query_as("SELECT id, username FROM users WHERE username = ?")
                .bind(username.trim())
                .fetch_optional(&core.db)
                .await
                .unwrap_or(None);
            let actor = match known {
                Some((id, name)) => Actor { user_id: Some(id), username: name },
                None => Actor { user_id: None, username: "(unknown user)".into() },
            };
            let reason = match &e {
                AppError::Locked(_) => "account locked",
                AppError::BadCredentials => "bad credentials",
                _ => "error",
            };
            core.audit
                .record_best_effort(&actor, "auth.login", "", Outcome::Failure, json!({ "reason": reason }))
                .await;
            Err(e)
        }
    }
}

// ---- automatic sign-in --------------------------------------------------------
//
// Opt-in convenience for a monitoring workstation. A random secret is
// written to the data folder encrypted with Windows DPAPI (so only the same
// Windows account can read it); the database holds only its hash. It is
// revoked by signing out, by any password change or reset, by deactivating
// the account, and by the administrator setting.

// The secret file lives in the Windows account's own folder (`user_dir`),
// not in the shared data folder, and is encrypted for that account only.

fn auto_login_file(core: &Core) -> std::path::PathBuf {
    core.paths.user_dir.join("autologin.bin")
}

/// Removes this Windows account's secret file only. Used when an automatic
/// sign-in fails: the shared database may hold another account's valid
/// automatic sign-in, which must not be cancelled by this one's stale file.
fn remove_own_auto_login_file(core: &Core) -> AppResult<()> {
    match std::fs::remove_file(auto_login_file(core)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

async fn auto_login_allowed(core: &Core) -> bool {
    settings::get(&core.db, settings::ALLOW_AUTO_LOGIN).await.map(|v| v == "true").unwrap_or(false)
}

/// Removes any automatic sign-in from this computer.
pub async fn clear_auto_login(core: &Core) -> AppResult<()> {
    match std::fs::remove_file(auto_login_file(core)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    sqlx::query("DELETE FROM auto_login").execute(&core.db).await?;
    Ok(())
}

async fn has_auto_login(core: &Core, user_id: i64) -> AppResult<bool> {
    let row: Option<i64> = sqlx::query_scalar("SELECT user_id FROM auto_login WHERE user_id = ?")
        .bind(user_id)
        .fetch_optional(&core.db)
        .await?;
    Ok(row.is_some())
}

async fn enable_auto_login(core: &Core, user_id: i64, username: &str) -> AppResult<()> {
    if !auto_login_allowed(core).await {
        return Err(AppError::Forbidden("automatic sign-in is disabled by the administrator".into()));
    }
    let password_hash: String =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?").bind(user_id).fetch_one(&core.db).await?;
    let secret = crate::util::random_hex(32);
    // One automatic sign-in per computer: enabling it replaces any other.
    clear_auto_login(core).await?;
    sqlx::query("INSERT INTO auto_login (user_id, token_hash, password_fingerprint, created_at) VALUES (?, ?, ?, ?)")
        .bind(user_id)
        .bind(sha256_hex(&secret))
        .bind(sha256_hex(&password_hash))
        .bind(crate::db::now())
        .execute(&core.db)
        .await?;
    std::fs::create_dir_all(&core.paths.user_dir)?;
    std::fs::write(auto_login_file(core), dpapi::protect(&secret, dpapi::Scope::User)?)?;
    let actor = Actor { user_id: Some(user_id), username: username.to_string() };
    core.audit.record_best_effort(&actor, "auth.auto_login_enabled", "", Outcome::Success, json!({})).await;
    Ok(())
}

/// Signs in with a user name and password. With `remember`, later starts
/// on this computer sign in automatically; without it, any existing
/// automatic sign-in of that user is cancelled.
pub async fn login_with(core: &Core, username: &str, password: &str, remember: bool) -> AppResult<SessionInfo> {
    let info = login(core, username, password).await?;
    if remember {
        // Signing in succeeded either way; failing to remember is logged
        // rather than turning a good sign-in into an error.
        if let Err(e) = enable_auto_login(core, info.user_id, &info.username).await {
            tracing::warn!(error = %e, "automatic sign-in could not be enabled");
        }
    } else if has_auto_login(core, info.user_id).await? {
        clear_auto_login(core).await?;
    }
    Ok(info)
}

/// Tries to sign in automatically. Returns `None` (and removes this Windows
/// account's stored secret) whenever anything does not check out.
pub async fn auto_login(core: &Core) -> AppResult<Option<SessionInfo>> {
    let Ok(blob) = std::fs::read(auto_login_file(core)) else { return Ok(None) };
    let revoke_row = |user_id: i64| async move {
        sqlx::query("DELETE FROM auto_login WHERE user_id = ?").bind(user_id).execute(&core.db).await
    };
    let attempt: AppResult<Option<SessionInfo>> = async {
        if !auto_login_allowed(core).await {
            // The administrator turned it off: revoke it for everyone.
            clear_auto_login(core).await?;
            return Ok(None);
        }
        // Fails if the file was copied from another Windows account.
        let Ok(secret) = dpapi::unprotect(&blob) else { return Ok(None) };
        let row: Option<(i64, String)> =
            sqlx::query_as("SELECT user_id, password_fingerprint FROM auto_login WHERE token_hash = ?")
                .bind(sha256_hex(&secret))
                .fetch_optional(&core.db)
                .await?;
        // Unknown secret: replaced by a newer automatic sign-in, or forged.
        let Some((user_id, fingerprint)) = row else { return Ok(None) };
        let Some((new_session, password_hash)) = users::session_for_user(&core.db, user_id).await? else {
            revoke_row(user_id).await?;
            return Ok(None);
        };
        // A password change or reset since it was enabled revokes it.
        if sha256_hex(&password_hash) != fingerprint {
            revoke_row(user_id).await?;
            return Ok(None);
        }
        let actor = Actor { user_id: Some(new_session.user_id), username: new_session.username.clone() };
        let info = core.sessions.create(new_session);
        core.audit
            .record_best_effort(&actor, "auth.login", "", Outcome::Success, json!({ "method": "automatic" }))
            .await;
        Ok(Some(info))
    }
    .await;
    match attempt {
        Ok(Some(info)) => Ok(Some(info)),
        other => {
            remove_own_auto_login_file(core)?;
            other
        }
    }
}

pub async fn logout(core: &Core, token: &str) -> AppResult<()> {
    if let Some(s) = core.sessions.remove(token) {
        // Signing out on purpose means the next start must ask again.
        if has_auto_login(core, s.user_id).await? {
            clear_auto_login(core).await?;
        }
        core.audit.record_best_effort(&s.actor(), "auth.logout", "", Outcome::Success, json!({})).await;
    }
    Ok(())
}

/// Current session details. Works for locked sessions so the lock screen
/// can show who is signed in.
pub fn session_info(core: &Core, token: &str) -> AppResult<SessionInfo> {
    core.sessions.peek(token).map(|(_, info)| info)
}

pub async fn lock(core: &Core, token: &str) -> AppResult<()> {
    let (s, _) = core.sessions.peek(token)?;
    core.sessions.lock(token)?;
    core.audit.record_best_effort(&s.actor(), "auth.lock", "", Outcome::Success, json!({})).await;
    Ok(())
}

pub async fn unlock(core: &Core, token: &str, password: &str) -> AppResult<SessionInfo> {
    let (s, _) = core.sessions.peek(token)?;
    // Goes through the normal authentication path so that lockout after
    // repeated failures also protects the lock screen.
    match users::confirm_password(&core.db, s.user_id, password).await {
        Ok(_) => {
            let info = core.sessions.unlock(token)?;
            core.audit.record_best_effort(&s.actor(), "auth.unlock", "", Outcome::Success, json!({})).await;
            Ok(info)
        }
        Err(e) => {
            core.audit.record_best_effort(&s.actor(), "auth.unlock", "", Outcome::Failure, json!({})).await;
            if matches!(e, AppError::Locked(_)) {
                // The account is locked out: end the session entirely.
                core.sessions.remove(token);
            }
            Err(e)
        }
    }
}

/// "Forgot password?" on the sign-in screen: starts the password reset with
/// Windows administrator rights (see `password_reset`). Needs no session:
/// the Windows administrator prompt is the check, and without its approval
/// nothing changes. Returns once the reset has finished.
pub async fn request_password_reset(core: &Core, username: &str) -> AppResult<()> {
    let name = users::validate_username(username)?;
    let dir = core.paths.data_dir.clone();
    let launched = name.clone();
    let code = tokio::task::spawn_blocking(move || crate::password_reset::launch_elevated(&dir, &launched))
        .await
        .map_err(|e| AppError::internal(format!("reset task failed: {e}")))??;
    use crate::password_reset::exit;
    match code {
        exit::DONE => Ok(()),
        exit::UNKNOWN_USER => Err(AppError::NotFound(format!("user '{name}'"))),
        exit::NOT_ELEVATED => Err(AppError::invalid("Windows administrator rights were not granted")),
        _ => Err(AppError::internal("the password reset did not finish; see the message Windows showed")),
    }
}

pub async fn change_password(core: &Core, token: &str, current: &str, new: &str) -> AppResult<()> {
    let s = core.sessions.authenticate_for_password_change(token)?;
    // The current password is checked through the normal sign-in
    // path, so wrong guesses count towards the account lockout.
    if let Err(e) = users::confirm_password(&core.db, s.user_id, current).await {
        core.audit
            .record_best_effort(
                &s.actor(),
                "user.change_password",
                &format!("user:{}", s.user_id),
                Outcome::Failure,
                json!({}),
            )
            .await;
        if matches!(e, AppError::Locked(_)) {
            core.sessions.remove(token);
        }
        return Err(e);
    }
    match users::change_password(&core.db, s.user_id, current, new).await {
        Ok(()) => {
            core.sessions.clear_must_change(token);
            // Other sessions of this user may belong to whoever knew the old
            // password: end them.
            core.sessions.remove_user_except(s.user_id, token);
            core.audit
                .record_best_effort(
                    &s.actor(),
                    "user.change_password",
                    &format!("user:{}", s.user_id),
                    Outcome::Success,
                    json!({}),
                )
                .await;
            Ok(())
        }
        Err(e) => {
            core.audit
                .record_best_effort(
                    &s.actor(),
                    "user.change_password",
                    &format!("user:{}", s.user_id),
                    Outcome::Failure,
                    json!({}),
                )
                .await;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use super::*;
    use crate::api::session;

    #[tokio::test]
    async fn setup_then_login_logout_cycle_is_audited() {
        let f = fixture().await;
        assert!(!app_status(&f.core).await.unwrap().needs_setup);
        assert!(f.admin.is_admin);
        // Setup cannot be repeated to mint a second administrator.
        assert!(setup_admin(&f.core, "intruder", "", "intruder-password-1").await.is_err());

        assert!(login(&f.core, "admin", "wrong").await.is_err());
        let s = login(&f.core, "admin", ADMIN_PW).await.unwrap();
        logout(&f.core, &s.token).await.unwrap();
        assert!(session(&f.core, &s.token).is_err(), "token is dead after logout");

        let records = f.core.audit.list(Some("auth."), None, None, None, 100, 0).await.unwrap();
        let outcomes: Vec<_> = records.iter().rev().map(|r| (r.action.as_str(), r.outcome.as_str())).collect();
        assert_eq!(
            outcomes,
            vec![
                ("auth.login", "success"), // from setup
                ("auth.login", "failure"),
                ("auth.login", "success"),
                ("auth.logout", "success"),
            ]
        );
    }

    #[tokio::test]
    async fn failed_login_with_unknown_name_does_not_record_the_name() {
        let f = fixture().await;
        let _ = login(&f.core, "MyActualPassword123", "x").await;
        let records = f.core.audit.list(Some("auth.login"), None, None, None, 10, 0).await.unwrap();
        assert_eq!(records[0].username, "(unknown user)");
        assert!(!serde_json::to_string(&records).unwrap().contains("MyActualPassword123"));
    }

    #[tokio::test]
    async fn automatic_sign_in_is_opt_in_and_revocable() {
        let f = fixture().await;
        assert!(auto_login(&f.core).await.unwrap().is_none(), "off unless someone ticks the box");
        assert!(app_status(&f.core).await.unwrap().allow_auto_login);

        // A wrong password never enables it.
        assert!(login_with(&f.core, "admin", "wrong", true).await.is_err());
        assert!(auto_login(&f.core).await.unwrap().is_none());

        login_with(&f.core, "admin", ADMIN_PW, true).await.unwrap();
        let file = auto_login_file(&f.core);
        let stored = std::fs::read(&file).unwrap();
        assert!(!String::from_utf8_lossy(&stored).contains(ADMIN_PW), "the password is never stored");
        let s = auto_login(&f.core).await.unwrap().expect("signs in without a password");
        assert!(s.is_admin);
        assert!(session(&f.core, &s.token).is_ok());
        // It keeps working on later starts.
        assert!(auto_login(&f.core).await.unwrap().is_some());

        // Explicit sign-out turns it off.
        logout(&f.core, &s.token).await.unwrap();
        assert!(!file.exists());
        assert!(auto_login(&f.core).await.unwrap().is_none());

        // Signing in without the tick cancels an earlier one.
        login_with(&f.core, "admin", ADMIN_PW, true).await.unwrap();
        login_with(&f.core, "admin", ADMIN_PW, false).await.unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none());

        let audit = f.core.audit.list(Some("auth."), None, None, None, 100, 0).await.unwrap();
        assert!(audit.iter().any(|r| r.action == "auth.auto_login_enabled"));
        assert!(audit.iter().any(|r| r.action == "auth.login" && r.details.contains("automatic")));
    }

    #[tokio::test]
    async fn automatic_sign_in_is_revoked_by_password_change_deactivation_and_setting() {
        let f = fixture().await;
        // Password change.
        let s = login_with(&f.core, "admin", ADMIN_PW, true).await.unwrap();
        change_password(&f.core, &s.token, ADMIN_PW, "another-password-2").await.unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none(), "old password fingerprint no longer matches");
        assert!(!auto_login_file(&f.core).exists(), "a failed attempt removes the stored secret");

        // Administrator setting.
        login_with(&f.core, "admin", "another-password-2", true).await.unwrap();
        crate::settings::set(&f.core.db, crate::settings::ALLOW_AUTO_LOGIN, "false").await.unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none());
        assert!(!app_status(&f.core).await.unwrap().allow_auto_login);
        login_with(&f.core, "admin", "another-password-2", true).await.unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none(), "cannot be enabled while disallowed");
        crate::settings::set(&f.core.db, crate::settings::ALLOW_AUTO_LOGIN, "true").await.unwrap();

        // Deactivated account.
        let op = f.user_with("operator", &[], &[]).await;
        login_with(&f.core, "operator", USER_PW, true).await.unwrap();
        sqlx::query("UPDATE users SET is_active = 0 WHERE id = ?").bind(op.user_id).execute(&f.core.db).await.unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn forged_or_foreign_auto_login_files_are_rejected() {
        let f = fixture().await;
        login_with(&f.core, "admin", ADMIN_PW, true).await.unwrap();
        let file = auto_login_file(&f.core);
        // Garbage instead of a DPAPI blob.
        std::fs::write(&file, b"not a protected secret").unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none());
        assert!(!file.exists());
        // A valid DPAPI blob whose secret the database does not know.
        std::fs::write(&file, dpapi::protect(&"ab".repeat(32), dpapi::Scope::User).unwrap()).unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn another_accounts_stale_file_does_not_cancel_a_valid_auto_login() {
        let f = fixture().await;
        login_with(&f.core, "admin", ADMIN_PW, true).await.unwrap();
        let rows = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM auto_login").fetch_one(&f.core.db).await.unwrap()
        };
        assert_eq!(rows().await, 1);
        // Another Windows account's leftover secret, unknown to the database.
        let file = auto_login_file(&f.core);
        let valid = std::fs::read(&file).unwrap();
        std::fs::write(&file, dpapi::protect(&"cd".repeat(32), dpapi::Scope::User).unwrap()).unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_none());
        assert!(!file.exists(), "the stale file is removed");
        assert_eq!(rows().await, 1, "the valid automatic sign-in in the shared database survives");
        // The real owner's secret still works.
        std::fs::write(&file, valid).unwrap();
        assert!(auto_login(&f.core).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn lock_blocks_operations_until_unlocked_with_password() {
        let f = fixture().await;
        lock(&f.core, &f.admin.token).await.unwrap();
        assert!(matches!(session(&f.core, &f.admin.token), Err(AppError::Locked(_))));
        assert!(session_info(&f.core, &f.admin.token).unwrap().locked);
        assert!(unlock(&f.core, &f.admin.token, "wrong").await.is_err());
        assert!(session(&f.core, &f.admin.token).is_err());
        let info = unlock(&f.core, &f.admin.token, ADMIN_PW).await.unwrap();
        assert!(!info.locked);
        assert!(session(&f.core, &f.admin.token).is_ok());
    }

    #[tokio::test]
    async fn repeated_unlock_failures_end_the_session() {
        let f = fixture().await;
        lock(&f.core, &f.admin.token).await.unwrap();
        for _ in 0..6 {
            let _ = unlock(&f.core, &f.admin.token, "wrong").await;
        }
        assert!(matches!(session_info(&f.core, &f.admin.token), Err(AppError::Unauthenticated)));
    }

    #[tokio::test]
    async fn password_change_requires_current_password() {
        let f = fixture().await;
        assert!(change_password(&f.core, &f.admin.token, "wrong", "brand-new-password-2").await.is_err());
        change_password(&f.core, &f.admin.token, ADMIN_PW, "brand-new-password-2").await.unwrap();
        assert!(login(&f.core, "admin", "brand-new-password-2").await.is_ok());
        assert!(change_password(&f.core, "forged-token", ADMIN_PW, "x").await.is_err());
    }

    /// A pending forced password change blocks every other command.
    #[tokio::test]
    async fn forced_password_change_is_enforced_by_the_backend() {
        let f = fixture().await;
        let role =
            users::list_roles(&f.core.db).await.unwrap().into_iter().find(|r| r.name == "Administrator").unwrap().id;
        users::create_user(
            &f.core.db,
            &users::UserInput {
                username: "newstaff".into(),
                display_name: "New staff".into(),
                role_id: role,
                password: Some("first-password-1".into()),
                is_active: true,
                must_change_password: true,
            },
        )
        .await
        .unwrap();
        let s = login(&f.core, "newstaff", "first-password-1").await.unwrap();
        assert!(matches!(session(&f.core, &s.token), Err(AppError::PasswordChangeRequired)));
        assert!(session_info(&f.core, &s.token).is_ok(), "the window can still show who is signed in");
        change_password(&f.core, &s.token, "first-password-1", "second-password-2").await.unwrap();
        assert!(session(&f.core, &s.token).is_ok(), "after the change everything works");
    }

    /// Wrong current passwords count towards lockout, and a change
    /// ends the user's other sessions.
    #[tokio::test]
    async fn password_change_counts_failures_and_ends_other_sessions() {
        let f = fixture().await;
        let other = login(&f.core, "admin", ADMIN_PW).await.unwrap();
        let mut locked = false;
        for _ in 0..10 {
            if let Err(AppError::Locked(_)) =
                change_password(&f.core, &f.admin.token, "wrong", "brand-new-password-2").await
            {
                locked = true;
                break;
            }
        }
        assert!(locked, "repeated wrong passwords lock the account");

        drop(other);
        let f = fixture().await;
        let other = login(&f.core, "admin", ADMIN_PW).await.unwrap();
        assert!(session(&f.core, &other.token).is_ok(), "the other session works before the change");
        change_password(&f.core, &f.admin.token, ADMIN_PW, "brand-new-password-2").await.unwrap();
        assert!(session(&f.core, &f.admin.token).is_ok(), "the session in use stays");
        assert!(session(&f.core, &other.token).is_err(), "the other session ended");
    }
}
