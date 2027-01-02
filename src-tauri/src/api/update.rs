//! Auto-update: check for a newer release, download it in the background, and
//! apply it on a user-initiated restart, so a 24/7 live-view session is never
//! interrupted mid-stream.
//!
//! **Disabled until the release build is configured** with update endpoints and
//! a signing public key (see `plugins.updater` in the release config overlay,
//! `src-tauri/tauri.updater.conf.json`, applied only by the signed CI release).
//! With no configuration [`check`] reports "no update" quietly and the app
//! behaves exactly as before — an offline or unconfigured build must never
//! alarm the operator.
//!
//! Scope today is the **embedded app**, which owns the recording engine in its
//! own process: [`apply`] finishes recordings and checkpoints the database
//! before the installer replaces the binary (on Windows `install` exits the
//! process). Updating from a thin multi-user client — where the privileged,
//! machine-wide service binary must be stopped and replaced under one UAC
//! elevation — arrives with the service installer of the install phase; until
//! then the client refuses `update_apply` (see [`crate::remote`]).

use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

use super::{permit, session};
use crate::app::Core;
use crate::error::{AppError, AppResult};
use crate::security::permissions;

/// The event the UI listens on to show a quiet "update ready — restart to
/// install" banner. Carries an [`UpdateInfo`].
pub const UPDATE_AVAILABLE: &str = "vms://update-available";

/// How long after launch the first check runs (so start-up is never slowed),
/// and the interval between later checks.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(30);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// A newer release the UI can announce. Sent with [`UPDATE_AVAILABLE`].
#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    /// The available version (SemVer).
    pub version: String,
    /// The version currently running.
    pub current_version: String,
    /// Release notes, if the manifest carried any.
    pub notes: Option<String>,
    /// Publication date (RFC 3339), if the manifest carried one.
    pub date: Option<String>,
}

/// Looks for an update. Returns `None` when up to date **or** when the updater
/// is not configured or unreachable — an unconfigured or offline build fails
/// quietly rather than surfacing an error to the operator.
pub async fn check(app: &AppHandle) -> Option<UpdateInfo> {
    let updater = match app.updater() {
        Ok(updater) => updater,
        // No `plugins.updater` config (the default, unsigned build): nothing to do.
        Err(e) => {
            tracing::debug!(error = %e, "auto-update is not configured");
            return None;
        }
    };
    match updater.check().await {
        Ok(Some(update)) => Some(UpdateInfo {
            version: update.version.clone(),
            current_version: update.current_version.clone(),
            notes: update.body.clone(),
            date: update.date.map(|d| d.to_string()),
        }),
        Ok(None) => None,
        Err(e) => {
            // A failed check (offline, endpoint down) is expected and harmless.
            tracing::info!(error = %e, "update check failed");
            None
        }
    }
}

/// Spawns the background checker: one check shortly after launch, then daily.
/// Each time an update is found, emits [`UPDATE_AVAILABLE`] so the UI can show
/// its banner. Release installs only (the caller gates on that); a portable or
/// test folder never self-updates.
pub fn spawn_auto_check(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            if let Some(info) = check(&app).await {
                tracing::info!(version = %info.version, "an update is available");
                if let Err(e) = app.emit(UPDATE_AVAILABLE, info) {
                    tracing::warn!(error = %e, "could not announce the update to the window");
                }
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

/// Applies the pending update: verify the caller may change settings, download
/// the package, finish recordings and checkpoint the database, then hand off to
/// the (signed) installer.
///
/// Download and install are deliberately separate — the orderly shutdown runs
/// **between** them, because on Windows `install` exits this process, which is
/// also the recording engine. The elevated installer then replaces the binary
/// and restarts the app; clients reconnect on their own and the protocol
/// handshake ([`crate::service::wire::PROTOCOL_VERSION`]) guards any version
/// skew in the window between the two.
pub async fn apply(core: &Core, app: &AppHandle, token: &str) -> AppResult<()> {
    let s = session(core, token)?;
    permit(core, &s, permissions::SETTINGS_MANAGE).await?;

    let updater = app.updater().map_err(|e| AppError::Unsupported(format!("auto-update is not configured: {e}")))?;
    let update = updater
        .check()
        .await
        .map_err(|e| AppError::Internal(format!("update check failed: {e}")))?
        .ok_or_else(|| AppError::NotFound("no update is available".into()))?;

    let bytes = update
        .download(|_received, _total| {}, || tracing::info!("update download complete"))
        .await
        .map_err(|e| AppError::Internal(format!("downloading the update failed: {e}")))?;

    // Finish recordings and merge the database log before the installer takes
    // over the process. On Windows `install` does not return — it launches the
    // installer and exits — so this must happen first.
    tracing::info!("applying update: finishing recordings before the installer runs");
    core.shutdown().await;

    update.install(bytes).map_err(|e| AppError::Internal(format!("installing the update failed: {e}")))?;
    Ok(())
}
