//! In-memory session management with idle locking.
//!
//! Sessions are never persisted: closing the application ends every session.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::error::{AppError, AppResult};
use crate::security::audit::Actor;
use crate::security::permissions;

#[derive(Debug, Clone)]
pub struct Session {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub role_id: i64,
    pub role_name: String,
    pub is_admin: bool,
    pub permissions: HashSet<String>,
    pub must_change_password: bool,
    last_activity: Instant,
    locked: bool,
}

impl Session {
    /// An unlocked session with no permissions, for unit tests.
    #[cfg(test)]
    pub fn test_default() -> Session {
        Session {
            user_id: 0,
            username: String::new(),
            display_name: String::new(),
            role_id: 0,
            role_name: String::new(),
            is_admin: false,
            permissions: HashSet::new(),
            must_change_password: false,
            last_activity: Instant::now(),
            locked: false,
        }
    }

    pub fn actor(&self) -> Actor {
        Actor { user_id: Some(self.user_id), username: self.username.clone() }
    }

    pub fn has(&self, permission: &str) -> bool {
        self.is_admin || self.permissions.contains(permission)
    }

    pub fn require(&self, permission: &str) -> AppResult<()> {
        if self.has(permission) {
            Ok(())
        } else {
            Err(AppError::Forbidden(permission.to_string()))
        }
    }

    pub fn all_channels(&self) -> bool {
        self.has(permissions::CHANNELS_ALL)
    }
}

/// What the frontend is told about the signed-in user.
#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub token: String,
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub role_name: String,
    pub is_admin: bool,
    pub permissions: Vec<String>,
    pub must_change_password: bool,
    pub locked: bool,
    pub idle_lock_seconds: u64,
}

pub struct NewSession {
    pub user_id: i64,
    pub username: String,
    pub display_name: String,
    pub role_id: i64,
    pub role_name: String,
    pub permissions: HashSet<String>,
    pub must_change_password: bool,
}

pub struct SessionManager {
    sessions: Mutex<HashMap<String, Session>>,
    idle_lock: Mutex<Duration>,
}

pub const DEFAULT_IDLE_LOCK_SECS: u64 = 15 * 60;

/// A locked session not used for this long is removed at the next sign-in.
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

fn new_token() -> String {
    crate::util::random_hex(32)
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new(Duration::from_secs(DEFAULT_IDLE_LOCK_SECS))
    }
}

impl SessionManager {
    pub fn new(idle_lock: Duration) -> Self {
        SessionManager { sessions: Mutex::new(HashMap::new()), idle_lock: Mutex::new(idle_lock) }
    }

    /// A duration of zero disables idle locking.
    pub fn set_idle_lock(&self, d: Duration) {
        *self.idle_lock.lock().unwrap_or_else(|e| e.into_inner()) = d;
    }

    pub fn idle_lock(&self) -> Duration {
        *self.idle_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn create(&self, s: NewSession) -> SessionInfo {
        let token = new_token();
        let is_admin = s.role_name == permissions::ROLE_ADMIN;
        let session = Session {
            user_id: s.user_id,
            username: s.username,
            display_name: s.display_name,
            role_id: s.role_id,
            role_name: s.role_name,
            is_admin,
            permissions: s.permissions,
            must_change_password: s.must_change_password,
            last_activity: Instant::now(),
            locked: false,
        };
        let info = self.info(&token, &session);
        let idle = self.idle_lock();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        // Each sign-in (and each window reload that signs in again) adds a
        // session; one that was locked and then left for a day is dropped
        // here, so they do not pile up over weeks of running.
        // Sessions lock lazily, so "locked" also covers idle past the lock
        // time. With idle locking off nothing is dropped: a wall display may
        // go a long time without a touching request.
        sessions.retain(|_, s| {
            let lockable = s.locked || (!idle.is_zero() && s.last_activity.elapsed() >= idle);
            !(lockable && s.last_activity.elapsed() >= ABANDONED_AFTER)
        });
        sessions.insert(token, session);
        drop(sessions);
        info
    }

    fn info(&self, token: &str, s: &Session) -> SessionInfo {
        let mut permissions: Vec<String> = if s.is_admin {
            permissions::ALL.iter().map(|p| p.name.to_string()).collect()
        } else {
            s.permissions.iter().cloned().collect()
        };
        permissions.sort();
        SessionInfo {
            token: token.to_string(),
            user_id: s.user_id,
            username: s.username.clone(),
            display_name: s.display_name.clone(),
            role_name: s.role_name.clone(),
            is_admin: s.is_admin,
            permissions,
            must_change_password: s.must_change_password,
            locked: s.locked,
            idle_lock_seconds: self.idle_lock().as_secs(),
        }
    }

    /// Resolves a token for an operation. Fails when the session does not
    /// exist or is locked; otherwise refreshes its activity time.
    pub fn authenticate(&self, token: &str) -> AppResult<Session> {
        self.resolve_touch(token)
    }

    /// Like `authenticate`, but does not count as user activity. Used by
    /// background polling (statistics, events) so that it cannot keep an
    /// unattended session unlocked.
    pub fn authenticate_passive(&self, token: &str) -> AppResult<Session> {
        self.resolve(token, false, false)
    }

    /// Like `authenticate`, but allowed while a password change is pending:
    /// only for changing that password.
    pub fn authenticate_for_password_change(&self, token: &str) -> AppResult<Session> {
        self.resolve(token, true, true)
    }

    fn resolve_touch(&self, token: &str) -> AppResult<Session> {
        self.resolve(token, true, false)
    }

    fn resolve(&self, token: &str, touch: bool, password_change: bool) -> AppResult<Session> {
        let idle = self.idle_lock();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let s = sessions.get_mut(token).ok_or(AppError::Unauthenticated)?;
        if !s.locked && !idle.is_zero() && s.last_activity.elapsed() >= idle {
            s.locked = true;
        }
        if s.locked {
            return Err(AppError::Locked("the session is locked".into()));
        }
        // SEC-06: the forced password change is enforced here, not only in
        // the window: every command waits until it is done.
        if s.must_change_password && !password_change {
            return Err(AppError::PasswordChangeRequired);
        }
        if touch {
            s.last_activity = Instant::now();
        }
        Ok(s.clone())
    }

    /// Returns the session even when locked (for lock-screen display and
    /// unlock).
    pub fn peek(&self, token: &str) -> AppResult<(Session, SessionInfo)> {
        let idle = self.idle_lock();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let s = sessions.get_mut(token).ok_or(AppError::Unauthenticated)?;
        if !s.locked && !idle.is_zero() && s.last_activity.elapsed() >= idle {
            s.locked = true;
        }
        let s = s.clone();
        drop(sessions);
        let info = self.info(token, &s);
        Ok((s, info))
    }

    pub fn lock(&self, token: &str) -> AppResult<()> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let s = sessions.get_mut(token).ok_or(AppError::Unauthenticated)?;
        s.locked = true;
        Ok(())
    }

    pub fn unlock(&self, token: &str) -> AppResult<SessionInfo> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let s = sessions.get_mut(token).ok_or(AppError::Unauthenticated)?;
        s.locked = false;
        s.last_activity = Instant::now();
        let s = s.clone();
        drop(sessions);
        Ok(self.info(token, &s))
    }

    pub fn clear_must_change(&self, token: &str) {
        if let Some(s) = self.sessions.lock().unwrap_or_else(|e| e.into_inner()).get_mut(token) {
            s.must_change_password = false;
        }
    }

    pub fn remove(&self, token: &str) -> Option<Session> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(token)
    }

    /// Ends every other session of a user (after they changed their own
    /// password), keeping the one in use.
    pub fn remove_user_except(&self, user_id: i64, keep_token: &str) {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).retain(|t, s| s.user_id != user_id || t == keep_token);
    }

    /// Ends every session of a user (deactivation, password reset, role
    /// change) so that stale permissions cannot be used.
    pub fn remove_user(&self, user_id: i64) {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, s| s.user_id != user_id);
    }

    /// Ends every session holding a role whose permissions changed.
    pub fn remove_role(&self, role_id: i64) {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, s| s.role_id != role_id);
    }

    /// Whether a token still belongs to a session that may watch video:
    /// it exists and is not locked (including by idle time). Does not count
    /// as activity. Used by the media plane to end streams of sessions
    /// that ended, locked or were revoked (BE-02 / SEC-04).
    pub fn may_stream(&self, token: &str) -> bool {
        let idle = self.idle_lock();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = sessions.get_mut(token) else { return false };
        if !s.locked && !idle.is_zero() && s.last_activity.elapsed() >= idle {
            s.locked = true;
        }
        !s.locked
    }

    pub fn active_count(&self) -> usize {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(role: &str, perms: &[&str]) -> NewSession {
        NewSession {
            user_id: 7,
            username: "op".into(),
            display_name: "Operator".into(),
            role_id: 2,
            role_name: role.into(),
            permissions: perms.iter().map(|s| s.to_string()).collect(),
            must_change_password: false,
        }
    }

    /// Moves a session's last activity into the past.
    fn age(m: &SessionManager, token: &str, by: Duration) {
        let mut sessions = m.sessions.lock().unwrap();
        let s = sessions.get_mut(token).unwrap();
        s.last_activity = Instant::now().checked_sub(by).unwrap();
    }

    #[test]
    fn abandoned_sessions_are_dropped_at_the_next_sign_in() {
        let m = SessionManager::new(Duration::from_secs(15 * 60));
        let old = m.create(new("Viewer", &[])).token;
        let recent = m.create(new("Viewer", &[])).token;
        age(&m, &old, ABANDONED_AFTER + Duration::from_secs(60));
        age(&m, &recent, Duration::from_secs(16 * 60));
        m.create(new("Viewer", &[]));
        assert!(matches!(m.authenticate(&old), Err(AppError::Unauthenticated)), "a day-old idle session is gone");
        assert!(matches!(m.authenticate(&recent), Err(AppError::Locked(_))), "a recently locked one stays to unlock");
    }

    #[test]
    fn without_idle_locking_no_session_is_dropped() {
        let m = SessionManager::new(Duration::ZERO);
        let wall = m.create(new("Viewer", &[])).token;
        age(&m, &wall, ABANDONED_AFTER * 3);
        m.create(new("Viewer", &[]));
        assert!(m.authenticate(&wall).is_ok(), "a wall display that rarely touches its session keeps it");
    }

    #[test]
    fn unknown_token_is_rejected() {
        let m = SessionManager::default();
        assert!(matches!(m.authenticate("nope"), Err(AppError::Unauthenticated)));
    }

    #[test]
    fn permissions_are_enforced() {
        let m = SessionManager::default();
        let info = m.create(new("Viewer", &[permissions::LIVE_VIEW]));
        let s = m.authenticate(&info.token).unwrap();
        assert!(s.require(permissions::LIVE_VIEW).is_ok());
        assert!(matches!(s.require(permissions::USERS_MANAGE), Err(AppError::Forbidden(_))));
        assert!(!s.all_channels());
    }

    #[test]
    fn administrator_has_everything() {
        let m = SessionManager::default();
        let info = m.create(new(permissions::ROLE_ADMIN, &[]));
        let s = m.authenticate(&info.token).unwrap();
        assert!(s.require(permissions::USERS_MANAGE).is_ok());
        assert_eq!(info.permissions.len(), permissions::ALL.len());
    }

    #[test]
    fn idle_session_locks_and_unlocks() {
        let m = SessionManager::new(Duration::from_millis(20));
        let info = m.create(new("Viewer", &[]));
        assert!(m.authenticate(&info.token).is_ok());
        std::thread::sleep(Duration::from_millis(40));
        let locked = m.authenticate(&info.token);
        assert!(matches!(locked, Err(AppError::Locked(_))));
        // The message says what happened (it once read "account locked until session is locked").
        assert_eq!(locked.unwrap_err().to_string(), "the session is locked");
        // Stays locked until explicitly unlocked.
        assert!(matches!(m.authenticate(&info.token), Err(AppError::Locked(_))));
        m.unlock(&info.token).unwrap();
        assert!(m.authenticate(&info.token).is_ok());
    }

    #[test]
    fn passive_access_does_not_extend_session() {
        let m = SessionManager::new(Duration::from_millis(60));
        let info = m.create(new("Viewer", &[]));
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(20));
            let _ = m.authenticate_passive(&info.token);
        }
        assert!(matches!(m.authenticate(&info.token), Err(AppError::Locked(_))));
    }

    #[test]
    fn removing_user_ends_sessions() {
        let m = SessionManager::default();
        let info = m.create(new("Viewer", &[]));
        m.remove_user(7);
        assert!(matches!(m.authenticate(&info.token), Err(AppError::Unauthenticated)));
    }

    #[test]
    fn tokens_are_unique_and_long() {
        let a = new_token();
        let b = new_token();
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
    }
}
