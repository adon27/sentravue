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
            show(
                &format!(
                    "The password of Sentravue user \"{}\" was reset.\n\n\
                     Temporary password:  {temporary}\n\n\
                     Sign in with it now; Sentravue then asks for a new password. \
                     This is the only time the temporary password is shown \
                     (press Ctrl+C to copy this message).",
                    args.username.trim()
                ),
                false,
            );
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
