//! Application error type shared by every module.
//!
//! Errors are serialised to the frontend as `{ code, message }`. Messages
//! must never contain credentials; device URLs are sanitised before they are
//! placed in an error.

use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("not signed in")]
    Unauthenticated,
    #[error("permission denied: {0}")]
    Forbidden(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("already exists: {0}")]
    Conflict(String),
    #[error("authentication failed")]
    BadCredentials,
    /// A locked account ("account locked until …") or a locked session
    /// ("the session is locked"); the caller writes the whole message.
    #[error("{0}")]
    Locked(String),
    /// The account must change its password before doing anything else.
    #[error("the password must be changed before continuing")]
    PasswordChangeRequired,
    #[error("device error: {0}")]
    Device(String),
    #[error("device rejected the credentials")]
    DeviceAuth,
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("not supported: {0}")]
    Unsupported(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// The database (or a backup) has a schema this build cannot use,
    /// usually because a newer Sentravue version created or upgraded it.
    #[error("incompatible database: {0}")]
    IncompatibleDatabase(String),
    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            AppError::Unauthenticated => "unauthenticated",
            AppError::Forbidden(_) => "forbidden",
            AppError::Invalid(_) => "invalid",
            AppError::NotFound(_) => "not_found",
            AppError::Conflict(_) => "conflict",
            AppError::BadCredentials => "bad_credentials",
            AppError::Locked(_) => "locked",
            AppError::PasswordChangeRequired => "password_change_required",
            AppError::Device(_) => "device",
            AppError::DeviceAuth => "device_auth",
            AppError::Timeout(_) => "timeout",
            AppError::Unsupported(_) => "unsupported",
            AppError::Storage(_) => "storage",
            AppError::Database(_) => "database",
            AppError::Migration(_) => "database",
            AppError::IncompatibleDatabase(_) => "incompatible_database",
            AppError::Io(_) => "io",
            AppError::Internal(_) => "internal",
        }
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        AppError::Invalid(msg.into())
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        AppError::NotFound(msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        AppError::Internal(msg.into())
    }
}

impl Serialize for AppError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        // Database and I/O details are logged, not shown, to avoid leaking
        // paths or SQL to unprivileged users.
        let message = match self {
            AppError::Database(e) => {
                if is_unique_violation(e) {
                    "a record with the same identity already exists".to_string()
                } else {
                    tracing::error!(error = %e, "database error");
                    "a database error occurred; see the application log".to_string()
                }
            }
            AppError::Migration(e) => {
                tracing::error!(error = %e, "migration error");
                "a database migration failed; see the application log".to_string()
            }
            other => other.to_string(),
        };
        let mut s = serializer.serialize_struct("AppError", 2)?;
        s.serialize_field("code", self.code())?;
        s.serialize_field("message", &message)?;
        s.end()
    }
}

pub fn is_unique_violation(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::Database(db) => db.is_unique_violation(),
        _ => false,
    }
}

pub type AppResult<T> = Result<T, AppError>;
