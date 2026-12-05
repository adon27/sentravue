//! `Sentravue.exe --reset-password <username> [--data-dir <folder>]`
//!
//! Resets a forgotten Sentravue password. Runs only with Windows
//! administrator rights (elevated); the sign-in screen starts it through
//! the Windows administrator prompt. It shows the temporary password once
//! and exits without opening the main window. See `security::recovery`.

use std::path::{Path, PathBuf};

use crate::error::{AppError, AppResult};

pub const ARG: &str = "--reset-password";
pub const DATA_DIR_ARG: &str = "--data-dir";

/// Exit codes of a reset run, read by the window that started it.
pub mod exit {
    pub const DONE: u32 = 0;
    pub const FAILED: u32 = 1;
    pub const UNKNOWN_USER: u32 = 2;
    pub const NOT_ELEVATED: u32 = 3;
    pub const NO_DATA: u32 = 4;
}

#[derive(Debug, PartialEq, Eq)]
pub struct ResetArgs {
    pub username: String,
    pub data_dir: Option<PathBuf>,
}

/// The reset request in the command line, if there is one. `args` excludes
/// the program name. Returns `Some(Err)` for a malformed request.
pub fn parse_args(args: &[String]) -> Option<Result<ResetArgs, String>> {
    let pos = args.iter().position(|a| a == ARG)?;
    let Some(username) = args.get(pos + 1).filter(|u| !u.starts_with("--")) else {
        return Some(Err(format!("{ARG} needs the Sentravue user name, for example: {ARG} admin")));
    };
    let data_dir = match args.iter().position(|a| a == DATA_DIR_ARG) {
        Some(i) => match args.get(i + 1) {
            Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
            _ => return Some(Err(format!("{DATA_DIR_ARG} needs a folder"))),
        },
        None => None,
    };
    Some(Ok(ResetArgs { username: username.clone(), data_dir }))
}

/// The data folder a reset applies to: the one given, else
/// SENTRAVUE_DATA_DIR, else the shared per-computer folder.
fn data_dir(args: &ResetArgs) -> PathBuf {
    if let Some(d) = &args.data_dir {
        return d.clone();
    }
    match std::env::var_os("SENTRAVUE_DATA_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => crate::app::machine_data_dir(),
    }
}

/// `DOMAIN\user` of the Windows account running this process.
fn windows_account() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "unknown".into());
    match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
        _ => user,
    }
}

/// Handles a reset request in the command line (`args` excludes the program
/// name). Returns the exit code, or None when there is no such request and
/// Sentravue should start normally.
pub fn handle(args: &[String]) -> Option<u32> {
    match parse_args(args)? {
        Ok(request) => Some(run(request)),
        Err(message) => {
            show(&message, true);
            Some(exit::FAILED)
        }
    }
}

/// Performs the reset and tells the operator the result. Returns the exit code.
pub fn run(args: ResetArgs) -> u32 {
    if !is_elevated() {
        show(
            "Resetting a Sentravue password needs Windows administrator rights.\n\n\
             Use \"Forgot password?\" on the Sentravue sign-in screen, or run this command \
             from a terminal opened with \"Run as administrator\".",
            true,
        );
        return exit::NOT_ELEVATED;
    }
    let dir = data_dir(&args);
    let db_file = crate::app::AppPaths::new(&dir).db_file;
    if !db_file.is_file() {
        show(&format!("No Sentravue data was found in {}.", dir.display()), true);
        return exit::NO_DATA;
    }
    match reset(&db_file, &args.username) {
        Ok(temporary) => {
            show_temporary(args.username.trim(), &temporary);
            exit::DONE
        }
        Err(AppError::NotFound(_)) => {
            show(&format!("There is no Sentravue user \"{}\". Nothing was changed.", args.username.trim()), true);
            exit::UNKNOWN_USER
        }
        Err(e) => {
            show(&format!("The password could not be reset: {e}"), true);
            exit::FAILED
        }
    }
}

fn reset(db_file: &Path, username: &str) -> AppResult<String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::internal(format!("runtime: {e}")))?;
    rt.block_on(async {
        let db = crate::db::open(db_file).await?;
        let audit = crate::security::audit::Audit::new(db.clone());
        let result = crate::security::recovery::reset_password(&db, &audit, username, &windows_account()).await;
        db.close().await;
        result
    })
}

fn temporary_message(username: &str, temporary: &str) -> String {
    format!(
        "The password of Sentravue user \"{username}\" was reset.\n\n\
         Temporary password:  {temporary}\n\n\
         Sign in with it now; Sentravue then asks for a new password. \
         This is the only time the temporary password is shown."
    )
}

/// Shows the temporary password with a "Copy password" button. Falls back to
/// a plain message box where the task dialog is not available.
fn show_temporary(username: &str, temporary: &str) {
    let message = temporary_message(username, temporary);
    #[cfg(windows)]
    if copy_dialog::show(&message, temporary) {
        println!("{message}");
        return;
    }
    show(&message, false);
}

#[cfg(windows)]
mod copy_dialog {
    use windows::core::{s, w, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND, LPARAM, S_FALSE, S_OK, WPARAM};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TASKDIALOG_NOTIFICATIONS, TDCBF_OK_BUTTON, TDE_CONTENT,
        TDF_ALLOW_DIALOG_CANCELLATION, TDM_SET_ELEMENT_TEXT, TDN_BUTTON_CLICKED, TD_INFORMATION_ICON,
    };
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

    const COPY: i32 = 100;
    const CF_UNICODETEXT: u32 = 13;

    struct State {
        message: String,
        password: Vec<u16>,
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Puts `bytes` on the open clipboard in `format`.
    unsafe fn put(format: u32, bytes: &[u8]) -> windows::core::Result<()> {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let target = GlobalLock(memory);
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return Err(windows::core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(memory);
        // The clipboard owns the memory only when this succeeds.
        if let Err(e) = SetClipboardData(format, Some(HANDLE(memory.0))) {
            let _ = GlobalFree(Some(memory));
            return Err(e);
        }
        Ok(())
    }

    /// Copies the password, and asks Windows to keep it out of the clipboard
    /// history and cloud clipboard.
    unsafe fn copy(owner: HWND, password: &[u16]) -> windows::core::Result<()> {
        OpenClipboard(Some(owner))?;
        let result = (|| {
            EmptyClipboard()?;
            let private = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            if private != 0 {
                put(private, &[0])?;
            }
            let bytes: Vec<u8> = password.iter().flat_map(|u| u.to_le_bytes()).collect();
            put(CF_UNICODETEXT, &bytes)
        })();
        let _ = CloseClipboard();
        result
    }

    unsafe extern "system" fn on_event(
        hwnd: HWND,
        event: TASKDIALOG_NOTIFICATIONS,
        wparam: WPARAM,
        _lparam: LPARAM,
        data: isize,
    ) -> HRESULT {
        if event != TDN_BUTTON_CLICKED || wparam.0 as i32 != COPY {
            return S_OK;
        }
        // SAFETY: `data` points to the State that outlives the dialog.
        let state = &*(data as *const State);
        let note = match copy(hwnd, &state.password) {
            Ok(()) => "Password copied.",
            Err(_) => "The password could not be copied. Type it instead.",
        };
        let text = wide(&format!("{}\n\n{note}", state.message));
        SendMessageW(
            hwnd,
            TDM_SET_ELEMENT_TEXT.0 as u32,
            Some(WPARAM(TDE_CONTENT.0 as usize)),
            Some(LPARAM(text.as_ptr() as isize)),
        );
        S_FALSE // keep the dialog open
    }

    /// False when the dialog could not be shown.
    pub fn show(message: &str, password: &str) -> bool {
        type TaskDialogIndirect =
            unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut windows::core::BOOL) -> HRESULT;
        let state = State { message: message.to_string(), password: wide(password) };
        let content = wide(message);
        let buttons = [TASKDIALOG_BUTTON { nButtonID: COPY, pszButtonText: w!("Copy password") }];
        let config = TASKDIALOGCONFIG {
            cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
            dwCommonButtons: TDCBF_OK_BUTTON,
            pszWindowTitle: w!("Sentravue"),
            Anonymous1: windows::Win32::UI::Controls::TASKDIALOGCONFIG_0 { pszMainIcon: TD_INFORMATION_ICON },
            pszContent: PCWSTR(content.as_ptr()),
            cButtons: 1,
            pButtons: buttons.as_ptr(),
            pfCallback: Some(on_event),
            lpCallbackData: &state as *const State as isize,
            ..Default::default()
        };
        // Looked up at run time: only programs with the Common Controls 6
        // manifest have it, and linking it would stop the test binaries
        // (which have no manifest) from starting.
        // SAFETY: the signature matches TaskDialogIndirect, and everything
        // `config` points to lives until the call returns.
        unsafe {
            let Ok(library) = LoadLibraryW(w!("comctl32.dll")) else { return false };
            let Some(address) = GetProcAddress(library, s!("TaskDialogIndirect")) else { return false };
            let dialog: TaskDialogIndirect = std::mem::transmute(address);
            dialog(&config, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()).is_ok()
        }
    }
}

/// Shows a message to the operator (release builds have no console).
fn show(message: &str, error: bool) {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK};
        let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let title: Vec<u16> = "Sentravue".encode_utf16().chain(std::iter::once(0)).collect();
        let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
        // SAFETY: both buffers are NUL-terminated and outlive the call.
        unsafe {
            MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | icon);
        }
    }
    println!("{message}");
    let _ = error;
}

/// Whether this process runs with Windows administrator rights (elevated).
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = HANDLE::default();
    // SAFETY: the token handle is closed below; the buffer has the size passed.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// Starts this program elevated (Windows administrator prompt) to reset
/// `username` in `data_dir`, waits for it and returns its exit code.
#[cfg(windows)]
pub fn launch_elevated(data_dir: &Path, username: &str) -> AppResult<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe()?;
    // The user name is validated (letters, digits, . _ - @) and Windows
    // paths cannot contain quotes, so plain quoting is safe.
    let params = format!("{ARG} \"{username}\" {DATA_DIR_ARG} \"{}\"", data_dir.display());
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let verb = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params = wide(&params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: every string is NUL-terminated and outlives the call; the
    // process handle is closed below.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Err(AppError::invalid("the Windows administrator approval was cancelled"));
            }
            return Err(AppError::internal(format!("could not start the reset: {e}")));
        }
        let process = info.hProcess;
        let _ = WaitForSingleObject(process, INFINITE);
        let mut code = exit::FAILED;
        let _ = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        Ok(code)
    }
}

#[cfg(not(windows))]
pub fn launch_elevated(_data_dir: &Path, _username: &str) -> AppResult<u32> {
    Err(AppError::invalid("password reset with administrator rights is only available on Windows"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn temporary_message_names_the_user_and_password() {
        let m = temporary_message("admin", "Abc123-xyz");
        assert!(m.contains("\"admin\""));
        assert!(m.contains("Temporary password:  Abc123-xyz"));
    }

    #[test]
    fn no_reset_request_is_none() {
        assert_eq!(parse_args(&args(&[])), None);
        assert_eq!(parse_args(&args(&["--autostart"])), None);
    }

    #[test]
    fn reset_request_is_parsed() {
        assert_eq!(
            parse_args(&args(&["--reset-password", "admin"])),
            Some(Ok(ResetArgs { username: "admin".into(), data_dir: None }))
        );
        assert_eq!(
            parse_args(&args(&["--reset-password", "admin", "--data-dir", r"D:\Sentravue"])),
            Some(Ok(ResetArgs { username: "admin".into(), data_dir: Some(PathBuf::from(r"D:\Sentravue")) }))
        );
    }

    #[test]
    fn malformed_requests_are_errors() {
        assert!(matches!(parse_args(&args(&["--reset-password"])), Some(Err(_))));
        assert!(matches!(parse_args(&args(&["--reset-password", "--data-dir", "x"])), Some(Err(_))));
        assert!(matches!(parse_args(&args(&["--reset-password", "admin", "--data-dir"])), Some(Err(_))));
    }
}
