//! Keeping Sentravue running unattended on a Windows CCTV desk.
//!
//! - [`set_start_with_windows`]: an entry under the signed-in Windows
//!   user's `Run` key, so Sentravue starts after sign-in (including after a
//!   Windows Update reboot). Controlled by the setting
//!   `system.start_with_windows`.
//! - [`register_restart`]: Windows Application Restart. After Sentravue has
//!   run for 60 seconds, Windows relaunches it if it crashes or hangs, and
//!   after an update reboot.
//! - [`watch_webview`]: reacts to WebView2 process failures. A crashed or
//!   hung page renderer is reloaded; if the whole browser process is gone,
//!   the application restarts.
//!
//! Development and test builds never touch the registry or the restart
//! registration, so running tests on a developer machine changes nothing.

use crate::error::AppResult;

/// Name of the value under the `Run` key.
pub const RUN_VALUE: &str = "Sentravue";
/// Argument added when started by Windows at sign-in.
pub const AUTOSTART_ARG: &str = "--autostart";
/// Argument added when Windows restarts the application.
pub const RESTART_ARG: &str = "--restarted";

/// The `Run` command for `exe`: quoted path plus the autostart marker.
pub fn run_command(exe: &std::path::Path) -> String {
    format!("\"{}\" {AUTOSTART_ARG}", exe.display())
}

/// True in release builds: the only ones that change Windows settings.
fn installed_build() -> bool {
    !cfg!(debug_assertions)
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Adds or removes the sign-in start entry for the current Windows user.
pub fn set_start_with_windows(enabled: bool) -> AppResult<()> {
    if !installed_build() {
        tracing::debug!(enabled, "start with Windows not changed in a development build");
        return Ok(());
    }
    imp_set_run(enabled)
}

#[cfg(windows)]
fn imp_set_run(enabled: bool) -> AppResult<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    // The entry CUL VMS made would start the old program at sign-in.
    let old = wide(crate::legacy::RUN_VALUE);
    // SAFETY: NUL-terminated buffers valid for the call; a missing value is fine.
    let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(old.as_ptr())) };
    // SAFETY: all strings are NUL-terminated UTF-16 buffers that outlive
    // the calls; the data length is given in bytes including the NUL.
    let status = unsafe {
        if enabled {
            let exe = std::env::current_exe()?;
            let data = wide(&run_command(&exe));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                REG_SZ.0,
                Some(data.as_ptr() as *const _),
                (data.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()))
        }
    };
    if status == ERROR_SUCCESS || (!enabled && status == ERROR_FILE_NOT_FOUND) {
        tracing::info!(enabled, "start with Windows updated");
        Ok(())
    } else {
        Err(crate::error::AppError::internal(format!("could not update the Windows start entry (error {})", status.0)))
    }
}

#[cfg(not(windows))]
fn imp_set_run(_enabled: bool) -> AppResult<()> {
    Ok(())
}

/// Asks Windows to restart Sentravue after a crash, a hang or an update
/// reboot (Windows only does so once the process has run for 60 s).
pub fn register_restart() {
    if !installed_build() {
        return;
    }
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Recovery::{RegisterApplicationRestart, REGISTER_APPLICATION_RESTART_FLAGS};
        let args = wide(RESTART_ARG);
        // SAFETY: NUL-terminated buffer valid for the call; Windows copies it.
        match unsafe { RegisterApplicationRestart(PCWSTR(args.as_ptr()), REGISTER_APPLICATION_RESTART_FLAGS(0)) } {
            Ok(()) => tracing::info!("restart after crash, hang or update reboot registered with Windows"),
            Err(e) => tracing::warn!(error = %e, "could not register restart with Windows"),
        }
    }
}

/// What to do about a WebView2 process failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebviewFailure {
    /// The page renderer crashed or hung: reload the page.
    Reload,
    /// The browser process is gone: the window cannot recover; restart.
    Restart,
    /// A helper process (GPU, utility) exited; WebView2 recovers by itself.
    Ignore,
}

/// Maps a WebView2 `COREWEBVIEW2_PROCESS_FAILED_KIND` value.
pub fn webview_failure(kind: i32) -> WebviewFailure {
    match kind {
        0 => WebviewFailure::Restart,    // BROWSER_PROCESS_EXITED
        1..=3 => WebviewFailure::Reload, // RENDER_PROCESS_EXITED, _UNRESPONSIVE, FRAME_RENDER_PROCESS_EXITED
        _ => WebviewFailure::Ignore,     // GPU, utility, sandbox helper, plug-ins
    }
}

/// Installs the WebView2 process-failure handler on the main window.
#[cfg(windows)]
pub fn watch_webview(
    controller: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    on_failure: impl Fn(WebviewFailure, i32) + 'static,
) -> windows::core::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND;
    use webview2_com::ProcessFailedEventHandler;

    // SAFETY: COM calls on the live controller of the main window, made on
    // the UI thread by Tauri's `with_webview`; the handler is reference
    // counted by WebView2 for as long as it is registered.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let handler = ProcessFailedEventHandler::create(Box::new(move |sender, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            if let Some(args) = args {
                args.ProcessFailedKind(&mut kind)?;
            }
            let action = webview_failure(kind.0);
            if action == WebviewFailure::Reload {
                if let Some(view) = sender {
                    view.Reload()?;
                }
            }
            on_failure(action, kind.0);
            Ok(())
        }));
        let mut token = 0i64;
        webview.add_ProcessFailed(&handler, &mut token)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_command_quotes_the_path() {
        let exe = std::path::Path::new(r"C:\Program Files\Sentravue\Sentravue.exe");
        assert_eq!(run_command(exe), r#""C:\Program Files\Sentravue\Sentravue.exe" --autostart"#);
    }

    #[test]
    fn webview_failures_map_to_actions() {
        assert_eq!(webview_failure(0), WebviewFailure::Restart);
        assert_eq!(webview_failure(1), WebviewFailure::Reload);
        assert_eq!(webview_failure(2), WebviewFailure::Reload);
        assert_eq!(webview_failure(3), WebviewFailure::Reload);
        assert_eq!(webview_failure(6), WebviewFailure::Ignore, "GPU process: WebView2 restarts it");
        assert_eq!(webview_failure(4), WebviewFailure::Ignore, "utility process");
    }

    // Tests run as debug builds: this must be a no-op, not a registry write.
    #[cfg(debug_assertions)]
    #[test]
    fn development_builds_do_not_touch_windows_settings() {
        assert!(set_start_with_windows(true).is_ok());
    }
}
