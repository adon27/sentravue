//! Sentravue core engine.
//!
//! Open-source video management for Dahua and Hikvision recorders.
//! Developed by ADON DOMINIC. Licensed under the Apache License 2.0.

pub mod api;
pub mod app;
pub mod backend;
pub mod backup;
pub mod codec_check;
pub mod commands;
pub mod db;
pub mod device_events;
pub mod devices;
pub mod error;
pub mod events;
pub mod legacy;
pub mod password_reset;
pub mod platform;
pub mod recording;
pub mod recording_health;
pub mod remote;
pub mod security;
pub mod service;
pub mod settings;
pub mod stream;
pub mod supervisor;
pub mod sysinfo;
pub mod util;

use std::sync::Arc;

use tauri::{Emitter, Manager};

use crate::app::{AppPaths, Core};

/// Forwards newly recorded events to the window as `vms://event`.
async fn forward_events(handle: tauri::AppHandle, core: Arc<Core>) {
    let mut rx = core.events.subscribe();
    loop {
        match rx.recv().await {
            Ok(event) => {
                if let Err(e) = handle.emit("vms://event", &event) {
                    tracing::warn!(error = %e, "could not deliver event to the window");
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Forwards live device and camera status changes to the window as
/// `vms://status` (payload: `app::StatusUpdate`).
async fn forward_status(handle: tauri::AppHandle, core: Arc<Core>) {
    let mut rx = core.status_updates.subscribe();
    loop {
        match rx.recv().await {
            Ok(update) => {
                if let Err(e) = handle.emit("vms://status", &update) {
                    tracing::warn!(error = %e, "could not deliver a status change to the window");
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Brings the existing main window to the front. Used when a second copy
/// is started: it hands over to this one and exits.
fn focus_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Writes panics to the log file. Release builds have no console, so
/// without this a crash leaves no trace. The default hook still runs.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic payload".into());
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        tracing::error!(%location, %thread, %message, "panic");
        default_hook(info);
    }));
}

/// Reloads the window if its WebView2 renderer crashes or hangs, and
/// restarts the application if the WebView2 browser process is lost.
#[cfg(windows)]
fn watch_main_webview(app: &tauri::App, core: Arc<Core>) {
    let Some(window) = app.get_webview_window("main") else { return };
    let handle = app.handle().clone();
    let installed = window.with_webview(move |platform_view| {
        let result = platform::watch_webview(platform_view.controller(), move |action, kind| {
            tracing::error!(?action, kind, "WebView2 process failed");
            let message = match action {
                platform::WebviewFailure::Reload => "The display stopped working and was reloaded.",
                platform::WebviewFailure::Restart => "The display process was lost; Sentravue is restarting.",
                platform::WebviewFailure::Ignore => return,
            };
            let core = core.clone();
            let handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                core.events
                    .record_logged(events::NewEvent {
                        kind: events::kind::APP_RECOVERED,
                        severity: "warning",
                        source: "system",
                        device_id: None,
                        channel_id: None,
                        message: message.into(),
                        details: serde_json::json!({ "webview2_failure_kind": kind }),
                    })
                    .await;
                if action == platform::WebviewFailure::Restart {
                    // Tauri's restart does not pass through RunEvent::Exit, so
                    // finish recordings and merge the database log first.
                    core.shutdown().await;
                    handle.restart();
                }
            });
        });
        if let Err(e) = result {
            tracing::warn!(error = %e, "WebView2 crash handler not installed");
        }
    });
    if let Err(e) = installed {
        tracing::warn!(error = %e, "WebView2 crash handler not installed");
    }
}

/// Held in managed state: the data-folder lock lives as long as the app.
struct DataLock(#[allow(dead_code)] std::fs::File);

/// Tells the operator why Sentravue could not start. Release builds have no
/// console, so without this a failed start is invisible.
fn show_start_error(message: &str) {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let body = format!(
            "Sentravue could not start.\n\n{message}\n\nDetails are in the log folder: {}",
            app::machine_data_dir().join("logs").display()
        );
        let text: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
        let title: Vec<u16> = "Sentravue".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: both buffers are NUL-terminated and outlive the call.
        unsafe {
            MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR);
        }
    }
    #[cfg(not(windows))]
    let _ = message;
}

/// Everything done once at start-up. Errors are returned to `run`, which
/// reports them: Tauri would otherwise turn a setup error into a panic
/// with no message for the operator (C6).
fn setup_app(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    // SENTRAVUE_DATA_DIR selects another data folder (portable use and
    // automated tests). It is read from the launching user's own
    // environment, so it grants nothing that user does not have.
    let (paths, shared) = match std::env::var_os("SENTRAVUE_DATA_DIR") {
        Some(dir) if !dir.is_empty() => (AppPaths::new(std::path::Path::new(&dir)), false),
        // One shared folder per computer, so every Windows account
        // sees the same devices, users and recordings; per-account
        // files (automatic sign-in) stay in the account's profile.
        _ => (AppPaths::with_user_dir(&app::machine_data_dir(), &app.path().app_local_data_dir()?), true),
    };
    // A computer upgraded from CUL VMS: take over its data folder before
    // anything creates a new, empty one. Failing here is better than
    // starting with no devices or users.
    let renamed = if shared {
        legacy::migrate_machine_folder(&paths.data_dir).map_err(|e| {
            format!(
                "The data of CUL VMS could not be moved to {}: {e}\n\n\
                 Close CUL VMS if it is still running, then start Sentravue again.",
                paths.data_dir.display()
            )
        })?
    } else {
        legacy::FolderMigration::None
    };
    // Normally the installer creates the shared folder with
    // restricted permissions; this covers a copy run without
    // installing. Set them before any subfolder exists.
    let secured = if shared && !paths.data_dir.exists() {
        std::fs::create_dir_all(&paths.data_dir)?;
        Some(app::secure_shared_dir(&paths.data_dir))
    } else {
        None
    };
    // The shared folder admits only the operators group: tell any other
    // Windows account plainly what to ask for, instead of an I/O error.
    if shared {
        let probe = paths.data_dir.join(format!(".access-{}", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&probe) {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(app::access_denied_message(&paths.data_dir).into());
            }
            Err(_) => {}
        }
    }
    paths.ensure()?;
    // Before anything touches the database: one engine per data
    // folder, across Windows sessions.
    app.manage(DataLock(app::lock_data_dir(&paths.data_dir)?));
    // The guard flushes buffered log lines on exit; it lives in
    // managed state for the lifetime of the application.
    if let Some(guard) = app::init_logging(&paths.log_dir) {
        app.manage(guard);
    }
    tracing::info!(version = env!("CARGO_PKG_VERSION"), data_dir = %paths.data_dir.display(), "Sentravue starting");
    match secured {
        Some(Ok(())) => tracing::info!("shared data folder created with restricted permissions"),
        Some(Err(e)) => tracing::warn!(error = %e, "shared data folder permissions not set"),
        None => {}
    }
    if let legacy::FolderMigration::Moved { from } = &renamed {
        tracing::info!(from = %from.display(), "data of CUL VMS taken over");
        match tauri::async_runtime::block_on(legacy::rewrite_stored_paths(&paths.db_file, from, &paths.data_dir)) {
            Ok(n) => tracing::info!(rows = n, "stored paths moved to the Sentravue folder"),
            Err(e) => tracing::error!(error = %e, "stored paths inside the CUL VMS folder not updated"),
        }
    }
    if shared {
        match legacy::migrate_user_secret(&paths.user_dir) {
            Ok(true) => tracing::info!("automatic sign-in of CUL VMS kept"),
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "automatic sign-in of CUL VMS not kept"),
        }
        if let Some(old) = legacy::per_user_data_dir(&app.path().app_data_dir()?) {
            match tauri::async_runtime::block_on(app::migrate_legacy_data(&old, &paths)) {
                Ok(true) => tracing::info!(from = %old.display(), "data of version 0.1 moved to the shared folder"),
                Ok(false) => {}
                Err(e) => tracing::error!(error = %e, from = %old.display(), "moving data of version 0.1 failed"),
            }
        }
    }
    let core = tauri::async_runtime::block_on(Core::start(paths))?;
    // Restarted if they panic: without them the window gets no events or
    // status changes for the rest of the run.
    {
        let (handle, c) = (app.handle().clone(), core.clone());
        tauri::async_runtime::spawn(async move {
            app::spawn_supervised("event forwarder", move || forward_events(handle.clone(), c.clone()));
        });
        let (handle, c) = (app.handle().clone(), core.clone());
        tauri::async_runtime::spawn(async move {
            app::spawn_supervised("status forwarder", move || forward_status(handle.clone(), c.clone()));
        });
    }
    // After the event forwarder, so a warning reaches the window.
    {
        let core = core.clone();
        tauri::async_runtime::spawn(async move { core.check_decoder().await });
    }
    // Unattended operation. Release builds only; a portable or test
    // data folder never changes Windows settings.
    if shared {
        let enabled = tauri::async_runtime::block_on(settings::get(&core.db, settings::START_WITH_WINDOWS))
            .map(|v| v == "true")
            .unwrap_or(true);
        if let Err(e) = platform::set_start_with_windows(enabled) {
            tracing::warn!(error = %e, "start with Windows not updated");
        }
        platform::register_restart();
    }
    #[cfg(windows)]
    watch_main_webview(app, core.clone());
    // Background auto-update check. Release installs only — a portable or test
    // data folder never self-updates — and a no-op until the build is
    // configured with update endpoints + a signing public key.
    if shared {
        crate::api::update::spawn_auto_check(app.handle().clone());
    }
    // The command layer reaches the engine through `Backend`; today it is
    // always the in-process engine (see src/backend.rs).
    app.manage(crate::backend::Backend::embedded(core));
    Ok(())
}

/// Closing the main window: one click on X used to end live view, alarms
/// and recordings with no question (seen in field testing). The first
/// close is held and the window asks; a confirmed close goes through. A
/// second close within [`close_guard::AGAIN_WITHIN`] also goes through, so
/// the application can always be closed even if the page cannot answer.
pub mod close_guard {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub const AGAIN_WITHIN: Duration = Duration::from_secs(10);
    static CONFIRMED: AtomicBool = AtomicBool::new(false);
    static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

    /// True when this close request may go ahead; otherwise it is noted.
    pub fn may_close() -> bool {
        may_close_at(Instant::now())
    }

    fn may_close_at(now: Instant) -> bool {
        if CONFIRMED.load(Ordering::SeqCst) {
            return true;
        }
        let mut last = LAST_REQUEST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| now.saturating_duration_since(t) < AGAIN_WITHIN) {
            return true;
        }
        *last = Some(now);
        false
    }

    /// The user confirmed closing.
    pub fn confirm() {
        CONFIRMED.store(true, Ordering::SeqCst);
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn first_close_asks_second_close_soon_after_goes_through() {
            let t = Instant::now();
            assert!(!may_close_at(t), "the first click on X asks");
            assert!(may_close_at(t + Duration::from_secs(3)), "a second click within 10 s closes");
            assert!(!may_close_at(t + Duration::from_secs(60)), "a click much later asks again");
            confirm();
            assert!(may_close_at(t + Duration::from_secs(200)), "a confirmed close goes through");
        }
    }
}

pub fn run() {
    install_panic_hook();
    // A password reset (started elevated from the sign-in screen, or by a
    // Windows administrator) runs on its own: no window, no single-instance
    // hand-over to a running copy, no devices.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = password_reset::handle(&args) {
        std::process::exit(code as i32);
    }
    // `SENTRAVUE_BACKEND=remote` runs the thin client: no engine in this
    // process, every command forwarded to the background service over the
    // control pipe. It never falls back to an in-process engine — if the
    // service cannot be reached the client says so and exits.
    let remote_mode = std::env::var("SENTRAVUE_BACKEND").map(|v| v.eq_ignore_ascii_case("remote")).unwrap_or(false);
    if remote_mode {
        let remote = crate::remote::Remote::new();
        let for_setup = remote.clone();
        build_and_run(crate::remote::forwarding_handler(remote), move |app| {
            crate::remote::start(app, for_setup).map_err(|m| -> Box<dyn std::error::Error> { m.into() })
        });
    } else {
        build_and_run(commands::handler(), setup_app);
    }
}

/// Builds the window with the given invoke handler and one-time setup, then runs
/// the event loop. The embedded app and the remote client differ only in those
/// two; the close-confirmation guard and the shutdown-on-exit are shared (the
/// client manages no `Backend`, so the shutdown step is a no-op there).
fn build_and_run<F, S>(handler: F, setup: S)
where
    F: Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool + Send + Sync + 'static,
    S: FnOnce(&mut tauri::App) -> Result<(), Box<dyn std::error::Error>> + Send + 'static,
{
    let app = tauri::Builder::default()
        // Must be the first plugin: a second copy exits here, before it
        // opens the database or connects to any device, so streams are
        // never doubled (a SmartPSS fault).
        // The Windows "Save as" dialog for exports (only `dialog:allow-save` is granted).
        .plugin(tauri_plugin_dialog::init())
        // Auto-update (driven from Rust; see api::update). Inert until the build
        // carries `plugins.updater` config — the default unsigned build has none.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tracing::info!("a second copy was started; focusing the running window");
            focus_main_window(app);
        }))
        .setup(|app| {
            if let Err(e) = setup(app) {
                tracing::error!(error = %e, "Sentravue failed to start");
                show_start_error(&e.to_string());
                // The operating system releases the data-folder lock.
                std::process::exit(1);
            }
            Ok(())
        })
        .invoke_handler(handler)
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(e) => {
            // Without a console in release builds this is the only trace.
            tracing::error!(error = %e, "Sentravue failed to start");
            eprintln!("Sentravue failed to start: {e}");
            show_start_error(&e.to_string());
            std::process::exit(1);
        }
    };
    app.run(|handle, event| {
        // Closing the window asks first (live view, alarms and recordings
        // stop with it); see `close_guard`.
        if let tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::CloseRequested { api, .. }, .. } =
            &event
        {
            if label == "main" && !close_guard::may_close() {
                api.prevent_close();
                if let Err(e) = handle.emit("vms://close-requested", ()) {
                    tracing::warn!(error = %e, "could not ask the window to confirm closing");
                }
            }
        }
        // `Exit` fires once the event loop is ending, whatever closed the
        // app (window, tray, Windows sign-out). Finish recordings and merge
        // the database log before the process goes away. The remote client
        // manages no `Backend`, so this is a no-op there.
        if let tauri::RunEvent::Exit = event {
            if let Some(backend) = handle.try_state::<crate::backend::Backend>() {
                let core = backend.core().clone();
                tauri::async_runtime::block_on(core.shutdown());
            }
        }
    });
}
