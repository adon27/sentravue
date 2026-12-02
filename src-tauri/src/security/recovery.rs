//! Password recovery approved by a Windows administrator.
//!
//! A forgotten Sentravue password is reset by someone who holds Windows
//! administrator rights on this computer: they already control the data
//! folder, so this gives them nothing new. The account gets a random
//! temporary password, its lockout is cleared and the next sign-in has to
//! choose a new password. Every reset is written to the audit log.

use crate::db::{now, Db};
use crate::error::{AppError, AppResult};
use crate::security::audit::{Actor, Audit, Outcome};
use crate::security::password;
use crate::security::users::validate_username;

/// Audit action of a reset.
pub const ACTION: &str = "user.password_reset";

/// Letters and digits that cannot be mistaken for each other when read off
/// the screen (no 0/O, 1/l/I).
const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const DIGITS: &[u8] = b"23456789";
const LETTERS: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ";

/// A random 16-character temporary password with at least one letter and
/// one digit, so it passes the password policy.
pub fn temporary_password() -> String {
    let mut bytes = [0u8; 16];
    crate::util::fill_random(&mut bytes);
    // Modulo bias over 256 values and a 56-character alphabet is far below
    // what matters for a one-time password that must be changed at once.
    let mut chars: Vec<u8> = bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()]).collect();
    let mut extra = [0u8; 2];
    crate::util::fill_random(&mut extra);
    if !chars.iter().any(|c| DIGITS.contains(c)) {
        chars[0] = DIGITS[extra[0] as usize % DIGITS.len()];
    }
    if !chars.iter().any(|c| LETTERS.contains(c)) {
        chars[1] = LETTERS[extra[1] as usize % LETTERS.len()];
    }
    String::from_utf8(chars).expect("alphabet is ASCII")
}

/// Gives `username` a new temporary password, clears its lockout and
/// requires a new password at the next sign-in. `windows_account` is the
/// Windows account that approved the reset (`DOMAIN\user`), for the audit
/// log. Returns the temporary password, which is shown once and not stored.
pub async fn reset_password(db: &Db, audit: &Audit, username: &str, windows_account: &str) -> AppResult<String> {
    let actor = Actor { user_id: None, username: format!("windows:{windows_account}") };
    let details = serde_json::json!({ "via": "windows-administrator" });
    let name = validate_username(username)?;
    let id: Option<i64> =
        sqlx::query_scalar("SELECT id FROM users WHERE username = ?").bind(&name).fetch_optional(db).await?;
    let Some(id) = id else {
        audit.record_best_effort(&actor, ACTION, &name, Outcome::Failure, details).await;
        return Err(AppError::NotFound(format!("user '{name}'")));
    };

    let temporary = temporary_password();
    password::validate_policy(&temporary)?;
    let pw = temporary.clone();
    let hash = tokio::task::spawn_blocking(move || password::hash(&pw))
        .await
        .map_err(|e| AppError::internal(format!("hash task failed: {e}")))??;
    sqlx::query(
        "UPDATE users SET password_hash = ?, must_change_password = 1, failed_attempts = 0, \
         locked_until = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(hash)
    .bind(now())
    .bind(id)
    .execute(db)
    .await?;
    audit.record(&actor, ACTION, &name, Outcome::Success, details).await?;
    Ok(temporary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::permissions::ROLE_ADMIN;
    use crate::security::users::{self, UserInput};

    async fn fixture() -> (Db, Audit) {
        let db = crate::db::open_in_memory().await.unwrap();
        users::ensure_builtin_roles(&db).await.unwrap();
        let admin_role: i64 =
            sqlx::query_scalar("SELECT id FROM roles WHERE name = ?").bind(ROLE_ADMIN).fetch_one(&db).await.unwrap();
        users::create_user(
            &db,
            &UserInput {
                username: "Chief".into(),
                display_name: "Chief".into(),
                role_id: admin_role,
                password: Some("forgotten-password-1".into()),
                is_active: true,
                must_change_password: false,
            },
        )
        .await
        .unwrap();
        let audit = Audit::new(db.clone());
        (db, audit)
    }

    #[test]
    fn temporary_passwords_pass_the_policy_and_differ() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let p = temporary_password();
            assert_eq!(p.chars().count(), 16);
            assert!(password::validate_policy(&p).is_ok(), "{p} fails the policy");
            assert!(!p.chars().any(|c| "0O1lI".contains(c)), "{p} has a look-alike character");
            assert!(seen.insert(p), "temporary passwords repeat");
        }
    }

    #[tokio::test]
    async fn reset_replaces_the_password_and_requires_a_new_one() {
        let (db, audit) = fixture().await;
        // Lock the account first, as a locked-out administrator would be.
        for _ in 0..6 {
            let _ = users::authenticate(&db, "chief", "wrong-password-1").await;
        }
        let temporary = reset_password(&db, &audit, "chief", r"PC\Owner").await.unwrap();

        assert!(users::authenticate(&db, "chief", "forgotten-password-1").await.is_err(), "old password still works");
        let session = users::authenticate(&db, "chief", &temporary).await.expect("temporary password signs in");
        assert!(session.must_change_password, "a new password is required at the next sign-in");
        let locked: Option<String> =
            sqlx::query_scalar("SELECT locked_until FROM users WHERE username = 'chief'").fetch_one(&db).await.unwrap();
        assert!(locked.is_none(), "lockout cleared");
    }

    #[tokio::test]
    async fn reset_is_audited_with_the_windows_account() {
        let (db, audit) = fixture().await;
        reset_password(&db, &audit, "Chief", r"PC\Owner").await.unwrap();
        let (who, action, target, outcome): (String, String, String, String) =
            sqlx::query_as("SELECT username, action, target, outcome FROM audit_log ORDER BY id DESC LIMIT 1")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(
            (who.as_str(), action.as_str(), target.as_str(), outcome.as_str()),
            (r"windows:PC\Owner", ACTION, "Chief", "success")
        );
        assert!(audit.verify_chain().await.unwrap().intact);
    }

    #[tokio::test]
    async fn unknown_user_is_refused_and_audited() {
        let (db, audit) = fixture().await;
        let r = reset_password(&db, &audit, "nobody", r"PC\Owner").await;
        assert!(matches!(r, Err(AppError::NotFound(_))), "{r:?}");
        let outcome: String =
            sqlx::query_scalar("SELECT outcome FROM audit_log ORDER BY id DESC LIMIT 1").fetch_one(&db).await.unwrap();
        assert_eq!(outcome, "failure");
        assert!(reset_password(&db, &audit, "x", r"PC\Owner").await.is_err(), "invalid user name");
    }
}
