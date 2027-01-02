//! Application API.
//!
//! Every function here is a complete, permission-checked operation taking
//! `&Core` and the caller's session token. The Tauri command layer
//! (`commands.rs`) only forwards to these functions, so the whole API can
//! be exercised by tests without a window.
//!
//! Rules followed by every operation:
//! 1. Resolve the session from the token (fails if absent or locked).
//! 2. Check the named permission, and channel scope where relevant.
//! 3. Do the work.
//! 4. Record an audit entry for anything that changes state or exports data.

pub mod admin;
pub mod auth;
pub mod device_export;
pub mod device_playback;
pub mod devices;
pub mod events;
pub mod files;
pub mod live;
pub mod ptz;
pub mod recording;
pub mod recording_health;
pub mod system;
pub mod timesync;
pub mod update;

use std::collections::HashSet;

use serde_json::json;

use crate::app::Core;
use crate::error::{AppError, AppResult};
use crate::security::audit::Outcome;
use crate::security::session::Session;
use crate::security::users;

/// Session for an operation that counts as user activity.
pub fn session(core: &Core, token: &str) -> AppResult<Session> {
    core.sessions.authenticate(token)
}

/// Session for background polling; does not postpone the idle lock.
pub fn session_passive(core: &Core, token: &str) -> AppResult<Session> {
    core.sessions.authenticate_passive(token)
}

/// Checks a permission. A refusal is written to the audit log.
pub async fn permit(core: &Core, s: &Session, permission: &str) -> AppResult<()> {
    if s.has(permission) {
        return Ok(());
    }
    core.audit.record_best_effort(&s.actor(), "access.denied", permission, Outcome::Denied, json!({})).await;
    Err(AppError::Forbidden(permission.to_string()))
}

/// Checks a permission and that the session's role may use the channel.
pub async fn permit_channel(core: &Core, s: &Session, permission: &str, channel_id: i64) -> AppResult<()> {
    permit(core, s, permission).await?;
    if s.all_channels() || users::role_can_access_channel(&core.db, s.role_id, channel_id).await? {
        return Ok(());
    }
    core.audit
        .record_best_effort(
            &s.actor(),
            "access.denied",
            &format!("channel:{channel_id}"),
            Outcome::Denied,
            json!({ "permission": permission }),
        )
        .await;
    // Same answer as for a channel that does not exist, so channel ids
    // cannot be enumerated.
    Err(AppError::not_found("channel"))
}

/// Channels visible to the session: `None` means every channel.
pub async fn channel_scope(core: &Core, s: &Session) -> AppResult<Option<HashSet<i64>>> {
    if s.all_channels() {
        Ok(None)
    } else {
        Ok(Some(users::accessible_channel_ids(&core.db, s.role_id).await?))
    }
}

/// Writes a success audit record for a completed operation.
pub async fn audit_ok(core: &Core, s: &Session, action: &str, target: impl AsRef<str>, details: serde_json::Value) {
    core.audit.record_best_effort(&s.actor(), action, target.as_ref(), Outcome::Success, details).await;
}

#[cfg(test)]
pub(crate) mod testkit {
    //! Shared fixtures for API tests.

    use std::sync::Arc;

    use crate::app::{AppPaths, Core};
    use crate::security::session::SessionInfo;
    use crate::security::users::{self, RoleInput, UserInput};

    pub const ADMIN_PW: &str = "admin-password-1";
    pub const USER_PW: &str = "user-password-1";

    pub struct Fixture {
        pub core: Arc<Core>,
        pub admin: SessionInfo,
        _dir: tempfile::TempDir,
    }

    pub async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::open_in_memory().await.unwrap();
        let core = Core::start_with_db(db, AppPaths::new(dir.path())).await.unwrap();
        let admin = super::auth::setup_admin(&core, "admin", "Administrator", ADMIN_PW).await.unwrap();
        Fixture { core, admin, _dir: dir }
    }

    impl Fixture {
        /// Creates a role with the given permissions and a signed-in user
        /// holding it.
        pub async fn user_with(&self, name: &str, permissions: &[&str], channels: &[i64]) -> SessionInfo {
            let role = users::create_role(
                &self.core.db,
                &RoleInput {
                    name: format!("role-{name}"),
                    description: String::new(),
                    permissions: permissions.iter().map(|p| p.to_string()).collect(),
                    channel_ids: channels.to_vec(),
                    group_ids: vec![],
                },
            )
            .await
            .unwrap();
            users::create_user(
                &self.core.db,
                &UserInput {
                    username: name.into(),
                    display_name: name.into(),
                    role_id: role,
                    password: Some(USER_PW.into()),
                    is_active: true,
                    must_change_password: false,
                },
            )
            .await
            .unwrap();
            super::auth::login(&self.core, name, USER_PW).await.unwrap()
        }
    }
}
