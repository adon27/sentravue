//! Protection of secrets with Windows DPAPI.
//!
//! Two scopes are used:
//!
//! - [`Scope::Machine`] for device credentials. Sentravue keeps one shared
//!   database per computer (in `C:\ProgramData\Sentravue`), so every Windows
//!   account that runs it must be able to use the stored camera passwords.
//!   The blob is bound to this computer: a copy of the database taken to
//!   another machine cannot be decrypted. Within the machine, access is
//!   limited by the data folder's permissions, not by DPAPI.
//! - [`Scope::User`] for the automatic sign-in secret, which belongs to
//!   one Windows account and must not work for anyone else.
//!
//! Exported configurations never contain passwords.

use crate::error::{AppError, AppResult};

/// Additional entropy, so a generic DPAPI call by another program does not
/// decrypt the blob. It is not a secret (the source is open); with machine
/// scope the real boundary is the data folder's access control list.
const ENTROPY: &[u8] = b"io.github.adon27.sentravue/device-credential/v1";

/// Who can decrypt a protected secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Any account on this computer (`CRYPTPROTECT_LOCAL_MACHINE`).
    Machine,
    /// Only the Windows account that protected it.
    User,
}

impl Scope {
    /// Value stored in `devices.credential_scope`.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Machine => "machine",
            Scope::User => "user",
        }
    }
}

#[cfg(windows)]
pub fn protect(plaintext: &str, scope: Scope) -> AppResult<Vec<u8>> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let input = CRYPT_INTEGER_BLOB { cbData: plaintext.len() as u32, pbData: plaintext.as_ptr() as *mut u8 };
    let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr() as *mut u8 };
    let flags = match scope {
        Scope::Machine => CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE,
        Scope::User => CRYPTPROTECT_UI_FORBIDDEN,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input and entropy point to live buffers for the duration of
    // the call; output is written by the API and freed below.
    unsafe {
        CryptProtectData(&input, PCWSTR::null(), Some(&entropy), None, None, flags, &mut output)
            .map_err(|e| AppError::internal(format!("credential protection failed: {e}")))?;
        Ok(take_blob(output))
    }
}

/// Decrypts a blob written by Sentravue or, before the rename, by CUL VMS
/// (see [`crate::legacy::DPAPI_ENTROPY`]).
#[cfg(windows)]
pub fn unprotect(blob: &[u8]) -> AppResult<String> {
    let bytes = unprotect_with(blob, ENTROPY)
        .or_else(|| unprotect_with(blob, crate::legacy::DPAPI_ENTROPY))
        .ok_or_else(|| {
            AppError::internal(
                "stored credential cannot be decrypted on this computer or by this \
                 Windows account; re-enter the device password",
            )
        })?;
    String::from_utf8(bytes).map_err(|_| AppError::internal("stored credential is corrupt"))
}

#[cfg(windows)]
fn unprotect_with(blob: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    let input = CRYPT_INTEGER_BLOB { cbData: blob.len() as u32, pbData: blob.as_ptr() as *mut u8 };
    let entropy = CRYPT_INTEGER_BLOB { cbData: entropy.len() as u32, pbData: entropy.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `protect`.
    unsafe {
        CryptUnprotectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output).ok()?;
        Some(take_blob(output))
    }
}

/// Copies a DPAPI output blob into a `Vec`, wipes and frees the original.
#[cfg(windows)]
unsafe fn take_blob(blob: windows::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    if blob.pbData.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts_mut(blob.pbData, blob.cbData as usize);
    let out = slice.to_vec();
    slice.fill(0);
    let _ = LocalFree(Some(HLOCAL(blob.pbData as *mut core::ffi::c_void)));
    out
}

#[cfg(not(windows))]
pub fn protect(_plaintext: &str, _scope: Scope) -> AppResult<Vec<u8>> {
    Err(AppError::Unsupported("credential protection requires Windows DPAPI".into()))
}

#[cfg(not(windows))]
pub fn unprotect(_blob: &[u8]) -> AppResult<String> {
    Err(AppError::Unsupported("credential protection requires Windows DPAPI".into()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn round_trip_in_both_scopes() {
        for scope in [Scope::Machine, Scope::User] {
            let blob = protect("S3cret!-pässwörd", scope).unwrap();
            assert!(!blob.windows(7).any(|w| w == b"S3cret!"), "blob must not contain plaintext");
            assert_eq!(unprotect(&blob).unwrap(), "S3cret!-pässwörd");
        }
    }

    #[test]
    fn scopes_produce_different_blobs() {
        // DPAPI records the scope in the blob; the flags word differs.
        let machine = protect("x", Scope::Machine).unwrap();
        let user = protect("x", Scope::User).unwrap();
        assert_ne!(machine, user);
    }

    #[test]
    fn empty_secret_round_trips() {
        let blob = protect("", Scope::Machine).unwrap();
        assert_eq!(unprotect(&blob).unwrap(), "");
    }

    #[test]
    fn blobs_written_by_cul_vms_still_decrypt() {
        use windows::core::PCWSTR;
        use windows::Win32::Security::Cryptography::{
            CryptProtectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        };
        let text = "old-recorder-pw";
        let legacy = crate::legacy::DPAPI_ENTROPY;
        let input = CRYPT_INTEGER_BLOB { cbData: text.len() as u32, pbData: text.as_ptr() as *mut u8 };
        let entropy = CRYPT_INTEGER_BLOB { cbData: legacy.len() as u32, pbData: legacy.as_ptr() as *mut u8 };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `protect`.
        let blob = unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE,
                &mut output,
            )
            .unwrap();
            take_blob(output)
        };
        assert!(unprotect_with(&blob, ENTROPY).is_none(), "the new entropy alone must not open it");
        assert_eq!(unprotect(&blob).unwrap(), text);
    }

    #[test]
    fn tampered_blob_is_rejected() {
        let mut blob = protect("secret", Scope::Machine).unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 0xff;
        assert!(unprotect(&blob).is_err());
    }
}
