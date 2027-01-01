//! The service entry point: prepare the data folder, start the engine, and
//! serve the control pipe.

use crate::app::{AppPaths, Core};
use crate::error::{AppError, AppResult};

use super::control;

/// Builds a Tokio runtime and runs the service until the control server stops.
/// Used by the `sentravue-service` binary.
pub fn run_blocking() -> AppResult<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(run())
}

/// Starts the engine and serves the control pipe.
///
/// There is no graceful-shutdown signal yet: the server runs until the pipe
/// errors, and a killed process skips [`Core::shutdown`] (the engine recovers
/// interrupted recordings on the next start). Ctrl+C and Windows-service
/// control come in a later phase.
pub async fn run() -> AppResult<()> {
    // Mark the process as the service host before anything can dispatch a
    // command, so per-user side-effects (the "start with Windows" Run key) are
    // left for the client to apply rather than written for the service account.
    super::mark_service_host();
    // Phase 2a runs only against an explicit data folder. The shared
    // `%ProgramData%\Sentravue` folder needs the restricted-ACL preparation
    // the app does today (`secure_shared_dir` and the legacy-folder takeover);
    // that is extracted into the service in a later phase.
    let paths = match std::env::var_os("SENTRAVUE_DATA_DIR") {
        Some(dir) if !dir.is_empty() => AppPaths::new(std::path::Path::new(&dir)),
        _ => return Err(AppError::invalid("SENTRAVUE_DATA_DIR must be set to run the service in this build")),
    };
    paths.ensure()?;
    // One engine per data folder, across processes and Windows sessions. The
    // lock is held for the lifetime of the process.
    let _lock = crate::app::lock_data_dir(&paths.data_dir)?;
    // The guard flushes buffered log lines on exit; keep it alive too.
    let _log_guard = crate::app::init_logging(&paths.log_dir);
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        data_dir = %paths.data_dir.display(),
        "Sentravue service starting"
    );

    // Bind the control pipe before starting the engine, so a clash (another
    // engine already serving this folder) fails before the engine opens.
    let server = control::bind(control::PIPE_NAME)?;

    let core = Core::start(paths).await?;
    tracing::info!(pipe = control::PIPE_NAME, "control pipe listening");

    // `serve` runs until the pipe fails; on the way out, shut the engine down
    // cleanly before returning the error. (A dedicated stop signal, so this is
    // reached on a normal stop too, comes in a later phase.)
    let result = control::serve(server, core.clone(), control::PIPE_NAME.to_string()).await;
    core.shutdown().await;
    result?;
    Ok(())
}
